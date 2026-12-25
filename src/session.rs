use crate::config::{AgentProfile, AssistantDepth, CoderSubMode};
use crate::llm::Message;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_SAVED_SESSIONS: usize = 200;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedSession {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub updated_at: u64,
    #[serde(default)]
    pub cwd: String,
    #[serde(default)]
    pub profile: AgentProfile,
    #[serde(default)]
    pub assistant_depth: AssistantDepth,
    #[serde(default)]
    pub coder_mode: CoderSubMode,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub active_plugins: Vec<String>,
    #[serde(default)]
    pub messages: Vec<Message>,
    #[serde(default)]
    pub changes: Vec<String>,
    #[serde(default)]
    pub summary: String,
}

impl SavedSession {
    pub fn new(
        cwd: String,
        profile: AgentProfile,
        assistant_depth: AssistantDepth,
        coder_mode: CoderSubMode,
        model: String,
    ) -> Self {
        let now = now_secs();
        Self {
            id: generate_session_id(),
            title: String::new(),
            created_at: now,
            updated_at: now,
            cwd,
            profile,
            assistant_depth,
            coder_mode,
            model,
            active_plugins: Vec::new(),
            messages: Vec::new(),
            changes: Vec::new(),
            summary: String::new(),
        }
    }

    pub fn display_title(&self) -> &str {
        if !self.title.trim().is_empty() {
            self.title.trim()
        } else if let Some(first_user) = self.messages.iter().find(|m| !m.content.trim().is_empty()) {
            first_user.content.trim()
        } else {
            "untitled"
        }
    }
}

