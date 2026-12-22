pub mod anthropic;
pub mod gemini;
pub mod models;
pub mod openai_compat;

use crate::config::{ApiStyle, Config};
use anyhow::{anyhow, Result};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: String,
    #[serde(default)]
    pub tool_calls: Vec<ToolCall>,
    #[serde(default)]
    pub tool_call_id: Option<String>,
    #[serde(default)]
    pub tool_name: Option<String>,
}

impl Message {
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            tool_name: None,
        }
    }

    pub fn assistant(content: impl Into<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self {
            role: Role::Assistant,
            content: content.into(),
            tool_calls,
            tool_call_id: None,
            tool_name: None,
        }
    }

    pub fn tool_result(
        tool_call_id: impl Into<String>,
        tool_name: impl Into<String>,
        content: impl Into<String>,
    ) -> Self {
        Self {
            role: Role::Tool,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: Some(tool_call_id.into()),
            tool_name: Some(tool_name.into()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Debug, Clone)]
pub struct LlmResponse {
    pub text: String,
    pub reasoning: Option<String>,
    pub tool_calls: Vec<ToolCall>,
}

pub struct LlmClient {
    http: Client,
    config: Config,
}

impl LlmClient {
    pub fn new(config: Config) -> Result<Self> {
        let http = Client::builder()
            .timeout(Duration::from_secs(90))
            .build()?;
        Ok(Self { http, config })
    }

    pub async fn chat(
        &self,
        system_prompt: &str,
        messages: &[Message],
        tools: &[ToolDef],
    ) -> Result<LlmResponse> {
        let preset = self.config.provider.preset();
        let api_key = self.config.effective_api_key();

        if preset.needs_key && api_key.is_none() {
            return Err(anyhow!(
                "Missing API key for {}. Run `kiko setup` or export {}.",
                preset.display_name,
                preset.env_var
            ));
        }

        match preset.api_style {
            ApiStyle::OpenAiCompat => {
                openai_compat::call(
                    &self.http,
                    &self.config,
                    api_key.as_deref(),
                    system_prompt,
                    messages,
                    tools,
                )
                .await
            }
            ApiStyle::GeminiNative => {
                gemini::call(
                    &self.http,
                    &self.config,
                    api_key.as_deref().unwrap_or(""),
                    system_prompt,
                    messages,
                    tools,
                )
                .await
            }
            ApiStyle::AnthropicNative => {
                anthropic::call(
                    &self.http,
                    &self.config,
                    api_key.as_deref().unwrap_or(""),
                    system_prompt,
                    messages,
                    tools,
                )
                .await
            }
        }
    }
}

pub fn format_http_error(provider: &str, status: reqwest::StatusCode, body: &str) -> anyhow::Error {
    let detail = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| {
            v.get("error")
                .and_then(|e| {
                    e.get("message")
                        .and_then(|m| m.as_str())
                        .or_else(|| e.as_str())
                })
                .or_else(|| v.get("message").and_then(|m| m.as_str()))
                .map(String::from)
        })
        .unwrap_or_else(|| {
            let trimmed = body.trim();
            if trimmed.len() > 240 {
                format!("{}...", &trimmed[..240])
            } else {
                trimmed.to_string()
            }
        });

    let hint = match status.as_u16() {
        401 | 403 => " (check your API key via `kiko setup`)",
        404 => " (check model name or base URL via `kiko setup`)",
        429 => " (rate limit hit — retry in a moment or switch provider)",
        _ => "",
    };

    anyhow!("{provider} HTTP {status}{hint}: {detail}")
}
