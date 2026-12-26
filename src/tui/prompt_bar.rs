use super::{UiError, UiResult, ALT_SCREEN_ACTIVE, RAW_MODE_ACTIVE};
use crate::config::{
    cycle_effort_in, cyrillic_to_latin_qwerty, hotkey_badge, matches_hotkey, AgentProfile,
    ApprovalMode, AssistantDepth, CoderSubMode, Config, ProviderKind, ReasoningEffort, UiTheme,
    VoiceConfig,
};
use crate::llm::models::{fallback_effort_spec, fetch_model_effort_spec};
use crate::plugins::PluginRegistry;
use crate::voice::{
    active_engine_path, ensure_voice_ready, is_voice_ready, render_waveform_ansi, transcribe_wav,
    AudioRecorder, DownloadProgress,
};
use crossterm::cursor::{Hide, Show};
use crossterm::event::{
    poll, read, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEvent,
    KeyEventKind, KeyModifiers,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, size as term_size, EnterAlternateScreen,
    LeaveAlternateScreen,
};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

#[derive(Debug, Clone)]
pub struct PromptBarResult {
    pub query: String,
    pub origin_y: u16,
}

#[derive(Debug, Clone)]
pub enum PromptBarAction {
    Query(PromptBarResult),
    OpenSettings(u16),
    OpenModel(u16),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AutocompleteItem {
    insert: String,
    desc: String,
    is_command: bool,
}

const SLASH_COMMANDS_COMMON: &[(&str, &str)] = &[
    ("/remember", "distill a rule into memory"),
    ("/research", "deep web + local research"),
    ("/swarm", "multi-agent workers & board"),
];

const SLASH_COMMANDS_CODER: &[(&str, &str)] = &[
    ("/persistent", "self-check Q&A + blind verifier"),
    ("/remember", "distill a rule into memory"),
    ("/research", "deep web + local research"),
    ("/revert", "undo last turn file edits"),
    ("/swarm", "multi-agent workers & board"),
];

fn autocomplete_candidates(token: &str, profile: AgentProfile) -> Vec<AutocompleteItem> {
    let q = token.to_ascii_lowercase();
    if q.starts_with('/') {
        let table = if profile == AgentProfile::Coder {
            SLASH_COMMANDS_CODER
        } else {
            SLASH_COMMANDS_COMMON
        };
        table
            .iter()
            .filter(|(cmd, _)| cmd.starts_with(&q))
            .map(|(cmd, desc)| AutocompleteItem {
                insert: (*cmd).to_string(),
                desc: (*desc).to_string(),
                is_command: true,
            })
            .collect()
    } else if q.starts_with('@') {
        let reg = PluginRegistry::new();
        let mut items: Vec<AutocompleteItem> = reg
            .for_profile(profile)
            .into_iter()
            .filter(|p| p.id != "swarm" && p.id != "research")
            .map(|p| AutocompleteItem {
                insert: format!("@{}", p.id),
                desc: p.description.clone(),
                is_command: false,
            })
            .filter(|it| it.insert.to_ascii_lowercase().starts_with(&q))
            .collect();
        items.sort_by(|a, b| a.insert.cmp(&b.insert));
        items
    } else {
        Vec::new()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputToken {
    Char(char),
    Paste { content: String, char_count: usize },
}

impl InputToken {
    pub fn display_width(&self) -> usize {
        match self {
            InputToken::Char(c) => c.width().unwrap_or(1),
            InputToken::Paste { char_count, .. } => format!(" {char_count} chars ").width(),
        }
    }

    fn is_ws(&self) -> bool {
        matches!(self, InputToken::Char(c) if c.is_whitespace())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisplaySegment {
    Text(String),
    PasteBadge(String),
}

impl DisplaySegment {
    #[cfg(test)]
    pub fn width(&self) -> usize {
        match self {
            DisplaySegment::Text(s) | DisplaySegment::PasteBadge(s) => s.width(),
        }
    }
}

fn push_segment(out: &mut Vec<DisplaySegment>, token: &InputToken) {
    match token {
        InputToken::Char(c) => {
            if let Some(DisplaySegment::Text(s)) = out.last_mut() {
                s.push(*c);
            } else {
                out.push(DisplaySegment::Text(c.to_string()));
            }
        }
        InputToken::Paste { char_count, .. } => {
            out.push(DisplaySegment::PasteBadge(format!(" {char_count} chars ")));
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct PromptLineState {
    tokens: Vec<InputToken>,
    cursor: usize,
}

impl PromptLineState {
    pub fn new(initial: Option<&str>) -> Self {
        let tokens: Vec<InputToken> = initial
            .unwrap_or("")
            .chars()
            .map(InputToken::Char)
            .collect();
        let cursor = tokens.len();
        Self { tokens, cursor }
    }

    pub fn insert(&mut self, c: char) {
        self.tokens.insert(self.cursor, InputToken::Char(c));
        self.cursor += 1;
    }

    pub fn insert_raw_str(&mut self, s: &str) {
        let normalized = s.replace("\r\n", "\n").replace('\r', "\n");
        for c in normalized.chars() {
            if c == '\n' {
                continue;
            }
            self.insert(c);
        }
    }

    /// Inserts pasted text as a compact atomic badge when long (>= 80 chars) or multiline.
    pub fn insert_paste(&mut self, raw: String) {
        let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
        let n = normalized.chars().count();
        if n == 0 {
            return;
        }
        if n >= 80 || normalized.contains('\n') {
            self.tokens.insert(
                self.cursor,
                InputToken::Paste {
                    content: normalized,
                    char_count: n,
                },
            );
            self.cursor += 1;
        } else {
            for c in normalized.chars() {
                self.insert(c);
            }
        }
    }

    pub fn backspace(&mut self) {
        if self.cursor > 0 {
            self.cursor -= 1;
            self.tokens.remove(self.cursor);
        }
    }

    pub fn delete(&mut self) {
        if self.cursor < self.tokens.len() {
            self.tokens.remove(self.cursor);
        }
    }

    pub fn insert_transcript(&mut self, text: &str) {
        let clean = text.trim();
        if clean.is_empty() {
            return;
        }
        if self.cursor > 0 && !self.tokens[self.cursor - 1].is_ws() {
            self.insert(' ');
        }
        for c in clean.chars() {
            self.insert(c);
        }
    }

    pub fn move_left(&mut self) {
        if self.cursor > 0 {
            self.cursor -= 1;
        }
    }

    pub fn move_right(&mut self) {
        if self.cursor < self.tokens.len() {
            self.cursor += 1;
        }
    }

    pub fn move_home(&mut self) {
        self.cursor = 0;
    }

    pub fn move_end(&mut self) {
        self.cursor = self.tokens.len();
    }

    pub fn delete_word_back(&mut self) {
        while self.cursor > 0 && self.tokens[self.cursor - 1].is_ws() {
            self.cursor -= 1;
            self.tokens.remove(self.cursor);
        }
        while self.cursor > 0 && !self.tokens[self.cursor - 1].is_ws() {
            self.cursor -= 1;
            self.tokens.remove(self.cursor);
        }
    }

    pub fn clear(&mut self) {
        self.tokens.clear();
        self.cursor = 0;
    }

    pub fn set_text(&mut self, text: &str) {
        self.tokens = text.chars().map(InputToken::Char).collect();
        self.cursor = self.tokens.len();
    }

    pub fn masked_clone(&self) -> Self {
        let mut tokens = Vec::with_capacity(self.tokens.len());
        let mut cursor = 0usize;
        for (i, tok) in self.tokens.iter().enumerate() {
            let count = match tok {
                InputToken::Char(_) => 1,
                InputToken::Paste { char_count, .. } => *char_count,
            };
            if i < self.cursor {
                cursor += count;
            }
            for _ in 0..count {
                tokens.push(InputToken::Char('•'));
            }
        }
        Self { tokens, cursor }
    }

    pub fn text(&self) -> String {
        let mut out = String::new();
        for tok in &self.tokens {
            match tok {
                InputToken::Char(c) => out.push(*c),
                InputToken::Paste { content, .. } => out.push_str(content),
            }
        }
        out
    }

    pub fn is_empty(&self) -> bool {
        self.tokens.is_empty()
    }

    /// Returns `(token_start_idx, token_text)` for the contiguous non-whitespace word
    /// ending at `self.cursor` when that token starts with `@` or `/`.
    pub fn active_token_before_cursor(&self) -> Option<(usize, String)> {
        let mut start = self.cursor;
        while start > 0 && !self.tokens[start - 1].is_ws() {
            start -= 1;
        }
        if start >= self.cursor {
            return None;
        }
        let mut tok = String::new();
        for t in &self.tokens[start..self.cursor] {
            match t {
                InputToken::Char(c) => tok.push(*c),
                InputToken::Paste { .. } => return None,
            }
        }
        if tok.starts_with('/') || tok.starts_with('@') {
            Some((start, tok))
        } else {
            None
        }
    }

    /// Replaces `[token_start..self.cursor]` with `replacement` plus a trailing space
    /// (unless the next token is already whitespace) and places cursor right after.
    pub fn replace_token_before_cursor(&mut self, token_start: usize, replacement: &str) {
        let start = token_start.min(self.cursor);
        self.tokens.drain(start..self.cursor);
        let mut pos = start;
        for c in replacement.chars() {
            self.tokens.insert(pos, InputToken::Char(c));
            pos += 1;
        }
        let next_is_ws = self.tokens.get(pos).is_some_and(InputToken::is_ws);
        if !next_is_ws {
            self.tokens.insert(pos, InputToken::Char(' '));
            pos += 1;
        }
        self.cursor = pos;
    }

    /// Handles editing and navigation keys. Returns `true` if the key mutated state.
    pub fn handle_key(&mut self, key: &KeyEvent) -> bool {
        match key.code {
            KeyCode::Backspace => {
                self.backspace();
                true
            }
            KeyCode::Delete => {
                self.delete();
                true
            }
            KeyCode::Left => {
                self.move_left();
                true
            }
            KeyCode::Right => {
                self.move_right();
                true
            }
            KeyCode::Home => {
                self.move_home();
                true
            }
            KeyCode::End => {
                self.move_end();
                true
            }
            KeyCode::Char('a') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.move_home();
                true
            }
            KeyCode::Char('e') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.move_end();
                true
            }
            KeyCode::Char('w') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.delete_word_back();
                true
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.clear();
                true
            }
            KeyCode::Char(c)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                self.insert(c);
                true
            }
            _ => false,
        }
    }

    /// Computes a single-line horizontal window of display segments around the cursor fitting `max_cols`.
    /// Returns `(before_segments, after_segments, scrolled_left)`.
    pub fn visible_segments(
        &self,
        max_cols: usize,
    ) -> (Vec<DisplaySegment>, Vec<DisplaySegment>, bool) {
        if max_cols == 0 {
            return (Vec::new(), Vec::new(), false);
        }
        let mut start = 0usize;
        let base_budget = max_cols.saturating_sub(1);
        loop {
            let scrolled_left = start > 0;
            let indicator_w = usize::from(scrolled_left);
            let avail = base_budget.saturating_sub(indicator_w);
            let before_width: usize = self.tokens[start..self.cursor]
                .iter()
                .map(InputToken::display_width)
                .sum();
            if before_width <= avail || start >= self.cursor {
                break;
            }
            start += 1;
        }

        let scrolled_left = start > 0;
        let indicator_w = usize::from(scrolled_left);
        let avail = base_budget.saturating_sub(indicator_w);

        let mut before = Vec::new();
        let mut used = 0usize;
        for tok in &self.tokens[start..self.cursor] {
            used += tok.display_width();
            push_segment(&mut before, tok);
        }

        let mut after = Vec::new();
        let mut rem = avail.saturating_sub(used);
        for tok in &self.tokens[self.cursor..] {
            let w = tok.display_width();
            if w > rem {
                break;
            }
            push_segment(&mut after, tok);
            rem -= w;
        }
        (before, after, scrolled_left)
    }

    /// Plain-text wrapper around `visible_segments` for callers that don't style paste badges separately.
    #[cfg(test)]
    pub fn visible_window(&self, max_cols: usize) -> (String, String, bool) {
        let (b, a, scrolled) = self.visible_segments(max_cols);
        let flatten = |segs: Vec<DisplaySegment>| -> String {
            segs.into_iter()
                .map(|s| match s {
                    DisplaySegment::Text(t) | DisplaySegment::PasteBadge(t) => t,
                })
                .collect()
        };
        (flatten(b), flatten(a), scrolled)
    }
}

struct RawGuard {
    active: bool,
}

impl RawGuard {
    fn enable() -> UiResult<Self> {
        enable_raw_mode().map_err(|e| UiError::Io(e.to_string()))?;
        RAW_MODE_ACTIVE.store(true, Ordering::SeqCst);
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen, Hide, EnableBracketedPaste).map_err(|e| {
            let _ = execute!(stdout, LeaveAlternateScreen, DisableBracketedPaste, Show);
            let _ = disable_raw_mode();
            ALT_SCREEN_ACTIVE.store(false, Ordering::SeqCst);
            RAW_MODE_ACTIVE.store(false, Ordering::SeqCst);
            UiError::Io(e.to_string())
        })?;
        ALT_SCREEN_ACTIVE.store(true, Ordering::SeqCst);
        Ok(Self { active: true })
    }

    fn restore(&mut self) {
        if self.active {
            let mut stdout = io::stdout();
            if ALT_SCREEN_ACTIVE.swap(false, Ordering::SeqCst) {
                let _ = execute!(stdout, LeaveAlternateScreen);
            }
            let _ = execute!(stdout, DisableBracketedPaste, Show);
            let _ = stdout.flush();
            let _ = disable_raw_mode();
            RAW_MODE_ACTIVE.store(false, Ordering::SeqCst);
            self.active = false;
        }
    }
}

impl Drop for RawGuard {
    fn drop(&mut self) {
        self.restore();
    }
}

/// Transforms the exact line where the user typed `kiko` + Enter into a sleek pill-chip input bar.
pub async fn read_inline_query(
    distro_tag: &str,
    model_tag: &str,
    prefill: Option<&str>,
    show_mascot: bool,
) -> UiResult<PromptBarResult> {
    let default_voice = VoiceConfig::default();
    match read_inline_action(
        distro_tag,
        model_tag,
        prefill,
        show_mascot,
        &default_voice,
        None,
    )
    .await?
    {
        PromptBarAction::Query(res) => Ok(res),
        _ => Err(UiError::Cancelled),
    }
}

#[cfg(test)]
pub fn can_show_walker(show_mascot: bool, cols: u16, rows: u16) -> bool {
    show_mascot && cols >= 36 && rows >= 10
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdlePose {
    WatchCursor,
    LookAround,
    Wink,
    Hop,
    Chill,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WalkerMode {
    Stroll {
        goal_x: isize,
        step_period: usize,
        walked_steps: usize,
    },
    Rest {
        ticks_left: usize,
        pose: IdlePose,
        double_hop: bool,
    },
}

/// Restrained reaction triggered solely when the user switches a control button.
#[derive(Debug, Clone)]
pub struct MascotReaction {
    pub quip: &'static str,
    pub ticks_left: usize,
}

/// Calm, lifelike buddy state below the prompt bar.
/// Roams across the full terminal width (even when stretched), pauses peacefully to watch the
/// cursor, glance around, wink, chill, or do playful single/double micro-hops.
#[derive(Debug, Clone)]
pub struct WalkerState {
    pub x: isize,
    pub mode: WalkerMode,
    pub hopping: bool,
    pub reaction: Option<MascotReaction>,
    pose_elapsed: usize,
    rng: u64,
}

impl WalkerState {
    pub fn trigger_reaction(&mut self, quip: &'static str) {
        self.reaction = Some(MascotReaction {
            quip,
            ticks_left: 20,
        });
        self.hopping = true;
    }

    pub fn new(seed: u64, start_x: isize, total_cols: usize) -> Self {
        let max_x = (total_cols as isize - 10).max(1);
        let x = start_x.clamp(1, max_x);
        let mut s = Self {
            x,
            mode: WalkerMode::Rest {
                ticks_left: 14,
                pose: IdlePose::WatchCursor,
                double_hop: false,
            },
            hopping: false,
            reaction: None,
            pose_elapsed: 0,
            rng: seed | 1,
        };
        let calm_ticks = 10 + (s.next_rand() % 9) as usize;
        s.mode = WalkerMode::Rest {
            ticks_left: calm_ticks,
            pose: IdlePose::WatchCursor,
            double_hop: false,
        };
        s
    }

    fn next_rand(&mut self) -> u64 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng = x;
        x
    }

    fn pick_next_pose(&mut self) -> (IdlePose, bool) {
        match self.next_rand() % 100 {
            0..=29 => (IdlePose::WatchCursor, false),
            30..=54 => (IdlePose::Hop, self.next_rand() % 100 < 40),
            55..=74 => (IdlePose::LookAround, false),
            75..=89 => (IdlePose::Wink, false),
            _ => (IdlePose::Chill, false),
        }
    }

    fn pick_next_goal(&mut self, total_cols: usize) {
        let max_x = (total_cols as isize - 10).max(1);
        if max_x <= 2 {
            let (pose, double_hop) = self.pick_next_pose();
            self.mode = WalkerMode::Rest {
                ticks_left: 28,
                pose,
                double_hop,
            };
            self.pose_elapsed = 0;
            self.hopping = false;
            return;
        }
        let edge_band = (max_x / 8).clamp(3, 12);
        let min_dist = (max_x / 6).clamp(6, 22);
        let mut chosen = self.x;
        for _ in 0..8 {
            let bucket = self.next_rand() % 4;
            let cand = match bucket {
                // Far left edge
                0 => 1 + (self.next_rand() % edge_band as u64) as isize,
                // Far right edge
                1 => {
                    let start = (max_x - edge_band).max(1);
                    let width = (max_x - start + 1).max(1) as u64;
                    start + (self.next_rand() % width) as isize
                }
                // Full middle span
                2 => 1 + (self.next_rand() % max_x as u64) as isize,
                // Short local wander
                _ => {
                    let delta = 6 + (self.next_rand() % 19) as isize;
                    if self.next_rand() % 2 == 0 {
                        self.x + delta
                    } else {
                        self.x - delta
                    }
                }
            }
            .clamp(1, max_x);
            chosen = cand;
            if (chosen - self.x).abs() >= min_dist {
                break;
            }
        }
        let step_period = if total_cols >= 120 {
            if (chosen - self.x).abs() > 35 {
                1
            } else {
                2
            }
        } else if self.next_rand() % 2 == 0 {
            2
        } else {
            3
        };
        self.mode = WalkerMode::Stroll {
            goal_x: chosen,
            step_period,
            walked_steps: 0,
        };
        self.pose_elapsed = 0;
        self.hopping = false;
    }

    pub fn clamp_to_width(&mut self, total_cols: usize) {
        let max_x = (total_cols as isize - 10).max(1);
        self.x = self.x.clamp(1, max_x);
        if let WalkerMode::Stroll { goal_x, .. } = &mut self.mode {
            *goal_x = (*goal_x).clamp(1, max_x);
        }
    }

    pub fn step(&mut self, total_cols: usize, tick: usize) {
        self.clamp_to_width(total_cols);
        if let Some(ref mut rx) = self.reaction {
            if rx.ticks_left > 1 {
                rx.ticks_left -= 1;
                // Keep a tiny single-hop burst on the first 4 ticks only.
                self.hopping = rx.ticks_left > 16;
                return;
            } else {
                self.reaction = None;
                self.hopping = false;
            }
        }
        match self.mode {
            WalkerMode::Stroll {
                goal_x,
                step_period,
                walked_steps,
            } => {
                self.hopping = false;
                let dist = (goal_x - self.x).abs();
                if dist > 0 {
                    // Ease speed smoothly on wide terminals: brisk far away, relaxed near arrival.
                    let period = if total_cols >= 120 {
                        if dist > 35 {
                            1
                        } else if dist <= 15 {
                            2
                        } else {
                            step_period
                        }
                    } else {
                        step_period.max(1)
                    };
                    if tick % period == 0 {
                        let delta = goal_x - self.x;
                        self.x += delta.clamp(-1, 1);
                        let next_walked = walked_steps + 1;
                        if next_walked >= 6 && dist > 4 && self.next_rand() % 100 < 2 {
                            let rest_ticks = 14 + (self.next_rand() % 15) as usize;
                            let pose = match self.next_rand() % 3 {
                                0 => IdlePose::LookAround,
                                1 => IdlePose::Hop,
                                _ => IdlePose::WatchCursor,
                            };
                            self.mode = WalkerMode::Rest {
                                ticks_left: rest_ticks,
                                pose,
                                double_hop: false,
                            };
                            self.pose_elapsed = 0;
                        } else {
                            self.mode = WalkerMode::Stroll {
                                goal_x,
                                step_period,
                                walked_steps: next_walked,
                            };
                        }
                    }
                } else {
                    let rest_ticks = 18 + (self.next_rand() % 35) as usize; // ~1.4–3.9s calm pause
                    let (pose, double_hop) = self.pick_next_pose();
                    self.mode = WalkerMode::Rest {
                        ticks_left: rest_ticks,
                        pose,
                        double_hop,
                    };
                    self.pose_elapsed = 0;
                }
            }
            WalkerMode::Rest {
                ticks_left,
                pose,
                double_hop,
            } => {
                self.pose_elapsed += 1;
                self.hopping = if pose == IdlePose::Hop {
                    if double_hop {
                        (3..=6).contains(&self.pose_elapsed) || (10..=13).contains(&self.pose_elapsed)
                    } else {
                        (3..=7).contains(&self.pose_elapsed)
                    }
                } else {
                    false
                };
                if ticks_left == 0 {
                    self.hopping = false;
                    // 72% stroll somewhere new, 28% stay resting peacefully with a fresh pose
                    if self.next_rand() % 100 < 72 {
                        self.pick_next_goal(total_cols);
                    } else {
                        let next_ticks = 18 + (self.next_rand() % 35) as usize;
                        let (next_pose, next_dh) = self.pick_next_pose();
                        self.mode = WalkerMode::Rest {
                            ticks_left: next_ticks,
                            pose: next_pose,
                            double_hop: next_dh,
                        };
                        self.pose_elapsed = 0;
                    }
                } else {
                    self.mode = WalkerMode::Rest {
                        ticks_left: ticks_left - 1,
                        pose,
                        double_hop,
                    };
                }
            }
        }
    }
}

/// Eyes track the cursor, glance around, wink, chill, or smile happily during a micro-hop.
#[cfg(test)]
pub fn walker_expression(
    walker: &WalkerState,
    cursor_col: usize,
    tick: usize,
) -> (&'static str, &'static str) {
    if walker.hopping {
        return ("^‿^", "▘   ▝");
    }

    let cursor_eyes = |t: usize| -> &'static str {
        let dx = cursor_col as isize - (walker.x + 4);
        if t % 38 == 35 || t % 38 == 36 {
            "·_·"
        } else if dx > 3 {
            "►_►"
        } else if dx < -3 {
            "◄_◄"
        } else {
            "◓_◓"
        }
    };

    match walker.mode {
        WalkerMode::Stroll { .. } => {
            // Symmetric vertical-tuck patter keeping outer foot edges aligned.
            let feet = match (tick / 3) % 4 {
                0 => "▘  ▝▀",
                1 => "▀▘ ▝▀",
                2 => "▀▘  ▝",
                _ => "▀▘ ▝▀",
            };
            (cursor_eyes(tick), feet)
        }
        WalkerMode::Rest { pose, .. } => {
            let eyes = match pose {
                IdlePose::Wink if (6..=11).contains(&walker.pose_elapsed) => "•‿-",
                IdlePose::Chill => {
                    if (walker.pose_elapsed / 12) % 2 == 0 {
                        "◡_◡"
                    } else {
                        "·‿·"
                    }
                }
                IdlePose::LookAround => match (walker.pose_elapsed / 10) % 3 {
                    0 => "◔_◔",
                    1 => "◓_◓",
                    _ => "◕_◕",
                },
                IdlePose::Hop if (8..=13).contains(&walker.pose_elapsed) => "^‿^",
                _ => cursor_eyes(tick),
            };
            (eyes, "▀▘ ▝▀")
        }
    }
}

enum BarVoiceState {
    Idle,
    Downloading {
        progress: Arc<DownloadProgress>,
        task: tokio::task::JoinHandle<anyhow::Result<(Option<PathBuf>, PathBuf)>>,
    },
    Recording {
        recorder: AudioRecorder,
        started_at: Instant,
    },
    Transcribing {
        task: tokio::task::JoinHandle<anyhow::Result<String>>,
    },
}

/// Full-screen prompt bar with live `@`/`/` autocomplete, mode/approval toggles,
/// voice dictation, pipe badge, and animated half-block walker buddy.
#[allow(clippy::too_many_arguments)]
pub async fn read_inline_action(
    distro_tag: &str,
    model_tag: &str,
    prefill: Option<&str>,
    show_mascot: bool,
    voice_cfg: &VoiceConfig,
    fixed_origin_y: Option<u16>,
) -> UiResult<PromptBarAction> {
    let mut profile = AgentProfile::Assistant;
    let mut depth = AssistantDepth::Auto;
    let mut coder_mode = CoderSubMode::Build;
    let mut effort = ReasoningEffort::Default;
    let mut approval = ApprovalMode::Auto;
    read_inline_action_with_toggles(
        distro_tag,
        model_tag,
        prefill,
        show_mascot,
        UiTheme::default(),
        voice_cfg,
        fixed_origin_y,
        &mut profile,
        &mut depth,
        &mut coder_mode,
        &mut effort,
        &mut approval,
        vec![ReasoningEffort::Default],
        None,
        None,
        false,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn read_inline_action_with_cfg(
    distro_tag: &str,
    cfg: &mut Config,
    fixed_origin_y: Option<u16>,
    pipe_lines: Option<usize>,
    prefill: Option<&str>,
) -> UiResult<PromptBarAction> {
    let model_tag = cfg.model.clone();
    let show_mascot = cfg.ui.show_mascot;
    let theme = cfg.ui.theme;
    let voice_cfg = cfg.voice.clone();
    let mut profile = cfg.profile;
    let mut depth = cfg.assistant_depth;
    let mut coder_mode = cfg.coder_mode;
    let mut approval = cfg.approval_mode;
    let (initial_allowed, bg_target) = match cfg.cached_effort_options() {
        Some(opts) => (opts.to_vec(), None),
        None => (
            fallback_effort_spec(cfg.provider).options,
            Some((
                cfg.provider,
                cfg.effective_base_url(),
                cfg.effective_api_key(),
                cfg.model.clone(),
            )),
        ),
    };
    let mut effort = if initial_allowed.contains(&cfg.reasoning_effort) {
        cfg.reasoning_effort
    } else {
        ReasoningEffort::Default
    };
    let res = read_inline_action_with_toggles(
        distro_tag,
        &model_tag,
        prefill,
        show_mascot,
        theme,
        &voice_cfg,
        fixed_origin_y,
        &mut profile,
        &mut depth,
        &mut coder_mode,
        &mut effort,
        &mut approval,
        initial_allowed,
        bg_target,
        pipe_lines,
        true,
    )
    .await;
    // Update in-memory profile for this session, but never overwrite default profile on disk.
    cfg.profile = profile;
    if depth != cfg.assistant_depth
        || coder_mode != cfg.coder_mode
        || effort != cfg.reasoning_effort
        || approval != cfg.approval_mode
    {
        cfg.assistant_depth = depth;
        cfg.coder_mode = coder_mode;
        cfg.reasoning_effort = effort;
        cfg.approval_mode = approval;
        let mut disk_cfg = cfg.clone();
        disk_cfg.profile = AgentProfile::Assistant;
        let _ = disk_cfg.save();
    }
    res
}

struct AbortTaskOnDrop<T>(Option<tokio::task::JoinHandle<T>>);

impl<T> AbortTaskOnDrop<T> {
    fn take(&mut self) -> Option<tokio::task::JoinHandle<T>> {
        self.0.take()
    }
}

impl<T> Drop for AbortTaskOnDrop<T> {
    fn drop(&mut self) {
        if let Some(h) = self.0.take() {
            h.abort();
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn read_inline_action_with_toggles(
    distro_tag: &str,
    model_tag: &str,
    prefill: Option<&str>,
    show_mascot: bool,
    theme: UiTheme,
    voice_cfg: &VoiceConfig,
    _fixed_origin_y: Option<u16>,
    profile: &mut AgentProfile,
    depth: &mut AssistantDepth,
    coder_mode: &mut CoderSubMode,
    effort: &mut ReasoningEffort,
    approval: &mut ApprovalMode,
    mut allowed_efforts: Vec<ReasoningEffort>,
    effort_fetch_target: Option<(ProviderKind, String, Option<String>, String)>,
    pipe_lines: Option<usize>,
    persist_on_toggle: bool,
) -> UiResult<PromptBarAction> {
    let mut guard = RawGuard::enable()?;
    let (init_w, init_h) = term_size().unwrap_or((80, 24));
    let mut state = PromptLineState::new(prefill);
    let mut tick: usize = 0;
    let mut last_anim = Instant::now();
    let seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9E37_79B9_7F4A_7C15);
    let mut walker = WalkerState::new(seed, (init_w.saturating_sub(4) as isize / 3).max(4), init_w.saturating_sub(4) as usize);
    let mut voice_state = BarVoiceState::Idle;
    let mut status_notice: Option<(String, Instant)> = None;
    let mut ac_selected: usize = 0;
    let mut ac_dismissed_cursor: Option<usize> = None;
    let voice_badge = hotkey_badge(&voice_cfg.hotkey);
    let mut effort_fetch_task = AbortTaskOnDrop(effort_fetch_target.map(|(prov, base, key, mdl)| {
        tokio::spawn(async move {
            let spec = fetch_model_effort_spec(prov, &base, key.as_deref(), &mdl).await;
            (mdl, spec)
        })
    }));

    let persist_toggles = |d: AssistantDepth, cm: CoderSubMode, e: ReasoningEffort, a: ApprovalMode| {
        if persist_on_toggle {
            if let Ok(Some(mut disk_cfg)) = Config::load() {
                disk_cfg.assistant_depth = d;
                disk_cfg.coder_mode = cm;
                disk_cfg.reasoning_effort = e;
                disk_cfg.approval_mode = a;
                let _ = disk_cfg.save();
            }
        }
    };

    let draw = |_origin_y: u16,
                state: &PromptLineState,
                voice_state: &BarVoiceState,
                notice: Option<&str>,
                walker: &WalkerState,
                prof: AgentProfile,
                dep: AssistantDepth,
                cmode: CoderSubMode,
                effort: ReasoningEffort,
                approval_mode: ApprovalMode,
                effort_supported: bool,
                ac_items: &[AutocompleteItem],
                ac_sel: usize,
                w: u16,
                h: u16,
                tick: usize| {
        draw_fullscreen_prompt(
            distro_tag,
            model_tag,
            state,
            voice_state,
            notice,
            walker,
            prof,
            dep,
            cmode,
            effort,
            approval_mode,
            effort_supported,
            ac_items,
            ac_sel,
            show_mascot,
            theme,
            &voice_badge,
            pipe_lines,
            seed as usize,
            w,
            h,
            tick,
        );
    };

    draw(0, &state, &voice_state, None, &walker, *profile, *depth, *coder_mode, *effort, *approval, allowed_efforts.len() > 1, &[], 0, init_w, init_h, tick);

    loop {
        if let Some((_, expires)) = &status_notice {
            if Instant::now() >= *expires {
                status_notice = None;
            }
        }

        if let Some(ref task) = effort_fetch_task.0 {
            if task.is_finished() {
                if let Some(handle) = effort_fetch_task.take() {
                    if let Ok((mdl, spec)) = handle.await {
                        if !spec.options.is_empty() {
                            allowed_efforts = spec.options.clone();
                        }
                        if !allowed_efforts.contains(effort) {
                            *effort = ReasoningEffort::Default;
                        }
                        if persist_on_toggle {
                            if let Ok(Some(mut disk_cfg)) = Config::load() {
                                if disk_cfg.model == mdl {
                                    disk_cfg.set_supported_efforts(&mdl, allowed_efforts.clone());
                                    if disk_cfg.reasoning_effort != *effort {
                                        disk_cfg.reasoning_effort = *effort;
                                    }
                                    let _ = disk_cfg.save();
                                }
                            }
                        }
                    }
                }
            }
        }

        let mut transition: Option<BarVoiceState> = None;
        match &mut voice_state {
            BarVoiceState::Downloading { task, .. } if task.is_finished() => {
                if let Ok(res) = task.await {
                    match res {
                        Ok(_) => match AudioRecorder::start() {
                            Ok(rec) => {
                                transition = Some(BarVoiceState::Recording {
                                    recorder: rec,
                                    started_at: Instant::now(),
                                });
                            }
                            Err(e) => {
                                status_notice = Some((e.to_string(), Instant::now() + Duration::from_secs(3)));
                                transition = Some(BarVoiceState::Idle);
                            }
                        },
                        Err(e) => {
                            status_notice = Some((format!("voice: {e}"), Instant::now() + Duration::from_secs(3)));
                            transition = Some(BarVoiceState::Idle);
                        }
                    }
                } else {
                    transition = Some(BarVoiceState::Idle);
                }
            }
            BarVoiceState::Transcribing { task } if task.is_finished() => {
                match task.await {
                    Ok(Ok(text)) => {
                        if text.is_empty() {
                            status_notice = Some(("no speech detected".to_string(), Instant::now() + Duration::from_secs(2)));
                        } else {
                            state.insert_transcript(&text);
                        }
                    }
                    Ok(Err(e)) => {
                        status_notice = Some((format!("voice: {e}"), Instant::now() + Duration::from_secs(3)));
                    }
                    Err(_) => {}
                }
                transition = Some(BarVoiceState::Idle);
            }
            _ => {}
        }
        if let Some(next) = transition {
            voice_state = next;
        }

        let async_voice_busy = matches!(
            voice_state,
            BarVoiceState::Downloading { .. } | BarVoiceState::Transcribing { .. }
        );
        let wait_ms = if async_voice_busy {
            Duration::ZERO
        } else {
            Duration::from_millis(80)
                .saturating_sub(last_anim.elapsed())
                .max(Duration::from_millis(12))
        };
        let compute_ac = |st: &PromptLineState, vs: &BarVoiceState, dis: Option<usize>, prof: AgentProfile| -> Vec<AutocompleteItem> {
            if matches!(vs, BarVoiceState::Idle) && dis != Some(st.cursor) {
                st.active_token_before_cursor()
                    .map(|(_, t)| autocomplete_candidates(&t, prof))
                    .unwrap_or_default()
            } else {
                Vec::new()
            }
        };
        let got_ev = poll(wait_ms);
        match got_ev {
            Ok(true) => {
                let Ok(ev) = read() else { continue };
                let Event::Key(key) = ev else {
                    let mut needs_redraw = false;
                    match ev {
                        Event::Paste(text) if matches!(voice_state, BarVoiceState::Idle) => {
                            state.insert_paste(text);
                            needs_redraw = true;
                        }
                        Event::Resize(w, _h) => {
                            walker.clamp_to_width(w.saturating_sub(4) as usize);
                            needs_redraw = true;
                        }
                        _ => {}
                    }
                    if last_anim.elapsed() >= Duration::from_millis(80) {
                        let (w, _) = term_size().unwrap_or((80, 24));
                        tick = tick.wrapping_add(1);
                        last_anim = Instant::now();
                        if !matches!(voice_state, BarVoiceState::Recording { .. }) {
                            walker.step(w.saturating_sub(4) as usize, tick);
                        }
                        needs_redraw = true;
                    }
                    if needs_redraw {
                        let (w, h) = term_size().unwrap_or((80, 24));
                        let cur_ac = compute_ac(&state, &voice_state, ac_dismissed_cursor, *profile);
                        if !cur_ac.is_empty() && ac_selected >= cur_ac.len() {
                            ac_selected = cur_ac.len() - 1;
                        }
                        draw(0, &state, &voice_state, status_notice.as_ref().map(|(s, _)| s.as_str()), &walker, *profile, *depth, *coder_mode, *effort, *approval, allowed_efforts.len() > 1, &cur_ac, ac_selected, w, h, tick);
                    }
                    continue;
                };
                if key.kind == KeyEventKind::Release {
                    continue;
                }

                if is_ctrl(&key, 'c') {
                    let voice_was_busy = !matches!(voice_state, BarVoiceState::Idle);
                    match std::mem::replace(&mut voice_state, BarVoiceState::Idle) {
                        BarVoiceState::Recording { recorder, .. } => recorder.cancel(),
                        BarVoiceState::Downloading { task, .. } => task.abort(),
                        BarVoiceState::Transcribing { task } => task.abort(),
                        BarVoiceState::Idle => {}
                    }
                    if voice_was_busy {
                        let (w, h) = term_size().unwrap_or((80, 24));
                        let cur_ac = compute_ac(&state, &voice_state, ac_dismissed_cursor, *profile);
                        draw(0, &state, &voice_state, status_notice.as_ref().map(|(s, _)| s.as_str()), &walker, *profile, *depth, *coder_mode, *effort, *approval, allowed_efforts.len() > 1, &cur_ac, ac_selected, w, h, tick);
                        continue;
                    }
                    if !state.is_empty() {
                        state.clear();
                        ac_selected = 0;
                        ac_dismissed_cursor = None;
                        let (w, h) = term_size().unwrap_or((80, 24));
                        draw(0, &state, &voice_state, status_notice.as_ref().map(|(s, _)| s.as_str()), &walker, *profile, *depth, *coder_mode, *effort, *approval, allowed_efforts.len() > 1, &[], 0, w, h, tick);
                        continue;
                    }
                    guard.restore();
                    return Err(UiError::Cancelled);
                }

                let is_voice_key = matches_hotkey(&voice_cfg.hotkey, &key);
                match &mut voice_state {
                    BarVoiceState::Downloading { .. } | BarVoiceState::Transcribing { .. } => {
                        if key.code == KeyCode::Esc {
                            match std::mem::replace(&mut voice_state, BarVoiceState::Idle) {
                                BarVoiceState::Downloading { task, .. } => task.abort(),
                                BarVoiceState::Transcribing { task } => task.abort(),
                                _ => {}
                            }
                        }
                    }
                    BarVoiceState::Recording { .. } => {
                        if key.code == KeyCode::Esc || is_voice_key {
                            if let BarVoiceState::Recording { recorder, .. } =
                                std::mem::replace(&mut voice_state, BarVoiceState::Idle)
                            {
                                recorder.cancel();
                            }
                        } else if key.code == KeyCode::Enter {
                            if let BarVoiceState::Recording { recorder, .. } =
                                std::mem::replace(&mut voice_state, BarVoiceState::Idle)
                            {
                                match recorder.stop_and_write_wav() {
                                    Ok((wav, _dur)) => {
                                        let eng = active_engine_path();
                                        let mdl = crate::voice::model_path(voice_cfg.model);
                                        let lang = voice_cfg.language.clone();
                                        let task = tokio::spawn(async move {
                                            transcribe_wav(eng.as_deref(), &mdl, &wav, &lang).await
                                        });
                                        voice_state = BarVoiceState::Transcribing { task };
                                    }
                                    Err(e) => {
                                        status_notice = Some((
                                            e.to_string(),
                                            Instant::now() + Duration::from_secs(2),
                                        ));
                                    }
                                }
                            }
                        }
                    }
                    BarVoiceState::Idle => {
                        let ac_tok = state.active_token_before_cursor();
                        let ac_open = ac_dismissed_cursor != Some(state.cursor)
                            && ac_tok
                                .as_ref()
                                .is_some_and(|(_, t)| !autocomplete_candidates(t, *profile).is_empty());
                        let ac_list = if ac_open {
                            ac_tok
                                .as_ref()
                                .map(|(_, t)| autocomplete_candidates(t, *profile))
                                .unwrap_or_default()
                        } else {
                            Vec::new()
                        };
                        if !ac_list.is_empty() && ac_selected >= ac_list.len() {
                            ac_selected = ac_list.len() - 1;
                        }

                        if key.code == KeyCode::Esc {
                            if ac_open {
                                ac_dismissed_cursor = Some(state.cursor);
                            } else if state.is_empty() {
                                guard.restore();
                                return Err(UiError::Cancelled);
                            }
                        } else if is_ctrl(&key, 'p') {
                            if let Some(t) = effort_fetch_task.take() {
                                t.abort();
                            }
                            guard.restore();
                            return Ok(PromptBarAction::OpenSettings(0));
                        } else if is_ctrl(&key, 'k') {
                            if let Some(t) = effort_fetch_task.take() {
                                t.abort();
                            }
                            guard.restore();
                            return Ok(PromptBarAction::OpenModel(0));
                        } else if ac_open && key.code == KeyCode::Up {
                            ac_selected = if ac_selected == 0 {
                                ac_list.len().saturating_sub(1)
                            } else {
                                ac_selected - 1
                            };
                        } else if ac_open && key.code == KeyCode::Down {
                            ac_selected = (ac_selected + 1) % ac_list.len().max(1);
                        } else if ac_open && (key.code == KeyCode::Enter || key.code == KeyCode::Tab) {
                            if let (Some((tok_start, _)), Some(chosen)) = (ac_tok, ac_list.get(ac_selected)) {
                                state.replace_token_before_cursor(tok_start, &chosen.insert);
                                ac_selected = 0;
                                ac_dismissed_cursor = None;
                            }
                        } else if key.code == KeyCode::Tab || key.code == KeyCode::BackTab {
                            *profile = profile.toggle();
                            ac_selected = 0;
                            walker.trigger_reaction(profile.display_name());
                        } else if is_ctrl(&key, 'g') {
                            let quip = match *profile {
                                AgentProfile::Assistant => {
                                    *depth = depth.next();
                                    depth.display_name()
                                }
                                AgentProfile::Coder => {
                                    *coder_mode = coder_mode.next();
                                    coder_mode.display_name()
                                }
                            };
                            walker.trigger_reaction(quip);
                            persist_toggles(*depth, *coder_mode, *effort, *approval);
                        } else if is_alt(&key, 'a') {
                            *approval = approval.next();
                            walker.trigger_reaction(approval.display_name());
                            persist_toggles(*depth, *coder_mode, *effort, *approval);
                        } else if is_ctrl(&key, 't') {
                            if allowed_efforts.len() <= 1 {
                                *effort = ReasoningEffort::Default;
                                status_notice = Some((
                                    "effort not supported by model".to_string(),
                                    Instant::now() + Duration::from_secs(2),
                                ));
                            } else {
                                *effort = cycle_effort_in(*effort, &allowed_efforts);
                                walker.trigger_reaction(effort.display_name());
                                persist_toggles(*depth, *coder_mode, *effort, *approval);
                            }
                        } else if is_voice_key {
                            status_notice = None;
                            if is_voice_ready(voice_cfg.model) {
                                match AudioRecorder::start() {
                                    Ok(rec) => {
                                        voice_state = BarVoiceState::Recording {
                                            recorder: rec,
                                            started_at: Instant::now(),
                                        };
                                    }
                                    Err(e) => {
                                        status_notice = Some((
                                            e.to_string(),
                                            Instant::now() + Duration::from_secs(3),
                                        ));
                                    }
                                }
                            } else {
                                let progress = DownloadProgress::new("voice model");
                                let p_clone = Arc::clone(&progress);
                                let size = voice_cfg.model;
                                let task = tokio::spawn(async move {
                                    ensure_voice_ready(size, p_clone).await
                                });
                                voice_state = BarVoiceState::Downloading { progress, task };
                            }
                        } else {
                            match key.code {
                                KeyCode::Enter => {
                                    let query = state.text().trim().to_string();
                                    if !query.is_empty() {
                                        if let Some(t) = effort_fetch_task.take() {
                                            t.abort();
                                        }
                                        guard.restore();
                                        return Ok(PromptBarAction::Query(PromptBarResult {
                                            query,
                                            origin_y: 0,
                                        }));
                                    }
                                }
                                _ => {
                                    if state.handle_key(&key) {
                                        ac_dismissed_cursor = None;
                                        ac_selected = 0;
                                    }
                                }
                            }
                        }
                    }
                }

                let cur_ac = compute_ac(&state, &voice_state, ac_dismissed_cursor, *profile);
                if !cur_ac.is_empty() && ac_selected >= cur_ac.len() {
                    ac_selected = cur_ac.len() - 1;
                }
                let (w, h) = term_size().unwrap_or((80, 24));
                if last_anim.elapsed() >= Duration::from_millis(80) {
                    tick = tick.wrapping_add(1);
                    last_anim = Instant::now();
                    if !matches!(voice_state, BarVoiceState::Recording { .. }) {
                        walker.step(w.saturating_sub(4) as usize, tick);
                    }
                }
                draw(0, &state, &voice_state, status_notice.as_ref().map(|(s, _)| s.as_str()), &walker, *profile, *depth, *coder_mode, *effort, *approval, allowed_efforts.len() > 1, &cur_ac, ac_selected, w, h, tick);
            }
            Ok(false) => {
                if last_anim.elapsed() >= Duration::from_millis(80) || async_voice_busy {
                    let cur_ac = compute_ac(&state, &voice_state, ac_dismissed_cursor, *profile);
                    if !cur_ac.is_empty() && ac_selected >= cur_ac.len() {
                        ac_selected = cur_ac.len() - 1;
                    }
                    let (w, h) = term_size().unwrap_or((80, 24));
                    if last_anim.elapsed() >= Duration::from_millis(80) {
                        tick = tick.wrapping_add(1);
                        last_anim = Instant::now();
                        if !matches!(voice_state, BarVoiceState::Recording { .. }) {
                            walker.step(w.saturating_sub(4) as usize, tick);
                        }
                    }
                    draw(0, &state, &voice_state, status_notice.as_ref().map(|(s, _)| s.as_str()), &walker, *profile, *depth, *coder_mode, *effort, *approval, allowed_efforts.len() > 1, &cur_ac, ac_selected, w, h, tick);
                    if async_voice_busy {
                        tokio::time::sleep(Duration::from_millis(30)).await;
                    }
                }
            }
            Err(e) => {
                guard.restore();
                return Err(UiError::Io(e.to_string()));
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_fullscreen_prompt(
    distro_tag: &str,
    model_tag: &str,
    state: &PromptLineState,
    voice_state: &BarVoiceState,
    notice: Option<&str>,
    walker: &WalkerState,
    profile: AgentProfile,
    depth: AssistantDepth,
    coder_mode: CoderSubMode,
    effort: ReasoningEffort,
    approval_mode: ApprovalMode,
    effort_supported: bool,
    ac_items: &[AutocompleteItem],
    ac_selected: usize,
    show_mascot: bool,
    theme: UiTheme,
    voice_badge: &str,
    pipe_lines: Option<usize>,
    seed: usize,
    w: u16,
    h: u16,
    tick: usize,
) {
    use std::fmt::Write as _;
    let mut buf = String::with_capacity((w as usize) * (h as usize) + 2048);
    let _ = write!(buf, "\x1b[?2026h\x1b[0m");

    let pal = theme.theme_palette();
    let rgb_str = |(r, g, b): (u8, u8, u8)| format!("{r};{g};{b}");
    let bg_rgb = rgb_str(pal.bg);
    let card_rgb = rgb_str(pal.surface_card);
    let active_rgb = rgb_str(pal.surface_active);
    let _keycap_rgb = rgb_str(pal.surface_keycap);
    let face_rgb = rgb_str(pal.face_bg);
    let border_rgb = rgb_str(pal.border);
    let divider_rgb = rgb_str(pal.divider);
    let bright_rgb = rgb_str(pal.text_bright);
    let main_rgb = rgb_str(pal.text_main);
    let muted_rgb = rgb_str(pal.text_muted);
    let dim_rgb = rgb_str(pal.text_dim);
    let ink_rgb = rgb_str(pal.ink_dark);
    let secondary_rgb = rgb_str(pal.secondary);
    let amber_rgb = rgb_str(pal.amber);
    let red_rgb = rgb_str(pal.red);
    let body_rgb = rgb_str(pal.accent);
    let eye_rgb = rgb_str(pal.secondary);
    let soft_rgb = rgb_str(pal.accent_soft);

    if w < 34 || h < 9 {
        let l1: String = "terminal too small".chars().take(w as usize).collect();
        let l2_raw = format!("{w}x{h} · min 34x9");
        let l2: String = l2_raw.chars().take(w as usize).collect();
        let y1 = (h / 2).saturating_sub(1);
        let y2 = (y1 + 1).min(h.saturating_sub(1));
        let x1 = (w as usize).saturating_sub(l1.width()) / 2;
        let x2 = (w as usize).saturating_sub(l2.width()) / 2;
        for row in 0..h {
            let _ = write!(buf, "\x1b[{};1H\x1b[48;2;{bg_rgb}m\x1b[2K", row + 1);
            if row == y1 {
                let _ = write!(buf, "\x1b[{};{}H\x1b[1;38;2;{amber_rgb};48;2;{bg_rgb}m{l1}\x1b[0m", row + 1, x1 + 1);
            } else if row == y2 && y2 != y1 {
                let _ = write!(buf, "\x1b[{};{}H\x1b[38;2;{muted_rgb};48;2;{bg_rgb}m{l2}\x1b[0m", row + 1, x2 + 1);
            }
        }
        let _ = write!(buf, "\x1b[0m\x1b[?2026l");
        let mut stdout = io::stdout();
        let _ = stdout.write_all(buf.as_bytes());
        let _ = stdout.flush();
        return;
    }

    let w_us = w as usize;
    let inner_w = w_us.saturating_sub(4);
    let border_col = format!("\x1b[38;2;{border_rgb};48;2;{bg_rgb}m");
    let reset = format!("\x1b[0;48;2;{bg_rgb}m");

    let mascot_prof = match (profile, coder_mode) {
        (AgentProfile::Assistant, _) => crate::tui::mascot::MascotProfile::Assistant,
        (AgentProfile::Coder, CoderSubMode::Build) => crate::tui::mascot::MascotProfile::CoderBuild,
        (AgentProfile::Coder, CoderSubMode::Architect) => crate::tui::mascot::MascotProfile::CoderArchitect,
    };

    let dock_rows: u16 = if inner_w >= 72 { 2 } else if inner_w >= 44 { 3 } else { 2 };
    let input_y = h.saturating_sub(2 + dock_rows);
    let ground_y = input_y.saturating_sub(1);
    let sky_top_y = 3u16;
    let sky_h = ground_y.saturating_sub(sky_top_y);
    let landing_tier = if show_mascot && sky_h >= 10 && inner_w >= 60 {
        Some(crate::tui::mascot::MascotTier::Large)
    } else if show_mascot && sky_h >= 8 && inner_w >= 44 {
        Some(crate::tui::mascot::MascotTier::Medium)
    } else if show_mascot && sky_h >= 4 {
        Some(crate::tui::mascot::MascotTier::Small)
    } else {
        None
    };
    let show_walker = landing_tier.is_some();

    // Anchor right border explicitly at column `w` so no ANSI width quirk can notch the frame.
    let push_framed_row = |buf: &mut String, y: u16, content: &str, content_cols: usize| {
        let pad_r = inner_w.saturating_sub(content_cols);
        let _ = write!(
            buf,
            "\x1b[{};1H{border_col}│{reset} {content}{}\x1b[{};{}H{border_col}│\x1b[0m",
            y + 1,
            " ".repeat(pad_r),
            y + 1,
            w,
        );
    };

    // Row 0: top rounded border
    let _ = write!(
        buf,
        "\x1b[1;1H{border_col}╭{}╮\x1b[0m",
        "─".repeat(w_us.saturating_sub(2))
    );

    // Row 1: header (dock below owns profile/sub_mode/model controls — no duplicate badges).
    let sub_lbl = match profile {
        AgentProfile::Assistant => depth.display_name(),
        AgentProfile::Coder => coder_mode.display_name(),
    };
    let sub_fg = match (profile, coder_mode, depth) {
        (AgentProfile::Coder, CoderSubMode::Build, _) => eye_rgb.as_str(),
        (AgentProfile::Coder, CoderSubMode::Architect, _) => body_rgb.as_str(),
        (AgentProfile::Assistant, _, AssistantDepth::Fast) => secondary_rgb.as_str(),
        (AgentProfile::Assistant, _, AssistantDepth::Deep | AssistantDepth::Auto) => eye_rgb.as_str(),
    };
    let mut header = format!(
        "\x1b[1;38;2;{ink_rgb};48;2;{body_rgb}m kiko {reset}"
    );
    let mut used_h = 6usize;
    let distro_chip_w = 1 + distro_tag.width() + 2;
    if inner_w >= used_h + distro_chip_w + 2 {
        header.push_str(&format!(" \x1b[1;38;2;{ink_rgb};48;2;{secondary_rgb}m {distro_tag} {reset}"));
        used_h += distro_chip_w;
    }
    if let Some(pl) = pipe_lines {
        let p_chip = format!(" pipe:{pl}L ");
        if used_h + p_chip.width() + 2 <= inner_w {
            header.push_str(&format!(" \x1b[1;38;2;{secondary_rgb};48;2;{card_rgb}m{p_chip}{reset}"));
            used_h += 1 + p_chip.width();
        }
    }
    if show_mascot && !show_walker && used_h + 8 <= inner_w {
        let spans = crate::tui::mascot::render_inline_face_spans(
            if matches!(voice_state, BarVoiceState::Recording { .. }) {
                crate::tui::mascot::MascotMood::Listening
            } else {
                crate::tui::mascot::MascotMood::Idle
            },
            mascot_prof,
            theme,
            tick,
            seed as usize,
        );
        let expr = spans.get(2).map(|s| s.content.as_ref()).unwrap_or("•‿•");
        header.push_str(&format!(
            " \x1b[38;2;{body_rgb}m▐\x1b[48;2;{face_rgb};1;38;2;{eye_rgb}m {expr} {reset}\x1b[38;2;{body_rgb}m▌{reset}"
        ));
        used_h += 8;
    }
    let ver_hdr = format!("v{}", env!("CARGO_PKG_VERSION"));
    if inner_w > used_h + ver_hdr.len() + 2 {
        let gap = inner_w - used_h - ver_hdr.len();
        header.push_str(&format!("{}\x1b[38;2;{dim_rgb}m{ver_hdr}{reset}", " ".repeat(gap)));
        used_h = inner_w;
    }
    push_framed_row(&mut buf, 1, &header, used_h);

    // Row 2: crisp hairline divider under header
    let _ = write!(
        buf,
        "\x1b[3;1H{border_col}├\x1b[38;2;{divider_rgb};48;2;{bg_rgb}m{}{border_col}┤\x1b[0m",
        "─".repeat(w_us.saturating_sub(2))
    );

    let listening = matches!(voice_state, BarVoiceState::Recording { .. });
    let walker_mood = if listening {
        crate::tui::mascot::MascotMood::Listening
    } else if walker.hopping {
        crate::tui::mascot::MascotMood::Success
    } else {
        crate::tui::mascot::MascotMood::Idle
    };
    let facing_right = matches!(walker.mode, WalkerMode::Stroll { goal_x, .. } if goal_x >= walker.x);
    let tier = landing_tier.unwrap_or(crate::tui::mascot::MascotTier::Small);
    let (ww, walker_rows) = crate::tui::mascot::render_landing_mascot_ansi(
        tier,
        walker_mood,
        mascot_prof,
        theme,
        tick,
        seed as usize,
        facing_right,
        Some(pal.bg),
    );
    let wh = walker_rows.len() as u16;
    let max_pad = inner_w.saturating_sub(ww + 1);
    let pad = (walker.x.max(0) as usize).min(max_pad);
    let hop_off: u16 = if !listening && walker.hopping && ground_y >= sky_top_y + wh + 1 { 1 } else { 0 };
    let base_y = ground_y.saturating_sub(wh + hop_off);
    let quip_row: Option<(u16, usize, String, usize)> = if show_walker {
        walker.reaction.as_ref().and_then(|rx| {
            // Keep 1 blank breathing row above the mascot whenever sky height permits.
            let qy = base_y.checked_sub(2).or_else(|| base_y.checked_sub(1))?;
            if qy < sky_top_y {
                return None;
            }
            let bubble = format!("‹ {} ›", rx.quip);
            let bw = bubble.width();
            let bx = pad.saturating_add((ww / 2).saturating_sub(bw / 2)).min(inner_w.saturating_sub(bw));
            Some((qy, bx, bubble, bw))
        })
    } else {
        None
    };

    // Floating autocomplete popup works even on short terminals (`ground_y > sky_top_y`).
    let mut popup_bounds: Option<(usize, usize)> = None;
    let popup_lines: Vec<(u16, usize, usize, String)> = if !ac_items.is_empty() && ground_y > sky_top_y {
        let max_body = ((ground_y - sky_top_y).saturating_sub(2) as usize).min(5).max(1);
        let sel = ac_selected.min(ac_items.len() - 1);
        let scroll = sel.saturating_sub(max_body.saturating_sub(1)).min(ac_items.len().saturating_sub(max_body));
        let vis = &ac_items[scroll..(scroll + max_body).min(ac_items.len())];
        let popup_w = inner_w.clamp(24, 58).min(inner_w);
        let inner_pw = popup_w.saturating_sub(2);
        let is_cmd = ac_items[0].is_command;
        let ac_rgb = if is_cmd { eye_rgb.as_str() } else { secondary_rgb.as_str() };
        let px = 2usize.min(inner_w.saturating_sub(popup_w));
        popup_bounds = Some((px, px + popup_w));
        let total_h = vis.len() + 2;
        let top_y = ground_y.saturating_sub(total_h as u16);

        let mut rows: Vec<(u16, usize, usize, String)> = Vec::with_capacity(total_h);
        let title = if is_cmd { " commands " } else { " plugins " };
        let up_ind = if scroll > 0 { "▲" } else { "─" };
        let dn_ind = if scroll + max_body < ac_items.len() { "▼" } else { "─" };
        let t_rem = inner_pw.saturating_sub(1 + title.width() + 1);
        rows.push((
            top_y,
            px,
            popup_w,
            format!("\x1b[38;2;{ac_rgb}m╭─{title}{}{up_ind}╮{reset}", "─".repeat(t_rem)),
        ));
        for (vi, item) in vis.iter().enumerate() {
            let abs_i = scroll + vi;
            let active = abs_i == sel;
            let name_col = 12usize.min(inner_pw.saturating_sub(2));
            let name_fit = truncate_display_width(&item.insert, name_col);
            let name_pad = format!("{name_fit}{}", " ".repeat(name_col.saturating_sub(name_fit.width())));
            let desc_max = inner_pw.saturating_sub(name_col + 4);
            let desc_fit: String = if desc_max > 1 {
                let mut s = String::new();
                let mut u = 0usize;
                let needs_ell = item.desc.width() > desc_max;
                for ch in item.desc.chars() {
                    let cw = ch.width().unwrap_or(1);
                    if needs_ell && u + cw + 1 > desc_max {
                        s.push('…');
                        u += 1;
                        break;
                    } else if !needs_ell && u + cw > desc_max {
                        break;
                    }
                    s.push(ch);
                    u += cw;
                }
                if u < desc_max {
                    s.push_str(&" ".repeat(desc_max - u));
                }
                s
            } else {
                " ".repeat(desc_max)
            };
            let body_ansi = if active {
                format!(
                    "\x1b[38;2;{ac_rgb}m│{reset}\x1b[48;2;{active_rgb};1;38;2;{ac_rgb}m▸ {name_pad}\x1b[0;48;2;{active_rgb};38;2;{main_rgb}m {desc_fit} {reset}\x1b[38;2;{ac_rgb}m│{reset}"
                )
            } else {
                format!(
                    "\x1b[38;2;{ac_rgb}m│{reset}  \x1b[38;2;{bright_rgb}m{name_pad}\x1b[38;2;{dim_rgb}m {desc_fit} {reset}\x1b[38;2;{ac_rgb}m│{reset}"
                )
            };
            rows.push((top_y + 1 + vi as u16, px, popup_w, body_ansi));
        }
        let footer = " up/dn · enter insert · esc ";
        let f_w = footer.width();
        let footer_shown = if 1 + f_w + 1 <= inner_pw { footer } else { " enter · esc " };
        let f_rem = inner_pw.saturating_sub(1 + footer_shown.width() + 1);
        rows.push((
            top_y + 1 + vis.len() as u16,
            px,
            popup_w,
            format!("\x1b[38;2;{ac_rgb}m╰─\x1b[38;2;{dim_rgb}m{footer_shown}\x1b[38;2;{ac_rgb}m{}{dn_ind}╯{reset}", "─".repeat(f_rem)),
        ));
        rows
    } else {
        Vec::new()
    };

    let walker_overlaps_popup = popup_bounds
        .is_some_and(|(p0, p1)| pad < p1 + 2 && pad + ww + 2 > p0);

    for sy in sky_top_y..ground_y {
        let mut row_s = String::with_capacity(inner_w * 2);
        let overlay: Option<(usize, usize, String)> = popup_lines
            .iter()
            .find(|(py, _, _, _)| *py == sy)
            .map(|(_, px, pw, line)| (*px, *pw, line.clone()))
            .or_else(|| if show_walker && !walker_overlaps_popup {
                if let Some((qy, bx, ref bubble, bw)) = quip_row {
                    if sy == qy {
                        return Some((bx, bw, format!("\x1b[38;2;{eye_rgb}m{bubble}{reset}")));
                    }
                }
                if sy >= base_y && sy < base_y + wh {
                    let row_i = (sy - base_y) as usize;
                    Some((pad, ww, walker_rows[row_i].clone()))
                } else if hop_off == 1 && sy == ground_y.saturating_sub(1) {
                    let dots = "·".repeat(ww.saturating_sub(2));
                    Some((pad, ww, format!(" \x1b[38;2;{dim_rgb}m{dots}{reset} ")))
                } else {
                    None
                }
            } else {
                None
            });

        if let Some((ox, ow, sprite)) = overlay {
            let left = format_sky_row_slice(sy as usize, inner_w, 0, ox, tick, seed, pal);
            let right_start = (ox + ow).min(inner_w);
            let right = if right_start < inner_w {
                format_sky_row_slice(sy as usize, inner_w, right_start, inner_w, tick, seed, pal)
            } else {
                String::new()
            };
            row_s.push_str(&left);
            row_s.push_str(&sprite);
            row_s.push_str(&right);
            push_framed_row(&mut buf, sy, &row_s, inner_w);
        } else {
            let sky = format_sky_row_slice(sy as usize, inner_w, 0, inner_w, tick, seed, pal);
            push_framed_row(&mut buf, sy, &sky, inner_w);
        }
    }

    if ground_y > 1 && ground_y < input_y {
        if let Some(n) = notice {
            let ns = truncate_display_width(n, inner_w.saturating_sub(4));
            let badge = format!("\x1b[38;2;{amber_rgb}m! {ns}{reset}");
            push_framed_row(&mut buf, ground_y, &badge, 2 + ns.width());
        } else {
            let mut g = String::with_capacity(inner_w * 2);
            for col in 0..inner_w {
                if (col + seed) % 19 == 0 {
                    g.push_str(&format!("\x1b[38;2;{dim_rgb}m╵{reset}"));
                } else if (col + seed) % 13 == 0 {
                    g.push_str(&format!("\x1b[38;2;{border_rgb}m·{reset}"));
                } else {
                    g.push_str(&format!("\x1b[38;2;{divider_rgb}m─{reset}"));
                }
            }
            push_framed_row(&mut buf, ground_y, &g, inner_w);
        }
    }

    // Input row
    let (in_str, in_w) = match voice_state {
        BarVoiceState::Downloading { progress, .. } => {
            let (stage, dl, tot, pct) = progress.snapshot();
            let filled = (pct.min(100) as usize * 10) / 100;
            let bar = format!("{}{}", "█".repeat(filled), "░".repeat(10 - filled));
            let full_plain = format!("↓ {stage} {bar} {pct}% ({:.1}/{:.1} MB)", dl as f64 / (1024.0 * 1024.0), tot as f64 / (1024.0 * 1024.0));
            if full_plain.width() <= inner_w {
                let s = format!("\x1b[1;38;2;{red_rgb}m↓ {stage}{reset} \x1b[38;2;{eye_rgb}m{bar}{reset} {pct}% ({:.1}/{:.1} MB)", dl as f64 / (1024.0 * 1024.0), tot as f64 / (1024.0 * 1024.0));
                (s, full_plain.width())
            } else {
                let compact = truncate_display_width(&format!("↓ {stage} {pct}%"), inner_w);
                let cw = compact.width();
                (format!("\x1b[1;38;2;{red_rgb}m{compact}{reset}"), cw)
            }
        }
        BarVoiceState::Recording { recorder, started_at } => {
            let bars = recorder.equalizer_bars();
            let eq = render_waveform_ansi(&bars, tick);
            let secs = started_at.elapsed().as_secs();
            let timer = format!("● {}:{:02}", secs / 60, secs % 60);
            let full_w = timer.width() + 1 + strip_ansi_width(&eq) + 1 + "listening...".len();
            if full_w <= inner_w {
                let s = format!("\x1b[1;38;2;{red_rgb}m{timer}{reset} {eq}{reset} \x1b[38;2;{muted_rgb}mlistening...{reset}");
                (s, full_w)
            } else if timer.width() + 1 + strip_ansi_width(&eq) <= inner_w {
                let s = format!("\x1b[1;38;2;{red_rgb}m{timer}{reset} {eq}{reset}");
                let sw = timer.width() + 1 + strip_ansi_width(&eq);
                (s, sw)
            } else {
                let compact = truncate_display_width(&format!("{timer} listening..."), inner_w);
                let cw = compact.width();
                (format!("\x1b[1;38;2;{red_rgb}m{compact}{reset}"), cw)
            }
        }
        BarVoiceState::Transcribing { .. } => {
            let txt = truncate_display_width("transcribing...", inner_w);
            let tw = txt.width();
            (format!("\x1b[38;2;{body_rgb}m{txt}{reset}"), tw)
        }
        BarVoiceState::Idle => {
            let placeholder = if profile == AgentProfile::Coder {
                "ask anything, /persistent, /swarm, or @playtest..."
            } else {
                "ask anything, /research, or @mcp..."
            };
            let p_avail = inner_w.saturating_sub(4);
            if state.is_empty() {
                let cur = if (tick / 7) % 2 == 0 {
                    format!("\x1b[38;2;{eye_rgb}m▏{reset}")
                } else {
                    " ".to_string()
                };
                let ph = truncate_display_width(placeholder, p_avail.saturating_sub(1));
                let pw = 3 + ph.width();
                (format!("\x1b[1;38;2;{body_rgb}m»{reset} {cur}\x1b[38;2;{dim_rgb}m{ph}{reset}"), pw)
            } else {
                let segs = state.visible_segments(p_avail.max(4));
                let mut s = format!("\x1b[1;38;2;{body_rgb}m»{reset} ");
                let mut uw = 2usize;
                if segs.2 {
                    s.push_str(&format!("\x1b[38;2;{dim_rgb}m‹{reset}"));
                    uw += 1;
                }
                for seg in &segs.0 {
                    match seg {
                        DisplaySegment::Text(t) => {
                            uw += t.width();
                            s.push_str(&format!("\x1b[38;2;{bright_rgb}m{t}{reset}"));
                        }
                        DisplaySegment::PasteBadge(b) => {
                            uw += b.width();
                            s.push_str(&format!("\x1b[38;2;{secondary_rgb};48;2;{card_rgb}m{b}{reset}"));
                        }
                    }
                }
                s.push_str(&format!("\x1b[38;2;{eye_rgb}m▏{reset}"));
                uw += 1;
                for seg in &segs.1 {
                    match seg {
                        DisplaySegment::Text(t) => {
                            uw += t.width();
                            s.push_str(&format!("\x1b[38;2;{bright_rgb}m{t}{reset}"));
                        }
                        DisplaySegment::PasteBadge(b) => {
                            uw += b.width();
                            s.push_str(&format!("\x1b[38;2;{secondary_rgb};48;2;{card_rgb}m{b}{reset}"));
                        }
                    }
                }
                (s, uw)
            }
        }
    };
    push_framed_row(&mut buf, input_y, &in_str, in_w);

    // Controls dock rows (includes approval mode badge via alt+a)
    let eff_lbl = if effort_supported { effort.display_name() } else { "n/a" };
    let appr_lbl = approval_mode.display_name();
    let appr_rgb = match approval_mode {
        ApprovalMode::Review => amber_rgb.as_str(),
        ApprovalMode::Auto => secondary_rgb.as_str(),
        ApprovalMode::Turbo => red_rgb.as_str(),
    };
    let y1 = input_y + 1;
    let ver = format!("v{}", env!("CARGO_PKG_VERSION"));
    if inner_w >= 72 {
        let col1_w = 20usize;
        let model_max = inner_w.saturating_sub(62).clamp(14, 28);
        let appr_chip = format!("alt+a {appr_lbl}");
        let voice_key_pad = format!("{voice_badge:<6}");
        let right1_w = voice_key_pad.width() + 1 + "voice".len();
        let right2_w = 6 + 1 + "settings".len();
        let right_col_w = right1_w.max(right2_w);
        let show_ver = inner_w >= col1_w + 8 + model_max + 2 + appr_chip.len() + 2 + right_col_w + 2 + ver.len();
        let ver_reserve = if show_ver { ver.len() + 2 } else { 0 };
        let col2_w = inner_w.saturating_sub(col1_w + right_col_w + ver_reserve + 2);
        let m_shown = short_model_label(model_tag, col2_w.saturating_sub(8).clamp(12, model_max));

        let p_lbl = profile.display_name();
        let used1_c1 = 7 + p_lbl.len();
        let gap1_c1 = col1_w.saturating_sub(used1_c1).max(2);
        let used1_c2 = 8 + m_shown.width();
        let left1_plain = used1_c1 + gap1_c1 + used1_c2;
        let right1_target = if show_ver {
            inner_w.saturating_sub(right_col_w + ver_reserve)
        } else {
            inner_w.saturating_sub(right_col_w)
        };
        let gap1_r = right1_target.saturating_sub(left1_plain).max(2);
        let r1 = format!(
            "\x1b[38;2;{muted_rgb}mtab{reset}    \x1b[1;38;2;{body_rgb}m{p_lbl}{reset}{}\x1b[38;2;{muted_rgb}mctrl+k{reset}  \x1b[38;2;{main_rgb}m{m_shown}{reset}{}\x1b[38;2;{red_rgb}m{voice_key_pad}{reset} \x1b[38;2;{dim_rgb}mvoice{reset}",
            " ".repeat(gap1_c1),
            " ".repeat(gap1_r),
        );
        push_framed_row(&mut buf, y1, &r1, left1_plain + gap1_r + right1_w);

        let used2_c1 = 7 + sub_lbl.len();
        let gap2_c1 = col1_w.saturating_sub(used2_c1).max(2);
        let used2_c2 = 8 + eff_lbl.len() + 2 + appr_chip.len();
        let left2_plain = used2_c1 + gap2_c1 + used2_c2;
        let show_appr = left2_plain + 2 <= right1_target;
        let left2_eff_w = if show_appr { left2_plain } else { used2_c1 + gap2_c1 + 8 + eff_lbl.len() };
        let gap2_r = right1_target.saturating_sub(left2_eff_w).max(2);
        let appr_ansi = if show_appr {
            format!("  \x1b[38;2;{muted_rgb}malt+a{reset} \x1b[38;2;{appr_rgb}m{appr_lbl}{reset}")
        } else {
            String::new()
        };
        let mut r2 = format!(
            "\x1b[38;2;{muted_rgb}mctrl+g{reset} \x1b[38;2;{sub_fg}m{sub_lbl}{reset}{}\x1b[38;2;{muted_rgb}mctrl+t{reset}  \x1b[38;2;{soft_rgb}m{eff_lbl}{reset}{appr_ansi}{}\x1b[38;2;{muted_rgb}mctrl+p{reset} \x1b[38;2;{dim_rgb}msettings{reset}",
            " ".repeat(gap2_c1),
            " ".repeat(gap2_r),
        );
        let mut r2_w = left2_eff_w + gap2_r + right2_w;
        if show_ver {
            let vgap = inner_w.saturating_sub(r2_w + ver.len());
            r2.push_str(&format!("{}\x1b[38;2;{dim_rgb}m{ver}{reset}", " ".repeat(vgap)));
            r2_w = inner_w;
        }
        push_framed_row(&mut buf, y1 + 1, &r2, r2_w);
    } else if inner_w >= 44 {
        let r1_plain = format!("tab {}  ctrl+g {sub_lbl}  alt+a {appr_lbl}", profile.display_name());
        let r1 = if r1_plain.width() <= inner_w {
            format!("\x1b[38;2;{muted_rgb}mtab{reset} \x1b[1;38;2;{body_rgb}m{}{reset}  \x1b[38;2;{muted_rgb}mctrl+g{reset} \x1b[38;2;{sub_fg}m{sub_lbl}{reset}  \x1b[38;2;{muted_rgb}malt+a{reset} \x1b[38;2;{appr_rgb}m{appr_lbl}{reset}", profile.display_name())
        } else {
            format!("\x1b[38;2;{muted_rgb}mtab{reset} \x1b[1;38;2;{body_rgb}m{}{reset} \x1b[38;2;{muted_rgb}m^g{reset} \x1b[38;2;{sub_fg}m{sub_lbl}{reset} \x1b[38;2;{muted_rgb}m!a{reset} \x1b[38;2;{appr_rgb}m{appr_lbl}{reset}", profile.display_name())
        };
        let r2 = format!("\x1b[38;2;{muted_rgb}mctrl+k{reset} model  \x1b[38;2;{muted_rgb}mctrl+t{reset} {eff_lbl}");
        let r3 = format!("\x1b[38;2;{red_rgb}m{voice_badge}{reset} voice  \x1b[38;2;{muted_rgb}mctrl+p{reset} settings");
        push_framed_row(&mut buf, y1, &r1, strip_ansi_width(&r1));
        push_framed_row(&mut buf, y1 + 1, &r2, strip_ansi_width(&r2));
        push_framed_row(&mut buf, y1 + 2, &r3, strip_ansi_width(&r3));
    } else {
        let r1 = format!("\x1b[38;2;{muted_rgb}mtab{reset} {}  \x1b[38;2;{appr_rgb}m{appr_lbl}{reset}", profile.display_name());
        let r2 = format!("\x1b[38;2;{muted_rgb}m^k{reset} mdl  \x1b[38;2;{muted_rgb}m^t{reset} {eff_lbl}  \x1b[38;2;{muted_rgb}m^p{reset} cfg");
        push_framed_row(&mut buf, y1, &r1, strip_ansi_width(&r1));
        push_framed_row(&mut buf, y1 + 1, &r2, strip_ansi_width(&r2));
    }

    // Padding row between dock and bottom border (if any)
    for py in (y1 + dock_rows)..h.saturating_sub(1) {
        push_framed_row(&mut buf, py, "", 0);
    }

    // Bottom rounded border
    let _ = write!(
        buf,
        "\x1b[{};1H{border_col}╰{}╯\x1b[0m\x1b[?2026l",
        h,
        "─".repeat(w_us.saturating_sub(2))
    );

    let mut stdout = io::stdout();
    let _ = stdout.write_all(buf.as_bytes());
    let _ = stdout.flush();
}

fn strip_ansi_width(s: &str) -> usize {
    let mut w = 0usize;
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            if let Some(next) = chars.next() {
                if next == '[' {
                    for c2 in chars.by_ref() {
                        if ('@'..='~').contains(&c2) {
                            break;
                        }
                    }
                }
            }
        } else {
            w += ch.width().unwrap_or(1);
        }
    }
    w
}

/// Computes deterministic star positions across the full sky row so slices never teleport.
fn format_sky_row_slice(
    row_idx: usize,
    full_width: usize,
    slice_start: usize,
    slice_end: usize,
    tick: usize,
    seed: usize,
    pal: crate::config::ThemePalette,
) -> String {
    let end = slice_end.min(full_width);
    if slice_start >= end {
        return String::new();
    }
    let target = (full_width / 15).clamp(2, 5);
    let usable = full_width.saturating_sub(2).max(1);
    let mut stars: Vec<(usize, usize)> = Vec::with_capacity(target);
    for slot in 0..target {
        let mut z = (seed as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)
            ^ (row_idx as u64).wrapping_mul(0xbf58_476d_1ce4_e5b9)
            ^ (slot as u64).wrapping_mul(0x94d0_49bb_1331_11eb)
            ^ 0x517c_c1b7_2722_0a95;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        let h = z ^ (z >> 31);
        if (h >> 48) % 4 == 0 && !(stars.is_empty() && slot + 1 == target) {
            continue;
        }
        let seg_start = (slot * usable) / target;
        let seg_end = (((slot + 1) * usable) / target).max(seg_start + 1);
        let seg_w = (seg_end - seg_start).max(1);
        let col = 1 + seg_start + ((h as usize) % seg_w);
        if stars.last().is_some_and(|&(prev, _)| col < prev + 10) {
            continue;
        }
        if col < full_width {
            stars.push((col, ((h >> 16) as usize) % 48));
        }
    }

    let mut out = String::new();
    let mut cur = slice_start;
    let (br, bg, bb) = pal.bg;
    for (col, off) in stars {
        if col < slice_start || col >= end {
            continue;
        }
        if col > cur {
            out.push_str(&" ".repeat(col - cur));
        }
        let phase = (tick + off) % 48;
        let (glyph, (sr, sg, sb)) = match phase {
            0 | 47 => ("✦", pal.star_hi),
            1 | 2 | 45 | 46 => ("✧", pal.star_mid),
            3..=6 | 41..=44 => ("∙", pal.star_lo),
            _ => ("·", pal.border),
        };
        out.push_str(&format!("\x1b[38;2;{sr};{sg};{sb};48;2;{br};{bg};{bb}m{glyph}\x1b[0;48;2;{br};{bg};{bb}m"));
        cur = col + 1;
    }
    if cur < end {
        out.push_str(&" ".repeat(end - cur));
    }
    out
}

#[cfg(test)]
fn format_sky_row(
    row_idx: usize,
    width: usize,
    tick: usize,
    seed: usize,
    skip_range: Option<(usize, usize)>,
    pal: crate::config::ThemePalette,
) -> String {
    match skip_range {
        Some((s0, s1)) => {
            let mut out = format_sky_row_slice(row_idx, width, 0, s0.min(width), tick, seed, pal);
            out.push_str(&" ".repeat(s1.min(width).saturating_sub(s0.min(width))));
            out.push_str(&format_sky_row_slice(row_idx, width, s1.min(width), width, tick, seed, pal));
            out
        }
        None => format_sky_row_slice(row_idx, width, 0, width, tick, seed, pal),
    }
}

fn truncate_display_width(s: &str, max_cols: usize) -> String {
    if max_cols == 0 {
        return String::new();
    }
    if s.width() <= max_cols {
        return s.to_string();
    }
    let mut out = String::new();
    let mut used = 0usize;
    for ch in s.chars() {
        let cw = ch.width().unwrap_or(1);
        if used + cw + 1 > max_cols {
            out.push('…');
            break;
        }
        out.push(ch);
        used += cw;
    }
    out
}

fn short_model_label(model_tag: &str, max_cols: usize) -> String {
    let base = model_tag.rsplit('/').next().unwrap_or(model_tag);
    if base.width() <= max_cols {
        return base.to_string();
    }
    if max_cols <= 1 {
        return "…".to_string();
    }
    let mut out = String::new();
    let mut used = 0usize;
    for ch in base.chars() {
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

fn is_ctrl(key: &KeyEvent, ch: char) -> bool {
    key.modifiers.contains(KeyModifiers::CONTROL)
        && matches!(key.code, KeyCode::Char(c) if cyrillic_to_latin_qwerty(c).eq_ignore_ascii_case(&ch))
}

fn is_alt(key: &KeyEvent, ch: char) -> bool {
    key.modifiers.contains(KeyModifiers::ALT)
        && matches!(key.code, KeyCode::Char(c) if cyrillic_to_latin_qwerty(c).eq_ignore_ascii_case(&ch))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_cyrillic_editing_and_cursor_moves() {
        let mut s = PromptLineState::new(None);
        for c in "установи тг".chars() {
            s.insert(c);
        }
        assert_eq!(s.text(), "установи тг");
        s.backspace();
        s.backspace();
        assert_eq!(s.text(), "установи ");
        for c in "телеграм".chars() {
            s.insert(c);
        }
        assert_eq!(s.text(), "установи телеграм");

        s.move_home();
        assert_eq!(s.cursor, 0);
        s.move_end();
        assert_eq!(s.cursor, "установи телеграм".chars().count());

        s.delete_word_back();
        assert_eq!(s.text(), "установи ");

        s.clear();
        assert!(s.is_empty());
    }

    #[test]
    fn mid_string_insertion_and_delete() {
        let mut s = PromptLineState::new(Some("kiko linux"));
        s.move_home();
        for _ in 0..4 {
            s.move_right();
        }
        s.insert('!');
        assert_eq!(s.text(), "kiko! linux");
        s.move_left();
        s.delete();
        assert_eq!(s.text(), "kiko linux");
    }

    #[test]
    fn visible_window_scrolls_horizontally_and_preserves_full_text() {
        let long_ascii = "check if cpu turbo boost is enabled and what scaling governor is active across all cores right now please";
        let s = PromptLineState::new(Some(long_ascii));
        let (before, after, scrolled) = s.visible_window(24);
        assert!(scrolled);
        assert!(after.is_empty());
        let width_used: usize = usize::from(scrolled)
            + before.chars().map(|c| c.width().unwrap_or(1)).sum::<usize>()
            + 1;
        assert!(width_used <= 24);
        assert!(before.ends_with("please"));
        assert_eq!(s.text(), long_ascii);

        let long_ru = "проверь включен ли турбо буст на процессоре и какой сейчас активен регулятор частоты";
        let sr = PromptLineState::new(Some(long_ru));
        let (rb, ra, rscrolled) = sr.visible_window(20);
        assert!(rscrolled);
        assert!(ra.is_empty());
        let rw: usize = usize::from(rscrolled)
            + rb.chars().map(|c| c.width().unwrap_or(1)).sum::<usize>()
            + 1;
        assert!(rw <= 20);
        assert!(rb.ends_with("частоты"));
        assert_eq!(sr.text(), long_ru);
    }

    #[test]
    fn walker_roams_calmly_hops_winks_and_watches_cursor() {
        assert!(!can_show_walker(false, 80, 24));
        assert!(!can_show_walker(true, 30, 24));
        assert!(!can_show_walker(true, 80, 8));
        assert!(can_show_walker(true, 80, 24));

        // Calm roaming visits both Stroll and Rest modes and performs micro-hops while staying in bounds
        let mut w = WalkerState::new(0x1234_5678, 12, 80);
        let mut saw_stroll = false;
        let mut saw_rest = false;
        let mut saw_hop = false;
        let mut distinct = std::collections::BTreeSet::new();
        for t in 1..=600 {
            w.step(80, t);
            assert!((1..=70).contains(&w.x), "out of bounds: {}", w.x);
            distinct.insert(w.x);
            match w.mode {
                WalkerMode::Stroll { .. } => saw_stroll = true,
                WalkerMode::Rest { .. } => saw_rest = true,
            }
            if w.hopping {
                saw_hop = true;
            }
        }
        assert!(saw_stroll && saw_rest);
        assert!(saw_hop || distinct.len() >= 10);
        assert!(distinct.len() >= 10, "buddy barely moved: {}", distinct.len());

        // Expressions: hop, wink, and cursor gaze
        let hopping = WalkerState {
            x: 20,
            mode: WalkerMode::Rest {
                ticks_left: 20,
                pose: IdlePose::Hop,
                double_hop: false,
            },
            hopping: true,
            reaction: None,
            pose_elapsed: 5,
            rng: 1,
        };
        assert_eq!(walker_expression(&hopping, 5, 0), ("^‿^", "▘   ▝"));

        let winking = WalkerState {
            x: 20,
            mode: WalkerMode::Rest {
                ticks_left: 20,
                pose: IdlePose::Wink,
                double_hop: false,
            },
            hopping: false,
            reaction: None,
            pose_elapsed: 8,
            rng: 1,
        };
        assert_eq!(walker_expression(&winking, 50, 0).0, "•‿-");

        let watching = WalkerState {
            x: 10,
            mode: WalkerMode::Stroll {
                goal_x: 2,
                step_period: 2,
                walked_steps: 0,
            },
            hopping: false,
            reaction: None,
            pose_elapsed: 0,
            rng: 1,
        };
        assert_eq!(walker_expression(&watching, 40, 0).0, "►_►");
        assert_eq!(walker_expression(&watching, 2, 0).0, "◄_◄");
        assert_eq!(walker_expression(&watching, 14, 0).0, "◓_◓");

        // Symmetric vertical-tuck 4-phase stride
        let stride: Vec<&str> = [0, 3, 6, 9]
            .iter()
            .map(|&t| walker_expression(&watching, 14, t).1)
            .collect();
        assert_eq!(stride, vec!["▘  ▝▀", "▀▘ ▝▀", "▀▘  ▝", "▀▘ ▝▀"]);

        // Wide-terminal (160 cols) roaming reaches near both left and right edges.
        let mut wide = WalkerState::new(0xDEAD_BEEF_1234, 80, 160);
        let mut min_x = wide.x;
        let mut max_x = wide.x;
        for t in 1..=2000 {
            wide.step(160, t);
            assert!((1..=150).contains(&wide.x), "wide out of bounds: {}", wide.x);
            min_x = min_x.min(wide.x);
            max_x = max_x.max(wide.x);
        }
        assert!(min_x <= 25, "did not roam near left edge: min_x={min_x}");
        assert!(max_x >= 125, "did not roam near right edge: max_x={max_x}");
    }

    #[test]
    fn paste_badge_collapses_long_and_multiline_text_and_preserves_full_content() {
        let mut s = PromptLineState::new(Some("check "));
        s.insert_paste("short paste".to_string());
        assert_eq!(s.text(), "check short paste");
        assert_eq!(s.tokens.len(), "check short paste".chars().count());

        let mut s2 = PromptLineState::new(Some("fix: "));
        let long = "x".repeat(140);
        s2.insert_paste(long.clone());
        assert_eq!(s2.text(), format!("fix: {long}"));
        let (before, after, _) = s2.visible_segments(40);
        assert!(after.is_empty());
        assert!(before.iter().any(|seg| matches!(seg, DisplaySegment::PasteBadge(b) if b == " 140 chars ")));
        let total_w: usize = before.iter().map(DisplaySegment::width).sum::<usize>() + 1;
        assert!(total_w <= 40);

        // Single backspace removes the entire paste pill
        s2.backspace();
        assert_eq!(s2.text(), "fix: ");

        // Multiline short paste also collapses into a badge
        s2.insert_paste("line1\nline2".to_string());
        let (b2, _, _) = s2.visible_segments(40);
        assert!(b2.iter().any(|seg| matches!(seg, DisplaySegment::PasteBadge(b) if b == " 11 chars ")));
        assert_eq!(s2.text(), "fix: line1\nline2");
    }

    #[test]
    fn walker_stays_in_bounds_across_narrow_and_wide_terminals() {
        for width in [15usize, 24, 40, 80, 120, 200] {
            let mut w = WalkerState::new(0x1234_5678, 10, width);
            let max_allowed = width.saturating_sub(10).max(1) as isize;
            for t in 1..=400 {
                w.step(width, t);
                assert!(w.x >= 0 && w.x <= max_allowed, "x={} out of 0..={max_allowed} at width={width}", w.x);
            }
        }
    }

    #[test]
    fn prompt_line_state_utf8_cyrillic_emoji_editing() {
        let mut s = PromptLineState::new(Some("привет 🚀 мир"));
        s.move_left();
        s.move_left();
        s.move_left();
        s.backspace();
        assert!(s.text().contains("🚀"));
        s.clear();
        assert!(s.is_empty());
        assert_eq!(s.text(), "");
        // Cyrillic paste badge uses char count, not UTF-8 byte count
        let cyr = "привет ".repeat(20);
        s.insert_paste(cyr.clone());
        let expected_chars = cyr.chars().count();
        let (before, _, _) = s.visible_segments(40);
        assert!(before.iter().any(|seg| matches!(seg, DisplaySegment::PasteBadge(b) if b == &format!(" {expected_chars} chars "))));
        assert_eq!(s.text(), cyr);
    }

    #[test]
    fn sky_row_is_deterministic_and_bounded() {
        let pal = UiTheme::default().theme_palette();
        for width in [12usize, 30, 80, 160] {
            let r1 = format_sky_row(2, width, 10, 77, Some((10, 22)), pal);
            let r2 = format_sky_row(2, width, 10, 77, Some((10, 22)), pal);
            assert_eq!(r1, r2);
        }
    }

    #[test]
    fn short_model_label_strips_provider_and_truncates_utf8_safely() {
        assert_eq!(short_model_label("openrouter/gpt-4.1", 20), "gpt-4.1");
        assert_eq!(
            short_model_label("nvidia/nemotron-3.5-super-vl:free", 14),
            "nemotron-3.5-…"
        );
        assert_eq!(short_model_label("org/модель-длинная", 7), "модель…");
        assert_eq!(short_model_label("gpt-4.1", 1), "…");
    }

    #[test]
    fn autocomplete_is_sorted_filtered_and_replaces_mid_prompt_token() {
        let asst_slash = autocomplete_candidates("/", AgentProfile::Assistant);
        let asst_names: Vec<&str> = asst_slash.iter().map(|i| i.insert.as_str()).collect();
        assert_eq!(asst_names, vec!["/remember", "/research", "/swarm"]);
        assert!(!asst_names.contains(&"/persistent"));
        assert!(!asst_names.contains(&"/revert"));

        let all_slash = autocomplete_candidates("/", AgentProfile::Coder);
        let slash_names: Vec<&str> = all_slash.iter().map(|i| i.insert.as_str()).collect();
        assert_eq!(slash_names, vec!["/persistent", "/remember", "/research", "/revert", "/swarm"]);

        let p_hits = autocomplete_candidates("/p", AgentProfile::Coder);
        assert_eq!(
            p_hits.iter().map(|i| i.insert.as_str()).collect::<Vec<_>>(),
            vec!["/persistent"]
        );

        let plugins = autocomplete_candidates("@", AgentProfile::Coder);
        let names: Vec<&str> = plugins.iter().map(|i| i.insert.as_str()).collect();
        assert!(!names.contains(&"@swarm"));
        assert!(!names.contains(&"@research"));
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names, sorted, "@ plugins must be alphabetically sorted");

        let r_hits = autocomplete_candidates("/r", AgentProfile::Coder);
        assert_eq!(
            r_hits.iter().map(|i| i.insert.as_str()).collect::<Vec<_>>(),
            vec!["/remember", "/research", "/revert"]
        );

        let mut s = PromptLineState::new(Some("/swarm /res"));
        let (start, tok) = s.active_token_before_cursor().unwrap();
        assert_eq!(tok, "/res");
        let hits = autocomplete_candidates(&tok, AgentProfile::Coder);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].insert, "/research");
        s.replace_token_before_cursor(start, &hits[0].insert);
        assert_eq!(s.text(), "/swarm /research ");
        assert!(s.active_token_before_cursor().is_none());
    }
}
