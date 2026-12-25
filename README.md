<div align="center">
  <img src="assets/kiko-hero.gif" alt="kiko v2.2.0" width="760" />

  <p>Linux terminal assistant, coding agent, and local client-server daemon in Rust.</p>

  <p>
    <a href="https://github.com/maxy618/kiko/releases/latest"><img alt="release" src="https://img.shields.io/github/v/release/maxy618/kiko?style=flat-square&labelColor=1e2130&color=c084fc" /></a>
    <img alt="platform" src="https://img.shields.io/badge/linux-x86__64_%C2%B7_aarch64-4ade80?style=flat-square&labelColor=1e2130" />
    <a href="LICENSE"><img alt="license" src="https://img.shields.io/badge/license-CC--BY--NC--ND--4.0-94a3b8?style=flat-square&labelColor=1e2130" /></a>
  </p>

  <p>
    <a href="#showcase">Showcase</a> ·
    <a href="#install">Install</a> ·
    <a href="#profiles">Profiles</a> ·
    <a href="#commands-and-plugins">Commands &amp; Plugins</a> ·
    <a href="#client-server">Client-Server</a> ·
    <a href="#cli">CLI</a> ·
    <a href="#shortcuts">Shortcuts</a> ·
    <a href="#architecture">Architecture</a>
  </p>
</div>

---

`kiko` separates its terminal UI from a local background Rust server (`kiko-server`) over a versioned wire protocol (`kiko-protocol`). The TUI fills an alternate-screen terminal frame and restores your prior scrollback on exit with a summary and session ID. Pressing `Ctrl+C` stops the active server turn and kills child shell commands.

| Metric | Value |
| --- | --- |
| Workspace crates | `kiko` (TUI + server) and `kiko-protocol` (`serde`-only DTOs) |
| Headless build | `kiko-server` compiles with `--no-default-features` (zero `ratatui`/`crossterm`) |
| Prompt budget | Lean base system prompt; lazy plugins load only when invoked |
| Transports | Unix socket NDJSON, HTTP/1.1 REST, RFC 6455 WebSocket JSON |
| Themes & silhouettes | 6 color themes decoupled from 5 role-specific mascot silhouettes |

## Showcase

<table>
  <tr>
    <td align="center" width="33%">
      <img src="assets/assistant-demo.gif" alt="assistant and research" width="100%" /><br />
      <b>Assistant + /research</b><br />
      <sub>Recursive web/local research and scrollable <code>Ctrl+O</code> trace</sub>
    </td>
    <td align="center" width="33%">
      <img src="assets/coder-demo.gif" alt="coder build, architect, and persist" width="100%" /><br />
      <b>Coder + persist</b><br />
      <sub>Read-only <code>architect</code>, diff confirm, and 3-gate verification</sub>
    </td>
    <td align="center" width="33%">
      <img src="assets/swarm-demo.gif" alt="swarm multi-agent board" width="100%" /><br />
      <b>/swarm board</b><br />
      <sub>Named workers in git worktrees with live <code>Ctrl+B</code> board</sub>
    </td>
  </tr>
</table>

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/maxy618/kiko/main/install.sh | sh
```

The installer copies `kiko` to `~/.local/bin`, updates your shell `PATH` (`~/.bashrc`, `~/.zshrc`, `~/.config/fish/config.fish`, or `~/.profile`), and runs `kiko setup` on first install. Setup asks for your provider, API key, and model from a live searchable list, then writes `~/.config/kiko/config.toml` with mode `0600`.

<details>
<summary><b>Build from source</b></summary>

```sh
cargo build --release --bin kiko
install -m 0755 target/release/kiko ~/.local/bin/kiko

# Standalone headless server (zero TUI dependencies)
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

## Profiles

Switch profiles with <kbd>Tab</kbd> and cycle modes with <kbd>Ctrl</kbd>+<kbd>G</kbd>.

| Profile | Modes | Purpose |
| --- | --- | --- |
| `assistant` | `auto` (default), `fast`, `deep` | Inspect Linux hosts, install packages, read logs, and run web research. In `auto`, the model picks depth on Turn 1. |
| `coder` | `build`, `architect`, `persist` | `build` edits, builds, and tests code. `architect` is read-only for design plans and code audits. `persist` enforces a 3-gate loop (todos, build/test, diff audit) before finishing. |

## Commands and plugins

Typing `/` or `@` inside the prompt bar opens an alphabetical autocomplete popup. Navigate with <kbd>↑</kbd>/<kbd>↓</kbd>, insert with <kbd>Enter</kbd> or <kbd>Tab</kbd>, and keep typing. You can combine slash commands and plugins in any order, such as `/swarm /research @pdf`.

