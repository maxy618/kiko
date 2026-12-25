use crate::llm::{Message, Role};
use std::collections::{HashSet, VecDeque};

const MAX_STORE_ENTRIES: usize = 32;
const MAX_STORE_BYTES: usize = 2_000_000;

#[derive(Debug, Clone)]
pub struct StoredOutput {
    pub id: String,
    pub source: String,
    pub content: String,
    pub line_count: usize,
    #[allow(dead_code)]
    pub char_count: usize,
}

/// Pure-Rust in-session RAM buffer storing full large tool outputs under `#1`, `#2`, ...
/// so the model can search details on demand without re-running commands or re-fetching URLs.
#[derive(Debug, Default)]
pub struct OutputStore {
    next_id: usize,
    entries: VecDeque<StoredOutput>,
    total_bytes: usize,
}

impl OutputStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn store(&mut self, source: &str, raw: String) -> String {
        self.next_id += 1;
        let id = format!("#{}", self.next_id);
        let bytes = raw.len();
        let line_count = raw.lines().count().max(1);
        let char_count = raw.chars().count();
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.entries.push_back(StoredOutput {
            id: id.clone(),
            source: source.to_string(),
            content: raw,
            line_count,
            char_count,
        });
        while self.entries.len() > MAX_STORE_ENTRIES || (self.total_bytes > MAX_STORE_BYTES && self.entries.len() > 1) {
            if let Some(old) = self.entries.pop_front() {
                self.total_bytes = self.total_bytes.saturating_sub(old.content.len());
            }
        }
        id
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub fn get(&self, id: &str) -> Option<&StoredOutput> {
        let normalized = normalize_handle(id);
        self.entries.iter().find(|e| e.id == normalized)
    }

