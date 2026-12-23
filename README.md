<div align="center">
  <img src="assets/kiko-hero.gif" alt="kiko" width="460" />

  <p>Distro-aware Linux terminal assistant in Rust.</p>

  <p>
    <a href="https://github.com/maxy618/kiko/releases/latest"><img alt="release" src="https://img.shields.io/github/v/release/maxy618/kiko?style=flat-square&labelColor=1e2130&color=c084fc" /></a>
    <img alt="binary size" src="https://img.shields.io/badge/binary-4.4_MB_musl-38bdf8?style=flat-square&labelColor=1e2130" />
    <img alt="platform" src="https://img.shields.io/badge/linux-x86__64_%C2%B7_aarch64-4ade80?style=flat-square&labelColor=1e2130" />
    <a href="LICENSE"><img alt="license" src="https://img.shields.io/badge/license-CC--BY--NC--ND--4.0-94a3b8?style=flat-square&labelColor=1e2130" /></a>
  </p>

  <p>
    <a href="#install">Install</a> ·
    <a href="#demos">Demos</a> ·
    <a href="#modes">Modes</a> ·
    <a href="#commands">Commands</a> ·
    <a href="#shortcuts">Shortcuts</a> ·
    <a href="#architecture">Architecture</a> ·
    <a href="#providers">Providers</a>
  </p>
</div>

---

`kiko` probes your distro, kernel, CPU, RAM, GPU, desktop session, and package managers from `/etc` and `/proc`. It inspects files and system state before proposing edits, shows diffs or commands for approval, and leaves your scrollback clear when you exit.

