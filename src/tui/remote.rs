//! Thin TUI client renderer that drives `KikoUi` strictly from `kiko-server` events
//! (`ServerMessage::Event`) and forwards interactive approvals back via `RespondInteraction`.

use crate::agent::sink::{dto_to_diff_lines, dto_to_impact, dto_to_swarm_board};
use crate::client::KikoClient;
use crate::config::{AgentProfile, VoiceConfig};
use crate::tui::local_sink::{map_kind, map_mood, map_status, map_todo_status};
use crate::tui::{
    ConfirmAction, ExitLogData, KikoUi, PollAnswer, PollOption, PollQuestion, StepEntry, TodoItem,
    UiError,
};
use anyhow::Result;
use crossterm::event::KeyEventKind;
use kiko_protocol::{
    ClientMethod, InteractionPrompt, InteractionReply, PollAnswerDto, ServerMessage, SessionEvent,
    SessionStateSnapshot,
};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn apply_event_to_ui(ui: &mut KikoUi, ev: &SessionEvent) {
    match ev {
        SessionEvent::SessionStarted {
            profile,
            sub_mode,
            model,
            title,
            title_pending,
            pipe_lines,
            ..
        } => {
            ui.set_profile_badge(AgentProfile::from_cli_str(profile).unwrap_or(AgentProfile::Assistant), sub_mode);
            ui.set_model_tag(model.clone());
            ui.set_pipe_badge(*pipe_lines);
            ui.set_title_pending(*title_pending);
            if let Some(t) = title {
                ui.set_session_title(t.clone());
            }
        }
        SessionEvent::SessionTitleUpdated { title, pending } => {
            ui.set_title_pending(*pending);
            if let Some(t) = title {
                ui.set_session_title(t.clone());
            }
        }
        SessionEvent::MoodChanged { mood } => {
            ui.set_mood(map_mood(*mood));
        }
        SessionEvent::StepPushed {
            index,
            kind,
            label,
            detail,
            invocation,
            status,
            output,
        } => {
            let entry = StepEntry {
                kind: map_kind(*kind),
                status: map_status(*status),
                label: label.clone(),
                detail: detail.clone(),
                invocation: invocation.clone(),
                full_output: output.clone(),
                started_at: Instant::now(),
                elapsed_ms: if *status == kiko_protocol::StepStatusDto::Active {
                    None
                } else {
                    Some(0)
                },
            };
            if *index < ui.steps.len() {
                ui.steps[*index] = entry;
            } else {
                ui.steps.push(entry);
            }
        }
        SessionEvent::StepUpdated {
            index,
            status,
            label,
            detail,
            output,
        } => {
            ui.update_step_with_output(
                *index,
                map_status(*status),
                label.clone(),
                detail.clone(),
                output.clone(),
            );
        }
        SessionEvent::StepDetailSet { index, detail } => {
            if let Some(step) = ui.steps.get_mut(*index) {
                step.detail = Some(detail.clone());
            }
        }
        SessionEvent::StepPopped { expected_label } => match expected_label {
            Some(lbl) => {
                if ui.steps.last().is_some_and(|s| s.label == *lbl) {
                    ui.steps.pop();
                }
            }
            None => {
                ui.steps.pop();
            }
        },
        SessionEvent::NotePushed {
            kind,
            status,
            label,
        } => {
            ui.push_note(map_kind(*kind), map_status(*status), label.clone());
        }
        SessionEvent::TracePushed {
            kind,
            status,
            label,
            detail,
            output,
        } => {
            ui.push_trace_with_output(
                map_kind(*kind),
                map_status(*status),
                label.clone(),
                detail.clone(),
                output.clone(),
            );
        }
        SessionEvent::TodosUpdated { title, items } => {
            let mapped = items
                .iter()
                .map(|t| TodoItem {
                    text: t.text.clone(),
                    status: map_todo_status(t.status),
                })
                .collect();
            ui.set_todos(title.clone(), mapped);
        }
        SessionEvent::SwarmBoardUpdated { board } => {
            ui.set_swarm_board(Some(Arc::new(Mutex::new(dto_to_swarm_board(board)))));
        }
        SessionEvent::ChatHistoryUpdated { turns, interrupted } => {
            ui.set_chat_history(turns.clone(), *interrupted);
        }
        SessionEvent::InteractionRequested { .. }
        | SessionEvent::InteractionResolved { .. }
        | SessionEvent::SessionFinished { .. }
        | SessionEvent::SessionCancelled { .. } => {}
    }
}

