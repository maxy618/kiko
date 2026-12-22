pub mod mascot;
pub mod prompt_bar;
pub mod settings;
pub mod setup;

use crate::agent::guard::ImpactLevel;
use crate::config::{format_captured_key, hotkey_badge, matches_hotkey, VoiceConfig, VoiceModelSize};
use crate::llm::models::ModelOption;
use crate::voice::{
    ensure_voice_ready, is_voice_ready, render_equalizer_bars, transcribe_wav, AudioRecorder,
    DownloadProgress,
};
use crossterm::cursor::{Hide, MoveTo, Show};
use crossterm::event::{
    poll, read, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEvent,
    KeyEventKind, KeyModifiers,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, size as term_size, Clear, ClearType,
};
use mascot::{
    render_inline_face, render_mascot_lines, render_shimmer_spans, MascotMood, MASCOT_HEIGHT,
    MASCOT_STAGE_WIDTH,
};
use prompt_bar::{DisplaySegment, PromptLineState};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph};
use ratatui::{Terminal, TerminalOptions, Viewport};
use std::future::Future;
use std::io::{self, Write};
use std::panic;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::time::interval;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub const INLINE_HEIGHT: u16 = 16;
pub const MAX_CARD_WIDTH: u16 = 86;
pub const MIN_MASCOT_TERMINAL_WIDTH: u16 = 56;
const MODEL_PILL_INNER_W: usize = 16;
const TICK_MS: u64 = 75; // ~13.3 FPS for silky smooth blink & shimmer wave
const DIVIDER_COLOR: Color = Color::Rgb(42, 46, 68);

pub(crate) static RAW_MODE_ACTIVE: AtomicBool = AtomicBool::new(false);

const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

// Signature pill-chip palette over calm rounded dark card
const INK_DARK: Color = Color::Rgb(15, 23, 42);
const KIKO_BG: Color = Color::Rgb(192, 132, 252);
const DISTRO_BG: Color = Color::Rgb(56, 189, 248);
const FRAME_BORDER: Color = Color::Rgb(58, 62, 86);

const ACCENT: Color = Color::Rgb(192, 132, 252);
const ACCENT_SOFT: Color = Color::Rgb(196, 181, 253);
const GREEN: Color = Color::Rgb(74, 222, 128);
const AMBER: Color = Color::Rgb(245, 158, 11);
const RED: Color = Color::Rgb(248, 113, 113);

const SURFACE_TRACE: Color = Color::Rgb(22, 24, 34);
const SURFACE_CARD: Color = Color::Rgb(26, 28, 40);
const SURFACE_ACTIVE: Color = Color::Rgb(45, 43, 72);
const SURFACE_KEYCAP: Color = Color::Rgb(34, 37, 54);

const TEXT_BRIGHT: Color = Color::Rgb(248, 250, 252);
const TEXT_MAIN: Color = Color::Rgb(203, 213, 225);
const TEXT_MUTED: Color = Color::Rgb(148, 163, 184);
const TEXT_DIM: Color = Color::Rgb(100, 116, 139);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepStatus {
    Active,
    Done,
    Warn,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepKind {
    Think,
    Check,
    Search,
    Fetch,
    Ask,
    Run,
    Todo,
    Guard,
}

impl StepKind {
    fn pill(self) -> (&'static str, Color, Color) {
        match self {
            StepKind::Think => ("think", Color::Rgb(196, 181, 253), Color::Rgb(42, 35, 64)),
            StepKind::Check => ("check", Color::Rgb(56, 189, 248), Color::Rgb(30, 58, 76)),
            StepKind::Search => ("web", Color::Rgb(125, 211, 252), Color::Rgb(30, 51, 70)),
            StepKind::Fetch => ("read", Color::Rgb(125, 211, 252), Color::Rgb(30, 51, 70)),
            StepKind::Ask => ("ask", Color::Rgb(192, 132, 252), Color::Rgb(42, 35, 64)),
            StepKind::Run => ("run", Color::Rgb(74, 222, 128), Color::Rgb(24, 52, 42)),
            StepKind::Todo => ("plan", Color::Rgb(196, 181, 253), Color::Rgb(42, 35, 64)),
            StepKind::Guard => ("guard", Color::Rgb(245, 158, 11), Color::Rgb(58, 43, 22)),
        }
    }

    fn visible_when_compact(self) -> bool {
        matches!(
            self,
            StepKind::Check | StepKind::Search | StepKind::Fetch | StepKind::Ask | StepKind::Run
        )
    }
}

#[derive(Debug, Clone)]
pub struct StepEntry {
    pub kind: StepKind,
    pub status: StepStatus,
    pub label: String,
    pub detail: Option<String>,
    pub invocation: Option<String>,
    pub started_at: Instant,
    pub elapsed_ms: Option<u128>,
}

impl StepEntry {
    fn visible_in_compact(&self) -> bool {
        self.kind.visible_when_compact()
            || (self.kind == StepKind::Think && self.status == StepStatus::Active)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TodoStatus {
    Pending,
    InProgress,
    Done,
    Skipped,
}

#[derive(Debug, Clone)]
pub struct TodoItem {
    pub text: String,
    pub status: TodoStatus,
}

#[derive(Debug, Clone)]
pub struct PollOption {
    pub label: String,
    pub hint: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PollQuestion {
    pub question: String,
    pub options: Vec<PollOption>,
    pub allow_custom: bool,
    pub is_question: bool,
}

#[derive(Debug, Clone)]
pub enum PollAnswer {
    Selected(usize, String),
    Custom(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfirmAction {
    Run(String),
    Edit(String),
    Skip,
}

pub struct ExitLogData<'a> {
    pub title: &'a str,
    pub summary: &'a str,
    pub changes: &'a [String],
    pub executed: &'a [(String, i32)],
    pub log_path: &'a str,
    pub is_error: bool,
    pub cancelled: bool,
    pub done_steps: usize,
}

#[derive(Debug, Clone)]
pub enum UiError {
    Cancelled,
    Io(String),
}

impl std::fmt::Display for UiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UiError::Cancelled => write!(f, "Cancelled by user"),
            UiError::Io(msg) => write!(f, "TUI error: {msg}"),
        }
    }
}

impl std::error::Error for UiError {}

pub type UiResult<T> = Result<T, UiError>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelPickerOutcome {
    Selected(String),
    AddCustom { name: String, id: String },
    Back,
}

#[derive(Debug, Clone)]
pub struct ModelPickerState {
    pub all_models: Vec<ModelOption>,
    pub query: String,
    pub filtered_indices: Vec<usize>,
    /// Index 0 is always `+ add your model`; 1..=filtered_indices.len() are the filtered models.
    pub cursor: usize,
    pub scroll: usize,
    pub current_model: String,
    pub fetched_live: bool,
}

impl ModelPickerState {
    pub fn new(all_models: Vec<ModelOption>, current_model: String, fetched_live: bool) -> Self {
        let mut s = Self {
            all_models,
            query: String::new(),
            filtered_indices: Vec::new(),
            cursor: 0,
            scroll: 0,
            current_model,
            fetched_live,
        };
        s.apply_filter(true);
        s
    }

    pub fn apply_filter(&mut self, prefer_first_model: bool) {
        let tokens: Vec<String> = self
            .query
            .to_lowercase()
            .split_whitespace()
            .map(String::from)
            .collect();

        self.filtered_indices = self
            .all_models
            .iter()
            .enumerate()
            .filter(|(_, m)| {
                if tokens.is_empty() {
                    return true;
                }
                let hay = format!(
                    "{} {} {}",
                    m.id,
                    m.display_name.as_deref().unwrap_or(""),
                    m.hint.as_deref().unwrap_or("")
                )
                .to_lowercase();
                tokens.iter().all(|tok| hay.contains(tok))
            })
            .map(|(i, _)| i)
            .collect();

        self.cursor = if prefer_first_model && !self.filtered_indices.is_empty() {
            1
        } else {
            0
        };
        self.scroll = 0;
    }

    pub fn total_rows(&self) -> usize {
        1 + self.filtered_indices.len()
    }

    pub fn move_up(&mut self, visible_rows: usize) {
        if self.cursor > 0 {
            self.cursor -= 1;
        }
        self.ensure_visible(visible_rows);
    }

    pub fn move_down(&mut self, visible_rows: usize) {
        let max = self.total_rows().saturating_sub(1);
        if self.cursor < max {
            self.cursor += 1;
        }
        self.ensure_visible(visible_rows);
    }

    pub fn page_up(&mut self, visible_rows: usize) {
        self.cursor = self.cursor.saturating_sub(visible_rows.max(1));
        self.ensure_visible(visible_rows);
    }

    pub fn page_down(&mut self, visible_rows: usize) {
        let max = self.total_rows().saturating_sub(1);
        self.cursor = (self.cursor + visible_rows.max(1)).min(max);
        self.ensure_visible(visible_rows);
    }

    pub fn ensure_visible(&mut self, visible_rows: usize) {
        let vis = visible_rows.max(1);
        if self.cursor < self.scroll {
            self.scroll = self.cursor;
        } else if self.cursor >= self.scroll + vis {
            self.scroll = self.cursor + 1 - vis;
        }
    }

    pub fn selected_model_id(&self) -> Option<String> {
        if self.cursor == 0 {
            return None;
        }
        let idx = *self.filtered_indices.get(self.cursor - 1)?;
        self.all_models.get(idx).map(|m| m.id.clone())
    }
}

#[derive(Debug, Clone)]
enum ActivePanel {
    None,
    Poll {
        questions: Vec<PollQuestion>,
        current: usize,
        answers: Vec<Option<PollAnswer>>,
        selected: usize,
        typing_custom: bool,
        custom_input: PromptLineState,
        allow_back: bool,
    },
    ModelPicker(ModelPickerState),
    Confirm {
        command: String,
        impact: ImpactLevel,
        description: Option<String>,
        warning: Option<String>,
        selected: usize, // 0 = Run, 1 = Edit, 2 = Skip
        editing: bool,
        edit_input: PromptLineState,
    },
    FollowUp {
        summary: String,
        next_tip: Option<String>,
        is_error: bool,
        summary_scroll: usize,
        input: PromptLineState,
    },
    TextInput {
        title: String,
        prompt_label: String,
        input: PromptLineState,
        masked: bool,
        hint: String,
        allow_back: bool,
    },
    VoiceDictation {
        stage: VoiceUiStage,
    },
    KeyCapture {
        status: Option<String>,
    },
}

#[derive(Debug, Clone)]
pub enum VoiceUiStage {
    Downloading {
        label: String,
        pct: u8,
        detail: String,
    },
    Recording {
        elapsed_secs: u64,
        bars: [u8; 12],
    },
    Transcribing,
    Notice(String),
}

pub struct KikoUi {
    terminal: Option<Terminal<CrosstermBackend<io::Stdout>>>,
    height: u16,
    anchor_y: u16,
    last_term_size: (u16, u16),
    last_area: Option<Rect>,
    anchor_origin_y: Option<u16>,
    distro_tag: String,
    model_tag: String,
    session_title: Option<String>,
    scramble_title: bool,
    show_mascot: bool,
    mood: MascotMood,
    tick: usize,
    selection_age: usize,
    trace_age: usize,
    scroll_glow: usize,
    followup_max_scroll: usize,
    anim_seed: usize,
    pub steps: Vec<StepEntry>,
    pub todo_title: Option<String>,
    pub todos: Vec<TodoItem>,
    pub expanded_thinking: bool,
    voice_cfg: VoiceConfig,
    panel: ActivePanel,
    restored: bool,
}

fn ensure_panic_hook() {
    static HOOK_SET: AtomicBool = AtomicBool::new(false);
    if HOOK_SET
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
    {
        let prev = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            if RAW_MODE_ACTIVE.load(Ordering::SeqCst) {
                let mut stdout = io::stdout();
                let _ = execute!(stdout, DisableBracketedPaste, Show);
                let _ = disable_raw_mode();
                RAW_MODE_ACTIVE.store(false, Ordering::SeqCst);
            }
            prev(info);
        }));
    }
}

fn initial_seed() -> usize {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as usize)
        .unwrap_or(0)
}

impl KikoUi {
    pub fn new_anchored(
        distro_tag: String,
        model_tag: String,
        show_mascot: bool,
        anchor_origin_y: Option<u16>,
        query_text: Option<String>,
    ) -> UiResult<Self> {
        ensure_panic_hook();
        let mut ui = Self {
            terminal: None,
            height: INLINE_HEIGHT,
            anchor_y: anchor_origin_y.unwrap_or(0),
            last_term_size: term_size().unwrap_or((80, 24)),
            last_area: None,
            anchor_origin_y,
            distro_tag,
            model_tag,
            session_title: query_text
                .filter(|q| !q.trim().is_empty())
                .map(|q| compact_fallback_title(&q, 28)),
            scramble_title: false,
            show_mascot,
            mood: MascotMood::Idle,
            tick: 0,
            selection_age: 0,
            trace_age: 0,
            scroll_glow: 0,
            followup_max_scroll: 0,
            anim_seed: initial_seed(),
            steps: Vec::new(),
            todo_title: None,
            todos: Vec::new(),
            expanded_thinking: false,
            voice_cfg: VoiceConfig::default(),
            panel: ActivePanel::None,
            restored: true,
        };
        ui.attach()?;
        Ok(ui)
    }

    pub fn set_voice_config(&mut self, cfg: VoiceConfig) {
        self.voice_cfg = cfg;
    }

    pub fn set_model_tag(&mut self, tag: String) {
        self.model_tag = tag;
    }

    pub fn set_title_pending(&mut self, pending: bool) {
        self.scramble_title = pending;
        if pending {
            self.session_title = None;
        }
    }

    pub fn set_session_title(&mut self, title: String) {
        let cleaned = fit_single_line(&title, 36);
        if !cleaned.is_empty() {
            self.session_title = Some(cleaned);
            self.scramble_title = false;
            let _ = self.render();
        }
    }

    pub fn done_step_count(&self) -> usize {
        self.steps
            .iter()
            .filter(|s| s.kind.visible_when_compact() && s.status == StepStatus::Done)
            .count()
    }

    pub fn set_mood(&mut self, mood: MascotMood) {
        self.mood = mood;
    }

    pub fn set_mascot_enabled(&mut self, enabled: bool) {
        self.show_mascot = enabled;
        let _ = self.render();
    }

    pub fn set_todos(&mut self, title: Option<String>, items: Vec<TodoItem>) {
        self.todo_title = title.filter(|s| !s.trim().is_empty());
        self.todos = items;
        let _ = self.render();
    }

    fn attach(&mut self) -> UiResult<()> {
        let (cols, rows) = term_size().unwrap_or((80, 24));
        self.height = INLINE_HEIGHT.min(rows.saturating_sub(2).max(8));
        enable_raw_mode().map_err(|e| UiError::Io(e.to_string()))?;
        RAW_MODE_ACTIVE.store(true, Ordering::SeqCst);
        let mut stdout = io::stdout();
        let _ = execute!(stdout, Hide, EnableBracketedPaste);

        let start_y = match self.anchor_origin_y {
            Some(y) => y,
            None => crossterm::cursor::position().unwrap_or((0, 0)).1,
        };
        if start_y.saturating_add(self.height) > rows {
            let need = start_y.saturating_add(self.height).saturating_sub(rows) as usize;
            let _ = write!(stdout, "{}", "\n".repeat(need));
            let _ = stdout.flush();
            self.anchor_y = rows.saturating_sub(self.height);
        } else {
            self.anchor_y = start_y;
        }

        let _ = execute!(
            stdout,
            MoveTo(0, self.anchor_y),
            Clear(ClearType::FromCursorDown)
        );
        let _ = stdout.flush();

        let backend = CrosstermBackend::new(io::stdout());
        let vp = Rect {
            x: 0,
            y: self.anchor_y,
            width: cols,
            height: self.height,
        };
        let term = Terminal::with_options(
            backend,
            TerminalOptions {
                viewport: Viewport::Fixed(vp),
            },
        )
        .map_err(|e| {
            let _ = execute!(io::stdout(), Show);
            let _ = disable_raw_mode();
            RAW_MODE_ACTIVE.store(false, Ordering::SeqCst);
            UiError::Io(e.to_string())
        })?;

        self.terminal = Some(term);
        self.last_term_size = (cols, rows);
        self.last_area = Some(vp);
        self.restored = false;
        self.render()?;
        Ok(())
    }

    fn handle_resize(&mut self, new_w: u16, new_h: u16) -> UiResult<()> {
        let (next_anchor, next_h) = compute_resize_anchor(self.anchor_y, new_h);
        self.anchor_y = next_anchor;
        self.height = next_h;
        self.last_term_size = (new_w, new_h);
        let _ = self.terminal.take();

        let mut stdout = io::stdout();
        let _ = write!(stdout, "\x1b[?2026h");
        let _ = execute!(
            stdout,
            MoveTo(0, self.anchor_y),
            Clear(ClearType::FromCursorDown)
        );
        let _ = stdout.flush();

        let backend = CrosstermBackend::new(io::stdout());
        let vp = Rect {
            x: 0,
            y: self.anchor_y,
            width: new_w,
            height: self.height,
        };
        let term = Terminal::with_options(
            backend,
            TerminalOptions {
                viewport: Viewport::Fixed(vp),
            },
        )
        .map_err(|e| {
            let _ = write!(io::stdout(), "\x1b[?2026l");
            UiError::Io(e.to_string())
        })?;
        self.terminal = Some(term);
        self.last_area = Some(vp);
        let _ = write!(io::stdout(), "\x1b[?2026l");
        let _ = io::stdout().flush();
        Ok(())
    }

