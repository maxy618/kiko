use super::guard::{GuardDecision, ImpactLevel, PolicyGuard};
use super::prompt::{build_system_prompt, build_tools};
use crate::config::Config;
use crate::llm::{LlmClient, Message};
use crate::search::{format_results_for_llm, WebSearcher};
use crate::sysprobe::SystemProfile;
use crate::tui::mascot::MascotMood;
use crate::tui::{
    ConfirmAction, KikoUi, PollAnswer, PollOption, StepKind, StepStatus, TodoItem, TodoStatus,
    UiError,
};
use anyhow::{anyhow, Result};
use serde_json::Value;
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;

const MAX_AGENT_STEPS: usize = 24;

struct FinalSummary {
    summary: String,
    next_tip: Option<String>,
    is_error: bool,
}

pub async fn run_agent(
    prompt: String,
    config: Config,
    profile: SystemProfile,
    anchor_origin_y: Option<u16>,
) -> Result<()> {
    let llm = LlmClient::new(config.clone())?;
    let searcher = WebSearcher::new(config.search.clone());
    let system_prompt = build_system_prompt(&profile);
    let tools = build_tools();
    let mut guard = PolicyGuard::new(prompt.clone(), profile.install_backends());
    let mut messages = vec![Message::user(prompt.clone())];

    let mut ui = KikoUi::new_anchored(
        profile.short_distro(),
        config.model.clone(),
        config.ui.show_mascot,
        anchor_origin_y,
        Some(prompt),
    )
    .map_err(|e| anyhow!(e))?;

    let outcome = run_loop(
        &mut ui,
        &llm,
        &searcher,
        &system_prompt,
        &tools,
        &mut guard,
        &mut messages,
    )
    .await;

    match outcome {
        Ok(final_msg) => {
            ui.finish_with_summary(
                &final_msg.summary,
                final_msg.next_tip.as_deref(),
                final_msg.is_error,
            );
            Ok(())
        }
        Err(UiError::Cancelled) => {
            ui.finish_cancelled();
            std::process::exit(130);
        }
        Err(UiError::Io(msg)) => {
            ui.cancel_and_restore();
            Err(anyhow!(msg))
        }
    }
}

