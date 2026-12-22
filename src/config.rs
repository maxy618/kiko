use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::env;
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    Google,
    OpenRouter,
    Groq,
    OpenAi,
    Anthropic,
    DeepSeek,
    Mistral,
    Xai,
    Cerebras,
    Together,
    Ollama,
    LmStudio,
    Custom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiStyle {
    OpenAiCompat,
    GeminiNative,
    AnthropicNative,
}

#[derive(Debug, Clone)]
pub struct ProviderPreset {
    pub kind: ProviderKind,
    pub display_name: &'static str,
    pub short_desc: &'static str,
    pub api_style: ApiStyle,
    pub default_base_url: &'static str,
    pub default_models: &'static [&'static str],
    pub env_var: &'static str,
    pub needs_key: bool,
    pub key_hint: &'static str,
}

pub const PROVIDER_PRESETS: &[ProviderPreset] = &[
    ProviderPreset {
        kind: ProviderKind::Google,
        display_name: "Google Gemini",
        short_desc: "free tier in AI Studio · fast & native tools",
        api_style: ApiStyle::GeminiNative,
        default_base_url: "https://generativelanguage.googleapis.com/v1beta",
        default_models: &["gemini-2.5-flash", "gemini-2.5-pro", "gemini-2.5-flash-lite"],
        env_var: "GEMINI_API_KEY",
        needs_key: true,
        key_hint: "aistudio.google.com/apikey",
    },
    ProviderPreset {
        kind: ProviderKind::OpenRouter,
        display_name: "OpenRouter",
        short_desc: "one key for all models · optional :online search",
        api_style: ApiStyle::OpenAiCompat,
        default_base_url: "https://openrouter.ai/api/v1",
        default_models: &[
            "nvidia/nemotron-3.5-super-vl:free",
            "google/gemini-2.5-flash",
            "anthropic/claude-sonnet-4",
            "openai/gpt-4.1-mini",
        ],
        env_var: "OPENROUTER_API_KEY",
        needs_key: true,
        key_hint: "openrouter.ai/keys",
    },
    ProviderPreset {
        kind: ProviderKind::Groq,
        display_name: "Groq",
        short_desc: "fast inference for terminal use",
        api_style: ApiStyle::OpenAiCompat,
        default_base_url: "https://api.groq.com/openai/v1",
        default_models: &[
            "llama-3.3-70b-versatile",
            "qwen/qwen3-32b",
            "meta-llama/llama-4-scout-17b-16e-instruct",
        ],
        env_var: "GROQ_API_KEY",
        needs_key: true,
        key_hint: "console.groq.com/keys",
    },
    ProviderPreset {
        kind: ProviderKind::OpenAi,
        display_name: "OpenAI",
        short_desc: "GPT-4.1 / o4-mini standard API",
        api_style: ApiStyle::OpenAiCompat,
        default_base_url: "https://api.openai.com/v1",
        default_models: &["gpt-4.1-mini", "gpt-4.1", "o4-mini"],
        env_var: "OPENAI_API_KEY",
        needs_key: true,
        key_hint: "platform.openai.com/api-keys",
    },
    ProviderPreset {
        kind: ProviderKind::Anthropic,
        display_name: "Anthropic",
        short_desc: "Claude · best-in-class Linux & tool reasoning",
        api_style: ApiStyle::AnthropicNative,
        default_base_url: "https://api.anthropic.com/v1",
        default_models: &["claude-sonnet-4-20250514", "claude-3-5-haiku-latest"],
        env_var: "ANTHROPIC_API_KEY",
        needs_key: true,
        key_hint: "console.anthropic.com/settings/keys",
    },
    ProviderPreset {
        kind: ProviderKind::DeepSeek,
        display_name: "DeepSeek",
        short_desc: "very cheap & strong reasoning",
        api_style: ApiStyle::OpenAiCompat,
        default_base_url: "https://api.deepseek.com/v1",
        default_models: &["deepseek-chat", "deepseek-reasoner"],
        env_var: "DEEPSEEK_API_KEY",
        needs_key: true,
        key_hint: "platform.deepseek.com/api_keys",
    },
    ProviderPreset {
        kind: ProviderKind::Mistral,
        display_name: "Mistral",
        short_desc: "fast European models + free experiment tier",
        api_style: ApiStyle::OpenAiCompat,
        default_base_url: "https://api.mistral.ai/v1",
        default_models: &["mistral-small-latest", "mistral-large-latest"],
        env_var: "MISTRAL_API_KEY",
        needs_key: true,
        key_hint: "console.mistral.ai/api-keys",
    },
    ProviderPreset {
        kind: ProviderKind::Xai,
        display_name: "xAI (Grok)",
        short_desc: "Grok models via OpenAI-compatible API",
        api_style: ApiStyle::OpenAiCompat,
        default_base_url: "https://api.x.ai/v1",
        default_models: &["grok-3-mini", "grok-3"],
        env_var: "XAI_API_KEY",
        needs_key: true,
        key_hint: "console.x.ai",
    },
    ProviderPreset {
        kind: ProviderKind::Cerebras,
        display_name: "Cerebras",
        short_desc: "fast wafer-scale open models",
        api_style: ApiStyle::OpenAiCompat,
        default_base_url: "https://api.cerebras.ai/v1",
        default_models: &["llama-3.3-70b", "qwen-3-32b"],
        env_var: "CEREBRAS_API_KEY",
        needs_key: true,
        key_hint: "cloud.cerebras.ai",
    },
    ProviderPreset {
        kind: ProviderKind::Together,
        display_name: "Together AI",
        short_desc: "open-weight models at scale",
        api_style: ApiStyle::OpenAiCompat,
        default_base_url: "https://api.together.xyz/v1",
        default_models: &[
            "meta-llama/Llama-3.3-70B-Instruct-Turbo",
            "Qwen/Qwen2.5-72B-Instruct-Turbo",
        ],
        env_var: "TOGETHER_API_KEY",
        needs_key: true,
        key_hint: "api.together.ai/settings/api-keys",
    },
    ProviderPreset {
        kind: ProviderKind::Ollama,
        display_name: "Ollama (Local)",
        short_desc: "100% local & private · no API key needed",
        api_style: ApiStyle::OpenAiCompat,
        default_base_url: "http://localhost:11434/v1",
        default_models: &["qwen2.5:7b", "llama3.2:latest", "qwen3:8b"],
        env_var: "OLLAMA_API_KEY",
        needs_key: false,
        key_hint: "local server (ollama serve)",
    },
    ProviderPreset {
        kind: ProviderKind::LmStudio,
        display_name: "LM Studio (Local)",
        short_desc: "local OpenAI-compatible server on :1234",
        api_style: ApiStyle::OpenAiCompat,
        default_base_url: "http://localhost:1234/v1",
        default_models: &["local-model"],
        env_var: "LMSTUDIO_API_KEY",
        needs_key: false,
        key_hint: "local server (LM Studio)",
    },
    ProviderPreset {
        kind: ProviderKind::Custom,
        display_name: "Custom OpenAI-Compatible",
        short_desc: "any custom base URL + model + optional key",
        api_style: ApiStyle::OpenAiCompat,
        default_base_url: "http://localhost:8000/v1",
        default_models: &["default"],
        env_var: "KIKO_API_KEY",
        needs_key: false,
        key_hint: "any OpenAI /v1 endpoint",
    },
];