    /// Erases the entire rounded TUI frame and restores cursor/raw mode cleanly.
    pub fn cancel_and_restore(&mut self) {
        if self.restored {
            return;
        }
        let anchor_y = self.anchor_y;
        let _ = self.terminal.take();
        let mut stdout = io::stdout();
        let _ = execute!(stdout, MoveTo(0, anchor_y), Clear(ClearType::FromCursorDown));
        let _ = execute!(stdout, DisableBracketedPaste, Show);
        let _ = stdout.flush();
        let _ = disable_raw_mode();
        RAW_MODE_ACTIVE.store(false, Ordering::SeqCst);
        self.restored = true;
    }

    /// Erases the interactive rounded box and prints an ultra-compact plain session log (2–3 lines).
    pub fn finish_session_log(&mut self, data: &ExitLogData<'_>) {
        self.cancel_and_restore();

        let (term_w, _) = term_size().unwrap_or((80, 24));
        let full_w = (term_w as usize).saturating_sub(4).max(36);

        let title = strip_markdown_plain(data.title);
        if title.is_empty() {
            println!("\x1b[2mkiko\x1b[0m");
        } else {
            println!("\x1b[2mkiko ·\x1b[0m {title}");
        }

        if data.cancelled {
            if data.done_steps == 0 {
                println!("  \x1b[2mcancelled (no changes)\x1b[0m");
            } else {
                let unit = if data.done_steps == 1 { "step" } else { "steps" };
                println!("  \x1b[2mcancelled ({} {unit})\x1b[0m", data.done_steps);
            }
        } else {
            let one_line = strip_markdown_plain(data.summary)
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("; ");
            let wrapped = wrap_words(&one_line, full_w);
            let sum_col = if data.is_error { "\x1b[38;2;248;113;113m" } else { "" };
            let sum_end = if data.is_error { "\x1b[0m" } else { "" };
            match wrapped.len() {
                0 => println!("  done"),
                1 => println!("  {sum_col}{}{sum_end}", wrapped[0]),
                2 => {
                    println!("  {sum_col}{}{sum_end}", wrapped[0]);
                    println!("  {sum_col}{}{sum_end}", wrapped[1]);
                }
                _ => {
                    println!("  {sum_col}{}{sum_end}", wrapped[0]);
                    println!("  {sum_col}{}{sum_end}", fit_single_line(&wrapped[1..].join(" "), full_w));
                }
            }
        }

        // Collect deduped change entries: explicit changes + executed commands
        let mut change_items: Vec<String> = Vec::new();
        for c in data.changes {
            let clean = strip_markdown_plain(c).trim().to_string();
            if !clean.is_empty() && !change_items.iter().any(|x| x.eq_ignore_ascii_case(&clean)) {
                change_items.push(clean);
            }
        }
        for (cmd, code) in data.executed {
            let tag = if *code == 0 {
                "ok".to_string()
            } else {
                format!("exit {code}")
            };
            change_items.push(format!("ran {} ({tag})", fit_single_line(cmd, 36)));
        }

        let log_part = if data.log_path.is_empty() {
            String::new()
        } else {
            format!("log: {}", data.log_path)
        };

        if change_items.is_empty() {
            if log_part.is_empty() {
                println!("  \x1b[2mno changes\x1b[0m");
            } else {
                let single = format!("no changes · {log_part}");
                if single.width() <= full_w {
                    println!("  \x1b[2m{single}\x1b[0m");
                } else {
                    println!("  \x1b[2mno changes\x1b[0m");
                    println!("  \x1b[2m{log_part}\x1b[0m");
                }
            }
        } else {
            let joined = change_items.join("; ");
            let combined = if log_part.is_empty() {
                format!("changed: {joined}")
            } else {
                format!("changed: {joined} · {log_part}")
            };
            if change_items.len() == 1 && combined.width() <= full_w {
                println!("  \x1b[2m{combined}\x1b[0m");
            } else {
                println!(
                    "  \x1b[2mchanged:\x1b[0m {}",
                    fit_single_line(&joined, full_w.saturating_sub(9))
                );
                if !log_part.is_empty() {
                    println!("  \x1b[2m{log_part}\x1b[0m");
                }
            }
        }
        let _ = io::stdout().flush();
    }

    /// Plain summary exit kept for setup/settings flows.
    pub fn finish_with_summary(&mut self, summary: &str, next_tip: Option<&str>, is_error: bool) {
        self.cancel_and_restore();

        let title = self.session_title.as_deref().unwrap_or("");
        if title.is_empty() {
            println!("\x1b[2mkiko\x1b[0m");
        } else {
            println!("\x1b[2mkiko:\x1b[0m {title}");
        }

        let (term_w, _) = term_size().unwrap_or((80, 24));
        let wrap_w = (term_w as usize).saturating_sub(6).max(36);
        let (glyph, color) = if is_error {
            ("error:", "248;113;113")
        } else {
            ("ok:", "74;222;128")
        };

        let plain = strip_markdown_plain(summary);
        let wrapped = wrap_words(&plain, wrap_w);
        for (idx, line) in wrapped.iter().enumerate() {
            if idx == 0 {
                println!("  \x1b[38;2;{color}m{glyph}\x1b[0m {line}");
            } else {
                println!("      {line}");
            }
        }
        if let Some(tip) = next_tip.filter(|t| !t.trim().is_empty()) {
            let clean_tip = tip.trim().replace('`', "");
            println!("  \x1b[2mnext:\x1b[0m {clean_tip}");
        }
        let _ = io::stdout().flush();
    }

    /// Erases the interactive box and prints a concise plain cancel log.
    pub fn finish_cancelled(&mut self) {
        let title = self.session_title.clone().unwrap_or_default();
        let done_steps = self.done_step_count();
        self.finish_session_log(&ExitLogData {
            title: &title,
            summary: "",
            changes: &[],
            executed: &[],
            log_path: "",
            is_error: false,
            cancelled: true,
            done_steps,
        });
    }

    pub fn push_active_step(
        &mut self,
        kind: StepKind,
        label: impl Into<String>,
        invocation: Option<String>,
    ) -> usize {
        let idx = self.steps.len();
        self.steps.push(StepEntry {
            kind,
            status: StepStatus::Active,
            label: clean_step_label(&label.into()),
            detail: None,
            invocation,
            started_at: Instant::now(),
            elapsed_ms: None,
        });
        let _ = self.render();
        idx
    }

    /// Pushes an already-completed step directly in a single render (avoids 1ms active flash after native TTY runs).
    pub fn push_completed_step(
        &mut self,
        kind: StepKind,
        status: StepStatus,
        label: impl Into<String>,
        invocation: Option<String>,
        detail: Option<String>,
    ) {
        self.steps.push(StepEntry {
            kind,
            status,
            label: clean_step_label(&label.into()),
            detail,
            invocation,
            started_at: Instant::now(),
            elapsed_ms: Some(0),
        });
        let _ = self.render();
    }

    pub fn update_step(
        &mut self,
        idx: usize,
        status: StepStatus,
        label: Option<String>,
        detail: Option<String>,
    ) {
        if let Some(step) = self.steps.get_mut(idx) {
            step.status = status;
            if let Some(l) = label {
                step.label = clean_step_label(&l);
            }
            step.detail = detail;
            step.elapsed_ms = Some(step.started_at.elapsed().as_millis());
        }
        let _ = self.render();
    }

    pub fn push_note(&mut self, kind: StepKind, status: StepStatus, label: impl Into<String>) {
        self.steps.push(StepEntry {
            kind,
            status,
            label: clean_step_label(&label.into()),
            detail: None,
            invocation: None,
            started_at: Instant::now(),
            elapsed_ms: None,
        });
        let _ = self.render();
    }

    /// Quiet trace entry (reasoning or silent PolicyGuard bounce) visible only via `Ctrl+O`.
    pub fn push_trace(
        &mut self,
        kind: StepKind,
        status: StepStatus,
        label: impl Into<String>,
        invocation: Option<String>,
    ) {
        self.steps.push(StepEntry {
            kind,
            status,
            label: clean_step_label(&label.into()),
            detail: None,
            invocation,
            started_at: Instant::now(),
            elapsed_ms: None,
        });
        if self.expanded_thinking {
            let _ = self.render();
        }
    }

    pub async fn run_with_spinner<F, T>(
        &mut self,
        mood: MascotMood,
        kind: StepKind,
        label: impl Into<String>,
        invocation: Option<String>,
        fut: F,
    ) -> UiResult<T>
    where
        F: Future<Output = T>,
    {
        self.mood = mood;
        let _idx = self.push_active_step(kind, label, invocation);
        let started = Instant::now();
        let min_visible = if matches!(kind, StepKind::Check | StepKind::Run) {
            Duration::from_millis(260)
        } else {
            Duration::from_millis(0)
        };
        let mut ticker = interval(Duration::from_millis(TICK_MS));
        tokio::pin!(fut);

        let result = loop {
            tokio::select! {
                res = &mut fut => break res,
                _ = ticker.tick() => {
                    while let Some(ev) = poll_event_immediate() {
                        if let Event::Key(key) = ev {
                            if key.kind == KeyEventKind::Release {
                                continue;
                            }
                            if is_ctrl(&key, 'c') {
                                self.cancel_and_restore();
                                return Err(UiError::Cancelled);
                            }
                            if is_toggle_trace(&key) {
                                self.expanded_thinking = !self.expanded_thinking;
                                if self.expanded_thinking {
                                    self.trace_age = 0;
                                }
                            }
                        }
                    }
                    self.tick = self.tick.wrapping_add(1);
                    if self.expanded_thinking {
                        self.trace_age = self.trace_age.saturating_add(1);
                    }
                    let _ = self.render();
                }
            }
        };

        // Prevent ultra-fast shell commands from flashing an active blue status for 1ms
        while started.elapsed() < min_visible {
            ticker.tick().await;
            while let Some(ev) = poll_event_immediate() {
                if let Event::Key(key) = ev {
                    if key.kind == KeyEventKind::Release {
                        continue;
                    }
                    if is_ctrl(&key, 'c') {
                        self.cancel_and_restore();
                        return Err(UiError::Cancelled);
                    }
                    if is_toggle_trace(&key) {
                        self.expanded_thinking = !self.expanded_thinking;
                        if self.expanded_thinking {
                            self.trace_age = 0;
                        }
                    }
                }
            }
            self.tick = self.tick.wrapping_add(1);
            if self.expanded_thinking {
                self.trace_age = self.trace_age.saturating_add(1);
            }
            let _ = self.render();
        }

        Ok(result)
    }

    pub async fn ask_menu_backable(
        &mut self,
        title: String,
        options: Vec<PollOption>,
        initial_selected: usize,
    ) -> UiResult<Option<PollAnswer>> {
        let mut answers = self
            .ask_poll_batch_inner(
                vec![PollQuestion {
                    question: title,
                    options,
                    allow_custom: false,
                    is_question: false,
                }],
                initial_selected,
                true,
            )
            .await?;
        Ok(answers.as_mut().and_then(|a| a.pop()))
    }

    pub async fn ask_poll(
        &mut self,
        question: String,
        options: Vec<PollOption>,
        allow_custom: bool,
    ) -> UiResult<PollAnswer> {
        let mut answers = self
            .ask_poll_batch(vec![PollQuestion {
                question,
                options,
                allow_custom,
                is_question: true,
            }])
            .await?;
        Ok(answers
            .pop()
            .unwrap_or_else(|| PollAnswer::Custom(String::new())))
    }

    pub async fn ask_poll_batch(
        &mut self,
        questions: Vec<PollQuestion>,
    ) -> UiResult<Vec<PollAnswer>> {
        Ok(self
            .ask_poll_batch_inner(questions, 0, false)
            .await?
            .unwrap_or_default())
    }

    async fn ask_poll_batch_inner(
        &mut self,
        questions: Vec<PollQuestion>,
        initial_selected: usize,
        allow_back: bool,
    ) -> UiResult<Option<Vec<PollAnswer>>> {
        if questions.is_empty() {
            return Ok(Some(Vec::new()));
        }
        let q_count = questions.len();
        let clamped_init = initial_selected.min(questions[0].options.len().saturating_sub(1));
        self.mood = MascotMood::Asking;
        self.selection_age = 0;
        self.panel = ActivePanel::Poll {
            questions,
            current: 0,
            answers: vec![None; q_count],
            selected: clamped_init,
            typing_custom: false,
            custom_input: PromptLineState::default(),
            allow_back,
        };
        self.render()?;

        loop {
            let Some(ev) = poll_event_wait(TICK_MS) else {
                self.tick = self.tick.wrapping_add(1);
                self.selection_age = self.selection_age.saturating_add(1);
                if self.expanded_thinking {
                    self.trace_age = self.trace_age.saturating_add(1);
                }
                let _ = self.render();
                continue;
            };
            let Event::Key(key) = ev else {
                match ev {
                    Event::Paste(text) => {
                        if let ActivePanel::Poll {
                            typing_custom: true,
                            custom_input,
                            ..
                        } = &mut self.panel
                        {
                            custom_input.insert_paste(text);
                            let _ = self.render();
                        }
                    }
                    Event::Resize(_, _) => {
                        let _ = self.render();
                    }
                    _ => {}
                }
                continue;
            };
            if key.kind == KeyEventKind::Release {
                continue;
            }
            if is_ctrl(&key, 'c') {
                self.cancel_and_restore();
                return Err(UiError::Cancelled);
            }
            if is_toggle_trace(&key) {
                self.expanded_thinking = !self.expanded_thinking;
                if self.expanded_thinking {
                    self.trace_age = 0;
                }
                let _ = self.render();
                continue;
            }

            let mut finished_all: Option<Option<Vec<PollAnswer>>> = None;
            let mut reset_age = false;
            let mut trigger_voice = false;
            let v_hotkey = self.voice_cfg.hotkey.clone();
            if let ActivePanel::Poll {
                questions,
                current,
                answers,
                selected,
                typing_custom,
                custom_input,
                allow_back,
            } = &mut self.panel
            {
                let q = &questions[*current];
                let total = q.options.len() + usize::from(q.allow_custom);
                let mut commit: Option<PollAnswer> = None;

                if total == 0 {
                    commit = Some(PollAnswer::Custom(String::new()));
                } else if *typing_custom {
                    if matches_hotkey(&v_hotkey, &key) {
                        trigger_voice = true;
                    } else {
                        match key.code {
                            KeyCode::Esc => *typing_custom = false,
                            KeyCode::Enter => {
                                let val = custom_input.text().trim().to_string();
                                if !val.is_empty() {
                                    commit = Some(PollAnswer::Custom(val));
                                }
                            }
                            _ => {
                                custom_input.handle_key(&key);
                            }
                        }
                    }
                } else {
                    match key.code {
                        KeyCode::Up | KeyCode::Char('k') => {
                            *selected = if *selected == 0 { total - 1 } else { *selected - 1 };
                            reset_age = true;
                        }
                        KeyCode::Down | KeyCode::Char('j') => {
                            *selected = (*selected + 1) % total;
                            reset_age = true;
                        }
                        KeyCode::Esc | KeyCode::Left if *current > 0 => {
                            *current -= 1;
                            *selected = match answers[*current] {
                                Some(PollAnswer::Selected(i, _)) => i,
                                _ => 0,
                            };
                            *typing_custom = false;
                            custom_input.clear();
                            reset_age = true;
                        }
                        KeyCode::Esc if *allow_back && *current == 0 => {
                            finished_all = Some(None);
                        }
                        KeyCode::Enter => {
                            if q.allow_custom && *selected == q.options.len() {
                                *typing_custom = true;
                            } else {
                                let label = q.options[*selected].label.clone();
                                commit = Some(PollAnswer::Selected(*selected, label));
                            }
                        }
                        _ => {}
                    }
                }

                if let Some(ans) = commit {
                    answers[*current] = Some(ans);
                    if *current + 1 < questions.len() {
                        *current += 1;
                        *selected = 0;
                        *typing_custom = false;
                        custom_input.clear();
                        reset_age = true;
                    } else {
                        finished_all = Some(Some(
                            answers
                                .drain(..)
                                .map(|a| a.unwrap_or_else(|| PollAnswer::Custom(String::new())))
                                .collect(),
                        ));
                    }
                }
            }

            if trigger_voice {
                if let Some(txt) = self.run_voice_dictation_overlay().await? {
                    if let ActivePanel::Poll { custom_input, .. } = &mut self.panel {
                        custom_input.insert_transcript(&txt);
                    }
                }
            }
            if trigger_voice {
                if let Some(txt) = self.run_voice_dictation_overlay().await? {
                    if let ActivePanel::Poll { custom_input, .. } = &mut self.panel {
                        custom_input.insert_transcript(&txt);
                    }
                }
            }
            if reset_age {
                self.selection_age = 0;
            }
            if let Some(all) = finished_all {
                self.panel = ActivePanel::None;
                self.render()?;
                return Ok(all);
            }
            self.render()?;
        }
    }