pub fn sessions_dir() -> PathBuf {
    dirs::state_dir()
        .or_else(dirs::data_local_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("kiko")
        .join("sessions")
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn generate_session_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let pid = std::process::id() as u64;
    let mut z = nanos ^ pid.rotate_left(17) ^ 0x9e37_79b9_7f4a_7c15;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^= z >> 31;
    format!("k{:07x}", z & 0x0fff_ffff)
}

pub struct SessionStore;

impl SessionStore {
    pub fn save(session: &SavedSession) -> Result<PathBuf> {
        Self::save_in(&sessions_dir(), session)
    }

    pub fn save_in(dir: &Path, session: &SavedSession) -> Result<PathBuf> {
        fs::create_dir_all(dir)
            .with_context(|| format!("Failed creating {}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        }
        let safe_id: String = session
            .id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        if safe_id.is_empty() {
            return Err(anyhow::anyhow!("Invalid session id"));
        }
        let path = dir.join(format!("{safe_id}.json"));
        let tmp = dir.join(format!(".{safe_id}.{}.tmp", std::process::id()));
        let mut copy = session.clone();
        copy.updated_at = now_secs();
        let data = serde_json::to_vec_pretty(&copy).context("Failed serializing session")?;
        fs::write(&tmp, data).with_context(|| format!("Failed writing {}", tmp.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
        }
        fs::rename(&tmp, &path).with_context(|| format!("Failed saving {}", path.display()))?;
        let _ = Self::prune_in(dir, MAX_SAVED_SESSIONS);
        Ok(path)
    }

    pub fn load(id_or_prefix: &str) -> Result<Option<SavedSession>> {
        Self::load_from(&sessions_dir(), id_or_prefix)
    }

    pub fn load_from(dir: &Path, id_or_prefix: &str) -> Result<Option<SavedSession>> {
        let q = id_or_prefix.trim().to_ascii_lowercase();
        if q.is_empty() || !dir.is_dir() {
            return Ok(None);
        }
        if q == "last" || q == "latest" {
            return Ok(Self::list_recent_in(dir, 1).into_iter().next());
        }

        let exact = dir.join(format!("{q}.json"));
        if exact.is_file() {
            let raw = fs::read_to_string(&exact)?;
            let sess: SavedSession = serde_json::from_str(&raw)?;
            return Ok(Some(sess));
        }

        let mut matches = Vec::new();
        if let Ok(rd) = fs::read_dir(dir) {
            for ent in rd.flatten() {
                let p = ent.path();
                if p.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                let stem = p
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if stem.starts_with(&q) {
                    if let Ok(raw) = fs::read_to_string(&p) {
                        if let Ok(sess) = serde_json::from_str::<SavedSession>(&raw) {
                            matches.push(sess);
                        }
                    }
                }
            }
        }
        matches.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        Ok(matches.into_iter().next())
    }

    pub fn list_recent(limit: usize) -> Vec<SavedSession> {
        Self::list_recent_in(&sessions_dir(), limit)
    }

    pub fn list_recent_in(dir: &Path, limit: usize) -> Vec<SavedSession> {
        if !dir.is_dir() {
            return Vec::new();
        }
        let mut items = Vec::new();
        if let Ok(rd) = fs::read_dir(dir) {
            for ent in rd.flatten() {
                let p = ent.path();
                if p.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                let Ok(raw) = fs::read_to_string(&p) else {
                    continue;
                };
                if let Ok(sess) = serde_json::from_str::<SavedSession>(&raw) {
                    items.push(sess);
                }
            }
        }
        items.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| b.id.cmp(&a.id)));
        items.truncate(limit);
        items
    }

    pub fn prune_in(dir: &Path, max_keep: usize) -> Result<usize> {
        let mut items = Vec::new();
        if let Ok(rd) = fs::read_dir(dir) {
            for ent in rd.flatten() {
                let p = ent.path();
                if p.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                let ts = ent
                    .metadata()
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                items.push((ts, p));
            }
        }
        if items.len() <= max_keep {
            return Ok(0);
        }
        items.sort_by(|a, b| b.0.cmp(&a.0));
        let mut removed = 0usize;
        for (_, p) in items.into_iter().skip(max_keep) {
            if fs::remove_file(p).is_ok() {
                removed += 1;
            }
        }
        Ok(removed)
    }

    pub fn format_relative_age(ts: u64) -> String {
        let now = now_secs();
        let diff = now.saturating_sub(ts);
        if diff < 60 {
            format!("{diff}s ago")
        } else if diff < 3600 {
            format!("{}m ago", diff / 60)
        } else if diff < 86_400 {
            format!("{}h ago", diff / 3600)
        } else {
            format!("{}d ago", diff / 86_400)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("kiko_sess_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn session_save_load_prefix_last_and_prune() {
        let dir = temp_dir("basic");
        let mut s1 = SavedSession::new(
            "/tmp/proj".into(),
            AgentProfile::Coder,
            AssistantDepth::Auto,
            CoderSubMode::Persistent,
            "test-model".into(),
        );
        s1.id = "k1111111".into();
        s1.title = "fix parser".into();
        s1.messages.push(Message::user("fix the parser"));
        SessionStore::save_in(&dir, &s1).unwrap();

        let mut s2 = SavedSession::new(
            "/tmp/proj".into(),
            AgentProfile::Assistant,
            AssistantDepth::Deep,
            CoderSubMode::Normal,
            "test-model".into(),
        );
        s2.id = "k2222222".into();
        s2.title = "install discord".into();
        s2.messages.push(Message::user("install discord"));
        SessionStore::save_in(&dir, &s2).unwrap();

        let by_exact = SessionStore::load_from(&dir, "k1111111").unwrap().unwrap();
        assert_eq!(by_exact.title, "fix parser");
        assert_eq!(by_exact.profile, AgentProfile::Coder);
        assert_eq!(by_exact.coder_mode, CoderSubMode::Persistent);

        let by_prefix = SessionStore::load_from(&dir, "k22").unwrap().unwrap();
        assert_eq!(by_prefix.id, "k2222222");

        let latest = SessionStore::load_from(&dir, "last").unwrap().unwrap();
        assert_eq!(latest.id, "k2222222");

        let list = SessionStore::list_recent_in(&dir, 10);
        assert_eq!(list.len(), 2);

        let pruned = SessionStore::prune_in(&dir, 1).unwrap();
        assert_eq!(pruned, 1);
        assert_eq!(SessionStore::list_recent_in(&dir, 10).len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn generated_ids_are_short_and_safe() {
        let id = generate_session_id();
        assert_eq!(id.len(), 8);
        assert!(id.starts_with('k'));
        assert!(id.chars().all(|c| c.is_ascii_alphanumeric()));
    }
}