    pub fn query(&self, id: &str, query: &str, max_chars: usize) -> Result<String, String> {
        let normalized = normalize_handle(id);
        let Some(entry) = self.entries.iter().find(|e| e.id == normalized) else {
            let avail: Vec<&str> = self.entries.iter().map(|e| e.id.as_str()).collect();
            return Err(format!(
                "Output handle `{normalized}` not found. Available: {}",
                if avail.is_empty() {
                    "(none)".to_string()
                } else {
                    avail.join(", ")
                }
            ));
        };

        let q = query.trim();
        let lines: Vec<&str> = entry.content.lines().collect();
        if lines.is_empty() {
            return Ok(format!("[{normalized} is empty]"));
        }

        // Direct slice & analysis directives: stats, regex:<pat>, lines:A-B, head:N, tail:N
        let q_lower = q.to_ascii_lowercase();
        if q_lower == "stats" {
            let bytes = entry.content.len();
            return Ok(format!(
                "[{normalized} stats] source={} lines={} chars={} bytes={bytes}",
                entry.source,
                lines.len(),
                entry.content.chars().count()
            ));
        }
        if let Some(pat) = q.strip_prefix("regex:").or_else(|| q.strip_prefix("REGEX:")) {
            let re = regex::Regex::new(pat.trim())
                .map_err(|e| format!("Invalid regex `{pat}`: {e}"))?;
            let mut hits = Vec::new();
            for (li, line) in lines.iter().enumerate() {
                if re.is_match(line) {
                    hits.push(format!("{}: {}", li + 1, cap_line(line, 200)));
                    if hits.len() >= 80 {
                        break;
                    }
                }
            }
            if hits.is_empty() {
                return Ok(format!("[{normalized} regex `{}`: 0 matches]", pat.trim()));
            }
            let joined = hits.join("\n");
            let truncated = if joined.chars().count() > max_chars {
                format!("{}...", joined.chars().take(max_chars.saturating_sub(3)).collect::<String>())
            } else {
                joined
            };
            return Ok(format!("[{normalized} regex `{}` ({} hits)]\n{truncated}", pat.trim(), hits.len()));
        }
        if let Some(rest) = q_lower.strip_prefix("lines:") {
            if let Some((a, b)) = rest.split_once('-') {
                if let (Ok(start), Ok(end)) = (a.trim().parse::<usize>(), b.trim().parse::<usize>()) {
                    let s = start.saturating_sub(1).min(lines.len().saturating_sub(1));
                    let e = end.max(start).min(lines.len());
                    return Ok(format_line_slice(normalized.as_str(), &entry.source, &lines, s, e, max_chars));
                }
            }
        }
        if let Some(rest) = q_lower.strip_prefix("head:") {
            if let Ok(n) = rest.trim().parse::<usize>() {
                let e = n.max(1).min(lines.len());
                return Ok(format_line_slice(normalized.as_str(), &entry.source, &lines, 0, e, max_chars));
            }
        }
        if let Some(rest) = q_lower.strip_prefix("tail:") {
            if let Ok(n) = rest.trim().parse::<usize>() {
                let take = n.max(1).min(lines.len());
                let s = lines.len() - take;
                return Ok(format_line_slice(normalized.as_str(), &entry.source, &lines, s, lines.len(), max_chars));
            }
        }

        if q.is_empty() || q == "*" {
            let e = lines.len().min(40);
            return Ok(format_line_slice(normalized.as_str(), &entry.source, &lines, 0, e, max_chars));
        }

        // Chunked BM25-like keyword scoring over 12-line overlapping windows (step 6)
        let keywords = extract_keywords(q);
        let q_tokens: Vec<String> = if keywords.is_empty() {
            vec![q_lower.clone()]
        } else {
            keywords
        };

        let chunk_size = 12usize;
        let step = 6usize;
        let mut chunks: Vec<(usize, usize, String, f64)> = Vec::new();
        let mut start = 0usize;
        while start < lines.len() {
            let end = (start + chunk_size).min(lines.len());
            let body = lines[start..end].join("\n");
            let lower = body.to_ascii_lowercase();
            let mut score = 0.0f64;
            if lower.contains(&q_lower) && q_lower.len() >= 3 {
                score += 10.0;
            }
            for kw in &q_tokens {
                let hits = lower.matches(kw.as_str()).count();
                if hits > 0 {
                    // Sublinear TF saturation (BM25-inspired)
                    let tf = (hits as f64) / (hits as f64 + 1.2);
                    score += 4.5 * tf + 1.5;
                }
            }
            for diag in DIAGNOSTIC_TERMS {
                if lower.contains(diag) {
                    score += 0.3;
                }
            }
            if score >= 1.5 {
                chunks.push((start, end, body, score));
            }
            if end == lines.len() {
                break;
            }
            start += step;
        }

        if chunks.is_empty() {
            // Fall back to line-level substring scan for short tokens/symbols
            let mut matched = Vec::new();
            for (idx, line) in lines.iter().enumerate() {
                if line.to_ascii_lowercase().contains(&q_lower) {
                    matched.push(format!("{}: {}", idx + 1, cap_line(line, 240)));
                    if matched.len() >= 25 {
                        break;
                    }
                }
            }
            if matched.is_empty() {
                return Ok(format!(
                    "[{normalized} ({} lines, {}): no match for `{q}`. Try `head:40`, `tail:40`, `lines:1-60`, or broader keywords.]",
                    entry.line_count, entry.source
                ));
            }
            let joined = matched.join("\n");
            return Ok(format!(
                "[{normalized} matches for `{q}` ({} lines)]:\n{}",
                entry.line_count,
                joined.chars().take(max_chars).collect::<String>()
            ));
        }

        chunks.sort_by(|a, b| b.3.partial_cmp(&a.3).unwrap_or(std::cmp::Ordering::Equal));
        let mut selected: Vec<(usize, usize)> = Vec::new();
        let mut used = 0usize;
        let budget = max_chars.saturating_sub(120);
        for (s, e, body, _) in chunks {
            // Skip heavily overlapping chunk if already covered
            if selected.iter().any(|&(ps, pe)| s < pe && e > ps && (pe.min(e) - ps.max(s)) > (e - s) / 2) {
                continue;
            }
            let cost = body.chars().count() + 28;
            if !selected.is_empty() && used + cost > budget {
                continue;
            }
            selected.push((s, e));
            used += cost;
            if used >= budget || selected.len() >= 4 {
                break;
            }
        }
        selected.sort_by_key(|&(s, _)| s);

        let mut out = format!("[{normalized} ({} / {} lines) query=`{q}`]\n", entry.source, entry.line_count);
        for (i, (s, e)) in selected.iter().enumerate() {
            if i > 0 {
                out.push_str("\n---\n");
            }
            out.push_str(&format!("lines {}-{e}:\n", s + 1));
            for (offset, line) in lines[*s..*e].iter().enumerate() {
                let row = format!("{}: {}\n", s + offset + 1, cap_line(line, 260));
                if out.chars().count() + row.chars().count() > max_chars {
                    out.push_str("...[truncated]\n");
                    return Ok(out);
                }
                out.push_str(&row);
            }
        }
        Ok(out)
    }
}

