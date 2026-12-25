<div align="center">
  <img src="assets/kiko-hero.gif" alt="kiko" width="460" />

  <p>Linux terminal assistant, coding agent, and headless server in Rust.</p>

  <p>
    <a href="https://github.com/maxy618/kiko/releases/latest"><img alt="release" src="https://img.shields.io/github/v/release/maxy618/kiko?style=flat-square&labelColor=1e2130&color=c084fc" /></a>
    <img alt="platform" src="https://img.shields.io/badge/linux-x86__64_%C2%B7_aarch64-4ade80?style=flat-square&labelColor=1e2130" />
    <a href="LICENSE"><img alt="license" src="https://img.shields.io/badge/license-CC--BY--NC--ND--4.0-94a3b8?style=flat-square&labelColor=1e2130" /></a>
  </p>

  <p>
    <a href="#install">Install</a> ·
    <a href="#client-server">Client-Server</a> ·
    <a href="#profiles">Profiles</a> ·
    <a href="#workflows-and-plugins">Workflows</a> ·
    <a href="#commands">Commands</a> ·
    <a href="#shortcuts">Shortcuts</a> ·
    <a href="#architecture">Architecture</a>
  </p>
</div>

---

`kiko` splits its terminal interface from a background Rust server (`kiko-server`) connected by a shared wire protocol (`kiko-protocol`). The TUI client runs in an alternate-screen terminal frame and restores your prior scrollback on exit with a compact summary and session ID. Pressing `Ctrl+C` halts the active server turn and kills child shell commands.

| Metric | Value |
| --- | --- |
| Workspace crates | `kiko` (TUI + server) and `kiko-protocol` (`serde`-only DTOs) |
| Headless build | `kiko-server` compiles with `--no-default-features` (zero `ratatui`/`crossterm`) |
| Prompt budget | `~665` system tokens + `~1,613` tool tokens (`~2,278` total) |
| Transports | Unix socket NDJSON, HTTP/1.1 REST, RFC 6455 WebSocket JSON |

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/maxy618/kiko/main/install.sh | sh
```

The installer copies `kiko` to `~/.local/bin`, updates your shell `PATH` (`~/.bashrc`, `~/.zshrc`, `~/.config/fish/config.fish`, or `~/.profile`), and opens `kiko setup` on first install. Setup asks for your provider, API key, and model from a live searchable list, then saves `~/.config/kiko/config.toml` with mode `0600`.

<details>
<summary><b>Build from source</b></summary>

```sh
cargo build --release --bin kiko
install -m 0755 target/release/kiko ~/.local/bin/kiko