    /// Real-time searchable model picker with `+ add your model` permanently pinned at index 0
    /// (accessible simply by pressing `Up` above the first model!).
    pub async fn ask_model_picker(
        &mut self,
        models: Vec<ModelOption>,
        current_model: String,
        fetched_live: bool,
    ) -> UiResult<ModelPickerOutcome> {
        self.mood = MascotMood::Asking;
        self.selection_age = 0;
        self.panel = ActivePanel::ModelPicker(ModelPickerState::new(
            models,
            current_model,
            fetched_live,
        ));
        self.render()?;

        let mut pick_result: Option<ModelPickerOutcome> = None;
        let mut prefill_id = String::new();

        loop {
            let Some(ev) = poll_event_wait(TICK_MS) else {
                self.tick = self.tick.wrapping_add(1);
                self.selection_age = self.selection_age.saturating_add(1);
                let _ = self.render();
                continue;
            };
            let Event::Key(key) = ev else {
                if matches!(ev, Event::Resize(_, _)) {
                    let _ = self.render();
                }
                continue;
            };
            if key.kind == KeyEventKind::Release {
                continue;
            }
            if is_ctrl(&key, 'c') {
                self.cancel_and_restore();
                return Err(UiError::Cancelled);
            }

            let vis_rows = self.model_picker_visible_rows();
            let mut enter_add_custom = false;
            let mut reset_age = false;

            if let ActivePanel::ModelPicker(state) = &mut self.panel {
                match key.code {
                    KeyCode::Up => {
                        state.move_up(vis_rows);
                        reset_age = true;
                    }
                    KeyCode::Down => {
                        state.move_down(vis_rows);
                        reset_age = true;
                    }
                    KeyCode::PageUp => {
                        state.page_up(vis_rows);
                        reset_age = true;
                    }
                    KeyCode::PageDown => {
                        state.page_down(vis_rows);
                        reset_age = true;
                    }
                    KeyCode::Esc => {
                        if !state.query.is_empty() {
                            state.query.clear();
                            state.apply_filter(true);
                            reset_age = true;
                        } else {
                            pick_result = Some(ModelPickerOutcome::Back);
                        }
                    }
                    KeyCode::Backspace => {
                        state.query.pop();
                        state.apply_filter(true);
                        reset_age = true;
                    }
                    KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        state.query.clear();
                        state.apply_filter(true);
                        reset_age = true;
                    }
                    KeyCode::Enter => {
                        if state.cursor == 0 {
                            prefill_id = state.query.trim().to_string();
                            enter_add_custom = true;
                        } else if let Some(id) = state.selected_model_id() {
                            pick_result = Some(ModelPickerOutcome::Selected(id));
                        }
                    }
                    KeyCode::Char(c)
                        if !key.modifiers.contains(KeyModifiers::CONTROL)
                            && !key.modifiers.contains(KeyModifiers::ALT) =>
                    {
                        state.query.push(c);
                        state.apply_filter(true);
                        reset_age = true;
                    }
                    _ => {}
                }
            }

            if reset_age {
                self.selection_age = 0;
            }
            if enter_add_custom {
                let saved_picker = self.panel.clone();
                let name = match self
                    .prompt_text_backable(
                        "Add your model — display name".to_string(),
                        "name ›".to_string(),
                        String::new(),
                        false,
                        "Optional label (leave blank to use model ID)".to_string(),
                    )
                    .await?
                {
                    Some(v) => v,
                    None => {
                        self.panel = saved_picker;
                        self.mood = MascotMood::Asking;
                        self.render()?;
                        continue;
                    }
                };
                let id = match self
                    .prompt_text_backable(
                        "Add your model — API model ID".to_string(),
                        "id ›".to_string(),
                        prefill_id.clone(),
                        false,
                        "Exact identifier sent to the provider API".to_string(),
                    )
                    .await?
                {
                    Some(v) => v,
                    None => {
                        self.panel = saved_picker;
                        self.mood = MascotMood::Asking;
                        self.render()?;
                        continue;
                    }
                };
                if id.trim().is_empty() {
                    self.panel = saved_picker;
                    self.mood = MascotMood::Asking;
                    self.render()?;
                    continue;
                }
                let final_name = if name.trim().is_empty() {
                    id.trim().to_string()
                } else {
                    name.trim().to_string()
                };
                return Ok(ModelPickerOutcome::AddCustom {
                    name: final_name,
                    id: id.trim().to_string(),
                });
            }

            if let Some(outcome) = pick_result {
                self.panel = ActivePanel::None;
                self.render()?;
                return Ok(outcome);
            }
            self.render()?;
        }
    }

    fn model_picker_visible_rows(&self) -> usize {
        // Account for border (2), header (1), header spacer (1), search bar (1), footer spacer (1), footer (1)
        let h = self.height.saturating_sub(7) as usize;
        h.max(2)
    }

    pub async fn confirm_command(
        &mut self,
        command: String,
        impact: ImpactLevel,
        description: Option<String>,
        warning: Option<String>,
    ) -> UiResult<ConfirmAction> {
        self.mood = MascotMood::Confirm;
        self.selection_age = 0;
        let default_sel = if impact.is_high_risk() { 2 } else { 0 };
        self.panel = ActivePanel::Confirm {
            command,
            impact,
            description: description.map(|d| clean_step_label(&d)),
            warning,
            selected: default_sel,
            editing: false,
            edit_input: PromptLineState::default(),
        };
        self.render()?;

        loop {
            let Some(ev) = poll_event_wait(TICK_MS) else {
                self.tick = self.tick.wrapping_add(1);
                self.selection_age = self.selection_age.saturating_add(1);
                if self.expanded_thinking {
                    self.trace_age = self.trace_age.saturating_add(1);
                }
                let _ = self.render();
                continue;
            };
            let Event::Key(key) = ev else {
                match ev {
                    Event::Paste(text) => {
                        if let ActivePanel::Confirm {
                            editing: true,
                            edit_input,
                            ..
                        } = &mut self.panel
                        {
                            edit_input.insert_paste(text);
                            let _ = self.render();
                        }
                    }
                    Event::Resize(_, _) => {
                        let _ = self.render();
                    }
                    _ => {}
                }
                continue;
            };
            if key.kind == KeyEventKind::Release {
                continue;
            }
            if is_ctrl(&key, 'c') {
                self.cancel_and_restore();
                return Err(UiError::Cancelled);
            }
            if is_toggle_trace(&key) {
                self.expanded_thinking = !self.expanded_thinking;
                if self.expanded_thinking {
                    self.trace_age = 0;
                }
                let _ = self.render();
                continue;
            }

            let mut result: Option<ConfirmAction> = None;
            let mut trigger_voice = false;
            let v_hotkey = self.voice_cfg.hotkey.clone();
            if let ActivePanel::Confirm {
                command,
                selected,
                editing,
                edit_input,
                ..
            } = &mut self.panel
            {
                if *editing {
                    if matches_hotkey(&v_hotkey, &key) {
                        trigger_voice = true;
                    } else {
                        match key.code {
                            KeyCode::Esc => *editing = false,
                            KeyCode::Tab => {
                                if edit_input.is_empty() {
                                    edit_input.set_text(command);
                                }
                            }
                            KeyCode::Enter => {
                                let trimmed = edit_input.text().trim().to_string();
                                if !trimmed.is_empty() {
                                    result = Some(ConfirmAction::Edit(trimmed));
                                }
                            }
                            _ => {
                                edit_input.handle_key(&key);
                            }
                        }
                    }
                } else {
                    match key.code {
                        KeyCode::Left | KeyCode::Char('h') => {
                            *selected = if *selected == 0 { 2 } else { *selected - 1 };
                        }
                        KeyCode::Right | KeyCode::Char('l') | KeyCode::Tab => {
                            *selected = (*selected + 1) % 3;
                        }
                        KeyCode::Esc => {
                            result = Some(ConfirmAction::Skip);
                        }
                        KeyCode::Enter => match *selected {
                            0 => result = Some(ConfirmAction::Run(command.clone())),
                            1 => {
                                edit_input.clear();
                                *editing = true;
                            }
                            _ => result = Some(ConfirmAction::Skip),
                        },
                        _ => {}
                    }
                }
            }

            if trigger_voice {
                if let Some(txt) = self.run_voice_dictation_overlay().await? {
                    if let ActivePanel::Confirm { edit_input, .. } = &mut self.panel {
                        edit_input.insert_transcript(&txt);
                    }
                }
            }
            if let Some(action) = result {
                self.panel = ActivePanel::None;
                self.render()?;
                return Ok(action);
            }
            self.render()?;
        }
    }

    /// Shows the finished answer inside the same rounded frame with a unified `» anything else?` input.
    /// Returns `Ok(Some(prompt))` for a follow-up turn, or `Ok(None)` when the user exits (`Ctrl+C`, `Esc`, or empty `Enter`).
    pub async fn ask_followup(
        &mut self,
        summary: String,
        next_tip: Option<String>,
        is_error: bool,
    ) -> UiResult<Option<String>> {
        self.mood = if is_error {
            MascotMood::Error
        } else {
            MascotMood::Success
        };
        self.panel = ActivePanel::FollowUp {
            summary,
            next_tip,
            is_error,
            summary_scroll: 0,
            input: PromptLineState::default(),
        };
        self.render()?;

        loop {
            let Some(ev) = poll_event_wait(TICK_MS) else {
                self.tick = self.tick.wrapping_add(1);
                self.scroll_glow = self.scroll_glow.saturating_sub(1);
                if self.expanded_thinking {
                    self.trace_age = self.trace_age.saturating_add(1);
                }
                let _ = self.render();
                continue;
            };
            let Event::Key(key) = ev else {
                match ev {
                    Event::Paste(text) => {
                        if let ActivePanel::FollowUp { input, .. } = &mut self.panel {
                            input.insert_paste(text);
                            let _ = self.render();
                        }
                    }
                    Event::Resize(_, _) => {
                        let _ = self.render();
                    }
                    _ => {}
                }
                continue;
            };
            if key.kind == KeyEventKind::Release {
                continue;
            }
            if is_ctrl(&key, 'c') {
                self.panel = ActivePanel::None;
                return Ok(None);
            }
            if is_toggle_trace(&key) {
                self.expanded_thinking = !self.expanded_thinking;
                if self.expanded_thinking {
                    self.trace_age = 0;
                }
                let _ = self.render();
                continue;
            }

            let mut done: Option<Option<String>> = None;
            let mut trigger_voice = false;
            let mut did_scroll = false;
            let max_scroll = self.followup_max_scroll;
            let v_hotkey = self.voice_cfg.hotkey.clone();
            if let ActivePanel::FollowUp {
                summary_scroll,
                input,
                ..
            } = &mut self.panel
            {
                if matches_hotkey(&v_hotkey, &key) {
                    trigger_voice = true;
                } else {
                    match key.code {
                        KeyCode::Up => {
                            let prev = *summary_scroll;
                            *summary_scroll = summary_scroll.saturating_sub(1).min(max_scroll);
                            if *summary_scroll != prev || max_scroll > 0 {
                                did_scroll = true;
                            }
                        }
                        KeyCode::Down => {
                            let prev = *summary_scroll;
                            *summary_scroll = summary_scroll.saturating_add(1).min(max_scroll);
                            if *summary_scroll != prev || max_scroll > 0 {
                                did_scroll = true;
                            }
                        }
                        KeyCode::PageUp => {
                            let prev = *summary_scroll;
                            *summary_scroll = summary_scroll.saturating_sub(4).min(max_scroll);
                            if *summary_scroll != prev || max_scroll > 0 {
                                did_scroll = true;
                            }
                        }
                        KeyCode::PageDown => {
                            let prev = *summary_scroll;
                            *summary_scroll = summary_scroll.saturating_add(4).min(max_scroll);
                            if *summary_scroll != prev || max_scroll > 0 {
                                did_scroll = true;
                            }
                        }
                        KeyCode::Esc if input.is_empty() => {
                            done = Some(None);
                        }
                        KeyCode::Enter => {
                            let trimmed = input.text().trim().to_string();
                            if trimmed.is_empty() {
                                done = Some(None);
                            } else {
                                done = Some(Some(trimmed));
                            }
                        }
                        _ => {
                            input.handle_key(&key);
                        }
                    }
                }
            }
            if did_scroll {
                self.scroll_glow = 14;
            }

            if trigger_voice {
                if let Some(txt) = self.run_voice_dictation_overlay().await? {
                    if let ActivePanel::FollowUp { input, .. } = &mut self.panel {
                        input.insert_transcript(&txt);
                    }
                }
            }
            if let Some(res) = done {
                self.panel = ActivePanel::None;
                self.render()?;
                return Ok(res);
            }
            self.render()?;
        }
    }

    pub async fn prompt_text_backable(
        &mut self,
        title: String,
        prompt_label: String,
        initial: String,
        masked: bool,
        hint: String,
    ) -> UiResult<Option<String>> {
        self.mood = MascotMood::Asking;
        self.panel = ActivePanel::TextInput {
            title,
            prompt_label,
            input: PromptLineState::new(if initial.is_empty() {
                None
            } else {
                Some(&initial)
            }),
            masked,
            hint,
            allow_back: true,
        };
        self.render()?;

        loop {
            let Some(ev) = poll_event_wait(TICK_MS) else {
                self.tick = self.tick.wrapping_add(1);
                let _ = self.render();
                continue;
            };
            let Event::Key(key) = ev else {
                match ev {
                    Event::Paste(text) => {
                        if let ActivePanel::TextInput { input, .. } = &mut self.panel {
                            // Keep API keys and URLs as raw chars so masked/editable fields work normally
                            input.insert_raw_str(&text);
                            let _ = self.render();
                        }
                    }
                    Event::Resize(_, _) => {
                        let _ = self.render();
                    }
                    _ => {}
                }
                continue;
            };
            if key.kind == KeyEventKind::Release {
                continue;
            }
            if is_ctrl(&key, 'c') {
                self.cancel_and_restore();
                return Err(UiError::Cancelled);
            }

            let mut done: Option<Option<String>> = None;
            if let ActivePanel::TextInput { input, .. } = &mut self.panel {
                match key.code {
                    KeyCode::Esc => {
                        done = Some(None);
                    }
                    KeyCode::Enter => {
                        done = Some(Some(input.text().trim().to_string()));
                    }
                    _ => {
                        input.handle_key(&key);
                    }
                }
            }

            if let Some(val) = done {
                self.panel = ActivePanel::None;
                self.render()?;
                return Ok(val);
            }
            self.render()?;
        }
    }

    /// Captures a custom key combination (`Ctrl+<key>`, `Alt+<key>`, or `F1-F12`).
    pub async fn capture_hotkey_overlay(&mut self) -> UiResult<Option<String>> {
        let saved_panel = self.panel.clone();
        let saved_mood = self.mood;
        self.mood = MascotMood::Asking;
        self.panel = ActivePanel::KeyCapture { status: None };
        self.render()?;

        loop {
            let Some(ev) = poll_event_wait(TICK_MS) else {
                self.tick = self.tick.wrapping_add(1);
                let _ = self.render();
                continue;
            };
            let Event::Key(key) = ev else {
                if matches!(ev, Event::Resize(_, _)) {
                    let _ = self.render();
                }
                continue;
            };
            if key.kind == KeyEventKind::Release {
                continue;
            }
            if is_ctrl(&key, 'c') {
                self.cancel_and_restore();
                return Err(UiError::Cancelled);
            }
            if key.code == KeyCode::Esc {
                self.panel = saved_panel;
                self.mood = saved_mood;
                self.render()?;
                return Ok(None);
            }
            if let Some(spec) = format_captured_key(&key) {
                self.panel = saved_panel;
                self.mood = saved_mood;
                self.render()?;
                return Ok(Some(spec));
            }
            self.panel = ActivePanel::KeyCapture {
                status: Some("use Ctrl+<letter>, Alt+<letter>, or F1-F12".to_string()),
            };
            self.render()?;
        }
    }

    /// Downloads the Whisper engine + selected model with a live in-frame progress bar.
    pub async fn download_voice_model_overlay(&mut self, size: VoiceModelSize) -> UiResult<bool> {
        let saved_panel = self.panel.clone();
        let saved_mood = self.mood;
        let progress = DownloadProgress::new(size.display_name());
        let p_clone = Arc::clone(&progress);
        let task = tokio::spawn(async move { ensure_voice_ready(size, p_clone).await });
        self.mood = MascotMood::Working;

        loop {
            let (stage, dl, tot, pct) = progress.snapshot();
            let dl_mb = dl as f64 / (1024.0 * 1024.0);
            let tot_mb = tot as f64 / (1024.0 * 1024.0);
            let detail = if tot > 0 {
                format!("{dl_mb:.0}/{tot_mb:.0} MB")
            } else {
                format!("{dl_mb:.1} MB")
            };
            self.panel = ActivePanel::VoiceDictation {
                stage: VoiceUiStage::Downloading {
                    label: stage,
                    pct,
                    detail,
                },
            };
            self.render()?;

            if task.is_finished() {
                let ok = match task.await {
                    Ok(Ok(_)) => true,
                    Ok(Err(e)) => {
                        self.show_voice_notice(format!("download failed: {e}")).await?;
                        false
                    }
                    Err(_) => false,
                };
                self.panel = saved_panel;
                self.mood = saved_mood;
                self.render()?;
                return Ok(ok);
            }

            if let Some(ev) = poll_event_wait(TICK_MS) {
                if let Event::Key(key) = ev {
                    if key.kind == KeyEventKind::Release {
                        continue;
                    }
                    if is_ctrl(&key, 'c') {
                        task.abort();
                        self.cancel_and_restore();
                        return Err(UiError::Cancelled);
                    }
                    if key.code == KeyCode::Esc {
                        task.abort();
                        self.panel = saved_panel;
                        self.mood = saved_mood;
                        self.render()?;
                        return Ok(false);
                    }
                }
            }
            self.tick = self.tick.wrapping_add(1);
        }
    }

    async fn show_voice_notice(&mut self, msg: String) -> UiResult<()> {
        self.mood = MascotMood::Error;
        self.panel = ActivePanel::VoiceDictation {
            stage: VoiceUiStage::Notice(msg),
        };
        self.render()?;
        let until = Instant::now() + Duration::from_millis(1600);
        while Instant::now() < until {
            if let Some(ev) = poll_event_wait(TICK_MS) {
                if let Event::Key(key) = ev {
                    if key.kind == KeyEventKind::Release {
                        continue;
                    }
                    if is_ctrl(&key, 'c') {
                        self.cancel_and_restore();
                        return Err(UiError::Cancelled);
                    }
                    break;
                }
            }
            self.tick = self.tick.wrapping_add(1);
            let _ = self.render();
        }
        Ok(())
    }

    /// Reusable in-frame voice dictation overlay used by FollowUp, Confirm Edit, and Poll Custom inputs.
    pub async fn run_voice_dictation_overlay(&mut self) -> UiResult<Option<String>> {
        let saved_panel = self.panel.clone();
        let saved_mood = self.mood;
        let model_size = self.voice_cfg.model;
        let v_hotkey = self.voice_cfg.hotkey.clone();

        if !is_voice_ready(model_size) {
            let ok = self.download_voice_model_overlay(model_size).await?;
            if !ok {
                self.panel = saved_panel;
                self.mood = saved_mood;
                self.render()?;
                return Ok(None);
            }
        }

        let recorder = match AudioRecorder::start() {
            Ok(r) => r,
            Err(e) => {
                self.show_voice_notice(e.to_string()).await?;
                self.panel = saved_panel;
                self.mood = saved_mood;
                self.render()?;
                return Ok(None);
            }
        };

        let started = Instant::now();
        self.mood = MascotMood::Listening;
        let mut active_rec = Some(recorder);

        let wav_path = loop {
            let bars = active_rec
                .as_ref()
                .map(AudioRecorder::equalizer_bars)
                .unwrap_or([0u8; 12]);
            self.panel = ActivePanel::VoiceDictation {
                stage: VoiceUiStage::Recording {
                    elapsed_secs: started.elapsed().as_secs(),
                    bars,
                },
            };
            self.render()?;

            if let Some(ev) = poll_event_wait(TICK_MS) {
                if let Event::Key(key) = ev {
                    if key.kind == KeyEventKind::Release {
                        continue;
                    }
                    if is_ctrl(&key, 'c') {
                        if let Some(r) = active_rec.take() {
                            r.cancel();
                        }
                        self.cancel_and_restore();
                        return Err(UiError::Cancelled);
                    }
                    if key.code == KeyCode::Esc {
                        if let Some(r) = active_rec.take() {
                            r.cancel();
                        }
                        self.panel = saved_panel;
                        self.mood = saved_mood;
                        self.render()?;
                        return Ok(None);
                    }
                    if key.code == KeyCode::Enter || matches_hotkey(&v_hotkey, &key) {
                        if let Some(r) = active_rec.take() {
                            match r.stop_and_write_wav() {
                                Ok((p, _)) => break p,
                                Err(e) => {
                                    self.show_voice_notice(e.to_string()).await?;
                                    self.panel = saved_panel;
                                    self.mood = saved_mood;
                                    self.render()?;
                                    return Ok(None);
                                }
                            }
                        }
                    }
                }
            }
            self.tick = self.tick.wrapping_add(1);
        };

        let eng = if crate::voice::engine_path().is_file() {
            Some(crate::voice::engine_path())
        } else {
            None
        };
        let mdl = crate::voice::model_path(model_size);
        let task =
            tokio::spawn(async move { transcribe_wav(eng.as_deref(), &mdl, &wav_path).await });
        self.mood = MascotMood::Thinking;
        self.panel = ActivePanel::VoiceDictation {
            stage: VoiceUiStage::Transcribing,
        };
        self.render()?;

        loop {
            if task.is_finished() {
                let out = match task.await {
                    Ok(Ok(txt)) => {
                        if txt.is_empty() {
                            self.show_voice_notice("no speech detected".to_string())
                                .await?;
                            None
                        } else {
                            Some(txt)
                        }
                    }
                    Ok(Err(e)) => {
                        self.show_voice_notice(format!("voice: {e}")).await?;
                        None
                    }
                    Err(_) => None,
                };
                self.panel = saved_panel;
                self.mood = saved_mood;
                self.render()?;
                return Ok(out);
            }

            if let Some(ev) = poll_event_wait(TICK_MS) {
                if let Event::Key(key) = ev {
                    if key.kind == KeyEventKind::Release {
                        continue;
                    }
                    if is_ctrl(&key, 'c') {
                        task.abort();
                        self.cancel_and_restore();
                        return Err(UiError::Cancelled);
                    }
                    if key.code == KeyCode::Esc {
                        task.abort();
                        self.panel = saved_panel;
                        self.mood = saved_mood;
                        self.render()?;
                        return Ok(None);
                    }
                }
            }
            self.tick = self.tick.wrapping_add(1);
            let _ = self.render();
        }
    }

    pub fn run_native_command(&mut self, cmd: &str) -> UiResult<i32> {
        let anchor_y = self.anchor_y;
        let _ = self.terminal.take();
        let mut stdout = io::stdout();
        let _ = execute!(stdout, MoveTo(0, anchor_y), Clear(ClearType::FromCursorDown));
        let _ = execute!(stdout, DisableBracketedPaste, Show);
        let _ = stdout.flush();
        let _ = disable_raw_mode();
        RAW_MODE_ACTIVE.store(false, Ordering::SeqCst);
        self.restored = true;

        let preview = fit_single_line(cmd, 72);
        println!("\x1b[2m$ {preview}\x1b[0m");
        let status = std::process::Command::new("sh")
            .arg("-c")
            .arg(cmd)
            .status()
            .map_err(|e| UiError::Io(format!("Failed spawning shell: {e}")))?;
        let code = status.code().unwrap_or(-1);
        if code == 0 {
            println!("\x1b[38;2;74;222;128mok\x1b[0m");
        } else {
            println!("\x1b[38;2;248;113;113mexit {code}\x1b[0m");
        }
        let _ = io::stdout().flush();

        self.anchor_origin_y = None;
        self.attach()?;
        Ok(code)
    }

    pub fn render(&mut self) -> UiResult<()> {
        if self.terminal.is_none() {
            return Ok(());
        }
        let cur_size = term_size().unwrap_or(self.last_term_size);
        if cur_size != self.last_term_size && cur_size.0 >= 10 && cur_size.1 >= 4 {
            self.handle_resize(cur_size.0, cur_size.1)?;
        }
        let _ = write!(io::stdout(), "\x1b[?2026h");
        let Some(term) = &mut self.terminal else {
            let _ = write!(io::stdout(), "\x1b[?2026l");
            return Ok(());
        };
        let mut captured_area = None;
        let mut captured_max_scroll: usize = 0;
        let distro = self.distro_tag.clone();
        let model = self.model_tag.clone();
        let session_title = self.session_title.clone();
        let scramble_title = self.scramble_title;
        let show_mascot = self.show_mascot;
        let mood = self.mood;
        let tick = self.tick;
        let sel_age = self.selection_age;
        let trace_age = self.trace_age;
        let scroll_glow = self.scroll_glow;
        let seed = self.anim_seed;
        let steps = self.steps.clone();
        let todos = self.todos.clone();
        let expanded = self.expanded_thinking;
        let voice_badge = hotkey_badge(&self.voice_cfg.hotkey);
        let panel = self.panel.clone();

        term.draw(|frame| {
            let full = frame.area();
            captured_area = Some(full);

            // Cap width so huge monitors stay sleek, focused, and never leave an empty void!
            let card_w = full.width.min(MAX_CARD_WIDTH);
            let card_rect = Rect {
                x: full.x,
                y: full.y,
                width: card_w,
                height: full.height,
            };

            let outer_block = Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(FRAME_BORDER));
            let inner_raw = outer_block.inner(card_rect);
            frame.render_widget(outer_block, card_rect);

            // Crisp 1-col horizontal padding inside the rounded border
            let pad_x = u16::from(inner_raw.width >= 20);
            let inner = Rect {
                x: inner_raw.x + pad_x,
                y: inner_raw.y,
                width: inner_raw.width.saturating_sub(pad_x * 2),
                height: inner_raw.height,
            };

            let has_side_buddy = show_mascot
                && card_w >= MIN_MASCOT_TERMINAL_WIDTH
                && inner.height >= MASCOT_HEIGHT + 2;
            let show_inline_buddy = show_mascot && !has_side_buddy;

            // Top header row + 1 clean breathing row before main content
            let outer_rows = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(1),
                    Constraint::Length(1),
                    Constraint::Min(4),
                ])
                .split(inner);

            let header_w = outer_rows[0].width as usize;
            let mut h_spans = vec![
                Span::styled(
                    " kiko ",
                    Style::default()
                        .fg(INK_DARK)
                        .bg(KIKO_BG)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(" "),
                Span::styled(
                    format!(" {distro} "),
                    Style::default()
                        .fg(INK_DARK)
                        .bg(DISTRO_BG)
                        .add_modifier(Modifier::BOLD),
                ),
            ];
            let mut h_used = 6 + 1 + distro.width() + 2;

            if show_inline_buddy {
                // Phone layout: cute face pill + live shimmering verb right beside it!
                let face = render_inline_face(mood, tick);
                let face_w = face.content.width();
                h_spans.push(Span::raw(" "));
                h_spans.push(face);
                h_used += 1 + face_w;
                let rem = header_w.saturating_sub(h_used + 1);
                if rem >= 4 {
                    h_spans.push(Span::raw(" "));
                    h_spans.extend(render_shimmer_spans(mood, tick, seed, rem));
                }
            } else {
                // Desktop/laptop layout: calm gray title + fixed-width scrolling model pill (>= 4 cols gap)
                let short_model = model.rsplit('/').next().unwrap_or(&model);
                let pill_total_w = MODEL_PILL_INNER_W + 2;
                let show_model = header_w >= h_used + pill_total_w + 10;
                let right_reserve = if show_model { pill_total_w + 4 } else { 0 };

                if let Some(t) = &session_title {
                    let t_avail = header_w.saturating_sub(h_used + right_reserve + 3);
                    if t_avail >= 4 {
                        let t_shown = render_scrolling_header_text(t, t_avail, tick);
                        let t_w = t_shown.width();
                        h_spans.push(Span::styled(" › ", Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)));
                        h_spans.push(Span::styled(t_shown, Style::default().fg(TEXT_MUTED)));
                        h_used += 3 + t_w;
                    }
                } else if scramble_title {
                    let t_avail = header_w.saturating_sub(h_used + right_reserve + 3);
                    if t_avail >= 6 {
                        let sw = t_avail.min(12);
                        h_spans.push(Span::styled(" › ", Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)));
                        h_spans.extend(render_scramble_title(tick, seed, sw));
                        h_used += 3 + sw;
                    }
                }

                if show_model {
                    let gap = header_w.saturating_sub(h_used + pill_total_w);
                    if gap >= 1 {
                        h_spans.push(Span::raw(" ".repeat(gap)));
                    }
                    h_spans.extend(render_scrolling_model_pill(
                        short_model,
                        MODEL_PILL_INNER_W,
                        tick,
                    ));
                }
            }
            frame.render_widget(Paragraph::new(Line::from(h_spans)), outer_rows[0]);

            // Below header spacer: main left column + 1-col gutter (scrollbar when overflowing) + 16-col right buddy stage
            let (left_area, gutter_area, mascot_area) = if has_side_buddy {
                let cols = Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([
                        Constraint::Min(36),
                        Constraint::Length(1),
                        Constraint::Length(MASCOT_STAGE_WIDTH),
                    ])
                    .split(outer_rows[2]);
                (cols[0], Some(cols[1]), Some(cols[2]))
            } else {
                (outer_rows[2], None, None)
            };
            let mut followup_scrollbar: Option<(usize, usize, usize, bool)> = None;

            let left_w = left_area.width as usize;
            let (body_chunk, todo_sep_chunk, todo_chunk, footer_chunk) = if todos.is_empty() {
                let main_rows = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Min(3),
                        Constraint::Length(1),
                        Constraint::Length(1),
                    ])
                    .split(left_area);
                (main_rows[0], None, None, main_rows[2])
            } else {
                let main_rows = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Min(3),
                        Constraint::Length(1),
                        Constraint::Length(1),
                        Constraint::Length(1),
                        Constraint::Length(1),
                    ])
                    .split(left_area);
                (
                    main_rows[0],
                    Some(main_rows[1]),
                    Some(main_rows[2]),
                    main_rows[4],
                )
            };

            let body_h = body_chunk.height as usize;
            let mut lines: Vec<Line<'static>> = Vec::with_capacity(body_h);
            let panel_is_interactive = matches!(
                panel,
                ActivePanel::Poll { .. }
                    | ActivePanel::ModelPicker(_)
                    | ActivePanel::Confirm { .. }
                    | ActivePanel::FollowUp { .. }
                    | ActivePanel::TextInput { .. }
                    | ActivePanel::VoiceDictation { .. }
                    | ActivePanel::KeyCapture { .. }
            );
            let spinner = SPINNER_FRAMES[tick % SPINNER_FRAMES.len()];

            // Three strictly separate, non-overlapping body states:
            //   State A: expanded `ctrl+o` trace fills all body_h rows (no poll/confirm underneath)
            //   State B: interactive panel (Poll/Confirm/TextInput/ModelPicker) owns body_h cleanly (zero step rows above)
            //   State C: chronological compact step stream fills all body_h rows (oldest scrolls off top)
            let has_trace = !steps.is_empty();
            let footer_line = if expanded {
                let start = steps.len().saturating_sub(body_h);
                let visible_slice = &steps[start..];
                let last_idx = visible_slice.len().saturating_sub(1);
                for (i, step) in visible_slice.iter().enumerate() {
                    lines.push(render_expanded_trace_row(
                        step,
                        left_w,
                        spinner,
                        trace_age,
                        i == last_idx,
                    ));
                }
                render_keycap_footer(&[("^o", "back"), ("^c", "exit")], left_w)
            } else if !panel_is_interactive {
                let visible: Vec<&StepEntry> = steps
                    .iter()
                    .filter(|s| s.visible_in_compact())
                    .collect();
                let start = visible.len().saturating_sub(body_h);
                let visible_slice = &visible[start..];
                let last_idx = visible_slice.len().saturating_sub(1);
                for (i, step) in visible_slice.iter().enumerate() {
                    lines.push(render_compact_step_row(
                        step,
                        left_w,
                        spinner,
                        tick,
                        i == last_idx,
                        false,
                    ));
                }
                let mut caps = Vec::new();
                if has_trace {
                    caps.push(("^o", "trace"));
                }
                caps.push(("^c", "cancel"));
                render_keycap_footer(&caps, left_w)
            } else {
                match &panel {
                    ActivePanel::None => unreachable!(),
                    ActivePanel::Poll {
                    questions,
                    current,
                    selected,
                    typing_custom,
                    custom_input,
                    allow_back,
                    ..
                } => {
                    let cur_q = &questions[*current];
                    let q_total = questions.len();
                    let opts_needed = cur_q.options.len() + usize::from(cur_q.allow_custom);
                    if lines.len() < body_h {
                        if cur_q.is_question {
                            // Crisp ` ? ` badge at start + optional ` 1/N ` counter pill at the end
                            let q_pill = " ? ";
                            let q_pill_w = 3usize;
                            let count_pill = if q_total > 1 {
                                Some(format!(" {}/{} ", current + 1, q_total))
                            } else {
                                None
                            };
                            let count_w = count_pill.as_deref().map(UnicodeWidthStr::width).unwrap_or(0);
                            let dots = if q_total > 1 && left_w >= q_pill_w + count_w + q_total * 2 + 16 {
                                Some(
                                    (0..q_total)
                                        .map(|i| if i == *current { "●" } else { "○" })
                                        .collect::<Vec<_>>()
                                        .join(" "),
                                )
                            } else {
                                None
                            };
                            let dots_w = dots.as_deref().map(UnicodeWidthStr::width).unwrap_or(0);
                            let right_w = if count_w > 0 {
                                count_w + if dots_w > 0 { dots_w + 1 } else { 0 } + 2
                            } else {
                                0
                            };
                            let q_avail = left_w.saturating_sub(q_pill_w + 1 + right_w);
                            let wrapped_q = wrap_words(&cur_q.question, q_avail.max(10));
                            let first_line = wrapped_q.first().cloned().unwrap_or_default();
                            let first_w = first_line.width();

                            let mut q_spans = vec![
                                Span::styled(
                                    q_pill,
                                    Style::default()
                                        .fg(INK_DARK)
                                        .bg(ACCENT)
                                        .add_modifier(Modifier::BOLD),
                                ),
                                Span::raw(" "),
                                Span::styled(
                                    first_line,
                                    Style::default()
                                        .fg(TEXT_BRIGHT)
                                        .add_modifier(Modifier::BOLD),
                                ),
                            ];
                            if let Some(cp) = count_pill {
                                let used_right = count_w + if dots_w > 0 { dots_w + 1 } else { 0 };
                                let gap = left_w.saturating_sub(q_pill_w + 1 + first_w + used_right);
                                if gap >= 1 {
                                    q_spans.push(Span::raw(" ".repeat(gap)));
                                }
                                if let Some(d) = dots {
                                    q_spans.push(Span::styled(d, Style::default().fg(ACCENT_SOFT)));
                                    q_spans.push(Span::raw(" "));
                                }
                                q_spans.push(Span::styled(
                                    cp,
                                    Style::default()
                                        .fg(ACCENT_SOFT)
                                        .bg(SURFACE_KEYCAP)
                                        .add_modifier(Modifier::BOLD),
                                ));
                            }
                            lines.push(Line::from(q_spans));

                            if wrapped_q.len() > 1 && lines.len() + opts_needed < body_h {
                                let second = if wrapped_q.len() > 2 {
                                    fit_single_line(&wrapped_q[1..].join(" "), q_avail.max(10))
                                } else {
                                    wrapped_q[1].clone()
                                };
                                lines.push(Line::from(vec![
                                    Span::raw("    "),
                                    Span::styled(
                                        second,
                                        Style::default()
                                            .fg(TEXT_BRIGHT)
                                            .add_modifier(Modifier::BOLD),
                                    ),
                                ]));
                            }
                        } else {
                            let wrapped_q = wrap_words(&cur_q.question, left_w.max(10));
                            if let Some(first) = wrapped_q.first() {
                                lines.push(Line::from(Span::styled(
                                    first.clone(),
                                    Style::default()
                                        .fg(TEXT_BRIGHT)
                                        .add_modifier(Modifier::BOLD),
                                )));
                            }
                            if wrapped_q.len() > 1 && lines.len() + opts_needed < body_h {
                                let second = if wrapped_q.len() > 2 {
                                    fit_single_line(&wrapped_q[1..].join(" "), left_w.max(10))
                                } else {
                                    wrapped_q[1].clone()
                                };
                                lines.push(Line::from(Span::styled(
                                    second,
                                    Style::default()
                                        .fg(TEXT_BRIGHT)
                                        .add_modifier(Modifier::BOLD),
                                )));
                            }
                        }
                    }

                    // Clean blank breathing row between question and option rows (never glued together)
                    if lines.len() < body_h && body_h >= lines.len() + opts_needed + 1 {
                        lines.push(Line::default());
                    }

                    for (idx, opt) in cur_q.options.iter().enumerate() {
                        if lines.len() >= body_h {
                            break;
                        }
                        let is_sel = idx == *selected && !*typing_custom;
                        lines.push(render_option_card(
                            &opt.label,
                            opt.hint.as_deref(),
                            is_sel,
                            left_w,
                            sel_age,
                        ));
                    }

                    if cur_q.allow_custom && lines.len() < body_h {
                        let is_custom = *selected == cur_q.options.len();
                        if *typing_custom {
                            lines.push(render_scrolling_input_row(
                                custom_input,
                                "» ",
                                ACCENT,
                                "type your answer...",
                                left_w,
                                tick,
                                SURFACE_ACTIVE,
                            ));
                        } else {
                            lines.push(render_option_card("Other...", None, is_custom, left_w, sel_age));
                        }
                    }

                    let ok_lbl = if *current + 1 < q_total { "next" } else { "ok" };
                    if *typing_custom {
                        render_keycap_footer(
                            &[("⏎", ok_lbl), (voice_badge.as_str(), "voice"), ("esc", "back"), ("^c", "exit")],
                            left_w,
                        )
                    } else {
                        let mut caps = vec![("↑↓", "pick"), ("⏎", ok_lbl)];
                        if *current > 0 || *allow_back {
                            caps.push(("esc", "back"));
                        } else if has_trace {
                            caps.push(("^o", if expanded { "hide" } else { "trace" }));
                        }
                        caps.push(("^c", "exit"));
                        render_keycap_footer(&caps, left_w)
                    }
                }
                ActivePanel::ModelPicker(state) => {
                    let live_tag = if state.fetched_live { "live" } else { "offline" };
                    let count_pill = format!(
                        " {}/{} {live_tag} ",
                        state.filtered_indices.len(),
                        state.all_models.len()
                    );
                    let count_w = count_pill.width();
                    let search_avail = left_w.saturating_sub(4 + count_w + 2);
                    let cursor_glyph = if (tick / 5) % 2 == 0 { "▎" } else { " " };
                    let (q_span, q_used) = if state.query.is_empty() {
                        let ph = fit_single_line("search models...", search_avail.saturating_sub(1));
                        let pw = ph.width();
                        (
                            vec![
                                Span::styled(cursor_glyph, Style::default().fg(ACCENT)),
                                Span::styled(ph, Style::default().fg(TEXT_DIM)),
                            ],
                            1 + pw,
                        )
                    } else {
                        let qf = fit_single_line(&state.query, search_avail.saturating_sub(1));
                        let qw = qf.width();
                        (
                            vec![
                                Span::styled(
                                    qf,
                                    Style::default()
                                        .fg(TEXT_BRIGHT)
                                        .add_modifier(Modifier::BOLD),
                                ),
                                Span::styled(cursor_glyph, Style::default().fg(ACCENT)),
                            ],
                            qw + 1,
                        )
                    };

                    let mut s_spans = vec![
                        Span::styled(
                            " / ",
                            Style::default()
                                .fg(INK_DARK)
                                .bg(DISTRO_BG)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::raw(" "),
                    ];
                    s_spans.extend(q_span);
                    let gap = left_w.saturating_sub(4 + q_used + count_w);
                    if gap >= 1 {
                        s_spans.push(Span::raw(" ".repeat(gap)));
                    }
                    s_spans.push(Span::styled(
                        count_pill,
                        Style::default().fg(TEXT_MUTED).bg(SURFACE_KEYCAP),
                    ));
                    lines.push(Line::from(s_spans));

                    let vis_rows = body_h.saturating_sub(lines.len()).max(1);
                    let mut st = state.clone();
                    st.ensure_visible(vis_rows);
                    let end = (st.scroll + vis_rows).min(st.total_rows());

                    for row_idx in st.scroll..end {
                        let is_sel = row_idx == st.cursor;
                        if row_idx == 0 {
                            let bg = if is_sel { SURFACE_ACTIVE } else { Color::Reset };
                            let rail = if is_sel {
                                Span::styled("▌ ", Style::default().fg(ACCENT).bg(bg))
                            } else {
                                Span::raw("  ")
                            };
                            let lbl_style = Style::default()
                                .fg(if is_sel { ACCENT_SOFT } else { ACCENT })
                                .bg(bg)
                                .add_modifier(Modifier::BOLD);
                            let hint_style = Style::default()
                                .fg(if is_sel { TEXT_MUTED } else { TEXT_DIM })
                                .bg(bg);
                            let avail = left_w.saturating_sub(2);
                            let mut spans = vec![rail];
                            if is_sel {
                                spans.extend(marquee_styled_spans(
                                    &[
                                        ("+ add your model", lbl_style),
                                        ("  custom name & API id", hint_style),
                                    ],
                                    avail,
                                    sel_age,
                                    bg,
                                    TEXT_DIM,
                                ));
                                lines.push(pad_card_line(spans, left_w, bg));
                            } else {
                                spans.push(Span::styled("+ add your model", lbl_style));
                                let rem = avail.saturating_sub(16 + 2);
                                if rem >= 8 {
                                    spans.push(Span::styled(
                                        format!("  {}", fit_single_line("custom name & API id", rem)),
                                        hint_style,
                                    ));
                                }
                                lines.push(Line::from(spans));
                            }
                        } else {
                            let m_idx = st.filtered_indices[row_idx - 1];
                            let m = &st.all_models[m_idx];
                            let is_cur = m.id == st.current_model;
                            let hint = match (&m.hint, is_cur) {
                                (Some(h), true) => Some(format!("active · {h}")),
                                (Some(h), false) => Some(h.clone()),
                                (None, true) => Some("active".to_string()),
                                (None, false) => None,
                            };
                            lines.push(render_option_card(
                                m.label(),
                                hint.as_deref(),
                                is_sel,
                                left_w,
                                sel_age,
                            ));
                        }
                    }

                    render_keycap_footer(
                        &[("↑↓", "move"), ("type", "filter"), ("⏎", "ok"), ("esc", "back")],
                        left_w,
                    )
                }
                ActivePanel::Confirm {
                    command,
                    impact,
                    description,
                    warning,
                    selected,
                    editing,
                    edit_input,
                } => {
                    // Confirm label mirrors the active button color (Run=green, Edit=yellow, Skip=red).
                    let action_col = if *editing {
                        AMBER
                    } else {
                        match *selected {
                            0 => GREEN,
                            1 => AMBER,
                            _ => RED,
                        }
                    };
                    if lines.len() < body_h {
                        let desc_txt = description
                            .as_deref()
                            .filter(|s| !s.trim().is_empty())
                            .or_else(|| warning.as_deref().filter(|s| !s.trim().is_empty()));
                        let mut h_spans = vec![Span::styled(
                            "Confirm",
                            Style::default()
                                .fg(action_col)
                                .add_modifier(Modifier::BOLD),
                        )];
                        let mut used = 7usize;
                        match impact {
                            ImpactLevel::Hardware => {
                                h_spans.push(Span::raw(" "));
                                h_spans.push(Span::styled(
                                    " hw ",
                                    Style::default()
                                        .fg(AMBER)
                                        .bg(Color::Rgb(58, 43, 22))
                                        .add_modifier(Modifier::BOLD),
                                ));
                                used += 5;
                            }
                            ImpactLevel::Destructive => {
                                h_spans.push(Span::raw(" "));
                                h_spans.push(Span::styled(
                                    " danger ",
                                    Style::default()
                                        .fg(RED)
                                        .bg(Color::Rgb(62, 26, 32))
                                        .add_modifier(Modifier::BOLD),
                                ));
                                used += 9;
                            }
                            ImpactLevel::Normal => {}
                        }
                        if let Some(d) = desc_txt {
                            h_spans.push(Span::raw("  "));
                            used += 2;
                            h_spans.extend(marquee_styled_spans(
                                &[(
                                    d,
                                    Style::default()
                                        .fg(TEXT_BRIGHT)
                                        .add_modifier(Modifier::BOLD),
                                )],
                                left_w.saturating_sub(used),
                                sel_age,
                                Color::Reset,
                                TEXT_DIM,
                            ));
                        }
                        lines.push(Line::from(h_spans));
                    }

                    // Calm gray command preview line
                    if lines.len() < body_h {
                        let cmd_style = Style::default().fg(TEXT_MUTED).bg(SURFACE_CARD);
                        let mut c_spans = vec![
                            Span::styled("▌ ", Style::default().fg(action_col).bg(SURFACE_CARD)),
                            Span::styled("$ ", Style::default().fg(TEXT_DIM).bg(SURFACE_CARD)),
                        ];
                        c_spans.extend(marquee_styled_spans(
                            &[(command.as_str(), cmd_style)],
                            left_w.saturating_sub(4),
                            sel_age,
                            SURFACE_CARD,
                            TEXT_DIM,
                        ));
                        lines.push(pad_card_line(c_spans, left_w, SURFACE_CARD));
                    }

                    // Subtle hairline separator between command preview and controls
                    if lines.len() < body_h {
                        lines.push(render_hairline(left_w));
                    }

                    if *editing {
                        if lines.len() < body_h {
                            lines.push(render_scrolling_input_row(
                                edit_input,
                                "» ",
                                AMBER,
                                "tell kiko what to change (tab: raw cmd)...",
                                left_w,
                                tick,
                                SURFACE_ACTIVE,
                            ));
                        }
                        render_keycap_footer(
                            &[("⏎", "send"), (voice_badge.as_str(), "voice"), ("tab", "cmd"), ("esc", "back"), ("^c", "exit")],
                            left_w,
                        )
                    } else {
                        if lines.len() < body_h {
                            let labels = ["Run", "Edit", "Skip"];
                            let mut spans = Vec::new();
                            for (i, label) in labels.iter().enumerate() {
                                let active = i == *selected;
                                let style = if active {
                                    let bg = match i {
                                        0 => GREEN,
                                        1 => AMBER,
                                        _ => RED,
                                    };
                                    Style::default()
                                        .fg(INK_DARK)
                                        .bg(bg)
                                        .add_modifier(Modifier::BOLD)
                                } else {
                                    Style::default().fg(TEXT_MUTED).bg(SURFACE_KEYCAP)
                                };
                                spans.push(Span::styled(format!(" {label} "), style));
                                if i < 2 {
                                    spans.push(Span::raw("  "));
                                }
                            }
                            lines.push(Line::from(spans));
                        }

                        if let Some(w) = warning.as_deref().filter(|s| !s.trim().is_empty()) {
                            if lines.len() < body_h {
                                let w_col = if *impact == ImpactLevel::Destructive {
                                    RED
                                } else {
                                    AMBER
                                };
                                lines.push(Line::from(Span::styled(
                                    fit_single_line(&format!("· {w}"), left_w),
                                    Style::default().fg(w_col),
                                )));
                            }
                        }

                        let t_lbl = if expanded { "hide" } else { "trace" };
                        render_keycap_footer(
                            &[("←→", "pick"), ("⏎", "ok"), ("^o", t_lbl), ("^c", "exit")],
                            left_w,
                        )
                    }
                }
                ActivePanel::FollowUp {
                    summary,
                    next_tip,
                    is_error,
                    summary_scroll,
                    input,
                } => {
                    let max_summary_rows = body_h.saturating_sub(2).max(1);
                    let mut is_scrollable = false;
                    let ph = if *is_error {
                        let (badge, headline, hint) = format_friendly_error(summary);
                        let err_bg = Color::Rgb(42, 24, 30);
                        let badge_bg = Color::Rgb(92, 34, 42);
                        let badge_txt = format!(" {badge} ");
                        let head_wrap = wrap_words(&headline, left_w.saturating_sub(4).max(10));
                        let mut first_spans = vec![
                            Span::styled("▌ ", Style::default().fg(RED).bg(err_bg)),
                            Span::styled(
                                badge_txt,
                                Style::default()
                                    .fg(Color::Rgb(254, 202, 202))
                                    .bg(badge_bg)
                                    .add_modifier(Modifier::BOLD),
                            ),
                        ];
                        if max_summary_rows >= 2 {
                            lines.push(pad_card_line(first_spans, left_w, err_bg));
                            let head_cap = max_summary_rows
                                .saturating_sub(1 + usize::from(hint.is_some()))
                                .max(1);
                            for hline in head_wrap.iter().take(head_cap) {
                                lines.push(pad_card_line(
                                    vec![
                                        Span::styled("▌ ", Style::default().fg(RED).bg(err_bg)),
                                        Span::styled(
                                            hline.clone(),
                                            Style::default().fg(TEXT_BRIGHT).bg(err_bg),
                                        ),
                                    ],
                                    left_w,
                                    err_bg,
                                ));
                            }
                        } else {
                            let h0 = head_wrap.first().cloned().unwrap_or_default();
                            first_spans.push(Span::styled(" ", Style::default().bg(err_bg)));
                            first_spans.push(Span::styled(
                                fit_single_line(&h0, left_w.saturating_sub(16).max(6)),
                                Style::default().fg(TEXT_BRIGHT).bg(err_bg),
                            ));
                            lines.push(pad_card_line(first_spans, left_w, err_bg));
                        }
                        if let Some(h) = hint {
                            if lines.len() < max_summary_rows {
                                lines.push(pad_card_line(
                                    vec![
                                        Span::styled("▌ ", Style::default().fg(RED).bg(err_bg)),
                                        Span::styled(
                                            fit_single_line(&h, left_w.saturating_sub(2)),
                                            Style::default().fg(TEXT_MUTED).bg(err_bg),
                                        ),
                                    ],
                                    left_w,
                                    err_bg,
                                ));
                            }
                        }
                        "try again or ask something else..."
                    } else {
                        let plain_sum = strip_markdown_plain(summary);
                        let wrap_w = left_w.saturating_sub(3).max(10);
                        let wrapped = wrap_words(&plain_sum, wrap_w);
                        let show_tip = next_tip
                            .as_deref()
                            .filter(|t| !t.trim().is_empty())
                            .filter(|_| wrapped.len() < max_summary_rows);
                        let reserve = usize::from(show_tip.is_some());
                        let take_n = max_summary_rows.saturating_sub(reserve).max(1);
                        let overflow = wrapped.len() > take_n;
                        let max_scroll = wrapped.len().saturating_sub(take_n);
                        captured_max_scroll = max_scroll;
                        let start = (*summary_scroll).min(max_scroll);
                        let end = (start + take_n).min(wrapped.len());
                        is_scrollable = overflow;

                        for (offset, wline) in wrapped[start..end].iter().enumerate() {
                            if start == 0 && offset == 0 {
                                lines.push(Line::from(vec![
                                    Span::styled("✓ ", Style::default().fg(GREEN)),
                                    Span::styled(wline.clone(), Style::default().fg(TEXT_BRIGHT)),
                                ]));
                            } else {
                                lines.push(Line::from(vec![
                                    Span::raw("  "),
                                    Span::styled(wline.clone(), Style::default().fg(TEXT_MAIN)),
                                ]));
                            }
                        }
                        if overflow {
                            followup_scrollbar = Some((take_n, wrapped.len(), start, false));
                        }
                        if let Some(tip) = show_tip {
                            let clean_tip = tip.trim().replace('`', "");
                            lines.push(Line::from(Span::styled(
                                fit_single_line(&format!("  › {clean_tip}"), left_w),
                                Style::default().fg(DISTRO_BG),
                            )));
                        }
                        "anything else?"
                    };

                    // Pin hairline divider + unified follow-up input cleanly to bottom of body
                    while lines.len() + 2 < body_h {
                        lines.push(render_ambient_star_row(lines.len(), left_w, tick, seed, mood));
                    }
                    if lines.len() + 1 < body_h {
                        lines.push(render_hairline(left_w));
                    }
                    if lines.len() < body_h {
                        lines.push(render_scrolling_input_row(
                            input,
                            "» ",
                            if *is_error { RED } else { ACCENT },
                            ph,
                            left_w,
                            tick,
                            SURFACE_CARD,
                        ));
                    }

                    let mut caps = Vec::new();
                    if input.is_empty() {
                        caps.push(("⏎", "done"));
                    } else {
                        caps.push(("⏎", "send"));
                    }
                    if is_scrollable {
                        caps.push(("↑↓", "scroll"));
                    }
                    caps.push((voice_badge.as_str(), "voice"));
                    if has_trace {
                        caps.push(("^o", if expanded { "hide" } else { "trace" }));
                    }
                    caps.push(("^c", "exit"));
                    render_keycap_footer(&caps, left_w)
                }
                ActivePanel::TextInput {
                    title,
                    prompt_label,
                    input,
                    masked,
                    hint,
                    allow_back,
                } => {
                    if lines.len() < body_h {
                        lines.push(Line::from(Span::styled(
                            fit_single_line(title, left_w),
                            Style::default()
                                .fg(TEXT_BRIGHT)
                                .add_modifier(Modifier::BOLD),
                        )));
                    }
                    if lines.len() < body_h {
                        lines.push(Line::default());
                    }
                    if lines.len() < body_h {
                        let shown_input = if *masked {
                            let dots = "•".repeat(input.text().chars().count());
                            PromptLineState::new(Some(&dots))
                        } else {
                            input.clone()
                        };
                        let pref = format!("{prompt_label} ");
                        let ph = if *masked && title.to_lowercase().contains("password") {
                            "enter password..."
                        } else {
                            "type here..."
                        };
                        lines.push(render_scrolling_input_row(
                            &shown_input,
                            &pref,
                            ACCENT,
                            ph,
                            left_w,
                            tick,
                            SURFACE_ACTIVE,
                        ));
                    }
                    if !hint.is_empty() && lines.len() < body_h {
                        lines.push(Line::from(Span::styled(
                            fit_single_line(hint, left_w),
                            Style::default().fg(TEXT_DIM),
                        )));
                    }
                    if *allow_back {
                        render_keycap_footer(&[("⏎", "ok"), ("esc", "back"), ("^c", "exit")], left_w)
                    } else {
                        render_keycap_footer(&[("⏎", "ok"), ("^c", "exit")], left_w)
                    }
                }
                ActivePanel::VoiceDictation { stage } => {
                    let rose = Color::Rgb(244, 114, 182);
                    let rose_bg = Color::Rgb(46, 22, 36);
                    let rose_pill_bg = Color::Rgb(78, 28, 52);
                    match stage {
                        VoiceUiStage::Downloading { label, pct, detail } => {
                            let filled = (*pct as usize * 18) / 100;
                            let bar = format!("{}{}", "█".repeat(filled), "░".repeat(18 - filled));
                            lines.push(Line::from(vec![
                                Span::styled(
                                    format!(" ↓ {label} "),
                                    Style::default().fg(Color::Rgb(255, 241, 242)).bg(rose_pill_bg).add_modifier(Modifier::BOLD),
                                ),
                                Span::raw(" "),
                                Span::styled(format!("{pct}%"), Style::default().fg(TEXT_BRIGHT).add_modifier(Modifier::BOLD)),
                            ]));
                            if lines.len() < body_h {
                                lines.push(Line::default());
                            }
                            if lines.len() < body_h {
                                lines.push(Line::from(vec![
                                    Span::styled(bar, Style::default().fg(rose)),
                                    Span::styled(format!("  {detail}"), Style::default().fg(TEXT_MUTED)),
                                ]));
                            }
                            render_keycap_footer(&[("esc", "cancel"), ("^c", "exit")], left_w)
                        }
                        VoiceUiStage::Recording { elapsed_secs, bars } => {
                            let dot = if (tick / 4) % 2 == 0 { "●" } else { "○" };
                            let eq = render_equalizer_bars(bars, tick);
                            let time_str = format!("{}:{:02}", elapsed_secs / 60, elapsed_secs % 60);
                            lines.push(pad_card_line(
                                vec![
                                    Span::styled("▌ ", Style::default().fg(rose).bg(rose_bg)),
                                    Span::styled(
                                        format!(" {dot} rec {time_str} "),
                                        Style::default().fg(Color::Rgb(255, 241, 242)).bg(rose_pill_bg).add_modifier(Modifier::BOLD),
                                    ),
                                    Span::styled("  speak now", Style::default().fg(TEXT_MUTED).bg(rose_bg)),
                                ],
                                left_w,
                                rose_bg,
                            ));
                            if lines.len() < body_h {
                                lines.push(pad_card_line(
                                    vec![
                                        Span::styled("▌ ", Style::default().fg(rose).bg(rose_bg)),
                                        Span::styled(eq, Style::default().fg(rose).bg(rose_bg).add_modifier(Modifier::BOLD)),
                                    ],
                                    left_w,
                                    rose_bg,
                                ));
                            }
                            render_keycap_footer(
                                &[("⏎", "stop"), (voice_badge.as_str(), "stop"), ("esc", "cancel")],
                                left_w,
                            )
                        }
                        VoiceUiStage::Transcribing => {
                            lines.push(Line::from(vec![
                                Span::styled(format!("{spinner} "), Style::default().fg(ACCENT)),
                                Span::styled("transcribing voice...", Style::default().fg(TEXT_BRIGHT).add_modifier(Modifier::BOLD)),
                            ]));
                            render_keycap_footer(&[("esc", "cancel"), ("^c", "exit")], left_w)
                        }
                        VoiceUiStage::Notice(msg) => {
                            lines.push(Line::from(vec![
                                Span::styled(" voice ", Style::default().fg(Color::Rgb(255, 241, 242)).bg(rose_pill_bg).add_modifier(Modifier::BOLD)),
                                Span::raw(" "),
                                Span::styled(fit_single_line(msg, left_w.saturating_sub(8)), Style::default().fg(TEXT_BRIGHT)),
                            ]));
                            render_keycap_footer(&[("⏎", "ok")], left_w)
                        }
                    }
                }
                ActivePanel::KeyCapture { status } => {
                    lines.push(Line::from(Span::styled(
                        "Press new voice hotkey",
                        Style::default().fg(TEXT_BRIGHT).add_modifier(Modifier::BOLD),
                    )));
                    if lines.len() < body_h {
                        lines.push(Line::default());
                    }
                    if lines.len() < body_h {
                        let msg = status
                            .as_deref()
                            .unwrap_or("Ctrl+<letter>, Alt+<letter>, or F1-F12");
                        lines.push(Line::from(Span::styled(
                            fit_single_line(msg, left_w),
                            Style::default().fg(if status.is_some() { AMBER } else { TEXT_MUTED }),
                        )));
                    }
                    render_keycap_footer(&[("esc", "back"), ("^c", "exit")], left_w)
                }
                }
            };

            if !expanded
                && !matches!(panel, ActivePanel::ModelPicker(_) | ActivePanel::FollowUp { .. })
                && lines.len() < body_h
            {
                let remaining = body_h - lines.len();
                if !lines.is_empty() && remaining >= 2 {
                    // Clean breathing row right below content before subtle stars
                    lines.push(Line::default());
                }
                while lines.len() < body_h {
                    let row_idx = lines.len();
                    lines.push(render_ambient_star_row(row_idx, left_w, tick, seed, mood));
                }
            }

            frame.render_widget(Paragraph::new(lines), body_chunk);
            if let Some(sep_chunk) = todo_sep_chunk {
                frame.render_widget(Paragraph::new(render_todo_header(&todos, left_w)), sep_chunk);
            }
            if let Some(t_chunk) = todo_chunk {
                frame.render_widget(
                    Paragraph::new(render_bottom_todo_strip(&todos, left_w, tick)),
                    t_chunk,
                );
            }
            frame.render_widget(Paragraph::new(footer_line), footer_chunk);

            // Proportional 1-col scrollbar in the gutter between text and mascot (or right edge on narrow screens).
            if let Some((track_h, total_lines, scroll_pos, err_mode)) = followup_scrollbar {
                if let Some((thumb_top, thumb_len)) =
                    compute_scrollbar(track_h, total_lines, track_h, scroll_pos)
                {
                    let sb_rect = match gutter_area {
                        Some(g) => Rect {
                            x: g.x,
                            y: body_chunk.y,
                            width: 1,
                            height: track_h.min(body_chunk.height as usize) as u16,
                        },
                        None => Rect {
                            x: body_chunk.x + body_chunk.width.saturating_sub(1),
                            y: body_chunk.y,
                            width: 1,
                            height: track_h.min(body_chunk.height as usize) as u16,
                        },
                    };
                    let active_col = if err_mode { RED } else { ACCENT };
                    let idle_col = if err_mode {
                        Color::Rgb(168, 72, 72)
                    } else {
                        Color::Rgb(118, 102, 166)
                    };
                    let thumb_style = if scroll_glow > 0 {
                        Style::default().fg(active_col).add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(idle_col)
                    };
                    let track_style = Style::default().fg(DIVIDER_COLOR);
                    let sb_lines: Vec<Line<'static>> = (0..sb_rect.height as usize)
                        .map(|r| {
                            if r >= thumb_top && r < thumb_top + thumb_len {
                                Line::from(Span::styled("┃", thumb_style))
                            } else {
                                Line::from(Span::styled("│", track_style))
                            }
                        })
                        .collect();
                    frame.render_widget(Paragraph::new(sb_lines), sb_rect);
                }
            }

            // Centered mini-buddy + shimmering synonym hugging right edge inside the rounded frame
            if let Some(m_area) = mascot_area {
                let top_pad = m_area.height.saturating_sub(MASCOT_HEIGHT) / 2;
                let mut m_lines: Vec<Line<'static>> = Vec::with_capacity(m_area.height as usize);
                for r in 0..top_pad as usize {
                    m_lines.push(render_buddy_margin_stars(r, m_area.width as usize, tick, seed, mood));
                }
                m_lines.extend(render_mascot_lines(mood, tick, seed));
                let mut r_idx = (top_pad + MASCOT_HEIGHT) as usize;
                while m_lines.len() < m_area.height as usize {
                    m_lines.push(render_buddy_margin_stars(r_idx, m_area.width as usize, tick, seed, mood));
                    r_idx += 1;
                }
                frame.render_widget(Paragraph::new(m_lines), m_area);
            }
        })
        .map_err(|e| {
            let _ = write!(io::stdout(), "\x1b[?2026l");
            let _ = io::stdout().flush();
            UiError::Io(e.to_string())
        })?;
        let _ = write!(io::stdout(), "\x1b[?2026l");
        let _ = io::stdout().flush();

        if let Some(a) = captured_area {
            self.last_area = Some(a);
        }
        self.followup_max_scroll = captured_max_scroll;
        Ok(())
    }
}

