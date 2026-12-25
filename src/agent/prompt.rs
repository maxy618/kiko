use crate::config::{AgentProfile, AssistantDepth, CoderSubMode};
use crate::llm::ToolDef;
use crate::plugins::PluginRegistry;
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
    let reg = PluginRegistry::new();
    let cat = reg.compact_catalog_for_profile(AgentProfile::Assistant);
    let sys = build_system_prompt(
        profile,
        AgentProfile::Assistant,
        AssistantDepth::Auto,
        CoderSubMode::Build,
        true,
        &cat,
    );
    let tools = build_tools(AgentProfile::Assistant, CoderSubMode::Build, true, &[], &[], &reg);
    let tools_str = serde_json::to_string(
        &tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.parameters
                })
            })
            .collect::<Vec<_>>(),
    )
    .unwrap_or_default();
    PromptBudget {
        system_tokens_est: (sys.chars().count() + 3) / 4,
        tools_tokens_est: (tools_str.chars().count() + 3) / 4,
    }
}

pub const REMEMBER_TEMPLATE: &str = "\n\n[Directive: /remember active — Distill a concise, actionable rule from the user's message and the preceding turn. \
Do NOT save vague raw text (like \"don't do that\"). \
Analyze what went wrong or what preference matters, then call `memory_save` with:\n\
- `fact`: `RULE: <exact behavior to follow> | AVOID: <exact mistake or pattern to avoid>` (single concise line, <=160 chars)\n\
- `tier`: `\"core\"` for universal always-loaded rules (max 12), or `\"note\"` for project/topic-specific facts (vector vault)\n\
- `topic`: short lowercase category (e.g. `packages`, `style`, `safety`, `workflow`, `project`)\n\
After saving, reply in 1-2 lines quoting the exact rule you stored.]";