fn normalize_handle(id: &str) -> String {
    let t = id.trim();
    if t.starts_with('#') {
        t.to_string()
    } else {
        format!("#{t}")
    }
}

fn format_line_slice(
    id: &str,
    source: &str,
    lines: &[&str],
    start: usize,
    end: usize,
    max_chars: usize,
) -> String {
    let mut out = format!("[{id} ({source}) lines {}-{end} of {}]\n", start + 1, lines.len());
    for (offset, line) in lines[start..end].iter().enumerate() {
        let row = format!("{}: {}\n", start + offset + 1, cap_line(line, 260));
        if out.chars().count() + row.chars().count() > max_chars {
            out.push_str("...[truncated]\n");
            break;
        }
        out.push_str(&row);
    }
    out
}

/// Trims shell output and stores the full raw text in `OutputStore` when trimmed.
pub fn trim_and_store_shell(
    store: &mut OutputStore,
    source: &str,
    raw: &str,
    query_context: &str,
    max_chars: usize,
) -> String {
    let orig_chars = raw.chars().count();
    if orig_chars <= max_chars {
        return raw.to_string();
    }
    let handle = store.store(source, raw.to_string());
    let orig_lines = raw.lines().count();
    let trimmed = trim_shell_output(raw, query_context, max_chars.saturating_sub(110));
    format!("{trimmed}\n[full output in {handle} ({orig_chars} chars / {orig_lines} lines) — call query_output(id=\"{handle}\", query=\"...\")]")
}

/// Trims web page text and stores the full raw text in `OutputStore` when trimmed.
pub fn trim_and_store_web(
    store: &mut OutputStore,
    source: &str,
    raw: &str,
    query_context: &str,
    max_chars: usize,
) -> String {
    let orig_chars = raw.chars().count();
    if orig_chars <= max_chars {
        return raw.to_string();
    }
    let handle = store.store(source, raw.to_string());
    let trimmed = trim_web_text(raw, query_context, max_chars.saturating_sub(110));
    format!("{trimmed}\n[full page in {handle} ({orig_chars} chars) — call query_output(id=\"{handle}\", query=\"...\")]")
}

/// Threshold-based compaction: leaves conversation prefix byte-identical until total chars
/// exceed `total_char_threshold`, keeping provider KV prompt caches warm across normal turns.
#[allow(dead_code)]
pub fn compact_old_tool_messages_if_needed(
    messages: &mut [Message],
    total_char_threshold: usize,
    keep_recent: usize,
    old_max_chars: usize,
) -> bool {
    let total_chars: usize = messages
        .iter()
        .map(|m| m.content.chars().count() + m.tool_calls.len() * 120)
        .sum();
    if total_chars <= total_char_threshold {
        return false;
    }
    compact_old_tool_messages(messages, keep_recent, old_max_chars);
    true
}

const STOPWORDS: &[&str] = &[
    "the", "and", "for", "with", "that", "this", "from", "are", "was", "were", "have", "has",
    "had", "not", "but", "you", "your", "into", "onto", "only", "can", "will", "just", "should",
    "would", "could", "check", "please", "show", "using", "about", "what", "which", "when",
    "where", "how", "why", "all", "any", "some", "out", "tmp", "file", "files", "make", "create",
    "want", "need", "my", "me", "it", "is", "in", "on", "to", "of", "at", "by", "or", "if",
];

const DIAGNOSTIC_TERMS: &[&str] = &[
    "error",
    "fail",
    "failed",
    "warn",
    "warning",
    "denied",
    "missing",
    "not found",
    "active",
    "inactive",
    "enabled",
    "disabled",
    "status",
    "driver",
    "version",
    "path",
    "unit",
    "turbo",
    "boost",
    "battery",
    "charge",
    "threshold",
    "governor",
];

