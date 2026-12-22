use super::{
    format_http_error, is_reasoning_param_rejected, send_with_backoff, LlmResponse, Message, Role,
    ToolCall, ToolDef,
};
use crate::config::{Config, ReasoningEffort};
use anyhow::{Context, Result};
use reqwest::Client;
use serde_json::{json, Value};

pub async fn call(
    http: &Client,
    config: &Config,
    api_key: &str,
    system_prompt: &str,
    messages: &[Message],
    tools: &[ToolDef],
) -> Result<LlmResponse> {
    let base = config.effective_base_url();
    let url = format!("{base}/messages");

    let mut payload = build_payload(&config.model, system_prompt, messages, tools);
    apply_reasoning_effort(&mut payload, config.reasoning_effort);

    let (mut status, mut body) = send_with_backoff("Anthropic", &url, || {
        http.post(&url)
            .header("x-api-key", api_key)
            .header("anthropic-version", "2023-06-01")
            .json(&payload)
    })
    .await?;

    if config.reasoning_effort != ReasoningEffort::Default
        && is_reasoning_param_rejected(status, &body)
    {
        if let Some(obj) = payload.as_object_mut() {
            obj.remove("thinking");
            obj.insert("max_tokens".to_string(), json!(4096));
        }
        (status, body) = send_with_backoff("Anthropic", &url, || {
            http.post(&url)
                .header("x-api-key", api_key)
                .header("anthropic-version", "2023-06-01")
                .json(&payload)
        })
        .await?;
    }

    if !status.is_success() {
        return Err(format_http_error("Anthropic", status, &body));
    }

    let json: Value = serde_json::from_str(&body).context("Invalid JSON from Anthropic")?;
    parse_response(&json)
}

fn apply_reasoning_effort(body: &mut Value, effort: ReasoningEffort) {
    match effort {
        ReasoningEffort::Default => {}
        ReasoningEffort::Off => {
            body["thinking"] = json!({ "type": "disabled" });
        }
        other => {
            let budget = match other {
                ReasoningEffort::Minimal => 1024,
                ReasoningEffort::Low => 2048,
                ReasoningEffort::Medium => 6144,
                ReasoningEffort::High => 16384,
                ReasoningEffort::Xhigh => 24576,
                ReasoningEffort::Max => 32768,
                _ => unreachable!(),
            };
            body["thinking"] = json!({ "type": "enabled", "budget_tokens": budget });
            body["max_tokens"] = json!(budget + 4096);
        }
    }
}

pub fn build_payload(
    model: &str,
    system_prompt: &str,
    messages: &[Message],
    tools: &[ToolDef],
) -> Value {
    let mut api_messages = Vec::new();
    let mut i = 0;

    while i < messages.len() {
        let msg = &messages[i];
        match msg.role {
            Role::User => {
                api_messages.push(json!({
                    "role": "user",
                    "content": msg.content,
                }));
                i += 1;
            }
            Role::Assistant => {
                let mut blocks = Vec::new();
                if !msg.content.is_empty() {
                    blocks.push(json!({
                        "type": "text",
                        "text": msg.content,
                    }));
                }
                for tc in &msg.tool_calls {
                    blocks.push(json!({
                        "type": "tool_use",
                        "id": tc.id,
                        "name": tc.name,
                        "input": tc.arguments,
                    }));
                }
                if !blocks.is_empty() {
                    api_messages.push(json!({
                        "role": "assistant",
                        "content": blocks,
                    }));
                }
                i += 1;
            }
            Role::Tool => {
                let mut blocks = Vec::new();
                while i < messages.len() && messages[i].role == Role::Tool {
                    let tmsg = &messages[i];
                    blocks.push(json!({
                        "type": "tool_result",
                        "tool_use_id": tmsg.tool_call_id.clone().unwrap_or_default(),
                        "content": tmsg.content,
                    }));
                    i += 1;
                }
                api_messages.push(json!({
                    "role": "user",
                    "content": blocks,
                }));
            }
        }
    }

    let api_tools: Vec<Value> = tools
        .iter()
        .map(|t| {
            json!({
                "name": t.name,
                "description": t.description,
                "input_schema": t.parameters,
            })
        })
        .collect();

    let mut body = json!({
        "model": model,
        "max_tokens": 2048,
        "system": system_prompt,
        "messages": api_messages,
    });
    if !api_tools.is_empty() {
        body["tools"] = Value::Array(api_tools);
    }
    body
}

pub fn parse_response(json: &Value) -> Result<LlmResponse> {
    let mut text_parts = Vec::new();
    let mut reasoning_parts = Vec::new();
    let mut tool_calls = Vec::new();

    if let Some(content) = json.get("content").and_then(|c| c.as_array()) {
        for block in content {
            match block.get("type").and_then(|t| t.as_str()) {
                Some("thinking") => {
                    if let Some(t) = block.get("thinking").and_then(|v| v.as_str()) {
                        if !t.trim().is_empty() {
                            reasoning_parts.push(t.trim());
                        }
                    }
                }
                Some("text") => {
                    if let Some(t) = block.get("text").and_then(|v| v.as_str()) {
                        if !t.is_empty() {
                            text_parts.push(t);
                        }
                    }
                }
                Some("tool_use") => {
                    let id = block
                        .get("id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("anthropic_call")
                        .to_string();
                    let name = block
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let input = block.get("input").cloned().unwrap_or_else(|| json!({}));
                    if !name.is_empty() {
                        tool_calls.push(ToolCall {
                            id,
                            name,
                            arguments: input,
                        });
                    }
                }
                _ => {}
            }
        }
    }

    let reasoning = if reasoning_parts.is_empty() {
        None
    } else {
        Some(reasoning_parts.join("\n"))
    };

    Ok(LlmResponse {
        text: text_parts.join("\n"),
        reasoning,
        tool_calls,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_anthropic_tool_use() {
        let raw = json!({
            "content": [
                { "type": "text", "text": "Checking first." },
                { "type": "tool_use", "id": "toolu_1", "name": "check_system", "input": { "command": "flatpak list", "label": "checking flatpak" } }
            ]
        });
        let resp = parse_response(&raw).unwrap();
        assert_eq!(resp.text, "Checking first.");
        assert_eq!(resp.tool_calls.len(), 1);
        assert_eq!(resp.tool_calls[0].id, "toolu_1");
        assert_eq!(resp.tool_calls[0].name, "check_system");
    }
}
