use super::{
    format_http_error, is_reasoning_param_rejected, send_with_backoff, ChatRequest, LlmResponse,
    Message, Role, ToolCall, ToolDef, ANTHROPIC_VERSION,
};
use crate::config::ReasoningEffort;
use anyhow::{Context, Result};
use serde_json::{json, Value};

pub(crate) async fn call_with_options(req: ChatRequest<'_>) -> Result<LlmResponse> {
    let base = req.config.effective_base_url();
    let url = format!("{base}/messages");
    let api_key = req.api_key.unwrap_or("");

    let base_max = req.max_tokens_override.unwrap_or(2048);
    let mut payload =
        build_payload_cached(&req.config.model, req.system_prompt, req.messages, req.tools, base_max, true);
    apply_reasoning_effort(&mut payload, req.effort, base_max);

    async fn send_once(http: &reqwest::Client, url: &str, api_key: &str, body: &Value) -> Result<(reqwest::StatusCode, String)> {
        send_with_backoff("Anthropic", url, || {
            http.post(url)
                .header("x-api-key", api_key)
                .header("anthropic-version", ANTHROPIC_VERSION)
                .json(body)
        })
        .await
    }

    let (mut status, mut body) = send_once(req.http, &url, api_key, &payload).await?;

    if super::is_cache_control_rejected(status, &body) {
        payload =
            build_payload_cached(&req.config.model, req.system_prompt, req.messages, req.tools, base_max, false);
        apply_reasoning_effort(&mut payload, req.effort, base_max);
        (status, body) = send_once(req.http, &url, api_key, &payload).await?;
    }

    if req.effort != ReasoningEffort::Default && is_reasoning_param_rejected(status, &body) {
        if let Some(obj) = payload.as_object_mut() {
            obj.remove("thinking");
            obj.insert("max_tokens".to_string(), json!(base_max));
        }
        (status, body) = send_once(req.http, &url, api_key, &payload).await?;
    }

    if !status.is_success() {
        return Err(format_http_error("Anthropic", status, &body));
    }

    let json: Value = serde_json::from_str(&body).context("Invalid JSON from Anthropic")?;
    parse_response(&json)
}

fn apply_reasoning_effort(body: &mut Value, effort: ReasoningEffort, base_max: u32) {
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
            body["max_tokens"] = json!(budget + base_max.max(4096));
        }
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
                if let (Some(tt), Some(ts)) = (&msg.thinking_text, &msg.thinking_signature) {
                    if !tt.is_empty() && !ts.is_empty() {
                        blocks.push(json!({
                            "type": "thinking",
                            "thinking": tt,
                            "signature": ts,
                        }));
                    }
                }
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
                if !blocks.is_empty() {
                    if let Some(last) = api_messages.last_mut() {
                        if last.get("role").and_then(|r| r.as_str()) == Some("user") {
                            if let Some(Value::Array(arr)) = last.get_mut("content") {
                                arr.extend(blocks);
                                continue;
                            }
                        }
                    }
                    api_messages.push(json!({
                        "role": "user",
                        "content": blocks,
                    }));
                }
            }
        }
    }

    // Cache multi-turn history checkpoint on the second-to-last user message when >= 3 messages.
    if enable_cache && api_messages.len() >= 3 {
        let mut seen_users = 0usize;
        for m in api_messages.iter_mut().rev() {
            if m.get("role").and_then(|r| r.as_str()) == Some("user") {
                seen_users += 1;
                if seen_users == 2 {
                    match m.get_mut("content") {
                        Some(Value::Array(blocks)) => {
                            if let Some(last) = blocks.last_mut().and_then(|b| b.as_object_mut()) {
                                last.insert("cache_control".to_string(), json!({ "type": "ephemeral" }));
                            }
                        }
                        Some(Value::String(s)) => {
                            let txt = s.clone();
                            m["content"] = json!([{
                                "type": "text",
                                "text": txt,
                                "cache_control": { "type": "ephemeral" }
                            }]);
                        }
                        _ => {}
                    }
                    break;
                }
            }
        }
    }

    let mut api_tools: Vec<Value> = tools
        .iter()
        .map(|t| {
            json!({
                "name": t.name,
                "description": t.description,
                "input_schema": t.parameters,
            })
        })
        .collect();

    if enable_cache {
        if let Some(last_tool) = api_tools.last_mut().and_then(|t| t.as_object_mut()) {
            last_tool.insert("cache_control".to_string(), json!({ "type": "ephemeral" }));
        }
    }

    let system_val = if enable_cache {
        json!([{
            "type": "text",
            "text": system_prompt,
            "cache_control": { "type": "ephemeral" }
        }])
    } else {
        json!(system_prompt)
    };

    let mut body = json!({
        "model": model,
        "max_tokens": max_tokens,
        "system": system_val,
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

    let mut thinking_signature: Option<String> = None;
    if let Some(content) = json.get("content").and_then(|c| c.as_array()) {
        for block in content {
            match block.get("type").and_then(|t| t.as_str()) {
                Some("thinking") => {
                    let raw = block.get("thinking").and_then(|v| v.as_str()).unwrap_or("");
                    if !raw.is_empty() {
                        reasoning_parts.push(raw);
                    }
                    if let Some(sig) = block.get("signature").and_then(|v| v.as_str()) {
                        if !sig.is_empty() && thinking_signature.is_none() {
                            thinking_signature = Some(sig.to_string());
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
                            thought_signature: None,
                        });
                    }
                }
                _ => {}
            }
        }
    }

    let reasoning = (!reasoning_parts.is_empty()).then(|| reasoning_parts.join("\n"));

    Ok(LlmResponse {
        text: text_parts.join("\n"),
        reasoning,
        tool_calls,
        thinking_signature,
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

    #[test]
    fn attaches_ephemeral_cache_control_markers() {
        let msgs = vec![
            Message::user("first"),
            Message::assistant("ok", vec![]),
            Message::user("second"),
        ];
        let tools = vec![ToolDef {
            name: "check_system".into(),
            description: "read only".into(),
            parameters: json!({"type": "object"}),
        }];
        let body = build_payload_cached("claude-sonnet-4", "sys", &msgs, &tools, 2048, true);
        assert_eq!(body["system"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(body["tools"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(
            body["messages"][0]["content"][0]["cache_control"]["type"],
            "ephemeral"
        );
    }

    #[test]
    fn parses_thinking_blocks_and_empty_content_safely() {
        let raw = json!({
            "content": [
                { "type": "thinking", "thinking": "Step 1: check sysfs" },
                { "type": "text", "text": "Готово 🚀" }
            ]
        });
        let resp = parse_response(&raw).unwrap();
        assert_eq!(resp.reasoning.as_deref(), Some("Step 1: check sysfs"));
        assert_eq!(resp.text, "Готово 🚀");
        assert!(resp.tool_calls.is_empty());

        let empty = parse_response(&json!({"content": []})).unwrap();
        assert_eq!(empty.text, "");
        assert!(empty.reasoning.is_none());
        assert!(empty.tool_calls.is_empty());
    }

    #[test]
    fn uncached_payload_uses_plain_system_string() {
        let msgs = vec![Message::user("hi")];
        let body = build_payload_cached("claude-sonnet-4", "sys", &msgs, &[], 512, false);
        assert_eq!(body["system"], "sys");
    }
}