# Optional standalone headless server (zero TUI dependencies)
cargo build --release --no-default-features --bin kiko-server
```

</details>

<details>
<summary><b>Arch Linux (PKGBUILD)</b></summary>

```sh
cd packaging/aur
makepkg -si
```

</details>

## Client-Server

By default, `kiko` starts a local background daemon over `$XDG_RUNTIME_DIR/kiko/kiko.sock` (`0700` dir, `0600` socket) and talks to it through `kiko-protocol` NDJSON. Remote desktop, web, or Android clients connect to the same server over HTTP REST and WebSocket.

```sh
kiko daemon status                                # check local daemon
kiko daemon stop                                  # stop local daemon
kiko daemon restart                               # restart daemon
kiko serve --bind 127.0.0.1:7337                  # HTTP REST + ws://.../v1/ws
kiko serve --bind 0.0.0.0:7337 --sandbox-root ~/proj --readonly
kiko --connect ws://127.0.0.1:7337/v1/ws --token <tok> "check disk"
kiko attach <session-id>                          # attach TUI to active session
kiko protocol-schema                              # print versioned JSON schema
kiko --local "explain this"                       # run in-process without daemon
```

REST routes (`/v1/health`, `/v1/info`, `/v1/sessions`, `/v1/sessions/{id}`, `/v1/active`, `/v1/config`, `/v1/plugins`, `/v1/memory`, `/v1/protocol`) and WebSocket `/v1/ws` require a Bearer token (`Authorization: Bearer <token>` or `?token=<token>`). Sandbox flags enforce `workspace_jail` or `read_only` containment across file reads, writes, patches, and shell execution.

## Profiles

Switch profiles with <kbd>Tab</kbd> and cycle modes with <kbd>Ctrl</kbd>+<kbd>G</kbd>.

| Profile | Modes | Purpose |
| --- | --- | --- |
| `assistant` | `auto` (default), `fast`, `normal`, `deep` | Inspect Linux systems, install packages, read logs, and run web research. In `auto`, the model picks depth on Turn 1. |
| `coder` | `build`, `plan`, `review` | `build` edits, builds, and tests code. `plan` is read-only and drafts file-by-line implementation plans. `review` audits diffs, edge cases, and tests without modifying source files. |

Use `/goal <task>` or `--goal` to activate persistent multi-step verification on `coder` tasks.

## Workflows and plugins

Type `/` for workflows and commands, or `@` to load a plugin on demand. Base prompts carry a one-line plugin catalog; full tool schemas load only when invoked.

### `/` workflows

| Command | Action |
| --- | --- |
| `/teamwork` | Start a swarm of parallel workers on a shared board with `@mention` wakeups and git worktree isolation (`/swarm`, `/roy` aliases). |
| `/deep_research` | Run multi-round recursive web and local codebase research (`/research` alias). |
| `/goal <task>` | Run `coder` with persistent verification gates before finishing. |
| `/sessions` | Browse and resume saved local sessions with full turn history. |
| `/plugins` | List built-in and custom user plugins. |
| `/settings` | Open settings. |
| `/model` | Open searchable model picker. |
| `/undo` | Inspect and restore saved file edits. |
| `/remember <fact>` | Save a core memory fact. |
| `/update` | Check GitHub releases and install the newest binary. |

### `@` lazy-loaded plugins

| Plugin | Action |
| --- | --- |
| `@search` | Run recursive search across Context7, DuckDuckGo, StackExchange, Reddit, Wikipedia, and package registries. |
| `@xlsx` | Build formula-backed Excel workbooks via `openpyxl` (`~/.local/share/kiko/docvenv`). |
| `@docx` | Generate formatted Word documents via `python-docx`. |
| `@pptx` | Create PowerPoint slide decks via `python-pptx`. |
| `@pdf` | Generate and inspect PDF files via `reportlab` and `pdftoppm`. |
| `@docs` | Shared document layout and visual check helpers. |
| `@playtest` | Drive headless Chrome over CDP using text-only DOM refs (`[e1]`, `[e2]`), console logs, and network error capture (`@browser` alias). |
| `@reviewer` | Spawn an independent review pass over diffs and output (`@review` alias). |
| `@mcp` | Connect configured stdio JSON-RPC 2.0 MCP servers. |

## Commands

```sh
kiko                         # open full-screen prompt
cmd | kiko "explain this"    # pipe command output into context
kiko --profile coder         # launch in coder profile
kiko --mode plan             # auto, fast, normal, deep, build, plan, review
kiko --goal "refactor api"   # enable /goal persistent verification
kiko --session last          # open resumed session lobby with history
kiko -s <id-or-prefix>       # resume a session by ID or prefix
kiko sessions                # list saved local sessions
kiko --search / --no-search  # override web search for one run
kiko --effort xhigh          # default, none, minimal, low, medium, high, xhigh, max
kiko -m provider/model       # override model for one run
kiko --no-mascot             # hide animation
kiko fix                     # diagnose last shell command
kiko undo                    # pick and restore a saved file edit
kiko settings                # alias: kiko s
kiko model                   # alias: kiko m
kiko info                    # show host profile, prompt budget, memory, paths
kiko config                  # print active config (API key masked)
kiko update                  # check GitHub releases and update binary
kiko demo                    # offline TUI preview
```

## Shortcuts

### Prompt screen

| Key | Action |
| --- | --- |
| <kbd>Tab</kbd> | Switch between `assistant` and `coder`. |
| <kbd>Ctrl</kbd>+<kbd>G</kbd> | Cycle mode (`auto`/`fast`/`normal`/`deep` or `build`/`plan`/`review`). |
| <kbd>Ctrl</kbd>+<kbd>K</kbd> | Open searchable model picker (EN and RU layouts). |
| <kbd>Ctrl</kbd>+<kbd>T</kbd> | Cycle reasoning efforts supported by the active model. |
| <kbd>Ctrl</kbd>+<kbd>U</kbd> | Start local voice dictation (`Enter` transcribes, `Esc` or `Ctrl+U` cancels). |
| <kbd>Ctrl</kbd>+<kbd>P</kbd> | Open settings. |

### Active session & resumed lobby

| Key | Action |
| --- | --- |
| <kbd>Ctrl</kbd>+<kbd>O</kbd> | Open step trace. Pick with <kbd>↑</kbd>/<kbd>↓</kbd>, open wrapped scrollable detail with <kbd>Enter</kbd>, go back with <kbd>Esc</kbd>. |
| <kbd>Ctrl</kbd>+<kbd>B</kbd> | Open Swarm Board with worker states and `@mention` messages. |
| <kbd>Ctrl</kbd>+<kbd>R</kbd> | Continue an interrupted session from the `Continue` banner. |
| <kbd>←</kbd>/<kbd>→</kbd> | Pick `Run`/`Apply`, `Edit`, or `Skip` on confirmations. |
| <kbd>Ctrl</kbd>+<kbd>C</kbd> | Stop the active server turn and kill running child commands, or exit on follow-up. |

## Architecture

| Component | Details |
| --- | --- |
| Protocol & daemon | `kiko-protocol` defines versioned requests, events, interactions, and sandbox policies with zero UI dependencies. `SessionManager` replays `SessionStateSnapshot` state on attach and broadcasts live events to multiple clients. |
| Sandbox | `SandboxEnforcer` jails path reads, writes, patches, and shell execution inside `--sandbox-root` (`workspace_jail` or `read_only`), blocking `..` traversal, symlink escapes, and privileged commands. |
| Recursive search | Queries Context7 REST API, DuckDuckGo HTML and Lite, Wikipedia (EN/RU), Google News RSS, Reddit JSON, StackExchange, GitHub, crates.io, npm, PyPI, Flathub, and local `man`/`tldr`. Toggle in `Settings -> Web search`. |
| Hybrid memory | Pure-Rust 128-dim vector index plus BM25, recency decay, cwd bonus, secret redaction, and cosine deduplication across `core`, `semantic`, and `episodic` tiers. |
| Local sessions | Stores structured `turns`, `interrupted` state, and full message transcripts in `~/.local/state/kiko/sessions/<id>.json` (`0600`, pruned to 200). |
| Zero-flicker TUI | Single-buffer atomic frame rendering inside synchronized terminal updates (`?2026h`/`?2026l`) with harmonized mascot palettes and mode-switch reactions. |
| Local voice | Captures raw PipeWire PCM (`--container=raw`), applies high-pass filtering, VAD trimming, and AGC limiting, then decodes with `whisper-cli` and `ggml-small-q5_1.bin`. |

## Files

| Path | Contents |
| --- | --- |
| `~/.config/kiko/config.toml` | Provider, model, profile, mode, effort, search, voice, MCP, and update settings (`0600`). |
| `~/.local/state/kiko/memory_v2.json` | Core, semantic, and episodic vector memory (`0600`). |
| `$XDG_RUNTIME_DIR/kiko/kiko.sock` | Local daemon Unix socket (`0600`). |
| `~/.local/state/kiko/sessions/` | Saved local sessions (`0600`, pruned to 200). |
| `~/.local/state/kiko/logs/` · `backups/` | Rotated session logs and undo snapshots (`0600`). |
| `~/.local/share/kiko/voice/` · `docvenv/` | Whisper binary/models and lazy document plugin venv. |

## Providers

OpenRouter · Google Gemini · Groq · OpenAI · Anthropic · DeepSeek · Mistral · xAI · Cerebras · Together AI · Ollama · LM Studio · any OpenAI-compatible endpoint

## License

[CC-BY-NC-ND-4.0](LICENSE) · `Copyright (c) 2026 maxy618`
