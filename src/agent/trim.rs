use crate::llm::{Message, Role};
use std::collections::{HashSet, VecDeque};

fn cap_line(line: &str, max_chars: usize) -> String {
    if line.chars().count() <= max_chars {
        line.to_string()
    } else {
        format!("{}…", line.chars().take(max_chars.saturating_sub(1)).collect::<String>())
    }
}

const MAX_STORE_ENTRIES: usize = 32;
const MAX_STORE_BYTES: usize = 2_000_000;

#[derive(Debug, Clone)]
pub struct StoredOutput {
    pub id: String,
    pub source: String,
    pub content: String,
    pub line_count: usize,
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
                entry.char_count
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
                .find(|l| l.contains("[full ") && l.contains(" in #"))
                .map(|l| format!("\n{l}"))
                .unwrap_or_default();
            let suffix = format!("\n...[earlier output compacted]{handle_line}");
            let head_budget = old_max_chars.saturating_sub(suffix.chars().count()).max(80);
            let head: String = msg.content.chars().take(head_budget).collect();
            msg.content = format!("{}{suffix}", head.trim_end());
        }
    }
}

/// Structured state preserved verbatim across automatic context compaction.
#[derive(Debug, Default)]
pub struct CompactionContext<'a> {
    pub goal: &'a str,
    pub pinned_rules: Option<&'a str>,
    pub active_todos: &'a [String],
    pub changes: &'a [String],
    pub context_window_tokens: usize,
}

/// Two-stage context compaction scaled from the model's context window:
/// - Stage 1 (>55%): observation masking on old tool results (preserves `#N` handles).
/// - Stage 2 (>72%): structured state checkpoint pinning core rules, todos, and modified files
///   while keeping recent `Assistant(tool_calls)` / `Role::Tool` pairs intact.
pub fn compact_messages_if_needed(
    messages: &mut Vec<Message>,
    ctx: &CompactionContext<'_>,
) -> bool {
    let window_chars = ctx.context_window_tokens.clamp(8_000, 1_000_000) * 4;
    let stage1_threshold = (window_chars * 55) / 100;
    let stage2_threshold = (window_chars * 72) / 100;
    let total_chars: usize = messages.iter().map(|m| m.content.len() + m.tool_calls.len() * 80).sum();
    if total_chars <= stage1_threshold {
        return false;
    }

    compact_old_tool_messages(messages, 6, 480);
    let after_stage1: usize = messages.iter().map(|m| m.content.len() + m.tool_calls.len() * 80).sum();
    if after_stage1 <= stage2_threshold || messages.len() <= 10 {
        return after_stage1 < total_chars;
    }

    let keep_tail = 6usize;
    let mut cut = messages.len().saturating_sub(keep_tail);
    // Never split an Assistant(tool_calls) message from its Role::Tool results.
    while cut > 1 && messages[cut].role == Role::Tool {
        cut -= 1;
    }
    if cut <= 2 {
        return after_stage1 < total_chars;
    }

    let middle = &messages[1..cut];
    let mut notes = Vec::new();
    for m in middle {
        if m.role == Role::Assistant && !m.tool_calls.is_empty() {
            let names: Vec<&str> = m.tool_calls.iter().map(|t| t.name.as_str()).collect();
            notes.push(format!("called: {}", names.join(", ")));
        } else if m.role == Role::User && !m.content.trim().is_empty() {
            notes.push(format!(
                "user: {}",
                crate::agent::format::fit_single_line_plain(m.content.trim(), 100)
            ));
        }
    }
    if notes.len() > 12 {
        let drop_n = notes.len() - 12;
        notes.drain(0..drop_n);
    }

    let mut sections = vec![format!(
        "[Context Checkpoint]\nObjective: {}",
        crate::agent::format::fit_single_line_plain(ctx.goal, 200)
    )];
    if let Some(rules) = ctx.pinned_rules.filter(|s| !s.trim().is_empty()) {
        sections.push(format!("Pinned Rules (keep verbatim):\n{rules}"));
    }
    if !ctx.active_todos.is_empty() {
        sections.push(format!("Active Todo:\n{}", ctx.active_todos.join("\n")));
    }
    let ch_txt = if ctx.changes.is_empty() {
        "none".to_string()
    } else {
        ctx.changes.join(", ")
    };
    sections.push(format!("Files Modified: {ch_txt}"));
    if !notes.is_empty() {
        sections.push(format!("Earlier Steps:\n- {}", notes.join("\n- ")));
    }

    let mut next = Vec::with_capacity(messages.len() - cut + 3);
    next.push(messages[0].clone());
    next.push(Message::assistant(sections.join("\n\n"), Vec::new()));
    if cut < messages.len() && messages[cut].role == Role::Assistant {
        next.push(Message::user("[Resuming from checkpoint]".to_string()));
    }
    next.extend(messages[cut..].iter().cloned());
    *messages = next;
    true
}

