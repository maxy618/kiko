pub mod docs;

use crate::config::AgentProfile;
use crate::llm::ToolDef;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginScope {
    All,
    Assistant,
    Coder,
}

#[derive(Debug, Clone)]
pub struct PluginDef {
    pub id: String,
    pub aliases: Vec<String>,
    pub description: String,
    pub scope: PluginScope,
    pub instructions: String,
    pub tools: Vec<ToolDef>,
}

#[derive(Debug, Deserialize)]
struct UserPluginManifest {
    id: String,
    #[serde(default)]
    aliases: Vec<String>,
    #[serde(default)]
    description: String,
    #[serde(default = "default_scope_all")]
    scope: PluginScope,
    #[serde(default)]
    instructions: String,
}

fn default_scope_all() -> PluginScope {
    PluginScope::All
}

#[derive(Debug, Clone, Default)]
pub struct ParsedInputDirectives {
    pub cleaned_prompt: String,
    pub activate_plugins: Vec<String>,
    pub activate_persistent: bool,
    pub activate_swarm: bool,
    pub activate_research: bool,
    pub activate_remember: bool,
    pub force_search: bool,
}

pub struct PluginRegistry {
    plugins: Vec<PluginDef>,
}

impl Default for PluginRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginRegistry {
    pub fn new() -> Self {
        let mut reg = Self {
            plugins: builtin_plugins(),
        };
        reg.load_user_plugins();
        reg
    }

    fn load_user_plugins(&mut self) {
        let Some(cfg_dir) = dirs::config_dir() else { return };
        let dir = cfg_dir.join("kiko").join("plugins");
        if !dir.is_dir() {
            return;
        }
        let Ok(rd) = fs::read_dir(dir) else { return };
        for ent in rd.flatten() {
            let p = ent.path();
            if !p.is_dir() {
                continue;
            }
            let manifest_path = p.join("plugin.toml");
            let Ok(raw) = fs::read_to_string(&manifest_path) else { continue };
            let Ok(m) = toml::from_str::<UserPluginManifest>(&raw) else { continue };
            let mut instructions = m.instructions;
            let skill_md = p.join("SKILL.md");
            if skill_md.is_file() {
                if let Ok(md) = fs::read_to_string(&skill_md) {
                    if !instructions.is_empty() {
                        instructions.push_str("\n\n");
                    }
                    instructions.push_str(&md);
                }
            }
            self.plugins.push(PluginDef {
                id: m.id.to_lowercase(),
                aliases: m.aliases.into_iter().map(|a| a.to_lowercase()).collect(),
                description: m.description,
                scope: m.scope,
                instructions,
                tools: Vec::new(),
            });
        }
    }

    pub fn plugins_dir() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("kiko")
            .join("plugins")
    }

    pub fn all(&self) -> &[PluginDef] {
        &self.plugins
    }

    pub fn for_profile(&self, profile: AgentProfile) -> Vec<&PluginDef> {
        self.plugins
            .iter()
            .filter(|p| match p.scope {
                PluginScope::All => true,
                PluginScope::Assistant => profile == AgentProfile::Assistant,
                PluginScope::Coder => profile == AgentProfile::Coder,
            })
            .collect()
    }

    pub fn find(&self, name_or_alias: &str) -> Option<&PluginDef> {
        let key = name_or_alias
            .trim()
            .trim_start_matches(['@', '/'])
            .to_lowercase();
        self.plugins
            .iter()
            .find(|p| p.id == key || p.aliases.iter().any(|a| a == &key))
    }

    /// Compact catalog injected into the static system prompt.
    pub fn compact_catalog_for_profile(&self, profile: AgentProfile) -> String {
        let names: Vec<String> = self
            .for_profile(profile)
            .into_iter()
            .map(|p| format!("@{}", p.id))
            .collect();
        let cmds = if profile == AgentProfile::Coder {
            "/persistent, /revert, /swarm, /research, /remember"
        } else {
            "/swarm, /research, /remember"
        };
        format!(
            "Lazy plugins (@): {} | Commands: {cmds}",
            names.join(" ")
        )
    }

    /// Parses `/` workflow commands and `@` lazy-loaded plugins from user input.
    pub fn parse_directives(&self, input: &str) -> ParsedInputDirectives {
        self.parse_directives_for_profile(input, AgentProfile::Coder)
    }

    /// Parses `/` workflow commands and `@` plugins scoped to `profile`.
    /// `/persistent` only activates inside `AgentProfile::Coder`.
    pub fn parse_directives_for_profile(
        &self,
        input: &str,
        profile: AgentProfile,
    ) -> ParsedInputDirectives {
        let mut out = ParsedInputDirectives::default();
        let mut seen = HashSet::new();
        let mut kept_words = Vec::new();

        for tok in input.split_whitespace() {
            let lower = tok.to_lowercase();
            let clean = lower.trim_end_matches([',', '.', ';', ':']);
            if let Some(cmd) = clean.strip_prefix('/') {
                if cmd == "persistent" {
                    if profile == AgentProfile::Coder {
                        out.activate_persistent = true;
                        continue;
                    }
                    kept_words.push(tok);
                    continue;
                }
                if cmd == "remember" {
                    out.activate_remember = true;
                    continue;
                }
                if cmd == "swarm" {
                    out.activate_swarm = true;
                    if seen.insert("swarm".to_string()) {
                        out.activate_plugins.push("swarm".to_string());
                    }
                    continue;
                }
                if cmd == "research" {
                    out.activate_research = true;
                    if seen.insert("research".to_string()) {
                        out.activate_plugins.push("research".to_string());
                    }
                    continue;
                }
            }
            if let Some(raw_tag) = clean.strip_prefix('@') {
                if !raw_tag.is_empty() && raw_tag.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
                    if let Some(p) = self.find(raw_tag) {
                        if p.id == "search" {
                            out.force_search = true;
                        }
                        if matches!(p.id.as_str(), "swarm" | "research") {
                            if p.id == "swarm" {
                                out.activate_swarm = true;
                            } else {
                                out.activate_research = true;
                            }
                        }
                        if seen.insert(p.id.clone()) {
                            out.activate_plugins.push(p.id.clone());
                        }
                        continue;
                    }
                }
            }
            kept_words.push(tok);
        }

        let cleaned = kept_words.join(" ").trim().to_string();
        out.cleaned_prompt = if cleaned.is_empty() {
            input.trim().to_string()
        } else {
            cleaned
        };
        out
    }
}