async fn run_loop(
    ui: &mut KikoUi,
    llm: &LlmClient,
    searcher: &WebSearcher,
    system_prompt: &str,
    tools: &[crate::llm::ToolDef],
    guard: &mut PolicyGuard,
    messages: &mut Vec<Message>,
) -> std::result::Result<FinalSummary, UiError> {
    let mut next_llm_mood = MascotMood::Thinking;

    for _step in 0..MAX_AGENT_STEPS {
        let resp = ui
            .run_with_spinner(
                next_llm_mood,
                StepKind::Think,
                "thinking...",
                None,
                llm.chat(system_prompt, messages, tools),
            )
            .await?;
        next_llm_mood = MascotMood::Thinking;

        let last_idx = ui.steps.len().saturating_sub(1);
        let resp = match resp {
            Ok(r) => {
                // Remove transient spinner placeholder; record concise reasoning in trace instead.
                if ui.steps.get(last_idx).map(|s| s.label.as_str()) == Some("thinking...") {
                    ui.steps.pop();
                }
                r
            }
            Err(err) => {
                ui.set_mood(MascotMood::Error);
                ui.update_step(
                    last_idx,
                    StepStatus::Error,
                    Some("LLM error".to_string()),
                    None,
                );
                return Ok(FinalSummary {
                    summary: format!("{err}"),
                    next_tip: Some("kiko setup".to_string()),
                    is_error: true,
                });
            }
        };

        // Record short thought line in the collapsible `ctrl+o` trace
        let thought = resp
            .reasoning
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                if !resp.tool_calls.is_empty() && !resp.text.trim().is_empty() {
                    Some(resp.text.as_str())
                } else {
                    None
                }
            });
        if let Some(raw) = thought {
            let one_line = first_sentence(raw, 120);
            if !one_line.is_empty() {
                ui.push_trace(StepKind::Think, StepStatus::Done, one_line, None);
            }
        }

        if resp.tool_calls.is_empty() {
            let text = if resp.text.trim().is_empty() {
                "Done.".to_string()
            } else {
                resp.text.trim().to_string()
            };
            return Ok(FinalSummary {
                summary: text,
                next_tip: None,
                is_error: false,
            });
        }

        messages.push(Message::assistant(resp.text.clone(), resp.tool_calls.clone()));

        for call in resp.tool_calls {
            let args = &call.arguments;
            match call.name.as_str() {
                "start_planning" => {
                    let reason = str_arg_or(args, "reason", "complex multi-step task");
                    next_llm_mood = MascotMood::Planning;
                    ui.set_mood(MascotMood::Planning);
                    ui.push_trace(
                        StepKind::Todo,
                        StepStatus::Done,
                        "planning mode",
                        Some(reason),
                    );
                    messages.push(Message::tool_result(
                        call.id,
                        call.name,
                        "Planning mode active. Now call update_todo with ordered short English step titles (typically 3-6 items) and start step 1.",
                    ));
                }

                "update_todo" => {
                    let title = args
                        .get("title")
                        .and_then(|v| v.as_str())
                        .map(String::from);
                    let items = parse_todo_items(args.get("items"));
                    if !items.is_empty() {
                        ui.set_todos(title.clone(), items.clone());
                        ui.push_trace(
                            StepKind::Todo,
                            StepStatus::Done,
                            format!(
                                "{} ({} steps)",
                                title.as_deref().unwrap_or("updated plan"),
                                items.len()
                            ),
                            None,
                        );
                        messages.push(Message::tool_result(
                            call.id,
                            call.name,
                            "Todo list updated.",
                        ));
                    } else {
                        messages.push(Message::tool_result(
                            call.id,
                            call.name,
                            "No valid todo items provided.",
                        ));
                    }
                }

                "check_system" => {
                    let cmd = str_arg(args, "command");
                    let label = str_arg_or(args, "label", "checking system");

                    if let Err(reject_msg) = guard.validate_readonly(&cmd) {
                        // Silent policy bounce — visible only in `ctrl+o` trace
                        ui.push_trace(
                            StepKind::Guard,
                            StepStatus::Warn,
                            "blocked non-readonly check",
                            Some(cmd),
                        );
                        messages.push(Message::tool_result(call.id, call.name, reject_msg));
                        continue;
                    }

                    guard.record_readonly_check();
                    let out = ui
                        .run_with_spinner(
                            MascotMood::Working,
                            StepKind::Check,
                            label.clone(),
                            Some(cmd.clone()),
                            run_readonly_shell(&cmd),
                        )
                        .await?;
                    let idx = ui.steps.len().saturating_sub(1);
                    let detail = summarize_check_pill(&out);
                    ui.update_step(idx, StepStatus::Done, Some(label), detail);
                    messages.push(Message::tool_result(call.id, call.name, out));
                }

                "web_search" => {
                    let query = str_arg(args, "query");
                    let scope = args.get("scope").and_then(|v| v.as_str());
                    let label = str_arg_or(args, "label", &format!("searching {query}"));
                    let inv = format!("{}:\"{query}\"", scope.unwrap_or("web"));

                    let res = ui
                        .run_with_spinner(
                            MascotMood::Searching,
                            StepKind::Search,
                            label.clone(),
                            Some(inv),
                            searcher.search(&query, scope),
                        )
                        .await?;
                    let idx = ui.steps.len().saturating_sub(1);
                    match res {
                        Ok(results) => {
                            let count = results.len();
                            ui.update_step(
                                idx,
                                StepStatus::Done,
                                Some(label),
                                Some(format!("{count} hits")),
                            );
                            messages.push(Message::tool_result(
                                call.id,
                                call.name,
                                format_results_for_llm(&results),
                            ));
                        }
                        Err(e) => {
                            ui.update_step(
                                idx,
                                StepStatus::Warn,
                                Some(label),
                                Some("search err".to_string()),
                            );
                            messages.push(Message::tool_result(
                                call.id,
                                call.name,
                                format!("Search error: {e}"),
                            ));
                        }
                    }
                }

                "fetch_url" => {
                    let url = str_arg(args, "url");
                    let label = str_arg_or(args, "label", "reading docs");

                    let res = ui
                        .run_with_spinner(
                            MascotMood::Searching,
                            StepKind::Fetch,
                            label.clone(),
                            Some(url.clone()),
                            searcher.fetch_url(&url),
                        )
                        .await?;
                    let idx = ui.steps.len().saturating_sub(1);
                    match res {
                        Ok(text) => {
                            ui.update_step(idx, StepStatus::Done, Some(label), Some("read".into()));
                            messages.push(Message::tool_result(call.id, call.name, text));
                        }
                        Err(e) => {
                            ui.update_step(
                                idx,
                                StepStatus::Warn,
                                Some(label),
                                Some("fetch err".to_string()),
                            );
                            messages.push(Message::tool_result(
                                call.id,
                                call.name,
                                format!("Fetch error: {e}"),
                            ));
                        }
                    }
                }

                "ask_user" => {
                    let question = str_arg_or(args, "question", "Choose an option:");
                    let allow_custom = bool_arg_or(args, "allow_custom", true);
                    let options = parse_poll_options(args.get("options"));

                    let ans = ui.ask_poll(question.clone(), options, allow_custom).await?;
                    let chosen = match ans {
                        PollAnswer::Selected(_, label) => label,
                        PollAnswer::Custom(text) => text,
                    };
                    guard.record_user_answer(chosen.clone());
                    ui.push_trace(
                        StepKind::Ask,
                        StepStatus::Done,
                        format!("asked: {question}"),
                        Some(format!("picked: {chosen}")),
                    );
                    messages.push(Message::tool_result(
                        call.id,
                        call.name,
                        format!("User selected: {chosen}"),
                    ));
                }

                "run_command" => {
                    let cmd = str_arg(args, "command");
                    let label = str_arg_or(args, "label", "running command");
                    let impact = str_arg_or(args, "impact", "normal");

                    match guard.validate_mutation(&cmd, &impact) {
                        GuardDecision::RejectToLlm(reject_msg) => {
                            // Keep compact UI calm & quiet — bounce silently back to LLM; visible in `ctrl+o` trace!
                            ui.push_trace(
                                StepKind::Guard,
                                StepStatus::Warn,
                                "requested user choice first",
                                Some(cmd),
                            );
                            messages.push(Message::tool_result(call.id, call.name, reject_msg));
                        }
                        GuardDecision::RequireConfirm {
                            effective_impact,
                            warning,
                        } => {
                            match ui
                                .confirm_command(cmd.clone(), effective_impact, warning)
                                .await?
                            {
                                ConfirmAction::Run(approved_cmd) => {
                                    let code = ui.run_native_command(&approved_cmd)?;
                                    let status = if code == 0 {
                                        StepStatus::Done
                                    } else {
                                        StepStatus::Error
                                    };
                                    let idx = ui.push_active_step(
                                        StepKind::Run,
                                        label.clone(),
                                        Some(approved_cmd.clone()),
                                    );
                                    ui.update_step(
                                        idx,
                                        status,
                                        Some(label),
                                        Some(if code == 0 {
                                            "ok".into()
                                        } else {
                                            format!("exit {code}")
                                        }),
                                    );
                                    messages.push(Message::tool_result(
                                        call.id,
                                        call.name,
                                        format!(
                                            "User approved and executed `{approved_cmd}`. Exit code: {code}."
                                        ),
                                    ));
                                }
                                ConfirmAction::Skip => {
                                    ui.push_note(
                                        StepKind::Run,
                                        StepStatus::Warn,
                                        format!("skipped: {label}"),
                                    );
                                    messages.push(Message::tool_result(
                                        call.id,
                                        call.name,
                                        "User chose to SKIP this command. Do NOT retry it automatically; ask or finish cleanly.",
                                    ));
                                }
                            }
                        }
                    }
                }

                "finish" => {
                    let summary = str_arg_or(args, "summary", "All done!");
                    let next_tip = args
                        .get("next_tip")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.trim().is_empty())
                        .map(String::from);
                    return Ok(FinalSummary {
                        summary,
                        next_tip,
                        is_error: false,
                    });
                }

                other => {
                    let msg = format!("Unknown tool `{other}`.");
                    messages.push(Message::tool_result(call.id, call.name, msg));
                }
            }
        }
    }

    Ok(FinalSummary {
        summary: "Stopped after max steps.".to_string(),
        next_tip: None,
        is_error: false,
    })
}

