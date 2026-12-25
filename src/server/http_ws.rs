//! Pure-Rust HTTP/1.1 REST + RFC 6455 WebSocket transport for `kiko-server`.
//! Zero external crypto or HTTP crates so static musl builds stay tiny and self-contained.

use crate::server::dispatch_request_bytes;
use crate::server::session_mgr::SessionManager;
use anyhow::{anyhow, Result};
use kiko_protocol::ServerMessage;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const WS_MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;
static MASK_SEQ: AtomicU64 = AtomicU64::new(1);

fn random_mask_key() -> [u8; 4] {
    use std::io::Read;
    let mut mk = [0u8; 4];
    if std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut mk))
        .is_err()
    {
        let ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;
        let seq = MASK_SEQ.fetch_add(1, Ordering::Relaxed);
        mk = ns.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(seq).to_le_bytes()[..4]
            .try_into()
            .unwrap_or([0x5A, 0xA5, 0x3C, 0xC3]);
    }
    mk
}

/// Pure-Rust SHA-1 (FIPS 180-4) used for RFC 6455 `Sec-WebSocket-Accept`.
fn sha1_digest(input: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut msg = input.to_vec();
    let bit_len = (msg.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, &val) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&val.to_be_bytes());
    }
    out
}

pub fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

pub(crate) fn ws_accept_key(client_key: &str) -> String {
    let mut combined = String::with_capacity(client_key.len() + WS_GUID.len());
    combined.push_str(client_key.trim());
    combined.push_str(WS_GUID);
    base64_encode(&sha1_digest(combined.as_bytes()))
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub async fn ws_write_frame<W: AsyncWrite + Unpin>(
    w: &mut W,
    opcode: u8,
    payload: &[u8],
    mask: bool,
) -> Result<()> {
    let first = 0x80 | (opcode & 0x0F);
    w.write_u8(first).await?;
    let mask_bit = if mask { 0x80u8 } else { 0u8 };
    let len = payload.len();
    if len <= 125 {
        w.write_u8(mask_bit | len as u8).await?;
    } else if len <= 65_535 {
        w.write_u8(mask_bit | 126).await?;
        w.write_u16(len as u16).await?;
    } else {
        w.write_u8(mask_bit | 127).await?;
        w.write_u64(len as u64).await?;
    }
    if mask {
        let mk = random_mask_key();
        w.write_all(&mk).await?;
        let mut masked = Vec::with_capacity(len);
        for (i, &b) in payload.iter().enumerate() {
            masked.push(b ^ mk[i & 3]);
        }
        w.write_all(&masked).await?;
    } else {
        w.write_all(payload).await?;
    }
    w.flush().await?;
    Ok(())
}

/// Reads one RFC 6455 message (reassembling fragmented frames up to 16 MiB).
/// Returns `Ok(None)` on clean Close or EOF.
pub async fn ws_read_frame<R: AsyncRead + Unpin>(r: &mut R) -> Result<Option<(u8, Vec<u8>)>> {
    let mut assembled_opcode: Option<u8> = None;
    let mut assembled_payload: Vec<u8> = Vec::new();
    loop {
        let mut b0 = [0u8; 1];
        match r.read_exact(&mut b0).await {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(e) => return Err(e.into()),
        }
        let fin = (b0[0] & 0x80) != 0;
        let opcode = b0[0] & 0x0F;
        let b1 = r.read_u8().await?;
        let masked = (b1 & 0x80) != 0;
        let mut len = (b1 & 0x7F) as u64;
        if len == 126 {
            len = r.read_u16().await? as u64;
        } else if len == 127 {
            len = r.read_u64().await?;
        }
        if len > WS_MAX_FRAME_BYTES as u64 {
            return Err(anyhow!("WebSocket frame too large: {len}"));
        }
        let mask_key = if masked {
            let mut mk = [0u8; 4];
            r.read_exact(&mut mk).await?;
            Some(mk)
        } else {
            None
        };
        let mut payload = vec![0u8; len as usize];
        if len > 0 {
            r.read_exact(&mut payload).await?;
        }
        if let Some(mk) = mask_key {
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= mk[i & 3];
            }
        }
        if opcode >= 0x08 && (!fin || len > 125) {
            return Err(anyhow!("Invalid WebSocket control frame"));
        }
        if opcode == 0x08 {
            return Ok(None);
        }
        // Control frames (Ping/Pong) may arrive between fragments; keep assembled buffer intact!
        if opcode >= 0x09 {
            if assembled_opcode.is_none() {
                return Ok(Some((opcode, payload)));
            }
            continue;
        }
        if opcode == 0x00 {
            let Some(op) = assembled_opcode else {
                return Err(anyhow!("Unexpected WebSocket continuation frame"));
            };
            if assembled_payload.len().saturating_add(payload.len()) > WS_MAX_FRAME_BYTES {
                return Err(anyhow!("Fragmented WebSocket message exceeds 16 MiB"));
            }
            assembled_payload.extend_from_slice(&payload);
            if fin {
                return Ok(Some((op, assembled_payload)));
            }
        } else if fin {
            return Ok(Some((opcode, payload)));
        } else {
            assembled_opcode = Some(opcode);
            assembled_payload = payload;
        }
    }
}

