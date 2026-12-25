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
    #[allow(dead_code)]
    pub name: String,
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
    name: String,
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
    pub activate_swarm: bool,
    pub activate_deep_research: bool,
    pub activate_persistent_goal: bool,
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
                name: if m.name.is_empty() { m.id.clone() } else { m.name },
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

    /// Tiny ~50-token catalog injected into the static system prompt.
    pub fn compact_catalog_for_profile(&self, profile: AgentProfile) -> String {
        let names: Vec<String> = self
            .for_profile(profile)
            .into_iter()
            .map(|p| format!("@{}", p.id))
            .collect();
        format!(
            "Lazy plugins (load on demand via `load_plugin(name)`): {} | Workflows: /teamwork, /deep_research, /goal",
            names.join(" ")
        )
    }

    /// Parses strict `/` workflow commands and `@` lazy-loaded plugins from user input.
    /// Gracefully maps `@swarm`/`@roy`/`@teamwork`/`@deep_research` aliases as well.
    pub fn parse_directives(&self, input: &str) -> ParsedInputDirectives {
        let mut out = ParsedInputDirectives::default();
        let mut seen = HashSet::new();
        let mut kept_words = Vec::new();

        for (i, tok) in input.split_whitespace().enumerate() {
            let lower = tok.to_lowercase();
            let clean = lower.trim_end_matches([',', '.', ';', ':']);
            if let Some(cmd) = clean.strip_prefix('/') {
                match cmd {
                    "teamwork" | "swarm" | "roy" => {
                        out.activate_swarm = true;
                        if seen.insert("swarm".to_string()) {
                            out.activate_plugins.push("swarm".to_string());
                        }
                        continue;
                    }
                    "deep_research" | "deep-research" | "research" => {
                        out.activate_deep_research = true;
                        if seen.insert("deep_research".to_string()) {
                            out.activate_plugins.push("deep_research".to_string());
                        }
                        continue;
                    }
                    "goal" if i == 0 => {
                        out.activate_persistent_goal = true;
                        continue;
                    }
                    _ => {}
                }
            }
            if let Some(raw_tag) = clean.strip_prefix('@') {
                if !raw_tag.is_empty() && raw_tag.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
                    if let Some(p) = self.find(raw_tag) {
                        match p.id.as_str() {
                            "search" => out.force_search = true,
                            "swarm" => out.activate_swarm = true,
                            "deep_research" => out.activate_deep_research = true,
                            _ => {}
                        }
                        if seen.insert(p.id.clone()) {
                            out.activate_plugins.push(p.id.clone());
                        }
                        continue;
                    }
                    if matches!(raw_tag, "swarm" | "roy" | "teamwork") {
                        out.activate_swarm = true;
                        if seen.insert("swarm".to_string()) {
                            out.activate_plugins.push("swarm".to_string());
                        }
                        continue;
                    }
                    if matches!(raw_tag, "deep_research" | "deep-research" | "research") {
                        out.activate_deep_research = true;
                        if seen.insert("deep_research".to_string()) {
                            out.activate_plugins.push("deep_research".to_string());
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
            description: "Manage multi-agent swarm workers (title, status, models, add, model, kill).".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["status", "models", "add", "model", "kill", "title"] },
                    "name": { "type": "string" },
                    "brief": { "type": "string" },
                    "title": { "type": "string" },
                    "goal": { "type": "string" },
                    "model": { "type": "string" },
                    "fork": { "type": "string" },
                    "workspace": { "type": "string", "enum": ["inherit", "share", "branch"] },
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
                    "message": { "type": "string" }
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
            name: "Recursive Web Search".into(),
            description: "Force deep recursive multi-engine + Context7 search for this request.".into(),
            scope: PluginScope::All,
            instructions: "Force aggressive recursive `web_search` (and `/deep_research` if thin) across web, Context7, GitHub, StackExchange, and ArchWiki before answering.".into(),
            tools: Vec::new(),
        },
        PluginDef {
            id: "swarm".into(),
            aliases: vec!["roy".into(), "teamwork".into()],
            name: "Swarm / Teamwork".into(),
            description: "Coordinator + parallel named workers on a shared @mention board with git worktrees.".into(),
            scope: PluginScope::All,
            instructions: "## Workflow: /teamwork (Swarm)\nUse `swarm(action=\"title\", title=..., goal=...)`, spawn focused named workers via `swarm(action=\"add\", name=..., workspace=\"share|branch|inherit\", brief=...)`, coordinate via `post_board(\"@worker ...\")`, and press `Ctrl+B` in the TUI to watch the live board. Kill workers once their work is landed.".into(),
            tools: swarm_tool_defs(),
        },
        PluginDef {
            id: "deep_research".into(),
            aliases: vec!["research".into()],
            name: "Deep Research".into(),
            description: "Multi-round recursive investigation across the web, Context7, and local files/logs.".into(),
            scope: PluginScope::All,
            instructions: "## Workflow: /deep_research\nRun `deep_research(topic=..., depth=3, scope=\"auto|web|local|both\", background=true)` to investigate both web sources (Context7, GitHub, StackExchange, ArchWiki) and local files/configs/logs recursively.".into(),
            tools: Vec::new(),
        },
        PluginDef {
            id: "playtest".into(),
            aliases: vec!["browser".into(), "webtest".into()],
            name: "Headless Web Playtester".into(),
            description: "Invisible headless Chrome CDP tester using AXTree + numbered interactive elements (works without vision).".into(),
            scope: PluginScope::Coder,
            instructions: "## Skill: @playtest\nUse `browser_session(action=\"open\", url=\"...\")` to receive a structured text snapshot with console/network errors and numbered interactive refs (`[e1]`, `[e2]`). Execute batches via `act(actions=[...])` (`click_left`, `click_right`, `type`, `press_key`, `scroll`, `wait`, `eval_js`) and verify state deltas. Always `close` when done.".into(),
            tools: vec![playtest_tool_def()],
        },
        PluginDef {
            id: "reviewer".into(),
            aliases: vec!["review".into()],
            name: "Independent Reviewer".into(),
            description: "Spawns a fresh read-only reviewer subagent to audit code, diffs, or runtime output.".into(),
            scope: PluginScope::Coder,
            instructions: "## Skill: @reviewer\nCall `review_work(focus=..., target=...)` to have a separate read-only subagent inspect outputs and diffs without implementation bias. Fix every real defect it reports.".into(),
            tools: vec![reviewer_tool_def()],
        },
        PluginDef {
            id: "xlsx".into(),
            aliases: vec!["excel".into(), "spreadsheet".into()],
            name: "Excel Workbooks".into(),
            description: "Build styled, formula-driven .xlsx spreadsheets with charts and formula error verification.".into(),
            scope: PluginScope::All,
            instructions: docs::XLSX_INSTRUCTIONS.into(),
            tools: Vec::new(),
        },
        PluginDef {
            id: "docx".into(),
            aliases: vec!["word".into()],
            name: "Word Documents".into(),
            description: "Create formatted .docx reports, memos, and contracts with tables and headers.".into(),
            scope: PluginScope::All,
            instructions: docs::DOCX_INSTRUCTIONS.into(),
            tools: Vec::new(),
        },
        PluginDef {
            id: "pptx".into(),
            aliases: vec!["powerpoint".into(), "slides".into()],
            name: "PowerPoint Decks".into(),
            description: "Generate structured 16:9 .pptx slide decks with charts and cohesive styling.".into(),
            scope: PluginScope::All,
            instructions: docs::PPTX_INSTRUCTIONS.into(),
            tools: Vec::new(),
        },
        PluginDef {
            id: "pdf".into(),
            aliases: vec![],
            name: "PDF Tools".into(),
            description: "Create styled PDFs via headless Chrome or reportlab, plus merge/split/extract.".into(),
            scope: PluginScope::All,
            instructions: docs::PDF_INSTRUCTIONS.into(),
            tools: Vec::new(),
        },
        PluginDef {
            id: "docs".into(),
            aliases: vec!["csv".into(), "charts".into(), "report".into()],
            name: "Data & Reports".into(),
            description: "CSV/JSON/SVG/HTML reports and matplotlib charts.".into(),
            scope: PluginScope::All,
            instructions: docs::DOCS_INSTRUCTIONS.into(),
            tools: Vec::new(),
        },
        PluginDef {
            id: "mcp".into(),
            aliases: vec![],
            name: "MCP Servers".into(),
            description: "Lazy-connect stdio MCP servers configured in config.toml.".into(),
            scope: PluginScope::Coder,
            instructions: "## Skill: @mcp\nConfigured stdio MCP servers are now connected and their tools are available under `mcp_<server>_<tool>`.".into(),
            tools: Vec::new(),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_slash_workflows_and_at_plugins_cleanly() {
        let reg = PluginRegistry::new();
        let d = reg.parse_directives("/teamwork build dashboard @xlsx @playtest");
        assert!(d.activate_swarm);
        assert!(d.activate_plugins.contains(&"xlsx".to_string()));
        assert!(d.activate_plugins.contains(&"playtest".to_string()));
        assert!(d.activate_plugins.contains(&"swarm".to_string()));
        assert_eq!(d.cleaned_prompt, "build dashboard");

        let g = reg.parse_directives("/goal ship the feature");
        assert!(g.activate_persistent_goal);
        assert_eq!(g.cleaned_prompt, "ship the feature");

        let s = reg.parse_directives("check tokio docs @search");
        assert!(s.force_search);

        let r = reg.parse_directives("/deep_research audit audio stack");
        assert!(r.activate_deep_research);

        // Aliases also resolve gracefully
        let roy = reg.parse_directives("@roy refactor parser");
        assert!(roy.activate_swarm);
    }

    #[test]
    fn compact_catalog_stays_tiny() {
        let reg = PluginRegistry::new();
        let cat = reg.compact_catalog_for_profile(AgentProfile::Assistant);
        assert!(cat.len() < 260, "catalog too verbose: {cat}");
        assert!(cat.contains("@xlsx"));
        assert!(cat.contains("/teamwork"));
    }
}