impl Drop for KikoUi {
    fn drop(&mut self) {
        if !self.restored {
            let mut stdout = io::stdout();
            let _ = execute!(stdout, DisableBracketedPaste, Show);
            let _ = stdout.flush();
            let _ = disable_raw_mode();
            RAW_MODE_ACTIVE.store(false, Ordering::SeqCst);
            self.restored = true;
        }
    }
}

/// Computes proportional `(thumb_top, thumb_len)` for a vertical scrollbar track.
/// Returns `None` when `total_lines <= visible_lines` (no scrollbar needed).
pub fn compute_scrollbar(
    track_h: usize,
    total_lines: usize,
    visible_lines: usize,
    scroll: usize,
) -> Option<(usize, usize)> {
    if track_h == 0 || total_lines <= visible_lines {
        return None;
    }
    let max_scroll = total_lines - visible_lines;
    let clamped = scroll.min(max_scroll);
    let thumb_len = ((visible_lines * track_h) / total_lines).max(1).min(track_h);
    let travel = track_h - thumb_len;
    let thumb_top = (clamped * travel + max_scroll / 2) / max_scroll;
    Some((thumb_top.min(travel), thumb_len))
}

fn render_hairline(width: usize) -> Line<'static> {
    Line::from(Span::styled(
        "─".repeat(width),
        Style::default().fg(DIVIDER_COLOR),
    ))
}

