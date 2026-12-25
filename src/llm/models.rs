use crate::config::{ApiStyle, CustomModel, ProviderKind, ReasoningEffort};
use reqwest::Client;
use serde_json::Value;
use std::collections::HashSet;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelEffortSpec {
    pub options: Vec<ReasoningEffort>,
    pub default_effort: Option<ReasoningEffort>,
    pub supported: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelOption {
    pub id: String,
    pub display_name: Option<String>,
    pub hint: Option<String>,
    pub is_custom: bool,
    pub effort_spec: Option<ModelEffortSpec>,
    pub context_length: Option<usize>,
}

impl ModelOption {
    pub fn label(&self) -> &str {
        self.display_name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&self.id)
    }
}

pub fn sanitize_api_key(raw: &str) -> String {
    raw.chars().filter(|c| c.is_ascii_graphic()).collect()
}

pub fn fallback_effort_spec(provider: ProviderKind) -> ModelEffortSpec {
    let options = match provider {
        ProviderKind::Google | ProviderKind::Anthropic => vec![
            ReasoningEffort::Default,
            ReasoningEffort::Off,
            ReasoningEffort::Low,
            ReasoningEffort::Medium,
            ReasoningEffort::High,
            ReasoningEffort::Max,
        ],
        ProviderKind::OpenRouter | ProviderKind::OpenAi => vec![
            ReasoningEffort::Default,
            ReasoningEffort::Off,
            ReasoningEffort::Minimal,
            ReasoningEffort::Low,
            ReasoningEffort::Medium,
            ReasoningEffort::High,
            ReasoningEffort::Xhigh,
        ],
        _ => vec![
            ReasoningEffort::Default,
            ReasoningEffort::Off,
            ReasoningEffort::Low,
            ReasoningEffort::Medium,
            ReasoningEffort::High,
        ],
    };
    ModelEffortSpec {
        options,
        default_effort: None,
        supported: true,
    }
}

fn build_models_client() -> Result<Client, String> {
    Client::builder()
        .http1_only()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| format!("http client: {e}"))
}

/// Fetches live models from the chosen provider API, returning `(models, fetched_live, error_hint)`.
/// Merges saved `custom_models` first, then live models from the provider sorted alphabetically.
pub async fn fetch_provider_models_detailed(
    provider: ProviderKind,
    base_url: &str,
    api_key: Option<&str>,
    custom_models: &[CustomModel],
) -> (Vec<ModelOption>, bool, Option<String>) {
    let http = match build_models_client() {
        Ok(c) => c,
        Err(e) => {
            let merged = merge_model_lists(provider, custom_models, Vec::new());
            return (merged, false, Some(e));
        }
    };

    let mut last_err = None;
    let mut live_opt = None;
    for attempt in 0..2 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_millis(600)).await;
        }
        match fetch_live_raw(&http, provider, base_url, api_key).await {
            Ok(list) if !list.is_empty() => {
                live_opt = Some(list);
                last_err = None;
                break;
            }
            Ok(_) => {
                last_err = Some("empty model list".to_string());
                break;
            }
            Err(e) => {
                last_err = Some(e);
            }
        }
    }

    // OpenRouter's /models endpoint works publicly even if the auth header failed or was rejected.
    if live_opt.is_none() && provider == ProviderKind::OpenRouter && api_key.is_some() {
        if let Ok(list) = fetch_live_raw(&http, provider, base_url, None).await {
            if !list.is_empty() {
                live_opt = Some(list);
                last_err = None;
            }
        }
    }

    let fetched_live = live_opt.as_ref().map(|v| !v.is_empty()).unwrap_or(false);
    let merged = merge_model_lists(provider, custom_models, live_opt.unwrap_or_default());
    (merged, fetched_live, if fetched_live { None } else { last_err })
}

use super::{ANTHROPIC_VERSION, HTTP_REFERER, X_TITLE};

