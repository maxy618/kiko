//! `SessionSink` adapter backed directly by a local `KikoUi` (used for `--local` fallback).

use crate::agent::guard::ImpactLevel;
use crate::agent::sink::{
    ConfirmAction, ExitLogData, MascotMood, PollAnswer, PollQuestion, SessionSink, SinkError,
    SinkResult, StepKind, StepStatus, TodoItem,
};
use crate::config::{AgentProfile, VoiceConfig};
use crate::swarm::{SwarmBoard, SwarmControlHandle};
use crate::tui::mascot::MascotMood as UiMood;
use crate::tui::{
    ConfirmAction as UiConfirmAction, ExitLogData as UiExitLogData, KikoUi,
    PollAnswer as UiPollAnswer, PollOption as UiPollOption, PollQuestion as UiPollQuestion,
    StepKind as UiStepKind, StepStatus as UiStepStatus, TodoItem as UiTodoItem,
    TodoStatus as UiTodoStatus, UiError,
};
use crate::undo::DiffLine;
use std::future::Future;
use std::sync::{Arc, Mutex};

pub(crate) fn map_mood(m: MascotMood) -> UiMood {
    match m {
        MascotMood::Idle | MascotMood::Waiting => UiMood::Idle,
        MascotMood::Thinking => UiMood::Thinking,
        MascotMood::Searching => UiMood::Searching,
        MascotMood::Planning => UiMood::Planning,
        MascotMood::Reading => UiMood::Reading,
        MascotMood::Working => UiMood::Working,
        MascotMood::Editing => UiMood::Editing,
        MascotMood::Testing => UiMood::Testing,
        MascotMood::Swarm => UiMood::Swarm,
        MascotMood::Happy => UiMood::Success,
        MascotMood::Error => UiMood::Error,
    }
}

pub(crate) fn map_kind(k: StepKind) -> UiStepKind {
    match k {
        StepKind::Think => UiStepKind::Think,
        StepKind::Check => UiStepKind::Check,
        StepKind::Search => UiStepKind::Search,
        StepKind::Fetch => UiStepKind::Fetch,
        StepKind::Ask => UiStepKind::Ask,
        StepKind::Run => UiStepKind::Run,
        StepKind::Edit => UiStepKind::Edit,
        StepKind::Memory => UiStepKind::Memory,
        StepKind::Todo => UiStepKind::Todo,
        StepKind::Guard => UiStepKind::Guard,
    }
}

pub(crate) fn map_status(s: StepStatus) -> UiStepStatus {
    match s {
        StepStatus::Active => UiStepStatus::Active,
        StepStatus::Done => UiStepStatus::Done,
        StepStatus::Warn => UiStepStatus::Warn,
        StepStatus::Error => UiStepStatus::Error,
    }
}

pub(crate) fn map_todo_status(s: crate::agent::sink::TodoStatus) -> UiTodoStatus {
    match s {
        crate::agent::sink::TodoStatus::Pending => UiTodoStatus::Pending,
        crate::agent::sink::TodoStatus::InProgress => UiTodoStatus::InProgress,
        crate::agent::sink::TodoStatus::Done => UiTodoStatus::Done,
        crate::agent::sink::TodoStatus::Skipped => UiTodoStatus::Skipped,
    }
}

pub(crate) fn map_err(e: UiError) -> SinkError {
    match e {
        UiError::Cancelled => SinkError::Cancelled,
        UiError::Io(ioe) => SinkError::Io(ioe.to_string()),
    }
}

pub struct LocalTuiSink {
    pub ui: KikoUi,
}

impl LocalTuiSink {
    pub fn new(ui: KikoUi) -> Self {
        Self { ui }
    }
}

