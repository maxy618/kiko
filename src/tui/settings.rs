use super::mascot::MascotMood;
use super::{
    ModelPickerOutcome, KikoUi, PollAnswer, PollOption, StepKind, StepStatus, UiResult,
};
use crate::config::{Config, ProviderKind, SearchProviderKind, PROVIDER_PRESETS};
use crate::llm::models::fetch_provider_models;
use crate::sysprobe::SystemProfile;

/// Fetches live models from the active provider API (with graceful fallback to curated presets),
/// opens the real-time searchable model picker with top `+ add your model`, and updates `cfg`.
pub async fn pick_model_interactive(ui: &mut KikoUi, cfg: &mut Config) -> UiResult<bool> {
    let provider_name = cfg.provider.preset().display_name;
    let base_url = cfg.effective_base_url();
    let api_key = cfg.effective_api_key();
    let custom_snapshot = cfg.custom_models.clone();

    let (models, fetched_live) = ui
        .run_with_spinner(
            MascotMood::Searching,
            StepKind::Search,
            format!("loading {provider_name} models"),
            Some(format!("{base_url}/models")),
            fetch_provider_models(
                cfg.provider,
                &base_url,
                api_key.as_deref(),
                &custom_snapshot,
            ),
        )
        .await?;

    let idx = ui.steps.len().saturating_sub(1);
    ui.update_step(
        idx,
        if fetched_live {
            StepStatus::Done
        } else {
            StepStatus::Warn
        },
        Some(if fetched_live {
            format!("loaded {} models", models.len())
        } else {
            "using preset models".to_string()
        }),
        Some(if fetched_live {
            "live".to_string()
        } else {
            "offline".to_string()
        }),
    );

    match ui
        .ask_model_picker(models, cfg.model.clone(), fetched_live)
        .await?
    {
        ModelPickerOutcome::Selected(id) => {
            cfg.model = id.clone();
            ui.set_model_tag(id);
            ui.set_mood(MascotMood::Success);
            Ok(true)
        }
        ModelPickerOutcome::AddCustom { name, id } => {
            cfg.add_custom_model(name, id.clone(), cfg.provider);
            cfg.model = id.clone();
            ui.set_model_tag(id);
            ui.set_mood(MascotMood::Success);
            Ok(true)
        }
        ModelPickerOutcome::Back => Ok(false),
    }
}

