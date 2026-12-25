//! Pure, UI-independent formatting helpers shared by `agent`, `server`, and `tui`.

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub fn fit_single_line_plain(s: &str, max_cols: usize) -> String {
    if max_cols == 0 {
        return String::new();
    }
    let single = s.replace('\n', " ").replace('\r', "");
    if single.width() <= max_cols {
        return single;
    }
    if max_cols <= 1 {
        return "…".to_string();
    }
    let mut out = String::new();
    let mut used = 0usize;
    for ch in single.chars() {
        let cw = ch.width().unwrap_or(1);
        if used + cw + 1 > max_cols {
            break;
        }
        out.push(ch);
        used += cw;
    }
    out.push('…');
    out
}

/// Strips trailing colons and surrounding whitespace so step labels stay uniform.
pub fn clean_step_label(raw: &str) -> String {
    raw.trim().trim_end_matches(':').trim_end().to_string()
}

/// Strips inline Markdown markers (`**`, `` ` ``) cleanly so plain logs never show raw syntax.
pub fn strip_markdown_plain(raw: &str) -> String {
    raw.replace("**", "").replace('`', "")
}

pub fn compact_fallback_title(query: &str, max_cols: usize) -> String {
    let words: Vec<&str> = query.split_whitespace().take(4).collect();
    let joined = words.join(" ").to_lowercase();
    fit_single_line_plain(&joined, max_cols)
}

/// Parses raw provider/network error strings into `(pill_label, headline, optional_hint)`.
pub fn format_friendly_error(raw: &str) -> (String, String, Option<String>) {
    let clean = strip_markdown_plain(raw).replace('\n', " ");
    let lower = clean.to_lowercase();
    if lower.contains("429") || lower.contains("rate limit") || lower.contains("too many requests") {
        let reason = clean
            .split_once(':')
            .map(|(_, r)| r.trim())
            .filter(|s| !s.is_empty() && s.len() <= 110)
            .unwrap_or("Provider rate limit hit after automatic retries.");
        return (
            "rate limit".to_string(),
            reason.to_string(),
            Some("wait a moment, or switch model in kiko settings".to_string()),
        );
    }
    if lower.contains("401")
        || lower.contains("403")
        || lower.contains("missing api key")
        || lower.contains("unauthorized")
    {
        return (
            "auth error".to_string(),
            "API key rejected or missing.".to_string(),
            Some("update your key in kiko settings".to_string()),
        );
    }
    if lower.contains("failed connecting")
        || lower.contains("timed out")
        || lower.contains("connection refused")
        || lower.contains("dns")
    {
        return (
            "offline".to_string(),
            "Could not reach provider after 4 attempts.".to_string(),
            Some("check your internet or base URL in kiko settings".to_string()),
        );
    }
    if lower.contains("404") || lower.contains("model not found") {
        return (
            "not found".to_string(),
            "Selected model or endpoint was not found.".to_string(),
            Some("pick another model with kiko model".to_string()),
        );
    }
    let short = fit_single_line_plain(&clean, 140);
    (
        "error".to_string(),
        if short.is_empty() {
            "Request failed.".to_string()
        } else {
            short
        },
        Some("try again or check kiko settings".to_string()),
    )
}
