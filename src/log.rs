use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAX_LOG_FILES: usize = 50;
const MAX_LOG_AGE_SECS: u64 = 14 * 86_400;
const MAX_LOG_TOTAL_BYTES: u64 = 5 * 1024 * 1024;

pub fn logs_dir() -> PathBuf {
    dirs::state_dir()
        .or_else(dirs::cache_dir)
        .or_else(|| dirs::home_dir().map(|h| h.join(".local/state")))
        .unwrap_or_else(|| PathBuf::from("."))
        .join("kiko")
        .join("logs")
}

pub fn display_path_tilde(path: &Path) -> String {
    if let Some(home) = dirs::home_dir() {
        if path == home {
            return "~".to_string();
        }
        if let Ok(rel) = path.strip_prefix(&home) {
            return format!("~/{}", rel.display());
        }
    }
    path.display().to_string()
}

/// Howard Hinnant civil-from-days algorithm returning `(year, month, day)`.
pub fn civil_from_days(days: i64) -> (i64, u64, u64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m, d)
}

pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn format_relative_age(ts: u64) -> String {
    let diff = now_unix_secs().saturating_sub(ts);
    if diff < 60 {
        "just now".to_string()
    } else if diff < 3600 {
        format!("{}m ago", diff / 60)
    } else if diff < 86_400 {
        format!("{}h ago", diff / 3600)
    } else {
        format!("{}d ago", diff / 86_400)
    }
}

/// Returns `(file_stamp "YYYYMMDD_HHMMSS", iso_stamp "YYYY-MM-DDTHH:MM:SSZ")`.
pub fn format_utc_timestamp(now: SystemTime) -> (String, String) {
    let secs = now
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (year, m, d) = civil_from_days((secs / 86_400) as i64);
    let sod = secs % 86_400;
    let hour = sod / 3600;
    let min = (sod % 3600) / 60;
    let sec = sod % 60;

    let file_stamp = format!("{year:04}{m:02}{d:02}_{hour:02}{min:02}{sec:02}");
    let iso_stamp = format!("{year:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}Z");
    (file_stamp, iso_stamp)
}

pub fn short_hms(now: SystemTime) -> String {
    let secs = now
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let sod = secs % 86_400;
    let hour = sod / 3600;
    let min = (sod % 3600) / 60;
    let sec = sod % 60;
    format!("{hour:02}:{min:02}:{sec:02}")
}

pub fn slugify_title(s: &str, max_len: usize) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in s.chars() {
        if out.len() >= max_len {
            break;
        }
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "session".to_string()
    } else {
        trimmed
    }
}

pub fn prune_logs(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    let max_age = Duration::from_secs(MAX_LOG_AGE_SECS);
    let mut kept: Vec<(PathBuf, SystemTime, u64)> = Vec::new();

    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("log") {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
        let size = meta.len();
        if now.duration_since(mtime).unwrap_or_default() > max_age {
            let _ = fs::remove_file(&path);
            continue;
        }
        kept.push((path, mtime, size));
    }

    // Newest first so we drop the oldest beyond count or total-byte caps.
    kept.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0)));
    let mut total_bytes: u64 = 0;
    for (idx, (path, _mtime, size)) in kept.into_iter().enumerate() {
        if idx >= MAX_LOG_FILES || total_bytes.saturating_add(size) > MAX_LOG_TOTAL_BYTES {
            let _ = fs::remove_file(&path);
        } else {
            total_bytes = total_bytes.saturating_add(size);
        }
    }
}

pub struct SessionLog {
    path: PathBuf,
    display_path: String,
    executed_commands: Vec<(String, i32)>,
}

impl SessionLog {
    pub fn start(distro: &str, model: &str, prompt: &str) -> Self {
        let dir = logs_dir();
        let _ = fs::create_dir_all(&dir);
        prune_logs(&dir);

        let now = SystemTime::now();
        let (file_stamp, iso_stamp) = format_utc_timestamp(now);
        let slug = slugify_title(prompt, 16);
        let path = dir.join(format!("{file_stamp}_{slug}.log"));
        let display_path = display_path_tilde(&path);

        let mut log = Self {
            path,
            display_path,
            executed_commands: Vec::new(),
        };
        log.append(&format!("=== kiko session {iso_stamp} ==="));
        log.append(&format!("distro: {distro}"));
        log.append(&format!("model: {model}"));
        log.append(&format!("prompt: {}", prompt.replace('\n', " ")));
        log
    }

    fn append(&mut self, line: &str) {
        if let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            let _ = writeln!(file, "{line}");
        }
    }

    pub fn log_event(&mut self, tag: &str, text: &str) {
        let ts = short_hms(SystemTime::now());
        let clean = text.replace('\r', "").replace('\n', " | ");
        self.append(&format!("[{ts}] {tag}: {clean}"));
    }

    pub fn record_command(&mut self, cmd: &str, exit_code: i32) {
        self.executed_commands.push((cmd.to_string(), exit_code));
        self.log_event("ran", &format!("{cmd} (exit {exit_code})"));
    }

    pub fn display_path(&self) -> &str {
        &self.display_path
    }

    pub fn executed_commands(&self) -> &[(String, i32)] {
        &self.executed_commands
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_utc_timestamps_accurately() {
        let epoch = UNIX_EPOCH;
        assert_eq!(
            format_utc_timestamp(epoch),
            (
                "19700101_000000".to_string(),
                "1970-01-01T00:00:00Z".to_string()
            )
        );
        // 2026-12-22T19:30:45Z
        let t = UNIX_EPOCH + Duration::from_secs(1_797_967_845);
        assert_eq!(
            format_utc_timestamp(t),
            (
                "20261222_193045".to_string(),
                "2026-12-22T19:30:45Z".to_string()
            )
        );
    }

    #[test]
    fn slugifies_titles_safely() {
        assert_eq!(slugify_title("Install Obsidian / Flatpak!", 32), "install-obsidian-flatpak");
        assert_eq!(slugify_title("проверь турбо буст", 32), "session");
        assert_eq!(slugify_title("a b c d e f", 5), "a-b-c");
    }

    #[test]
    fn prune_logs_enforces_count_and_age_caps() {
        let dir = std::env::temp_dir().join(format!(
            "kiko-log-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        for i in 0..(MAX_LOG_FILES + 6) {
            let p = dir.join(format!("2026-12-22_1200{i:02}_test.log"));
            fs::write(&p, "hello\n").unwrap();
        }
        prune_logs(&dir);
        let remaining = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("log"))
            .count();
        assert_eq!(remaining, MAX_LOG_FILES);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_logs_enforces_total_byte_cap() {
        let dir = std::env::temp_dir().join(format!(
            "kiko-log-bytes-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let big = vec![b'x'; 2 * 1024 * 1024]; // 2 MB each -> 3 files = 6 MB > 5 MB cap
        for i in 0..3 {
            let p = dir.join(format!("2026-12-22_12000{i}_big.log"));
            fs::write(&p, &big).unwrap();
        }
        prune_logs(&dir);
        let total: u64 = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter_map(|e| e.metadata().ok().map(|m| m.len()))
            .sum();
        assert!(total <= MAX_LOG_TOTAL_BYTES, "total {total} exceeded cap");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn display_path_tilde_is_component_aware() {
        if let Some(home) = dirs::home_dir() {
            let sibling = PathBuf::from(format!("{}2/foo", home.display()));
            assert!(!display_path_tilde(&sibling).starts_with("~2"));
            let inside = home.join("projects/kiko");
            assert_eq!(display_path_tilde(&inside), "~/projects/kiko");
        }
    }
}