const CMD_MARKERS: &[&str] = &[
    "sudo ",
    "systemctl ",
    "/etc/",
    "/sys/",
    "dnf ",
    "pacman ",
    "apt ",
    "flatpak ",
    "--",
    "=",
];

pub fn extract_keywords(context: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in context.split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-') {
        let tok = raw.trim_matches(|c| c == '_' || c == '-').to_ascii_lowercase();
        if tok.len() < 3 || STOPWORDS.contains(&tok.as_str()) {
            continue;
        }
        if seen.insert(tok.clone()) {
            out.push(tok);
        }
    }
    out
}

/// Trims large shell outputs by collapsing consecutive duplicates and keeping
/// head + tail + highest-scoring keyword/diagnostic lines (with ±1 context).
pub fn trim_shell_output(raw: &str, query_context: &str, max_chars: usize) -> String {
    let orig_chars = raw.chars().count();
    if orig_chars <= max_chars || max_chars < 160 {
        return raw.to_string();
    }

    let raw_lines: Vec<&str> = raw.lines().collect();
    let orig_lines = raw_lines.len();

    // Collapse consecutive duplicate lines
    let mut collapsed: Vec<String> = Vec::with_capacity(raw_lines.len());
    let mut i = 0;
    while i < raw_lines.len() {
        let line = raw_lines[i];
        let mut count = 1usize;
        while i + count < raw_lines.len() && raw_lines[i + count] == line {
            count += 1;
        }
        if count > 1 {
            collapsed.push(format!("{line} (×{count})"));
        } else {
            collapsed.push(line.to_string());
        }
        i += count;
    }

    let collapsed_joined = collapsed.join("\n");
    if collapsed_joined.chars().count() <= max_chars {
        return collapsed_joined;
    }

    let n = collapsed.len();
    let head_end = n.min(if collapsed.first().is_some_and(|l| l.starts_with("exit_code:")) {
        6
    } else {
        5
    });
    let tail_start = n.saturating_sub(6).max(head_end);

    let mut keep = vec![false; n];
    for idx in 0..head_end {
        keep[idx] = true;
    }
    for idx in tail_start..n {
        keep[idx] = true;
    }

    let keywords = extract_keywords(query_context);
    let mut scored: Vec<(usize, usize)> = Vec::new();
    for (idx, line) in collapsed.iter().enumerate().take(tail_start).skip(head_end) {
        let lower = line.to_ascii_lowercase();
        let mut score = 0usize;
        for kw in &keywords {
            if lower.contains(kw.as_str()) {
                score += 4;
            }
        }
        for term in DIAGNOSTIC_TERMS {
            if lower.contains(term) {
                score += 2;
            }
        }
        if score > 0 {
            let norm = 1 + (line.len() / 160);
            scored.push((idx, (score * 10) / norm));
        }
    }
    scored.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let budget = max_chars.saturating_sub(95);
    let mut approx_used: usize = collapsed
        .iter()
        .enumerate()
        .filter(|(idx, _)| keep[*idx])
        .map(|(_, l)| l.chars().count().min(280) + 1)
        .sum();

    for (idx, _score) in scored {
        if approx_used >= budget {
            break;
        }
        for nb in idx.saturating_sub(1)..=(idx + 1).min(n - 1) {
            if !keep[nb] {
                let cost = collapsed[nb].chars().count().min(280) + 1;
                if approx_used + cost <= budget {
                    keep[nb] = true;
                    approx_used += cost;
                }
            }
        }
    }

    let mut out = String::with_capacity(max_chars);
    let mut omitted = 0usize;
    for (idx, line) in collapsed.iter().enumerate() {
        if keep[idx] {
            if omitted > 0 {
                let gap = format!("... ({omitted} lines omitted) ...\n");
                if out.chars().count() + gap.chars().count() < budget + 35 {
                    out.push_str(&gap);
                }
                omitted = 0;
            }
            let capped = cap_line(line, 280);
            if out.chars().count() + capped.chars().count() + 1 > budget + 35 && idx >= head_end {
                omitted += 1;
                continue;
            }
            out.push_str(&capped);
            out.push('\n');
        } else {
            omitted += 1;
        }
    }
    if omitted > 0 {
        out.push_str(&format!("... ({omitted} lines omitted) ...\n"));
    }

    out.push_str(&format!(
        "[trimmed from {orig_chars} chars / {orig_lines} lines — narrow with grep/head if needed]"
    ));
    out
}

