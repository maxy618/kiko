//! Pure-Rust client for `kiko-server` supporting:
//! - Unix Domain Socket NDJSON (default local daemon transport)
//! - RFC 6455 WebSocket JSON over TCP (`ws://host:port/v1/ws` for LAN / mobile / remote hosts)

use crate::server::default_socket_path;
use crate::server::http_ws::{base64_encode, ws_accept_key, ws_read_frame, ws_write_frame};
use anyhow::{anyhow, Context, Result};
use kiko_protocol::{
    ClientCapabilities, ClientMethod, ClientRequest, HealthResponse, ServerMessage,
    PROTOCOL_VERSION,
};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpStream, UnixStream};
use tokio::sync::{mpsc, oneshot, Mutex};

type PendingMap = Arc<Mutex<HashMap<String, oneshot::Sender<Result<Option<Value>>>>>>;

async fn dispatch_server_message(
    msg: ServerMessage,
    pending: &PendingMap,
    events_tx: &mpsc::UnboundedSender<ServerMessage>,
) {
    match msg {
        ServerMessage::Response {
            id,
            ok,
            data,
            error,
        } => {
            if let Some(tx) = pending.lock().await.remove(&id) {
                let _ = tx.send(if ok {
                    Ok(data)
                } else {
                    Err(anyhow!(error.unwrap_or_else(|| "server error".into())))
                });
            }
        }
        ev @ ServerMessage::Event { .. } => {
            let _ = events_tx.send(ev);
        }
    }
}

async fn drain_pending(pending: &PendingMap, err_msg: &str) {
    let mut map = pending.lock().await;
    for (_, tx) in map.drain() {
        let _ = tx.send(Err(anyhow!("{err_msg}")));
    }
}

fn random_ws_key() -> String {
    use std::io::Read;
    let mut buf = [0u8; 16];
    if std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut buf))
        .is_err()
    {
        let ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        buf = ns.to_le_bytes();
    }
    base64_encode(&buf)
}

pub struct KikoClient {
    out_tx: mpsc::UnboundedSender<ClientRequest>,
    pending: PendingMap,
    pub events_rx: mpsc::UnboundedReceiver<ServerMessage>,
    next_id: AtomicU64,
    tasks: Vec<tokio::task::AbortHandle>,
}

impl Drop for KikoClient {
    fn drop(&mut self) {
        for h in self.tasks.drain(..) {
            h.abort();
        }
    }
}

impl KikoClient {
    pub async fn connect_endpoint(endpoint: &str, token: Option<&str>) -> Result<Self> {
        if endpoint.starts_with("ws://") {
            Self::connect_ws(endpoint, token).await
        } else {
            Self::connect_uds(Path::new(endpoint)).await
        }
    }