/// Quick direct command `kiko model` — fetches live models, opens searchable picker, saves config.
pub async fn run_model_switcher(profile: &SystemProfile, cfg: &mut Config) -> UiResult<bool> {
    let mut ui = KikoUi::new_anchored(
        profile.short_distro(),
        cfg.model.clone(),
        cfg.ui.show_mascot,
        None,
        Some("model".to_string()),
    )?;

    let changed = pick_model_interactive(&mut ui, cfg).await?;
    if changed {
        match cfg.save() {
            Ok(path) => {
                ui.finish_with_summary(
                    &format!(
                        "Model set to `{}` ({}) · saved to {}",
                        cfg.model,
                        cfg.provider.preset().display_name,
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
    } else {
        ui.finish_with_summary(
            &format!("Kept model `{}`.", cfg.model),
            None,
            false,
        );
    }
    Ok(changed)
}

/// OpenCode-style interactive settings menu (`kiko settings`, or `Ctrl+P` / `/settings` from prompt bar).
pub async fn run_settings_menu(profile: &SystemProfile, cfg: &mut Config) -> UiResult<bool> {
    let mut ui = KikoUi::new_anchored(
        profile.short_distro(),
        cfg.model.clone(),
        cfg.ui.show_mascot,
        None,
        Some("settings".to_string()),
    )?;

    let mut any_changed = false;

    loop {
        let provider_hint = format!(
            "{} · {}",
            cfg.provider.preset().display_name,
            cfg.masked_key()
        );
        let search_hint = match cfg.search.provider {
            SearchProviderKind::Builtin => "duckduckgo · flathub · archwiki".to_string(),
            SearchProviderKind::Tavily => "tavily".to_string(),
            SearchProviderKind::Brave => "brave".to_string(),
            SearchProviderKind::Searxng => cfg
                .search
                .searxng_url
                .clone()
                .unwrap_or_else(|| "searxng".to_string()),
        };

        let opts = vec![
            PollOption {
                label: "Model".to_string(),
                hint: Some(cfg.model.clone()),
            },
            PollOption {
                label: "Provider & API key".to_string(),
                hint: Some(provider_hint),
            },
            PollOption {
                label: "Web search".to_string(),
                hint: Some(search_hint),
            },
            PollOption {
                label: "Mascot".to_string(),
                hint: Some(if cfg.ui.show_mascot {
                    "on".to_string()
                } else {
                    "off".to_string()
                }),
            },
            PollOption {
                label: "Done".to_string(),
                hint: Some("save & exit".to_string()),
            },
        ];

        match ui.ask_poll("Settings".to_string(), opts, false).await? {
            PollAnswer::Selected(0, _) => {
                if pick_model_interactive(&mut ui, cfg).await? {
                    let _ = cfg.save();
                    any_changed = true;
                }
            }
            PollAnswer::Selected(1, _) => {
                if change_provider_interactive(&mut ui, cfg).await? {
                    let _ = pick_model_interactive(&mut ui, cfg).await?;
                    let _ = cfg.save();
                    any_changed = true;
                }
            }
            PollAnswer::Selected(2, _) => {
                change_search_interactive(&mut ui, cfg).await?;
                let _ = cfg.save();
                any_changed = true;
            }
            PollAnswer::Selected(3, _) => {
                cfg.ui.show_mascot = !cfg.ui.show_mascot;
                let _ = cfg.save();
                ui.set_mascot_enabled(cfg.ui.show_mascot);
                any_changed = true;
            }
            _ => {
                match cfg.save() {
                    Ok(path) => {
                        ui.finish_with_summary(
                            &format!(
                                "Saved ({} · {}) -> {}",
                                cfg.provider.preset().display_name,
                                cfg.model,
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
                return Ok(any_changed);
            }
        }
    }
}

pub async fn change_provider_interactive(ui: &mut KikoUi, cfg: &mut Config) -> UiResult<bool> {
    let top_indices = [0usize, 1, 2, 3, 4, 10]; // Google, OpenRouter, Groq, OpenAI, Anthropic, Ollama
    let mut first_opts: Vec<PollOption> = top_indices
        .iter()
        .map(|&i| {
            let p = &PROVIDER_PRESETS[i];
            PollOption {
                label: p.display_name.to_string(),
                hint: Some(p.short_desc.to_string()),
            }
        })
        .collect();
    first_opts.push(PollOption {
        label: "More providers...".to_string(),
        hint: Some("DeepSeek, Mistral, xAI, Cerebras, Together, Custom".to_string()),
    });

    let chosen_preset = match ui
        .ask_poll("Pick AI provider:".to_string(), first_opts, false)
        .await?
    {
        PollAnswer::Selected(idx, _) if idx < top_indices.len() => {
            &PROVIDER_PRESETS[top_indices[idx]]
        }
        _ => {
            let more_indices = [5usize, 6, 7, 8, 9, 11, 12];
            let more_opts: Vec<PollOption> = more_indices
                .iter()
                .map(|&i| {
                    let p = &PROVIDER_PRESETS[i];
                    PollOption {
                        label: p.display_name.to_string(),
                        hint: Some(p.short_desc.to_string()),
                    }
                })
                .collect();
            match ui
                .ask_poll("More AI providers:".to_string(), more_opts, false)
                .await?
            {
                PollAnswer::Selected(idx, _) => &PROVIDER_PRESETS[more_indices[idx]],
                PollAnswer::Custom(_) => &PROVIDER_PRESETS[0],
            }
        }
    };

    cfg.provider = chosen_preset.kind;
    cfg.base_url = if chosen_preset.kind == ProviderKind::Custom {
        let entered = ui
            .prompt_text(
                "OpenAI-compatible base URL".to_string(),
                "url ›".to_string(),
                chosen_preset.default_base_url.to_string(),
                false,
                "Example: http://localhost:8000/v1".to_string(),
            )
            .await?;
        Some(if entered.is_empty() {
            chosen_preset.default_base_url.to_string()
        } else {
            entered
        })
    } else {
        None
    };

    if chosen_preset.needs_key {
        let key = ui
            .prompt_text(
                format!("{} API key", chosen_preset.display_name),
                "key ›".to_string(),
                String::new(),
                true,
                format!("Get key: {} (chmod 600)", chosen_preset.key_hint),
            )
            .await?;
        cfg.api_key = if key.is_empty() { None } else { Some(key) };
    } else {
        cfg.api_key = None;
    }

    Ok(true)
}

pub async fn change_search_interactive(ui: &mut KikoUi, cfg: &mut Config) -> UiResult<()> {
    let search_opts = vec![
        PollOption {
            label: "Built-in (no key)".to_string(),
            hint: Some("duckduckgo · flathub · archwiki".to_string()),
        },
        PollOption {
            label: "Tavily API".to_string(),
            hint: Some("AI search API".to_string()),
        },
        PollOption {
            label: "Brave Search API".to_string(),
            hint: Some("independent index".to_string()),
        },
        PollOption {
            label: "Self-hosted SearXNG".to_string(),
            hint: Some("private custom URL".to_string()),
        },
    ];

    cfg.search.provider = match ui
        .ask_poll("Web search backend:".to_string(), search_opts, false)
        .await?
    {
        PollAnswer::Selected(1, _) => SearchProviderKind::Tavily,
        PollAnswer::Selected(2, _) => SearchProviderKind::Brave,
        PollAnswer::Selected(3, _) => SearchProviderKind::Searxng,
        _ => SearchProviderKind::Builtin,
    };

    match cfg.search.provider {
        SearchProviderKind::Tavily | SearchProviderKind::Brave => {
            let key = ui
                .prompt_text(
                    format!("{} key", cfg.search.provider.display_name()),
                    "key ›".to_string(),
                    String::new(),
                    true,
                    "Leave blank to keep built-in fallback".to_string(),
                )
                .await?;
            if !key.is_empty() {
                cfg.search.api_key = Some(key);
            }
        }
        SearchProviderKind::Searxng => {
            let url = ui
                .prompt_text(
                    "SearXNG instance URL".to_string(),
                    "url ›".to_string(),
                    cfg.search
                        .searxng_url
                        .clone()
                        .unwrap_or_else(|| "http://localhost:8080".to_string()),
                    false,
                    "Must support ?format=json".to_string(),
                )
                .await?;
            if !url.is_empty() {
                cfg.search.searxng_url = Some(url);
            }
        }
        SearchProviderKind::Builtin => {}
    }

    cfg.search.use_provider_native_search = false;
    Ok(())
}
