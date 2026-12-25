use super::mascot::MascotMood;
use super::{
    ModelPickerOutcome, KikoUi, PollAnswer, PollOption, StepKind, StepStatus, UiResult,
};
use crate::config::{
    hotkey_display, AgentProfile, ApprovalMode, AssistantDepth, CoderSubMode, Config, ProviderKind,
    ReasoningEffort, SearchProviderKind, UiTheme, PRESET_VOICE_HOTKEYS, PROVIDER_PRESETS,
    VOICE_LANGUAGES,
};
use crate::llm::models::{
    fallback_effort_spec, fetch_model_effort_spec, fetch_provider_models_detailed, ModelEffortSpec,
};
use crate::memory::{MemoryStore, MemoryTier};
use crate::sysprobe::SystemProfile;
use crate::updater;
use crate::voice;

/// Fetches live models from the active provider API,
/// opens the real-time searchable model picker with top `+ add your model`, and updates `cfg`.
pub async fn pick_model_interactive(ui: &mut KikoUi, cfg: &mut Config) -> UiResult<bool> {
    let mut cache = None;
    pick_model_with_cache(ui, cfg, &mut cache).await
}

async fn pick_model_with_cache(
    ui: &mut KikoUi,
    cfg: &mut Config,
    effort_cache: &mut Option<(String, ModelEffortSpec)>,
) -> UiResult<bool> {
    let provider_name = cfg.provider.preset().display_name;
    let base_url = cfg.effective_base_url();
    let api_key = cfg.effective_api_key();
    let custom_snapshot = cfg.custom_models.clone();

    let (models, fetched_live, err_hint) = ui
        .run_with_spinner(
            MascotMood::Searching,
            StepKind::Search,
            format!("loading {provider_name} models"),
            Some(format!("{base_url}/models")),
            fetch_provider_models_detailed(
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
        } else if let Some(ref e) = err_hint {
            format!("models unavailable ({e})")
        } else {
            "could not fetch models".to_string()
        }),
        Some(if fetched_live {
            "live".to_string()
        } else {
            "offline".to_string()
        }),
    );

    let spec_lookup = |id: &str| {
        models
            .iter()
            .find(|m| m.id == id)
            .and_then(|m| m.effort_spec.clone())
    };

    match ui
        .ask_model_picker(models.clone(), cfg.model.clone(), fetched_live)
        .await?
    {
        ModelPickerOutcome::Selected(id) => {
            cfg.model = id.clone();
            if let Some(ctx_len) = models.iter().find(|m| m.id == id).and_then(|m| m.context_length) {
                cfg.context_window_cache = Some(ctx_len);
            }
            if let Some(spec) = spec_lookup(&id) {
                cfg.set_supported_efforts(&id, spec.options.clone());
                *effort_cache = Some((id.clone(), spec));
            } else {
                cfg.clear_effort_cache();
                if !fallback_effort_spec(cfg.provider)
                    .options
                    .contains(&cfg.reasoning_effort)
                {
                    cfg.reasoning_effort = ReasoningEffort::Default;
                }
                *effort_cache = None;
            }
            ui.set_model_tag(id);
            ui.set_mood(MascotMood::Success);
            Ok(true)
        }
        ModelPickerOutcome::AddCustom { name, id } => {
            cfg.add_custom_model(name, id.clone(), cfg.provider);
            cfg.model = id.clone();
            cfg.clear_effort_cache();
            *effort_cache = None;
            ui.set_model_tag(id);
            ui.set_mood(MascotMood::Success);
            Ok(true)
        }
        ModelPickerOutcome::Back => Ok(false),
    }
}

/// Quick direct command `kiko model` — fetches live models, opens searchable picker, saves config.
pub async fn run_model_switcher(profile: &SystemProfile, cfg: &mut Config) -> UiResult<bool> {
    run_model_switcher_inner(profile, cfg, true, None).await
}

/// Inline model switcher opened from the prompt bar (`/model`); restores cleanly with zero stdout clutter.
pub async fn run_model_switcher_inline(
    profile: &SystemProfile,
    cfg: &mut Config,
    anchor_origin_y: u16,
) -> UiResult<bool> {
    run_model_switcher_inner(profile, cfg, false, Some(anchor_origin_y)).await
}