fn replay_snapshot(ui: &mut KikoUi, snap: &SessionStateSnapshot) {
    ui.set_profile_badge(AgentProfile::from_cli_str(&snap.profile).unwrap_or(AgentProfile::Assistant), &snap.sub_mode);
    ui.set_model_tag(snap.model.clone());
    ui.set_pipe_badge(snap.pipe_lines);
    ui.set_title_pending(snap.title_pending);
    if let Some(ref t) = snap.title {
        ui.set_session_title(t.clone());
    }
    ui.set_mood(map_mood(snap.mood));
    ui.set_chat_history(snap.turns.clone(), snap.interrupted);
    ui.steps.clear();
    for s in &snap.steps {
        ui.steps.push(StepEntry {
            kind: map_kind(s.kind),
            status: map_status(s.status),
            label: s.label.clone(),
            detail: s.detail.clone(),
            invocation: s.invocation.clone(),
            full_output: s.output.clone(),
            started_at: Instant::now(),
            elapsed_ms: Some(0),
        });
    }
    if !snap.todos.is_empty() {
        ui.set_todos(
            snap.todo_title.clone(),
            snap.todos
                .iter()
                .map(|t| TodoItem {
                    text: t.text.clone(),
                    status: map_todo_status(t.status),
                })
                .collect(),
        );
    }
    if let Some(ref b) = snap.swarm_board {
        ui.set_swarm_board(Some(Arc::new(Mutex::new(dto_to_swarm_board(b)))));
    }
}

async fn handle_interaction(
    ui: &mut KikoUi,
    prompt: InteractionPrompt,
) -> InteractionReply {
    match prompt {
        InteractionPrompt::ConfirmCommand {
            command,
            impact,
            explanation,
            risk_reason,
        } => match ui
            .confirm_command(command, dto_to_impact(impact), explanation, risk_reason)
            .await
        {
            Ok(ConfirmAction::Run(v)) => InteractionReply::ConfirmRun { value: v },
            Ok(ConfirmAction::Edit(f)) => InteractionReply::ConfirmEdit { feedback: f },
            Ok(ConfirmAction::Skip) => InteractionReply::ConfirmSkip,
            Err(UiError::Cancelled) | Err(UiError::Io(_)) => InteractionReply::Cancelled,
        },
        InteractionPrompt::ConfirmDiff {
            path,
            explanation,
            impact,
            diff_lines,
            added,
            removed,
        } => match ui
            .confirm_diff(
                path,
                explanation,
                dto_to_impact(impact),
                dto_to_diff_lines(&diff_lines),
                added,
                removed,
            )
            .await
        {
            Ok(ConfirmAction::Run(v)) => InteractionReply::ConfirmRun { value: v },
            Ok(ConfirmAction::Edit(f)) => InteractionReply::ConfirmEdit { feedback: f },
            Ok(ConfirmAction::Skip) => InteractionReply::ConfirmSkip,
            Err(UiError::Cancelled) | Err(UiError::Io(_)) => InteractionReply::Cancelled,
        },
        InteractionPrompt::PollBatch { questions } => {
            let qs = questions
                .into_iter()
                .map(|q| PollQuestion {
                    question: q.question,
                    options: q
                        .options
                        .into_iter()
                        .map(|o| PollOption {
                            label: o.label,
                            hint: o.hint,
                        })
                        .collect(),
                    allow_custom: q.allow_custom,
                    is_question: q.is_question,
                })
                .collect();
            match ui.ask_poll_batch(qs).await {
                Ok(ans) => InteractionReply::PollAnswers {
                    answers: ans
                        .into_iter()
                        .map(|a| match a {
                            PollAnswer::Selected(i, l) => {
                                PollAnswerDto::Selected { index: i, label: l }
                            }
                            PollAnswer::Custom(t) => PollAnswerDto::Custom { text: t },
                        })
                        .collect(),
                },
                Err(_) => InteractionReply::Cancelled,
            }
        }
        InteractionPrompt::TextInput {
            title,
            prompt,
            default_value,
            secret,
            hint,
        } => match ui
            .prompt_text_backable(title, prompt, default_value, secret, hint)
            .await
        {
            Ok(Some(text)) => InteractionReply::TextSubmitted { text },
            Ok(None) => InteractionReply::ConfirmSkip,
            Err(_) => InteractionReply::Cancelled,
        },
        InteractionPrompt::FollowUp {
            summary,
            next_tip,
            is_error,
        } => match ui.ask_followup(summary, next_tip, is_error).await {
            Ok(Some(q)) => InteractionReply::FollowUpQuery { query: q },
            Ok(None) => InteractionReply::FollowUpExit,
            Err(_) => InteractionReply::Cancelled,
        },
        InteractionPrompt::NativeCommand { command } => match ui.run_native_command(&command) {
            Ok(code) => InteractionReply::NativeCommandDone { exit_code: code },
            Err(_) => InteractionReply::NativeCommandDone { exit_code: 1 },
        },
    }
}

