<div align="center">
  <img src="assets/kiko-hero.gif" alt="kiko v2.5.0" width="760" />

  <p>Linux terminal assistant, coding agent, and local client-server daemon in Rust.</p>

  <p>
    <a href="https://github.com/maxy618/kiko/releases/latest"><img alt="release" src="https://img.shields.io/github/v/release/maxy618/kiko?style=flat-square&labelColor=1e2130&color=bb9af7" /></a>
    <img alt="platform" src="https://img.shields.io/badge/linux-x86__64_%C2%B7_aarch64-9ece6a?style=flat-square&labelColor=1e2130" />
    <a href="LICENSE"><img alt="license" src="https://img.shields.io/badge/license-CC--BY--NC--ND--4.0-787c99?style=flat-square&labelColor=1e2130" /></a>
  </p>

  <p>
    <a href="#showcase">Showcase</a> ·
    <a href="#install">Install</a> ·
    <a href="#profiles">Profiles</a> ·
    <a href="#commands-and-plugins">Commands &amp; Plugins</a> ·
    <a href="#themes">Themes</a> ·
    <a href="#client-server">Client-Server</a> ·
    <a href="#cli">CLI</a> ·
    <a href="#shortcuts">Shortcuts</a>
  </p>
</div>

---

`kiko` splits its terminal UI from a local background Rust daemon (`kiko-server`) over a versioned protocol (`kiko-protocol`). The TUI uses the alternate screen and restores your previous scrollback on exit, leaving a short summary and session ID behind. `Ctrl+C` stops the active server turn and terminates running child commands.

| Metric | Value |
| --- | --- |
| Workspace crates | `kiko` (TUI + server) and `kiko-protocol` (`serde`-only protocol types) |
| Headless build | `kiko-server` builds with `--no-default-features` (no `ratatui` or `crossterm`) |
| Prompt budget | Short base system prompt; plugins load on demand when invoked |
| Transports | Unix socket NDJSON, HTTP/1.1 REST, RFC 6455 WebSocket JSON |
| Color schemes | 10 full editor palettes applied across the entire TUI |

## Showcase

<table>
  <tr>
    <td align="center" width="33%">
      <img src="assets/assistant-demo.gif" alt="assistant and research" width="100%" /><br />
      <b>Assistant + /research</b><br />
      <sub>Recursive web and local research with scrollable <code>Ctrl+O</code> trace</sub>
    </td>
    <td align="center" width="33%">
      <img src="assets/coder-demo.gif" alt="coder chat workspace, diff confirm, and /revert" width="100%" /><br />
      <b>Coder workspace + /revert</b><br />
      <sub>Persistent chat history while thinking, diff confirm, and per-turn undo</sub>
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

The installer places `kiko` in `~/.local/bin`, updates your shell `PATH` (`~/.bashrc`, `~/.zshrc`, `~/.config/fish/config.fish`, or `~/.profile`), and runs `kiko setup` on first install. The guided 7-step setup walks through Provider, Model (searchable live list), Approval Mode (`review`/`auto`/`turbo`), Web Search, Context7 API key, Voice Dictation, and optional MCP servers, writing `~/.config/kiko/config.toml` with mode `0600`. Press `Esc` to step back or `Enter` to keep defaults.

<details>
<summary><b>Build from source</b></summary>

