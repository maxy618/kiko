use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static ID_SEQ: AtomicU64 = AtomicU64::new(0);

const MAX_JOURNAL_ENTRIES: usize = 200;
const MAX_BACKUP_BYTES: u64 = 20 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffLine {
    Hunk(String),
    Context(String),
    Removed(String),
    Added(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UndoEntry {
    pub id: String,
    pub timestamp_unix: u64,
    pub timestamp_local: String,
    pub path: String,
    pub description: String,
    pub backup_file: Option<String>,
    pub existed_before: bool,
    pub needs_sudo: bool,
    pub added: usize,
    pub removed: usize,
    #[serde(default)]
    pub restored: bool,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub turn_index: Option<usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RevertReport {
    pub restored: Vec<String>,
    pub deleted: Vec<String>,
    pub missing: Vec<String>,
}

pub fn backups_dir() -> PathBuf {
    dirs::state_dir()
        .or_else(dirs::data_local_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("kiko")
        .join("backups")
}

fn journal_path(dir: &Path) -> PathBuf {
    dir.join("journal.json")
}

pub fn now_unix() -> u64 {
    crate::log::now_unix_secs()
}

pub fn format_timestamp_local(ts_unix: u64) -> String {
    if let Ok(out) = Command::new("date")
        .args(["-d", &format!("@{ts_unix}"), "+%Y-%m-%d %H:%M:%S"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !s.is_empty() {
                return s;
            }
        }
    }
    let days = (ts_unix / 86_400) as i64;
    let secs_of_day = ts_unix % 86_400;
    let h = secs_of_day / 3600;
    let m = (secs_of_day % 3600) / 60;
    let s = secs_of_day % 60;
    let (y, mo, d) = crate::log::civil_from_days(days);
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{m:02}:{s:02} UTC")
}

pub fn format_relative_age(ts_unix: u64) -> String {
    crate::log::format_relative_age(ts_unix)
}

pub fn load_journal() -> Vec<UndoEntry> {
    load_journal_from(&backups_dir())
}

pub fn load_journal_from(dir: &Path) -> Vec<UndoEntry> {
    let path = journal_path(dir);
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

fn save_journal_to(dir: &Path, entries: &mut Vec<UndoEntry>) -> Result<()> {
    fs::create_dir_all(dir)?;
    // Prune oldest beyond MAX_JOURNAL_ENTRIES
    while entries.len() > MAX_JOURNAL_ENTRIES {
        let old = entries.remove(0);
        if let Some(bak) = old.backup_file {
            let _ = fs::remove_file(dir.join(bak));
        }
    }
    // Prune oldest backup files if total bytes exceed MAX_BACKUP_BYTES
    loop {
        let total: u64 = entries
            .iter()
            .filter_map(|e| e.backup_file.as_ref())
            .filter_map(|f| fs::metadata(dir.join(f)).ok())
            .map(|m| m.len())
            .sum();
        if total <= MAX_BACKUP_BYTES || entries.len() <= 1 {
            break;
        }
        let old = entries.remove(0);
        if let Some(bak) = old.backup_file {
            let _ = fs::remove_file(dir.join(bak));
        }
    }
    let data = serde_json::to_string_pretty(entries)?;
    fs::write(journal_path(dir), data)?;
    Ok(())
}

/// Computes a unified diff using an LCS DP table (clean & fast for config/source edits).
/// Falls back gracefully to whole-block replacement for very large files (> 1200 lines).
pub fn compute_unified_diff(old: &str, new: &str, context: usize) -> (Vec<DiffLine>, usize, usize) {
    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();

    if old_lines == new_lines {
        return (Vec::new(), 0, 0);
    }

    // Trim common prefix and suffix to keep DP matrix tiny and super fast!
    let mut prefix = 0usize;
    while prefix < old_lines.len() && prefix < new_lines.len() && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < old_lines.len().saturating_sub(prefix)
        && suffix < new_lines.len().saturating_sub(prefix)
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let old_mid = &old_lines[prefix..old_lines.len() - suffix];
    let new_mid = &new_lines[prefix..new_lines.len() - suffix];

    let mut ops: Vec<(char, &str)> = Vec::new();
    let ctx_before_start = prefix.saturating_sub(context);
    for l in &old_lines[ctx_before_start..prefix] {
        ops.push((' ', l));
    }

    let mut added = 0usize;
    let mut removed = 0usize;

    let m = old_mid.len();
    let n = new_mid.len();
    if m.saturating_mul(n) <= 160_000 {
        let cols = n + 1;
        let mut dp = vec![0u32; (m + 1) * cols];
        for i in (0..m).rev() {
            for j in (0..n).rev() {
                dp[i * cols + j] = if old_mid[i] == new_mid[j] {
                    dp[(i + 1) * cols + (j + 1)] + 1
                } else {
                    dp[(i + 1) * cols + j].max(dp[i * cols + (j + 1)])
                };
            }
        }
        let (mut i, mut j) = (0usize, 0usize);
        while i < m && j < n {
            if old_mid[i] == new_mid[j] {
                ops.push((' ', old_mid[i]));
                i += 1;
                j += 1;
            } else if dp[(i + 1) * cols + j] >= dp[i * cols + (j + 1)] {
                ops.push(('-', old_mid[i]));
                removed += 1;
                i += 1;
            } else {
                ops.push(('+', new_mid[j]));
                added += 1;
                j += 1;
            }
        }
        while i < m {
            ops.push(('-', old_mid[i]));
            removed += 1;
            i += 1;
        }
        while j < n {
            ops.push(('+', new_mid[j]));
            added += 1;
            j += 1;
        }
    } else {
        for l in old_mid {
            ops.push(('-', l));
            removed += 1;
        }
        for l in new_mid {
            ops.push(('+', l));
            added += 1;
        }
    }

    let suffix_start = old_lines.len() - suffix;
    let ctx_after_end = (suffix_start + context).min(old_lines.len());
    for l in &old_lines[suffix_start..ctx_after_end] {
        ops.push((' ', l));
    }

    // Group ops into readable hunk(s) skipping long unchanged runs inside the middle
    let mut lines = Vec::new();
    let total_old_span = (old_mid.len() + (prefix - ctx_before_start) + (ctx_after_end - suffix_start)).max(1);
    let total_new_span = (new_mid.len() + (prefix - ctx_before_start) + (ctx_after_end - suffix_start)).max(1);
    lines.push(DiffLine::Hunk(format!(
        "@@ -{},{} +{},{} @@",
        ctx_before_start + 1,
        total_old_span,
        ctx_before_start + 1,
        total_new_span
    )));

    let mut run_unchanged = 0usize;
    for (idx, (tag, text)) in ops.iter().enumerate() {
        match tag {
            '-' => {
                run_unchanged = 0;
                lines.push(DiffLine::Removed((*text).to_string()));
            }
            '+' => {
                run_unchanged = 0;
                lines.push(DiffLine::Added((*text).to_string()));
            }
            _ => {
                let near_change = ops[idx.saturating_sub(context)..=(idx + context).min(ops.len() - 1)]
                    .iter()
                    .any(|(t, _)| *t != ' ');
                if near_change {
                    run_unchanged = 0;
                    lines.push(DiffLine::Context((*text).to_string()));
                } else {
                    if run_unchanged == 0 {
                        lines.push(DiffLine::Hunk("...".to_string()));
                    }
                    run_unchanged += 1;
                }
            }
        }
    }

    (lines, added, removed)
}

/// Computes preview `(old_content, new_content, diff_lines, added, removed)` for an `edit_file` call.
pub fn preview_file_edit(
    path: &Path,
    old_text: &str,
    new_text: &str,
) -> Result<(String, String, Vec<DiffLine>, usize, usize, bool)> {
    let exists = path.is_file();
    if !exists {
        if !old_text.is_empty() {
            return Err(anyhow!(
                "File `{}` does not exist (pass empty `old_text` to create a new file).",
                path.display()
            ));
        }
        let (diff, added, removed) = compute_unified_diff("", new_text, 2);
        return Ok((String::new(), new_text.to_string(), diff, added, removed, false));
    }

    let current = match fs::read_to_string(path) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            let mut cat_cmd = crate::sudo_askpass::sudo_std_command();
            if !crate::sudo_askpass::has_active_credential() {
                cat_cmd.arg("-n");
            }
            let out = cat_cmd
                .args(["cat", "--"])
                .arg(path)
                .output()
                .with_context(|| format!("Failed reading `{}` (permission denied)", path.display()))?;
            if !out.status.success() {
                return Err(anyhow!(
                    "Permission denied reading `{}`. Authenticate sudo first or check permissions.",
                    path.display()
                ));
            }
            String::from_utf8(out.stdout)
                .with_context(|| format!("File `{}` is not valid UTF-8", path.display()))?
        }
        Err(e) => return Err(anyhow!(e)).with_context(|| format!("Failed reading `{}`", path.display())),
    };
    if old_text.is_empty() {
        return Err(anyhow!(
            "File `{}` already exists; provide exact `old_text` to replace.",
            path.display()
        ));
    }
    let count = current.matches(old_text).count();
    if count == 0 {
        return Err(anyhow!(
            "`old_text` was not found in `{}`. Inspect the exact lines first before retrying.",
            path.display()
        ));
    }
    if count > 1 {
        return Err(anyhow!(
            "`old_text` matched {count} places in `{}`. Include more surrounding lines to make it unique.",
            path.display()
        ));
    }
    let updated = current.replacen(old_text, new_text, 1);
    let (diff, added, removed) = compute_unified_diff(&current, &updated, 2);
    Ok((current, updated, diff, added, removed, true))
}

/// Full-file write/overwrite with raw-byte backup and undo journal entry.
/// Handles creating new files as well as overwriting empty or non-UTF-8 files.
pub fn write_file_with_backup(
    path: &Path,
    content: &str,
    description: &str,
) -> Result<(UndoEntry, usize, usize)> {
    write_file_with_backup_maybe_sudo(path, content, description, false)
}

/// Full-file write/overwrite with raw-byte backup, undo journal entry, and optional sudo staging.
pub fn write_file_with_backup_maybe_sudo(
    path: &Path,
    content: &str,
    description: &str,
    needs_sudo: bool,
) -> Result<(UndoEntry, usize, usize)> {
    let store_dir = backups_dir();
    fs::create_dir_all(&store_dir)?;
    let existed_before = path.is_file();
    let old_bytes = if existed_before {
        match fs::read(path) {
            Ok(b) => b,
            Err(e) if needs_sudo && e.kind() == std::io::ErrorKind::PermissionDenied => {
                let mut cat_cmd = crate::sudo_askpass::sudo_std_command();
                if !crate::sudo_askpass::has_active_credential() {
                    cat_cmd.arg("-n");
                }
                let out = cat_cmd
                    .args(["cat", "--"])
                    .arg(path)
                    .output()
                    .with_context(|| format!("Failed reading `{}` (permission denied)", path.display()))?;
                if !out.status.success() {
                    return Err(anyhow!(
                        "Permission denied reading `{}`. Authenticate sudo first.",
                        path.display()
                    ));
                }
                out.stdout
            }
            Err(e) => return Err(e).with_context(|| format!("Failed reading `{}`", path.display())),
        }
    } else {
        Vec::new()
    };
    let old_lines = if old_bytes.is_empty() {
        0
    } else {
        String::from_utf8_lossy(&old_bytes).lines().count()
    };
    let new_lines = content.lines().count();
    let added = new_lines.saturating_sub(old_lines);
    let removed = old_lines.saturating_sub(new_lines);

    let ts = now_unix();
    let seq = ID_SEQ.fetch_add(1, Ordering::Relaxed);
    let id = format!("{ts}_{}_{seq}", std::process::id());
    let backup_file = if existed_before {
        let fname = format!("{id}.bak");
        let bak_path = store_dir.join(&fname);
        fs::write(&bak_path, &old_bytes)
            .with_context(|| format!("Failed writing backup for `{}`", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&bak_path, fs::Permissions::from_mode(0o600));
        }
        Some(fname)
    } else {
        None
    };

    write_file_maybe_sudo_bytes(path, content.as_bytes(), needs_sudo)?;

    let entry = UndoEntry {
        id,
        timestamp_unix: ts,
        timestamp_local: format_timestamp_local(ts),
        path: path.to_string_lossy().to_string(),
        description: description.trim().to_string(),
        backup_file,
        existed_before,
        needs_sudo,
        added,
        removed,
        restored: false,
        session_id: None,
        turn_index: None,
    };
    let mut journal = load_journal_from(&store_dir);
    journal.push(entry.clone());
    save_journal_to(&store_dir, &mut journal)?;

    let changed = old_bytes != content.as_bytes();
    Ok((entry, added.max(usize::from(changed)), removed))
}

/// Removes a file after saving a raw-byte undo backup so `kiko undo` can restore it.
pub fn remove_file_with_backup(path: &Path, description: &str) -> Result<UndoEntry> {
    let store_dir = backups_dir();
    fs::create_dir_all(&store_dir)?;
    let old_bytes = fs::read(path).with_context(|| format!("Failed reading `{}`", path.display()))?;
    let removed = String::from_utf8_lossy(&old_bytes).lines().count();
    let ts = now_unix();
    let seq = ID_SEQ.fetch_add(1, Ordering::Relaxed);
    let id = format!("{ts}_{}_{seq}", std::process::id());
    let fname = format!("{id}.bak");
    let bak_path = store_dir.join(&fname);
    fs::write(&bak_path, &old_bytes)
        .with_context(|| format!("Failed writing backup for `{}`", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&bak_path, fs::Permissions::from_mode(0o600));
    }
    fs::remove_file(path).with_context(|| format!("Failed removing `{}`", path.display()))?;
    let entry = UndoEntry {
        id,
        timestamp_unix: ts,
        timestamp_local: format_timestamp_local(ts),
        path: path.to_string_lossy().to_string(),
        description: description.trim().to_string(),
        backup_file: Some(fname),
        existed_before: true,
        needs_sudo: false,
        added: 0,
        removed,
        restored: false,
        session_id: None,
        turn_index: None,
    };
    let mut journal = load_journal_from(&store_dir);
    journal.push(entry.clone());
    save_journal_to(&store_dir, &mut journal)?;
    Ok(entry)
}

pub fn apply_file_edit(
    path: &Path,
    old_text: &str,
    new_text: &str,
    description: &str,
    needs_sudo: bool,
) -> Result<(UndoEntry, Vec<DiffLine>)> {
    apply_file_edit_in(&backups_dir(), path, old_text, new_text, description, needs_sudo)
}

pub fn apply_file_edit_in(
    store_dir: &Path,
    path: &Path,
    old_text: &str,
    new_text: &str,
    description: &str,
    needs_sudo: bool,
) -> Result<(UndoEntry, Vec<DiffLine>)> {
    let (current, updated, diff, added, removed, existed_before) =
        preview_file_edit(path, old_text, new_text)?;

    fs::create_dir_all(store_dir)?;
    let ts = now_unix();
    let seq = ID_SEQ.fetch_add(1, Ordering::Relaxed);
    let id = format!("{ts}_{}_{seq}", std::process::id());
    let backup_file = if existed_before {
        let fname = format!("{id}.bak");
        let bak_path = store_dir.join(&fname);
        fs::write(&bak_path, &current)
            .with_context(|| format!("Failed writing backup for `{}`", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&bak_path, fs::Permissions::from_mode(0o600));
        }
        Some(fname)
    } else {
        None
    };

    write_file_maybe_sudo(path, &updated, needs_sudo)?;

    let entry = UndoEntry {
        id,
        timestamp_unix: ts,
        timestamp_local: format_timestamp_local(ts),
        path: path.to_string_lossy().to_string(),
        description: description.trim().to_string(),
        backup_file,
        existed_before,
        needs_sudo,
        added,
        removed,
        restored: false,
        session_id: None,
        turn_index: None,
    };

    let mut journal = load_journal_from(store_dir);
    journal.push(entry.clone());
    save_journal_to(store_dir, &mut journal)?;

    Ok((entry, diff))
}

pub fn load_reverse_diff(entry: &UndoEntry) -> Result<Vec<DiffLine>> {
    load_reverse_diff_from(&backups_dir(), entry)
}

pub fn load_reverse_diff_from(store_dir: &Path, entry: &UndoEntry) -> Result<Vec<DiffLine>> {
    let target = Path::new(&entry.path);
    let current = if target.is_file() {
        fs::read_to_string(target).unwrap_or_default()
    } else {
        String::new()
    };
    let backup = if entry.existed_before {
        if let Some(ref f) = entry.backup_file {
            fs::read_to_string(store_dir.join(f)).unwrap_or_default()
        } else {
            String::new()
        }
    } else {
        String::new()
    };
    let (diff, _, _) = compute_unified_diff(&current, &backup, 2);
    Ok(diff)
}

pub fn restore_entry(id: &str) -> Result<String> {
    restore_entry_from(&backups_dir(), id)
}

pub fn restore_entry_from(store_dir: &Path, id: &str) -> Result<String> {
    let mut journal = load_journal_from(store_dir);
    let Some(idx) = journal.iter().position(|e| e.id == id) else {
        return Err(anyhow!("Backup entry `{id}` not found."));
    };
    let entry = journal[idx].clone();
    let target = Path::new(&entry.path);

    if entry.existed_before {
        let Some(ref fname) = entry.backup_file else {
            return Err(anyhow!("Backup snapshot missing for `{}`.", entry.path));
        };
        let bak_path = store_dir.join(fname);
        let orig_bytes = fs::read(&bak_path)
            .with_context(|| format!("Failed reading backup `{}`", bak_path.display()))?;
        write_file_maybe_sudo_bytes(target, &orig_bytes, entry.needs_sudo)?;
    } else if target.exists() {
        if entry.needs_sudo {
            let status = crate::sudo_askpass::sudo_std_command()
                .args(["rm", "-f", "--", &entry.path])
                .status()
                .context("Failed executing sudo rm")?;
            if !status.success() {
                return Err(anyhow!("sudo rm exited with {status}"));
            }
        } else {
            fs::remove_file(target)
                .with_context(|| format!("Failed removing `{}`", target.display()))?;
        }
    }

    journal[idx].restored = true;
    save_journal_to(store_dir, &mut journal)?;
    Ok(format!("restored {}", entry.path))
}

/// Restores backup entries in strict LIFO order so repeated edits and
/// create-then-edit sequences within one turn unwind cleanly to pre-turn state.
pub fn restore_entries_lifo(entry_ids: &[String]) -> Result<RevertReport> {
    restore_entries_lifo_from(&backups_dir(), entry_ids)
}

pub fn restore_entries_lifo_from(store_dir: &Path, entry_ids: &[String]) -> Result<RevertReport> {
    let mut report = RevertReport::default();
    let journal = load_journal_from(store_dir);
    for id in entry_ids.iter().rev() {
        let Some(entry) = journal.iter().find(|e| e.id == *id) else {
            report.missing.push(id.clone());
            continue;
        };
        let existed = entry.existed_before;
        let path_str = entry.path.clone();
        match restore_entry_from(store_dir, id) {
            Ok(_) => {
                if existed {
                    if !report.restored.contains(&path_str) {
                        report.restored.push(path_str);
                    }
                } else {
                    report.restored.retain(|p| p != &path_str);
                    if !report.deleted.contains(&path_str) {
                        report.deleted.push(path_str);
                    }
                }
            }
            Err(_) => {
                report.missing.push(path_str);
            }
        }
    }
    Ok(report)
}

fn write_file_maybe_sudo(path: &Path, content: &str, needs_sudo: bool) -> Result<()> {
    write_file_maybe_sudo_bytes(path, content.as_bytes(), needs_sudo)
}

fn write_file_maybe_sudo_bytes(path: &Path, content: &[u8], needs_sudo: bool) -> Result<()> {
    if !needs_sudo {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let tmp = path.with_file_name(format!(
            ".kiko_tmp_{}_{}",
            std::process::id(),
            ID_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let perms = fs::metadata(path).ok().map(|m| m.permissions());
        fs::write(&tmp, content)
            .with_context(|| format!("Failed writing temp file `{}`", tmp.display()))?;
        if let Some(p) = perms {
            let _ = fs::set_permissions(&tmp, p);
        }
        if let Err(e) = fs::rename(&tmp, path) {
            let _ = fs::remove_file(&tmp);
            return Err(e).with_context(|| format!("Failed replacing `{}`", path.display()));
        }
        return Ok(());
    }

    // Stage in a private 0o700 dir with a 0o600 temp file before installing with sudo.
    let stage_dir = backups_dir().join("stage");
    fs::create_dir_all(&stage_dir).context("Failed creating private staging dir")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&stage_dir, fs::Permissions::from_mode(0o700));
    }
    let stage = stage_dir.join(format!(
        "edit_{}_{}.tmp",
        std::process::id(),
        ID_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    fs::write(&stage, content).context("Failed writing staging temp file")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&stage, fs::Permissions::from_mode(0o600));
    }
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            let _ = crate::sudo_askpass::sudo_std_command()
                .args(["mkdir", "-p", "--"])
                .arg(parent)
                .status();
        }
    }
    let existed = path.exists();
    let status = if existed {
        // `dd` writes directly into the existing inode, preserving its owner, group, and mode.
        let of_arg = format!("of={}", path.to_string_lossy());
        let if_arg = format!("if={}", stage.to_string_lossy());
        crate::sudo_askpass::sudo_std_command()
            .args(["dd", &if_arg, &of_arg, "conv=fsync", "status=none"])
            .status()
            .context("Failed running sudo dd")?
    } else {
        crate::sudo_askpass::sudo_std_command()
            .args(["install", "-m", "0644", "--"])
            .arg(&stage)
            .arg(path)
            .status()
            .context("Failed running sudo install")?
    };
    let _ = fs::remove_file(&stage);
    if !status.success() {
        return Err(anyhow!(
            "{} failed with {status}",
            if existed { "sudo dd" } else { "sudo install" }
        ));
    }
    Ok(())
}

pub fn format_diff_plain(diff: &[DiffLine]) -> String {
    diff.iter()
        .map(|l| match l {
            DiffLine::Hunk(s) => s.clone(),
            DiffLine::Context(s) => format!("  {s}"),
            DiffLine::Removed(s) => format!("- {s}"),
            DiffLine::Added(s) => format!("+ {s}"),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unified_diff_reports_added_and_removed() {
        let old = "a\nb\nc\nd\n";
        let new = "a\nB_CHANGED\nc\nd\ne\n";
        let (diff, added, removed) = compute_unified_diff(old, new, 1);
        assert_eq!(added, 2);
        assert_eq!(removed, 1);
        assert!(diff.iter().any(|l| matches!(l, DiffLine::Removed(s) if s == "b")));
        assert!(diff.iter().any(|l| matches!(l, DiffLine::Added(s) if s == "B_CHANGED")));
        assert!(diff.iter().any(|l| matches!(l, DiffLine::Added(s) if s == "e")));
    }

    #[test]
    fn apply_edit_and_restore_roundtrip() {
        let dir = std::env::temp_dir().join(format!("kiko_undo_test_{}", std::process::id()));
        let store = dir.join("backups");
        let file = dir.join("sample.conf");
        fs::create_dir_all(&dir).unwrap();
        fs::write(&file, "timeout=5\nquiet=1\nsplash=1\n").unwrap();

        let (entry, diff) = apply_file_edit_in(
            &store,
            &file,
            "quiet=1\nsplash=1",
            "quiet=0\nsplash=0",
            "enable verbose boot",
            false,
        )
        .unwrap();
        assert_eq!(entry.added, 2);
        assert_eq!(entry.removed, 2);
        assert!(!diff.is_empty());
        assert_eq!(fs::read_to_string(&file).unwrap(), "timeout=5\nquiet=0\nsplash=0\n");

        let rev = load_reverse_diff_from(&store, &entry).unwrap();
        assert!(rev.iter().any(|l| matches!(l, DiffLine::Added(s) if s == "quiet=1")));

        restore_entry_from(&store, &entry.id).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "timeout=5\nquiet=1\nsplash=1\n");

        let journal = load_journal_from(&store);
        assert!(journal[0].restored);

        // New file creation + undo deletes it
        let new_file = dir.join("created.txt");
        let (c_entry, _) =
            apply_file_edit_in(&store, &new_file, "", "hello\n", "create test file", false).unwrap();
        assert!(new_file.is_file());
        restore_entry_from(&store, &c_entry.id).unwrap();
        assert!(!new_file.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn relative_age_formats_cleanly() {
        let now = now_unix();
        assert_eq!(format_relative_age(now), "just now");
        assert_eq!(format_relative_age(now.saturating_sub(180)), "3m ago");
        assert_eq!(format_relative_age(now.saturating_sub(7200)), "2h ago");
        assert_eq!(format_relative_age(now.saturating_sub(172_800)), "2d ago");
    }

    #[test]
    fn diff_and_preview_edge_cases() {
        // Identical files -> zero added/removed
        let (_, add, rem) = compute_unified_diff("same\nline\n", "same\nline\n", 2);
        assert_eq!((add, rem), (0, 0));

        // Empty files -> zero added/removed
        let (_, add0, rem0) = compute_unified_diff("", "", 2);
        assert_eq!((add0, rem0), (0, 0));

        // Large file (>1200 lines) fallback diff still reports exact delta without hanging
        let old_big: String = (0..1500).map(|i| format!("line {i}\n")).collect();
        let new_big = old_big.replace("line 750\n", "LINE_750_CHANGED\n");
        let (big_diff, b_add, b_rem) = compute_unified_diff(&old_big, &new_big, 2);
        assert_eq!(b_add, 1);
        assert_eq!(b_rem, 1);
        assert!(!big_diff.is_empty());

        // Missing file with non-empty old_text errors cleanly
        let missing = std::env::temp_dir().join(format!("kiko_missing_{}.conf", std::process::id()));
        assert!(preview_file_edit(&missing, "abc", "def").is_err());

        // Duplicate old_text rejected
        let dir = std::env::temp_dir().join(format!("kiko_undo_edge_{}", std::process::id()));
        let store = dir.join("backups");
        let file = dir.join("dup.txt");
        fs::create_dir_all(&dir).unwrap();
        fs::write(&file, "dup\ndup\n").unwrap();
        assert!(preview_file_edit(&file, "dup", "one").is_err());

        // Two rapid same-second edits get distinct IDs
        let target = dir.join("rapid.txt");
        fs::write(&target, "v1\n").unwrap();
        let (e1, _) = apply_file_edit_in(&store, &target, "v1", "v2", "step 1", false).unwrap();
        let (e2, _) = apply_file_edit_in(&store, &target, "v2", "v3", "step 2", false).unwrap();
        assert_ne!(e1.id, e2.id);

        // Restore nonexistent id errors cleanly
        assert!(restore_entry_from(&store, "nonexistent_id").is_err());
        // Raw non-UTF-8 bytes round-trip through restore_entry_from without crashing.
        let bin_path = dir.join("blob.bin");
        let bak_name = "bin_test.bak".to_string();
        let raw_bytes: Vec<u8> = vec![0xff, 0xfe, 0x00, 0x80, 0x42];
        fs::write(store.join(&bak_name), &raw_bytes).unwrap();
        fs::write(&bin_path, b"corrupted").unwrap();
        let mut journal = load_journal_from(&store);
        journal.push(UndoEntry {
            id: "bin_test".into(),
            timestamp_unix: 1,
            timestamp_local: "1970-01-01 00:00".into(),
            path: bin_path.to_string_lossy().to_string(),
            description: "bin test".into(),
            backup_file: Some(bak_name),
            existed_before: true,
            needs_sudo: false,
            added: 1,
            removed: 1,
            restored: false,
        session_id: None,
        turn_index: None,
        });
        save_journal_to(&store, &mut journal).unwrap();
        restore_entry_from(&store, "bin_test").unwrap();
        assert_eq!(fs::read(&bin_path).unwrap(), raw_bytes);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn lifo_revert_handles_multi_edit_and_create_then_edit() {
        let dir = std::env::temp_dir().join(format!("kiko_undo_lifo_test_{}", std::process::id()));
        let store = dir.join("backups");
        let existing = dir.join("existing.txt");
        let created = dir.join("created.txt");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(&existing, "v0\n").unwrap();

        let (e1, _) = apply_file_edit_in(&store, &existing, "v0", "v1", "edit 1", false).unwrap();
        let (e2, _) = apply_file_edit_in(&store, &existing, "v1", "v2", "edit 2", false).unwrap();
        let (c1, _) = apply_file_edit_in(&store, &created, "", "c0\n", "create", false).unwrap();
        let (c2, _) = apply_file_edit_in(&store, &created, "c0", "c1", "edit created", false).unwrap();

        let rep = restore_entries_lifo_from(&store, &[e1.id, e2.id, c1.id, c2.id]).unwrap();
        assert_eq!(fs::read_to_string(&existing).unwrap(), "v0\n");
        assert!(!created.exists());
        assert_eq!(rep.restored, vec![existing.to_string_lossy().to_string()]);
        assert_eq!(rep.deleted, vec![created.to_string_lossy().to_string()]);
        assert!(rep.missing.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }
}
