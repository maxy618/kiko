//! Standalone headless `kiko-server` binary (builds with `--no-default-features`,
//! zero dependency on `ratatui`, `crossterm`, or `src/tui/`).

use anyhow::Result;
use clap::Parser;
use kiko::server::{run_server, ServerOptions};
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

fn main() -> Result<()> {
    if let Some(code) = kiko::sudo_askpass::maybe_run_from_args() {
        std::process::exit(code);
    }
    run_main()
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn run_main() -> Result<()> {
    let args = Args::parse();
    run_server(ServerOptions::from_cli_args(
        args.socket.as_deref(),
        args.bind,
        args.token,
        args.sandbox_root,
        args.readonly,
        args.allow_shell,
        args.no_network,
        args.idle_timeout,
    ))
    .await
}
