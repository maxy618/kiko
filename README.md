<p align="center">
  <img src="assets/kiko-hero.gif" alt="kiko" width="440" />
</p>

Linux terminal assistant written in Rust. Reads your distro, kernel, GPU, and package managers from `/etc` and `/proc`, inspects files before editing them, and asks before running commands.

- `4.4 MB` stripped binary (`libc`, `libm`, `libgcc_s` only, no runtime)
- `~714` system tokens + `~1,292` tool tokens (cached on Anthropic and OpenRouter Anthropic routes)
- No daemon, no telemetry

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/maxy618/kiko/main/install.sh | sh
```

The installer places `kiko` in `~/.local/bin`, adds it to your shell `PATH` (`~/.bashrc`, `~/.zshrc`, `~/.config/fish/config.fish`, or `~/.profile`), and launches `kiko setup` on first install. Pass `--no-modify-path`, `--no-setup`, or `--from-source` to customize.

Or build from source:

```sh
cargo build --release
install -m 0755 target/release/kiko ~/.local/bin/kiko
```

First run prompts for your provider, API key, and model. `kiko` fetches live models from your provider with custom model entry at the top, then saves `~/.config/kiko/config.toml` with mode `0600`.

## Preview

Recorded live at `80×24` on OpenRouter's free `nvidia/nemotron-3.5-super-vl:free` model.

System check:

![kiko system check](assets/demo.gif)

Package install:

![kiko package install](assets/medium.gif)

Multi-step task in `/tmp/kiko-sandbox`:

![kiko multi-step task](assets/complex.gif)

Settings and model picker:

![kiko settings](assets/settings.gif)

## Usage

```sh
kiko                         # open prompt bar
cmd | kiko "explain this"    # pipe command output into context
kiko fix                     # diagnose the last command from shell history
kiko undo                    # pick and restore a saved file edit
kiko undo --list             # print edit backups with timestamps and diffs
kiko undo --last             # restore the latest backup
kiko settings                # model, mode, effort, search, memory, updates, voice
kiko model                   # open searchable model picker
kiko --mode deep             # override mode (fast, normal, deep, safe)
kiko --effort xhigh          # override effort (default, none, minimal, low, medium, high, xhigh, max)
kiko --search / --no-search  # override always-search for one run
kiko -m provider/model       # override model for one run
kiko --no-mascot             # hide animation
kiko info                    # show host profile, prompt size, memory, log dirs
kiko config                  # show active config (API key masked)
kiko update                  # check GitHub releases and update
```

Shortcuts inside the prompt bar:
- `Shift+Tab` (or `Alt+M`) cycles mode: `fast`, `normal`, `deep`, `safe`.
- `Alt+E` cycles reasoning effort.
- `Alt+S` toggles always-search prefetch (`web:on` / `web:off`).
- `Ctrl+P` or `/settings` opens settings, `/model` opens the model picker, `/undo` opens edit backups, `/update` runs updates, and `/remember <fact>` pins a core memory fact.
- `Ctrl+U` starts local voice dictation in any input field (rebindable under `Settings -> Voice`). Press `Enter` to transcribe, or `Esc`/`Ctrl+U` to cancel.
- Toggles save to `config.toml` and persist across runs.

Shortcuts inside a session:
- `Ctrl+O` opens the step trace. Use `↑`/`↓` to move, `Enter` to expand any step across the card, and `Esc` to step back.
- `←`/`→` picks `Run`/`Apply`, `Edit`, or `Skip` on confirmations.
- `Esc` steps back from any settings submenu.
- `Enter` on an empty follow-up line or `Ctrl+C` exits to a plain log in scrollback.

## How it works

- **Host probe:** reads distro, kernel, CPU, RAM, GPU, desktop session, `sudo`, and package managers at startup.
- **Modes:** `fast` batches checks in one turn with minimal narration; `normal` plans multi-step tasks and verifies changes; `deep` mandates a full checklist, cross-checks two independent sources, inspects configs and logs, and runs post-change verification; `safe` blocks all mutations and returns exact commands to run.
- **Parallel read-only execution:** `research_batch` and concurrent read-only tool calls run together while updating each row and mascot state live.
- **Local output index:** outputs over `2 KB` and piped stdin stay in an in-memory buffer (`#1`, `#2`, ...). The model queries exact chunks with `query_output` (`head:`, `tail:`, `lines:A-B`, or keywords) instead of re-running commands.
- **Prompt caching:** sends `cache_control: ephemeral` on Anthropic and OpenRouter `anthropic/*` routes and waits until context passes `36k` chars before compacting older tool outputs.
- **Two-tier memory:** stores durable machine quirks in `~/.config/kiko/memory.toml` (`chmod 600`). Up to 15 core facts load into every prompt; up to 100 extended notes stay searchable via `memory_read` without bloating input tokens.
- **Diff edits and undo:** `edit_file` previews colored unified diffs before writing and saves timestamped backups in `~/.local/state/kiko/backups/`. Run `kiko undo` to inspect reverse diffs and restore files.
- **Search and smart prefetch:** queries DuckDuckGo, Flathub, ArchWiki, GitHub, and local `tldr`/`man`/`whatis` pages (optional Tavily, Brave, or SearXNG). Prefetch skips greetings and local status commands.
- **Sudo and TTY handling:** caches `sudo -v` inside the card for the active session and captures non-interactive output so package managers and `unzip` do not overwrite the UI. Drops to a raw TTY for editors, `ssh`, and interactive programs.
- **Voice dictation:** uses native `whisper-cli` (AVX2+FMA+F16C, Vulkan on discrete GPUs with automatic CPU fallback) with multilingual Whisper models (`small` 56 MB, `medium` 181 MB default, `large` 547 MB) and selectable language (`auto`, `ru`, `en`, etc.) in `~/.local/share/kiko/voice/`.
- **Updates:** checks `github.com/maxy618/kiko/releases/latest` at startup (no API quota) and shows an `Update` / `Skip` prompt when a newer version exists. Toggle off under `Settings -> Auto-update` or set `KIKO_NO_AUTO_UPDATE=1`.
- **Logs and errors:** rotates logs in `~/.local/state/kiko/logs` (50 files, 14 days, 5 MB cap) and retries transient network, `429`, and `5xx` errors with exponential backoff.

## Providers

OpenRouter, Google Gemini, Groq, OpenAI, Anthropic, DeepSeek, Mistral, xAI, Cerebras, Together AI, Ollama, LM Studio, or any OpenAI-compatible endpoint.

## License

[CC-BY-NC-ND-4.0](LICENSE) · `Copyright (c) 2026 maxy618`
