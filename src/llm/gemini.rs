use super::{
    format_http_error, is_reasoning_param_rejected, send_with_backoff, LlmResponse, Message, Role,
    ToolCall, ToolDef,
};
use crate::config::{Config, ReasoningEffort};
use anyhow::{Context, Result};
use reqwest::Client;
use serde_json::{json, Value};

#[allow(clippy::too_many_arguments)]
pub async fn call_with_options(
    http: &Client,
    config: &Config,
    api_key: &str,
    system_prompt: &str,
    messages: &[Message],
    tools: &[ToolDef],
    max_tokens_override: Option<u32>,
    effort: ReasoningEffort,
) -> Result<LlmResponse> {
    let base = config.effective_base_url();
    let model = config.model.strip_prefix("models/").unwrap_or(&config.model);
    let url = format!("{base}/models/{model}:generateContent");

    let mut payload = build_payload(system_prompt, messages, tools);
    if let Some(mt) = max_tokens_override {
        payload["generationConfig"]["maxOutputTokens"] = json!(mt);
    }
    apply_reasoning_effort(&mut payload, effort);

    let (mut status, mut body) = send_with_backoff("Google Gemini", &url, || {
        http.post(&url).header("x-goog-api-key", api_key).json(&payload)
    })
    .await?;

    if effort != ReasoningEffort::Default && is_reasoning_param_rejected(status, &body) {
        if let Some(gen) = payload.get_mut("generationConfig").and_then(|v| v.as_object_mut()) {
            gen.remove("thinkingConfig");
        }
        (status, body) = send_with_backoff("Google Gemini", &url, || {
            http.post(&url).header("x-goog-api-key", api_key).json(&payload)
        })
        .await?;
    }

    if !status.is_success() {
        return Err(format_http_error("Google Gemini", status, &body));
    }

    let json: Value = serde_json::from_str(&body).context("Invalid JSON from Google Gemini")?;
    parse_response(&json)
}

fn apply_reasoning_effort(body: &mut Value, effort: ReasoningEffort) {
    let budget = match effort {
        ReasoningEffort::Default => return,
        ReasoningEffort::Off => 0,
        ReasoningEffort::Minimal => 512,
        ReasoningEffort::Low => 1024,
        ReasoningEffort::Medium => 8192,
        ReasoningEffort::High => 24576,
        ReasoningEffort::Xhigh | ReasoningEffort::Max => 32768,
    };
    body["generationConfig"]["thinkingConfig"] = json!({ "thinkingBudget": budget });
}

pub fn build_payload(system_prompt: &str, messages: &[Message], tools: &[ToolDef]) -> Value {
    let mut contents = Vec::new();
    let mut i = 0;

    while i < messages.len() {
        let msg = &messages[i];
        match msg.role {
            Role::User => {
                contents.push(json!({
                    "role": "user",
                    "parts": [{ "text": msg.content }]
                }));
                i += 1;
            }
            Role::Assistant => {
                let mut parts = Vec::new();
                if !msg.content.is_empty() {
                    parts.push(json!({ "text": msg.content }));
                }
                for (ti, tc) in msg.tool_calls.iter().enumerate() {
                    let mut part = json!({
                        "functionCall": {
                            "name": tc.name,
                            "args": tc.arguments,
                        }
                    });
                    // Gemini 3.x rejects history whose first functionCall lacks its thoughtSignature.
                    let sig = tc.thought_signature.clone().or_else(|| {
                        if ti == 0 {
                            Some("skip_thought_signature_validator".to_string())
                        } else {
                            None
                        }
                    });
                    if let Some(s) = sig {
                        part["thoughtSignature"] = json!(s);
                    }
                    parts.push(part);
                }
                if !parts.is_empty() {
                    contents.push(json!({
                        "role": "model",
                        "parts": parts,
                    }));
                }
                i += 1;
            }
            Role::Tool => {
                // Gemini expects consecutive function responses bundled under a single user turn.
                let mut parts = Vec::new();
                while i < messages.len() && messages[i].role == Role::Tool {
                    let tmsg = &messages[i];
                    parts.push(json!({
                        "functionResponse": {
                            "name": tmsg.tool_name.clone().unwrap_or_else(|| "tool".to_string()),
                            "response": { "result": tmsg.content }
                        }
                    }));
                    i += 1;
                }
                contents.push(json!({
                    "role": "user",
                    "parts": parts,
                }));
            }
        }
    }

    let declarations: Vec<Value> = tools
        .iter()
        .map(|t| {
            json!({
                "name": t.name,
                "description": t.description,
                "parameters": sanitize_schema_for_gemini(&t.parameters),
            })
        })
        .collect();

    let mut body = json!({
        "system_instruction": {
            "parts": [{ "text": system_prompt }]
        },
        "contents": contents,
        "generationConfig": {
            "temperature": 0.2
        }
    });

    if !declarations.is_empty() {
        body["tools"] = json!([{ "functionDeclarations": declarations }]);
    }

    body
}

