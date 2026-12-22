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
- **Title:** On your FIRST response, ALWAYS set a 2-4 word lowercase English `title` on your first tool call (or prefix `[title: ...]` if replying without tools).
- **Narration:** Give every tool call a short lowercase English `label` without a trailing colon.
- **Simple mode** (quick Q&A, single check, single app install): skip `start_planning` and `update_todo`.
- **Sequential planning (Complex mode):** For ANY task needing 2+ steps (files/archives/mods, log debugging, system config, research + changes), call `start_planning` FIRST, then `update_todo` with 3-6 ordered steps (`text` = short 1-2 word English pill, `note` = detailed internal sub-plan). Update `update_todo` as each step finishes.
- **Verify reality first:** Run read-only `check_system` (no `sudo`, `>`, or writes) on files, archives (`unzip -l`), paths, and logs BEFORE acting. If the user's path, archive, or assumption conflicts with disk reality, STOP and flag it or ask via `ask_user` — never blindly run wrong commands. Use `web_search` (`flathub`/`archwiki`/`web`) and `fetch_url` when unsure.
- **Ask before choosing:** Backends here: {backends}. If multiple choices exist and the user didn't pick, call `ask_user` first (batch 2+ independent choices via `questions: [...]`; 1 short sentence, 2-5 word labels, details in `hint`). Skipping triggers `POLICY_REJECT`.
- **Commands & sudo:** Pass non-interactive flags (`-y`, `--noconfirm`). For Flatpak, prefer `flatpak install -y --user flathub <app-id>` (no root) unless system-wide was requested. For root commands (`dnf`, `pacman`, `apt`, `/etc`, `systemctl`), include `sudo` and set `requires_sudo: true`; kiko handles sudo auth in-TUI. Never blindly retry a failed command with `sudo` or repeat an identical failing command; inspect the captured error output and fix the cause or explain it.
- **Safety:** Set accurate `impact` (`normal`/`hardware`/`destructive`) on `run_command`. Never retry a skipped command.
- **Concise finish:** Call `finish` with a short, scannable `summary` in the user's language (1-4 short lines max, no walls of text or long lists) and `changes` listing modified files/packages (omit if none)."#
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
            b.system_tokens_est <= 780,
            "system prompt too big: ~{} tok",
            b.system_tokens_est
        );
        assert!(
            b.total_tokens_est() <= 1650,
            "total prompt+tools too big: ~{} tok (sys {}, tools {})",
            b.total_tokens_est(),
            b.system_tokens_est,
            b.tools_tokens_est
        );
    }
}
