use super::{UiError, UiResult, ALT_SCREEN_ACTIVE, RAW_MODE_ACTIVE};
use crate::config::{
    cycle_effort_in, cyrillic_to_latin_qwerty, hotkey_badge, matches_hotkey, AgentMode,
    AgentProfile, AssistantDepth, CoderSubMode, Config, ProviderKind, ReasoningEffort,
    VoiceConfig,
};
use crate::llm::models::{fallback_effort_spec, fetch_model_effort_spec};
use crate::memory::{MemoryStore, MemoryTier};
use crate::voice::{
    active_engine_path, ensure_voice_ready, is_voice_ready, render_waveform_ansi, transcribe_wav,
    AudioRecorder, DownloadProgress,
};
use crossterm::cursor::{Hide, MoveTo, Show};
use crossterm::event::{
    poll, read, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEvent,
    KeyEventKind, KeyModifiers,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, size as term_size, Clear, ClearType, EnterAlternateScreen,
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
    OpenUndo(u16),
    OpenSessions(u16),
    OpenPlugins(u16),
    RunUpdate,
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
    #[allow(dead_code)]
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

#[allow(dead_code)]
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

/// Calm, lifelike buddy state below the prompt bar.
/// Roams across the full terminal width (even when stretched), pauses peacefully to watch the
/// Restrained reaction triggered solely when the user switches a control button.
#[derive(Debug, Clone)]
pub struct MascotReaction {
    pub quip: &'static str,
    pub eyes: &'static str,
    pub ticks_left: usize,
}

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
            eyes: "▾_▾",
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

/// Same in-place prompt bar with persistent mode/effort/always-search toggles,
/// slash commands (`/settings`, `/model`, `/remember`, `/undo`, `/update`), voice dictation,
/// pipe badge, and the cozy moonlit walker scene below.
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
    read_inline_action_with_toggles(
        distro_tag,
        model_tag,
        prefill,
        show_mascot,
        voice_cfg,
        fixed_origin_y,
        &mut profile,
        &mut depth,
        &mut coder_mode,
        &mut effort,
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
) -> UiResult<PromptBarAction> {
    let model_tag = cfg.model.clone();
    let show_mascot = cfg.ui.show_mascot;
    let voice_cfg = cfg.voice.clone();
    let mut profile = cfg.profile;
    let mut depth = cfg.assistant_depth;
    let mut coder_mode = cfg.coder_mode;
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
        None,
        show_mascot,
        &voice_cfg,
        fixed_origin_y,
        &mut profile,
        &mut depth,
        &mut coder_mode,
        &mut effort,
        initial_allowed,
        bg_target,
        pipe_lines,
        true,
    )
    .await;
    if profile != cfg.profile
        || depth != cfg.assistant_depth
        || coder_mode != cfg.coder_mode
        || effort != cfg.reasoning_effort
    {
        cfg.profile = profile;
        cfg.set_assistant_depth(depth);
        cfg.coder_mode = coder_mode;
        cfg.reasoning_effort = effort;
        let _ = cfg.save();
    }
    res
}