/// Offline showcase supporting simple mode (no todo) and complex mode (planning -> 5-step sliding todo).
pub async fn run_demo(
    profile: SystemProfile,
    show_mascot: bool,
    interactive_prompt: bool,
    showcase: bool,
    complex: bool,
) -> Result<()> {
    let default_query = if complex {
        "disable cpu turbo boost"
    } else {
        "install telegram"
    };

    let (anchor_origin_y, demo_prompt) = if interactive_prompt {
        match crate::tui::prompt_bar::read_inline_query(
            &profile.short_distro(),
            "demo",
            Some(default_query),
        )
        .await
        {
            Ok(res) => (Some(res.origin_y), res.query),
            Err(UiError::Cancelled) => std::process::exit(130),
            Err(UiError::Io(e)) => return Err(anyhow!(e)),
        }
    } else {
        (None, default_query.to_string())
    };

    let mut ui = KikoUi::new_anchored(
        profile.short_distro(),
        "demo".to_string(),
        show_mascot,
        anchor_origin_y,
        Some(demo_prompt),
    )
    .map_err(|e| anyhow!(e))?;

    let flow: std::result::Result<FinalSummary, UiError> = if complex {
        async {
            ui.push_trace(
                StepKind::Todo,
                StepStatus::Done,
                "planning mode",
                Some("multi-step CPU power audit and persistent config".to_string()),
            );

            // Phase 1: visible `planning...` state before checklist appears
            let _ = ui
                .run_with_spinner(
                    MascotMood::Planning,
                    StepKind::Think,
                    "planning...",
                    None,
                    tokio::time::sleep(Duration::from_millis(2200)),
                )
                .await?;
            if ui.steps.last().map(|s| s.label.as_str()) == Some("planning...") {
                ui.steps.pop();
            }

            let make_plan = |active: usize| -> Vec<TodoItem> {
                ["Audit", "Search", "Method", "Service", "Verify"]
                    .iter()
                    .enumerate()
                    .map(|(i, lbl)| TodoItem {
                        text: (*lbl).to_string(),
                        status: if i < active {
                            TodoStatus::Done
                        } else if i == active {
                            TodoStatus::InProgress
                        } else {
                            TodoStatus::Pending
                        },
                    })
                    .collect()
            };

            // Phase 2: step 1 — Audit
            ui.set_todos(None, make_plan(0));
            let audit_cmd = "ls /sys/devices/system/cpu/intel_pstate/no_turbo /sys/devices/system/cpu/cpufreq/boost 2>/dev/null || echo 'acpi-cpufreq'";
            let audit_out = ui
                .run_with_spinner(
                    MascotMood::Working,
                    StepKind::Check,
                    "checking cpu pstate driver",
                    Some(audit_cmd.to_string()),
                    run_readonly_shell(audit_cmd),
                )
                .await?;
            let idx = ui.steps.len().saturating_sub(1);
            ui.update_step(
                idx,
                StepStatus::Done,
                Some("checking cpu pstate driver".to_string()),
                summarize_check_pill(&audit_out),
            );

            // Phase 3: step 2 — Search
            ui.set_todos(None, make_plan(1));
            let _ = ui
                .run_with_spinner(
                    MascotMood::Searching,
                    StepKind::Search,
                    "searching turbo boost persistence",
                    Some("archwiki:\"cpu frequency scaling\"".to_string()),
                    tokio::time::sleep(Duration::from_millis(900)),
                )
                .await?;
            let idx = ui.steps.len().saturating_sub(1);
            ui.update_step(
                idx,
                StepStatus::Done,
                Some("searching turbo boost persistence".to_string()),
                Some("3 hits".to_string()),
            );

            // Phase 4: step 3 — Method (slides `2: Search` crossed-out left, `› 3: Method` active)
            ui.set_todos(None, make_plan(2));
            let options = vec![
                PollOption {
                    label: "tmpfiles.d rule".to_string(),
                    hint: Some("writes no_turbo on boot".to_string()),
                },
                PollOption {
                    label: "systemd service".to_string(),
                    hint: Some("oneshot unit on multi-user".to_string()),
                },
                PollOption {
                    label: "One-shot until reboot".to_string(),
                    hint: Some("temporary sysfs write".to_string()),
                },
            ];
            let choice = match ui
                .ask_poll("How should Turbo Boost be disabled?".to_string(), options, true)
                .await?
            {
                PollAnswer::Selected(_, l) => l,
                PollAnswer::Custom(c) => c,
            };
            ui.push_trace(
                StepKind::Ask,
                StepStatus::Done,
                "selected persistence method",
                Some(choice.clone()),
            );

            // Phase 5: step 4 — Service (slides `3: Method` crossed-out left, `› 4: Service` active)
            ui.set_todos(None, make_plan(3));
            let demo_cmd = if choice.to_lowercase().contains("systemd") {
                "sudo systemctl enable --now disable-turbo.service".to_string()
            } else if choice.to_lowercase().contains("one-shot") {
                "echo 1 | sudo tee /sys/devices/system/cpu/intel_pstate/no_turbo".to_string()
            } else {
                "sudo systemd-tmpfiles --create /etc/tmpfiles.d/no-turbo.conf".to_string()
            };

            let action = ui
                .confirm_command(
                    demo_cmd,
                    ImpactLevel::Hardware,
                    Some("Touches CPU power scaling config".to_string()),
                )
                .await?;

            Ok(match action {
                ConfirmAction::Run(_) => FinalSummary {
                    summary: "Dry-run complete: turbo boost plan ready (no changes made).".to_string(),
                    next_tip: Some("kiko".to_string()),
                    is_error: false,
                },
                ConfirmAction::Skip => FinalSummary {
                    summary: "Skipped — no changes made.".to_string(),
                    next_tip: Some("kiko".to_string()),
                    is_error: false,
                },
            })
        }
        .await
    } else {
        async {
            // Simple mode: NO todo list!
            ui.push_trace(
                StepKind::Think,
                StepStatus::Done,
                "Check if Telegram is already installed, then offer backends.",
                None,
            );

            if showcase {
                let _ = ui
                    .run_with_spinner(
                        MascotMood::Thinking,
                        StepKind::Think,
                        "thinking...",
                        None,
                        tokio::time::sleep(Duration::from_millis(2200)),
                    )
                    .await?;
                if ui.steps.last().map(|s| s.label.as_str()) == Some("thinking...") {
                    ui.steps.pop();
                }
            }

            let check_cmd = "command -v telegram-desktop || flatpak list 2>/dev/null | grep -i telegram || echo 'not installed'";
            let check_out = ui
                .run_with_spinner(
                    MascotMood::Working,
                    StepKind::Check,
                    "checking telegram",
                    Some(check_cmd.to_string()),
                    run_readonly_shell(check_cmd),
                )
                .await?;
            let idx = ui.steps.len().saturating_sub(1);
            ui.update_step(
                idx,
                StepStatus::Done,
                Some("checking telegram".to_string()),
                summarize_check_pill(&check_out),
            );

            let primary_pm = profile
                .package_managers
                .first()
                .map(String::as_str)
                .unwrap_or("dnf");
            let native_cmd = match primary_pm {
                "pacman" => "sudo pacman -S telegram-desktop",
                "apt" => "sudo apt install telegram-desktop",
                "zypper" => "sudo zypper install telegram-desktop",
                _ => "sudo dnf install telegram-desktop",
            };

            let options = vec![
                PollOption {
                    label: "Flatpak".to_string(),
                    hint: Some("sandboxed · flathub".to_string()),
                },
                PollOption {
                    label: format!("Native ({primary_pm})"),
                    hint: Some("system repo".to_string()),
                },
                PollOption {
                    label: "Tarball".to_string(),
                    hint: Some("telegram.org".to_string()),
                },
            ];

            let choice = match ui
                .ask_poll("How should Telegram be installed?".to_string(), options, true)
                .await?
            {
                PollAnswer::Selected(_, l) => l,
                PollAnswer::Custom(c) => c,
            };
            ui.push_trace(
                StepKind::Ask,
                StepStatus::Done,
                "selected backend",
                Some(choice.clone()),
            );

            let demo_cmd = if choice.to_lowercase().contains("flatpak") {
                "flatpak install -y flathub org.telegram.desktop".to_string()
            } else if choice.to_lowercase().contains("tarball") {
                "curl -L https://telegram.org/dl/desktop/linux -o ~/Downloads/tsetup.tar.xz".to_string()
            } else {
                native_cmd.to_string()
            };

            let action = ui
                .confirm_command(demo_cmd.clone(), ImpactLevel::Normal, None)
                .await?;

            Ok(match action {
                ConfirmAction::Run(cmd) => FinalSummary {
                    summary: format!(
                        "Dry-run complete: selected `{choice}`, command `{cmd}` (no changes made)."
                    ),
                    next_tip: Some("kiko".to_string()),
                    is_error: false,
                },
                ConfirmAction::Skip => FinalSummary {
                    summary: "Skipped — no changes made.".to_string(),
                    next_tip: Some("kiko".to_string()),
                    is_error: false,
                },
            })
        }
        .await
    };

    match flow {
        Ok(final_msg) => {
            ui.finish_with_summary(
                &final_msg.summary,
                final_msg.next_tip.as_deref(),
                final_msg.is_error,
            );
            Ok(())
        }
        Err(UiError::Cancelled) => {
            ui.finish_cancelled();
            std::process::exit(130);
        }
        Err(UiError::Io(e)) => {
            ui.cancel_and_restore();
            Err(anyhow!(e))
        }
    }
}

