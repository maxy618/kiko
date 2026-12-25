use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::process::{Child, Command};

const BROWSER_CANDIDATES: &[&str] = &[
    "google-chrome",
    "google-chrome-stable",
    "chromium",
    "chromium-browser",
    "brave-browser",
    "microsoft-edge",
];

pub fn find_browser_binary() -> Option<String> {
    for bin in BROWSER_CANDIDATES {
        if crate::sysprobe::command_exists(bin) {
            return Some((*bin).to_string());
        }
    }
    None
}

/// Minimal pure-Rust RFC 6455 client WebSocket over TCP (supports frames up to 16 MB).
struct WsClient {
    stream: TcpStream,
}

impl WsClient {
    async fn connect(ws_url: &str) -> Result<Self> {
        let stripped = ws_url
            .strip_prefix("ws://")
            .ok_or_else(|| anyhow!("Unsupported ws scheme: {ws_url}"))?;
        let (host_port, path_part) = match stripped.split_once('/') {
            Some((hp, rest)) => (hp, format!("/{rest}")),
            None => (stripped, "/".to_string()),
        };
        let mut stream = TcpStream::connect(host_port)
            .await
            .with_context(|| format!("CDP WS connect failed: {host_port}"))?;
        let req = format!(
            "GET {path_part} HTTP/1.1\r\n\
             Host: {host_port}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).await?;
        let mut hdr = Vec::with_capacity(512);
        let mut b = [0u8; 1];
        while !hdr.ends_with(b"\r\n\r\n") {
            let n = stream.read(&mut b).await?;
            if n == 0 {
                return Err(anyhow!("WS handshake closed early"));
            }
            hdr.push(b[0]);
            if hdr.len() > 8192 {
                return Err(anyhow!("WS handshake headers too large"));
            }
        }
        let hdr_str = String::from_utf8_lossy(&hdr);
        if !hdr_str.contains(" 101 ") {
            return Err(anyhow!("WS upgrade rejected: {}", hdr_str.lines().next().unwrap_or("")));
        }
        Ok(Self { stream })
    }

    async fn send_text(&mut self, text: &str) -> Result<()> {
        self.send_frame(0x1, text.as_bytes()).await
    }

    async fn send_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<()> {
        let mut frame = Vec::with_capacity(payload.len() + 14);
        frame.push(0x80 | opcode);
        let len = payload.len();
        if len <= 125 {
            frame.push(0x80 | (len as u8));
        } else if len <= 65_535 {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(len as u64).to_be_bytes());
        }
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0x5a5a_1234);
        let mask = seed.to_be_bytes();
        frame.extend_from_slice(&mask);
        for (i, byte) in payload.iter().enumerate() {
            frame.push(byte ^ mask[i & 3]);
        }
        self.stream.write_all(&frame).await?;
        Ok(())
    }

    async fn recv_text(&mut self) -> Result<String> {
        let mut message = Vec::new();
        loop {
            let mut h2 = [0u8; 2];
            self.stream.read_exact(&mut h2).await?;
            let fin = (h2[0] & 0x80) != 0;
            let opcode = h2[0] & 0x0f;
            let masked = (h2[1] & 0x80) != 0;
            let mut len = (h2[1] & 0x7f) as u64;
            if len == 126 {
                let mut ext = [0u8; 2];
                self.stream.read_exact(&mut ext).await?;
                len = u16::from_be_bytes(ext) as u64;
            } else if len == 127 {
                let mut ext = [0u8; 8];
                self.stream.read_exact(&mut ext).await?;
                len = u64::from_be_bytes(ext);
            }
            if len > 16 * 1024 * 1024 {
                return Err(anyhow!("WS frame too large ({len} bytes)"));
            }
            let mask = if masked {
                let mut m = [0u8; 4];
                self.stream.read_exact(&mut m).await?;
                Some(m)
            } else {
                None
            };
            let mut data = vec![0u8; len as usize];
            if len > 0 {
                self.stream.read_exact(&mut data).await?;
            }
            if let Some(m) = mask {
                for (i, b) in data.iter_mut().enumerate() {
                    *b ^= m[i & 3];
                }
            }
            match opcode {
                0x8 => return Err(anyhow!("CDP WebSocket closed")),
                0x9 => {
                    let _ = self.send_frame(0xA, &data).await;
                }
                0xA => {}
                0x0 | 0x1 | 0x2 => {
                    message.extend_from_slice(&data);
                    if fin {
                        return Ok(String::from_utf8_lossy(&message).into_owned());
                    }
                }
                _ => {}
            }
        }
    }
}

