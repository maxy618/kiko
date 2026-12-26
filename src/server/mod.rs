//! Pure-Rust headless server daemon (`kiko-server`) speaking:
//! - NDJSON over a Unix Domain Socket (`$XDG_RUNTIME_DIR/kiko/kiko.sock`)
//! - HTTP/1.1 REST + RFC 6455 WebSocket JSON over TCP (`--bind 127.0.0.1:7337`)

pub mod http_ws;
pub mod session_mgr;

use crate::sandbox::SandboxEnforcer;
use crate::sysprobe::SystemProfile;
use anyhow::{Context, Result};
use kiko_protocol::{ClientRequest, SandboxPolicy, ServerMessage};
use session_mgr::SessionManager;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, UnixListener, UnixStream};
use tokio::sync::mpsc;

#[derive(Debug, Clone)]
pub struct ServerOptions {
    pub socket_path: Option<PathBuf>,
    pub bind_addr: Option<String>,
    pub token: Option<String>,
    pub sandbox: SandboxPolicy,
    pub idle_timeout_secs: Option<u64>,
    pub write_pid: bool,
}

impl Default for ServerOptions {
    fn default() -> Self {
        Self {
            socket_path: Some(default_socket_path()),
            bind_addr: None,
            token: None,
            sandbox: SandboxPolicy::Host,
            idle_timeout_secs: None,
            write_pid: true,
        }
    }
}

impl ServerOptions {
    pub fn from_cli_args(
        socket: Option<&str>,
        bind: Option<String>,
        token: Option<String>,
        sandbox_root: Option<PathBuf>,
        readonly: bool,
        allow_shell: bool,
        no_network: bool,
        idle_timeout_secs: Option<u64>,
    ) -> Self {
        let socket_path = match socket {
            Some("none") | Some("") => None,
            Some(p) => Some(PathBuf::from(p)),
            None => Some(default_socket_path()),
        };
        let sandbox = match sandbox_root {
            Some(root) if readonly => SandboxPolicy::ReadOnly {
                root: root.to_string_lossy().to_string(),
            },
            Some(root) => SandboxPolicy::WorkspaceJail {
                root: root.to_string_lossy().to_string(),
                allow_shell,
                allow_network: !no_network,
            },
            None => SandboxPolicy::Host,
        };
        Self {
            socket_path,
            bind_addr: bind,
            token: token
                .filter(|s| !s.trim().is_empty())
                .or_else(|| std::env::var("KIKO_SERVER_TOKEN").ok().filter(|s| !s.trim().is_empty())),
            sandbox,
            idle_timeout_secs,
            write_pid: true,
        }
    }
}

pub fn default_runtime_dir() -> PathBuf {
    if let Some(dir) = dirs::runtime_dir() {
        return dir.join("kiko");
    }
    if let Some(dir) = dirs::state_dir().or_else(dirs::data_local_dir) {
        return dir.join("kiko");
    }
    let uid = std::env::var("UID").unwrap_or_else(|_| "0".to_string());
    let dir = PathBuf::from(format!("/tmp/kiko-{uid}"));
    let _ = fs::create_dir_all(&dir);
    let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    dir
}

pub fn default_socket_path() -> PathBuf {
    default_runtime_dir().join("kiko.sock")
}

fn default_pid_path() -> PathBuf {
    default_runtime_dir().join("kiko.pid")
}

/// Generates a random hex token using OS entropy when `--bind` is exposed without `--token`.
fn generate_bearer_token() -> String {
    use std::io::Read;
    let mut buf = [0u8; 32];
    if fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut buf))
        .is_err()
    {
        let ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let bytes = ns.to_le_bytes();
        buf[..16].copy_from_slice(&bytes);
        let pid = (std::process::id() as u128).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        buf[16..].copy_from_slice(&pid.to_le_bytes());
    }
    let mut out = String::with_capacity(64);
    for b in buf {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

pub(crate) async fn dispatch_request_bytes(
    raw: &[u8],
    mgr: &Arc<SessionManager>,
    out_tx: &mpsc::UnboundedSender<ServerMessage>,
) -> bool {
    match serde_json::from_slice::<ClientRequest>(raw) {
        Ok(req) => {
            let resp = mgr.handle_request(req, out_tx.clone()).await;
            out_tx.send(resp).is_ok()
        }
        Err(e) => out_tx
            .send(ServerMessage::Response {
                id: String::new(),
                ok: false,
                data: None,
                error: Some(format!("invalid JSON request: {e}")),
            })
            .is_ok(),
    }
}

async fn handle_uds_client(stream: UnixStream, mgr: Arc<SessionManager>) {
    let (r, mut w) = stream.into_split();
    let mut reader = BufReader::new(r);
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<ServerMessage>();

    let writer_task = tokio::spawn(async move {
        while let Some(msg) = out_rx.recv().await {
            if let Ok(mut line) = serde_json::to_string(&msg) {
                line.push('\n');
                if w.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
                let _ = w.flush().await;
            }
        }
    });

    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if !dispatch_request_bytes(trimmed.as_bytes(), &mgr, &out_tx).await {
                    break;
                }
            }
        }
    }

    drop(out_tx);
    let _ = writer_task.await;
}