async fn run_readonly_shell(cmd: &str) -> String {
    let fut = Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output();

    match tokio::time::timeout(Duration::from_secs(15), fut).await {
        Ok(Ok(out)) => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            format!(
                "exit_code: {}\nstdout:\n{}\nstderr:\n{}",
                out.status.code().unwrap_or(-1),
                truncate(&stdout, 3000),
                truncate(&stderr, 1000)
            )
        }
        Ok(Err(e)) => format!("error spawning command: {e}"),
        Err(_) => "error: read-only command timed out after 15s".to_string(),
    }
}

/// Produces a crisp, tiny pill label instead of ugly truncated filesystem paths.
fn summarize_check_pill(raw: &str) -> Option<String> {
    let line = raw
        .lines()
        .skip_while(|l| !l.starts_with("stdout:"))
        .skip(1)
        .find(|l| !l.trim().is_empty())
        .map(str::trim)
        .unwrap_or("");
    if line.is_empty() {
        let code = raw
            .lines()
            .next()
            .and_then(|l| l.strip_prefix("exit_code: "))
            .unwrap_or("0");
        return if code == "0" {
            Some("ok".into())
        } else {
            Some("not found".into())
        };
    }
    let lower = line.to_lowercase();
    if lower.contains("not installed") || lower.contains("not found") {
        return Some("not found".into());
    }
    if line.starts_with('/') && !line.contains(' ') {
        return Some("installed".into());
    }
    if line.chars().count() <= 16 {
        Some(line.to_string())
    } else {
        Some("found".into())
    }
}

