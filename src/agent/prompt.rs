use crate::config::{AgentMode, AgentProfile, AssistantDepth, CoderSubMode};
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
    let sys = build_system_prompt_v2(
        profile,
        AgentProfile::Assistant,
        AssistantDepth::Auto,
        CoderSubMode::Build,
        true,
        &cat,
    );
    let tools = build_tools_v2(AgentProfile::Assistant, CoderSubMode::Build, true, &[], &[], &reg);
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

/// Legacy signature kept for existing callers/tests.
#[allow(dead_code)]
pub fn build_system_prompt(
    profile: &SystemProfile,
    mode: AgentMode,
    always_search: bool,
    memory_block: Option<&str>,
) -> String {
    let reg = PluginRegistry::new();
    let cat = reg.compact_catalog_for_profile(AgentProfile::Assistant);
    let mut base = build_system_prompt_v2(
        profile,
        AgentProfile::Assistant,
        mode.to_depth(),
        CoderSubMode::Build,
        always_search,
        &cat,
    );
    if let Some(m) = memory_block.filter(|s| !s.trim().is_empty()) {
        base.push_str(&format!("\n\n## Host Memory\n{m}"));
    }
    base
}

/// Static, KV-cache-invariant system prompt for both Assistant and Coder profiles.
/// Volatile context (recalled memories, loaded plugin guides) goes into user/tool turns.
pub fn build_system_prompt_v2(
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
        "- **Search on any uncertainty:** Whenever you are even slightly unsure about a package, API, flag, version, config, or current fact, call `web_search` immediately. It runs recursive multi-engine search (web, DDG Lite, Context7 docs, GitHub, StackExchange, ArchWiki, package registries) and reads top pages in ONE call. Skip search only for greetings or pure local checks. For exhaustive multi-round web+local research, call `deep_research(background=true)`."
    } else {
        "- **Web search disabled in Settings.** Use local inspection tools (`check_system`, `read_file`, `grep_search`) and tell the user if live web data is required."
    };

    match agent_profile {
        AgentProfile::Assistant => {
            let depth_block = match depth {
                AssistantDepth::Auto => {
                    "## Depth: AUTO\n\
                     Pick `fast`, `normal`, or `deep` on turn 1 from query complexity (`[depth: fast|normal|deep]` on your thought or first tool call). \
                     Simple lookups/greetings: 1 turn. Multi-step changes: call `update_todo` first. Complex audits/bugs: full verification and `deep_research`."
                }
                AssistantDepth::Fast => {
                    "## Depth: FAST\n\
                     Minimize turns. Batch initial checks/searches into one `research_batch` call. Skip `update_todo` under 5 steps. Finish in 1-2 lines."
                }
                AssistantDepth::Normal => {
                    "## Depth: NORMAL\n\
                     For 2+ step tasks, call `update_todo` with 3-6 short English steps. Batch independent read-only checks. Verify state before and after edits."
                }
                AssistantDepth::Deep => {
                    "## Depth: DEEP\n\
                     Plan 4-8 ordered steps via `update_todo`. Cross-check official docs, wikis, issues, and local logs (`web_search`, `deep_research(background=true)`, `check_system`). Verify active persisted state after changes."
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
- **Memory:** Recall uses hybrid vector search automatically; use `memory_save` for durable quirks and `memory_forget` to remove stale facts.\n\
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
                CoderSubMode::Plan => {
                    "## Mode: CODER (plan — read-only architect)\n\
                     You are in read-only planning mode. Do NOT edit files or run mutating commands.\n\
                     Inspect the repository (`list_dir`, `glob_files`, `grep_search`, `read_file`, `check_system`, `web_search` / Context7) thoroughly, map architecture and dependencies, and finish with a concrete, ordered file-and-line implementation plan (exact files, symbols, edge cases, verification commands)."
                }
                CoderSubMode::Review => {
                    "## Mode: CODER (review — auditor & tester)\n\
                     You are in independent code review and verification mode. Do NOT modify source files.\n\
                     Inspect diffs, code paths, edge cases, security boundaries, and run read-only checks/tests (`check_system`, `run_command` for test suites/linters, or `@playtest` for live web UIs). Finish with severity-ranked findings (`critical` / `warning` / `nit`) citing exact `file:line`."
                }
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
- **Workspace tools:** Prefer `read_file`, `edit_file` (single or multi-edit `edits`), `write_file`, `apply_patch`, `glob_files`, `grep_search`, `list_dir`, and `code_exec` (python/bash/node one-turn data/script execution).\n\
- **Subagents & Swarm:** Use `task_subagent` for scoped parallel investigations. When `/teamwork` is active, coordinate workers on the shared board.\n\
- **Large outputs:** Use `query_output` on `#N` (`stats`, `regex:<pat>`, `lines:A-B`, keywords).\n\
- **Plugins:** {plugin_catalog}\n\
- **Safety:** Workspace edits/builds/tests run directly with automatic `kiko undo` backups. Set `requires_sudo: true` or accurate `impact` for system changes.\n\
- **Finish:** Call `finish` with concise factual summary (what changed, exact checks run, pass/fail counts)."
            )
        }
    }
}

