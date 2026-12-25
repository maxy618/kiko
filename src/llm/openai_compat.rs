use super::{
    format_http_error, is_cache_control_rejected, is_reasoning_param_rejected, send_with_backoff,
    LlmResponse, Message, Role, ToolCall, ToolDef,
};
use crate::config::{Config, ProviderKind, ReasoningEffort};
use anyhow::{anyhow, Context, Result};
use reqwest::Client;
use serde_json::{json, Value};

#[allow(clippy::too_many_arguments)]
pub async fn call_with_options(
    http: &Client,
    config: &Config,
    api_key: Option<&str>,
    system_prompt: &str,
    messages: &[Message],
    tools: &[ToolDef],
    max_tokens_override: Option<u32>,
    effort: ReasoningEffort,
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

    let max_tokens = max_tokens_override.unwrap_or(2048);
    let enable_cache = should_enable_cache_control(config.provider, &model);
    let mut payload = build_payload_cached(&model, system_prompt, messages, tools, max_tokens, enable_cache);
    apply_reasoning_effort(&mut payload, config.provider, effort);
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

    if enable_cache && is_cache_control_rejected(status, &body) {
        payload = build_payload_cached(&model, system_prompt, messages, tools, max_tokens, false);
        apply_reasoning_effort(&mut payload, config.provider, effort);
        (status, body) = send_once(&payload).await?;
    }

    if effort != ReasoningEffort::Default && is_reasoning_param_rejected(status, &body) {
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

pub fn should_enable_cache_control(provider: ProviderKind, model: &str) -> bool {
    if provider != ProviderKind::OpenRouter {
        return false;
    }
    let m = model.to_ascii_lowercase();
    m.starts_with("anthropic/") || m.starts_with("google/") || m.starts_with("openai/")
}

fn is_openai_reasoning_model(model: &str) -> bool {
    let base = model.rsplit('/').next().unwrap_or(model).to_ascii_lowercase();
    base.starts_with("o1")
        || base.starts_with("o3")
        || base.starts_with("o4")
        || base.starts_with("gpt-5")
}

pub fn apply_reasoning_effort(body: &mut Value, provider: ProviderKind, effort: ReasoningEffort) {
    let Some(val) = effort.api_value() else {
        return;
    };
    if provider == ProviderKind::OpenRouter {
        body["reasoning"] = json!({ "effort": val });
    } else {
        let mapped = match effort {
            ReasoningEffort::Max => "xhigh",
            _ => val,
        };
        body["reasoning_effort"] = json!(mapped);
    }
}

pub fn build_payload_cached(
    model: &str,
    system_prompt: &str,
    messages: &[Message],
    tools: &[ToolDef],
    max_tokens: u32,
    enable_cache: bool,
) -> Value {
    let sys_content = if enable_cache {
        json!([{
            "type": "text",
            "text": system_prompt,
            "cache_control": { "type": "ephemeral" }
        }])
    } else {
        json!(system_prompt)
    };
    let mut api_messages = vec![json!({
        "role": "system",
        "content": sys_content,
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

    if enable_cache && api_messages.len() >= 4 {
        // Checkpoint the last prior tool/user message before the current trailing turn.
        let end = api_messages.len().saturating_sub(1);
        for m in api_messages[1..end].iter_mut().rev() {
            let role = m.get("role").and_then(|r| r.as_str());
            if matches!(role, Some("user") | Some("tool")) {
                if let Some(Value::String(s)) = m.get("content") {
                    let txt = s.clone();
                    m["content"] = json!([{
                        "type": "text",
                        "text": txt,
                        "cache_control": { "type": "ephemeral" }
                    }]);
                    break;
                }
            }
        }
    }

    let mut body = json!({
        "model": model,
        "messages": api_messages,
    });
    if is_openai_reasoning_model(model) {
        body["max_completion_tokens"] = json!(max_tokens);
    } else {
        body["temperature"] = json!(0.2);
        body["max_tokens"] = json!(max_tokens);
    }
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
                    thought_signature: None,
                });
            }
        }
    }

    let finish_reason = choice
        .get("finish_reason")
        .and_then(|v| v.as_str())
        .map(String::from);

    Ok(LlmResponse {
        text,
        reasoning,
        tool_calls,
        thinking_signature: None,
        finish_reason,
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
                    Err(e) => {
                        return json!({
                            "__parse_error": format!("Invalid/truncated tool JSON ({e}). Re-issue with valid JSON arguments.")
                        });
                    }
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
        let parsed_broken = parse_tool_arguments(broken);
        assert!(parsed_broken.get("__parse_error").is_some(), "expected __parse_error: {parsed_broken}");
    }

    #[test]
    fn maps_reasoning_effort_for_openrouter_and_openai() {
        let mut or_xhigh = json!({"model": "test"});
        apply_reasoning_effort(&mut or_xhigh, ProviderKind::OpenRouter, ReasoningEffort::Xhigh);
        assert_eq!(or_xhigh["reasoning"]["effort"], "xhigh");

        let mut or_max = json!({"model": "test"});
        apply_reasoning_effort(&mut or_max, ProviderKind::OpenRouter, ReasoningEffort::Max);
        assert_eq!(or_max["reasoning"]["effort"], "max");

        let mut or_min = json!({"model": "test"});
        apply_reasoning_effort(&mut or_min, ProviderKind::OpenRouter, ReasoningEffort::Minimal);
        assert_eq!(or_min["reasoning"]["effort"], "minimal");

        let mut or_def = json!({"model": "test"});
        apply_reasoning_effort(&mut or_def, ProviderKind::OpenRouter, ReasoningEffort::Default);
        assert!(or_def.get("reasoning").is_none());

        let mut oai_body = json!({"model": "o4-mini"});
        apply_reasoning_effort(&mut oai_body, ProviderKind::OpenAi, ReasoningEffort::Max);
        assert_eq!(oai_body["reasoning_effort"], "xhigh");

        let mut oai_off = json!({"model": "gpt-4.1"});
        apply_reasoning_effort(&mut oai_off, ProviderKind::OpenAi, ReasoningEffort::Off);
        assert_eq!(oai_off["reasoning_effort"], "none");
    }

    #[test]
    fn enables_openrouter_anthropic_prompt_cache_only() {
        assert!(should_enable_cache_control(ProviderKind::OpenRouter, "anthropic/claude-sonnet-4"));
        assert!(!should_enable_cache_control(ProviderKind::OpenRouter, "nvidia/nemotron-3.5-super-vl:free"));
        assert!(!should_enable_cache_control(ProviderKind::OpenAi, "gpt-4.1"));

        let msgs = vec![
            Message::user("first"),
            Message::assistant("ok", vec![]),
            Message::tool_result("c1", "check_system", "output"),
            Message::user("second"),
        ];
        let body = build_payload_cached("anthropic/claude-sonnet-4", "sys", &msgs, &[], 2048, true);
        assert_eq!(body["messages"][0]["content"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(body["messages"][3]["content"][0]["cache_control"]["type"], "ephemeral");

        let plain = build_payload_cached("nvidia/nemotron-3.5-super-vl:free", "sys", &msgs, &[], 2048, false);
        assert_eq!(plain["messages"][0]["content"], "sys");
    }

    #[test]
    fn parses_empty_choices_and_unicode_tool_arguments() {
        let empty = json!({"choices": []});
        let resp = parse_response(&empty);
        assert!(resp.is_err());

        let unicode_tc = json!({
            "choices": [{
                "message": {
                    "content": "проверяю",
                    "tool_calls": [{
                        "id": "call_ru",
                        "type": "function",
                        "function": {
                            "name": "ask_user",
                            "arguments": "{\"question\":\"Какой способ установки? 🚀\"}"
                        }
                    }]
                }
            }]
        });
        let parsed = parse_response(&unicode_tc).unwrap();
        assert_eq!(parsed.tool_calls.len(), 1);
        assert_eq!(
            parsed.tool_calls[0].arguments["question"],
            "Какой способ установки? 🚀"
        );
    }

    #[test]
    fn malformed_tool_args_fallback_to_empty_object() {
        let bad = json!({
            "choices": [{
                "message": {
                    "content": null,
                    "tool_calls": [{
                        "id": "call_bad",
                        "type": "function",
                        "function": { "name": "check_system", "arguments": "{not valid json" }
                    }]
                }
            }]
        });
        let parsed = parse_response(&bad).unwrap();
        assert_eq!(parsed.tool_calls.len(), 1);
        assert!(parsed.tool_calls[0].arguments.is_object());
    }
}
