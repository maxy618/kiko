use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const MAX_CORE_ENTRIES: usize = 15;
pub const MAX_NOTE_ENTRIES: usize = 100;
const MAX_CORE_FACT_CHARS: usize = 120;
const MAX_NOTE_FACT_CHARS: usize = 220;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryTier {
    Core,
    Note,
}

impl MemoryTier {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "core" | "pinned" | "pin" => MemoryTier::Core,
            _ => MemoryTier::Note,
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            MemoryTier::Core => "core",
            MemoryTier::Note => "note",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryEntry {
    pub id: u64,
    #[serde(default)]
    pub topic: String,
    pub fact: String,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub last_used_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryStore {
    #[serde(default = "default_next_id")]
    pub next_id: u64,
    #[serde(default)]
    pub core: Vec<MemoryEntry>,
    #[serde(default)]
    pub notes: Vec<MemoryEntry>,
}

fn default_next_id() -> u64 {
    1
}

impl Default for MemoryStore {
    fn default() -> Self {
        Self {
            next_id: 1,
            core: Vec::new(),
            notes: Vec::new(),
        }
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn normalize_fact_key(s: &str) -> String {
    s.to_ascii_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn clamp_chars(s: &str, max_chars: usize) -> String {
    let clean = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.chars().count() <= max_chars {
        clean
    } else {
        clean.chars().take(max_chars).collect::<String>().trim_end().to_string()
    }
}

fn tokenize(s: &str) -> HashSet<String> {
    s.split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
        .map(|w| w.trim_matches(|c| c == '_' || c == '-').to_ascii_lowercase())
        .filter(|w| w.len() >= 2)
        .collect()
}

impl MemoryStore {
    pub fn memory_path() -> Result<PathBuf> {
        let base = dirs::config_dir().context("Could not resolve XDG config directory")?;
        Ok(base.join("kiko").join("memory.toml"))
    }

    pub fn load() -> Self {
        let Ok(path) = Self::memory_path() else {
            return Self::default();
        };
        Self::load_from(&path)
    }

    pub fn load_from(path: &Path) -> Self {
        if !path.is_file() {
            return Self::default();
        }
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        toml::from_str(&raw).unwrap_or_default()
    }

    pub fn save(&self) -> Result<PathBuf> {
        let path = Self::memory_path()?;
        self.save_to(&path)?;
        Ok(path)
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("Failed creating {}", parent.display()))?;
        }
        let content = toml::to_string_pretty(self).context("Failed serializing memory store")?;
        fs::write(path, content)
            .with_context(|| format!("Failed writing memory to {}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    pub fn total_count(&self) -> usize {
        self.core.len() + self.notes.len()
    }

    pub fn save_fact(&mut self, fact: &str, tier: MemoryTier, topic: Option<&str>) -> MemoryEntry {
        let limit = match tier {
            MemoryTier::Core => MAX_CORE_FACT_CHARS,
            MemoryTier::Note => MAX_NOTE_FACT_CHARS,
        };
        let clean_fact = clamp_chars(fact, limit);
        let clean_topic = topic
            .map(|t| clamp_chars(t, 32).to_ascii_lowercase())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| "general".to_string());
        let now = now_secs();
        let key = normalize_fact_key(&clean_fact);

        // Dedup across both tiers: keep existing casing, update topic/timestamp, move to requested tier.
        if let Some(pos) = self.core.iter().position(|e| normalize_fact_key(&e.fact) == key) {
            let mut existing = self.core.remove(pos);
            existing.topic = clean_topic;
            existing.last_used_at = now;
            return self.insert_entry(existing, tier);
        }
        if let Some(pos) = self.notes.iter().position(|e| normalize_fact_key(&e.fact) == key) {
            let mut existing = self.notes.remove(pos);
            existing.topic = clean_topic;
            existing.last_used_at = now;
            return self.insert_entry(existing, tier);
        }

        let entry = MemoryEntry {
            id: self.next_id,
            topic: clean_topic,
            fact: clean_fact,
            created_at: now,
            last_used_at: now,
        };
        self.next_id = self.next_id.saturating_add(1);
        self.insert_entry(entry, tier)
    }

    fn insert_entry(&mut self, entry: MemoryEntry, tier: MemoryTier) -> MemoryEntry {
        let ret = entry.clone();
        match tier {
            MemoryTier::Core => {
                self.core.push(entry);
                self.enforce_caps();
            }
            MemoryTier::Note => {
                self.notes.push(entry);
                self.enforce_caps();
            }
        }
        ret
    }

    fn enforce_caps(&mut self) {
        // Demote oldest-used core entries to notes when over core limit so nothing important is lost.
        while self.core.len() > MAX_CORE_ENTRIES {
            let lru_idx = self
                .core
                .iter()
                .enumerate()
                .min_by_key(|(_, e)| (e.last_used_at, e.id))
                .map(|(i, _)| i)
                .unwrap_or(0);
            let demoted = self.core.remove(lru_idx);
            self.notes.push(demoted);
        }
        // Evict oldest-used notes when over note cap.
        while self.notes.len() > MAX_NOTE_ENTRIES {
            let lru_idx = self
                .notes
                .iter()
                .enumerate()
                .min_by_key(|(_, e)| (e.last_used_at, e.id))
                .map(|(i, _)| i)
                .unwrap_or(0);
            self.notes.remove(lru_idx);
        }
    }

    pub fn query(&mut self, query: &str, max_results: usize) -> Vec<MemoryEntry> {
        let q_clean = query.trim();
        let q_lower = q_clean.to_ascii_lowercase();
        let q_tokens = tokenize(q_clean);
        let now = now_secs();

        let mut scored: Vec<(MemoryTier, usize, usize, u64)> = Vec::new();
        for (tier, list) in [(MemoryTier::Core, &self.core), (MemoryTier::Note, &self.notes)] {
            for (idx, e) in list.iter().enumerate() {
                if q_clean.is_empty() || q_clean == "*" {
                    let base = if tier == MemoryTier::Core { 2 } else { 1 };
                    scored.push((tier, idx, base, e.last_used_at));
                    continue;
                }
                let fact_l = e.fact.to_ascii_lowercase();
                let topic_l = e.topic.to_ascii_lowercase();
                let mut score = 0usize;
                if topic_l.contains(&q_lower) {
                    score += 5;
                }
                if fact_l.contains(&q_lower) {
                    score += 6;
                }
                let entry_tokens = tokenize(&format!("{} {}", e.topic, e.fact));
                for tok in &q_tokens {
                    if entry_tokens.contains(tok) {
                        score += 3;
                    } else if fact_l.contains(tok.as_str()) || topic_l.contains(tok.as_str()) {
                        score += 1;
                    }
                }
                if score > 0 {
                    if tier == MemoryTier::Core {
                        score += 1;
                    }
                    scored.push((tier, idx, score, e.last_used_at));
                }
            }
        }

        scored.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| b.3.cmp(&a.3)));
        scored.truncate(max_results);

        let mut out = Vec::with_capacity(scored.len());
        for (tier, idx, _, _) in scored {
            let entry = match tier {
                MemoryTier::Core => &mut self.core[idx],
                MemoryTier::Note => &mut self.notes[idx],
            };
            entry.last_used_at = now;
            out.push(entry.clone());
        }
        out
    }

    pub fn delete(&mut self, id: u64) -> bool {
        let before = self.total_count();
        self.core.retain(|e| e.id != id);
        self.notes.retain(|e| e.id != id);
        self.total_count() < before
    }

    pub fn toggle_tier(&mut self, id: u64) -> bool {
        if let Some(pos) = self.core.iter().position(|e| e.id == id) {
            let mut e = self.core.remove(pos);
            e.last_used_at = now_secs();
            self.notes.push(e);
            self.enforce_caps();
            return true;
        }
        if let Some(pos) = self.notes.iter().position(|e| e.id == id) {
            let mut e = self.notes.remove(pos);
            e.fact = clamp_chars(&e.fact, MAX_CORE_FACT_CHARS);
            e.last_used_at = now_secs();
            self.core.push(e);
            self.enforce_caps();
            return true;
        }
        false
    }

    pub fn clear(&mut self) {
        self.core.clear();
        self.notes.clear();
    }

    /// Formats core facts for system prompt injection plus a 1-line note if extended notes exist.
    pub fn to_prompt_block(&self) -> Option<String> {
        if self.core.is_empty() && self.notes.is_empty() {
            return None;
        }
        let mut lines = Vec::new();
        for e in &self.core {
            if e.topic.is_empty() || e.topic == "general" {
                lines.push(format!("- {}", e.fact));
            } else {
                lines.push(format!("- [{}] {}", e.topic, e.fact));
            }
        }
        if !self.notes.is_empty() {
            lines.push(format!(
                "({} extended note(s) stored; call `memory_read` to search them when relevant.)",
                self.notes.len()
            ));
        }
        Some(lines.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedup_tier_toggle_and_prompt_block() {
        let mut store = MemoryStore::default();
        let a = store.save_fact("Prefer flatpak user installs", MemoryTier::Core, Some("packages"));
        let b = store.save_fact("prefer   flatpak user installs", MemoryTier::Core, Some("packages"));
        assert_eq!(a.id, b.id);
        assert_eq!(store.core.len(), 1);

        let n = store.save_fact("ThinkPad battery threshold supported at BAT0", MemoryTier::Note, Some("hardware"));
        assert_eq!(store.notes.len(), 1);

        let block = store.to_prompt_block().unwrap();
        assert!(block.contains("Prefer flatpak user installs"));
        assert!(block.contains("1 extended note(s)"));
        assert!(!block.contains("ThinkPad battery threshold"));

        let hits = store.query("battery threshold", 5);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, n.id);

        assert!(store.toggle_tier(n.id));
        assert_eq!(store.core.len(), 2);
        assert_eq!(store.notes.len(), 0);

        assert!(store.delete(a.id));
        assert_eq!(store.total_count(), 1);
    }

    #[test]
    fn enforces_core_demotion_and_note_lru_cap() {
        let mut store = MemoryStore::default();
        for i in 0..(MAX_CORE_ENTRIES + 3) {
            store.save_fact(&format!("core fact {i}"), MemoryTier::Core, Some("core"));
        }
        assert_eq!(store.core.len(), MAX_CORE_ENTRIES);
        assert_eq!(store.notes.len(), 3);

        for i in 0..(MAX_NOTE_ENTRIES + 10) {
            store.save_fact(&format!("note fact {i}"), MemoryTier::Note, Some("note"));
        }
        assert_eq!(store.notes.len(), MAX_NOTE_ENTRIES);
    }

    #[test]
    fn roundtrips_toml_file() {
        let dir = std::env::temp_dir().join(format!("kiko_mem_test_{}", std::process::id()));
        let path = dir.join("memory.toml");
        let mut store = MemoryStore::default();
        store.save_fact("Use dnf5 with --assumeyes", MemoryTier::Core, Some("packages"));
        store.save_fact("GPU is RTX 3060 Laptop", MemoryTier::Note, Some("gpu"));
        store.save_to(&path).unwrap();

        let loaded = MemoryStore::load_from(&path);
        assert_eq!(loaded.core.len(), 1);
        assert_eq!(loaded.notes.len(), 1);
        assert_eq!(loaded.core[0].topic, "packages");
        assert_eq!(loaded.notes[0].fact, "GPU is RTX 3060 Laptop");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn memory_cyrillic_dedup_casing_and_edge_cases() {
        let mut store = MemoryStore::default();
        let first = store.save_fact("Prefer Flatpak User Installs", MemoryTier::Core, Some("packages"));
        let dup = store.save_fact("prefer flatpak user installs", MemoryTier::Core, Some("packages"));
        assert_eq!(first.id, dup.id);
        assert_eq!(store.core.len(), 1);
        assert_eq!(store.core[0].fact, "Prefer Flatpak User Installs");

        let ru = store.save_fact("Предпочитать русский язык в ответах", MemoryTier::Note, Some("locale"));
        assert_eq!(store.query("русский", 5)[0].id, ru.id);
        assert!(!store.delete(999_999));
        assert!(!store.toggle_tier(999_999));

        // Empty query returns recent notes safely without panicking
        let all = store.query("", 10);
        assert!(!all.is_empty());

        // Overlong fact gets clamped safely on UTF-8 char boundaries
        let huge = "Я".repeat(600);
        let saved = store.save_fact(&huge, MemoryTier::Note, None);
        assert!(saved.fact.chars().count() < 600);
    }
}