impl SessionSink for LocalTuiSink {
    fn step_count(&self) -> usize {
        self.ui.steps.len()
    }
    fn done_step_count(&self) -> usize {
        self.ui.done_step_count()
    }
    fn set_voice_config(&mut self, cfg: VoiceConfig) {
        self.ui.set_voice_config(cfg);
    }
    fn set_profile_badge(&mut self, profile: AgentProfile, sub_mode: &str) {
        self.ui.set_profile_badge(profile, sub_mode);
    }
    fn set_pipe_badge(&mut self, lines: Option<usize>) {
        self.ui.set_pipe_badge(lines);
    }
    fn set_swarm_board(&mut self, board: Option<Arc<Mutex<SwarmBoard>>>) {
        self.ui.set_swarm_board(board);
    }
    fn set_swarm_handle(&mut self, handle: Option<SwarmControlHandle>) {
        self.ui.set_swarm_handle(handle);
    }
    fn set_chat_history(&mut self, turns: Vec<kiko_protocol::ChatTurnDto>, interrupted: bool) {
        self.ui.set_chat_history(turns, interrupted);
    }
    fn set_title_pending(&mut self, pending: bool) {
        self.ui.set_title_pending(pending);
    }
    fn set_session_title(&mut self, title: String) {
        self.ui.set_session_title(title);
    }
    fn set_mood(&mut self, mood: MascotMood) {
        self.ui.set_mood(map_mood(mood));
    }
    fn set_todos(&mut self, title: Option<String>, items: Vec<TodoItem>) {
        let mapped = items
            .into_iter()
            .map(|t| UiTodoItem {
                text: t.text,
                status: map_todo_status(t.status),
            })
            .collect();
        self.ui.set_todos(title, mapped);
    }
    fn push_active_step(
        &mut self,
        kind: StepKind,
        label: impl Into<String>,
        invocation: Option<String>,
    ) -> usize {
        self.ui.push_active_step(map_kind(kind), label, invocation)
    }
    fn push_completed_step(
        &mut self,
        kind: StepKind,
        status: StepStatus,
        label: impl Into<String>,
        invocation: Option<String>,
        detail: Option<String>,
    ) {
        self.ui
            .push_completed_step(map_kind(kind), map_status(status), label, invocation, detail);
    }
    fn push_completed_step_with_output(
        &mut self,
        kind: StepKind,
        status: StepStatus,
        label: impl Into<String>,
        invocation: Option<String>,
        detail: Option<String>,
        full_output: Option<String>,
    ) {
        self.ui.push_completed_step_with_output(
            map_kind(kind),
            map_status(status),
            label,
            invocation,
            detail,
            full_output,
        );
    }
    fn update_step(
        &mut self,
        idx: usize,
        status: StepStatus,
        label: Option<String>,
        detail: Option<String>,
    ) {
        self.ui.update_step(idx, map_status(status), label, detail);
    }
    fn update_step_with_output(
        &mut self,
        idx: usize,
        status: StepStatus,
        label: Option<String>,
        detail: Option<String>,
        full_output: Option<String>,
    ) {
        self.ui
            .update_step_with_output(idx, map_status(status), label, detail, full_output);
    }
    fn set_step_detail(&mut self, index: usize, detail: String) {
        if let Some(step) = self.ui.steps.get_mut(index) {
            step.detail = Some(detail);
        }
    }
    fn pop_step_if_label(&mut self, label: &str) {
        if self.ui.steps.last().is_some_and(|s| s.label == label) {
            self.ui.steps.pop();
        }
    }
    fn push_note(&mut self, kind: StepKind, status: StepStatus, label: impl Into<String>) {
        self.ui.push_note(map_kind(kind), map_status(status), label);
    }
    fn push_trace(
        &mut self,
        kind: StepKind,
        status: StepStatus,
        label: impl Into<String>,
        detail: Option<String>,
    ) {
        self.ui
            .push_trace(map_kind(kind), map_status(status), label, detail);
    }
    fn push_trace_with_output(
        &mut self,
        kind: StepKind,
        status: StepStatus,
        label: impl Into<String>,
        detail: Option<String>,
        output: Option<String>,
    ) {
        self.ui
            .push_trace_with_output(map_kind(kind), map_status(status), label, detail, output);
    }
    fn advance_tick(&mut self) {
        self.ui.advance_tick();
    }
    fn render(&mut self) -> SinkResult<()> {
        self.ui.render().map_err(map_err)
    }
    fn poll_trace_events(&mut self) -> SinkResult<()> {
        self.ui.poll_trace_events().map_err(map_err)
    }
    async fn run_with_spinner<F, T>(
        &mut self,
        mood: MascotMood,
        kind: StepKind,
        label: impl Into<String>,
        invocation: Option<String>,
        fut: F,
    ) -> SinkResult<T>
    where
        F: Future<Output = T>,
    {
        self.ui
            .run_with_spinner(map_mood(mood), map_kind(kind), label, invocation, fut)
            .await
            .map_err(map_err)
    }
    async fn wait_while_polling<F>(&mut self, mood: MascotMood, mut poll_fn: F) -> SinkResult<()>
    where
        F: FnMut(&mut Self) -> bool,
    {
        let ui_mood = map_mood(mood);
        self.ui.set_mood(ui_mood);
        let mut ticker = tokio::time::interval(std::time::Duration::from_millis(80));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            self.ui.poll_trace_events().map_err(map_err)?;
            self.ui.advance_tick();
            self.ui.render().map_err(map_err)?;
            if poll_fn(self) {
                return Ok(());
            }
            ticker.tick().await;
        }
    }
    async fn confirm_command(
        &mut self,
        cmd: String,
        impact: ImpactLevel,
        explanation: Option<String>,
        risk_reason: Option<String>,
    ) -> SinkResult<ConfirmAction> {
        let res = self
            .ui
            .confirm_command(cmd, impact, explanation, risk_reason)
            .await
            .map_err(map_err)?;
        Ok(match res {
            UiConfirmAction::Run(v) => ConfirmAction::Run(v),
            UiConfirmAction::Edit(f) => ConfirmAction::Edit(f),
            UiConfirmAction::Skip => ConfirmAction::Skip,
        })
    }
    async fn confirm_diff(
        &mut self,
        path: String,
        explanation: String,
        impact: ImpactLevel,
        diff_lines: Vec<DiffLine>,
        added: usize,
        removed: usize,
    ) -> SinkResult<ConfirmAction> {
        let res = self
            .ui
            .confirm_diff(path, explanation, impact, diff_lines, added, removed)
            .await
            .map_err(map_err)?;
        Ok(match res {
            UiConfirmAction::Run(v) => ConfirmAction::Run(v),
            UiConfirmAction::Edit(f) => ConfirmAction::Edit(f),
            UiConfirmAction::Skip => ConfirmAction::Skip,
        })
    }
    async fn ask_poll_batch(&mut self, questions: Vec<PollQuestion>) -> SinkResult<Vec<PollAnswer>> {
        let qs = questions
            .into_iter()
            .map(|q| UiPollQuestion {
                question: q.question,
                options: q
                    .options
                    .into_iter()
                    .map(|o| UiPollOption {
                        label: o.label,
                        hint: o.hint,
                    })
                    .collect(),
                allow_custom: q.allow_custom,
                is_question: q.is_question,
            })
            .collect();
        let answers = self.ui.ask_poll_batch(qs).await.map_err(map_err)?;
        Ok(answers
            .into_iter()
            .map(|a| match a {
                UiPollAnswer::Selected(i, l) => PollAnswer::Selected(i, l),
                UiPollAnswer::Custom(t) => PollAnswer::Custom(t),
            })
            .collect())
    }
    async fn prompt_text_backable(
        &mut self,
        title: String,
        prompt: String,
        default_value: String,
        secret: bool,
        hint: String,
    ) -> SinkResult<Option<String>> {
        self.ui
            .prompt_text_backable(title, prompt, default_value, secret, hint)
            .await
            .map_err(map_err)
    }
    async fn ask_followup(
        &mut self,
        summary: String,
        next_tip: Option<String>,
        is_error: bool,
        prefill: Option<&str>,
    ) -> SinkResult<Option<String>> {
        self.ui
            .ask_followup(summary, next_tip, is_error, prefill)
            .await
            .map_err(map_err)
    }
    async fn run_native_command(&mut self, cmd: &str) -> SinkResult<i32> {
        self.ui.run_native_command(cmd).map_err(map_err)
    }
    fn finish_session_log(&mut self, data: &ExitLogData<'_>) {
        self.ui.finish_session_log(&UiExitLogData {
            title: data.title,
            summary: data.summary,
            changes: data.changes,
            executed: data.executed,
            log_path: data.log_path,
            session_id: data.session_id,
            is_error: data.is_error,
            cancelled: data.cancelled,
            done_steps: data.done_steps,
        });
    }
    fn cancel_and_restore(&mut self) {
        self.ui.cancel_and_restore();
    }
}
