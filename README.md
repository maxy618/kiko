<p align="center">
  <img src="assets/kiko-hero.gif" alt="kiko" width="440" />
</p>

Linux terminal assistant written in Rust. Reads your distro, kernel, GPU, and package managers from `/etc` and `/proc`, checks your system before changing anything, and asks before running commands.

- `3.8 MB` stripped binary (`libc` + `libgcc_s` only, no runtime)
- `~1,366` tokens total prompt and tool schemas (`~603` system + `~763` tools)
- No daemon, no telemetry

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/maxy618/kiko/main/install.sh | sh
```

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
kiko settings                # change model, effort, provider, search, mascot
kiko model                   # open model picker
kiko --effort medium         # override effort (default, off, low, medium, high, max)
kiko -m provider/model       # override model for one run
kiko --no-mascot             # hide animation
kiko info                    # show host profile, prompt size, log dir
kiko config                  # show active config (API key masked)
kiko update                  # check GitHub releases and update
```

Shortcuts inside the prompt bar: `Ctrl+P` or `/settings` opens settings, `/model` opens the model picker. Long or multiline pastes collapse to a character-count badge while sending the full text.

Shortcuts inside a session:
- `Ctrl+O` toggles the step trace.
- `←`/`→` picks `Run`, `Edit`, or `Skip` on command confirmation. Press `Tab` inside `Edit` to change the raw command.
- `Esc` steps back from any settings submenu.
- `Enter` on an empty follow-up line or `Ctrl+C` exits to a short plain log in scrollback.

## How it works

- Probes distro, kernel, CPU, RAM, GPU, desktop session, `sudo`, and package managers at startup.
- Plans multi-step tasks with a numbered checklist while handling quick checks directly.
- Inspects files, archives, and paths before modifying them, and flags mismatches before running commands.
- Asks arrow-key polls when multiple install methods or fixes exist, and waits for confirmation on state changes.
- Captures non-interactive output inside the card so tools like `unzip` do not flood your terminal. Drops to a raw TTY only for `sudo` and interactive programs.
- Retries network failures, `429`, and `5xx` responses with exponential backoff.
- Sets per-provider reasoning effort (`default`, `off`, `low`, `medium`, `high`, `max`) and drops the parameter if a model rejects it.
- Trims large shell and web outputs by keyword relevance to fit free-tier context limits.
- Searches DuckDuckGo, Flathub, and ArchWiki out of the box (optional Tavily, Brave, or SearXNG).
- Rotates session logs in `~/.local/state/kiko/logs` (50 files, 14 days, 5 MB cap).
- Checks GitHub releases in the background every 6 hours and swaps updates after exit. Set `KIKO_NO_AUTO_UPDATE=1` to disable.
- Keeps internal prompts, polls, and exit logs in English. Final answers match your language.

## Providers

OpenRouter, Google Gemini, Groq, OpenAI, Anthropic, DeepSeek, Mistral, xAI, Cerebras, Together AI, Ollama, LM Studio, or any OpenAI-compatible endpoint.

## License

[CC-BY-NC-ND-4.0](LICENSE) · `Copyright (c) 2026 maxy618`
