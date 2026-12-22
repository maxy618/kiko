use super::{
    format_http_error, is_reasoning_param_rejected, send_with_backoff, LlmResponse, Message, Role,
    ToolCall, ToolDef,
};
use crate::config::{Config, ProviderKind, ReasoningEffort};
use anyhow::{anyhow, Context, Result};
use reqwest::Client;
use serde_json::{json, Value};

pub async fn call(
    http: &Client,
    config: &Config,
    api_key: Option<&str>,
    system_prompt: &str,
    messages: &[Message],
    tools: &[ToolDef],
) -> Result<LlmResponse> {
    let base = config.effective_base_url();
    let url = format!("{base}/chat/completions");

    let mut model = config.model.clone();
    if config.provider == ProviderKind::OpenRouter
        && config.search.use_provider_native_search
        && !model.ends_with(":online")
    {
        model.push_str(":online");
    }

    let mut payload = build_payload(&model, system_prompt, messages, tools);
    apply_reasoning_effort(&mut payload, config.provider, config.reasoning_effort);
    let provider_name = config.provider.preset().display_name;

    let send_once = |body: &Value| {
        let http = http.clone();
        let url = url.clone();
        let body = body.clone();
        let api_key = api_key.map(str::to_string);
        let is_openrouter = config.provider == ProviderKind::OpenRouter;
        async move {
            send_with_backoff(provider_name, &url, || {
                let mut req = http.post(&url).json(&body);
                if let Some(ref key) = api_key {
                    if !key.trim().is_empty() {
                        req = req.bearer_auth(key.trim());
                    }
                }
                if is_openrouter {
                    req = req
                        .header("HTTP-Referer", "https://github.com/maxy618/kiko")
                        .header("X-Title", "kiko");
                }
                req
            })
            .await
        }
    };

    let (mut status, mut body) = send_once(&payload).await?;

    if config.reasoning_effort != ReasoningEffort::Default
        && is_reasoning_param_rejected(status, &body)
    {
        if let Some(obj) = payload.as_object_mut() {
            obj.remove("reasoning");
            obj.remove("reasoning_effort");
        }
        (status, body) = send_once(&payload).await?;
    }

    if !status.is_success() {
        return Err(format_http_error(provider_name, status, &body));
    }

    let json: Value = serde_json::from_str(&body)
        .with_context(|| format!("Invalid JSON from {provider_name}"))?;
    parse_response(&json)
}

pub fn apply_reasoning_effort(body: &mut Value, provider: ProviderKind, effort: ReasoningEffort) {
    if effort == ReasoningEffort::Default {
        return;
    }
    if provider == ProviderKind::OpenRouter {
        let val = match effort {
            ReasoningEffort::Default => return,
            ReasoningEffort::Off => "none",
            ReasoningEffort::Low => "low",
            ReasoningEffort::Medium => "medium",
            ReasoningEffort::High => "high",
            ReasoningEffort::Max => "xhigh",
        };
        body["reasoning"] = json!({ "effort": val });
    } else {
        let val = match effort {
            ReasoningEffort::Default => return,
            ReasoningEffort::Off => "none",
            ReasoningEffort::Low => "low",
            ReasoningEffort::Medium => "medium",
            ReasoningEffort::High | ReasoningEffort::Max => "high",
        };
        body["reasoning_effort"] = json!(val);
    }
}

pub fn build_payload(
    model: &str,
    system_prompt: &str,
    messages: &[Message],
    tools: &[ToolDef],
) -> Value {
    let mut api_messages = vec![json!({
        "role": "system",
        "content": system_prompt,
    })];

    for msg in messages {
        match msg.role {
            Role::User => {
                api_messages.push(json!({
                    "role": "user",
                    "content": msg.content,
                }));
            }
            Role::Assistant => {
                if msg.tool_calls.is_empty() {
                    api_messages.push(json!({
                        "role": "assistant",
                        "content": msg.content,
                    }));
                } else {
                    let calls: Vec<Value> = msg
                        .tool_calls
                        .iter()
                        .map(|tc| {
                            json!({
                                "id": tc.id,
                                "type": "function",
                                "function": {
                                    "name": tc.name,
                                    "arguments": serde_json::to_string(&tc.arguments).unwrap_or_else(|_| "{}".to_string()),
                                }
                            })
                        })
                        .collect();
                    let content = if msg.content.is_empty() {
                        Value::Null
                    } else {
                        Value::String(msg.content.clone())
                    };
                    api_messages.push(json!({
                        "role": "assistant",
                        "content": content,
                        "tool_calls": calls,
                    }));
                }
            }
            Role::Tool => {
                api_messages.push(json!({
                    "role": "tool",
                    "tool_call_id": msg.tool_call_id.clone().unwrap_or_default(),
                    "content": msg.content,
                }));
            }
        }
    }

    let api_tools: Vec<Value> = tools
        .iter()
        .map(|t| {
            json!({
                "type": "function",
                "function": {
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.parameters,
                }
            })
        })
        .collect();

    let mut body = json!({
        "model": model,
        "messages": api_messages,
        "temperature": 0.2,
        "max_tokens": 2048,
    });
    if !api_tools.is_empty() {
        body["tools"] = Value::Array(api_tools);
        body["tool_choice"] = Value::String("auto".to_string());
    }
    body
}

