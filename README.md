# kiko

Small Linux terminal assistant written in Rust. It reads your distro and hardware from `/etc` and `/proc`, asks before installing or changing anything, and stays out of your terminal history when it exits.

- 3.7 MB stripped binary (`libc` + `libgcc_s` only, no runtime)
- ~3 ms startup (`kiko info` measured on Linux x86_64)
- No background daemon, no telemetry

## Preview

Simple task (no checklist):

![kiko simple demo](assets/demo.gif)

Complex task (enters `planning` mode, then steps through a numbered checklist that slides across narrow screens):

![kiko complex planning demo](assets/complex.gif)

Model switcher (`kiko settings` / `kiko model`):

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

On first run, `kiko` asks for a provider, API key, and model (it fetches the live model list from the provider and keeps a `+ add your model` entry at the top). Config is saved to `~/.config/kiko/config.toml` with mode `0600`.

## Usage

```sh
kiko                         # opens the inline prompt on the current line
kiko -q "install telegram"   # one-shot query
kiko -m openai/gpt-4.1-mini  # override model for one run
kiko --no-mascot             # hide the buddy animation
kiko settings                # switch model, provider, search backend, mascot
kiko model                   # jump straight to searchable model picker
kiko update                  # check GitHub releases and update now
kiko info                    # print detected distro, CPU, RAM, GPU, package managers
kiko config                  # show current config (API key masked)
kiko demo --prompt           # offline simple-mode demo
kiko demo --prompt --complex # offline planning-mode demo
```

Inside the prompt bar: `Ctrl+P` or `/settings` opens settings, `/model` opens the model picker.

Inside a session: `Ctrl+O` (or `Ctrl+E`) toggles the step trace. `Ctrl+C` restores the terminal and prints a one-line cancel summary.

## What it does

- Detects distro, kernel, CPU, RAM, GPU (via `/sys/class/drm`, without invoking `lspci`), desktop session, `sudo`, and installed package managers.
- Decides between direct mode (simple questions or single app installs) and planning mode (tasks that need auditing, web lookups, config changes, and verification).
- Shows an arrow-key poll whenever multiple package managers or approaches exist, and requires confirmation before running commands that modify the system.
- Keeps internal UI, polls, and cancel logs in English. Final answers match the language you asked in.
- Searches DuckDuckGo, Flathub, and ArchWiki without extra API keys (optional Tavily, Brave, or SearXNG).
- Checks GitHub releases in the background at most once every 6 hours and swaps in a verified update only after you finish interacting. Set `KIKO_NO_AUTO_UPDATE=1` to turn it off.

## Supported providers

OpenRouter, Google Gemini, Groq, OpenAI, Anthropic, DeepSeek, Mistral, xAI, Cerebras, Together AI, Ollama, LM Studio, or any OpenAI-compatible endpoint.

## License

All rights reserved. See [LICENSE](LICENSE) for personal use terms.