/// Renders a sleek cycling random-character placeholder while waiting for the LLM's turn-1 title.
fn render_scramble_title(tick: usize, seed: usize, width: usize) -> Vec<Span<'static>> {
    const GLYPHS: &[char] = &[
        'a', 'c', 'e', 'k', 'm', 'n', 'o', 'r', 's', 't', 'x', 'z', '0', '1', '7', '░', '▒', '·',
    ];
    let n = width.clamp(6, 12);
    let step = tick / 2;
    let crest = (step % (n + 4)) as isize;
    (0..n)
        .map(|i| {
            let mut h = seed
                .wrapping_add(step.wrapping_mul(31))
                .wrapping_add(i.wrapping_mul(17));
            h ^= h << 13;
            h ^= h >> 7;
            let ch = GLYPHS[h % GLYPHS.len()];
            let dist = (i as isize - crest).abs();
            let col = match dist {
                0 => ACCENT_SOFT,
                1 => TEXT_MUTED,
                _ => TEXT_DIM,
            };
            Span::styled(ch.to_string(), Style::default().fg(col))
        })
        .collect()
}

/// Renders a header title, seamlessly looping when longer than `max_w`.
fn render_scrolling_header_text(text: &str, max_w: usize, tick: usize) -> String {
    if max_w == 0 {
        return String::new();
    }
    if text.width() <= max_w {
        return text.to_string();
    }
    let track: Vec<char> = format!("{text}   ·   ").chars().collect();
    let len = track.len();
    let offset = (tick / 2) % len;
    let mut win = String::with_capacity(max_w + 4);
    let mut used = 0usize;
    let mut idx = offset;
    for _ in 0..len {
        let ch = track[idx];
        let cw = ch.width().unwrap_or(1);
        if used + cw > max_w {
            break;
        }
        win.push(ch);
        used += cw;
        idx = (idx + 1) % len;
    }
    if used < max_w {
        win.push_str(&" ".repeat(max_w - used));
    }
    win
}