/// Extracts intro + top keyword/command-dense sections from long web pages.
pub fn trim_web_text(raw: &str, query_context: &str, max_chars: usize) -> String {
    let orig_chars = raw.chars().count();
    if orig_chars <= max_chars || max_chars < 160 {
        return raw.to_string();
    }

    let chunks = split_chunks(raw, 300);
    if chunks.is_empty() {
        return raw.chars().take(max_chars).collect();
    }

    let keywords = extract_keywords(query_context);
    let mut scored: Vec<(usize, usize)> = Vec::new();
    for (idx, chunk) in chunks.iter().enumerate().skip(1) {
        let lower = chunk.to_ascii_lowercase();
        let mut score = 0usize;
        for kw in &keywords {
            if lower.contains(kw.as_str()) {
                score += 4;
            }
        }
        for marker in CMD_MARKERS {
            if lower.contains(marker) {
                score += 2;
            }
        }
        if score > 0 {
            scored.push((idx, score));
        }
    }
    scored.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let budget = max_chars.saturating_sub(70);
    let mut selected: Vec<usize> = vec![0];
    let mut used = chunks[0].chars().count();

    for (idx, _score) in scored {
        let cost = chunks[idx].chars().count() + 6;
        if used + cost <= budget {
            selected.push(idx);
            used += cost;
        }
    }
    selected.sort_unstable();

    let mut out = String::with_capacity(max_chars);
    let mut prev = None;
    for idx in selected {
        if let Some(p) = prev {
            if idx > p + 1 {
                out.push_str("\n...\n");
            } else {
                out.push('\n');
            }
        }
        out.push_str(&chunks[idx]);
        prev = Some(idx);
    }

    out.push_str(&format!("\n[extracted relevant sections from {orig_chars} chars]"));
    out
}

/// Truncates formatted search results cleanly on a result block boundary.
pub fn trim_search_results(raw: &str, max_chars: usize) -> String {
    let orig_chars = raw.chars().count();
    if orig_chars <= max_chars || max_chars < 100 {
        return raw.to_string();
    }
    let budget = max_chars.saturating_sub(45);
    let prefix: String = raw.chars().take(budget).collect();
    let cut = prefix
        .rfind("\n\n")
        .filter(|&p| p >= budget / 2)
        .unwrap_or(prefix.len());
    let head = prefix[..cut].trim_end();
    format!("{head}\n[trimmed from {orig_chars} chars]")
}

/// Compacts older `Role::Tool` messages while preserving the most recent `keep_recent` verbatim.
/// Always preserves any trailing `[full output in #N ...]` handle so `query_output` stays usable.
pub fn compact_old_tool_messages(
    messages: &mut [Message],
    keep_recent: usize,
    old_max_chars: usize,
) {
    let tool_indices: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, m)| m.role == Role::Tool)
        .map(|(i, _)| i)
        .collect();
    if tool_indices.len() <= keep_recent {
        return;
    }
    let cutoff = tool_indices.len() - keep_recent;
    for &idx in &tool_indices[..cutoff] {
        let msg = &mut messages[idx];
        if msg.content.chars().count() > old_max_chars {
            let handle_line = msg
                .content
                .lines()
                .rev()
                .find(|l| l.contains("[full output in #") || l.contains("[full dossier in #"))
                .map(|l| format!("\n{l}"))
                .unwrap_or_default();
            let suffix = format!("\n...[earlier output compacted]{handle_line}");
            let head_budget = old_max_chars.saturating_sub(suffix.chars().count()).max(80);
            let head: String = msg.content.chars().take(head_budget).collect();
            msg.content = format!("{}{suffix}", head.trim_end());
        }
    }
}

