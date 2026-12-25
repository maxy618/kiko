use super::settings::{change_provider_interactive, change_search_interactive, pick_model_interactive};
use super::{KikoUi, UiResult};
use crate::config::{Config, ProviderKind};
use crate::sysprobe::SystemProfile;

pub async fn run_setup_wizard(profile: &SystemProfile) -> UiResult<Config> {
    let mut cfg = Config::empty(ProviderKind::OpenRouter, String::new());

    let mut ui = KikoUi::new_anchored(
        profile.short_distro(),
        "setup".to_string(),
        true,
        cfg.ui.theme,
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
