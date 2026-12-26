//! Headless session manager backing both Unix-socket and HTTP/WebSocket transports.

use crate::agent::runner::run_agent_on_sink;
use crate::agent::sink::{SessionEventSink, SessionSink};
use crate::config::{AgentProfile, ApprovalMode, AssistantDepth, CoderSubMode, Config, ProviderKind, ReasoningEffort, UiTheme};
use crate::llm::models::fetch_provider_models_detailed;
use crate::memory::{MemoryStore, MemoryTier};
use crate::plugins::PluginRegistry;
use crate::sandbox::SandboxEnforcer;
use crate::session::{SavedSession, SessionStore};
use crate::swarm::SwarmControlHandle;
use crate::sysprobe::SystemProfile;
use kiko_protocol::{
    ActiveSessionSummary, ClientMethod, ClientRequest, HealthResponse, InteractionPrompt,
    InteractionReply, MoodDto, ServerMessage, SessionEvent, SessionStateSnapshot,
    StartSessionParams, SwarmControlActionDto, PROTOCOL_VERSION,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::sync::{broadcast, mpsc, oneshot, watch};

struct PendingInteraction {
    request_id: String,
    tx: oneshot::Sender<InteractionReply>,
}

pub struct ActiveSession {
    pub snapshot: Mutex<SessionStateSnapshot>,
    pub tx: broadcast::Sender<ServerMessage>,
    pending: Mutex<Option<PendingInteraction>>,
    swarm_ctrl: Mutex<Option<SwarmControlHandle>>,
    pub cancel_tx: watch::Sender<bool>,
    seq: AtomicU64,
    next_req: AtomicU64,
}

impl ActiveSession {
    fn new(session_id: String, model: String, distro: String, profile: String, sub_mode: String) -> Self {
        let (tx, _rx) = broadcast::channel(512);
        let (cancel_tx, _cancel_rx) = watch::channel(false);
        let snapshot = SessionStateSnapshot {
            session_id,
            profile,
            sub_mode,
            model,
            distro,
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
        Self {
            snapshot: Mutex::new(snapshot),
            tx,
            pending: Mutex::new(None),
            swarm_ctrl: Mutex::new(None),
            cancel_tx,
            seq: AtomicU64::new(0),
            next_req: AtomicU64::new(0),
        }
    }

    pub fn emit(&self, event: SessionEvent) {
        let mut snap = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        let seq = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        snap.apply_event(seq, &event);
        let sid = snap.session_id.clone();
        let _ = self.tx.send(ServerMessage::Event {
            session_id: sid,
            seq,
            event,
        });
    }

    pub fn request_interaction(&self, prompt: InteractionPrompt) -> oneshot::Receiver<InteractionReply> {
        let rid = format!("ix{}", self.next_req.fetch_add(1, Ordering::SeqCst) + 1);
        let (tx, rx) = oneshot::channel();
        if let Ok(mut guard) = self.pending.lock() {
            if let Some(prev) = guard.take() {
                let _ = prev.tx.send(InteractionReply::Cancelled);
            }
            *guard = Some(PendingInteraction {
                request_id: rid.clone(),
                tx,
            });
        }
        self.emit(SessionEvent::InteractionRequested {
            request_id: rid,
            prompt,
        });
        rx
    }

    pub fn resolve_interaction(&self, request_id: &str, reply: InteractionReply) -> Result<(), String> {
        let taken = if let Ok(mut guard) = self.pending.lock() {
            if guard.as_ref().is_some_and(|p| p.request_id == request_id) {
                guard.take()
            } else {
                None
            }
        } else {
            None
        };
        let Some(p) = taken else {
            return Err(format!("No pending interaction '{request_id}'"));
        };
        let _ = p.tx.send(reply);
        self.emit(SessionEvent::InteractionResolved {
            request_id: request_id.to_string(),
        });
        Ok(())
    }

    pub fn cancel(&self) {
        let _ = self.cancel_tx.send(true);
        if let Ok(mut guard) = self.pending.lock() {
            if let Some(p) = guard.take() {
                let _ = p.tx.send(InteractionReply::Cancelled);
            }
        }
    }

    pub fn summary(&self) -> ActiveSessionSummary {
        let snap = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        ActiveSessionSummary {
            session_id: snap.session_id.clone(),
            title: snap.title.clone(),
            profile: snap.profile.clone(),
            sub_mode: snap.sub_mode.clone(),
            model: snap.model.clone(),
            mood: snap.mood,
            steps_count: snap.steps.len(),
            waiting_for_interaction: snap.pending_interaction.is_some(),
            finished: snap.exit_log.is_some() || snap.cancelled,
        }
    }
}

pub struct SessionManager {
    pub profile: SystemProfile,
    pub sandbox: SandboxEnforcer,
    started_at: Instant,
    sessions: Mutex<HashMap<String, Arc<ActiveSession>>>,
    last_activity: Mutex<Instant>,
    pub shutdown_tx: watch::Sender<bool>,
}

impl SessionManager {
    pub fn new(profile: SystemProfile, sandbox: SandboxEnforcer) -> Arc<Self> {
        let (shutdown_tx, _rx) = watch::channel(false);
        Arc::new(Self {
            profile,
            sandbox,
            started_at: Instant::now(),
            sessions: Mutex::new(HashMap::new()),
            last_activity: Mutex::new(Instant::now()),
            shutdown_tx,
        })
    }

    pub fn touch(&self) {
        if let Ok(mut g) = self.last_activity.lock() {
            *g = Instant::now();
        }
    }

    pub fn idle_secs(&self) -> u64 {
        self.last_activity
            .lock()
            .map(|t| t.elapsed().as_secs())
            .unwrap_or(0)
    }

    pub fn active_running_count(&self) -> usize {
        self.sessions
            .lock()
            .map(|map| {
                map.values()
                    .filter(|s| {
                        s.snapshot
                            .lock()
                            .map(|snap| snap.exit_log.is_none() && !snap.cancelled)
                            .unwrap_or(false)
                    })
                    .count()
            })
            .unwrap_or(0)
    }

    pub fn health(&self) -> HealthResponse {
        HealthResponse {
            ok: true,
            server_version: env!("CARGO_PKG_VERSION").to_string(),
            protocol_version: PROTOCOL_VERSION.to_string(),
            uptime_secs: self.started_at.elapsed().as_secs(),
            active_sessions: self.active_running_count(),
            sandbox: self.sandbox.policy().clone(),
        }
    }

    pub fn system_info_json(&self) -> Value {
        let mem = MemoryStore::load();
        json!({
            "distro": self.profile.distro_name,
            "short_distro": self.profile.short_distro(),
            "kernel": self.profile.kernel,
            "arch": self.profile.arch,
            "cpu": self.profile.cpu_brand,
            "cpu_cores": self.profile.cpu_cores,
            "ram_avail_gb": self.profile.available_ram_gb,
            "ram_total_gb": self.profile.total_ram_gb,
            "gpus": self.profile.gpus,
            "desktop": self.profile.desktop,
            "session_type": self.profile.session_type,
            "shell": self.profile.shell,
            "user": self.profile.user,
            "has_sudo": self.profile.has_sudo,
            "pkg_managers": self.profile.package_managers,
            "install_backends": self.profile.install_backends(),
            "memory_counts": { "core": mem.core.len(), "semantic": mem.notes.len(), "episodic": mem.episodic.len() },
            "sandbox": self.sandbox.policy(),
        })
    }

    fn format_config_masked(cfg: &Config) -> Value {
        json!({
            "configured": true,
            "provider": cfg.provider.preset().display_name,
            "provider_id": format!("{:?}", cfg.provider).to_lowercase(),
            "model": cfg.model,
            "profile": cfg.profile.display_name(),
            "depth": cfg.assistant_depth.display_name(),
            "coder_sub_mode": cfg.coder_mode.display_name(),
            "approval_mode": cfg.approval_mode.display_name(),
            "effort": cfg.reasoning_effort.display_name(),
            "search_enabled": cfg.search.enabled,
            "search_provider": cfg.search.provider.display_name(),
            "auto_check_updates": cfg.auto_check_updates,
            "dynamic_context_pruning": cfg.dynamic_context_pruning,
            "api_key_masked": cfg.masked_key(),
            "base_url": cfg.effective_base_url(),
            "mcp_servers": cfg.mcp_servers.len(),
            "voice_model": cfg.voice.model.display_name(),
            "voice_hotkey": cfg.voice.hotkey,
            "show_mascot": cfg.ui.show_mascot,
            "theme": cfg.ui.theme.display_name(),
        })
    }

    pub fn config_masked_json(&self) -> Value {
        match Config::load() {
            Ok(Some(cfg)) => Self::format_config_masked(&cfg),
            _ => json!({ "configured": false }),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_config_overrides(
        cfg: &mut Config,
        profile: Option<&str>,
        depth: Option<&str>,
        coder_sub_mode: Option<&str>,
        approval_mode: Option<&str>,
        model: Option<&str>,
        effort: Option<&str>,
        search_enabled: Option<bool>,
    ) -> Result<(), String> {
        if let Some(p) = profile {
            cfg.profile = AgentProfile::from_cli_str(p)
                .ok_or_else(|| format!("Invalid profile '{p}'"))?;
        }
        if let Some(d) = depth {
            cfg.assistant_depth = AssistantDepth::from_cli_str(d)
                .ok_or_else(|| format!("Invalid depth '{d}'"))?;
        }
        if let Some(cm) = coder_sub_mode {
            cfg.coder_mode = CoderSubMode::from_cli_str(cm)
                .ok_or_else(|| format!("Invalid coder_sub_mode '{cm}'"))?;
        }
        if let Some(am) = approval_mode {
            cfg.approval_mode = ApprovalMode::from_cli_str(am)
                .ok_or_else(|| format!("Invalid approval_mode '{am}'"))?;
        }
        if let Some(m) = model {
            cfg.model = m.to_string();
        }
        if let Some(eff) = effort {
            cfg.reasoning_effort = ReasoningEffort::from_cli_str(eff)
                .ok_or_else(|| format!("Invalid effort '{eff}'"))?;
        }
        if let Some(se) = search_enabled {
            cfg.search.enabled = se;
        }
        Ok(())
    }

    pub fn list_sessions_json(&self) -> Value {
        let items: Vec<Value> = SessionStore::list_recent(40)
            .into_iter()
            .map(|s| {
                json!({
                    "id": s.id,
                    "title": s.title,
                    "profile": s.profile.display_name(),
                    "cwd": s.cwd,
                    "model": s.model,
                    "summary": s.summary,
                    "interrupted": s.interrupted,
                    "updated_at": s.updated_at,
                    "relative_age": SessionStore::format_relative_age(s.updated_at),
                    "messages_count": s.messages.len(),
                })
            })
            .collect();
        json!({ "sessions": items })
    }

    pub fn get_session_json(&self, id: &str) -> Result<Value, String> {
        let s = SessionStore::load(id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("Session '{id}' not found"))?;
        Ok(serde_json::to_value(s).unwrap_or(Value::Null))
    }

    pub fn list_active_json(&self) -> Value {
        let list: Vec<ActiveSessionSummary> = self
            .sessions
            .lock()
            .map(|m| m.values().map(|s| s.summary()).collect())
            .unwrap_or_default();
        json!({ "active": list })
    }

    pub fn list_plugins_json(&self) -> Value {
        let reg = PluginRegistry::new();
        let list: Vec<Value> = reg
            .all()
            .iter()
            .map(|p| {
                json!({
                    "id": p.id,
                    "description": p.description,
                    "scope": format!("{:?}", p.scope).to_lowercase(),
                    "aliases": p.aliases,
                })
            })
            .collect();
        json!({ "plugins": list })
    }

    pub fn list_memory_json(&self, query: Option<&str>) -> Value {
        let mut mem = MemoryStore::load();
        let (c, n, e) = (mem.core.len(), mem.notes.len(), mem.episodic.len());
        let hits = match query {
            Some(q) if !q.trim().is_empty() => mem
                .query_hybrid(q, None, 15)
                .into_iter()
                .map(|r| json!({ "id": r.id, "topic": r.topic, "fact": r.fact }))
                .collect::<Vec<_>>(),
            _ => mem
                .core
                .iter()
                .map(|r| json!({ "id": r.id, "topic": r.topic, "fact": r.fact }))
                .collect::<Vec<_>>(),
        };
        json!({ "counts": { "core": c, "notes": n, "history": e }, "items": hits })
    }

    fn subscribe_client(session: Arc<ActiveSession>, out_tx: mpsc::UnboundedSender<ServerMessage>) {
        let mut rx = session.tx.subscribe();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = out_tx.closed() => break,
                    res = rx.recv() => match res {
                        Ok(msg) => {
                            if out_tx.send(msg).is_err() {
                                break;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        });
    }

    fn spawn_session(
        self: &Arc<Self>,
        params: StartSessionParams,
        out_tx: mpsc::UnboundedSender<ServerMessage>,
    ) -> Result<Value, String> {
        let mut cfg = Config::load()
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "kiko is not configured yet; run `kiko setup`".to_string())?;

        Self::apply_config_overrides(
            &mut cfg,
            params.profile.as_deref(),
            params.depth.as_deref(),
            params.coder_sub_mode.as_deref(),
            params.approval_mode.as_deref(),
            params.model.as_deref(),
            params.effort.as_deref(),
            params.search_enabled,
        )?;

        let resumed: Option<SavedSession> = if let Some(ref rid) = params.resume_session_id {
            SessionStore::load(rid).ok().flatten()
        } else {
            None
        };

        let raw_cwd = params.cwd.clone().unwrap_or_else(|| {
            std::env::current_dir()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|_| ".".to_string())
        });
        let cwd = self
            .sandbox
            .effective_cwd(std::path::Path::new(&raw_cwd))
            .to_string_lossy()
            .to_string();

        let saved = resumed.unwrap_or_else(|| {
            SavedSession::new(
                cwd.clone(),
                cfg.profile,
                cfg.assistant_depth,
                cfg.coder_mode,
                cfg.model.clone(),
            )
        });
        let session_id = saved.id.clone();
        let sub_mode = match cfg.profile {
            AgentProfile::Assistant => cfg.assistant_depth.display_name().to_string(),
            AgentProfile::Coder => cfg.coder_mode.display_name().to_string(),
        };
        let active = Arc::new(ActiveSession::new(
            session_id.clone(),
            cfg.model.clone(),
            self.profile.short_distro(),
            cfg.profile.display_name().to_string(),
            sub_mode.clone(),
        ));

        if let Ok(mut map) = self.sessions.lock() {
            // Prune old finished sessions beyond 32 to bound memory.
            if map.len() > 32 {
                let drop_ids: Vec<String> = map
                    .iter()
                    .filter(|(_, s)| {
                        s.snapshot
                            .lock()
                            .map(|sn| sn.exit_log.is_some() || sn.cancelled)
                            .unwrap_or(false)
                    })
                    .take(12)
                    .map(|(k, _)| k.clone())
                    .collect();
                for k in drop_ids {
                    map.remove(&k);
                }
            }
            map.insert(session_id.clone(), Arc::clone(&active));
        }

        // Subscribe caller BEFORE spawning so zero events are dropped.
        Self::subscribe_client(Arc::clone(&active), out_tx);

        let mgr = Arc::clone(self);
        let active_bg = Arc::clone(&active);
        let sys_profile = self.profile.clone();
        let sandbox = self.sandbox.clone();
        let sid_bg = session_id.clone();
        let distro = sys_profile.short_distro();
        let model_bg = cfg.model.clone();
        let pipe_lines = params
            .piped_input
            .as_ref()
            .map(|s| s.lines().count().max(1));
        let init_title = if saved.title.is_empty() {
            None
        } else {
            Some(saved.title.clone())
        };
        let init_pending = init_title.is_none();

        tokio::spawn(async move {
            let a_evt = Arc::clone(&active_bg);
            let event_tx: Arc<dyn Fn(SessionEvent) + Send + Sync> =
                Arc::new(move |ev| a_evt.emit(ev));
            let a_ix = Arc::clone(&active_bg);
            let interaction_tx: Arc<
                dyn Fn(InteractionPrompt) -> oneshot::Receiver<InteractionReply> + Send + Sync,
            > = Arc::new(move |p| a_ix.request_interaction(p));
            let cancel_rx = active_bg.cancel_tx.subscribe();

            let mut sink = SessionEventSink::new(
                sid_bg.clone(),
                distro,
                model_bg,
                event_tx,
                interaction_tx,
                cancel_rx,
            );
            let a_sw = Arc::clone(&active_bg);
            sink.set_swarm_register_cb(Arc::new(move |h| {
                if let Ok(mut g) = a_sw.swarm_ctrl.lock() {
                    *g = h;
                }
            }));
            sink.set_profile_badge(cfg.profile, &sub_mode);
            sink.emit_started(init_title, init_pending, pipe_lines);

            let res = run_agent_on_sink(
                &mut sink,
                params.query,
                cfg,
                sys_profile,
                params.piped_input,
                Some(saved),
                Some(cwd),
                sandbox,
                true,
            )
            .await;

            if let Err(err) = res {
                active_bg.emit(SessionEvent::SessionFinished {
                    exit_log: kiko_protocol::ExitLogDto {
                        session_id: sid_bg,
                        query_title: "session error".to_string(),
                        summary: format!("{err}"),
                        changes: Vec::new(),
                        executed: Vec::new(),
                        log_path: String::new(),
                        is_error: true,
                        cancelled: false,
                        done_steps: 0,
                    },
                });
            }
            mgr.touch();
        });

        Ok(json!({ "session_id": session_id }))
    }

    pub async fn handle_request(
        self: &Arc<Self>,
        req: ClientRequest,
        out_tx: mpsc::UnboundedSender<ServerMessage>,
    ) -> ServerMessage {
        self.touch();
        let id = req.id;
        let result: Result<Value, String> = match req.method {
            ClientMethod::Hello {
                client_name,
                client_version,
                protocol_version,
                capabilities,
            } => Ok(json!({
                "server_name": "kiko-server",
                "server_version": env!("CARGO_PKG_VERSION"),
                "protocol_version": PROTOCOL_VERSION,
                "client_echo": {
                    "name": client_name,
                    "version": client_version,
                    "protocol_version": protocol_version,
                    "platform": capabilities.platform,
                },
                "sandbox": self.sandbox.policy(),
            })),
            ClientMethod::Health => Ok(serde_json::to_value(self.health()).unwrap_or(Value::Null)),
            ClientMethod::StartSession(params) => self.spawn_session(params, out_tx),
            ClientMethod::AttachSession { session_id } => {
                let found = self
                    .sessions
                    .lock()
                    .ok()
                    .and_then(|m| {
                        m.get(&session_id).cloned().or_else(|| {
                            if session_id.trim().is_empty() {
                                return None;
                            }
                            m.iter()
                                .find(|(k, _)| k.starts_with(&session_id))
                                .map(|(_, v)| Arc::clone(v))
                        })
                    });
                match found {
                    Some(sess) => {
                        // Subscribe before cloning snapshot so no event is dropped in the gap.
                        Self::subscribe_client(Arc::clone(&sess), out_tx);
                        let snap = sess
                            .snapshot
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .clone();
                        Ok(serde_json::to_value(snap).unwrap_or(Value::Null))
                    }
                    None => Err(format!("Active session '{session_id}' not found")),
                }
            }
            ClientMethod::CancelSession { session_id } => {
                let found = self
                    .sessions
                    .lock()
                    .ok()
                    .and_then(|m| m.get(&session_id).cloned());
                match found {
                    Some(sess) => {
                        sess.cancel();
                        Ok(json!({ "cancelled": true }))
                    }
                    None => Err(format!("Active session '{session_id}' not found")),
                }
            }
            ClientMethod::RespondInteraction {
                session_id,
                request_id,
                reply,
            } => {
                let found = self
                    .sessions
                    .lock()
                    .ok()
                    .and_then(|m| m.get(&session_id).cloned());
                match found {
                    Some(sess) => sess
                        .resolve_interaction(&request_id, reply)
                        .map(|_| json!({ "accepted": true })),
                    None => Err(format!("Active session '{session_id}' not found")),
                }
            }
            ClientMethod::SwarmPost {
                session_id,
                message,
            } => {
                let handle = self
                    .sessions
                    .lock()
                    .ok()
                    .and_then(|m| m.get(&session_id).cloned())
                    .and_then(|s| s.swarm_ctrl.lock().ok().and_then(|g| g.clone()));
                match handle {
                    Some(h) if !message.trim().is_empty() => {
                        let post = h.post_user_message(&message);
                        Ok(json!({ "posted": true, "id": post.id }))
                    }
                    Some(_) => Err("Message cannot be empty".to_string()),
                    None => Err(format!("No active swarm in session '{session_id}'")),
                }
            }
            ClientMethod::SwarmControl { session_id, action } => {
                let handle = self
                    .sessions
                    .lock()
                    .ok()
                    .and_then(|m| m.get(&session_id).cloned())
                    .and_then(|s| s.swarm_ctrl.lock().ok().and_then(|g| g.clone()));
                match handle {
                    Some(h) => {
                        match action {
                            SwarmControlActionDto::KillWorker { name } => h.kill_worker(&name),
                            SwarmControlActionDto::NudgeWorker { name, message } => {
                                h.nudge_worker(&name, &message)
                            }
                        }
                        Ok(json!({ "accepted": true }))
                    }
                    None => Err(format!("No active swarm in session '{session_id}'")),
                }
            }
            ClientMethod::ListSessions => Ok(self.list_sessions_json()),
            ClientMethod::GetSession { session_id } => self.get_session_json(&session_id),
            ClientMethod::ListActiveSessions => Ok(self.list_active_json()),
            ClientMethod::GetSystemInfo => Ok(self.system_info_json()),
            ClientMethod::GetConfig => Ok(self.config_masked_json()),
            ClientMethod::UpdateConfig { patch } => (|| -> Result<Value, String> {
                let mut cfg = match Config::load().map_err(|e| e.to_string())? {
                    Some(existing) => existing,
                    None => {
                        let provider = match patch.get("provider").and_then(|v| v.as_str()) {
                            Some(p) => ProviderKind::from_cli_str(p)
                                .ok_or_else(|| format!("Unknown provider '{p}'"))?,
                            None => ProviderKind::OpenRouter,
                        };
                        let model = patch
                            .get("model")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("openai/gpt-4o-mini")
                            .to_string();
                        Config::empty(provider, model)
                    }
                };
                let prev_model = cfg.model.clone();
                if let Some(p) = patch.get("provider").and_then(|v| v.as_str()) {
                    cfg.provider = ProviderKind::from_cli_str(p)
                        .ok_or_else(|| format!("Unknown provider '{p}'"))?;
                    if patch.get("base_url").is_none() {
                        cfg.base_url = None;
                    }
                }
                if let Some(key) = patch.get("api_key").and_then(|v| v.as_str()) {
                    let trimmed = key.trim();
                    cfg.api_key = if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed.to_string())
                    };
                }
                if let Some(url) = patch.get("base_url").and_then(|v| v.as_str()) {
                    let trimmed = url.trim();
                    cfg.base_url = if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed.to_string())
                    };
                }
                Self::apply_config_overrides(
                    &mut cfg,
                    patch.get("profile").and_then(|v| v.as_str()),
                    patch.get("depth").and_then(|v| v.as_str()),
                    patch.get("coder_sub_mode").and_then(|v| v.as_str()),
                    patch.get("approval_mode").and_then(|v| v.as_str()),
                    patch.get("model").and_then(|v| v.as_str()),
                    patch.get("effort").and_then(|v| v.as_str()),
                    patch.get("search_enabled").and_then(|v| v.as_bool()),
                )?;
                if cfg.model != prev_model {
                    cfg.clear_effort_cache();
                    cfg.clear_context_window_cache();
                }
                if let Some(au) = patch.get("auto_check_updates").and_then(|v| v.as_bool()) {
                    cfg.auto_check_updates = au;
                }
                if let Some(dcp) = patch.get("dynamic_context_pruning").and_then(|v| v.as_bool()) {
                    cfg.dynamic_context_pruning = dcp;
                }
                if let Some(sm) = patch.get("show_mascot").and_then(|v| v.as_bool()) {
                    cfg.ui.show_mascot = sm;
                }
                if let Some(th) = patch.get("theme").and_then(|v| v.as_str()) {
                    cfg.ui.theme = UiTheme::from_cli_str(th)
                        .ok_or_else(|| format!("Invalid theme '{th}'"))?;
                }
                cfg.save()
                    .map(|_| Self::format_config_masked(&cfg))
                    .map_err(|e| e.to_string())
            })(),
            ClientMethod::ListPlugins => Ok(self.list_plugins_json()),
            ClientMethod::ListMemory { query } => Ok(self.list_memory_json(query.as_deref())),
            ClientMethod::RememberFact { fact } => {
                let mut mem = MemoryStore::load();
                let entry = mem.save_fact(&fact, MemoryTier::Core, None);
                mem.save()
                    .map(|_| json!({ "saved": true, "id": entry.id, "fact": entry.fact }))
                    .map_err(|e| e.to_string())
            }
            ClientMethod::ListModels { provider } => match Config::load() {
                Ok(Some(cfg)) => {
                    let target_provider_res = match provider.as_deref() {
                        Some(p) if !p.trim().is_empty() => ProviderKind::from_cli_str(p)
                            .ok_or_else(|| format!("Unknown provider '{p}'")),
                        _ => Ok(cfg.provider),
                    };
                    match target_provider_res {
                        Err(e) => Err(e),
                        Ok(target_provider) => {
                    let (base_url, api_key) = if target_provider == cfg.provider {
                        (cfg.effective_base_url(), cfg.effective_api_key())
                    } else {
                        let preset = target_provider.preset();
                        let env_key = if preset.env_var.is_empty() {
                            None
                        } else {
                            std::env::var(preset.env_var)
                                .ok()
                                .filter(|k| !k.trim().is_empty())
                        };
                        (preset.default_base_url.to_string(), env_key)
                    };
                    let (models_raw, fetched_live, err) = fetch_provider_models_detailed(
                        target_provider,
                        &base_url,
                        api_key.as_deref(),
                        &cfg.custom_models,
                    )
                    .await;
                    let models: Vec<Value> = models_raw
                        .into_iter()
                        .map(|m| json!({ "id": m.id, "label": m.display_name, "context_length": m.context_length }))
                        .collect();
                    let mut out = json!({ "fetched_live": fetched_live, "models": models });
                    if !fetched_live {
                        if let Some(e) = err {
                            out["error"] = json!(e);
                        }
                    }
                    Ok(out)
                        }
                    }
                }
                _ => Err("Config not found".to_string()),
            },
            ClientMethod::Shutdown => {
                let _ = self.shutdown_tx.send(true);
                Ok(json!({ "shutting_down": true }))
            }
        };

        match result {
            Ok(data) => ServerMessage::Response {
                id,
                ok: true,
                data: Some(data),
                error: None,
            },
            Err(err) => ServerMessage::Response {
                id,
                ok: false,
                data: None,
                error: Some(err),
            },
        }
    }
}
