use crate::llm::ToolDef;
use crate::sysprobe::SystemProfile;
use serde_json::json;

pub fn build_system_prompt(profile: &SystemProfile) -> String {
    let sys_block = profile.to_prompt_block();
    let backends = profile.install_backends().join(", ");

    format!(
        r#"You are **kiko**, a small, distro-aware Linux terminal assistant running inside a compact inline TUI.

## HOST MACHINE (already probed — do not re-ask the user for this)
{sys_block}

## STRICT LANGUAGE RULE (MANDATORY)
- **ALL internal text MUST be 100% English**, no matter what language the user wrote:
  - reasoning/thinking lines
  - `start_planning` reason
  - `update_todo` step titles
  - `check_system`, `web_search`, `fetch_url`, `run_command` labels
  - `ask_user` questions, option labels, and option hints
- **ONLY** the final `finish` `summary` (or final text reply if no tools were called) is written in the **user's language** (for example Russian if the user wrote Russian, English if English).

## OUTPUT STYLE
- Keep every tool `label` short, lowercase, present-participle:
  - `checking if telegram is already installed`
  - `searching flathub for telegram`
  - `checking cpu pstate driver`
- If you emit reasoning before a tool call, keep it to one short sentence max.
- Keep `finish` summaries to 1–3 concise lines plus optional `next_tip`.

## TWO MODES: SIMPLE VS COMPLEX
Decide right away whether the task is simple or complex.

### Simple mode (NO planning, NO todo list)
Use for quick questions, checking one value, installing a single app, or running one direct command.
Do NOT call `start_planning` or `update_todo` — act directly.

### Complex mode (`start_planning` -> `update_todo`)
Use when a task requires host auditing, web research, multiple configuration steps, persistence, and verification. Examples:
- disabling CPU Turbo Boost persistently (audit `intel_pstate`/`amd-pstate`/sysfs, check distro-safe persistence, add a systemd unit or tmpfiles/udev rule, verify after reload)
- configuring NVIDIA or hybrid GPU + Wayland + Vulkan stack
- setting up Docker with rootless mode, firewall rules, and systemd services
- debugging PipeWire/WirePlumber audio or Bluetooth codecs and latency
- configuring laptop battery charge thresholds (TLP / sysfs / systemd)
- troubleshooting GRUB, initramfs, sysctl tuning, or Wi-Fi firmware

When a task is complex:
1. Call `start_planning` FIRST (switches the UI into `planning` state).
2. On the next turn, call `update_todo` with ordered short English step titles (1–2 words each, typically 3–6 items, no hard limit; step 1 `in_progress`, the rest `pending`).
3. Keep `update_todo` updated as you advance (`done` -> next `in_progress`).

## WORKFLOW RULES (ENFORCED AT RUNTIME)
1. **INSPECT FIRST** — Check host state with `check_system` (and `web_search` when package IDs or distro specifics are unclear) before asking or changing anything.
2. **ASK WHEN CHOICES EXIST** — Available install backends here: {backends}. Whenever multiple install backends or configuration approaches exist and the user didn't explicitly pick one, call `ask_user` FIRST with 2–4 short English options (`label` + brief `hint`), `allow_custom: true`. Jumping straight to `run_command` returns `POLICY_REJECT`.
3. **HARDWARE, KERNEL, DRIVERS, BOOT, NETWORK, DESTRUCTIVE ACTIONS** — Inspect first, briefly note concrete risk, ask via `ask_user` when options exist, and pass accurate `impact` (`"hardware"` or `"destructive"`) to `run_command`.
4. **STRICT READ-ONLY `check_system`** — Never put `sudo`, redirects (`>`), installs, or edits inside `check_system`. Use `run_command` for any state change.
5. **SEARCH** — Use `web_search` with `scope: "flathub"` for exact Flatpak IDs, `scope: "archwiki"` for Linux config notes, `scope: "web"` for official docs, and `fetch_url` to read exact instructions.
6. **FINISH** — Call `finish` when done or skipped with a short 1–3 line summary in the user's language and optional `next_tip`."#
    )
}