/// Scales context compaction threshold dynamically from the model's real context window.
/// Condenses older tool outputs into structured checkpoints when over budget while keeping
/// the last 6 messages and `#N` output handles intact.
pub fn compact_messages_if_needed(
    messages: &mut Vec<Message>,
    goal: &str,
    changes: &[String],
    context_window_tokens: usize,
) -> bool {
    let budget_chars = (context_window_tokens.clamp(8_000, 1_000_000) * 4) / 2; // ~50% of window for history
    let total_chars: usize = messages.iter().map(|m| m.content.len()).sum();
    if total_chars <= budget_chars {
        return false;
    }
    compact_old_tool_messages(messages, 6, 480);
    let after_tool_chars: usize = messages.iter().map(|m| m.content.len()).sum();
    if after_tool_chars <= budget_chars || messages.len() <= 10 {
        return after_tool_chars < total_chars;
    }
    let keep_tail = 6usize;
    let cut = messages.len().saturating_sub(keep_tail);
    let middle = &messages[1..cut];
    let mut notes = Vec::new();
    for m in middle {
        if m.role == Role::Assistant && !m.tool_calls.is_empty() {
            let names: Vec<&str> = m.tool_calls.iter().map(|t| t.name.as_str()).collect();
            notes.push(format!("called: {}", names.join(", ")));
        } else if m.role == Role::User && !m.content.trim().is_empty() {
            notes.push(format!("user: {}", cap_line(m.content.trim(), 100)));
        }
    }
    notes.truncate(12);
    let ch_txt = if changes.is_empty() {
        "none".to_string()
    } else {
        changes.join(", ")
    };
    let summary = format!(
        "[Compacted Context Checkpoint]\nGoal: {}\nChanges so far: {ch_txt}\nEarlier steps:\n- {}",
        cap_line(goal, 180),
        notes.join("\n- ")
    );
    let mut next = Vec::with_capacity(keep_tail + 2);
    next.push(messages[0].clone());
    next.push(Message::assistant(summary, Vec::new()));
    next.extend(messages[cut..].iter().cloned());
    *messages = next;
    true
}

