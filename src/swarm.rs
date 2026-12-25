use crate::coder_tools;
use crate::config::Config;
use crate::llm::{LlmClient, Message, ToolDef};
use crate::sandbox::SandboxEnforcer;
use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerState {
    Waiting,
    Working,
    Killed,
}

impl WorkerState {
    pub fn display_name(self) -> &'static str {
        match self {
            WorkerState::Waiting => "waiting",
            WorkerState::Working => "working",
            WorkerState::Killed => "killed",
        }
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

#[derive(Debug, Clone)]
pub struct SwarmMember {
    pub name: String,
    pub model: String,
    pub state: WorkerState,
    pub workspace: SwarmWorkspace,
    pub workdir: PathBuf,
    pub branch: Option<String>,
    pub is_worktree: bool,
}

#[derive(Debug, Clone)]
pub struct BoardPost {
    pub id: usize,
    pub author: String,
    pub mentions: Vec<String>,
    pub content: String,
    pub timestamp_hms: String,
}

#[derive(Debug, Clone, Default)]
pub struct SwarmBoard {
    pub title: String,
    pub goal: String,
    pub members: Vec<SwarmMember>,
    pub posts: Vec<BoardPost>,
}

impl SwarmBoard {
    pub fn post(&mut self, author: &str, content: &str) -> BoardPost {
        let id = self.posts.len() + 1;
        let mentions = parse_mentions(content);
        let p = BoardPost {
            id,
            author: author.to_string(),
            mentions,
            content: content.trim().to_string(),
            timestamp_hms: now_hms(),
        };
        self.posts.push(p.clone());
        p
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
        for m in &self.members {
            let br = m
                .branch
                .as_deref()
                .map(|b| format!(" branch={b}"))
                .unwrap_or_default();
            lines.push(format!(
                "- {} [{}] model={} ws={}{br} dir={}",
                m.name,
                m.state.display_name(),
                m.model,
                m.workspace.display_name(),
                m.workdir.display()
            ));
        }
        let recent_start = self.posts.len().saturating_sub(8);
        if recent_start < self.posts.len() {
            lines.push("Recent posts:".to_string());
            for p in &self.posts[recent_start..] {
                lines.push(format!("#{} {}: {}", p.id, p.author, p.content));
            }
        }
        lines.join("\n")
    }