fn ensure_private_dir(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed creating runtime dir {}", parent.display()))?;
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

pub async fn run_server(opts: ServerOptions) -> Result<()> {
    let profile = SystemProfile::probe();
    let sandbox = SandboxEnforcer::new(opts.sandbox.clone());
    let mgr = SessionManager::new(profile, sandbox);
    let mut shutdown_rx = mgr.shutdown_tx.subscribe();

    // Unix Domain Socket listener (local TUI daemon transport)
    let uds_path_cleanup = opts.socket_path.clone();
    if let Some(ref sock_path) = opts.socket_path {
        ensure_private_dir(sock_path)?;
        if sock_path.exists() {
            let _ = fs::remove_file(sock_path);
        }
        let listener = UnixListener::bind(sock_path)
            .with_context(|| format!("Failed binding socket {}", sock_path.display()))?;
        let _ = fs::set_permissions(sock_path, fs::Permissions::from_mode(0o600));
        if opts.write_pid {
            let pid_path = default_pid_path();
            let _ = fs::write(&pid_path, std::process::id().to_string());
            let _ = fs::set_permissions(&pid_path, fs::Permissions::from_mode(0o600));
        }

        let mgr_uds = Arc::clone(&mgr);
        let mut sd = mgr.shutdown_tx.subscribe();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    acc = listener.accept() => {
                        if let Ok((stream, _)) = acc {
                            let m = Arc::clone(&mgr_uds);
                            tokio::spawn(handle_uds_client(stream, m));
                        }
                    }
                    _ = sd.changed() => break,
                }
            }
        });
    }

    // Optional HTTP/1.1 REST + RFC 6455 WebSocket listener (desktop / Android / LAN)
    let effective_token = if opts.bind_addr.is_some() {
        let tok = opts
            .token
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(generate_bearer_token);
        if opts.token.is_none() {
            eprintln!("kiko-server: generated bearer token: {tok}");
        }
        Some(tok)
    } else {
        None
    };

    if let Some(ref bind_addr) = opts.bind_addr {
        let listener = TcpListener::bind(bind_addr)
            .await
            .with_context(|| format!("Failed binding HTTP/WS listener on {bind_addr}"))?;
        let mgr_http = Arc::clone(&mgr);
        let mut sd = mgr.shutdown_tx.subscribe();
        let tok = effective_token.clone();
        eprintln!("kiko-server: listening on http://{bind_addr} (ws://{bind_addr}/v1/ws)");
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    acc = listener.accept() => {
                        if let Ok((stream, _)) = acc {
                            let m = Arc::clone(&mgr_http);
                            let t = tok.clone();
                            tokio::spawn(async move {
                                let _ = http_ws::handle_http_or_ws(stream, m, t).await;
                            });
                        }
                    }
                    _ = sd.changed() => break,
                }
            }
        });
    }

    // Idle timeout + SIGTERM/SIGINT graceful shutdown loop
    let mut idle_tick = tokio::time::interval(Duration::from_secs(10));
    #[cfg(unix)]
    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    loop {
        #[cfg(unix)]
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            _ = tokio::signal::ctrl_c() => {
                break;
            }
            _ = sigterm.recv() => {
                break;
            }
            _ = idle_tick.tick() => {
                if let Some(limit) = opts.idle_timeout_secs {
                    if mgr.active_running_count() == 0 && mgr.idle_secs() >= limit {
                        break;
                    }
                }
            }
        }
        #[cfg(not(unix))]
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            _ = tokio::signal::ctrl_c() => {
                break;
            }
            _ = idle_tick.tick() => {
                if let Some(limit) = opts.idle_timeout_secs {
                    if mgr.active_running_count() == 0 && mgr.idle_secs() >= limit {
                        break;
                    }
                }
            }
        }
    }

    crate::sudo_askpass::clear();
    if let Some(ref sock_path) = uds_path_cleanup {
        let _ = fs::remove_file(sock_path);
    }
    if opts.write_pid {
        let _ = fs::remove_file(default_pid_path());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::KikoClient;
    use kiko_protocol::ClientMethod;
    use tokio::io::AsyncReadExt;

    fn temp_sock(tag: &str) -> PathBuf {
        let ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("kiko_srv_{tag}_{ns}.sock"))
    }

    #[tokio::test]
    async fn uds_daemon_rpc_and_shutdown() {
        let sock = temp_sock("uds");
        let opts = ServerOptions {
            socket_path: Some(sock.clone()),
            bind_addr: None,
            token: None,
            sandbox: SandboxPolicy::Host,
            idle_timeout_secs: None,
            write_pid: false,
        };
        let task = tokio::spawn(run_server(opts));
        for _ in 0..30 {
            if sock.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let client = KikoClient::connect_uds(&sock).await.unwrap();
        client.hello("test-tui", "linux", true).await.unwrap();
        let h = client.health().await.unwrap();
        assert!(h.ok);
        assert_eq!(h.protocol_version, kiko_protocol::PROTOCOL_VERSION);

        let info = client.call(ClientMethod::GetSystemInfo).await.unwrap().unwrap();
        assert!(info.get("distro").is_some());

        let plugins = client.call(ClientMethod::ListPlugins).await.unwrap().unwrap();
        assert!(plugins["plugins"].as_array().unwrap().len() >= 5);

        client.send_fire_and_forget(ClientMethod::Shutdown);
        let _ = tokio::time::timeout(Duration::from_secs(3), task).await.unwrap();
        let _ = fs::remove_file(&sock);
    }

    #[tokio::test]
    async fn http_rest_auth_and_websocket_roundtrip() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mgr = SessionManager::new(SystemProfile::probe(), SandboxEnforcer::default());
        let token = "secret-test-token-210".to_string();

        let mgr_bg = Arc::clone(&mgr);
        let tok_bg = token.clone();
        let srv = tokio::spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, _)) => {
                        let m = Arc::clone(&mgr_bg);
                        let t = tok_bg.clone();
                        tokio::spawn(async move {
                            let _ = http_ws::handle_http_or_ws(stream, m, Some(t)).await;
                        });
                    }
                    Err(_) => break,
                }
            }
        });

        // Unauthenticated /v1/info -> 401
        let mut s1 = tokio::net::TcpStream::connect(addr).await.unwrap();
        s1.write_all(b"GET /v1/info HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut r1 = String::new();
        s1.read_to_string(&mut r1).await.unwrap();
        assert!(r1.starts_with("HTTP/1.1 401"));

        // Authenticated /v1/protocol -> 200
        let mut s2 = tokio::net::TcpStream::connect(addr).await.unwrap();
        let req2 = format!(
            "GET /v1/protocol HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
        );
        s2.write_all(req2.as_bytes()).await.unwrap();
        let mut r2 = String::new();
        s2.read_to_string(&mut r2).await.unwrap();
        assert!(r2.starts_with("HTTP/1.1 200"));
        assert!(r2.contains("websocket_json"));

        // Real RFC 6455 WebSocket client handshake + RPC calls
        let ws_url = format!("ws://{addr}/v1/ws");
        let client = KikoClient::connect_ws(&ws_url, Some(&token)).await.unwrap();
        client.hello("android-mock", "android", false).await.unwrap();
        let h = client.health().await.unwrap();
        assert!(h.ok);
        let sessions = client.call(ClientMethod::ListSessions).await.unwrap().unwrap();
        assert!(sessions.get("sessions").is_some());

        // Ensure bearer token generation returns a non-zero 64-hex token without hanging.
        let tok_a = generate_bearer_token();
        let tok_b = generate_bearer_token();
        assert_eq!(tok_a.len(), 64);
        assert!(tok_a.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_ne!(tok_a, "0".repeat(64));
        assert_ne!(tok_a, tok_b);

        srv.abort();
    }
}
