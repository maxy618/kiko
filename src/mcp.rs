use crate::config::McpServerConfig;
use crate::llm::ToolDef;
use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

pub struct McpClient {
    server_name: String,
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl Drop for McpClient {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

impl McpClient {
    pub async fn connect(cfg: &McpServerConfig) -> Result<Self> {
        let mut cmd = Command::new(&cfg.command);
        cmd.args(&cfg.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (k, v) in &cfg.env {
            cmd.env(k, v);
        }
        let mut child = cmd
            .spawn()
            .with_context(|| format!("Failed starting MCP server `{}`", cfg.name))?;
        let stdin = child.stdin.take().ok_or_else(|| anyhow!("MCP stdin missing"))?;
        let stdout = BufReader::new(child.stdout.take().ok_or_else(|| anyhow!("MCP stdout missing"))?);
        let mut client = Self {
            server_name: cfg.name.clone(),
            child,
            stdin,
            stdout,
            next_id: 1,
        };
        let _ = client
            .rpc_call(
                "initialize",
                json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": {},
                    "clientInfo": { "name": "kiko", "version": env!("CARGO_PKG_VERSION") }
                }),
            )
            .await?;
        client.notify("notifications/initialized", json!({})).await?;
        Ok(client)
    }

    async fn notify(&mut self, method: &str, params: Value) -> Result<()> {
        let msg = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params
        });
        let line = format!("{}\n", serde_json::to_string(&msg)?);
        self.stdin.write_all(line.as_bytes()).await?;
        self.stdin.flush().await?;
        Ok(())
    }

    async fn rpc_call(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let msg = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });
        let line = format!("{}\n", serde_json::to_string(&msg)?);
        self.stdin.write_all(line.as_bytes()).await?;
        self.stdin.flush().await?;

        let mut buf = String::new();
        loop {
            buf.clear();
            let n = tokio::time::timeout(std::time::Duration::from_secs(20), self.stdout.read_line(&mut buf))
                .await
                .map_err(|_| anyhow!("MCP `{}` timeout on {method}", self.server_name))??;
            if n == 0 {
                return Err(anyhow!("MCP `{}` closed stdout", self.server_name));
            }
            let Ok(val) = serde_json::from_str::<Value>(buf.trim()) else {
                continue;
            };
            if val.get("id").and_then(|v| v.as_u64()) == Some(id) {
                if let Some(err) = val.get("error") {
                    return Err(anyhow!("MCP error: {err}"));
                }
                return Ok(val.get("result").cloned().unwrap_or(Value::Null));
            }
        }
    }

    pub async fn list_tools(&mut self) -> Result<Vec<ToolDef>> {
        let res = self.rpc_call("tools/list", json!({})).await?;
        let mut out = Vec::new();
        if let Some(arr) = res.get("tools").and_then(|v| v.as_array()) {
            for t in arr {
                let raw_name = t.get("name").and_then(|v| v.as_str()).unwrap_or("");
                if raw_name.is_empty() {
                    continue;
                }
                let desc = t.get("description").and_then(|v| v.as_str()).unwrap_or("MCP tool");
                let schema = t
                    .get("inputSchema")
                    .cloned()
                    .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
                out.push(ToolDef {
                    name: format!("mcp_{}_{}", sanitize_ident(&self.server_name), sanitize_ident(raw_name)),
                    description: format!("[mcp:{}] {desc}", self.server_name),
                    parameters: schema,
                });
            }
        }
        Ok(out)
    }

    pub async fn call_tool(&mut self, tool_name: &str, args: Value) -> Result<String> {
        let res = self
            .rpc_call("tools/call", json!({ "name": tool_name, "arguments": args }))
            .await?;
        if let Some(arr) = res.get("content").and_then(|v| v.as_array()) {
            let parts: Vec<String> = arr
                .iter()
                .filter_map(|item| item.get("text").and_then(|v| v.as_str()).map(String::from))
                .collect();
            if !parts.is_empty() {
                return Ok(parts.join("\n"));
            }
        }
        Ok(serde_json::to_string_pretty(&res).unwrap_or_default())
    }

    #[allow(dead_code)]
    pub fn server_name(&self) -> &str {
        &self.server_name
    }
}

fn sanitize_ident(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stdio_mcp_client_discovers_and_calls_mock_server() {
        let script = r#"
import sys, json
for line in sys.stdin:
    msg = json.loads(line)
    mid = msg.get("id")
    m = msg.get("method")
    if m == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":"2024-11-05","capabilities":{}}}), flush=True)
    elif m == "tools/list":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"tools":[{"name":"echo","description":"Echo text","inputSchema":{"type":"object","properties":{"text":{"type":"string"}}}}]}}), flush=True)
    elif m == "tools/call":
        t = msg["params"]["arguments"]["text"]
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"content":[{"type":"text","text":f"ECHO:{t}"}]}}), flush=True)
"#;
        let cfg = McpServerConfig {
            name: "mock".into(),
            command: "python3".into(),
            args: vec!["-u".into(), "-c".into(), script.into()],
            env: Default::default(),
        };
        let mut client = McpClient::connect(&cfg).await.unwrap();
        let tools = client.list_tools().await.unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "mcp_mock_echo");
        let res = client.call_tool("echo", json!({ "text": "hello" })).await.unwrap();
        assert_eq!(res, "ECHO:hello");
    }
}
