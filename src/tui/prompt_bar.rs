use super::{UiError, UiResult, RAW_MODE_ACTIVE};
use crossterm::cursor::{position as cursor_position, Hide, MoveTo, Show};
use crossterm::event::{poll, read, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, size as term_size, Clear, ClearType,
};
use std::io::{self, Write};
use std::sync::atomic::Ordering;
use std::time::Duration;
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

    pub fn text(&self) -> String {
        self.chars.iter().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.chars.is_empty()
    }

    fn visible_window(&self, max_cols: usize) -> (String, String) {
        if max_cols == 0 {
            return (String::new(), String::new());
        }
        let mut start = 0usize;
        let budget = max_cols.saturating_sub(1).max(1);
        loop {
            let before_width: usize = self.chars[start..self.cursor]
                .iter()
                .map(|c| c.width().unwrap_or(1))
                .sum();
            if before_width <= budget || start >= self.cursor {
                break;
            }
            start += 1;
        }

        let before: String = self.chars[start..self.cursor].iter().collect();
        let used: usize = before.chars().map(|c| c.width().unwrap_or(1)).sum();
        let mut after = String::new();
        let mut rem = budget.saturating_sub(used);
        for &ch in &self.chars[self.cursor..] {
            let w = ch.width().unwrap_or(1);
            if w > rem {
                break;
            }
            after.push(ch);
            rem -= w;
        }
        (before, after)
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
) -> UiResult<PromptBarResult> {
    match read_inline_action(distro_tag, model_tag, prefill).await? {
        PromptBarAction::Query(res) => Ok(res),
        PromptBarAction::OpenSettings | PromptBarAction::OpenModel => Err(UiError::Cancelled),
    }
}

