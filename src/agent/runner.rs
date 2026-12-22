use super::guard::{GuardDecision, ImpactLevel, PolicyGuard};
use super::prompt::{build_system_prompt, build_tools};
use super::trim;
use crate::config::Config;
use crate::llm::{LlmClient, Message};
use crate::log::SessionLog;
use crate::search::{format_results_for_llm, WebSearcher};
use crate::sysprobe::SystemProfile;
use crate::tui::mascot::MascotMood;
use crate::tui::{
    compact_fallback_title, measure_summary_overflow, truncate_summary_to_fit, ConfirmAction,
    ExitLogData, KikoUi, PollAnswer, PollOption, PollQuestion, StepKind, StepStatus, TodoItem,
    TodoStatus, UiError,
};
use anyhow::{anyhow, Result};
use serde_json::Value;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

const LOOP_GUARD_IDENTICAL_FAILS: usize = 5;
const RUNAWAY_SAFETY_CEILING: usize = 200;

#[derive(Default)]
struct SudoSession {
    keepalive: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for SudoSession {
    fn drop(&mut self) {
        if let Some(h) = self.keepalive.take() {
            h.abort();
        }
    }
}

impl SudoSession {
    fn start_keepalive(&mut self) {
        if self.keepalive.is_some() {
            return;
        }
        self.keepalive = Some(tokio::spawn(async {
            loop {
                tokio::time::sleep(Duration::from_secs(55)).await;
                let _ = Command::new("sudo")
                    .args(["-n", "-v"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .await;
            }
        }));
    }

    async fn ensure_authenticated(&mut self, ui: &mut KikoUi) -> std::result::Result<bool, UiError> {
        let already = Command::new("sudo")
            .args(["-n", "true"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await
            .map(|s| s.success())
            .unwrap_or(false);
        if already {
            self.start_keepalive();
            return Ok(true);
        }

        for attempt in 0..3 {
            let hint = if attempt == 0 {
                "cached once for this session via sudo -v · never saved"
            } else {
                "wrong password — try again (esc to skip)"
            };
            let Some(mut pw) = ui
                .prompt_text_backable(
                    "sudo password".to_string(),
                    "pass ›".to_string(),
                    String::new(),
                    true,
                    hint.to_string(),
                )
                .await?
            else {
                return Ok(false);
            };

            let mut child = match Command::new("sudo")
                .args(["-S", "-p", "", "-v"])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                Ok(c) => c,
                Err(_) => {
                    pw.clear();
                    return Ok(false);
                }
            };

            if let Some(mut stdin) = child.stdin.take() {
                let mut buf = pw.clone();
                buf.push('\n');
                let _ = stdin.write_all(buf.as_bytes()).await;
                let _ = stdin.shutdown().await;
                buf.clear();
            }
            pw.clear();

            let ok = child.wait().await.map(|s| s.success()).unwrap_or(false);
            if ok {
                self.start_keepalive();
                return Ok(true);
            }
        }

        ui.push_note(StepKind::Guard, StepStatus::Warn, "sudo auth failed");
        Ok(false)
    }
}

struct FinalSummary {
    summary: String,
    changes: Vec<String>,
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
    let mut session_log = SessionLog::start(&profile.short_distro(), &config.model, &prompt);
    let mut session_title = String::new();
    let mut title_set_by_llm = false;
    let mut sudo_session = SudoSession::default();
    let mut active_prompt = prompt.clone();
    let mut all_changes: Vec<String> = Vec::new();
    let mut last_summary = String::new();
    let mut last_is_error;

    let mut ui = KikoUi::new_anchored(
        profile.short_distro(),
        config.model.clone(),
        config.ui.show_mascot,
        anchor_origin_y,
        None,
    )
    .map_err(|e| anyhow!(e))?;
    ui.set_title_pending(true);
    ui.set_voice_config(config.voice.clone());

    loop {
        let outcome = run_loop(
            &mut ui,
            &llm,
            &searcher,
            &active_prompt,
            &system_prompt,
            &tools,
            &mut guard,
            &mut messages,
            &mut session_log,
            &mut session_title,
            &mut title_set_by_llm,
            &mut sudo_session,
        )
        .await;

        match outcome {
            Ok(final_msg) => {
                session_log.log_event("finish", &final_msg.summary);
                for c in &final_msg.changes {
                    session_log.log_event("change", c);
                    if !all_changes.iter().any(|x| x.eq_ignore_ascii_case(c)) {
                        all_changes.push(c.clone());
                    }
                }
                last_summary = final_msg.summary.clone();
                last_is_error = final_msg.is_error;

                match ui
                    .ask_followup(final_msg.summary, final_msg.next_tip, final_msg.is_error)
                    .await
                {
                    Ok(Some(followup)) => {
                        session_log.log_event("followup", &followup);
                        active_prompt = followup.clone();
                        messages.push(Message::user(followup.clone()));
                        guard.begin_followup(followup);
                        ui.set_todos(None, Vec::new());
                    }
                    Ok(None) | Err(UiError::Cancelled) => {
                        let done_steps = ui.done_step_count();
                        ui.finish_session_log(&ExitLogData {
                            title: &session_title,
                            summary: &last_summary,
                            changes: &all_changes,
                            executed: session_log.executed_commands(),
                            log_path: session_log.display_path(),
                            is_error: last_is_error,
                            cancelled: false,
                            done_steps,
                        });
                        return Ok(());
                    }
                    Err(UiError::Io(msg)) => {
                        ui.cancel_and_restore();
                        return Err(anyhow!(msg));
                    }
                }
            }
            Err(UiError::Cancelled) => {
                session_log.log_event("status", "cancelled by user");
                let done_steps = ui.done_step_count();
                let display_title = if session_title.is_empty() {
                    compact_fallback_title(&active_prompt, 28)
                } else {
                    session_title.clone()
                };
                ui.finish_session_log(&ExitLogData {
                    title: &display_title,
                    summary: &last_summary,
                    changes: &all_changes,
                    executed: session_log.executed_commands(),
                    log_path: session_log.display_path(),
                    is_error: false,
                    cancelled: true,
                    done_steps,
                });
                std::process::exit(130);
            }
            Err(UiError::Io(msg)) => {
                session_log.log_event("error", &msg);
                ui.cancel_and_restore();
                return Err(anyhow!(msg));
            }
        }
    }
}

fn overflow_feedback_message(
    retry: u8,
    over_lines: usize,
    over_chars: usize,
    max_lines: usize,
    wrap_w: usize,
    text: &str,
    via_finish_tool: bool,
) -> String {
    let tail = if via_finish_tool {
        format!(
            "Rewrite it shorter so it fits completely within {max_lines} lines and call `finish` again."
        )
    } else {
        format!(
            "Rewrite it shorter right now so it fits completely within {max_lines} lines, keeping only the key facts."
        )
    };
    format!(
        "OUTPUT_TOO_LONG (retry {retry}/2): Your response did not fit in the terminal window — {over_lines} lines ({over_chars} chars) overflowed (max: {max_lines} lines x {wrap_w} chars).\nYour text:\n{text}\n{tail}"
    )
}

#[allow(clippy::too_many_arguments)]
async fn run_loop(
    ui: &mut KikoUi,
    llm: &LlmClient,
    searcher: &WebSearcher,
    user_prompt: &str,
    system_prompt: &str,
    tools: &[crate::llm::ToolDef],
    guard: &mut PolicyGuard,
    messages: &mut Vec<Message>,
    session_log: &mut SessionLog,
    session_title: &mut String,
    title_set_by_llm: &mut bool,
    sudo_session: &mut SudoSession,
) -> std::result::Result<FinalSummary, UiError> {
    let mut next_llm_mood = MascotMood::Thinking;
    let mut last_fail_sig: Option<String> = None;
    let mut consecutive_same_fail = 0usize;
    let mut overflow_retries: u8 = 0;

    for step_idx in 0..RUNAWAY_SAFETY_CEILING {
        trim::compact_old_tool_messages(messages, 2, 450);
        let wait_label = if next_llm_mood == MascotMood::Planning {
            "planning..."
        } else {
            "thinking..."
        };
        let resp = ui
            .run_with_spinner(
                next_llm_mood,
                StepKind::Think,
                wait_label,
                None,
                llm.chat(system_prompt, messages, tools),
            )
            .await?;
        next_llm_mood = MascotMood::Thinking;

        let last_idx = ui.steps.len().saturating_sub(1);
        let resp = match resp {
            Ok(r) => {
                // Remove transient spinner placeholder; record concise reasoning in trace instead.
                if ui.steps.get(last_idx).map(|s| s.label.as_str()) == Some(wait_label) {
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
                    changes: Vec::new(),
                    next_tip: None,
                    is_error: true,
                });
            }
        };

        // Check for optional inline `[title: ...]` tag in text or reasoning
        let (clean_text, text_title) = extract_inline_title(&resp.text);
        let (clean_reasoning, reasoning_title) = resp
            .reasoning
            .as_deref()
            .map(extract_inline_title)
            .unwrap_or_default();
        if !*title_set_by_llm {
            if let Some(t) = text_title.or(reasoning_title) {
                apply_llm_title(&t, ui, session_log, session_title, title_set_by_llm);
            }
        }

        // Record short thought line in the collapsible `ctrl+o` trace and log file
        let thought = Some(clean_reasoning.as_str())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                if !resp.tool_calls.is_empty() && !clean_text.trim().is_empty() {
                    Some(clean_text.as_str())
                } else {
                    None
                }
            });
        if let Some(raw) = thought {
            let one_line = first_sentence(raw, 120);
            if !one_line.is_empty() {
                session_log.log_event("think", &one_line);
                ui.push_trace(StepKind::Think, StepStatus::Done, one_line, None);
            }
        }

        if resp.tool_calls.is_empty() {
            if step_idx == 0 && !*title_set_by_llm {
                let fb = compact_fallback_title(user_prompt, 28);
                apply_llm_title(&fb, ui, session_log, session_title, title_set_by_llm);
            }
            let text = if clean_text.trim().is_empty() {
                "Done.".to_string()
            } else {
                clean_text.trim().to_string()
            };
            let (wrap_w, max_lines) = ui.followup_text_capacity();
            let final_text = if let Some((over_lines, over_chars)) =
                measure_summary_overflow(&text, wrap_w, max_lines)
            {
                if overflow_retries < 2 {
                    overflow_retries += 1;
                    let note = format!(
                        "output too long (+{over_lines} lines, retry {overflow_retries}/2)"
                    );
                    session_log.log_event("overflow", &note);
                    ui.push_trace(StepKind::Think, StepStatus::Warn, note, None);
                    messages.push(Message::assistant(text.clone(), Vec::new()));
                    messages.push(Message::user(overflow_feedback_message(
                        overflow_retries,
                        over_lines,
                        over_chars,
                        max_lines,
                        wrap_w,
                        &text,
                        false,
                    )));
                    continue;
                }
                let clipped = truncate_summary_to_fit(&text, wrap_w, max_lines);
                session_log.log_event(
                    "truncate",
                    &format!("truncated after 2 retries (+{over_lines} lines, {over_chars} chars)"),
                );
                clipped
            } else {
                text
            };
            return Ok(FinalSummary {
                summary: final_text,
                changes: Vec::new(),
                next_tip: None,
                is_error: false,
            });
        }

        messages.push(Message::assistant(clean_text, resp.tool_calls.clone()));

        for call in resp.tool_calls {
            let args = &call.arguments;
            if !*title_set_by_llm && call.name != "update_todo" {
                if let Some(t) = args
                    .get("title")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    apply_llm_title(t, ui, session_log, session_title, title_set_by_llm);
                }
            }
            match call.name.as_str() {
                "start_planning" => {
                    let reason = str_arg_or(args, "reason", "complex multi-step task");
                    next_llm_mood = MascotMood::Planning;
                    ui.set_mood(MascotMood::Planning);
                    session_log.log_event("plan", &reason);
                    ui.push_trace(
                        StepKind::Todo,
                        StepStatus::Done,
                        "planning mode",
                        Some(reason),
                    );
                    messages.push(Message::tool_result(
                        call.id,
                        call.name,
                        "Planning mode active. Now call update_todo with ordered short 1-2 word English step titles (typically 3-6 items) and start step 1.",
                    ));
                }

                "update_todo" => {
                    let title = args
                        .get("title")
                        .and_then(|v| v.as_str())
                        .map(String::from);
                    let (items, notes) = parse_todo_items_with_notes(args.get("items"));
                    if !items.is_empty() {
                        ui.set_todos(title.clone(), items.clone());
                        let note = format!(
                            "{} ({} steps)",
                            title.as_deref().unwrap_or("updated plan"),
                            items.len()
                        );
                        session_log.log_event("todo", &note);
                        for (i, n) in notes.iter().enumerate() {
                            if let Some(detail) = n {
                                session_log.log_event(
                                    "todo_note",
                                    &format!("{}. {}: {detail}", i + 1, items[i].text),
                                );
                            }
                        }
                        ui.push_trace(StepKind::Todo, StepStatus::Done, note, None);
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
                        session_log.log_event("guard", &format!("blocked readonly check: {cmd}"));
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
                    session_log.log_event("check", &format!("{label} :: {cmd}"));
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
                    ui.update_step(idx, StepStatus::Done, Some(label.clone()), detail);
                    let trimmed =
                        trim::trim_shell_output(&out, &format!("{user_prompt} {label} {cmd}"), 2200);
                    messages.push(Message::tool_result(call.id, call.name, trimmed));
                }

                "web_search" => {
                    let query = str_arg(args, "query");
                    let scope = args.get("scope").and_then(|v| v.as_str());
                    let label = str_arg_or(args, "label", &format!("searching {query}"));
                    let inv = format!("{}:\"{query}\"", scope.unwrap_or("web"));
                    session_log.log_event("search", &format!("{label} :: {inv}"));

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
                            let formatted = trim::trim_search_results(
                                &format_results_for_llm(&results),
                                2000,
                            );
                            messages.push(Message::tool_result(call.id, call.name, formatted));
                        }
                        Err(e) => {
                            session_log.log_event("search_err", &e.to_string());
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
                    session_log.log_event("fetch", &format!("{label} :: {url}"));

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
                            ui.update_step(idx, StepStatus::Done, Some(label.clone()), Some("read".into()));
                            let trimmed = trim::trim_web_text(
                                &text,
                                &format!("{user_prompt} {label} {url}"),
                                2800,
                            );
                            messages.push(Message::tool_result(call.id, call.name, trimmed));
                        }
                        Err(e) => {
                            session_log.log_event("fetch_err", &e.to_string());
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
                    let questions = parse_poll_questions(args);
                    if questions.is_empty() {
                        messages.push(Message::tool_result(
                            call.id,
                            call.name,
                            "No valid questions or options provided.",
                        ));
                        continue;
                    }
                    let q_titles: Vec<String> =
                        questions.iter().map(|q| q.question.clone()).collect();
                    let answers = ui.ask_poll_batch(questions).await?;
                    if answers.len() == 1 {
                        let chosen = match &answers[0] {
                            PollAnswer::Selected(_, label) => label.clone(),
                            PollAnswer::Custom(text) => text.clone(),
                        };
                        guard.record_user_answer(chosen.clone());
                        session_log.log_event("ask", &format!("{} -> {chosen}", q_titles[0]));
                        ui.push_note(StepKind::Ask, StepStatus::Done, format!("chose {chosen}"));
                        messages.push(Message::tool_result(
                            call.id,
                            call.name,
                            format!("User selected: {chosen}"),
                        ));
                    } else {
                        let mut reply_lines = Vec::new();
                        let mut summary_parts = Vec::new();
                        for (i, ans) in answers.iter().enumerate() {
                            let chosen = match ans {
                                PollAnswer::Selected(_, label) => label.clone(),
                                PollAnswer::Custom(text) => text.clone(),
                            };
                            guard.record_user_answer(chosen.clone());
                            let qt = q_titles.get(i).map(String::as_str).unwrap_or("Question");
                            session_log.log_event("ask", &format!("{qt} -> {chosen}"));
                            reply_lines.push(format!("{}. {qt} -> {chosen}", i + 1));
                            summary_parts.push(chosen);
                        }
                        ui.push_note(
                            StepKind::Ask,
                            StepStatus::Done,
                            format!("chose {}", summary_parts.join(", ")),
                        );
                        messages.push(Message::tool_result(
                            call.id,
                            call.name,
                            format!("User answered:\n{}", reply_lines.join("\n")),
                        ));
                    }
                }

                "run_command" => {
                    let cmd = str_arg(args, "command");
                    let label = str_arg_or(args, "label", "running command");
                    let impact = str_arg_or(args, "impact", "normal");
                    let requires_sudo = bool_arg_or(args, "requires_sudo", false);

                    match guard.validate_mutation(&cmd, &impact) {
                        GuardDecision::RejectToLlm(reject_msg) => {
                            let sig = format!("reject:{cmd}");
                            if last_fail_sig.as_deref() == Some(sig.as_str()) {
                                consecutive_same_fail += 1;
                            } else {
                                last_fail_sig = Some(sig);
                                consecutive_same_fail = 1;
                            }
                            session_log.log_event("guard", &format!("requested choice before: {cmd}"));
                            // Keep compact UI calm & quiet — bounce silently back to LLM; visible in `ctrl+o` trace!
                            ui.push_trace(
                                StepKind::Guard,
                                StepStatus::Warn,
                                "requested user choice first",
                                Some(cmd),
                            );
                            messages.push(Message::tool_result(call.id, call.name, reject_msg));
                            if consecutive_same_fail >= LOOP_GUARD_IDENTICAL_FAILS {
                                return Ok(FinalSummary {
                                    summary: "Stopped repeating the same blocked command.".to_string(),
                                    changes: Vec::new(),
                                    next_tip: None,
                                    is_error: true,
                                });
                            }
                        }
                        GuardDecision::RequireConfirm {
                            effective_impact,
                            warning,
                        } => {
                            match ui
                                .confirm_command(
                                    cmd.clone(),
                                    effective_impact,
                                    Some(label.clone()),
                                    warning,
                                )
                                .await?
                            {
                                ConfirmAction::Run(approved_cmd) => {
                                    if needs_interactive_tty(&approved_cmd, requires_sudo) {
                                        let code = ui.run_native_command(&approved_cmd)?;
                                        session_log.record_command(&approved_cmd, code);
                                        let status = if code == 0 {
                                            last_fail_sig = None;
                                            consecutive_same_fail = 0;
                                            StepStatus::Done
                                        } else {
                                            let sig = format!("cmd:{approved_cmd}:{code}");
                                            if last_fail_sig.as_deref() == Some(sig.as_str()) {
                                                consecutive_same_fail += 1;
                                            } else {
                                                last_fail_sig = Some(sig);
                                                consecutive_same_fail = 1;
                                            }
                                            StepStatus::Error
                                        };
                                        ui.push_completed_step(
                                            StepKind::Run,
                                            status,
                                            label,
                                            Some(approved_cmd.clone()),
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
                                    } else {
                                        if command_uses_sudo(&approved_cmd, requires_sudo)
                                            && !sudo_session.ensure_authenticated(ui).await?
                                        {
                                            session_log.log_event(
                                                "skip",
                                                &format!("sudo auth cancelled :: {approved_cmd}"),
                                            );
                                            ui.push_note(
                                                StepKind::Run,
                                                StepStatus::Warn,
                                                "skipped: sudo auth cancelled",
                                            );
                                            messages.push(Message::tool_result(
                                                call.id,
                                                call.name,
                                                format!(
                                                    "User cancelled sudo authentication for `{approved_cmd}`. Do NOT retry without asking."
                                                ),
                                            ));
                                            continue;
                                        }
                                        let (code, out) = ui
                                            .run_with_spinner(
                                                MascotMood::Working,
                                                StepKind::Run,
                                                label.clone(),
                                                Some(approved_cmd.clone()),
                                                run_captured_command(&approved_cmd),
                                            )
                                            .await?;
                                        session_log.record_command(&approved_cmd, code);
                                        let idx = ui.steps.len().saturating_sub(1);
                                        let status = if code == 0 {
                                            last_fail_sig = None;
                                            consecutive_same_fail = 0;
                                            StepStatus::Done
                                        } else {
                                            let sig = format!("cmd:{approved_cmd}:{code}");
                                            if last_fail_sig.as_deref() == Some(sig.as_str()) {
                                                consecutive_same_fail += 1;
                                            } else {
                                                last_fail_sig = Some(sig);
                                                consecutive_same_fail = 1;
                                            }
                                            StepStatus::Error
                                        };
                                        ui.update_step(
                                            idx,
                                            status,
                                            Some(label.clone()),
                                            Some(if code == 0 {
                                                "ok".into()
                                            } else {
                                                format!("exit {code}")
                                            }),
                                        );
                                        let trimmed = trim::trim_shell_output(
                                            &out,
                                            &format!("{user_prompt} {label} {approved_cmd}"),
                                            2200,
                                        );
                                        messages.push(Message::tool_result(
                                            call.id,
                                            call.name,
                                            format!(
                                                "User approved and executed `{approved_cmd}`. Exit code: {code}.\n{trimmed}"
                                            ),
                                        ));
                                    }
                                    if consecutive_same_fail >= LOOP_GUARD_IDENTICAL_FAILS {
                                        return Ok(FinalSummary {
                                            summary: "Stopped after the same command failed repeatedly.".to_string(),
                                            changes: Vec::new(),
                                            next_tip: None,
                                            is_error: true,
                                        });
                                    }
                                }
                                ConfirmAction::Edit(feedback) => {
                                    session_log.log_event(
                                        "edit",
                                        &format!("{cmd} :: user requested: {feedback}"),
                                    );
                                    ui.push_note(
                                        StepKind::Run,
                                        StepStatus::Warn,
                                        format!("edited: {feedback}"),
                                    );
                                    messages.push(Message::tool_result(
                                        call.id,
                                        call.name,
                                        format!(
                                            "User clicked Edit on `{cmd}` and requested: {feedback}. \
                                             Adjust the command or approach accordingly and propose the revised command via run_command (or answer if no command is needed)."
                                        ),
                                    ));
                                }
                                ConfirmAction::Skip => {
                                    session_log.log_event("skip", &format!("{label} :: {cmd}"));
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
                    let changes = args
                        .get("changes")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|x| x.as_str().map(str::trim))
                                .filter(|s| !s.is_empty())
                                .map(String::from)
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    let next_tip = args
                        .get("next_tip")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.trim().is_empty())
                        .map(String::from);
                    let (wrap_w, max_lines) = ui.followup_text_capacity();
                    if let Some((over_lines, over_chars)) =
                        measure_summary_overflow(&summary, wrap_w, max_lines)
                    {
                        if overflow_retries < 2 {
                            overflow_retries += 1;
                            let note = format!(
                                "output too long (+{over_lines} lines, retry {overflow_retries}/2)"
                            );
                            session_log.log_event("overflow", &note);
                            ui.push_trace(StepKind::Think, StepStatus::Warn, note, None);
                            messages.push(Message::tool_result(
                                call.id,
                                call.name,
                                overflow_feedback_message(
                                    overflow_retries,
                                    over_lines,
                                    over_chars,
                                    max_lines,
                                    wrap_w,
                                    &summary,
                                    true,
                                ),
                            ));
                        } else {
                            let clipped = truncate_summary_to_fit(&summary, wrap_w, max_lines);
                            session_log.log_event(
                                "truncate",
                                &format!(
                                    "truncated after 2 retries (+{over_lines} lines, {over_chars} chars)"
                                ),
                            );
                            return Ok(FinalSummary {
                                summary: clipped,
                                changes,
                                next_tip,
                                is_error: false,
                            });
                        }
                    } else {
                        return Ok(FinalSummary {
                            summary,
                            changes,
                            next_tip,
                            is_error: false,
                        });
                    }
                }

                other => {
                    let msg = format!("Unknown tool `{other}`.");
                    messages.push(Message::tool_result(call.id, call.name, msg));
                }
            }
        }

        if step_idx == 0 && !*title_set_by_llm {
            let fb = compact_fallback_title(user_prompt, 28);
            apply_llm_title(&fb, ui, session_log, session_title, title_set_by_llm);
        }
    }

    Ok(FinalSummary {
        summary: "Stopped after reaching the safety step limit.".to_string(),
        changes: Vec::new(),
        next_tip: None,
        is_error: true,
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
            show_mascot,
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
        if showcase || complex {
            None
        } else {
            Some(demo_prompt.clone())
        },
    )
    .map_err(|e| anyhow!(e))?;
    if showcase || complex {
        ui.set_title_pending(true);
    }

    let flow: std::result::Result<FinalSummary, UiError> = if complex {
        async {
            // Phase 1: visible `planning...` state + scrambling title before checklist appears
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
            ui.set_session_title("disable turbo boost".to_string());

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

            // Phase 4: step 3 — Method (slides `2. Search` crossed-out left, `● 3. Method` active)
            ui.set_todos(None, make_plan(2));
            let answers = ui
                .ask_poll_batch(vec![
                    PollQuestion {
                        question: "How should Turbo Boost be disabled?".to_string(),
                        options: vec![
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
                        ],
                        allow_custom: true,
                        is_question: true,
                    },
                    PollQuestion {
                        question: "Apply immediately or only on next boot?".to_string(),
                        options: vec![
                            PollOption {
                                label: "Apply now".to_string(),
                                hint: Some("immediate + boot".to_string()),
                            },
                            PollOption {
                                label: "Next boot only".to_string(),
                                hint: Some("safer test".to_string()),
                            },
                        ],
                        allow_custom: false,
                        is_question: true,
                    },
                ])
                .await?;
            let choice = match &answers[0] {
                PollAnswer::Selected(_, l) => l.clone(),
                PollAnswer::Custom(c) => c.clone(),
            };
            ui.push_note(StepKind::Ask, StepStatus::Done, format!("chose {choice}"));

            // Phase 5: step 4 — Service (slides `3. Method` crossed-out left, `● 4. Service` active)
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
                    Some("enable turbo boost policy".to_string()),
                    None,
                )
                .await?;

            Ok(match action {
                ConfirmAction::Run(_) => FinalSummary {
                    summary: "Dry-run complete: turbo boost plan ready (no changes made).".to_string(),
                    changes: Vec::new(),
                    next_tip: Some("kiko".to_string()),
                    is_error: false,
                },
                ConfirmAction::Edit(fb) => FinalSummary {
                    summary: format!("Dry-run edit noted: {fb} (no changes made)."),
                    changes: Vec::new(),
                    next_tip: Some("kiko".to_string()),
                    is_error: false,
                },
                ConfirmAction::Skip => FinalSummary {
                    summary: "Skipped — no changes made.".to_string(),
                    changes: Vec::new(),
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
                ui.set_session_title(compact_fallback_title(&demo_prompt, 28));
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
            ui.push_note(StepKind::Ask, StepStatus::Done, format!("chose {choice}"));
            let _ = ui
                .run_with_spinner(
                    MascotMood::Thinking,
                    StepKind::Think,
                    "preparing command",
                    None,
                    tokio::time::sleep(Duration::from_millis(750)),
                )
                .await?;
            if ui.steps.last().map(|s| s.label.as_str()) == Some("preparing command") {
                ui.steps.pop();
            }

            let demo_cmd = if choice.to_lowercase().contains("flatpak") {
                "flatpak install -y flathub org.telegram.desktop".to_string()
            } else if choice.to_lowercase().contains("tarball") {
                "curl -L https://telegram.org/dl/desktop/linux -o ~/Downloads/tsetup.tar.xz".to_string()
            } else {
                native_cmd.to_string()
            };

            let action = ui
                .confirm_command(
                    demo_cmd.clone(),
                    ImpactLevel::Normal,
                    Some("install telegram".to_string()),
                    None,
                )
                .await?;

            Ok(match action {
                ConfirmAction::Run(cmd) => FinalSummary {
                    summary: format!(
                        "Dry-run complete: selected `{choice}`, command `{cmd}` (no changes made)."
                    ),
                    changes: Vec::new(),
                    next_tip: Some("kiko".to_string()),
                    is_error: false,
                },
                ConfirmAction::Edit(fb) => FinalSummary {
                    summary: format!("Dry-run edit noted: {fb} (no changes made)."),
                    changes: Vec::new(),
                    next_tip: Some("kiko".to_string()),
                    is_error: false,
                },
                ConfirmAction::Skip => FinalSummary {
                    summary: "Skipped — no changes made.".to_string(),
                    changes: Vec::new(),
                    next_tip: Some("kiko".to_string()),
                    is_error: false,
                },
            })
        }
        .await
    };

    match flow {
        Ok(final_msg) => {
            let _ = ui
                .ask_followup(final_msg.summary.clone(), final_msg.next_tip, final_msg.is_error)
                .await;
            let done_steps = ui.done_step_count();
            ui.finish_session_log(&ExitLogData {
                title: if complex {
                    "disable turbo boost"
                } else {
                    "install telegram"
                },
                summary: &final_msg.summary,
                changes: &final_msg.changes,
                executed: &[],
                log_path: "",
                is_error: final_msg.is_error,
                cancelled: false,
                done_steps,
            });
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

/// Returns true when a command invokes `sudo` (or the LLM set `requires_sudo`).
pub fn command_uses_sudo(cmd: &str, requires_sudo: bool) -> bool {
    if requires_sudo {
        return true;
    }
    let lower = cmd.to_lowercase();
    let padded = format!(" {lower} ");
    for pat in [" sudo ", "|sudo ", "| sudo ", ";sudo ", "&&sudo "] {
        if padded.contains(pat) {
            return true;
        }
    }
    false
}

/// Returns true only when a command genuinely needs a live interactive TTY (editors, ssh, htop,
/// or package managers missing non-interactive flags). Non-interactive `sudo` commands are
/// authenticated in-TUI via `SudoSession` and executed captured inside the card.
pub fn needs_interactive_tty(cmd: &str, _requires_sudo: bool) -> bool {
    let lower = cmd.to_lowercase();
    let padded = format!(" {lower} ");
    for seg in lower.split(&[';', '|', '\n'][..]) {
        for sub in seg.split("&&") {
            for part in sub.split("||") {
                let mut tokens = part.split_whitespace();
                let bin = loop {
                    let Some(tok) = tokens.next() else {
                        break "";
                    };
                    if tok == "sudo" || tok == "env" || (tok.contains('=') && !tok.starts_with('-')) {
                        if tok == "sudo" {
                            // skip short sudo flags like -E, -H, -n
                            while let Some(peek) = tokens.clone().next() {
                                if peek.starts_with('-') && peek != "--" {
                                    tokens.next();
                                } else {
                                    break;
                                }
                            }
                        }
                        continue;
                    }
                    break tok.rsplit('/').next().unwrap_or(tok);
                };
                if matches!(
                    bin,
                    "doas"
                        | "pkexec"
                        | "su"
                        | "passwd"
                        | "ssh"
                        | "vim"
                        | "nvim"
                        | "nano"
                        | "vi"
                        | "less"
                        | "man"
                        | "top"
                        | "htop"
                        | "btop"
                        | "fzf"
                ) {
                    return true;
                }
            }
        }
    }
    // Interactive package managers without non-interactive flags
    let has_yes = padded.contains(" -y ")
        || padded.contains(" --yes")
        || padded.contains(" --noconfirm")
        || padded.contains(" -y\n")
        || lower.ends_with(" -y")
        || lower.ends_with(" --noconfirm");
    if !has_yes {
        for pm in [" pacman -s", " dnf install", " dnf upgrade", " apt install", " apt-get install", " zypper in"] {
            if padded.contains(pm) {
                return true;
            }
        }
    }
    false
}

async fn run_captured_command(cmd: &str) -> (i32, String) {
    let fut = Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .env("DEBIAN_FRONTEND", "noninteractive")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output();

    match tokio::time::timeout(Duration::from_secs(300), fut).await {
        Ok(Ok(out)) => {
            let code = out.status.code().unwrap_or(-1);
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            let combined = format!(
                "exit_code: {code}\nstdout:\n{}\nstderr:\n{}",
                truncate(&stdout, 65536),
                truncate(&stderr, 16384)
            );
            (code, combined)
        }
        Ok(Err(e)) => (-1, format!("error spawning command: {e}")),
        Err(_) => (124, "error: command timed out after 300s".to_string()),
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
                truncate(&stdout, 65536),
                truncate(&stderr, 16384)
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
    if !line.chars().any(|c| c.is_alphanumeric()) {
        return Some("ok".into());
    }
    if line.chars().count() <= 16 {
        Some(line.to_string())
    } else {
        let non_empty = raw
            .lines()
            .skip_while(|l| !l.starts_with("stdout:"))
            .skip(1)
            .take_while(|l| !l.starts_with("stderr:"))
            .filter(|l| !l.trim().is_empty())
            .count();
        if non_empty > 1 {
            Some(format!("{non_empty} lines"))
        } else {
            Some("ok".into())
        }
    }
}

fn apply_llm_title(
    raw: &str,
    ui: &mut KikoUi,
    session_log: &mut SessionLog,
    session_title: &mut String,
    title_set_by_llm: &mut bool,
) {
    let cleaned = raw
        .replace('\n', " ")
        .trim()
        .trim_matches(|c: char| matches!(c, '"' | '\'' | '`'))
        .to_string();
    if cleaned.is_empty() {
        return;
    }
    *session_title = cleaned.clone();
    *title_set_by_llm = true;
    ui.set_session_title(cleaned.clone());
    session_log.log_event("title", &cleaned);
}

fn extract_inline_title(raw: &str) -> (String, Option<String>) {
    let lower = raw.to_lowercase();
    let Some(start) = lower.find("[title:") else {
        return (raw.to_string(), None);
    };
    let rest = &raw[start + "[title:".len()..];
    let Some(end_rel) = rest.find(']') else {
        return (raw.to_string(), None);
    };
    let title = rest[..end_rel].trim().to_string();
    let mut cleaned = String::with_capacity(raw.len());
    cleaned.push_str(&raw[..start]);
    cleaned.push_str(&rest[end_rel + 1..]);
    (
        cleaned.trim().to_string(),
        if title.is_empty() { None } else { Some(title) },
    )
}

fn parse_poll_questions(args: &Value) -> Vec<PollQuestion> {
    if let Some(arr) = args.get("questions").and_then(|v| v.as_array()) {
        let mut out = Vec::new();
        for item in arr {
            let question = item
                .get("question")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Choose an option:")
                .to_string();
            let options = parse_poll_options(item.get("options"));
            let allow_custom = bool_arg_or(item, "allow_custom", true);
            if !options.is_empty() || allow_custom {
                out.push(PollQuestion {
                    question,
                    options,
                    allow_custom,
                    is_question: true,
                });
            }
        }
        if !out.is_empty() {
            return out;
        }
    }

    let question = str_arg_or(args, "question", "Choose an option:");
    let allow_custom = bool_arg_or(args, "allow_custom", true);
    let options = parse_poll_options(args.get("options"));
    if options.is_empty() && !allow_custom {
        Vec::new()
    } else {
        vec![PollQuestion {
            question,
            options,
            allow_custom,
            is_question: true,
        }]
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

fn parse_todo_items_with_notes(val: Option<&Value>) -> (Vec<TodoItem>, Vec<Option<String>>) {
    let Some(arr) = val.and_then(|v| v.as_array()) else {
        return (Vec::new(), Vec::new());
    };
    let mut items = Vec::new();
    let mut notes = Vec::new();
    for item in arr {
        let Some(text) = item
            .get("text")
            .or_else(|| item.get("title"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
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
        let note = item
            .get("note")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        items.push(TodoItem {
            text: text.to_string(),
            status,
        });
        notes.push(note);
    }
    (items, notes)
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

    #[test]
    fn parses_batch_poll_questions_and_inline_title() {
        let qs = parse_poll_questions(&json!({
            "questions": [
                { "question": "Threshold?", "options": [{ "label": "80%" }, { "label": "85%" }], "allow_custom": true },
                { "question": "Method?", "options": [{ "label": "systemd" }], "allow_custom": false }
            ]
        }));
        assert_eq!(qs.len(), 2);
        assert_eq!(qs[0].question, "Threshold?");
        assert_eq!(qs[0].options.len(), 2);
        assert!(qs[0].allow_custom);
        assert!(!qs[1].allow_custom);

        let (clean, title) = extract_inline_title("[title: battery limit setup] Let's audit sysfs.");
        assert_eq!(title.as_deref(), Some("battery limit setup"));
        assert_eq!(clean, "Let's audit sysfs.");
    }

    #[test]
    fn classifies_interactive_vs_captured_commands() {
        assert!(!needs_interactive_tty("unzip -o mods.zip -d /tmp/out", false));
        assert!(!needs_interactive_tty("rm -rf /tmp/kiko-sandbox/old", false));
        assert!(!needs_interactive_tty("flatpak install -y flathub org.telegram.desktop", false));
        assert!(!needs_interactive_tty("sudo_var=1 echo ok", false));
        assert!(!command_uses_sudo("sudo_var=1 echo ok", false));
        assert!(!needs_interactive_tty("sudo dnf install -y htop", false));
        assert!(command_uses_sudo("sudo dnf install -y htop", false));
        assert!(!needs_interactive_tty("sudo flatpak install -y flathub com.discordapp.Discord", true));
        assert!(command_uses_sudo("sudo flatpak install -y flathub com.discordapp.Discord", true));
        assert!(!needs_interactive_tty("echo 1 | sudo tee /sys/devices/system/cpu/intel_pstate/no_turbo", false));
        assert!(command_uses_sudo("echo 1 | sudo tee /sys/devices/system/cpu/intel_pstate/no_turbo", false));
        assert!(needs_interactive_tty("pacman -S telegram-desktop", false));
        assert!(!needs_interactive_tty("pacman -S --noconfirm telegram-desktop", false));
        assert!(needs_interactive_tty("ssh user@host", false));
        assert!(needs_interactive_tty("vim /etc/fstab", false));
        assert!(!needs_interactive_tty("unzip -o foo.zip", true));
        assert!(command_uses_sudo("unzip -o foo.zip", true));
    }
}