/// Renders the model name inside a fixed-width pill box, continuously scrolling long names.
fn render_scrolling_model_pill(short_model: &str, inner_w: usize, tick: usize) -> Vec<Span<'static>> {
    let style = Style::default().fg(TEXT_MUTED).bg(SURFACE_KEYCAP);
    let model_w = short_model.width();
    let content = if model_w <= inner_w {
        let pad = inner_w - model_w;
        let left = pad / 2;
        let right = pad - left;
        format!("{}{short_model}{}", " ".repeat(left), " ".repeat(right))
    } else {
        let track: Vec<char> = format!("{short_model}   ·   ").chars().collect();
        let len = track.len();
        let offset = (tick / 2) % len;
        let mut win = String::with_capacity(inner_w + 4);
        let mut used = 0usize;
        let mut idx = offset;
        for _ in 0..len {
            let ch = track[idx];
            let cw = ch.width().unwrap_or(1);
            if used + cw > inner_w {
                break;
            }
            win.push(ch);
            used += cw;
            idx = (idx + 1) % len;
        }
        if used < inner_w {
            win.push_str(&" ".repeat(inner_w - used));
        }
        win
    };
    vec![Span::styled(format!(" {content} "), style)]
}

fn render_scrolling_input_row(
    input: &PromptLineState,
    prefix: &str,
    accent: Color,
    placeholder: &str,
    width: usize,
    tick: usize,
    bg: Color,
) -> Line<'static> {
    let pref_w = prefix.width();
    let avail = width.saturating_sub(pref_w);
    let cursor = if (tick / 5) % 2 == 0 { "▎" } else { " " };
    let mut spans = vec![Span::styled(
        prefix.to_string(),
        Style::default()
            .fg(accent)
            .bg(bg)
            .add_modifier(Modifier::BOLD),
    )];

    if input.is_empty() {
        let ph = fit_single_line(placeholder, avail.saturating_sub(1));
        spans.push(Span::styled(cursor, Style::default().fg(accent).bg(bg)));
        spans.push(Span::styled(ph, Style::default().fg(TEXT_DIM).bg(bg)));
    } else {
        let (before, after, scrolled_left) = input.visible_segments(avail);
        if scrolled_left {
            spans.push(Span::styled("‹", Style::default().fg(TEXT_DIM).bg(bg)));
        }
        push_display_segments(&mut spans, &before, bg);
        spans.push(Span::styled(cursor, Style::default().fg(accent).bg(bg)));
        push_display_segments(&mut spans, &after, bg);
    }

    pad_card_line(spans, width, bg)
}

fn push_display_segments(spans: &mut Vec<Span<'static>>, segs: &[DisplaySegment], bg: Color) {
    for seg in segs {
        match seg {
            DisplaySegment::Text(t) => spans.push(Span::styled(
                t.clone(),
                Style::default()
                    .fg(TEXT_BRIGHT)
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            )),
            DisplaySegment::PasteBadge(b) => spans.push(Span::styled(
                b.clone(),
                Style::default()
                    .fg(ACCENT_SOFT)
                    .bg(SURFACE_ACTIVE)
                    .add_modifier(Modifier::BOLD),
            )),
        }
    }
}

/// Strips trailing colons and surrounding whitespace so step labels stay uniform.
pub fn clean_step_label(raw: &str) -> String {
    raw.trim().trim_end_matches(':').trim_end().to_string()
}