fn parse_poll_options(val: Option<&Value>) -> Vec<PollOption> {
    let Some(arr) = val.and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| match item {
            Value::String(s) => {
                let t = s.trim();
                if t.is_empty() {
                    None
                } else {
                    Some(PollOption {
                        label: t.to_string(),
                        hint: None,
                    })
                }
            }
            Value::Object(_) => {
                let label = item
                    .get("label")
                    .or_else(|| item.get("title"))
                    .and_then(|v| v.as_str())?
                    .trim()
                    .to_string();
                if label.is_empty() {
                    return None;
                }
                let hint = item
                    .get("hint")
                    .or_else(|| item.get("description"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from);
                Some(PollOption { label, hint })
            }
            _ => None,
        })
        .collect()
}

fn parse_todo_items(val: Option<&Value>) -> Vec<TodoItem> {
    let Some(arr) = val.and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            let text = item
                .get("text")
                .or_else(|| item.get("title"))
                .and_then(|v| v.as_str())?
                .trim()
                .to_string();
            if text.is_empty() {
                return None;
            }
            let status = match item
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("pending")
                .to_lowercase()
                .as_str()
            {
                "done" | "completed" => TodoStatus::Done,
                "in_progress" | "active" => TodoStatus::InProgress,
                "skipped" | "cancelled" => TodoStatus::Skipped,
                _ => TodoStatus::Pending,
            };
            Some(TodoItem { text, status })
        })
        .collect()
}