```sh
cargo build --release --bin kiko
install -m 0755 target/release/kiko ~/.local/bin/kiko

# Standalone headless server (no TUI dependencies)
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

`kiko` always starts in `assistant`. Launch `kiko code` (or `kiko code "<task>"`) to start directly in `coder`. Switch profiles for the current session with <kbd>Tab</kbd>, cycle modes with <kbd>Ctrl</kbd>+<kbd>G</kbd>, and cycle approval policy with <kbd>Alt</kbd>+<kbd>A</kbd>.

| Profile | Modes | Purpose |
| --- | --- | --- |
| `assistant` | `auto` (default), `fast`, `deep` | Inspect Linux hosts, install packages, read logs, and run web research. In `auto`, the model picks depth on Turn 1. |
| `coder` | `build`, `architect` | `build` keeps prior chat turns visible while thinking, edits files, runs tests, and supports `/revert`. `architect` stays read-only for design plans and code audits. Add `/persistent` (coder-only) to run autonomous self-check and blind verification gates. |

### Approval modes (`Alt+A` or Settings)

| Mode | Behavior |
| --- | --- |
| `review` | Prompts before every file edit, write, patch, shell command, `code_exec`, and MCP spawn. |
| `auto` (default) | Auto-allows safe workspace edits and dev/build/test commands in `coder`; prompts on system paths, destructive deletes, high-risk commands, and MCP spawns. |
| `turbo` | Runs actions without prompts, while still blocking catastrophic commands (`rm -rf /`, `mkfs`, raw disk writes, fork bombs, `shutil.rmtree("/")`). |

## Commands and plugins

Type `/` or `@` inside the prompt bar to open a prefix-filtered autocomplete popup. Move with <kbd>↑</kbd>/<kbd>↓</kbd>, insert with <kbd>Enter</kbd> or <kbd>Tab</kbd>, and keep typing. You can combine slash commands and plugins in one prompt, such as `/swarm /research @pdf`.

Manage plugins, MCP servers, color schemes, context pruning, and auto-update inside Settings (<kbd>Ctrl</kbd>+<kbd>P</kbd>).

### `/` commands

| Command | Scope | Action |
| --- | --- | --- |
| `/persistent <task>` | Coder | Runs completion gates before stopping: open-task check, real build/test verification, ephemeral self-check Q&A (kept out of main context), and a read-only blind verifier subagent. Full transcripts appear in `Ctrl+O`. |
| `/revert` | Coder / follow-up | Restores all files edited in the last turn (LIFO backup unwind), deletes newly created files, rewinds chat history by one turn, and prefills your previous prompt (warns if shell commands ran). |
| `/remember <text>` | All | Distills a rule from your note and the prior turn, saves it to memory, and prints what it stored. |
| `/research <topic>` | All | Runs multi-round search across the web, Context7, GitHub, StackExchange, ArchWiki, and local files or logs. |
| `/swarm <task>` | All | Spawns a coordinator and parallel workers on a shared `@mention` board with git worktree isolation (`Ctrl+B` opens the board). |

### `@` plugins

| Plugin | Scope | Action |
| --- | --- | --- |
| `@docs` | All | Transform CSV/JSON and generate SVG, HTML, Markdown, or matplotlib charts. |
| `@docx` | All | Generate and edit formatted Word documents (`python-docx`). |
| `@mcp` | All | Parse Claude or Cursor `mcpServers` JSON or TOML, connect stdio MCP servers after confirmation, and save them to `config.toml`. |
| `@pdf` | All | Generate and inspect PDF files (`reportlab`, `pdftoppm`, or headless Chrome). |
| `@playtest` | Coder | Drive headless Chrome over CDP using text-only DOM refs (`[e1]`, `[e2]`), console logs, and network error capture. |
| `@pptx` | All | Create PowerPoint slide decks (`python-pptx`). |
| `@reviewer` | Coder | Spawn a separate read-only reviewer subagent to audit code, diffs, and runtime output. |
| `@search` | All | Force recursive web and documentation search for the current turn. |
| `@xlsx` | All | Build formula-backed Excel workbooks (`openpyxl`). |

## Themes

Pick a color scheme in Settings (<kbd>Ctrl</kbd>+<kbd>P</kbd> -> `Theme`). Each scheme sets backgrounds, borders, text, syntax accents, diff tints, starfield colors, and mascot visor colors across both the prompt bar and active session UI.

| Scheme | Config value | Palette |
| --- | --- | --- |
| Tokyo Night (default) | `tokyo_night` | Deep indigo canvas, blue, and violet |
| Catppuccin Mocha | `catppuccin` | Pastel mauve, lavender, and teal |
| Dracula | `dracula` | Dark purple, pink, and cyan |
| Monokai | `monokai` | Warm charcoal, magenta, lime, and gold |
| Ayu Dark | `ayu_dark` | Obsidian, amber, and sky cyan |
| Darcula | `darcula` | JetBrains charcoal, orange, and steel blue |
| Gruvbox | `gruvbox` | Warm dark, orange, olive, and mustard |
| Nord | `nord` | Frost slate, glacier cyan, and aurora |
| Rosé Pine | `rose_pine` | Plum twilight, rose, gold, and foam |
| One Dark | `one_dark` | Slate dark, blue, purple, and sage |

Legacy theme names (`violet`, `cyan`, `emerald`, `amber`, `rose`, `mono`) map cleanly to the new schemes on load.

## Client-Server

By default, `kiko` launches a local daemon on `$XDG_RUNTIME_DIR/kiko/kiko.sock` (`0700` dir, `0600` socket) and speaks `kiko-protocol` NDJSON. Mobile or desktop clients connect to the same server over loopback HTTP REST and WebSocket.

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

REST routes (`/v1/health`, `/v1/info`, `/v1/sessions`, `/v1/sessions/{id}`, `/v1/active`, `/v1/config`, `/v1/plugins`, `/v1/memory`, `/v1/protocol`) and WebSocket `/v1/ws` require a Bearer token (`Authorization: Bearer <token>` or `?token=<token>`). `--sandbox-root` enforces `workspace_jail` or `read_only` containment across file reads, writes, patches, subagents, and shell commands, resolving dangling symlinks before checking containment.

## CLI

```sh
kiko                         # open full-screen prompt (assistant)
kiko "check disk space"      # run one request in assistant
kiko code                    # open coder workspace
kiko code "fix auth tests"   # start directly in coder
cmd | kiko "explain this"    # pipe command output into context
kiko --session last          # resume a saved session by ID, prefix, or `last`
kiko -m provider/model       # override model for one run
kiko --effort xhigh          # default, none, minimal, low, medium, high, xhigh, max
kiko --no-mascot             # hide animated mascot
kiko --local                 # run in-process instead of local daemon
kiko --connect <endpoint>    # attach to ws:// or unix socket kiko-server
kiko --token <token>         # bearer token for remote kiko-server
kiko sessions                # list saved local sessions
kiko fix                     # diagnose last shell command
kiko undo                    # pick and restore saved file edits
kiko setup                   # run 7-step setup wizard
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
| <kbd>Tab</kbd> | Switch between `assistant` and `coder` for the current session. |
| <kbd>Ctrl</kbd>+<kbd>G</kbd> | Cycle mode (`auto`/`fast`/`deep` or `build`/`architect`). |
| <kbd>Alt</kbd>+<kbd>A</kbd> | Cycle approval policy (`review`/`auto`/`turbo`). |
| <kbd>Ctrl</kbd>+<kbd>K</kbd> | Open searchable model picker (EN and RU layouts). |
| <kbd>Ctrl</kbd>+<kbd>T</kbd> | Cycle reasoning efforts supported by the active model. |
| <kbd>Ctrl</kbd>+<kbd>U</kbd> | Start local voice dictation (`Enter` transcribes, `Esc` or `Ctrl+U` cancels). |
| <kbd>Ctrl</kbd>+<kbd>P</kbd> | Open Settings (model, profile, approval mode, theme, plugins & MCP, memory, context pruning, auto-update). |
| <kbd>Ctrl</kbd>+<kbd>E</kbd> | Jump cursor to end of input line. |
| <kbd>Ctrl</kbd>+<kbd>C</kbd> | Cancel active voice, clear non-empty input, or exit on empty input. |
| <kbd>↑</kbd>/<kbd>↓</kbd>, <kbd>Enter</kbd> | Navigate and insert items in the `/` or `@` autocomplete popup. |

