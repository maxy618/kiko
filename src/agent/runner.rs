use super::guard::{GuardDecision, ImpactLevel, PolicyGuard};
use super::prompt::{build_system_prompt_v2, build_tools_v2};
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
use crate::search::{format_results_for_llm, WebSearcher};
use crate::session::{SavedSession, SessionStore};
use crate::swarm::SwarmRuntime;
use crate::sysprobe::SystemProfile;
use crate::tui::mascot::MascotMood;
use crate::tui::{
    compact_fallback_title, ConfirmAction, ExitLogData, KikoUi, PollAnswer, PollOption,
    PollQuestion, StepKind, StepStatus, TodoItem, TodoStatus, UiError,
};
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

    fn spawn(
        &mut self,
        searcher: &WebSearcher,
        topic: String,
        sub_queries: Vec<String>,
        depth: u8,
        scope: ResearchScope,
        cwd: Option<String>,
        label: String,
        ui: &mut KikoUi,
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
        if let Some(step) = ui.steps.get_mut(step_idx) {
            step.detail = Some(init_pill);
        }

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

    fn sync_live_stages(&self, ui: &mut KikoUi, prefix_bg: bool) {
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
            if let Some(step) = ui.steps.get_mut(job.step_idx) {
                if step.detail.as_deref() != Some(pill.as_str()) {
                    step.detail = Some(pill);
                    dirty = true;
                }
            }
        }
        if dirty {
            let _ = ui.render();
        }
    }

    async fn drain_finished(
        &mut self,
        ui: &mut KikoUi,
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

    async fn wait_for(
        &mut self,
        target_id: Option<&str>,
        prefix_bg: bool,
        ui: &mut KikoUi,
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
                if let Some(step) = ui_mut.steps.get_mut(job.step_idx) {
                    step.detail = Some(pill);
                }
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
pub(crate) struct SudoSession {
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

    pub(crate) async fn ensure_authenticated(&mut self, ui: &mut KikoUi) -> std::result::Result<bool, UiError> {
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
    edits_since_verify: bool,
    verify_nudged: bool,
    agent_profile: AgentProfile,
    depth: AssistantDepth,
    coder_mode: CoderSubMode,
    search_enabled: bool,
    force_search: bool,
    activate_deep_research: bool,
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

    async fn connect_mcp_if_needed(&mut self, cfg: &Config) -> String {
        if !self.mcp_clients.is_empty() || cfg.mcp_servers.is_empty() {
            return if cfg.mcp_servers.is_empty() {
                "No MCP servers configured in config.toml.".to_string()
            } else {
                format!("MCP already connected ({} tools).", self.mcp_tools.len())
            };
        }
        let mut connected = 0usize;
        let mut errs = Vec::new();
        for sc in &cfg.mcp_servers {
            match McpClient::connect(sc).await {
                Ok(mut c) => {
                    let c_idx = self.mcp_clients.len();
                    if let Ok(tools) = c.list_tools().await {
                        let srv_prefix = format!(
                            "mcp_{}_",
                            sc.name
                                .chars()
                                .map(|ch| if ch.is_ascii_alphanumeric() { ch.to_ascii_lowercase() } else { '_' })
                                .collect::<String>()
                        );
                        for t in tools {
                            let raw_name = t.name.strip_prefix(&srv_prefix).unwrap_or(&t.name).to_string();
                            self.mcp_tool_map.insert(t.name.clone(), (c_idx, raw_name));
                            self.mcp_tools.push(t);
                        }
                    }
                    self.mcp_clients.push(c);
                    connected += 1;
                }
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
        build_tools_v2(
            self.agent_profile,
            self.search_enabled,
            &self.active_plugins,
            &self.mcp_tools,
            &self.registry,
        )
    }
}

pub async fn run_agent(
    prompt: String,
    mut config: Config,
    profile: SystemProfile,
    anchor_origin_y: Option<u16>,
    piped_stdin: Option<String>,
    resumed: Option<SavedSession>,
) -> Result<()> {
    let cwd = std::env::current_dir()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| ".".to_string());
    let registry = PluginRegistry::new();
    let directives = registry.parse_directives(&prompt);
    let cleaned_prompt = directives.cleaned_prompt.clone();

    if directives.activate_persistent_goal {
        config.profile = AgentProfile::Coder;
        config.coder_mode = CoderSubMode::Persistent;
    }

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
    let recall_block = memory_store.to_recall_block(&cleaned_prompt, Some(&cwd));
    let _ = memory_store.auto_extract_from_turn(&cleaned_prompt, &cwd);
    let _ = memory_store.save();

    let plugin_catalog = registry.compact_catalog_for_profile(config.profile);
    let system_prompt = build_system_prompt_v2(
        &profile,
        config.profile,
        config.assistant_depth,
        config.coder_mode,
        config.search.enabled,
        &plugin_catalog,
    );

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
        edits_since_verify: false,
        verify_nudged: false,
        agent_profile: config.profile,
        depth: config.assistant_depth,
        coder_mode: config.coder_mode,
        search_enabled: config.search.enabled,
        force_search: directives.force_search,
        activate_deep_research: directives.activate_deep_research,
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

    let mut guard = PolicyGuard::new_with_profile(
        cleaned_prompt.clone(),
        profile.install_backends(),
        config.profile == AgentProfile::Coder,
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
    if rt.force_search {
        initial_user_msg.push_str("\n\n[Directive: @search active — run recursive web_search before answering.]");
    }
    if rt.activate_deep_research {
        initial_user_msg.push_str("\n\n[Directive: /deep_research active — call deep_research(depth=3, scope=\"both\") before answering.]");
    }

    let mut messages = saved_session.messages.clone();
    messages.push(Message::user(initial_user_msg));
    let mut session_log = SessionLog::start(&profile.short_distro(), &config.model, &cleaned_prompt);
    let mut session_title = saved_session.title.clone();
    let mut title_set_by_llm = !session_title.is_empty();
    let mut sudo_session = SudoSession::default();
    let mut active_prompt = cleaned_prompt.clone();
    let mut all_changes: Vec<String> = saved_session.changes.clone();
    let mut last_summary = saved_session.summary.clone();
    let mut last_is_error;

    let mut ui = KikoUi::new_anchored(
        profile.short_distro(),
        config.model.clone(),
        config.ui.show_mascot,
        anchor_origin_y,
        None,
    )
    .map_err(|e| anyhow!(e))?;
    ui.set_title_pending(!title_set_by_llm);
    if title_set_by_llm {
        ui.set_session_title(session_title.clone());
    }
    ui.set_voice_config(config.voice.clone());
    let sub_lbl = match config.profile {
        AgentProfile::Assistant => config.assistant_depth.display_name(),
        AgentProfile::Coder => config.coder_mode.display_name(),
    };
    ui.set_profile_badge(config.profile, sub_lbl);
    ui.set_pipe_badge(pipe_line_count);

    if directives.activate_swarm && rt.swarm.is_none() {
        let srt = SwarmRuntime::new(
            rt.session_id.clone(),
            std::path::PathBuf::from(&rt.cwd),
            config.clone(),
        );
        ui.set_swarm_board(Some(Arc::clone(&srt.board)));
        rt.swarm = Some(srt);
    }

    loop {
        let outcome = run_loop(
            &mut ui,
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
                last_summary = final_msg.summary.clone();
                last_is_error = final_msg.is_error;
                saved_session.summary = last_summary.clone();
                saved_session.changes = all_changes.clone();
                let _ = SessionStore::save(&saved_session);
                if !last_is_error {
                    memory_store.record_episode(&session_title, &last_summary, &cwd, &all_changes);
                    let _ = memory_store.save();
                }

                ui.set_todos(None, Vec::new());
                match ui
                    .ask_followup(final_msg.summary, final_msg.next_tip, final_msg.is_error)
                    .await
                {
                    Ok(Some(followup)) => {
                        session_log.log_event("followup", &followup);
                        let fd = rt.registry.parse_directives(&followup);
                        let clean_f = fd.cleaned_prompt;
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
                        if fd.activate_swarm && rt.swarm.is_none() {
                            let srt = SwarmRuntime::new(
                                rt.session_id.clone(),
                                std::path::PathBuf::from(&rt.cwd),
                                config.clone(),
                            );
                            ui.set_swarm_board(Some(Arc::clone(&srt.board)));
                            rt.swarm = Some(srt);
                        }
                        let _ = memory_store.auto_extract_from_turn(&clean_f, &cwd);
                        let _ = memory_store.save();
                        active_prompt = clean_f.clone();
                        messages.push(Message::user(f_msg));
                        guard.begin_followup(clean_f);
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
                            session_id: &rt.session_id,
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
                let _ = SessionStore::save(&saved_session);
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

fn tool_call_to_readonly_task(call: &ToolCall) -> ReadonlyTask {
    let args = &call.arguments;
    match call.name.as_str() {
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
        _ => ReadonlyTask::MemoryRead {
            query: str_arg(args, "query"),
            label: str_arg_or(args, "label", "reading memory"),
        },
    }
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
async fn execute_parallel_readonly_batch(
    ui: &mut KikoUi,
    searcher: &WebSearcher,
    guard: &mut PolicyGuard,
    output_store: &mut OutputStore,
    memory_store: &mut MemoryStore,
    tasks: Vec<ReadonlyTask>,
    user_prompt: &str,
    session_log: &mut SessionLog,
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
                set.spawn(async move {
                    let out = run_readonly_shell(&command).await;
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
                let s_clone = searcher.search_config_clone();
                let lbl_clone = label.clone();
                set.spawn(async move {
                    let ws = WebSearcher::new(s_clone);
                    match ws.search(&query, Some(&sc)).await {
                        Ok(hits) => {
                            let n = hits.len();
                            let mut formatted = format_results_for_llm(&hits);
                            if n < 3 {
                                formatted.push_str(&format!(
                                    "\n\n[Tip: search returned only {n} result(s). Call deep_research(topic=\"{query}\", depth=2, background=true) for multi-round semantic research before answering.]"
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
        let mut ticker = tokio::time::interval(Duration::from_millis(75));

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
async fn run_loop(
    ui: &mut KikoUi,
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
    let mut bg_research = BackgroundResearchPool::default();

    let is_deep = rt.depth == AssistantDepth::Deep || rt.coder_mode == CoderSubMode::Persistent;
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

        trim::compact_messages_if_needed(
            messages,
            user_prompt,
            all_changes,
            config.effective_context_window(),
        );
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
                    messages,
                    &tools,
                    deep_max_tokens,
                    deep_effort,
                ),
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
            // Auto-wait guard: never finalize while a background research subagent is still gathering evidence.
            if bg_research.has_active() {
                let results = bg_research
                    .wait_for(None, true, ui, output_store, session_log)
                    .await?;
                messages.push(Message::user(format!(
                    "[Background research completed before finalizing — incorporate these findings]\n{results}"
                )));
                continue 'step;
            }
            if step_idx == 0 && !*title_set_by_llm {
                let fb = compact_fallback_title(user_prompt, 28);
                apply_llm_title(&fb, ui, session_log, session_title, title_set_by_llm);
            }
            let text = if clean_text.trim().is_empty() {
                "Done.".to_string()
            } else {
                clean_text.trim().to_string()
            };
            return Ok(FinalSummary {
                summary: text,
                changes: Vec::new(),
                next_tip: None,
                is_error: false,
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
            is_readonly_tool_call(c)
                || c.name == "update_todo"
                || (c.name == "deep_research" && bool_arg_or(&c.arguments, "background", false))
        });
        if readonly_count >= 2 && all_parallel_safe {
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
            let tasks: Vec<ReadonlyTask> = ro_calls.iter().map(|c| tool_call_to_readonly_task(c)).collect();
            let batch_out = execute_parallel_readonly_batch(
                ui,
                searcher,
                guard,
                output_store,
                memory_store,
                tasks,
                user_prompt,
                session_log,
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
                        "Planning mode active. Call update_todo with ordered short English step titles and start step 1.",
                    ));
                }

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
                        for item in arr {
                            let q = str_arg(item, "query");
                            if !q.is_empty() {
                                let scope = item.get("scope").and_then(|v| v.as_str()).map(String::from);
                                let lbl = str_arg_or(item, "label", "searching web");
                                headers.push(format!("search[{}]: {q}", scope.as_deref().unwrap_or("web")));
                                tasks.push(ReadonlyTask::Search { query: q, scope, label: lbl });
                            }
                        }
                    }
                    if let Some(arr) = args.get("fetches").and_then(|v| v.as_array()) {
                        for item in arr {
                            let url = str_arg(item, "url");
                            if !url.is_empty() {
                                let lbl = str_arg_or(item, "label", "reading docs");
                                headers.push(format!("fetch: {url}"));
                                tasks.push(ReadonlyTask::Fetch { url, label: lbl });
                            }
                        }
                    }
                    if tasks.is_empty() {
                        messages.push(Message::tool_result(
                            call.id,
                            call.name,
                            "research_batch had no valid checks, searches, or fetches.",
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
                            run_readonly_shell(&cmd),
                        )
                        .await?;
                    let idx = ui.steps.len().saturating_sub(1);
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
                    let idx = ui.steps.len().saturating_sub(1);
                    match res {
                        Ok((compact, full, count)) => {
                            let handle = output_store.store(&format!("search:{query}"), full.clone());
                            let mut payload = compact;
                            if full.chars().count() > 3600 {
                                payload.push_str(&format!("\n\n[full search output in {handle} — query_output to inspect]"));
                            }
                            if count < 2 {
                                payload.push_str(&format!(
                                    "\n\n[Tip: only {count} hit(s). Call deep_research(topic=\"{query}\", depth=2, background=true) before answering.]"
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

                "deep_research" => {
                    let topic = str_arg(args, "topic");
                    let label = str_arg_or(args, "label", &format!("researching {topic}"));
                    let scope = ResearchScope::from_str_lossy(
                        args.get("scope").and_then(|v| v.as_str()).unwrap_or("auto"),
                    );
                    let sub_queries: Vec<String> = args
                        .get("sub_queries")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|x| x.as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from))
                                .take(4)
                                .collect()
                        })
                        .unwrap_or_default();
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
                    let idx = ui.steps.len().saturating_sub(1);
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
                    let path_str = str_arg(args, "path");
                    let old_text = str_arg(args, "old_text");
                    let new_text = str_arg(args, "new_text");
                    let label = str_arg_or(args, "label", "editing file");
                    let impact = str_arg_or(args, "impact", "normal");
                    let requires_sudo = bool_arg_or(args, "requires_sudo", false);

                    match guard.validate_file_edit(&path_str, &impact) {
                        GuardDecision::AllowAuto => {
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
                            match coder_tools::edit_file_multi(&rt.cwd, &path_str, &pair, &label) {
                                Ok((msg, add, rem)) => {
                                    rt.edits_since_verify = true;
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
                            let target = Path::new(&path_str);
                            let (_old, _new, diff_lines, added, removed, _) =
                                match undo::preview_file_edit(target, &old_text, &new_text) {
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
                                    match undo::apply_file_edit(target, &old_text, &new_text, &label, needs_sudo) {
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
                        GuardDecision::AllowAuto => {
                            let idx = ui.push_active_step(StepKind::Run, label.clone(), Some(cmd.clone()));
                            let res = ui
                                .run_with_spinner(
                                    MascotMood::Working,
                                    StepKind::Run,
                                    label.clone(),
                                    Some(cmd.clone()),
                                    coder_tools::run_code_exec("bash", &cmd, &rt.cwd, 90),
                                )
                                .await?;
                            ui.steps.pop();
                            match res {
                                Ok((out, code)) => {
                                    let lower_c = cmd.to_lowercase();
                                    if ["cargo test", "cargo check", "cargo build", "pytest", "npm test", "npm run build", "go test", "ruff", "tsc"]
                                        .iter()
                                        .any(|k| lower_c.contains(k))
                                    {
                                        rt.edits_since_verify = false;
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
                    if rt.coder_mode == CoderSubMode::Persistent && rt.edits_since_verify && !rt.verify_nudged {
                        rt.verify_nudged = true;
                        messages.push(Message::tool_result(
                            call.id,
                            call.name,
                            "PERSISTENT_GATE: Run a build, test, or verification check after your edits before calling `finish`.",
                        ));
                        for rem in &sibling_calls {
                            if !messages.iter().any(|m| m.tool_call_id.as_deref() == Some(&rem.id)) {
                                messages.push(Message::tool_result(
                                    rem.id.clone(),
                                    rem.name.clone(),
                                    "Deferred until verification passes.",
                                ));
                            }
                        }
                        continue 'step;
                    }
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
                            if lid == "swarm" && rt.swarm.is_none() {
                                let srt = SwarmRuntime::new(
                                    rt.session_id.clone(),
                                    std::path::PathBuf::from(&rt.cwd),
                                    config.clone(),
                                );
                                ui.set_swarm_board(Some(Arc::clone(&srt.board)));
                                rt.swarm = Some(srt);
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
                    match coder_tools::read_file_lines(&rt.cwd, &p, s, e) {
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
                    let p = str_arg(args, "path");
                    let content = str_arg(args, "content");
                    let lbl = str_arg_or(args, "label", &format!("writing {p}"));
                    match coder_tools::write_file_atomic(&rt.cwd, &p, &content, &lbl) {
                        Ok((msg, add, rem)) => {
                            rt.edits_since_verify = true;
                            all_changes.push(format!("wrote {p}"));
                            ui.push_completed_step(StepKind::Edit, StepStatus::Done, lbl, Some(p), Some(format!("+{add} -{rem}")));
                            messages.push(Message::tool_result(call.id, call.name, msg));
                        }
                        Err(err) => messages.push(Message::tool_result(call.id, call.name, format!("Error: {err}"))),
                    }
                }

                "apply_patch" => {
                    let patch = str_arg(args, "patch");
                    let lbl = str_arg_or(args, "label", "applying patch");
                    match coder_tools::apply_unified_patch(&rt.cwd, &patch, &lbl) {
                        Ok(summary) => {
                            rt.edits_since_verify = true;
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
                    match coder_tools::list_dir_tree(&rt.cwd, p, depth) {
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
                    match coder_tools::glob_files(&rt.cwd, &pat, base, 120) {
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
                    match coder_tools::grep_search(&rt.cwd, &pat, p, g, 100) {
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
                    let res = ui
                        .run_with_spinner(
                            MascotMood::Working,
                            StepKind::Run,
                            lbl.clone(),
                            Some(lang.clone()),
                            coder_tools::run_code_exec(&lang, &script, &rt.cwd, tout),
                        )
                        .await?;
                    let idx = ui.steps.len().saturating_sub(1);
                    match res {
                        Ok((out, code)) => {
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

                "swarm" => {
                    if rt.swarm.is_none() {
                        let srt = SwarmRuntime::new(
                            rt.session_id.clone(),
                            std::path::PathBuf::from(&rt.cwd),
                            config.clone(),
                        );
                        ui.set_swarm_board(Some(Arc::clone(&srt.board)));
                        rt.swarm = Some(srt);
                    }
                    ui.set_mood(MascotMood::Swarm);
                    let msg = match rt.swarm.as_mut().unwrap().handle_tool(args, messages) {
                        Ok(s) => s,
                        Err(e) => format!("swarm error: {e}"),
                    };
                    ui.push_completed_step(StepKind::Check, StepStatus::Done, "swarm", Some(str_arg(args, "action")), None);
                    messages.push(Message::tool_result(call.id, call.name, msg));
                }

                "post_board" => {
                    let msg_txt = str_arg(args, "message");
                    if let Some(ref srt) = rt.swarm {
                        let res = srt.post_board("coordinator", &msg_txt);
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
                            run_readonly_subagent(config.clone(), rt.cwd.clone(), prompt_txt),
                        )
                        .await?;
                    let idx = ui.steps.len().saturating_sub(1);
                    if is_review {
                        rt.edits_since_verify = false;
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
    }

    Ok(FinalSummary {
        summary: "Stopped after reaching the safety step limit.".to_string(),
        changes: Vec::new(),
        next_tip: None,
        is_error: true,
    })
}

async fn run_readonly_subagent(cfg: Config, cwd: String, task: String) -> String {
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
                    coder_tools::read_file_lines(&cwd, p, s, e)
                        .map(|(t, _)| t.chars().take(3200).collect())
                        .unwrap_or_else(|e| format!("Error: {e}"))
                }
                "grep_search" => {
                    let pat = tc.arguments.get("pattern").and_then(|v| v.as_str()).unwrap_or("");
                    let g = tc.arguments.get("glob").and_then(|v| v.as_str());
                    coder_tools::grep_search(&cwd, pat, None, g, 40)
                        .unwrap_or_else(|e| format!("Error: {e}"))
                }
                "list_dir" => {
                    let p = tc.arguments.get("path").and_then(|v| v.as_str());
                    coder_tools::list_dir_tree(&cwd, p, 3)
                        .unwrap_or_else(|e| format!("Error: {e}"))
                }
                _ => "Unknown subagent tool".into(),
            };
            msgs.push(Message::tool_result(tc.id.clone(), tc.name.clone(), out));
        }
    }
    "Subagent reached step cap without final summary.".to_string()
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
                session_id: "kdemo001",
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
}
