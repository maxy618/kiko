use super::settings::{change_provider_interactive, change_search_interactive, pick_model_interactive};
use super::{KikoUi, UiResult};
use crate::config::{Config, ProviderKind, SearchConfig, UiConfig};
use crate::sysprobe::SystemProfile;

pub async fn run_setup_wizard(profile: &SystemProfile) -> UiResult<Config> {
    let mut cfg = Config {
        provider: ProviderKind::OpenRouter,
        model: String::new(),
        api_key: None,
        base_url: None,
        custom_models: Vec::new(),
        search: SearchConfig::default(),
        ui: UiConfig::default(),
    };

    let mut ui = KikoUi::new_anchored(
        profile.short_distro(),
        "setup".to_string(),
        true,
        None,
        Some("setup".to_string()),
    )?;

    // 1. Provider + API key
    change_provider_interactive(&mut ui, &mut cfg).await?;

    // 2. Immediately fetch LIVE models from provider API — user explicitly chooses (no hardcoded default!)
    while cfg.model.trim().is_empty() {
        pick_model_interactive(&mut ui, &mut cfg).await?;
    }

    // 3. Web search backend
    change_search_interactive(&mut ui, &mut cfg).await?;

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