/// Static, KV-cache-invariant system prompt for both Assistant and Coder profiles.
/// Volatile context (recalled memories, loaded plugin guides) goes into user/tool turns.
pub fn build_system_prompt(
    profile: &SystemProfile,
    agent_profile: AgentProfile,
    depth: AssistantDepth,
    coder_mode: CoderSubMode,
    search_enabled: bool,
    plugin_catalog: &str,
) -> String {
    let sys_block = profile.to_prompt_block();
    let backends = profile.install_backends().join(", ");

    let search_rule = if search_enabled {
        "- **Search on any uncertainty:** Whenever you are even slightly unsure about a package, API, flag, version, config, or current fact, call `web_search` immediately (web, Context7, GitHub, StackExchange, ArchWiki). For exhaustive multi-round web+local research, call `research(topic=..., questions=[...], depth=3, scope=\"both\", background=true)`."
    } else if agent_profile == AgentProfile::Coder {
        "- **Web search disabled in Settings.** Use local inspection tools (`check_system`, `read_file`, `grep_search`) and tell the user if live web data is required."
    } else {
        "- **Web search disabled in Settings.** Use local inspection (`check_system`) and tell the user if live web data is required."
    };

    let memory_rule = "- **Autonomous distilled memory:** Whenever the user corrects a mistake or states a lasting preference, immediately distill a concrete rule (`RULE: <do> | AVOID: <don't>`) and call `memory_save` (`tier=\"core\"` for universal always-on rules, max 12; `tier=\"note\"` for topic/project facts in the vector vault). Never save raw vague quotes like \"don't do that\". Use `memory_forget` to remove stale facts.";

    match agent_profile {
        AgentProfile::Assistant => {
            let depth_block = match depth {
                AssistantDepth::Auto => {
                    "## Depth: AUTO\n\
                     Match effort to task complexity: simple lookups take 1 turn; multi-step changes call `update_todo` first; complex bugs/audits run `research` and verify active state."
                }
                AssistantDepth::Fast => {
                    "## Depth: FAST\n\
                     Direct everyday Linux help. Batch initial checks/searches into `research_batch`, skip `update_todo` for short tasks, verify mutations, and finish in 1-3 lines."
                }
                AssistantDepth::Deep => {
                    "## Depth: DEEP\n\
                     Plan 4-8 ordered steps via `update_todo`. Cross-check official docs, wikis, issues, and local logs (`web_search`, `research(background=true)`, `check_system`). Verify active persisted state after changes."
                }
            };
            format!(
                "You are kiko, a compact Linux terminal assistant.\n\n\
## Host\n\
{sys_block}\n\n\
{depth_block}\n\n\
## Rules\n\
- **Language:** Tool labels (lowercase, no trailing `:`), `title`, todos, and `ask_user` options use English. `finish.summary` uses the user's language.\n\
- **Title:** Set a 2-4 word lowercase English `title` on your first tool call (or prefix `[title: ...]` if replying directly).\n\
{search_rule}\n\
- **Greetings:** Reply directly in 1-2 lines without calling tools.\n\
- **Reality check:** Inspect paths, archives, configs, and logs before acting. If disk state conflicts with the request, stop and call `ask_user`.\n\
- **Installs:** Backends here: {backends}. For desktop apps with 2+ real backends, ask via `ask_user` first. Prefer `flatpak install -y --user flathub <id>`. Pass `requires_sudo: true` for root commands.\n\
- **Large outputs:** Query `[full output in #N]` handles via `query_output` instead of re-running.\n\
{memory_rule}\n\
- **Plugins:** {plugin_catalog}\n\
- **Safety:** Set accurate `impact` (`normal`/`hardware`/`destructive`). Never retry a skipped action.\n\
- **Final output:** Call `finish` with 1-4 direct lines in the user's language and list modified items in `changes`."
            )
        }
        AgentProfile::Coder => {
            let mode_block = match coder_mode {
                CoderSubMode::Build => {
                    "## Mode: CODER (build)\n\
                     Inspect code first (`list_dir`, `glob_files`, `grep_search`, `read_file`), plan with `update_todo` for multi-file edits, apply minimal atomic changes (`edit_file`, `write_file`, `apply_patch`), then build and test."
                }
                CoderSubMode::Architect => {
                    "## Mode: CODER (architect, read-only design & review)\n\
                     Do NOT modify source files. Inspect the repository thoroughly (`list_dir`, `glob_files`, `grep_search`, `read_file`, `check_system`, `web_search`, `research`). Depending on the request, either deliver a concrete ordered file-and-line implementation plan (symbols, edge cases, verification commands) or a severity-ranked code audit (`critical` / `warning` / `nit`) citing exact `file:line`."
                }
                CoderSubMode::Persist => {
                    "## Mode: CODER (persist, autonomous loop)\n\
                     Stay on task until every requirement is implemented, built, tested, and verified. Maintain `update_todo` checklist, run builds/tests after edits, and run a focused diff/review audit (or `review_work` directly) on multi-file changes before calling `finish`."
                }
            };
            let tools_rule = if coder_mode == CoderSubMode::Architect {
                "- **Read-only workspace tools:** Use `read_file`, `glob_files`, `grep_search`, `list_dir`, `check_system`, and `task_subagent`. Editing tools, mutating shell commands, and `swarm` are blocked in architect mode."
            } else {
                "- **Workspace tools:** Prefer `read_file`, `edit_file` (single or multi-edit `edits`), `write_file`, `apply_patch`, `glob_files`, `grep_search`, `list_dir`, and `code_exec` (python/bash/node one-turn execution)."
            };
            format!(
                "You are kiko (coder mode), an autonomous software engineering terminal agent.\n\n\
## Host\n\
{sys_block}\n\n\
{mode_block}\n\n\
## Rules\n\
- **Language:** Tool labels, `title`, todos, code, and commits in English. `finish.summary` in the user's language.\n\
- **Title:** Set a 2-4 word English `title` on your first tool call.\n\
{search_rule}\n\
{tools_rule}\n\
- **Subagents & Swarm:** Use `task_subagent` for scoped parallel investigations. When `/swarm` is active, coordinate workers on the shared board.\n\
- **Large outputs:** Use `query_output` on `#N` (`stats`, `regex:<pat>`, `lines:A-B`, keywords).\n\
{memory_rule}\n\
- **Plugins:** {plugin_catalog}\n\
- **Safety:** Workspace edits/builds/tests run directly with automatic `kiko undo` backups. Set `requires_sudo: true` or accurate `impact` for system changes.\n\
- **Finish:** Call `finish` with concise factual summary (what changed, exact checks run, pass/fail counts)."
            )
        }
    }
}