Manage installed plugins, MCP servers, UI themes, context pruning, and auto-update inside Settings (<kbd>Ctrl</kbd>+<kbd>P</kbd>).

### `/` commands

| Command | Action |
| --- | --- |
| `/remember <text>` | Sends your note through the model so it distills a concrete rule into memory and confirms what it stored. |
| `/research <topic>` | Runs multi-round recursive investigation across the web, Context7, GitHub, StackExchange, ArchWiki, and local files/logs. |
| `/swarm <task>` | Spawns a coordinator and named parallel workers on a shared `@mention` board with git worktree isolation (`Ctrl+B` toggles the board). |

### `@` lazy-loaded plugins

| Plugin | Scope | Action |
| --- | --- | --- |
| `@docx` | All | Generate and edit formatted Word documents (`python-docx`). |
| `@mcp` | All | Parse Claude/Cursor `mcpServers` JSON or TOML snippets, connect live stdio MCP servers after confirmation, and optionally save to `config.toml`. |
| `@pdf` | All | Generate and inspect PDF files (`reportlab`, `pdftoppm`). |
| `@playtest` | Coder | Drive headless Chrome over CDP using text-only DOM refs (`[e1]`, `[e2]`), console logs, and network error capture. |
| `@pptx` | All | Create PowerPoint slide decks (`python-pptx`). |
| `@reviewer` | Coder | Spawn a separate read-only reviewer subagent to audit code, diffs, and runtime output. |
| `@search` | All | Force aggressive recursive web and documentation search for the current turn. |
| `@xlsx` | All | Build formula-backed Excel workbooks (`openpyxl`). |

## Client-Server

By default, `kiko` launches a local background daemon over `$XDG_RUNTIME_DIR/kiko/kiko.sock` (`0700` dir, `0600` socket) and speaks `kiko-protocol` NDJSON. Mobile or desktop clients connect to the same local server over loopback HTTP REST and WebSocket.

```sh
kiko daemon status                                # check local daemon
kiko daemon stop                                  # stop local daemon
kiko daemon restart                               # restart daemon
kiko serve --bind 127.0.0.1:7337                  # HTTP REST + ws://.../v1/ws
kiko serve --bind 127.0.0.1:7337 --sandbox-root ~/proj --readonly
kiko --connect ws://127.0.0.1:7337/v1/ws --token <tok> "check disk"
kiko attach <session-id>                          # attach TUI to active session
kiko protocol-schema                              # print versioned JSON schema
kiko --local "explain this"                       # run in-process without daemon
```

REST routes (`/v1/health`, `/v1/info`, `/v1/sessions`, `/v1/sessions/{id}`, `/v1/active`, `/v1/config`, `/v1/plugins`, `/v1/memory`, `/v1/protocol`) and WebSocket `/v1/ws` require a Bearer token (`Authorization: Bearer <token>` or `?token=<token>`). `--sandbox-root` enforces `workspace_jail` or `read_only` containment across file reads, writes, patches, subagents, and shell commands.

## CLI

```sh
kiko                         # open full-screen prompt
cmd | kiko "explain this"    # pipe command output into context
kiko --profile coder         # override profile (assistant, coder)
kiko --mode persist          # override mode (auto, fast, deep, build, architect, persist)
kiko --session last          # resume a saved session by ID, prefix, or `last`
kiko -m provider/model       # override model for one run
kiko --effort xhigh          # default, none, minimal, low, medium, high, xhigh, max
kiko --search / --no-search  # override web search for one run
kiko --no-mascot             # hide animated mascot
kiko --local                 # run in-process instead of local daemon
kiko --connect <endpoint>    # attach to ws:// or unix socket kiko-server
kiko --token <token>         # bearer token for remote kiko-server
kiko sessions                # list saved local sessions
kiko fix                     # diagnose last shell command
kiko undo                    # pick and restore saved file edits
kiko settings                # alias: kiko s
kiko model                   # alias: kiko m
kiko info                    # show host profile, memory, and paths
kiko config                  # print active config (API key masked)
kiko update                  # check GitHub releases and update binary
kiko demo                    # offline TUI preview
```

## Shortcuts

### Prompt screen