#[allow(clippy::too_many_arguments)]
async fn read_inline_action_with_toggles(
    distro_tag: &str,
    model_tag: &str,
    prefill: Option<&str>,
    show_mascot: bool,
    voice_cfg: &VoiceConfig,
    _fixed_origin_y: Option<u16>,
    profile: &mut AgentProfile,
    depth: &mut AssistantDepth,
    coder_mode: &mut CoderSubMode,
    effort: &mut ReasoningEffort,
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
    let mut walker = WalkerState::new(seed, (init_w as isize / 3).max(4), init_w as usize);
    let mut voice_state = BarVoiceState::Idle;
    let mut status_notice: Option<(String, Instant)> = None;
    let voice_badge = hotkey_badge(&voice_cfg.hotkey);
    let mut effort_fetch_task = effort_fetch_target.map(|(prov, base, key, mdl)| {
        tokio::spawn(async move {
            let spec = fetch_model_effort_spec(prov, &base, key.as_deref(), &mdl).await;
            (mdl, spec)
        })
    });

    let persist_toggles = |p: AgentProfile, d: AssistantDepth, cm: CoderSubMode, e: ReasoningEffort| {
        if persist_on_toggle {
            if let Ok(Some(mut disk_cfg)) = Config::load() {
                disk_cfg.profile = p;
                disk_cfg.set_assistant_depth(d);
                disk_cfg.coder_mode = cm;
                disk_cfg.reasoning_effort = e;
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
                effort_supported: bool,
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
            effort_supported,
            show_mascot,
            &voice_badge,
            pipe_lines,
            seed as usize,
            w,
            h,
            tick,
        );
    };

    draw(0, &state, &voice_state, None, &walker, *profile, *depth, *coder_mode, *effort, allowed_efforts.len() > 1, init_w, init_h, tick);

    loop {
        if let Some((_, expires)) = &status_notice {
            if Instant::now() >= *expires {
                status_notice = None;
            }
        }

        if let Some(ref task) = effort_fetch_task {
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
            Duration::from_millis(75)
                .saturating_sub(last_anim.elapsed())
                .max(Duration::from_millis(10))
        };
        let got_ev = poll(wait_ms);
        match got_ev {
            Ok(true) => {
                let Ok(ev) = read() else { continue };
                let Event::Key(key) = ev else {
                    match ev {
                        Event::Paste(text) if matches!(voice_state, BarVoiceState::Idle) => {
                            state.insert_paste(text);
                        }
                        Event::Resize(w, _h) => {
                            walker.clamp_to_width(w as usize);
                        }
                        _ => {}
                    }
                    let (w, h) = term_size().unwrap_or((80, 24));
                    if last_anim.elapsed() >= Duration::from_millis(75) {
                        tick = tick.wrapping_add(1);
                        last_anim = Instant::now();
                        if !matches!(voice_state, BarVoiceState::Recording { .. }) {
                            walker.step(w.saturating_sub(4) as usize, tick);
                        }
                    }
                    draw(0, &state, &voice_state, status_notice.as_ref().map(|(s, _)| s.as_str()), &walker, *profile, *depth, *coder_mode, *effort, allowed_efforts.len() > 1, w, h, tick);
                    continue;
                };
                if key.kind == KeyEventKind::Release {
                    continue;
                }

                if is_ctrl(&key, 'c') {
                    match std::mem::replace(&mut voice_state, BarVoiceState::Idle) {
                        BarVoiceState::Recording { recorder, .. } => recorder.cancel(),
                        BarVoiceState::Downloading { task, .. } => task.abort(),
                        BarVoiceState::Transcribing { task } => task.abort(),
                        BarVoiceState::Idle => {}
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
                        if key.code == KeyCode::Esc && state.is_empty() {
                            guard.restore();
                            return Err(UiError::Cancelled);
                        }
                        if is_ctrl(&key, 'p') {
                            if let Some(t) = effort_fetch_task.take() {
                                t.abort();
                            }
                            guard.restore();
                            return Ok(PromptBarAction::OpenSettings(0));
                        }
                        if is_ctrl(&key, 'k') {
                            if let Some(t) = effort_fetch_task.take() {
                                t.abort();
                            }
                            guard.restore();
                            return Ok(PromptBarAction::OpenModel(0));
                        }
                        if key.code == KeyCode::Tab || key.code == KeyCode::BackTab {
                            *profile = profile.toggle();
                            walker.trigger_reaction(profile.display_name());
                            persist_toggles(*profile, *depth, *coder_mode, *effort);
                        } else if is_ctrl(&key, 'g') || is_alt(&key, 'm') {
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
                            persist_toggles(*profile, *depth, *coder_mode, *effort);
                        } else if is_ctrl(&key, 't') || is_alt(&key, 'e') {
                            if allowed_efforts.len() <= 1 {
                                *effort = ReasoningEffort::Default;
                                status_notice = Some((
                                    "effort not supported by model".to_string(),
                                    Instant::now() + Duration::from_secs(2),
                                ));
                            } else {
                                *effort = cycle_effort_in(*effort, &allowed_efforts);
                                walker.trigger_reaction(effort.display_name());
                                persist_toggles(*profile, *depth, *coder_mode, *effort);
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
                                let progress = DownloadProgress::new(voice_cfg.model.display_name());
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
                                    if let Some(fact) = parse_remember_command(&query) {
                                        let mut mem = MemoryStore::load();
                                        mem.save_fact(fact, MemoryTier::Core, None);
                                        let _ = mem.save();
                                        state.clear();
                                        status_notice = Some((
                                            "saved to memory".to_string(),
                                            Instant::now() + Duration::from_secs(2),
                                        ));
                                    } else if !query.is_empty() {
                                        guard.restore();
                                        if query.eq_ignore_ascii_case("/settings")
                                            || query.eq_ignore_ascii_case("/config")
                                        {
                                            return Ok(PromptBarAction::OpenSettings(0));
                                        }
                                        if query.eq_ignore_ascii_case("/model")
                                            || query.eq_ignore_ascii_case("/models")
                                        {
                                            return Ok(PromptBarAction::OpenModel(0));
                                        }
                                        if query.eq_ignore_ascii_case("/undo") {
                                            return Ok(PromptBarAction::OpenUndo(0));
                                        }
                                        if query.eq_ignore_ascii_case("/sessions") {
                                            return Ok(PromptBarAction::OpenSessions(0));
                                        }
                                        if query.eq_ignore_ascii_case("/plugins") {
                                            return Ok(PromptBarAction::OpenPlugins(0));
                                        }
                                        if query.eq_ignore_ascii_case("/update") {
                                            return Ok(PromptBarAction::RunUpdate);
                                        }
                                        return Ok(PromptBarAction::Query(PromptBarResult {
                                            query,
                                            origin_y: 0,
                                        }));
                                    }
                                }
                                _ => {
                                    state.handle_key(&key);
                                }
                            }
                        }
                    }
                }

                let (w, h) = term_size().unwrap_or((80, 24));
                if last_anim.elapsed() >= Duration::from_millis(75) {
                    tick = tick.wrapping_add(1);
                    last_anim = Instant::now();
                    if !matches!(voice_state, BarVoiceState::Recording { .. }) {
                        walker.step(w.saturating_sub(4) as usize, tick);
                    }
                }
                draw(0, &state, &voice_state, status_notice.as_ref().map(|(s, _)| s.as_str()), &walker, *profile, *depth, *coder_mode, *effort, allowed_efforts.len() > 1, w, h, tick);
            }
            Ok(false) => {
                let (w, h) = term_size().unwrap_or((80, 24));
                if last_anim.elapsed() >= Duration::from_millis(75) {
                    tick = tick.wrapping_add(1);
                    last_anim = Instant::now();
                    if !matches!(voice_state, BarVoiceState::Recording { .. }) {
                        walker.step(w.saturating_sub(4) as usize, tick);
                    }
                }
                draw(0, &state, &voice_state, status_notice.as_ref().map(|(s, _)| s.as_str()), &walker, *profile, *depth, *coder_mode, *effort, allowed_efforts.len() > 1, w, h, tick);
                if async_voice_busy {
                    tokio::time::sleep(Duration::from_millis(30)).await;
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
    effort_supported: bool,
    show_mascot: bool,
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

    if w < 34 || h < 9 {
        let l1: String = "terminal too small".chars().take(w as usize).collect();
        let l2_raw = format!("{w}x{h} · min 34x9");
        let l2: String = l2_raw.chars().take(w as usize).collect();
        let y1 = (h / 2).saturating_sub(1);
        let y2 = (y1 + 1).min(h.saturating_sub(1));
        let x1 = (w as usize).saturating_sub(l1.width()) / 2;
        let x2 = (w as usize).saturating_sub(l2.width()) / 2;
        for row in 0..h {
            let _ = write!(buf, "\x1b[{};1H\x1b[2K", row + 1);
            if row == y1 {
                let _ = write!(buf, "\x1b[{};{}H\x1b[1;38;2;245;158;11m{l1}\x1b[0m", row + 1, x1 + 1);
            } else if row == y2 && y2 != y1 {
                let _ = write!(buf, "\x1b[{};{}H\x1b[38;2;148;163;184m{l2}\x1b[0m", row + 1, x2 + 1);
            }
        }
        let _ = write!(buf, "\x1b[?2026l");
        let mut stdout = io::stdout();
        let _ = stdout.write_all(buf.as_bytes());
        let _ = stdout.flush();
        return;
    }

    let w_us = w as usize;
    let inner_w = w_us.saturating_sub(4);
    let border_col = "\x1b[38;2;58;62;86m";
    let reset = "\x1b[0m";

    let mascot_prof = match (profile, coder_mode) {
        (AgentProfile::Assistant, _) => crate::tui::mascot::MascotProfile::Assistant,
        (AgentProfile::Coder, CoderSubMode::Build) => crate::tui::mascot::MascotProfile::CoderBuild,
        (AgentProfile::Coder, CoderSubMode::Plan) => crate::tui::mascot::MascotProfile::CoderPlan,
        (AgentProfile::Coder, CoderSubMode::Review) => crate::tui::mascot::MascotProfile::CoderReview,
    };
    let (body_rgb, eye_rgb, feet_rgb) = mascot_prof.rgb_tuple();
    let cap_glyph = match mascot_prof {
        crate::tui::mascot::MascotProfile::CoderBuild => "▪▄▄▄▄▄▪",
        crate::tui::mascot::MascotProfile::CoderPlan => "┌▄▄▄▄▄┐",
        crate::tui::mascot::MascotProfile::CoderReview => "◆▄▄▄▄▄◆",
        _ => " ▄▄▄▄▄ ",
    };

    let dock_rows: u16 = if inner_w >= 72 { 2 } else if inner_w >= 44 { 3 } else { 2 };
    let input_y = h.saturating_sub(2 + dock_rows + 1);
    let ground_y = input_y.saturating_sub(1);
    let sky_top_y = 2u16;
    let show_walker = show_mascot && ground_y >= sky_top_y + 4;

    let push_framed_row = |buf: &mut String, y: u16, content: &str, content_cols: usize| {
        let pad_r = inner_w.saturating_sub(content_cols);
        let _ = write!(
            buf,
            "\x1b[{};1H{border_col}│{reset} {content}{} {border_col}│{reset}",
            y + 1,
            " ".repeat(pad_r)
        );
    };

    // Row 0: top rounded border
    let _ = write!(
        buf,
        "\x1b[1;1H{border_col}╭{}╮{reset}",
        "─".repeat(w_us.saturating_sub(2))
    );

    // Row 1: header
    let sub_lbl = match profile {
        AgentProfile::Assistant => depth.display_name(),
        AgentProfile::Coder => coder_mode.display_name(),
    };
    let sub_fg = match (profile, coder_mode, depth) {
        (AgentProfile::Coder, CoderSubMode::Build, _) => "125;211;252",
        (AgentProfile::Coder, CoderSubMode::Plan, _) => "94;234;212",
        (AgentProfile::Coder, CoderSubMode::Review, _) => "253;186;116",
        (AgentProfile::Assistant, _, AssistantDepth::Fast) => "103;232;249",
        (AgentProfile::Assistant, _, AssistantDepth::Deep | AssistantDepth::Auto) => "196;181;253",
        _ => "148;163;184",
    };
    let mut header = format!(
        "\x1b[1;38;2;15;23;42;48;2;192;132;252m kiko {reset} \x1b[1;38;2;15;23;42;48;2;56;189;248m {distro_tag} {reset} \x1b[1;38;2;15;23;42;48;2;{body_rgb}m {} {reset} \x1b[1;38;2;{sub_fg};48;2;34;37;54m {sub_lbl} {reset}",
        profile.display_name()
    );
    let mut used_h = 6 + 1 + distro_tag.width() + 2 + 1 + profile.display_name().len() + 2 + 1 + sub_lbl.len() + 2;
    if let Some(pl) = pipe_lines {
        let p_chip = format!(" pipe:{pl}L ");
        if used_h + p_chip.len() + 2 <= inner_w {
            header.push_str(&format!(" \x1b[1;38;2;103;232;249;48;2;24;54;66m{p_chip}{reset}"));
            used_h += 1 + p_chip.len();
        }
    }
    if show_mascot && !show_walker {
        let face = if profile == AgentProfile::Coder { "▪•‿•▪" } else { "▐•‿•▌" };
        if used_h + 7 <= inner_w {
            header.push_str(&format!(" \x1b[38;2;{body_rgb}m{face}{reset}"));
            used_h += 6;
        }
    }
    let m_short = short_model_label(model_tag, if inner_w >= 110 { 32 } else { 20 });
    let m_pill_w = m_short.width() + 2;
    if inner_w > used_h + m_pill_w + 2 {
        let gap = inner_w - used_h - m_pill_w;
        header.push_str(&format!("{}\x1b[38;2;148;163;184;48;2;34;37;54m {m_short} {reset}", " ".repeat(gap)));
        used_h = inner_w;
    }
    push_framed_row(&mut buf, 1, &header, used_h);

    // Prepare walker coordinates & optional restrained reaction bubble
    let max_pad = inner_w.saturating_sub(10);
    let pad = (walker.x.max(0) as usize).min(max_pad);
    let listening = matches!(voice_state, BarVoiceState::Recording { .. });
    let (eyes, feet) = if listening {
        ("◉‿◉", "▀▘ ▝▀")
    } else if let Some(ref rx) = walker.reaction {
        (rx.eyes, if walker.hopping { "▘   ▝" } else { "▀▘ ▝▀" })
    } else {
        walker_expression(walker, (inner_w / 2).min(pad + 4), tick)
    };
    let hop_off: u16 = if !listening && walker.hopping && ground_y >= sky_top_y + 5 { 1 } else { 0 };
    let base_y = ground_y.saturating_sub(3 + hop_off);
    let quip_row: Option<(u16, usize, String, usize)> = if show_walker {
        walker.reaction.as_ref().and_then(|rx| {
            let qy = base_y.checked_sub(1)?;
            if qy < sky_top_y {
                return None;
            }
            let bubble = format!("‹ {} ›", rx.quip);
            let bw = bubble.width();
            let bx = pad.saturating_add(4usize.saturating_sub(bw / 2)).min(inner_w.saturating_sub(bw));
            Some((qy, bx, bubble, bw))
        })
    } else {
        None
    };

    // Sky rows painted ATOMICALLY with inline mascot & bubble (zero pre-clear, zero flicker!)
    for sy in sky_top_y..ground_y {
        let mut row_s = String::with_capacity(inner_w * 2);
        let overlay: Option<(usize, usize, String)> = if show_walker {
            if let Some((qy, bx, ref bubble, bw)) = quip_row {
                if sy == qy {
                    Some((bx, bw, format!("\x1b[38;2;{eye_rgb}m{bubble}{reset}")))
                } else if sy == base_y {
                    Some((pad, 8, format!(" \x1b[38;2;{body_rgb}m{cap_glyph}{reset}")))
                } else if sy == base_y + 1 {
                    Some((pad, 8, format!(" \x1b[38;2;{body_rgb}m▐\x1b[1;38;2;{eye_rgb};48;2;28;31;46m {eyes} {reset}\x1b[38;2;{body_rgb}m▌{reset}")))
                } else if sy == base_y + 2 {
                    Some((pad, 7, format!("  \x1b[38;2;{feet_rgb}m{feet}{reset}")))
                } else if hop_off == 1 && sy == ground_y.saturating_sub(1) {
                    Some((pad, 7, "  \x1b[38;2;58;64;92m·····{reset}".replace("{reset}", reset)))
                } else {
                    None
                }
            } else if sy == base_y {
                Some((pad, 8, format!(" \x1b[38;2;{body_rgb}m{cap_glyph}{reset}")))
            } else if sy == base_y + 1 {
                Some((pad, 8, format!(" \x1b[38;2;{body_rgb}m▐\x1b[1;38;2;{eye_rgb};48;2;28;31;46m {eyes} {reset}\x1b[38;2;{body_rgb}m▌{reset}")))
            } else if sy == base_y + 2 {
                Some((pad, 7, format!("  \x1b[38;2;{feet_rgb}m{feet}{reset}")))
            } else if hop_off == 1 && sy == ground_y.saturating_sub(1) {
                Some((pad, 7, format!("  \x1b[38;2;58;64;92m·····{reset}")))
            } else {
                None
            }
        } else {
            None
        };

        if let Some((ox, ow, sprite)) = overlay {
            let left = format_sky_row(sy as usize, ox, tick, seed, None);
            let left_pad = ox.saturating_sub(strip_ansi_width(&left));
            let right_start = (ox + ow).min(inner_w);
            let right_w = inner_w.saturating_sub(right_start);
            let right = if right_w > 0 {
                format_sky_row(sy as usize, right_w, tick, seed.wrapping_add(57), None)
            } else {
                String::new()
            };
            let right_pad = right_w.saturating_sub(strip_ansi_width(&right));
            row_s.push_str(&left);
            if left_pad > 0 {
                row_s.push_str(&" ".repeat(left_pad));
            }
            row_s.push_str(&sprite);
            row_s.push_str(&right);
            if right_pad > 0 {
                row_s.push_str(&" ".repeat(right_pad));
            }
            push_framed_row(&mut buf, sy, &row_s, ox + ow + right_w);
        } else {
            let sky = format_sky_row(sy as usize, inner_w, tick, seed, None);
            let sw = strip_ansi_width(&sky);
            push_framed_row(&mut buf, sy, &sky, sw);
        }
    }

    // Live `/` workflow or `@` plugin hint strip on ground_y
    let directive_hints: Option<Vec<&'static str>> = if matches!(voice_state, BarVoiceState::Idle) {
        let raw = state.text();
        let trimmed = raw.trim_start();
        if trimmed.starts_with('/') && !trimmed.contains(' ') {
            const SLASH_CMDS: &[&str] = &[
                "/teamwork", "/deep_research", "/goal", "/sessions", "/plugins",
                "/settings", "/model", "/undo", "/remember", "/update",
            ];
            let q = trimmed.to_ascii_lowercase();
            let hits: Vec<&'static str> = SLASH_CMDS.iter().copied().filter(|c| c.starts_with(&q)).collect();
            if hits.is_empty() { None } else { Some(hits) }
        } else {
            let last_tok = raw.split_whitespace().last().unwrap_or("");
            if last_tok.starts_with('@') && !raw.ends_with(' ') {
                const AT_PLUGINS: &[&str] = &[
                    "@xlsx", "@docx", "@pptx", "@pdf", "@docs",
                    "@playtest", "@reviewer", "@search", "@mcp",
                ];
                let q = last_tok.to_ascii_lowercase();
                let hits: Vec<&'static str> = AT_PLUGINS.iter().copied().filter(|p| p.starts_with(&q)).collect();
                if hits.is_empty() { None } else { Some(hits) }
            } else {
                None
            }
        }
    } else {
        None
    };

    if ground_y > 1 && ground_y < input_y {
        if let Some(hits) = directive_hints {
            let accent_rgb = if hits[0].starts_with('/') { "196;181;253" } else { "103;232;249" };
            let mut used = 0usize;
            let mut strip = String::new();
            for (idx, h_item) in hits.iter().enumerate() {
                let sep = if idx == 0 { 0 } else { 2 };
                if used + sep + h_item.len() > inner_w {
                    break;
                }
                if idx > 0 {
                    strip.push_str("  ");
                }
                if idx == 0 {
                    strip.push_str(&format!("\x1b[1;38;2;{accent_rgb}m{h_item}{reset}"));
                } else {
                    strip.push_str(&format!("\x1b[38;2;100;116;139m{h_item}{reset}"));
                }
                used += sep + h_item.len();
            }
            push_framed_row(&mut buf, ground_y, &strip, used);
        } else {
            let mut g = String::with_capacity(inner_w * 2);
            for col in 0..inner_w {
                if (col + seed) % 19 == 0 {
                    g.push_str("\x1b[38;2;76;84;122m╵\x1b[0m");
                } else if (col + seed) % 13 == 0 {
                    g.push_str("\x1b[38;2;64;72;104m·\x1b[0m");
                } else {
                    g.push_str("\x1b[38;2;46;50;74m─\x1b[0m");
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
            let s = format!("\x1b[1;38;2;244;114;182m↓ {stage}{reset} \x1b[38;2;196;181;253m{bar}{reset} {pct}% ({:.1}/{:.1} MB)", dl as f64 / 1e6, tot as f64 / 1e6);
            let w_est = strip_ansi_width(&s);
            (s, w_est)
        }
        BarVoiceState::Recording { recorder, started_at } => {
            let bars = recorder.equalizer_bars();
            let eq = render_waveform_ansi(&bars, tick);
            let secs = started_at.elapsed().as_secs();
            let s = format!("\x1b[1;38;2;244;114;182m● {}:{:02}{reset} {eq} \x1b[38;2;148;163;184mlistening...{reset}", secs / 60, secs % 60);
            let w_est = strip_ansi_width(&s);
            (s, w_est)
        }
        BarVoiceState::Transcribing { .. } => {
            (format!("\x1b[38;2;192;132;252mtranscribing...{reset}"), 15)
        }
        BarVoiceState::Idle => {
            let placeholder = if profile == AgentProfile::Coder {
                "ask anything, /goal <task>, /teamwork, or @playtest..."
            } else {
                "ask anything, /deep_research, or @xlsx..."
            };
            let p_avail = inner_w.saturating_sub(12);
            if let Some(n) = notice {
                let ns: String = n.chars().take(p_avail).collect();
                let nw = 2 + ns.width();
                (format!("\x1b[1;38;2;{body_rgb}m»{reset} \x1b[38;2;245;158;11m{ns}{reset}"), nw)
            } else if state.is_empty() {
                let cur = if (tick / 7) % 2 == 0 { "\x1b[38;2;192;132;252m▏\x1b[0m" } else { " " };
                let ph: String = placeholder.chars().take(p_avail.saturating_sub(1)).collect();
                let pw = 3 + ph.width();
                (format!("\x1b[1;38;2;{body_rgb}m»{reset} {cur}\x1b[38;2;100;116;139m{ph}{reset}"), pw)
            } else {
                let segs = state.visible_segments(p_avail.max(4));
                let mut s = format!("\x1b[1;38;2;{body_rgb}m»{reset} ");
                let mut uw = 2usize;
                for seg in &segs.0 {
                    match seg {
                        DisplaySegment::Text(t) => {
                            uw += t.width();
                            s.push_str(&format!("\x1b[38;2;248;250;252m{t}{reset}"));
                        }
                        DisplaySegment::PasteBadge(b) => {
                            uw += b.width();
                            s.push_str(&format!("\x1b[38;2;103;232;249;48;2;24;54;66m{b}{reset}"));
                        }
                    }
                }
                s.push_str(&format!("\x1b[38;2;{eye_rgb}m▏{reset}"));
                (s, uw + 1)
            }
        }
    };
    push_framed_row(&mut buf, input_y, &in_str, in_w);

    // Controls dock rows
    let eff_lbl = if effort_supported { effort.display_name() } else { "n/a" };
    let y1 = input_y + 1;
    let ver = format!("v{}", env!("CARGO_PKG_VERSION"));
    if inner_w >= 72 {
        let col1_w = 20usize;
        let model_max = inner_w.saturating_sub(54).clamp(16, 30);
        let voice_key_pad = format!("{voice_badge:<6}");
        let right1_w = voice_key_pad.width() + 1 + "voice".len();
        let right2_w = 6 + 1 + "settings".len();
        let right_col_w = right1_w.max(right2_w);
        let show_ver = inner_w >= col1_w + 8 + model_max + 2 + right_col_w + 2 + ver.len();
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
            "\x1b[38;2;148;163;184mtab{reset}    \x1b[1;38;2;{body_rgb}m{p_lbl}{reset}{}\x1b[38;2;148;163;184mctrl+k{reset}  \x1b[38;2;226;232;240m{m_shown}{reset}{}\x1b[38;2;244;114;182m{voice_key_pad}{reset} \x1b[38;2;100;116;139mvoice{reset}",
            " ".repeat(gap1_c1),
            " ".repeat(gap1_r),
        );
        push_framed_row(&mut buf, y1, &r1, left1_plain + gap1_r + right1_w);

        let used2_c1 = 7 + sub_lbl.len();
        let gap2_c1 = col1_w.saturating_sub(used2_c1).max(2);
        let used2_c2 = 8 + eff_lbl.len();
        let left2_plain = used2_c1 + gap2_c1 + used2_c2;
        let gap2_r = right1_target.saturating_sub(left2_plain).max(2);
        let mut r2 = format!(
            "\x1b[38;2;148;163;184mctrl+g{reset} \x1b[38;2;{sub_fg}m{sub_lbl}{reset}{}\x1b[38;2;148;163;184mctrl+t{reset}  \x1b[38;2;196;181;253m{eff_lbl}{reset}{}\x1b[38;2;148;163;184mctrl+p{reset} \x1b[38;2;100;116;139msettings{reset}",
            " ".repeat(gap2_c1),
            " ".repeat(gap2_r),
        );
        let mut r2_w = left2_plain + gap2_r + right2_w;
        if show_ver {
            let vgap = inner_w.saturating_sub(r2_w + ver.len());
            r2.push_str(&format!("{}\x1b[38;2;71;85;105m{ver}{reset}", " ".repeat(vgap)));
            r2_w = inner_w;
        }
        push_framed_row(&mut buf, y1 + 1, &r2, r2_w);
    } else if inner_w >= 44 {
        let r1 = format!("\x1b[38;2;148;163;184mtab{reset} \x1b[1;38;2;{body_rgb}m{}{reset}  \x1b[38;2;148;163;184mctrl+g{reset} \x1b[38;2;{sub_fg}m{sub_lbl}{reset}", profile.display_name());
        let r2 = format!("\x1b[38;2;148;163;184mctrl+k{reset} model  \x1b[38;2;148;163;184mctrl+t{reset} {eff_lbl}");
        let r3 = format!("\x1b[38;2;244;114;182m{voice_badge}{reset} voice  \x1b[38;2;148;163;184mctrl+p{reset} settings  \x1b[38;2;71;85;105m{ver}{reset}");
        push_framed_row(&mut buf, y1, &r1, strip_ansi_width(&r1));
        push_framed_row(&mut buf, y1 + 1, &r2, strip_ansi_width(&r2));
        push_framed_row(&mut buf, y1 + 2, &r3, strip_ansi_width(&r3));
    } else {
        let r1 = format!("\x1b[38;2;148;163;184mtab{reset} {} \x1b[38;2;148;163;184m^g{reset} {sub_lbl}", profile.display_name());
        let r2 = format!("\x1b[38;2;148;163;184m^k{reset} mdl \x1b[38;2;148;163;184m^p{reset} cfg \x1b[38;2;71;85;105m{ver}{reset}");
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
        "\x1b[{};1H{border_col}╰{}╯{reset}\x1b[?2026l",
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

#[allow(dead_code)]
fn clear_from(origin_y: u16) {
    let mut stdout = io::stdout();
    let _ = execute!(stdout, MoveTo(0, origin_y), Clear(ClearType::FromCursorDown));
    let _ = stdout.flush();
}

/// Renders one sky row with sparse deterministic twinkling stars, skipping `[skip_start..skip_end]`.
fn format_sky_row(
    row_idx: usize,
    width: usize,
    tick: usize,
    seed: usize,
    skip_range: Option<(usize, usize)>,
) -> String {
    let target = (width / 15).clamp(2, 5);
    let usable = width.saturating_sub(2).max(1);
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
        if let Some((s0, s1)) = skip_range {
            if col >= s0 && col < s1 {
                continue;
            }
        }
        if col < width {
            stars.push((col, ((h >> 16) as usize) % 48));
        }
    }

    let mut out = String::new();
    let mut cur = 0usize;
    for (col, off) in stars {
        if col > cur {
            out.push_str(&" ".repeat(col - cur));
        }
        let phase = (tick + off) % 48;
        let (glyph, rgb) = match phase {
            0 | 47 => ("✦", "168;152;226"),
            1 | 2 | 45 | 46 => ("✧", "132;124;196"),
            3..=6 | 41..=44 => ("∙", "76;84;122"),
            _ => ("·", "46;52;78"),
        };
        out.push_str(&format!("\x1b[38;2;{rgb}m{glyph}\x1b[0m"));
        cur = col + 1;
    }
    out
}

/// Overlay a 9-col buddy ANSI sprite onto a row of sky stars so stars never overwrite the buddy.
#[allow(dead_code)]
fn write_scene_row(
    stdout: &mut io::Stdout,
    y: u16,
    row_idx: usize,
    width: usize,
    tick: usize,
    seed: usize,
    buddy_at: Option<(usize, &str)>,
) {
    let _ = execute!(stdout, MoveTo(0, y), Clear(ClearType::CurrentLine));
    match buddy_at {
        None => {
            let sky = format_sky_row(row_idx, width, tick, seed, None);
            let _ = write!(stdout, "{sky}");
        }
        Some((pad, sprite)) => {
            let right_start = (pad + 9).min(width);
            let left_sky = format_sky_row(row_idx, pad, tick, seed, None);
            let right_sky = if right_start < width {
                format_sky_row(row_idx, width.saturating_sub(right_start), tick, seed.wrapping_add(57), None)
            } else {
                String::new()
            };
            // Measure how many visible cols left_sky actually wrote
            let _ = write!(stdout, "{left_sky}");
            let _ = execute!(stdout, MoveTo(pad as u16, y));
            let _ = write!(stdout, "{sprite}");
            if !right_sky.is_empty() {
                let _ = execute!(stdout, MoveTo(right_start as u16, y));
                let _ = write!(stdout, "{right_sky}");
            }
        }
    }
}

#[allow(dead_code)]
fn render_walker_scene_ex(
    origin_y: u16,
    walker: &WalkerState,
    cursor_col: usize,
    term_w: u16,
    tick: usize,
    seed: usize,
    listening: bool,
    loud: bool,
) {
    let w = term_w as usize;
    let max_pad = term_w.saturating_sub(10) as usize;
    let pad = (walker.x.max(0) as usize).min(max_pad);
    let (eyes, feet) = if listening {
        let e = if loud {
            "^‿^"
        } else if tick % 24 == 20 {
            "·‿·"
        } else {
            "◉‿◉"
        };
        let f = match (tick / 5) % 4 {
            0 => "▀▘ ▝▀",
            1 => "▘  ▝▀",
            2 => "▀▘ ▝▀",
            _ => "▀▘  ▝",
        };
        (e, f)
    } else {
        walker_expression(walker, cursor_col, tick)
    };

    let cap_sprite = if listening {
        match (tick / 4) % 4 {
            0 => "\x1b[38;2;244;114;182m♪\x1b[0m \x1b[38;2;167;139;250m▄▄▄▄▄\x1b[0m \x1b[38;2;244;114;182m~\x1b[0m",
            2 => "\x1b[38;2;244;114;182m~\x1b[0m \x1b[38;2;167;139;250m▄▄▄▄▄\x1b[0m \x1b[38;2;244;114;182m♪\x1b[0m",
            _ => "  \x1b[38;2;167;139;250m▄▄▄▄▄\x1b[0m  ",
        }
    } else {
        "  \x1b[38;2;167;139;250m▄▄▄▄▄\x1b[0m"
    };
    let face_col = if listening { "244;114;182" } else { "192;132;252" };
    let face_sprite = if listening {
        let (wl, wr) = match (tick / 3) % 3 {
            0 => ("(", ")"),
            1 => ("‹", "›"),
            _ => (" ", " "),
        };
        format!(
            "\x1b[38;2;244;114;182m{wl}\x1b[0m\x1b[38;2;167;139;250m▐\x1b[1;38;2;{face_col};48;2;28;31;46m {eyes} \x1b[0m\x1b[38;2;167;139;250m▌\x1b[0m\x1b[38;2;244;114;182m{wr}\x1b[0m"
        )
    } else {
        format!(
            " \x1b[38;2;167;139;250m▐\x1b[1;38;2;{face_col};48;2;28;31;46m {eyes} \x1b[0m\x1b[38;2;167;139;250m▌\x1b[0m"
        )
    };
    let feet_sprite = format!("  \x1b[38;2;129;140;248m{feet}\x1b[0m");
    let shadow_sprite = "  \x1b[38;2;58;64;92m·····\x1b[0m";

    let mut stdout = io::stdout();
    let _ = write!(stdout, "\x1b[?2026h");
    if !listening && walker.hopping {
        // Shifted 1 row UP during the cute micro-hop, with subtle ground shadow below!
        write_scene_row(&mut stdout, origin_y + 1, 1, w, tick, seed, Some((pad, cap_sprite)));
        write_scene_row(&mut stdout, origin_y + 2, 2, w, tick, seed, Some((pad, &face_sprite)));
        write_scene_row(&mut stdout, origin_y + 3, 3, w, tick, seed, Some((pad, &feet_sprite)));
        write_scene_row(&mut stdout, origin_y + 4, 4, w, tick, seed, Some((pad, shadow_sprite)));
    } else {
        // Standing calmly 1 row lower over the ground with open starry sky above!
        write_scene_row(&mut stdout, origin_y + 1, 1, w, tick, seed, None);
        write_scene_row(&mut stdout, origin_y + 2, 2, w, tick, seed, Some((pad, cap_sprite)));
        write_scene_row(&mut stdout, origin_y + 3, 3, w, tick, seed, Some((pad, &face_sprite)));
        write_scene_row(&mut stdout, origin_y + 4, 4, w, tick, seed, Some((pad, &feet_sprite)));
    }

    // Minimal textured moonlit ground line
    let _ = execute!(stdout, MoveTo(0, origin_y + 5), Clear(ClearType::CurrentLine));
    let mut ground = String::with_capacity(w * 2);
    for col in 0..w {
        if col == 0 || col + 1 == w {
            ground.push(' ');
        } else if (col + seed) % 19 == 0 {
            ground.push_str("\x1b[38;2;76;84;122m╵\x1b[0m");
        } else if (col + seed) % 13 == 0 {
            ground.push_str("\x1b[38;2;64;72;104m·\x1b[0m");
        } else {
            ground.push_str("\x1b[38;2;46;50;74m─\x1b[0m");
        }
    }
    let _ = write!(stdout, "{ground}");
    let _ = write!(stdout, "\x1b[?2026l");
    let _ = stdout.flush();
}

#[allow(dead_code)]
fn render_voice_download_bar(
    origin_y: u16,
    stage: &str,
    dl: u64,
    tot: u64,
    pct: u8,
    total_cols: usize,
) -> usize {
    let mut stdout = io::stdout();
    let _ = execute!(stdout, MoveTo(0, origin_y), Clear(ClearType::CurrentLine));
    let pct = pct.min(100);
    let filled = (pct as usize * 10) / 100;
    let bar = format!("{}{}", "█".repeat(filled), "░".repeat(10usize.saturating_sub(filled)));
    let dl_mb = dl as f64 / (1024.0 * 1024.0);
    let tot_mb = tot as f64 / (1024.0 * 1024.0);
    let size_txt = if tot > 0 {
        format!("{dl_mb:.0}/{tot_mb:.0} MB")
    } else {
        format!("{dl_mb:.1} MB")
    };
    let line = format!(
        "\x1b[1;38;2;15;23;42;48;2;192;132;252m kiko \x1b[0m \x1b[1;38;2;244;114;182m↓ {stage}\x1b[0m \x1b[38;2;196;181;253m{bar}\x1b[0m \x1b[38;2;226;232;240m{pct}%\x1b[0m \x1b[2m{size_txt}\x1b[0m"
    );
    let _ = write!(stdout, "{line}");
    let esc_badge = " esc ";
    if total_cols >= 62 {
        let approx_used = 10 + stage.len() + 18 + size_txt.len();
        if total_cols > approx_used + esc_badge.len() + 1 {
            let _ = write!(
                stdout,
                "{}\x1b[38;2;148;163;184;48;2;34;37;54m{esc_badge}\x1b[0m",
                " ".repeat(total_cols - approx_used - esc_badge.len())
            );
        }
    }
    let _ = stdout.flush();
    18
}

#[allow(dead_code)]
fn render_voice_recording_bar(
    origin_y: u16,
    elapsed_secs: u64,
    bars: &[u8; 12],
    tick: usize,
    total_cols: usize,
    voice_badge: &str,
) -> usize {
    let mut stdout = io::stdout();
    let _ = execute!(stdout, MoveTo(0, origin_y), Clear(ClearType::CurrentLine));
    let dot = if (tick / 5) % 2 == 0 { "●" } else { "○" };
    let eq = render_waveform_ansi(bars, tick);
    let dots = ".".repeat((tick / 6) % 4);
    let listen_txt = format!("listening{dots:<3}");
    let time_str = format!("{}:{:02}", elapsed_secs / 60, elapsed_secs % 60);
    let _ = write!(
        stdout,
        "\x1b[1;38;2;15;23;42;48;2;192;132;252m kiko \x1b[0m \x1b[1;38;2;244;114;182;48;2;64;26;46m {dot} {time_str} \x1b[0m {eq} \x1b[38;2;148;163;184m{listen_txt}\x1b[0m"
    );
    let left_plain = 6 + 1 + 8 + 1 + 19 + 1 + 12;
    let cancel_pill = format!(" esc/{voice_badge} cancel ");
    let wide_right = 6 + 1 + cancel_pill.width();
    let tight_right = 6 + 1 + 5; // " ⏎ ok " + " " + " esc "
    if total_cols >= left_plain + wide_right + 2 {
        let gap = total_cols - left_plain - wide_right;
        let _ = write!(
            stdout,
            "{}\x1b[38;2;203;213;225;48;2;34;37;54m ⏎ ok \x1b[0m \x1b[38;2;148;163;184;48;2;34;37;54m{cancel_pill}\x1b[0m",
            " ".repeat(gap)
        );
    } else if total_cols >= left_plain + tight_right + 2 {
        let gap = total_cols - left_plain - tight_right;
        let _ = write!(
            stdout,
            "{}\x1b[38;2;203;213;225;48;2;34;37;54m ⏎ ok \x1b[0m \x1b[38;2;148;163;184;48;2;34;37;54m esc \x1b[0m",
            " ".repeat(gap)
        );
    }
    let _ = stdout.flush();
    left_plain.min(total_cols)
}

#[allow(dead_code)]
fn render_voice_transcribing_bar(origin_y: u16, tick: usize, total_cols: usize) -> usize {
    const SPIN: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
    let sp = SPIN[tick % SPIN.len()];
    let mut stdout = io::stdout();
    let _ = execute!(stdout, MoveTo(0, origin_y), Clear(ClearType::CurrentLine));
    let _ = write!(
        stdout,
        "\x1b[1;38;2;15;23;42;48;2;192;132;252m kiko \x1b[0m \x1b[1;38;2;192;132;252m{sp}\x1b[0m \x1b[38;2;226;232;240mtranscribing...\x1b[0m"
    );
    let _ = stdout.flush();
    total_cols / 3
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

#[allow(dead_code, clippy::too_many_arguments)]
fn render_toggle_grid(
    y1: u16,
    y2: u16,
    mode: AgentMode,
    model_tag: &str,
    effort: ReasoningEffort,
    effort_supported: bool,
    always_search: bool,
    voice_badge: &str,
    total_cols: usize,
    term_h: u16,
) {
    let mut stdout = io::stdout();
    // Clean, box-free 3-rail typographic layout (compact 2 rows, zero colliding boxes):
    // tab     ● deep      ctrl+k  nemotron-3.5-super-vl:free          ctrl+u  voice
    // ctrl+f  ○ web:off   ctrl+t  xhigh                               ctrl+p  settings
    const KEY_W: usize = 6; // aligns "tab   ", "ctrl+f", "ctrl+k", "ctrl+t"
    const COL1_W: usize = 20; // rail 1 (0..20): key(6) + 2sp + indicator(2) + value(<=7) + 3sp gutter
    const RIGHT_KEY_W: usize = 6; // aligns "ctrl+u" directly above "ctrl+p"

    let m_fg = match mode {
        AgentMode::Auto => "196;181;253",
        AgentMode::Fast => "103;232;249",
        AgentMode::Normal => "196;181;253",
        AgentMode::Deep => "165;180;252",
    };
    let mode_lbl = mode.display_name();
    let (s_dot, s_txt, s_fg) = if always_search {
        ("●", "web:on", "103;232;249")
    } else {
        ("○", "web:off", "100;116;139")
    };
    let (eff_lbl, eff_fg) = if !effort_supported {
        ("n/a", "100;116;139")
    } else if effort == ReasoningEffort::Default {
        (effort.display_name(), "148;163;184")
    } else {
        (effort.display_name(), "196;181;253")
    };

    let voice_key_pad = format!("{voice_badge:<RIGHT_KEY_W$}");
    let ctrlp_key_pad = format!("{:<RIGHT_KEY_W$}", "ctrl+p");
    let right1_plain_w = voice_key_pad.width() + 2 + "voice".len();
    let right2_plain_w = ctrlp_key_pad.width() + 2 + "settings".len();
    let right_col_w = right1_plain_w.max(right2_plain_w).max(16);

    let show_right = total_cols >= COL1_W + 20 + right_col_w + 2;
    let col2_budget = if show_right {
        total_cols.saturating_sub(COL1_W + right_col_w + 2)
    } else {
        total_cols.saturating_sub(COL1_W)
    };
    let model_max = col2_budget.saturating_sub(KEY_W + 2).min(28);

    // Row 1: tab     ● mode      ctrl+k  model          ctrl+u  voice
    let _ = execute!(stdout, MoveTo(0, y1), Clear(ClearType::CurrentLine));
    let m_key = format!("{:<KEY_W$}", "tab");
    let mut used1 = m_key.width() + 2 + 2 + mode_lbl.width();
    let _ = write!(
        stdout,
        "\x1b[38;2;148;163;184m{m_key}\x1b[0m  \x1b[38;2;{m_fg}m●\x1b[0m \x1b[1;38;2;{m_fg}m{mode_lbl}\x1b[0m"
    );
    if total_cols >= COL1_W + 10 && model_max >= 4 {
        let pad1 = COL1_W.saturating_sub(used1);
        let k_key = format!("{:<KEY_W$}", "ctrl+k");
        let m_short = short_model_label(model_tag, model_max);
        let _ = write!(
            stdout,
            "{}\x1b[38;2;148;163;184m{k_key}\x1b[0m  \x1b[38;2;226;232;240m{m_short}\x1b[0m",
            " ".repeat(pad1)
        );
        used1 += pad1 + k_key.width() + 2 + m_short.width();
    }
    if show_right {
        let gap1 = total_cols.saturating_sub(used1 + right_col_w);
        if gap1 >= 2 {
            let trail1 = right_col_w.saturating_sub(right1_plain_w);
            let _ = write!(
                stdout,
                "{}\x1b[38;2;244;114;182m{voice_key_pad}\x1b[0m  \x1b[38;2;100;116;139mvoice\x1b[0m{}",
                " ".repeat(gap1),
                " ".repeat(trail1)
            );
        }
    }

    // Row 2: ctrl+f  ○ web:off   ctrl+t  effort         ctrl+p  settings
    let _ = execute!(stdout, MoveTo(0, y2), Clear(ClearType::CurrentLine));
    let s_key = format!("{:<KEY_W$}", "ctrl+f");
    let mut used2 = s_key.width() + 2 + 2 + s_txt.width();
    let _ = write!(
        stdout,
        "\x1b[38;2;148;163;184m{s_key}\x1b[0m  \x1b[38;2;{s_fg}m{s_dot} {s_txt}\x1b[0m"
    );
    let e_key = format!("{:<KEY_W$}", "ctrl+t");
    if total_cols >= COL1_W + e_key.width() + 2 + eff_lbl.width() {
        let pad2 = COL1_W.saturating_sub(used2);
        let _ = write!(
            stdout,
            "{}\x1b[38;2;148;163;184m{e_key}\x1b[0m  \x1b[38;2;{eff_fg}m{eff_lbl}\x1b[0m",
            " ".repeat(pad2)
        );
        used2 += pad2 + e_key.width() + 2 + eff_lbl.width();
    }
    if show_right {
        let gap2 = total_cols.saturating_sub(used2 + right_col_w);
        if gap2 >= 2 {
            let trail2 = right_col_w.saturating_sub(right2_plain_w);
            let _ = write!(
                stdout,
                "{}\x1b[38;2;148;163;184m{ctrlp_key_pad}\x1b[0m  \x1b[38;2;100;116;139msettings\x1b[0m{}",
                " ".repeat(gap2),
                " ".repeat(trail2)
            );
        }
    }
    if y2 + 1 < term_h {
        let ver = format!("v{}", env!("CARGO_PKG_VERSION"));
        if total_cols >= ver.len() + 2 {
            let _ = execute!(stdout, MoveTo(0, y2 + 1), Clear(ClearType::CurrentLine));
            let pad = total_cols.saturating_sub(ver.len());
            let _ = write!(stdout, "{}\x1b[38;2;71;85;105m{ver}\x1b[0m", " ".repeat(pad));
        }
    }
    let _ = stdout.flush();
}

#[allow(dead_code)]
fn render_bar(
    origin_y: u16,
    _distro_tag: &str,
    model_tag: &str,
    state: &PromptLineState,
    tick: usize,
    finalized: bool,
    _voice_badge: &str,
    notice: Option<&str>,
    pipe_lines: Option<usize>,
) -> usize {
    let (term_w, _) = term_size().unwrap_or((80, 24));
    let total_cols = term_w as usize;

    let show_chip = total_cols >= 34;
    let pipe_chip = pipe_lines.map(|n| format!(" pipe:{n}L "));
    let pipe_w = pipe_chip.as_deref().map(|s| s.width() + 1).unwrap_or(0);
    let prefix_plain_len = if show_chip { 9 + pipe_w } else { 2 };

    let right_plain_len = if finalized {
        model_tag.chars().count() + 2
    } else {
        12 // " ⏎ " + " " + " ctrl+c "
    };
    let show_right = total_cols >= prefix_plain_len + right_plain_len + 18;
    let right_reserved = if show_right { right_plain_len + 1 } else { 0 };
    let avail_input = total_cols.saturating_sub(prefix_plain_len + right_reserved + 1);

    let mut stdout = io::stdout();
    let _ = execute!(stdout, MoveTo(0, origin_y), Clear(ClearType::CurrentLine));

    // Minimal, unmistakable in-place input bar replacing the typed `kiko` command.
    if show_chip {
        let _ = write!(
            stdout,
            "\x1b[1;38;2;15;23;42;48;2;192;132;252m kiko \x1b[0m"
        );
        if let Some(ref p) = pipe_chip {
            let _ = write!(
                stdout,
                " \x1b[1;38;2;103;232;249;48;2;24;54;66m{p}\x1b[0m"
            );
        }
        let _ = write!(stdout, " \x1b[1;38;2;192;132;252m»\x1b[0m ");
    } else {
        let _ = write!(stdout, "\x1b[1;38;2;192;132;252m»\x1b[0m ");
    }

    let cursor_on = !finalized && (tick / 5) % 2 == 0;
    let cursor_glyph = if cursor_on {
        "\x1b[38;2;192;132;252m▎\x1b[0m"
    } else {
        " "
    };

    let input_used_cols: usize;
    let cursor_col: usize;
    if finalized {
        let trimmed = state.text().trim().to_string();
        let shown: String = trimmed.chars().take(avail_input.max(1)).collect();
        input_used_cols = shown.chars().map(|c| c.width().unwrap_or(1)).sum();
        cursor_col = prefix_plain_len + input_used_cols;
        let _ = write!(stdout, "\x1b[1;38;2;248;250;252m{shown}\x1b[0m");
    } else if state.is_empty() {
        let placeholder = notice.unwrap_or("ask anything...");
        let ph_shown: String = placeholder
            .chars()
            .take(avail_input.saturating_sub(1).max(1))
            .collect();
        let ph_w: usize = ph_shown.chars().map(|c| c.width().unwrap_or(1)).sum();
        input_used_cols = 1 + ph_w;
        cursor_col = prefix_plain_len;
        let ph_col = if notice.is_some() { "244;114;182" } else { "100;116;139" };
        let _ = write!(stdout, "{cursor_glyph}\x1b[38;2;{ph_col}m{ph_shown}\x1b[0m");
    } else {
        let (before, after, scrolled_left) = state.visible_segments(avail_input.max(2));
        let ind_w = usize::from(scrolled_left);
        let bw: usize = before.iter().map(DisplaySegment::width).sum();
        let aw: usize = after.iter().map(DisplaySegment::width).sum();
        input_used_cols = ind_w + bw + 1 + aw;
        cursor_col = prefix_plain_len + ind_w + bw;
        if scrolled_left {
            let _ = write!(stdout, "\x1b[38;2;100;116;139m‹\x1b[0m");
        }
        write_display_segments(&mut stdout, &before);
        let _ = write!(stdout, "{cursor_glyph}");
        write_display_segments(&mut stdout, &after);
    }

    if show_right {
        let gap = total_cols.saturating_sub(prefix_plain_len + input_used_cols + right_plain_len);
        if gap >= 1 {
            let _ = write!(stdout, "{}", " ".repeat(gap));
            if finalized {
                let _ = write!(
                    stdout,
                    "\x1b[38;2;148;163;184;48;2;34;37;54m {model_tag} \x1b[0m"
                );
            } else {
                let _ = write!(
                    stdout,
                    "\x1b[38;2;203;213;225;48;2;34;37;54m ⏎ \x1b[0m \x1b[38;2;148;163;184;48;2;34;37;54m ctrl+c \x1b[0m"
                );
            }
        }
    }

    let _ = stdout.flush();
    cursor_col
}

#[allow(dead_code)]
fn write_display_segments(stdout: &mut io::Stdout, segs: &[DisplaySegment]) {
    for seg in segs {
        match seg {
            DisplaySegment::Text(t) => {
                let _ = write!(stdout, "\x1b[1;38;2;248;250;252m{t}\x1b[0m");
            }
            DisplaySegment::PasteBadge(b) => {
                let _ = write!(stdout, "\x1b[1;38;2;196;181;253;48;2;45;43;72m{b}\x1b[0m");
            }
        }
    }
}

fn is_ctrl(key: &KeyEvent, ch: char) -> bool {
    key.modifiers.contains(KeyModifiers::CONTROL)
        && matches!(key.code, KeyCode::Char(c) if cyrillic_to_latin_qwerty(c).eq_ignore_ascii_case(&ch))
}

fn is_alt(key: &KeyEvent, ch: char) -> bool {
    key.modifiers.contains(KeyModifiers::ALT)
        && matches!(key.code, KeyCode::Char(c) if cyrillic_to_latin_qwerty(c).eq_ignore_ascii_case(&ch))
}

pub fn parse_remember_command(input: &str) -> Option<&str> {
    let trimmed = input.trim();
    let rest = if trimmed.len() >= 10
        && trimmed.is_char_boundary(10)
        && trimmed[..10].eq_ignore_ascii_case("/remember ")
    {
        &trimmed[10..]
    } else if trimmed.len() >= 5
        && trimmed.is_char_boundary(5)
        && trimmed[..5].eq_ignore_ascii_case("/mem ")
    {
        &trimmed[5..]
    } else {
        return None;
    };
    let fact = rest.trim();
    if fact.is_empty() {
        None
    } else {
        Some(fact)
    }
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
    fn parse_remember_command_handles_ascii_cyrillic_and_edge_cases() {
        assert_eq!(
            parse_remember_command("/remember prefer flatpak over snap"),
            Some("prefer flatpak over snap")
        );
        assert_eq!(
            parse_remember_command("/REMEMBER   используй dnf5   "),
            Some("используй dnf5")
        );
        assert_eq!(parse_remember_command("/remember"), None);
        assert_eq!(parse_remember_command("/remember    "), None);
        assert_eq!(parse_remember_command("remember foo"), None);
        assert_eq!(parse_remember_command("/settings"), None);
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
        for width in [12usize, 30, 80, 160] {
            let r1 = format_sky_row(2, width, 10, 77, Some((10, 22)));
            let r2 = format_sky_row(2, width, 10, 77, Some((10, 22)));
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
}
