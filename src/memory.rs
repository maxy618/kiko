use anyhow::{Context, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

pub const MAX_CORE_ENTRIES: usize = 20;
pub const MAX_NOTE_ENTRIES: usize = 300;
pub const MAX_EPISODIC_ENTRIES: usize = 150;
pub const EMBED_DIM: usize = 128;
const MAX_CORE_FACT_CHARS: usize = 160;
const MAX_NOTE_FACT_CHARS: usize = 280;
const MAX_EPISODE_CHARS: usize = 280;
const COSINE_DEDUP_THRESHOLD: f32 = 0.88;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryTier {
    Core,
    #[serde(alias = "semantic")]
    Note,
    Episodic,
}

impl MemoryTier {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "core" | "pinned" | "pin" => MemoryTier::Core,
            "episodic" | "episode" | "session" => MemoryTier::Episodic,
            _ => MemoryTier::Note,
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            MemoryTier::Core => "core",
            MemoryTier::Note => "semantic",
            MemoryTier::Episodic => "episodic",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryEntry {
    pub id: u64,
    #[serde(default)]
    pub topic: String,
    pub fact: String,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub last_used_at: u64,
    #[serde(default)]
    pub vector: Vec<f32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryStore {
    #[serde(default = "default_next_id")]
    pub next_id: u64,
    #[serde(default)]
    pub core: Vec<MemoryEntry>,
    #[serde(default)]
    pub notes: Vec<MemoryEntry>,
    #[serde(default)]
    pub episodic: Vec<MemoryEntry>,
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
            episodic: Vec::new(),
        }
    }
}

#[derive(Debug, Deserialize)]
struct LegacyMemoryStore {
    #[serde(default = "default_next_id")]
    next_id: u64,
    #[serde(default)]
    core: Vec<LegacyEntry>,
    #[serde(default)]
    notes: Vec<LegacyEntry>,
}

#[derive(Debug, Deserialize)]
struct LegacyEntry {
    id: u64,
    #[serde(default)]
    topic: String,
    fact: String,
    #[serde(default)]
    created_at: u64,
    #[serde(default)]
    last_used_at: u64,
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn normalize_fact_key(s: &str) -> String {
    s.to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn clamp_chars(s: &str, max_chars: usize) -> String {
    let clean = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.chars().count() <= max_chars {
        clean
    } else {
        clean
            .chars()
            .take(max_chars)
            .collect::<String>()
            .trim_end()
            .to_string()
    }
}

pub fn redact_secrets(text: &str) -> String {
    static PATTERNS: OnceLock<Vec<Regex>> = OnceLock::new();
    let pats = PATTERNS.get_or_init(|| {
        vec![
            Regex::new(r"sk-or-[A-Za-z0-9_\-]{12,}").unwrap(),
            Regex::new(r"sk-[A-Za-z0-9_\-]{16,}").unwrap(),
            Regex::new(r"AIza[A-Za-z0-9_\-]{20,}").unwrap(),
            Regex::new(r"gh[pousr]_[A-Za-z0-9]{20,}").unwrap(),
            Regex::new(r"gsk_[A-Za-z0-9]{16,}").unwrap(),
            Regex::new(r"xox[baprs]-[A-Za-z0-9\-]{12,}").unwrap(),
            Regex::new(r"AKIA[0-9A-Z]{16}").unwrap(),
            Regex::new(r"(?i-u)bearer\s+[A-Za-z0-9_\-\.]{16,}").unwrap(),
            Regex::new(r#"(?i-u)(api[_-]?key|password|passwd|token|secret)\s*[:=]\s*["']?[A-Za-z0-9_\-\.\+/=]{6,}"#).unwrap(),
        ]
    });
    let mut out = text.to_string();
    for re in pats {
        out = re.replace_all(&out, "[REDACTED]").into_owned();
    }
    out
}

fn tokenize_vec(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
        .map(|w| w.trim_matches(|c| c == '_' || c == '-').to_lowercase())
        .filter(|w| w.chars().count() >= 2)
        .collect()
}

fn tokenize(s: &str) -> HashSet<String> {
    tokenize_vec(s).into_iter().collect()
}

fn fnv1a_hash(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn add_feature(vec: &mut [f32; EMBED_DIM], feat: &str, weight: f32) {
    let h = fnv1a_hash(feat);
    let idx = (h as usize) % EMBED_DIM;
    let sign = if ((h >> 32) & 1) == 0 { 1.0 } else { -1.0 };
    vec[idx] += sign * weight;
}

/// Pure-Rust 128-dim L2-normalized semantic vector using signed feature hashing
/// over Unicode word unigrams/bigrams and character 3-4 grams (supports EN + RU morphology).
pub fn embed_text(text: &str, topic: &str) -> Vec<f32> {
    let mut v = [0.0f32; EMBED_DIM];
    let lower = text.to_lowercase();
    let words = tokenize_vec(&lower);

    for w in &words {
        add_feature(&mut v, w, 1.4);
        let chars: Vec<char> = w.chars().collect();
        if chars.len() >= 3 {
            for win in chars.windows(3) {
                let g: String = win.iter().collect();
                add_feature(&mut v, &format!("c3:{g}"), 0.55);
            }
        }
        if chars.len() >= 4 {
            for win in chars.windows(4) {
                let g: String = win.iter().collect();
                add_feature(&mut v, &format!("c4:{g}"), 0.7);
            }
        }
    }
    for pair in words.windows(2) {
        add_feature(&mut v, &format!("bg:{}_{}", pair[0], pair[1]), 1.1);
    }
    for tw in tokenize_vec(&topic.to_lowercase()) {
        add_feature(&mut v, &format!("tp:{tw}"), 2.1);
        add_feature(&mut v, &tw, 1.5);
    }

    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 1e-6 {
        for x in &mut v {
            *x /= norm;
        }
    }
    v.to_vec()
}

pub fn cosine_sim(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let dot: f32 = a.iter().zip(b.iter()).map(|(x, y)| x * y).sum();
    let na = a.iter().map(|x| x * x).sum::<f32>().sqrt();
    let nb = b.iter().map(|x| x * x).sum::<f32>().sqrt();
    if na < 1e-6 || nb < 1e-6 {
        0.0
    } else {
        (dot / (na * nb)).clamp(-1.0, 1.0)
    }
}

fn ensure_entry_vector(e: &mut MemoryEntry) {
    if e.vector.len() != EMBED_DIM {
        e.vector = embed_text(&e.fact, &e.topic);
    }
}

impl MemoryStore {
    pub fn memory_path() -> Result<PathBuf> {
        let base = dirs::state_dir()
            .or_else(dirs::data_local_dir)
            .context("Could not resolve XDG state directory")?;
        Ok(base.join("kiko").join("memory_v2.json"))
    }

    pub fn legacy_toml_path() -> Result<PathBuf> {
        let base = dirs::config_dir().context("Could not resolve XDG config directory")?;
        Ok(base.join("kiko").join("memory.toml"))
    }

    pub fn load() -> Self {
        let Ok(v2_path) = Self::memory_path() else {
            return Self::default();
        };
        if v2_path.is_file() {
            return Self::load_from(&v2_path);
        }
        if let Ok(legacy_path) = Self::legacy_toml_path() {
            if legacy_path.is_file() {
                let migrated = Self::load_from(&legacy_path);
                let _ = migrated.save_to(&v2_path);
                return migrated;
            }
        }
        Self::default()
    }

    pub fn load_from(path: &Path) -> Self {
        if !path.is_file() {
            return Self::default();
        }
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        let is_toml = path.extension().and_then(|e| e.to_str()) == Some("toml");
        if is_toml {
            if let Ok(legacy) = toml::from_str::<LegacyMemoryStore>(&raw) {
                let conv = |e: LegacyEntry| {
                    let vec = embed_text(&e.fact, &e.topic);
                    MemoryEntry {
                        id: e.id,
                        topic: e.topic,
                        fact: e.fact,
                        cwd: None,
                        created_at: e.created_at,
                        last_used_at: e.last_used_at,
                        vector: vec,
                    }
                };
                return Self {
                    next_id: legacy.next_id.max(1),
                    core: legacy.core.into_iter().map(conv).collect(),
                    notes: legacy.notes.into_iter().map(conv).collect(),
                    episodic: Vec::new(),
                };
            }
        }
        match serde_json::from_str::<MemoryStore>(&raw) {
            Ok(mut store) => {
                for e in store
                    .core
                    .iter_mut()
                    .chain(store.notes.iter_mut())
                    .chain(store.episodic.iter_mut())
                {
                    ensure_entry_vector(e);
                }
                store
            }
            Err(_) => {
                // Never silently wipe corrupt memory; preserve a `.corrupt.bak` copy.
                let bak = path.with_extension("corrupt.bak");
                let _ = fs::copy(path, bak);
                Self::default()
            }
        }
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
        let is_toml = path.extension().and_then(|e| e.to_str()) == Some("toml");
        let bytes = if is_toml {
            toml::to_string_pretty(self)
                .context("Failed serializing memory TOML")?
                .into_bytes()
        } else {
            serde_json::to_vec(self).context("Failed serializing memory JSON")?
        };
        let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
        fs::write(&tmp, bytes)
            .with_context(|| format!("Failed writing memory temp {}", tmp.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
        }
        fs::rename(&tmp, path)
            .with_context(|| format!("Failed writing memory to {}", path.display()))?;
        Ok(())
    }

    pub fn total_count(&self) -> usize {
        self.core.len() + self.notes.len() + self.episodic.len()
    }

    pub fn save_fact(&mut self, fact: &str, tier: MemoryTier, topic: Option<&str>) -> MemoryEntry {
        self.save_fact_with_cwd(fact, tier, topic, None)
    }

    pub fn save_fact_with_cwd(
        &mut self,
        fact: &str,
        tier: MemoryTier,
        topic: Option<&str>,
        cwd: Option<&str>,
    ) -> MemoryEntry {
        let redacted = redact_secrets(fact);
        let limit = match tier {
            MemoryTier::Core => MAX_CORE_FACT_CHARS,
            MemoryTier::Note => MAX_NOTE_FACT_CHARS,
            MemoryTier::Episodic => MAX_EPISODE_CHARS,
        };
        let clean_fact = clamp_chars(&redacted, limit);
        let clean_topic = topic
            .map(|t| clamp_chars(t, 32).to_lowercase())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| "general".to_string());
        let now = now_secs();
        let key = normalize_fact_key(&clean_fact);
        let vec = embed_text(&clean_fact, &clean_topic);

        // Exact normalized dedup across Core and Notes.
        let found_existing = self
            .core
            .iter()
            .position(|e| normalize_fact_key(&e.fact) == key)
            .map(|pos| (true, pos))
            .or_else(|| {
                self.notes
                    .iter()
                    .position(|e| normalize_fact_key(&e.fact) == key)
                    .map(|pos| (false, pos))
            });
        if let Some((is_core, pos)) = found_existing {
            let mut existing = if is_core {
                self.core.remove(pos)
            } else {
                self.notes.remove(pos)
            };
            existing.topic = clean_topic;
            existing.last_used_at = now;
            if cwd.is_some() {
                existing.cwd = cwd.map(String::from);
            }
            existing.vector = vec;
            return self.insert_entry(existing, tier);
        }

        // Semantic near-duplicate dedup inside target tier (cosine > 0.88).
        if tier != MemoryTier::Episodic {
            let target = match tier {
                MemoryTier::Core => &mut self.core,
                MemoryTier::Note => &mut self.notes,
                MemoryTier::Episodic => unreachable!(),
            };
            if let Some(pos) = target.iter().position(|e| {
                e.topic == clean_topic && cosine_sim(&e.vector, &vec) > COSINE_DEDUP_THRESHOLD
            }) {
                let mut existing = target.remove(pos);
                existing.fact = clean_fact;
                existing.last_used_at = now;
                if cwd.is_some() {
                    existing.cwd = cwd.map(String::from);
                }
                existing.vector = vec;
                return self.insert_entry(existing, tier);
            }
        }

        let entry = MemoryEntry {
            id: self.next_id,
            topic: clean_topic,
            fact: clean_fact,
            cwd: cwd.map(String::from),
            created_at: now,
            last_used_at: now,
            vector: vec,
        };
        self.next_id = self.next_id.saturating_add(1);
        self.insert_entry(entry, tier)
    }

    pub fn record_episode(&mut self, title: &str, summary: &str, cwd: &str, changes: &[String]) {
        let sum_clean = clamp_chars(summary, 180);
        if sum_clean.is_empty() {
            return;
        }
        let ch_part = if changes.is_empty() {
            String::new()
        } else {
            let joined = changes.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
            format!(" | changed: {}", clamp_chars(&joined, 80))
        };
        let text = format!("{}: {}{ch_part}", clamp_chars(title, 40), sum_clean);
        self.save_fact_with_cwd(&text, MemoryTier::Episodic, Some("session"), Some(cwd));
    }

    /// Automatically extracts durable user preferences, machine quirks, and local project stack facts.
    pub fn auto_extract_from_turn(&mut self, user_prompt: &str, cwd: &str) -> usize {
        let mut added = 0usize;
        let trimmed = user_prompt.trim();
        let lower = trimmed.to_lowercase();

        // Explicit EN/RU preference & environment statements
        let pref_triggers = [
            "i prefer ", "always use ", "never use ", "remember that ", "remember: ",
            "my default ", "i use ", "don't use ", "do not use ",
            "я предпочитаю ", "всегда используй ", "никогда не ", "запомни ",
            "не используй ", "у меня установлен ", "по умолчанию используй ",
        ];
        if pref_triggers.iter().any(|t| lower.contains(t)) && trimmed.chars().count() <= 220 {
            self.save_fact_with_cwd(trimmed, MemoryTier::Note, Some("preference"), Some(cwd));
            added += 1;
        }

        // Fingerprint active workspace stack (once per project via semantic dedup).
        let root = Path::new(cwd);
        let project_name = root.file_name().and_then(|s| s.to_str()).unwrap_or("project");
        let mut stack = Vec::new();
        if root.join("Cargo.toml").is_file() {
            stack.push("Rust/Cargo");
        }
        if root.join("package.json").is_file() {
            stack.push("Node.js");
        }
        if root.join("pyproject.toml").is_file() || root.join("requirements.txt").is_file() {
            stack.push("Python");
        }
        if root.join("go.mod").is_file() {
            stack.push("Go");
        }
        if !stack.is_empty() {
            let fact = format!("project {project_name} ({cwd}) uses {}", stack.join(", "));
            let before = self.total_count();
            self.save_fact_with_cwd(&fact, MemoryTier::Note, Some("project"), Some(cwd));
            if self.total_count() > before {
                added += 1;
            }
        }
        added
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
            MemoryTier::Episodic => {
                self.episodic.push(entry);
                self.enforce_caps();
            }
        }
        ret
    }

    fn enforce_caps(&mut self) {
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
        while self.episodic.len() > MAX_EPISODIC_ENTRIES {
            let lru_idx = self
                .episodic
                .iter()
                .enumerate()
                .min_by_key(|(_, e)| (e.last_used_at, e.id))
                .map(|(i, _)| i)
                .unwrap_or(0);
            self.episodic.remove(lru_idx);
        }
    }

    pub fn query(&mut self, query: &str, max_results: usize) -> Vec<MemoryEntry> {
        self.query_hybrid(query, None, max_results)
    }

    /// Hybrid semantic retrieval:
    /// score = 0.50 * cosine + 0.35 * bm25_norm + 0.10 * recency_boost + 0.05 * cwd_bonus.
    pub fn query_hybrid(
        &mut self,
        query: &str,
        cwd: Option<&str>,
        max_results: usize,
    ) -> Vec<MemoryEntry> {
        let q_clean = query.trim();
        if q_clean.is_empty() || q_clean == "*" {
            let mut all: Vec<MemoryEntry> = self
                .core
                .iter()
                .chain(self.notes.iter())
                .chain(self.episodic.iter())
                .cloned()
                .collect();
            all.sort_by(|a, b| b.last_used_at.cmp(&a.last_used_at).then_with(|| b.id.cmp(&a.id)));
            all.truncate(max_results);
            return all;
        }

        let q_vec = embed_text(q_clean, "");
        let q_tokens = tokenize(q_clean);
        let q_lower = q_clean.to_lowercase();
        let now = now_secs();

        // Compute rough document frequency across all tiers for BM25 weighting.
        let total_docs = self.total_count().max(1) as f32;
        let mut df: HashMap<String, usize> = HashMap::new();
        for e in self
            .core
            .iter()
            .chain(self.notes.iter())
            .chain(self.episodic.iter())
        {
            let doc_toks = tokenize(&format!("{} {}", e.topic, e.fact));
            for qt in &q_tokens {
                if doc_toks.contains(qt) {
                    *df.entry(qt.clone()).or_insert(0) += 1;
                }
            }
        }

        let mut scored: Vec<(MemoryTier, usize, f32)> = Vec::new();
        for (tier, list) in [
            (MemoryTier::Core, &self.core),
            (MemoryTier::Note, &self.notes),
            (MemoryTier::Episodic, &self.episodic),
        ] {
            for (idx, e) in list.iter().enumerate() {
                let cos = cosine_sim(&q_vec, &e.vector).max(0.0);
                let hay = format!("{} {}", e.topic, e.fact).to_lowercase();
                let doc_toks = tokenize_vec(&hay);
                let dl = doc_toks.len().max(1) as f32;
                let mut bm25 = 0.0f32;
                for qt in &q_tokens {
                    let tf = doc_toks.iter().filter(|t| *t == qt).count() as f32;
                    if tf > 0.0 {
                        let d = *df.get(qt).unwrap_or(&1) as f32;
                        let idf = ((total_docs - d + 0.5) / (d + 0.5) + 1.0).ln().max(0.2);
                        bm25 += idf * (tf * 2.2) / (tf + 1.2 * (0.25 + 0.75 * dl / 16.0));
                    } else if hay.contains(qt.as_str()) {
                        bm25 += 0.35;
                    }
                }
                if hay.contains(&q_lower) && q_lower.len() >= 3 {
                    bm25 += 2.5;
                }
                let bm25_norm = (bm25 / (bm25 + 2.5)).clamp(0.0, 1.0);
                let age_days = (now.saturating_sub(e.last_used_at) as f32) / 86_400.0;
                let recency = (1.0 / (1.0 + age_days / 14.0)).clamp(0.0, 1.0);
                let cwd_bonus = match (cwd, e.cwd.as_deref()) {
                    (Some(cur), Some(saved)) if !cur.is_empty() && cur == saved => 1.0,
                    _ => 0.0,
                };
                let score = 0.50 * cos + 0.35 * bm25_norm + 0.10 * recency + 0.05 * cwd_bonus;
                if cos >= 0.18 || bm25 > 0.0 {
                    scored.push((tier, idx, score));
                }
            }
        }

        scored.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal));
        scored.truncate(max_results);

        let mut out = Vec::with_capacity(scored.len());
        for (tier, idx, _) in scored {
            let entry = match tier {
                MemoryTier::Core => &mut self.core[idx],
                MemoryTier::Note => &mut self.notes[idx],
                MemoryTier::Episodic => &mut self.episodic[idx],
            };
            entry.last_used_at = now;
            out.push(entry.clone());
        }
        out
    }

    pub fn forget_matching(&mut self, query: &str) -> usize {
        let q_lower = query.trim().to_lowercase();
        if q_lower.is_empty() {
            return 0;
        }
        if let Ok(id) = q_lower.trim_start_matches('#').parse::<u64>() {
            return usize::from(self.delete(id));
        }
        let before = self.total_count();
        self.core.retain(|e| !e.fact.to_lowercase().contains(&q_lower));
        self.notes.retain(|e| !e.fact.to_lowercase().contains(&q_lower));
        self.episodic.retain(|e| !e.fact.to_lowercase().contains(&q_lower));
        before.saturating_sub(self.total_count())
    }

    pub fn delete(&mut self, id: u64) -> bool {
        let before = self.total_count();
        self.core.retain(|e| e.id != id);
        self.notes.retain(|e| e.id != id);
        self.episodic.retain(|e| e.id != id);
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
        self.episodic.clear();
    }

    /// Formats core facts + optional query-recalled contextual matches for Turn-1 injection.
    pub fn to_recall_block(&mut self, query: &str, cwd: Option<&str>) -> Option<String> {
        if self.total_count() == 0 {
            return None;
        }
        let mut lines = Vec::new();
        let mut seen_ids = HashSet::new();
        for e in &self.core {
            seen_ids.insert(e.id);
            lines.push(format!("- [{}] {}", e.topic, e.fact));
        }
        let recalled = self.query_hybrid(query, cwd, 6);
        for e in recalled {
            if seen_ids.insert(e.id) && lines.len() < 12 {
                lines.push(format!("- [{}] {}", e.topic, e.fact));
            }
        }
        if lines.is_empty() {
            return None;
        }
        Some(lines.join("\n"))
    }

    #[allow(dead_code)]
    pub fn to_prompt_block(&self) -> Option<String> {
        if self.core.is_empty() && self.notes.is_empty() && self.episodic.is_empty() {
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
        let ext = self.notes.len() + self.episodic.len();
        if ext > 0 {
            lines.push(format!(
                "({ext} semantic/episodic note(s) indexed; call `memory_read` to search them.)"
            ));
        }
        Some(lines.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hybrid_vector_recall_handles_en_and_ru_morphology() {
        let mut store = MemoryStore::default();
        let ru = store.save_fact("Предпочитать установку приложений через Flatpak user", MemoryTier::Note, Some("packages"));
        let _other = store.save_fact("Battery charge limit threshold at BAT0", MemoryTier::Note, Some("hardware"));

        let hits = store.query_hybrid("установи через флатпак приложение", None, 3);
        assert!(!hits.is_empty());
        assert_eq!(hits[0].id, ru.id);

        let hw_hits = store.query_hybrid("charging battery threshold", None, 3);
        assert_eq!(hw_hits[0].topic, "hardware");
    }

    #[test]
    fn secret_redaction_strips_api_keys_before_saving() {
        let mut store = MemoryStore::default();
        let saved = store.save_fact(
            "OpenRouter key sk-or-v1-1234567890abcdef1234567890 and password=mysecretpw",
            MemoryTier::Note,
            Some("config"),
        );
        assert!(!saved.fact.contains("sk-or-"));
        assert!(!saved.fact.contains("mysecretpw"));
        assert!(saved.fact.contains("[REDACTED]"));
    }

    #[test]
    fn auto_extract_and_episodic_capture_populate_memory() {
        let dir = std::env::temp_dir().join(format!("kiko_mem_proj_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("Cargo.toml"), "[package]\nname=\"demo\"\n").unwrap();

        let mut store = MemoryStore::default();
        let count = store.auto_extract_from_turn("I prefer flatpak user installs for desktop apps", dir.to_str().unwrap());
        assert!(count >= 2);
        store.record_episode("setup rust", "Fixed Cargo.toml features", dir.to_str().unwrap(), &["Cargo.toml".into()]);
        assert_eq!(store.episodic.len(), 1);
        let block = store.to_recall_block("rust project flatpak", dir.to_str()).unwrap();
        assert!(block.contains("Rust/Cargo"));
        assert!(block.contains("flatpak"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn semantic_dedup_and_v1_toml_migration() {
        let mut store = MemoryStore::default();
        store.save_fact("Prefer flatpak user installs", MemoryTier::Note, Some("packages"));
        store.save_fact("Prefer flatpak user installs.", MemoryTier::Note, Some("packages"));
        assert_eq!(store.notes.len(), 1);

        let dir = std::env::temp_dir().join(format!("kiko_mem_mig_{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let legacy = dir.join("memory.toml");
        fs::write(
            &legacy,
            "next_id = 3\n[[core]]\nid = 1\ntopic = \"os\"\nfact = \"Fedora 45\"\ncreated_at = 1\nlast_used_at = 1\n",
        )
        .unwrap();
        let loaded = MemoryStore::load_from(&legacy);
        assert_eq!(loaded.core.len(), 1);
        assert_eq!(loaded.core[0].vector.len(), EMBED_DIM);
        let json_path = dir.join("memory_v2.json");
        loaded.save_to(&json_path).unwrap();
        let reloaded = MemoryStore::load_from(&json_path);
        assert_eq!(reloaded.core[0].fact, "Fedora 45");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn enforces_caps_and_forget_matching() {
        let mut store = MemoryStore::default();
        for i in 0..(MAX_CORE_ENTRIES + 2) {
            store.save_fact(&format!("unique core rule alpha-{i}-xyz"), MemoryTier::Core, Some(&format!("t{i}")));
        }
        assert_eq!(store.core.len(), MAX_CORE_ENTRIES);
        assert!(store.notes.len() >= 2);
        let removed = store.forget_matching("alpha-0-xyz");
        assert_eq!(removed, 1);
    }
}
