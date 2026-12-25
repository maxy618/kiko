use kiko::{agent, client, config, log, memory, plugins, server, session, sysprobe, tui, undo, updater};

use anyhow::Result;
use clap::{Parser, Subcommand};
use config::{AgentMode, AgentProfile, Config};
use session::SessionStore;
use std::io::{self, IsTerminal, Read};
use std::path::PathBuf;
use sysprobe::SystemProfile;
use tui::prompt_bar::PromptBarAction;
use tui::{ConfirmAction, KikoUi, PollAnswer, PollOption, UiError, UpdatePromptOutcome};

#[derive(Parser)]
#[command(
    name = "kiko",
    version,
    about = "Small, distro-aware Linux terminal assistant"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,

    /// One-shot query (skips the interactive in-place prompt bar)
    #[arg(short, long, hide = true)]
    query: Option<String>,

    /// Override the configured model for this run
    #[arg(short, long)]
    model: Option<String>,

    /// Resume a saved local session by ID, prefix, or `last`
    #[arg(short = 's', long)]
    session: Option<String>,

    /// Override top-level profile (assistant, coder)
    #[arg(long)]
    profile: Option<String>,

    /// Override agent depth (auto, fast, normal, deep)
    #[arg(long)]
    mode: Option<String>,

    /// Enable automatic web search for this run
    #[arg(long)]
    search: bool,

    /// Disable automatic web search for this run
    #[arg(long)]
    no_search: bool,

    /// Override reasoning effort for this run (default, none, minimal, low, medium, high, xhigh, max)
    #[arg(long)]
    effort: Option<String>,

    /// Hide the animated mascot for this run
    #[arg(long)]
    no_mascot: bool,

    /// Connect TUI client to a remote kiko-server (ws://host:port/v1/ws or unix socket path)
    #[arg(long)]
    connect: Option<String>,

    /// Bearer token for remote kiko-server authentication (falls back to KIKO_SERVER_TOKEN env var)
    #[arg(long)]
    token: Option<String>,

    /// Run agent in-process instead of using the background kiko daemon
    #[arg(long)]
    local: bool,

    /// Activate autonomous /goal persistent mode on coder tasks
    #[arg(long)]
    goal: bool,

    /// Optional query text (e.g. `cmd | kiko "explain this"`)
    #[arg(trailing_var_arg = true)]
    prompt: Vec<String>,
}

#[derive(Subcommand)]
enum DaemonAction {
    /// Start the background daemon if not running
    Start,
    /// Stop the running background daemon
    Stop,
    /// Print daemon status and active session count
    Status,
    /// Restart the background daemon
    Restart,
    /// Run daemon loop in foreground (used internally by auto-spawn)
    Run {
        #[arg(long)]
        idle_timeout: Option<u64>,
    },
}

#[derive(Subcommand)]
enum Commands {
    /// Manage the local kiko background server daemon
    Daemon {
        #[command(subcommand)]
        action: DaemonAction,
    },
    /// Run foreground kiko-server (HTTP REST + WebSocket + optional sandbox jail)
    Serve {
        #[arg(long, default_value = "127.0.0.1:7337")]
        bind: String,
        #[arg(long)]
        socket: Option<String>,
        #[arg(long)]
        token: Option<String>,
        #[arg(long)]
        sandbox_root: Option<PathBuf>,
        #[arg(long)]
        readonly: bool,
        #[arg(long)]
        allow_shell: bool,
        #[arg(long)]
        no_network: bool,
    },
    /// Attach TUI client to an active daemon session
    Attach {
        session_id: String,
    },
    /// Print the versioned kiko-protocol JSON schema
    ProtocolSchema,
    /// Interactive setup wizard (provider, API key, live searchable model picker, web search)
    Setup,
    /// Interactive settings TUI (model, mode, effort, search, memory, updates, voice)
    #[command(visible_alias = "s")]
    Settings,
    /// Quick live searchable model switcher (with `+ add your model`)
    #[command(visible_alias = "m")]
    Model,
    /// Show and restore file edits made by kiko
    Undo {
        /// Print backup history without opening the interactive picker
        #[arg(long)]
        list: bool,
        /// Immediately restore the most recent un-restored backup
        #[arg(long)]
        last: bool,
    },
    /// Diagnose and fix the last command from shell history
    Fix {
        /// Optional context about what went wrong
        #[arg(trailing_var_arg = true)]
        hint: Vec<String>,
    },
    /// Show detected Linux distro, hardware, desktop, and package managers
    Info,
    /// Show active configuration (API key masked) and config file path
    Config,
    /// List saved local sessions
    Sessions,
    /// Check GitHub releases and update kiko to the latest version
    Update,
    /// Run offline interactive demo showcasing the TUI, animated mascot, and shimmering verbs
    Demo {
        /// Also demonstrate the in-place same-line query prompt bar
        #[arg(long)]
        prompt: bool,
        /// Include an extra thinking animation pause to showcase shimmering verbs
        #[arg(long)]
        showcase: bool,
        /// Demonstrate complex planning mode with a 5-step Todo focus bar
        #[arg(long)]
        complex: bool,
    },
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let profile = SystemProfile::probe();

