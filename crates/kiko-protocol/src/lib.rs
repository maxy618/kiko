//! Platform-agnostic wire protocol shared by `kiko-server` and every client
//! (terminal TUI, desktop, Android/Flutter, iOS, web).
//!
//! Depends only on `serde` and `serde_json` so it compiles cleanly
//! for Linux, macOS, Windows, Android, iOS, and WebAssembly targets.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const PROTOCOL_VERSION: &str = "2.6.0";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MoodDto {
    Idle,
    Thinking,
    Searching,
    Planning,
    Reading,
    Working,
    Editing,
    Testing,
    Swarm,
    Waiting,
    Happy,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepKindDto {
    Think,
    Check,
    Search,
    Fetch,
    Ask,
    Run,
    Edit,
    Memory,
    Todo,
    Guard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatusDto {
    Active,
    Done,
    Warn,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatusDto {
    Pending,
    InProgress,
    Done,
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoItemDto {
    pub text: String,
    pub status: TodoStatusDto,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImpactLevelDto {
    Normal,
    Hardware,
    Destructive,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffLineKindDto {
    Hunk,
    Context,
    Added,
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffLineDto {
    pub kind: DiffLineKindDto,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerStateDto {
    Waiting,
    Working,
    Done,
    Stalled,
    Error,
    Killed,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwarmPostKindDto {
    Brief,
    #[default]
    Chat,
    Question,
    Handoff,
    Claim,
    Result,
    Blocker,
    Monitor,
    User,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmWorkstreamDto {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub goal: String,
    #[serde(default)]
    pub workers: Vec<String>,
    #[serde(default)]
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmWorkerLogEntryDto {
    pub seq: usize,
    pub worker: String,
    #[serde(default)]
    pub timestamp_hms: String,
    pub kind: String,
    pub label: String,
    #[serde(default)]
    pub detail: Option<String>,
    #[serde(default)]
    pub output: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum SwarmControlActionDto {
    KillWorker { name: String },
    NudgeWorker { name: String, message: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmMemberDto {
    pub name: String,
    #[serde(default)]
    pub role: String,
    pub model: String,
    pub state: WorkerStateDto,
    #[serde(default)]
    pub workspace: String,
    #[serde(default)]
    pub workdir: String,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub is_worktree: bool,
    #[serde(default)]
    pub owned_files: Vec<String>,
    #[serde(default)]
    pub current_task: String,
    #[serde(default)]
    pub current_tool: Option<String>,
    #[serde(default)]
    pub step: usize,
    #[serde(default)]
    pub max_steps: usize,
    #[serde(default)]
    pub files_changed: Vec<String>,
    #[serde(default)]
    pub started_at_unix: u64,
    #[serde(default)]
    pub last_activity_unix: u64,
    #[serde(default)]
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmMessageDto {
    pub id: usize,
    pub author: String,
    #[serde(default)]
    pub mentions: Vec<String>,
    #[serde(default)]
    pub kind: SwarmPostKindDto,
    #[serde(default)]
    pub channel: String,
    pub content: String,
    #[serde(default)]
    pub timestamp_hms: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmBoardDto {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub goal: String,
    #[serde(default)]
    pub workstreams: Vec<SwarmWorkstreamDto>,
    #[serde(default)]
    pub file_claims: Vec<(String, String)>,
    #[serde(default)]
    pub members: Vec<SwarmMemberDto>,
    #[serde(default)]
    pub messages: Vec<SwarmMessageDto>,
    #[serde(default)]
    pub worker_logs: std::collections::BTreeMap<String, Vec<SwarmWorkerLogEntryDto>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PollOptionDto {
    pub label: String,
    #[serde(default)]
    pub hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PollQuestionDto {
    pub question: String,
    pub options: Vec<PollOptionDto>,
    #[serde(default)]
    pub allow_custom: bool,
    #[serde(default = "default_true")]
    pub is_question: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PollAnswerDto {
    Selected { index: usize, label: String },
    Custom { text: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepEntryDto {
    pub index: usize,
    pub kind: StepKindDto,
    pub label: String,
    #[serde(default)]
    pub detail: Option<String>,
    #[serde(default)]
    pub invocation: Option<String>,
    pub status: StepStatusDto,
    #[serde(default)]
    pub output: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatTurnDto {
    pub user_text: String,
    #[serde(default)]
    pub assistant_summary: Option<String>,
    #[serde(default)]
    pub worked_secs: u64,
    #[serde(default)]
    pub steps_count: usize,
    #[serde(default)]
    pub interrupted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExitLogDto {
    pub session_id: String,
    pub query_title: String,
    pub summary: String,
    #[serde(default)]
    pub changes: Vec<String>,
    #[serde(default)]
    pub executed: Vec<(String, i32)>,
    #[serde(default)]
    pub log_path: String,
    #[serde(default)]
    pub is_error: bool,
    pub cancelled: bool,
    pub done_steps: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum SandboxPolicy {
    #[default]
    Host,
    WorkspaceJail {
        root: String,
        #[serde(default)]
        allow_shell: bool,
        #[serde(default = "default_true")]
        allow_network: bool,
    },
    ReadOnly {
        root: String,
    },
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientCapabilities {
    #[serde(default)]
    pub local_tty: bool,
    #[serde(default)]
    pub voice: bool,
    #[serde(default)]
    pub platform: String,
}

impl Default for ClientCapabilities {
    fn default() -> Self {
        Self {
            local_tty: false,
            voice: false,
            platform: "unknown".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InteractionPrompt {
    ConfirmCommand {
        command: String,
        impact: ImpactLevelDto,
        #[serde(default)]
        explanation: Option<String>,
        #[serde(default)]
        risk_reason: Option<String>,
    },
    ConfirmDiff {
        path: String,
        explanation: String,
        impact: ImpactLevelDto,
        #[serde(default)]
        diff_lines: Vec<DiffLineDto>,
        added: usize,
        removed: usize,
    },
    PollBatch {
        questions: Vec<PollQuestionDto>,
    },
    TextInput {
        title: String,
        prompt: String,
        #[serde(default)]
        default_value: String,
        #[serde(default)]
        secret: bool,
        #[serde(default)]
        hint: String,
    },
    FollowUp {
        summary: String,
        #[serde(default)]
        next_tip: Option<String>,
        #[serde(default)]
        is_error: bool,
        #[serde(default)]
        prefill: Option<String>,
    },
    NativeCommand {
        command: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InteractionReply {
    ConfirmRun { value: String },
    ConfirmEdit { feedback: String },
    ConfirmSkip,
    PollAnswers { answers: Vec<PollAnswerDto> },
    TextSubmitted { text: String },
    FollowUpQuery { query: String },
    FollowUpExit,
    NativeCommandDone { exit_code: i32 },
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum SessionEvent {
    SessionStarted {
        session_id: String,
        profile: String,
        sub_mode: String,
        model: String,
        distro: String,
        #[serde(default)]
        title: Option<String>,
        title_pending: bool,
        #[serde(default)]
        pipe_lines: Option<usize>,
    },
    SessionTitleUpdated {
        #[serde(default)]
        title: Option<String>,
        pending: bool,
    },
    MoodChanged {
        mood: MoodDto,
    },
    StepPushed {
        index: usize,
        kind: StepKindDto,
        label: String,
        #[serde(default)]
        detail: Option<String>,
        #[serde(default)]
        invocation: Option<String>,
        status: StepStatusDto,
        #[serde(default)]
        output: Option<String>,
    },
    StepUpdated {
        index: usize,
        status: StepStatusDto,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        detail: Option<String>,
        #[serde(default)]
        output: Option<String>,
    },
    StepDetailSet {
        index: usize,
        detail: String,
    },
    StepPopped {
        #[serde(default)]
        expected_label: Option<String>,
    },
    NotePushed {
        kind: StepKindDto,
        status: StepStatusDto,
        label: String,
    },
    TracePushed {
        kind: StepKindDto,
        status: StepStatusDto,
        label: String,
        #[serde(default)]
        detail: Option<String>,
        #[serde(default)]
        output: Option<String>,
    },
    TodosUpdated {
        #[serde(default)]
        title: Option<String>,
        items: Vec<TodoItemDto>,
    },
    SwarmBoardUpdated {
        board: SwarmBoardDto,
    },
    SwarmPostAdded {
        post: SwarmMessageDto,
    },
    SwarmWorkerUpdated {
        member: SwarmMemberDto,
    },
    SwarmWorkerLogAppended {
        entry: SwarmWorkerLogEntryDto,
    },
    ChatHistoryUpdated {
        turns: Vec<ChatTurnDto>,
        #[serde(default)]
        interrupted: bool,
    },
    InteractionRequested {
        request_id: String,
        prompt: InteractionPrompt,
    },
    InteractionResolved {
        request_id: String,
    },
    SessionFinished {
        exit_log: ExitLogDto,
    },
    SessionCancelled {
        steps_done: usize,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingInteractionDto {
    pub request_id: String,
    pub prompt: InteractionPrompt,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionStateSnapshot {
    pub session_id: String,
    pub profile: String,
    pub sub_mode: String,
    pub model: String,
    pub distro: String,
    #[serde(default)]
    pub title: Option<String>,
    pub title_pending: bool,
    #[serde(default)]
    pub pipe_lines: Option<usize>,
    pub mood: MoodDto,
    #[serde(default)]
    pub steps: Vec<StepEntryDto>,
    #[serde(default)]
    pub trace: Vec<StepEntryDto>,
    #[serde(default)]
    pub todo_title: Option<String>,
    #[serde(default)]
    pub todos: Vec<TodoItemDto>,
    #[serde(default)]
    pub swarm_board: Option<SwarmBoardDto>,
    #[serde(default)]
    pub turns: Vec<ChatTurnDto>,
    #[serde(default)]
    pub interrupted: bool,
    #[serde(default)]
    pub pending_interaction: Option<PendingInteractionDto>,
    #[serde(default)]
    pub exit_log: Option<ExitLogDto>,
    pub cancelled: bool,
    pub seq: u64,
}

impl SessionStateSnapshot {
    pub fn apply_event(&mut self, seq: u64, event: &SessionEvent) {
        self.seq = seq;
        match event {
            SessionEvent::SessionStarted {
                session_id,
                profile,
                sub_mode,
                model,
                distro,
                title,
                title_pending,
                pipe_lines,
            } => {
                self.session_id = session_id.clone();
                self.profile = profile.clone();
                self.sub_mode = sub_mode.clone();
                self.model = model.clone();
                self.distro = distro.clone();
                self.title = title.clone();
                self.title_pending = *title_pending;
                self.pipe_lines = *pipe_lines;
            }
            SessionEvent::SessionTitleUpdated { title, pending } => {
                if title.is_some() {
                    self.title = title.clone();
                }
                self.title_pending = *pending;
            }
            SessionEvent::MoodChanged { mood } => {
                self.mood = *mood;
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
                let entry = StepEntryDto {
                    index: *index,
                    kind: *kind,
                    label: label.clone(),
                    detail: detail.clone(),
                    invocation: invocation.clone(),
                    status: *status,
                    output: output.clone(),
                };
                if *index < self.steps.len() {
                    self.steps[*index] = entry;
                } else {
                    let mut entry = entry;
                    entry.index = self.steps.len();
                    self.steps.push(entry);
                }
            }
            SessionEvent::StepUpdated {
                index,
                status,
                label,
                detail,
                output,
            } => {
                if let Some(step) = self.steps.get_mut(*index) {
                    step.status = *status;
                    if let Some(l) = label {
                        step.label = l.clone();
                    }
                    step.detail = detail.clone();
                    if output.is_some() {
                        step.output = output.clone();
                    }
                }
            }
            SessionEvent::StepDetailSet { index, detail } => {
                if let Some(step) = self.steps.get_mut(*index) {
                    step.detail = Some(detail.clone());
                }
            }
            SessionEvent::StepPopped { expected_label } => match expected_label {
                Some(lbl) => {
                    if self.steps.last().is_some_and(|s| s.label == *lbl) {
                        self.steps.pop();
                    }
                }
                None => {
                    self.steps.pop();
                }
            },
            SessionEvent::NotePushed {
                kind,
                status,
                label,
            } => {
                let idx = self.steps.len();
                self.steps.push(StepEntryDto {
                    index: idx,
                    kind: *kind,
                    label: label.clone(),
                    detail: None,
                    invocation: None,
                    status: *status,
                    output: None,
                });
            }
            SessionEvent::TracePushed {
                kind,
                status,
                label,
                detail,
                output,
            } => {
                let idx = self.trace.len();
                self.trace.push(StepEntryDto {
                    index: idx,
                    kind: *kind,
                    label: label.clone(),
                    detail: detail.clone(),
                    invocation: None,
                    status: *status,
                    output: output.clone(),
                });
            }
            SessionEvent::TodosUpdated { title, items } => {
                self.todo_title = title.clone();
                self.todos = items.clone();
            }
            SessionEvent::SwarmBoardUpdated { board } => {
                self.swarm_board = Some(board.clone());
            }
            SessionEvent::SwarmPostAdded { post } => {
                let board = self.swarm_board.get_or_insert_with(SwarmBoardDto::default);
                if !board.messages.iter().any(|m| m.id == post.id) {
                    board.messages.push(post.clone());
                }
            }
            SessionEvent::SwarmWorkerUpdated { member } => {
                let board = self.swarm_board.get_or_insert_with(SwarmBoardDto::default);
                if let Some(existing) = board.members.iter_mut().find(|m| m.name == member.name) {
                    *existing = member.clone();
                } else {
                    board.members.push(member.clone());
                }
            }
            SessionEvent::SwarmWorkerLogAppended { entry } => {
                let board = self.swarm_board.get_or_insert_with(SwarmBoardDto::default);
                let list = board.worker_logs.entry(entry.worker.clone()).or_default();
                if !list.iter().any(|e| e.seq == entry.seq) {
                    list.push(entry.clone());
                    if list.len() > 120 {
                        let drop_n = list.len() - 120;
                        list.drain(0..drop_n);
                    }
                }
            }
            SessionEvent::ChatHistoryUpdated { turns, interrupted } => {
                self.turns = turns.clone();
                self.interrupted = *interrupted;
            }
            SessionEvent::InteractionRequested { request_id, prompt } => {
                self.pending_interaction = Some(PendingInteractionDto {
                    request_id: request_id.clone(),
                    prompt: prompt.clone(),
                });
            }
            SessionEvent::InteractionResolved { request_id } => {
                if self
                    .pending_interaction
                    .as_ref()
                    .is_some_and(|p| p.request_id == *request_id)
                {
                    self.pending_interaction = None;
                }
            }
            SessionEvent::SessionFinished { exit_log } => {
                self.exit_log = Some(exit_log.clone());
                self.pending_interaction = None;
            }
            SessionEvent::SessionCancelled { .. } => {
                self.cancelled = true;
                self.pending_interaction = None;
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StartSessionParams {
    pub query: String,
    #[serde(default)]
    pub profile: Option<String>,
    #[serde(default)]
    pub depth: Option<String>,
    #[serde(default)]
    pub coder_sub_mode: Option<String>,
    #[serde(default)]
    pub approval_mode: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub search_enabled: Option<bool>,
    #[serde(default)]
    pub resume_session_id: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub piped_input: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum ClientMethod {
    Hello {
        client_name: String,
        client_version: String,
        protocol_version: String,
        #[serde(default)]
        capabilities: ClientCapabilities,
    },
    Health,
    StartSession(StartSessionParams),
    AttachSession {
        session_id: String,
    },
    CancelSession {
        session_id: String,
    },
    RespondInteraction {
        session_id: String,
        request_id: String,
        reply: InteractionReply,
    },
    SwarmPost {
        session_id: String,
        message: String,
    },
    SwarmControl {
        session_id: String,
        action: SwarmControlActionDto,
    },
    ListSessions,
    GetSession {
        session_id: String,
    },
    ListActiveSessions,
    GetSystemInfo,
    GetConfig,
    UpdateConfig {
        patch: Value,
    },
    ListPlugins,
    ListMemory {
        #[serde(default)]
        query: Option<String>,
    },
    RememberFact {
        fact: String,
    },
    ListModels {
        #[serde(default)]
        provider: Option<String>,
    },
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClientRequest {
    pub id: String,
    #[serde(flatten)]
    pub method: ClientMethod,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ServerMessage {
    Response {
        id: String,
        ok: bool,
        #[serde(default)]
        data: Option<Value>,
        #[serde(default)]
        error: Option<String>,
    },
    Event {
        session_id: String,
        seq: u64,
        event: SessionEvent,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthResponse {
    pub ok: bool,
    pub server_version: String,
    pub protocol_version: String,
    pub uptime_secs: u64,
    pub active_sessions: usize,
    pub sandbox: SandboxPolicy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveSessionSummary {
    pub session_id: String,
    pub title: Option<String>,
    pub profile: String,
    pub sub_mode: String,
    pub model: String,
    pub mood: MoodDto,
    pub steps_count: usize,
    pub waiting_for_interaction: bool,
    pub finished: bool,
}

/// Machine-readable protocol spec exported for Flutter/Kotlin/Swift/web clients.
pub fn protocol_schema_json() -> Value {
    json!({
        "name": "kiko-protocol",
        "protocol_version": PROTOCOL_VERSION,
        "transports": [
            { "type": "unix_socket_ndjson", "default_path": "$XDG_RUNTIME_DIR/kiko/kiko.sock" },
            { "type": "http_rest", "endpoints": [
                "GET /v1/health",
                "GET /v1/info",
                "GET /v1/sessions",
                "GET /v1/sessions/{id}",
                "GET /v1/active",
                "GET /v1/config",
                "GET /v1/plugins",
                "GET /v1/memory",
                "GET /v1/protocol"
            ]},
            { "type": "websocket_json", "endpoint": "GET /v1/ws", "auth": "Authorization: Bearer <token> or ?token=<token>" }
        ],
        "sandbox_modes": ["host", "workspace_jail", "read_only"],
        "client_methods": [
            "hello", "health", "start_session", "attach_session", "cancel_session",
            "respond_interaction", "swarm_post", "swarm_control",
            "list_sessions", "get_session", "list_active_sessions",
            "get_system_info", "get_config", "update_config", "list_plugins",
            "list_memory", "remember_fact", "list_models", "shutdown"
        ],
        "server_events": [
            "session_started", "session_title_updated", "mood_changed",
            "step_pushed", "step_updated", "step_detail_set", "step_popped",
            "note_pushed", "trace_pushed", "todos_updated",
            "swarm_board_updated", "swarm_post_added", "swarm_worker_updated",
            "swarm_worker_log_appended",
            "chat_history_updated",
            "interaction_requested", "interaction_resolved",
            "session_finished", "session_cancelled"
        ],
        "interactions": [
            "confirm_command", "confirm_diff", "poll_batch",
            "text_input", "follow_up", "native_command"
        ]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_client_request_and_server_messages() {
        let req = ClientRequest {
            id: "r1".into(),
            method: ClientMethod::StartSession(StartSessionParams {
                query: "fix app.py".into(),
                profile: Some("coder".into()),
                depth: None,
                coder_sub_mode: Some("build".into()),
                approval_mode: Some("auto".into()),
                model: None,
                effort: Some("high".into()),
                search_enabled: Some(true),
                resume_session_id: None,
                cwd: Some("/tmp/proj".into()),
                piped_input: None,
            }),
        };
        let raw = serde_json::to_string(&req).unwrap();
        let back: ClientRequest = serde_json::from_str(&raw).unwrap();
        assert_eq!(back, req);

        let evt = ServerMessage::Event {
            session_id: "k1234567".into(),
            seq: 3,
            event: SessionEvent::InteractionRequested {
                request_id: "ix1".into(),
                prompt: InteractionPrompt::ConfirmDiff {
                    path: "src/main.rs".into(),
                    explanation: "add binding".into(),
                    impact: ImpactLevelDto::Normal,
                    diff_lines: vec![DiffLineDto {
                        kind: DiffLineKindDto::Added,
                        text: "let x = 1;".into(),
                    }],
                    added: 1,
                    removed: 0,
                },
            },
        };
        let eraw = serde_json::to_string(&evt).unwrap();
        let eback: ServerMessage = serde_json::from_str(&eraw).unwrap();
        assert_eq!(eback, evt);
    }

    #[test]
    fn snapshot_applies_event_stream_cleanly() {
        let mut snap = SessionStateSnapshot {
            session_id: String::new(),
            profile: String::new(),
            sub_mode: String::new(),
            model: String::new(),
            distro: String::new(),
            title: None,
            title_pending: true,
            pipe_lines: None,
            mood: MoodDto::Idle,
            steps: Vec::new(),
            trace: Vec::new(),
            todo_title: None,
            todos: Vec::new(),
            swarm_board: None,
            turns: Vec::new(),
            interrupted: false,
            pending_interaction: None,
            exit_log: None,
            cancelled: false,
            seq: 0,
        };
        snap.apply_event(
            1,
            &SessionEvent::SessionStarted {
                session_id: "kabc".into(),
                profile: "coder".into(),
                sub_mode: "normal".into(),
                model: "test/m".into(),
                distro: "fedora 45".into(),
                title: None,
                title_pending: true,
                pipe_lines: Some(12),
            },
        );
        snap.apply_event(
            2,
            &SessionEvent::StepPushed {
                index: 0,
                kind: StepKindDto::Think,
                label: "planning...".into(),
                detail: None,
                invocation: None,
                status: StepStatusDto::Active,
                output: None,
            },
        );
        snap.apply_event(
            3,
            &SessionEvent::StepPopped {
                expected_label: Some("planning...".into()),
            },
        );
        assert!(snap.steps.is_empty());
        snap.apply_event(
            4,
            &SessionEvent::InteractionRequested {
                request_id: "req1".into(),
                prompt: InteractionPrompt::FollowUp {
                    summary: "done".into(),
                    next_tip: None,
                    is_error: false,
                    prefill: None,
                },
            },
        );
        assert!(snap.pending_interaction.is_some());
        snap.apply_event(
            5,
            &SessionEvent::InteractionResolved {
                request_id: "req1".into(),
            },
        );
        assert!(snap.pending_interaction.is_none());
        assert_eq!(snap.seq, 5);
    }

    #[test]
    fn schema_contains_expected_sections() {
        let s = protocol_schema_json();
        assert_eq!(s["protocol_version"], PROTOCOL_VERSION);
        assert_eq!(s["transports"].as_array().unwrap().len(), 3);
        assert!(s["client_methods"].as_array().unwrap().len() >= 15);
    }

    #[test]
    fn title_update_none_preserves_existing_title() {
        let mut snap = SessionStateSnapshot {
            session_id: "s1".into(),
            profile: "assistant".into(),
            sub_mode: "auto".into(),
            model: "m".into(),
            distro: "fedora".into(),
            title: Some("keep me".into()),
            title_pending: false,
            pipe_lines: None,
            mood: MoodDto::Idle,
            steps: Vec::new(),
            trace: Vec::new(),
            todo_title: None,
            todos: Vec::new(),
            swarm_board: None,
            turns: Vec::new(),
            interrupted: false,
            pending_interaction: None,
            exit_log: None,
            cancelled: false,
            seq: 1,
        };
        snap.apply_event(
            2,
            &SessionEvent::SessionTitleUpdated {
                title: None,
                pending: false,
            },
        );
        assert_eq!(snap.title.as_deref(), Some("keep me"));
    }

    #[test]
    fn incremental_swarm_events_and_control_rpcs_roundtrip() {
        let mut snap = SessionStateSnapshot {
            session_id: "s2".into(),
            profile: "coder".into(),
            sub_mode: "build".into(),
            model: "m".into(),
            distro: "fedora".into(),
            title: None,
            title_pending: false,
            pipe_lines: None,
            mood: MoodDto::Swarm,
            steps: Vec::new(),
            trace: Vec::new(),
            todo_title: None,
            todos: Vec::new(),
            swarm_board: None,
            turns: Vec::new(),
            interrupted: false,
            pending_interaction: None,
            exit_log: None,
            cancelled: false,
            seq: 1,
        };
        snap.apply_event(
            2,
            &SessionEvent::SwarmWorkerUpdated {
                member: SwarmMemberDto {
                    name: "api".into(),
                    role: "backend".into(),
                    model: "m".into(),
                    state: WorkerStateDto::Working,
                    workspace: "branch".into(),
                    workdir: "/tmp/w".into(),
                    branch: Some("kiko-swarm/api".into()),
                    is_worktree: true,
                    owned_files: vec!["src/api.rs".into()],
                    current_task: "build routes".into(),
                    current_tool: Some("edit_file".into()),
                    step: 3,
                    max_steps: 24,
                    files_changed: vec!["src/api.rs".into()],
                    started_at_unix: 10,
                    last_activity_unix: 20,
                    last_error: None,
                },
            },
        );
        snap.apply_event(
            3,
            &SessionEvent::SwarmPostAdded {
                post: SwarmMessageDto {
                    id: 1,
                    author: "api".into(),
                    mentions: vec!["coordinator".into()],
                    kind: SwarmPostKindDto::Result,
                    channel: "main".into(),
                    content: "@coordinator done".into(),
                    timestamp_hms: "12:00:00".into(),
                },
            },
        );
        snap.apply_event(
            4,
            &SessionEvent::SwarmWorkerLogAppended {
                entry: SwarmWorkerLogEntryDto {
                    seq: 1,
                    worker: "api".into(),
                    timestamp_hms: "12:00:00".into(),
                    kind: "tool_done".into(),
                    label: "edit_file".into(),
                    detail: Some("updated src/api.rs".into()),
                    output: None,
                },
            },
        );
        let b = snap.swarm_board.as_ref().unwrap();
        assert_eq!(b.members.len(), 1);
        assert_eq!(b.messages.len(), 1);
        assert_eq!(b.worker_logs.get("api").unwrap().len(), 1);

        let req = ClientRequest {
            id: "r9".into(),
            method: ClientMethod::SwarmControl {
                session_id: "s2".into(),
                action: SwarmControlActionDto::NudgeWorker {
                    name: "api".into(),
                    message: "check tests".into(),
                },
            },
        };
        let raw = serde_json::to_string(&req).unwrap();
        let back: ClientRequest = serde_json::from_str(&raw).unwrap();
        assert_eq!(back, req);
    }
}