/// Fetches the live reasoning-effort specification for `model_id`, falling back to provider defaults.
pub async fn fetch_model_effort_spec(
    provider: ProviderKind,
    base_url: &str,
    api_key: Option<&str>,
    model_id: &str,
) -> ModelEffortSpec {
    let Ok(http) = build_models_client() else {
        return fallback_effort_spec(provider);
    };
    let (live, _) = fetch_live_with_openrouter_fallback(&http, provider, base_url, api_key).await;
    live.unwrap_or_default()
        .into_iter()
        .find(|m| m.id == model_id)
        .and_then(|m| m.effort_spec)
        .unwrap_or_else(|| fallback_effort_spec(provider))
}

async fn fetch_live_with_openrouter_fallback(
    http: &Client,
    provider: ProviderKind,
    base_url: &str,
    api_key: Option<&str>,
) -> (Option<Vec<ModelOption>>, Option<String>) {
    let mut live_opt = None;
    let mut last_err = None;
    match fetch_live_raw(http, provider, base_url, api_key).await {
        Ok(list) if !list.is_empty() => live_opt = Some(list),
        Ok(_) => last_err = Some("empty model list".to_string()),
        Err(e) => last_err = Some(e),
    }
    // OpenRouter's /models endpoint responds without authentication if the key header failed.
    if live_opt.is_none() && provider == ProviderKind::OpenRouter && api_key.is_some() {
        if let Ok(list) = fetch_live_raw(http, provider, base_url, None).await {
            if !list.is_empty() {
                live_opt = Some(list);
                last_err = None;
            }
        }
    }
    (live_opt, last_err)
}

async fn get_json(req: reqwest::RequestBuilder) -> Result<Value, String> {
    let resp = req.send().await.map_err(format_reqwest_err)?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status().as_u16()));
    }
    resp.json().await.map_err(|_| "invalid json".to_string())
}

fn format_reqwest_err(e: reqwest::Error) -> String {
    if e.is_timeout() {
        "timeout".to_string()
    } else if e.is_connect() {
        "connection failed".to_string()
    } else {
        "network error".to_string()
    }
}

async fn fetch_live_raw(
    http: &Client,
    provider: ProviderKind,
    base_url: &str,
    api_key: Option<&str>,
) -> Result<Vec<ModelOption>, String> {
    let base = base_url.trim_end_matches('/');

    if provider == ProviderKind::Ollama {
        let root = base.strip_suffix("/v1").unwrap_or(base);
        let json = get_json(http.get(format!("{root}/api/tags"))).await?;
        return Ok(parse_ollama_models(&json));
    }

    match provider.preset().api_style {
        ApiStyle::GeminiNative => {
            let key = api_key.map(sanitize_api_key).unwrap_or_default();
            if key.is_empty() {
                return Err("missing api key".to_string());
            }
            let json = get_json(
                http.get(format!("{base}/models?pageSize=200"))
                    .header("x-goog-api-key", key),
            )
            .await?;
            Ok(parse_gemini_models(&json))
        }
        ApiStyle::AnthropicNative => {
            let key = api_key.map(sanitize_api_key).unwrap_or_default();
            if key.is_empty() {
                return Err("missing api key".to_string());
            }
            let json = get_json(
                http.get(format!("{base}/models?limit=100"))
                    .header("x-api-key", key)
                    .header("anthropic-version", ANTHROPIC_VERSION),
            )
            .await?;
            Ok(parse_anthropic_models(&json))
        }
        ApiStyle::OpenAiCompat => {
            let mut req = http.get(format!("{base}/models"));
            if let Some(key) = api_key.map(sanitize_api_key).filter(|s| !s.is_empty()) {
                req = req.bearer_auth(key);
            }
            if provider == ProviderKind::OpenRouter {
                req = req
                    .header("HTTP-Referer", HTTP_REFERER)
                    .header("X-Title", X_TITLE);
            }
            let json = get_json(req).await?;
            Ok(parse_openai_models(&json))
        }
    }
}

