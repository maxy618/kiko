use super::settings::{change_provider_interactive, change_search_interactive, pick_model_interactive};
use super::{KikoUi, UiResult};
use crate::config::{
    AgentMode, AgentProfile, AssistantDepth, CoderSubMode, Config, ProviderKind, ReasoningEffort,
    SearchConfig, UiConfig, VoiceConfig,
};
use crate::sysprobe::SystemProfile;

pub async fn run_setup_wizard(profile: &SystemProfile) -> UiResult<Config> {
    let mut cfg = Config {
        provider: ProviderKind::OpenRouter,
        model: String::new(),
        profile: AgentProfile::Assistant,
        assistant_depth: AssistantDepth::Auto,
        coder_mode: CoderSubMode::Normal,
        mode: AgentMode::Auto,
        always_search: true,
        auto_check_updates: true,
        reasoning_effort: ReasoningEffort::Default,
        api_key: None,
        base_url: None,
        custom_models: Vec::new(),
        mcp_servers: Vec::new(),
        search: SearchConfig::default(),
        voice: VoiceConfig::default(),
        ui: UiConfig::default(),
        effort_cache_model: None,
        supported_efforts: Vec::new(),
        context_window_cache: None,
    };

    let mut ui = KikoUi::new_anchored(
        profile.short_distro(),
        "setup".to_string(),
        true,
        None,
        Some("setup".to_string()),
    )?;

    // Step-based wizard so pressing Esc steps cleanly back to the previous screen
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
            _ => {
                if change_search_interactive(&mut ui, &mut cfg).await? {
                    break;
                } else {
                    step = 1;
                }
            }
        }
    }

    match cfg.save() {
        Ok(path) => {
            ui.finish_with_summary(
                &format!(
                    "Saved {} · {} -> {}",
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

    Ok(cfg)
}
