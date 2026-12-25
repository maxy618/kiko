use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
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
        env_var: "GEMINI_API_KEY",
        needs_key: true,
        key_hint: "aistudio.google.com/apikey",
    },
    ProviderPreset {
        kind: ProviderKind::OpenRouter,
        display_name: "OpenRouter",
        short_desc: "one key for many models · built-in or native search",
        api_style: ApiStyle::OpenAiCompat,
        default_base_url: "https://openrouter.ai/api/v1",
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
        env_var: "GROQ_API_KEY",
        needs_key: true,
        key_hint: "console.groq.com/keys",
    },
    ProviderPreset {
        kind: ProviderKind::OpenAi,
        display_name: "OpenAI",
        short_desc: "GPT and o-series standard API",
        api_style: ApiStyle::OpenAiCompat,
        default_base_url: "https://api.openai.com/v1",
        env_var: "OPENAI_API_KEY",
        needs_key: true,
        key_hint: "platform.openai.com/api-keys",
    },
    ProviderPreset {
        kind: ProviderKind::Anthropic,
        display_name: "Anthropic",
        short_desc: "Claude · strong coding & tool use",
        api_style: ApiStyle::AnthropicNative,
        default_base_url: "https://api.anthropic.com/v1",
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

    pub fn from_cli_str(s: &str) -> Option<Self> {
        let low = s.trim().to_ascii_lowercase();
        match low.as_str() {
            "google" | "gemini" => Some(Self::Google),
            "openrouter" | "open_router" => Some(Self::OpenRouter),
            "groq" => Some(Self::Groq),
            "openai" | "open_ai" => Some(Self::OpenAi),
            "anthropic" | "claude" => Some(Self::Anthropic),
            "deepseek" | "deep_seek" => Some(Self::DeepSeek),
            "mistral" => Some(Self::Mistral),
            "xai" | "grok" => Some(Self::Xai),
            "cerebras" => Some(Self::Cerebras),
            "together" => Some(Self::Together),
            "ollama" => Some(Self::Ollama),
            "lmstudio" | "lm_studio" => Some(Self::LmStudio),
            "custom" => Some(Self::Custom),
            _ => None,
        }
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
            SearchProviderKind::Builtin => "Built-in (DuckDuckGo, Context7, GitHub, ArchWiki)",
            SearchProviderKind::Tavily => "Tavily Search API",
            SearchProviderKind::Brave => "Brave Search API",
            SearchProviderKind::Searxng => "Self-hosted SearXNG",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub provider: SearchProviderKind,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub context7_api_key: Option<String>,
    #[serde(default)]
    pub searxng_url: Option<String>,
    #[serde(default)]
    pub use_provider_native_search: bool,
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            provider: SearchProviderKind::Builtin,
            api_key: None,
            context7_api_key: None,
            searxng_url: None,
            use_provider_native_search: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemePalette {
    pub bg: (u8, u8, u8),
    pub surface_card: (u8, u8, u8),
    pub surface_trace: (u8, u8, u8),
    pub surface_active: (u8, u8, u8),
    pub surface_keycap: (u8, u8, u8),
    pub face_bg: (u8, u8, u8),
    pub border: (u8, u8, u8),
    pub divider: (u8, u8, u8),
    pub text_bright: (u8, u8, u8),
    pub text_main: (u8, u8, u8),
    pub text_muted: (u8, u8, u8),
    pub text_dim: (u8, u8, u8),
    pub ink_dark: (u8, u8, u8),
    pub accent: (u8, u8, u8),
    pub accent_soft: (u8, u8, u8),
    pub secondary: (u8, u8, u8),
    pub green: (u8, u8, u8),
    pub amber: (u8, u8, u8),
    pub red: (u8, u8, u8),
    pub star_hi: (u8, u8, u8),
    pub star_mid: (u8, u8, u8),
    pub star_lo: (u8, u8, u8),
    pub diff_add_bg: (u8, u8, u8),
    pub diff_del_bg: (u8, u8, u8),
}

const fn mix_rgb(base: (u8, u8, u8), tint: (u8, u8, u8), tint_pct: u16) -> (u8, u8, u8) {
    let inv = 100 - tint_pct;
    (
        ((base.0 as u16 * inv + tint.0 as u16 * tint_pct) / 100) as u8,
        ((base.1 as u16 * inv + tint.1 as u16 * tint_pct) / 100) as u8,
        ((base.2 as u16 * inv + tint.2 as u16 * tint_pct) / 100) as u8,
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum UiTheme {
    #[default]
    #[serde(alias = "violet")]
    TokyoNight,
    #[serde(alias = "catppuccin_mocha")]
    Catppuccin,
    Dracula,
    #[serde(alias = "amber")]
    Monokai,
    AyuDark,
    #[serde(alias = "mono")]
    Darcula,
    Gruvbox,
    #[serde(alias = "cyan")]
    Nord,
    #[serde(alias = "rose")]
    RosePine,
    #[serde(alias = "emerald")]
    OneDark,
}

impl UiTheme {
    pub const ALL: &'static [UiTheme] = &[
        UiTheme::TokyoNight,
        UiTheme::Catppuccin,
        UiTheme::Dracula,
        UiTheme::Monokai,
        UiTheme::AyuDark,
        UiTheme::Darcula,
        UiTheme::Gruvbox,
        UiTheme::Nord,
        UiTheme::RosePine,
        UiTheme::OneDark,
    ];

    pub fn display_name(self) -> &'static str {
        match self {
            UiTheme::TokyoNight => "tokyo-night",
            UiTheme::Catppuccin => "catppuccin",
            UiTheme::Dracula => "dracula",
            UiTheme::Monokai => "monokai",
            UiTheme::AyuDark => "ayu-dark",
            UiTheme::Darcula => "darcula",
            UiTheme::Gruvbox => "gruvbox",
            UiTheme::Nord => "nord",
            UiTheme::RosePine => "rose-pine",
            UiTheme::OneDark => "one-dark",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            UiTheme::TokyoNight => "deep indigo canvas, electric blue & violet",
            UiTheme::Catppuccin => "mocha pastel mauve, lavender & teal",
            UiTheme::Dracula => "classic dark purple, pink & cyan",
            UiTheme::Monokai => "warm charcoal, vibrant magenta, lime & gold",
            UiTheme::AyuDark => "deep obsidian, warm amber & sky cyan",
            UiTheme::Darcula => "JetBrains charcoal, burnt orange & steel blue",
            UiTheme::Gruvbox => "retro warm dark, orange, olive & mustard",
            UiTheme::Nord => "arctic frost slate, glacier cyan & aurora",
            UiTheme::RosePine => "muted plum twilight, rose, gold & foam",
            UiTheme::OneDark => "Atom slate dark, crisp blue, purple & sage",
        }
    }

    pub fn next(self) -> Self {
        let idx = Self::ALL.iter().position(|&t| t == self).unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }

    pub fn from_cli_str(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().replace('_', "-").as_str() {
            "tokyo-night" | "tokyonight" | "tokyo" | "violet" | "purple" | "lavender" => {
                Some(UiTheme::TokyoNight)
            }
            "catppuccin" | "catppuccin-mocha" | "mocha" => Some(UiTheme::Catppuccin),
            "dracula" => Some(UiTheme::Dracula),
            "monokai" | "amber" | "gold" | "orange" | "yellow" => Some(UiTheme::Monokai),
            "ayu-dark" | "ayudark" | "ayu" => Some(UiTheme::AyuDark),
            "darcula" | "jetbrains" | "mono" | "slate" | "gray" | "grey" | "silver" => {
                Some(UiTheme::Darcula)
            }
            "gruvbox" | "gruvbox-dark" => Some(UiTheme::Gruvbox),
            "nord" | "cyan" | "blue" | "sky" => Some(UiTheme::Nord),
            "rose-pine" | "rosepine" | "rose" | "pink" | "coral" => Some(UiTheme::RosePine),
            "one-dark" | "onedark" | "atom" | "emerald" | "green" | "teal" | "mint" => {
                Some(UiTheme::OneDark)
            }
            _ => None,
        }
    }

    /// Complete authentic developer color scheme palette.
    pub fn theme_palette(self) -> ThemePalette {
        let (
            bg,
            surface_card,
            surface_trace,
            surface_active,
            surface_keycap,
            face_bg,
            border,
            divider,
            text_bright,
            text_main,
            text_muted,
            text_dim,
            ink_dark,
            accent,
            accent_soft,
            secondary,
            green,
            amber,
            red,
        ) = match self {
            UiTheme::TokyoNight => (
                (0x1a, 0x1b, 0x26),
                (0x24, 0x28, 0x3b),
                (0x16, 0x16, 0x1e),
                (0x2f, 0x35, 0x49),
                (0x29, 0x2e, 0x42),
                (0x15, 0x16, 0x1e),
                (0x3b, 0x42, 0x61),
                (0x29, 0x2e, 0x42),
                (0xc0, 0xca, 0xf5),
                (0xa9, 0xb1, 0xd6),
                (0x78, 0x7c, 0x99),
                (0x56, 0x5f, 0x89),
                (0x15, 0x16, 0x1e),
                (0xbb, 0x9a, 0xf7),
                (0x7a, 0xa2, 0xf7),
                (0x7d, 0xcf, 0xff),
                (0x9e, 0xce, 0x6a),
                (0xe0, 0xaf, 0x68),
                (0xf7, 0x76, 0x8e),
            ),
            UiTheme::Catppuccin => (
                (0x1e, 0x1e, 0x2e),
                (0x31, 0x32, 0x44),
                (0x18, 0x18, 0x25),
                (0x45, 0x47, 0x5a),
                (0x31, 0x32, 0x44),
                (0x11, 0x11, 0x1b),
                (0x45, 0x47, 0x5a),
                (0x31, 0x32, 0x44),
                (0xcd, 0xd6, 0xf4),
                (0xba, 0xc2, 0xde),
                (0x93, 0x99, 0xb2),
                (0x6c, 0x70, 0x86),
                (0x11, 0x11, 0x1b),
                (0xcb, 0xa6, 0xf7),
                (0xb4, 0xbe, 0xfe),
                (0x89, 0xb4, 0xfa),
                (0xa6, 0xe3, 0xa1),
                (0xf9, 0xe2, 0xaf),
                (0xf3, 0x8b, 0xa8),
            ),
            UiTheme::Dracula => (
                (0x28, 0x2a, 0x36),
                (0x34, 0x37, 0x46),
                (0x21, 0x22, 0x2c),
                (0x44, 0x47, 0x5a),
                (0x38, 0x3a, 0x59),
                (0x19, 0x1a, 0x21),
                (0x44, 0x47, 0x5a),
                (0x38, 0x3a, 0x59),
                (0xf8, 0xf8, 0xf2),
                (0xe2, 0xe2, 0xdc),
                (0x9f, 0xa4, 0xc4),
                (0x62, 0x72, 0xa4),
                (0x19, 0x1a, 0x21),
                (0xbd, 0x93, 0xf9),
                (0xff, 0x79, 0xc6),
                (0x8b, 0xe9, 0xfd),
                (0x50, 0xfa, 0x7b),
                (0xff, 0xb8, 0x6c),
                (0xff, 0x55, 0x55),
            ),
            UiTheme::Monokai => (
                (0x27, 0x28, 0x22),
                (0x34, 0x35, 0x2d),
                (0x1e, 0x1f, 0x1c),
                (0x49, 0x48, 0x3e),
                (0x3b, 0x3c, 0x32),
                (0x1b, 0x1c, 0x17),
                (0x49, 0x48, 0x3e),
                (0x3e, 0x3d, 0x32),
                (0xf8, 0xf8, 0xf2),
                (0xe6, 0xe6, 0xde),
                (0xa5, 0x9f, 0x85),
                (0x75, 0x71, 0x5e),
                (0x1b, 0x1c, 0x17),
                (0xf9, 0x26, 0x72),
                (0xae, 0x81, 0xff),
                (0x66, 0xd9, 0xef),
                (0xa6, 0xe2, 0x2e),
                (0xfd, 0x97, 0x1f),
                (0xf9, 0x26, 0x72),
            ),
            UiTheme::AyuDark => (
                (0x0f, 0x14, 0x19),
                (0x15, 0x1a, 0x21),
                (0x0b, 0x0e, 0x14),
                (0x1f, 0x24, 0x30),
                (0x19, 0x1e, 0x26),
                (0x0a, 0x0d, 0x12),
                (0x25, 0x33, 0x40),
                (0x1b, 0x22, 0x2c),
                (0xe6, 0xe1, 0xcf),
                (0xbf, 0xcc, 0xdc),
                (0x73, 0x86, 0x99),
                (0x4d, 0x5a, 0x68),
                (0x0b, 0x0e, 0x14),
                (0xff, 0xcc, 0x66),
                (0xdf, 0xbf, 0xff),
                (0x73, 0xd0, 0xff),
                (0xba, 0xe6, 0x7e),
                (0xff, 0x8f, 0x40),
                (0xf0, 0x71, 0x78),
            ),
            UiTheme::Darcula => (
                (0x2b, 0x2b, 0x2b),
                (0x31, 0x33, 0x35),
                (0x23, 0x25, 0x25),
                (0x3c, 0x3f, 0x41),
                (0x39, 0x3c, 0x3e),
                (0x1e, 0x1f, 0x1f),
                (0x4e, 0x52, 0x54),
                (0x3c, 0x3f, 0x41),
                (0xdc, 0xe3, 0xeb),
                (0xa9, 0xb7, 0xc6),
                (0x88, 0x93, 0x9e),
                (0x6a, 0x73, 0x7d),
                (0x1e, 0x1f, 0x1f),
                (0xcc, 0x78, 0x32),
                (0x98, 0x76, 0xaa),
                (0x68, 0x97, 0xbb),
                (0x6a, 0x87, 0x59),
                (0xff, 0xc6, 0x6d),
                (0xff, 0x6b, 0x68),
            ),
            UiTheme::Gruvbox => (
                (0x28, 0x28, 0x28),
                (0x32, 0x30, 0x2f),
                (0x1d, 0x20, 0x21),
                (0x3c, 0x38, 0x36),
                (0x3c, 0x38, 0x36),
                (0x1d, 0x20, 0x21),
                (0x50, 0x49, 0x45),
                (0x3c, 0x38, 0x36),
                (0xfb, 0xf1, 0xc7),
                (0xeb, 0xdb, 0xb2),
                (0xbd, 0xae, 0x93),
                (0x92, 0x83, 0x74),
                (0x1d, 0x20, 0x21),
                (0xfe, 0x80, 0x19),
                (0xd3, 0x86, 0x9b),
                (0x83, 0xa5, 0x98),
                (0xb8, 0xbb, 0x26),
                (0xfa, 0xbd, 0x2f),
                (0xfb, 0x49, 0x34),
            ),
            UiTheme::Nord => (
                (0x2e, 0x34, 0x40),
                (0x3b, 0x42, 0x52),
                (0x27, 0x2c, 0x36),
                (0x43, 0x4c, 0x5e),
                (0x3b, 0x42, 0x52),
                (0x24, 0x29, 0x33),
                (0x4c, 0x56, 0x6a),
                (0x3b, 0x42, 0x52),
                (0xec, 0xef, 0xf4),
                (0xd8, 0xde, 0xe9),
                (0x9a, 0xa5, 0xb8),
                (0x6b, 0x77, 0x8d),
                (0x24, 0x29, 0x33),
                (0x88, 0xc0, 0xd0),
                (0xb4, 0x8e, 0xad),
                (0x81, 0xa1, 0xc1),
                (0xa3, 0xbe, 0x8c),
                (0xeb, 0xcb, 0x8b),
                (0xbf, 0x61, 0x6a),
            ),
            UiTheme::RosePine => (
                (0x19, 0x17, 0x24),
                (0x1f, 0x1d, 0x2e),
                (0x14, 0x12, 0x1d),
                (0x26, 0x23, 0x3a),
                (0x26, 0x23, 0x3a),
                (0x11, 0x0f, 0x1a),
                (0x40, 0x3d, 0x52),
                (0x26, 0x23, 0x3a),
                (0xe0, 0xde, 0xf4),
                (0xcd, 0xc8, 0xe8),
                (0x90, 0x8c, 0xaa),
                (0x6e, 0x6a, 0x86),
                (0x11, 0x0f, 0x1a),
                (0xc4, 0xa7, 0xe7),
                (0xeb, 0xbc, 0xba),
                (0x9c, 0xcf, 0xd8),
                (0x9c, 0xcf, 0xd8),
                (0xf6, 0xc1, 0x77),
                (0xeb, 0x6f, 0x92),
            ),
            UiTheme::OneDark => (
                (0x28, 0x2c, 0x34),
                (0x2f, 0x34, 0x3f),
                (0x21, 0x25, 0x2b),
                (0x3e, 0x44, 0x51),
                (0x33, 0x38, 0x42),
                (0x1d, 0x20, 0x26),
                (0x4b, 0x52, 0x63),
                (0x3b, 0x40, 0x48),
                (0xe6, 0xed, 0xf3),
                (0xab, 0xb2, 0xbf),
                (0x82, 0x89, 0x97),
                (0x5c, 0x63, 0x70),
                (0x1d, 0x20, 0x26),
                (0x61, 0xaf, 0xef),
                (0xc6, 0x78, 0xdd),
                (0x56, 0xb6, 0xc2),
                (0x98, 0xc3, 0x79),
                (0xe5, 0xc0, 0x7b),
                (0xe0, 0x6c, 0x75),
            ),
        };
        ThemePalette {
            bg,
            surface_card,
            surface_trace,
            surface_active,
            surface_keycap,
            face_bg,
            border,
            divider,
            text_bright,
            text_main,
            text_muted,
            text_dim,
            ink_dark,
            accent,
            accent_soft,
            secondary,
            green,
            amber,
            red,
            star_hi: mix_rgb(bg, accent, 72),
            star_mid: mix_rgb(bg, accent_soft, 48),
            star_lo: mix_rgb(bg, text_dim, 58),
            diff_add_bg: mix_rgb(bg, green, 18),
            diff_del_bg: mix_rgb(bg, red, 18),
        }
    }

    pub fn accent_rgb(self) -> (u8, u8, u8) {
        self.theme_palette().accent
    }

    pub fn accent_soft_rgb(self) -> (u8, u8, u8) {
        self.theme_palette().accent_soft
    }

    /// Harmonized `(body, eyes, feet)` RGB palette decoupled from agent profile/mode.
    pub fn palette(self) -> ((u8, u8, u8), (u8, u8, u8), (u8, u8, u8)) {
        let p = self.theme_palette();
        (p.accent, p.secondary, p.accent_soft)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiConfig {
    #[serde(default = "default_true")]
    pub show_mascot: bool,
    #[serde(default)]
    pub theme: UiTheme,
}

fn default_true() -> bool {
    true
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            show_mascot: true,
            theme: UiTheme::default(),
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
pub enum AgentProfile {
    #[default]
    Assistant,
    Coder,
}

impl AgentProfile {
    pub fn display_name(self) -> &'static str {
        match self {
            AgentProfile::Assistant => "assistant",
            AgentProfile::Coder => "coder",
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            AgentProfile::Assistant => AgentProfile::Coder,
            AgentProfile::Coder => AgentProfile::Assistant,
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            AgentProfile::Assistant => "compact Linux system assistant",
            AgentProfile::Coder => "coding agent · build, architect",
        }
    }

    pub fn from_cli_str(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "assistant" | "assist" | "sys" | "linux" => Some(AgentProfile::Assistant),
            "coder" | "code" | "dev" => Some(AgentProfile::Coder),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AssistantDepth {
    #[default]
    Auto,
    #[serde(alias = "normal", alias = "default", alias = "balanced", alias = "safe", alias = "readonly")]
    Fast,
    #[serde(alias = "research", alias = "thorough")]
    Deep,
}

impl AssistantDepth {
    pub const ALL: &'static [AssistantDepth] = &[
        AssistantDepth::Auto,
        AssistantDepth::Fast,
        AssistantDepth::Deep,
    ];

    pub fn display_name(self) -> &'static str {
        match self {
            AssistantDepth::Auto => "auto",
            AssistantDepth::Fast => "fast",
            AssistantDepth::Deep => "deep",
        }
    }

    pub fn next(self) -> Self {
        match self {
            AssistantDepth::Auto => AssistantDepth::Fast,
            AssistantDepth::Fast => AssistantDepth::Deep,
            AssistantDepth::Deep => AssistantDepth::Auto,
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            AssistantDepth::Auto => "adapts between fast and deep automatically",
            AssistantDepth::Fast => "direct everyday answers, checks & fixes",
            AssistantDepth::Deep => "multi-round research & full verification",
        }
    }

    pub fn from_cli_str(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "auto" => Some(AssistantDepth::Auto),
            "fast" | "quick" | "normal" | "default" | "balanced" | "safe" | "readonly"
            | "read-only" => Some(AssistantDepth::Fast),
            "deep" | "thorough" | "research" | "deep-research" => Some(AssistantDepth::Deep),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CoderSubMode {
    #[default]
    #[serde(alias = "normal", alias = "code", alias = "persist", alias = "persistent", alias = "goal")]
    Build,
    #[serde(alias = "plan", alias = "review", alias = "audit", alias = "reviewer", alias = "readonly")]
    Architect,
}

impl CoderSubMode {
    pub const ALL: &'static [CoderSubMode] = &[
        CoderSubMode::Build,
        CoderSubMode::Architect,
    ];

    pub fn display_name(self) -> &'static str {
        match self {
            CoderSubMode::Build => "build",
            CoderSubMode::Architect => "architect",
        }
    }

    pub fn next(self) -> Self {
        match self {
            CoderSubMode::Build => CoderSubMode::Architect,
            CoderSubMode::Architect => CoderSubMode::Build,
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            CoderSubMode::Build => "edit code, run builds, tests & verify",
            CoderSubMode::Architect => "read-only design, planning & code audit",
        }
    }

    pub fn from_cli_str(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "build" | "normal" | "code" | "persist" | "persistent" => Some(CoderSubMode::Build),
            "architect" | "plan" | "review" | "audit" | "readonly" => Some(CoderSubMode::Architect),
            _ => None,
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        Self::from_cli_str(s).unwrap_or(CoderSubMode::Build)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalMode {
    Review,
    #[default]
    Auto,
    Turbo,
}

impl ApprovalMode {
    pub const ALL: &'static [ApprovalMode] = &[
        ApprovalMode::Review,
        ApprovalMode::Auto,
        ApprovalMode::Turbo,
    ];

    pub fn display_name(self) -> &'static str {
        match self {
            ApprovalMode::Review => "review",
            ApprovalMode::Auto => "auto",
            ApprovalMode::Turbo => "turbo",
        }
    }

    pub fn next(self) -> Self {
        match self {
            ApprovalMode::Review => ApprovalMode::Auto,
            ApprovalMode::Auto => ApprovalMode::Turbo,
            ApprovalMode::Turbo => ApprovalMode::Review,
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            ApprovalMode::Review => "ask before every edit & command",
            ApprovalMode::Auto => "auto-run safe checks, confirm risky",
            ApprovalMode::Turbo => "run edits & commands without asking",
        }
    }

    pub fn from_cli_str(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "review" | "ask" | "confirm" | "strict" => Some(ApprovalMode::Review),
            "auto" | "smart" | "default" => Some(ApprovalMode::Auto),
            "turbo" | "yolo" | "fast" | "unrestricted" => Some(ApprovalMode::Turbo),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningEffort {
    #[default]
    Default,
    #[serde(alias = "none")]
    Off,
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl ReasoningEffort {
    pub fn display_name(self) -> &'static str {
        match self {
            ReasoningEffort::Default => "default",
            ReasoningEffort::Off => "none",
            ReasoningEffort::Minimal => "minimal",
            ReasoningEffort::Low => "low",
            ReasoningEffort::Medium => "medium",
            ReasoningEffort::High => "high",
            ReasoningEffort::Xhigh => "xhigh",
            ReasoningEffort::Max => "max",
        }
    }

    pub fn api_value(self) -> Option<&'static str> {
        match self {
            ReasoningEffort::Default => None,
            ReasoningEffort::Off => Some("none"),
            ReasoningEffort::Minimal => Some("minimal"),
            ReasoningEffort::Low => Some("low"),
            ReasoningEffort::Medium => Some("medium"),
            ReasoningEffort::High => Some("high"),
            ReasoningEffort::Xhigh => Some("xhigh"),
            ReasoningEffort::Max => Some("max"),
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            ReasoningEffort::Default => "provider decides",
            ReasoningEffort::Off => "disable thinking",
            ReasoningEffort::Minimal => "minimal reasoning",
            ReasoningEffort::Low => "fast · light reasoning",
            ReasoningEffort::Medium => "balanced depth",
            ReasoningEffort::High => "deep reasoning",
            ReasoningEffort::Xhigh => "extra-high reasoning",
            ReasoningEffort::Max => "maximum reasoning budget",
        }
    }

    pub fn from_cli_str(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "default" | "auto" => Some(ReasoningEffort::Default),
            "off" | "none" | "disabled" => Some(ReasoningEffort::Off),
            "minimal" | "min" => Some(ReasoningEffort::Minimal),
            "low" => Some(ReasoningEffort::Low),
            "medium" | "med" => Some(ReasoningEffort::Medium),
            "high" => Some(ReasoningEffort::High),
            "xhigh" | "x-high" => Some(ReasoningEffort::Xhigh),
            "max" => Some(ReasoningEffort::Max),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum VoiceModelSize {
    #[default]
    #[serde(alias = "medium", alias = "large")]
    Small,
}

impl VoiceModelSize {
    pub fn display_name(self) -> &'static str {
        "small"
    }

    pub fn filename(self) -> &'static str {
        "ggml-small-q5_1.bin"
    }

    pub fn approx_mb(self) -> u32 {
        181
    }

    pub fn download_urls(self) -> Vec<String> {
        let name = self.filename();
        vec![
            format!("https://huggingface.co/ggerganov/whisper.cpp/resolve/main/{name}"),
            format!("https://hf-mirror.com/ggerganov/whisper.cpp/resolve/main/{name}"),
        ]
    }
}

fn default_voice_hotkey() -> String {
    "ctrl+u".to_string()
}

fn default_voice_language() -> String {
    "auto".to_string()
}

pub const VOICE_LANGUAGES: &[(&str, &str)] = &[
    ("auto", "Auto-detect"),
    ("ru", "Russian (ru)"),
    ("en", "English (en)"),
    ("uk", "Ukrainian (uk)"),
    ("de", "German (de)"),
    ("fr", "French (fr)"),
    ("es", "Spanish (es)"),
    ("zh", "Chinese (zh)"),
    ("ja", "Japanese (ja)"),
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VoiceConfig {
    #[serde(default)]
    pub model: VoiceModelSize,
    #[serde(default = "default_voice_hotkey")]
    pub hotkey: String,
    #[serde(default = "default_voice_language")]
    pub language: String,
}

impl Default for VoiceConfig {
    fn default() -> Self {
        Self {
            model: VoiceModelSize::Small,
            hotkey: default_voice_hotkey(),
            language: default_voice_language(),
        }
    }
}

pub const PRESET_VOICE_HOTKEYS: &[(&str, &str)] = &[
    ("ctrl+u", "Ctrl+U (default)"),
    ("ctrl+y", "Ctrl+Y"),
    ("alt+v", "Alt+V"),
    ("f2", "F2"),
    ("f4", "F4"),
];

pub fn hotkey_badge(spec: &str) -> String {
    spec.trim().to_lowercase()
}

pub fn hotkey_display(spec: &str) -> String {
    let s = spec.trim().to_lowercase();
    if let Some(ch) = s.strip_prefix("ctrl+") {
        return format!("Ctrl+{}", ch.to_uppercase());
    }
    if let Some(ch) = s.strip_prefix("alt+") {
        return format!("Alt+{}", ch.to_uppercase());
    }
    if s.starts_with('f') && s.len() >= 2 && s[1..].chars().all(|c| c.is_ascii_digit()) {
        return s.to_uppercase();
    }
    spec.trim().to_string()
}

#[cfg(feature = "tui")]
pub fn format_captured_key(key: &crossterm::event::KeyEvent) -> Option<String> {
    use crossterm::event::{KeyCode, KeyModifiers};
    match key.code {
        KeyCode::F(n) if (1..=12).contains(&n) => Some(format!("f{n}")),
        KeyCode::Char(c) if c.is_ascii_alphabetic() => {
            let lc = c.to_ascii_lowercase();
            if key.modifiers.contains(KeyModifiers::CONTROL)
                && !matches!(lc, 'c' | 'o' | 'e' | 'p' | 'a' | 'w' | 't' | 'k' | 'g' | 'b')
            {
                Some(format!("ctrl+{lc}"))
            } else if key.modifiers.contains(KeyModifiers::ALT) {
                Some(format!("alt+{lc}"))
            } else {
                None
            }
        }
        _ => None,
    }
}

#[cfg(feature = "tui")]
pub(crate) fn cyrillic_to_latin_qwerty(c: char) -> char {
    match c.to_lowercase().next().unwrap_or(c) {
        'й' => 'q',
        'ц' => 'w',
        'у' => 'e',
        'к' => 'r',
        'е' => 't',
        'н' => 'y',
        'г' => 'u',
        'ш' => 'i',
        'щ' => 'o',
        'з' => 'p',
        'ф' => 'a',
        'ы' => 's',
        'в' => 'd',
        'а' => 'f',
        'п' => 'g',
        'р' => 'h',
        'о' => 'j',
        'л' => 'k',
        'д' => 'l',
        'я' => 'z',
        'ч' => 'x',
        'с' => 'c',
        'м' => 'v',
        'и' => 'b',
        'т' => 'n',
        'ь' => 'm',
        other => other.to_lowercase().next().unwrap_or(other),
    }
}

#[cfg(feature = "tui")]
pub fn matches_hotkey(spec: &str, key: &crossterm::event::KeyEvent) -> bool {
    use crossterm::event::{KeyCode, KeyModifiers};
    let s = spec.trim().to_lowercase();
    let mod_match = if let Some(rest) = s.strip_prefix("ctrl+") {
        Some((rest, KeyModifiers::CONTROL))
    } else if let Some(rest) = s.strip_prefix("alt+") {
        Some((rest, KeyModifiers::ALT))
    } else {
        None
    };
    if let Some((rest, modifier)) = mod_match {
        if rest.chars().count() == 1 {
            if let Some(target) = rest.chars().next() {
                return key.modifiers.contains(modifier)
                    && matches!(key.code, KeyCode::Char(c) if cyrillic_to_latin_qwerty(c).eq_ignore_ascii_case(&target));
            }
        }
    } else if let Some(num_str) = s.strip_prefix('f') {
        if let Ok(n) = num_str.parse::<u8>() {
            return key.code == KeyCode::F(n);
        }
    }
    false
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub provider: ProviderKind,
    pub model: String,
    #[serde(default)]
    pub profile: AgentProfile,
    #[serde(default, alias = "mode")]
    pub assistant_depth: AssistantDepth,
    #[serde(default)]
    pub coder_mode: CoderSubMode,
    #[serde(default)]
    pub approval_mode: ApprovalMode,
    #[serde(default = "default_true")]
    pub auto_check_updates: bool,
    #[serde(default)]
    pub dynamic_context_pruning: bool,
    #[serde(default)]
    pub reasoning_effort: ReasoningEffort,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub custom_models: Vec<CustomModel>,
    #[serde(default)]
    pub mcp_servers: Vec<McpServerConfig>,
    #[serde(default)]
    pub search: SearchConfig,
    #[serde(default)]
    pub voice: VoiceConfig,
    #[serde(default)]
    pub ui: UiConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort_cache_model: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supported_efforts: Vec<ReasoningEffort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window_cache: Option<usize>,
}

/// Cycles `current` strictly inside `allowed` (always falls back to `Default` if unsupported).
pub fn cycle_effort_in(current: ReasoningEffort, allowed: &[ReasoningEffort]) -> ReasoningEffort {
    if allowed.len() <= 1 {
        return ReasoningEffort::Default;
    }
    match allowed.iter().position(|&e| e == current) {
        Some(idx) => allowed[(idx + 1) % allowed.len()],
        None => allowed[0],
    }
}

impl Config {
    pub fn config_path() -> Result<PathBuf> {
        let base = dirs::config_dir().context("Could not resolve XDG config directory")?;
        Ok(base.join("kiko").join("config.toml"))
    }

    pub fn empty(provider: ProviderKind, model: String) -> Self {
        Self {
            provider,
            model,
            profile: AgentProfile::Assistant,
            assistant_depth: AssistantDepth::Auto,
            coder_mode: CoderSubMode::Build,
            approval_mode: ApprovalMode::Auto,
            auto_check_updates: true,
            dynamic_context_pruning: false,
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
            context_window_model: None,
            context_window_cache: None,
        }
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
        let clean = |s: &str| -> Option<String> {
            let trimmed = s
                .trim()
                .trim_matches('"')
                .trim_matches('\'')
                .chars()
                .filter(|c| !c.is_control())
                .collect::<String>();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            }
        };
        if let Ok(global_key) = env::var("KIKO_API_KEY") {
            if let Some(k) = clean(&global_key) {
                return Some(k);
            }
        }
        if let Some(key) = &self.api_key {
            if let Some(k) = clean(key) {
                return Some(k);
            }
        }
        let env_name = self.provider.preset().env_var;
        if let Ok(val) = env::var(env_name) {
            if let Some(k) = clean(&val) {
                return Some(k);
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
            Some(k) => {
                let chars: Vec<char> = k.chars().collect();
                if chars.len() <= 8 {
                    "••••••••".to_string()
                } else {
                    let head: String = chars[..4].iter().collect();
                    let tail: String = chars[chars.len() - 4..].iter().collect();
                    format!("{head}••••{tail}")
                }
            }
        }
    }

    pub fn set_supported_efforts(&mut self, model: &str, options: Vec<ReasoningEffort>) {
        let mut norm = vec![ReasoningEffort::Default];
        for e in options {
            if e != ReasoningEffort::Default && !norm.contains(&e) {
                norm.push(e);
            }
        }
        self.effort_cache_model = Some(model.to_string());
        self.supported_efforts = norm;
        if !self.supported_efforts.contains(&self.reasoning_effort) {
            self.reasoning_effort = ReasoningEffort::Default;
        }
    }

    pub fn clear_effort_cache(&mut self) {
        self.effort_cache_model = None;
        self.supported_efforts.clear();
    }

    pub fn cached_effort_options(&self) -> Option<&[ReasoningEffort]> {
        if self.effort_cache_model.as_deref() == Some(self.model.as_str())
            && !self.supported_efforts.is_empty()
        {
            Some(&self.supported_efforts)
        } else {
            None
        }
    }

    pub fn set_context_window(&mut self, model: &str, window: usize) {
        self.context_window_model = Some(model.to_string());
        self.context_window_cache = Some(window);
    }

    pub fn clear_context_window_cache(&mut self) {
        self.context_window_model = None;
        self.context_window_cache = None;
    }

    pub fn effective_context_window(&self) -> usize {
        let matches_model = match self.context_window_model.as_deref() {
            Some(m) => m == self.model.as_str(),
            None => true,
        };
        if matches_model {
            self.context_window_cache.unwrap_or(128_000).clamp(8_000, 1_000_000)
        } else {
            128_000
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_cfg(provider: ProviderKind, model: &str) -> Config {
        Config::empty(provider, model.into())
    }

    #[test]
    fn config_roundtrip_toml() {
        let mut cfg = test_cfg(ProviderKind::Groq, "llama-3.3-70b-versatile");
        cfg.profile = AgentProfile::Coder;
        cfg.assistant_depth = AssistantDepth::Deep;
        cfg.coder_mode = CoderSubMode::Architect;
        cfg.approval_mode = ApprovalMode::Turbo;
        cfg.dynamic_context_pruning = true;
        cfg.ui.theme = UiTheme::OneDark;
        cfg.reasoning_effort = ReasoningEffort::Medium;
        cfg.api_key = Some("gsk_test1234567890".into());
        cfg.search.use_provider_native_search = true;
        cfg.search.enabled = false;
        cfg.search.context7_api_key = Some("c7_key".into());
        cfg.set_context_window("llama-3.3-70b-versatile", 200_000);
        let encoded = toml::to_string_pretty(&cfg).unwrap();
        let decoded: Config = toml::from_str(&encoded).unwrap();
        assert_eq!(decoded.provider, ProviderKind::Groq);
        assert_eq!(decoded.profile, AgentProfile::Coder);
        assert_eq!(decoded.assistant_depth, AssistantDepth::Deep);
        assert_eq!(decoded.coder_mode, CoderSubMode::Architect);
        assert_eq!(decoded.approval_mode, ApprovalMode::Turbo);
        assert!(decoded.dynamic_context_pruning);
        assert_eq!(decoded.ui.theme, UiTheme::OneDark);
        assert!(!decoded.search.enabled);
        assert_eq!(decoded.search.context7_api_key.as_deref(), Some("c7_key"));
        assert_eq!(decoded.effective_context_window(), 200_000);
        assert!(decoded.search.use_provider_native_search);
        assert_eq!(decoded.masked_key(), "gsk_••••7890");
    }

    #[test]
    fn reasoning_effort_defaults_and_legacy_safe_migration() {
        let legacy = "provider = \"open_router\"\nmodel = \"test/model\"\n";
        let decoded: Config = toml::from_str(legacy).unwrap();
        assert_eq!(decoded.reasoning_effort, ReasoningEffort::Default);
        assert_eq!(decoded.profile, AgentProfile::Assistant);
        assert_eq!(decoded.assistant_depth, AssistantDepth::Auto);
        assert_eq!(decoded.coder_mode, CoderSubMode::Build);
        assert_eq!(decoded.approval_mode, ApprovalMode::Auto);
        assert_eq!(ApprovalMode::Review.next(), ApprovalMode::Auto);
        assert_eq!(ApprovalMode::Auto.next(), ApprovalMode::Turbo);
        assert_eq!(ApprovalMode::Turbo.next(), ApprovalMode::Review);
        assert_eq!(ApprovalMode::from_cli_str("ask"), Some(ApprovalMode::Review));
        assert_eq!(ApprovalMode::from_cli_str("turbo"), Some(ApprovalMode::Turbo));
        assert!(decoded.search.enabled);
        assert!(decoded.auto_check_updates);
        assert_eq!(AgentProfile::Assistant.toggle(), AgentProfile::Coder);
        assert_eq!(AssistantDepth::Auto.next(), AssistantDepth::Fast);
        assert_eq!(AssistantDepth::Fast.next(), AssistantDepth::Deep);
        assert_eq!(AssistantDepth::Deep.next(), AssistantDepth::Auto);
        assert_eq!(CoderSubMode::Build.next(), CoderSubMode::Architect);
        assert_eq!(CoderSubMode::Architect.next(), CoderSubMode::Build);
        assert_eq!(AssistantDepth::from_cli_str("safe"), Some(AssistantDepth::Fast));
        assert_eq!(AssistantDepth::from_cli_str("normal"), Some(AssistantDepth::Fast));
        assert_eq!(AssistantDepth::from_cli_str("read-only"), Some(AssistantDepth::Fast));
        assert_eq!(AssistantDepth::from_cli_str("research"), Some(AssistantDepth::Deep));
        let legacy_safe: Config = toml::from_str(
            "provider = \"open_router\"\nmodel = \"test/model\"\nmode = \"safe\"\n",
        )
        .unwrap();
        assert_eq!(legacy_safe.assistant_depth, AssistantDepth::Fast);
        let legacy_res: Config = toml::from_str(
            "provider = \"open_router\"\nmodel = \"test/model\"\nmode = \"research\"\n",
        )
        .unwrap();
        assert_eq!(legacy_res.assistant_depth, AssistantDepth::Deep);
        let allowed = [ReasoningEffort::Default, ReasoningEffort::Off, ReasoningEffort::High];
        assert_eq!(cycle_effort_in(ReasoningEffort::Default, &allowed), ReasoningEffort::Off);
        assert_eq!(cycle_effort_in(ReasoningEffort::High, &allowed), ReasoningEffort::Default);
    }

    #[cfg(feature = "tui")]
    #[test]
    fn voice_config_defaults_and_hotkey_matching() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let legacy = "provider = \"open_router\"\nmodel = \"test/model\"\n";
        let decoded: Config = toml::from_str(legacy).unwrap();
        assert_eq!(decoded.voice.model, VoiceModelSize::Small);
        assert_eq!(decoded.voice.hotkey, "ctrl+u");
        for old_size in ["small", "medium", "large"] {
            let raw = format!(
                "provider = \"open_router\"\nmodel = \"test/model\"\n\n[voice]\nmodel = \"{old_size}\"\n"
            );
            let parsed: Config = toml::from_str(&raw).unwrap();
            assert_eq!(parsed.voice.model, VoiceModelSize::Small);
        }
        let ctrl_u = KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL);
        let ctrl_u_ru = KeyEvent::new(KeyCode::Char('г'), KeyModifiers::CONTROL);
        let ctrl_u_ru_upper = KeyEvent::new(KeyCode::Char('Г'), KeyModifiers::CONTROL);
        let ctrl_g = KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL);
        let ctrl_b = KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL);
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        let f2 = KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE);
        let alt_v = KeyEvent::new(KeyCode::Char('v'), KeyModifiers::ALT);
        assert!(matches_hotkey("ctrl+u", &ctrl_u));
        assert!(matches_hotkey("ctrl+u", &ctrl_u_ru));
        assert!(matches_hotkey("ctrl+u", &ctrl_u_ru_upper));
        assert!(matches_hotkey("ctrl+g", &ctrl_g));
        assert!(matches_hotkey("ctrl+b", &ctrl_b));
        assert_eq!(format_captured_key(&ctrl_u).as_deref(), Some("ctrl+u"));
        assert_eq!(format_captured_key(&ctrl_g), None);
        assert_eq!(format_captured_key(&ctrl_b), None);
        assert_eq!(format_captured_key(&ctrl_c), None);
        assert_eq!(format_captured_key(&f2).as_deref(), Some("f2"));
        assert_eq!(format_captured_key(&alt_v).as_deref(), Some("alt+v"));
    }

    #[test]
    fn custom_models_deduplicate_and_roundtrip() {
        let mut cfg = test_cfg(ProviderKind::OpenRouter, "google/gemini-3.8-flash");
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
    fn all_presets_have_metadata() {
        for p in PROVIDER_PRESETS {
            assert!(!p.display_name.trim().is_empty(), "preset missing display_name");
            assert!(!p.default_base_url.is_empty());
        }
    }

    #[test]
    fn masked_key_is_utf8_safe_and_handles_short_keys() {
        let mk = |key: Option<&str>| {
            let mut c = test_cfg(ProviderKind::OpenRouter, "test");
            c.api_key = key.map(String::from);
            c.masked_key()
        };
        assert_eq!(mk(None), "(none)");
        assert_eq!(mk(Some("short")), "••••••••");
        assert_eq!(mk(Some("sk-1234567890abcdef")), "sk-1••••cdef");
        assert_eq!(mk(Some("ключ_секретный_🚀")), "ключ••••ый_🚀");
    }

    #[test]
    fn mode_and_effort_cli_roundtrips() {
        for (raw, expected) in [
            ("auto", AssistantDepth::Auto),
            ("fast", AssistantDepth::Fast),
            ("normal", AssistantDepth::Fast),
            ("deep", AssistantDepth::Deep),
        ] {
            assert_eq!(AssistantDepth::from_cli_str(raw), Some(expected));
        }
        assert_eq!(AssistantDepth::from_cli_str("bogus"), None);
        assert_eq!(AgentProfile::from_cli_str("coder"), Some(AgentProfile::Coder));
        assert_eq!(AgentProfile::from_cli_str("assistant"), Some(AgentProfile::Assistant));
        assert_eq!(CoderSubMode::from_cli_str("architect"), Some(CoderSubMode::Architect));
        assert_eq!(CoderSubMode::from_cli_str("persist"), Some(CoderSubMode::Build));
        assert_eq!(CoderSubMode::from_cli_str("persistent"), Some(CoderSubMode::Build));
        let legacy_persist: Config = toml::from_str(
            "provider = \"open_router\"\nmodel = \"test/model\"\ncoder_mode = \"persist\"\n",
        )
        .unwrap();
        assert_eq!(legacy_persist.coder_mode, CoderSubMode::Build);
        assert_eq!(UiTheme::TokyoNight.next(), UiTheme::Catppuccin);
        assert_eq!(UiTheme::from_cli_str("violet"), Some(UiTheme::TokyoNight));
        assert_eq!(UiTheme::from_cli_str("cyan"), Some(UiTheme::Nord));
        assert_eq!(UiTheme::from_cli_str("emerald"), Some(UiTheme::OneDark));
        assert_eq!(UiTheme::from_cli_str("amber"), Some(UiTheme::Monokai));
        assert_eq!(UiTheme::from_cli_str("rose"), Some(UiTheme::RosePine));
        assert_eq!(UiTheme::from_cli_str("mono"), Some(UiTheme::Darcula));
        assert_eq!(UiTheme::from_cli_str("dracula"), Some(UiTheme::Dracula));
        assert_eq!(UiTheme::from_cli_str("gruvbox"), Some(UiTheme::Gruvbox));
        assert_eq!(UiTheme::from_cli_str("ayu-dark"), Some(UiTheme::AyuDark));
        assert_eq!(UiTheme::from_cli_str("catppuccin"), Some(UiTheme::Catppuccin));
        assert_eq!(UiTheme::ALL.len(), 10);
        for old_toml in [
            ("violet", UiTheme::TokyoNight),
            ("cyan", UiTheme::Nord),
            ("emerald", UiTheme::OneDark),
            ("amber", UiTheme::Monokai),
            ("rose", UiTheme::RosePine),
            ("mono", UiTheme::Darcula),
        ] {
            let parsed: Config = toml::from_str(&format!(
                "provider = \"open_router\"\nmodel = \"test/model\"\n\n[ui]\ntheme = \"{}\"\n",
                old_toml.0
            ))
            .unwrap();
            assert_eq!(parsed.ui.theme, old_toml.1);
        }
        assert_eq!(hotkey_display("f"), "f");
        assert_eq!(hotkey_display("f2"), "F2");
        for raw in ["default", "none", "minimal", "low", "medium", "high", "xhigh", "max"] {
            assert!(ReasoningEffort::from_cli_str(raw).is_some(), "failed for {raw}");
        }
        assert_eq!(ReasoningEffort::from_cli_str("ultra"), None);
    }

    #[cfg(feature = "tui")]
    #[test]
    fn effort_cache_clamps_invalid_levels_and_cycles_strictly_inside_allowed() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut cfg = test_cfg(ProviderKind::OpenRouter, "nvidia/nemotron-3.5-super-vl:free");
        cfg.reasoning_effort = ReasoningEffort::Max;
        cfg.set_supported_efforts(
            "nvidia/nemotron-3.5-super-vl:free",
            vec![
                ReasoningEffort::Default,
                ReasoningEffort::Off,
                ReasoningEffort::Low,
                ReasoningEffort::High,
                ReasoningEffort::Xhigh,
                ReasoningEffort::High,
            ],
        );
        assert_eq!(cfg.reasoning_effort, ReasoningEffort::Default);
        let opts = cfg.cached_effort_options().unwrap();
        assert_eq!(opts.len(), 5);
        assert!(!opts.contains(&ReasoningEffort::Max));
        let ctrl_k = KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL);
        assert_eq!(format_captured_key(&ctrl_k), None);
    }
}