    match cli.command {
        Some(Commands::Daemon { action }) => match action {
            DaemonAction::Run { idle_timeout } => {
                server::run_server(server::ServerOptions {
                    socket_path: Some(server::default_socket_path()),
                    bind_addr: None,
                    token: None,
                    sandbox: kiko_protocol::SandboxPolicy::Host,
                    idle_timeout_secs: idle_timeout,
                    write_pid: true,
                })
                .await
            }
            DaemonAction::Start => {
                let sock = client::ensure_local_daemon().await?;
                println!("kiko daemon running at {}", sock.display());
                Ok(())
            }
            DaemonAction::Stop => {
                let sock = server::default_socket_path();
                if let Ok(c) = client::KikoClient::connect_uds(&sock).await {
                    c.send_fire_and_forget(kiko_protocol::ClientMethod::Shutdown);
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    println!("kiko daemon stopped.");
                } else {
                    println!("kiko daemon is not running.");
                }
                Ok(())
            }
            DaemonAction::Status => {
                let sock = server::default_socket_path();
                if let Some(h) = client::probe_daemon(&sock).await {
                    println!("kiko daemon running (v{}, protocol {}, uptime {}s, active sessions {})", h.server_version, h.protocol_version, h.uptime_secs, h.active_sessions);
                    println!("socket: {}", sock.display());
                } else {
                    println!("kiko daemon is not running.");
                }
                Ok(())
            }
            DaemonAction::Restart => {
                let sock = server::default_socket_path();
                if let Ok(c) = client::KikoClient::connect_uds(&sock).await {
                    c.send_fire_and_forget(kiko_protocol::ClientMethod::Shutdown);
                    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                }
                let sock = client::ensure_local_daemon().await?;
                println!("kiko daemon restarted at {}", sock.display());
                Ok(())
            }
        },
        Some(Commands::Serve {
            bind,
            socket,
            token,
            sandbox_root,
            readonly,
            allow_shell,
            no_network,
        }) => {
            let socket_path = match socket.as_deref() {
                Some("none") | Some("") => None,
                Some(p) => Some(PathBuf::from(p)),
                None => Some(server::default_socket_path()),
            };
            let sandbox = match sandbox_root {
                Some(root) if readonly => kiko_protocol::SandboxPolicy::ReadOnly {
                    root: root.to_string_lossy().to_string(),
                },
                Some(root) => kiko_protocol::SandboxPolicy::WorkspaceJail {
                    root: root.to_string_lossy().to_string(),
                    allow_shell,
                    allow_network: !no_network,
                },
                None => kiko_protocol::SandboxPolicy::Host,
            };
            server::run_server(server::ServerOptions {
                socket_path,
                bind_addr: Some(bind),
                token: token.or_else(|| std::env::var("KIKO_SERVER_TOKEN").ok()),
                sandbox,
                idle_timeout_secs: None,
                write_pid: false,
            })
            .await
        }
        Some(Commands::Attach { session_id }) => {
            let cfg = load_or_setup_config(&profile).await?;
            let env_tok = std::env::var("KIKO_SERVER_TOKEN").ok();
            let c = if let Some(ref ep) = cli.connect {
                client::KikoClient::connect_endpoint(ep, cli.token.as_deref().or(env_tok.as_deref())).await?
            } else {
                let sock = client::ensure_local_daemon().await?;
                client::KikoClient::connect_uds(&sock).await?
            };
            c.hello("kiko-tui", "linux", true).await?;
            let snap_val = c
                .call(kiko_protocol::ClientMethod::AttachSession {
                    session_id: session_id.clone(),
                })
                .await?
                .ok_or_else(|| anyhow::anyhow!("Empty attach snapshot"))?;
            let snap: kiko_protocol::SessionStateSnapshot = serde_json::from_value(snap_val)?;
            let sid = snap.session_id.clone();
            let cancelled = tui::remote::run_remote_session(
                c,
                sid,
                profile.short_distro(),
                cfg.model.clone(),
                cfg.ui.show_mascot && !cli.no_mascot,
                cfg.voice.clone(),
                None,
                Some(snap),
            )
            .await?;
            if cancelled {
                std::process::exit(130);
            }
            Ok(())
        }
        Some(Commands::ProtocolSchema) => {
            println!("{}", serde_json::to_string_pretty(&kiko_protocol::protocol_schema_json())?);
            Ok(())
        }
        Some(Commands::Setup) => match tui::setup::run_setup_wizard(&profile).await {
            Ok(_) => Ok(()),
            Err(UiError::Cancelled) => std::process::exit(130),
            Err(UiError::Io(e)) => Err(anyhow::anyhow!(e)),
        },
        Some(Commands::Settings) => {
            let mut cfg = match Config::load()? {
                Some(c) => c,
                None => match tui::setup::run_setup_wizard(&profile).await {
                    Ok(_) => return Ok(()),
                    Err(UiError::Cancelled) => std::process::exit(130),
                    Err(UiError::Io(e)) => return Err(anyhow::anyhow!(e)),
                },
            };
            match tui::settings::run_settings_menu(&profile, &mut cfg).await {
                Ok(_) => Ok(()),
                Err(UiError::Cancelled) => std::process::exit(130),
                Err(UiError::Io(e)) => Err(anyhow::anyhow!(e)),
            }
        }
        Some(Commands::Model) => {
            let mut cfg = match Config::load()? {
                Some(c) => c,
                None => match tui::setup::run_setup_wizard(&profile).await {
                    Ok(_) => return Ok(()),
                    Err(UiError::Cancelled) => std::process::exit(130),
                    Err(UiError::Io(e)) => return Err(anyhow::anyhow!(e)),
                },
            };
            match tui::settings::run_model_switcher(&profile, &mut cfg).await {
                Ok(_) => Ok(()),
                Err(UiError::Cancelled) => std::process::exit(130),
                Err(UiError::Io(e)) => Err(anyhow::anyhow!(e)),
            }
        }
        Some(Commands::Undo { list, last }) => run_undo_cli(&profile, list, last, None).await,
        Some(Commands::Fix { hint }) => {
            let Some(last_cmd) = read_last_history_command() else {
                println!("No recent shell command found in history.");
                return Ok(());
            };
            let mut cfg = load_or_setup_config(&profile).await?;
            apply_cli_overrides(&mut cfg, cli.model, cli.profile, cli.mode, cli.effort, cli.search, cli.no_search, cli.no_mascot)?;
            let extra = hint.join(" ").trim().to_string();
            let prompt = if extra.is_empty() {
                format!("My last shell command failed or behaved unexpectedly: `{last_cmd}`. Diagnose why and propose a fix.")
            } else {
                format!("My last shell command `{last_cmd}` had this issue: {extra}. Diagnose why and propose a fix.")
            };
            agent::runner::run_agent(prompt, cfg, profile, None, None, None).await
        }
        Some(Commands::Info) => {
            println!(
                "\x1b[1;38;2;15;23;42;48;2;192;132;252m kiko \x1b[0m \x1b[1;38;2;15;23;42;48;2;56;189;248m {} \x1b[0m",
                profile.short_distro()
            );
            println!("{}", profile.pretty_summary());
            let b = agent::prompt::measure_prompt_budget(&profile);
            println!(
                "Prompt     : ~{} tok system + ~{} tok tools (~{} tok total)",
                b.system_tokens_est,
                b.tools_tokens_est,
                b.total_tokens_est()
            );
            let mem = memory::MemoryStore::load();
            println!(
                "Memory     : {} core, {} semantic, {} episodic",
                mem.core.len(),
                mem.notes.len(),
                mem.episodic.len()
            );
            println!("Sessions   : {}", log::display_path_tilde(&session::sessions_dir()));
            println!("Logs       : {}", log::display_path_tilde(&log::logs_dir()));
            println!("Backups    : {}", log::display_path_tilde(&undo::backups_dir()));
            Ok(())
        }
        Some(Commands::Config) => {
            let path = Config::config_path()?;
            match Config::load()? {
                Some(cfg) => {
                    let mem = memory::MemoryStore::load();
                    println!("\x1b[1;38;2;15;23;42;48;2;192;132;252m kiko \x1b[0m \x1b[2mconfig\x1b[0m");
                    println!("Path     : {}", path.display());
                    println!("Provider : {}", cfg.provider.preset().display_name);
                    println!("Model    : {}", cfg.model);
                    println!("Profile  : {} ({})", cfg.profile.display_name(), match cfg.profile {
                        AgentProfile::Assistant => cfg.assistant_depth.display_name(),
                        AgentProfile::Coder => cfg.coder_mode.display_name(),
                    });
                    println!("Effort   : {}", cfg.reasoning_effort.display_name());
                    println!("Search   : {} ({})", cfg.search.provider.display_name(), if cfg.search.enabled { "auto on" } else { "off" });
                    println!("Updates  : {}", if cfg.auto_check_updates { "auto-check on" } else { "off" });
                    println!("Memory   : {} core, {} semantic, {} episodic", mem.core.len(), mem.notes.len(), mem.episodic.len());
                    println!("MCP      : {} server(s)", cfg.mcp_servers.len());
                    println!("Base URL : {}", cfg.effective_base_url());
                    println!("API Key  : {}", cfg.masked_key());
                    println!("Custom   : {} saved", cfg.custom_models.len());
                    println!(
                        "Voice    : {} ({}, {})",
                        cfg.voice.model.display_name(),
                        cfg.voice.language,
                        config::hotkey_display(&cfg.voice.hotkey)
                    );
                    println!("Mascot   : {}", if cfg.ui.show_mascot { "on" } else { "off" });
                }
                None => {
                    println!("No config found at {}. Run `kiko setup`.", path.display());
                }
            }
            Ok(())
        }
        Some(Commands::Sessions) => {
            let list = SessionStore::list_recent(25);
            if list.is_empty() {
                println!("No saved sessions yet.");
                return Ok(());
            }
            println!("\x1b[1;38;2;15;23;42;48;2;192;132;252m kiko \x1b[0m \x1b[2msessions\x1b[0m");
            for s in list {
                let age = SessionStore::format_relative_age(s.updated_at);
                println!(
                    "  {}  {:<9}  {:>7}  {}",
                    s.id,
                    s.profile.display_name(),
                    age,
                    s.display_title().chars().take(60).collect::<String>()
                );
            }
            println!("  \x1b[2mresume: kiko --session <id>\x1b[0m");
            Ok(())
        }
        Some(Commands::Update) => updater::run_manual_update().await,
        Some(Commands::Demo {
            prompt,
            showcase,
            complex,
        }) => tui::demo::run_demo(profile, !cli.no_mascot, prompt, showcase, complex).await,
        None => {
            let piped_stdin = read_piped_stdin();
            let pipe_lines = piped_stdin.as_ref().map(|s| s.lines().count().max(1));

            let mut cfg = load_or_setup_config(&profile).await?;
            apply_cli_overrides(
                &mut cfg,
                cli.model,
                cli.profile,
                cli.mode,
                cli.effort,
                cli.search,
                cli.no_search,
                cli.no_mascot,
            )?;

            let mut resumed_session = match cli.session.as_deref() {
                Some(id) => match SessionStore::load(id)? {
                    Some(s) => {
                        cfg.profile = s.profile;
                        cfg.set_assistant_depth(s.assistant_depth);
                        cfg.coder_mode = s.coder_mode;
                        Some(s)
                    }
                    None => {
                        eprintln!("Session `{id}` not found. Run `kiko sessions`.");
                        std::process::exit(1);
                    }
                },
                None => None,
            };

            if cfg.model.trim().is_empty() {
                match tui::settings::run_model_switcher(&profile, &mut cfg).await {
                    Ok(_) if !cfg.model.trim().is_empty() => {}
                    Ok(_) => return Ok(()),
                    Err(UiError::Cancelled) => std::process::exit(130),
                    Err(UiError::Io(e)) => return Err(anyhow::anyhow!(e)),
                }
            }

            // Startup update notification banner when enabled & interactive
            if cfg.auto_check_updates
                && !updater::is_disabled()
                && (updater::can_self_update() || std::env::var("KIKO_FAKE_UPDATE_VERSION").is_ok())
                && io::stdout().is_terminal()
                && piped_stdin.is_none()
            {
                if let Ok(Some(release)) =
                    tokio::time::timeout(std::time::Duration::from_millis(900), updater::check_latest_release())
                        .await
                        .unwrap_or(Ok(None))
                {
                    if let Ok(mut ui) = KikoUi::new_anchored(
                        profile.short_distro(),
                        cfg.model.clone(),
                        cfg.ui.show_mascot,
                        None,
                        Some("update".to_string()),
                    ) {
                        if let Ok(UpdatePromptOutcome::Updated(msg)) = ui.ask_update_prompt(release).await {
                            ui.finish_with_summary(&msg, Some("kiko"), false);
                            return Ok(());
                        }
                        ui.cancel_and_restore();
                    }
                }
            }

            let trailing = cli.prompt.join(" ").trim().to_string();
            let direct_query = cli.query.or_else(|| {
                if trailing.is_empty() {
                    None
                } else {
                    Some(trailing)
                }
            });

            let (prompt, anchor_origin_y) = if let Some(q) = direct_query {
                let trimmed = q.trim().to_string();
                if trimmed.is_empty() {
                    return Ok(());
                }
                (trimmed, None)
            } else if let Some(ref rs) = resumed_session {
                match open_resumed_session_lobby(&profile, &cfg, rs).await {
                    Some(q) => (q, None),
                    None => return Ok(()),
                }
            } else {
                let mut bar_origin_y: Option<u16> = None;
                loop {
                    match tui::prompt_bar::read_inline_action_with_cfg(
                        &profile.short_distro(),
                        &mut cfg,
                        bar_origin_y,
                        pipe_lines,
                    )
                    .await
                    {
                        Ok(PromptBarAction::Query(res)) => break (res.query, Some(res.origin_y)),
                        Ok(PromptBarAction::OpenSettings(oy)) => {
                            bar_origin_y = Some(oy);
                            match tui::settings::run_settings_menu_inline(&profile, &mut cfg, oy)
                                .await
                            {
                                Ok(_) => continue,
                                Err(UiError::Cancelled) => std::process::exit(130),
                                Err(UiError::Io(e)) => return Err(anyhow::anyhow!(e)),
                            }
                        }
                        Ok(PromptBarAction::OpenModel(oy)) => {
                            bar_origin_y = Some(oy);
                            match tui::settings::run_model_switcher_inline(&profile, &mut cfg, oy)
                                .await
                            {
                                Ok(_) => continue,
                                Err(UiError::Cancelled) => std::process::exit(130),
                                Err(UiError::Io(e)) => return Err(anyhow::anyhow!(e)),
                            }
                        }
                        Ok(PromptBarAction::OpenUndo(oy)) => {
                            bar_origin_y = Some(oy);
                            let _ = run_undo_cli(&profile, false, false, Some(oy)).await;
                            continue;
                        }
                        Ok(PromptBarAction::OpenSessions(oy)) => {
                            bar_origin_y = Some(oy);
                            if let Some(sess) = pick_session_interactive(&profile, &cfg).await {
                                cfg.profile = sess.profile;
                                cfg.set_assistant_depth(sess.assistant_depth);
                                cfg.coder_mode = sess.coder_mode;
                                if let Some(q) = open_resumed_session_lobby(&profile, &cfg, &sess).await {
                                    resumed_session = Some(sess);
                                    break (q, Some(oy));
                                }
                            }
                            continue;
                        }
                        Ok(PromptBarAction::OpenPlugins(oy)) => {
                            bar_origin_y = Some(oy);
                            show_plugins_interactive(&profile, &cfg).await;
                            continue;
                        }
                        Ok(PromptBarAction::RunUpdate) => {
                            let _ = updater::run_manual_update().await;
                            return Ok(());
                        }
                        Err(UiError::Cancelled) => std::process::exit(130),
                        Err(UiError::Io(e)) => return Err(anyhow::anyhow!(e)),
                    }
                }
            };

            let final_prompt = if cli.goal && !prompt.trim_start().starts_with("/goal") {
                format!("/goal {prompt}")
            } else {
                prompt
            };

            if cli.local {
                agent::runner::run_agent(
                    final_prompt,
                    cfg,
                    profile,
                    anchor_origin_y,
                    piped_stdin,
                    resumed_session,
                )
                .await
            } else {
                let env_tok = std::env::var("KIKO_SERVER_TOKEN").ok();
                let c = if let Some(ref ep) = cli.connect {
                    client::KikoClient::connect_endpoint(ep, cli.token.as_deref().or(env_tok.as_deref())).await?
                } else {
                    let sock = client::ensure_local_daemon().await?;
                    client::KikoClient::connect_uds(&sock).await?
                };
                c.hello("kiko-tui", "linux", true).await?;
                let cwd = std::env::current_dir()
                    .map(|p| p.to_string_lossy().to_string())
                    .ok();
                let resp = c
                    .call(kiko_protocol::ClientMethod::StartSession(
                        kiko_protocol::StartSessionParams {
                            query: final_prompt,
                            profile: Some(cfg.profile.display_name().to_string()),
                            depth: Some(cfg.assistant_depth.display_name().to_string()),
                            coder_sub_mode: Some(cfg.coder_mode.display_name().to_string()),
                            model: Some(cfg.model.clone()),
                            effort: Some(cfg.reasoning_effort.display_name().to_string()),
                            search_enabled: Some(cfg.search.enabled),
                            resume_session_id: resumed_session.map(|s| s.id),
                            cwd,
                            piped_input: piped_stdin,
                        },
                    ))
                    .await?
                    .ok_or_else(|| anyhow::anyhow!("Empty StartSession response"))?;
                let sid = resp
                    .get("session_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow::anyhow!("Missing session_id from daemon"))?
                    .to_string();
                let cancelled = tui::remote::run_remote_session(
                    c,
                    sid,
                    profile.short_distro(),
                    cfg.model.clone(),
                    cfg.ui.show_mascot,
                    cfg.voice.clone(),
                    anchor_origin_y,
                    None,
                )
                .await?;
                if cancelled {
                    std::process::exit(130);
                }
                Ok(())
            }
        }
    }
}

async fn load_or_setup_config(profile: &SystemProfile) -> Result<Config> {
    match Config::load()? {
        Some(c) => Ok(c),
        None => match tui::setup::run_setup_wizard(profile).await {
            Ok(c) => Ok(c),
            Err(UiError::Cancelled) => std::process::exit(130),
            Err(UiError::Io(e)) => Err(anyhow::anyhow!(e)),
        },
    }
}

fn apply_cli_overrides(
    cfg: &mut Config,
    model: Option<String>,
    profile_arg: Option<String>,
    mode: Option<String>,
    effort: Option<String>,
    search: bool,
    no_search: bool,
    no_mascot: bool,
) -> Result<()> {
    if let Some(m) = model {
        cfg.model = m;
    }
    if let Some(p) = profile_arg {
        match AgentProfile::from_cli_str(&p) {
            Some(parsed) => cfg.profile = parsed,
            None => {
                return Err(anyhow::anyhow!(
                    "Invalid --profile value `{p}`. Use: assistant, coder."
                ));
            }
        }
    }
    if let Some(md) = mode {
        if let Some(cm) = config::CoderSubMode::from_cli_str(&md) {
            cfg.profile = AgentProfile::Coder;
            cfg.coder_mode = cm;
        } else if let Some(parsed) = AgentMode::from_cli_str(&md) {
            cfg.set_assistant_depth(parsed.to_depth());
        } else {
            return Err(anyhow::anyhow!(
                "Invalid --mode value `{md}`. Use: auto, fast, normal, deep, build, plan, review."
            ));
        }
    }
    if let Some(e) = effort {
        match config::ReasoningEffort::from_cli_str(&e) {
            Some(eff) => cfg.reasoning_effort = eff,
            None => {
                return Err(anyhow::anyhow!(
                    "Invalid --effort value `{e}`. Use: default, none, minimal, low, medium, high, xhigh, max."
                ));
            }
        }
    }
    if search {
        cfg.search.enabled = true;
        cfg.always_search = true;
    }
    if no_search {
        cfg.search.enabled = false;
        cfg.always_search = false;
    }
    if no_mascot {
        cfg.ui.show_mascot = false;
    }
    Ok(())
}

async fn open_resumed_session_lobby(
    profile: &SystemProfile,
    cfg: &Config,
    sess: &session::SavedSession,
) -> Option<String> {
    let mut ui = KikoUi::new_anchored(
        profile.short_distro(),
        cfg.model.clone(),
        cfg.ui.show_mascot,
        None,
        if sess.title.trim().is_empty() {
            None
        } else {
            Some(sess.title.clone())
        },
    )
    .ok()?;
    ui.set_voice_config(cfg.voice.clone());
    let sub_lbl = match cfg.profile {
        AgentProfile::Assistant => cfg.assistant_depth.display_name(),
        AgentProfile::Coder => cfg.coder_mode.display_name(),
    };
    ui.set_profile_badge(cfg.profile, sub_lbl);
    let turns = sess.effective_turns();
    ui.set_chat_history(turns.clone(), sess.interrupted);
    let last_summary = turns
        .iter()
        .rev()
        .find_map(|t| t.assistant_summary.clone())
        .unwrap_or_else(|| sess.summary.clone());
    let next_tip = if sess.interrupted {
        Some("session interrupted · press ctrl+r to continue or type below".to_string())
    } else {
        Some(format!("session {} · type a follow-up or press enter to exit", sess.id))
    };
    let ans = ui.ask_followup(last_summary, next_tip, false).await.ok().flatten();
    ui.cancel_and_restore();
    ans
}

async fn pick_session_interactive(
    profile: &SystemProfile,
    cfg: &Config,
) -> Option<session::SavedSession> {
    let list = SessionStore::list_recent(20);
    if list.is_empty() {
        return None;
    }
    let mut ui = KikoUi::new_anchored(
        profile.short_distro(),
        cfg.model.clone(),
        cfg.ui.show_mascot,
        None,
        Some("sessions".to_string()),
    )
    .ok()?;
    let opts: Vec<PollOption> = list
        .iter()
        .map(|s| PollOption {
            label: format!("{} · {}", s.id, s.display_title().chars().take(42).collect::<String>()),
            hint: Some(format!(
                "{} · {} · {} msgs",
                s.profile.display_name(),
                SessionStore::format_relative_age(s.updated_at),
                s.messages.len()
            )),
        })
        .collect();
    let res = ui.ask_menu_backable("Resume session".to_string(), opts, 0).await.ok().flatten();
    ui.cancel_and_restore();
    match res {
        Some(PollAnswer::Selected(i, _)) => list.into_iter().nth(i),
        _ => None,
    }
}

async fn show_plugins_interactive(profile: &SystemProfile, cfg: &Config) {
    let reg = plugins::PluginRegistry::new();
    let Ok(mut ui) = KikoUi::new_anchored(
        profile.short_distro(),
        cfg.model.clone(),
        cfg.ui.show_mascot,
        None,
        Some("plugins".to_string()),
    ) else {
        return;
    };
    let mut opts: Vec<PollOption> = reg
        .all()
        .iter()
        .map(|p| PollOption {
            label: format!("@{}", p.id),
            hint: Some(p.description.clone()),
        })
        .collect();
    opts.push(PollOption {
        label: "Back".to_string(),
        hint: None,
    });
    let _ = ui
        .ask_menu_backable("Plugins (@) & Workflows (/teamwork, /deep_research, /goal)".to_string(), opts, 0)
        .await;
    ui.cancel_and_restore();
}

fn read_piped_stdin() -> Option<String> {
    if io::stdin().is_terminal() {
        return None;
    }
    const MAX_PIPE_BYTES: u64 = 512 * 1024;
    let mut buf = String::new();
    let _ = io::stdin().take(MAX_PIPE_BYTES).read_to_string(&mut buf);
    let trimmed = buf.trim().to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(buf)
    }
}

