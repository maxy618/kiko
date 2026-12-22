<p align="center">
  <img src="assets/kiko-hero.gif" alt="kiko" width="420" />
</p>

Small Linux terminal assistant written in Rust. It reads your distro and hardware from `/etc` and `/proc`, asks before installing or changing anything, and leaves a short plain log in scrollback when it exits.

- 3.8 MB stripped binary (`libc` + `libgcc_s` only, no runtime)
- ~1,272 tokens total prompt + tool schemas (`~515` system + `~757` tools, measured by `kiko info`)
- No background daemon, no telemetry

## Preview

All three task demos below were recorded live on OpenRouter's free `nvidia/nemotron-3.5-super-vl:free` model at `80×24`.

Simple check (starry sky and ground beneath the prompt bar where the buddy strolls, rests, winks, hops, and watches your cursor; follow-up bar and compact exit log):

![kiko simple live demo](assets/demo.gif)

Medium task (checks local state and Flathub, shows a `Confirm` prompt that shifts color with `Run`/`Edit`/`Skip`, safely skipped):

![kiko medium live demo](assets/medium.gif)

Complex task (enters planning mode, steps through a numbered sliding checklist, asks a high-contrast `?` poll, creates and checks files inside an isolated `/tmp/kiko-sandbox`):

![kiko complex live demo](assets/complex.gif)

Settings and live searchable model picker (`kiko settings` / `kiko model`):

![kiko settings](assets/settings.gif)

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/maxy618/kiko/main/install.sh | sh
```

Or build from source:

```sh
cargo build --release
install -m 0755 target/release/kiko ~/.local/bin/kiko
```

On first run, `kiko` asks for a provider, API key, and model. There is no hardcoded default model — it fetches the live list from your provider with `+ add your model` pinned at the top, and writes `~/.config/kiko/config.toml` with mode `0600`.

## Usage

Run `kiko` and press Enter. The line turns into a single-line scrolling input bar with `» `, and when there is room the buddy lives on a starry ground strip underneath — strolling calmly, pausing to look around, winking, hopping, and watching your cursor.

```sh
kiko                         # opens the inline prompt bar
kiko settings                # switch model, provider, search backend, mascot
kiko model                   # jump straight to searchable model picker
kiko update                  # check GitHub releases and update now
kiko info                    # print detected host details, prompt budget, and log dir
kiko config                  # show current config (API key masked)
kiko --no-mascot             # hide the buddy animation
kiko -m provider/model       # override model for one run
kiko demo --prompt           # offline simple-mode demo
kiko demo --prompt --complex # offline planning-mode demo
```

Inside the prompt bar: `Ctrl+P` or `/settings` opens settings, `/model` opens the model picker.

Inside a session:
- `Ctrl+O` (or `Ctrl+E`) toggles the full step trace.
- On `Confirm`, press `←`/`→` to pick `Run` (green), `Edit` (yellow, lets you tell `kiko` what to change or press `Tab` to edit the raw command), or `Skip` (red).
- When a task finishes, the same frame offers `» anything else?` for follow-up questions; press `Enter` on an empty line or `Ctrl+C` to exit to a compact 3-line plain log.
- Session logs rotate automatically in `~/.local/state/kiko/logs` (capped at 50 files, 14 days, 5 MB).

## What it does

- Detects distro, kernel, CPU, RAM, GPU (via `/sys/class/drm`), desktop session, `sudo`, and installed package managers.
- Uses direct mode for quick checks and single-app installs, and planning mode (numbered sliding checklist) for multi-step audits, web research, config changes, and verification.
- Asks an arrow-key `?` poll (supports batching multiple questions as `1/N`) whenever more than one approach exists, and requires confirmation before running state-changing commands.
- Trims large shell and web outputs by keyword relevance and compacts older tool replies so free-tier APIs do not blow through their context window.
- Adapts cleanly on terminal resize and zoom without duplicating frames or touching scrollback lines above it.
- Keeps internal UI, polls, and exit logs in English. Final answers match the language you asked in.
- Searches DuckDuckGo, Flathub, and ArchWiki without extra API keys (optional Tavily, Brave, or SearXNG).
- Checks GitHub releases in the background at most once every 6 hours and swaps in a verified update only after you finish interacting. Set `KIKO_NO_AUTO_UPDATE=1` to disable.

## Supported providers

OpenRouter, Google Gemini, Groq, OpenAI, Anthropic, DeepSeek, Mistral, xAI, Cerebras, Together AI, Ollama, LM Studio, or any OpenAI-compatible endpoint.

## License

Licensed under [CC-BY-NC-ND-4.0](LICENSE) (`Copyright (c) 2026 maxy618`).