/// Headless text-first Chrome CDP playtester designed so non-vision models test web UIs cleanly.
pub struct BrowserSession {
    child: Child,
    profile_dir: PathBuf,
    ws: WsClient,
    next_id: u64,
    console_errors: Vec<String>,
    network_errors: Vec<String>,
}

impl Drop for BrowserSession {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
        let _ = std::fs::remove_dir_all(&self.profile_dir);
    }
}

impl BrowserSession {
    pub async fn open(url: &str) -> Result<Self> {
        let bin = find_browser_binary().ok_or_else(|| {
            anyhow!("No Chromium/Chrome binary found in PATH (tried google-chrome, chromium, brave-browser)")
        })?;
        let profile_dir = std::env::temp_dir().join(format!(
            "kiko_playtest_{}_{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&profile_dir)?;

        let mut child = Command::new(&bin)
            .args([
                "--headless=new",
                "--remote-debugging-port=0",
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-gpu",
                "--disable-dev-shm-usage",
                "--window-size=1280,800",
                &format!("--user-data-dir={}", profile_dir.display()),
                "about:blank",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("Failed launching {bin}"))?;

        let stderr = child.stderr.take().ok_or_else(|| anyhow!("Missing browser stderr"))?;
        let mut lines = BufReader::new(stderr).lines();
        let browser_ws = tokio::time::timeout(Duration::from_secs(12), async {
            while let Ok(Some(line)) = lines.next_line().await {
                if let Some(pos) = line.find("ws://") {
                    return Ok(line[pos..].trim().to_string());
                }
            }
            Err(anyhow!("Browser exited without printing DevTools WS URL"))
        })
        .await
        .map_err(|_| anyhow!("Timed out waiting for headless browser DevTools endpoint"))??;

        let port = browser_ws
            .split(':')
            .nth(2)
            .and_then(|rest| rest.split('/').next())
            .ok_or_else(|| anyhow!("Could not parse DevTools port from {browser_ws}"))?;

        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(6))
            .build()?;
        let list_url = format!("http://127.0.0.1:{port}/json/list");
        let targets: Value = http.get(&list_url).send().await?.json().await?;
        let page_ws = targets
            .as_array()
            .and_then(|arr| {
                arr.iter()
                    .find(|t| t.get("type").and_then(|v| v.as_str()) == Some("page"))
                    .and_then(|t| t.get("webSocketDebuggerUrl").and_then(|v| v.as_str()))
            })
            .ok_or_else(|| anyhow!("No CDP page target found"))?
            .to_string();

        let ws = WsClient::connect(&page_ws).await?;
        let mut sess = Self {
            child,
            profile_dir,
            ws,
            next_id: 1,
            console_errors: Vec::new(),
            network_errors: Vec::new(),
        };
        for domain in ["Page.enable", "Runtime.enable", "Network.enable"] {
            let _ = sess.cdp(domain, json!({})).await;
        }
        sess.cdp("Page.navigate", json!({ "url": url })).await?;
        tokio::time::sleep(Duration::from_millis(650)).await;
        Ok(sess)
    }

    async fn cdp(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let payload = json!({ "id": id, "method": method, "params": params });
        self.ws.send_text(&payload.to_string()).await?;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(12);
        loop {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            if rem.is_zero() {
                return Err(anyhow!("CDP timeout on {method}"));
            }
            let raw = tokio::time::timeout(rem, self.ws.recv_text()).await??;
            let Ok(msg) = serde_json::from_str::<Value>(&raw) else { continue };
            if msg.get("id").and_then(|v| v.as_u64()) == Some(id) {
                if let Some(err) = msg.get("error") {
                    return Err(anyhow!("CDP error ({method}): {err}"));
                }
                return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
            }
            self.capture_event(&msg);
        }
    }

    fn capture_event(&mut self, msg: &Value) {
        let Some(method) = msg.get("method").and_then(|v| v.as_str()) else { return };
        let params = msg.get("params").unwrap_or(&Value::Null);
        match method {
            "Runtime.exceptionThrown" => {
                let text = params
                    .pointer("/exceptionDetails/exception/description")
                    .or_else(|| params.pointer("/exceptionDetails/text"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("Uncaught exception");
                self.console_errors.push(format!("exception: {}", text.chars().take(220).collect::<String>()));
            }
            "Runtime.consoleAPICalled" => {
                if params.get("type").and_then(|v| v.as_str()) == Some("error") {
                    let msg = params
                        .get("args")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|a| a.get("value").and_then(|v| v.as_str()).or_else(|| a.get("description").and_then(|v| v.as_str())))
                                .collect::<Vec<_>>()
                                .join(" ")
                        })
                        .unwrap_or_default();
                    if !msg.is_empty() {
                        self.console_errors.push(format!("console.error: {}", msg.chars().take(220).collect::<String>()));
                    }
                }
            }
            "Network.responseReceived" => {
                let status = params.pointer("/response/status").and_then(|v| v.as_u64()).unwrap_or(200);
                if status >= 400 {
                    let url = params.pointer("/response/url").and_then(|v| v.as_str()).unwrap_or("");
                    self.network_errors.push(format!("HTTP {status}: {url}"));
                }
            }
            _ => {}
        }
        if self.console_errors.len() > 20 {
            self.console_errors.drain(0..self.console_errors.len() - 20);
        }
        if self.network_errors.len() > 20 {
            self.network_errors.drain(0..self.network_errors.len() - 20);
        }
    }

    /// Produces a compact text-only DOM + interactive element snapshot for non-vision models.
    pub async fn snapshot(&mut self) -> Result<String> {
        let js = r#"(() => {
            document.querySelectorAll('[data-kiko-ref]').forEach(el => el.removeAttribute('data-kiko-ref'));
            const sel = 'a,button,input,textarea,select,[role=button],[role=link],[role=checkbox],[role=tab],[contenteditable=true]';
            const els = Array.from(document.querySelectorAll(sel));
            const items = [];
            let i = 1;
            for (const el of els) {
                if (items.length >= 80) break;
                const r = el.getBoundingClientRect();
                const st = window.getComputedStyle(el);
                if (r.width === 0 || r.height === 0 || st.visibility === 'hidden' || st.display === 'none') continue;
                const ref = 'e' + i++;
                el.setAttribute('data-kiko-ref', ref);
                const role = el.getAttribute('role') || el.tagName.toLowerCase();
                const label = (el.getAttribute('aria-label') || el.innerText || el.value || el.placeholder || el.name || '').replace(/\s+/g,' ').trim().slice(0, 60);
                const dis = el.disabled ? ' disabled' : '';
                const val = (el.tagName === 'INPUT' || el.tagName === 'TEXTAREA' || el.tagName === 'SELECT') && el.value ? ` val="${String(el.value).slice(0,40)}"` : '';
                items.push(`[${ref}] ${role} "${label}" (${Math.round(r.left+r.width/2)},${Math.round(r.top+r.height/2)})${val}${dis}`);
            }
            const headings = Array.from(document.querySelectorAll('h1,h2,h3')).slice(0, 12).map(h => h.innerText.replace(/\s+/g,' ').trim()).filter(Boolean);
            const bodyText = (document.body ? document.body.innerText : '').replace(/\s+/g, ' ').trim().slice(0, 1600);
            const active = document.activeElement && document.activeElement.getAttribute('data-kiko-ref') || '';
            return JSON.stringify({
                url: location.href,
                title: document.title,
                viewport: `${window.innerWidth}x${window.innerHeight}`,
                active,
                headings,
                items,
                bodyText
            });
        })()"#;

