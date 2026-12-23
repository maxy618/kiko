mod agent;
mod config;
mod llm;
mod log;
mod memory;
mod search;
mod sysprobe;
mod tui;
mod undo;
mod updater;
mod voice;

use anyhow::Result;
use clap::{Parser, Subcommand};
use config::{AgentMode, Config};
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

    /// Override agent mode for this run (fast, normal, deep, safe)
    #[arg(long)]
    mode: Option<String>,

    /// Enable always-search for this run
    #[arg(long)]
    search: bool,

    /// Disable always-search for this run
    #[arg(long)]
    no_search: bool,

    /// Override reasoning effort for this run (default, none, minimal, low, medium, high, xhigh, max)
    #[arg(long)]
    effort: Option<String>,

    /// Hide the animated mascot for this run
    #[arg(long)]
    no_mascot: bool,

    /// Optional query text (e.g. `cmd | kiko "explain this"`)
    #[arg(trailing_var_arg = true)]
    prompt: Vec<String>,
}

#[derive(Subcommand)]
enum Commands {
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
            apply_cli_overrides(&mut cfg, cli.model, cli.mode, cli.effort, cli.search, cli.no_search, cli.no_mascot)?;
            let extra = hint.join(" ").trim().to_string();
            let prompt = if extra.is_empty() {
                format!("My last shell command failed or behaved unexpectedly: `{last_cmd}`. Diagnose why and propose a fix.")
            } else {
                format!("My last shell command `{last_cmd}` had this issue: {extra}. Diagnose why and propose a fix.")
            };
            agent::runner::run_agent(prompt, cfg, profile, None, None).await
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
                "Memory     : {} core, {} notes",
                mem.core.len(),
                mem.notes.len()
            );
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
                    println!("Mode     : {}", cfg.mode.display_name());
                    println!("Effort   : {}", cfg.reasoning_effort.display_name());
                    println!("Search   : {} (always: {})", cfg.search.provider.display_name(), if cfg.always_search { "on" } else { "off" });
                    println!("Updates  : {}", if cfg.auto_check_updates { "auto-check on" } else { "off" });
                    println!("Memory   : {} core, {} notes", mem.core.len(), mem.notes.len());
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
        Some(Commands::Update) => updater::run_manual_update().await,
        Some(Commands::Demo {
            prompt,
            showcase,
            complex,
        }) => agent::runner::run_demo(profile, !cli.no_mascot, prompt, showcase, complex).await,
        None => {
            let piped_stdin = read_piped_stdin();
            let pipe_lines = piped_stdin.as_ref().map(|s| s.lines().count().max(1));

            let mut cfg = load_or_setup_config(&profile).await?;
            apply_cli_overrides(
                &mut cfg,
                cli.model,
                cli.mode,
                cli.effort,
                cli.search,
                cli.no_search,
                cli.no_mascot,
            )?;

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
                && io::stdout().is_terminal()
                && piped_stdin.is_none()
            {
                if let Ok(Some(release)) =
                    tokio::time::timeout(std::time::Duration::from_secs(3), updater::check_latest_release())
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
                        Ok(PromptBarAction::RunUpdate) => {
                            let _ = updater::run_manual_update().await;
                            return Ok(());
                        }
                        Err(UiError::Cancelled) => std::process::exit(130),
                        Err(UiError::Io(e)) => return Err(anyhow::anyhow!(e)),
                    }
                }
            };

            agent::runner::run_agent(prompt, cfg, profile, anchor_origin_y, piped_stdin).await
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
    mode: Option<String>,
    effort: Option<String>,
    search: bool,
    no_search: bool,
    no_mascot: bool,
) -> Result<()> {
    if let Some(m) = model {
        cfg.model = m;
    }
    if let Some(md) = mode {
        match AgentMode::from_cli_str(&md) {
            Some(parsed) => cfg.mode = parsed,
            None => {
                return Err(anyhow::anyhow!(
                    "Invalid --mode value `{md}`. Use: fast, normal, deep, safe."
                ));
            }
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
        cfg.always_search = true;
    }
    if no_search {
        cfg.always_search = false;
    }
    if no_mascot {
        cfg.ui.show_mascot = false;
    }
    Ok(())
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
        Ok(ConfirmAction::Run(_)) => match undo::restore_entry(&picked.id) {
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
        },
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
            let cmd = if is_fish {
                line.trim().strip_prefix("- cmd:").map(str::trim)
            } else if let Some((_, rest)) = line.split_once(';') {
                Some(rest.trim())
            } else {
                Some(line.trim())
            };
            let Some(c) = cmd else { continue };
            if c.is_empty() || c.starts_with("kiko") {
                continue;
            }
            return Some(c.to_string());
        }
    }
    None
}
