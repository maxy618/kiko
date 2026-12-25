pub mod anthropic;
pub mod gemini;
pub mod models;
pub mod openai_compat;

use crate::config::{ApiStyle, Config, ReasoningEffort};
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
    /// Gemini 3.x `thoughtSignature` that must be echoed back with the functionCall part.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thought_signature: Option<String>,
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
    /// Anthropic extended thinking block text/signature echoed back during tool-use loops.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_signature: Option<String>,
}

impl Message {
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            tool_name: None,
            thinking_text: None,
            thinking_signature: None,
        }
    }

    pub fn assistant(content: impl Into<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self {
            role: Role::Assistant,
            content: content.into(),
            tool_calls,
            tool_call_id: None,
            tool_name: None,
            thinking_text: None,
            thinking_signature: None,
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
            thinking_text: None,
            thinking_signature: None,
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
    pub thinking_signature: Option<String>,
    #[allow(dead_code)]
    pub finish_reason: Option<String>,
}

pub struct LlmClient {
    http: Client,
    config: Config,
}

impl LlmClient {
    pub fn new(config: Config) -> Result<Self> {
        let http = Client::builder()
            .timeout(Duration::from_secs(150))
            .build()?;
        Ok(Self { http, config })
    }

    #[allow(dead_code)]
    pub async fn chat(
        &self,
        system_prompt: &str,
        messages: &[Message],
        tools: &[ToolDef],
    ) -> Result<LlmResponse> {
        self.chat_with_options(system_prompt, messages, tools, None, None)
            .await
    }

    pub async fn chat_with_options(
        &self,
        system_prompt: &str,
        messages: &[Message],
        tools: &[ToolDef],
        max_tokens_override: Option<u32>,
        effort_override: Option<ReasoningEffort>,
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

        let effective_effort = effort_override.unwrap_or(self.config.reasoning_effort);

        match preset.api_style {
            ApiStyle::OpenAiCompat => {
                openai_compat::call_with_options(
                    &self.http,
                    &self.config,
                    api_key.as_deref(),
                    system_prompt,
                    messages,
                    tools,
                    max_tokens_override,
                    effective_effort,
                )
                .await
            }
            ApiStyle::GeminiNative => {
                gemini::call_with_options(
                    &self.http,
                    &self.config,
                    api_key.as_deref().unwrap_or(""),
                    system_prompt,
                    messages,
                    tools,
                    max_tokens_override,
                    effective_effort,
                )
                .await
            }
            ApiStyle::AnthropicNative => {
                anthropic::call_with_options(
                    &self.http,
                    &self.config,
                    api_key.as_deref().unwrap_or(""),
                    system_prompt,
                    messages,
                    tools,
                    max_tokens_override,
                    effective_effort,
                )
                .await
            }
        }
    }
}

pub(crate) fn is_retryable_status(status: reqwest::StatusCode) -> bool {
    matches!(status.as_u16(), 408 | 429 | 500 | 502 | 503 | 504 | 529)
}

pub(crate) fn is_reasoning_param_rejected(status: reqwest::StatusCode, body: &str) -> bool {
    if !matches!(status.as_u16(), 400 | 422) {
        return false;
    }
    let lower = body.to_lowercase();
    lower.contains("reasoning")
        || lower.contains("thinking")
        || lower.contains("thinkingbudget")
        || lower.contains("effort")
}

pub(crate) fn is_cache_control_rejected(status: reqwest::StatusCode, body: &str) -> bool {
    if !matches!(status.as_u16(), 400 | 422) {
        return false;
    }
    let lower = body.to_lowercase();
    lower.contains("cache_control")
        || (lower.contains("system") && lower.contains("string"))
        || (lower.contains("content") && lower.contains("must be a string"))
}

pub(crate) fn parse_retry_after_ms(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    let val = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?.trim();
    let secs: u64 = val.parse().ok()?;
    Some(secs.clamp(1, 10) * 1000)
}

/// Sends an HTTP request with exponential backoff (1s -> 2s -> 4s, up to 3 retries)
/// across both transport/connection errors and transient HTTP statuses (408/429/5xx/529).
pub(crate) async fn send_with_backoff<F>(
    provider_name: &str,
    url: &str,
    mut make_req: F,
) -> Result<(reqwest::StatusCode, String)>
where
    F: FnMut() -> reqwest::RequestBuilder,
{
    const MAX_RETRIES: u32 = 3;
    let mut attempt = 0u32;

    loop {
        match make_req().send().await {
            Ok(resp) => {
                let status = resp.status();
                let retry_after = parse_retry_after_ms(resp.headers());
                match resp.text().await {
                    Ok(body) => {
                        if is_retryable_status(status) && attempt < MAX_RETRIES {
                            let backoff_ms = retry_after.unwrap_or(1000u64 << attempt);
                            attempt += 1;
                            tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                            continue;
                        }
                        return Ok((status, body));
                    }
                    Err(err) => {
                        if attempt < MAX_RETRIES {
                            let backoff_ms = 1000u64 << attempt;
                            attempt += 1;
                            tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                            continue;
                        }
                        return Err(anyhow!("Failed reading {provider_name} response: {err}"));
                    }
                }
            }
            Err(err) => {
                if attempt < MAX_RETRIES {
                    let backoff_ms = 1000u64 << attempt;
                    attempt += 1;
                    tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                    continue;
                }
                return Err(anyhow!(
                    "Failed connecting to {provider_name} ({url}): {err}"
                ));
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
            if trimmed.chars().count() > 240 {
                let short: String = trimmed.chars().take(240).collect();
                format!("{short}...")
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

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::StatusCode;

    #[test]
    fn classifies_retryable_statuses_and_reasoning_rejection() {
        assert!(is_retryable_status(StatusCode::TOO_MANY_REQUESTS));
        assert!(is_retryable_status(StatusCode::BAD_GATEWAY));
        assert!(is_retryable_status(StatusCode::SERVICE_UNAVAILABLE));
        assert!(is_retryable_status(StatusCode::GATEWAY_TIMEOUT));
        assert!(is_retryable_status(StatusCode::from_u16(529).unwrap()));
        assert!(!is_retryable_status(StatusCode::BAD_REQUEST));
        assert!(!is_retryable_status(StatusCode::UNAUTHORIZED));

        assert!(is_reasoning_param_rejected(
            StatusCode::BAD_REQUEST,
            "{\"error\":{\"message\":\"Unknown parameter: reasoning_effort\"}}"
        ));
        assert!(is_reasoning_param_rejected(
            StatusCode::UNPROCESSABLE_ENTITY,
            "thinkingBudget not supported"
        ));
        assert!(!is_reasoning_param_rejected(
            StatusCode::BAD_REQUEST,
            "invalid api key"
        ));
    }

    #[test]
    fn format_http_error_is_utf8_safe_on_long_cyrillic_and_emoji_bodies() {
        let body = "Ошибка запроса 🚀 ".repeat(30);
        let err = format_http_error("OpenRouter", StatusCode::TOO_MANY_REQUESTS, &body).to_string();
        assert!(err.contains("429"));
        assert!(err.contains("rate limit"));
        assert!(err.ends_with("..."));

        let json_body = r#"{"error":{"message":"Quota exceeded"}}"#;
        let err2 = format_http_error("OpenAI", StatusCode::TOO_MANY_REQUESTS, json_body).to_string();
        assert!(err2.contains("Quota exceeded"));
    }
}
