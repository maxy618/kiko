use super::settings::{
    change_provider_interactive, change_voice_interactive, configure_context7_interactive,
    configure_mcp_optional_interactive, pick_approval_mode_interactive, pick_model_interactive,
};
use super::{KikoUi, PollAnswer, PollOption, UiResult};
use crate::config::{Config, ProviderKind, SearchProviderKind};
use crate::sysprobe::SystemProfile;
use crate::voice;

async fn setup_search_step(ui: &mut KikoUi, cfg: &mut Config) -> UiResult<bool> {
    let opts = vec![
        PollOption {
            label: "Built-in (no key · default)".to_string(),
            hint: Some("DuckDuckGo, Context7, GitHub, ArchWiki".to_string()),
        },
        PollOption {
            label: "Tavily API".to_string(),
            hint: Some("AI search API (advanced depth)".to_string()),
        },
        PollOption {
            label: "Brave Search API".to_string(),
            hint: Some("independent search index".to_string()),
        },
        PollOption {
            label: "Self-hosted SearXNG".to_string(),
            hint: Some("private instance URL".to_string()),
        },
        PollOption {
            label: "Disable auto web search".to_string(),
            hint: Some("can re-enable later in Settings".to_string()),
        },
    ];

    let picked = match ui
        .ask_menu_backable("Web search".to_string(), opts, 0)
        .await?
    {
        None => return Ok(false),
        Some(PollAnswer::Selected(i, _)) => i,
        _ => return Ok(false),
    };

    match picked {
        0 => {
            cfg.search.enabled = true;
            cfg.search.provider = SearchProviderKind::Builtin;
        }
        1 | 2 => {
            let prov = if picked == 1 {
                SearchProviderKind::Tavily
            } else {
                SearchProviderKind::Brave
            };
            let Some(key) = ui
                .prompt_text_backable(
                    format!("{} API key", prov.display_name()),
                    "key ›".to_string(),
                    String::new(),
                    true,
                    "Leave blank to keep built-in fallback".to_string(),
                )
                .await?
            else {
                return Ok(false);
            };
            cfg.search.enabled = true;
            cfg.search.provider = prov;
            if !key.trim().is_empty() {
                cfg.search.api_key = Some(key.trim().to_string());
            }
        }
        3 => {
            let Some(url) = ui
                .prompt_text_backable(
                    "SearXNG instance URL".to_string(),
                    "url ›".to_string(),
                    cfg.search
                        .searxng_url
                        .clone()
                        .unwrap_or_else(|| "http://localhost:8080".to_string()),
                    false,
                    "Must support ?format=json".to_string(),
                )
                .await?
            else {
                return Ok(false);
            };
            cfg.search.enabled = true;
            cfg.search.provider = SearchProviderKind::Searxng;
            if !url.trim().is_empty() {
                cfg.search.searxng_url = Some(url.trim().to_string());
            }
        }
        _ => {
            cfg.search.enabled = false;
        }
    }
    cfg.search.use_provider_native_search = false;
    Ok(true)
}

async fn setup_voice_step(ui: &mut KikoUi, cfg: &mut Config) -> UiResult<bool> {
    let ready = voice::is_voice_ready(cfg.voice.model);
    let opts = vec![
        PollOption {
            label: "Skip".to_string(),
            hint: Some(if ready {
                "voice model already installed".to_string()
            } else {
                "download on demand later".to_string()
            }),
        },
        PollOption {
            label: if ready {
                "Configure language & hotkey".to_string()
            } else {
                "Download whisper model now".to_string()
            },
            hint: Some(if ready {
                "installed · configure language & hotkey".to_string()
            } else {
                format!("~{} MB download on demand", cfg.voice.model.approx_mb())
            }),
        },
    ];
    match ui
        .ask_menu_backable("Voice dictation (optional)".to_string(), opts, 0)
        .await?
    {
        None => Ok(false),
        Some(PollAnswer::Selected(0, _)) => Ok(true),
        Some(PollAnswer::Selected(1, _)) => {
            if ready {
                let _ = change_voice_interactive(ui, cfg).await?;
            } else {
                let _ = ui.download_voice_model_overlay(cfg.voice.model).await;
            }
            Ok(true)
        }
        _ => Ok(true),
    }
}

pub async fn run_setup_wizard(profile: &SystemProfile) -> UiResult<Config> {
    let mut cfg = Config::empty(ProviderKind::OpenRouter, String::new());

    let mut ui = KikoUi::new_anchored(
        profile.short_distro(),
        String::new(),
        true,
        cfg.ui.theme,
        None,
        Some("setup".to_string()),
    )?;

    // 7-step backable onboarding wizard (Esc = back, Enter = sensible default / skip).
    let mut step = 0u8;
    loop {
        match step {
            0 => {
                if change_provider_interactive(&mut ui, &mut cfg).await? {
                    step = 1;
                } else {
                    return Err(super::UiError::Cancelled);
                }
            }
            1 => {
                if pick_model_interactive(&mut ui, &mut cfg).await? {
                    if !cfg.model.trim().is_empty() {
                        step = 2;
                    }
                } else {
                    step = 0;
                }
            }
            2 => {
                if pick_approval_mode_interactive(&mut ui, &mut cfg).await? {
                    step = 3;
                } else {
                    step = 1;
                }
            }
            3 => {
                if setup_search_step(&mut ui, &mut cfg).await? {
                    step = 4;
                } else {
                    step = 2;
                }
            }
            4 => {
                if configure_context7_interactive(&mut ui, &mut cfg).await? {
                    step = 5;
                } else {
                    step = 3;
                }
            }
            5 => {
                if setup_voice_step(&mut ui, &mut cfg).await? {
                    step = 6;
                } else {
                    step = 4;
                }
            }
            _ => {
                if configure_mcp_optional_interactive(&mut ui, &mut cfg).await? {
                    break;
                } else {
                    step = 5;
                }
            }
        }
    }

    match cfg.save() {
        Ok(path) => {
            let c7_lbl = if cfg.search.context7_api_key.is_some() {
                "key"
            } else {
                "public"
            };
            ui.finish_with_summary(
                &format!(
                    "Saved {} · {} · approval: {} · search: {} · c7: {} · mcp: {} -> {}",
                    cfg.provider.preset().display_name,
                    cfg.model,
                    cfg.approval_mode.display_name(),
                    if cfg.search.enabled {
                        cfg.search.provider.display_name()
                    } else {
                        "off"
                    },
                    c7_lbl,
                    cfg.mcp_servers.len(),
                    path.display()
                ),
                Some("kiko"),
                false,
            );
        }
        Err(e) => {
            ui.cancel_and_restore();
            return Err(super::UiError::Io(e.to_string()));
        }
    }

    Ok(cfg)
}