async fn run_model_switcher_inner(
    profile: &SystemProfile,
    cfg: &mut Config,
    standalone: bool,
    anchor_origin_y: Option<u16>,
) -> UiResult<bool> {
    let mut ui = KikoUi::new_anchored(
        profile.short_distro(),
        cfg.model.clone(),
        cfg.ui.show_mascot,
        cfg.ui.theme,
        anchor_origin_y,
        Some("model".to_string()),
    )?;

    let changed = pick_model_interactive(&mut ui, cfg).await?;
    if changed {
        match cfg.save() {
            Ok(path) => {
                if standalone {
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
                } else {
                    ui.cancel_and_restore();
                }
            }
            Err(e) => {
                ui.cancel_and_restore();
                return Err(super::UiError::Io(e.to_string()));
            }
        }
    } else if standalone {
        ui.finish_with_summary(
            &format!("Kept model `{}`.", cfg.model),
            None,
            false,
        );
    } else {
        ui.cancel_and_restore();
    }
    Ok(changed)
}

/// Lets the user choose the reasoning effort level supported by the active model/provider.
pub async fn pick_effort_interactive(
    ui: &mut KikoUi,
    cfg: &mut Config,
    effort_cache: &mut Option<(String, ModelEffortSpec)>,
) -> UiResult<bool> {
    let spec = match effort_cache {
        Some((cached_model, s)) if cached_model == &cfg.model => s.clone(),
        _ => {
            let base_url = cfg.effective_base_url();
            let api_key = cfg.effective_api_key();
            let model_id = cfg.model.clone();
            let fetched = ui
                .run_with_spinner(
                    MascotMood::Searching,
                    StepKind::Search,
                    "loading effort options",
                    None,
                    fetch_model_effort_spec(cfg.provider, &base_url, api_key.as_deref(), &model_id),
                )
                .await?;
            let idx = ui.steps.len().saturating_sub(1);
            ui.steps.truncate(idx);
            *effort_cache = Some((model_id.clone(), fetched.clone()));
            cfg.set_supported_efforts(&model_id, fetched.options.clone());
            fetched
        }
    };

    let opts: Vec<PollOption> = spec
        .options
        .iter()
        .map(|e| {
            let base_hint = if *e == ReasoningEffort::Default {
                if !spec.supported {
                    "not supported by this model".to_string()
                } else if let Some(def) = spec.default_effort {
                    format!("provider default ({})", def.display_name())
                } else {
                    e.hint().to_string()
                }
            } else {
                e.hint().to_string()
            };
            PollOption {
                label: e.display_name().to_string(),
                hint: Some(if *e == cfg.reasoning_effort {
                    format!("active · {base_hint}")
                } else {
                    base_hint
                }),
            }
        })
        .collect();
    let initial = spec
        .options
        .iter()
        .position(|e| *e == cfg.reasoning_effort)
        .unwrap_or(0);

    match ui
        .ask_menu_backable("Reasoning effort".to_string(), opts, initial)
        .await?
    {
        Some(PollAnswer::Selected(idx, _)) => {
            if let Some(&picked) = spec.options.get(idx) {
                cfg.reasoning_effort = picked;
                ui.set_mood(MascotMood::Success);
                return Ok(true);
            }
            Ok(false)
        }
        _ => Ok(false),
    }
}

async fn pick_voice_language_interactive(ui: &mut KikoUi, cfg: &mut Config) -> UiResult<bool> {
    let opts: Vec<PollOption> = VOICE_LANGUAGES
        .iter()
        .map(|&(code, label)| PollOption {
            label: label.to_string(),
            hint: if code == cfg.voice.language {
                Some("active".to_string())
            } else {
                Some(code.to_string())
            },
        })
        .collect();
    let initial = VOICE_LANGUAGES
        .iter()
        .position(|&(code, _)| code == cfg.voice.language)
        .unwrap_or(0);
    match ui
        .ask_menu_backable("Voice language".to_string(), opts, initial)
        .await?
    {
        Some(PollAnswer::Selected(idx, _)) => {
            if let Some(&(code, _)) = VOICE_LANGUAGES.get(idx) {
                cfg.voice.language = code.to_string();
                ui.set_voice_config(cfg.voice.clone());
                ui.set_mood(MascotMood::Success);
                return Ok(true);
            }
            Ok(false)
        }
        _ => Ok(false),
    }
}

async fn manage_updates_interactive(ui: &mut KikoUi, cfg: &mut Config) -> UiResult<bool> {
    let mut changed = false;
    loop {
        let toggle_lbl = if cfg.auto_check_updates {
            "Auto-check on startup: on"
        } else {
            "Auto-check on startup: off"
        };
        let opts = vec![
            PollOption {
                label: toggle_lbl.to_string(),
                hint: Some("toggle startup update notification".to_string()),
            },
            PollOption {
                label: "Check for updates now".to_string(),
                hint: Some(format!("current: v{}", env!("CARGO_PKG_VERSION"))),
            },
            PollOption {
                label: "Back".to_string(),
                hint: None,
            },
        ];
        match ui
            .ask_menu_backable("Updates".to_string(), opts, 0)
            .await?
        {
            Some(PollAnswer::Selected(0, _)) => {
                cfg.auto_check_updates = !cfg.auto_check_updates;
                changed = true;
            }
            Some(PollAnswer::Selected(1, _)) => {
                let res = ui
                    .run_with_spinner(
                        MascotMood::Searching,
                        StepKind::Search,
                        "checking github releases",
                        None,
                        updater::check_latest_release(),
                    )
                    .await?;
                let idx = ui.steps.len().saturating_sub(1);
                ui.steps.truncate(idx);
                if let Ok(Some(rel)) = res {
                    let _ = ui.ask_update_prompt(rel).await?;
                } else {
                    ui.push_note(StepKind::Check, StepStatus::Done, "already up to date");
                }
            }
            _ => return Ok(changed),
        }
    }
}

