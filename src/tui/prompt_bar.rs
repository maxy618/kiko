use super::{UiError, UiResult, RAW_MODE_ACTIVE};
use crossterm::cursor::{position as cursor_position, Hide, MoveTo, Show};
use crossterm::event::{poll, read, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, size as term_size, Clear, ClearType,
};
use std::io::{self, Write};
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use unicode_width::UnicodeWidthChar;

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

#[derive(Debug, Clone, Default)]
pub struct PromptLineState {
    chars: Vec<char>,
    cursor: usize,
}

impl PromptLineState {
    pub fn new(initial: Option<&str>) -> Self {
        let chars: Vec<char> = initial.unwrap_or("").chars().collect();
        let cursor = chars.len();
        Self { chars, cursor }
    }

    pub fn insert(&mut self, c: char) {
        self.chars.insert(self.cursor, c);
        self.cursor += 1;
    }

    pub fn backspace(&mut self) {
        if self.cursor > 0 {
            self.cursor -= 1;
            self.chars.remove(self.cursor);
        }
    }

    pub fn delete(&mut self) {
        if self.cursor < self.chars.len() {
            self.chars.remove(self.cursor);
        }
    }

    pub fn move_left(&mut self) {
        if self.cursor > 0 {
            self.cursor -= 1;
        }
    }

    pub fn move_right(&mut self) {
        if self.cursor < self.chars.len() {
            self.cursor += 1;
        }
    }

    pub fn move_home(&mut self) {
        self.cursor = 0;
    }

    pub fn move_end(&mut self) {
        self.cursor = self.chars.len();
    }

    pub fn delete_word_back(&mut self) {
        while self.cursor > 0 && self.chars[self.cursor - 1].is_whitespace() {
            self.cursor -= 1;
            self.chars.remove(self.cursor);
        }
        while self.cursor > 0 && !self.chars[self.cursor - 1].is_whitespace() {
            self.cursor -= 1;
            self.chars.remove(self.cursor);
        }
    }

    pub fn clear(&mut self) {
        self.chars.clear();
        self.cursor = 0;
    }

    pub fn set_text(&mut self, text: &str) {
        self.chars = text.chars().collect();
        self.cursor = self.chars.len();
    }

