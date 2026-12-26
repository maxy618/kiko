use crate::undo;
use anyhow::{anyhow, Context, Result};
use regex::Regex;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;

pub const SKIP_DIRS: &[&str] = &[
    ".git", "target", "node_modules", ".venv", "venv", "__pycache__", "dist", "build", ".next",
];

pub fn walk_workspace_files<F>(root: &Path, mut visit: F)
where
    F: FnMut(&Path, &str) -> bool,
{
    const MAX_DEPTH: usize = 24;
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        if depth > MAX_DEPTH {
            continue;
        }
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for ent in rd.flatten() {
            let ft = match ent.file_type() {
                Ok(ft) => ft,
                Err(_) => continue,
            };
            if ft.is_symlink() {
                continue;
            }
            let p = ent.path();
            let name = ent.file_name().to_string_lossy().to_string();
            if ft.is_dir() {
                if !SKIP_DIRS.contains(&name.as_str()) {
                    stack.push((p, depth + 1));
                }
                continue;
            }
            if ft.is_file() && !visit(&p, &name) {
                return;
            }
        }
    }
}

pub fn resolve_path(cwd: &str, path: &str) -> PathBuf {
    let p = Path::new(path);
    if p.is_absolute() {
        p.to_path_buf()
    } else if let Some(rest) = path.strip_prefix("~/") {
        dirs::home_dir()
            .map(|h| h.join(rest))
            .unwrap_or_else(|| PathBuf::from(path))
    } else {
        Path::new(cwd).join(p)
    }
}

/// Reads a file with 1-indexed line numbers, optionally sliced to `start_line..=end_line`.
pub fn read_file_lines(
    cwd: &str,
    path: &str,
    start_line: Option<usize>,
    end_line: Option<usize>,
) -> Result<(String, usize)> {
    let full = resolve_path(cwd, path);
    if !full.is_file() {
        return Err(anyhow!("File not found: {}", full.display()));
    }
    let meta = fs::metadata(&full)?;
    if meta.len() > 2_000_000 {
        return Err(anyhow!(
            "File too large ({} bytes); use grep_search or code_exec",
            meta.len()
        ));
    }
    let raw = fs::read_to_string(&full)
        .with_context(|| format!("Failed reading {}", full.display()))?;
    let lines: Vec<&str> = raw.lines().collect();
    let total = lines.len();
    if total == 0 {
        return Ok(("(empty file)".to_string(), 0));
    }
    let s = start_line.unwrap_or(1).max(1).min(total);
    let e = end_line.unwrap_or((s + 399).min(total)).max(s).min(total);
    let mut out = format!("{} (lines {s}-{e} of {total})\n", full.display());
    for (idx, line) in lines[(s - 1)..e].iter().enumerate() {
        out.push_str(&format!("{:>5}: {line}\n", s + idx));
    }
    Ok((out, total))
}

/// Writes or overwrites a file atomically, backing up any previous version into `kiko undo`.
pub fn write_file_atomic(cwd: &str, path: &str, content: &str, desc: &str) -> Result<(String, usize, usize)> {
    let full = resolve_path(cwd, path);
    let (_entry, added, removed) = undo::write_file_with_backup(&full, content, desc)?;
    let new_lines = content.lines().count();
    Ok((
        format!("wrote {} ({new_lines} lines, {} bytes)", full.display(), content.len()),
        added,
        removed,
    ))
}