fn merge_model_lists(
    provider: ProviderKind,
    custom_models: &[CustomModel],
    live: Vec<ModelOption>,
) -> Vec<ModelOption> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    // 1. User's custom models for this provider first
    for cm in custom_models {
        if let Some(p) = cm.provider {
            if p != provider {
                continue;
            }
        }
        if seen.insert(cm.id.clone()) {
            out.push(ModelOption {
                id: cm.id.clone(),
                display_name: if cm.name != cm.id {
                    Some(cm.name.clone())
                } else {
                    None
                },
                hint: Some("custom".to_string()),
                is_custom: true,
                effort_spec: None,
                context_length: None,
            });
        }
    }

    // 2. Live models from provider sorted alphabetically (zero hardcoded presets)
    let mut rest: Vec<ModelOption> = live
        .into_iter()
        .filter(|m| seen.insert(m.id.clone()))
        .collect();
    rest.sort_by(|a, b| a.id.to_lowercase().cmp(&b.id.to_lowercase()));
    out.extend(rest);

    out
}

fn effort_rank(e: ReasoningEffort) -> u8 {
    match e {
        ReasoningEffort::Default => 0,
        ReasoningEffort::Off => 1,
        ReasoningEffort::Minimal => 2,
        ReasoningEffort::Low => 3,
        ReasoningEffort::Medium => 4,
        ReasoningEffort::High => 5,
        ReasoningEffort::Xhigh => 6,
        ReasoningEffort::Max => 7,
    }
}

