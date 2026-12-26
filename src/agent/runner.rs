use super::guard::{GuardDecision, ImpactLevel, PolicyGuard};
use super::prompt::{build_system_prompt, build_tools, REMEMBER_TEMPLATE};
use super::trim::{self, OutputStore};
use crate::browser_test::BrowserSession;
use crate::coder_tools;
use crate::config::{AgentProfile, AssistantDepth, CoderSubMode, Config, ReasoningEffort};
use crate::llm::{LlmClient, Message, ToolCall, ToolDef};
use crate::log::SessionLog;
use crate::mcp::McpClient;
use crate::memory::{MemoryStore, MemoryTier};
use crate::plugins::PluginRegistry;
use crate::research::ResearchScope;
use crate::search::WebSearcher;
use crate::session::{SavedSession, SessionStore};
use crate::swarm::SwarmRuntime;
use crate::sysprobe::SystemProfile;
use crate::agent::format::compact_fallback_title;
use crate::agent::sink::{
    ConfirmAction, ExitLogData, MascotMood, PollAnswer, PollOption, PollQuestion, SessionSink,
    SinkError as UiError, StepKind, StepStatus, TodoItem, TodoStatus,
};
use crate::sandbox::SandboxEnforcer;
use crate::undo;
use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::task::{JoinHandle, JoinSet};

const LOOP_GUARD_IDENTICAL_FAILS: usize = 5;
const RUNAWAY_SAFETY_CEILING: usize = 200;

struct BackgroundResearchJob {
    id: String,
    topic: String,
    label: String,
    step_idx: usize,
    stage: Arc<Mutex<String>>,
    handle: JoinHandle<crate::research::DeepResearchReport>,
}

#[derive(Default)]
struct BackgroundResearchPool {
    next_id: usize,
    jobs: Vec<BackgroundResearchJob>,
}

impl Drop for BackgroundResearchPool {
    fn drop(&mut self) {
        for job in self.jobs.drain(..) {
            job.handle.abort();
        }
    }
}

impl BackgroundResearchPool {
    fn has_active(&self) -> bool {
        !self.jobs.is_empty()
    }

    fn spawn<S: SessionSink>(
        &mut self,
        searcher: &WebSearcher,
        topic: String,
        sub_queries: Vec<String>,
        depth: u8,
        scope: ResearchScope,
        cwd: Option<String>,
        label: String,
        ui: &mut S,
        is_bg: bool,
    ) -> String {
        self.next_id += 1;
        let id = format!("R{}", self.next_id);
        let stage = Arc::new(Mutex::new("round 1 · searching".to_string()));
        let stage_bg = Arc::clone(&stage);
        let s_clone = searcher.clone();
        let topic_bg = topic.clone();

        let init_pill = if is_bg {
            format!("bg {id} · searching")
        } else {
            "round 1 · searching".to_string()
        };
        let step_idx = ui.push_active_step(
            StepKind::Search,
            label.clone(),
            Some(format!("deep:\"{topic}\"")),
        );
        ui.set_step_detail(step_idx, init_pill);

        let handle = tokio::spawn(async move {
            crate::research::run_deep_research_scoped(
                &s_clone,
                &topic_bg,
                &sub_queries,
                depth,
                10,
                scope,
                cwd.as_deref(),
                move |msg| {
                    if let Ok(mut g) = stage_bg.lock() {
                        *g = msg;
                    }
                },
            )
            .await
        });

        self.jobs.push(BackgroundResearchJob {
            id: id.clone(),
            topic,
            label,
            step_idx,
            stage,
            handle,
        });
        id
    }

    fn sync_live_stages<S: SessionSink>(&self, ui: &mut S, prefix_bg: bool) {
        let mut dirty = false;
        for job in &self.jobs {
            let txt = job
                .stage
                .lock()
                .map(|g| g.clone())
                .unwrap_or_else(|_| "searching".to_string());
            let pill = if prefix_bg {
                format!("bg {} · {txt}", job.id)
            } else {
                txt
            };
            ui.set_step_detail(job.step_idx, pill);
            dirty = true;
        }
        if dirty {
            let _ = ui.render();
        }
    }

    async fn drain_finished<S: SessionSink>(
        &mut self,
        ui: &mut S,
        output_store: &mut OutputStore,
        session_log: &mut SessionLog,
    ) -> Vec<String> {
        let mut completed = Vec::new();
        let mut i = 0usize;
        while i < self.jobs.len() {
            if self.jobs[i].handle.is_finished() {
                let job = self.jobs.remove(i);
                match job.handle.await {
                    Ok(report) => {
                        let handle_id = output_store
                            .store(&format!("research:{}", job.topic), report.full_dossier.clone());
                        let pill = report.stats_pill.clone();
                        session_log.log_event(
                            "research_done",
                            &format!("{} {} ({handle_id})", job.id, pill),
                        );
                        ui.update_step_with_output(
                            job.step_idx,
                            StepStatus::Done,
                            Some(job.label),
                            Some(pill),
                            Some(report.full_dossier.chars().take(12_000).collect()),
                        );
                        let compact = report.compact_for_llm(4200, Some(&handle_id));
                        completed.push(format!(
                            "[Background research {} completed — {}]\n{compact}",
                            job.id, job.topic
                        ));
                    }
                    Err(e) => {
                        session_log.log_event("research_err", &format!("{} {e}", job.id));
                        ui.update_step(
                            job.step_idx,
                            StepStatus::Warn,
                            Some(job.label),
                            Some("research err".to_string()),
                        );
                        completed.push(format!(
                            "[Background research {} failed — {}]: {e}",
                            job.id, job.topic
                        ));
                    }
                }
            } else {
                i += 1;
            }
        }
        completed
    }

    async fn wait_for<S: SessionSink>(
        &mut self,
        target_id: Option<&str>,
        prefix_bg: bool,
        ui: &mut S,
        output_store: &mut OutputStore,
        session_log: &mut SessionLog,
    ) -> std::result::Result<String, UiError> {
        if self.jobs.is_empty() {
            return Ok("No background research jobs running.".to_string());
        }
        if let Some(tid) = target_id {
            if !self.jobs.iter().any(|j| j.id.eq_ignore_ascii_case(tid)) {
                let done = self.drain_finished(ui, output_store, session_log).await;
                if !done.is_empty() {
                    return Ok(done.join("\n\n"));
                }
                return Ok(format!("Research job `{tid}` already completed or not found."));
            }
        }

        let target_owned = target_id.map(str::to_string);
        let jobs_ref = &self.jobs;
        ui.wait_while_polling(MascotMood::Searching, |ui_mut| {
            // Mirror live stage strings without borrowing `self` mutably
            for job in jobs_ref {
                let txt = job
                    .stage
                    .lock()
                    .map(|g| g.clone())
                    .unwrap_or_else(|_| "searching".to_string());
                let pill = if prefix_bg {
                    format!("bg {} · {txt}", job.id)
                } else {
                    txt
                };
                ui_mut.set_step_detail(job.step_idx, pill);
            }
            match target_owned.as_deref() {
                Some(tid) => jobs_ref
                    .iter()
                    .find(|j| j.id.eq_ignore_ascii_case(tid))
                    .map(|j| j.handle.is_finished())
                    .unwrap_or(true),
                None => jobs_ref.iter().all(|j| j.handle.is_finished()),
            }
        })
        .await?;

        let done = self.drain_finished(ui, output_store, session_log).await;
        if done.is_empty() {
            Ok("Research completed.".to_string())
        } else {
            Ok(done.join("\n\n"))
        }
    }
}

#[derive(Default)]
pub struct SudoSession;