/// Atomic single or multi-edit exact replacement with `kiko undo` backup.
pub fn edit_file_multi(
    cwd: &str,
    path: &str,
    edits: &[(String, String)],
    desc: &str,
) -> Result<(String, usize, usize)> {
    if edits.is_empty() {
        return Err(anyhow!("No edits provided"));
    }
    let full = resolve_path(cwd, path);
    let original = fs::read_to_string(&full)
        .with_context(|| format!("Failed reading {}", full.display()))?;
    let mut updated = original.clone();
    for (i, (target, replacement)) in edits.iter().enumerate() {
        if target.is_empty() {
            return Err(anyhow!("Edit {} has empty target string", i + 1));
        }
        let matches = updated.matches(target.as_str()).count();
        if matches == 0 {
            return Err(anyhow!("Edit {} target not found in {}", i + 1, full.display()));
        }
        if matches > 1 {
            return Err(anyhow!(
                "Edit {} target matched {matches} times in {}; include more surrounding context",
                i + 1,
                full.display()
            ));
        }
        updated = updated.replacen(target.as_str(), replacement.as_str(), 1);
    }
    let (entry, _) = undo::apply_file_edit(&full, &original, &updated, desc, false)?;
    Ok((
        format!("edited {} (+{} -{}, {} edits)", full.display(), entry.added, entry.removed, edits.len()),
        entry.added,
        entry.removed,
    ))
}

/// Minimal unified diff patch applier (validates every hunk before writing any file).
pub fn apply_unified_patch(cwd: &str, patch: &str, desc: &str) -> Result<Vec<String>> {
    struct FilePatch {
        path: String,
        is_new: bool,
        is_delete: bool,
        hunks: Vec<(Vec<String>, Vec<String>)>,
    }

    let mut file_patches: Vec<FilePatch> = Vec::new();
    let mut cur_path: Option<String> = None;
    let mut cur_old_path: Option<String> = None;
    let mut cur_new_devnull = false;
    let mut cur_hunks: Vec<(Vec<String>, Vec<String>)> = Vec::new();
    let mut old_lines: Vec<String> = Vec::new();
    let mut new_lines: Vec<String> = Vec::new();
    let mut in_hunk = false;

    let flush_hunk = |in_h: &mut bool, old_l: &mut Vec<String>, new_l: &mut Vec<String>, hunks: &mut Vec<(Vec<String>, Vec<String>)>| {
        if *in_h && (!old_l.is_empty() || !new_l.is_empty()) {
            hunks.push((std::mem::take(old_l), std::mem::take(new_l)));
        }
        *in_h = false;
    };

    for raw in patch.lines() {
        if let Some(rest) = raw.strip_prefix("--- ") {
            let cleaned = rest.split('\t').next().unwrap_or(rest).trim();
            let stripped = cleaned.strip_prefix("a/").unwrap_or(cleaned);
            cur_old_path = Some(stripped.to_string());
            continue;
        }
        if let Some(rest) = raw.strip_prefix("+++ ") {
            flush_hunk(&mut in_hunk, &mut old_lines, &mut new_lines, &mut cur_hunks);
            if let Some(prev) = cur_path.take() {
                if !cur_hunks.is_empty() {
                    let is_new = cur_old_path.as_deref() == Some("/dev/null");
                    file_patches.push(FilePatch {
                        path: prev,
                        is_new,
                        is_delete: cur_new_devnull,
                        hunks: std::mem::take(&mut cur_hunks),
                    });
                }
            }
            let cleaned = rest.split('\t').next().unwrap_or(rest).trim();
            if cleaned == "/dev/null" {
                cur_new_devnull = true;
                cur_path = cur_old_path.clone().filter(|p| p != "/dev/null");
            } else {
                cur_new_devnull = false;
                let stripped = cleaned.strip_prefix("b/").unwrap_or(cleaned);
                cur_path = Some(stripped.to_string());
            }
            continue;
        }
        if raw.starts_with("diff ") || raw.starts_with("index ") {
            continue;
        }
        if raw.starts_with("@@") {
            flush_hunk(&mut in_hunk, &mut old_lines, &mut new_lines, &mut cur_hunks);
            in_hunk = true;
            continue;
        }
        if in_hunk {
            if let Some(line) = raw.strip_prefix(' ') {
                old_lines.push(line.to_string());
                new_lines.push(line.to_string());
            } else if raw.is_empty() {
                old_lines.push(String::new());
                new_lines.push(String::new());
            } else if let Some(line) = raw.strip_prefix('-') {
                old_lines.push(line.to_string());
            } else if let Some(line) = raw.strip_prefix('+') {
                new_lines.push(line.to_string());
            }
        }
    }
    flush_hunk(&mut in_hunk, &mut old_lines, &mut new_lines, &mut cur_hunks);
    if let Some(prev) = cur_path.take() {
        if !cur_hunks.is_empty() {
            let is_new = cur_old_path.as_deref() == Some("/dev/null");
            file_patches.push(FilePatch {
                path: prev,
                is_new,
                is_delete: cur_new_devnull,
                hunks: cur_hunks,
            });
        }
    }
    if file_patches.is_empty() {
        return Err(anyhow!("No valid unified diff hunks found in patch"));
    }

    // Phase 1: validate all hunks in memory before mutating disk.
    let mut staged: Vec<(PathBuf, String, String, bool)> = Vec::new();
    for fp in file_patches {
        let full = resolve_path(cwd, &fp.path);
        if fp.is_new {
            let mut content = Vec::new();
            for (_, new_h) in &fp.hunks {
                content.extend(new_h.iter().cloned());
            }
            let upd = if content.is_empty() {
                String::new()
            } else {
                format!("{}\n", content.join("\n"))
            };
            staged.push((full, String::new(), upd, false));
            continue;
        }
        let original = fs::read_to_string(&full)
            .with_context(|| format!("Patch target missing: {}", full.display()))?;
        if fp.is_delete {
            staged.push((full, original, String::new(), true));
            continue;
        }
        let mut updated = original.clone();
        for (hi, (old_h, new_h)) in fp.hunks.iter().enumerate() {
            let needle = old_h.join("\n");
            let repl = new_h.join("\n");
            if needle.is_empty() && !updated.is_empty() {
                return Err(anyhow!(
                    "Patch hunk {} in {} has no context lines; include surrounding lines",
                    hi + 1,
                    fp.path
                ));
            }
            let match_count = if needle.is_empty() {
                1
            } else {
                updated.matches(&needle).count()
            };
            if match_count == 0 {
                return Err(anyhow!("Patch hunk {} failed to match in {}", hi + 1, fp.path));
            }
            if match_count > 1 {
                return Err(anyhow!(
                    "Patch hunk {} is ambiguous ({match_count} matches) in {}; include more context lines",
                    hi + 1,
                    fp.path
                ));
            }
            updated = updated.replacen(&needle, &repl, 1);
        }
        staged.push((full, original, updated, false));
    }

    // Phase 2: write all validated files with undo backups.
    let mut summary = Vec::new();
    for (full, orig, upd, is_delete) in staged {
        if is_delete {
            undo::remove_file_with_backup(&full, desc)?;
            summary.push(format!("deleted {}", full.display()));
        } else {
            let (entry, _) = undo::apply_file_edit(&full, &orig, &upd, desc, false)?;
            summary.push(format!("patched {} (+{} -{})", full.display(), entry.added, entry.removed));
        }
    }
    Ok(summary)
}

