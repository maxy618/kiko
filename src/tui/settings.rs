use super::mascot::MascotMood;
use super::{
    ModelPickerOutcome, KikoUi, PollAnswer, PollOption, StepKind, StepStatus, UiResult,
};
use crate::config::{Config, ProviderKind, ReasoningEffort, SearchProviderKind, PROVIDER_PRESETS};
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

/// Lets the user choose the reasoning effort level passed to the active LLM provider.
pub async fn pick_effort_interactive(ui: &mut KikoUi, cfg: &mut Config) -> UiResult<bool> {
    let opts: Vec<PollOption> = ReasoningEffort::ALL
        .iter()
        .map(|e| PollOption {
            label: e.display_name().to_string(),
            hint: Some(if *e == cfg.reasoning_effort {
                format!("active · {}", e.hint())
            } else {
                e.hint().to_string()
            }),
        })
        .collect();
    let initial = ReasoningEffort::ALL
        .iter()
        .position(|e| *e == cfg.reasoning_effort)
        .unwrap_or(0);

    match ui
        .ask_menu_backable("Reasoning effort".to_string(), opts, initial)
        .await?
    {
        Some(PollAnswer::Selected(idx, _)) => {
            if let Some(&picked) = ReasoningEffort::ALL.get(idx) {
                cfg.reasoning_effort = picked;
                ui.set_mood(MascotMood::Success);
                return Ok(true);
            }
            Ok(false)
        }
        _ => Ok(false),
    }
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
    let mut menu_cursor = 0usize;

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
                label: "Reasoning effort".to_string(),
                hint: Some(format!(
                    "{} · {}",
                    cfg.reasoning_effort.display_name(),
                    cfg.reasoning_effort.hint()
                )),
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

        match ui
            .ask_menu_backable("Settings".to_string(), opts, menu_cursor)
            .await?
        {
            Some(PollAnswer::Selected(0, _)) => {
                menu_cursor = 0;
                if pick_model_interactive(&mut ui, cfg).await? {
                    let _ = cfg.save();
                    any_changed = true;
                }
            }
            Some(PollAnswer::Selected(1, _)) => {
                menu_cursor = 1;
                if pick_effort_interactive(&mut ui, cfg).await? {
                    let _ = cfg.save();
                    any_changed = true;
                }
            }
            Some(PollAnswer::Selected(2, _)) => {
                menu_cursor = 2;
                if change_provider_interactive(&mut ui, cfg).await? {
                    let _ = pick_model_interactive(&mut ui, cfg).await?;
                    let _ = cfg.save();
                    any_changed = true;
                }
            }
            Some(PollAnswer::Selected(3, _)) => {
                menu_cursor = 3;
                if change_search_interactive(&mut ui, cfg).await? {
                    let _ = cfg.save();
                    any_changed = true;
                }
            }
            Some(PollAnswer::Selected(4, _)) => {
                menu_cursor = 4;
                cfg.ui.show_mascot = !cfg.ui.show_mascot;
                let _ = cfg.save();
                ui.set_mascot_enabled(cfg.ui.show_mascot);
                any_changed = true;
            }
            None | Some(PollAnswer::Selected(5, _)) | Some(_) => {
                match cfg.save() {
                    Ok(path) => {
                        ui.finish_with_summary(
                            &format!(
                                "Saved ({} · {} · effort: {}) -> {}",
                                cfg.provider.preset().display_name,
                                cfg.model,
                                cfg.reasoning_effort.display_name(),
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

    let mut main_cursor = 0usize;
    let chosen_preset = loop {
        match ui
            .ask_menu_backable("Pick AI provider".to_string(), first_opts.clone(), main_cursor)
            .await?
        {
            None => return Ok(false),
            Some(PollAnswer::Selected(idx, _)) if idx < top_indices.len() => {
                break &PROVIDER_PRESETS[top_indices[idx]];
            }
            Some(_) => {
                main_cursor = top_indices.len();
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
                    .ask_menu_backable("More AI providers".to_string(), more_opts, 0)
                    .await?
                {
                    None => continue,
                    Some(PollAnswer::Selected(idx, _)) => {
                        break &PROVIDER_PRESETS[more_indices[idx]];
                    }
                    Some(PollAnswer::Custom(_)) => continue,
                }
            }
        }
    };

    let next_base_url = if chosen_preset.kind == ProviderKind::Custom {
        let Some(entered) = ui
            .prompt_text_backable(
                "OpenAI-compatible base URL".to_string(),
                "url ›".to_string(),
                chosen_preset.default_base_url.to_string(),
                false,
                "Example: http://localhost:8000/v1".to_string(),
            )
            .await?
        else {
            return Ok(false);
        };
        Some(if entered.is_empty() {
            chosen_preset.default_base_url.to_string()
        } else {
            entered
        })
    } else {
        None
    };

    let next_key = if chosen_preset.needs_key {
        let Some(key) = ui
            .prompt_text_backable(
                format!("{} API key", chosen_preset.display_name),
                "key ›".to_string(),
                String::new(),
                true,
                format!("Get key: {} (chmod 600)", chosen_preset.key_hint),
            )
            .await?
        else {
            return Ok(false);
        };
        if key.is_empty() { None } else { Some(key) }
    } else {
        None
    };

    cfg.provider = chosen_preset.kind;
    cfg.base_url = next_base_url;
    cfg.api_key = next_key;
    Ok(true)
}

pub async fn change_search_interactive(ui: &mut KikoUi, cfg: &mut Config) -> UiResult<bool> {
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

    let initial = match cfg.search.provider {
        SearchProviderKind::Builtin => 0,
        SearchProviderKind::Tavily => 1,
        SearchProviderKind::Brave => 2,
        SearchProviderKind::Searxng => 3,
    };

    let next_provider = match ui
        .ask_menu_backable("Web search backend".to_string(), search_opts, initial)
        .await?
    {
        None => return Ok(false),
        Some(PollAnswer::Selected(1, _)) => SearchProviderKind::Tavily,
        Some(PollAnswer::Selected(2, _)) => SearchProviderKind::Brave,
        Some(PollAnswer::Selected(3, _)) => SearchProviderKind::Searxng,
        Some(_) => SearchProviderKind::Builtin,
    };

    match next_provider {
        SearchProviderKind::Tavily | SearchProviderKind::Brave => {
            let Some(key) = ui
                .prompt_text_backable(
                    format!("{} key", next_provider.display_name()),
                    "key ›".to_string(),
                    String::new(),
                    true,
                    "Leave blank to keep built-in fallback".to_string(),
                )
                .await?
            else {
                return Ok(false);
            };
            cfg.search.provider = next_provider;
            if !key.is_empty() {
                cfg.search.api_key = Some(key);
            }
        }
        SearchProviderKind::Searxng => {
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
            cfg.search.provider = next_provider;
            if !url.is_empty() {
                cfg.search.searxng_url = Some(url);
            }
        }
        SearchProviderKind::Builtin => {
            cfg.search.provider = next_provider;
        }
    }

    cfg.search.use_provider_native_search = false;
    Ok(true)
}