fn split_chunks(text: &str, target: usize) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut cur = String::new();
    for word in text.split_whitespace() {
        if !cur.is_empty() && cur.chars().count() + 1 + word.chars().count() > target {
            if cur.ends_with('.') || cur.ends_with(':') || cur.chars().count() >= target {
                chunks.push(std::mem::take(&mut cur));
            }
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(word);
        if cur.chars().count() >= target + 40 {
            chunks.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        chunks.push(cur);
    }
    chunks
}

fn cap_line(line: &str, max_chars: usize) -> String {
    if line.chars().count() <= max_chars {
        line.to_string()
    } else {
        let mut s: String = line.chars().take(max_chars.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trims_huge_shell_output_preserving_relevant_lines_and_deduping() {
        let mut lines = vec!["exit_code: 0".to_string(), "stdout:".to_string()];
        for i in 0..80 {
            lines.push(format!("unrelated noise line number {i:03}"));
        }
        lines.push("same filler".to_string());
        lines.push("same filler".to_string());
        lines.push("same filler".to_string());
        lines.push("battery charge_control_end_threshold = 80".to_string());
        for i in 80..180 {
            lines.push(format!("more boring log entry {i:03}"));
        }
        lines.push("final line ok".to_string());
        let raw = lines.join("\n");

        let trimmed = trim_shell_output(&raw, "limit battery charge threshold", 900);
        assert!(trimmed.chars().count() <= 1020);
        assert!(trimmed.contains("exit_code: 0"));
        assert!(trimmed.contains("same filler (×3)"));
        assert!(trimmed.contains("charge_control_end_threshold = 80"));
        assert!(trimmed.contains("final line ok"));
        assert!(trimmed.contains("lines omitted"));
        assert!(trimmed.contains("[trimmed from"));
    }

    #[test]
    fn extracts_relevant_web_chunks_by_keywords() {
        let intro = "Welcome to the Linux wiki overview page covering many hardware and power topics.";
        let filler = "History of unrelated desktop themes and window decorations from decades ago. ".repeat(35);
        let gold = "To limit battery charge threshold persistently on Fedora, write a systemd oneshot service that executes echo 80 > /sys/class/power_supply/BAT0/charge_control_end_threshold using sudo systemctl enable.";
        let raw = format!("{intro} {filler} {gold} {filler}");

        let extracted = trim_web_text(&raw, "fedora systemd battery charge threshold", 900);
        assert!(extracted.chars().count() <= 960);
        assert!(extracted.contains("Welcome to the Linux wiki"));
        assert!(extracted.contains("charge_control_end_threshold"));
        assert!(extracted.contains("[extracted relevant sections"));
    }

    #[test]
    fn compacts_only_older_tool_messages() {
        let big = "x".repeat(800);
        let mut msgs = vec![
            Message::user("hi"),
            Message::tool_result("c1", "check_system", big.clone()),
            Message::tool_result("c2", "check_system", big.clone()),
            Message::tool_result("c3", "check_system", big.clone()),
        ];
        compact_old_tool_messages(&mut msgs, 2, 450);
        assert!(msgs[1].content.contains("[earlier output compacted]"));
        assert!(msgs[1].content.chars().count() <= 450);
        assert_eq!(msgs[2].content.len(), 800);
        assert_eq!(msgs[3].content.len(), 800);
    }

    #[test]
    fn threshold_compaction_preserves_prefix_until_limit() {
        let big = "x".repeat(800);
        let mut msgs = vec![
            Message::user("hi"),
            Message::tool_result("c1", "check_system", big.clone()),
            Message::tool_result("c2", "check_system", big.clone()),
            Message::tool_result("c3", "check_system", big.clone()),
        ];
        assert!(!compact_old_tool_messages_if_needed(&mut msgs, 10_000, 2, 450));
        assert_eq!(msgs[1].content.len(), 800);
        assert!(compact_old_tool_messages_if_needed(&mut msgs, 2_000, 2, 450));
        assert!(msgs[1].content.contains("[earlier output compacted]"));
    }

    #[test]
    fn output_store_indexes_queries_slices_and_evicts() {
        let mut store = OutputStore::new();
        let mut lines = Vec::new();
        for i in 1..=80 {
            if i == 42 {
                lines.push("ERROR: failed to mount /dev/nvme0n1p2 invalid superblock".to_string());
            } else {
                lines.push(format!("systemd info message line {i:03}"));
            }
        }
        let raw = lines.join("\n");
        let id = store.store("journalctl", raw);
        assert_eq!(id, "#1");

        let hit = store.query("#1", "superblock nvme", 1500).unwrap();
        assert!(hit.contains("42:"));
        assert!(hit.contains("invalid superblock"));

        let slice = store.query("1", "lines:10-15", 1000).unwrap();
        assert!(slice.contains("10: systemd info message line 010"));
        assert!(slice.contains("15: systemd info message line 015"));

        let tail = store.query("#1", "tail:5", 1000).unwrap();
        assert!(tail.contains("80: systemd info message line 080"));

        for i in 0..40 {
            store.store(&format!("src_{i}"), format!("payload {i}"));
        }
        assert!(store.len() <= MAX_STORE_ENTRIES);
        assert!(store.get("#1").is_none());
    }

    #[test]
    fn output_store_handles_utf8_missing_id_and_clamped_ranges() {
        let mut store = OutputStore::new();
        assert!(store.query("#999", "foo", 500).is_err());

        let id = store.store("dmesg", "Ошибка видеодрайвера nvidia\nвторая строка\nтретья строка 🚀\n".to_string());
        let hit = store.query(&id, "видеодрайвера", 500).unwrap();
        assert!(hit.contains("nvidia"));

        let head = store.query(&id, "head:2", 500).unwrap();
        assert!(head.contains("1: Ошибка"));
        assert!(head.contains("2: вторая"));

        let huge_range = store.query(&id, "lines:1-999", 500).unwrap();
        assert!(huge_range.contains("третья строка"));

        let empty_id = store.store("empty", String::new());
        let empty_res = store.query(&empty_id, "tail:10", 500).unwrap();
        assert!(!empty_res.is_empty());

        let zero_range = store.query(&id, "lines:50-10", 500).unwrap();
        assert!(!zero_range.is_empty());
    }

    #[test]
    fn compact_old_tool_messages_keeps_recent_turns_intact() {
        let mut msgs = vec![Message::user("start")];
        for i in 0..8 {
            msgs.push(Message::tool_result(format!("c{i}"), "check_system", "z".repeat(700)));
        }
        assert!(compact_old_tool_messages_if_needed(&mut msgs, 2000, 2, 200));
        // Last 2 tool results stay full length!
        assert_eq!(msgs[msgs.len() - 1].content.len(), 700);
        assert_eq!(msgs[msgs.len() - 2].content.len(), 700);
        assert!(msgs[1].content.contains("[earlier output compacted]"));
    }
}