async fn manage_memory_interactive(ui: &mut KikoUi) -> UiResult<()> {
    let mut store = MemoryStore::load();
    loop {
        let mut entries: Vec<(MemoryTier, u64, String, String)> = Vec::new();
        for e in &store.core {
            entries.push((MemoryTier::Core, e.id, e.topic.clone(), e.fact.clone()));
        }
        for e in &store.notes {
            entries.push((MemoryTier::Note, e.id, e.topic.clone(), e.fact.clone()));
        }
        for e in &store.episodic {
            entries.push((MemoryTier::Episodic, e.id, e.topic.clone(), e.fact.clone()));
        }

        let mut opts = vec![PollOption {
            label: "+ add core fact".to_string(),
            hint: Some("injected into every prompt".to_string()),
        }];
        for (tier, _id, topic, fact) in &entries {
            opts.push(PollOption {
                label: fact.clone(),
                hint: Some(format!("{} · {topic}", tier.display_name())),
            });
        }
        if !entries.is_empty() {
            opts.push(PollOption {
                label: "Clear all memory".to_string(),
                hint: Some(format!("{} entries", entries.len())),
            });
        }
        opts.push(PollOption {
            label: "Back".to_string(),
            hint: None,
        });

        let back_idx = opts.len() - 1;
        let clear_idx = if entries.is_empty() { None } else { Some(back_idx - 1) };
        match ui
            .ask_menu_backable(
                format!(
                    "Host memory ({} core, {} notes, {} history)",
                    store.core.len(),
                    store.notes.len(),
                    store.episodic.len()
                ),
                opts,
                0,
            )
            .await?
        {
            None => return Ok(()),
            Some(PollAnswer::Selected(0, _)) => {
                if let Some(fact) = ui
                    .prompt_text_backable(
                        "Add core memory fact".to_string(),
                        "fact ›".to_string(),
                        String::new(),
                        false,
                        "Short machine quirk or preference (e.g. prefer flatpak user installs)".to_string(),
                    )
                    .await?
                {
                    if !fact.trim().is_empty() {
                        store.save_fact(&fact, MemoryTier::Core, None);
                        let _ = store.save();
                    }
                }
            }
            Some(PollAnswer::Selected(idx, _)) if Some(idx) == clear_idx => {
                store.clear();
                let _ = store.save();
            }
            Some(PollAnswer::Selected(idx, _)) if idx >= 1 && idx <= entries.len() => {
                let (tier, id, _, fact) = entries[idx - 1].clone();
                let toggle_lbl = if tier == MemoryTier::Core {
                    "Move to extended notes"
                } else {
                    "Pin to core prompt"
                };
                let act_opts = vec![
                    PollOption {
                        label: toggle_lbl.to_string(),
                        hint: None,
                    },
                    PollOption {
                        label: "Delete".to_string(),
                        hint: None,
                    },
                    PollOption {
                        label: "Back".to_string(),
                        hint: None,
                    },
                ];
                if let Some(PollAnswer::Selected(a, _)) = ui
                    .ask_menu_backable(fact, act_opts, 0)
                    .await?
                {
                    match a {
                        0 => {
                            store.toggle_tier(id);
                            let _ = store.save();
                        }
                        1 => {
                            store.delete(id);
                            let _ = store.save();
                        }
                        _ => {}
                    }
                }
            }
            _ => return Ok(()),
        }
    }
}

/// OpenCode-style interactive settings menu (`kiko settings` CLI subcommand).
pub async fn run_settings_menu(profile: &SystemProfile, cfg: &mut Config) -> UiResult<bool> {
    run_settings_menu_inner(profile, cfg, true, None).await
}

/// Inline settings menu opened from the prompt bar (`Ctrl+P` / `/settings`); restores cleanly without printing exit log.
pub async fn run_settings_menu_inline(
    profile: &SystemProfile,
    cfg: &mut Config,
    anchor_origin_y: u16,
) -> UiResult<bool> {
    run_settings_menu_inner(profile, cfg, false, Some(anchor_origin_y)).await
}