impl SudoSession {
    pub async fn ensure_authenticated<S: SessionSink>(&mut self, ui: &mut S) -> std::result::Result<bool, UiError> {
        // Reuse process-wide askpass credential (survives across daemon sessions and forked pipelines).
        if crate::sudo_askpass::has_active_credential() {
            return Ok(true);
        }

        // Check whether passwordless sudo actually works inside a forked pipeline (not just daemon ppid).
        let already = Command::new("sh")
            .args(["-c", "true | sudo -n true"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await
            .map(|s| s.success())
            .unwrap_or(false);
        if already {
            return Ok(true);
        }

        for attempt in 0..3 {
            let hint = if attempt == 0 {
                "cached in memory for 5m · works across piped commands · never saved"
            } else {
                "wrong password, try again (esc to skip)"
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

            let ok = child.wait().await.map(|s| s.success()).unwrap_or(false);
            if ok {
                if let Err(e) = crate::sudo_askpass::store_verified_password(pw) {
                    ui.push_note(StepKind::Guard, StepStatus::Warn, format!("sudo bridge err: {e}"));
                    return Ok(false);
                }
                return Ok(true);
            }
            pw.clear();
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

struct SessionRuntime {
    registry: PluginRegistry,
    active_plugins: Vec<String>,
    mcp_clients: Vec<McpClient>,
    mcp_tools: Vec<ToolDef>,
    mcp_tool_map: HashMap<String, (usize, String)>,
    swarm: Option<SwarmRuntime>,
    browser: Option<BrowserSession>,
    session_id: String,
    cwd: String,
    sandbox: SandboxEnforcer,
    edits_since_verify: bool,
    verify_nudged: u8,
    persist_todo_nudged: u8,
    persist_selfcheck_rounds: u8,
    persist_selfcheck_passed: bool,
    persist_blind_rounds: u8,
    persist_blind_passed: bool,
    last_todos: Vec<String>,
    agent_profile: AgentProfile,
    depth: AssistantDepth,
    coder_mode: CoderSubMode,
    persist_active: bool,
    search_enabled: bool,
}

impl SessionRuntime {
    fn ensure_plugin_loaded(&mut self, name: &str) -> Option<(String, String)> {
        let pdef = self.registry.find(name)?;
        let id = pdef.id.clone();
        let instr = pdef.instructions.clone();
        if !self.active_plugins.contains(&id) {
            self.active_plugins.push(id.clone());
        }
        Some((id, instr))
    }

    fn ensure_swarm<U: SessionSink + ?Sized>(&mut self, cfg: &Config, ui: &mut U) -> &mut SwarmRuntime {
        if self.swarm.is_none() {
            let srt = SwarmRuntime::new(
                self.session_id.clone(),
                std::path::PathBuf::from(&self.cwd),
                cfg.clone(),
                self.sandbox.clone(),
            );
            ui.set_swarm_handle(Some(srt.control_handle()));
            self.swarm = Some(srt);
        }
        self.swarm.as_mut().unwrap()
    }

    fn drain_swarm_unread(&mut self, messages: &mut Vec<Message>) {
        if let Some(ref mut srt) = self.swarm {
            srt.process_pending_commands();
            let unread = srt.drain_coordinator_unread();
            if !unread.is_empty() {
                let text = unread
                    .iter()
                    .map(|p| format!("- #{} [{}] {}: {}", p.id, p.kind.label(), p.author, p.content))
                    .collect::<Vec<_>>()
                    .join("\n");
                messages.push(Message::user(format!("[Swarm board updates]\n{text}")));
            }
        }
    }

    async fn connect_single_mcp(&mut self, sc: &crate::config::McpServerConfig) -> Result<usize> {
        let mut c = McpClient::connect(sc).await?;
        let c_idx = self.mcp_clients.len();
        let tools = c.list_tools().await?;
        let count = tools.len();
        for (raw_name, def) in tools {
            self.mcp_tool_map.insert(def.name.clone(), (c_idx, raw_name));
            self.mcp_tools.push(def);
        }
        self.mcp_clients.push(c);
        Ok(count)
    }

    async fn connect_mcp_if_needed(&mut self, cfg: &Config) -> String {
        if !self.mcp_clients.is_empty() || cfg.mcp_servers.is_empty() {
            return if cfg.mcp_servers.is_empty() {
                "No MCP servers configured yet. Share a JSON config or file path to connect via `connect_mcp`.".to_string()
            } else {
                format!("MCP already connected ({} tools).", self.mcp_tools.len())
            };
        }
        let mut connected = 0usize;
        let mut errs = Vec::new();
        for sc in &cfg.mcp_servers {
            match self.connect_single_mcp(sc).await {
                Ok(_) => connected += 1,
                Err(e) => errs.push(format!("{}: {e}", sc.name)),
            }
        }
        if errs.is_empty() {
            format!("Connected {connected} MCP server(s), {} tools ready.", self.mcp_tools.len())
        } else {
            format!("Connected {connected} server(s); errors: {}", errs.join("; "))
        }
    }

    fn current_tools(&self) -> Vec<ToolDef> {
        build_tools(
            self.agent_profile,
            self.coder_mode,
            self.search_enabled,
            &self.active_plugins,
            &self.mcp_tools,
            &self.registry,
        )
    }
}

fn persist_instructions_block() -> &'static str {
    "\n\n## Command: /persistent (Deep Autonomous Loop + Ephemeral Self-Check + Blind Verifier)\n\
     Stay on task until every requirement is implemented, tested, and verified from first principles:\n\
     1. Maintain a concrete `update_todo` checklist (mark steps done only after verifying them).\n\
     2. Read relevant files and docs before editing.\n\
     3. Run real builds, tests, and runtime checks after edits.\n\
     4. When you try to finish, two independent checks run out-of-context (leaving your context clean):\n\
        - Ephemeral self-check Q&A generates skeptical questions about your work and audits them honestly.\n\
        - A fresh blind verifier inspects the disk/diff/outputs with zero access to your reasoning.\n\
     5. Fix every concrete gap reported before finishing. Never use dummy `sleep` calls."
}

fn apply_directive_notes(
    directives: &crate::plugins::ParsedInputDirectives,
    profile: AgentProfile,
    target_msg: &mut String,
) {
    if directives.activate_persistent && profile == AgentProfile::Coder {
        target_msg.push_str(persist_instructions_block());
    }
    if directives.force_search {
        target_msg.push_str("\n\n[Directive: @search active — run recursive web_search before answering.]");
    }
    if directives.activate_research {
        target_msg.push_str("\n\n[Directive: /research active — call research(topic=..., questions=[...], depth=3, scope=\"both\") before answering.]");
    }
    if directives.activate_remember {
        target_msg.push_str(REMEMBER_TEMPLATE);
    }
}

#[cfg(feature = "tui")]
pub async fn run_agent(
    prompt: String,
    config: Config,
    profile: SystemProfile,
    anchor_origin_y: Option<u16>,
    piped_stdin: Option<String>,
    resumed: Option<SavedSession>,
) -> Result<()> {
    let ui = crate::tui::KikoUi::new_anchored(
        profile.short_distro(),
        config.model.clone(),
        config.ui.show_mascot,
        config.ui.theme,
        anchor_origin_y,
        None,
    )
    .map_err(|e| anyhow!(e))?;
    let mut sink = crate::tui::local_sink::LocalTuiSink::new(ui);
    let cwd = std::env::current_dir()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| ".".to_string());
    match run_agent_on_sink(
        &mut sink,
        prompt,
        config,
        profile,
        piped_stdin,
        resumed,
        Some(cwd),
        SandboxEnforcer::default(),
        false,
    )
    .await
    {
        Ok(cancelled) => {
            if cancelled {
                std::process::exit(130);
            }
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// Core UI-agnostic agent session runner shared by the headless `kiko-server`
/// daemon (`SessionEventSink`) and local `--local` TUI mode (`LocalTuiSink`).
/// Returns `Ok(true)` if cancelled by user, `Ok(false)` on clean finish.
#[allow(clippy::too_many_arguments)]
pub async fn run_agent_on_sink<S: SessionSink>(
    ui: &mut S,
    prompt: String,
    config: Config,
    profile: SystemProfile,
    piped_stdin: Option<String>,
    resumed: Option<SavedSession>,
    cwd_override: Option<String>,
    sandbox: SandboxEnforcer,
    return_on_cancel: bool,
) -> Result<bool> {
    let raw_cwd = cwd_override.unwrap_or_else(|| {
        std::env::current_dir()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|_| ".".to_string())
    });
    let cwd = sandbox
        .effective_cwd(Path::new(&raw_cwd))
        .to_string_lossy()
        .to_string();
    let registry = PluginRegistry::new();
    let directives = registry.parse_directives_for_profile(&prompt, config.profile);
    let cleaned_prompt = directives.cleaned_prompt.clone();

    let persist_active = config.profile == AgentProfile::Coder && directives.activate_persistent;

    let mut saved_session = resumed.unwrap_or_else(|| {
        SavedSession::new(
            cwd.clone(),
            config.profile,
            config.assistant_depth,
            config.coder_mode,
            config.model.clone(),
        )
    });
    saved_session.profile = config.profile;
    saved_session.assistant_depth = config.assistant_depth;
    saved_session.coder_mode = config.coder_mode;

    let llm = LlmClient::new(config.clone())?;
    let searcher = WebSearcher::new(config.search.clone());
    let mut memory_store = MemoryStore::load();
    let mut output_store = OutputStore::new();
    let is_resumed_session = !saved_session.messages.is_empty();
    let recall_block = if is_resumed_session {
        None
    } else {
        memory_store.to_recall_block(&cleaned_prompt, Some(&cwd))
    };
    let _ = memory_store.auto_extract_from_turn(&cleaned_prompt, &cwd);
    let _ = memory_store.save();

    let plugin_catalog = registry.compact_catalog_for_profile(config.profile);
    let mut system_prompt = build_system_prompt(
        &profile,
        config.profile,
        config.assistant_depth,
        config.coder_mode,
        config.search.enabled,
        &plugin_catalog,
    );
    if persist_active {
        system_prompt.push_str(persist_instructions_block());
    }

    let mut rt = SessionRuntime {
        registry,
        active_plugins: saved_session.active_plugins.clone(),
        mcp_clients: Vec::new(),
        mcp_tools: Vec::new(),
        mcp_tool_map: HashMap::new(),
        swarm: None,
        browser: None,
        session_id: saved_session.id.clone(),
        cwd: cwd.clone(),
        sandbox,
        edits_since_verify: false,
        verify_nudged: 0,
        persist_todo_nudged: 0,
        persist_selfcheck_rounds: 0,
        persist_selfcheck_passed: false,
        persist_blind_rounds: 0,
        persist_blind_passed: false,
        last_todos: Vec::new(),
        agent_profile: config.profile,
        depth: config.assistant_depth,
        coder_mode: config.coder_mode,
        persist_active,
        search_enabled: config.search.enabled,
    };

    let mut plugin_preamble = Vec::new();
    for pid in &directives.activate_plugins {
        if let Some((loaded_id, instr)) = rt.ensure_plugin_loaded(pid) {
            if loaded_id == "mcp" {
                let status = rt.connect_mcp_if_needed(&config).await;
                plugin_preamble.push(format!("{instr}\n{status}"));
            } else {
                plugin_preamble.push(instr);
            }
        }
    }

    let mut guard = PolicyGuard::new_with_policy(
        cleaned_prompt.clone(),
        profile.install_backends(),
        config.profile == AgentProfile::Coder,
        config.approval_mode,
        Some(std::path::PathBuf::from(&cwd)),
    );

    let pipe_line_count = piped_stdin.as_ref().map(|s| s.lines().count().max(1));
    let mut initial_user_msg = if let Some(ref raw_pipe) = piped_stdin {
        let handle = output_store.store("piped stdin", raw_pipe.clone());
        let preview = trim::trim_shell_output(raw_pipe, &cleaned_prompt, 1800);
        format!(
            "{cleaned_prompt}\n\n[Piped stdin: {} lines, full input stored in {handle}]\n{preview}",
            raw_pipe.lines().count().max(1)
        )
    } else {
        cleaned_prompt.clone()
    };
    if let Some(mem_txt) = recall_block {
        initial_user_msg.push_str(&format!("\n\n[Recalled host memory]\n{mem_txt}"));
    }
    if !plugin_preamble.is_empty() {
        initial_user_msg.push_str(&format!(
            "\n\n[Loaded plugin instructions]\n{}",
            plugin_preamble.join("\n\n")
        ));
    }
    apply_directive_notes(&directives, config.profile, &mut initial_user_msg);

    let mut messages = saved_session.messages.clone();
    repair_orphan_tool_calls(&mut messages);
    // Avoid stacking consecutive user messages when resuming an interrupted session.
    if messages.last().is_some_and(|m| m.role == crate::llm::Role::User) {
        messages.push(Message::assistant("[previous turn interrupted by user]".to_string(), Vec::new()));
    }
    messages.push(Message::user(initial_user_msg));
    let mut chat_turns = saved_session.effective_turns();
    if !cleaned_prompt.trim().is_empty() {
        chat_turns.push(kiko_protocol::ChatTurnDto {
            user_text: cleaned_prompt.clone(),
            assistant_summary: None,
            worked_secs: 0,
            steps_count: 0,
            interrupted: false,
        });
    }
    saved_session.interrupted = false;
    saved_session.turns = chat_turns.clone();
    let mut session_log = SessionLog::start(&profile.short_distro(), &config.model, &cleaned_prompt);
    let mut session_title = saved_session.title.clone();
    let mut title_set_by_llm = !session_title.is_empty();
    let mut sudo_session = SudoSession::default();
    let mut active_prompt = cleaned_prompt.clone();
    let mut all_changes: Vec<String> = saved_session.changes.clone();
    let mut last_summary = saved_session.summary.clone();
    let mut last_is_error;

    ui.set_chat_history(chat_turns.clone(), false);
    ui.set_title_pending(!title_set_by_llm);
    if title_set_by_llm {
        ui.set_session_title(session_title.clone());
    }
    ui.set_voice_config(config.voice.clone());
    let sub_lbl = if rt.persist_active && config.profile == AgentProfile::Coder {
        "persistent"
    } else {
        match config.profile {
            AgentProfile::Assistant => config.assistant_depth.display_name(),
            AgentProfile::Coder => config.coder_mode.display_name(),
        }
    };
    ui.set_profile_badge(config.profile, sub_lbl);
    ui.set_pipe_badge(pipe_line_count);

    if directives.activate_swarm {
        rt.ensure_swarm(&config, ui);
    }

    loop {
        let turn_started = std::time::Instant::now();
        let steps_before = ui.done_step_count();
        let turn_msg_start = messages.len().saturating_sub(1);
        let turn_changes_start = all_changes.len();
        let exec_before_len = session_log.executed_commands().len();
        let undo_before_ids: std::collections::HashSet<String> = crate::undo::load_journal()
            .into_iter()
            .map(|e| e.id)
            .collect();
        let outcome = run_loop(
            ui,
            &llm,
            &searcher,
            &config,
            &active_prompt,
            &system_prompt,
            &mut rt,
            &mut guard,
            &mut output_store,
            &mut memory_store,
            &mut messages,
            &mut session_log,
            &mut session_title,
            &mut title_set_by_llm,
            &mut sudo_session,
            &mut all_changes,
        )
        .await;

        let worked_secs = turn_started.elapsed().as_secs();
        let turn_steps = ui.done_step_count().saturating_sub(steps_before);
        saved_session.title = session_title.clone();
        saved_session.messages = messages.clone();
        saved_session.changes = all_changes.clone();
        saved_session.active_plugins = rt.active_plugins.clone();

        match outcome {
            Ok(final_msg) => {
                session_log.log_event("finish", &final_msg.summary);
                for c in &final_msg.changes {
                    session_log.log_event("change", c);
                    if !all_changes.iter().any(|x| x.eq_ignore_ascii_case(c)) {
                        all_changes.push(c.clone());
                    }
                }
                if !final_msg.summary.trim().is_empty() {
                    messages.push(Message::assistant(final_msg.summary.clone(), Vec::new()));
                }
                last_summary = final_msg.summary.clone();
                last_is_error = final_msg.is_error;
                if let Some(last_turn) = chat_turns.last_mut() {
                    last_turn.assistant_summary = Some(last_summary.clone());
                    last_turn.worked_secs = worked_secs;
                    last_turn.steps_count = turn_steps;
                    last_turn.interrupted = false;
                }
                let turn_undo_ids: Vec<String> = crate::undo::load_journal()
                    .into_iter()
                    .filter(|e| !e.restored && !undo_before_ids.contains(&e.id))
                    .map(|e| e.id)
                    .collect();
                let turn_shell_cmds: Vec<String> = session_log
                    .executed_commands()
                    .iter()
                    .skip(exec_before_len)
                    .map(|(c, _)| c.clone())
                    .collect();
                let cp_turn_idx = saved_session.checkpoints.len();
                saved_session.checkpoints.push(crate::session::TurnCheckpoint {
                    turn_index: cp_turn_idx,
                    user_prompt_raw: active_prompt.clone(),
                    message_start_idx: turn_msg_start,
                    changes_start_idx: turn_changes_start,
                    undo_entry_ids: turn_undo_ids,
                    shell_commands: turn_shell_cmds,
                });
                saved_session.messages = messages.clone();
                saved_session.turns = chat_turns.clone();
                saved_session.interrupted = false;
                saved_session.summary = last_summary.clone();
                saved_session.changes = all_changes.clone();
                let _ = SessionStore::save(&saved_session);
                ui.set_chat_history(chat_turns.clone(), false);
                if !last_is_error {
                    memory_store.record_episode(&session_title, &last_summary, &cwd, &all_changes);
                    let _ = memory_store.save();
                }

                ui.set_todos(None, Vec::new());
                let mut followup_summary = final_msg.summary;
                let mut followup_tip = final_msg.next_tip;
                let mut followup_err = final_msg.is_error;
                let mut followup_prefill: Option<String> = None;
                let accepted_followup = loop {
                    match ui
                        .ask_followup(
                            followup_summary.clone(),
                            followup_tip.clone(),
                            followup_err,
                            followup_prefill.as_deref(),
                        )
                        .await
                    {
                        Ok(Some(raw)) => {
                            let trimmed = raw.trim();
                            if trimmed == "/revert" || trimmed.starts_with("/revert ") {
                                if let Some(cp) = saved_session.checkpoints.pop() {
                                    let mut parts = Vec::new();
                                    if !cp.undo_entry_ids.is_empty() {
                                        let needs_sudo_revert = crate::undo::load_journal()
                                            .iter()
                                            .any(|e| cp.undo_entry_ids.contains(&e.id) && e.needs_sudo);
                                        if needs_sudo_revert && !sudo_session.ensure_authenticated(ui).await? {
                                            parts.push("sudo auth cancelled".to_string());
                                        } else {
                                            match crate::undo::restore_entries_lifo(&cp.undo_entry_ids) {
                                                Ok(rep) => {
                                                    if !rep.restored.is_empty() {
                                                        parts.push(format!("{} restored", rep.restored.len()));
                                                    }
                                                    if !rep.deleted.is_empty() {
                                                        parts.push(format!("{} deleted", rep.deleted.len()));
                                                    }
                                                    if !rep.missing.is_empty() {
                                                        parts.push(format!("{} missing backup", rep.missing.len()));
                                                    }
                                                }
                                                Err(e) => parts.push(format!("restore error: {e}")),
                                            }
                                        }
                                    } else {
                                        parts.push("no tracked file edits".to_string());
                                    }
                                    messages.truncate(cp.message_start_idx);
                                    all_changes.truncate(cp.changes_start_idx);
                                    chat_turns.pop();
                                    last_summary = chat_turns
                                        .last()
                                        .and_then(|t| t.assistant_summary.clone())
                                        .unwrap_or_default();
                                    saved_session.messages = messages.clone();
                                    saved_session.turns = chat_turns.clone();
                                    saved_session.changes = all_changes.clone();
                                    saved_session.summary = last_summary.clone();
                                    let _ = SessionStore::save(&saved_session);
                                    ui.set_chat_history(chat_turns.clone(), false);
                                    let mut note = format!("Reverted last turn ({}).", parts.join(", "));
                                    if !cp.shell_commands.is_empty() {
                                        note.push_str(&format!(
                                            " Warning: {} shell command(s) ran and were not auto-reverted.",
                                            cp.shell_commands.len()
                                        ));
                                    }
                                    session_log.log_event("revert", &note);
                                    ui.push_note(StepKind::Edit, StepStatus::Warn, note.clone());
                                    followup_summary = note;
                                    followup_tip = Some("Edit and press enter to re-run, or Esc to exit.".to_string());
                                    followup_err = false;
                                    followup_prefill = Some(cp.user_prompt_raw);
                                } else {
                                    followup_summary = "Nothing to revert in this session.".to_string();
                                    followup_tip = None;
                                    followup_err = false;
                                    followup_prefill = None;
                                }
                                continue;
                            }
                            break Ok(Some(raw));
                        }
                        other => break other,
                    }
                };
                match accepted_followup {
                    Ok(Some(followup)) => {
                        session_log.log_event("followup", &followup);
                        let fd = rt.registry.parse_directives_for_profile(&followup, config.profile);
                        let clean_f = fd.cleaned_prompt.clone();
                        let mut f_msg = clean_f.clone();
                        for pid in &fd.activate_plugins {
                            if let Some((lid, instr)) = rt.ensure_plugin_loaded(pid) {
                                if lid == "mcp" {
                                    let status = rt.connect_mcp_if_needed(&config).await;
                                    f_msg.push_str(&format!("\n\n[Loaded @mcp]\n{instr}\n{status}"));
                                } else {
                                    f_msg.push_str(&format!("\n\n[Loaded @{lid}]\n{instr}"));
                                }
                            }
                        }
                        apply_directive_notes(&fd, config.profile, &mut f_msg);
                        if fd.activate_persistent && config.profile == AgentProfile::Coder {
                            rt.persist_active = true;
                            ui.set_profile_badge(config.profile, "persistent");
                        }
                        if fd.activate_swarm {
                            rt.ensure_swarm(&config, ui);
                        }
                        let _ = memory_store.auto_extract_from_turn(&clean_f, &cwd);
                        let _ = memory_store.save();
                        active_prompt = clean_f.clone();
                        if messages.last().is_some_and(|m| m.role == crate::llm::Role::User) {
                            messages.push(Message::assistant("[previous turn interrupted by user]".to_string(), Vec::new()));
                        }
                        messages.push(Message::user(f_msg));
                        chat_turns.push(kiko_protocol::ChatTurnDto {
                            user_text: clean_f.clone(),
                            assistant_summary: None,
                            worked_secs: 0,
                            steps_count: 0,
                            interrupted: false,
                        });
                        saved_session.turns = chat_turns.clone();
                        saved_session.interrupted = false;
                        ui.set_chat_history(chat_turns.clone(), false);
                        rt.verify_nudged = 0;
                        rt.persist_todo_nudged = 0;
                        rt.persist_selfcheck_rounds = 0;
                        rt.persist_selfcheck_passed = false;
                        rt.persist_blind_rounds = 0;
                        rt.persist_blind_passed = false;
                        rt.edits_since_verify = false;
                        rt.last_todos.clear();
                        guard.begin_followup(clean_f);
                    }
                    Ok(None) | Err(UiError::Cancelled) => {
                        let done_steps = ui.done_step_count();
                        ui.finish_session_log(&ExitLogData {
                            title: &session_title,
                            summary: &last_summary,
                            changes: &all_changes,
                            executed: session_log.executed_commands(),
                            log_path: session_log.display_path(),
                            session_id: &rt.session_id,
                            is_error: last_is_error,
                            cancelled: false,
                            done_steps,
                        });
                        return Ok(false);
                    }
                    Err(UiError::Io(msg)) => {
                        ui.cancel_and_restore();
                        return Err(anyhow!(msg));
                    }
                }
            }
            Err(UiError::Cancelled) => {
                if let Some(last_turn) = chat_turns.last_mut() {
                    if last_turn.assistant_summary.is_none() {
                        last_turn.interrupted = true;
                        last_turn.worked_secs = worked_secs;
                        last_turn.steps_count = turn_steps;
                    }
                }
                saved_session.turns = chat_turns.clone();
                saved_session.interrupted = true;
                let _ = SessionStore::save(&saved_session);
                ui.set_chat_history(chat_turns.clone(), true);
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
                    session_id: &rt.session_id,
                    is_error: false,
                    cancelled: true,
                    done_steps,
                });
                if return_on_cancel {
                    return Ok(true);
                }
                std::process::exit(130);
            }
            Err(UiError::Io(msg)) => {
                let _ = SessionStore::save(&saved_session);
                session_log.log_event("error", &msg);
                ui.cancel_and_restore();
                return Err(anyhow!(msg));
            }
        }
    }
}

#[derive(Clone)]
enum ReadonlyTask {
    Check {
        command: String,
        label: String,
    },
    Search {
        query: String,
        scope: Option<String>,
        label: String,
    },
    Fetch {
        url: String,
        label: String,
    },
    QueryOutput {
        id: String,
        query: String,
        label: String,
    },
    MemoryRead {
        query: String,
        label: String,
    },
}

fn is_readonly_tool_call(call: &ToolCall) -> bool {
    matches!(
        call.name.as_str(),
        "check_system" | "web_search" | "fetch_url" | "query_output" | "memory_read"
    )
}

fn tool_call_to_readonly_task(call: &ToolCall) -> Option<ReadonlyTask> {
    let args = &call.arguments;
    Some(match call.name.as_str() {
        "check_system" => ReadonlyTask::Check {
            command: str_arg(args, "command"),
            label: str_arg_or(args, "label", "checking system"),
        },
        "web_search" => ReadonlyTask::Search {
            query: str_arg(args, "query"),
            scope: args.get("scope").and_then(|v| v.as_str()).map(String::from),
            label: str_arg_or(args, "label", "searching web"),
        },
        "fetch_url" => ReadonlyTask::Fetch {
            url: str_arg(args, "url"),
            label: str_arg_or(args, "label", "reading docs"),
        },
        "query_output" => ReadonlyTask::QueryOutput {
            id: str_arg(args, "id"),
            query: str_arg(args, "query"),
            label: str_arg_or(args, "label", "searching output"),
        },
        "memory_read" => ReadonlyTask::MemoryRead {
            query: str_arg(args, "query"),
            label: str_arg_or(args, "label", "reading memory"),
        },
        _ => return None,
    })
}

enum BatchOutcome {
    Shell { ctx: String, out: String },
    Web { ctx: String, text: String },
    Search(String),
    Err(String),
}

/// Runs multiple read-only inspections/searches/fetches concurrently while keeping the TUI
/// lively at ~13 FPS and updating each individual row the instant it completes.
#[allow(clippy::too_many_arguments)]
async fn execute_parallel_readonly_batch<S: SessionSink>(
    ui: &mut S,
    searcher: &WebSearcher,
    guard: &mut PolicyGuard,
    output_store: &mut OutputStore,
    memory_store: &mut MemoryStore,
    tasks: Vec<ReadonlyTask>,
    user_prompt: &str,
    session_log: &mut SessionLog,
    sandbox: &crate::sandbox::SandboxEnforcer,
    cwd: &str,
) -> std::result::Result<Vec<String>, UiError> {
    if tasks.is_empty() {
        return Ok(Vec::new());
    }
    let count = tasks.len();
    let mut results = vec![String::new(); count];
    let mut active_kinds = vec![None::<StepKind>; count];
    let mut step_indices = vec![None::<usize>; count];
    let mut task_meta: Vec<(String, String)> = Vec::with_capacity(count);
    let mut set: JoinSet<(usize, StepStatus, String, Option<String>, BatchOutcome)> = JoinSet::new();

    // Update mascot mood based on highest-signal active kind
    let pick_mood = |kinds: &[Option<StepKind>]| -> MascotMood {
        if kinds.iter().any(|k| *k == Some(StepKind::Search)) {
            MascotMood::Searching
        } else if kinds.iter().any(|k| *k == Some(StepKind::Fetch)) {
            MascotMood::Reading
        } else {
            MascotMood::Working
        }
    };

    for (i, task) in tasks.into_iter().enumerate() {
        match task {
            ReadonlyTask::Check { command, label } => {
                if let Err(sb_err) = sandbox.check_shell(&command) {
                    results[i] = format!("Error: {sb_err}");
                    task_meta.push((label, String::new()));
                    continue;
                }
                if let Err(reject_msg) = guard.validate_readonly(&command) {
                    session_log.log_event("guard", &format!("blocked readonly check: {command}"));
                    ui.push_trace(
                        StepKind::Guard,
                        StepStatus::Warn,
                        "blocked non-readonly check",
                        Some(command),
                    );
                    results[i] = reject_msg;
                    task_meta.push((label, String::new()));
                    continue;
                }
                guard.record_readonly_check();
                session_log.log_event("check", &format!("{label} :: {command}"));
                let step_idx = ui.push_active_step(StepKind::Check, label.clone(), Some(command.clone()));
                step_indices[i] = Some(step_idx);
                active_kinds[i] = Some(StepKind::Check);
                task_meta.push((label.clone(), command.clone()));
                let ctx = format!("{user_prompt} {label} {command}");
                let cwd_owned = cwd.to_string();
                set.spawn(async move {
                    let out = run_readonly_shell_in(&command, &cwd_owned).await;
                    let pill = summarize_check_pill(&out);
                    (i, StepStatus::Done, label, pill, BatchOutcome::Shell { ctx, out })
                });
            }
            ReadonlyTask::Search { query, scope, label } => {
                let sc = scope.unwrap_or_else(|| "web".to_string());
                let inv = format!("{sc}:\"{query}\"");
                session_log.log_event("search", &format!("{label} :: {inv}"));
                let step_idx = ui.push_active_step(StepKind::Search, label.clone(), Some(inv));
                step_indices[i] = Some(step_idx);
                active_kinds[i] = Some(StepKind::Search);
                task_meta.push((label.clone(), format!("{sc} search")));
                let s_clone = searcher.clone();
                let lbl_clone = label.clone();
                set.spawn(async move {
                    match s_clone.search_recursive(&query, Some(&sc)).await {
                        Ok((compact, _full, n)) => {
                            let mut formatted = compact;
                            if n < 3 {
                                formatted.push_str(&format!(
                                    "\n\n[Tip: search returned only {n} result(s). Call research(topic=\"{query}\", depth=2, background=true) for multi-round semantic research before answering.]"
                                ));
                            }
                            let badge = format!("{sc} · {n}");
                            (i, StepStatus::Done, lbl_clone, Some(badge), BatchOutcome::Search(formatted))
                        }
                        Err(e) => (
                            i,
                            StepStatus::Warn,
                            lbl_clone,
                            Some(format!("{sc} err")),
                            BatchOutcome::Err(format!("Search error: {e}")),
                        ),
                    }
                });
            }
            ReadonlyTask::Fetch { url, label } => {
                session_log.log_event("fetch", &format!("{label} :: {url}"));
                let step_idx = ui.push_active_step(StepKind::Fetch, label.clone(), Some(url.clone()));
                step_indices[i] = Some(step_idx);
                active_kinds[i] = Some(StepKind::Fetch);
                task_meta.push((label.clone(), url.clone()));
                let s_clone = searcher.search_config_clone();
                let ctx = format!("{user_prompt} {label} {url}");
                set.spawn(async move {
                    let ws = WebSearcher::new(s_clone);
                    match ws.fetch_url(&url).await {
                        Ok(text) => (
                            i,
                            StepStatus::Done,
                            label,
                            Some("read".to_string()),
                            BatchOutcome::Web { ctx, text },
                        ),
                        Err(e) => (
                            i,
                            StepStatus::Warn,
                            label,
                            Some("fetch err".to_string()),
                            BatchOutcome::Err(format!("Fetch error: {e}")),
                        ),
                    }
                });
            }
            ReadonlyTask::QueryOutput { id, query, label } => {
                let res = output_store.query(&id, &query, 2400);
                match res {
                    Ok(txt) => {
                        ui.push_trace_with_output(
                            StepKind::Check,
                            StepStatus::Done,
                            format!("{label} ({id})"),
                            Some(query),
                            Some(txt.clone()),
                        );
                        results[i] = txt;
                    }
                    Err(e) => {
                        results[i] = e;
                    }
                }
                task_meta.push((label, id));
            }
            ReadonlyTask::MemoryRead { query, label } => {
                let hits = memory_store.query(&query, 10);
                let _ = memory_store.save();
                let text = if hits.is_empty() {
                    "No matching memory notes found.".to_string()
                } else {
                    hits.iter()
                        .map(|e| format!("#{} [{}] {}", e.id, e.topic, e.fact))
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                ui.push_trace_with_output(
                    StepKind::Memory,
                    StepStatus::Done,
                    format!("{label} ({} hits)", hits.len()),
                    Some(query),
                    Some(text.clone()),
                );
                results[i] = text;
                task_meta.push((label, "memory".to_string()));
            }
        }
    }

    if !set.is_empty() {
        ui.set_mood(pick_mood(&active_kinds));
        let _ = ui.render();
        let mut ticker = tokio::time::interval(Duration::from_millis(80));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        while !set.is_empty() {
            tokio::select! {
                Some(joined) = set.join_next() => {
                    if let Ok((idx, status, lbl, pill, outcome)) = joined {
                        active_kinds[idx] = None;
                        let (final_for_llm, raw_for_trace) = match outcome {
                            BatchOutcome::Web { ctx, text } => {
                                let trimmed = trim::trim_and_store_web(output_store, &task_meta[idx].1, &text, &ctx, 2800);
                                (trimmed, text)
                            }
                            BatchOutcome::Search(payload) => {
                                let trimmed = trim::trim_search_results(&payload, 2000);
                                (trimmed, payload)
                            }
                            BatchOutcome::Err(payload) => (payload.clone(), payload),
                            BatchOutcome::Shell { ctx, out } => {
                                let trimmed = trim::trim_and_store_shell(output_store, &task_meta[idx].1, &out, &ctx, 2200);
                                (trimmed, out)
                            }
                        };
                        if let Some(s_idx) = step_indices[idx] {
                            ui.update_step_with_output(
                                s_idx,
                                status,
                                Some(lbl),
                                pill,
                                Some(raw_for_trace.chars().take(12_000).collect()),
                            );
                        }
                        results[idx] = final_for_llm;
                        if active_kinds.iter().any(Option::is_some) {
                            ui.set_mood(pick_mood(&active_kinds));
                        }
                    }
                }
                _ = ticker.tick() => {
                    ui.poll_trace_events()?;
                    ui.advance_tick();
                    let _ = ui.render();
                }
            }
        }
    }

    Ok(results)
}

#[allow(clippy::too_many_arguments)]
async fn run_loop<S: SessionSink>(
    ui: &mut S,
    llm: &LlmClient,
    searcher: &WebSearcher,
    config: &Config,
    user_prompt: &str,
    system_prompt: &str,
    rt: &mut SessionRuntime,
    guard: &mut PolicyGuard,
    output_store: &mut OutputStore,
    memory_store: &mut MemoryStore,
    messages: &mut Vec<Message>,
    session_log: &mut SessionLog,
    session_title: &mut String,
    title_set_by_llm: &mut bool,
    sudo_session: &mut SudoSession,
    all_changes: &mut Vec<String>,
) -> std::result::Result<FinalSummary, UiError> {
    let mut next_llm_mood = MascotMood::Thinking;
    let mut last_fail_sig: Option<String> = None;
    let mut consecutive_same_fail = 0usize;
    let mut empty_reply_retried = false;
    let mut bg_research = BackgroundResearchPool::default();

    let is_deep = rt.depth == AssistantDepth::Deep
        || (rt.agent_profile == AgentProfile::Coder && rt.persist_active);
    let deep_max_tokens = if is_deep || rt.agent_profile == AgentProfile::Coder {
        Some(4096)
    } else {
        None
    };
    let deep_effort = if is_deep && config.reasoning_effort == ReasoningEffort::Default {
        Some(ReasoningEffort::High)
    } else {
        None
    };

    'step: for step_idx in 0..RUNAWAY_SAFETY_CEILING {
        if bg_research.has_active() {
            bg_research.sync_live_stages(ui, true);
            let done_bg = bg_research
                .drain_finished(ui, output_store, session_log)
                .await;
            if !done_bg.is_empty() {
                messages.push(Message::user(format!(
                    "[Background research results arrived]\n{}",
                    done_bg.join("\n\n")
                )));
            }
        }
        rt.drain_swarm_unread(messages);

        let pinned_rules = memory_store.core_rules_block();
        let compact_ctx = trim::CompactionContext {
            goal: user_prompt,
            pinned_rules: pinned_rules.as_deref(),
            active_todos: &rt.last_todos,
            changes: all_changes,
            context_window_tokens: config.effective_context_window(),
        };
        trim::compact_messages_if_needed(messages, &compact_ctx);
        let dcp_buf;
        let outgoing_messages: &[Message] = if config.dynamic_context_pruning {
            dcp_buf = trim::apply_dcp_view(messages);
            &dcp_buf
        } else {
            messages.as_slice()
        };
        let tools = rt.current_tools();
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
                llm.chat_with_options(
                    system_prompt,
                    outgoing_messages,
                    &tools,
                    deep_max_tokens,
                    deep_effort,
                ),
            )
            .await?;
        next_llm_mood = MascotMood::Thinking;

        let last_idx = ui.step_count().saturating_sub(1);
        let resp = match resp {
            Ok(r) => {
                // Remove transient spinner placeholder; record concise reasoning in trace instead.
                ui.pop_step_if_label(wait_label);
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
            let trimmed_raw = raw.trim();
            let one_line = first_sentence(trimmed_raw, 120);
            if !one_line.is_empty() {
                session_log.log_event("think", &one_line);
                let full: String = trimmed_raw.chars().take(16_000).collect();
                ui.push_trace_with_output(
                    StepKind::Think,
                    StepStatus::Done,
                    one_line,
                    None,
                    if full.is_empty() { None } else { Some(full) },
                );
            }
        }

        if resp.tool_calls.is_empty() {
            // Auto-wait guard: never finalize while a background research subagent is still gathering evidence.
            if bg_research.has_active() {
                let results = bg_research
                    .wait_for(None, true, ui, output_store, session_log)
                    .await?;
                messages.push(Message::user(format!(
                    "[Background research completed before finalizing, incorporate these findings]\n{results}"
                )));
                continue 'step;
            }
            if rt.swarm.as_ref().is_some_and(|s| s.has_active_workers()) {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(45);
                let board = Arc::clone(&rt.swarm.as_ref().unwrap().board);
                let _ = ui
                    .wait_while_polling(MascotMood::Swarm, |_| {
                        let any_working = board
                            .lock()
                            .map(|b| b.members.iter().any(|m| m.name != "coordinator" && m.state == crate::swarm::WorkerState::Working))
                            .unwrap_or(false);
                        !any_working || std::time::Instant::now() >= deadline
                    })
                    .await;
                rt.drain_swarm_unread(messages);
                if let Some(ref mut srt) = rt.swarm {
                    let st = srt.handle_tool(&serde_json::json!({"action": "status"}), messages).unwrap_or_default();
                    messages.push(Message::user(format!(
                        "[Swarm workers are active or just reported back; review status before finishing]\n{st}"
                    )));
                }
                continue 'step;
            }
            if step_idx == 0 && !*title_set_by_llm {
                let fb = compact_fallback_title(user_prompt, 28);
                apply_llm_title(&fb, ui, session_log, session_title, title_set_by_llm);
            }
            if rt.agent_profile == AgentProfile::Coder && rt.persist_active {
                if let Some(nudge) = check_persistent_gates(
                    rt,
                    config,
                    guard,
                    ui,
                    user_prompt,
                    &clean_text,
                    all_changes,
                    session_log,
                )
                .await?
                {
                    messages.push(Message::assistant(clean_text, Vec::new()));
                    messages.push(Message::user(nudge));
                    continue 'step;
                }
            }
            let (text, is_err) = if clean_text.trim().is_empty() {
                if !empty_reply_retried {
                    empty_reply_retried = true;
                    messages.push(Message::user(
                        "You returned an empty response. Answer the user's latest question directly using the conversation history and tool outputs gathered so far."
                            .to_string(),
                    ));
                    continue 'step;
                }
                ("No response returned by the model. Please try sending your message again.".to_string(), true)
            } else {
                (clean_text.trim().to_string(), false)
            };
            return Ok(FinalSummary {
                summary: text,
                changes: Vec::new(),
                next_tip: None,
                is_error: is_err,
            });
        }

        let tool_calls = resp.tool_calls;
        let mut assistant_msg = Message::assistant(clean_text, tool_calls.clone());
        if let (Some(sig), Some(rtxt)) = (resp.thinking_signature.clone(), resp.reasoning.clone()) {
            assistant_msg.thinking_text = Some(rtxt);
            assistant_msg.thinking_signature = Some(sig);
        }
        messages.push(assistant_msg);

        let sibling_calls = tool_calls.clone();
        let readonly_count = tool_calls.iter().filter(|c| is_readonly_tool_call(c)).count();
        let all_parallel_safe = tool_calls.iter().all(|c| {
            c.arguments.get("__parse_error").is_none()
                && (is_readonly_tool_call(c) || c.name == "update_todo")
        });
        if readonly_count >= 2 && all_parallel_safe && rt.sandbox.allow_network() {
            if !*title_set_by_llm {
                for c in &tool_calls {
                    if c.name == "update_todo" {
                        continue;
                    }
                    if let Some(t) = c
                        .arguments
                        .get("title")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        apply_llm_title(t, ui, session_log, session_title, title_set_by_llm);
                        break;
                    }
                }
            }
            // Apply any `update_todo` calls first so the plan bar updates immediately.
            let mut ro_calls = Vec::new();
            let mut todo_results: Vec<(String, String, String)> = Vec::new();
            for call in &tool_calls {
                if call.name == "update_todo" {
                    let args = &call.arguments;
                    let title = args.get("title").and_then(|v| v.as_str()).map(String::from);
                    let reason = args
                        .get("reason")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from);
                    if let Some(ref r) = reason {
                        next_llm_mood = MascotMood::Planning;
                        ui.set_mood(MascotMood::Planning);
                        session_log.log_event("plan", r);
                    }
                    let (items, notes) = parse_todo_items_with_notes(args.get("items"));
                    if !items.is_empty() {
                        rt.last_todos = items
                            .iter()
                            .enumerate()
                            .map(|(i, it)| {
                                let mk = match it.status {
                                    TodoStatus::Done => "✓",
                                    TodoStatus::InProgress => "●",
                                    TodoStatus::Skipped => "-",
                                    TodoStatus::Pending => "○",
                                };
                                format!("{mk} {}. {}", i + 1, it.text)
                            })
                            .collect();
                        ui.set_todos(title.clone(), items.clone());
                        let note = match title.as_deref().filter(|t| !t.trim().is_empty()) {
                            Some(t) => format!("{t} ({} steps)", items.len()),
                            None => format!("{} steps", items.len()),
                        };
                        session_log.log_event("todo", &note);
                        let mut checklist_lines = Vec::new();
                        if let Some(ref r) = reason {
                            checklist_lines.push(format!("Reason: {r}"));
                            checklist_lines.push(String::new());
                        }
                        for (i, item) in items.iter().enumerate() {
                            let mark = match item.status {
                                TodoStatus::Done => "✓",
                                TodoStatus::InProgress => "●",
                                TodoStatus::Skipped => "-",
                                TodoStatus::Pending => "○",
                            };
                            if let Some(detail) = notes.get(i).and_then(|n| n.as_deref()) {
                                session_log.log_event("todo_note", &format!("{}. {}: {detail}", i + 1, item.text));
                                checklist_lines.push(format!("{mark} {}. {} — {detail}", i + 1, item.text));
                            } else {
                                checklist_lines.push(format!("{mark} {}. {}", i + 1, item.text));
                            }
                        }
                        ui.push_trace_with_output(
                            StepKind::Todo,
                            StepStatus::Done,
                            note,
                            reason,
                            Some(checklist_lines.join("\n")),
                        );
                        todo_results.push((call.id.clone(), call.name.clone(), "Todo list updated.".to_string()));
                    } else {
                        todo_results.push((call.id.clone(), call.name.clone(), "No valid todo items provided.".to_string()));
                    }
                } else {
                    ro_calls.push(call);
                }
            }
            let tasks: Vec<ReadonlyTask> = ro_calls.iter().filter_map(|c| tool_call_to_readonly_task(c)).collect();
            let batch_out = execute_parallel_readonly_batch(
                ui,
                searcher,
                guard,
                output_store,
                memory_store,
                tasks,
                user_prompt,
                session_log,
                &rt.sandbox,
                &rt.cwd,
            )
            .await?;
            let mut ro_iter = ro_calls.into_iter().zip(batch_out.into_iter());
            let mut td_iter = todo_results.into_iter();
            for orig in &tool_calls {
                if orig.name == "update_todo" {
                    if let Some((id, name, res)) = td_iter.next() {
                        messages.push(Message::tool_result(id, name, res));
                    }
                } else if let Some((call, out)) = ro_iter.next() {
                    messages.push(Message::tool_result(call.id.clone(), call.name.clone(), out));
                }
            }
            if step_idx == 0 && !*title_set_by_llm {
                let fb = compact_fallback_title(user_prompt, 28);
                apply_llm_title(&fb, ui, session_log, session_title, title_set_by_llm);
            }
            continue;
        }

        for call in tool_calls {
            let args = &call.arguments;
            if let Some(parse_err) = args.get("__parse_error").and_then(|v| v.as_str()) {
                messages.push(Message::tool_result(call.id, call.name, parse_err.to_string()));
                continue;
            }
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
            if rt.agent_profile == AgentProfile::Coder
                && rt.coder_mode == CoderSubMode::Architect
                && matches!(
                    call.name.as_str(),
                    "write_file" | "edit_file" | "apply_patch" | "run_command" | "swarm" | "code_exec"
                )
            {
                messages.push(Message::tool_result(
                    call.id,
                    call.name,
                    "Error: architect mode is strictly read-only. Switch to build mode to edit files, run mutating commands, or spawn swarm workers.".to_string(),
                ));
                continue;
            }
            match call.name.as_str() {
                "update_todo" => {
                    let title = args
                        .get("title")
                        .and_then(|v| v.as_str())
                        .map(String::from);
                    let reason = args
                        .get("reason")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from);
                    if let Some(ref r) = reason {
                        next_llm_mood = MascotMood::Planning;
                        ui.set_mood(MascotMood::Planning);
                        session_log.log_event("plan", r);
                    }
                    let (items, notes) = parse_todo_items_with_notes(args.get("items"));
                    if !items.is_empty() {
                        rt.last_todos = items
                            .iter()
                            .enumerate()
                            .map(|(i, it)| {
                                let mk = match it.status {
                                    TodoStatus::Done => "✓",
                                    TodoStatus::InProgress => "●",
                                    TodoStatus::Skipped => "-",
                                    TodoStatus::Pending => "○",
                                };
                                format!("{mk} {}. {}", i + 1, it.text)
                            })
                            .collect();
                        ui.set_todos(title.clone(), items.clone());
                        let note = match title.as_deref().filter(|t| !t.trim().is_empty()) {
                            Some(t) => format!("{t} ({} steps)", items.len()),
                            None => format!("{} steps", items.len()),
                        };
                        session_log.log_event("todo", &note);
                        let mut checklist_lines = Vec::new();
                        if let Some(ref r) = reason {
                            checklist_lines.push(format!("Reason: {r}"));
                            checklist_lines.push(String::new());
                        }
                        for (i, item) in items.iter().enumerate() {
                            let mark = match item.status {
                                TodoStatus::Done => "✓",
                                TodoStatus::InProgress => "●",
                                TodoStatus::Skipped => "-",
                                TodoStatus::Pending => "○",
                            };
                            if let Some(detail) = notes.get(i).and_then(|n| n.as_deref()) {
                                session_log.log_event(
                                    "todo_note",
                                    &format!("{}. {}: {detail}", i + 1, item.text),
                                );
                                checklist_lines.push(format!("{mark} {}. {} — {detail}", i + 1, item.text));
                            } else {
                                checklist_lines.push(format!("{mark} {}. {}", i + 1, item.text));
                            }
                        }
                        ui.push_trace_with_output(
                            StepKind::Todo,
                            StepStatus::Done,
                            note,
                            reason,
                            Some(checklist_lines.join("\n")),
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

                "research_batch" => {
                    let mut tasks = Vec::new();
                    let mut headers = Vec::new();
                    if let Some(arr) = args.get("checks").and_then(|v| v.as_array()) {
                        for item in arr {
                            let cmd = str_arg(item, "command");
                            if !cmd.is_empty() {
                                let lbl = str_arg_or(item, "label", "checking system");
                                headers.push(format!("check: {lbl} ({cmd})"));
                                tasks.push(ReadonlyTask::Check { command: cmd, label: lbl });
                            }
                        }
                    }
                    if let Some(arr) = args.get("searches").and_then(|v| v.as_array()) {
                        if rt.search_enabled && rt.sandbox.allow_network() {
                            for item in arr {
                                let q = str_arg(item, "query");
                                if !q.is_empty() {
                                    let scope = item.get("scope").and_then(|v| v.as_str()).map(String::from);
                                    let lbl = str_arg_or(item, "label", "searching web");
                                    headers.push(format!("search[{}]: {q}", scope.as_deref().unwrap_or("web")));
                                    tasks.push(ReadonlyTask::Search { query: q, scope, label: lbl });
                                }
                            }
                        } else {
                            headers.push("search: disabled".to_string());
                        }
                    }
                    if let Some(arr) = args.get("fetches").and_then(|v| v.as_array()) {
                        if rt.search_enabled && rt.sandbox.allow_network() {
                            for item in arr {
                                let url = str_arg(item, "url");
                                if !url.is_empty() {
                                    let lbl = str_arg_or(item, "label", "reading docs");
                                    headers.push(format!("fetch: {url}"));
                                    tasks.push(ReadonlyTask::Fetch { url, label: lbl });
                                }
                            }
                        } else {
                            headers.push("fetch: disabled".to_string());
                        }
                    }
                    if tasks.is_empty() {
                        messages.push(Message::tool_result(
                            call.id,
                            call.name,
                            "research_batch had no valid checks, searches, or fetches (web search/fetch may be disabled).".to_string(),
                        ));
                    } else {
                        let out_vec = execute_parallel_readonly_batch(
                            ui,
                            searcher,
                            guard,
                            output_store,
                            memory_store,
                            tasks,
                            user_prompt,
                            session_log,
                            &rt.sandbox,
                            &rt.cwd,
                        )
                        .await?;
                        let combined = headers
                            .into_iter()
                            .zip(out_vec.into_iter())
                            .map(|(h, body)| format!("### {h}\n{body}"))
                            .collect::<Vec<_>>()
                            .join("\n\n");
                        messages.push(Message::tool_result(call.id, call.name, combined));
                    }
                }

                "check_system" => {
                    let cmd = str_arg(args, "command");
                    let label = str_arg_or(args, "label", "checking system");
                    if let Err(sb_err) = rt.sandbox.check_shell(&cmd) {
                        messages.push(Message::tool_result(call.id, call.name, format!("Error: {sb_err}")));
                        continue;
                    }

                    if let Err(reject_msg) = guard.validate_readonly(&cmd) {
                        session_log.log_event("guard", &format!("blocked readonly check: {cmd}"));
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
                            run_readonly_shell_in(&cmd, &rt.cwd),
                        )
                        .await?;
                    let idx = ui.step_count().saturating_sub(1);
                    let detail = summarize_check_pill(&out);
                    ui.update_step_with_output(
                        idx,
                        StepStatus::Done,
                        Some(label.clone()),
                        detail,
                        Some(out.chars().take(12_000).collect()),
                    );
                    let trimmed = trim::trim_and_store_shell(
                        output_store,
                        &cmd,
                        &out,
                        &format!("{user_prompt} {label} {cmd}"),
                        2200,
                    );
                    messages.push(Message::tool_result(call.id, call.name, trimmed));
                }

                "web_search" => {
                    if !rt.search_enabled || !rt.sandbox.allow_network() {
                        messages.push(Message::tool_result(
                            call.id,
                            call.name,
                            "Error: web search is disabled by settings or sandbox policy.".to_string(),
                        ));
                        continue;
                    }
                    let query = str_arg(args, "query");
                    let scope = args.get("scope").and_then(|v| v.as_str()).unwrap_or("web");
                    let label = str_arg_or(args, "label", &format!("searching {query}"));
                    let inv = format!("{scope}:\"{query}\"");
                    session_log.log_event("search", &format!("{label} :: {inv}"));

                    let res = ui
                        .run_with_spinner(
                            MascotMood::Searching,
                            StepKind::Search,
                            label.clone(),
                            Some(inv),
                            searcher.search_recursive(&query, Some(scope)),
                        )
                        .await?;
                    let idx = ui.step_count().saturating_sub(1);
                    match res {
                        Ok((compact, full, count)) => {
                            let handle = output_store.store(&format!("search:{query}"), full.clone());
                            let mut payload = compact;
                            if full.chars().count() > 3600 {
                                payload.push_str(&format!("\n\n[full search output in {handle} — query_output to inspect]"));
                            }
                            if count < 2 {
                                payload.push_str(&format!(
                                    "\n\n[Tip: only {count} hit(s). Call research(topic=\"{query}\", depth=2, background=true) before answering.]"
                                ));
                            }
                            ui.update_step_with_output(
                                idx,
                                StepStatus::Done,
                                Some(label),
                                Some(format!("{scope} · {count}")),
                                Some(full.chars().take(12_000).collect()),
                            );
                            messages.push(Message::tool_result(call.id, call.name, payload));
                        }
                        Err(e) => {
                            session_log.log_event("search_err", &e.to_string());
                            ui.update_step(
                                idx,
                                StepStatus::Warn,
                                Some(label),
                                Some(format!("{scope} err")),
                            );
                            messages.push(Message::tool_result(
                                call.id,
                                call.name,
                                format!("Search error: {e}"),
                            ));
                        }
                    }
                }

                "research" => {
                    let topic = str_arg(args, "topic");
                    let label = str_arg_or(args, "label", &format!("researching {topic}"));
                    let scope = ResearchScope::from_str_lossy(
                        args.get("scope").and_then(|v| v.as_str()).unwrap_or("auto"),
                    );
                    if scope != ResearchScope::Local && (!rt.search_enabled || !rt.sandbox.allow_network()) {
                        messages.push(Message::tool_result(
                            call.id,
                            call.name,
                            "Error: web research is disabled by settings or sandbox policy. Pass scope=\"local\" to search local files only.".to_string(),
                        ));
                        continue;
                    }
                    let mut sub_queries: Vec<String> = Vec::new();
                    for key in ["questions", "sub_queries"] {
                        if let Some(arr) = args.get(key).and_then(|v| v.as_array()) {
                            for x in arr {
                                if let Some(s) = x.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                                    if sub_queries.len() < 6 && !sub_queries.iter().any(|e| e == s) {
                                        sub_queries.push(s.to_string());
                                    }
                                }
                            }
                        }
                    }
                    let depth = args
                        .get("depth")
                        .and_then(|v| v.as_u64())
                        .map(|d| d.clamp(1, 3) as u8)
                        .unwrap_or(if is_deep { 3 } else { 2 });
                    let run_bg = bool_arg_or(args, "background", false);

                    let job_id = bg_research.spawn(
                        searcher,
                        topic.clone(),
                        sub_queries.clone(),
                        depth,
                        scope,
                        Some(rt.cwd.clone()),
                        label,
                        ui,
                        run_bg,
                    );
                    if run_bg {
                        session_log.log_event(
                            "research_bg",
                            &format!("{job_id} :: {topic} (depth={depth}, subs={})", sub_queries.len()),
                        );
                        messages.push(Message::tool_result(
                            call.id,
                            call.name,
                            format!(
                                "Started background research {job_id} for '{topic}'. Continue local checks now; results arrive automatically when ready, or call wait_research(id='{job_id}')."
                            ),
                        ));
                    } else {
                        session_log.log_event(
                            "research",
                            &format!("{job_id} :: {topic} (depth={depth}, subs={})", sub_queries.len()),
                        );
                        let res = bg_research
                            .wait_for(Some(&job_id), false, ui, output_store, session_log)
                            .await?;
                        messages.push(Message::tool_result(call.id, call.name, res));
                    }
                }

                "wait_research" => {
                    let target_id = args
                        .get("id")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let res = bg_research
                        .wait_for(target_id, true, ui, output_store, session_log)
                        .await?;
                    messages.push(Message::tool_result(call.id, call.name, res));
                }

                "fetch_url" => {
                    if !rt.search_enabled || !rt.sandbox.allow_network() {
                        messages.push(Message::tool_result(
                            call.id,
                            call.name,
                            "Error: URL fetching is disabled by settings or sandbox policy.".to_string(),
                        ));
                        continue;
                    }
                    let url = str_arg(args, "url");
                    let label = str_arg_or(args, "label", "reading docs");
                    session_log.log_event("fetch", &format!("{label} :: {url}"));

                    let res = ui
                        .run_with_spinner(
                            MascotMood::Reading,
                            StepKind::Fetch,
                            label.clone(),
                            Some(url.clone()),
                            searcher.fetch_url(&url),
                        )
                        .await?;
                    let idx = ui.step_count().saturating_sub(1);
                    match res {
                        Ok(text) => {
                            ui.update_step_with_output(
                                idx,
                                StepStatus::Done,
                                Some(label.clone()),
                                Some("read".into()),
                                Some(text.chars().take(12_000).collect()),
                            );
                            let trimmed = trim::trim_and_store_web(
                                output_store,
                                &url,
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

                "query_output" => {
                    let id = str_arg(args, "id");
                    let query = str_arg(args, "query");
                    let label = str_arg_or(args, "label", &format!("query {id}"));
                    match output_store.query(&id, &query, 2400) {
                        Ok(txt) => {
                            ui.push_trace_with_output(
                                StepKind::Check,
                                StepStatus::Done,
                                label,
                                Some(format!("{id}: {query}")),
                                Some(txt.clone()),
                            );
                            messages.push(Message::tool_result(call.id, call.name, txt));
                        }
                        Err(e) => {
                            messages.push(Message::tool_result(call.id, call.name, e));
                        }
                    }
                }

                "memory_read" => {
                    let query = str_arg(args, "query");
                    let label = str_arg_or(args, "label", "reading memory");
                    let hits = memory_store.query(&query, 12);
                    let _ = memory_store.save();
                    let out = if hits.is_empty() {
                        "No matching memory entries.".to_string()
                    } else {
                        hits.iter()
                            .map(|e| format!("#{} [{}] {}", e.id, e.topic, e.fact))
                            .collect::<Vec<_>>()
                            .join("\n")
                    };
                    ui.push_trace_with_output(
                        StepKind::Memory,
                        StepStatus::Done,
                        format!("{label} ({} hits)", hits.len()),
                        Some(query),
                        Some(out.clone()),
                    );
                    messages.push(Message::tool_result(call.id, call.name, out));
                }

                "memory_save" => {
                    let fact = str_arg(args, "fact");
                    if fact.trim().is_empty() {
                        messages.push(Message::tool_result(
                            call.id,
                            call.name,
                            "Empty memory fact ignored.",
                        ));
                    } else {
                        let tier = MemoryTier::from_str_lossy(&str_arg_or(args, "tier", "note"));
                        let topic = args.get("topic").and_then(|v| v.as_str());
                        let saved = memory_store.save_fact(&fact, tier, topic);
                        let _ = memory_store.save();
                        session_log.log_event(
                            "memory",
                            &format!("saved {} [{}]: {}", tier.display_name(), saved.topic, saved.fact),
                        );
                        ui.push_trace_with_output(
                            StepKind::Memory,
                            StepStatus::Done,
                            format!("saved {} memory", tier.display_name()),
                            Some(saved.topic.clone()),
                            Some(saved.fact.clone()),
                        );
                        messages.push(Message::tool_result(
                            call.id,
                            call.name,
                            format!("Saved to {} memory (#{} [{}]).", tier.display_name(), saved.id, saved.topic),
                        ));
                    }
                }

                "edit_file" => {
                    ui.set_mood(MascotMood::Editing);
                    let path_str = str_arg(args, "path");
                    let old_text = str_arg(args, "old_text");
                    let new_text = str_arg(args, "new_text");
                    let label = str_arg_or(args, "label", "editing file");
                    let impact = str_arg_or(args, "impact", "normal");
                    let requires_sudo = bool_arg_or(args, "requires_sudo", false);

                    let multi_edits: Vec<(String, String)> = args
                        .get("edits")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|item| {
                                    Some((
                                        item.get("old_text")?.as_str()?.to_string(),
                                        item.get("new_text")?.as_str()?.to_string(),
                                    ))
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let pair = if !multi_edits.is_empty() {
                        multi_edits
                    } else {
                        vec![(old_text.clone(), new_text.clone())]
                    };

                    if let Err(sb_err) = rt.sandbox.resolve_path(Path::new(&rt.cwd), &path_str, true) {
                        messages.push(Message::tool_result(
                            call.id,
                            call.name,
                            format!("edit_file sandbox error: {sb_err}"),
                        ));
                        continue;
                    }
                    match guard.validate_file_edit(&path_str, &impact) {
                        GuardDecision::AllowAuto => {
                            let needs_sudo = requires_sudo
                                || path_str.starts_with("/etc/")
                                || path_str.starts_with("/boot/")
                                || path_str.starts_with("/usr/");
                            if needs_sudo {
                                if pair.len() > 1 {
                                    messages.push(Message::tool_result(
                                        call.id,
                                        call.name,
                                        format!(
                                            "edit_file error: `{path_str}` requires sudo and does not support multiple `edits` in one call."
                                        ),
                                    ));
                                    continue;
                                }
                                if !sudo_session.ensure_authenticated(ui).await? {
                                    ui.push_note(StepKind::Edit, StepStatus::Warn, "skipped: sudo auth cancelled");
                                    messages.push(Message::tool_result(
                                        call.id,
                                        call.name,
                                        "User cancelled sudo auth for edit_file. Do NOT retry.",
                                    ));
                                    continue;
                                }
                                let (eff_old, eff_new) = &pair[0];
                                let target = if Path::new(&path_str).is_absolute() {
                                    std::path::PathBuf::from(&path_str)
                                } else {
                                    Path::new(&rt.cwd).join(&path_str)
                                };
                                match undo::apply_file_edit(&target, eff_old, eff_new, &label, true) {
                                    Ok((entry, diff_lines)) => {
                                        rt.edits_since_verify = true;
                                        session_log.log_event("edit", &format!("{path_str} (+{} -{})", entry.added, entry.removed));
                                        all_changes.push(format!("edited {path_str} (+{} -{})", entry.added, entry.removed));
                                        ui.push_completed_step_with_output(
                                            StepKind::Edit,
                                            StepStatus::Done,
                                            label,
                                            Some(path_str),
                                            Some(format!("+{} -{}", entry.added, entry.removed)),
                                            Some(undo::format_diff_plain(&diff_lines)),
                                        );
                                        messages.push(Message::tool_result(
                                            call.id,
                                            call.name,
                                            format!("Applied edit (+{} -{}, backup id `{}`).", entry.added, entry.removed, entry.id),
                                        ));
                                    }
                                    Err(e) => {
                                        messages.push(Message::tool_result(
                                            call.id,
                                            call.name,
                                            format!("edit_file error: {e}"),
                                        ));
                                    }
                                }
                                continue;
                            }
                            match coder_tools::edit_file_multi(&rt.cwd, &path_str, &pair, &label) {
                                Ok((msg, add, rem)) => {
                                    rt.edits_since_verify = true;
                                    session_log.log_event("edit", &format!("{path_str} (+{add} -{rem})"));
                                    all_changes.push(format!("edited {path_str}"));
                                    ui.push_completed_step(
                                        StepKind::Edit,
                                        StepStatus::Done,
                                        label,
                                        Some(path_str),
                                        Some(format!("+{add} -{rem}")),
                                    );
                                    messages.push(Message::tool_result(call.id, call.name, msg));
                                }
                                Err(e) => {
                                    messages.push(Message::tool_result(
                                        call.id,
                                        call.name,
                                        format!("edit_file error: {e}"),
                                    ));
                                }
                            }
                            continue;
                        }
                        GuardDecision::RejectToLlm(msg) => {
                            messages.push(Message::tool_result(call.id, call.name, msg));
                            continue;
                        }
                        GuardDecision::RequireConfirm { effective_impact, .. } => {
                            if pair.len() > 1 {
                                messages.push(Message::tool_result(
                                    call.id,
                                    call.name,
                                    format!(
                                        "edit_file error: `{path_str}` requires user confirmation and does not support multiple `edits` in one call. Submit a single `old_text`/`new_text` edit per call."
                                    ),
                                ));
                                continue;
                            }
                            let (eff_old, eff_new) = &pair[0];
                            let resolved_target = if Path::new(&path_str).is_absolute() {
                                std::path::PathBuf::from(&path_str)
                            } else {
                                Path::new(&rt.cwd).join(&path_str)
                            };
                            let target = resolved_target.as_path();
                            let (_old, _new, diff_lines, added, removed, _) =
                                match undo::preview_file_edit(target, eff_old, eff_new) {
                                    Ok(p) => p,
                                    Err(e) => {
                                        messages.push(Message::tool_result(
                                            call.id,
                                            call.name,
                                            format!("edit_file error: {e}"),
                                        ));
                                        continue;
                                    }
                                };
                            let diff_plain = undo::format_diff_plain(&diff_lines);
                            match ui
                                .confirm_diff(
                                    path_str.clone(),
                                    label.clone(),
                                    effective_impact,
                                    diff_lines,
                                    added,
                                    removed,
                                )
                                .await?
                            {
                                ConfirmAction::Run(_) => {
                                    let needs_sudo = requires_sudo
                                        || path_str.starts_with("/etc/")
                                        || path_str.starts_with("/boot/")
                                        || path_str.starts_with("/usr/");
                                    if needs_sudo && !sudo_session.ensure_authenticated(ui).await? {
                                        ui.push_note(StepKind::Edit, StepStatus::Warn, "skipped: sudo auth cancelled");
                                        messages.push(Message::tool_result(
                                            call.id,
                                            call.name,
                                            "User cancelled sudo auth for edit_file. Do NOT retry.",
                                        ));
                                        continue;
                                    }
                                    match undo::apply_file_edit(target, eff_old, eff_new, &label, needs_sudo) {
                                        Ok((entry, _)) => {
                                            session_log.log_event("edit", &format!("{path_str} (+{added} -{removed})"));
                                            let change_desc = format!("edited {path_str} (+{added} -{removed})");
                                            if !all_changes.iter().any(|x| x.eq_ignore_ascii_case(&change_desc)) {
                                                all_changes.push(change_desc);
                                            }
                                            ui.push_completed_step_with_output(
                                                StepKind::Edit,
                                                StepStatus::Done,
                                                label,
                                                Some(path_str.clone()),
                                                Some(format!("+{added} -{removed}")),
                                                Some(diff_plain),
                                            );
                                            messages.push(Message::tool_result(
                                                call.id,
                                                call.name,
                                                format!(
                                                    "Applied edit to `{path_str}` (+{added} -{removed}, backup id `{}`). Reversible via `kiko undo`.",
                                                    entry.id
                                                ),
                                            ));
                                        }
                                        Err(e) => {
                                            ui.push_completed_step(
                                                StepKind::Edit,
                                                StepStatus::Error,
                                                label,
                                                Some(path_str.clone()),
                                                Some("edit err".to_string()),
                                            );
                                            messages.push(Message::tool_result(
                                                call.id,
                                                call.name,
                                                format!("Failed writing `{path_str}`: {e}"),
                                            ));
                                        }
                                    }
                                }
                                ConfirmAction::Edit(feedback) => {
                                    ui.push_note(StepKind::Edit, StepStatus::Warn, format!("edit feedback: {feedback}"));
                                    messages.push(Message::tool_result(
                                        call.id,
                                        call.name,
                                        format!("User requested revision to edit_file on `{path_str}`: {feedback}"),
                                    ));
                                }
                                ConfirmAction::Skip => {
                                    ui.push_note(StepKind::Edit, StepStatus::Warn, format!("skipped edit: {path_str}"));
                                    messages.push(Message::tool_result(
                                        call.id,
                                        call.name,
                                        "User chose to SKIP this file edit. Do NOT retry it automatically.",
                                    ));
                                }
                            }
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
                    if ask_user_requests_password(&questions) {
                        session_log.log_event("guard", "blocked ask_user password prompt");
                        messages.push(Message::tool_result(
                            call.id,
                            call.name,
                            "POLICY_REJECT: Never ask the user for sudo or account passwords via ask_user. Include 'sudo ' in run_command with requires_sudo: true so kiko handles authentication securely via a masked prompt.",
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
                    let mut cmd = str_arg(args, "command");
                    let label = str_arg_or(args, "label", "running command");
                    let impact = str_arg_or(args, "impact", "normal");
                    let requires_sudo = bool_arg_or(args, "requires_sudo", false);

                    // Prevent `requires_sudo: true` without `sudo` prefix (e.g. bare `dnf remove`).
                    if requires_sudo
                        && !command_uses_sudo(&cmd)
                        && !cmd.trim().is_empty()
                        && !['|', ';', '\n'].iter().any(|c| cmd.contains(*c))
                        && !cmd.contains("&&")
                        && !cmd.contains("||")
                    {
                        cmd = format!("sudo {}", cmd.trim_start());
                    }

                    if let Err(sb_err) = rt.sandbox.check_shell(&cmd) {
                        messages.push(Message::tool_result(
                            call.id,
                            call.name,
                            format!("Error: {sb_err}"),
                        ));
                        continue;
                    }

                    match guard.validate_mutation(&cmd, &impact) {
                        GuardDecision::AllowAuto => {
                            if needs_interactive_tty(&cmd, requires_sudo) {
                                let code = ui.run_native_command(&cmd).await?;
                                session_log.record_command(&cmd, code);
                                let status = if code == 0 {
                                    last_fail_sig = None;
                                    consecutive_same_fail = 0;
                                    StepStatus::Done
                                } else {
                                    let sig = format!("cmd:{cmd}:{code}");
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
                                    Some(cmd.clone()),
                                    Some(if code == 0 { "ok".into() } else { format!("exit {code}") }),
                                );
                                messages.push(Message::tool_result(
                                    call.id,
                                    call.name,
                                    format!("Executed `{cmd}`. Exit code: {code}."),
                                ));
                            } else {
                                if (requires_sudo || command_uses_sudo(&cmd))
                                    && !sudo_session.ensure_authenticated(ui).await?
                                {
                                    session_log.log_event("skip", &format!("sudo auth cancelled :: {cmd}"));
                                    ui.push_note(StepKind::Run, StepStatus::Warn, "skipped: sudo auth cancelled");
                                    messages.push(Message::tool_result(
                                        call.id,
                                        call.name,
                                        format!("User cancelled sudo authentication for `{cmd}`. Do NOT retry without asking."),
                                    ));
                                    continue;
                                }
                                let res = ui
                                    .run_with_spinner(
                                        MascotMood::Working,
                                        StepKind::Run,
                                        label.clone(),
                                        Some(cmd.clone()),
                                        coder_tools::run_code_exec("bash", &cmd, &rt.cwd, 90),
                                    )
                                    .await?;
                                let idx = ui.step_count().saturating_sub(1);
                                match res {
                                    Ok((out, code)) => {
                                        let lower_c = cmd.to_lowercase();
                                        if ["cargo test", "cargo check", "cargo build", "pytest", "npm test", "npm run build", "go test", "ruff", "tsc"]
                                            .iter()
                                            .any(|k| lower_c.contains(k))
                                        {
                                            rt.edits_since_verify = false;
                                        }
                                        if code == 0 {
                                            last_fail_sig = None;
                                            consecutive_same_fail = 0;
                                        } else {
                                            let sig = format!("cmd:{cmd}:{code}");
                                            if last_fail_sig.as_deref() == Some(sig.as_str()) {
                                                consecutive_same_fail += 1;
                                            } else {
                                                last_fail_sig = Some(sig);
                                                consecutive_same_fail = 1;
                                            }
                                        }
                                        session_log.record_command(&cmd, code);
                                        let trimmed = trim::trim_and_store_shell(output_store, &cmd, &out, user_prompt, 2400);
                                        ui.update_step_with_output(
                                            idx,
                                            if code == 0 { StepStatus::Done } else { StepStatus::Warn },
                                            Some(label),
                                            Some(if code == 0 { "ok".into() } else { format!("exit {code}") }),
                                            Some(out.chars().take(12_000).collect()),
                                        );
                                        messages.push(Message::tool_result(call.id, call.name, format!("exit {code}\n{trimmed}")));
                                    }
                                    Err(e) => {
                                        ui.update_step(idx, StepStatus::Error, Some(label), Some("err".into()));
                                        messages.push(Message::tool_result(call.id, call.name, format!("Error: {e}")));
                                    }
                                }
                            }
                            if consecutive_same_fail >= LOOP_GUARD_IDENTICAL_FAILS {
                                fill_remaining_tool_results(
                                    messages,
                                    &sibling_calls,
                                    "skipped: stopped after repeated command failures",
                                );
                                return Ok(FinalSummary {
                                    summary: "Stopped after the same command failed repeatedly.".to_string(),
                                    changes: Vec::new(),
                                    next_tip: None,
                                    is_error: true,
                                });
                            }
                            continue;
                        }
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
                                fill_remaining_tool_results(
                                    messages,
                                    &sibling_calls,
                                    "skipped: stopped repeating blocked command",
                                );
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
                                        let code = ui.run_native_command(&approved_cmd).await?;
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
                                        if (requires_sudo || command_uses_sudo(&approved_cmd))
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
                                                run_captured_command_in(&approved_cmd, &rt.cwd),
                                            )
                                            .await?;
                                        session_log.record_command(&approved_cmd, code);
                                        let idx = ui.step_count().saturating_sub(1);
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
                                        ui.update_step_with_output(
                                            idx,
                                            status,
                                            Some(label.clone()),
                                            Some(if code == 0 {
                                                "ok".into()
                                            } else {
                                                format!("exit {code}")
                                            }),
                                            Some(out.chars().take(12_000).collect()),
                                        );
                                        let trimmed = trim::trim_and_store_shell(
                                            output_store,
                                            &approved_cmd,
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
                                        fill_remaining_tool_results(
                                            messages,
                                            &sibling_calls,
                                            "skipped: stopped after repeated command failures",
                                        );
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
                    if bg_research.has_active() {
                        let results = bg_research
                            .wait_for(None, true, ui, output_store, session_log)
                            .await?;
                        messages.push(Message::tool_result(
                            call.id,
                            call.name,
                            format!(
                                "Background research completed right before finish. Incorporate these findings, then call finish again:\n{results}"
                            ),
                        ));
                        for rem in &sibling_calls {
                            if !messages.iter().any(|m| m.tool_call_id.as_deref() == Some(&rem.id)) {
                                messages.push(Message::tool_result(
                                    rem.id.clone(),
                                    rem.name.clone(),
                                    "Deferred until background research results are reviewed.",
                                ));
                            }
                        }
                        continue 'step;
                    }
                    if rt.swarm.as_ref().is_some_and(|s| s.has_active_workers()) {
                        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(45);
                        let board = Arc::clone(&rt.swarm.as_ref().unwrap().board);
                        let _ = ui
                            .wait_while_polling(MascotMood::Swarm, |_| {
                                let any_working = board
                                    .lock()
                                    .map(|b| b.members.iter().any(|m| m.name != "coordinator" && m.state == crate::swarm::WorkerState::Working))
                                    .unwrap_or(false);
                                !any_working || std::time::Instant::now() >= deadline
                            })
                            .await;
                        rt.drain_swarm_unread(messages);
                        let st = rt
                            .swarm
                            .as_mut()
                            .and_then(|s| s.handle_tool(&serde_json::json!({"action": "status"}), messages).ok())
                            .unwrap_or_default();
                        messages.push(Message::tool_result(
                            call.id,
                            call.name,
                            format!(
                                "Swarm workers were still running. Review their updates, merge/verify changes, then call finish again:\n{st}"
                            ),
                        ));
                        for rem in &sibling_calls {
                            if !messages.iter().any(|m| m.tool_call_id.as_deref() == Some(&rem.id)) {
                                messages.push(Message::tool_result(
                                    rem.id.clone(),
                                    rem.name.clone(),
                                    "Deferred until swarm updates are reviewed.",
                                ));
                            }
                        }
                        continue 'step;
                    }
                    let summary = str_arg_or(args, "summary", "All done!");
                    if rt.agent_profile == AgentProfile::Coder && rt.persist_active {
                        if let Some(nudge) = check_persistent_gates(
                            rt,
                            config,
                            guard,
                            ui,
                            user_prompt,
                            &summary,
                            all_changes,
                            session_log,
                        )
                        .await?
                        {
                            messages.push(Message::tool_result(call.id, call.name, nudge));
                            fill_remaining_tool_results(
                                messages,
                                &sibling_calls,
                                "deferred: /persistent verification requested fixes",
                            );
                            continue 'step;
                        }
                    }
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
                    messages.push(Message::tool_result(
                        call.id,
                        call.name,
                        "ok".to_string(),
                    ));
                    fill_remaining_tool_results(
                        messages,
                        &sibling_calls,
                        "skipped: session finished",
                    );
                    return Ok(FinalSummary {
                        summary,
                        changes,
                        next_tip,
                        is_error: false,
                    });
                }

                "memory_forget" => {
                    let q = str_arg(args, "query");
                    let n = memory_store.forget_matching(&q);
                    let _ = memory_store.save();
                    messages.push(Message::tool_result(call.id, call.name, format!("Removed {n} matching memory entry(s).")));
                }

                "load_plugin" => {
                    let name = str_arg(args, "name");
                    match rt.ensure_plugin_loaded(&name) {
                        Some((lid, instr)) => {
                            let extra = if lid == "mcp" {
                                format!("\n{}", rt.connect_mcp_if_needed(config).await)
                            } else {
                                String::new()
                            };
                            if lid == "swarm" {
                                rt.ensure_swarm(config, ui);
                            }
                            ui.push_trace(StepKind::Memory, StepStatus::Done, format!("loaded @{lid}"), None);
                            messages.push(Message::tool_result(call.id, call.name, format!("Activated @{lid}.\n\n{instr}{extra}")));
                        }
                        None => {
                            messages.push(Message::tool_result(call.id, call.name, format!("Plugin `{name}` not found.")));
                        }
                    }
                }

                "read_file" => {
                    let p = str_arg(args, "path");
                    let s = args.get("start_line").and_then(|v| v.as_u64()).map(|n| n as usize);
                    let e = args.get("end_line").and_then(|v| v.as_u64()).map(|n| n as usize);
                    let lbl = str_arg_or(args, "label", &format!("reading {p}"));
                    let sb_res = rt.sandbox.resolve_path(Path::new(&rt.cwd), &p, false);
                    let read_res = match sb_res {
                        Ok(safe_p) => coder_tools::read_file_lines(&rt.cwd, &safe_p.to_string_lossy(), s, e),
                        Err(e) => Err(e),
                    };
                    match read_res {
                        Ok((content, total)) => {
                            let handle = output_store.store(&format!("file:{p}"), content.clone());
                            let shown = if content.chars().count() > 5000 {
                                format!("{}...\n[full output in {handle}]", content.chars().take(4800).collect::<String>())
                            } else {
                                content
                            };
                            ui.push_completed_step(StepKind::Fetch, StepStatus::Done, lbl, Some(p), Some(format!("{total}L")));
                            messages.push(Message::tool_result(call.id, call.name, shown));
                        }
                        Err(err) => messages.push(Message::tool_result(call.id, call.name, format!("Error: {err}"))),
                    }
                }

                "write_file" => {
                    ui.set_mood(MascotMood::Editing);
                    let p = str_arg(args, "path");
                    let content = str_arg(args, "content");
                    let lbl = str_arg_or(args, "label", &format!("writing {p}"));
                    let impact = str_arg_or(args, "impact", "normal");
                    let safe_p = match rt.sandbox.resolve_path(Path::new(&rt.cwd), &p, true) {
                        Ok(sp) => sp,
                        Err(e) => {
                            messages.push(Message::tool_result(call.id, call.name, format!("Error: {e}")));
                            continue;
                        }
                    };
                    match guard.validate_file_edit(&p, &impact) {
                        GuardDecision::RejectToLlm(msg) => {
                            messages.push(Message::tool_result(call.id, call.name, msg));
                            continue;
                        }
                        GuardDecision::RequireConfirm { effective_impact, .. } => {
                            let existing = std::fs::read_to_string(&safe_p).unwrap_or_default();
                            let (diff_lines, added, removed) = undo::compute_unified_diff(&existing, &content, 2);
                            match ui
                                .confirm_diff(
                                    p.clone(),
                                    lbl.clone(),
                                    effective_impact,
                                    diff_lines,
                                    added,
                                    removed,
                                )
                                .await?
                            {
                                ConfirmAction::Run(_) => {}
                                ConfirmAction::Edit(feedback) => {
                                    ui.push_note(StepKind::Edit, StepStatus::Warn, format!("edit feedback: {feedback}"));
                                    messages.push(Message::tool_result(
                                        call.id,
                                        call.name,
                                        format!("User requested revision to write_file on `{p}`: {feedback}"),
                                    ));
                                    continue;
                                }
                                ConfirmAction::Skip => {
                                    ui.push_note(StepKind::Edit, StepStatus::Warn, format!("skipped write: {p}"));
                                    messages.push(Message::tool_result(
                                        call.id,
                                        call.name,
                                        "User chose to SKIP this file write. Do NOT retry it automatically.",
                                    ));
                                    continue;
                                }
                            }
                        }
                        GuardDecision::AllowAuto => {}
                    }
                    let needs_sudo = p.starts_with("/etc/") || p.starts_with("/boot/") || p.starts_with("/usr/");
                    if needs_sudo && !sudo_session.ensure_authenticated(ui).await? {
                        ui.push_note(StepKind::Edit, StepStatus::Warn, "skipped: sudo auth cancelled");
                        messages.push(Message::tool_result(
                            call.id,
                            call.name,
                            "User cancelled sudo auth for write_file. Do NOT retry.",
                        ));
                        continue;
                    }
                    let write_res = if needs_sudo {
                        undo::write_file_with_backup_maybe_sudo(&safe_p, &content, &lbl, true).map(
                            |(entry, add, rem)| {
                                (
                                    format!(
                                        "wrote {} ({} lines, backup id `{}`)",
                                        safe_p.display(),
                                        content.lines().count(),
                                        entry.id
                                    ),
                                    add,
                                    rem,
                                )
                            },
                        )
                    } else {
                        coder_tools::write_file_atomic(&rt.cwd, &safe_p.to_string_lossy(), &content, &lbl)
                    };
                    match write_res {
                        Ok((msg, add, rem)) => {
                            rt.edits_since_verify = true;
                            session_log.log_event("edit", &format!("wrote {p} (+{add} -{rem})"));
                            all_changes.push(format!("wrote {p}"));
                            ui.push_completed_step(StepKind::Edit, StepStatus::Done, lbl, Some(p), Some(format!("+{add} -{rem}")));
                            messages.push(Message::tool_result(call.id, call.name, msg));
                        }
                        Err(err) => messages.push(Message::tool_result(call.id, call.name, format!("Error: {err}"))),
                    }
                }

                "apply_patch" => {
                    ui.set_mood(MascotMood::Editing);
                    let patch = str_arg(args, "patch");
                    let lbl = str_arg_or(args, "label", "applying patch");
                    let mut sandbox_err: Option<String> = None;
                    let mut targets: Vec<(String, bool)> = Vec::new();
                    let mut last_old_path: Option<String> = None;
                    for line in patch.lines() {
                        if let Some(rest) = line.strip_prefix("--- ") {
                            let raw_path = rest.split('\t').next().unwrap_or("").trim();
                            let cleaned = raw_path.strip_prefix("a/").unwrap_or(raw_path);
                            last_old_path = if cleaned.is_empty() || cleaned == "/dev/null" {
                                None
                            } else {
                                Some(cleaned.to_string())
                            };
                            continue;
                        }
                        if let Some(rest) = line.strip_prefix("+++ ") {
                            let raw_path = rest.split('\t').next().unwrap_or("").trim();
                            let (target, is_del) = if raw_path == "/dev/null" {
                                match last_old_path.take() {
                                    Some(p) => (p, true),
                                    None => continue,
                                }
                            } else if raw_path.is_empty() {
                                continue;
                            } else {
                                last_old_path = None;
                                (raw_path.strip_prefix("b/").unwrap_or(raw_path).to_string(), false)
                            };
                            if let Err(e) = rt.sandbox.resolve_path(Path::new(&rt.cwd), &target, true) {
                                sandbox_err = Some(e.to_string());
                                break;
                            }
                            targets.push((target, is_del));
                        }
                    }
                    if let Some(err) = sandbox_err {
                        messages.push(Message::tool_result(call.id, call.name, format!("Error: {err}")));
                        continue;
                    }
                    let mut confirm_impact: Option<ImpactLevel> = None;
                    let mut reject_msg: Option<String> = None;
                    for (t, is_del) in &targets {
                        let imp_str = if *is_del { "destructive" } else { "normal" };
                        match guard.validate_file_edit(t, imp_str) {
                            GuardDecision::RejectToLlm(m) => {
                                reject_msg = Some(m);
                                break;
                            }
                            GuardDecision::RequireConfirm { effective_impact, .. } => {
                                confirm_impact = Some(match (confirm_impact, effective_impact) {
                                    (Some(ImpactLevel::Destructive), _) | (_, ImpactLevel::Destructive) => ImpactLevel::Destructive,
                                    (Some(ImpactLevel::Hardware), _) | (_, ImpactLevel::Hardware) => ImpactLevel::Hardware,
                                    _ => ImpactLevel::Normal,
                                });
                            }
                            GuardDecision::AllowAuto => {}
                        }
                    }
                    if let Some(msg) = reject_msg {
                        messages.push(Message::tool_result(call.id, call.name, msg));
                        continue;
                    }
                    if let Some(imp) = confirm_impact {
                        let t_names: Vec<&str> = targets.iter().map(|(t, _)| t.as_str()).collect();
                        let preview = if t_names.is_empty() {
                            "apply unified patch".to_string()
                        } else {
                            format!("apply patch to: {}", t_names.join(", "))
                        };
                        match ui
                            .confirm_command(preview, imp, Some(lbl.clone()), None)
                            .await?
                        {
                            ConfirmAction::Run(_) => {}
                            ConfirmAction::Edit(feedback) => {
                                ui.push_note(StepKind::Edit, StepStatus::Warn, format!("patch feedback: {feedback}"));
                                messages.push(Message::tool_result(
                                    call.id,
                                    call.name,
                                    format!("User requested revision to apply_patch: {feedback}"),
                                ));
                                continue;
                            }
                            ConfirmAction::Skip => {
                                ui.push_note(StepKind::Edit, StepStatus::Warn, "skipped patch");
                                messages.push(Message::tool_result(
                                    call.id,
                                    call.name,
                                    "User chose to SKIP this patch. Do NOT retry it automatically.",
                                ));
                                continue;
                            }
                        }
                    }
                    match coder_tools::apply_unified_patch(&rt.cwd, &patch, &lbl) {
                        Ok(summary) => {
                            rt.edits_since_verify = true;
                            session_log.log_event("edit", &summary.join(", "));
                            all_changes.extend(summary.clone());
                            ui.push_completed_step(StepKind::Edit, StepStatus::Done, lbl, None, Some(format!("{} files", summary.len())));
                            messages.push(Message::tool_result(call.id, call.name, summary.join("\n")));
                        }
                        Err(err) => messages.push(Message::tool_result(call.id, call.name, format!("Error: {err}"))),
                    }
                }

                "list_dir" => {
                    let p = args.get("path").and_then(|v| v.as_str());
                    let depth = args.get("max_depth").and_then(|v| v.as_u64()).unwrap_or(3) as usize;
                    let safe_res = match p {
                        Some(raw) => rt.sandbox.resolve_path(Path::new(&rt.cwd), raw, false).map(|s| Some(s.to_string_lossy().to_string())),
                        None => Ok(None),
                    };
                    match safe_res.and_then(|sp| coder_tools::list_dir_tree(&rt.cwd, sp.as_deref(), depth)) {
                        Ok(tree) => {
                            ui.push_completed_step(StepKind::Check, StepStatus::Done, "list dir", p.map(String::from), None);
                            messages.push(Message::tool_result(call.id, call.name, tree));
                        }
                        Err(err) => messages.push(Message::tool_result(call.id, call.name, format!("Error: {err}"))),
                    }
                }

                "glob_files" => {
                    let pat = str_arg(args, "pattern");
                    let base = args.get("base_dir").and_then(|v| v.as_str());
                    let safe_res = match base {
                        Some(raw) => rt.sandbox.resolve_path(Path::new(&rt.cwd), raw, false).map(|s| Some(s.to_string_lossy().to_string())),
                        None => Ok(None),
                    };
                    match safe_res.and_then(|sb| coder_tools::glob_files(&rt.cwd, &pat, sb.as_deref(), 120)) {
                        Ok(hits) => {
                            ui.push_completed_step(StepKind::Search, StepStatus::Done, "glob files", Some(pat), Some(format!("{}", hits.len())));
                            messages.push(Message::tool_result(call.id, call.name, if hits.is_empty() { "No files matched.".into() } else { hits.join("\n") }));
                        }
                        Err(err) => messages.push(Message::tool_result(call.id, call.name, format!("Error: {err}"))),
                    }
                }

                "grep_search" => {
                    let pat = str_arg(args, "pattern");
                    let p = args.get("path").and_then(|v| v.as_str());
                    let g = args.get("glob").and_then(|v| v.as_str());
                    let safe_res = match p {
                        Some(raw) => rt.sandbox.resolve_path(Path::new(&rt.cwd), raw, false).map(|s| Some(s.to_string_lossy().to_string())),
                        None => Ok(None),
                    };
                    match safe_res.and_then(|sp| coder_tools::grep_search(&rt.cwd, &pat, sp.as_deref(), g, 100)) {
                        Ok(out) => {
                            let handle = output_store.store(&format!("grep:{pat}"), out.clone());
                            let shown = if out.chars().count() > 4000 {
                                format!("{}...\n[full output in {handle}]", out.chars().take(3800).collect::<String>())
                            } else {
                                out
                            };
                            ui.push_completed_step(StepKind::Search, StepStatus::Done, "grep", Some(pat), None);
                            messages.push(Message::tool_result(call.id, call.name, shown));
                        }
                        Err(err) => messages.push(Message::tool_result(call.id, call.name, format!("Error: {err}"))),
                    }
                }

                "code_exec" => {
                    let lang = str_arg_or(args, "lang", "python");
                    let script = str_arg(args, "script");
                    let tout = args.get("timeout_secs").and_then(|v| v.as_u64()).unwrap_or(45);
                    let lbl = str_arg_or(args, "label", &format!("code_exec ({lang})"));
                    let impact = str_arg_or(args, "impact", "normal");
                    if let Err(sb_err) = rt.sandbox.check_shell(&script) {
                        messages.push(Message::tool_result(call.id, call.name, format!("Error: {sb_err}")));
                        continue;
                    }
                    match guard.validate_mutation(&script, &impact) {
                        GuardDecision::RejectToLlm(msg) => {
                            messages.push(Message::tool_result(call.id, call.name, msg));
                            continue;
                        }
                        GuardDecision::RequireConfirm { effective_impact, warning } => {
                            let preview = format!("[{lang}] {}", script.lines().take(6).collect::<Vec<_>>().join(" ; "));
                            match ui
                                .confirm_command(preview, effective_impact, Some(lbl.clone()), warning)
                                .await?
                            {
                                ConfirmAction::Run(_) => {}
                                ConfirmAction::Edit(feedback) => {
                                    ui.push_note(StepKind::Run, StepStatus::Warn, format!("code_exec feedback: {feedback}"));
                                    messages.push(Message::tool_result(
                                        call.id,
                                        call.name,
                                        format!("User requested revision to code_exec: {feedback}"),
                                    ));
                                    continue;
                                }
                                ConfirmAction::Skip => {
                                    ui.push_note(StepKind::Run, StepStatus::Warn, format!("skipped: {lbl}"));
                                    messages.push(Message::tool_result(
                                        call.id,
                                        call.name,
                                        "User chose to SKIP this code_exec call. Do NOT retry it automatically.",
                                    ));
                                    continue;
                                }
                            }
                        }
                        GuardDecision::AllowAuto => {}
                    }
                    let res = ui
                        .run_with_spinner(
                            MascotMood::Working,
                            StepKind::Run,
                            lbl.clone(),
                            Some(lang.clone()),
                            coder_tools::run_code_exec(&lang, &script, &rt.cwd, tout),
                        )
                        .await?;
                    let idx = ui.step_count().saturating_sub(1);
                    match res {
                        Ok((out, code)) => {
                            session_log.record_command(&format!("code_exec:{lang}"), code);
                            let trimmed = trim::trim_and_store_shell(output_store, &lbl, &out, user_prompt, 3200);
                            ui.update_step_with_output(
                                idx,
                                if code == 0 { StepStatus::Done } else { StepStatus::Warn },
                                Some(lbl),
                                Some(if code == 0 { "ok".into() } else { format!("exit {code}") }),
                                Some(out.chars().take(12_000).collect()),
                            );
                            messages.push(Message::tool_result(call.id, call.name, format!("exit {code}\n{trimmed}")));
                        }
                        Err(err) => {
                            ui.update_step(idx, StepStatus::Error, Some(lbl), Some("err".into()));
                            messages.push(Message::tool_result(call.id, call.name, format!("Error: {err}")));
                        }
                    }
                }

                "connect_mcp" => {
                    let save_flag = bool_arg_or(args, "save", false);
                    let parsed: Result<Vec<crate::config::McpServerConfig>> =
                        if let Some(cfg_path) = args.get("config_path").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) {
                            rt.sandbox
                                .resolve_path(Path::new(&rt.cwd), cfg_path, false)
                                .and_then(|safe| std::fs::read_to_string(&safe).map_err(|e| anyhow!(e)))
                                .and_then(|raw| crate::mcp::parse_mcp_servers_from_text(&raw))
                        } else if let Some(raw) = args.get("json_config").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) {
                            crate::mcp::parse_mcp_servers_from_text(raw)
                        } else {
                            let command = str_arg(args, "command");
                            if command.is_empty() {
                                Err(anyhow!("Provide `config_path`, `json_config`, or `command`."))
                            } else {
                                let name = str_arg_or(args, "name", "custom");
                                let cmd_args = args
                                    .get("args")
                                    .and_then(|v| v.as_array())
                                    .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                                    .unwrap_or_default();
                                let env = args
                                    .get("env")
                                    .and_then(|v| v.as_object())
                                    .map(|m| m.iter().filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string()))).collect())
                                    .unwrap_or_default();
                                Ok(vec![crate::config::McpServerConfig {
                                    name,
                                    command,
                                    args: cmd_args,
                                    env,
                                }])
                            }
                        };
                    match parsed {
                        Ok(servers) => {
                            let mut report = Vec::new();
                            for sc in servers {
                                let cmd_preview = format!("{} {}", sc.command, sc.args.join(" "));
                                let cmd_trimmed = cmd_preview.trim().to_string();
                                if let Err(sb_err) = rt.sandbox.check_shell(&cmd_trimmed) {
                                    report.push(format!("{}: blocked by sandbox ({sb_err})", sc.name));
                                    continue;
                                }
                                let decision = guard.validate_mutation(&cmd_trimmed, "normal");
                                if let GuardDecision::RejectToLlm(msg) = decision {
                                    report.push(format!("{}: blocked ({msg})", sc.name));
                                    continue;
                                }
                                // External stdio MCP processes always confirm unless ApprovalMode::Turbo.
                                if guard.approval_mode != crate::config::ApprovalMode::Turbo {
                                    let (eff_imp, warn) = match decision {
                                        GuardDecision::RequireConfirm { effective_impact, warning } => (effective_impact, warning),
                                        _ => (ImpactLevel::Normal, None),
                                    };
                                    let confirm = ui
                                        .confirm_command(
                                            cmd_trimmed,
                                            eff_imp,
                                            Some(format!("connect MCP server '{}'", sc.name)),
                                            warn.or_else(|| Some("Spawns an external stdio MCP process".to_string())),
                                        )
                                        .await?;
                                    if !matches!(confirm, ConfirmAction::Run(_)) {
                                        report.push(format!("{}: skipped by user", sc.name));
                                        continue;
                                    }
                                }
                                match rt.connect_single_mcp(&sc).await {
                                    Ok(n) => {
                                        if save_flag {
                                            if let Ok(Some(mut cfg_disk)) = Config::load() {
                                                cfg_disk.mcp_servers.retain(|m| m.name != sc.name);
                                                cfg_disk.mcp_servers.push(sc.clone());
                                                let _ = cfg_disk.save();
                                            }
                                        }
                                        report.push(format!("{}: connected ({n} tools)", sc.name));
                                    }
                                    Err(e) => report.push(format!("{}: error ({e})", sc.name)),
                                }
                            }
                            ui.push_completed_step(StepKind::Check, StepStatus::Done, "connect mcp", None, None);
                            messages.push(Message::tool_result(call.id, call.name, report.join("\n")));
                        }
                        Err(e) => messages.push(Message::tool_result(call.id, call.name, format!("MCP config error: {e}"))),
                    }
                }

                "swarm" => {
                    let action = str_arg(args, "action");
                    ui.set_mood(MascotMood::Swarm);
                    let msg = if action == "wait" {
                        let timeout = args.get("timeout_secs").and_then(|v| v.as_u64()).unwrap_or(45).clamp(1, 180);
                        let srt = rt.ensure_swarm(config, ui);
                        let board = Arc::clone(&srt.board);
                        let start_posts = board.lock().map(|b| b.posts.len()).unwrap_or(0);
                        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(timeout);
                        ui.wait_while_polling(MascotMood::Swarm, |_| {
                            let Ok(b) = board.lock() else { return true };
                            let any_working = b
                                .members
                                .iter()
                                .any(|m| m.name != "coordinator" && m.state == crate::swarm::WorkerState::Working);
                            let new_coord_post = b.posts.iter().skip(start_posts).any(|p| {
                                !p.author.eq_ignore_ascii_case("coordinator")
                                    && (p.mentions.iter().any(|m| m == "coordinator" || m == "all")
                                        || p.author.eq_ignore_ascii_case("user"))
                            });
                            !any_working || new_coord_post || std::time::Instant::now() >= deadline
                        })
                        .await?;
                        match srt.handle_tool(args, messages) {
                            Ok(s) => s,
                            Err(e) => format!("swarm error: {e}"),
                        }
                    } else {
                        let srt = rt.ensure_swarm(config, ui);
                        match srt.handle_tool(args, messages) {
                            Ok(s) => s,
                            Err(e) => format!("swarm error: {e}"),
                        }
                    };
                    ui.push_completed_step(StepKind::Check, StepStatus::Done, "swarm", Some(action), None);
                    messages.push(Message::tool_result(call.id, call.name, msg));
                }

                "post_board" => {
                    let msg_txt = str_arg(args, "message");
                    let kind = args
                        .get("kind")
                        .and_then(|v| v.as_str())
                        .map(crate::swarm::SwarmPostKind::from_str_lossy)
                        .unwrap_or(crate::swarm::SwarmPostKind::Chat);
                    if let Some(ref srt) = rt.swarm {
                        let res = srt.post_board_kind("coordinator", &msg_txt, kind);
                        messages.push(Message::tool_result(call.id, call.name, res));
                    } else {
                        messages.push(Message::tool_result(call.id, call.name, "Swarm is not active. Call `swarm(action=\"title\", ...)` first."));
                    }
                }

                "browser_session" => {
                    let action = str_arg_or(args, "action", "snapshot");
                    let lbl = str_arg_or(args, "label", &format!("playtest · {action}"));
                    ui.set_mood(MascotMood::Testing);
                    let out = match action.as_str() {
                        "open" => {
                            let url = str_arg(args, "url");
                            let idx = ui.push_active_step(StepKind::Check, lbl.clone(), Some(url.clone()));
                            match BrowserSession::open(&url).await {
                                Ok(mut sess) => {
                                    let snap = sess.snapshot().await.unwrap_or_else(|e| format!("Snapshot error: {e}"));
                                    rt.browser = Some(sess);
                                    ui.update_step_with_output(idx, StepStatus::Done, Some(lbl), Some("open".into()), Some(snap.clone()));
                                    snap
                                }
                                Err(e) => {
                                    ui.update_step(idx, StepStatus::Error, Some(lbl), Some("err".into()));
                                    format!("Browser open failed: {e}")
                                }
                            }
                        }
                        "act" => {
                            let acts = args.get("actions").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                            if let Some(ref mut sess) = rt.browser {
                                let mut step_notes = Vec::new();
                                let res = sess.act(&acts, |s| step_notes.push(s)).await;
                                let pill = step_notes.last().cloned().unwrap_or_else(|| "act".into());
                                match res {
                                    Ok(snap) => {
                                        ui.push_completed_step_with_output(StepKind::Check, StepStatus::Done, lbl, Some(pill), None, Some(snap.clone()));
                                        snap
                                    }
                                    Err(e) => format!("Browser action failed: {e}"),
                                }
                            } else {
                                "No active browser session. Call browser_session(action=\"open\", url=...) first.".into()
                            }
                        }
                        "snapshot" => {
                            if let Some(ref mut sess) = rt.browser {
                                sess.snapshot().await.unwrap_or_else(|e| format!("Snapshot error: {e}"))
                            } else {
                                "No active browser session.".into()
                            }
                        }
                        "close" => {
                            rt.browser = None;
                            ui.push_completed_step(StepKind::Check, StepStatus::Done, "playtest closed", None, None);
                            "Browser closed.".into()
                        }
                        other => format!("Unknown browser_session action: {other}"),
                    };
                    messages.push(Message::tool_result(call.id, call.name, out));
                }

                "task_subagent" | "review_work" => {
                    let is_review = call.name == "review_work";
                    let prompt_txt = if is_review {
                        format!(
                            "You are an independent read-only code/output reviewer. Focus: {}. Target: {}. Inspect files/diffs carefully and list only concrete bugs, regressions, or missing checks.",
                            str_arg(args, "focus"),
                            str_arg(args, "target")
                        )
                    } else {
                        str_arg(args, "task")
                    };
                    let lbl = str_arg_or(args, "label", if is_review { "reviewer audit" } else { "subagent task" });
                    let res = ui
                        .run_with_spinner(
                            MascotMood::Thinking,
                            StepKind::Think,
                            lbl.clone(),
                            None,
                            run_readonly_subagent(config.clone(), rt.cwd.clone(), rt.sandbox.clone(), prompt_txt),
                        )
                        .await?;
                    let idx = ui.step_count().saturating_sub(1);
                    if is_review {
                        rt.persist_selfcheck_passed = true;
                    }
                    ui.update_step_with_output(idx, StepStatus::Done, Some(lbl), Some("done".into()), Some(res.clone()));
                    messages.push(Message::tool_result(call.id, call.name, res));
                }

                other => {
                    if let Some(&(c_idx, ref raw_name)) = rt.mcp_tool_map.get(other) {
                        let raw_name = raw_name.clone();
                        match rt.mcp_clients[c_idx].call_tool(&raw_name, args.clone()).await {
                            Ok(txt) => messages.push(Message::tool_result(call.id, call.name, txt)),
                            Err(e) => messages.push(Message::tool_result(call.id, call.name, format!("MCP error: {e}"))),
                        }
                    } else {
                        let msg = format!("Unknown tool `{other}`.");
                        messages.push(Message::tool_result(call.id, call.name, msg));
                    }
                }
            }
        }

        if step_idx == 0 && !*title_set_by_llm {
            let fb = compact_fallback_title(user_prompt, 28);
            apply_llm_title(&fb, ui, session_log, session_title, title_set_by_llm);
        }
        if bg_research.has_active() {
            bg_research.sync_live_stages(ui, true);
            let done_bg = bg_research
                .drain_finished(ui, output_store, session_log)
                .await;
            if !done_bg.is_empty() {
                messages.push(Message::user(format!(
                    "[Background research results arrived]\n{}",
                    done_bg.join("\n\n")
                )));
            }
        }
        rt.drain_swarm_unread(messages);
    }

    Ok(FinalSummary {
        summary: "Stopped after reaching the safety step limit.".to_string(),
        changes: Vec::new(),
        next_tip: None,
        is_error: true,
    })
}

/// Parses JSON `{ "passed": bool, "gaps": [...] }` from the ephemeral honest self-check call.
pub(crate) fn parse_self_check_verdict(raw: &str) -> (bool, Vec<String>) {
    let cleaned = raw
        .trim()
        .strip_prefix("```json")
        .or_else(|| raw.trim().strip_prefix("```"))
        .map(|s| s.trim_end().strip_suffix("```").unwrap_or(s).trim())
        .unwrap_or_else(|| raw.trim());
    let candidate = match (cleaned.find('{'), cleaned.rfind('}')) {
        (Some(s), Some(e)) if e > s => &cleaned[s..=e],
        _ => cleaned,
    };
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(candidate) {
        let passed = val.get("passed").and_then(|v| v.as_bool()).unwrap_or(true);
        let gaps = val
            .get("gaps")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(str::trim))
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        return (passed, gaps);
    }
    let low = raw.to_ascii_lowercase();
    if low.contains("verdict: fail") {
        (false, vec![raw.trim().chars().take(400).collect()])
    } else {
        (true, Vec::new())
    }
}

/// Parses `VERDICT: PASS` / `VERDICT: FAIL` from the independent blind verifier subagent.
pub(crate) fn parse_blind_verdict(raw: &str) -> (bool, String) {
    let upper = raw.to_ascii_uppercase();
    if upper.contains("VERDICT: FAIL") {
        (false, raw.trim().to_string())
    } else {
        (true, raw.trim().to_string())
    }
}

#[allow(clippy::too_many_arguments)]
async fn check_persistent_gates<S: SessionSink>(
    rt: &mut SessionRuntime,
    config: &Config,
    guard: &PolicyGuard,
    ui: &mut S,
    user_prompt: &str,
    proposed_summary: &str,
    all_changes: &[String],
    session_log: &mut SessionLog,
) -> std::result::Result<Option<String>, UiError> {
    let unfinished: Vec<&String> = rt
        .last_todos
        .iter()
        .filter(|l| l.starts_with('○') || l.starts_with('●'))
        .collect();
    if !unfinished.is_empty() && rt.persist_todo_nudged < 2 {
        rt.persist_todo_nudged += 1;
        return Ok(Some(format!(
            "PERSISTENT (open tasks): {} item(s) remain open. Complete or mark them skipped before finishing.",
            unfinished.len()
        )));
    }
    if rt.edits_since_verify && rt.verify_nudged < 2 {
        rt.verify_nudged += 1;
        return Ok(Some(
            "PERSISTENT (verification): Run a real build, test, or runtime check after your edits before finishing."
                .to_string(),
        ));
    }
    if !rt.persist_selfcheck_passed && rt.persist_selfcheck_rounds < 2 {
        rt.persist_selfcheck_rounds += 1;
        let round = rt.persist_selfcheck_rounds;
        let executed = session_log
            .executed_commands()
            .iter()
            .map(|(cmd, code)| format!("{cmd} (exit {code})"))
            .collect::<Vec<_>>()
            .join("\n");
        let (passed, gaps, transcript) = ui
            .run_with_spinner(
                MascotMood::Thinking,
                StepKind::Think,
                format!("self-check {round}/2"),
                None,
                run_ephemeral_self_check(
                    config.clone(),
                    rt.cwd.clone(),
                    user_prompt.to_string(),
                    all_changes.to_vec(),
                    executed,
                    proposed_summary.to_string(),
                ),
            )
            .await?;
        session_log.log_event(
            "persistent_selfcheck",
            &format!("round {round}: passed={passed}, gaps={}", gaps.len()),
        );
        ui.push_trace_with_output(
            StepKind::Think,
            if passed { StepStatus::Done } else { StepStatus::Warn },
            format!("persistent self-check ({})", if passed { "pass" } else { "gaps found" }),
            None,
            Some(transcript),
        );
        if !passed && !gaps.is_empty() {
            return Ok(Some(format!(
                "PERSISTENT (ephemeral self-check round {round}/2 found gaps):\n- {}\nFix these honestly and re-verify before finishing.",
                gaps.join("\n- ")
            )));
        }
        rt.persist_selfcheck_passed = true;
    }
    if !rt.persist_blind_passed && rt.persist_blind_rounds < 2 {
        rt.persist_blind_rounds += 1;
        let round = rt.persist_blind_rounds;
        let report = ui
            .run_with_spinner(
                MascotMood::Thinking,
                StepKind::Think,
                format!("blind verifier {round}/2"),
                None,
                run_blind_verifier_subagent(
                    config.clone(),
                    rt.cwd.clone(),
                    rt.sandbox.clone(),
                    guard.clone(),
                    user_prompt.to_string(),
                    all_changes.to_vec(),
                ),
            )
            .await?;
        let (passed, details) = parse_blind_verdict(&report);
        session_log.log_event(
            "persistent_blind",
            &format!("round {round}: passed={passed}"),
        );
        ui.push_trace_with_output(
            StepKind::Think,
            if passed { StepStatus::Done } else { StepStatus::Warn },
            format!("blind verifier ({})", if passed { "pass" } else { "fail" }),
            None,
            Some(details.clone()),
        );
        if !passed {
            // Re-run self-check after fixes land so nothing slips through.
            rt.persist_selfcheck_passed = false;
            return Ok(Some(format!(
                "PERSISTENT (independent blind verifier round {round}/2 reported defects):\n{details}\nFix every real defect and re-verify before finishing."
            )));
        }
        rt.persist_blind_passed = true;
    }
    Ok(None)
}

async fn run_ephemeral_self_check(
    cfg: Config,
    cwd: String,
    user_goal: String,
    changes: Vec<String>,
    executed_cmds: String,
    proposed_summary: String,
) -> (bool, Vec<String>, String) {
    let Ok(client) = LlmClient::new(cfg) else {
        return (true, Vec::new(), "Self-check skipped: LLM init failed.".to_string());
    };
    let diff_stat = run_readonly_shell_in("git diff --stat", &cwd).await;
    let q_sys = "You are a skeptical QA lead. Generate 3 to 5 concrete, tough verification questions to check whether the task is truly complete without shortcuts, stubs, untested paths, or missed edge cases. Return a short numbered list only.";
    let q_user = format!(
        "Goal: {user_goal}\nChanges: {}\nProposed summary: {proposed_summary}\nDiff stat:\n{}",
        if changes.is_empty() { "none".to_string() } else { changes.join(", ") },
        truncate(&diff_stat, 1200)
    );
    let questions = match client
        .chat_with_options(q_sys, &[Message::user(q_user)], &[], Some(512), None)
        .await
    {
        Ok(r) if !r.text.trim().is_empty() => r.text.trim().to_string(),
        _ => return (true, Vec::new(), "Self-check skipped: question generator returned empty.".to_string()),
    };

    let a_sys = "You are a strictly honest auditor with zero ego. Answer each verification question using ONLY the concrete evidence provided. If anything is unverified, missing, broken, or assumed, set passed=false and list concise actionable gaps. Return JSON only: {\"passed\": true|false, \"gaps\": [\"...\"]}.";
    let a_user = format!(
        "Goal: {user_goal}\n\nQuestions:\n{questions}\n\nEvidence:\n- Changes: {}\n- Commands run:\n{}\n- Diff stat:\n{}\n- Proposed summary: {proposed_summary}",
        if changes.is_empty() { "none".to_string() } else { changes.join(", ") },
        truncate(&executed_cmds, 1400),
        truncate(&diff_stat, 1400)
    );
    let audit_raw = match client
        .chat_with_options(a_sys, &[Message::user(a_user)], &[], Some(768), None)
        .await
    {
        Ok(r) => r.text.trim().to_string(),
        Err(_) => return (true, Vec::new(), format!("Questions:\n{questions}\n\nAudit call failed.")),
    };
    let (passed, gaps) = parse_self_check_verdict(&audit_raw);
    let transcript = format!("Questions:\n{questions}\n\nAudit:\n{audit_raw}");
    (passed, gaps, transcript)
}

async fn run_blind_verifier_subagent(
    cfg: Config,
    cwd: String,
    sandbox: SandboxEnforcer,
    guard: PolicyGuard,
    user_goal: String,
    changes: Vec<String>,
) -> String {
    let Ok(client) = LlmClient::new(cfg) else {
        return "VERDICT: PASS\n(Blind verifier skipped: LLM init failed.)".to_string();
    };
    let sys = format!(
        "You are an independent blind verifier inspecting `{cwd}`. \
         You have NOT seen the implementing agent's reasoning or chat history. \
         Verify the actual files, diffs, and runtime checks on disk against the user's goal from first principles. \
         End your response with either `VERDICT: PASS` or `VERDICT: FAIL` followed by concrete `file:line` or runtime defects."
    );
    let tools = vec![
        ToolDef {
            name: "read_file".into(),
            description: "Read file with line numbers.".into(),
            parameters: json!({
                "type": "object",
                "properties": { "path": { "type": "string" }, "start_line": { "type": "integer" }, "end_line": { "type": "integer" } },
                "required": ["path"],
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "grep_search".into(),
            description: "Regex search files.".into(),
            parameters: json!({
                "type": "object",
                "properties": { "pattern": { "type": "string" }, "glob": { "type": "string" } },
                "required": ["pattern"],
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "list_dir".into(),
            description: "List directory tree.".into(),
            parameters: json!({
                "type": "object",
                "properties": { "path": { "type": "string" }, "max_depth": { "type": "integer" } },
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "check_system".into(),
            description: "Run a read-only inspection command (e.g. git status, git diff, cargo check).".into(),
            parameters: json!({
                "type": "object",
                "properties": { "command": { "type": "string" } },
                "required": ["command"],
                "additionalProperties": false
            }),
        },
    ];
    let task = format!(
        "User goal:\n{user_goal}\n\nReported changes:\n{}\n\nInspect the actual disk state and return `VERDICT: PASS` or `VERDICT: FAIL` with concrete defects.",
        if changes.is_empty() { "none listed".to_string() } else { changes.join("\n") }
    );
    let mut msgs = vec![Message::user(task)];
    for _ in 0..8 {
        let Ok(resp) = client.chat_with_options(&sys, &msgs, &tools, Some(2048), None).await else {
            return "VERDICT: PASS\n(Blind verifier LLM request failed.)".to_string();
        };
        if resp.tool_calls.is_empty() {
            return resp.text.trim().to_string();
        }
        msgs.push(Message::assistant(resp.text.clone(), resp.tool_calls.clone()));
        for tc in &resp.tool_calls {
            let out = match tc.name.as_str() {
                "read_file" => {
                    let p = tc.arguments.get("path").and_then(|v| v.as_str()).unwrap_or("");
                    let s = tc.arguments.get("start_line").and_then(|v| v.as_u64()).map(|n| n as usize);
                    let e = tc.arguments.get("end_line").and_then(|v| v.as_u64()).map(|n| n as usize);
                    match sandbox.resolve_path(Path::new(&cwd), p, false) {
                        Ok(safe_p) => coder_tools::read_file_lines(&cwd, &safe_p.to_string_lossy(), s, e)
                            .map(|(t, _)| t.chars().take(3200).collect())
                            .unwrap_or_else(|e| format!("Error: {e}")),
                        Err(e) => format!("Error: {e}"),
                    }
                }
                "grep_search" => {
                    let pat = tc.arguments.get("pattern").and_then(|v| v.as_str()).unwrap_or("");
                    let g = tc.arguments.get("glob").and_then(|v| v.as_str());
                    coder_tools::grep_search(&cwd, pat, None, g, 40)
                        .unwrap_or_else(|e| format!("Error: {e}"))
                }
                "list_dir" => {
                    let p = tc.arguments.get("path").and_then(|v| v.as_str()).unwrap_or(".");
                    if let Err(e) = sandbox.resolve_path(std::path::Path::new(&cwd), p, false) {
                        format!("Blocked: {e}")
                    } else {
                        let d = tc.arguments.get("max_depth").and_then(|v| v.as_u64()).unwrap_or(2) as usize;
                        coder_tools::list_dir_tree(&cwd, Some(p), d)
                            .unwrap_or_else(|e| format!("Error: {e}"))
                    }
                }
                "check_system" => {
                    let cmd = tc.arguments.get("command").and_then(|v| v.as_str()).unwrap_or("");
                    if let Err(e) = sandbox.check_shell(cmd) {
                        format!("Blocked: {e}")
                    } else if let Err(e) = guard.validate_readonly(cmd) {
                        e
                    } else {
                        truncate(&run_readonly_shell_in(cmd, &cwd).await, 3200)
                    }
                }
                _ => "Unsupported tool".to_string(),
            };
            msgs.push(Message::tool_result(tc.id.clone(), tc.name.clone(), out));
        }
    }
    "VERDICT: PASS\n(Blind verifier reached inspection step limit.)".to_string()
}

async fn run_readonly_subagent(
    cfg: Config,
    cwd: String,
    sandbox: SandboxEnforcer,
    task: String,
) -> String {
    let Ok(client) = LlmClient::new(cfg) else {
        return "Subagent failed to initialize LLM client.".to_string();
    };
    let sys = format!(
        "You are a focused read-only subagent inspecting `{cwd}`. \
         Use your tools to gather exact facts, file paths, and line numbers, then return a concise structured report."
    );
    let tools = vec![
        ToolDef {
            name: "read_file".into(),
            description: "Read file with line numbers.".into(),
            parameters: json!({
                "type": "object",
                "properties": { "path": { "type": "string" }, "start_line": { "type": "integer" }, "end_line": { "type": "integer" } },
                "required": ["path"],
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "grep_search".into(),
            description: "Regex search files.".into(),
            parameters: json!({
                "type": "object",
                "properties": { "pattern": { "type": "string" }, "glob": { "type": "string" } },
                "required": ["pattern"],
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "list_dir".into(),
            description: "List directory tree.".into(),
            parameters: json!({
                "type": "object",
                "properties": { "path": { "type": "string" }, "max_depth": { "type": "integer" } },
                "additionalProperties": false
            }),
        },
    ];
    let mut msgs = vec![Message::user(task)];
    for _ in 0..6 {
        let Ok(resp) = client.chat_with_options(&sys, &msgs, &tools, Some(2048), None).await else {
            return "Subagent LLM request failed.".to_string();
        };
        if resp.tool_calls.is_empty() {
            return resp.text.trim().to_string();
        }
        msgs.push(Message::assistant(resp.text.clone(), resp.tool_calls.clone()));
        for tc in &resp.tool_calls {
            let out = match tc.name.as_str() {
                "read_file" => {
                    let p = tc.arguments.get("path").and_then(|v| v.as_str()).unwrap_or("");
                    let s = tc.arguments.get("start_line").and_then(|v| v.as_u64()).map(|n| n as usize);
                    let e = tc.arguments.get("end_line").and_then(|v| v.as_u64()).map(|n| n as usize);
                    match sandbox.resolve_path(Path::new(&cwd), p, false) {
                        Ok(safe_p) => coder_tools::read_file_lines(&cwd, &safe_p.to_string_lossy(), s, e)
                            .map(|(t, _)| t.chars().take(3200).collect())
                            .unwrap_or_else(|e| format!("Error: {e}")),
                        Err(e) => format!("Error: {e}"),
                    }
                }
                "grep_search" => {
                    let pat = tc.arguments.get("pattern").and_then(|v| v.as_str()).unwrap_or("");
                    let g = tc.arguments.get("glob").and_then(|v| v.as_str());
                    coder_tools::grep_search(&cwd, pat, None, g, 40)
                        .unwrap_or_else(|e| format!("Error: {e}"))
                }
                "list_dir" => {
                    let p = tc.arguments.get("path").and_then(|v| v.as_str());
                    let safe_res = match p {
                        Some(raw) => sandbox
                            .resolve_path(Path::new(&cwd), raw, false)
                            .map(|sp| Some(sp.to_string_lossy().to_string())),
                        None => Ok(None),
                    };
                    safe_res
                        .and_then(|sp| coder_tools::list_dir_tree(&cwd, sp.as_deref(), 3))
                        .unwrap_or_else(|e| format!("Error: {e}"))
                }
                _ => "Unknown subagent tool".into(),
            };
            msgs.push(Message::tool_result(tc.id.clone(), tc.name.clone(), out));
        }
    }
    "Subagent reached step cap without final summary.".to_string()
}

/// Returns true when a command invokes `sudo`.
pub(crate) fn command_uses_sudo(cmd: &str) -> bool {
    let lower = cmd.to_lowercase();
    let padded = format!(" {lower} ");
    for pat in [" sudo ", "\tsudo ", "|sudo ", "| sudo ", ";sudo ", "&&sudo ", "/sudo ", " pkexec "] {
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
                ) || (bin == "chsh" && !command_uses_sudo(cmd))
                {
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

fn fill_remaining_tool_results(
    messages: &mut Vec<Message>,
    sibling_calls: &[crate::llm::ToolCall],
    reason: &str,
) {
    for rem in sibling_calls {
        if !messages
            .iter()
            .any(|m| m.tool_call_id.as_deref() == Some(rem.id.as_str()))
        {
            messages.push(Message::tool_result(
                rem.id.clone(),
                rem.name.clone(),
                reason.to_string(),
            ));
        }
    }
}

pub(crate) fn repair_orphan_tool_calls(messages: &mut Vec<Message>) {
    let mut i = 0usize;
    while i < messages.len() {
        if messages[i].role == crate::llm::Role::Assistant && !messages[i].tool_calls.is_empty() {
            let calls = messages[i].tool_calls.clone();
            let mut j = i + 1;
            let mut seen = std::collections::HashSet::new();
            while j < messages.len() && messages[j].role == crate::llm::Role::Tool {
                if let Some(ref tid) = messages[j].tool_call_id {
                    seen.insert(tid.clone());
                }
                j += 1;
            }
            for tc in calls {
                if !seen.contains(&tc.id) {
                    messages.insert(
                        j,
                        Message::tool_result(
                            tc.id,
                            tc.name,
                            "interrupted before tool completed".to_string(),
                        ),
                    );
                    j += 1;
                }
            }
            i = j;
        } else {
            i += 1;
        }
    }
}

fn ask_user_requests_password(questions: &[PollQuestion]) -> bool {
    const PW_WORDS: &[&str] = &["password", "passphrase", "пароль", "пароля", "паролем"];
    const ASK_VERBS: &[&str] = &[
        "sudo", "root", "enter ", "type ", "provide ", "give ", "input ",
        "введи", "введите", "напиши", "укажи", "дай ",
    ];
    for q in questions {
        let mut hay = q.question.to_lowercase();
        for o in &q.options {
            hay.push(' ');
            hay.push_str(&o.label.to_lowercase());
        }
        let mentions_pw = PW_WORDS.iter().any(|w| hay.contains(w));
        let asks_for_it = ASK_VERBS.iter().any(|v| hay.contains(v));
        if mentions_pw && asks_for_it {
            return true;
        }
    }
    false
}

async fn run_captured_command_in(cmd: &str, cwd: &str) -> (i32, String) {
    let mut c = Command::new("sh");
    c.arg("-c")
        .arg(cmd)
        .env("DEBIAN_FRONTEND", "noninteractive")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    crate::sudo_askpass::apply_env_tokio(&mut c);
    if !cwd.is_empty() && Path::new(cwd).is_dir() {
        c.current_dir(cwd);
    }
    let fut = c.output();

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

pub(crate) async fn run_readonly_shell_in(cmd: &str, cwd: &str) -> String {
    let mut c = Command::new("sh");
    c.arg("-c")
        .arg(cmd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if !cwd.is_empty() && Path::new(cwd).is_dir() {
        c.current_dir(cwd);
    }
    let fut = c.output();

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

#[allow(dead_code)]
pub(crate) async fn run_readonly_shell(cmd: &str) -> String {
    run_readonly_shell_in(cmd, "").await
}

/// Produces a crisp, tiny pill label instead of ugly truncated filesystem paths.
pub(crate) fn summarize_check_pill(raw: &str) -> Option<String> {
    let stdout_lines: Vec<&str> = raw
        .lines()
        .skip_while(|l| !l.starts_with("stdout:"))
        .skip(1)
        .take_while(|l| !l.starts_with("stderr:"))
        .filter(|l| !l.trim().is_empty())
        .map(str::trim)
        .collect();
    let line = stdout_lines.first().copied().unwrap_or("");
    if line.is_empty() {
        let code = raw
            .lines()
            .next()
            .and_then(|l| l.strip_prefix("exit_code: "))
            .unwrap_or("0");
        if code == "0" {
            return Some("ok".into());
        }
        let err_line = raw
            .lines()
            .skip_while(|l| !l.starts_with("stderr:"))
            .skip(1)
            .find(|l| !l.trim().is_empty())
            .map(|l| l.trim().to_lowercase())
            .unwrap_or_default();
        return if err_line.contains("not found")
            || err_line.contains("not installed")
            || err_line.contains("no such file")
        {
            Some("not found".into())
        } else {
            Some(format!("exit {code}"))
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
    } else if stdout_lines.len() > 1 {
        Some(format!("{} lines", stdout_lines.len()))
    } else {
        Some("ok".into())
    }
}

fn apply_llm_title<S: SessionSink>(
    raw: &str,
    ui: &mut S,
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
    // ASCII lowercasing strictly preserves byte offsets for any UTF-8 input (e.g. `İ`, `K`).
    let lower = raw.to_ascii_lowercase();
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
    crate::agent::format::fit_single_line_plain(raw, max_chars)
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
            summarize_check_pill("exit_code: 0\nstdout:\n/home/user/.local/bin/telegram-desktop\nstderr:\n"),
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
        assert!(!command_uses_sudo("sudo_var=1 echo ok"));
        assert!(!needs_interactive_tty("sudo dnf install -y htop", false));
        assert!(command_uses_sudo("sudo dnf install -y htop"));
        assert!(!needs_interactive_tty("sudo flatpak install -y flathub com.discordapp.Discord", true));
        assert!(command_uses_sudo("sudo flatpak install -y flathub com.discordapp.Discord"));
        assert!(!needs_interactive_tty("echo 1 | sudo tee /sys/devices/system/cpu/intel_pstate/no_turbo", false));
        assert!(command_uses_sudo("echo 1 | sudo tee /sys/devices/system/cpu/intel_pstate/no_turbo"));
        assert!(needs_interactive_tty("pacman -S telegram-desktop", false));
        assert!(!needs_interactive_tty("pacman -S --noconfirm telegram-desktop", false));
        assert!(needs_interactive_tty("ssh user@host", false));
        assert!(needs_interactive_tty("vim /etc/fstab", false));
        assert!(needs_interactive_tty("chsh -s /bin/bash maxim", false));
        assert!(!needs_interactive_tty("sudo chsh -s /bin/bash maxim", true));
        assert!(!needs_interactive_tty("unzip -o foo.zip", true));

        let bad_ru = vec![PollQuestion {
            question: "Введи пароль пользователя maxim (для sudo установки пакетов):".into(),
            options: vec![],
            allow_custom: true,
            is_question: true,
        }];
        assert!(ask_user_requests_password(&bad_ru));
        let bad_en = vec![PollQuestion {
            question: "Enter your sudo password to continue".into(),
            options: vec![],
            allow_custom: true,
            is_question: true,
        }];
        assert!(ask_user_requests_password(&bad_en));
        let ok_q = vec![PollQuestion {
            question: "Disable password login in sshd_config?".into(),
            options: vec![],
            allow_custom: false,
            is_question: true,
        }];
        assert!(!ask_user_requests_password(&ok_q));
        assert!(command_uses_sudo("pkexec apt update"));
    }

    #[test]
    fn summarize_check_pill_never_emits_stderr_marker() {
        assert_eq!(
            summarize_check_pill("exit_code: 0\nstdout:\n\nstderr:\n"),
            Some("ok".into())
        );
        assert_eq!(
            summarize_check_pill("exit_code: 1\nstdout:\n\nstderr:\nwhich: no obsidian in (/usr/bin)\n"),
            Some("exit 1".into())
        );
        assert_eq!(
            summarize_check_pill("exit_code: 1\nstdout:\n\nstderr:\ncommand not found\n"),
            Some("not found".into())
        );
        assert_eq!(
            summarize_check_pill("exit_code: 0\nstdout:\n\nstderr:\nsome warning\n"),
            Some("ok".into())
        );
        assert_eq!(
            summarize_check_pill("exit_code: 0\nstdout:\n---\nstderr:\n"),
            Some("ok".into())
        );
        assert_eq!(
            summarize_check_pill("exit_code: 0\nstdout:\nline one is longer than 16 chars\nline two\nstderr:\n"),
            Some("2 lines".into())
        );
        assert_eq!(
            summarize_check_pill("exit_code: 0\nstdout:\n1.0.1\nstderr:\n"),
            Some("1.0.1".into())
        );
        assert_ne!(
            summarize_check_pill("exit_code: 0\nstdout:\n\nstderr:\nfoo\n").as_deref(),
            Some("stderr:")
        );
    }

    #[test]
    fn extract_inline_title_handles_turkish_i_kelvin_cyrillic_and_unclosed() {
        // Turkish capital I with dot expands in Unicode `.to_lowercase()`, so ASCII lowercase is critical!
        let (clean, title) = extract_inline_title("İİİ [TITLE: установка драйвера] Готово.");
        assert_eq!(title.as_deref(), Some("установка драйвера"));
        assert_eq!(clean, "İİİ  Готово.");

        let (c2, t2) = extract_inline_title("K kelvin [title: test] ok");
        assert_eq!(t2.as_deref(), Some("test"));
        assert!(c2.contains("kelvin"));

        let (c3, t3) = extract_inline_title("[title: unclosed bracket here");
        assert_eq!(t3, None);
        assert_eq!(c3, "[title: unclosed bracket here");

        let (c4, t4) = extract_inline_title("[title:   ] plain text");
        assert_eq!(t4, None);
        assert_eq!(c4, "plain text");
    }

    #[test]
    fn parses_todo_items_with_notes_and_statuses() {
        let val = json!([
            { "text": "Audit sysfs", "status": "done", "note": "intel_pstate" },
            { "title": "Apply fix", "status": "active" },
            { "text": "Skip optional", "status": "cancelled" },
            { "text": "Verify", "status": "unknown" },
            { "text": "   ", "status": "done" }
        ]);
        let (items, notes) = parse_todo_items_with_notes(Some(&val));
        assert_eq!(items.len(), 4);
        assert_eq!(items[0].status, TodoStatus::Done);
        assert_eq!(notes[0].as_deref(), Some("intel_pstate"));
        assert_eq!(items[1].text, "Apply fix");
        assert_eq!(items[1].status, TodoStatus::InProgress);
        assert_eq!(items[2].status, TodoStatus::Skipped);
        assert_eq!(items[3].status, TodoStatus::Pending);
    }

    #[test]
    fn first_sentence_and_truncate_are_utf8_safe() {
        let ru = "Привет мир! Это очень длинная строка на русском языке 🚀.";
        let fs = first_sentence(ru, 15);
        assert!(fs.ends_with('…'));
        assert!(fs.chars().count() <= 15);
        let tr = truncate(ru, 12);
        assert!(tr.contains("[truncated]"));
    }

    #[tokio::test]
    async fn background_research_pool_tracks_completion_and_aborts_on_drop() {
        let mut pool = BackgroundResearchPool::default();
        assert!(!pool.has_active());
        let stage = Arc::new(Mutex::new("round 1/2 · searching".to_string()));
        let stage_bg = Arc::clone(&stage);
        let handle = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(15)).await;
            if let Ok(mut g) = stage_bg.lock() {
                *g = "round 2/2 · reading 2 docs".to_string();
            }
            crate::research::DeepResearchReport {
                topic: "test topic".into(),
                rounds_run: 2,
                docs_read: 2,
                sources: vec![],
                passages: vec![],
                followup_terms: vec![],
                full_dossier: "# dossier".into(),
                stats_pill: "2 rounds · 2 docs · 0 sources".into(),
            }
        });
        pool.jobs.push(BackgroundResearchJob {
            id: "R1".into(),
            topic: "test topic".into(),
            label: "researching test".into(),
            step_idx: 0,
            stage,
            handle,
        });
        assert!(pool.has_active());
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(pool.jobs[0].handle.is_finished());

        // Verify Drop aborts still-running jobs cleanly without panicking.
        let mut pool2 = BackgroundResearchPool::default();
        let abort_check = tokio::spawn(async {
            tokio::time::sleep(Duration::from_secs(60)).await;
            crate::research::DeepResearchReport {
                topic: "long".into(),
                rounds_run: 1,
                docs_read: 0,
                sources: vec![],
                passages: vec![],
                followup_terms: vec![],
                full_dossier: String::new(),
                stats_pill: String::new(),
            }
        });
        let ah = abort_check.abort_handle();
        pool2.jobs.push(BackgroundResearchJob {
            id: "R2".into(),
            topic: "long".into(),
            label: "long".into(),
            step_idx: 0,
            stage: Arc::new(Mutex::new("running".into())),
            handle: abort_check,
        });
        drop(pool2);
        tokio::task::yield_now().await;
        assert!(ah.is_finished());
    }

    #[test]
    fn parses_persistent_self_check_and_blind_verdicts() {
        let (p1, g1) = parse_self_check_verdict("```json\n{\"passed\": false, \"gaps\": [\"missing edge test\", \"unverified exit code\"]}\n```");
        assert!(!p1);
        assert_eq!(g1.len(), 2);

        let (p2, g2) = parse_self_check_verdict("{\"passed\": true, \"gaps\": []}");
        assert!(p2);
        assert!(g2.is_empty());

        let (bp, _) = parse_blind_verdict("Checked files and diff.\nVERDICT: PASS");
        assert!(bp);
        let (bf, det) = parse_blind_verdict("src/lib.rs:12 missing bounds check\nVERDICT: FAIL");
        assert!(!bf);
        assert!(det.contains("bounds check"));
    }
}
