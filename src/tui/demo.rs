//! Offline interactive TUI demo (feature-gated under `tui`).

use crate::agent::format::compact_fallback_title;
use crate::agent::guard::ImpactLevel;
use crate::agent::runner::{run_readonly_shell, summarize_check_pill};
use crate::config::Config;
use crate::sysprobe::SystemProfile;
use crate::tui::mascot::MascotMood;
use crate::tui::{
    ConfirmAction, ExitLogData, KikoUi, PollAnswer, PollOption, PollQuestion, StepKind,
    StepStatus, TodoItem, TodoStatus, UiError,
};
use anyhow::{anyhow, Result};
use std::time::Duration;

struct FinalSummary {
    summary: String,
    changes: Vec<String>,
    next_tip: Option<String>,
    is_error: bool,
}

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
            Err(UiError::Cancelled) => return Ok(()),
            Err(UiError::Io(e)) => return Err(anyhow!(e)),
        }
    } else {
        (None, default_query.to_string())
    };

    let mut ui = KikoUi::new_anchored(
        profile.short_distro(),
        "demo".to_string(),
        show_mascot,
        Config::load().ok().flatten().map(|c| c.ui.theme).unwrap_or_default(),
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
            ui.push_trace_with_output(
                StepKind::Todo,
                StepStatus::Done,
                "5 steps",
                Some("multi-step turbo boost change".to_string()),
                Some("● 1. Audit — inspect sysfs driver\n○ 2. Search — verify persistence\n○ 3. Method — pick backend\n○ 4. Service — propose config\n○ 5. Verify — check result".to_string()),
            );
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
            ui.update_step_with_output(
                idx,
                StepStatus::Done,
                Some("checking cpu pstate driver".to_string()),
                summarize_check_pill(&audit_out),
                Some(audit_out),
            );

            // Phase 3: step 2 — Search & Read
            ui.set_todos(None, make_plan(1));
            let _ = ui
                .run_with_spinner(
                    MascotMood::Searching,
                    StepKind::Search,
                    "searching turbo boost persistence",
                    Some("archwiki:\"cpu frequency scaling\"".to_string()),
                    tokio::time::sleep(Duration::from_millis(1200)),
                )
                .await?;
            let idx = ui.steps.len().saturating_sub(1);
            ui.update_step_with_output(
                idx,
                StepStatus::Done,
                Some("searching turbo boost persistence".to_string()),
                Some("archwiki · 3".to_string()),
                Some("1. CPU frequency scaling (ArchWiki)\n   URL: https://wiki.archlinux.org/title/CPU_frequency_scaling\n   Disable intel_pstate turbo via /sys/devices/system/cpu/intel_pstate/no_turbo.".to_string()),
            );
            let _ = ui
                .run_with_spinner(
                    MascotMood::Reading,
                    StepKind::Fetch,
                    "reading archwiki scaling docs",
                    Some("https://wiki.archlinux.org/title/CPU_frequency_scaling".to_string()),
                    tokio::time::sleep(Duration::from_millis(1000)),
                )
                .await?;
            let idx = ui.steps.len().saturating_sub(1);
            ui.update_step_with_output(
                idx,
                StepStatus::Done,
                Some("reading archwiki scaling docs".to_string()),
                Some("read".to_string()),
                Some("Write 1 to /sys/devices/system/cpu/intel_pstate/no_turbo using systemd-tmpfiles or a oneshot service.".to_string()),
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
            ui.set_todos(None, Vec::new());
            let _ = ui
                .ask_followup(final_msg.summary.clone(), final_msg.next_tip, final_msg.is_error, None)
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
                session_id: "kdemo001",
                is_error: final_msg.is_error,
                cancelled: false,
                done_steps,
            });
            Ok(())
        }
        Err(UiError::Cancelled) => {
            ui.finish_cancelled();
            Ok(())
        }
        Err(UiError::Io(e)) => {
            ui.cancel_and_restore();
            Err(anyhow!(e))
        }
    }
}

