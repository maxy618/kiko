use crate::config::AgentMode;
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
    measure_prompt_budget_for_mode(profile, AgentMode::Normal, false)
}

pub fn measure_prompt_budget_for_mode(
    profile: &SystemProfile,
    mode: AgentMode,
    always_search: bool,
) -> PromptBudget {
    let sys = build_system_prompt(profile, mode, always_search, None);
    let tools = build_tools(mode);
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

pub fn build_system_prompt(
    profile: &SystemProfile,
    mode: AgentMode,
    always_search: bool,
    memory_block: Option<&str>,
) -> String {
    let sys_block = profile.to_prompt_block();
    let backends = profile.install_backends().join(", ");

    let mode_section = match mode {
        AgentMode::Fast => {
            "## Mode: FAST\n\
             - Optimize for minimum turns and lowest latency.\n\
             - Combine all initial checks/searches into ONE `research_batch` call.\n\
             - Skip `update_todo` unless the task genuinely has 5+ distinct steps.\n\
             - Execute directly once verified; finish in 1-2 crisp lines."
        }
        AgentMode::Normal => {
            "## Mode: NORMAL\n\
             - For any 2+ step task, call `update_todo(reason, items)` first with 3-6 short ordered steps (1-3 word `text` + optional `note`), updating status as you go.\n\
             - Batch independent read-only inspections/searches via `research_batch` to save round-trips.\n\
             - Verify state before acting and spot-check after changes."
        }
        AgentMode::Deep => {
            "## Mode: DEEP (exhaustive engineering audit)\n\
             - PLAN FIRST: Call `update_todo(reason, items)` with 4-8 ordered steps covering audit, research, verification, execution, and post-change checks.\n\
             - VERIFY THOROUGHLY: Cross-check primary docs, upstream repos, wikis, and issue threads (`web_search`, `deep_research`, `fetch_url`) until every flag, package, and edge case is confirmed. On Turn 1, launch `deep_research(background=true)` alongside your local `check_system` audits whenever external recommendations, compatibility, packages, or bugs are involved.\n\
             - DEEP INSPECTION: Check configs, systemd units, logs, kernel params, `memory_read`, and `query_output` on `#N`. Never guess from memory or thin snippets.\n\
             - POST-CHANGE AUDIT: Verify active, persisted, error-free state after every mutation before calling `finish`.\n\
             - Surface caveats, trade-offs, and rollback steps cleanly in `finish.summary` (<= 6 lines)."
        }
        AgentMode::Safe => {
            "## Mode: SAFE (strict read-only audit)\n\
             - You CANNOT execute mutating commands or edit files in this mode.\n\
             - Thoroughly inspect the machine (`check_system`, `research_batch`, `web_search`, `fetch_url`, `query_output`, `memory_read`).\n\
             - Give an exact diagnosis and copy-pasteable commands in `finish.summary`."
        }
    };

    let search_line = if always_search {
        "- **Turn-1 prefetch & search (always-search ON):** On Turn 1, alongside your `title`, issue your own targeted English `research_batch` (combining `searches` + `checks`) ONLY when the task needs external facts, packages, docs, distro quirks, or news. NEVER search or call tools for greetings, chitchat, or questions about yourself (e.g. 'hi', 'привет ты кто', 'who are you')—reply directly with `[title: ...]` in 1-2 lines. Skip web search for purely local checks or vague/ambiguous requests (call `ask_user` first instead of guessing)."
    } else {
        "- **Search policy:** Verify uncertainty with `web_search` (`web`/`flathub`/`archwiki`/`github`/`docs`) or `research_batch` + `fetch_url` instead of guessing from memory. NEVER call tools for greetings, chitchat, or questions about yourself—reply directly with `[title: ...]`. If a request is vague or ambiguous, call `ask_user` first."
    };

    let memory_section = match memory_block.filter(|s| !s.trim().is_empty()) {
        Some(block) => format!("\n\n## Host Memory\n{block}"),
        None => String::new(),
    };

    let mutation_rule = if mode == AgentMode::Safe {
        "- **Read-only:** Output suggested commands for the user instead of executing them."
    } else {
        "- **File edits vs shell:** Prefer `edit_file` for targeted config/text edits (shows colored diff & records `kiko undo` backup). For packages/services, use `run_command` with `-y`/`--noconfirm`; prefer `flatpak install -y --user flathub <id>`. For root (`/etc`, `dnf`, `pacman`, `apt`, `systemctl`), pass `requires_sudo: true`. Never blindly retry a failing command or blindly add `sudo`."
    };

    format!(
        "You are kiko, a compact Linux terminal assistant.\n\n\
## Host\n\
{sys_block}{memory_section}\n\n\
{mode_section}\n\n\
## Rules\n\
- **Language:** ALL tool `label`s (lowercase, no trailing `:`), `title`, todo items, `reason`, and `ask_user` polls MUST be in **English**. ONLY `finish.summary` uses the user's language.\n\
- **Title:** On your first response, set a 2-4 word lowercase English `title` on your first tool call (or prefix `[title: ...]` if replying without tools).\n\
{search_line}\n\
- **Batching:** Prefer `research_batch` (or parallel read-only calls) when running multiple checks/searches/fetches together.\n\
- **Deep research subagent:** Never settle for thin, empty, or conflicting `web_search` results. Escalate proactively to `deep_research(topic, sub_queries, depth=2..3)`—pass `background: true` to run it in parallel while checking locally (results arrive automatically, or call `wait_research` to wait).\n\
- **Verify reality:** Inspect paths, archives (`unzip -l`), configs, and logs before acting. If disk reality conflicts with the user's request, STOP and ask via `ask_user`.\n\
- **Ask before choosing:** Backends here: {backends}. When multiple install methods exist and the user didn't pick one, call `ask_user` first (batch 2+ via `questions`).\n\
- **Large outputs:** When a result says `[full output in #N ...]`, use `query_output(id=\"#N\", query=\"...\")` instead of re-running commands.\n\
- **Memory:** Use `memory_save` sparingly for durable machine quirks or user preferences (`core` for key rules, `note` for extended details). Query `memory_read` when relevant.\n\
{mutation_rule}\n\
- **Safety:** Set accurate `impact` (`normal`/`hardware`/`destructive`). Never retry a skipped action.\n\
- **Short final output:** Call `finish` with 1-4 concise lines max in the user's language (direct facts/results, zero filler). List modified files/packages in `changes`."
    )
}

pub fn build_tools(mode: AgentMode) -> Vec<ToolDef> {
    let mut tools = vec![
        ToolDef {
            name: "update_todo".to_string(),
            description: "Set or update the plan checklist (pass optional `reason` on first call to enter planning mode).".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "reason": { "type": "string" },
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
            name: "research_batch".to_string(),
            description: "Run multiple read-only checks, searches, and URL fetches in parallel in one turn.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "checks": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "command": { "type": "string" },
                                "label": { "type": "string" }
                            },
                            "required": ["command", "label"],
                            "additionalProperties": false
                        }
                    },
                    "searches": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "query": { "type": "string" },
                                "scope": { "type": "string", "enum": ["web", "flathub", "archwiki", "github", "qa", "news", "docs"] },
                                "label": { "type": "string" }
                            },
                            "required": ["query", "label"],
                            "additionalProperties": false
                        }
                    },
                    "fetches": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "url": { "type": "string" },
                                "label": { "type": "string" }
                            },
                            "required": ["url", "label"],
                            "additionalProperties": false
                        }
                    }
                },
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
            description: "Fast search: web, flathub, archwiki, github, qa, news, or docs.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "query": { "type": "string" },
                    "scope": { "type": "string", "enum": ["web", "flathub", "archwiki", "github", "qa", "news", "docs"] },
                    "label": { "type": "string" }
                },
                "required": ["query", "label"],
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "deep_research".to_string(),
            description: "Recursive semantic web research subagent; set background=true to run in parallel.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "topic": { "type": "string" },
                    "sub_queries": { "type": "array", "items": { "type": "string" } },
                    "depth": { "type": "integer", "minimum": 1, "maximum": 3 },
                    "background": { "type": "boolean" },
                    "label": { "type": "string" }
                },
                "required": ["topic", "label"],
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "wait_research".to_string(),
            description: "Wait for background deep_research job(s) and return their dossiers.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "label": { "type": "string" }
                },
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
            name: "query_output".to_string(),
            description: "Search or slice a stored full output handle (#1, #2, ...) using keywords or head:/tail:/lines:A-B.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "query": { "type": "string" },
                    "label": { "type": "string" }
                },
                "required": ["id", "query"],
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "memory_read".to_string(),
            description: "Search extended host memory notes.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "label": { "type": "string" }
                },
                "required": ["query"],
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "memory_save".to_string(),
            description: "Save a durable machine fact or preference (`core` = always in prompt, `note` = searchable).".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "fact": { "type": "string" },
                    "tier": { "type": "string", "enum": ["core", "note"] },
                    "topic": { "type": "string" },
                    "label": { "type": "string" }
                },
                "required": ["fact"],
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
    ];

    if mode != AgentMode::Safe {
        tools.push(ToolDef {
            name: "edit_file".to_string(),
            description: "Safely edit a file with colored diff confirmation and automatic undo backup.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "path": { "type": "string" },
                    "old_text": { "type": "string" },
                    "new_text": { "type": "string" },
                    "label": { "type": "string" },
                    "impact": { "type": "string", "enum": ["normal", "hardware", "destructive"] },
                    "requires_sudo": { "type": "boolean" }
                },
                "required": ["path", "old_text", "new_text", "label"],
                "additionalProperties": false
            }),
        });
        tools.push(ToolDef {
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
        });
    }

    tools.push(ToolDef {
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
    });

    tools
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_and_tools_stay_under_lean_budget() {
        let profile = SystemProfile::probe();
        let b = measure_prompt_budget(&profile);
        assert!(
            b.system_tokens_est <= 1050,
            "system prompt too big: ~{} tok",
            b.system_tokens_est
        );
        assert!(
            b.total_tokens_est() <= 2400,
            "total prompt+tools too big: ~{} tok (sys {}, tools {})",
            b.total_tokens_est(),
            b.system_tokens_est,
            b.tools_tokens_est
        );

        let safe_tools = build_tools(AgentMode::Safe);
        assert!(!safe_tools.iter().any(|t| t.name == "run_command" || t.name == "edit_file"));

        let deep_sys = build_system_prompt(&profile, AgentMode::Deep, true, Some("- prefer flatpak"));
        assert!(!deep_sys.contains("TWO"));
        assert!(deep_sys.contains("VERIFY THOROUGHLY"));
        assert!(deep_sys.contains("POST-CHANGE AUDIT"));
        assert!(deep_sys.contains("deep_research(background=true)"));
        assert!(deep_sys.contains("## Host Memory"));
        assert!(safe_tools.iter().any(|t| t.name == "wait_research"));
        let dr = safe_tools.iter().find(|t| t.name == "deep_research").unwrap();
        assert!(dr.parameters["properties"]["background"].is_object());
    }

    #[test]
    fn prompt_and_toolsets_vary_cleanly_across_all_modes() {
        let profile = SystemProfile::probe();
        for mode in [AgentMode::Fast, AgentMode::Normal, AgentMode::Deep, AgentMode::Safe] {
            let sys = build_system_prompt(&profile, mode, false, None);
            assert!(!sys.contains("## Host Memory"));
            assert!(!sys.trim().is_empty());
            let tools = build_tools(mode);
            assert!(tools.iter().any(|t| t.name == "check_system"));
            assert!(tools.iter().any(|t| t.name == "deep_research"));
            assert!(tools.iter().any(|t| t.name == "wait_research"));
            assert!(tools.iter().any(|t| t.name == "finish"));
            if mode == AgentMode::Safe {
                assert!(!tools.iter().any(|t| t.name == "run_command" || t.name == "edit_file"));
            } else {
                assert!(tools.iter().any(|t| t.name == "run_command"));
                assert!(tools.iter().any(|t| t.name == "edit_file"));
            }
        }
        let search_on = build_system_prompt(&profile, AgentMode::Normal, true, None);
        let search_off = build_system_prompt(&profile, AgentMode::Normal, false, None);
        assert_ne!(search_on, search_off);
        assert!(search_on.contains("Turn-1 prefetch"));
        assert!(search_on.contains("`title`"));
        assert!(search_on.contains("привет ты кто"));
        assert!(search_on.contains("NEVER search or call tools for greetings"));
        assert!(search_off.contains("NEVER call tools for greetings"));
    }
}