/// Runs a live thin-client TUI attached to a `kiko-server` session.
/// Returns `Ok(true)` if cancelled by the user (`Ctrl+C`).
pub async fn run_remote_session(
    mut client: KikoClient,
    session_id: String,
    distro: String,
    model: String,
    show_mascot: bool,
    voice_cfg: VoiceConfig,
    anchor_origin_y: Option<u16>,
    initial_snapshot: Option<SessionStateSnapshot>,
) -> Result<bool> {
    let mut ui = KikoUi::new_anchored(distro, model, show_mascot, anchor_origin_y, None)
        .map_err(|e| anyhow::anyhow!(e))?;
    ui.set_voice_config(voice_cfg);

    let mut pending_ix: Option<(String, InteractionPrompt)> = None;
    if let Some(ref snap) = initial_snapshot {
        replay_snapshot(&mut ui, snap);
        if let Some(ref ix) = snap.pending_interaction {
            pending_ix = Some((ix.request_id.clone(), ix.prompt.clone()));
        }
        if let Some(ref log) = snap.exit_log {
            ui.finish_session_log(&ExitLogData {
                title: &log.query_title,
                summary: &log.summary,
                changes: &log.changes,
                executed: &log.executed,
                log_path: &log.log_path,
                session_id: &log.session_id,
                is_error: log.is_error,
                cancelled: log.cancelled,
                done_steps: log.done_steps,
            });
            return Ok(log.cancelled);
        }
    }

    let _ = ui.render();
    let mut ticker = tokio::time::interval(Duration::from_millis(65));
    let mut cancel_sent = false;
    let mut cancel_deadline: Option<Instant> = None;

    loop {
        if let Some((req_id, prompt)) = pending_ix.take() {
            let reply = handle_interaction(&mut ui, prompt).await;
            let is_cancel = matches!(reply, InteractionReply::Cancelled);
            client.send_fire_and_forget(ClientMethod::RespondInteraction {
                session_id: session_id.clone(),
                request_id: req_id,
                reply,
            });
            if is_cancel && !cancel_sent {
                cancel_sent = true;
                cancel_deadline = Some(Instant::now() + Duration::from_secs(2));
                client.send_fire_and_forget(ClientMethod::CancelSession {
                    session_id: session_id.clone(),
                });
            }
            let _ = ui.render();
            continue;
        }

        // Drain queued server events immediately before polling local keys.
        let mut disconnected = false;
        while let Ok(msg) = client.events_rx.try_recv() {
            if let ServerMessage::Event {
                session_id: ev_sid,
                event,
                ..
            } = msg
            {
                if ev_sid != session_id && !ev_sid.is_empty() {
                    continue;
                }
                match event {
                    SessionEvent::InteractionRequested { request_id, prompt } => {
                        pending_ix = Some((request_id, prompt));
                        break;
                    }
                    SessionEvent::SessionFinished { exit_log } => {
                        ui.finish_session_log(&ExitLogData {
                            title: &exit_log.query_title,
                            summary: &exit_log.summary,
                            changes: &exit_log.changes,
                            executed: &exit_log.executed,
                            log_path: &exit_log.log_path,
                            session_id: &exit_log.session_id,
                            is_error: exit_log.is_error,
                            cancelled: exit_log.cancelled,
                            done_steps: exit_log.done_steps,
                        });
                        return Ok(exit_log.cancelled);
                    }
                    SessionEvent::SessionCancelled { .. } => {
                        ui.finish_cancelled();
                        return Ok(true);
                    }
                    other => apply_event_to_ui(&mut ui, &other),
                }
            }
        }
        if pending_ix.is_some() {
            continue;
        }

        if let Some(deadline) = cancel_deadline {
            if Instant::now() >= deadline {
                ui.finish_cancelled();
                return Ok(true);
            }
        }

        if let Err(UiError::Cancelled) = ui.poll_trace_events() {
            if !cancel_sent {
                cancel_sent = true;
                cancel_deadline = Some(Instant::now() + Duration::from_secs(2));
                client.send_fire_and_forget(ClientMethod::CancelSession {
                    session_id: session_id.clone(),
                });
            }
        }
        let _ = KeyEventKind::Press; // keep import explicit for future key handlers

        tokio::select! {
            maybe = client.events_rx.recv() => {
                match maybe {
                    Some(ServerMessage::Event { session_id: ev_sid, event, .. }) => {
                        if ev_sid == session_id || ev_sid.is_empty() {
                            match event {
                                SessionEvent::InteractionRequested { request_id, prompt } => {
                                    pending_ix = Some((request_id, prompt));
                                }
                                SessionEvent::SessionFinished { exit_log } => {
                                    ui.finish_session_log(&ExitLogData {
                                        title: &exit_log.query_title,
                                        summary: &exit_log.summary,
                                        changes: &exit_log.changes,
                                        executed: &exit_log.executed,
                                        log_path: &exit_log.log_path,
                                        session_id: &exit_log.session_id,
                                        is_error: exit_log.is_error,
                                        cancelled: exit_log.cancelled,
                                        done_steps: exit_log.done_steps,
                                    });
                                    return Ok(exit_log.cancelled);
                                }
                                SessionEvent::SessionCancelled { .. } => {
                                    ui.finish_cancelled();
                                    return Ok(true);
                                }
                                other => apply_event_to_ui(&mut ui, &other),
                            }
                        }
                    }
                    Some(_) => {}
                    None => {
                        disconnected = true;
                    }
                }
            }
            _ = ticker.tick() => {
                ui.advance_tick();
                let _ = ui.render();
            }
        }

        if disconnected {
            ui.cancel_and_restore();
            return Err(anyhow::anyhow!("Disconnected from kiko-server"));
        }
    }
}
