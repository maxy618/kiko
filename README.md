<div align="center">
  <img src="assets/kiko-hero.gif" alt="kiko" width="460" />

  <p>Linux terminal assistant and coding agent in Rust.</p>

  <p>
    <a href="https://github.com/maxy618/kiko/releases/latest"><img alt="release" src="https://img.shields.io/github/v/release/maxy618/kiko?style=flat-square&labelColor=1e2130&color=c084fc" /></a>
    <img alt="platform" src="https://img.shields.io/badge/linux-x86__64_%C2%B7_aarch64-4ade80?style=flat-square&labelColor=1e2130" />
    <a href="LICENSE"><img alt="license" src="https://img.shields.io/badge/license-CC--BY--NC--ND--4.0-94a3b8?style=flat-square&labelColor=1e2130" /></a>
  </p>

  <p>
    <a href="#install">Install</a> ·
    <a href="#profiles">Profiles</a> ·
    <a href="#workflows-and-plugins">Workflows</a> ·
    <a href="#commands">Commands</a> ·
    <a href="#shortcuts">Shortcuts</a> ·
    <a href="#architecture">Architecture</a> ·
    <a href="#providers">Providers</a>
  </p>
</div>

---

`kiko` runs in a full-screen alternate-screen terminal frame and restores your prior scrollback on exit with a compact change summary and session ID. At startup, it probes your distro, kernel, CPU, RAM, GPU, desktop session, and package managers from `/etc` and `/proc`.

| Metric | Value |
| --- | --- |
| Prompt budget | `~665` system tokens + `~1,613` tool tokens (`~2,278` total) |
| Runtime | Static Rust binary (`musl`), zero daemon, zero telemetry |
| Layouts | Wide (`>=92` cols), standard (`62..91` cols), narrow (`34..61` cols) |

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/maxy618/kiko/main/install.sh | sh
```

The installer copies `kiko` to `~/.local/bin`, updates your shell `PATH` (`~/.bashrc`, `~/.zshrc`, `~/.config/fish/config.fish`, or `~/.profile`), and opens `kiko setup` on first install. Setup asks for your provider, API key, and model from a live searchable list, then saves `~/.config/kiko/config.toml` with mode `0600`.

<details>
<summary><b>Installer flags</b></summary>

- `--no-modify-path`: skip edits to shell rc files.
- `--no-setup`: skip the interactive setup wizard after install.
- `--from-source`: compile with Cargo instead of downloading a release tarball.

</details>

<details>
<summary><b>Build from source</b></summary>

```sh
cargo build --release
install -m 0755 target/release/kiko ~/.local/bin/kiko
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

Switch profiles with <kbd>Tab</kbd> and cycle sub-modes with <kbd>Ctrl</kbd>+<kbd>G</kbd>.

| Profile | Sub-modes | Purpose |
| --- | --- | --- |
| `assistant` | `auto` (default), `fast`, `normal`, `deep` | Inspect Linux systems, install packages, read logs, and run web research. In `auto`, the model picks depth on Turn 1. |
| `coder` | `normal`, `persistent` (`/goal`) | Edit code with `read_file`, `write_file`, `edit_file`, `apply_patch`, `glob_files`, `grep_search`, `code_exec`, and git worktree swarms. `persistent` keeps working and running tests until verification passes. |

## Workflows and plugins

Type `/` for multi-step workflows and commands, or `@` to load a plugin on demand. Base prompts carry a one-line plugin catalog; full tool schemas load only after you invoke a plugin or the model calls `load_plugin`.

### `/` workflows

| Command | Action |
| --- | --- |
| `/teamwork` | Start a swarm of parallel workers on a shared board with `@mention` wakeups and git worktree isolation (`/swarm`, `/roy` aliases). |
| `/deep_research` | Run multi-round recursive web and local codebase research (`/research` alias). |
| `/goal <task>` | Enable `coder` `persistent` mode with verification gates before exit. |
| `/sessions` | Browse and resume saved local sessions. |
| `/plugins` | List built-in and custom user plugins. |
| `/settings` | Open the settings screen. |
| `/model` | Open the searchable model picker. |
| `/undo` | Inspect and restore saved file edits. |
| `/remember <fact>` | Save a core memory fact. |
| `/update` | Check GitHub releases and install the newest build. |

### `@` lazy-loaded plugins

| Plugin | Action |
| --- | --- |
| `@search` | Run recursive search with Context7 docs, DuckDuckGo, StackExchange, Reddit, Wikipedia, and package registries. |
| `@xlsx` | Build formula-backed Excel workbooks via `openpyxl` in a lazy venv (`~/.local/share/kiko/docvenv`). |
| `@docx` | Generate formatted Word documents via `python-docx`. |
| `@pptx` | Create PowerPoint slide decks via `python-pptx`. |
| `@pdf` | Generate and inspect PDF files via `reportlab` and `pdftoppm`. |
| `@docs` | Shared document layout and visual check helpers. |
| `@playtest` | Drive headless Chrome over CDP using text-only DOM refs (`[e1]`, `[e2]`), console logs, and network error capture. Works with non-vision models (`@browser` alias). |
| `@reviewer` | Spawn an independent review pass over output and diffs (`@review` alias). |
| `@mcp` | Connect configured stdio JSON-RPC 2.0 MCP servers. |

Place custom plugins in `~/.config/kiko/plugins/<name>/plugin.toml` with an optional `SKILL.md`.

## Commands