fn parse_query_params(raw_target: &str) -> (&str, HashMap<String, String>) {
    let mut map = HashMap::new();
    let Some((path, qs)) = raw_target.split_once('?') else {
        return (raw_target, map);
    };
    for pair in qs.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            let dk = urlencoding::decode(k).unwrap_or_else(|_| k.into()).into_owned();
            let dv = urlencoding::decode(v).unwrap_or_else(|_| v.into()).into_owned();
            map.insert(dk, dv);
        }
    }
    (path, map)
}

async fn write_http_json<W: AsyncWrite + Unpin>(
    w: &mut W,
    status: &str,
    body: &serde_json::Value,
) -> Result<()> {
    let payload = serde_json::to_vec(body)?;
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    );
    w.write_all(header.as_bytes()).await?;
    w.write_all(&payload).await?;
    w.flush().await?;
    Ok(())
}

async fn read_bounded_line<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    buf: &mut String,
    deadline: tokio::time::Instant,
) -> Result<usize> {
    let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
    if rem.is_zero() {
        return Err(anyhow!("HTTP header read timeout"));
    }
    buf.clear();
    let n = tokio::time::timeout(rem, reader.read_line(buf))
        .await
        .map_err(|_| anyhow!("HTTP header read timeout"))??;
    if buf.len() > 8192 {
        return Err(anyhow!("HTTP header line exceeds 8 KiB"));
    }
    Ok(n)
}

