use super::{UiError, UiResult, RAW_MODE_ACTIVE};
use crossterm::cursor::{position as cursor_position, Hide, MoveTo, Show};
use crossterm::event::{
    poll, read, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEvent,
    KeyEventKind, KeyModifiers,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, size as term_size, Clear, ClearType,
};
use std::io::{self, Write};
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

#[derive(Debug, Clone)]
pub struct PromptBarResult {
    pub query: String,
    pub origin_y: u16,
}

#[derive(Debug, Clone)]
pub enum PromptBarAction {
    Query(PromptBarResult),
    OpenSettings,
    OpenModel,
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
        execute!(stdout, Hide, EnableBracketedPaste).map_err(|e| {
            let _ = execute!(stdout, DisableBracketedPaste, Show);
            let _ = disable_raw_mode();
            RAW_MODE_ACTIVE.store(false, Ordering::SeqCst);
            UiError::Io(e.to_string())
        })?;
        Ok(Self { active: true })
    }

    fn restore(&mut self) {
        if self.active {
            let mut stdout = io::stdout();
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
    match read_inline_action(distro_tag, model_tag, prefill, show_mascot).await? {
        PromptBarAction::Query(res) => Ok(res),
        PromptBarAction::OpenSettings | PromptBarAction::OpenModel => Err(UiError::Cancelled),
    }
}

pub fn can_show_walker(show_mascot: bool, cols: u16, rows: u16) -> bool {
    show_mascot && cols >= 36 && rows >= 10
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdlePose {
    WatchCursor,
    LookAround,
    Wink,
    Hop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WalkerMode {
    Stroll { goal_x: isize },
    Rest { ticks_left: usize, pose: IdlePose },
}

/// Calm, lifelike buddy state below the prompt bar.
/// Strolls leisurely across the ground, pauses peacefully to watch the cursor, glance around,
/// wink, or do a cute little micro-hop above a subtle ground shadow.
#[derive(Debug, Clone)]
pub struct WalkerState {
    pub x: isize,
    pub mode: WalkerMode,
    pub hopping: bool,
    pose_elapsed: usize,
    rng: u64,
}

impl WalkerState {
    pub fn new(seed: u64, start_x: isize, total_cols: usize) -> Self {
        let max_x = (total_cols as isize - 10).max(1);
        let x = start_x.clamp(1, max_x);
        let mut s = Self {
            x,
            mode: WalkerMode::Rest {
                ticks_left: 16,
                pose: IdlePose::WatchCursor,
            },
            hopping: false,
            pose_elapsed: 0,
            rng: seed | 1,
        };
        // Start with a short calm stroll so the scene feels alive right away without rushing
        s.pick_next_goal(total_cols);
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

    fn pick_next_pose(&mut self) -> IdlePose {
        match self.next_rand() % 100 {
            0..=39 => IdlePose::WatchCursor,
            40..=64 => IdlePose::LookAround,
            65..=84 => IdlePose::Wink,
            _ => IdlePose::Hop,
        }
    }

    fn pick_next_goal(&mut self, total_cols: usize) {
        let max_x = (total_cols as isize - 10).max(1);
        if max_x <= 2 {
            self.mode = WalkerMode::Rest {
                ticks_left: 32,
                pose: self.pick_next_pose(),
            };
            self.pose_elapsed = 0;
            self.hopping = false;
            return;
        }
        let span = max_x as u64;
        let min_dist = (max_x / 5).clamp(8, 18);
        let mut chosen = 1 + (self.next_rand() % span) as isize;
        for _ in 0..8 {
            if (chosen - self.x).abs() >= min_dist {
                break;
            }
            chosen = 1 + (self.next_rand() % span) as isize;
        }
        self.mode = WalkerMode::Stroll {
            goal_x: chosen.clamp(1, max_x),
        };
        self.pose_elapsed = 0;
        self.hopping = false;
    }

    pub fn clamp_to_width(&mut self, total_cols: usize) {
        let max_x = (total_cols as isize - 10).max(1);
        self.x = self.x.clamp(1, max_x);
        if let WalkerMode::Stroll { goal_x } = &mut self.mode {
            *goal_x = (*goal_x).clamp(1, max_x);
        }
    }

    pub fn step(&mut self, total_cols: usize, tick: usize) {
        self.clamp_to_width(total_cols);
        match self.mode {
            WalkerMode::Stroll { goal_x } => {
                self.hopping = false;
                if self.x != goal_x {
                    // Relaxed, unhurried stroll: 1 col every 2 ticks (~150ms/col)
                    if tick % 2 == 0 {
                        let delta = goal_x - self.x;
                        self.x += delta.clamp(-1, 1);
                    }
                } else {
                    let rest_ticks = 28 + (self.next_rand() % 25) as usize; // ~2.1–3.9s calm pause
                    let pose = self.pick_next_pose();
                    self.mode = WalkerMode::Rest {
                        ticks_left: rest_ticks,
                        pose,
                    };
                    self.pose_elapsed = 0;
                }
            }
            WalkerMode::Rest { ticks_left, pose } => {
                self.pose_elapsed += 1;
                self.hopping = pose == IdlePose::Hop && (4..=6).contains(&self.pose_elapsed);
                if ticks_left == 0 {
                    self.hopping = false;
                    // 65% stroll somewhere new, 35% stay resting peacefully with a fresh pose
                    if self.next_rand() % 100 < 65 {
                        self.pick_next_goal(total_cols);
                    } else {
                        let next_ticks = 28 + (self.next_rand() % 25) as usize;
                        let next_pose = self.pick_next_pose();
                        self.mode = WalkerMode::Rest {
                            ticks_left: next_ticks,
                            pose: next_pose,
                        };
                        self.pose_elapsed = 0;
                    }
                } else {
                    self.mode = WalkerMode::Rest {
                        ticks_left: ticks_left - 1,
                        pose,
                    };
                }
            }
        }
    }
}

/// Eyes track the cursor, glance around, wink, or smile happily during a micro-hop.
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
            let feet = match (tick / 3) % 4 {
                0 => " ▀ ▝▀", // left foot steps in (chunky 1-col block, zero peg-leg)
                1 => "▀▘ ▝▀", // both feet planted
                2 => "▀▘ ▀ ", // right foot steps in (exact mirror of phase 0)
                _ => "▀▘ ▝▀", // both feet planted
            };
            (cursor_eyes(tick), feet)
        }
        WalkerMode::Rest { pose, .. } => {
            let eyes = match pose {
                IdlePose::Wink if (6..=11).contains(&walker.pose_elapsed) => {
                    if tick % 2 == 0 { "•‿-" } else { "•‿-" }
                }
                IdlePose::LookAround => match (walker.pose_elapsed / 10) % 3 {
                    0 => "◔_◔",
                    1 => "◓_◓",
                    _ => "◕_◕",
                },
                IdlePose::Hop if (7..=12).contains(&walker.pose_elapsed) => "^‿^",
                _ => cursor_eyes(tick),
            };
            (eyes, "▀▘ ▝▀")
        }
    }
}

/// Same in-place prompt bar, also supporting `Ctrl+P` / `/settings`, `/model`, and a cozy
/// 5-row moonlit scene below the bar where the buddy strolls, rests, winks, hops, and watches the cursor.
pub async fn read_inline_action(
    distro_tag: &str,
    model_tag: &str,
    prefill: Option<&str>,
    show_mascot: bool,
) -> UiResult<PromptBarAction> {
    let mut guard = RawGuard::enable()?;

    // Query cursor position BEFORE any loop so CPR replies are clean.
    let (_, cur_y) = cursor_position().unwrap_or((0, 0));
    let mut origin_y = cur_y.saturating_sub(1);
    let (init_w, init_h) = term_size().unwrap_or((80, 24));
    if can_show_walker(show_mascot, init_w, init_h) && origin_y + 5 >= init_h {
        let need = (origin_y + 6).saturating_sub(init_h) as usize;
        let mut stdout = io::stdout();
        let _ = write!(stdout, "{}", "\n".repeat(need));
        let _ = stdout.flush();
        origin_y = init_h.saturating_sub(6);
    }

    let mut state = PromptLineState::new(prefill);
    let mut tick: usize = 0;
    let seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9E37_79B9_7F4A_7C15);
    let mut walker = WalkerState::new(seed, (init_w as isize / 3).max(4), init_w as usize);

    let cur_col = render_bar(origin_y, distro_tag, model_tag, &state, tick, false);
    if can_show_walker(show_mascot, init_w, init_h) {
        render_walker_scene(origin_y, &walker, cur_col, init_w, tick, seed as usize);
    }

    // Use synchronous poll/read (no EventStream background thread!) so crossterm never
    // steals the subsequent CPR reply when KikoUi::attach() opens Viewport::Fixed right after.
    loop {
        match poll(Duration::from_millis(75)) {
            Ok(true) => {
                let Ok(ev) = read() else { continue };
                let Event::Key(key) = ev else {
                    match ev {
                        Event::Paste(text) => {
                            state.insert_paste(text);
                            tick = tick.wrapping_add(1);
                            let (w, h) = term_size().unwrap_or((80, 24));
                            let ccol = render_bar(origin_y, distro_tag, model_tag, &state, tick, false);
                            if can_show_walker(show_mascot, w, h) && origin_y + 5 < h {
                                walker.step(w as usize, tick);
                                render_walker_scene(origin_y, &walker, ccol, w, tick, seed as usize);
                            }
                        }
                        Event::Resize(w, h) => {
                            let reserve = if can_show_walker(show_mascot, w, h) { 6 } else { 1 };
                            origin_y = origin_y.min(h.saturating_sub(reserve));
                            clear_from(origin_y);
                            let ccol = render_bar(origin_y, distro_tag, model_tag, &state, tick, false);
                            if can_show_walker(show_mascot, w, h) && origin_y + 5 < h {
                                walker.clamp_to_width(w as usize);
                                render_walker_scene(origin_y, &walker, ccol, w, tick, seed as usize);
                            }
                        }
                        _ => {}
                    }
                    continue;
                };
                if key.kind == KeyEventKind::Release {
                    continue;
                }

                if is_ctrl(&key, 'c') || (key.code == KeyCode::Esc && state.is_empty()) {
                    clear_from(origin_y);
                    guard.restore();
                    return Err(UiError::Cancelled);
                }
                if is_ctrl(&key, 'p') {
                    clear_from(origin_y);
                    guard.restore();
                    return Ok(PromptBarAction::OpenSettings);
                }

                match key.code {
                    KeyCode::Enter => {
                        let query = state.text().trim().to_string();
                        if !query.is_empty() {
                            clear_from(origin_y);
                            guard.restore();
                            if query.eq_ignore_ascii_case("/settings") || query.eq_ignore_ascii_case("/config") {
                                return Ok(PromptBarAction::OpenSettings);
                            }
                            if query.eq_ignore_ascii_case("/model") || query.eq_ignore_ascii_case("/models") {
                                return Ok(PromptBarAction::OpenModel);
                            }
                            return Ok(PromptBarAction::Query(PromptBarResult { query, origin_y }));
                        }
                    }
                    _ => {
                        state.handle_key(&key);
                    }
                }

                tick = tick.wrapping_add(1);
                let (w, h) = term_size().unwrap_or((80, 24));
                let ccol = render_bar(origin_y, distro_tag, model_tag, &state, tick, false);
                if can_show_walker(show_mascot, w, h) && origin_y + 5 < h {
                    walker.step(w as usize, tick);
                    render_walker_scene(origin_y, &walker, ccol, w, tick, seed as usize);
                }
            }
            Ok(false) => {
                tick = tick.wrapping_add(1);
                let (w, h) = term_size().unwrap_or((80, 24));
                let ccol = render_bar(origin_y, distro_tag, model_tag, &state, tick, false);
                if can_show_walker(show_mascot, w, h) && origin_y + 5 < h {
                    walker.step(w as usize, tick);
                    render_walker_scene(origin_y, &walker, ccol, w, tick, seed as usize);
                }
            }
            Err(e) => {
                guard.restore();
                return Err(UiError::Io(e.to_string()));
            }
        }
    }
}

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
    let mut h = seed
        .wrapping_mul(2654435761)
        .wrapping_add(row_idx.wrapping_mul(97531))
        .wrapping_add(23);
    let mut stars: Vec<(usize, usize)> = Vec::with_capacity(target);
    for slot in 0..target {
        h = h.wrapping_mul(1664525).wrapping_add(1013904223);
        let seg_start = (slot * usable) / target;
        let seg_end = (((slot + 1) * usable) / target).max(seg_start + 1);
        let seg_w = (seg_end - seg_start).max(1);
        let col = 1 + seg_start + (h % seg_w);
        if stars.last().is_some_and(|&(prev, _)| col < prev + 10) {
            continue;
        }
        if let Some((s0, s1)) = skip_range {
            if col >= s0 && col < s1 {
                continue;
            }
        }
        if col < width {
            stars.push((col, (h >> 8) % 48));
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

fn render_walker_scene(
    origin_y: u16,
    walker: &WalkerState,
    cursor_col: usize,
    term_w: u16,
    tick: usize,
    seed: usize,
) {
    let w = term_w as usize;
    let max_pad = term_w.saturating_sub(10) as usize;
    let pad = (walker.x.max(0) as usize).min(max_pad);
    let (eyes, feet) = walker_expression(walker, cursor_col, tick);

    let cap_sprite = "  \x1b[38;2;167;139;250m▄▄▄▄▄\x1b[0m";
    let face_sprite = format!(
        " \x1b[38;2;167;139;250m▐\x1b[1;38;2;192;132;252;48;2;28;31;46m {eyes} \x1b[0m\x1b[38;2;167;139;250m▌\x1b[0m"
    );
    let feet_sprite = format!("  \x1b[38;2;129;140;248m{feet}\x1b[0m");
    let shadow_sprite = "  \x1b[38;2;58;64;92m·····\x1b[0m";

    let mut stdout = io::stdout();
    let _ = write!(stdout, "\x1b[?2026h");
    if walker.hopping {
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

fn render_bar(
    origin_y: u16,
    _distro_tag: &str,
    model_tag: &str,
    state: &PromptLineState,
    tick: usize,
    finalized: bool,
) -> usize {
    let (term_w, _) = term_size().unwrap_or((80, 24));
    let total_cols = term_w as usize;

    let show_chip = total_cols >= 34;
    // " kiko " (6) + " » " (3) = 9, or just "» " (2) on ultra-narrow screens
    let prefix_plain_len = if show_chip { 9 } else { 2 };

    // Right keycaps when editing, model pill when finalized
    let right_plain_len = if finalized {
        model_tag.chars().count() + 2
    } else {
        // " ^p " (4) + " " (1) + " ⏎ " (3) + " " (1) + " ^c " (4)
        13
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
            "\x1b[1;38;2;15;23;42;48;2;192;132;252m kiko \x1b[0m \x1b[1;38;2;192;132;252m»\x1b[0m "
        );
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
        let placeholder = "ask anything...";
        let ph_shown: String = placeholder
            .chars()
            .take(avail_input.saturating_sub(1).max(1))
            .collect();
        let ph_w: usize = ph_shown.chars().map(|c| c.width().unwrap_or(1)).sum();
        input_used_cols = 1 + ph_w;
        cursor_col = prefix_plain_len;
        let _ = write!(stdout, "{cursor_glyph}\x1b[38;2;100;116;139m{ph_shown}\x1b[0m");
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
                    "\x1b[38;2;148;163;184;48;2;34;37;54m ^p \x1b[0m \x1b[38;2;203;213;225;48;2;34;37;54m ⏎ \x1b[0m \x1b[38;2;148;163;184;48;2;34;37;54m ^c \x1b[0m"
                );
            }
        }
    }

    let _ = stdout.flush();
    cursor_col
}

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
    key.code == KeyCode::Char(ch) && key.modifiers.contains(KeyModifiers::CONTROL)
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
            mode: WalkerMode::Rest { ticks_left: 20, pose: IdlePose::Hop },
            hopping: true,
            pose_elapsed: 5,
            rng: 1,
        };
        assert_eq!(walker_expression(&hopping, 5, 0), ("^‿^", "▘   ▝"));

        let winking = WalkerState {
            x: 20,
            mode: WalkerMode::Rest { ticks_left: 20, pose: IdlePose::Wink },
            hopping: false,
            pose_elapsed: 8,
            rng: 1,
        };
        assert_eq!(walker_expression(&winking, 50, 0).0, "•‿-");

        let watching = WalkerState {
            x: 10,
            mode: WalkerMode::Stroll { goal_x: 2 },
            hopping: false,
            pose_elapsed: 0,
            rng: 1,
        };
        assert_eq!(walker_expression(&watching, 40, 0).0, "►_►");
        assert_eq!(walker_expression(&watching, 2, 0).0, "◄_◄");
        assert_eq!(walker_expression(&watching, 14, 0).0, "◓_◓");

        // Symmetric 4-phase stride: left lift, planted, right lift, planted (never asymmetric `▘▀`)
        let stride: Vec<&str> = [0, 3, 6, 9]
            .iter()
            .map(|&t| walker_expression(&watching, 14, t).1)
            .collect();
        assert_eq!(stride, vec![" ▀ ▝▀", "▀▘ ▝▀", "▀▘ ▀ ", "▀▘ ▝▀"]);
        for t in 0..24 {
            assert!(!walker_expression(&watching, 14, t).1.contains("▘▀"));
        }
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
}