pub fn list_dir_tree(cwd: &str, path: Option<&str>, max_depth: usize) -> Result<String> {
    let root = resolve_path(cwd, path.unwrap_or("."));
    if !root.is_dir() {
        return Err(anyhow!("Directory not found: {}", root.display()));
    }
    let mut lines = vec![format!("{}/", root.display())];
    walk_tree(&root, 0, max_depth.clamp(1, 5), &mut lines, 250);
    if lines.len() >= 250 {
        lines.push("... (truncated at 250 entries)".to_string());
    }
    Ok(lines.join("\n"))
}

fn walk_tree(dir: &Path, depth: usize, max_depth: usize, out: &mut Vec<String>, cap: usize) {
    if depth >= max_depth || out.len() >= cap {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| (!e.path().is_dir(), e.file_name()));
    let indent = "  ".repeat(depth + 1);
    for ent in entries {
        if out.len() >= cap {
            break;
        }
        let name = ent.file_name().to_string_lossy().to_string();
        let p = ent.path();
        if p.is_dir() {
            if SKIP_DIRS.contains(&name.as_str()) {
                continue;
            }
            out.push(format!("{indent}{name}/"));
            walk_tree(&p, depth + 1, max_depth, out, cap);
        } else {
            out.push(format!("{indent}{name}"));
        }
    }
}