    pub fn unread_for(&self, member_name: &str, last_seen: usize) -> Vec<BoardPost> {
        let needle = member_name.to_ascii_lowercase();
        self.posts
            .iter()
            .filter(|p| {
                p.id > last_seen
                    && !p.author.eq_ignore_ascii_case(member_name)
                    && (p.mentions.iter().any(|m| m == &needle || m == "all"))
            })
            .cloned()
            .collect()
    }
}

pub fn parse_mentions(content: &str) -> Vec<String> {
    let mut out = Vec::new();
    for tok in content.split_whitespace() {
        let clean = tok.trim_matches(|c: char| matches!(c, ',' | '.' | ':' | ';' | '!' | '?' | '(' | ')' | '[' | ']'));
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

fn sanitize_worker_name(raw: &str) -> Result<String> {
    let name = raw.trim().to_ascii_lowercase();
    if name.is_empty() || name.len() > 24 {
        return Err(anyhow!("Worker name must be 1-24 characters"));
    }
    if matches!(name.as_str(), "all" | "coordinator") || name.starts_with("coordinator-") {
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
        if ws == SwarmWorkspace::Branch {
            let branch = format!("kiko-swarm/{session_id}-{worker_name}");
            let ok = Command::new("git")
                .args(["worktree", "add", "-b", &branch, target.to_str().unwrap_or(""), "HEAD"])
                .current_dir(repo_root)
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false);
            if ok {
                return (target, Some(branch), true);
            }
        } else {
            let ok = Command::new("git")
                .args(["worktree", "add", "--detach", target.to_str().unwrap_or(""), "HEAD"])
                .current_dir(repo_root)
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false);
            if ok {
                return (target, None, true);
            }
        }
    }

    // Fallback for non-git workspaces: copy directory shallowly into isolated folder.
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
        let ft = match ent.file_type() {
            Ok(ft) => ft,
            Err(_) => continue,
        };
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
            // Only remove unmerged branches on explicit worker kill; Drop preserves branch commits.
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

pub struct SwarmRuntime {
    pub board: Arc<Mutex<SwarmBoard>>,
    tx: broadcast::Sender<usize>,
    session_id: String,
    repo_root: PathBuf,
    base_cfg: Config,
    sandbox: SandboxEnforcer,
    workers: HashMap<String, JoinHandle<()>>,
    histories: Arc<Mutex<HashMap<String, Vec<Message>>>>,
    coordinator_last_seen: usize,
}

impl Drop for SwarmRuntime {
    fn drop(&mut self) {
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
        let (tx, _) = broadcast::channel(64);
        let mut board = SwarmBoard::default();
        board.members.push(SwarmMember {
            name: "coordinator".into(),
            model: base_cfg.model.clone(),
            state: WorkerState::Working,
            workspace: SwarmWorkspace::Inherit,
            workdir: repo_root.clone(),
            branch: None,
            is_worktree: false,
        });
        Self {
            board: Arc::new(Mutex::new(board)),
            tx,
            session_id,
            repo_root,
            base_cfg,
            sandbox,
            workers: HashMap::new(),
            histories: Arc::new(Mutex::new(HashMap::new())),
            coordinator_last_seen: 0,
        }
    }

    fn status_with_unread(&mut self) -> String {
        let mut out = self
            .board
            .lock()
            .map(|b| b.format_status())
            .unwrap_or_default();
        let unread = self.drain_coordinator_unread();
        if !unread.is_empty() {
            out.push_str("\n\nUnread for coordinator:");
            for p in unread {
                out.push_str(&format!("\n- #{} {}: {}", p.id, p.author, p.content));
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
        let post = if let Ok(mut b) = self.board.lock() {
            b.post(author, message)
        } else {
            return "Board lock failed".into();
        };
        let _ = self.tx.send(post.id);
        let targets = if post.mentions.is_empty() {
            "(no @mentions)".to_string()
        } else {
            post.mentions.iter().map(|m| format!("@{m}")).collect::<Vec<_>>().join(" ")
        };
        format!("Posted #{} as {author} -> {targets}", post.id)
    }

    pub fn handle_tool(&mut self, args: &Value, parent_history: &[Message]) -> Result<String> {
        let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("status");
        match action {
            "status" => Ok(self.status_with_unread()),
            "models" => Ok(format!(
                "Default model: {} (provider: {}). Pass any provider model id in `model`.",
                self.base_cfg.model,
                self.base_cfg.provider.preset().display_name
            )),
            "title" => {
                let title = args.get("title").and_then(|v| v.as_str()).unwrap_or("");
                let goal = args.get("goal").and_then(|v| v.as_str()).unwrap_or("");
                if let Ok(mut b) = self.board.lock() {
                    if !title.trim().is_empty() {
                        b.title = title.trim().to_string();
                    }
                    if !goal.trim().is_empty() {
                        b.goal = goal.trim().to_string();
                    }
                }
                Ok("Swarm board title updated.".to_string())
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
                        }
                    }
                }
                Ok(format!("Switched model to `{new_model}` for: {}", switched.join(", ")))
            }
            "kill" => {
                let target = args
                    .get("name")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow!("Missing `name` for kill"))?
                    .to_ascii_lowercase();
                if let Some(h) = self.workers.remove(&target) {
                    h.abort();
                }
                let mut found = false;
                let mut cleaned = None;
                if let Ok(mut b) = self.board.lock() {
                    if let Some(m) = b.members.iter_mut().find(|m| m.name == target && m.name != "coordinator") {
                        found = true;
                        m.state = WorkerState::Killed;
                        if m.workspace != SwarmWorkspace::Inherit {
                            cleaned = Some((m.workdir.clone(), m.is_worktree, m.branch.clone()));
                        }
                    }
                }
                if !found {
                    return Err(anyhow!("Worker `{target}` not found"));
                }
                if let Some((wd, is_wt, br)) = cleaned {
                    cleanup_workspace(&self.repo_root, &wd, is_wt, br.as_deref(), true);
                }
                Ok(format!("Killed worker `{target}`."))
            }
            other => Err(anyhow!("Unknown swarm action: {other}")),
        }
    }