pub async fn handle_http_or_ws(
    stream: TcpStream,
    mgr: Arc<SessionManager>,
    bearer_token: Option<String>,
) -> Result<()> {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);

    let header_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);

    let mut request_line = String::new();
    if read_bounded_line(&mut reader, &mut request_line, header_deadline).await? == 0 {
        return Ok(());
    }
    let parts: Vec<&str> = request_line.trim().split_whitespace().collect();
    if parts.len() < 2 {
        return Ok(());
    }
    let method = parts[0];
    let target = parts[1];

    let mut headers = HashMap::new();
    let mut line = String::new();
    loop {
        if read_bounded_line(&mut reader, &mut line, header_deadline).await? == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if headers.len() >= 64 {
            return write_http_json(
                &mut write_half,
                "431 Request Header Fields Too Large",
                &serde_json::json!({"ok": false, "error": "too many headers"}),
            )
            .await;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let (path, query) = parse_query_params(target);

    if method == "OPTIONS" {
        let resp = "HTTP/1.1 204 No Content\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Headers: Authorization, Content-Type\r\nAccess-Control-Allow-Methods: GET, OPTIONS\r\nConnection: close\r\n\r\n";
        write_half.write_all(resp.as_bytes()).await?;
        return Ok(());
    }

    // Minimal liveness check stays readable without leaking private details when auth is enabled.
    let authorized = match &bearer_token {
        None => true,
        Some(expected) => {
            let from_hdr = headers
                .get("authorization")
                .and_then(|v| v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")));
            let from_q = query.get("token").map(String::as_str);
            from_hdr
                .or(from_q)
                .is_some_and(|got| constant_time_eq(got.trim(), expected.trim()))
        }
    };

    if path == "/v1/health" && !authorized {
        let minimal = serde_json::json!({
            "ok": true,
            "auth_required": true,
            "protocol_version": kiko_protocol::PROTOCOL_VERSION
        });
        return write_http_json(&mut write_half, "200 OK", &minimal).await;
    }

    if !authorized {
        let err = serde_json::json!({ "ok": false, "error": "unauthorized: valid Bearer token required" });
        return write_http_json(&mut write_half, "401 Unauthorized", &err).await;
    }

    // WebSocket upgrade at GET /v1/ws
    let is_ws = headers
        .get("upgrade")
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket"));
    if path == "/v1/ws" && is_ws {
        let Some(ws_key) = headers.get("sec-websocket-key") else {
            return write_http_json(
                &mut write_half,
                "400 Bad Request",
                &serde_json::json!({"ok": false, "error": "missing Sec-WebSocket-Key"}),
            )
            .await;
        };
        let accept = ws_accept_key(ws_key);
        let upgrade_resp = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
        );
        write_half.write_all(upgrade_resp.as_bytes()).await?;
        write_half.flush().await?;

        enum WsOut {
            Text(Vec<u8>),
            Pong(Vec<u8>),
        }
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<ServerMessage>();
        let (frame_tx, mut frame_rx) = mpsc::unbounded_channel::<WsOut>();
        let frame_tx_bg = frame_tx.clone();
        let bridge_task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    maybe_msg = out_rx.recv() => {
                        let Some(msg) = maybe_msg else { break };
                        if let Ok(json) = serde_json::to_vec(&msg) {
                            if frame_tx_bg.send(WsOut::Text(json)).is_err() {
                                break;
                            }
                        }
                    }
                    _ = frame_tx_bg.closed() => break,
                }
            }
        });
        let writer_task = tokio::spawn(async move {
            while let Some(frame) = frame_rx.recv().await {
                let (opcode, data) = match frame {
                    WsOut::Text(b) => (0x01, b),
                    WsOut::Pong(b) => (0x0A, b),
                };
                if ws_write_frame(&mut write_half, opcode, &data, false)
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });

        while let Ok(Some((opcode, payload))) = ws_read_frame(&mut reader).await {
            match opcode {
                0x01 => {
                    if !dispatch_request_bytes(&payload, &mgr, &out_tx).await {
                        break;
                    }
                }
                0x09 => {
                    if frame_tx.send(WsOut::Pong(payload)).is_err() {
                        break;
                    }
                }
                _ => {}
            }
        }
        drop(out_tx);
        drop(frame_tx);
        let _ = bridge_task.await;
        let _ = writer_task.await;
        return Ok(());
    }

    // REST endpoints
    let (status, body) = match (method, path) {
        ("GET", "/v1/health") => ("200 OK", serde_json::to_value(mgr.health())?),
        ("GET", "/v1/info") => ("200 OK", mgr.system_info_json()),
        ("GET", "/v1/config") => ("200 OK", mgr.config_masked_json()),
        ("GET", "/v1/sessions") => ("200 OK", mgr.list_sessions_json()),
        ("GET", "/v1/active") => ("200 OK", mgr.list_active_json()),
        ("GET", "/v1/plugins") => ("200 OK", mgr.list_plugins_json()),
        ("GET", "/v1/memory") => (
            "200 OK",
            mgr.list_memory_json(query.get("q").map(String::as_str)),
        ),
        ("GET", "/v1/protocol") => ("200 OK", kiko_protocol::protocol_schema_json()),
        ("GET", p) if p.starts_with("/v1/sessions/") => {
            let sid = p.trim_start_matches("/v1/sessions/");
            match mgr.get_session_json(sid) {
                Ok(v) => ("200 OK", v),
                Err(e) => ("404 Not Found", serde_json::json!({ "ok": false, "error": e })),
            }
        }
        _ => (
            "404 Not Found",
            serde_json::json!({ "ok": false, "error": format!("unknown route: {method} {path}") }),
        ),
    };
    write_http_json(&mut write_half, status, &body).await
}
