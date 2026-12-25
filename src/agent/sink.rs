//! UI-agnostic session sink trait and headless `SessionEventSink` implementation.
//!
//! Decouples `agent::runner` completely from `ratatui`/`crossterm` so the core
//! agent engine compiles cleanly inside `kiko-server` and future mobile/desktop embeds.

use crate::agent::guard::ImpactLevel;
use crate::config::{AgentProfile, VoiceConfig};
use crate::swarm::{SwarmBoard, WorkerState};
use crate::undo::DiffLine;
use kiko_protocol::{
    ChatTurnDto, DiffLineDto, DiffLineKindDto, ExitLogDto, ImpactLevelDto, InteractionPrompt,
    InteractionReply, MoodDto, PollAnswerDto, PollOptionDto, PollQuestionDto, SessionEvent,
    StepKindDto, StepStatusDto, SwarmBoardDto, SwarmMemberDto, SwarmMessageDto, TodoItemDto,
    TodoStatusDto, WorkerStateDto,
};
use std::future::Future;
use std::sync::{Arc, Mutex};
use tokio::sync::{oneshot, watch};

pub type SinkResult<T> = std::result::Result<T, SinkError>;

#[derive(Debug)]
pub enum SinkError {
    Cancelled,
    Io(String),
}

impl std::fmt::Display for SinkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SinkError::Cancelled => write!(f, "Cancelled"),
            SinkError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for SinkError {}

pub type MascotMood = MoodDto;
pub type StepKind = StepKindDto;
pub type StepStatus = StepStatusDto;
pub type TodoStatus = TodoStatusDto;

#[derive(Debug, Clone)]
pub struct TodoItem {
    pub text: String,
    pub status: TodoStatus,
}

