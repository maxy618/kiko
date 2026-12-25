//! Standalone headless `kiko-server` binary (builds with `--no-default-features`,
//! zero dependency on `ratatui`, `crossterm`, or `src/tui/`).

use anyhow::Result;
use clap::Parser;
use kiko::server::{default_socket_path, run_server, ServerOptions};
use kiko_protocol::SandboxPolicy;
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "kiko-server",
    version,
    about = "Headless kiko daemon (Unix socket NDJSON + HTTP/REST + WebSocket)"
)]
struct Args {
    /// Unix socket path for local NDJSON clients (pass "none" to disable)
    #[arg(long)]
    socket: Option<String>,

    /// Optional TCP bind address for HTTP REST + WebSocket API (e.g. 127.0.0.1:7337)
    #[arg(long)]
    bind: Option<String>,

    /// Bearer token for HTTP/WebSocket authentication (falls back to KIKO_SERVER_TOKEN env var; auto-generated if omitted with --bind)
    #[arg(long)]
    token: Option<String>,

    /// Jail file operations strictly inside this directory (Android/sandbox mode)
    #[arg(long)]
    sandbox_root: Option<PathBuf>,

    /// Disallow file writes and shell execution inside sandbox
    #[arg(long)]
    readonly: bool,

    /// Allow shell execution inside --sandbox-root (blocked by default when jailed)
    #[arg(long)]
    allow_shell: bool,

    /// Disable network access for tools inside --sandbox-root
    #[arg(long)]
    no_network: bool,

    /// Auto-exit after N idle seconds with zero active sessions
    #[arg(long)]
    idle_timeout: Option<u64>,
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> Result<()> {
    let args = Args::parse();
    let socket_path = match args.socket.as_deref() {
        Some("none") | Some("") => None,
        Some(p) => Some(PathBuf::from(p)),
        None => Some(default_socket_path()),
    };
    let sandbox = match args.sandbox_root {
        Some(root) if args.readonly => SandboxPolicy::ReadOnly {
            root: root.to_string_lossy().to_string(),
        },
        Some(root) => SandboxPolicy::WorkspaceJail {
            root: root.to_string_lossy().to_string(),
            allow_shell: args.allow_shell,
            allow_network: !args.no_network,
        },
        None => SandboxPolicy::Host,
    };
    run_server(ServerOptions {
        socket_path,
        bind_addr: args.bind,
        token: args.token.or_else(|| std::env::var("KIKO_SERVER_TOKEN").ok()),
        sandbox,
        idle_timeout_secs: args.idle_timeout,
        write_pid: true,
    })
    .await
}
