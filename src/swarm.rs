use crate::agent::trim;
use crate::coder_tools;
use crate::config::Config;
use crate::llm::{LlmClient, Message, ToolDef};
use crate::sandbox::SandboxEnforcer;
use anyhow::{anyhow, Result};
use kiko_protocol::{
    SwarmBoardDto, SwarmMemberDto, SwarmMessageDto, SwarmPostKindDto, SwarmWorkerLogEntryDto,
    SwarmWorkstreamDto, WorkerStateDto,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;

const MAX_SWARM_WORKERS: usize = 8;
const MAX_WORKER_STEPS: usize = 24;
const MAX_WORKER_LOGS: usize = 120;
const STALL_AFTER_SECS: u64 = 75;
const UNANSWERED_MENTION_SECS: u64 = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerState {
    Waiting,
    Working,
    Done,
    Stalled,
    Error,
    Killed,
}

impl WorkerState {
    pub fn display_name(self) -> &'static str {
        match self {
            WorkerState::Waiting => "waiting",
            WorkerState::Working => "working",
            WorkerState::Done => "done",
            WorkerState::Stalled => "stalled",
            WorkerState::Error => "error",
            WorkerState::Killed => "killed",
        }
    }

    pub fn to_dto(self) -> WorkerStateDto {
        match self {
            WorkerState::Waiting => WorkerStateDto::Waiting,
            WorkerState::Working => WorkerStateDto::Working,
            WorkerState::Done => WorkerStateDto::Done,
            WorkerState::Stalled => WorkerStateDto::Stalled,
            WorkerState::Error => WorkerStateDto::Error,
            WorkerState::Killed => WorkerStateDto::Killed,
        }
    }

    pub fn from_dto(d: WorkerStateDto) -> Self {
        match d {
            WorkerStateDto::Waiting => WorkerState::Waiting,
            WorkerStateDto::Working => WorkerState::Working,
            WorkerStateDto::Done => WorkerState::Done,
            WorkerStateDto::Stalled => WorkerState::Stalled,
            WorkerStateDto::Error => WorkerState::Error,
            WorkerStateDto::Killed => WorkerState::Killed,
        }
    }

    pub fn is_active(self) -> bool {
        matches!(self, WorkerState::Working)
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, WorkerState::Done | WorkerState::Error | WorkerState::Killed)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwarmWorkspace {
    Inherit,
    Share,
    Branch,
}

impl SwarmWorkspace {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "share" => SwarmWorkspace::Share,
            "branch" => SwarmWorkspace::Branch,
            _ => SwarmWorkspace::Inherit,
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            SwarmWorkspace::Inherit => "inherit",
            SwarmWorkspace::Share => "share",
            SwarmWorkspace::Branch => "branch",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SwarmPostKind {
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

impl SwarmPostKind {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "brief" => Self::Brief,
            "question" | "ask" => Self::Question,
            "handoff" => Self::Handoff,
            "claim" => Self::Claim,
            "result" | "done" => Self::Result,
            "blocker" | "error" => Self::Blocker,
            "monitor" | "stall" => Self::Monitor,
            "user" => Self::User,
            _ => Self::Chat,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Brief => "brief",
            Self::Chat => "chat",
            Self::Question => "question",
            Self::Handoff => "handoff",
            Self::Claim => "claim",
            Self::Result => "result",
            Self::Blocker => "blocker",
            Self::Monitor => "monitor",
            Self::User => "user",
        }
    }

    pub fn to_dto(self) -> SwarmPostKindDto {
        match self {
            Self::Brief => SwarmPostKindDto::Brief,
            Self::Chat => SwarmPostKindDto::Chat,
            Self::Question => SwarmPostKindDto::Question,
            Self::Handoff => SwarmPostKindDto::Handoff,
            Self::Claim => SwarmPostKindDto::Claim,
            Self::Result => SwarmPostKindDto::Result,
            Self::Blocker => SwarmPostKindDto::Blocker,
            Self::Monitor => SwarmPostKindDto::Monitor,
            Self::User => SwarmPostKindDto::User,
        }
    }

    pub fn from_dto(d: SwarmPostKindDto) -> Self {
        match d {
            SwarmPostKindDto::Brief => Self::Brief,
            SwarmPostKindDto::Chat => Self::Chat,
            SwarmPostKindDto::Question => Self::Question,
            SwarmPostKindDto::Handoff => Self::Handoff,
            SwarmPostKindDto::Claim => Self::Claim,
            SwarmPostKindDto::Result => Self::Result,
            SwarmPostKindDto::Blocker => Self::Blocker,
            SwarmPostKindDto::Monitor => Self::Monitor,
            SwarmPostKindDto::User => Self::User,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SwarmWorkstream {
    pub id: String,
    pub title: String,
    pub goal: String,
    pub workers: Vec<String>,
    pub status: String,
}

impl SwarmWorkstream {
    pub fn to_dto(&self) -> SwarmWorkstreamDto {
        SwarmWorkstreamDto {
            id: self.id.clone(),
            title: self.title.clone(),
            goal: self.goal.clone(),
            workers: self.workers.clone(),
            status: self.status.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct SwarmWorkerLogEntry {
    pub seq: usize,
    pub worker: String,
    pub timestamp_hms: String,
    pub kind: String,
    pub label: String,
    pub detail: Option<String>,
    pub output: Option<String>,
}

impl SwarmWorkerLogEntry {
    pub fn to_dto(&self) -> SwarmWorkerLogEntryDto {
        SwarmWorkerLogEntryDto {
            seq: self.seq,
            worker: self.worker.clone(),
            timestamp_hms: self.timestamp_hms.clone(),
            kind: self.kind.clone(),
            label: self.label.clone(),
            detail: self.detail.clone(),
            output: self.output.clone(),
        }
    }

    pub fn from_dto(d: &SwarmWorkerLogEntryDto) -> Self {
        Self {
            seq: d.seq,
            worker: d.worker.clone(),
            timestamp_hms: d.timestamp_hms.clone(),
            kind: d.kind.clone(),
            label: d.label.clone(),
            detail: d.detail.clone(),
            output: d.output.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct SwarmMember {
    pub name: String,
    pub role: String,
    pub model: String,
    pub state: WorkerState,
    pub workspace: SwarmWorkspace,
    pub workdir: PathBuf,
    pub branch: Option<String>,
    pub is_worktree: bool,
    pub owned_files: Vec<String>,
    pub current_task: String,
    pub current_tool: Option<String>,
    pub step: usize,
    pub max_steps: usize,
    pub files_changed: Vec<String>,
    pub started_at_unix: u64,
    pub last_activity_unix: u64,
    pub last_error: Option<String>,
}

impl SwarmMember {
    pub fn to_dto(&self) -> SwarmMemberDto {
        SwarmMemberDto {
            name: self.name.clone(),
            role: self.role.clone(),
            model: self.model.clone(),
            state: self.state.to_dto(),
            workspace: self.workspace.display_name().to_string(),
            workdir: self.workdir.to_string_lossy().to_string(),
            branch: self.branch.clone(),
            is_worktree: self.is_worktree,
            owned_files: self.owned_files.clone(),
            current_task: self.current_task.clone(),
            current_tool: self.current_tool.clone(),
            step: self.step,
            max_steps: self.max_steps,
            files_changed: self.files_changed.clone(),
            started_at_unix: self.started_at_unix,
            last_activity_unix: self.last_activity_unix,
            last_error: self.last_error.clone(),
        }
    }

    pub fn from_dto(m: &SwarmMemberDto) -> Self {
        Self {
            name: m.name.clone(),
            role: m.role.clone(),
            model: m.model.clone(),
            state: WorkerState::from_dto(m.state),
            workspace: SwarmWorkspace::from_str_lossy(&m.workspace),
            workdir: PathBuf::from(&m.workdir),
            branch: m.branch.clone(),
            is_worktree: m.is_worktree,
            owned_files: m.owned_files.clone(),
            current_task: m.current_task.clone(),
            current_tool: m.current_tool.clone(),
            step: m.step,
            max_steps: m.max_steps,
            files_changed: m.files_changed.clone(),
            started_at_unix: m.started_at_unix,
            last_activity_unix: m.last_activity_unix,
            last_error: m.last_error.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct BoardPost {
    pub id: usize,
    pub author: String,
    pub mentions: Vec<String>,
    pub kind: SwarmPostKind,
    pub channel: String,
    pub content: String,
    pub timestamp_hms: String,
    pub created_at_unix: u64,
}

impl BoardPost {
    pub fn to_dto(&self) -> SwarmMessageDto {
        SwarmMessageDto {
            id: self.id,
            author: self.author.clone(),
            mentions: self.mentions.clone(),
            kind: self.kind.to_dto(),
            channel: self.channel.clone(),
            content: self.content.clone(),
            timestamp_hms: self.timestamp_hms.clone(),
        }
    }

    pub fn from_dto(p: &SwarmMessageDto) -> Self {
        Self {
            id: p.id,
            author: p.author.clone(),
            mentions: p.mentions.clone(),
            kind: SwarmPostKind::from_dto(p.kind),
            channel: p.channel.clone(),
            content: p.content.clone(),
            timestamp_hms: p.timestamp_hms.clone(),
            created_at_unix: now_unix(),
        }
    }
}

#[derive(Debug, Clone)]
pub enum SwarmEvent {
    OverviewUpdated,
    PostAdded(BoardPost),
    WorkerUpdated(SwarmMember),
    WorkerLogAppended(SwarmWorkerLogEntry),
}

#[derive(Debug, Clone)]
pub enum SwarmControlCmd {
    KillWorker(String),
    NudgeWorker { name: String, message: String },
}

#[derive(Clone)]
pub struct SwarmControlHandle {
    pub board: Arc<Mutex<SwarmBoard>>,
    pub tx: broadcast::Sender<SwarmEvent>,
    pub cmd_tx: mpsc::UnboundedSender<SwarmControlCmd>,
}

impl SwarmControlHandle {
    pub fn post_user_message(&self, message: &str) -> BoardPost {
        let trimmed = message.trim();
        let post = {
            let mut b = self.board.lock().unwrap_or_else(|e| e.into_inner());
            b.post_kind("user", trimmed, SwarmPostKind::User, "main")
        };
        let _ = self.tx.send(SwarmEvent::PostAdded(post.clone()));
        post
    }

    pub fn kill_worker(&self, name: &str) {
        let _ = self.cmd_tx.send(SwarmControlCmd::KillWorker(name.to_ascii_lowercase()));
    }

    pub fn nudge_worker(&self, name: &str, message: &str) {
        let _ = self.cmd_tx.send(SwarmControlCmd::NudgeWorker {
            name: name.to_ascii_lowercase(),
            message: message.to_string(),
        });
    }
}

#[derive(Debug, Clone, Default)]
pub struct SwarmBoard {
    pub title: String,
    pub goal: String,
    pub workstreams: Vec<SwarmWorkstream>,
    pub file_claims: BTreeMap<String, String>,
    pub members: Vec<SwarmMember>,
    pub posts: Vec<BoardPost>,
    pub worker_logs: BTreeMap<String, Vec<SwarmWorkerLogEntry>>,
    next_log_seq: usize,
}

impl SwarmBoard {
    pub fn post(&mut self, author: &str, content: &str) -> BoardPost {
        self.post_kind(author, content, SwarmPostKind::Chat, "main")
    }

    pub fn post_kind(
        &mut self,
        author: &str,
        content: &str,
        kind: SwarmPostKind,
        channel: &str,
    ) -> BoardPost {
        let id = self.posts.len() + 1;
        let mentions = parse_mentions(content);
        let p = BoardPost {
            id,
            author: author.to_string(),
            mentions,
            kind,
            channel: channel.to_string(),
            content: content.trim().to_string(),
            timestamp_hms: now_hms(),
            created_at_unix: now_unix(),
        };
        self.posts.push(p.clone());
        p
    }

    pub fn append_log(
        &mut self,
        worker: &str,
        kind: &str,
        label: impl Into<String>,
        detail: Option<String>,
        output: Option<String>,
    ) -> SwarmWorkerLogEntry {
        self.next_log_seq += 1;
        let entry = SwarmWorkerLogEntry {
            seq: self.next_log_seq,
            worker: worker.to_string(),
            timestamp_hms: now_hms(),
            kind: kind.to_string(),
            label: label.into(),
            detail,
            output,
        };
        let list = self.worker_logs.entry(worker.to_string()).or_default();
        list.push(entry.clone());
        if list.len() > MAX_WORKER_LOGS {
            let drop_n = list.len() - MAX_WORKER_LOGS;
            list.drain(0..drop_n);
        }
        entry
    }

    pub fn claim_file(&mut self, worker: &str, rel_path: &str) -> Result<(), String> {
        let key = normalize_claim_path(rel_path);
        if key.is_empty() {
            return Err("Empty path".to_string());
        }
        if let Some(owner) = self.file_claims.get(&key) {
            if !owner.eq_ignore_ascii_case(worker) {
                return Err(format!(
                    "`{key}` is claimed by @{owner}. Coordinate with @{owner} on the board before editing."
                ));
            }
        }
        self.file_claims.insert(key.clone(), worker.to_string());
        if let Some(m) = self.members.iter_mut().find(|m| m.name.eq_ignore_ascii_case(worker)) {
            if !m.owned_files.iter().any(|p| p == &key) {
                m.owned_files.push(key);
            }
        }
        Ok(())
    }

    pub fn release_file(&mut self, worker: &str, rel_path: &str) {
        let key = normalize_claim_path(rel_path);
        if self.file_claims.get(&key).is_some_and(|o| o.eq_ignore_ascii_case(worker)) {
            self.file_claims.remove(&key);
        }
    }

    pub fn release_all_for(&mut self, worker: &str) {
        self.file_claims.retain(|_, owner| !owner.eq_ignore_ascii_case(worker));
    }

    pub fn roster_summary(&self) -> String {
        let mut lines = Vec::new();
        for m in &self.members {
            if m.state == WorkerState::Killed {
                continue;
            }
            let role = if m.role.is_empty() { "" } else { m.role.as_str() };
            let files = if m.owned_files.is_empty() {
                String::new()
            } else {
                format!(" owns=[{}]", m.owned_files.join(", "))
            };
            lines.push(format!(
                "- @{} [{}] {role}{files}",
                m.name,
                m.state.display_name()
            ));
        }
        lines.join("\n")
    }

    pub fn format_status(&self) -> String {
        let mut lines = vec![format!(
            "Swarm: {} ({} members, {} posts)",
            if self.title.is_empty() { "untitled" } else { &self.title },
            self.members.len(),
            self.posts.len()
        )];
        if !self.goal.is_empty() {
            lines.push(format!("Goal: {}", self.goal));
        }
        if !self.workstreams.is_empty() {
            lines.push("Workstreams:".to_string());
            for ws in &self.workstreams {
                lines.push(format!(
                    "- [{}] {} ({}): {}",
                    ws.status,
                    ws.title,
                    ws.workers.join(", "),
                    ws.goal
                ));
            }
        }
        for m in &self.members {
            let br = m
                .branch
                .as_deref()
                .map(|b| format!(" branch={b}"))
                .unwrap_or_default();
            let tool = m
                .current_tool
                .as_deref()
                .map(|t| format!(" tool={t}"))
                .unwrap_or_default();
            let err = m
                .last_error
                .as_deref()
                .map(|e| format!(" err={e}"))
                .unwrap_or_default();
            let role = if m.role.is_empty() {
                String::new()
            } else {
                format!(" role=\"{}\"", m.role)
            };
            lines.push(format!(
                "- {} [{}]{role} model={} ws={}{br} step={}/{}{tool} changed={}{err}",
                m.name,
                m.state.display_name(),
                m.model,
                m.workspace.display_name(),
                m.step,
                m.max_steps,
                m.files_changed.len()
            ));
        }
        if !self.file_claims.is_empty() {
            lines.push("File claims:".to_string());
            for (path, owner) in &self.file_claims {
                lines.push(format!("- {path} -> @{owner}"));
            }
        }
        let recent_start = self.posts.len().saturating_sub(12);
        if recent_start < self.posts.len() {
            lines.push("Recent posts:".to_string());
            for p in &self.posts[recent_start..] {
                lines.push(format!(
                    "#{} [{}] {}: {}",
                    p.id,
                    p.kind.label(),
                    p.author,
                    p.content
                ));
            }
        }
        lines.join("\n")
    }

    pub fn unread_for(&self, member_name: &str, last_seen: usize) -> Vec<BoardPost> {
        let needle = member_name.to_ascii_lowercase();
        let is_coordinator = needle == "coordinator";
        self.posts
            .iter()
            .filter(|p| {
                p.id > last_seen
                    && !p.author.eq_ignore_ascii_case(member_name)
                    && (p.mentions.iter().any(|m| m == &needle || m == "all")
                        || (is_coordinator && p.author.eq_ignore_ascii_case("user")))
            })
            .cloned()
            .collect()
    }

    pub fn to_dto(&self) -> SwarmBoardDto {
        SwarmBoardDto {
            title: self.title.clone(),
            goal: self.goal.clone(),
            workstreams: self.workstreams.iter().map(SwarmWorkstream::to_dto).collect(),
            file_claims: self
                .file_claims
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            members: self.members.iter().map(SwarmMember::to_dto).collect(),
            messages: self.posts.iter().map(BoardPost::to_dto).collect(),
            worker_logs: self
                .worker_logs
                .iter()
                .map(|(k, v)| (k.clone(), v.iter().map(SwarmWorkerLogEntry::to_dto).collect()))
                .collect(),
        }
    }

    pub fn from_dto(dto: &SwarmBoardDto) -> Self {
        let mut claims = BTreeMap::new();
        for (k, v) in &dto.file_claims {
            claims.insert(k.clone(), v.clone());
        }
        let mut logs = BTreeMap::new();
        let mut max_seq = 0usize;
        for (w, entries) in &dto.worker_logs {
            let mapped: Vec<SwarmWorkerLogEntry> = entries
                .iter()
                .map(|e| {
                    max_seq = max_seq.max(e.seq);
                    SwarmWorkerLogEntry::from_dto(e)
                })
                .collect();
            logs.insert(w.clone(), mapped);
        }
        Self {
            title: dto.title.clone(),
            goal: dto.goal.clone(),
            workstreams: dto
                .workstreams
                .iter()
                .map(|w| SwarmWorkstream {
                    id: w.id.clone(),
                    title: w.title.clone(),
                    goal: w.goal.clone(),
                    workers: w.workers.clone(),
                    status: w.status.clone(),
                })
                .collect(),
            file_claims: claims,
            members: dto.members.iter().map(SwarmMember::from_dto).collect(),
            posts: dto.messages.iter().map(BoardPost::from_dto).collect(),
            worker_logs: logs,
            next_log_seq: max_seq,
        }
    }
}

fn normalize_claim_path(raw: &str) -> String {
    raw.trim()
        .replace('\\', "/")
        .trim_start_matches("./")
        .to_string()
}

/// Extracts `@name` mentions even inside markdown wrappers like `` `@worker` `` or `**@worker**'s`.
pub fn parse_mentions(content: &str) -> Vec<String> {
    let mut out = Vec::new();
    for tok in content.split_whitespace() {
        let trim_chars = |c: char| {
            matches!(
                c,
                ',' | '.' | ':' | ';' | '!' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '`' | '*' | '_' | '"' | '\'' | '<' | '>'
            )
        };
        let stripped = tok.trim_matches(trim_chars);
        let no_poss = stripped
            .strip_suffix("'s")
            .or_else(|| stripped.strip_suffix("’s"))
            .unwrap_or(stripped);
        let clean = no_poss.trim_matches(trim_chars);
        if let Some(rest) = clean.strip_prefix('@') {
            let name = rest.to_ascii_lowercase();
            if !name.is_empty()
                && name.len() <= 24
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                && !out.contains(&name)
            {
                out.push(name);
            }
        }
    }
    out
}

fn now_hms() -> String {
    crate::log::short_hms(std::time::SystemTime::now())
}

fn now_unix() -> u64 {
    crate::log::now_unix_secs()
}

fn sanitize_worker_name(raw: &str) -> Result<String> {
    let name = raw.trim().to_ascii_lowercase();
    if name.is_empty() || name.len() > 24 {
        return Err(anyhow!("Worker name must be 1-24 characters"));
    }
    if matches!(name.as_str(), "all" | "coordinator" | "user" | "monitor")
        || name.starts_with("coordinator-")
    {
        return Err(anyhow!("Reserved worker name: `{name}`"));
    }
    if !name.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(anyhow!("Worker name `{name}` must match [a-z0-9][a-z0-9_-]*"));
    }
    Ok(name)
}

fn swarm_worktrees_root(session_id: &str) -> PathBuf {
    dirs::state_dir()
        .or_else(dirs::data_local_dir)
        .unwrap_or_else(std::env::temp_dir)
        .join("kiko")
        .join("swarm")
        .join(session_id)
}

fn is_git_repo(dir: &Path) -> bool {
    Command::new("git")
        .args(["rev-parse", "--is-inside-work-tree"])
        .current_dir(dir)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn create_isolated_workspace(
    session_id: &str,
    repo_root: &Path,
    worker_name: &str,
    ws: SwarmWorkspace,
) -> (PathBuf, Option<String>, bool) {
    if ws == SwarmWorkspace::Inherit {
        return (repo_root.to_path_buf(), None, false);
    }
    let root = swarm_worktrees_root(session_id);
    let _ = std::fs::create_dir_all(&root);
    let target = root.join(worker_name);
    if target.exists() {
        let _ = std::fs::remove_dir_all(&target);
    }

    if is_git_repo(repo_root) {
        let branch = format!("kiko-swarm/{session_id}-{worker_name}");
        let ok = if ws == SwarmWorkspace::Branch {
            Command::new("git")
                .args(["worktree", "add", "-b", &branch, target.to_str().unwrap_or(""), "HEAD"])
                .current_dir(repo_root)
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
        } else {
            Command::new("git")
                .args(["worktree", "add", "--detach", target.to_str().unwrap_or(""), "HEAD"])
                .current_dir(repo_root)
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
        };
        if ok {
            return (
                target,
                if ws == SwarmWorkspace::Branch { Some(branch) } else { None },
                true,
            );
        }
    }

    let _ = std::fs::create_dir_all(&target);
    copy_dir_skip_heavy(repo_root, &target, 0);
    (target, None, false)
}

fn copy_dir_skip_heavy(src: &Path, dst: &Path, depth: usize) {
    if depth > 4 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(src) else { return };
    for ent in rd.flatten() {
        let name = ent.file_name().to_string_lossy().to_string();
        if coder_tools::SKIP_DIRS.contains(&name.as_str()) {
            continue;
        }
        let sp = ent.path();
        let dp = dst.join(&name);
        let Ok(ft) = ent.file_type() else { continue };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            let _ = std::fs::create_dir_all(&dp);
            copy_dir_skip_heavy(&sp, &dp, depth + 1);
        } else if ft.is_file() && ent.metadata().map(|m| m.len() <= 2_000_000).unwrap_or(false) {
            let _ = std::fs::copy(&sp, &dp);
        }
    }
}

fn cleanup_workspace(repo_root: &Path, workdir: &Path, is_worktree: bool, branch: Option<&str>, delete_branch: bool) {
    if workdir == repo_root {
        return;
    }
    if is_worktree {
        let _ = Command::new("git")
            .args(["worktree", "remove", "--force", workdir.to_str().unwrap_or("")])
            .current_dir(repo_root)
            .output();
        if let Some(br) = branch {
            let flag = if delete_branch { "-D" } else { "-d" };
            let _ = Command::new("git")
                .args(["branch", flag, br])
                .current_dir(repo_root)
                .output();
        }
    } else if delete_branch {
        let _ = std::fs::remove_dir_all(workdir);
    }
}

fn run_git(cwd: &Path, args: &[&str]) -> (bool, String) {
    match Command::new("git").args(args).current_dir(cwd).output() {
        Ok(o) => {
            let mut s = String::from_utf8_lossy(&o.stdout).to_string();
            let err = String::from_utf8_lossy(&o.stderr);
            if !err.trim().is_empty() {
                if !s.is_empty() {
                    s.push('\n');
                }
                s.push_str(err.trim());
            }
            (o.status.success(), s.trim().to_string())
        }
        Err(e) => (false, e.to_string()),
    }
}

pub struct SwarmRuntime {
    pub board: Arc<Mutex<SwarmBoard>>,
    pub tx: broadcast::Sender<SwarmEvent>,
    cmd_tx: mpsc::UnboundedSender<SwarmControlCmd>,
    cmd_rx: Option<mpsc::UnboundedReceiver<SwarmControlCmd>>,
    session_id: String,
    repo_root: PathBuf,
    base_cfg: Config,
    sandbox: SandboxEnforcer,
    workers: HashMap<String, JoinHandle<()>>,
    watchdog: Option<JoinHandle<()>>,
    histories: Arc<Mutex<HashMap<String, Vec<Message>>>>,
    coordinator_last_seen: usize,
}

impl Drop for SwarmRuntime {
    fn drop(&mut self) {
        if let Some(wd) = self.watchdog.take() {
            wd.abort();
        }
        for (_, h) in self.workers.drain() {
            h.abort();
        }
        let members = self
            .board
            .lock()
            .map(|b| b.members.clone())
            .unwrap_or_default();
        for m in members {
            if m.workspace != SwarmWorkspace::Inherit {
                cleanup_workspace(&self.repo_root, &m.workdir, m.is_worktree, m.branch.as_deref(), !m.is_worktree);
            }
        }
    }
}

impl SwarmRuntime {
    pub fn new(session_id: String, repo_root: PathBuf, base_cfg: Config, sandbox: SandboxEnforcer) -> Self {
        let (tx, _) = broadcast::channel(256);
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let now = now_unix();
        let mut board = SwarmBoard::default();
        board.members.push(SwarmMember {
            name: "coordinator".into(),
            role: "orchestrator".into(),
            model: base_cfg.model.clone(),
            state: WorkerState::Working,
            workspace: SwarmWorkspace::Inherit,
            workdir: repo_root.clone(),
            branch: None,
            is_worktree: false,
            owned_files: Vec::new(),
            current_task: "coordinating swarm".into(),
            current_tool: None,
            step: 0,
            max_steps: 0,
            files_changed: Vec::new(),
            started_at_unix: now,
            last_activity_unix: now,
            last_error: None,
        });
        let board = Arc::new(Mutex::new(board));

        let wd_board = Arc::clone(&board);
        let wd_tx = tx.clone();
        let watchdog = tokio::spawn(async move {
            run_watchdog_loop(wd_board, wd_tx).await;
        });

        Self {
            board,
            tx,
            cmd_tx,
            cmd_rx: Some(cmd_rx),
            session_id,
            repo_root,
            base_cfg,
            sandbox,
            workers: HashMap::new(),
            watchdog: Some(watchdog),
            histories: Arc::new(Mutex::new(HashMap::new())),
            coordinator_last_seen: 0,
        }
    }

    pub fn control_handle(&self) -> SwarmControlHandle {
        SwarmControlHandle {
            board: Arc::clone(&self.board),
            tx: self.tx.clone(),
            cmd_tx: self.cmd_tx.clone(),
        }
    }

    pub fn process_pending_commands(&mut self) {
        let mut cmds = Vec::new();
        if let Some(ref mut rx) = self.cmd_rx {
            while let Ok(c) = rx.try_recv() {
                cmds.push(c);
            }
        }
        for cmd in cmds {
            match cmd {
                SwarmControlCmd::KillWorker(name) => {
                    let _ = self.kill_worker_inner(&name);
                }
                SwarmControlCmd::NudgeWorker { name, message } => {
                    let msg = if message.trim().is_empty() {
                        format!("@{name} status check: post your progress and blockers with @coordinator.")
                    } else {
                        format!("@{name} {}", message.trim())
                    };
                    let _ = self.post_board_kind("user", &msg, SwarmPostKind::User);
                }
            }
        }
    }

    pub fn has_active_workers(&self) -> bool {
        self.board
            .lock()
            .map(|b| b.members.iter().any(|m| m.name != "coordinator" && m.state == WorkerState::Working))
            .unwrap_or(false)
    }

    fn status_with_unread(&mut self) -> String {
        self.process_pending_commands();
        let mut out = self
            .board
            .lock()
            .map(|b| b.format_status())
            .unwrap_or_default();
        let unread = self.drain_coordinator_unread();
        if !unread.is_empty() {
            out.push_str("\n\nUnread for coordinator:");
            for p in unread {
                out.push_str(&format!("\n- #{} [{}] {}: {}", p.id, p.kind.label(), p.author, p.content));
            }
        }
        out
    }

    pub fn drain_coordinator_unread(&mut self) -> Vec<BoardPost> {
        let last = self.coordinator_last_seen;
        let posts = self
            .board
            .lock()
            .map(|b| b.unread_for("coordinator", last))
            .unwrap_or_default();
        if let Some(max_id) = posts.iter().map(|p| p.id).max() {
            self.coordinator_last_seen = max_id;
        }
        posts
    }

    pub fn post_board(&self, author: &str, message: &str) -> String {
        self.post_board_kind(author, message, SwarmPostKind::Chat)
    }

    pub fn post_board_kind(&self, author: &str, message: &str, kind: SwarmPostKind) -> String {
        let post = if let Ok(mut b) = self.board.lock() {
            b.post_kind(author, message, kind, "main")
        } else {
            return "Board lock failed".into();
        };
        let _ = self.tx.send(SwarmEvent::PostAdded(post.clone()));
        let targets = if post.mentions.is_empty() {
            "(no @mentions)".to_string()
        } else {
            post.mentions.iter().map(|m| format!("@{m}")).collect::<Vec<_>>().join(" ")
        };
        format!("Posted #{} [{}] as {author} -> {targets}", post.id, post.kind.label())
    }

    pub fn handle_tool(&mut self, args: &Value, parent_history: &[Message]) -> Result<String> {
        self.process_pending_commands();
        let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("status");
        match action {
            "status" => Ok(self.status_with_unread()),
            "models" => {
                let mut models = vec![self.base_cfg.model.clone()];
                for m in &self.base_cfg.custom_models {
                    if !models.contains(&m.id) {
                        models.push(m.id.clone());
                    }
                }
                Ok(format!(
                    "Provider: {}\nConfigured model: {}\nAvailable overrides: {}",
                    self.base_cfg.provider.preset().display_name,
                    self.base_cfg.model,
                    models.join(", ")
                ))
            }
            "title" => {
                let title = args.get("title").and_then(|v| v.as_str()).unwrap_or("");
                let goal = args.get("goal").and_then(|v| v.as_str()).unwrap_or("");
                let ws_arr = args.get("workstreams").and_then(|v| v.as_array());
                if let Ok(mut b) = self.board.lock() {
                    if !title.trim().is_empty() {
                        b.title = title.trim().to_string();
                    }
                    if !goal.trim().is_empty() {
                        b.goal = goal.trim().to_string();
                    }
                    if let Some(arr) = ws_arr {
                        b.workstreams = arr
                            .iter()
                            .enumerate()
                            .filter_map(|(i, v)| {
                                let title = v.get("title").and_then(|x| x.as_str())?.trim().to_string();
                                let id = v
                                    .get("id")
                                    .and_then(|x| x.as_str())
                                    .map(|s| s.trim().to_string())
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or_else(|| format!("ws-{}", i + 1));
                                let goal = v
                                    .get("goal")
                                    .and_then(|x| x.as_str())
                                    .unwrap_or("")
                                    .trim()
                                    .to_string();
                                let workers = v
                                    .get("workers")
                                    .and_then(|x| x.as_array())
                                    .map(|a| a.iter().filter_map(|w| w.as_str().map(String::from)).collect())
                                    .unwrap_or_default();
                                let status = v
                                    .get("status")
                                    .and_then(|x| x.as_str())
                                    .unwrap_or("active")
                                    .to_string();
                                Some(SwarmWorkstream { id, title, goal, workers, status })
                            })
                            .collect();
                    }
                }
                let _ = self.tx.send(SwarmEvent::OverviewUpdated);
                Ok("Swarm board overview updated.".to_string())
            }
            "add" => self.add_workers(args, parent_history),
            "model" => {
                let target = args.get("name").and_then(|v| v.as_str()).unwrap_or("all");
                let new_model = args
                    .get("model")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&self.base_cfg.model)
                    .trim()
                    .to_string();
                let mut switched = Vec::new();
                let mut updated = Vec::new();
                if let Ok(mut b) = self.board.lock() {
                    for m in &mut b.members {
                        if m.state == WorkerState::Killed || m.name == "coordinator" {
                            continue;
                        }
                        if target == "all"
                            || m.name.eq_ignore_ascii_case(target)
                            || m.name.starts_with(&format!("{target}-"))
                        {
                            m.model = new_model.clone();
                            switched.push(m.name.clone());
                            updated.push(m.clone());
                        }
                    }
                }
                for m in updated {
                    let _ = self.tx.send(SwarmEvent::WorkerUpdated(m));
                }
                Ok(format!("Switched model to `{new_model}` for: {}", switched.join(", ")))
            }
            "diff" => self.diff_worker(args),
            "merge" => self.merge_worker(args),
            "kill" => {
                let target = args
                    .get("name")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow!("Missing `name` for kill"))?
                    .to_ascii_lowercase();
                self.kill_worker_inner(&target)
            }
            "wait" => Ok(self.status_with_unread()),
            other => Err(anyhow!("Unknown swarm action: {other}")),
        }
    }

    fn kill_worker_inner(&mut self, target: &str) -> Result<String> {
        if let Some(h) = self.workers.remove(target) {
            h.abort();
        }
        let mut found = false;
        let mut cleaned = None;
        let mut updated_member = None;
        if let Ok(mut b) = self.board.lock() {
            if let Some(m) = b.members.iter_mut().find(|m| m.name == target && m.name != "coordinator") {
                found = true;
                m.state = WorkerState::Killed;
                m.current_tool = None;
                m.last_activity_unix = now_unix();
                if m.workspace != SwarmWorkspace::Inherit {
                    cleaned = Some((m.workdir.clone(), m.is_worktree, m.branch.clone()));
                }
                updated_member = Some(m.clone());
            }
            b.release_all_for(target);
        }
        if !found {
            return Err(anyhow!("Worker `{target}` not found"));
        }
        if let Some(m) = updated_member {
            let _ = self.tx.send(SwarmEvent::WorkerUpdated(m));
        }
        if let Some((wd, is_wt, br)) = cleaned {
            cleanup_workspace(&self.repo_root, &wd, is_wt, br.as_deref(), true);
        }
        let _ = self.tx.send(SwarmEvent::OverviewUpdated);
        Ok(format!("Killed worker `{target}`."))
    }

    fn diff_worker(&self, args: &Value) -> Result<String> {
        let name = args
            .get("name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("Missing `name` for diff"))?
            .to_ascii_lowercase();
        let member = self
            .board
            .lock()
            .ok()
            .and_then(|b| b.members.iter().find(|m| m.name == name).cloned())
            .ok_or_else(|| anyhow!("Worker `{name}` not found"))?;
        if !is_git_repo(&member.workdir) {
            return Ok(format!(
                "Worker `{name}` workdir `{}` is not a git repo. Changed files: {}",
                member.workdir.display(),
                if member.files_changed.is_empty() {
                    "(none)".to_string()
                } else {
                    member.files_changed.join(", ")
                }
            ));
        }
        let (_, status) = run_git(&member.workdir, &["status", "--short"]);
        let (_, stat) = if let Some(ref br) = member.branch {
            run_git(&self.repo_root, &["diff", "--stat", &format!("HEAD...{br}")])
        } else {
            run_git(&member.workdir, &["diff", "--stat"])
        };
        let (_, commits) = if let Some(ref br) = member.branch {
            run_git(&self.repo_root, &["log", "--oneline", &format!("HEAD..{br}")])
        } else {
            (true, String::new())
        };
        Ok(format!(
            "Worker @{name} ({})\nStatus:\n{}\nCommits:\n{}\nDiff stat:\n{}",
            member.branch.as_deref().unwrap_or(member.workspace.display_name()),
            if status.is_empty() { "(clean)" } else { &status },
            if commits.is_empty() { "(none)" } else { &commits },
            if stat.is_empty() { "(none)" } else { &stat }
        ))
    }

    fn merge_worker(&mut self, args: &Value) -> Result<String> {
        let name = args
            .get("name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("Missing `name` for merge"))?
            .to_ascii_lowercase();
        let delete_after = args.get("delete_after").and_then(|v| v.as_bool()).unwrap_or(true);
        let member = self
            .board
            .lock()
            .ok()
            .and_then(|b| b.members.iter().find(|m| m.name == name).cloned())
            .ok_or_else(|| anyhow!("Worker `{name}` not found"))?;
        let Some(branch) = member.branch.clone() else {
            return Err(anyhow!(
                "Worker `{name}` is not on a git branch (ws={}). Nothing to merge.",
                member.workspace.display_name()
            ));
        };
        // Auto-commit any uncommitted edits inside the worker worktree before merging.
        let (_, status) = run_git(&member.workdir, &["status", "--short"]);
        if !status.is_empty() {
            let _ = run_git(&member.workdir, &["add", "-A"]);
            let _ = run_git(
                &member.workdir,
                &["commit", "-m", &format!("swarm({name}): save worker edits")],
            );
        }
        let (ok, out) = run_git(&self.repo_root, &["merge", "--no-ff", "--no-edit", &branch]);
        if !ok {
            let (_, conflicts) = run_git(&self.repo_root, &["diff", "--name-only", "--diff-filter=U"]);
            return Err(anyhow!(
                "Merge conflict for `{branch}`. Resolve or abort before deleting worker.\nConflicts: {conflicts}\n{out}"
            ));
        }
        if delete_after {
            let _ = self.kill_worker_inner(&name);
        }
        Ok(format!("Merged `{branch}` cleanly into repo.\n{out}"))
    }

    fn add_workers(&mut self, args: &Value, parent_history: &[Message]) -> Result<String> {
        let base_name = sanitize_worker_name(
            args.get("name")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("Missing `name` for swarm add"))?,
        )?;
        let raw_brief = args
            .get("brief")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("Missing `brief` for swarm add"))?;
        let role = args
            .get("role")
            .and_then(|v| v.as_str())
            .unwrap_or("worker")
            .trim()
            .to_string();
        let done_criteria = args
            .get("done_criteria")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let owned_files: Vec<String> = args
            .get("owned_files")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(normalize_claim_path))
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let model = args
            .get("model")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&self.base_cfg.model)
            .to_string();
        let ws = match args.get("workspace").and_then(|v| v.as_str()) {
            Some(s) => SwarmWorkspace::from_str_lossy(s),
            None if is_git_repo(&self.repo_root) && !owned_files.is_empty() => SwarmWorkspace::Branch,
            None => SwarmWorkspace::Inherit,
        };
        let fork = args.get("fork").and_then(|v| v.as_str());
        let tasks: Vec<String> = args
            .get("tasks")
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().filter_map(|v| v.as_str().map(String::from)).collect())
            .unwrap_or_default();
        let n = args.get("n").and_then(|v| v.as_u64()).unwrap_or(1).clamp(1, 6) as usize;

        let live_count = self
            .board
            .lock()
            .map(|b| b.members.iter().filter(|m| m.name != "coordinator" && m.state != WorkerState::Killed).count())
            .unwrap_or(0);
        let requested = if !tasks.is_empty() { tasks.len() } else { n };
        if live_count + requested > MAX_SWARM_WORKERS {
            return Err(anyhow!(
                "Worker cap reached ({live_count} active, max {MAX_SWARM_WORKERS}). Kill finished workers first."
            ));
        }

        let specs: Vec<(String, String)> = if !tasks.is_empty() {
            tasks
                .into_iter()
                .enumerate()
                .map(|(i, slice)| (format!("{base_name}-{}", i + 1), format!("{raw_brief}\n\nAssigned slice: {slice}")))
                .collect()
        } else if n > 1 {
            (1..=n).map(|i| (format!("{base_name}-{i}"), raw_brief.to_string())).collect()
        } else {
            vec![(base_name, raw_brief.to_string())]
        };

        let mut spawned = Vec::new();
        for (name, slice_brief) in specs {
            if self.workers.contains_key(&name) {
                return Err(anyhow!("Worker `{name}` already exists"));
            }
            let (workdir, branch, is_wt) =
                create_isolated_workspace(&self.session_id, &self.repo_root, &name, ws);

            // Sanitize fork history into a concise text handoff so workers never hallucinate coordinator-only tools.
            let initial_hist = if let Some(fk) = fork {
                if fk == "coordinator" {
                    let summary = summarize_fork_context(parent_history);
                    if summary.is_empty() {
                        Vec::new()
                    } else {
                        vec![Message::user(format!("Context from coordinator:\n{summary}"))]
                    }
                } else {
                    self.histories
                        .lock()
                        .ok()
                        .and_then(|h| h.get(fk).cloned())
                        .unwrap_or_default()
                }
            } else {
                Vec::new()
            };
            if let Ok(mut hs) = self.histories.lock() {
                hs.insert(name.clone(), initial_hist);
            }

            let mut brief_parts = vec![format!("Role: {role}")];
            if !owned_files.is_empty() {
                brief_parts.push(format!("Owned files: {}", owned_files.join(", ")));
            }
            if let Some(ref br) = branch {
                brief_parts.push(format!("Workspace: git branch `{br}` (commit changes when done)"));
            }
            if let Some(dc) = done_criteria {
                brief_parts.push(format!("Done criteria: {dc}"));
            }
            brief_parts.push(slice_brief);
            let structured_brief = brief_parts.join("\n");

            let now = now_unix();
            let (start_post, member_snapshot, post_emitted) = {
                let mut b = self.board.lock().map_err(|_| anyhow!("Board lock failed"))?;
                let last_id = b.posts.len();
                b.members.retain(|m| !(m.name == name && m.state == WorkerState::Killed));
                let member = SwarmMember {
                    name: name.clone(),
                    role: role.clone(),
                    model: model.clone(),
                    state: WorkerState::Working,
                    workspace: ws,
                    workdir: workdir.clone(),
                    branch: branch.clone(),
                    is_worktree: is_wt,
                    owned_files: owned_files.clone(),
                    current_task: slice_brief_title(&structured_brief),
                    current_tool: None,
                    step: 0,
                    max_steps: MAX_WORKER_STEPS,
                    files_changed: Vec::new(),
                    started_at_unix: now,
                    last_activity_unix: now,
                    last_error: None,
                };
                for f in &owned_files {
                    b.file_claims.entry(f.clone()).or_insert_with(|| name.clone());
                }
                b.members.push(member.clone());
                let post = b.post_kind(
                    "coordinator",
                    &format!("@{name} {structured_brief}"),
                    SwarmPostKind::Brief,
                    "main",
                );
                b.append_log(&name, "status", "spawned", Some(structured_brief.clone()), None);
                (last_id, member, post)
            };
            let _ = self.tx.send(SwarmEvent::WorkerUpdated(member_snapshot));
            let _ = self.tx.send(SwarmEvent::PostAdded(post_emitted));
            let _ = self.tx.send(SwarmEvent::OverviewUpdated);

            let board = Arc::clone(&self.board);
            let histories = Arc::clone(&self.histories);
            let rx = self.tx.subscribe();
            let tx = self.tx.clone();
            let mut w_cfg = self.base_cfg.clone();
            w_cfg.model = model.clone();
            let w_name = name.clone();
            let w_sb = self.sandbox.clone();
            let handle = tokio::spawn(async move {
                run_worker_loop(w_name, w_cfg, workdir, w_sb, board, histories, rx, tx, start_post).await;
            });
            self.workers.insert(name.clone(), handle);
            spawned.push(name);
        }

        Ok(format!(
            "Spawned {} worker(s) ({}): {}",
            spawned.len(),
            ws.display_name(),
            spawned.join(", ")
        ))
    }
}

fn slice_brief_title(s: &str) -> String {
    s.lines()
        .find(|l| !l.trim().is_empty() && !l.starts_with("Role:") && !l.starts_with("Owned files:"))
        .unwrap_or("assigned task")
        .trim()
        .chars()
        .take(64)
        .collect()
}

fn summarize_fork_context(history: &[Message]) -> String {
    history
        .iter()
        .filter(|m| matches!(m.role, crate::llm::Role::User | crate::llm::Role::Assistant) && !m.content.trim().is_empty())
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(|m| {
            let role = if m.role == crate::llm::Role::User { "user" } else { "coordinator" };
            let snippet: String = m.content.trim().chars().take(360).collect();
            format!("[{role}]: {snippet}")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

async fn run_watchdog_loop(board: Arc<Mutex<SwarmBoard>>, tx: broadcast::Sender<SwarmEvent>) {
    let mut ticker = tokio::time::interval(std::time::Duration::from_secs(15));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut nudged_posts: HashMap<String, usize> = HashMap::new();
    let mut stalled_alerted: HashMap<String, u64> = HashMap::new();

    loop {
        ticker.tick().await;
        let now = now_unix();
        let mut emitted: Vec<SwarmEvent> = Vec::new();
        {
            let Ok(mut b) = board.lock() else { continue };
            let member_names: Vec<String> = b
                .members
                .iter()
                .filter(|m| m.name != "coordinator" && m.state != WorkerState::Killed)
                .map(|m| m.name.clone())
                .collect();

            for wname in member_names {
                let Some(idx) = b.members.iter().position(|m| m.name == wname) else { continue };
                let state = b.members[idx].state;
                let last_act = b.members[idx].last_activity_unix;

                if state == WorkerState::Working
                    && now.saturating_sub(last_act) > STALL_AFTER_SECS
                    && stalled_alerted.get(&wname).copied() != Some(last_act)
                {
                    stalled_alerted.insert(wname.clone(), last_act);
                    b.members[idx].state = WorkerState::Stalled;
                    let m_clone = b.members[idx].clone();
                    let p = b.post_kind(
                        "monitor",
                        &format!(
                            "@coordinator @{wname} has been silent for {}s (tool: {}). Consider nudging or killing it.",
                            now.saturating_sub(last_act),
                            m_clone.current_tool.as_deref().unwrap_or("none")
                        ),
                        SwarmPostKind::Monitor,
                        "main",
                    );
                    let log = b.append_log(&wname, "status", "stalled (watchdog)", None, None);
                    emitted.push(SwarmEvent::WorkerUpdated(m_clone));
                    emitted.push(SwarmEvent::PostAdded(p));
                    emitted.push(SwarmEvent::WorkerLogAppended(log));
                } else if state == WorkerState::Waiting {
                    let latest_mention = b
                        .posts
                        .iter()
                        .rev()
                        .find(|p| {
                            !p.author.eq_ignore_ascii_case(&wname)
                                && !p.author.eq_ignore_ascii_case("monitor")
                                && p.mentions.iter().any(|m| m == &wname || m == "all")
                        })
                        .map(|p| (p.id, p.created_at_unix));
                    let latest_own = b
                        .posts
                        .iter()
                        .rev()
                        .find(|p| p.author.eq_ignore_ascii_case(&wname))
                        .map(|p| p.id)
                        .unwrap_or(0);
                    if let Some((pid, ts)) = latest_mention {
                        if pid > latest_own
                            && now.saturating_sub(ts) > UNANSWERED_MENTION_SECS
                            && nudged_posts.get(&wname).copied() != Some(pid)
                        {
                            nudged_posts.insert(wname.clone(), pid);
                            let p = b.post_kind(
                                "monitor",
                                &format!("@{wname} unanswered mention #{pid}. Reply or report status to @coordinator."),
                                SwarmPostKind::Monitor,
                                "main",
                            );
                            emitted.push(SwarmEvent::PostAdded(p));
                        }
                    }
                }
            }
        }
        for ev in emitted {
            let _ = tx.send(ev);
        }
    }
}

fn worker_tools() -> Vec<ToolDef> {
    vec![
        ToolDef {
            name: "read_file".into(),
            description: "Read file with line numbers.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "start_line": { "type": "integer" },
                    "end_line": { "type": "integer" }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "edit_file".into(),
            description: "Replace exact text snippet in a file (preferred over full overwrite).".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "old_text": { "type": "string" },
                    "new_text": { "type": "string" }
                },
                "required": ["path", "old_text", "new_text"],
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "write_file".into(),
            description: "Create or overwrite a file in worker workspace.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "content": { "type": "string" }
                },
                "required": ["path", "content"],
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "list_dir".into(),
            description: "List files and directories inside workspace.".into(),
            parameters: json!({
                "type": "object",
                "properties": { "path": { "type": "string" } },
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "glob_files".into(),
            description: "Find files matching a glob pattern inside workspace.".into(),
            parameters: json!({
                "type": "object",
                "properties": { "pattern": { "type": "string" } },
                "required": ["pattern"],
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "grep_search".into(),
            description: "Regex search across worker workspace.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "pattern": { "type": "string" },
                    "glob": { "type": "string" }
                },
                "required": ["pattern"],
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "run_shell".into(),
            description: "Run a non-sudo build/test/git command inside worker workspace.".into(),
            parameters: json!({
                "type": "object",
                "properties": { "command": { "type": "string" } },
                "required": ["command"],
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "claim_file".into(),
            description: "Claim or release exclusive ownership of a file path before editing in shared workspaces.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "release": { "type": "boolean" }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "read_board".into(),
            description: "Read the live swarm roster, file claims, and recent board posts.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "since": { "type": "integer" },
                    "limit": { "type": "integer" }
                },
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "post_board".into(),
            description: "Post a message to the shared swarm board (@peer to collaborate, @coordinator when done).".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "message": { "type": "string" },
                    "kind": { "type": "string", "enum": ["chat", "question", "handoff", "claim", "result", "blocker"] }
                },
                "required": ["message"],
                "additionalProperties": false
            }),
        },
    ]
}

fn update_member(
    board: &Arc<Mutex<SwarmBoard>>,
    tx: &broadcast::Sender<SwarmEvent>,
    name: &str,
    f: impl FnOnce(&mut SwarmMember),
) -> Option<SwarmMember> {
    let updated = {
        let mut b = board.lock().ok()?;
        let m = b.members.iter_mut().find(|m| m.name == name)?;
        if m.state == WorkerState::Killed {
            return None;
        }
        f(m);
        m.last_activity_unix = now_unix();
        m.clone()
    };
    let _ = tx.send(SwarmEvent::WorkerUpdated(updated.clone()));
    Some(updated)
}

fn emit_worker_log(
    board: &Arc<Mutex<SwarmBoard>>,
    tx: &broadcast::Sender<SwarmEvent>,
    name: &str,
    kind: &str,
    label: impl Into<String>,
    detail: Option<String>,
    output: Option<String>,
) {
    if let Ok(mut b) = board.lock() {
        let e = b.append_log(name, kind, label, detail, output);
        let _ = tx.send(SwarmEvent::WorkerLogAppended(e));
    }
}

async fn run_worker_loop(
    name: String,
    mut cfg: Config,
    workdir: PathBuf,
    sandbox: SandboxEnforcer,
    board: Arc<Mutex<SwarmBoard>>,
    histories: Arc<Mutex<HashMap<String, Vec<Message>>>>,
    mut rx: broadcast::Receiver<SwarmEvent>,
    tx: broadcast::Sender<SwarmEvent>,
    mut last_seen: usize,
) {
    let cwd = workdir.to_string_lossy().to_string();
    let tools = worker_tools();

    loop {
        let unread = board
            .lock()
            .map(|b| b.unread_for(&name, last_seen))
            .unwrap_or_default();

        if unread.is_empty() {
            let is_killed = board
                .lock()
                .ok()
                .and_then(|b| b.members.iter().find(|m| m.name == name).map(|m| m.state))
                .is_none_or(|s| s == WorkerState::Killed);
            if is_killed {
                break;
            }
            let _ = update_member(&board, &tx, &name, |m| {
                if m.state == WorkerState::Working {
                    m.state = WorkerState::Waiting;
                }
                m.current_tool = None;
            });
            loop {
                match rx.recv().await {
                    Ok(SwarmEvent::PostAdded(_)) => break,
                    Ok(_) => continue,
                    Err(broadcast::error::RecvError::Lagged(_)) => break,
                    Err(broadcast::error::RecvError::Closed) => return,
                }
            }
            continue;
        }

        let (title, goal, roster, branch, ws_name) = match board.lock() {
            Ok(mut b) => {
                let title = b.title.clone();
                let goal = b.goal.clone();
                let roster = b.roster_summary();
                let Some(m) = b.members.iter_mut().find(|m| m.name == name) else {
                    break;
                };
                if m.state == WorkerState::Killed {
                    break;
                }
                m.state = WorkerState::Working;
                m.step = 0;
                m.last_activity_unix = now_unix();
                cfg.model = m.model.clone();
                let br = m.branch.clone();
                let ws_n = m.workspace.display_name().to_string();
                let m_snap = m.clone();
                drop(b);
                let _ = tx.send(SwarmEvent::WorkerUpdated(m_snap));
                (title, goal, roster, br, ws_n)
            }
            Err(_) => break,
        };
        let max_id = unread.iter().map(|p| p.id).max().unwrap_or(last_seen);
        last_seen = max_id;

        let branch_rule = if let Some(ref br) = branch {
            format!("You are on isolated git branch `{br}`. Run `git add -A && git commit -m \"...\"` before finishing so edits survive.")
        } else {
            format!("Workspace mode is `{ws_name}`. Call `claim_file` before editing shared files.")
        };
        let sys = format!(
            "You are swarm worker `@{name}` in `{cwd}`.\n\
             Swarm: {title}\nGoal: {goal}\n{branch_rule}\n\
             Active peers:\n{roster}\n\n\
             Rules:\n\
             - Use `edit_file` for edits, `read_board` to check peer updates, and `@peer` in `post_board` when you need an interface/answer from another worker.\n\
             - Verify your changes with `run_shell` when applicable.\n\
             - When done, call `post_board(kind=\"result\", message=\"@coordinator STATUS: done | FILES: ... | CHECKS: ... | NEXT: ...\")` and stop."
        );

        let client = match LlmClient::new(cfg.clone()) {
            Ok(c) => c,
            Err(e) => {
                let err_s = format!("LLM init failed: {e}");
                let _ = update_member(&board, &tx, &name, |m| {
                    m.state = WorkerState::Error;
                    m.last_error = Some(err_s.clone());
                });
                emit_worker_log(&board, &tx, &name, "error", err_s.clone(), None, None);
                if let Ok(mut b) = board.lock() {
                    let p = b.post_kind(&name, &format!("@coordinator {err_s}"), SwarmPostKind::Blocker, "main");
                    let _ = tx.send(SwarmEvent::PostAdded(p));
                }
                break;
            }
        };

        let prompt = unread
            .iter()
            .map(|p| format!("[#{} {} {}]: {}", p.id, p.kind.label(), p.author, p.content))
            .collect::<Vec<_>>()
            .join("\n");

        let mut msgs = histories
            .lock()
            .ok()
            .and_then(|h| h.get(&name).cloned())
            .unwrap_or_default();
        msgs.push(Message::user(prompt));

        let mut posted_this_turn = false;
        let mut reported_result = false;
        let mut hit_error = false;

        for step in 1..=MAX_WORKER_STEPS {
            let _ = update_member(&board, &tx, &name, |m| {
                m.step = step;
                m.current_tool = Some("thinking".into());
            });
            let _ = trim::compact_old_tool_messages(&mut msgs, 6, 400);

            if step == MAX_WORKER_STEPS - 2 {
                msgs.push(Message::user(
                    "Wrap-up: 2 steps remaining. Commit if on a git branch and call post_board(kind=\"result\") to @coordinator now.",
                ));
            }

            let resp = match client
                .chat_with_options(&sys, &msgs, &tools, Some(4096), None)
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    hit_error = true;
                    let err_s = format!("{e}");
                    let short: String = err_s.chars().take(280).collect();
                    let _ = update_member(&board, &tx, &name, |m| {
                        m.state = WorkerState::Error;
                        m.last_error = Some(short.clone());
                        m.current_tool = None;
                    });
                    emit_worker_log(&board, &tx, &name, "error", "LLM error", Some(short.clone()), None);
                    if let Ok(mut b) = board.lock() {
                        let p = b.post_kind(
                            &name,
                            &format!("@coordinator LLM error: {short}"),
                            SwarmPostKind::Blocker,
                            "main",
                        );
                        let _ = tx.send(SwarmEvent::PostAdded(p));
                    }
                    break;
                }
            };

            if !resp.text.trim().is_empty() {
                let preview: String = resp.text.trim().chars().take(180).collect();
                emit_worker_log(&board, &tx, &name, "thought", preview, None, Some(resp.text.clone()));
            }
            msgs.push(Message::assistant(resp.text.clone(), resp.tool_calls.clone()));

            if resp.tool_calls.is_empty() {
                if !posted_this_turn && !resp.text.trim().is_empty() {
                    let msg = format!(
                        "@coordinator {}",
                        resp.text.trim().chars().take(800).collect::<String>()
                    );
                    if let Ok(mut b) = board.lock() {
                        let p = b.post_kind(&name, &msg, SwarmPostKind::Result, "main");
                        let _ = tx.send(SwarmEvent::PostAdded(p));
                    }
                    reported_result = true;
                }
                break;
            }

            for tc in &resp.tool_calls {
                let _ = update_member(&board, &tx, &name, |m| {
                    m.current_tool = Some(tc.name.clone());
                });
                let detail = tc
                    .arguments
                    .get("path")
                    .or_else(|| tc.arguments.get("pattern"))
                    .or_else(|| tc.arguments.get("command"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.chars().take(80).collect::<String>());
                emit_worker_log(&board, &tx, &name, "tool_start", tc.name.clone(), detail.clone(), None);

                let out = match tc.name.as_str() {
                    "read_file" => {
                        let p = tc.arguments.get("path").and_then(|v| v.as_str()).unwrap_or("");
                        if let Err(err) = sandbox.resolve_path(Path::new(&cwd), p, false) {
                            format!("Blocked: {err}")
                        } else {
                            let s = tc.arguments.get("start_line").and_then(|v| v.as_u64()).map(|n| n as usize);
                            let e = tc.arguments.get("end_line").and_then(|v| v.as_u64()).map(|n| n as usize);
                            coder_tools::read_file_lines(&cwd, p, s, e)
                                .map(|(t, _)| t.chars().take(8000).collect())
                                .unwrap_or_else(|err| format!("Error: {err}"))
                        }
                    }
                    "edit_file" => {
                        let p = tc.arguments.get("path").and_then(|v| v.as_str()).unwrap_or("");
                        let old_t = tc.arguments.get("old_text").and_then(|v| v.as_str()).unwrap_or("");
                        let new_t = tc.arguments.get("new_text").and_then(|v| v.as_str()).unwrap_or("");
                        if let Err(err) = sandbox.resolve_path(Path::new(&cwd), p, true) {
                            format!("Blocked: {err}")
                        } else {
                            let claim = board.lock().ok().map(|mut b| b.claim_file(&name, p));
                            match claim {
                                Some(Err(msg)) => format!("Blocked: {msg}"),
                                _ => {
                                    let res = coder_tools::edit_file_multi(
                                        &cwd,
                                        p,
                                        &[(old_t.to_string(), new_t.to_string())],
                                        &format!("swarm:{name}"),
                                    );
                                    match res {
                                        Ok((msg, _, _)) => {
                                            let norm = normalize_claim_path(p);
                                            let _ = update_member(&board, &tx, &name, |m| {
                                                if !m.files_changed.contains(&norm) {
                                                    m.files_changed.push(norm);
                                                }
                                            });
                                            msg
                                        }
                                        Err(e) => format!("Error: {e}"),
                                    }
                                }
                            }
                        }
                    }
                    "write_file" => {
                        let p = tc.arguments.get("path").and_then(|v| v.as_str()).unwrap_or("");
                        if let Err(err) = sandbox.resolve_path(Path::new(&cwd), p, true) {
                            format!("Blocked: {err}")
                        } else {
                            let claim = board.lock().ok().map(|mut b| b.claim_file(&name, p));
                            match claim {
                                Some(Err(msg)) => format!("Blocked: {msg}"),
                                _ => {
                                    let c = tc.arguments.get("content").and_then(|v| v.as_str()).unwrap_or("");
                                    coder_tools::write_file_atomic(&cwd, p, c, &format!("swarm:{name}"))
                                        .map(|(m, _, _)| {
                                            let norm = normalize_claim_path(p);
                                            let _ = update_member(&board, &tx, &name, |mem| {
                                                if !mem.files_changed.contains(&norm) {
                                                    mem.files_changed.push(norm);
                                                }
                                            });
                                            m
                                        })
                                        .unwrap_or_else(|err| format!("Error: {err}"))
                                }
                            }
                        }
                    }
                    "list_dir" => {
                        let p = tc.arguments.get("path").and_then(|v| v.as_str()).unwrap_or(".");
                        if let Err(err) = sandbox.resolve_path(Path::new(&cwd), p, false) {
                            format!("Blocked: {err}")
                        } else {
                            coder_tools::list_dir_tree(&cwd, Some(p), 2)
                                .unwrap_or_else(|err| format!("Error: {err}"))
                        }
                    }
                    "glob_files" => {
                        let pat = tc.arguments.get("pattern").and_then(|v| v.as_str()).unwrap_or("*");
                        coder_tools::glob_files(&cwd, pat, None, 120)
                            .map(|v| if v.is_empty() { "(no matches)".to_string() } else { v.join("\n") })
                            .unwrap_or_else(|err| format!("Error: {err}"))
                    }
                    "grep_search" => {
                        let pat = tc.arguments.get("pattern").and_then(|v| v.as_str()).unwrap_or("");
                        let g = tc.arguments.get("glob").and_then(|v| v.as_str());
                        coder_tools::grep_search(&cwd, pat, None, g, 60)
                            .unwrap_or_else(|err| format!("Error: {err}"))
                    }
                    "run_shell" => {
                        let cmd = tc.arguments.get("command").and_then(|v| v.as_str()).unwrap_or("");
                        if let Err(e) = sandbox.check_shell(cmd) {
                            format!("Blocked: {e}")
                        } else if crate::agent::guard::is_catastrophic_command(&cmd.to_lowercase()) {
                            "Blocked: catastrophic command denied".to_string()
                        } else if crate::agent::runner::command_uses_sudo(cmd) {
                            "Blocked: workers cannot run privileged commands".to_string()
                        } else {
                            coder_tools::run_code_exec("bash", cmd, &cwd, 60)
                                .await
                                .map(|(o, code)| format!("exit {code}\n{}", o.chars().take(4000).collect::<String>()))
                                .unwrap_or_else(|err| format!("Error: {err}"))
                        }
                    }
                    "claim_file" => {
                        let p = tc.arguments.get("path").and_then(|v| v.as_str()).unwrap_or("");
                        let release = tc.arguments.get("release").and_then(|v| v.as_bool()).unwrap_or(false);
                        if let Ok(mut b) = board.lock() {
                            if release {
                                b.release_file(&name, p);
                                let _ = tx.send(SwarmEvent::OverviewUpdated);
                                format!("Released `{p}`")
                            } else {
                                match b.claim_file(&name, p) {
                                    Ok(()) => {
                                        let _ = tx.send(SwarmEvent::OverviewUpdated);
                                        format!("Claimed `{p}`")
                                    }
                                    Err(msg) => msg,
                                }
                            }
                        } else {
                            "Board lock error".to_string()
                        }
                    }
                    "read_board" => {
                        let since = tc.arguments.get("since").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                        let limit = tc.arguments.get("limit").and_then(|v| v.as_u64()).unwrap_or(15).clamp(1, 50) as usize;
                        if let Ok(b) = board.lock() {
                            let mut posts: Vec<String> = b
                                .posts
                                .iter()
                                .filter(|p| p.id > since)
                                .rev()
                                .take(limit)
                                .map(|p| format!("#{} [{}] {}: {}", p.id, p.kind.label(), p.author, p.content))
                                .collect();
                            posts.reverse();
                            format!(
                                "Roster:\n{}\n\nRecent posts:\n{}",
                                b.roster_summary(),
                                if posts.is_empty() { "(none)".to_string() } else { posts.join("\n") }
                            )
                        } else {
                            "Board lock error".to_string()
                        }
                    }
                    "post_board" => {
                        posted_this_turn = true;
                        let msg = tc.arguments.get("message").and_then(|v| v.as_str()).unwrap_or("");
                        let kind = tc
                            .arguments
                            .get("kind")
                            .and_then(|v| v.as_str())
                            .map(SwarmPostKind::from_str_lossy)
                            .unwrap_or(SwarmPostKind::Chat);
                        if kind == SwarmPostKind::Result {
                            reported_result = true;
                        }
                        if let Ok(mut b) = board.lock() {
                            let p = b.post_kind(&name, msg, kind, "main");
                            let _ = tx.send(SwarmEvent::PostAdded(p.clone()));
                            format!("Posted #{} [{}]", p.id, p.kind.label())
                        } else {
                            "Board lock error".to_string()
                        }
                    }
                    other => format!("Unknown worker tool: {other}"),
                };

                let out_preview: String = out.chars().take(180).collect();
                emit_worker_log(
                    &board,
                    &tx,
                    &name,
                    "tool_done",
                    tc.name.clone(),
                    Some(out_preview),
                    Some(out.chars().take(4000).collect()),
                );
                msgs.push(Message::tool_result(tc.id.clone(), tc.name.clone(), out));
            }

            if reported_result && !resp.tool_calls.iter().any(|tc| tc.name != "post_board") {
                break;
            }
        }

        if !hit_error && !posted_this_turn {
            // Never exit the step loop silently: report partial progress to @coordinator.
            let changed = board
                .lock()
                .ok()
                .and_then(|b| b.members.iter().find(|m| m.name == name).map(|m| m.files_changed.clone()))
                .unwrap_or_default();
            if let Ok(mut b) = board.lock() {
                let p = b.post_kind(
                    &name,
                    &format!(
                        "@coordinator hit step cap ({MAX_WORKER_STEPS}) without final post. Changed files: {}",
                        if changed.is_empty() { "none".to_string() } else { changed.join(", ") }
                    ),
                    SwarmPostKind::Blocker,
                    "main",
                );
                let _ = tx.send(SwarmEvent::PostAdded(p));
            }
        }

        if !hit_error {
            let next_state = if reported_result {
                WorkerState::Done
            } else {
                WorkerState::Waiting
            };
            let _ = update_member(&board, &tx, &name, |m| {
                m.state = next_state;
                m.current_tool = None;
            });
        }

        if let Ok(mut hs) = histories.lock() {
            hs.insert(name.clone(), msgs);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn board_mentions_handle_markdown_and_unread_routing() {
        let mut board = SwarmBoard::default();
        board.title = "refactor".into();
        board.goal = "split parser".into();
        board.post("coordinator", "`@worker-1` inspect lexer.rs, **@worker-2**'s tests");
        board.post("worker-1", "@coordinator lexer looks clean");
        board.post("user", "focus on edge cases");

        let w1 = board.unread_for("worker-1", 0);
        assert_eq!(w1.len(), 1);
        assert!(w1[0].content.contains("lexer.rs"));
        let w2 = board.unread_for("worker-2", 0);
        assert_eq!(w2.len(), 1);
        let coord = board.unread_for("coordinator", 0);
        assert_eq!(coord.len(), 2, "coordinator receives @coordinator and user posts");
        assert_eq!(coord[0].author, "worker-1");
        assert_eq!(coord[1].author, "user");
    }

    #[test]
    fn claim_file_prevents_conflicting_owners() {
        let mut board = SwarmBoard::default();
        assert!(board.claim_file("w1", "./src/lib.rs").is_ok());
        assert!(board.claim_file("w1", "src/lib.rs").is_ok());
        assert!(board.claim_file("w2", "src/lib.rs").is_err());
        board.release_file("w1", "src/lib.rs");
        assert!(board.claim_file("w2", "src/lib.rs").is_ok());
    }

    #[test]
    fn sanitize_worker_name_blocks_reserved() {
        assert!(sanitize_worker_name("all").is_err());
        assert!(sanitize_worker_name("coordinator").is_err());
        assert!(sanitize_worker_name("user").is_err());
        assert!(sanitize_worker_name("monitor").is_err());
        assert!(sanitize_worker_name("coordinator-1").is_err());
        assert_eq!(sanitize_worker_name("Coder-1").unwrap(), "coder-1");
    }

    #[test]
    fn git_worktree_share_and_branch_lifecycle() {
        let dir = std::env::temp_dir().join(format!("kiko_swarm_git_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let run = |args: &[&str]| {
            Command::new("git").args(args).current_dir(&dir).output().unwrap()
        };
        run(&["init", "-q"]);
        run(&["config", "user.email", "kiko@local"]);
        run(&["config", "user.name", "kiko"]);
        std::fs::write(dir.join("README.md"), "hi\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "init"]);

        let (wt_dir, br, is_wt) = create_isolated_workspace("test01", &dir, "w1", SwarmWorkspace::Branch);
        assert!(wt_dir.is_dir());
        assert!(wt_dir.join("README.md").is_file());
        assert!(br.is_some());
        cleanup_workspace(&dir, &wt_dir, is_wt, br.as_deref(), true);
        assert!(!wt_dir.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