impl TodoItem {
    pub fn to_dto(&self) -> TodoItemDto {
        TodoItemDto {
            text: self.text.clone(),
            status: self.status,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PollOption {
    pub label: String,
    pub hint: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PollQuestion {
    pub question: String,
    pub options: Vec<PollOption>,
    pub allow_custom: bool,
    pub is_question: bool,
}

#[derive(Debug, Clone)]
pub enum PollAnswer {
    Selected(usize, String),
    Custom(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfirmAction {
    Run(String),
    Edit(String),
    Skip,
}

pub struct ExitLogData<'a> {
    pub title: &'a str,
    pub summary: &'a str,
    pub changes: &'a [String],
    pub executed: &'a [(String, i32)],
    pub log_path: &'a str,
    pub session_id: &'a str,
    pub is_error: bool,
    pub cancelled: bool,
    pub done_steps: usize,
}

pub fn impact_to_dto(impact: ImpactLevel) -> ImpactLevelDto {
    match impact {
        ImpactLevel::Normal => ImpactLevelDto::Normal,
        ImpactLevel::Hardware => ImpactLevelDto::Hardware,
        ImpactLevel::Destructive => ImpactLevelDto::Destructive,
    }
}

pub fn dto_to_impact(impact: ImpactLevelDto) -> ImpactLevel {
    match impact {
        ImpactLevelDto::Normal => ImpactLevel::Normal,
        ImpactLevelDto::Hardware => ImpactLevel::Hardware,
        ImpactLevelDto::Destructive => ImpactLevel::Destructive,
    }
}

pub fn diff_lines_to_dto(lines: &[DiffLine]) -> Vec<DiffLineDto> {
    lines
        .iter()
        .map(|l| match l {
            DiffLine::Hunk(t) => DiffLineDto {
                kind: DiffLineKindDto::Hunk,
                text: t.clone(),
            },
            DiffLine::Context(t) => DiffLineDto {
                kind: DiffLineKindDto::Context,
                text: t.clone(),
            },
            DiffLine::Removed(t) => DiffLineDto {
                kind: DiffLineKindDto::Removed,
                text: t.clone(),
            },
            DiffLine::Added(t) => DiffLineDto {
                kind: DiffLineKindDto::Added,
                text: t.clone(),
            },
        })
        .collect()
}

pub fn dto_to_diff_lines(lines: &[DiffLineDto]) -> Vec<DiffLine> {
    lines
        .iter()
        .map(|l| match l.kind {
            DiffLineKindDto::Hunk => DiffLine::Hunk(l.text.clone()),
            DiffLineKindDto::Context => DiffLine::Context(l.text.clone()),
            DiffLineKindDto::Removed => DiffLine::Removed(l.text.clone()),
            DiffLineKindDto::Added => DiffLine::Added(l.text.clone()),
        })
        .collect()
}

pub fn swarm_board_to_dto(board: &SwarmBoard) -> SwarmBoardDto {
    SwarmBoardDto {
        title: board.title.clone(),
        goal: board.goal.clone(),
        members: board
            .members
            .iter()
            .map(|m| SwarmMemberDto {
                name: m.name.clone(),
                model: m.model.clone(),
                state: match m.state {
                    WorkerState::Waiting => WorkerStateDto::Waiting,
                    WorkerState::Working => WorkerStateDto::Working,
                    WorkerState::Stopped => WorkerStateDto::Stopped,
                    WorkerState::Killed => WorkerStateDto::Killed,
                },
                workspace: m.workspace.display_name().to_string(),
                workdir: m.workdir.to_string_lossy().to_string(),
                branch: m.branch.clone(),
                parent: m.parent.clone(),
                is_worktree: m.is_worktree,
            })
            .collect(),
        messages: board
            .posts
            .iter()
            .map(|p| SwarmMessageDto {
                id: p.id,
                author: p.author.clone(),
                mentions: p.mentions.clone(),
                content: p.content.clone(),
                timestamp_hms: p.timestamp_hms.clone(),
            })
            .collect(),
    }
}

pub fn dto_to_swarm_board(dto: &SwarmBoardDto) -> SwarmBoard {
    SwarmBoard {
        title: dto.title.clone(),
        goal: dto.goal.clone(),
        members: dto
            .members
            .iter()
            .map(|m| crate::swarm::SwarmMember {
                name: m.name.clone(),
                model: m.model.clone(),
                state: match m.state {
                    WorkerStateDto::Waiting => WorkerState::Waiting,
                    WorkerStateDto::Working => WorkerState::Working,
                    WorkerStateDto::Stopped => WorkerState::Stopped,
                    WorkerStateDto::Killed => WorkerState::Killed,
                },
                workspace: crate::swarm::SwarmWorkspace::from_str_lossy(&m.workspace),
                workdir: std::path::PathBuf::from(&m.workdir),
                branch: m.branch.clone(),
                parent: m.parent.clone(),
                is_worktree: m.is_worktree,
                last_seen_post: 0,
            })
            .collect(),
        posts: dto
            .messages
            .iter()
            .map(|p| crate::swarm::BoardPost {
                id: p.id,
                author: p.author.clone(),
                mentions: p.mentions.clone(),
                content: p.content.clone(),
                timestamp_hms: p.timestamp_hms.clone(),
            })
            .collect(),
    }
}

/// Abstract frontend interface driven by `agent::runner`.
#[allow(async_fn_in_trait)]
pub trait SessionSink {
    fn show_mascot(&self) -> bool;
    fn step_count(&self) -> usize;
    fn done_step_count(&self) -> usize;

    fn set_voice_config(&mut self, cfg: VoiceConfig);
    fn set_profile_badge(&mut self, profile: AgentProfile, sub_mode: &str);
    fn set_pipe_badge(&mut self, lines: Option<usize>);
    fn set_swarm_board(&mut self, board: Option<Arc<Mutex<SwarmBoard>>>);
    fn set_chat_history(&mut self, turns: Vec<ChatTurnDto>, interrupted: bool);
    fn set_title_pending(&mut self, pending: bool);
    fn set_session_title(&mut self, title: String);
    fn set_mood(&mut self, mood: MascotMood);
    fn set_todos(&mut self, title: Option<String>, items: Vec<TodoItem>);

    fn push_active_step(
        &mut self,
        kind: StepKind,
        label: impl Into<String>,
        invocation: Option<String>,
    ) -> usize;
    fn push_completed_step(
        &mut self,
        kind: StepKind,
        status: StepStatus,
        label: impl Into<String>,
        invocation: Option<String>,
        detail: Option<String>,
    );
    fn push_completed_step_with_output(
        &mut self,
        kind: StepKind,
        status: StepStatus,
        label: impl Into<String>,
        invocation: Option<String>,
        detail: Option<String>,
        full_output: Option<String>,
    );
    fn update_step(
        &mut self,
        idx: usize,
        status: StepStatus,
        label: Option<String>,
        detail: Option<String>,
    );
    fn update_step_with_output(
        &mut self,
        idx: usize,
        status: StepStatus,
        label: Option<String>,
        detail: Option<String>,
        full_output: Option<String>,
    );
    fn set_step_detail(&mut self, index: usize, detail: String);
    fn pop_step_if_label(&mut self, label: &str);
    fn pop_last_step(&mut self);

    fn push_note(&mut self, kind: StepKind, status: StepStatus, label: impl Into<String>);
    fn push_trace(
        &mut self,
        kind: StepKind,
        status: StepStatus,
        label: impl Into<String>,
        detail: Option<String>,
    );
    fn push_trace_with_output(
        &mut self,
        kind: StepKind,
        status: StepStatus,
        label: impl Into<String>,
        detail: Option<String>,
        output: Option<String>,
    );

    fn advance_tick(&mut self);
    fn render(&mut self) -> SinkResult<()>;
    fn poll_trace_events(&mut self) -> SinkResult<()>;

    async fn run_with_spinner<F, T>(
        &mut self,
        mood: MascotMood,
        kind: StepKind,
        label: impl Into<String>,
        invocation: Option<String>,
        fut: F,
    ) -> SinkResult<T>
    where
        F: Future<Output = T>;

    async fn wait_while_polling<F>(&mut self, mood: MascotMood, poll_fn: F) -> SinkResult<()>
    where
        F: FnMut(&mut Self) -> bool;

    async fn confirm_command(
        &mut self,
        cmd: String,
        impact: ImpactLevel,
        explanation: Option<String>,
        risk_reason: Option<String>,
    ) -> SinkResult<ConfirmAction>;

    async fn confirm_diff(
        &mut self,
        path: String,
        explanation: String,
        impact: ImpactLevel,
        diff_lines: Vec<DiffLine>,
        added: usize,
        removed: usize,
    ) -> SinkResult<ConfirmAction>;

    async fn ask_poll_batch(&mut self, questions: Vec<PollQuestion>) -> SinkResult<Vec<PollAnswer>>;

    async fn prompt_text_backable(
        &mut self,
        title: String,
        prompt: String,
        default_value: String,
        secret: bool,
        hint: String,
    ) -> SinkResult<Option<String>>;

    async fn ask_followup(
        &mut self,
        summary: String,
        next_tip: Option<String>,
        is_error: bool,
    ) -> SinkResult<Option<String>>;

    async fn run_native_command(&mut self, cmd: &str) -> SinkResult<i32>;

    fn finish_session_log(&mut self, data: &ExitLogData<'_>);
    fn finish_cancelled(&mut self);
    fn cancel_and_restore(&mut self);
}

/// Event/interaction bridge used by the headless `kiko-server` daemon.
pub struct SessionEventSink {
    steps: Vec<(StepStatus, String)>,
    pub show_mascot_flag: bool,
    event_tx: Arc<dyn Fn(SessionEvent) + Send + Sync>,
    interaction_tx:
        Arc<dyn Fn(InteractionPrompt) -> oneshot::Receiver<InteractionReply> + Send + Sync>,
    cancel_rx: watch::Receiver<bool>,
    swarm_board: Option<Arc<Mutex<SwarmBoard>>>,
    last_swarm_sig: (String, usize, usize),
    session_id: String,
    model: String,
    distro: String,
    profile_name: String,
    sub_mode: String,
}

impl SessionEventSink {
    pub fn new(
        session_id: String,
        distro: String,
        model: String,
        show_mascot_flag: bool,
        event_tx: Arc<dyn Fn(SessionEvent) + Send + Sync>,
        interaction_tx: Arc<
            dyn Fn(InteractionPrompt) -> oneshot::Receiver<InteractionReply> + Send + Sync,
        >,
        cancel_rx: watch::Receiver<bool>,
    ) -> Self {
        Self {
            steps: Vec::new(),
            show_mascot_flag,
            event_tx,
            interaction_tx,
            cancel_rx,
            swarm_board: None,
            last_swarm_sig: (String::new(), 0, 0),
            session_id,
            model,
            distro,
            profile_name: "assistant".to_string(),
            sub_mode: "auto".to_string(),
        }
    }

    pub fn emit_started(
        &self,
        title: Option<String>,
        title_pending: bool,
        pipe_lines: Option<usize>,
    ) {
        (self.event_tx)(SessionEvent::SessionStarted {
            session_id: self.session_id.clone(),
            profile: self.profile_name.clone(),
            sub_mode: self.sub_mode.clone(),
            model: self.model.clone(),
            distro: self.distro.clone(),
            title,
            title_pending,
            pipe_lines,
        });
    }

    pub fn is_cancelled(&self) -> bool {
        *self.cancel_rx.borrow()
    }

    fn sync_swarm_board(&mut self) {
        let Some(ref b) = self.swarm_board else {
            return;
        };
        if let Ok(guard) = b.lock() {
            let sig = (guard.title.clone(), guard.members.len(), guard.posts.len());
            if sig != self.last_swarm_sig
                || guard.members.iter().any(|m| m.state == WorkerState::Working)
            {
                self.last_swarm_sig = sig;
                (self.event_tx)(SessionEvent::SwarmBoardUpdated {
                    board: swarm_board_to_dto(&guard),
                });
            }
        }
    }

    async fn ask_interaction(&mut self, prompt: InteractionPrompt) -> SinkResult<InteractionReply> {
        if self.is_cancelled() {
            return Err(SinkError::Cancelled);
        }
        let rx = (self.interaction_tx)(prompt);
        let mut cancel_rx = self.cancel_rx.clone();
        tokio::select! {
            res = rx => match res {
                Ok(InteractionReply::Cancelled) => Err(SinkError::Cancelled),
                Ok(reply) => Ok(reply),
                Err(_) => Err(SinkError::Cancelled),
            },
            _ = cancel_rx.changed() => Err(SinkError::Cancelled),
        }
    }
}

impl SessionSink for SessionEventSink {
    fn show_mascot(&self) -> bool {
        self.show_mascot_flag
    }

    fn step_count(&self) -> usize {
        self.steps.len()
    }

    fn done_step_count(&self) -> usize {
        self.steps.iter().filter(|(s, _)| *s == StepStatus::Done).count()
    }

    fn set_voice_config(&mut self, _cfg: VoiceConfig) {}

    fn set_profile_badge(&mut self, profile: AgentProfile, sub_mode: &str) {
        self.profile_name = profile.display_name().to_string();
        self.sub_mode = sub_mode.to_string();
    }

    fn set_pipe_badge(&mut self, _lines: Option<usize>) {}

    fn set_swarm_board(&mut self, board: Option<Arc<Mutex<SwarmBoard>>>) {
        self.swarm_board = board;
        self.sync_swarm_board();
    }

    fn set_chat_history(&mut self, turns: Vec<ChatTurnDto>, interrupted: bool) {
        (self.event_tx)(SessionEvent::ChatHistoryUpdated { turns, interrupted });
    }

    fn set_title_pending(&mut self, pending: bool) {
        (self.event_tx)(SessionEvent::SessionTitleUpdated {
            title: None,
            pending,
        });
    }

    fn set_session_title(&mut self, title: String) {
        (self.event_tx)(SessionEvent::SessionTitleUpdated {
            title: Some(title),
            pending: false,
        });
    }

    fn set_mood(&mut self, mood: MascotMood) {
        (self.event_tx)(SessionEvent::MoodChanged { mood });
    }

    fn set_todos(&mut self, title: Option<String>, items: Vec<TodoItem>) {
        (self.event_tx)(SessionEvent::TodosUpdated {
            title,
            items: items.iter().map(TodoItem::to_dto).collect(),
        });
    }

    fn push_active_step(
        &mut self,
        kind: StepKind,
        label: impl Into<String>,
        invocation: Option<String>,
    ) -> usize {
        let label = crate::agent::format::clean_step_label(&label.into());
        let index = self.steps.len();
        self.steps.push((StepStatus::Active, label.clone()));
        (self.event_tx)(SessionEvent::StepPushed {
            index,
            kind,
            label,
            detail: None,
            invocation,
            status: StepStatus::Active,
            output: None,
        });
        index
    }

    fn push_completed_step(
        &mut self,
        kind: StepKind,
        status: StepStatus,
        label: impl Into<String>,
        invocation: Option<String>,
        detail: Option<String>,
    ) {
        self.push_completed_step_with_output(kind, status, label, invocation, detail, None);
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
        let label = crate::agent::format::clean_step_label(&label.into());
        let index = self.steps.len();
        self.steps.push((status, label.clone()));
        (self.event_tx)(SessionEvent::StepPushed {
            index,
            kind,
            label,
            detail,
            invocation,
            status,
            output: full_output,
        });
    }

    fn update_step(
        &mut self,
        index: usize,
        status: StepStatus,
        label: Option<String>,
        detail: Option<String>,
    ) {
        self.update_step_with_output(index, status, label, detail, None);
    }

    fn update_step_with_output(
        &mut self,
        index: usize,
        status: StepStatus,
        label: Option<String>,
        detail: Option<String>,
        output: Option<String>,
    ) {
        let cleaned = label.map(|l| crate::agent::format::clean_step_label(&l));
        if let Some(slot) = self.steps.get_mut(index) {
            slot.0 = status;
            if let Some(ref l) = cleaned {
                slot.1 = l.clone();
            }
        }
        (self.event_tx)(SessionEvent::StepUpdated {
            index,
            status,
            label: cleaned,
            detail,
            output,
        });
    }

    fn set_step_detail(&mut self, index: usize, detail: String) {
        (self.event_tx)(SessionEvent::StepDetailSet { index, detail });
    }

    fn pop_step_if_label(&mut self, label: &str) {
        if self.steps.last().is_some_and(|(_, l)| l == label) {
            self.steps.pop();
            (self.event_tx)(SessionEvent::StepPopped {
                expected_label: Some(label.to_string()),
            });
        }
    }

    fn pop_last_step(&mut self) {
        self.steps.pop();
        (self.event_tx)(SessionEvent::StepPopped {
            expected_label: None,
        });
    }

    fn push_note(&mut self, kind: StepKind, status: StepStatus, label: impl Into<String>) {
        let label = label.into();
        self.steps.push((status, label.clone()));
        (self.event_tx)(SessionEvent::NotePushed {
            kind,
            status,
            label,
        });
    }

    fn push_trace(
        &mut self,
        kind: StepKind,
        status: StepStatus,
        label: impl Into<String>,
        detail: Option<String>,
    ) {
        (self.event_tx)(SessionEvent::TracePushed {
            kind,
            status,
            label: label.into(),
            detail,
            output: None,
        });
    }

    fn push_trace_with_output(
        &mut self,
        kind: StepKind,
        status: StepStatus,
        label: impl Into<String>,
        detail: Option<String>,
        output: Option<String>,
    ) {
        (self.event_tx)(SessionEvent::TracePushed {
            kind,
            status,
            label: label.into(),
            detail,
            output,
        });
    }

    fn advance_tick(&mut self) {
        self.sync_swarm_board();
    }

    fn render(&mut self) -> SinkResult<()> {
        self.sync_swarm_board();
        Ok(())
    }

    fn poll_trace_events(&mut self) -> SinkResult<()> {
        if self.is_cancelled() {
            return Err(SinkError::Cancelled);
        }
        self.sync_swarm_board();
        Ok(())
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
        self.set_mood(mood);
        let _idx = self.push_active_step(kind, label, invocation);
        let mut cancel_rx = self.cancel_rx.clone();
        if *cancel_rx.borrow() {
            return Err(SinkError::Cancelled);
        }
        tokio::select! {
            res = fut => Ok(res),
            _ = cancel_rx.changed() => Err(SinkError::Cancelled),
        }
    }

    async fn wait_while_polling<F>(&mut self, mood: MascotMood, mut poll_fn: F) -> SinkResult<()>
    where
        F: FnMut(&mut Self) -> bool,
    {
        self.set_mood(mood);
        let mut ticker = tokio::time::interval(std::time::Duration::from_millis(80));
        loop {
            if self.is_cancelled() {
                return Err(SinkError::Cancelled);
            }
            self.sync_swarm_board();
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
        let reply = self
            .ask_interaction(InteractionPrompt::ConfirmCommand {
                command: cmd.clone(),
                impact: impact_to_dto(impact),
                explanation,
                risk_reason,
            })
            .await?;
        Ok(match reply {
            InteractionReply::ConfirmRun { value } => {
                ConfirmAction::Run(if value.is_empty() { cmd } else { value })
            }
            InteractionReply::ConfirmEdit { feedback } => ConfirmAction::Edit(feedback),
            _ => ConfirmAction::Skip,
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
        let reply = self
            .ask_interaction(InteractionPrompt::ConfirmDiff {
                path: path.clone(),
                explanation,
                impact: impact_to_dto(impact),
                diff_lines: diff_lines_to_dto(&diff_lines),
                added,
                removed,
            })
            .await?;
        Ok(match reply {
            InteractionReply::ConfirmRun { value } => {
                ConfirmAction::Run(if value.is_empty() { path } else { value })
            }
            InteractionReply::ConfirmEdit { feedback } => ConfirmAction::Edit(feedback),
            _ => ConfirmAction::Skip,
        })
    }

    async fn ask_poll_batch(&mut self, questions: Vec<PollQuestion>) -> SinkResult<Vec<PollAnswer>> {
        let dtos = questions
            .into_iter()
            .map(|q| PollQuestionDto {
                question: q.question,
                options: q
                    .options
                    .into_iter()
                    .map(|o| PollOptionDto {
                        label: o.label,
                        hint: o.hint,
                    })
                    .collect(),
                allow_custom: q.allow_custom,
                is_question: q.is_question,
            })
            .collect();
        let reply = self
            .ask_interaction(InteractionPrompt::PollBatch { questions: dtos })
            .await?;
        match reply {
            InteractionReply::PollAnswers { answers } => Ok(answers
                .into_iter()
                .map(|a| match a {
                    PollAnswerDto::Selected { index, label } => PollAnswer::Selected(index, label),
                    PollAnswerDto::Custom { text } => PollAnswer::Custom(text),
                })
                .collect()),
            _ => Err(SinkError::Cancelled),
        }
    }

    async fn prompt_text_backable(
        &mut self,
        title: String,
        prompt: String,
        default_value: String,
        secret: bool,
        hint: String,
    ) -> SinkResult<Option<String>> {
        let reply = self
            .ask_interaction(InteractionPrompt::TextInput {
                title,
                prompt,
                default_value,
                secret,
                hint,
            })
            .await?;
        match reply {
            InteractionReply::TextSubmitted { text } => Ok(Some(text)),
            _ => Ok(None),
        }
    }

    async fn ask_followup(
        &mut self,
        summary: String,
        next_tip: Option<String>,
        is_error: bool,
    ) -> SinkResult<Option<String>> {
        let reply = self
            .ask_interaction(InteractionPrompt::FollowUp {
                summary,
                next_tip,
                is_error,
            })
            .await?;
        match reply {
            InteractionReply::FollowUpQuery { query } => Ok(Some(query)),
            _ => Ok(None),
        }
    }

    async fn run_native_command(&mut self, cmd: &str) -> SinkResult<i32> {
        let reply = self
            .ask_interaction(InteractionPrompt::NativeCommand {
                command: cmd.to_string(),
            })
            .await?;
        match reply {
            InteractionReply::NativeCommandDone { exit_code } => Ok(exit_code),
            _ => Ok(1),
        }
    }

    fn finish_session_log(&mut self, data: &ExitLogData<'_>) {
        (self.event_tx)(SessionEvent::SessionFinished {
            exit_log: ExitLogDto {
                session_id: data.session_id.to_string(),
                query_title: data.title.to_string(),
                summary: data.summary.to_string(),
                changes: data.changes.to_vec(),
                executed: data.executed.to_vec(),
                log_path: data.log_path.to_string(),
                is_error: data.is_error,
                cancelled: data.cancelled,
                done_steps: data.done_steps,
            },
        });
    }

    fn finish_cancelled(&mut self) {
        (self.event_tx)(SessionEvent::SessionCancelled {
            steps_done: self.done_step_count(),
        });
    }

    fn cancel_and_restore(&mut self) {
        self.finish_cancelled();
    }
}
