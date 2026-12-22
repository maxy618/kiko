use crate::llm::{Message, Role};
use std::collections::HashSet;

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
    let suffix = "\n...[earlier output compacted]";
    let head_budget = old_max_chars.saturating_sub(suffix.chars().count());
    for &idx in &tool_indices[..cutoff] {
        let msg = &mut messages[idx];
        if msg.content.chars().count() > old_max_chars {
            let head: String = msg.content.chars().take(head_budget).collect();
            msg.content = format!("{}{suffix}", head.trim_end());
        }
    }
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
}
