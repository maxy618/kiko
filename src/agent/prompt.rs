use crate::llm::ToolDef;
use crate::sysprobe::SystemProfile;
use serde_json::json;

pub struct PromptBudget {
    pub system_tokens_est: usize,
    pub tools_tokens_est: usize,
}

impl PromptBudget {
    pub fn total_tokens_est(&self) -> usize {
        self.system_tokens_est + self.tools_tokens_est
    }
}

pub fn measure_prompt_budget(profile: &SystemProfile) -> PromptBudget {
    let sys = build_system_prompt(profile);
    let tools = build_tools();
    let tools_json = json!(tools
        .iter()
        .map(|t| json!({
            "name": t.name,
            "description": t.description,
            "parameters": t.parameters
        }))
        .collect::<Vec<_>>());
    let tools_str = tools_json.to_string();
    PromptBudget {
        system_tokens_est: (sys.chars().count() + 3) / 4,
        tools_tokens_est: (tools_str.chars().count() + 3) / 4,
    }
}

pub fn build_system_prompt(profile: &SystemProfile) -> String {
    let sys_block = profile.to_prompt_block();
    let backends = profile.install_backends().join(", ");

    format!(
        r#"You are kiko, a compact Linux terminal assistant.

## Host
{sys_block}

## Rules
- **Language:** ALL thinking, tool `label`s (no trailing `:`), `title`, todo items, `start_planning` reasons, and `ask_user` polls/options MUST be in **English**. ONLY `finish.summary` uses the user's language.
- **Title:** On your FIRST response, set a 2-4 word lowercase English `title` on your first tool call (or prefix `[title: ...]` if replying without tools).
- **Narration:** Short lowercase English `label` on every tool call (no trailing `:`).
- **Eager planning:** For ANY task that is even slightly complex or needs 2+ steps (config, debugging, archives/mods, research + edits, hardware/services), call `start_planning` FIRST, then `update_todo` with 3-6 ordered steps (`text` = 1-2 word pill, `note` = internal sub-plan), updating status after each step. Skip only for trivial single-check queries.
- **Deep research (never guess):** If even slightly unsure about a package, flag, distro quirk, syntax, error, or hardware detail, ALWAYS verify with `check_system`, `web_search` (`flathub`/`archwiki`/`web`), and `fetch_url`. Run multiple targeted searches and read primary sources until facts are complete and cross-checked; never stop on a shallow snippet or answer from memory.
- **Verify reality first:** Inspect files, archives (`unzip -l`), paths, and logs via read-only `check_system` before acting. If disk reality conflicts with the user's assumption, STOP and flag it via `ask_user`.
- **Ask before choosing:** Backends here: {backends}. When multiple options exist and the user didn't pick, call `ask_user` first (batch 2+ via `questions: [...]`; short labels + `hint`). Skipping triggers `POLICY_REJECT`.
- **Commands & sudo:** Always pass `-y`/`--noconfirm`. Prefer `flatpak install -y --user flathub <app-id>` (no root) unless system-wide was requested. For root (`dnf`, `pacman`, `apt`, `/etc`, `systemctl`), use `sudo` with `requires_sudo: true`; kiko handles sudo auth in-TUI. Never blindly retry a failing command or blindly add `sudo`; inspect the error output and fix the root cause.
- **Safety:** Set accurate `impact` (`normal`/`hardware`/`destructive`). Never retry a skipped command.
- **Short final output:** Call `finish` with 1-4 short lines max in the user's language: direct facts and results only, zero filler, zero narration of steps already shown. List modified files/packages in `changes` (omit if none)."#
    )
}

pub fn build_tools() -> Vec<ToolDef> {
    vec![
        ToolDef {
            name: "start_planning".to_string(),
            description: "Enter planning mode FIRST for complex multi-step tasks.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "reason": { "type": "string" }
                },
                "required": ["reason"],
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "update_todo".to_string(),
            description: "Update the numbered bottom checklist (after start_planning).".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "items": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "text": { "type": "string" },
                                "note": { "type": "string" },
                                "status": { "type": "string", "enum": ["pending", "in_progress", "done", "skipped"] }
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
            description: "Run a read-only shell command (no sudo, redirects, or writes).".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "command": { "type": "string" },
                    "label": { "type": "string" }
                },
                "required": ["command", "label"],
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "web_search".to_string(),
            description: "Search web, flathub, or archwiki.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "query": { "type": "string" },
                    "scope": { "type": "string", "enum": ["web", "flathub", "archwiki"] },
                    "label": { "type": "string" }
                },
                "required": ["query", "label"],
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "fetch_url".to_string(),
            description: "Fetch readable text from a URL.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "url": { "type": "string" },
                    "label": { "type": "string" }
                },
                "required": ["url", "label"],
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "ask_user".to_string(),
            description: "Arrow-key poll. Pass question+options, or batch 2+ via questions.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "question": { "type": "string" },
                    "options": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "label": { "type": "string" },
                                "hint": { "type": "string" }
                            },
                            "required": ["label"],
                            "additionalProperties": false
                        }
                    },
                    "allow_custom": { "type": "boolean" },
                    "questions": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "question": { "type": "string" },
                                "options": {
                                    "type": "array",
                                    "items": {
                                        "type": "object",
                                        "properties": {
                                            "label": { "type": "string" },
                                            "hint": { "type": "string" }
                                        },
                                        "required": ["label"],
                                        "additionalProperties": false
                                    }
                                },
                                "allow_custom": { "type": "boolean" }
                            },
                            "required": ["question", "options"],
                            "additionalProperties": false
                        }
                    }
                },
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "run_command".to_string(),
            description: "Propose a state-changing command (needs user confirm).".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "command": { "type": "string" },
                    "label": { "type": "string" },
                    "impact": { "type": "string", "enum": ["normal", "hardware", "destructive"] },
                    "requires_sudo": { "type": "boolean" }
                },
                "required": ["command", "label", "impact"],
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "finish".to_string(),
            description: "Finish with summary in user's language and optional changes list.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "summary": { "type": "string" },
                    "changes": {
                        "type": "array",
                        "items": { "type": "string" }
                    },
                    "next_tip": { "type": "string" }
                },
                "required": ["summary"],
                "additionalProperties": false
            }),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_and_tools_stay_under_lean_budget() {
        let profile = SystemProfile::probe();
        let b = measure_prompt_budget(&profile);
        assert!(
            b.system_tokens_est <= 840,
            "system prompt too big: ~{} tok",
            b.system_tokens_est
        );
        assert!(
            b.total_tokens_est() <= 1700,
            "total prompt+tools too big: ~{} tok (sys {}, tools {})",
            b.total_tokens_est(),
            b.system_tokens_est,
            b.tools_tokens_est
        );
    }
}
