use crate::config::{ApiStyle, CustomModel, ProviderKind};
use reqwest::Client;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelOption {
    pub id: String,
    pub display_name: Option<String>,
    pub hint: Option<String>,
    pub is_custom: bool,
}

impl ModelOption {
    pub fn label(&self) -> &str {
        self.display_name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&self.id)
    }
}

/// Fetches live models from the chosen provider API with a snappy 6s timeout.
/// Always merges saved `custom_models` first, then curated `recommended` presets, then
/// remaining live models sorted alphabetically. Returns `(models, fetched_live)`.
pub async fn fetch_provider_models(
    provider: ProviderKind,
    base_url: &str,
    api_key: Option<&str>,
    custom_models: &[CustomModel],
) -> (Vec<ModelOption>, bool) {
    let client = Client::builder()
        .timeout(Duration::from_secs(6))
        .build()
        .ok();

    let live = match client {
        Some(http) => fetch_live_raw(&http, provider, base_url, api_key).await,
        None => None,
    };

    let fetched_live = live.as_ref().map(|v| !v.is_empty()).unwrap_or(false);
    let merged = merge_model_lists(provider, custom_models, live.unwrap_or_default());
    (merged, fetched_live)
}

async fn fetch_live_raw(
    http: &Client,
    provider: ProviderKind,
    base_url: &str,
    api_key: Option<&str>,
) -> Option<Vec<ModelOption>> {
    let base = base_url.trim_end_matches('/');

    if provider == ProviderKind::Ollama {
        let root = base.strip_suffix("/v1").unwrap_or(base);
        let url = format!("{root}/api/tags");
        let resp = http.get(url).send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let json: Value = resp.json().await.ok()?;
        return Some(parse_ollama_models(&json));
    }

    match provider.preset().api_style {
        ApiStyle::GeminiNative => {
            let key = api_key?.trim();
            if key.is_empty() {
                return None;
            }
            let url = format!("{base}/models?key={key}&pageSize=200");
            let resp = http.get(url).send().await.ok()?;
            if !resp.status().is_success() {
                return None;
            }
            let json: Value = resp.json().await.ok()?;
            Some(parse_gemini_models(&json))
        }
        ApiStyle::AnthropicNative => {
            let key = api_key?.trim();
            if key.is_empty() {
                return None;
            }
            let url = format!("{base}/models?limit=100");
            let resp = http
                .get(url)
                .header("x-api-key", key)
                .header("anthropic-version", "2023-06-01")
                .send()
                .await
                .ok()?;
            if !resp.status().is_success() {
                return None;
            }
            let json: Value = resp.json().await.ok()?;
            Some(parse_anthropic_models(&json))
        }
        ApiStyle::OpenAiCompat => {
            let url = format!("{base}/models");
            let mut req = http.get(url);
            if let Some(key) = api_key.map(str::trim).filter(|s| !s.is_empty()) {
                req = req.bearer_auth(key);
            }
            if provider == ProviderKind::OpenRouter {
                req = req
                    .header("HTTP-Referer", "https://github.com/maxy618/kiko")
                    .header("X-Title", "kiko");
            }
            let resp = req.send().await.ok()?;
            if !resp.status().is_success() {
                return None;
            }
            let json: Value = resp.json().await.ok()?;
            Some(parse_openai_models(&json))
        }
    }
}

pub fn merge_model_lists(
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
            });
        }
    }

    // Index live metadata so recommended presets inherit context-length hints when present
    let live_map: HashMap<String, ModelOption> = live
        .iter()
        .cloned()
        .map(|m| (m.id.clone(), m))
        .collect();

    // 2. Curated recommended presets
    for &preset_id in provider.preset().default_models {
        if !seen.insert(preset_id.to_string()) {
            continue;
        }
        if let Some(live_meta) = live_map.get(preset_id) {
            let hint = match &live_meta.hint {
                Some(h) if !h.is_empty() => format!("recommended · {h}"),
                _ => "recommended".to_string(),
            };
            out.push(ModelOption {
                id: preset_id.to_string(),
                display_name: live_meta.display_name.clone(),
                hint: Some(hint),
                is_custom: false,
            });
        } else {
            out.push(ModelOption {
                id: preset_id.to_string(),
                display_name: None,
                hint: Some("recommended".to_string()),
                is_custom: false,
            });
        }
    }

    // 3. Remaining live models sorted alphabetically
    let mut rest: Vec<ModelOption> = live
        .into_iter()
        .filter(|m| seen.insert(m.id.clone()))
        .collect();
    rest.sort_by(|a, b| a.id.to_lowercase().cmp(&b.id.to_lowercase()));
    out.extend(rest);

    out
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
                    let ctx_hint = item
                        .get("context_length")
                        .and_then(|v| v.as_u64())
                        .map(format_ctx);
                    let name = item
                        .get("name")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && *s != id)
                        .map(String::from);
                    Some(ModelOption {
                        id,
                        display_name: name,
                        hint: ctx_hint,
                        is_custom: false,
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
                    let hint = item
                        .get("inputTokenLimit")
                        .and_then(|v| v.as_u64())
                        .map(format_ctx);
                    Some(ModelOption {
                        id,
                        display_name,
                        hint,
                        is_custom: false,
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
    fn merge_orders_custom_then_recommended_then_sorted_live() {
        let custom = vec![CustomModel {
            name: "My Local".into(),
            id: "my/custom-model".into(),
            provider: Some(ProviderKind::OpenRouter),
        }];
        let live = vec![
            ModelOption { id: "z-model".into(), display_name: None, hint: Some("64k".into()), is_custom: false },
            ModelOption { id: "a-model".into(), display_name: None, hint: Some("32k".into()), is_custom: false },
            ModelOption { id: "nvidia/nemotron-3.5-super-vl:free".into(), display_name: None, hint: Some("1M".into()), is_custom: false },
        ];
        let merged = merge_model_lists(ProviderKind::OpenRouter, &custom, live);
        assert_eq!(merged[0].id, "my/custom-model");
        assert!(merged[0].is_custom);
        assert_eq!(merged[1].id, "nvidia/nemotron-3.5-super-vl:free");
        assert!(merged[1].hint.as_deref().unwrap().contains("recommended"));
        // Rest are alphabetically sorted after presets
        let a_pos = merged.iter().position(|m| m.id == "a-model").unwrap();
        let z_pos = merged.iter().position(|m| m.id == "z-model").unwrap();
        assert!(a_pos < z_pos);
    }
}