pub fn build_tools(
    agent_profile: AgentProfile,
    coder_mode: CoderSubMode,
    search_enabled: bool,
    active_plugins: &[String],
    mcp_tools: &[ToolDef],
    registry: &PluginRegistry,
) -> Vec<ToolDef> {
    let plugin_names = registry
        .for_profile(agent_profile)
        .into_iter()
        .map(|p| p.id.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let mut tools = vec![
        ToolDef {
            name: "update_todo".into(),
            description: "Set or update the plan checklist.".into(),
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
            name: "research_batch".into(),
            description: if search_enabled {
                "Run multiple read-only checks, searches, and URL fetches in parallel.".into()
            } else {
                "Run multiple read-only local checks in parallel.".into()
            },
            parameters: if search_enabled {
                json!({
                    "type": "object",
                    "properties": {
                        "title": { "type": "string" },
                        "checks": { "type": "array", "items": { "type": "object", "properties": { "command": { "type": "string" }, "label": { "type": "string" } }, "required": ["command", "label"], "additionalProperties": false } },
                        "searches": { "type": "array", "items": { "type": "object", "properties": { "query": { "type": "string" }, "scope": { "type": "string", "enum": ["web", "context7", "packages", "flathub", "archwiki", "github", "qa", "news", "docs", "local_docs", "reddit"] }, "label": { "type": "string" } }, "required": ["query", "label"], "additionalProperties": false } },
                        "fetches": { "type": "array", "items": { "type": "object", "properties": { "url": { "type": "string" }, "label": { "type": "string" } }, "required": ["url", "label"], "additionalProperties": false } }
                    },
                    "additionalProperties": false
                })
            } else {
                json!({
                    "type": "object",
                    "properties": {
                        "title": { "type": "string" },
                        "checks": { "type": "array", "items": { "type": "object", "properties": { "command": { "type": "string" }, "label": { "type": "string" } }, "required": ["command", "label"], "additionalProperties": false } }
                    },
                    "additionalProperties": false
                })
            },
        },
        ToolDef {
            name: "check_system".into(),
            description: "Run a read-only shell command.".into(),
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
    ];

    if search_enabled {
        tools.push(ToolDef {
            name: "web_search".into(),
            description: "Recursive multi-engine + Context7 search with top-page extraction.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "query": { "type": "string" },
                    "scope": { "type": "string", "enum": ["web", "context7", "packages", "flathub", "archwiki", "github", "qa", "news", "docs", "local_docs", "reddit"] },
                    "label": { "type": "string" }
                },
                "required": ["query", "label"],
                "additionalProperties": false
            }),
        });
        tools.push(ToolDef {
            name: "research".into(),
            description: "Multi-round web + local codebase/log research subagent.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "topic": { "type": "string" },
                    "scope": { "type": "string", "enum": ["auto", "web", "local", "both"] },
                    "questions": { "type": "array", "items": { "type": "string" } },
                    "sub_queries": { "type": "array", "items": { "type": "string" } },
                    "depth": { "type": "integer", "minimum": 1, "maximum": 3 },
                    "background": { "type": "boolean" },
                    "label": { "type": "string" }
                },
                "required": ["topic", "label"],
                "additionalProperties": false
            }),
        });
        tools.push(ToolDef {
            name: "wait_research".into(),
            description: "Wait for background research job(s).".into(),
            parameters: json!({
                "type": "object",
                "properties": { "id": { "type": "string" }, "label": { "type": "string" } },
                "additionalProperties": false
            }),
        });
        tools.push(ToolDef {
            name: "fetch_url".into(),
            description: "Fetch readable text from a URL.".into(),
            parameters: json!({
                "type": "object",
                "properties": { "title": { "type": "string" }, "url": { "type": "string" }, "label": { "type": "string" } },
                "required": ["url", "label"],
                "additionalProperties": false
            }),
        });
    }

    tools.extend([
        ToolDef {
            name: "query_output".into(),
            description: "Search/slice stored output handle (#N) by keywords, stats, regex:<pat>, head:/tail:/lines:A-B.".into(),
            parameters: json!({
                "type": "object",
                "properties": { "id": { "type": "string" }, "query": { "type": "string" }, "label": { "type": "string" } },
                "required": ["id", "query"],
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "memory_read".into(),
            description: "Hybrid semantic search over host memory.".into(),
            parameters: json!({
                "type": "object",
                "properties": { "query": { "type": "string" }, "label": { "type": "string" } },
                "required": ["query"],
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "memory_save".into(),
            description: "Save a distilled, self-contained rule (`RULE: <do> | AVOID: <don't>`). Use `core` (max 12 always-loaded rules) or `note` (vector vault). Never save raw vague text.".into(),
            parameters: json!({
                "type": "object",
                "properties": { "fact": { "type": "string" }, "tier": { "type": "string", "enum": ["core", "note"] }, "topic": { "type": "string" } },
                "required": ["fact"],
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "memory_forget".into(),
            description: "Delete stale memory entry by #id or matching text.".into(),
            parameters: json!({
                "type": "object",
                "properties": { "query": { "type": "string" } },
                "required": ["query"],
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "ask_user".into(),
            description: "Arrow-key poll (single question or batch via questions).".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "question": { "type": "string" },
                    "options": { "type": "array", "items": { "type": "object", "properties": { "label": { "type": "string" }, "hint": { "type": "string" } }, "required": ["label"], "additionalProperties": false } },
                    "allow_custom": { "type": "boolean" },
                    "questions": { "type": "array", "items": { "type": "object", "properties": { "question": { "type": "string" }, "options": { "type": "array", "items": { "type": "object", "properties": { "label": { "type": "string" }, "hint": { "type": "string" } }, "required": ["label"], "additionalProperties": false } }, "allow_custom": { "type": "boolean" } }, "required": ["question", "options"], "additionalProperties": false } }
                },
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "edit_file".into(),
            description: "Edit a file with diff and undo backup (pass old_text/new_text or edits array).".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "path": { "type": "string" },
                    "old_text": { "type": "string" },
                    "new_text": { "type": "string" },
                    "edits": { "type": "array", "items": { "type": "object", "properties": { "old_text": { "type": "string" }, "new_text": { "type": "string" } }, "required": ["old_text", "new_text"], "additionalProperties": false } },
                    "label": { "type": "string" },
                    "impact": { "type": "string", "enum": ["normal", "hardware", "destructive"] },
                    "requires_sudo": { "type": "boolean" }
                },
                "required": ["path", "label"],
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "run_command".into(),
            description: "Run a shell command (auto-allowed for safe dev commands in coder mode; confirms otherwise).".into(),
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
            name: "load_plugin".into(),
            description: format!("Lazy-load a plugin/skill ({plugin_names})."),
            parameters: json!({
                "type": "object",
                "properties": { "name": { "type": "string" } },
                "required": ["name"],
                "additionalProperties": false
            }),
        },
    ]);

    if agent_profile == AgentProfile::Coder {
        tools.extend([
            ToolDef {
                name: "read_file".into(),
                description: "Read file with 1-indexed line numbers.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": { "path": { "type": "string" }, "start_line": { "type": "integer" }, "end_line": { "type": "integer" }, "label": { "type": "string" }, "title": { "type": "string" } },
                    "required": ["path"],
                    "additionalProperties": false
                }),
            },
            ToolDef {
                name: "write_file".into(),
                description: "Create or overwrite a file (undo-backed).".into(),
                parameters: json!({
                    "type": "object",
                    "properties": { "path": { "type": "string" }, "content": { "type": "string" }, "label": { "type": "string" } },
                    "required": ["path", "content", "label"],
                    "additionalProperties": false
                }),
            },
            ToolDef {
                name: "apply_patch".into(),
                description: "Apply a multi-file unified diff patch atomically.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": { "patch": { "type": "string" }, "label": { "type": "string" } },
                    "required": ["patch", "label"],
                    "additionalProperties": false
                }),
            },
            ToolDef {
                name: "list_dir".into(),
                description: "Show directory tree (skips .git, target, node_modules).".into(),
                parameters: json!({
                    "type": "object",
                    "properties": { "path": { "type": "string" }, "max_depth": { "type": "integer" }, "title": { "type": "string" } },
                    "additionalProperties": false
                }),
            },
            ToolDef {
                name: "glob_files".into(),
                description: "Find files matching a glob pattern (**/*.rs).".into(),
                parameters: json!({
                    "type": "object",
                    "properties": { "pattern": { "type": "string" }, "base_dir": { "type": "string" }, "title": { "type": "string" } },
                    "required": ["pattern"],
                    "additionalProperties": false
                }),
            },
            ToolDef {
                name: "grep_search".into(),
                description: "Regex search file contents.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": { "pattern": { "type": "string" }, "path": { "type": "string" }, "glob": { "type": "string" }, "title": { "type": "string" } },
                    "required": ["pattern"],
                    "additionalProperties": false
                }),
            },
            ToolDef {
                name: "code_exec".into(),
                description: "Run python/bash/node script in one turn (Code Mode).".into(),
                parameters: json!({
                    "type": "object",
                    "properties": { "lang": { "type": "string", "enum": ["python", "bash", "node"] }, "script": { "type": "string" }, "timeout_secs": { "type": "integer" }, "label": { "type": "string" } },
                    "required": ["lang", "script"],
                    "additionalProperties": false
                }),
            },
            ToolDef {
                name: "task_subagent".into(),
                description: "Delegate a scoped read-only investigation to a fresh subagent.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": { "task": { "type": "string" }, "label": { "type": "string" } },
                    "required": ["task"],
                    "additionalProperties": false
                }),
            },
        ]);
    }

    // Lazily append tools from active plugins only.
    for pid in active_plugins {
        if let Some(pdef) = registry.find(pid) {
            for t in &pdef.tools {
                if !tools.iter().any(|existing| existing.name == t.name) {
                    tools.push(t.clone());
                }
            }
        }
    }
    for mt in mcp_tools {
        if !tools.iter().any(|existing| existing.name == mt.name) {
            tools.push(mt.clone());
        }
    }

    tools.push(ToolDef {
        name: "finish".into(),
        description: "Finish with summary in user's language and optional changes list.".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "title": { "type": "string" },
                "summary": { "type": "string" },
                "changes": { "type": "array", "items": { "type": "string" } },
                "next_tip": { "type": "string" }
            },
            "required": ["summary"],
            "additionalProperties": false
        }),
    });

    if agent_profile == AgentProfile::Coder {
        match coder_mode {
            CoderSubMode::Architect => {
                tools.retain(|t| !matches!(t.name.as_str(), "edit_file" | "write_file" | "apply_patch" | "run_command" | "code_exec"));
            }
            CoderSubMode::Build | CoderSubMode::Persist => {}
        }
    }

    tools
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assistant_budget_stays_lean_and_coder_adds_opencode_tools() {
        let profile = SystemProfile::probe();
        let b = measure_prompt_budget(&profile);
        assert!(b.system_tokens_est <= 950, "sys too big: {}", b.system_tokens_est);
        assert!(b.total_tokens_est() <= 2650, "total too big: {} (sys {}, tools {})", b.total_tokens_est(), b.system_tokens_est, b.tools_tokens_est);

        let reg = PluginRegistry::new();
        let a_tools = build_tools(AgentProfile::Assistant, CoderSubMode::Build, true, &[], &[], &reg);
        assert!(a_tools.iter().any(|t| t.name == "load_plugin"));
        assert!(!a_tools.iter().any(|t| t.name == "swarm"));
        assert!(!a_tools.iter().any(|t| t.name == "apply_patch"));

        let c_tools = build_tools(AgentProfile::Coder, CoderSubMode::Build, true, &["swarm".into(), "playtest".into()], &[], &reg);
        assert!(c_tools.iter().any(|t| t.name == "read_file"));
        assert!(c_tools.iter().any(|t| t.name == "apply_patch"));
        assert!(c_tools.iter().any(|t| t.name == "code_exec"));
        assert!(c_tools.iter().any(|t| t.name == "swarm"));
        assert!(c_tools.iter().any(|t| t.name == "browser_session"));

        let arch_tools = build_tools(AgentProfile::Coder, CoderSubMode::Architect, true, &[], &[], &reg);
        assert!(arch_tools.iter().any(|t| t.name == "read_file"));
        assert!(!arch_tools.iter().any(|t| t.name == "edit_file"));
        assert!(!arch_tools.iter().any(|t| t.name == "write_file"));
        assert!(!arch_tools.iter().any(|t| t.name == "run_command"));

        let persist_tools = build_tools(AgentProfile::Coder, CoderSubMode::Persist, true, &[], &[], &reg);
        assert!(persist_tools.iter().any(|t| t.name == "read_file"));
        assert!(persist_tools.iter().any(|t| t.name == "edit_file"));
        assert!(persist_tools.iter().any(|t| t.name == "apply_patch"));
        assert!(persist_tools.iter().any(|t| t.name == "run_command"));

        let no_search = build_tools(AgentProfile::Assistant, CoderSubMode::Build, false, &[], &[], &reg);
        assert!(!no_search.iter().any(|t| t.name == "web_search"));
    }

    #[test]
    fn aggressive_search_rule_and_auto_depth_present() {
        let profile = SystemProfile::probe();
        let sys = build_system_prompt(
            &profile,
            AgentProfile::Assistant,
            AssistantDepth::Auto,
            CoderSubMode::Build,
            true,
            "@xlsx @pdf",
        );
        assert!(sys.contains("even slightly unsure"));
        assert!(sys.contains("Context7"));
        assert!(sys.contains("Depth: AUTO"));
        assert!(sys.contains("@xlsx"));
    }
}