/// Same in-place prompt bar, also supporting `Ctrl+P` / `/settings` and `/model` shortcuts.
pub async fn read_inline_action(
    distro_tag: &str,
    model_tag: &str,
    prefill: Option<&str>,
) -> UiResult<PromptBarAction> {
    let mut guard = RawGuard::enable()?;

    // Query cursor position BEFORE constructing EventStream so CPR replies aren't stolen.
    let (_, cur_y) = cursor_position().unwrap_or((0, 0));
    let origin_y = cur_y.saturating_sub(1);

    let mut state = PromptLineState::new(prefill);
    let mut tick: usize = 0;

    render_bar(origin_y, distro_tag, model_tag, &state, tick, false);

    // Use synchronous poll/read (no EventStream background thread!) so crossterm never
    // steals the subsequent CPR reply when KikoUi::attach() opens Viewport::Inline right after.
    loop {
        match poll(Duration::from_millis(140)) {
            Ok(true) => {
                let Ok(ev) = read() else { continue };
                let Event::Key(key) = ev else {
                    if matches!(ev, Event::Resize(_, _)) {
                        render_bar(origin_y, distro_tag, model_tag, &state, tick, false);
                    }
                    continue;
                };
                if key.kind == KeyEventKind::Release {
                    continue;
                }

                if is_ctrl(&key, 'c') || (key.code == KeyCode::Esc && state.is_empty()) {
                    let mut stdout = io::stdout();
                    let _ = execute!(stdout, MoveTo(0, origin_y), Clear(ClearType::FromCursorDown));
                    let _ = stdout.flush();
                    guard.restore();
                    return Err(UiError::Cancelled);
                }
                if is_ctrl(&key, 'p') {
                    let mut stdout = io::stdout();
                    let _ = execute!(stdout, MoveTo(0, origin_y), Clear(ClearType::CurrentLine));
                    let _ = stdout.flush();
                    guard.restore();
                    return Ok(PromptBarAction::OpenSettings);
                }

                match key.code {
                    KeyCode::Enter => {
                        let query = state.text().trim().to_string();
                        if !query.is_empty() {
                            let mut stdout = io::stdout();
                            let _ = execute!(stdout, MoveTo(0, origin_y), Clear(ClearType::CurrentLine));
                            let _ = stdout.flush();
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
                    KeyCode::Backspace => state.backspace(),
                    KeyCode::Delete => state.delete(),
                    KeyCode::Left => state.move_left(),
                    KeyCode::Right => state.move_right(),
                    KeyCode::Home => state.move_home(),
                    KeyCode::End => state.move_end(),
                    KeyCode::Char('a') if key.modifiers.contains(KeyModifiers::CONTROL) => state.move_home(),
                    KeyCode::Char('e') if key.modifiers.contains(KeyModifiers::CONTROL) => state.move_end(),
                    KeyCode::Char('w') if key.modifiers.contains(KeyModifiers::CONTROL) => state.delete_word_back(),
                    KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => state.clear(),
                    KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) && !key.modifiers.contains(KeyModifiers::ALT) => {
                        state.insert(c);
                    }
                    _ => {}
                }

                tick = 0;
                render_bar(origin_y, distro_tag, model_tag, &state, tick, false);
            }
            Ok(false) => {
                tick = tick.wrapping_add(1);
                render_bar(origin_y, distro_tag, model_tag, &state, tick, false);
            }
            Err(e) => {
                guard.restore();
                return Err(UiError::Io(e.to_string()));
            }
        }
    }
}

fn render_bar(
    origin_y: u16,
    distro_tag: &str,
    model_tag: &str,
    state: &PromptLineState,
    tick: usize,
    finalized: bool,
) {
    let (term_w, _) = term_size().unwrap_or((80, 24));
    let total_cols = term_w as usize;

    let use_pill = total_cols >= 52;
    let prefix_plain_len = if use_pill {
        // " kiko " (6) + " " (1) + " {distro} " (distro+2) + " › " (3)
        6 + 1 + distro_tag.chars().count() + 2 + 3
    } else {
        // " kiko " (6) + " › " (3)
        9
    };

    // Right keycaps when editing, model pill when finalized
    let right_plain_len = if finalized {
        model_tag.chars().count() + 2
    } else {
        // " ^p " (4) + " " (1) + " ⏎ " (3) + " " (1) + " ^c " (4)
        13
    };
    let show_right = total_cols >= prefix_plain_len + right_plain_len + 16;
    let right_reserved = if show_right { right_plain_len + 1 } else { 0 };
    let avail_input = total_cols.saturating_sub(prefix_plain_len + right_reserved + 1);

    let mut stdout = io::stdout();
    let _ = execute!(stdout, MoveTo(0, origin_y), Clear(ClearType::CurrentLine));

    // Signature pill chips matching ` kiko ` ` fedora 45 `
    let _ = write!(stdout, "\x1b[1;38;2;15;23;42;48;2;192;132;252m kiko \x1b[0m");
    if use_pill {
        let _ = write!(
            stdout,
            " \x1b[1;38;2;15;23;42;48;2;56;189;248m {} \x1b[0m \x1b[1;38;2;192;132;252m›\x1b[0m ",
            distro_tag
        );
    } else {
        let _ = write!(stdout, " \x1b[1;38;2;192;132;252m›\x1b[0m ");
    }

    let cursor_on = !finalized && (tick / 3) % 2 == 0;
    let cursor_glyph = if cursor_on {
        "\x1b[38;2;192;132;252m▎\x1b[0m"
    } else {
        " "
    };

    let input_used_cols: usize;
    if finalized {
        let trimmed = state.text().trim().to_string();
        let shown: String = trimmed.chars().take(avail_input.max(1)).collect();
        input_used_cols = shown.chars().map(|c| c.width().unwrap_or(1)).sum();
        let _ = write!(stdout, "\x1b[1;38;2;248;250;252m{shown}\x1b[0m");
    } else if state.is_empty() {
        let placeholder = "ask anything...";
        let ph_shown: String = placeholder
            .chars()
            .take(avail_input.saturating_sub(1).max(1))
            .collect();
        let ph_w: usize = ph_shown.chars().map(|c| c.width().unwrap_or(1)).sum();
        input_used_cols = 1 + ph_w;
        let _ = write!(stdout, "{cursor_glyph}\x1b[38;2;100;116;139m{ph_shown}\x1b[0m");
    } else {
        let (before, after) = state.visible_window(avail_input.max(2));
        let bw: usize = before.chars().map(|c| c.width().unwrap_or(1)).sum();
        let aw: usize = after.chars().map(|c| c.width().unwrap_or(1)).sum();
        input_used_cols = bw + 1 + aw;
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
}