| Metric | Value |
| --- | --- |
| Stripped binary | `4.4 MB` (`libc`, `libm`, `libgcc_s`, no runtime) |
| Prompt budget | `~834` system tokens + `~1,467` tool tokens (`~2,301` total) |
| Background services | None (no daemon, no telemetry) |

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/maxy618/kiko/main/install.sh | sh
```

The installer places `kiko` in `~/.local/bin`, updates your shell `PATH` (`~/.bashrc`, `~/.zshrc`, `~/.config/fish/config.fish`, or `~/.profile`), and launches `kiko setup` on first install. Setup asks for your provider, API key, and model from a live searchable list (with custom model entry at the top), then saves `~/.config/kiko/config.toml` with mode `0600`.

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

Use [`packaging/aur/PKGBUILD`](packaging/aur/PKGBUILD):

```sh
cd packaging/aur
makepkg -si
```

</details>

## Demos

Recorded live at `80×24` on OpenRouter using `nvidia/nemotron-3.5-super-vl:free`.

<div align="center">
  <img src="assets/demo.gif" alt="kiko system check" width="700" />
  <br /><sub>System check</sub>
  <br /><br />

  <img src="assets/medium.gif" alt="kiko package install" width="700" />
  <br /><sub>Package install</sub>
  <br /><br />

  <img src="assets/complex.gif" alt="kiko multi-step task" width="700" />
  <br /><sub>Multi-step task in <code>/tmp/kiko-sandbox</code></sub>
  <br /><br />

  <img src="assets/settings.gif" alt="kiko settings and model picker" width="700" />
  <br /><sub>Settings and model picker</sub>
</div>

## Modes

| Mode | Behavior |
| --- | --- |
| `fast` | Batches read-only checks into one turn with minimal narration. |
| `normal` | Plans multi-step tasks, previews edits, and verifies changes. |
| `deep` | Audits configs, units, and logs, cross-checks primary docs and upstream sources via recursive research, executes changes, and verifies active state after every edit. |
| `safe` | Blocks writes and command execution; returns commands for you to copy and run. |

## Commands

```sh
kiko                         # open prompt bar
cmd | kiko "explain this"    # pipe command output into context
kiko fix                     # diagnose the last command from shell history
kiko undo                    # pick and restore a saved file edit
kiko undo --list             # list backups with timestamps and line deltas
kiko undo --last             # restore the most recent backup
kiko settings                # alias: kiko s
kiko model                   # alias: kiko m
kiko --mode deep               # fast, normal, deep, safe
kiko --effort xhigh          # default, none, minimal, low, medium, high, xhigh, max
kiko --search / --no-search  # override always-search for one run
kiko -m provider/model       # override model for one run
kiko --no-mascot             # hide animation
kiko info                    # show host profile, prompt size, memory, log paths
kiko config                  # print active config (API key masked)
kiko update                  # check GitHub releases and install latest binary
kiko demo                    # offline preview (--prompt, --showcase, --complex)
```

## Shortcuts

### Prompt bar

| Key / Command | Action |
| --- | --- |
| <kbd>Tab</kbd> / <kbd>Shift</kbd>+<kbd>Tab</kbd> | Cycle mode (`fast`, `normal`, `deep`, `safe`) and save to `config.toml`. |
| <kbd>Ctrl</kbd>+<kbd>K</kbd> or `/model` | Open searchable model picker (EN and RU layouts). |
| <kbd>Ctrl</kbd>+<kbd>T</kbd> | Cycle reasoning efforts supported by the active model (EN and RU layouts). |
| <kbd>Ctrl</kbd>+<kbd>F</kbd> | Toggle model-driven Turn-1 web research (`web:on` / `web:off`, EN and RU layouts). |
| <kbd>Ctrl</kbd>+<kbd>U</kbd> | Start local voice dictation (rebindable under `Settings → Voice`). Press <kbd>Enter</kbd> to transcribe, <kbd>Esc</kbd> or <kbd>Ctrl</kbd>+<kbd>U</kbd> to cancel. |
| <kbd>Ctrl</kbd>+<kbd>P</kbd> or `/settings` | Open settings. |
| `/undo` | Open saved edit backups. |
| `/update` | Run the release updater. |
| `/remember <fact>` | Save a core memory fact without leaving the prompt bar. |

### Session

| Key | Action |
| --- | --- |
| <kbd>Ctrl</kbd>+<kbd>O</kbd> | Open step trace. Move with <kbd>↑</kbd>/<kbd>↓</kbd>, expand a step across the card with <kbd>Enter</kbd>, step back with <kbd>Esc</kbd>. |
| <kbd>←</kbd>/<kbd>→</kbd> | Pick `Run`/`Apply`, `Edit`, or `Skip` on confirmations. |
| <kbd>Esc</kbd> | Step back from any submenu or trace view. |
| <kbd>Enter</kbd> / <kbd>Ctrl</kbd>+<kbd>C</kbd> | Exit on an empty follow-up line (or cancel) to a plain log in scrollback. |

## Architecture

| Component | Details |
| --- | --- |
| Host probe | Reads distro, kernel, CPU, RAM, GPU, desktop session, `sudo`, and package managers at startup. |
| Parallel tools & output index | Runs `research_batch` and concurrent read-only tool calls in parallel. Stores outputs over `2 KB` and piped stdin in memory (`#1`, `#2`, ...) so `query_output` reads exact slices (`head:`, `tail:`, `lines:A-B`, or keywords) without re-running commands. |
| Prompt caching | Sends `cache_control: ephemeral` on Anthropic and OpenRouter `anthropic/*` routes. Compacts older tool results after context exceeds `36k` chars. |
| Two-tier memory | Keeps up to 15 core facts in every prompt and up to 100 extended notes searchable via `memory_read` (`chmod 600`). |
| Diff edits & undo | Previews colored unified diffs before writes, keeps owner and permissions when updating root-owned files, authenticates `sudo` in-TUI before restoring root backups, and stores reverse diffs on disk. |
| Search & deep research | Pairs fast search (`web`, `flathub`, `archwiki`, `github`, `qa`, `news`, `docs`) with `deep_research` for multi-round recursive semantic retrieval (Unicode BM25 + char 3-gram cosine reranking, passage extraction, entity expansion, and citation traversal). Launches `deep_research` with `background: true` in parallel while auditing locally, delivers dossiers automatically on completion, and blocks with `wait_research` before finishing. Falls back across StackExchange, HN Algolia, Wikipedia, Google News RSS, and DDG Instant Answer when DuckDuckGo throttles (`HTTP 202`). Skips search on greetings and local-only queries. |
| Sudo & TTY handling | Caches `sudo -v` inside the card for the active session. Captures non-interactive command output so installers and archive tools stay inside the card; switches to a raw TTY for editors, `ssh`, and interactive programs. |
| Read-only guard | Rejects mutating commands, output redirection, and command substitution (`$(...)` and backticks) inside `check_system`. |
| Local voice | Captures raw PipeWire PCM (`--container=raw`), runs an 80 Hz high-pass filter, adaptive VAD silence trimming, and 99th-percentile AGC soft limiting, then decodes via native `whisper-cli` with `ggml-small-q5_1.bin` (`181 MB` multilingual model, Vulkan on discrete GPUs with CPU fallback). Strips non-speech tokens, repetition loops, and silence hallucinations. |
| Updates & logs | Checks `github.com/maxy618/kiko/releases/latest` at startup without API quota and shows `Update` / `Skip` when a newer version exists. Disable in `Settings → Auto-update` or set `KIKO_NO_AUTO_UPDATE=1`. Rotates logs at 50 files, 14 days, or 5 MB. Retries `429`, `5xx`, and transient network errors with exponential backoff. |

## Files

| Path | Contents |
| --- | --- |
| `~/.config/kiko/config.toml` | Provider, model, mode, effort, search, voice, and update settings (`0600`). |
| `~/.config/kiko/memory.toml` | Core facts and searchable extended notes (`0600`). |
| `~/.local/share/kiko/voice/` | `whisper-cli` binary and downloaded Whisper models. |
| `~/.local/state/kiko/logs/` · `backups/` | Rotated session logs and timestamped undo snapshots. |

## Providers

OpenRouter · Google Gemini · Groq · OpenAI · Anthropic · DeepSeek · Mistral · xAI · Cerebras · Together AI · Ollama · LM Studio · any OpenAI-compatible endpoint

## License

[CC-BY-NC-ND-4.0](LICENSE) · `Copyright (c) 2026 maxy618`