pub fn parse_response(json: &Value) -> Result<LlmResponse> {
    let choice = json
        .get("choices")
        .and_then(|c| c.as_array())
        .and_then(|a| a.first())
        .ok_or_else(|| anyhow!("LLM response missing choices[0]"))?;
    let message = choice
        .get("message")
        .ok_or_else(|| anyhow!("LLM response missing choices[0].message"))?;

    let text = message
        .get("content")
        .and_then(|c| c.as_str())
        .unwrap_or("")
        .to_string();

    let reasoning = extract_reasoning(message);

    let mut tool_calls = Vec::new();
    if let Some(calls) = message.get("tool_calls").and_then(|c| c.as_array()) {
        for (idx, tc) in calls.iter().enumerate() {
            let id = tc
                .get("id")
                .and_then(|v| v.as_str())
                .map(String::from)
                .unwrap_or_else(|| format!("call_{idx}"));
            let func = tc.get("function").unwrap_or(tc);
            let name = func
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let raw_args = func.get("arguments").cloned().unwrap_or(Value::Null);
            let arguments = parse_tool_arguments(raw_args);
            if !name.is_empty() {
                tool_calls.push(ToolCall {
                    id,
                    name,
                    arguments,
                });
            }
        }
    }

    Ok(LlmResponse {
        text,
        reasoning,
        tool_calls,
    })
}

fn extract_reasoning(message: &Value) -> Option<String> {
    if let Some(r) = message.get("reasoning").and_then(|v| v.as_str()) {
        let trimmed = r.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    if let Some(r) = message.get("reasoning_content").and_then(|v| v.as_str()) {
        let trimmed = r.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    if let Some(details) = message.get("reasoning_details").and_then(|v| v.as_array()) {
        for item in details {
            if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                let trimmed = t.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
    }
    None
}

/// Resiliently parses tool arguments across providers:
/// handles plain objects, raw JSON strings, fenced ```json``` blocks, and double-encoded JSON.
fn parse_tool_arguments(mut raw: Value) -> Value {
    for _ in 0..2 {
        match raw {
            Value::Object(_) => return raw,
            Value::String(s) => {
                let cleaned = strip_json_fence(s.trim());
                if cleaned.is_empty() {
                    return json!({});
                }
                match serde_json::from_str::<Value>(cleaned) {
                    Ok(parsed) => raw = parsed,
                    Err(_) => return json!({}),
                }
            }
            _ => return json!({}),
        }
    }
    if raw.is_object() {
        raw
    } else {
        json!({})
    }
}

fn strip_json_fence(s: &str) -> &str {
    let trimmed = s.trim();
    if let Some(rest) = trimmed.strip_prefix("```") {
        let after_lang = rest
            .strip_prefix("json")
            .or_else(|| rest.strip_prefix("JSON"))
            .unwrap_or(rest);
        if let Some(inner) = after_lang.strip_suffix("```") {
            return inner.trim();
        }
    }
    trimmed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_openai_tool_call_response() {
        let raw = json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": null,
                    "reasoning": "First check whether telegram is installed.",
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": {
                            "name": "check_system",
                            "arguments": "{\"command\":\"which telegram-desktop\",\"label\":\"checking telegram\"}"
                        }
                    }]
                }
            }]
        });
        let resp = parse_response(&raw).unwrap();
        assert!(resp.text.is_empty());
        assert_eq!(
            resp.reasoning.as_deref(),
            Some("First check whether telegram is installed.")
        );
        assert_eq!(resp.tool_calls.len(), 1);
        assert_eq!(resp.tool_calls[0].name, "check_system");
        assert_eq!(
            resp.tool_calls[0].arguments.get("command").and_then(|v| v.as_str()),
            Some("which telegram-desktop")
        );
    }

    #[test]
    fn parses_fenced_and_double_encoded_args() {
        let fenced = Value::String("```json\n{\"command\":\"uname -a\"}\n```".into());
        assert_eq!(
            parse_tool_arguments(fenced).get("command").and_then(|v| v.as_str()),
            Some("uname -a")
        );

        let double_encoded =
            Value::String("\"{\\\"command\\\":\\\"ls -la\\\"}\"".into());
        assert_eq!(
            parse_tool_arguments(double_encoded)
                .get("command")
                .and_then(|v| v.as_str()),
            Some("ls -la")
        );

        let broken = Value::String("{not json".into());
        assert_eq!(parse_tool_arguments(broken), json!({}));
    }

    #[test]
    fn maps_reasoning_effort_for_openrouter_and_openai() {
        let mut or_body = json!({"model": "test"});
        apply_reasoning_effort(&mut or_body, ProviderKind::OpenRouter, ReasoningEffort::Max);
        assert_eq!(or_body["reasoning"]["effort"], "xhigh");

        let mut or_def = json!({"model": "test"});
        apply_reasoning_effort(&mut or_def, ProviderKind::OpenRouter, ReasoningEffort::Default);
        assert!(or_def.get("reasoning").is_none());

        let mut oai_body = json!({"model": "o4-mini"});
        apply_reasoning_effort(&mut oai_body, ProviderKind::OpenAi, ReasoningEffort::Max);
        assert_eq!(oai_body["reasoning_effort"], "high");

        let mut oai_off = json!({"model": "gpt-4.1"});
        apply_reasoning_effort(&mut oai_off, ProviderKind::OpenAi, ReasoningEffort::Off);
        assert_eq!(oai_off["reasoning_effort"], "none");
    }
}