/// Parses raw provider/network error strings into `(pill_label, headline, optional_hint)` for the styled error card.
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
    if lower.contains("401") || lower.contains("403") || lower.contains("missing api key") || lower.contains("unauthorized") {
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
    let short = fit_single_line(&clean, 140);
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

pub fn compact_fallback_title(query: &str, max_cols: usize) -> String {
    let words: Vec<&str> = query.split_whitespace().take(4).collect();
    let joined = words.join(" ").to_lowercase();
    fit_single_line(&joined, max_cols)
}

/// Strips inline Markdown markers (`**`, `` ` ``) cleanly so plain logs never show raw syntax.
pub fn strip_markdown_plain(raw: &str) -> String {
    raw.replace("**", "").replace('`', "")
}

/// Word-wraps text cleanly to `max_cols` display columns without breaking words in the middle.
pub fn wrap_words(text: &str, max_cols: usize) -> Vec<String> {
    if max_cols == 0 {
        return Vec::new();
    }
    let mut lines = Vec::new();
    for para in text.lines() {
        let words: Vec<&str> = para.split_whitespace().collect();
        if words.is_empty() {
            continue;
        }
        let mut cur = String::new();
        let mut cur_w = 0usize;
        for word in words {
            let ww = word.width();
            if cur.is_empty() {
                if ww <= max_cols {
                    cur.push_str(word);
                    cur_w = ww;
                } else {
                    cur.push_str(&fit_single_line(word, max_cols));
                    lines.push(cur);
                    cur = String::new();
                    cur_w = 0;
                }
            } else if cur_w + 1 + ww <= max_cols {
                cur.push(' ');
                cur.push_str(word);
                cur_w += 1 + ww;
            } else {
                lines.push(cur);
                if ww <= max_cols {
                    cur = word.to_string();
                    cur_w = ww;
                } else {
                    lines.push(fit_single_line(word, max_cols));
                    cur = String::new();
                    cur_w = 0;
                }
            }
        }
        if !cur.is_empty() {
            lines.push(cur);
        }
    }
    lines
}

fn render_ambient_star_row(
    row_idx: usize,
    width: usize,
    tick: usize,
    seed: usize,
    mood: MascotMood,
) -> Line<'static> {
    if width < 8 {
        return Line::default();
    }
    let peak_color = match mood {
        MascotMood::Working | MascotMood::Searching => Color::Rgb(110, 152, 196),
        MascotMood::Confirm => Color::Rgb(176, 146, 98),
        MascotMood::Success => Color::Rgb(104, 168, 132),
        MascotMood::Error => Color::Rgb(176, 108, 118),
        _ => Color::Rgb(138, 132, 198),
    };
    let rest_color = Color::Rgb(40, 44, 66);
    let mid_color = Color::Rgb(74, 80, 114);

    // Deterministic airy placement: 3–5 stars max across width, >= 10 cols apart.
    let target = (width / 13).clamp(2, 5);
    let mut stars: Vec<(usize, usize)> = Vec::with_capacity(target);
    let mut h = seed
        .wrapping_mul(2654435761)
        .wrapping_add(row_idx.wrapping_mul(97531))
        .wrapping_add(17);

    let usable = width.saturating_sub(2);
    for slot in 0..target {
        h = h.wrapping_mul(1664525).wrapping_add(1013904223);
        let seg_start = (slot * usable) / target;
        let seg_end = (((slot + 1) * usable) / target).max(seg_start + 1);
        let seg_w = (seg_end - seg_start).max(1);
        let col = 1 + seg_start + (h % seg_w);
        if stars.last().is_some_and(|&(prev, _)| col < prev + 10) {
            continue;
        }
        if col < width {
            stars.push((col, (h >> 8) % 48));
        }
    }

    let mut spans: Vec<Span<'static>> = Vec::with_capacity(stars.len() * 2);
    let mut cursor = 0usize;
    for (col, phase_off) in stars {
        if col > cursor {
            spans.push(Span::raw(" ".repeat(col - cursor)));
        }
        let phase = (tick + phase_off) % 48;
        let (glyph, color) = match phase {
            0 | 47 => ("✦", peak_color),
            1 | 2 | 45 | 46 => ("✧", peak_color),
            3..=6 | 41..=44 => ("∙", mid_color),
            _ => ("·", rest_color),
        };
        spans.push(Span::styled(glyph, Style::default().fg(color)));
        cursor = col + 1;
    }
    Line::from(spans)
}

fn render_buddy_margin_stars(
    row_idx: usize,
    width: usize,
    tick: usize,
    seed: usize,
    mood: MascotMood,
) -> Line<'static> {
    if width < 6 {
        return Line::default();
    }
    let peak_color = match mood {
        MascotMood::Working | MascotMood::Searching => Color::Rgb(110, 152, 196),
        MascotMood::Confirm => Color::Rgb(176, 146, 98),
        _ => Color::Rgb(126, 120, 184),
    };
    let h = seed
        .wrapping_mul(1103515245)
        .wrapping_add(row_idx.wrapping_mul(31337))
        .wrapping_add(7);
    let col = 1 + (h % (width.saturating_sub(2).max(1)));
    let phase = (tick + ((h >> 7) % 48)) % 48;
    let (glyph, color) = match phase {
        0 | 1 | 47 => ("✧", peak_color),
        2..=5 | 43..=46 => ("∙", Color::Rgb(68, 74, 108)),
        _ => ("·", Color::Rgb(38, 42, 62)),
    };
    Line::from(vec![
        Span::raw(" ".repeat(col)),
        Span::styled(glyph, Style::default().fg(color)),
    ])
}

fn render_option_card(
    label: &str,
    hint: Option<&str>,
    selected: bool,
    width: usize,
    selection_age: usize,
) -> Line<'static> {
    let avail = width.saturating_sub(2);
    if selected {
        let bg = SURFACE_ACTIVE;
        let label_style = Style::default()
            .fg(TEXT_BRIGHT)
            .bg(bg)
            .add_modifier(Modifier::BOLD);
        let hint_style = Style::default().fg(ACCENT_SOFT).bg(bg);

        let hint_joined;
        let mut parts: Vec<(&str, Style)> = vec![(label, label_style)];
        if let Some(h) = hint {
            if !h.trim().is_empty() {
                hint_joined = format!("  {h}");
                parts.push((&hint_joined, hint_style));
            }
        }

        let mut spans = vec![Span::styled("▌ ", Style::default().fg(ACCENT).bg(bg))];
        spans.extend(marquee_styled_spans(&parts, avail, selection_age, bg, TEXT_DIM));
        pad_card_line(spans, width, bg)
    } else {
        // Calm gray inactive options so the bright selected row pops unmistakably
        let label_style = Style::default().fg(TEXT_DIM);
        let hint_style = Style::default().fg(Color::Rgb(71, 85, 105));

        let label_fit = fit_single_line(label, avail);
        let label_w = label_fit.width();
        let mut spans = vec![Span::raw("  "), Span::styled(label_fit, label_style)];

        if let Some(h) = hint {
            let rem = avail.saturating_sub(label_w + 2);
            if rem >= 8 {
                let h_fit = fit_single_line(h, rem);
                spans.push(Span::styled(format!("  {h_fit}"), hint_style));
            }
        }

        Line::from(spans)
    }
}

/// Renders styled inline text that stays crisp (`…`) during a brief initial pause,
/// then smoothly scrolls in an endless loop whenever its width exceeds `max_cols`.
pub fn marquee_styled_spans(
    parts: &[(&str, Style)],
    max_cols: usize,
    elapsed_ticks: usize,
    bg: Color,
    sep_fg: Color,
) -> Vec<Span<'static>> {
    if max_cols == 0 {
        return Vec::new();
    }

    let mut cells: Vec<(char, Style)> = Vec::new();
    let mut total_w = 0usize;
    for &(text, style) in parts {
        let normalized = text.replace('\n', " ");
        for ch in normalized.chars() {
            let w = ch.width().unwrap_or(1);
            cells.push((ch, style));
            total_w += w;
        }
    }

    if total_w <= max_cols {
        return coalesce_styled_chars(&cells);
    }

    // Readable pause (~0.75s at 75ms/tick) before starting smooth loop
    const PAUSE_TICKS: usize = 10;
    if elapsed_ticks < PAUSE_TICKS {
        let budget = max_cols.saturating_sub(1);
        let mut out_cells = Vec::new();
        let mut used = 0usize;
        for (ch, style) in cells {
            let w = ch.width().unwrap_or(1);
            if used + w > budget {
                break;
            }
            out_cells.push((ch, style));
            used += w;
        }
        out_cells.push(('…', Style::default().fg(sep_fg).bg(bg)));
        return coalesce_styled_chars(&out_cells);
    }

    // Seamless looped track: "<text>   ·   "
    let sep_style = Style::default().fg(sep_fg).bg(bg);
    for ch in "   ·   ".chars() {
        cells.push((ch, sep_style));
    }
    let loop_len = cells.len();
    let offset = ((elapsed_ticks - PAUSE_TICKS) / 2) % loop_len;

    let mut window = Vec::new();
    let mut used = 0usize;
    let mut idx = offset;
    for _ in 0..loop_len {
        let (ch, style) = cells[idx];
        let w = ch.width().unwrap_or(1);
        if used + w > max_cols {
            break;
        }
        window.push((ch, style));
        used += w;
        idx = (idx + 1) % loop_len;
    }

    coalesce_styled_chars(&window)
}

fn coalesce_styled_chars(cells: &[(char, Style)]) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut i = 0;
    while i < cells.len() {
        let style = cells[i].1;
        let mut buf = String::new();
        buf.push(cells[i].0);
        i += 1;
        while i < cells.len() && cells[i].1 == style {
            buf.push(cells[i].0);
            i += 1;
        }
        spans.push(Span::styled(buf, style));
    }
    spans
}

fn render_compact_step_row(
    step: &StepEntry,
    width: usize,
    spinner: &str,
    tick: usize,
    is_latest: bool,
    panel_is_interactive: bool,
) -> Line<'static> {
    let bright = is_latest && !panel_is_interactive;
    let (glyph, g_col, l_col, pill_fg, pill_bg) = if bright {
        let (g, gc, lc) = match step.status {
            StepStatus::Active => (spinner, ACCENT, TEXT_BRIGHT),
            StepStatus::Done => ("✓", GREEN, TEXT_BRIGHT),
            StepStatus::Warn => ("·", AMBER, TEXT_BRIGHT),
            StepStatus::Error => ("×", RED, RED),
        };
        (g, gc, lc, TEXT_MAIN, SURFACE_KEYCAP)
    } else {
        let (g, gc) = match step.status {
            StepStatus::Active => (spinner, TEXT_DIM),
            StepStatus::Done => ("✓", TEXT_DIM),
            StepStatus::Warn => ("·", TEXT_DIM),
            StepStatus::Error => ("×", RED),
        };
        (g, gc, TEXT_DIM, TEXT_DIM, SURFACE_TRACE)
    };

    let pill = step.detail.as_deref().filter(|d| !d.is_empty());
    let mut spans = vec![Span::styled(format!("{glyph} "), Style::default().fg(g_col))];

    let avail = width.saturating_sub(2);
    if let Some(det) = pill {
        let pill_txt = format!(" {det} ");
        let pill_w = pill_txt.width();
        if avail > pill_w + 10 {
            let max_lbl = avail.saturating_sub(pill_w + 1);
            if step.status == StepStatus::Active || bright {
                spans.extend(marquee_styled_spans(
                    &[(step.label.as_str(), Style::default().fg(l_col))],
                    max_lbl,
                    tick,
                    Color::Reset,
                    TEXT_DIM,
                ));
            } else {
                spans.push(Span::styled(
                    fit_single_line(&step.label, max_lbl),
                    Style::default().fg(l_col),
                ));
            }
            spans.push(Span::raw(" "));
            spans.push(Span::styled(
                pill_txt,
                Style::default().fg(pill_fg).bg(pill_bg),
            ));
        } else {
            spans.push(Span::styled(
                fit_single_line(&step.label, avail),
                Style::default().fg(l_col),
            ));
        }
    } else if step.status == StepStatus::Active || bright {
        spans.extend(marquee_styled_spans(
            &[(step.label.as_str(), Style::default().fg(l_col))],
            avail,
            tick,
            Color::Reset,
            TEXT_DIM,
        ));
    } else {
        spans.push(Span::styled(
            fit_single_line(&step.label, avail),
            Style::default().fg(l_col),
        ));
    }

    Line::from(spans)
}

fn render_expanded_trace_row(
    step: &StepEntry,
    width: usize,
    spinner: &str,
    trace_age: usize,
    is_latest: bool,
) -> Line<'static> {
    let (glyph, g_col) = if is_latest {
        match step.status {
            StepStatus::Active => (spinner, ACCENT),
            StepStatus::Done => ("✓", GREEN),
            StepStatus::Warn => ("·", AMBER),
            StepStatus::Error => ("×", RED),
        }
    } else {
        let g = match step.status {
            StepStatus::Active => spinner,
            StepStatus::Done => "✓",
            StepStatus::Warn => "·",
            StepStatus::Error => "×",
        };
        let gc = if step.status == StepStatus::Error {
            RED
        } else {
            TEXT_DIM
        };
        (g, gc)
    };
    let (tag, tag_fg, tag_bg) = if is_latest {
        step.kind.pill()
    } else {
        let (t, _, _) = step.kind.pill();
        (t, TEXT_DIM, SURFACE_KEYCAP)
    };
    let tag_chip = format!(" {tag} ");
    let prefix_w = 2 + tag_chip.width() + 1;
    let avail = width.saturating_sub(prefix_w);

    let inv_clean = step
        .invocation
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(|s| format!("  {}", s.replace('\n', " ")));
    let det_clean = step
        .detail
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(|s| format!("  {s}"));

    let lbl_col = if is_latest {
        if step.status == StepStatus::Active {
            TEXT_BRIGHT
        } else {
            TEXT_MAIN
        }
    } else {
        TEXT_DIM
    };
    let lbl_style = Style::default().fg(lbl_col).bg(SURFACE_TRACE);
    let extra_style = Style::default().fg(TEXT_DIM).bg(SURFACE_TRACE);

    let mut parts: Vec<(&str, Style)> = vec![(step.label.as_str(), lbl_style)];
    if let Some(ref inv) = inv_clean {
        parts.push((inv.as_str(), extra_style));
    } else if let Some(ref det) = det_clean {
        parts.push((det.as_str(), extra_style));
    }

    let mut spans = vec![
        Span::styled(format!("{glyph} "), Style::default().fg(g_col).bg(SURFACE_TRACE)),
        Span::styled(
            tag_chip,
            Style::default()
                .fg(tag_fg)
                .bg(tag_bg)
                .add_modifier(if is_latest {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                }),
        ),
        Span::styled(" ", Style::default().bg(SURFACE_TRACE)),
    ];
    spans.extend(marquee_styled_spans(
        &parts,
        avail,
        trace_age,
        SURFACE_TRACE,
        TEXT_DIM,
    ));

    pad_card_line(spans, width, SURFACE_TRACE)
}

fn render_keycap_footer(items: &[(&str, &str)], width: usize) -> Line<'static> {
    let with_labels = width >= 46;
    let mut spans = Vec::new();
    let mut used = 0usize;

    for (key, desc) in items {
        let cap = format!(" {key} ");
        let cap_w = cap.width();
        let desc_w = if with_labels { 1 + desc.width() } else { 0 };
        let gap = if spans.is_empty() { 0 } else { 2 };
        if used + gap + cap_w + desc_w > width {
            break;
        }
        if gap > 0 {
            spans.push(Span::raw("  "));
            used += gap;
        }
        spans.push(Span::styled(
            cap,
            Style::default().fg(TEXT_MAIN).bg(SURFACE_KEYCAP),
        ));
        used += cap_w;
        if with_labels {
            spans.push(Span::styled(format!(" {desc}"), Style::default().fg(TEXT_DIM)));
            used += desc_w;
        }
    }

    Line::from(spans)
}

fn pad_card_line(mut spans: Vec<Span<'static>>, width: usize, bg: Color) -> Line<'static> {
    let used: usize = spans.iter().map(|s| s.content.width()).sum();
    if used < width {
        spans.push(Span::styled(" ".repeat(width - used), Style::default().bg(bg)));
    }
    Line::from(spans)
}

/// Crisp ` TODO  2/5 ──────────` header row directly above the pill checklist.
fn render_todo_header(todos: &[TodoItem], width: usize) -> Line<'static> {
    if todos.is_empty() || width == 0 {
        return render_hairline(width);
    }
    let done_count = todos
        .iter()
        .filter(|t| matches!(t.status, TodoStatus::Done | TodoStatus::Skipped))
        .count();
    let tag = " TODO ";
    let count = format!(" {done_count}/{} ", todos.len());
    let used = tag.width() + 1 + count.width() + 1;
    let line_len = width.saturating_sub(used);

    let mut spans = vec![
        Span::styled(
            tag,
            Style::default()
                .fg(ACCENT_SOFT)
                .bg(SURFACE_KEYCAP)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        Span::styled(
            count,
            Style::default().fg(TEXT_MUTED).bg(SURFACE_TRACE),
        ),
    ];
    if line_len > 0 {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(
            "─".repeat(line_len),
            Style::default().fg(DIVIDER_COLOR),
        ));
    }
    Line::from(spans)
}

