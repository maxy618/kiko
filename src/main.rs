mod agent;
mod config;
mod llm;
mod log;
mod search;
mod sysprobe;
mod tui;
mod updater;
mod voice;

use anyhow::Result;
use clap::{Parser, Subcommand};
use config::Config;
use sysprobe::SystemProfile;
use tui::prompt_bar::PromptBarAction;
use tui::UiError;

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

    /// Override reasoning effort for this run (default, none, minimal, low, medium, high, xhigh, max)
    #[arg(long)]
    effort: Option<String>,

    /// Hide the animated mascot for this run
    #[arg(long)]
    no_mascot: bool,
}

#[derive(Subcommand)]
enum Commands {
    /// Interactive setup wizard (provider, API key, live searchable model picker, web search)
    Setup,
    /// OpenCode-style interactive settings TUI (switch model, provider, search, mascot)
    #[command(visible_alias = "s")]
    Settings,
    /// Quick live searchable model switcher (with `+ add your model`)
    #[command(visible_alias = "m")]
    Model,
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
        /// Demonstrate complex planning mode with a 5-step sliding Todo strip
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
            println!("Logs       : {}", log::display_path_tilde(&log::logs_dir()));
            Ok(())
        }
        Some(Commands::Config) => {
            let path = Config::config_path()?;
            match Config::load()? {
                Some(cfg) => {
                    println!("\x1b[1;38;2;15;23;42;48;2;192;132;252m kiko \x1b[0m \x1b[2mconfig\x1b[0m");
                    println!("Path     : {}", path.display());
                    println!("Provider : {}", cfg.provider.preset().display_name);
                    println!("Model    : {}", cfg.model);
                    println!("Effort   : {}", cfg.reasoning_effort.display_name());
                    println!("Base URL : {}", cfg.effective_base_url());
                    println!("API Key  : {}", cfg.masked_key());
                    println!("Custom   : {} saved", cfg.custom_models.len());
                    println!("Search   : {}", cfg.search.provider.display_name());
                    println!(
                        "Voice    : {} ({})",
                        cfg.voice.model.display_name(),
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
            let mut cfg = match Config::load()? {
                Some(c) => c,
                None => match tui::setup::run_setup_wizard(&profile).await {
                    Ok(c) => c,
                    Err(UiError::Cancelled) => std::process::exit(130),
                    Err(UiError::Io(e)) => return Err(anyhow::anyhow!(e)),
                },
            };

            if let Some(m) = cli.model {
                cfg.model = m;
            }
            if let Some(e) = cli.effort {
                match config::ReasoningEffort::from_cli_str(&e) {
                    Some(effort) => cfg.reasoning_effort = effort,
                    None => {
                        return Err(anyhow::anyhow!(
                            "Invalid --effort value `{e}`. Use: default, none, minimal, low, medium, high, xhigh, max."
                        ));
                    }
                }
            }
            if cfg.model.trim().is_empty() {
                match tui::settings::run_model_switcher(&profile, &mut cfg).await {
                    Ok(_) if !cfg.model.trim().is_empty() => {}
                    Ok(_) => return Ok(()),
                    Err(UiError::Cancelled) => std::process::exit(130),
                    Err(UiError::Io(e)) => return Err(anyhow::anyhow!(e)),
                }
            }
            if cli.no_mascot {
                cfg.ui.show_mascot = false;
            }

            let (prompt, anchor_origin_y) = if let Some(q) = cli.query {
                let trimmed = q.trim().to_string();
                if trimmed.is_empty() {
                    return Ok(());
                }
                (trimmed, None)
            } else {
                let mut bar_origin_y: Option<u16> = None;
                loop {
                    match tui::prompt_bar::read_inline_action(
                        &profile.short_distro(),
                        &cfg.model,
                        None,
                        cfg.ui.show_mascot,
                        &cfg.voice,
                        bar_origin_y,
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
                        Err(UiError::Cancelled) => std::process::exit(130),
                        Err(UiError::Io(e)) => return Err(anyhow::anyhow!(e)),
                    }
                }
            };

            let bg_update = updater::spawn_background_update();
            let res = agent::runner::run_agent(prompt, cfg, profile, anchor_origin_y).await;
            updater::finalize_background_update(bg_update).await;
            res
        }
    }
}