pub fn swarm_tool_defs() -> Vec<ToolDef> {
    vec![
        ToolDef {
            name: "swarm".to_string(),
            description: "Manage multi-agent swarm workers (title, status, models, add, wait, diff, merge, model, kill).".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["status", "models", "add", "wait", "diff", "merge", "model", "kill", "title"] },
                    "name": { "type": "string" },
                    "role": { "type": "string" },
                    "brief": { "type": "string" },
                    "title": { "type": "string" },
                    "goal": { "type": "string" },
                    "model": { "type": "string" },
                    "fork": { "type": "string" },
                    "workspace": { "type": "string", "enum": ["inherit", "share", "branch"] },
                    "owned_files": { "type": "array", "items": { "type": "string" } },
                    "done_criteria": { "type": "string" },
                    "workstreams": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": { "type": "string" },
                                "title": { "type": "string" },
                                "goal": { "type": "string" },
                                "workers": { "type": "array", "items": { "type": "string" } },
                                "status": { "type": "string" }
                            },
                            "required": ["title"]
                        }
                    },
                    "timeout_secs": { "type": "integer", "minimum": 1, "maximum": 180 },
                    "delete_after": { "type": "boolean" },
                    "n": { "type": "integer", "minimum": 1, "maximum": 6 },
                    "tasks": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["action"],
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "post_board".to_string(),
            description: "Post a message to the shared swarm board. @mention worker names to wake them.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "message": { "type": "string" },
                    "kind": { "type": "string", "enum": ["chat", "brief", "question", "handoff", "claim", "result", "blocker"] }
                },
                "required": ["message"],
                "additionalProperties": false
            }),
        },
    ]
}

pub fn playtest_tool_def() -> ToolDef {
    ToolDef {
        name: "browser_session".to_string(),
        description: "Headless Chrome playtester for text-only and vision models (open, act, snapshot, close).".to_string(),
        parameters: json!({
            "type": "object",
            "properties": {
                "action": { "type": "string", "enum": ["open", "act", "snapshot", "close"] },
                "url": { "type": "string" },
                "actions": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "type": { "type": "string", "enum": ["click_left", "click_right", "double_click", "type", "press_key", "scroll", "wait", "goto", "eval_js"] },
                            "ref": { "type": "string" },
                            "text": { "type": "string" },
                            "key": { "type": "string" },
                            "url": { "type": "string" },
                            "expr": { "type": "string" },
                            "x": { "type": "number" },
                            "y": { "type": "number" },
                            "dx": { "type": "number" },
                            "dy": { "type": "number" },
                            "ms": { "type": "integer" },
                            "clear": { "type": "boolean" }
                        },
                        "required": ["type"],
                        "additionalProperties": false
                    }
                },
                "label": { "type": "string" }
            },
            "required": ["action"],
            "additionalProperties": false
        }),
    }
}