pub fn build_tools_v2(
    agent_profile: AgentProfile,
    coder_mode: CoderSubMode,
    search_enabled: bool,
    active_plugins: &[String],
    mcp_tools: &[ToolDef],
    registry: &PluginRegistry,
) -> Vec<ToolDef> {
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
            description: "Run multiple read-only checks, searches, and URL fetches in parallel.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "checks": { "type": "array", "items": { "type": "object", "properties": { "command": { "type": "string" }, "label": { "type": "string" } }, "required": ["command", "label"], "additionalProperties": false } },
                    "searches": { "type": "array", "items": { "type": "object", "properties": { "query": { "type": "string" }, "scope": { "type": "string", "enum": ["web", "context7", "packages", "flathub", "archwiki", "github", "qa", "news", "docs", "local_docs", "reddit"] }, "label": { "type": "string" } }, "required": ["query", "label"], "additionalProperties": false } },
                    "fetches": { "type": "array", "items": { "type": "object", "properties": { "url": { "type": "string" }, "label": { "type": "string" } }, "required": ["url", "label"], "additionalProperties": false } }
                },
                "additionalProperties": false
            }),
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
            name: "deep_research".into(),
            description: "Multi-round web + local codebase/log investigation subagent.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "topic": { "type": "string" },
                    "scope": { "type": "string", "enum": ["auto", "web", "local", "both"] },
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
            description: "Wait for background deep_research job(s).".into(),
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
            description: "Save a durable fact (`core` or `note`).".into(),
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
            description: "Lazy-load a plugin/skill (xlsx, docx, pptx, pdf, docs, playtest, reviewer, swarm, mcp).".into(),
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
                    "properties": { "path": { "type": "string" }, "start_line": { "type": "integer" }, "end_line": { "type": "integer" }, "label": { "type": "string" } },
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
                    "properties": { "path": { "type": "string" }, "max_depth": { "type": "integer" } },
                    "additionalProperties": false
                }),
            },
            ToolDef {
                name: "glob_files".into(),
                description: "Find files matching a glob pattern (**/*.rs).".into(),
                parameters: json!({
                    "type": "object",
                    "properties": { "pattern": { "type": "string" }, "base_dir": { "type": "string" } },
                    "required": ["pattern"],
                    "additionalProperties": false
                }),
            },
            ToolDef {
                name: "grep_search".into(),
                description: "Regex search file contents.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": { "pattern": { "type": "string" }, "path": { "type": "string" }, "glob": { "type": "string" } },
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
            CoderSubMode::Plan => {
                tools.retain(|t| !matches!(t.name.as_str(), "edit_file" | "write_file" | "apply_patch" | "run_command" | "code_exec"));
            }
            CoderSubMode::Review => {
                tools.retain(|t| !matches!(t.name.as_str(), "edit_file" | "write_file" | "apply_patch"));
            }
            CoderSubMode::Build => {}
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
        let a_tools = build_tools_v2(AgentProfile::Assistant, CoderSubMode::Build, true, &[], &[], &reg);
        assert!(a_tools.iter().any(|t| t.name == "load_plugin"));
        assert!(!a_tools.iter().any(|t| t.name == "swarm"));
        assert!(!a_tools.iter().any(|t| t.name == "apply_patch"));

        let c_tools = build_tools_v2(AgentProfile::Coder, CoderSubMode::Build, true, &["swarm".into(), "playtest".into()], &[], &reg);
        assert!(c_tools.iter().any(|t| t.name == "read_file"));
        assert!(c_tools.iter().any(|t| t.name == "apply_patch"));
        assert!(c_tools.iter().any(|t| t.name == "code_exec"));
        assert!(c_tools.iter().any(|t| t.name == "swarm"));
        assert!(c_tools.iter().any(|t| t.name == "browser_session"));

        let plan_tools = build_tools_v2(AgentProfile::Coder, CoderSubMode::Plan, true, &[], &[], &reg);
        assert!(plan_tools.iter().any(|t| t.name == "read_file"));
        assert!(!plan_tools.iter().any(|t| t.name == "edit_file"));
        assert!(!plan_tools.iter().any(|t| t.name == "write_file"));
        assert!(!plan_tools.iter().any(|t| t.name == "run_command"));

        let rev_tools = build_tools_v2(AgentProfile::Coder, CoderSubMode::Review, true, &[], &[], &reg);
        assert!(rev_tools.iter().any(|t| t.name == "read_file"));
        assert!(rev_tools.iter().any(|t| t.name == "run_command"));
        assert!(!rev_tools.iter().any(|t| t.name == "edit_file"));
        assert!(!rev_tools.iter().any(|t| t.name == "write_file"));

        let no_search = build_tools_v2(AgentProfile::Assistant, CoderSubMode::Build, false, &[], &[], &reg);
        assert!(!no_search.iter().any(|t| t.name == "web_search"));
    }

    #[test]
    fn aggressive_search_rule_and_auto_depth_present() {
        let profile = SystemProfile::probe();
        let sys = build_system_prompt_v2(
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