async fn run_undo_cli(
    profile: &SystemProfile,
    list: bool,
    last: bool,
    anchor_origin_y: Option<u16>,
) -> Result<()> {
    let journal = undo::load_journal();
    let active: Vec<&undo::UndoEntry> = journal.iter().rev().filter(|e| !e.restored).collect();

    if list {
        if journal.is_empty() {
            println!("No kiko file edits recorded yet.");
            return Ok(());
        }
        println!("\x1b[1;38;2;15;23;42;48;2;192;132;252m kiko \x1b[0m \x1b[2mundo history\x1b[0m");
        for (i, e) in journal.iter().rev().enumerate() {
            let status = if e.restored { "restored" } else { "active" };
            let age = undo::format_relative_age(e.timestamp_unix);
            println!(
                "  {:>2}. {} ({age}) · {} · +{} -{} · {status} · {}",
                i + 1,
                e.timestamp_local,
                e.path,
                e.added,
                e.removed,
                e.description
            );
        }
        return Ok(());
    }

    if last {
        let Some(latest) = active.first() else {
            println!("No un-restored file edits to undo.");
            return Ok(());
        };
        let msg = undo::restore_entry(&latest.id)?;
        println!("{msg} ({}, +{} -{})", latest.timestamp_local, latest.added, latest.removed);
        return Ok(());
    }

    if active.is_empty() {
        if anchor_origin_y.is_none() {
            println!("No un-restored file edits to undo.");
        }
        return Ok(());
    }

    let cfg_mascot = Config::load().ok().flatten().map(|c| c.ui.show_mascot).unwrap_or(true);
    let mut ui = KikoUi::new_anchored(
        profile.short_distro(),
        "undo".to_string(),
        cfg_mascot,
        anchor_origin_y,
        Some("undo".to_string()),
    )
    .map_err(|e| anyhow::anyhow!(e))?;

    let opts: Vec<PollOption> = active
        .iter()
        .map(|e| PollOption {
            label: e.path.clone(),
            hint: Some(format!(
                "{} ({}) · +{} -{} · {}",
                e.timestamp_local,
                undo::format_relative_age(e.timestamp_unix),
                e.added,
                e.removed,
                e.description
            )),
        })
        .collect();

    let picked = match ui.ask_menu_backable("Undo file edit".to_string(), opts, 0).await {
        Ok(Some(PollAnswer::Selected(i, _))) => active[i],
        Ok(_) => {
            if anchor_origin_y.is_some() {
                ui.cancel_and_restore();
            } else {
                ui.finish_with_summary("No backup restored.", None, false);
            }
            return Ok(());
        }
        Err(UiError::Cancelled) => return Ok(()),
        Err(UiError::Io(e)) => return Err(anyhow::anyhow!(e)),
    };

    let rev_diff = undo::load_reverse_diff(picked).unwrap_or_default();
    let act = ui
        .confirm_diff(
            picked.path.clone(),
            format!("restore backup from {} ({})", picked.timestamp_local, undo::format_relative_age(picked.timestamp_unix)),
            if picked.needs_sudo {
                agent::guard::ImpactLevel::Hardware
            } else {
                agent::guard::ImpactLevel::Normal
            },
            rev_diff,
            picked.removed,
            picked.added,
        )
        .await;

    match act {
        Ok(ConfirmAction::Run(_)) => {
            if picked.needs_sudo {
                let mut sudo_session = agent::runner::SudoSession::default();
                let mut sink = tui::local_sink::LocalTuiSink::new(ui);
                let ok = sudo_session.ensure_authenticated(&mut sink).await.unwrap_or(false);
                ui = sink.ui;
                if !ok {
                    if anchor_origin_y.is_some() {
                        ui.cancel_and_restore();
                    } else {
                        ui.finish_with_summary("Undo cancelled (sudo auth required).", None, true);
                    }
                    return Ok(());
                }
            }
            match undo::restore_entry(&picked.id) {
            Ok(msg) => {
                if anchor_origin_y.is_some() {
                    ui.cancel_and_restore();
                } else {
                    ui.finish_with_summary(&msg, None, false);
                }
            }
            Err(e) => {
                ui.finish_with_summary(&format!("Restore failed: {e}"), None, true);
            }
            }
        }
        _ => {
            if anchor_origin_y.is_some() {
                ui.cancel_and_restore();
            } else {
                ui.finish_with_summary("Undo skipped.", None, false);
            }
        }
    }
    Ok(())
}