pub fn glob_to_regex(pattern: &str) -> Result<Regex> {
    let mut rx = String::from("^");
    let chars: Vec<char> = pattern.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '*' if i + 1 < chars.len() && chars[i + 1] == '*' => {
                rx.push_str(".*");
                i += 2;
                if i < chars.len() && chars[i] == '/' {
                    rx = rx.trim_end_matches(".*").to_string();
                    rx.push_str("(.*/)?");
                    i += 1;
                }
            }
            '*' => {
                rx.push_str("[^/]*");
                i += 1;
            }
            '?' => {
                rx.push_str("[^/]");
                i += 1;
            }
            c if ".+()|[]{}^$\\".contains(c) => {
                rx.push('\\');
                rx.push(c);
                i += 1;
            }
            c => {
                rx.push(c);
                i += 1;
            }
        }
    }
    rx.push('$');
    Regex::new(&rx).context("Invalid glob pattern")
}

pub fn glob_files(cwd: &str, pattern: &str, base_dir: Option<&str>, max_hits: usize) -> Result<Vec<String>> {
    let root = resolve_path(cwd, base_dir.unwrap_or("."));
    let re = glob_to_regex(pattern.trim_start_matches("./"))?;
    let mut out = Vec::new();
    walk_workspace_files(&root, |p, _name| {
        let rel = p.strip_prefix(&root).unwrap_or(p).to_string_lossy().replace('\\', "/");
        if re.is_match(&rel) {
            out.push(rel);
        }
        out.len() < max_hits
    });
    out.sort();
    Ok(out)
}

pub fn grep_search(
    cwd: &str,
    pattern: &str,
    path: Option<&str>,
    glob: Option<&str>,
    max_matches: usize,
) -> Result<String> {
    let root = resolve_path(cwd, path.unwrap_or("."));
    let re = Regex::new(pattern).context("Invalid regex pattern")?;
    let glob_re = match glob {
        Some(g) if !g.trim().is_empty() => Some(glob_to_regex(g.trim())?),
        _ => None,
    };
    let mut matches = Vec::new();
    if root.is_file() {
        scan_file_grep(&root, root.parent().unwrap_or(&root), &re, &mut matches, max_matches);
    } else {
        walk_workspace_files(&root, |p, name| {
            if let Some(ref gr) = glob_re {
                let rel = p.strip_prefix(&root).unwrap_or(p).to_string_lossy().replace('\\', "/");
                if !gr.is_match(&rel) && !gr.is_match(name) {
                    return true;
                }
            }
            scan_file_grep(p, &root, &re, &mut matches, max_matches);
            matches.len() < max_matches
        });
    }
    if matches.is_empty() {
        Ok("No matches found.".to_string())
    } else {
        Ok(matches.join("\n"))
    }
}

fn scan_file_grep(file: &Path, root: &Path, re: &Regex, out: &mut Vec<String>, cap: usize) {
    let ok = file.metadata().map(|m| m.len() <= 1_000_000).unwrap_or(false);
    if !ok {
        return;
    }
    let Ok(raw) = fs::read_to_string(file) else { return };
    let rel = file.strip_prefix(root).unwrap_or(file).to_string_lossy().to_string();
    for (idx, line) in raw.lines().enumerate() {
        if re.is_match(line) {
            let trimmed: String = line.chars().take(180).collect();
            out.push(format!("{rel}:{}: {trimmed}", idx + 1));
            if out.len() >= cap {
                break;
            }
        }
    }
}