async fn run_settings_menu_inner(
    profile: &SystemProfile,
    cfg: &mut Config,
    standalone: bool,
    anchor_origin_y: Option<u16>,
) -> UiResult<bool> {
    let mut ui = KikoUi::new_anchored(
        profile.short_distro(),
        cfg.model.clone(),
        cfg.ui.show_mascot,
        cfg.ui.theme,
        anchor_origin_y,
        Some("settings".to_string()),
    )?;
    ui.set_voice_config(cfg.voice.clone());

    let mut any_changed = false;
    let mut menu_cursor = 0usize;
    let mut effort_cache: Option<(String, ModelEffortSpec)> = None;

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
        let voice_ready = if voice::is_voice_ready(cfg.voice.model) {
            "ready"
        } else {
            "on demand"
        };
        let voice_hint = format!(
            "{} ({voice_ready}) · {} · {}",
            cfg.voice.model.display_name(),
            cfg.voice.language,
            hotkey_display(&cfg.voice.hotkey)
        );
        let mem_store = MemoryStore::load();
        let mem_hint = format!(
            "{} core · {} notes · {} history",
            mem_store.core.len(),
            mem_store.notes.len(),
            mem_store.episodic.len()
        );
        let sub_hint = match cfg.profile {
            AgentProfile::Assistant => format!(
                "{} · {}",
                cfg.assistant_depth.display_name(),
                cfg.assistant_depth.hint()
            ),
            AgentProfile::Coder => format!(
                "{} · {}",
                cfg.coder_mode.display_name(),
                cfg.coder_mode.hint()
            ),
        };
        let search_state = if cfg.search.enabled { "auto on" } else { "off" };
        let plugin_count = crate::plugins::PluginRegistry::new().all().len();

        let opts = vec![
            PollOption {
                label: "Model".to_string(),
                hint: Some(cfg.model.clone()),
            },
            PollOption {
                label: "Profile".to_string(),
                hint: Some(format!("{} · {}", cfg.profile.display_name(), cfg.profile.hint())),
            },
            PollOption {
                label: "Mode".to_string(),
                hint: Some(sub_hint),
            },
            PollOption {
                label: "Approval".to_string(),
                hint: Some(format!(
                    "{} · {}",
                    cfg.approval_mode.display_name(),
                    cfg.approval_mode.hint()
                )),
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
                hint: Some(format!("{search_state} · {search_hint}")),
            },
            PollOption {
                label: "Voice".to_string(),
                hint: Some(voice_hint),
            },
            PollOption {
                label: "Memory".to_string(),
                hint: Some(mem_hint),
            },
            PollOption {
                label: "Plugins & MCP".to_string(),
                hint: Some(format!("{plugin_count} plugins · {} MCP", cfg.mcp_servers.len())),
            },
            PollOption {
                label: "Auto-update".to_string(),
                hint: Some(if cfg.auto_check_updates {
                    "on · notify on startup".to_string()
                } else {
                    "off".to_string()
                }),
            },
            PollOption {
                label: "Context pruning".to_string(),
                hint: Some(if cfg.dynamic_context_pruning {
                    "on · trims old reads and errors automatically (may use more tokens)".to_string()
                } else {
                    "off · keeps prompts stable; auto-compacts long sessions".to_string()
                }),
            },
            PollOption {
                label: "Theme".to_string(),
                hint: Some(format!("{} · {}", cfg.ui.theme.display_name(), cfg.ui.theme.hint())),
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
                hint: Some(if standalone {
                    "save & exit".to_string()
                } else {
                    "save & back".to_string()
                }),
            },
        ];

        let done_idx = opts.len() - 1;
        match ui
            .ask_menu_backable("Settings".to_string(), opts, menu_cursor)
            .await?
        {
            Some(PollAnswer::Selected(0, _)) => {
                menu_cursor = 0;
                if pick_model_with_cache(&mut ui, cfg, &mut effort_cache).await? {
                    let _ = save_preserving_profile(cfg);
                    any_changed = true;
                }
            }
            Some(PollAnswer::Selected(1, _)) => {
                menu_cursor = 1;
                cfg.profile = cfg.profile.toggle();
            }
            Some(PollAnswer::Selected(2, _)) => {
                menu_cursor = 2;
                if pick_submode_interactive(&mut ui, cfg).await? {
                    let _ = save_preserving_profile(cfg);
                    any_changed = true;
                }
            }
            Some(PollAnswer::Selected(3, _)) => {
                menu_cursor = 3;
                if pick_approval_mode_interactive(&mut ui, cfg).await? {
                    let _ = save_preserving_profile(cfg);
                    any_changed = true;
                }
            }
            Some(PollAnswer::Selected(4, _)) => {
                menu_cursor = 4;
                if pick_effort_interactive(&mut ui, cfg, &mut effort_cache).await? {
                    let _ = save_preserving_profile(cfg);
                    any_changed = true;
                }
            }
            Some(PollAnswer::Selected(5, _)) => {
                menu_cursor = 5;
                if change_provider_interactive(&mut ui, cfg).await? {
                    effort_cache = None;
                    cfg.clear_effort_cache();
                    let _ = pick_model_with_cache(&mut ui, cfg, &mut effort_cache).await?;
                    let _ = save_preserving_profile(cfg);
                    any_changed = true;
                }
            }
            Some(PollAnswer::Selected(6, _)) => {
                menu_cursor = 6;
                if change_search_interactive(&mut ui, cfg).await? {
                    let _ = save_preserving_profile(cfg);
                    any_changed = true;
                }
            }
            Some(PollAnswer::Selected(7, _)) => {
                menu_cursor = 7;
                if change_voice_interactive(&mut ui, cfg).await? {
                    let _ = save_preserving_profile(cfg);
                    any_changed = true;
                }
            }
            Some(PollAnswer::Selected(8, _)) => {
                menu_cursor = 8;
                manage_memory_interactive(&mut ui).await?;
            }
            Some(PollAnswer::Selected(9, _)) => {
                menu_cursor = 9;
                view_plugins_and_mcp(&mut ui, cfg).await?;
            }
            Some(PollAnswer::Selected(10, _)) => {
                menu_cursor = 10;
                if manage_updates_interactive(&mut ui, cfg).await? {
                    let _ = save_preserving_profile(cfg);
                    any_changed = true;
                }
            }
            Some(PollAnswer::Selected(11, _)) => {
                menu_cursor = 11;
                cfg.dynamic_context_pruning = !cfg.dynamic_context_pruning;
                let _ = save_preserving_profile(cfg);
                any_changed = true;
            }
            Some(PollAnswer::Selected(12, _)) => {
                menu_cursor = 12;
                if pick_theme_interactive(&mut ui, cfg).await? {
                    let _ = save_preserving_profile(cfg);
                    ui.set_theme(cfg.ui.theme);
                    any_changed = true;
                }
            }
            Some(PollAnswer::Selected(13, _)) => {
                menu_cursor = 13;
                cfg.ui.show_mascot = !cfg.ui.show_mascot;
                let _ = save_preserving_profile(cfg);
                ui.set_mascot_enabled(cfg.ui.show_mascot);
                any_changed = true;
            }
            None => {
                if any_changed {
                    let _ = save_preserving_profile(cfg);
                }
                if standalone {
                    ui.finish_with_summary(
                        if any_changed {
                            "Saved settings."
                        } else {
                            "No changes."
                        },
                        Some("kiko"),
                        false,
                    );
                } else {
                    ui.cancel_and_restore();
                }
                return Ok(any_changed);
            }
            Some(PollAnswer::Selected(i, _)) if i == done_idx => {
                match save_preserving_profile(cfg) {
                    Ok(path) => {
                        if standalone {
                            ui.finish_with_summary(
                                &format!(
                                    "Saved ({} · {} · approval: {} · effort: {}) -> {}",
                                    cfg.provider.preset().display_name,
                                    cfg.model,
                                    cfg.approval_mode.display_name(),
                                    cfg.reasoning_effort.display_name(),
                                    path.display()
                                ),
                                Some("kiko"),
                                false,
                            );
                        } else {
                            ui.cancel_and_restore();
                        }
                    }
                    Err(e) => {
                        ui.cancel_and_restore();
                        return Err(super::UiError::Io(e.to_string()));
                    }
                }
                return Ok(any_changed);
            }
            Some(_) => {}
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

async fn pick_theme_interactive(ui: &mut KikoUi, cfg: &mut Config) -> UiResult<bool> {
    let opts: Vec<PollOption> = UiTheme::ALL
        .iter()
        .map(|&t| {
            let active = if t == cfg.ui.theme { "active · " } else { "" };
            PollOption {
                label: t.display_name().to_string(),
                hint: Some(format!("{active}{}", t.hint())),
            }
        })
        .collect();
    let initial = UiTheme::ALL
        .iter()
        .position(|&t| t == cfg.ui.theme)
        .unwrap_or(0);
    match ui
        .ask_menu_backable("UI theme".to_string(), opts, initial)
        .await?
    {
        Some(PollAnswer::Selected(idx, _)) => {
            if let Some(&picked) = UiTheme::ALL.get(idx) {
                cfg.ui.theme = picked;
                ui.set_theme(picked);
                ui.set_mood(MascotMood::Success);
                return Ok(true);
            }
            Ok(false)
        }
        _ => Ok(false),
    }
}

async fn pick_submode_interactive(ui: &mut KikoUi, cfg: &mut Config) -> UiResult<bool> {
    match cfg.profile {
        AgentProfile::Assistant => {
            let opts: Vec<PollOption> = AssistantDepth::ALL
                .iter()
                .map(|d| PollOption {
                    label: d.display_name().to_string(),
                    hint: Some(d.hint().to_string()),
                })
                .collect();
            let cur = AssistantDepth::ALL
                .iter()
                .position(|&d| d == cfg.assistant_depth)
                .unwrap_or(0);
            if let Some(PollAnswer::Selected(idx, _)) = ui
                .ask_menu_backable("Assistant depth".to_string(), opts, cur)
                .await?
            {
                cfg.assistant_depth = AssistantDepth::ALL[idx];
                return Ok(true);
            }
            Ok(false)
        }
        AgentProfile::Coder => {
            let opts: Vec<PollOption> = CoderSubMode::ALL
                .iter()
                .map(|m| PollOption {
                    label: m.display_name().to_string(),
                    hint: Some(m.hint().to_string()),
                })
                .collect();
            let cur = CoderSubMode::ALL
                .iter()
                .position(|&m| m == cfg.coder_mode)
                .unwrap_or(0);
            if let Some(PollAnswer::Selected(idx, _)) = ui
                .ask_menu_backable("Coder mode".to_string(), opts, cur)
                .await?
            {
                if let Some(&chosen) = CoderSubMode::ALL.get(idx) {
                    cfg.coder_mode = chosen;
                    return Ok(true);
                }
            }
            Ok(false)
        }
    }
}

async fn view_plugins_and_mcp(ui: &mut KikoUi, cfg: &Config) -> UiResult<()> {
    let reg = crate::plugins::PluginRegistry::new();
    let mut opts: Vec<PollOption> = reg
        .all()
        .iter()
        .map(|p| PollOption {
            label: format!("@{}", p.id),
            hint: Some(p.description.clone()),
        })
        .collect();
    for s in &cfg.mcp_servers {
        opts.push(PollOption {
            label: format!("mcp:{}", s.name),
            hint: Some(format!("{} {}", s.command, s.args.join(" "))),
        });
    }
    opts.push(PollOption {
        label: "Back".to_string(),
        hint: Some(format!("user dir: {}", crate::plugins::PluginRegistry::plugins_dir().display())),
    });
    let _ = ui
        .ask_menu_backable("Plugins & MCP".to_string(), opts, 0)
        .await?;
    Ok(())
}

pub async fn pick_approval_mode_interactive(ui: &mut KikoUi, cfg: &mut Config) -> UiResult<bool> {
    let opts: Vec<PollOption> = ApprovalMode::ALL
        .iter()
        .map(|m| PollOption {
            label: m.display_name().to_string(),
            hint: Some(m.hint().to_string()),
        })
        .collect();
    let cur = ApprovalMode::ALL
        .iter()
        .position(|&m| m == cfg.approval_mode)
        .unwrap_or(1);
    match ui
        .ask_menu_backable("Approval mode".to_string(), opts, cur)
        .await?
    {
        Some(PollAnswer::Selected(i, _)) => {
            if let Some(&picked) = ApprovalMode::ALL.get(i) {
                cfg.approval_mode = picked;
                return Ok(true);
            }
            Ok(false)
        }
        _ => Ok(false),
    }
}

fn save_preserving_profile(cfg: &Config) -> anyhow::Result<std::path::PathBuf> {
    let mut to_save = cfg.clone();
    to_save.profile = crate::config::AgentProfile::Assistant;
    to_save.save()
}

pub async fn configure_context7_interactive(ui: &mut KikoUi, cfg: &mut Config) -> UiResult<bool> {
    let has_env = std::env::var("CONTEXT7_API_KEY").is_ok_and(|s| !s.trim().is_empty());
    let has_key = cfg
        .search
        .context7_api_key
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let skip_hint = if has_key {
        "keep existing Context7 key".to_string()
    } else if has_env {
        "use CONTEXT7_API_KEY env var".to_string()
    } else {
        "use public tier (no key required)".to_string()
    };
    let opts = vec![
        PollOption {
            label: "Skip / keep default".to_string(),
            hint: Some(skip_hint),
        },
        PollOption {
            label: "Enter Context7 API key".to_string(),
            hint: Some("higher rate limits for library docs".to_string()),
        },
    ];
    match ui
        .ask_menu_backable("Context7 docs (optional)".to_string(), opts, 0)
        .await?
    {
        None => Ok(false),
        Some(PollAnswer::Selected(0, _)) => Ok(true),
        Some(PollAnswer::Selected(1, _)) => {
            let Some(k) = ui
                .prompt_text_backable(
                    "Context7 API key".to_string(),
                    "key ›".to_string(),
                    String::new(),
                    true,
                    "Paste key from context7.com (blank clears, esc backs up)".to_string(),
                )
                .await?
            else {
                return Ok(false);
            };
            let trimmed = k.trim();
            cfg.search.context7_api_key = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
            Ok(true)
        }
        _ => Ok(true),
    }
}

pub async fn configure_mcp_optional_interactive(ui: &mut KikoUi, cfg: &mut Config) -> UiResult<bool> {
    let opts = vec![
        PollOption {
            label: "Skip".to_string(),
            hint: Some("connect MCP servers later via @mcp or Settings".to_string()),
        },
        PollOption {
            label: "Paste MCP JSON or TOML".to_string(),
            hint: Some("supports Claude/Cursor mcpServers configs".to_string()),
        },
        PollOption {
            label: "Import from file path".to_string(),
            hint: Some("e.g. ~/.config/claude/claude_desktop_config.json".to_string()),
        },
    ];
    match ui
        .ask_menu_backable("MCP servers (optional)".to_string(), opts, 0)
        .await?
    {
        None => Ok(false),
        Some(PollAnswer::Selected(0, _)) => Ok(true),
        Some(PollAnswer::Selected(1, _)) => {
            let Some(raw) = ui
                .prompt_text_backable(
                    "Paste MCP config (JSON/TOML)".to_string(),
                    "mcp ›".to_string(),
                    String::new(),
                    false,
                    "Paste JSON/TOML and press enter (esc backs up)".to_string(),
                )
                .await?
            else {
                return Ok(false);
            };
            if let Ok(parsed) = crate::mcp::parse_mcp_servers_from_text(&raw) {
                for srv in parsed {
                    if let Some(existing) = cfg.mcp_servers.iter_mut().find(|s| s.name == srv.name) {
                        *existing = srv;
                    } else {
                        cfg.mcp_servers.push(srv);
                    }
                }
            }
            Ok(true)
        }
        Some(PollAnswer::Selected(2, _)) => {
            let Some(p) = ui
                .prompt_text_backable(
                    "MCP config file path".to_string(),
                    "path ›".to_string(),
                    String::new(),
                    false,
                    "Path to JSON or TOML file (esc backs up)".to_string(),
                )
                .await?
            else {
                return Ok(false);
            };
            let expanded = if let Some(rest) = p.trim().strip_prefix("~/") {
                dirs::home_dir()
                    .map(|h| h.join(rest))
                    .unwrap_or_else(|| std::path::PathBuf::from(p.trim()))
            } else {
                std::path::PathBuf::from(p.trim())
            };
            if let Ok(raw) = std::fs::read_to_string(&expanded) {
                if let Ok(parsed) = crate::mcp::parse_mcp_servers_from_text(&raw) {
                    for srv in parsed {
                        if let Some(existing) = cfg.mcp_servers.iter_mut().find(|s| s.name == srv.name) {
                            *existing = srv;
                        } else {
                            cfg.mcp_servers.push(srv);
                        }
                    }
                }
            }
            Ok(true)
        }
        _ => Ok(true),
    }
}

pub async fn change_search_interactive(ui: &mut KikoUi, cfg: &mut Config) -> UiResult<bool> {
    let search_opts = vec![
        PollOption {
            label: format!("Auto search: {}", if cfg.search.enabled { "on" } else { "off" }),
            hint: Some("toggle automatic recursive web search".to_string()),
        },
        PollOption {
            label: "Built-in (no key)".to_string(),
            hint: Some("DuckDuckGo, Context7, GitHub, ArchWiki".to_string()),
        },
        PollOption {
            label: "Tavily API".to_string(),
            hint: Some("AI search API (advanced depth)".to_string()),
        },
        PollOption {
            label: "Brave Search API".to_string(),
            hint: Some("independent index".to_string()),
        },
        PollOption {
            label: "Self-hosted SearXNG".to_string(),
            hint: Some("private custom URL".to_string()),
        },
        PollOption {
            label: "Context7 API key (optional)".to_string(),
            hint: Some(if cfg.search.context7_api_key.is_some() {
                "configured".to_string()
            } else {
                "none (uses public demo tier)".to_string()
            }),
        },
    ];

    let picked = match ui
        .ask_menu_backable("Web search".to_string(), search_opts, 0)
        .await?
    {
        None => return Ok(false),
        Some(PollAnswer::Selected(i, _)) => i,
        _ => return Ok(false),
    };

    if picked == 0 {
        cfg.search.enabled = !cfg.search.enabled;
        return Ok(true);
    }
    if picked == 5 {
        if let Some(k) = ui
            .prompt_text_backable(
                "Context7 API key".to_string(),
                "key ›".to_string(),
                String::new(),
                true,
                "Leave blank to clear (public tier still works)".to_string(),
            )
            .await?
        {
            cfg.search.context7_api_key = if k.trim().is_empty() { None } else { Some(k.trim().to_string()) };
            return Ok(true);
        }
        return Ok(false);
    }

    let next_provider = match picked {
        2 => SearchProviderKind::Tavily,
        3 => SearchProviderKind::Brave,
        4 => SearchProviderKind::Searxng,
        _ => SearchProviderKind::Builtin,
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

/// Interactive Voice dictation settings: single unified medium model, language, hotkey, download/clear cache.
pub async fn change_voice_interactive(ui: &mut KikoUi, cfg: &mut Config) -> UiResult<bool> {
    let mut changed = false;
    let mut cursor = 0usize;

    loop {
        let ready = voice::is_voice_ready(cfg.voice.model);
        let has_cache = voice::has_cached_models();
        let mut opts = vec![
            PollOption {
                label: "Language".to_string(),
                hint: Some(cfg.voice.language.clone()),
            },
            PollOption {
                label: "Hotkey".to_string(),
                hint: Some(hotkey_display(&cfg.voice.hotkey)),
            },
        ];
        if !ready {
            opts.push(PollOption {
                label: "Download voice model".to_string(),
                hint: Some(format!(
                    "{} · ~{} MB",
                    cfg.voice.model.display_name(),
                    cfg.voice.model.approx_mb() + if voice::is_engine_installed() { 0 } else { 5 }
                )),
            });
        } else if has_cache {
            opts.push(PollOption {
                label: "Clear voice cache".to_string(),
                hint: Some(format!(
                    "{} installed · {} MB",
                    cfg.voice.model.display_name(),
                    cfg.voice.model.approx_mb()
                )),
            });
        }
        opts.push(PollOption {
            label: "Back".to_string(),
            hint: None,
        });

        let back_idx = opts.len() - 1;
        match ui
            .ask_menu_backable("Voice dictation".to_string(), opts, cursor)
            .await?
        {
            None => return Ok(changed),
            Some(PollAnswer::Selected(0, _)) => {
                cursor = 0;
                if pick_voice_language_interactive(ui, cfg).await? {
                    changed = true;
                }
            }
            Some(PollAnswer::Selected(1, _)) => {
                cursor = 1;
                if pick_voice_hotkey_interactive(ui, cfg).await? {
                    changed = true;
                }
            }
            Some(PollAnswer::Selected(2, _)) if back_idx == 3 => {
                cursor = 2;
                if !ready {
                    let ok = ui.download_voice_model_overlay(cfg.voice.model).await?;
                    if ok {
                        ui.set_mood(MascotMood::Success);
                    }
                } else {
                    let _ = voice::clear_cached_models();
                    ui.push_note(StepKind::Run, StepStatus::Done, "cleared voice cache");
                }
            }
            _ => return Ok(changed),
        }
    }
}

async fn pick_voice_hotkey_interactive(ui: &mut KikoUi, cfg: &mut Config) -> UiResult<bool> {
    let mut opts: Vec<PollOption> = PRESET_VOICE_HOTKEYS
        .iter()
        .map(|&(spec, label)| {
            let active = if spec.eq_ignore_ascii_case(&cfg.voice.hotkey) {
                Some("active".to_string())
            } else {
                None
            };
            PollOption {
                label: label.to_string(),
                hint: active,
            }
        })
        .collect();
    opts.push(PollOption {
        label: "Press custom key...".to_string(),
        hint: Some("Ctrl+<key>, Alt+<key>, or F1-F12".to_string()),
    });

    let initial = PRESET_VOICE_HOTKEYS
        .iter()
        .position(|&(s, _)| s.eq_ignore_ascii_case(&cfg.voice.hotkey))
        .unwrap_or(0);

    match ui
        .ask_menu_backable("Voice hotkey".to_string(), opts, initial)
        .await?
    {
        Some(PollAnswer::Selected(idx, _)) if idx < PRESET_VOICE_HOTKEYS.len() => {
            cfg.voice.hotkey = PRESET_VOICE_HOTKEYS[idx].0.to_string();
            ui.set_voice_config(cfg.voice.clone());
            ui.set_mood(MascotMood::Success);
            Ok(true)
        }
        Some(PollAnswer::Selected(_, _)) => {
            if let Some(spec) = ui.capture_hotkey_overlay().await? {
                cfg.voice.hotkey = spec;
                ui.set_voice_config(cfg.voice.clone());
                ui.set_mood(MascotMood::Success);
                return Ok(true);
            }
            Ok(false)
        }
        _ => Ok(false),
    }
}