fn canonicalize_json(val: &serde_json::Value) -> String {
    match val {
        serde_json::Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let items: Vec<String> = keys
                .into_iter()
                .map(|k| format!("{}:{}", serde_json::to_string(k).unwrap_or_default(), canonicalize_json(&map[k])))
                .collect();
            format!("{{{}}}", items.join(","))
        }
        serde_json::Value::Array(arr) => {
            let items: Vec<String> = arr.iter().map(canonicalize_json).collect();
            format!("[{}]", items.join(","))
        }
        other => other.to_string(),
    }
}

fn is_dcp_dedupable_tool(name: &str) -> bool {
    matches!(
        name,
        "read_file" | "list_dir" | "glob_files" | "grep_search" | "check_system" | "web_search" | "fetch_url" | "memory_read"
    )
}

fn is_dcp_protected_tool(name: &str) -> bool {
    matches!(
        name,
        "update_todo" | "memory_save" | "memory_forget" | "finish" | "ask_user" | "swarm" | "connect_mcp"
    )
}

/// Optional non-destructive Dynamic Context Pruning view built at request time.
/// Never mutates stored session history:
/// 1. Deduplicates identical read-only tool calls (keeps newest output only).
/// 2. Purges bulky payloads from errored tool results older than 4 turns.
pub fn apply_dcp_view(messages: &[Message]) -> Vec<Message> {
    let mut out = messages.to_vec();
    let mut call_sig_by_id: std::collections::HashMap<String, (String, String)> =
        std::collections::HashMap::new();
    let mut last_idx_by_sig: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();

    for (idx, m) in out.iter().enumerate() {
        if m.role == Role::Assistant {
            for tc in &m.tool_calls {
                if is_dcp_dedupable_tool(&tc.name) {
                    let sig = format!("{}:{}", tc.name, canonicalize_json(&tc.arguments));
                    call_sig_by_id.insert(tc.id.clone(), (tc.name.clone(), sig));
                }
            }
        } else if m.role == Role::Tool {
            if let Some(tid) = &m.tool_call_id {
                if let Some((_name, sig)) = call_sig_by_id.get(tid) {
                    last_idx_by_sig.insert(sig.clone(), idx);
                }
            }
        }
    }

    let tool_positions: Vec<usize> = out
        .iter()
        .enumerate()
        .filter_map(|(i, m)| (m.role == Role::Tool).then_some(i))
        .collect();
    let stale_cutoff = tool_positions.len().saturating_sub(4);

    for (pos_rank, &idx) in tool_positions.iter().enumerate() {
        let name = out[idx].tool_name.clone().unwrap_or_default();
        if is_dcp_protected_tool(&name) {
            continue;
        }
        // Strategy 1: deduplicate identical idempotent tool calls.
        if let Some(tid) = out[idx].tool_call_id.clone() {
            if let Some((tname, sig)) = call_sig_by_id.get(&tid) {
                if let Some(&latest_idx) = last_idx_by_sig.get(sig) {
                    if idx < latest_idx && out[idx].content.len() > 80 {
                        out[idx].content = format!(
                            "[DCP: duplicate {tname} output pruned; see newer call result]"
                        );
                        continue;
                    }
                }
            }
        }
        // Strategy 2: purge bulky stdout/tracebacks from old errored tool results.
        if pos_rank < stale_cutoff && out[idx].content.chars().count() > 360 {
            let txt = &out[idx].content;
            let is_err = txt.starts_with("Error:")
                || (txt.contains("exit_code: ") && !txt.contains("exit_code: 0\n"))
                || (txt.contains("exit ") && !txt.contains("exit 0"))
                || txt.contains("FAILED")
                || txt.contains("error[E");
            if is_err {
                let handle_line = txt
                    .lines()
                    .rev()
                    .find(|l| l.contains("[full ") && l.contains(" in #"))
                    .map(|l| format!("\n{l}"))
                    .unwrap_or_default();
                let summary: Vec<&str> = txt
                    .lines()
                    .filter(|l| !l.trim().is_empty())
                    .take(2)
                    .collect();
                out[idx].content = format!(
                    "[DCP: stale error payload pruned]\n{}{handle_line}",
                    summary.join("\n")
                );
            }
        }
    }
    out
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
        let big = "x".repeat(3_500);
        let mut msgs = vec![Message::user("hi")];
        for i in 0..8 {
            msgs.push(Message::tool_result(format!("c{i}"), "check_system", big.clone()));
        }
        assert!(!compact_messages_if_needed(
            &mut msgs,
            &CompactionContext {
                goal: "test",
                pinned_rules: None,
                active_todos: &[],
                changes: &[],
                context_window_tokens: 40_000,
            },
        ));
        assert_eq!(msgs[1].content.len(), 3_500);
        assert!(compact_messages_if_needed(
            &mut msgs,
            &CompactionContext {
                goal: "test",
                pinned_rules: None,
                active_todos: &[],
                changes: &[],
                context_window_tokens: 8_000,
            },
        ));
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
    fn compact_old_tool_messages_keeps_recent_turns_and_pairs_intact() {
        let mut msgs = vec![Message::user("start")];
        for i in 0..8 {
            msgs.push(Message::tool_result(format!("c{i}"), "check_system", "z".repeat(700)));
        }
        compact_old_tool_messages(&mut msgs, 2, 200);
        assert_eq!(msgs[msgs.len() - 1].content.len(), 700);
        assert_eq!(msgs[msgs.len() - 2].content.len(), 700);
        assert!(msgs[1].content.contains("[earlier output compacted]"));

        // Build a large history triggering Stage 2 structured checkpoint even after Stage 1 masking.
        let mut big = vec![Message::user("fix audio")];
        for i in 0..48 {
            big.push(Message::assistant(
                "",
                vec![crate::llm::ToolCall {
                    id: format!("t{i}"),
                    name: "read_file".into(),
                    arguments: serde_json::json!({"path": format!("src/f{i}.rs")}),
                    thought_signature: None,
                }],
            ));
            big.push(Message::tool_result(format!("t{i}"), "read_file", "x".repeat(2500)));
        }
        let ctx = CompactionContext {
            goal: "fix audio",
            pinned_rules: Some("- [packages] Always prefer Flatpak user installs"),
            active_todos: &["● 1. Inspect pipewire".to_string()],
            changes: &["edited src/audio.rs".to_string()],
            context_window_tokens: 8_000,
        };
        assert!(compact_messages_if_needed(&mut big, &ctx));
        assert!(big[1].content.contains("Pinned Rules"));
        assert!(big[1].content.contains("Flatpak user installs"));
        assert!(big[1].content.contains("Inspect pipewire"));
        assert_ne!(big[2].role, Role::Tool);
    }

    #[test]
    fn dcp_deduplicates_reads_and_purges_stale_errors_without_mutating_source() {
        let make_tc = |id: &str, name: &str, args: serde_json::Value| crate::llm::ToolCall {
            id: id.into(),
            name: name.into(),
            arguments: args,
            thought_signature: None,
        };
        let msgs = vec![
            Message::user("debug"),
            Message::assistant("", vec![make_tc("1", "read_file", serde_json::json!({"b": 2, "a": 1}))]),
            Message::tool_result("1", "read_file", "old content ".repeat(20)),
            Message::assistant("", vec![make_tc("2", "check_system", serde_json::json!({"command": "cargo test"}))]),
            Message::tool_result("2", "check_system", format!("Error: boom\n{}\n[full output in #1]", "trace\n".repeat(120))),
            Message::assistant("", vec![make_tc("3", "update_todo", serde_json::json!({"items": []}))]),
            Message::tool_result("3", "update_todo", "Error: keep protected ".repeat(30)),
            Message::assistant("", vec![make_tc("4", "read_file", serde_json::json!({"a": 1, "b": 2}))]),
            Message::tool_result("4", "read_file", "latest content ".repeat(20)),
            Message::assistant("", vec![make_tc("5", "check_system", serde_json::json!({"command": "a"}))]),
            Message::tool_result("5", "check_system", "ok"),
            Message::assistant("", vec![make_tc("6", "check_system", serde_json::json!({"command": "b"}))]),
            Message::tool_result("6", "check_system", "ok"),
            Message::assistant("", vec![make_tc("7", "check_system", serde_json::json!({"command": "c"}))]),
            Message::tool_result("7", "check_system", "ok"),
        ];
        let view = apply_dcp_view(&msgs);
        assert!(view[2].content.contains("[DCP: duplicate read_file"));
        assert!(msgs[2].content.contains("old content"));
        assert!(view[4].content.contains("[DCP: stale error payload pruned]"));
        assert!(view[4].content.contains("[full output in #1]"));
        assert!(view[6].content.contains("keep protected"));
        assert!(view[8].content.contains("latest content"));
    }

    #[test]
    fn dcp_protects_memory_save_and_forget() {
        assert!(is_dcp_protected_tool("memory_save"));
        assert!(is_dcp_protected_tool("memory_forget"));
    }
}