| Key | Action |
| --- | --- |
| <kbd>Tab</kbd> | Switch between `assistant` and `coder`. |
| <kbd>Ctrl</kbd>+<kbd>G</kbd> | Cycle mode (`auto`/`fast`/`deep` or `build`/`architect`/`persist`). |
| <kbd>Ctrl</kbd>+<kbd>K</kbd> | Open searchable model picker (EN and RU layouts). |
| <kbd>Ctrl</kbd>+<kbd>T</kbd> | Cycle reasoning efforts supported by the active model. |
| <kbd>Ctrl</kbd>+<kbd>U</kbd> | Start local voice dictation (`Enter` transcribes, `Esc` or `Ctrl+U` cancels). |
| <kbd>Ctrl</kbd>+<kbd>P</kbd> | Open Settings (model, profile, theme, plugins & MCP, memory, DCP, auto-update). |
| <kbd>↑</kbd>/<kbd>↓</kbd>, <kbd>Enter</kbd> | Navigate and insert items in the `/` or `@` autocomplete popup. |

### Active session and resumed lobby

| Key | Action |
| --- | --- |
| <kbd>Ctrl</kbd>+<kbd>O</kbd> | Open step trace. Pick with <kbd>↑</kbd>/<kbd>↓</kbd>, open wrapped scrollable detail with <kbd>Enter</kbd>, close with <kbd>Esc</kbd>. |
| <kbd>Ctrl</kbd>+<kbd>B</kbd> | Open Swarm Board with worker states and `@mention` messages. |
| <kbd>Ctrl</kbd>+<kbd>R</kbd> | Continue an interrupted session. |
| <kbd>←</kbd>/<kbd>→</kbd> | Pick `Run`/`Apply`, `Edit`, or `Skip` on confirmations. |
| <kbd>Ctrl</kbd>+<kbd>C</kbd> | Stop the active server turn and kill running child commands, or exit on follow-up. |

## Architecture

| Component | Details |
| --- | --- |
| Protocol & daemon | `kiko-protocol` defines versioned requests, events, interactions, and sandbox policies with zero UI dependencies. `SessionManager` replays `SessionStateSnapshot` on attach and broadcasts live events to connected clients. |
| Sandbox | `SandboxEnforcer` jails path reads, writes, `apply_patch` targets, subagents, and shell commands inside `--sandbox-root`, blocking `..` traversal, symlink escapes, and privileged commands. |
| Compaction & DCP | Two-stage compaction runs automatically (>55% observation masking keeping `#N` handles, >72% structured `[Context Checkpoint]` pinning rules, todos, and modified files without splitting tool pairs). Optional Dynamic Context Pruning (`Settings -> Context pruning (DCP)`, off by default) dedupes repeated reads and purges stale errors per request while noting the KV-cache tradeoff. |
| Distilled memory | Pure-Rust 128-dim vector index with BM25, recency decay, secret redaction, and cosine deduplication. Models store concise `RULE: <do> | AVOID: <don't>` entries in `core` (max 12 pinned) or `note`/`episodic` tiers instead of raw quotes. |
| Themes & mascots | 6 palettes (`violet`, `cyan`, `emerald`, `amber`, `rose`, `mono`) decoupled from 5 silhouettes (`assistant`, `build`, `architect`, `research`, `swarm`). |
| Local sessions | Saves structured turns, `interrupted` state, and full transcripts in `~/.local/state/kiko/sessions/<id>.json` (`0600`, pruned to 200). |
| Local voice | Captures raw PipeWire PCM, applies high-pass filtering, VAD trimming, and AGC limiting, then decodes locally with `whisper-cli` and `ggml-small-q5_1.bin`. |

## Files

| Path | Contents |
| --- | --- |
| `~/.config/kiko/config.toml` | Provider, model, profile, mode, effort, theme, DCP, search, voice, MCP, and update settings (`0600`). |
| `~/.local/state/kiko/memory_v2.json` | Core rules, semantic notes, and episodic vector memory (`0600`). |
| `$XDG_RUNTIME_DIR/kiko/kiko.sock` | Local daemon Unix socket (`0600`). |
| `~/.local/state/kiko/sessions/` | Saved local sessions (`0600`, pruned to 200). |
| `~/.local/state/kiko/logs/` · `backups/` | Rotated session logs and atomic undo backups (`0600`). |
| `~/.local/share/kiko/voice/` · `docvenv/` | Whisper binary/models and lazy document plugin venv. |

## Providers

OpenRouter · Google Gemini · Groq · OpenAI · Anthropic · DeepSeek · Mistral · xAI · Cerebras · Together AI · Ollama · LM Studio · any OpenAI-compatible endpoint

## License

[CC-BY-NC-ND-4.0](LICENSE) · `Copyright (c) 2026 maxy618`