pub fn reviewer_tool_def() -> ToolDef {
    ToolDef {
        name: "review_work".to_string(),
        description: "Spawn an independent read-only reviewer subagent to audit diffs, outputs, or behavior.".to_string(),
        parameters: json!({
            "type": "object",
            "properties": {
                "focus": { "type": "string" },
                "target": { "type": "string" },
                "label": { "type": "string" }
            },
            "required": ["focus"],
            "additionalProperties": false
        }),
    }
}

fn builtin_plugins() -> Vec<PluginDef> {
    vec![
        PluginDef {
            id: "search".into(),
            aliases: vec!["web".into()],
            description: "Force deep recursive multi-engine + Context7 search for this request.".into(),
            scope: PluginScope::All,
            instructions: "Force aggressive recursive `web_search` (and `research` if thin) across web, Context7, GitHub, StackExchange, and ArchWiki before answering.".into(),
            tools: Vec::new(),
        },
        PluginDef {
            id: "swarm".into(),
            aliases: Vec::new(),
            description: "Coordinator + parallel named workers on a shared @mention board with git worktrees.".into(),
            scope: PluginScope::All,
            instructions: "## Workflow: /swarm\n1. Set board overview via `swarm(action=\"title\", title=..., goal=..., workstreams=[...])`.\n2. Spawn focused workers with non-overlapping slices via `swarm(action=\"add\", name=..., role=..., owned_files=[...], done_criteria=..., workspace=\"branch|share|inherit\", brief=...)`.\n3. Coordinate peers with `post_board(\"@worker ...\", kind=\"chat|handoff|question\")`; workers can `@mention` each other and call `read_board`/`claim_file`.\n4. Call `swarm(action=\"wait\", timeout_secs=45)` to block cleanly until workers report back (never finish while workers are active).\n5. Inspect `swarm(action=\"diff\", name=...)`, land edits via `swarm(action=\"merge\", name=...)`, run final verification, and `kill` completed workers.".into(),
            tools: swarm_tool_defs(),
        },
        PluginDef {
            id: "research".into(),
            aliases: Vec::new(),
            description: "Multi-round recursive investigation across the web, Context7, and local files/logs.".into(),
            scope: PluginScope::All,
            instructions: "## Workflow: /research\nCall `research(topic=..., questions=[...], depth=3, scope=\"auto|web|local|both\", background=true)` with full context and specific sub-questions to investigate both web sources (Context7, GitHub, StackExchange, ArchWiki) and local files/configs/logs thoroughly.".into(),
            tools: Vec::new(),
        },
        PluginDef {
            id: "playtest".into(),
            aliases: vec!["browser".into(), "webtest".into()],
            description: "Headless Chrome CDP tester with numbered interactive DOM refs (works without vision).".into(),
            scope: PluginScope::Coder,
            instructions: "## Skill: @playtest\nUse `browser_session(action=\"open\", url=\"...\")` to receive a structured text snapshot with console/network errors and numbered interactive refs (`[e1]`, `[e2]`). Execute batches via `browser_session(action=\"act\", actions=[...])` (`click_left`, `click_right`, `type`, `press_key`, `scroll`, `wait`, `eval_js`) and verify state deltas. Always `close` when done.".into(),
            tools: vec![playtest_tool_def()],
        },
        PluginDef {
            id: "reviewer".into(),
            aliases: vec!["review".into()],
            description: "Spawns a fresh read-only reviewer subagent to audit code, diffs, or runtime output.".into(),
            scope: PluginScope::Coder,
            instructions: "## Skill: @reviewer\nCall `review_work(focus=..., target=...)` to have a separate read-only subagent inspect outputs and diffs without implementation bias. Fix every real defect it reports.".into(),
            tools: vec![reviewer_tool_def()],
        },
        PluginDef {
            id: "xlsx".into(),
            aliases: vec!["excel".into(), "spreadsheet".into()],
            description: "Build styled, formula-driven .xlsx spreadsheets with charts and formula error verification.".into(),
            scope: PluginScope::All,
            instructions: docs::XLSX_INSTRUCTIONS.into(),
            tools: Vec::new(),
        },
        PluginDef {
            id: "docx".into(),
            aliases: vec!["word".into()],
            description: "Create formatted .docx reports, memos, and contracts with tables and headers.".into(),
            scope: PluginScope::All,
            instructions: docs::DOCX_INSTRUCTIONS.into(),
            tools: Vec::new(),
        },
        PluginDef {
            id: "pptx".into(),
            aliases: vec!["powerpoint".into(), "slides".into()],
            description: "Generate structured 16:9 .pptx slide decks with charts and cohesive styling.".into(),
            scope: PluginScope::All,
            instructions: docs::PPTX_INSTRUCTIONS.into(),
            tools: Vec::new(),
        },
        PluginDef {
            id: "pdf".into(),
            aliases: vec![],
            description: "Create styled PDFs via headless Chrome or reportlab, plus merge/split/extract.".into(),
            scope: PluginScope::All,
            instructions: docs::PDF_INSTRUCTIONS.into(),
            tools: Vec::new(),
        },
        PluginDef {
            id: "docs".into(),
            aliases: vec!["csv".into(), "charts".into(), "report".into()],
            description: "CSV/JSON/SVG/HTML reports and matplotlib charts.".into(),
            scope: PluginScope::All,
            instructions: docs::DOCS_INSTRUCTIONS.into(),
            tools: Vec::new(),
        },
        PluginDef {
            id: "mcp".into(),
            aliases: vec![],
            description: "Connect stdio MCP servers from JSON config, file path, or command spec.".into(),
            scope: PluginScope::All,
            instructions: "## Skill: @mcp\nWhen the user shares an MCP JSON config, file path, or server command, call `connect_mcp` immediately to parse, connect, and expose its tools live. Set `save: true` if they want it persisted in `config.toml`.".into(),
            tools: vec![ToolDef {
                name: "connect_mcp".into(),
                description: "Connect one or more stdio MCP servers from a config file, pasted JSON/TOML, or explicit name+command, exposing their tools live.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "config_path": { "type": "string", "description": "Path to a JSON/TOML file containing mcpServers." },
                        "json_config": { "type": "string", "description": "Raw JSON/TOML text describing one or more MCP servers." },
                        "name": { "type": "string", "description": "Server name for direct single-server connection." },
                        "command": { "type": "string", "description": "Executable command (e.g. npx, uvx, node)." },
                        "args": { "type": "array", "items": { "type": "string" } },
                        "env": { "type": "object" },
                        "save": { "type": "boolean", "description": "Persist newly connected server(s) to config.toml." }
                    },
                    "additionalProperties": false
                }),
            }],
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_combinable_slash_commands_and_at_plugins_without_aliases() {
        let reg = PluginRegistry::new();
        let d = reg.parse_directives("/swarm /research build dashboard @xlsx @playtest");
        assert!(d.activate_swarm);
        assert!(d.activate_research);
        assert!(d.activate_plugins.contains(&"xlsx".to_string()));
        assert!(d.activate_plugins.contains(&"playtest".to_string()));
        assert!(d.activate_plugins.contains(&"swarm".to_string()));
        assert!(d.activate_plugins.contains(&"research".to_string()));
        assert_eq!(d.cleaned_prompt, "build dashboard");

        let mid = reg.parse_directives("audit audio stack /research");
        assert!(mid.activate_research);
        assert_eq!(mid.cleaned_prompt, "audit audio stack");

        let rem = reg.parse_directives("/remember don't use sudo flatpak");
        assert!(rem.activate_remember);
        assert_eq!(rem.cleaned_prompt, "don't use sudo flatpak");

        let s = reg.parse_directives("check tokio docs @search");
        assert!(s.force_search);

        let p = reg.parse_directives("/persistent /swarm @reviewer fix auth");
        assert!(p.activate_persistent);
        assert!(p.activate_swarm);
        assert!(p.activate_plugins.contains(&"reviewer".to_string()));
        assert_eq!(p.cleaned_prompt, "fix auth");

        // Legacy aliases removed.
        assert!(!reg.parse_directives("@teamwork refactor parser").activate_swarm);
        assert!(!reg.parse_directives("/deep_research audit").activate_research);
        assert!(!reg.parse_directives("@roy build").activate_swarm);
    }

    #[test]
    fn compact_catalog_stays_tiny() {
        let reg = PluginRegistry::new();
        let cat = reg.compact_catalog_for_profile(AgentProfile::Assistant);
        assert!(cat.len() < 260, "catalog too verbose: {cat}");
        assert!(cat.contains("@xlsx"));
        assert!(cat.contains("@mcp"));
        assert!(!cat.contains("/persistent"), "assistant catalog must not include /persistent: {cat}");
        assert!(cat.contains("/swarm"));
        assert!(cat.contains("/research"));
        assert!(cat.contains("/remember"));

        let coder_cat = reg.compact_catalog_for_profile(AgentProfile::Coder);
        assert!(coder_cat.contains("/persistent"));
        assert!(coder_cat.contains("/revert"));
        assert!(!reg.parse_directives_for_profile("/persistent fix", AgentProfile::Assistant).activate_persistent);
        assert!(reg.parse_directives_for_profile("/persistent fix", AgentProfile::Coder).activate_persistent);
    }
}