        let res = self
            .cdp("Runtime.evaluate", json!({ "expression": js, "returnByValue": true }))
            .await?;
        let raw_json = res
            .pointer("/result/value")
            .and_then(|v| v.as_str())
            .unwrap_or("{}");
        let parsed: Value = serde_json::from_str(raw_json).unwrap_or(Value::Null);

        let mut out = String::new();
        out.push_str(&format!(
            "URL: {}\nTitle: {} | Viewport: {}\n",
            parsed.get("url").and_then(|v| v.as_str()).unwrap_or(""),
            parsed.get("title").and_then(|v| v.as_str()).unwrap_or(""),
            parsed.get("viewport").and_then(|v| v.as_str()).unwrap_or(""),
        ));
        if let Some(a) = parsed.get("active").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
            out.push_str(&format!("Focused: [{a}]\n"));
        }
        if !self.console_errors.is_empty() {
            out.push_str(&format!("Console errors ({}): {}\n", self.console_errors.len(), self.console_errors.join(" | ")));
        }
        if !self.network_errors.is_empty() {
            out.push_str(&format!("Network errors ({}): {}\n", self.network_errors.len(), self.network_errors.join(" | ")));
        }
        if let Some(heads) = parsed.get("headings").and_then(|v| v.as_array()) {
            let list: Vec<&str> = heads.iter().filter_map(|v| v.as_str()).collect();
            if !list.is_empty() {
                out.push_str(&format!("\nHeadings: {}\n", list.join(" | ")));
            }
        }
        if let Some(items) = parsed.get("items").and_then(|v| v.as_array()) {
            out.push_str(&format!("\nInteractive elements ({}):\n", items.len()));
            for item in items.iter().take(60) {
                if let Some(s) = item.as_str() {
                    out.push_str(&format!("  {s}\n"));
                }
            }
        }
        if let Some(text) = parsed.get("bodyText").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
            out.push_str(&format!("\nVisible text:\n{text}\n"));
        }
        Ok(out)
    }

    pub async fn act(&mut self, actions: &[Value], mut on_step: impl FnMut(String)) -> Result<String> {
        let mut log = Vec::new();
        for a in actions {
            let kind = a.get("type").and_then(|v| v.as_str()).unwrap_or("");
            let ref_id = a.get("ref").and_then(|v| v.as_str());
            match kind {
                "click_left" | "click_right" | "double_click" => {
                    on_step(format!("{kind} {}", ref_id.unwrap_or("xy")));
                    let (x, y) = self.resolve_xy(ref_id, a).await?;
                    let button = if kind == "click_right" { "right" } else { "left" };
                    let count = if kind == "double_click" { 2 } else { 1 };
                    for ev_type in ["mousePressed", "mouseReleased"] {
                        let _ = self
                            .cdp(
                                "Input.dispatchMouseEvent",
                                json!({ "type": ev_type, "x": x, "y": y, "button": button, "clickCount": count }),
                            )
                            .await;
                    }
                    log.push(format!("{kind} ({x:.0},{y:.0})"));
                }
                "type" => {
                    let text = a.get("text").and_then(|v| v.as_str()).unwrap_or("");
                    let clear = a.get("clear").and_then(|v| v.as_bool()).unwrap_or(false);
                    on_step(format!("type {}", ref_id.unwrap_or("focused")));
                    if let Some(r) = ref_id {
                        let ref_lit = serde_json::to_string(r).unwrap_or_else(|_| "\"\"".into());
                        let js = format!(
                            "(() => {{ const el = document.querySelector(`[data-kiko-ref=${{{ref_lit}}}]`); if (el) {{ el.focus(); {} }} }})()",
                            if clear { "el.value = ''; el.dispatchEvent(new Event('input', {bubbles:true}));" } else { "" }
                        );
                        let _ = self.cdp("Runtime.evaluate", json!({ "expression": js })).await;
                    } else if clear {
                        let js = "(() => { const el = document.activeElement; if (el && 'value' in el) { el.value = ''; el.dispatchEvent(new Event('input', {bubbles:true})); } })()";
                        let _ = self.cdp("Runtime.evaluate", json!({ "expression": js })).await;
                    }
                    let _ = self.cdp("Input.insertText", json!({ "text": text })).await;
                    log.push(format!("type({} chars)", text.chars().count()));
                }
                "press_key" => {
                    let key = a.get("key").and_then(|v| v.as_str()).unwrap_or("Enter");
                    on_step(format!("key {key}"));
                    let (code, vk, text) = match key {
                        "Enter" => ("Enter", 13, Some("\r")),
                        "Tab" => ("Tab", 9, None),
                        "Backspace" => ("Backspace", 8, None),
                        "Escape" => ("Escape", 27, None),
                        "Space" | " " => ("Space", 32, Some(" ")),
                        "ArrowUp" => ("ArrowUp", 38, None),
                        "ArrowDown" => ("ArrowDown", 40, None),
                        "ArrowLeft" => ("ArrowLeft", 37, None),
                        "ArrowRight" => ("ArrowRight", 39, None),
                        other => (other, 0, None),
                    };
                    for ev_type in ["keyDown", "keyUp"] {
                        let mut params = json!({
                            "type": ev_type,
                            "key": key,
                            "code": code,
                            "windowsVirtualKeyCode": vk,
                        });
                        if ev_type == "keyDown" {
                            if let Some(t) = text {
                                params["text"] = json!(t);
                            }
                        }
                        let _ = self.cdp("Input.dispatchKeyEvent", params).await;
                    }
                    log.push(format!("press_key({key})"));
                }
                "scroll" => {
                    let dx = a.get("dx").and_then(|v| v.as_f64()).unwrap_or(0.0);
                    let dy = a.get("dy").and_then(|v| v.as_f64()).unwrap_or(400.0);
                    on_step(format!("scroll dy={dy:.0}"));
                    let _ = self
                        .cdp("Runtime.evaluate", json!({ "expression": format!("window.scrollBy({dx}, {dy})") }))
                        .await;
                    log.push(format!("scroll({dx:.0},{dy:.0})"));
                }
                "wait" => {
                    let ms = a.get("ms").and_then(|v| v.as_u64()).unwrap_or(500).min(15_000);
                    on_step(format!("wait {ms}ms"));
                    tokio::time::sleep(Duration::from_millis(ms)).await;
                    log.push(format!("wait({ms}ms)"));
                }
                "goto" => {
                    let url = a.get("url").and_then(|v| v.as_str()).unwrap_or("");
                    on_step(format!("goto {url}"));
                    self.cdp("Page.navigate", json!({ "url": url })).await?;
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    log.push(format!("goto({url})"));
                }
                "eval_js" => {
                    let expr = a.get("expr").and_then(|v| v.as_str()).unwrap_or("null");
                    on_step("eval_js".to_string());
                    let res = self
                        .cdp("Runtime.evaluate", json!({ "expression": expr, "returnByValue": true }))
                        .await?;
                    let v = res.pointer("/result/value").cloned().unwrap_or(Value::Null);
                    log.push(format!("eval_js => {v}"));
                }
                other => log.push(format!("ignored unknown action: {other}")),
            }
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
        let snap = self.snapshot().await?;
        Ok(format!("Actions: {}\n\n{snap}", log.join(", ")))
    }

    async fn resolve_xy(&mut self, ref_id: Option<&str>, a: &Value) -> Result<(f64, f64)> {
        if let Some(raw_r) = ref_id {
            let r = raw_r.trim().trim_start_matches('[').trim_end_matches(']');
            let ref_lit = serde_json::to_string(r).unwrap_or_else(|_| "\"\"".into());
            let js = format!(
                "(() => {{ const el = document.querySelector(`[data-kiko-ref=${{{ref_lit}}}]`); if (!el) return null; const rc = el.getBoundingClientRect(); return JSON.stringify([rc.left+rc.width/2, rc.top+rc.height/2]); }})()"
            );
            let res = self
                .cdp("Runtime.evaluate", json!({ "expression": js, "returnByValue": true }))
                .await?;
            if let Some(s) = res.pointer("/result/value").and_then(|v| v.as_str()) {
                if let Ok(arr) = serde_json::from_str::<Vec<f64>>(s) {
                    if arr.len() == 2 {
                        return Ok((arr[0], arr[1]));
                    }
                }
            }
            return Err(anyhow!("Element ref `{r}` not found in current snapshot"));
        }
        let x = a.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let y = a.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0);
        Ok((x, y))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn live_headless_chrome_text_only_playtest() {
        if find_browser_binary().is_none() {
            return;
        }
        let html = r#"<!doctype html><html><head><title>Kiko Test App</title></head><body>
            <h1>Demo Counter</h1>
            <input id="name" placeholder="Name" />
            <button onclick="document.getElementById('out').textContent='Hi ' + document.getElementById('name').value; console.error('boom-check');">Greet</button>
            <p id="out">Waiting</p>
        </body></html>"#;
        let path = std::env::temp_dir().join(format!("kiko_pt_{}.html", std::process::id()));
        std::fs::write(&path, html).unwrap();
        let url = format!("file://{}", path.display());

        let mut sess = BrowserSession::open(&url).await.expect("open headless chrome");
        let snap1 = sess.snapshot().await.expect("snapshot 1");
        assert!(snap1.contains("Demo Counter"), "missing heading: {snap1}");
        assert!(snap1.contains("[e1]"), "missing ref e1: {snap1}");
        assert!(snap1.contains("[e2]"), "missing ref e2: {snap1}");

        let snap2 = sess
            .act(
                &[
                    json!({ "type": "type", "ref": "e1", "text": "Kiko" }),
                    json!({ "type": "click_left", "ref": "e2" }),
                ],
                |_| {},
            )
            .await
            .expect("act");
        assert!(snap2.contains("Hi Kiko"), "click state delta missing: {snap2}");
        assert!(snap2.contains("boom-check"), "console error not captured: {snap2}");
        drop(sess);
        let _ = std::fs::remove_file(&path);
    }
}