pub fn parse_effort_spec(item: &Value) -> Option<ModelEffortSpec> {
    let reasoning = item.get("reasoning");
    let default_effort = reasoning
        .and_then(|r| r.get("default_effort"))
        .and_then(|v| v.as_str())
        .and_then(ReasoningEffort::from_cli_str);

    if let Some(arr) = reasoning
        .and_then(|r| r.get("supported_efforts"))
        .and_then(|v| v.as_array())
    {
        let mut parsed: Vec<ReasoningEffort> = arr
            .iter()
            .filter_map(|v| v.as_str().and_then(ReasoningEffort::from_cli_str))
            .filter(|e| *e != ReasoningEffort::Default)
            .collect();
        if !parsed.is_empty() {
            parsed.sort_by_key(|&e| effort_rank(e));
            parsed.dedup();
            let mut options = Vec::with_capacity(parsed.len() + 1);
            options.push(ReasoningEffort::Default);
            options.extend(parsed);
            return Some(ModelEffortSpec {
                options,
                default_effort,
                supported: true,
            });
        }
    }

    let sup_params = item.get("supported_parameters").and_then(|v| v.as_array());
    let has_reasoning_param = sup_params
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .any(|s| s == "reasoning" || s == "reasoning_effort")
        })
        .unwrap_or(false);

    if reasoning.is_some_and(Value::is_object) || has_reasoning_param {
        let mandatory = reasoning
            .and_then(|r| r.get("mandatory"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let mut options = vec![ReasoningEffort::Default];
        if !mandatory {
            options.push(ReasoningEffort::Off);
        }
        options.extend([
            ReasoningEffort::Low,
            ReasoningEffort::Medium,
            ReasoningEffort::High,
            ReasoningEffort::Xhigh,
        ]);
        return Some(ModelEffortSpec {
            options,
            default_effort,
            supported: true,
        });
    }

    if sup_params.is_some_and(|arr| !arr.is_empty()) {
        return Some(ModelEffortSpec {
            options: vec![ReasoningEffort::Default],
            default_effort: None,
            supported: false,
        });
    }

    None
}

pub fn parse_openai_models(json: &Value) -> Vec<ModelOption> {
    json.get("data")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let id = item.get("id")?.as_str()?.trim().to_string();
                    if id.is_empty() {
                        return None;
                    }
                    let ctx_u64 = item.get("context_length").and_then(|v| v.as_u64());
                    let ctx_hint = ctx_u64.map(format_ctx);
                    let name = item
                        .get("name")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && *s != id)
                        .map(String::from);
                    let effort_spec = parse_effort_spec(item);
                    Some(ModelOption {
                        id,
                        display_name: name,
                        hint: ctx_hint,
                        is_custom: false,
                        effort_spec,
                        context_length: ctx_u64.map(|n| n as usize),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn parse_gemini_models(json: &Value) -> Vec<ModelOption> {
    json.get("models")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let methods = item.get("supportedGenerationMethods")?.as_array()?;
                    let supports_chat = methods
                        .iter()
                        .any(|m| m.as_str() == Some("generateContent"));
                    if !supports_chat {
                        return None;
                    }
                    let raw_name = item.get("name")?.as_str()?.trim();
                    let id = raw_name.strip_prefix("models/").unwrap_or(raw_name).to_string();
                    if id.is_empty() {
                        return None;
                    }
                    let display_name = item
                        .get("displayName")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && *s != id)
                        .map(String::from);
                    let ctx_u64 = item.get("inputTokenLimit").and_then(|v| v.as_u64());
                    let hint = ctx_u64.map(format_ctx);
                    Some(ModelOption {
                        id,
                        display_name,
                        hint,
                        is_custom: false,
                        effort_spec: None,
                        context_length: ctx_u64.map(|n| n as usize),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn parse_anthropic_models(json: &Value) -> Vec<ModelOption> {
    json.get("data")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let id = item.get("id")?.as_str()?.trim().to_string();
                    if id.is_empty() {
                        return None;
                    }
                    let display_name = item
                        .get("display_name")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && *s != id)
                        .map(String::from);
                    Some(ModelOption {
                        id,
                        display_name,
                        hint: None,
                        is_custom: false,
                        effort_spec: None,
                        context_length: None,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn parse_ollama_models(json: &Value) -> Vec<ModelOption> {
    json.get("models")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let id = item.get("name")?.as_str()?.trim().to_string();
                    if id.is_empty() {
                        return None;
                    }
                    let hint = item.get("size").and_then(|v| v.as_u64()).map(|b| {
                        let gb = b as f64 / (1024.0 * 1024.0 * 1024.0);
                        format!("{gb:.1} GB")
                    });
                    Some(ModelOption {
                        id,
                        display_name: None,
                        hint,
                        is_custom: false,
                        effort_spec: None,
                        context_length: None,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn format_ctx(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        format!("{}M", tokens / 1_000_000)
    } else if tokens >= 1_000 {
        format!("{}k", tokens / 1_000)
    } else {
        format!("{tokens}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_openai_gemini_anthropic_ollama_models() {
        let oai = parse_openai_models(&json!({
            "data": [
                { "id": "google/gemini-3.8-flash", "name": "Gemini 3.8 Flash", "context_length": 1000000 },
                { "id": "openai/gpt-4.1-mini", "context_length": 128000 }
            ]
        }));
        assert_eq!(oai.len(), 2);
        assert_eq!(oai[0].hint.as_deref(), Some("1M"));
        assert_eq!(oai[1].hint.as_deref(), Some("128k"));

        let gem = parse_gemini_models(&json!({
            "models": [
                { "name": "models/gemini-2.5-flash", "displayName": "Gemini 2.5 Flash", "supportedGenerationMethods": ["generateContent"], "inputTokenLimit": 1048576 },
                { "name": "models/embedding-001", "supportedGenerationMethods": ["embedContent"] }
            ]
        }));
        assert_eq!(gem.len(), 1);
        assert_eq!(gem[0].id, "gemini-2.5-flash");

        let ant = parse_anthropic_models(&json!({
            "data": [{ "id": "claude-sonnet-4.6", "display_name": "Claude Sonnet 4.6" }]
        }));
        assert_eq!(ant.len(), 1);
        assert_eq!(ant[0].label(), "Claude Sonnet 4.6");

        let oll = parse_ollama_models(&json!({
            "models": [{ "name": "qwen2.5:7b", "size": 5000000000u64 }]
        }));
        assert_eq!(oll.len(), 1);
        assert_eq!(oll[0].hint.as_deref(), Some("4.7 GB"));
    }

    #[test]
    fn merge_orders_custom_then_sorted_live_without_presets() {
        let custom = vec![CustomModel {
            name: "My Local".into(),
            id: "my/custom-model".into(),
            provider: Some(ProviderKind::OpenRouter),
        }];
        let live = vec![
            ModelOption { id: "z-model".into(), display_name: None, hint: Some("64k".into()), is_custom: false, effort_spec: None, context_length: Some(64_000) },
            ModelOption { id: "a-model".into(), display_name: None, hint: Some("32k".into()), is_custom: false, effort_spec: None, context_length: Some(32_000) },
            ModelOption { id: "nvidia/nemotron-3.5-super-vl:free".into(), display_name: None, hint: Some("1M".into()), is_custom: false, effort_spec: None, context_length: Some(1_000_000) },
        ];
        let merged = merge_model_lists(ProviderKind::OpenRouter, &custom, live);
        assert_eq!(merged.len(), 4);
        assert_eq!(merged[0].id, "my/custom-model");
        assert!(merged[0].is_custom);
        assert_eq!(merged[1].id, "a-model");
        assert_eq!(merged[2].id, "nvidia/nemotron-3.5-super-vl:free");
        assert_eq!(merged[2].hint.as_deref(), Some("1M"));
        assert_eq!(merged[3].id, "z-model");
        assert!(merged.iter().all(|m| {
            m.hint
                .as_deref()
                .map(|h| !h.contains("recommended"))
                .unwrap_or(true)
        }));

        let offline = merge_model_lists(ProviderKind::OpenRouter, &custom, Vec::new());
        assert_eq!(offline.len(), 1);
        assert_eq!(offline[0].id, "my/custom-model");
    }

    #[test]
    fn parses_effort_specs_and_sanitizes_api_keys() {
        assert_eq!(sanitize_api_key("  sk-or-v1\r\n-abc "), "sk-or-v1-abc");

        // Explicit supported_efforts (GPT-5.6 style)
        let explicit = parse_effort_spec(&json!({
            "reasoning": {
                "mandatory": false,
                "supported_efforts": ["max", "xhigh", "high", "medium", "low", "none"],
                "default_effort": "medium"
            }
        }))
        .unwrap();
        assert!(explicit.supported);
        assert_eq!(explicit.default_effort, Some(ReasoningEffort::Medium));
        assert_eq!(
            explicit.options,
            vec![
                ReasoningEffort::Default,
                ReasoningEffort::Off,
                ReasoningEffort::Low,
                ReasoningEffort::Medium,
                ReasoningEffort::High,
                ReasoningEffort::Xhigh,
                ReasoningEffort::Max,
            ]
        );

        // Mandatory reasoning without max or none
        let mand = parse_effort_spec(&json!({
            "reasoning": {
                "mandatory": true,
                "supported_efforts": ["xhigh", "high", "medium", "low"],
                "default_effort": "medium"
            }
        }))
        .unwrap();
        assert_eq!(
            mand.options,
            vec![
                ReasoningEffort::Default,
                ReasoningEffort::Low,
                ReasoningEffort::Medium,
                ReasoningEffort::High,
                ReasoningEffort::Xhigh,
            ]
        );

        // Nemotron-style: reasoning object without explicit supported_efforts -> includes xhigh, NO max!
        let nemo = parse_effort_spec(&json!({
            "reasoning": { "mandatory": false },
            "supported_parameters": ["reasoning", "tools"]
        }))
        .unwrap();
        assert!(nemo.supported);
        assert!(!nemo.options.contains(&ReasoningEffort::Max));
        assert!(nemo.options.contains(&ReasoningEffort::Xhigh));
        assert!(nemo.options.contains(&ReasoningEffort::Off));

        // Non-reasoning model
        let plain = parse_effort_spec(&json!({
            "supported_parameters": ["temperature", "top_p"]
        }))
        .unwrap();
        assert!(!plain.supported);
        assert_eq!(plain.options, vec![ReasoningEffort::Default]);
    }

    #[test]
    fn parses_malformed_and_empty_model_lists_safely() {
        assert!(parse_openai_models(&json!({})).is_empty());
        assert!(parse_openai_models(&json!({"data": "oops"})).is_empty());
        assert!(parse_gemini_models(&json!({"models": [{"name": "models/embed", "supportedGenerationMethods": ["embedContent"]}]})).is_empty());
        assert!(parse_anthropic_models(&json!({"data": [{"id": "  "}]})).is_empty());
    }
}