/// Numbered sliding-window pill Todo strip with zero hard item cap.
/// Each item sits on its own subtle badge; done/skipped items slide left crossed-out while active pops bright.
fn render_bottom_todo_strip(todos: &[TodoItem], width: usize, tick: usize) -> Line<'static> {
    if todos.is_empty() || width == 0 {
        return Line::default();
    }
    const SEP_W: usize = 1;
    const ITEM_MAX_TEXT: usize = 22;
    let pending_fg = Color::Rgb(110, 122, 148);
    let skipped_fg = Color::Rgb(86, 98, 122);

    let active_idx = todos
        .iter()
        .position(|t| t.status == TodoStatus::InProgress)
        .or_else(|| todos.iter().position(|t| t.status == TodoStatus::Pending))
        .unwrap_or(todos.len() - 1);

    let make_pill_spans = |idx: usize| -> Vec<Span<'static>> {
        let item = &todos[idx];
        let num = idx + 1;
        let short_txt = fit_single_line(&item.text, ITEM_MAX_TEXT);
        match item.status {
            TodoStatus::Done => vec![
                Span::styled(
                    format!(" ✓ {num} "),
                    Style::default().fg(TEXT_DIM).bg(SURFACE_TRACE),
                ),
                Span::styled(
                    short_txt,
                    Style::default()
                        .fg(TEXT_DIM)
                        .bg(SURFACE_TRACE)
                        .add_modifier(Modifier::CROSSED_OUT),
                ),
                Span::styled(" ", Style::default().bg(SURFACE_TRACE)),
            ],
            TodoStatus::Skipped => vec![
                Span::styled(
                    format!(" - {num} "),
                    Style::default().fg(skipped_fg).bg(SURFACE_TRACE),
                ),
                Span::styled(
                    short_txt,
                    Style::default()
                        .fg(skipped_fg)
                        .bg(SURFACE_TRACE)
                        .add_modifier(Modifier::CROSSED_OUT),
                ),
                Span::styled(" ", Style::default().bg(SURFACE_TRACE)),
            ],
            TodoStatus::InProgress => vec![
                Span::styled(
                    " ● ".to_string(),
                    Style::default()
                        .fg(ACCENT)
                        .bg(SURFACE_ACTIVE)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("{num} "),
                    Style::default()
                        .fg(ACCENT_SOFT)
                        .bg(SURFACE_ACTIVE)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("{short_txt} "),
                    Style::default()
                        .fg(TEXT_BRIGHT)
                        .bg(SURFACE_ACTIVE)
                        .add_modifier(Modifier::BOLD),
                ),
            ],
            TodoStatus::Pending => vec![Span::styled(
                format!(" ○ {num} {short_txt} "),
                Style::default().fg(pending_fg).bg(SURFACE_CARD),
            )],
        }
    };

    let widths: Vec<usize> = (0..todos.len())
        .map(|i| {
            let num_w = (i + 1).to_string().len();
            let short_w = fit_single_line(&todos[i].text, ITEM_MAX_TEXT).width();
            // " ● " (3) + num + " " (1) + short + " " (1)
            5 + num_w + short_w
        })
        .collect();

    let render_single_badge = || -> Line<'static> {
        let active = &todos[active_idx];
        let badge = format!(" {}/{} ", active_idx + 1, todos.len());
        let (marker, marker_col, text_style, bg) = match active.status {
            TodoStatus::Done => (
                " ✓ ",
                TEXT_DIM,
                Style::default()
                    .fg(TEXT_DIM)
                    .bg(SURFACE_TRACE)
                    .add_modifier(Modifier::CROSSED_OUT),
                SURFACE_TRACE,
            ),
            TodoStatus::Skipped => (
                " - ",
                skipped_fg,
                Style::default()
                    .fg(skipped_fg)
                    .bg(SURFACE_TRACE)
                    .add_modifier(Modifier::CROSSED_OUT),
                SURFACE_TRACE,
            ),
            TodoStatus::InProgress | TodoStatus::Pending => (
                " ● ",
                ACCENT,
                Style::default()
                    .fg(TEXT_BRIGHT)
                    .bg(SURFACE_ACTIVE)
                    .add_modifier(Modifier::BOLD),
                SURFACE_ACTIVE,
            ),
        };
        let used = badge.width() + marker.width() + 1;
        let mut spans = vec![
            Span::styled(
                badge,
                Style::default()
                    .fg(ACCENT_SOFT)
                    .bg(SURFACE_KEYCAP)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                marker,
                Style::default()
                    .fg(marker_col)
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            ),
        ];
        spans.extend(marquee_styled_spans(
            &[(active.text.as_str(), text_style)],
            width.saturating_sub(used),
            tick,
            bg,
            TEXT_DIM,
        ));
        spans.push(Span::styled(" ", Style::default().bg(bg)));
        Line::from(spans)
    };

    if widths[active_idx] > width {
        return render_single_badge();
    }

    let mut win_start = active_idx;
    let mut win_end = active_idx;
    let mut used = widths[active_idx];

    // Priority 1: keep just-finished item on the left so step 2 slides left crossed-out when step 3 activates.
    if active_idx > 0 && used + SEP_W + widths[active_idx - 1] <= width {
        win_start = active_idx - 1;
        used += SEP_W + widths[win_start];
    }

    // Priority 2: fill upcoming items to the right.
    while win_end + 1 < todos.len() && used + SEP_W + widths[win_end + 1] <= width {
        win_end += 1;
        used += SEP_W + widths[win_end];
    }

    // Priority 3: backfill earlier items to the left when room remains.
    while win_start > 0 && used + SEP_W + widths[win_start - 1] <= width {
        win_start -= 1;
        used += SEP_W + widths[win_start];
    }

    if win_start == win_end && todos.len() > 1 {
        return render_single_badge();
    }

    let mut spans = Vec::new();
    for idx in win_start..=win_end {
        if idx > win_start {
            spans.push(Span::raw(" "));
        }
        spans.extend(make_pill_spans(idx));
    }

    // Show a clean `+N` count pill if more items remain hidden to the right (never awkward double colons or ellipses)
    let hidden_right = todos.len().saturating_sub(win_end + 1);
    if hidden_right > 0 {
        let more_pill = format!(" +{hidden_right} ");
        if used + SEP_W + more_pill.width() <= width {
            spans.push(Span::raw(" "));
            spans.push(Span::styled(
                more_pill,
                Style::default().fg(TEXT_DIM).bg(SURFACE_KEYCAP),
            ));
        }
    }

    Line::from(spans)
}

/// Truncates any string cleanly to `max_cols` terminal display columns with `…` — never wraps.
pub fn fit_single_line(text: &str, max_cols: usize) -> String {
    let cleaned = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if max_cols == 0 {
        return String::new();
    }
    if cleaned.width() <= max_cols {
        return cleaned;
    }
    if max_cols == 1 {
        return "…".to_string();
    }
    let budget = max_cols - 1;
    let mut out = String::new();
    let mut used = 0;
    for ch in cleaned.chars() {
        let w = ch.width().unwrap_or(1);
        if used + w > budget {
            break;
        }
        out.push(ch);
        used += w;
    }
    out.push('…');
    out
}

pub fn compute_resize_anchor(current_anchor_y: u16, new_rows: u16) -> (u16, u16) {
    let card_h = INLINE_HEIGHT.min(new_rows.saturating_sub(2).max(8)).min(new_rows);
    let max_anchor = new_rows.saturating_sub(card_h);
    (current_anchor_y.min(max_anchor), card_h)
}

fn poll_event_wait(ms: u64) -> Option<Event> {
    if matches!(poll(Duration::from_millis(ms)), Ok(true)) {
        read().ok()
    } else {
        None
    }
}

fn poll_event_immediate() -> Option<Event> {
    if matches!(poll(Duration::from_millis(0)), Ok(true)) {
        read().ok()
    } else {
        None
    }
}

fn is_ctrl(key: &KeyEvent, ch: char) -> bool {
    key.code == KeyCode::Char(ch) && key.modifiers.contains(KeyModifiers::CONTROL)
}

fn is_toggle_trace(key: &KeyEvent) -> bool {
    is_ctrl(key, 'o') || is_ctrl(key, 'e')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_single_line_respects_display_width() {
        assert_eq!(fit_single_line("short", 10), "short");
        assert_eq!(fit_single_line("very long command line", 10), "very long…");
        assert_eq!(fit_single_line("установи телеграм", 9), "установи…");
        assert_eq!(fit_single_line("line1\n  line2", 20), "line1 line2");
    }

    #[test]
    fn model_picker_starts_on_first_model_and_up_reaches_add_custom() {
        let models = vec![
            ModelOption { id: "google/gemini-3.8-flash".into(), display_name: Some("Gemini 3.8 Flash".into()), hint: Some("1M".into()), is_custom: false, effort_spec: None },
            ModelOption { id: "anthropic/claude-sonnet-4.6".into(), display_name: Some("Claude Sonnet 4.6".into()), hint: Some("200k".into()), is_custom: false, effort_spec: None },
        ];
        let mut st = ModelPickerState::new(models, "google/gemini-3.8-flash".into(), true);
        assert_eq!(st.cursor, 1);
        assert_eq!(st.selected_model_id().as_deref(), Some("google/gemini-3.8-flash"));

        // Pressing Up above first model lands on "+ add your model" (index 0)
        st.move_up(5);
        assert_eq!(st.cursor, 0);
        assert_eq!(st.selected_model_id(), None);

        // Live search filters down cleanly
        st.query = "claude".into();
        st.apply_filter(true);
        assert_eq!(st.filtered_indices.len(), 1);
        assert_eq!(st.selected_model_id().as_deref(), Some("anthropic/claude-sonnet-4.6"));

        // Zero matches falls back to "+ add your model"
        st.query = "nonexistent-xyz".into();
        st.apply_filter(true);
        assert_eq!(st.filtered_indices.len(), 0);
        assert_eq!(st.cursor, 0);
    }

    #[test]
    fn marquee_pauses_then_loops_without_overflow() {
        let st = Style::default().fg(TEXT_BRIGHT).bg(SURFACE_ACTIVE);
        // Fits without marquee
        let short = marquee_styled_spans(&[("Flatpak", st)], 16, 20, SURFACE_ACTIVE, TEXT_DIM);
        let short_txt: String = short.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(short_txt, "Flatpak");

        // Overflow during initial pause -> ends with '…'
        let paused = marquee_styled_spans(
            &[("Очень длинное название модели", st)],
            12,
            2,
            SURFACE_ACTIVE,
            TEXT_DIM,
        );
        let paused_txt: String = paused.iter().map(|s| s.content.as_ref()).collect();
        assert!(paused_txt.ends_with('…'));
        assert!(paused_txt.width() <= 12);

        // After pause -> scrolls smoothly and stays <= max_cols
        let moved = marquee_styled_spans(
            &[("Очень длинное название модели", st)],
            12,
            18,
            SURFACE_ACTIVE,
            TEXT_DIM,
        );
        let moved_txt: String = moved.iter().map(|s| s.content.as_ref()).collect();
        assert_ne!(moved_txt, paused_txt);
        assert!(moved_txt.width() <= 12);
    }

    #[test]
    fn sliding_todo_strip_numbers_crosses_out_and_slides_window() {
        let labels = ["Audit", "Search", "Method", "Config", "Service", "Verify"];
        let make_state = |active: usize| -> Vec<TodoItem> {
            labels
                .iter()
                .enumerate()
                .map(|(i, lbl)| TodoItem {
                    text: (*lbl).into(),
                    status: if i < active {
                        TodoStatus::Done
                    } else if i == active {
                        TodoStatus::InProgress
                    } else {
                        TodoStatus::Pending
                    },
                })
                .collect()
        };

        // Narrow window (~30 cols) fits two pill items: slides [1,2] -> [2̶,3] -> ... -> [5̶,6]
        let s0: String = render_bottom_todo_strip(&make_state(0), 30, 0)
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert!(s0.contains("● 1 Audit"));
        assert!(s0.contains("○ 2 Search"));
        assert!(!s0.contains("…"));

        let s1 = render_bottom_todo_strip(&make_state(1), 30, 0);
        let s1_txt: String = s1.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(s1_txt.contains("✓ 1 Audit"));
        assert!(s1_txt.contains("● 2 Search"));
        assert!(s1
            .spans
            .iter()
            .any(|sp| sp.content == "Audit" && sp.style.add_modifier.contains(Modifier::CROSSED_OUT)));

        let s2 = render_bottom_todo_strip(&make_state(2), 30, 0);
        let s2_txt: String = s2.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(s2_txt.contains("✓ 2 Search"));
        assert!(s2_txt.contains("● 3 Method"));
        assert!(!s2_txt.contains("1 Audit"));
        assert!(s2
            .spans
            .iter()
            .any(|sp| sp.content == "Search" && sp.style.add_modifier.contains(Modifier::CROSSED_OUT)));

        let s5: String = render_bottom_todo_strip(&make_state(5), 30, 0)
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert!(s5.contains("✓ 5 Service"));
        assert!(s5.contains("● 6 Verify"));

        // Wide screen shows all 6 pill items at once with zero cap
        let wide: String = render_bottom_todo_strip(&make_state(2), 95, 0)
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        for (i, lbl) in labels.iter().enumerate() {
            assert!(wide.contains(&format!("{} {lbl}", i + 1)));
        }

        // Ultra-narrow screen collapses to single numbered pill badge
        let tiny: String = render_bottom_todo_strip(&make_state(2), 18, 0)
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert!(tiny.starts_with(" 3/6  ● Method"));

        // Header shows TODO pill and progress count
        let hdr: String = render_todo_header(&make_state(2), 40)
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert!(hdr.contains(" TODO "));
        assert!(hdr.contains("2/6"));
    }

    #[test]
    fn clean_step_label_and_friendly_error_formatting() {
        assert_eq!(clean_step_label("checking mods:  "), "checking mods");
        assert_eq!(clean_step_label("list files::"), "list files");
        assert_eq!(format_friendly_error("OpenRouter HTTP 429 Too Many Requests: slow down").0, "rate limit");
        assert_eq!(format_friendly_error("Failed connecting to OpenRouter (https://x): timeout").0, "offline");
        assert_eq!(format_friendly_error("Anthropic HTTP 401 Unauthorized: bad key").0, "auth error");
    }

    #[test]
    fn scrolling_model_pill_stays_fixed_width_and_scrolls() {
        let long_name = "nemotron-3.5-super-vl:free";
        let f0: String = render_scrolling_model_pill(long_name, MODEL_PILL_INNER_W, 0)
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        let f1: String = render_scrolling_model_pill(long_name, MODEL_PILL_INNER_W, 6)
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert_eq!(f0.width(), MODEL_PILL_INNER_W + 2);
        assert_eq!(f1.width(), MODEL_PILL_INNER_W + 2);
        assert_ne!(f0, f1);

        let short: String = render_scrolling_model_pill("gpt-4.1", MODEL_PILL_INNER_W, 0)
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert_eq!(short.width(), MODEL_PILL_INNER_W + 2);
        assert!(short.contains("gpt-4.1"));
    }

    #[test]
    fn ambient_star_row_stays_within_width_and_sparse() {
        for width in [20, 42, 58, 80] {
            for row in 0..8 {
                let line = render_ambient_star_row(row, width, row * 7, 13, MascotMood::Thinking);
                let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
                assert!(text.width() <= width);
                let star_count = text.chars().filter(|c| *c != ' ').count();
                assert!(star_count <= 6, "too many stars ({star_count}) for width {width}");
            }
        }
    }

    #[test]
    fn wrap_words_never_breaks_mid_word_and_strips_markdown() {
        let raw = "Turbo Boost: **disabled** (`intel_pstate/no_turbo = 1`), governor is powersave on all 20 cores";
        let plain = strip_markdown_plain(raw);
        assert!(!plain.contains("**"));
        assert!(!plain.contains('`'));
        let wrapped = wrap_words(&plain, 34);
        assert!(wrapped.len() >= 2);
        for line in &wrapped {
            assert!(line.width() <= 34, "line too wide: {line}");
        }
        assert!(wrapped.iter().any(|l| l.contains("governor")));
        assert!(!wrapped.iter().any(|l| l.ends_with("gover")));
    }

    #[test]
    fn compute_resize_anchor_stays_monotonic_and_in_bounds() {
        let (a1, h1) = compute_resize_anchor(8, 24);
        assert_eq!((a1, h1), (8, 16));
        assert!(a1 + h1 <= 24);

        // Zooming in (fewer rows) clamps anchor cleanly so card stays fully visible
        let (a2, h2) = compute_resize_anchor(a1, 16);
        assert_eq!(h2, 14);
        assert_eq!(a2, 2);
        assert!(a2 + h2 <= 16);

        // Shrinking further
        let (a3, h3) = compute_resize_anchor(a2, 12);
        assert_eq!(h3, 10);
        assert_eq!(a3, 2);
        assert!(a3 + h3 <= 12);

        // Zooming back out preserves the smaller anchor (never smears downward over stale lines)
        let (a4, h4) = compute_resize_anchor(a3, 30);
        assert_eq!(h4, 16);
        assert_eq!(a4, 2);
        assert!(a4 + h4 <= 30);
    }

    #[test]
    fn scramble_title_has_exact_width_and_animates() {
        let s0: String = render_scramble_title(0, 42, 10)
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        let s1: String = render_scramble_title(4, 42, 10)
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert_eq!(s0.chars().count(), 10);
        assert_eq!(s1.chars().count(), 10);
        assert_ne!(s0, s1);
    }

    #[test]
    fn scrolling_session_title_loops_when_overflowing() {
        assert_eq!(render_scrolling_header_text("cpu check", 20, 0), "cpu check");
        let long = "inspect and extract mods archive safely";
        let f0 = render_scrolling_header_text(long, 16, 0);
        let f1 = render_scrolling_header_text(long, 16, 6);
        assert_eq!(f0.width(), 16);
        assert_eq!(f1.width(), 16);
        assert_ne!(f0, f1);
    }

    #[test]
    fn scrollbar_scales_proportionally_and_clamps() {
        assert_eq!(compute_scrollbar(8, 8, 8, 0), None);
        assert_eq!(compute_scrollbar(8, 5, 8, 0), None);
        assert_eq!(compute_scrollbar(0, 20, 5, 0), None);

        // 8 visible out of 16 total on an 8-row track -> half-height thumb (4 rows)
        assert_eq!(compute_scrollbar(8, 16, 8, 0), Some((0, 4)));
        assert_eq!(compute_scrollbar(8, 16, 8, 4), Some((2, 4)));
        assert_eq!(compute_scrollbar(8, 16, 8, 8), Some((4, 4)));
        assert_eq!(compute_scrollbar(8, 16, 8, 99), Some((4, 4)));
    }
}