pub(crate) fn parse_history_line(line: &str, is_fish: bool) -> Option<String> {
    let raw = if is_fish {
        line.trim().strip_prefix("- cmd:")?.trim()
    } else if let Some(rest) = line.strip_prefix(": ") {
        // Zsh extended history format: `: <unix_ts>:<duration>;<command>`
        if let Some((meta, cmd)) = rest.split_once(';') {
            let is_zsh_meta = meta
                .split_once(':')
                .is_some_and(|(ts, dur)| {
                    !ts.is_empty()
                        && !dur.is_empty()
                        && ts.chars().all(|c| c.is_ascii_digit())
                        && dur.chars().all(|c| c.is_ascii_digit())
                });
            if is_zsh_meta {
                cmd.trim()
            } else {
                line.trim()
            }
        } else {
            line.trim()
        }
    } else {
        line.trim()
    };

    if raw.is_empty() || raw == "kiko" || raw.starts_with("kiko ") {
        return None;
    }
    Some(raw.to_string())
}

fn read_last_history_command() -> Option<String> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(hf) = std::env::var("HISTFILE") {
        if !hf.trim().is_empty() {
            candidates.push(PathBuf::from(hf));
        }
    }
    if let Some(home) = dirs::home_dir() {
        candidates.push(home.join(".bash_history"));
        candidates.push(home.join(".zsh_history"));
        candidates.push(home.join(".local/share/fish/fish_history"));
    }
    for path in candidates {
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let is_fish = path.to_string_lossy().contains("fish_history");
        for line in raw.lines().rev() {
            if let Some(c) = parse_history_line(line, is_fish) {
                return Some(c);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::parse_history_line;

    #[test]
    fn parses_bash_zsh_and_fish_history_without_truncating_semicolons() {
        assert_eq!(
            parse_history_line("cd /tmp; make -j4", false).as_deref(),
            Some("cd /tmp; make -j4")
        );
        assert_eq!(
            parse_history_line(": 1700000000:0;sudo dnf upgrade -y", false).as_deref(),
            Some("sudo dnf upgrade -y")
        );
        assert_eq!(
            parse_history_line(": 1700000000:12;cd /tmp; ls -la", false).as_deref(),
            Some("cd /tmp; ls -la")
        );
        assert_eq!(
            parse_history_line(": notatime:0;echo hi", false).as_deref(),
            Some(": notatime:0;echo hi")
        );
        assert_eq!(
            parse_history_line("- cmd: cargo test --all", true).as_deref(),
            Some("cargo test --all")
        );
        assert_eq!(parse_history_line("kiko", false), None);
        assert_eq!(parse_history_line("kiko fix my wifi", false), None);
        assert_eq!(parse_history_line("   ", false), None);
        assert_eq!(
            parse_history_line("kikotool --status", false).as_deref(),
            Some("kikotool --status")
        );
    }
}