    pub async fn connect_uds(path: &Path) -> Result<Self> {
        let stream = UnixStream::connect(path)
            .await
            .with_context(|| format!("Failed connecting to kiko daemon at {}", path.display()))?;
        let (r, mut w) = stream.into_split();
        let mut reader = BufReader::new(r);

        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<ClientRequest>();
        let (events_tx, events_rx) = mpsc::unbounded_channel::<ServerMessage>();
        let pending: Arc<Mutex<HashMap<String, oneshot::Sender<Result<Option<Value>>>>>> =
            Arc::new(Mutex::new(HashMap::new()));

        let w_task = tokio::spawn(async move {
            while let Some(req) = out_rx.recv().await {
                if let Ok(mut line) = serde_json::to_string(&req) {
                    line.push('\n');
                    if w.write_all(line.as_bytes()).await.is_err() {
                        break;
                    }
                    let _ = w.flush().await;
                }
            }
        });

        let pending_bg = Arc::clone(&pending);
        let r_task = tokio::spawn(async move {
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let Ok(msg) = serde_json::from_str::<ServerMessage>(line.trim()) else {
                            continue;
                        };
                        dispatch_server_message(msg, &pending_bg, &events_tx).await;
                    }
                }
            }
            drain_pending(&pending_bg, "disconnected from kiko daemon").await;
        });

        Ok(Self {
            out_tx,
            pending,
            events_rx,
            next_id: AtomicU64::new(0),
            tasks: vec![w_task.abort_handle(), r_task.abort_handle()],
        })
    }

    pub async fn connect_ws(url: &str, token: Option<&str>) -> Result<Self> {
        let stripped = url
            .strip_prefix("ws://")
            .ok_or_else(|| anyhow!("Only ws:// URLs are supported by the built-in client"))?;
        let (host_port, path) = match stripped.split_once('/') {
            Some((hp, rest)) => (hp, format!("/{rest}")),
            None => (stripped, "/v1/ws".to_string()),
        };
        let stream = TcpStream::connect(host_port)
            .await
            .with_context(|| format!("Failed connecting to WebSocket {host_port}"))?;
        let (r, mut w) = stream.into_split();
        let mut reader = BufReader::new(r);

        let key = random_ws_key();
        let expected_accept = ws_accept_key(&key);
        let auth_hdr = match token.filter(|s| !s.trim().is_empty()) {
            Some(tok) => format!("Authorization: Bearer {}\r\n", tok.trim()),
            None => String::new(),
        };
        let handshake = format!(
            "GET {path} HTTP/1.1\r\nHost: {host_port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n{auth_hdr}\r\n"
        );
        w.write_all(handshake.as_bytes()).await?;
        w.flush().await?;

        let mut status_line = String::new();
        reader.read_line(&mut status_line).await?;
        if !status_line.contains("101") {
            return Err(anyhow!(
                "WebSocket upgrade rejected: {}",
                status_line.trim()
            ));
        }
        let mut accept_ok = false;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).await? == 0 || line.trim().is_empty() {
                break;
            }
            if let Some((name, val)) = line.split_once(':') {
                if name.trim().eq_ignore_ascii_case("sec-websocket-accept")
                    && val.trim() == expected_accept
                {
                    accept_ok = true;
                }
            }
        }
        if !accept_ok {
            return Err(anyhow!("WebSocket handshake failed: invalid Sec-WebSocket-Accept"));
        }

        enum WsClientOut {
            Req(ClientRequest),
            Pong(Vec<u8>),
        }
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<ClientRequest>();
        let (wire_tx, mut wire_rx) = mpsc::unbounded_channel::<WsClientOut>();
        let wire_tx_req = wire_tx.clone();
        let b_task = tokio::spawn(async move {
            while let Some(req) = out_rx.recv().await {
                if wire_tx_req.send(WsClientOut::Req(req)).is_err() {
                    break;
                }
            }
        });
        let (events_tx, events_rx) = mpsc::unbounded_channel::<ServerMessage>();
        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));

        let w_task = tokio::spawn(async move {
            while let Some(frame) = wire_rx.recv().await {
                let res = match frame {
                    WsClientOut::Req(req) => match serde_json::to_vec(&req) {
                        Ok(json) => ws_write_frame(&mut w, 0x01, &json, true).await,
                        Err(_) => continue,
                    },
                    WsClientOut::Pong(data) => ws_write_frame(&mut w, 0x0A, &data, true).await,
                };
                if res.is_err() {
                    break;
                }
            }
        });

        let pending_bg = Arc::clone(&pending);
        let r_task = tokio::spawn(async move {
            while let Ok(Some((opcode, payload))) = ws_read_frame(&mut reader).await {
                if opcode == 0x09 {
                    let _ = wire_tx.send(WsClientOut::Pong(payload));
                    continue;
                }
                if opcode != 0x01 {
                    continue;
                }
                let Ok(msg) = serde_json::from_slice::<ServerMessage>(&payload) else {
                    continue;
                };
                dispatch_server_message(msg, &pending_bg, &events_tx).await;
            }
            drain_pending(&pending_bg, "WebSocket disconnected").await;
        });

        Ok(Self {
            out_tx,
            pending,
            events_rx,
            next_id: AtomicU64::new(0),
            tasks: vec![b_task.abort_handle(), w_task.abort_handle(), r_task.abort_handle()],
        })
    }

    pub async fn call(&self, method: ClientMethod) -> Result<Option<Value>> {
        let id = format!("c{}", self.next_id.fetch_add(1, Ordering::SeqCst) + 1);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id.clone(), tx);
        if self.out_tx.send(ClientRequest { id: id.clone(), method }).is_err() {
            self.pending.lock().await.remove(&id);
            return Err(anyhow!("kiko daemon connection closed"));
        }
        match tokio::time::timeout(Duration::from_secs(30), rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => {
                self.pending.lock().await.remove(&id);
                Err(anyhow!("kiko daemon dropped response"))
            }
            Err(_) => {
                self.pending.lock().await.remove(&id);
                Err(anyhow!("Timed out waiting for kiko daemon response"))
            }
        }
    }

    pub fn send_fire_and_forget(&self, method: ClientMethod) {
        let id = format!("f{}", self.next_id.fetch_add(1, Ordering::SeqCst) + 1);
        let _ = self.out_tx.send(ClientRequest { id, method });
    }

    pub async fn hello(&self, client_name: &str, platform: &str, local_tty: bool) -> Result<()> {
        let resp = self
            .call(ClientMethod::Hello {
                client_name: client_name.to_string(),
                client_version: env!("CARGO_PKG_VERSION").to_string(),
                protocol_version: PROTOCOL_VERSION.to_string(),
                capabilities: ClientCapabilities {
                    local_tty,
                    voice: false,
                    platform: platform.to_string(),
                },
            })
            .await?;
        if let Some(val) = resp {
            if let Some(srv_proto) = val.get("protocol_version").and_then(|v| v.as_str()) {
                if srv_proto != PROTOCOL_VERSION {
                    return Err(anyhow!(
                        "Protocol mismatch: client={PROTOCOL_VERSION}, server={srv_proto}"
                    ));
                }
            }
        }
        Ok(())
    }

    pub async fn health(&self) -> Result<HealthResponse> {
        let v = self
            .call(ClientMethod::Health)
            .await?
            .ok_or_else(|| anyhow!("Empty health response"))?;
        Ok(serde_json::from_value(v)?)
    }
}