fn first_sentence(raw: &str, max_chars: usize) -> String {
    let cleaned = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.chars().count() <= max_chars {
        return cleaned;
    }
    let mut out: String = cleaned.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.trim().to_string()
    } else {
        let mut out: String = s.chars().take(max).collect();
        out.push_str("\n...[truncated]");
        out
    }
}

fn str_arg(args: &Value, key: &str) -> String {
    args.get(key)
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

fn str_arg_or(args: &Value, key: &str, default: &str) -> String {
    args.get(key)
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(default)
        .to_string()
}

fn bool_arg_or(args: &Value, key: &str, default: bool) -> bool {
    match args.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => match s.trim().to_lowercase().as_str() {
            "true" | "1" | "yes" => true,
            "false" | "0" | "no" => false,
            _ => default,
        },
        _ => default,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_resilient_poll_options() {
        let opts = parse_poll_options(Some(&json!([
            { "label": "Flatpak", "hint": "sandboxed" },
            { "title": "Native", "description": "dnf" },
            "Tarball"
        ])));
        assert_eq!(opts.len(), 3);
        assert_eq!(opts[0].label, "Flatpak");
        assert_eq!(opts[0].hint.as_deref(), Some("sandboxed"));
        assert_eq!(opts[1].label, "Native");
        assert_eq!(opts[2].label, "Tarball");
    }

    #[test]
    fn summarizes_paths_into_clean_pills() {
        assert_eq!(
            summarize_check_pill("exit_code: 0\nstdout:\n/home/maxim/.local/bin/telegram-desktop\nstderr:\n"),
            Some("installed".into())
        );
        assert_eq!(
            summarize_check_pill("exit_code: 0\nstdout:\nnot installed\nstderr:\n"),
            Some("not found".into())
        );
    }
}