    pub fn text(&self) -> String {
        self.chars.iter().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.chars.is_empty()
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

    /// Computes a single-line horizontal window around the cursor strictly fitting `max_cols`
    /// (`width(scrolled_indicator) + width(before) + 1 (cursor) + width(after) <= max_cols`).
    /// Returns `(before_cursor, after_cursor, scrolled_left)`.
    pub fn visible_window(&self, max_cols: usize) -> (String, String, bool) {
        if max_cols == 0 {
            return (String::new(), String::new(), false);
        }
        let mut start = 0usize;
        let base_budget = max_cols.saturating_sub(1);
        loop {
            let scrolled_left = start > 0;
            let indicator_w = usize::from(scrolled_left);
            let avail = base_budget.saturating_sub(indicator_w);
            let before_width: usize = self.chars[start..self.cursor]
                .iter()
                .map(|c| c.width().unwrap_or(1))
                .sum();
            if before_width <= avail || start >= self.cursor {
                break;
            }
            start += 1;
        }

        let scrolled_left = start > 0;
        let indicator_w = usize::from(scrolled_left);
        let avail = base_budget.saturating_sub(indicator_w);

        let before: String = self.chars[start..self.cursor].iter().collect();
        let used: usize = before.chars().map(|c| c.width().unwrap_or(1)).sum();
        let mut after = String::new();
        let mut rem = avail.saturating_sub(used);
        for &ch in &self.chars[self.cursor..] {
            let w = ch.width().unwrap_or(1);
            if w > rem {
                break;
            }
            after.push(ch);
            rem -= w;
        }
        (before, after, scrolled_left)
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
        execute!(stdout, Hide).map_err(|e| {
            let _ = disable_raw_mode();
            RAW_MODE_ACTIVE.store(false, Ordering::SeqCst);
            UiError::Io(e.to_string())
        })?;
        Ok(Self { active: true })
    }

    fn restore(&mut self) {
        if self.active {
            let mut stdout = io::stdout();
            let _ = execute!(stdout, Show);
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
    show_mascot && cols >= 36 && rows >= 8
}

/// Autonomous free-roaming state for the little buddy below the prompt bar.
/// He wanders playfully across the whole terminal width on his own while his eyes always track the cursor.
#[derive(Debug, Clone)]
pub struct WalkerState {
    pub x: isize,
    pub goal_x: isize,
    pub pause_ticks: usize,
    rng: u64,
}

impl WalkerState {
    pub fn new(seed: u64, start_x: isize, total_cols: usize) -> Self {
        let max_x = (total_cols as isize - 10).max(1);
        let x = start_x.clamp(1, max_x);
        let mut s = Self {
            x,
            goal_x: x,
            pause_ticks: 0,
            rng: seed | 1,
        };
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

    fn pick_next_goal(&mut self, total_cols: usize) {
        let max_x = (total_cols as isize - 10).max(1);
        if max_x <= 2 {
            self.goal_x = 1;
            self.pause_ticks = 8;
            return;
        }
        let span = max_x as u64;
        let min_dist = (max_x / 4).clamp(6, 18);
        let mut chosen = 1 + (self.next_rand() % span) as isize;
        for _ in 0..8 {
            if (chosen - self.x).abs() >= min_dist {
                break;
            }
            chosen = 1 + (self.next_rand() % span) as isize;
        }
        self.goal_x = chosen.clamp(1, max_x);
        self.pause_ticks = 6 + (self.next_rand() % 11) as usize;
    }

    pub fn clamp_to_width(&mut self, total_cols: usize) {
        let max_x = (total_cols as isize - 10).max(1);
        self.x = self.x.clamp(1, max_x);
        self.goal_x = self.goal_x.clamp(1, max_x);
    }

    pub fn step(&mut self, total_cols: usize, tick: usize) {
        self.clamp_to_width(total_cols);
        if self.x != self.goal_x {
            // Smooth, playful stroll: moves 2 out of every 3 ticks (at 75ms/tick)
            if tick % 3 != 0 {
                let delta = self.goal_x - self.x;
                self.x += delta.clamp(-1, 1);
            }
        } else if self.pause_ticks > 0 {
            self.pause_ticks -= 1;
        } else {
            self.pick_next_goal(total_cols);
        }
    }
}

/// Eyes ALWAYS watch the cursor column independently of where the buddy is walking.
pub fn walker_expression(
    buddy_x: isize,
    goal_x: isize,
    cursor_col: usize,
    tick: usize,
) -> (&'static str, &'static str) {
    let walking = buddy_x != goal_x;
    let dx = cursor_col as isize - (buddy_x + 4);
    let eyes = if tick % 34 == 32 {
        "·_·"
    } else if dx > 3 {
        if (tick / 8) % 3 == 1 {
            "◕_◕"
        } else {
            "►_►"
        }
    } else if dx < -3 {
        if (tick / 8) % 3 == 1 {
            "◔_◔"
        } else {
            "◄_◄"
        }
    } else if !walking && (tick / 10) % 3 == 1 {
        "^‿^"
    } else {
        "◓_◓"
    };

    let feet = if walking {
        match (tick / 2) % 4 {
            0 => "▘▀ ▝▀",
            1 => "▀▘ ▀▝",
            2 => "▘▀ ▀▝",
            _ => "▀▘ ▝▀",
        }
    } else if eyes == "^‿^" {
        if (tick / 3) % 2 == 0 {
            "▘   ▝"
        } else {
            "▀▘ ▝▀"
        }
    } else {
        "▀▘ ▝▀"
    };

    (eyes, feet)
}

/// Same in-place prompt bar, also supporting `Ctrl+P` / `/settings`, `/model`, and a free-roaming
/// buddy below the bar that wanders across the terminal while keeping his eyes on the cursor.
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
    if can_show_walker(show_mascot, init_w, init_h) && origin_y + 3 >= init_h {
        let need = (origin_y + 4).saturating_sub(init_h) as usize;
        let mut stdout = io::stdout();
        let _ = write!(stdout, "{}", "\n".repeat(need));
        let _ = stdout.flush();
        origin_y = init_h.saturating_sub(4);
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
        render_walker(origin_y, &walker, cur_col, init_w, tick);
    }

    // Use synchronous poll/read (no EventStream background thread!) so crossterm never
    // steals the subsequent CPR reply when KikoUi::attach() opens Viewport::Fixed right after.
    loop {
        match poll(Duration::from_millis(75)) {
            Ok(true) => {
                let Ok(ev) = read() else { continue };
                let Event::Key(key) = ev else {
                    if let Event::Resize(w, h) = ev {
                        let reserve = if can_show_walker(show_mascot, w, h) { 4 } else { 1 };
                        origin_y = origin_y.min(h.saturating_sub(reserve));
                        clear_from(origin_y);
                        let ccol = render_bar(origin_y, distro_tag, model_tag, &state, tick, false);
                        if can_show_walker(show_mascot, w, h) && origin_y + 3 < h {
                            walker.clamp_to_width(w as usize);
                            render_walker(origin_y, &walker, ccol, w, tick);
                        }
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
                if can_show_walker(show_mascot, w, h) && origin_y + 3 < h {
                    walker.step(w as usize, tick);
                    render_walker(origin_y, &walker, ccol, w, tick);
                }
            }
            Ok(false) => {
                tick = tick.wrapping_add(1);
                let (w, h) = term_size().unwrap_or((80, 24));
                let ccol = render_bar(origin_y, distro_tag, model_tag, &state, tick, false);
                if can_show_walker(show_mascot, w, h) && origin_y + 3 < h {
                    walker.step(w as usize, tick);
                    render_walker(origin_y, &walker, ccol, w, tick);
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

fn render_walker(
    origin_y: u16,
    walker: &WalkerState,
    cursor_col: usize,
    term_w: u16,
    tick: usize,
) {
    let max_pad = term_w.saturating_sub(10) as usize;
    let pad = (walker.x.max(0) as usize).min(max_pad);
    let indent = " ".repeat(pad);
    let (eyes, feet) = walker_expression(walker.x, walker.goal_x, cursor_col, tick);

    let mut stdout = io::stdout();
    let _ = execute!(stdout, MoveTo(0, origin_y + 1), Clear(ClearType::CurrentLine));
    let _ = write!(stdout, "{indent}  \x1b[38;2;167;139;250m▄▄▄▄▄\x1b[0m");

    let _ = execute!(stdout, MoveTo(0, origin_y + 2), Clear(ClearType::CurrentLine));
    let _ = write!(
        stdout,
        "{indent} \x1b[38;2;167;139;250m▐\x1b[1;38;2;192;132;252;48;2;28;31;46m {eyes} \x1b[0m\x1b[38;2;167;139;250m▌\x1b[0m"
    );

    let _ = execute!(stdout, MoveTo(0, origin_y + 3), Clear(ClearType::CurrentLine));
    let _ = write!(stdout, "{indent}  \x1b[38;2;129;140;248m{feet}\x1b[0m");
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
        let (before, after, scrolled_left) = state.visible_window(avail_input.max(2));
        let ind_w = usize::from(scrolled_left);
        let bw: usize = before.chars().map(|c| c.width().unwrap_or(1)).sum();
        let aw: usize = after.chars().map(|c| c.width().unwrap_or(1)).sum();
        input_used_cols = ind_w + bw + 1 + aw;
        cursor_col = prefix_plain_len + ind_w + bw;
        if scrolled_left {
            let _ = write!(stdout, "\x1b[38;2;100;116;139m‹\x1b[0m");
        }
        let _ = write!(
            stdout,
            "\x1b[1;38;2;248;250;252m{before}\x1b[0m{cursor_glyph}\x1b[1;38;2;248;250;252m{after}\x1b[0m"
        );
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
    fn walker_roams_autonomously_and_watches_cursor() {
        assert!(!can_show_walker(false, 80, 24));
        assert!(!can_show_walker(true, 30, 24));
        assert!(!can_show_walker(true, 80, 6));
        assert!(can_show_walker(true, 80, 24));

        // Autonomous roaming visits many positions across the terminal width without any input
        let mut w = WalkerState::new(0x1234_5678, 10, 80);
        let mut min_x = w.x;
        let mut max_x = w.x;
        let mut distinct = std::collections::BTreeSet::new();
        for t in 1..=260 {
            w.step(80, t);
            assert!((1..=70).contains(&w.x), "out of bounds: {}", w.x);
            min_x = min_x.min(w.x);
            max_x = max_x.max(w.x);
            distinct.insert(w.x);
        }
        assert!(distinct.len() >= 15, "buddy barely moved: {:?}", distinct.len());
        assert!(max_x - min_x >= 20, "roam range too small: {min_x}..={max_x}");

        // Eyes ALWAYS track cursor_col independently of walking direction
        let (look_right, _) = walker_expression(10, 2, 30, 0); // walking LEFT while cursor is RIGHT
        assert_eq!(look_right, "►_►");
        let (look_left, _) = walker_expression(40, 60, 10, 0); // walking RIGHT while cursor is LEFT
        assert_eq!(look_left, "◄_◄");
        let (look_up, _) = walker_expression(20, 40, 24, 0); // cursor directly above buddy center
        assert_eq!(look_up, "◓_◓");
    }
}