pub async fn probe_daemon(socket_path: &Path) -> Option<HealthResponse> {
    let client = KikoClient::connect_uds(socket_path).await.ok()?;
    tokio::time::timeout(Duration::from_millis(600), client.health())
        .await
        .ok()?
        .ok()
}

/// Ensures a matching-version local `kiko` background daemon is running and returns its socket path.
pub async fn ensure_local_daemon() -> Result<PathBuf> {
    let sock = default_socket_path();
    if let Some(h) = probe_daemon(&sock).await {
        if h.server_version == env!("CARGO_PKG_VERSION") && h.protocol_version == PROTOCOL_VERSION {
            return Ok(sock);
        }
        // Gracefully retire older daemon version before starting ours.
        if let Ok(c) = KikoClient::connect_uds(&sock).await {
            c.send_fire_and_forget(ClientMethod::Shutdown);
            tokio::time::sleep(Duration::from_millis(180)).await;
        }
    }

    let exe = std::env::current_exe().context("Could not determine current kiko executable")?;
    let mut cmd = std::process::Command::new(exe);
    cmd.args(["daemon", "run", "--idle-timeout", "1800"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // Detach into its own session so terminal exit/SIGHUP does not kill the daemon.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                let _ = setsid();
                Ok(())
            });
        }
    }
    cmd.spawn().context("Failed spawning kiko background daemon")?;

    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(75)).await;
        if let Some(h) = probe_daemon(&sock).await {
            if h.ok {
                return Ok(sock);
            }
        }
    }
    Err(anyhow!(
        "Timed out waiting for local kiko daemon at {}",
        sock.display()
    ))
}

#[cfg(unix)]
extern "C" {
    fn setsid() -> i32;
}