    fn add_workers(&mut self, args: &Value, parent_history: &[Message]) -> Result<String> {
        let base_name = sanitize_worker_name(
            args.get("name")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("Missing `name` for swarm add"))?,
        )?;
        let brief = args
            .get("brief")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("Missing `brief` for swarm add"))?;
        let model = args
            .get("model")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&self.base_cfg.model)
            .to_string();
        let ws = SwarmWorkspace::from_str_lossy(
            args.get("workspace").and_then(|v| v.as_str()).unwrap_or("inherit"),
        );
        let fork = args.get("fork").and_then(|v| v.as_str());
        let tasks: Vec<String> = args
            .get("tasks")
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().filter_map(|v| v.as_str().map(String::from)).collect())
            .unwrap_or_default();
        let n = args.get("n").and_then(|v| v.as_u64()).unwrap_or(1).clamp(1, 6) as usize;

        let specs: Vec<(String, String)> = if !tasks.is_empty() {
            tasks
                .into_iter()
                .enumerate()
                .map(|(i, slice)| (format!("{base_name}-{}", i + 1), format!("{brief}\n\nAssigned slice: {slice}")))
                .collect()
        } else if n > 1 {
            (1..=n).map(|i| (format!("{base_name}-{i}"), brief.to_string())).collect()
        } else {
            vec![(base_name, brief.to_string())]
        };

        let mut spawned = Vec::new();
        for (name, worker_brief) in specs {
            if self.workers.contains_key(&name) {
                return Err(anyhow!("Worker `{name}` already exists"));
            }
            let (workdir, branch, is_wt) =
                create_isolated_workspace(&self.session_id, &self.repo_root, &name, ws);

            let mut initial_hist = if let Some(fk) = fork {
                if fk == "coordinator" {
                    parent_history.to_vec()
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
            while initial_hist
                .last()
                .is_some_and(|m| m.role == crate::llm::Role::Assistant && !m.tool_calls.is_empty())
            {
                initial_hist.pop();
            }
            if let Ok(mut hs) = self.histories.lock() {
                hs.insert(name.clone(), initial_hist);
            }

            let start_post = {
                let mut b = self.board.lock().map_err(|_| anyhow!("Board lock failed"))?;
                let last_id = b.posts.len();
                b.members.retain(|m| !(m.name == name && m.state == WorkerState::Killed));
                b.members.push(SwarmMember {
                    name: name.clone(),
                    model: model.clone(),
                    state: WorkerState::Working,
                    workspace: ws,
                    workdir: workdir.clone(),
                    branch,
                    is_worktree: is_wt,
                });
                let post = b.post("coordinator", &format!("@{name} {worker_brief}"));
                let _ = self.tx.send(post.id);
                last_id
            };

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
            name: "write_file".into(),
            description: "Write or overwrite a file in worker workspace.".into(),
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
            description: "Run a non-sudo build/test/inspection command inside worker workspace.".into(),
            parameters: json!({
                "type": "object",
                "properties": { "command": { "type": "string" } },
                "required": ["command"],
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "post_board".into(),
            description: "Post status or result to the shared swarm board (mention @coordinator when done).".into(),
            parameters: json!({
                "type": "object",
                "properties": { "message": { "type": "string" } },
                "required": ["message"],
                "additionalProperties": false
            }),
        },
    ]
}

async fn run_worker_loop(
    name: String,
    mut cfg: Config,
    workdir: PathBuf,
    sandbox: SandboxEnforcer,
    board: Arc<Mutex<SwarmBoard>>,
    histories: Arc<Mutex<HashMap<String, Vec<Message>>>>,
    mut rx: broadcast::Receiver<usize>,
    tx: broadcast::Sender<usize>,
    mut last_seen: usize,
) {
    let cwd = workdir.to_string_lossy().to_string();
    let sys = format!(
        "You are swarm worker `{name}` working in `{cwd}`.\n\
         Complete your assigned brief using your tools, verify your work, then call `post_board` with \
         `@coordinator` and a concise factual report (files changed, checks run, result). \
         Do not loop after posting your report; return a short final message."
    );
    let tools = worker_tools();

    loop {
        let unread = board
            .lock()
            .map(|b| b.unread_for(&name, last_seen))
            .unwrap_or_default();

        if unread.is_empty() {
            if let Ok(mut b) = board.lock() {
                if let Some(m) = b.members.iter_mut().find(|m| m.name == name) {
                    if m.state == WorkerState::Killed {
                        break;
                    }
                    m.state = WorkerState::Waiting;
                }
            }
            match rx.recv().await {
                Ok(_) => continue,
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }

        // Refresh model if coordinator switched it while waiting.
        if let Ok(mut b) = board.lock() {
            if let Some(m) = b.members.iter_mut().find(|m| m.name == name) {
                if m.state == WorkerState::Killed {
                    break;
                }
                m.state = WorkerState::Working;
                cfg.model = m.model.clone();
            }
        }
        let max_id = unread.iter().map(|p| p.id).max().unwrap_or(last_seen);
        last_seen = max_id;

        let Ok(client) = LlmClient::new(cfg.clone()) else {
            break;
        };
        let prompt = unread
            .iter()
            .map(|p| format!("[#{} {}]: {}", p.id, p.author, p.content))
            .collect::<Vec<_>>()
            .join("\n");

        let mut msgs = histories
            .lock()
            .ok()
            .and_then(|h| h.get(&name).cloned())
            .unwrap_or_default();
        msgs.push(Message::user(prompt));

        let mut posted_this_turn = false;
        for _step in 0..10 {
            let Ok(resp) = client
                .chat_with_options(&sys, &msgs, &tools, Some(2048), None)
                .await
            else {
                let post = board.lock().ok().map(|mut b| {
                    b.post(&name, &format!("@coordinator worker `{name}` hit an LLM error"))
                });
                if let Some(p) = post {
                    let _ = tx.send(p.id);
                }
                break;
            };
            msgs.push(Message::assistant(resp.text.clone(), resp.tool_calls.clone()));
            if resp.tool_calls.is_empty() {
                if !posted_this_turn && !resp.text.trim().is_empty() {
                    let msg = format!("@coordinator {}", resp.text.trim().chars().take(600).collect::<String>());
                    if let Ok(mut b) = board.lock() {
                        let p = b.post(&name, &msg);
                        let _ = tx.send(p.id);
                    }
                }
                break;
            }
            for tc in &resp.tool_calls {
                let out = match tc.name.as_str() {
                    "read_file" => {
                        let p = tc.arguments.get("path").and_then(|v| v.as_str()).unwrap_or("");
                        if let Err(err) = sandbox.resolve_path(Path::new(&cwd), p, false) {
                            format!("Blocked: {err}")
                        } else {
                            let s = tc.arguments.get("start_line").and_then(|v| v.as_u64()).map(|n| n as usize);
                            let e = tc.arguments.get("end_line").and_then(|v| v.as_u64()).map(|n| n as usize);
                            coder_tools::read_file_lines(&cwd, p, s, e)
                                .map(|(t, _)| t.chars().take(3500).collect())
                                .unwrap_or_else(|err| format!("Error: {err}"))
                        }
                    }
                    "write_file" => {
                        let p = tc.arguments.get("path").and_then(|v| v.as_str()).unwrap_or("");
                        if let Err(err) = sandbox.resolve_path(Path::new(&cwd), p, true) {
                            format!("Blocked: {err}")
                        } else {
                            let c = tc.arguments.get("content").and_then(|v| v.as_str()).unwrap_or("");
                            coder_tools::write_file_atomic(&cwd, p, c, &format!("swarm:{name}"))
                                .map(|(m, _, _)| m)
                                .unwrap_or_else(|err| format!("Error: {err}"))
                        }
                    }
                    "grep_search" => {
                        let pat = tc.arguments.get("pattern").and_then(|v| v.as_str()).unwrap_or("");
                        let g = tc.arguments.get("glob").and_then(|v| v.as_str());
                        coder_tools::grep_search(&cwd, pat, None, g, 40)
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
                            coder_tools::run_code_exec("bash", cmd, &cwd, 30)
                                .await
                                .map(|(o, code)| format!("exit {code}\n{}", o.chars().take(2500).collect::<String>()))
                                .unwrap_or_else(|err| format!("Error: {err}"))
                        }
                    }
                    "post_board" => {
                        posted_this_turn = true;
                        let msg = tc.arguments.get("message").and_then(|v| v.as_str()).unwrap_or("");
                        if let Ok(mut b) = board.lock() {
                            let p = b.post(&name, msg);
                            let _ = tx.send(p.id);
                            format!("Posted #{}", p.id)
                        } else {
                            "Board lock error".to_string()
                        }
                    }
                    other => format!("Unknown worker tool: {other}"),
                };
                msgs.push(Message::tool_result(tc.id.clone(), tc.name.clone(), out));
            }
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
    fn board_mentions_and_unread_routing_work() {
        let mut board = SwarmBoard::default();
        board.title = "refactor".into();
        board.goal = "split parser".into();
        board.post("coordinator", "@worker-1 inspect lexer.rs, @worker-2 check tests");
        board.post("worker-1", "@coordinator lexer looks clean");

        let w1 = board.unread_for("worker-1", 0);
        assert_eq!(w1.len(), 1);
        assert!(w1[0].content.contains("lexer.rs"));
        let w2 = board.unread_for("worker-2", 0);
        assert_eq!(w2.len(), 1);
        let coord = board.unread_for("coordinator", 0);
        assert_eq!(coord.len(), 1);
        assert_eq!(coord[0].author, "worker-1");
        assert!(board.format_status().contains("refactor"));
    }

    #[test]
    fn sanitize_worker_name_blocks_reserved() {
        assert!(sanitize_worker_name("all").is_err());
        assert!(sanitize_worker_name("coordinator").is_err());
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

    #[test]
    fn coordinator_drains_unread_and_status_includes_recent_posts() {
        let mut board = SwarmBoard::default();
        board.post("worker1", "@coordinator finished auth split");
        let status = board.format_status();
        assert!(status.contains("finished auth split"));
        let unread = board.unread_for("coordinator", 0);
        assert_eq!(unread.len(), 1);
        assert_eq!(unread[0].author, "worker1");
    }
}