/// Strips `additionalProperties` which Gemini v1beta rejects in function schemas.
fn sanitize_schema_for_gemini(val: &Value) -> Value {
    match val {
        Value::Object(map) => {
            let mut clean = serde_json::Map::new();
            for (k, v) in map {
                if k == "additionalProperties" {
                    continue;
                }
                clean.insert(k.clone(), sanitize_schema_for_gemini(v));
            }
            Value::Object(clean)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(sanitize_schema_for_gemini).collect()),
        other => other.clone(),
    }
}

pub fn parse_response(json: &Value) -> Result<LlmResponse> {
    let parts = json
        .get("candidates")
        .and_then(|c| c.as_array())
        .and_then(|a| a.first())
        .and_then(|c| c.get("content"))
        .and_then(|c| c.get("parts"))
        .and_then(|p| p.as_array());

    let mut text_parts = Vec::new();
    let mut reasoning_parts = Vec::new();
    let mut tool_calls = Vec::new();

    if let Some(parts) = parts {
        for (idx, part) in parts.iter().enumerate() {
            if let Some(t) = part.get("text").and_then(|v| v.as_str()) {
                if !t.is_empty() {
                    if part.get("thought").and_then(|v| v.as_bool()).unwrap_or(false) {
                        reasoning_parts.push(t);
                    } else {
                        text_parts.push(t);
                    }
                }
            }
            if let Some(fc) = part.get("functionCall") {
                let name = fc
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let args = fc.get("args").cloned().unwrap_or_else(|| json!({}));
                if !name.is_empty() {
                    tool_calls.push(ToolCall {
                        id: format!("gemini_call_{idx}_{name}"),
                        name,
                        arguments: args,
                        thought_signature: part
                            .get("thoughtSignature")
                            .or_else(|| part.get("thought_signature"))
                            .and_then(|v| v.as_str())
                            .map(String::from),
                    });
                }
            }
        }
    }

    let reasoning = if reasoning_parts.is_empty() {
        None
    } else {
        Some(reasoning_parts.join("\n"))
    };

    let finish_reason = json
        .pointer("/candidates/0/finishReason")
        .and_then(|v| v.as_str())
        .map(String::from);

    Ok(LlmResponse {
        text: text_parts.join("\n"),
        reasoning,
        tool_calls,
        thinking_signature: None,
        finish_reason,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_gemini_thought_signature_and_falls_back_for_foreign_history() {
        let raw = json!({
            "candidates": [{ "content": { "parts": [
                { "functionCall": { "name": "check_system", "args": {"command": "uptime"} },
                  "thoughtSignature": "SIG_ABC" },
                { "functionCall": { "name": "web_search", "args": {"query": "x"} } }
            ]}}]
        });
        let resp = parse_response(&raw).unwrap();
        assert_eq!(resp.tool_calls[0].thought_signature.as_deref(), Some("SIG_ABC"));
        assert_eq!(resp.tool_calls[1].thought_signature, None);

        let history = vec![Message::assistant(String::new(), resp.tool_calls.clone())];
        let body = build_payload("sys", &history, &[]);
        let parts = &body["contents"][0]["parts"];
        assert_eq!(parts[0]["thoughtSignature"], "SIG_ABC");
        assert!(parts[1].get("thoughtSignature").is_none());

        // Calls from other providers (no signature) get Gemini's documented bypass on the first call.
        let foreign = vec![Message::assistant(
            String::new(),
            vec![ToolCall {
                id: "t1".into(),
                name: "check_system".into(),
                arguments: json!({}),
                thought_signature: None,
            }],
        )];
        let body2 = build_payload("sys", &foreign, &[]);
        assert_eq!(
            body2["contents"][0]["parts"][0]["thoughtSignature"],
            "skip_thought_signature_validator"
        );
    }

    #[test]
    fn parses_gemini_function_call() {
        let raw = json!({
            "candidates": [{
                "content": {
                    "parts": [{
                        "functionCall": {
                            "name": "ask_user",
                            "args": {
                                "question": "How should we install Telegram?",
                                "options": [{"label": "Flatpak", "hint": "sandboxed"}]
                            }
                        }
                    }]
                }
            }]
        });
        let resp = parse_response(&raw).unwrap();
        assert_eq!(resp.tool_calls.len(), 1);
        assert_eq!(resp.tool_calls[0].name, "ask_user");
    }

    #[test]
    fn parses_thought_text_and_empty_candidates_safely() {
        let thought = json!({
            "candidates": [{
                "content": {
                    "parts": [
                        { "text": "thinking step", "thought": true },
                        { "text": "Привет!" }
                    ]
                }
            }]
        });
        let resp = parse_response(&thought).unwrap();
        assert_eq!(resp.reasoning.as_deref(), Some("thinking step"));
        assert_eq!(resp.text, "Привет!");

        let empty = parse_response(&json!({"candidates": []})).unwrap();
        assert_eq!(empty.text, "");
        assert!(empty.tool_calls.is_empty());
    }
}