impl ProviderKind {
    pub fn preset(self) -> &'static ProviderPreset {
        PROVIDER_PRESETS
            .iter()
            .find(|p| p.kind == self)
            .unwrap_or(&PROVIDER_PRESETS[0])
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SearchProviderKind {
    #[default]
    Builtin,
    Tavily,
    Brave,
    Searxng,
}

impl SearchProviderKind {
    pub fn display_name(self) -> &'static str {
        match self {
            SearchProviderKind::Builtin => "Built-in (DuckDuckGo + Flathub + ArchWiki)",
            SearchProviderKind::Tavily => "Tavily Search API",
            SearchProviderKind::Brave => "Brave Search API",
            SearchProviderKind::Searxng => "Self-hosted SearXNG",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchConfig {
    #[serde(default)]
    pub provider: SearchProviderKind,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub searxng_url: Option<String>,
    #[serde(default)]
    pub use_provider_native_search: bool,
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            provider: SearchProviderKind::Builtin,
            api_key: None,
            searxng_url: None,
            use_provider_native_search: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiConfig {
    #[serde(default = "default_true")]
    pub show_mascot: bool,
    #[serde(default = "default_mascot_style")]
    pub mascot_style: String,
}

fn default_true() -> bool {
    true
}

fn default_mascot_style() -> String {
    "tux".to_string()
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            show_mascot: true,
            mascot_style: default_mascot_style(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomModel {
    pub name: String,
    pub id: String,
    #[serde(default)]
    pub provider: Option<ProviderKind>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningEffort {
    #[default]
    Default,
    Off,
    Low,
    Medium,
    High,
    Max,
}

impl ReasoningEffort {
    pub const ALL: &'static [ReasoningEffort] = &[
        ReasoningEffort::Default,
        ReasoningEffort::Off,
        ReasoningEffort::Low,
        ReasoningEffort::Medium,
        ReasoningEffort::High,
        ReasoningEffort::Max,
    ];

    pub fn display_name(self) -> &'static str {
        match self {
            ReasoningEffort::Default => "default",
            ReasoningEffort::Off => "off",
            ReasoningEffort::Low => "low",
            ReasoningEffort::Medium => "medium",
            ReasoningEffort::High => "high",
            ReasoningEffort::Max => "max",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            ReasoningEffort::Default => "provider decides",
            ReasoningEffort::Off => "disable thinking",
            ReasoningEffort::Low => "fast · light reasoning",
            ReasoningEffort::Medium => "balanced depth",
            ReasoningEffort::High => "deep reasoning",
            ReasoningEffort::Max => "maximum reasoning budget",
        }
    }

    pub fn from_cli_str(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "default" | "auto" => Some(ReasoningEffort::Default),
            "off" | "none" | "disabled" => Some(ReasoningEffort::Off),
            "low" | "minimal" => Some(ReasoningEffort::Low),
            "medium" | "med" => Some(ReasoningEffort::Medium),
            "high" => Some(ReasoningEffort::High),
            "max" | "xhigh" => Some(ReasoningEffort::Max),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub provider: ProviderKind,
    pub model: String,
    #[serde(default)]
    pub reasoning_effort: ReasoningEffort,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub custom_models: Vec<CustomModel>,
    #[serde(default)]
    pub search: SearchConfig,
    #[serde(default)]
    pub ui: UiConfig,
}

impl Config {
    pub fn config_path() -> Result<PathBuf> {
        let base = dirs::config_dir().context("Could not resolve XDG config directory")?;
        Ok(base.join("kiko").join("config.toml"))
    }

    pub fn load() -> Result<Option<Self>> {
        let path = Self::config_path()?;
        if !path.is_file() {
            return Ok(None);
        }
        let raw = fs::read_to_string(&path)
            .with_context(|| format!("Failed reading config at {}", path.display()))?;
        let cfg: Config = toml::from_str(&raw)
            .with_context(|| format!("Invalid TOML in {}", path.display()))?;
        Ok(Some(cfg))
    }

    pub fn save(&self) -> Result<PathBuf> {
        let path = Self::config_path()?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("Failed creating {}", parent.display()))?;
        }
        let content = toml::to_string_pretty(self).context("Failed serializing config")?;
        fs::write(&path, content)
            .with_context(|| format!("Failed writing config to {}", path.display()))?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
        }

        Ok(path)
    }

    pub fn effective_base_url(&self) -> String {
        self.base_url
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.provider.preset().default_base_url)
            .trim_end_matches('/')
            .to_string()
    }

    pub fn effective_api_key(&self) -> Option<String> {
        if let Ok(global_key) = env::var("KIKO_API_KEY") {
            let trimmed = global_key.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        if let Some(key) = &self.api_key {
            let trimmed = key.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        let env_name = self.provider.preset().env_var;
        if let Ok(val) = env::var(env_name) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        None
    }

    pub fn add_custom_model(&mut self, name: String, id: String, provider: ProviderKind) {
        let clean_id = id.trim().to_string();
        if clean_id.is_empty() {
            return;
        }
        let clean_name = if name.trim().is_empty() {
            clean_id.clone()
        } else {
            name.trim().to_string()
        };
        self.custom_models
            .retain(|m| !(m.id == clean_id && m.provider.unwrap_or(provider) == provider));
        self.custom_models.insert(
            0,
            CustomModel {
                name: clean_name,
                id: clean_id,
                provider: Some(provider),
            },
        );
    }

    pub fn masked_key(&self) -> String {
        match self.effective_api_key() {
            None => "(none)".to_string(),
            Some(k) if k.len() <= 8 => "••••••••".to_string(),
            Some(k) => format!("{}••••{}", &k[..4], &k[k.len() - 4..]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_roundtrip_toml() {
        let cfg = Config {
            provider: ProviderKind::Groq,
            model: "llama-3.3-70b-versatile".into(),
            reasoning_effort: ReasoningEffort::Medium,
            api_key: Some("gsk_test1234567890".into()),
            base_url: None,
            custom_models: vec![],
            search: SearchConfig {
                provider: SearchProviderKind::Builtin,
                api_key: None,
                searxng_url: None,
                use_provider_native_search: true,
            },
            ui: UiConfig::default(),
        };
        let encoded = toml::to_string_pretty(&cfg).unwrap();
        let decoded: Config = toml::from_str(&encoded).unwrap();
        assert_eq!(decoded.provider, ProviderKind::Groq);
        assert_eq!(decoded.model, "llama-3.3-70b-versatile");
        assert_eq!(decoded.reasoning_effort, ReasoningEffort::Medium);
        assert!(decoded.ui.show_mascot);
        assert!(decoded.search.use_provider_native_search);
        assert_eq!(decoded.masked_key(), "gsk_••••7890");
    }

    #[test]
    fn reasoning_effort_defaults_when_absent_from_old_toml() {
        let legacy = "provider = \"open_router\"\nmodel = \"test/model\"\n";
        let decoded: Config = toml::from_str(legacy).unwrap();
        assert_eq!(decoded.reasoning_effort, ReasoningEffort::Default);
        assert_eq!(ReasoningEffort::from_cli_str("xhigh"), Some(ReasoningEffort::Max));
        assert_eq!(ReasoningEffort::from_cli_str("none"), Some(ReasoningEffort::Off));
        assert_eq!(ReasoningEffort::from_cli_str("invalid"), None);
    }

    #[test]
    fn custom_models_deduplicate_and_roundtrip() {
        let mut cfg = Config {
            provider: ProviderKind::OpenRouter,
            model: "google/gemini-3.8-flash".into(),
            reasoning_effort: ReasoningEffort::Default,
            api_key: None,
            base_url: None,
            custom_models: vec![],
            search: SearchConfig::default(),
            ui: UiConfig::default(),
        };
        cfg.add_custom_model("Fast Claude".into(), "anthropic/claude-haiku-4.5".into(), ProviderKind::OpenRouter);
        cfg.add_custom_model("My Haiku".into(), "anthropic/claude-haiku-4.5".into(), ProviderKind::OpenRouter);
        assert_eq!(cfg.custom_models.len(), 1);
        assert_eq!(cfg.custom_models[0].name, "My Haiku");
        let encoded = toml::to_string_pretty(&cfg).unwrap();
        let decoded: Config = toml::from_str(&encoded).unwrap();
        assert_eq!(decoded.custom_models.len(), 1);
        assert_eq!(decoded.custom_models[0].id, "anthropic/claude-haiku-4.5");
    }

    #[test]
    fn all_presets_have_models() {
        for p in PROVIDER_PRESETS {
            assert!(!p.default_models.is_empty(), "{} missing models", p.display_name);
            assert!(!p.default_base_url.is_empty());
        }
    }
}