### Active session and resumed lobby

| Key | Action |
| --- | --- |
| <kbd>Ctrl</kbd>+<kbd>O</kbd> | Open step trace. Pick with <kbd>↑</kbd>/<kbd>↓</kbd>, open wrapped scrollable detail with <kbd>Enter</kbd>, close with <kbd>Esc</kbd>. |
| <kbd>Ctrl</kbd>+<kbd>B</kbd> | Open Swarm Board with worker states and `@mention` messages. |
| <kbd>Ctrl</kbd>+<kbd>R</kbd> | Continue an interrupted session. |
| <kbd>←</kbd>/<kbd>→</kbd> | Pick `Run`/`Apply`, `Edit`, or `Skip` on confirmations. |
| <kbd>Ctrl</kbd>+<kbd>C</kbd> | Close open overlay, clear non-empty input, stop active server turn, or exit when idle and empty. |

## Architecture

| Component | Details |
| --- | --- |
| Protocol and daemon | `kiko-protocol` defines versioned requests, events, interactions, and sandbox policies without UI dependencies. `SessionManager` replays `SessionStateSnapshot` on attach and broadcasts live events with sequence deduplication. |
| Sandbox | `SandboxEnforcer` jails path reads, writes, `apply_patch` targets, subagents, and shell commands inside `--sandbox-root`, blocking `..` traversal, symlink escapes (including dangling symlinks), and privileged commands. |
| Persistent loop | `/persistent` enforces open-todo and build/test gates, then runs up to 2 ephemeral Q&A self-check rounds (separate LLM calls outside main context) and up to 2 blind read-only verifier subagent rounds with zero access to the main conversation history. |
| Compaction and pruning | Two-stage compaction runs on long sessions (>55% observation masking keeping `#N` handles, >72% structured `[Context Checkpoint]` pinning rules, todos, and modified files without splitting tool pairs). Optional context pruning (`Settings -> Context pruning`, off by default) trims duplicate reads and old errors per request. |
| Memory | Pure-Rust 128-dim vector index with BM25, recency decay, secret redaction, and cosine deduplication. Stores concise `RULE: <do> | AVOID: <don't>` entries in `core` (max 12 pinned), `notes`, and `history` tiers. |
| Local sessions | Saves structured turns, `interrupted` state, and full transcripts in `~/.local/state/kiko/sessions/<id>.json` (`0600`, pruned to 200). |
| Local voice | Captures raw PipeWire PCM, applies high-pass filtering, VAD trimming, and AGC limiting, then decodes locally with `whisper-cli` and `ggml-small-q5_1.bin`. |

## Files

| Path | Contents |
| --- | --- |
| `~/.config/kiko/config.toml` | Provider, model, profile, mode, effort, theme, context pruning, search, voice, MCP, and update settings (`0600`). |
| `~/.local/state/kiko/memory_v2.json` | Core rules, notes, and history vector memory (`0600`). |
| `$XDG_RUNTIME_DIR/kiko/kiko.sock` | Local daemon Unix socket (`0600`). |
| `~/.local/state/kiko/sessions/` | Saved local sessions (`0600`, pruned to 200). |
| `~/.local/state/kiko/logs/` · `backups/` | Rotated session logs and atomic undo backups (`0600`). |
| `~/.local/share/kiko/voice/` · `docvenv/` | Whisper binary/models and document plugin venv. |

## Providers

OpenRouter · Google Gemini · Groq · OpenAI · Anthropic · DeepSeek · Mistral · xAI · Cerebras · Together AI · Ollama · LM Studio · any OpenAI-compatible endpoint

## License

[CC-BY-NC-ND-4.0](LICENSE) · `Copyright (c) 2026 maxy618`