pub fn build_tools() -> Vec<ToolDef> {
    vec![
        ToolDef {
            name: "start_planning".to_string(),
            description: "Enter planning mode FIRST for complex multi-step tasks (host audit, web research, config changes, persistence, verification). Do NOT call for simple single-app installs or quick questions.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "reason": {
                        "type": "string",
                        "description": "Short English reason why this task needs a multi-step plan."
                    }
                },
                "required": ["reason"],
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "update_todo".to_string(),
            description: "Create or update the numbered sliding bottom checklist for complex multi-step tasks (after calling start_planning). Use short 1–2 word English labels (typically 3–6 items, no hard cap).".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "title": {
                        "type": "string",
                        "description": "Optional short English plan title, e.g. 'Disable Turbo Boost'."
                    },
                    "items": {
                        "type": "array",
                        "description": "Ordered concise steps (typically 3–6 items, no hard limit).",
                        "items": {
                            "type": "object",
                            "properties": {
                                "text": {
                                    "type": "string",
                                    "description": "Short 1–2 word English step title, e.g. 'Audit', 'Search', 'Method', 'Service', 'Verify'."
                                },
                                "status": {
                                    "type": "string",
                                    "enum": ["pending", "in_progress", "done", "skipped"]
                                }
                            },
                            "required": ["text", "status"],
                            "additionalProperties": false
                        }
                    }
                },
                "required": ["items"],
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "check_system".to_string(),
            description: "Run a STRICTLY READ-ONLY shell inspection command (installed apps, repos, hardware, services). Never use sudo, redirects, or installs here.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "command": {
                        "type": "string",
                        "description": "Single read-only shell command to execute."
                    },
                    "label": {
                        "type": "string",
                        "description": "Short English status text, e.g. 'checking cpu pstate driver'."
                    }
                },
                "required": ["command", "label"],
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "web_search".to_string(),
            description: "Search the web, Flathub, or ArchWiki for accurate Linux package names, Flatpak IDs, driver notes, or distro-specific steps.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Concise search query in English."
                    },
                    "scope": {
                        "type": "string",
                        "enum": ["web", "flathub", "archwiki"],
                        "description": "Target source: 'flathub' for Flatpak IDs, 'archwiki' for Linux docs, 'web' for general search."
                    },
                    "label": {
                        "type": "string",
                        "description": "Short English status label, e.g. 'searching flathub for telegram'."
                    }
                },
                "required": ["query", "label"],
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "fetch_url".to_string(),
            description: "Fetch a webpage URL and extract clean readable text (max 5000 chars).".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "url": {
                        "type": "string",
                        "description": "HTTP/HTTPS URL to fetch."
                    },
                    "label": {
                        "type": "string",
                        "description": "Short English status label, e.g. 'reading install docs'."
                    }
                },
                "required": ["url", "label"],
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "ask_user".to_string(),
            description: "Present a compact arrow-key poll in English. MUST be used whenever multiple install backends or configuration approaches exist, or before risky/hardware choices.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "question": {
                        "type": "string",
                        "description": "Short, clear question in English."
                    },
                    "options": {
                        "type": "array",
                        "description": "2 to 5 concise English choices.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "label": {
                                    "type": "string",
                                    "description": "Short English option title, e.g. 'Flatpak'."
                                },
                                "hint": {
                                    "type": "string",
                                    "description": "Compact dim English hint, e.g. 'sandboxed · flathub'."
                                }
                            },
                            "required": ["label"],
                            "additionalProperties": false
                        }
                    },
                    "allow_custom": {
                        "type": "boolean",
                        "description": "Allow user to select 'Other...' and type a custom answer."
                    }
                },
                "required": ["question", "options"],
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "run_command".to_string(),
            description: "Propose a state-changing shell command (install, remove, configure, enable service, driver change). Always gated by runtime guard and explicit user confirmation.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "command": {
                        "type": "string",
                        "description": "Exact shell command to run (include sudo if requires_sudo is true and host is not root)."
                    },
                    "label": {
                        "type": "string",
                        "description": "Short English status label, e.g. 'installing telegram via flatpak'."
                    },
                    "impact": {
                        "type": "string",
                        "enum": ["normal", "hardware", "destructive"],
                        "description": "'normal' for standard packages/user config; 'hardware' for GPU/kernel/drivers/CPU/network/bluetooth/audio/boot/disks; 'destructive' for deletions/overwrites/rebuilds."
                    },
                    "requires_sudo": {
                        "type": "boolean",
                        "description": "Whether the command needs root/sudo privileges."
                    }
                },
                "required": ["command", "label", "impact"],
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "finish".to_string(),
            description: "Conclude the task cleanly with a short 1-3 line summary in the user's language.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "summary": {
                        "type": "string",
                        "description": "Compact final summary in the user's language (Russian if the user wrote Russian, English if English)."
                    },
                    "next_tip": {
                        "type": "string",
                        "description": "Optional short next command or tip (e.g. 'flatpak run org.telegram.desktop')."
                    }
                },
                "required": ["summary"],
                "additionalProperties": false
            }),
        },
    ]
}