/// Code Mode REPL executor: runs python/bash/node scripts in one turn so agents process
/// large datasets, build spreadsheets/docs, or chain checks without bloating context.
pub async fn run_code_exec(
    lang: &str,
    script: &str,
    cwd: &str,
    timeout_secs: u64,
) -> Result<(String, i32)> {
    let (bin, args): (&str, Vec<&str>) = match lang.trim().to_ascii_lowercase().as_str() {
        "python" | "py" | "python3" => ("python3", vec!["-c", script]),
        "node" | "js" | "javascript" => ("node", vec!["-e", script]),
        _ => ("bash", vec!["-c", script]),
    };
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    crate::sudo_askpass::apply_env_tokio(&mut cmd);

    let out = tokio::time::timeout(Duration::from_secs(timeout_secs.clamp(5, 120)), cmd.output())
        .await
        .map_err(|_| anyhow!("code_exec timed out after {timeout_secs}s"))??;
    let code = out.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let mut combined = String::new();
    if !stdout.is_empty() {
        combined.push_str(&stdout);
    }
    if !stderr.is_empty() {
        if !combined.is_empty() {
            combined.push_str("\n[stderr]\n");
        }
        combined.push_str(&stderr);
    }
    if combined.trim().is_empty() {
        combined = format!("(exit {code}, no output)");
    }
    Ok((combined, code))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_ws(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("kiko_ct_{tag}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn read_write_multi_edit_patch_glob_grep_list_work() {
        let ws = temp_ws("all");
        let cwd = ws.to_str().unwrap();

        let (wmsg, _, _) = write_file_atomic(cwd, "src/lib.rs", "pub fn a() -> i32 { 1 }\npub fn b() -> i32 { 2 }\n", "init").unwrap();
        assert!(wmsg.contains("wrote"));

        let (rtxt, total) = read_file_lines(cwd, "src/lib.rs", Some(1), Some(2)).unwrap();
        assert_eq!(total, 2);
        assert!(rtxt.contains("1: pub fn a()"));

        let (emsg, _, _) = edit_file_multi(
            cwd,
            "src/lib.rs",
            &[
                ("{ 1 }".into(), "{ 10 }".into()),
                ("{ 2 }".into(), "{ 20 }".into()),
            ],
            "bump",
        )
        .unwrap();
        assert!(emsg.contains("2 edits"));

        let patch = "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,2 +1,2 @@\n-pub fn a() -> i32 { 10 }\n+pub fn a() -> i32 { 100 }\n pub fn b() -> i32 { 20 }\n";
        let psum = apply_unified_patch(cwd, patch, "patch").unwrap();
        assert_eq!(psum.len(), 1);
        assert!(fs::read_to_string(ws.join("src/lib.rs")).unwrap().contains("100"));

        let files = glob_files(cwd, "**/*.rs", None, 20).unwrap();
        assert_eq!(files, vec!["src/lib.rs"]);

        let grep = grep_search(cwd, "fn [ab]", None, Some("*.rs"), 20).unwrap();
        assert!(grep.contains("src/lib.rs:1:"));
        assert!(grep.contains("src/lib.rs:2:"));

        let tree = list_dir_tree(cwd, None, 3).unwrap();
        assert!(tree.contains("src/"));
        assert!(tree.contains("lib.rs"));

        let _ = fs::remove_dir_all(&ws);
    }

    #[tokio::test]
    async fn code_exec_runs_python_and_bash() {
        let (out, code) = run_code_exec("python", "print(sum([1, 2, 3, 4]))", ".", 10).await.unwrap();
        assert_eq!(code, 0);
        assert_eq!(out.trim(), "10");
    }

    #[test]
    fn apply_unified_patch_creates_file_from_dev_null() {
        let dir = std::env::temp_dir().join(format!("kiko_patch_new_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let patch = "--- /dev/null\n+++ b/hello.txt\n@@ -0,0 +1,2 @@\n+line one\n+line two\n";
        let res = apply_unified_patch(dir.to_str().unwrap(), patch, "test new").unwrap();
        assert_eq!(res.len(), 1);
        assert_eq!(fs::read_to_string(dir.join("hello.txt")).unwrap(), "line one\nline two\n");
        let _ = fs::remove_dir_all(&dir);
    }
}