```sh
kiko                         # open full-screen prompt
cmd | kiko "explain this"    # pipe command output into context
kiko --profile coder         # launch in coder profile
kiko --mode deep             # set depth: auto, fast, normal, deep
kiko --session last          # resume the latest local session
kiko -s <id-or-prefix>       # resume a session by ID or prefix
kiko sessions                # list saved local sessions
kiko --search / --no-search  # override web search for one run
kiko --effort xhigh          # default, none, minimal, low, medium, high, xhigh, max
kiko -m provider/model       # override model for one run
kiko --no-mascot             # hide animation
kiko fix                     # diagnose the last command from shell history
kiko undo                    # pick and restore a saved file edit
kiko settings                # alias: kiko s
kiko model                   # alias: kiko m
kiko info                    # show host profile, prompt size, memory, session paths
kiko config                  # print active config (API key masked)
kiko update                  # check GitHub releases and update binary
kiko demo                    # offline TUI preview
```

## Shortcuts

### Prompt screen

| Key | Action |
| --- | --- |
| <kbd>Tab</kbd> | Switch between `assistant` and `coder` and save to `config.toml`. |
| <kbd>Ctrl</kbd>+<kbd>G</kbd> | Cycle sub-mode (`auto`/`fast`/`normal`/`deep` or `normal`/`persistent`). |
| <kbd>Ctrl</kbd>+<kbd>K</kbd> | Open searchable model picker (EN and RU layouts). |
| <kbd>Ctrl</kbd>+<kbd>T</kbd> | Cycle reasoning efforts supported by the active model (EN and RU layouts). |
| <kbd>Ctrl</kbd>+<kbd>U</kbd> | Start local voice dictation (rebind in `Settings -> Voice`). Press <kbd>Enter</kbd> to transcribe, <kbd>Esc</kbd> or <kbd>Ctrl</kbd>+<kbd>U</kbd> to cancel. |
| <kbd>Ctrl</kbd>+<kbd>P</kbd> | Open settings. |

### Active session

| Key | Action |
| --- | --- |
| <kbd>Ctrl</kbd>+<kbd>O</kbd> | Open step trace. Move with <kbd>↑</kbd>/<kbd>↓</kbd>, expand with <kbd>Enter</kbd>, go back with <kbd>Esc</kbd>. |
| <kbd>Ctrl</kbd>+<kbd>B</kbd> | Open the Swarm Board with worker states and `@mention` messages. |
| <kbd>←</kbd>/<kbd>→</kbd> | Pick `Run`/`Apply`, `Edit`, or `Skip` on confirmations. |
| <kbd>Esc</kbd> | Return from any submenu, trace view, or board view. |
| <kbd>Enter</kbd> / <kbd>Ctrl</kbd>+<kbd>C</kbd> | Exit on an empty follow-up line to scrollback with summary and session ID. |

## Architecture

| Component | Details |
| --- | --- |
| Recursive search | Routes queries across Context7 REST API (optional API key in Settings), DuckDuckGo HTML and Lite, Wikipedia (EN/RU), Google News RSS, Reddit JSON, StackExchange, GitHub, crates.io, npm, PyPI, Flathub, and local `man`/`tldr`. Fetches top pages in parallel inside a single tool call. Toggle web search in `Settings -> Web search` (`on` by default). |
| Hybrid memory | Pure-Rust 128-dim L2-normalized vector index (EN/RU word unigrams, bigrams, char 3-4 grams) paired with BM25, recency decay, cwd bonus, secret redaction, and cosine deduplication across `core`, `semantic`, and `episodic` tiers (`memory_v2.json`). Migrates legacy `memory.toml` on load. |
| Local sessions | Saves conversations to `~/.local/state/kiko/sessions/<id>.json` (`0700` dir, `0600` files, pruned to 200). Resume with `kiko --session <id>` or `kiko --session last`. |
| Context & code mode | Stores large tool outputs under `#N` handles for slice or regex inspection via `query_output`. Scales message compaction to each model's `context_length`. Runs Python/bash/node code through `code_exec` to fold multi-step logic into one turn. |
| Swarm engine | Manages worker lifecycles (`waiting`, `working`, `stopped`, `killed`), isolated `git worktree` workspaces (`share`/`branch`, with non-git copy fallback), `@mention` wakeups, and model switching. |
| Diff edits & undo | Previews colored unified diffs, keeps owner and permissions on root-owned files, authenticates `sudo` inside the card when required, and stores `0600` reverse backups. |
| Local voice | Captures raw PipeWire PCM (`--container=raw`), applies an 80 Hz high-pass filter, VAD trimming, and AGC limiting, then decodes with `whisper-cli` and `ggml-small-q5_1.bin`. |
| Updates & logs | Checks `github.com/maxy618/kiko/releases/latest` at startup (disable in `Settings -> Auto-update` or set `KIKO_NO_AUTO_UPDATE=1`) and verifies SHA-256 checksums before replacing the binary. Rotates logs at 50 files, 14 days, or 5 MB. |

## Files

| Path | Contents |
| --- | --- |
| `~/.config/kiko/config.toml` | Provider, model, profile, depth, effort, search, voice, MCP, and update settings (`0600`). |
| `~/.config/kiko/memory_v2.json` | Core, semantic, and episodic vector memory (`0600`). |
| `~/.config/kiko/plugins/` | Custom user plugins (`plugin.toml` + optional `SKILL.md`). |
| `~/.local/state/kiko/sessions/` | Saved local sessions (`0600`, pruned to 200). |
| `~/.local/state/kiko/logs/` · `backups/` | Rotated session logs and undo snapshots (`0600`). |
| `~/.local/share/kiko/voice/` · `docvenv/` | Whisper binary/models and lazy document plugin venv. |

## Providers

OpenRouter · Google Gemini · Groq · OpenAI · Anthropic · DeepSeek · Mistral · xAI · Cerebras · Together AI · Ollama · LM Studio · any OpenAI-compatible endpoint

## License

[CC-BY-NC-ND-4.0](LICENSE) · `Copyright (c) 2026 maxy618`
