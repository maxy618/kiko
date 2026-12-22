pub mod mascot;
pub mod prompt_bar;
pub mod settings;
pub mod setup;

use crate::agent::guard::ImpactLevel;
use crate::llm::models::ModelOption;
use crossterm::cursor::{Hide, MoveTo, Show};
use crossterm::event::{Event, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, size as term_size, Clear, ClearType,
};
use futures_util::StreamExt;
use mascot::{
    render_inline_face, render_mascot_lines, render_shimmer_spans, MascotMood, MASCOT_HEIGHT,
    MASCOT_STAGE_WIDTH,
};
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
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::time::interval;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub const INLINE_HEIGHT: u16 = 11;
pub const MAX_CARD_WIDTH: u16 = 86;
pub const MIN_MASCOT_TERMINAL_WIDTH: u16 = 56;
const TICK_MS: u64 = 75; // ~13.3 FPS for silky smooth blink & shimmer wave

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
        !matches!(self, StepKind::Think | StepKind::Guard | StepKind::Ask)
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
pub enum PollAnswer {
    Selected(usize, String),
    Custom(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfirmAction {
    Run(String),
    Skip,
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
        question: String,
        options: Vec<PollOption>,
        allow_custom: bool,
        selected: usize,
        typing_custom: bool,
        custom_text: String,
    },
    ModelPicker(ModelPickerState),
    Confirm {
        command: String,
        impact: ImpactLevel,
        warning: Option<String>,
        selected: usize, // 0 = Run, 1 = Edit, 2 = Skip
        editing: bool,
        edited_command: String,
    },
    TextInput {
        title: String,
        prompt_label: String,
        buffer: String,
        masked: bool,
        hint: String,
    },
}

pub struct KikoUi {
    terminal: Option<Terminal<CrosstermBackend<io::Stdout>>>,
    height: u16,
    last_area: Option<Rect>,
    anchor_origin_y: Option<u16>,
    distro_tag: String,
    model_tag: String,
    query_text: Option<String>,
    show_mascot: bool,
    mood: MascotMood,
    tick: usize,
    selection_age: usize,
    trace_age: usize,
    anim_seed: usize,
    pub steps: Vec<StepEntry>,
    pub todo_title: Option<String>,
    pub todos: Vec<TodoItem>,
    pub expanded_thinking: bool,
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
                let _ = execute!(stdout, Show);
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
            last_area: None,
            anchor_origin_y,
            distro_tag,
            model_tag,
            query_text: query_text.filter(|q| !q.trim().is_empty()),
            show_mascot,
            mood: MascotMood::Idle,
            tick: 0,
            selection_age: 0,
            trace_age: 0,
            anim_seed: initial_seed(),
            steps: Vec::new(),
            todo_title: None,
            todos: Vec::new(),
            expanded_thinking: false,
            panel: ActivePanel::None,
            restored: true,
        };
        ui.attach()?;
        Ok(ui)
    }

    pub fn set_model_tag(&mut self, tag: String) {
        self.model_tag = tag;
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
        let (_, rows) = term_size().unwrap_or((80, 24));
        self.height = INLINE_HEIGHT.min(rows.saturating_sub(1).max(7));
        enable_raw_mode().map_err(|e| UiError::Io(e.to_string()))?;
        RAW_MODE_ACTIVE.store(true, Ordering::SeqCst);
        let mut stdout = io::stdout();
        let _ = execute!(stdout, Hide);

        let backend = CrosstermBackend::new(io::stdout());
        let term = Terminal::with_options(
            backend,
            TerminalOptions {
                viewport: Viewport::Inline(self.height),
            },
        )
        .map_err(|e| {
            let _ = execute!(io::stdout(), Show);
            let _ = disable_raw_mode();
            RAW_MODE_ACTIVE.store(false, Ordering::SeqCst);
            UiError::Io(e.to_string())
        })?;

        self.terminal = Some(term);
        self.last_area = None;
        self.restored = false;
        self.render()?;
        Ok(())
    }

    /// Erases the entire rounded TUI frame and restores cursor/raw mode cleanly.
    pub fn cancel_and_restore(&mut self) {
        if self.restored {
            return;
        }
        let area = self.last_area;
        let anchor_y = self.anchor_origin_y;
        let _ = self.terminal.take();
        let mut stdout = io::stdout();
        if let Some(y) = anchor_y {
            let _ = execute!(stdout, MoveTo(0, y), Clear(ClearType::FromCursorDown));
        } else if let Some(a) = area {
            let _ = execute!(stdout, MoveTo(0, a.y), Clear(ClearType::FromCursorDown));
        } else {
            let _ = execute!(stdout, Clear(ClearType::FromCursorDown));
        }
        let _ = execute!(stdout, Show);
        let _ = stdout.flush();
        let _ = disable_raw_mode();
        RAW_MODE_ACTIVE.store(false, Ordering::SeqCst);
        self.restored = true;
    }

    /// Erases the interactive rounded box and prints only a crisp permanent summary into scrollback,
    /// leaving prior terminal history completely intact.
    pub fn finish_with_summary(&mut self, summary: &str, next_tip: Option<&str>, is_error: bool) {
        self.cancel_and_restore();

        let mut header = format!(
            "\x1b[1;38;2;15;23;42;48;2;192;132;252m kiko \x1b[0m \x1b[1;38;2;15;23;42;48;2;56;189;248m {} \x1b[0m",
            self.distro_tag
        );
        if let Some(q) = &self.query_text {
            header.push_str(&format!(
                " \x1b[1;38;2;192;132;252m›\x1b[0m \x1b[38;2;203;213;225m{q}\x1b[0m"
            ));
        }
        println!("{header}");

        let (glyph, color) = if is_error {
            ("×", "248;113;113")
        } else {
            ("✓", "74;222;128")
        };

        for (idx, line) in summary.lines().enumerate() {
            let trimmed = line.trim_end();
            if trimmed.is_empty() {
                continue;
            }
            if idx == 0 {
                println!("\x1b[38;2;{color}m{glyph}\x1b[0m {trimmed}");
            } else {
                println!("  {trimmed}");
            }
        }
        if let Some(tip) = next_tip.filter(|t| !t.trim().is_empty()) {
            println!("  \x1b[38;2;56;189;248m› {tip}\x1b[0m");
        }
        let _ = io::stdout().flush();
    }

    /// Erases the interactive box and prints a concise 1-line English cancel log.
    pub fn finish_cancelled(&mut self) {
        self.cancel_and_restore();

        let mut header = format!(
            "\x1b[1;38;2;15;23;42;48;2;192;132;252m kiko \x1b[0m \x1b[1;38;2;15;23;42;48;2;56;189;248m {} \x1b[0m",
            self.distro_tag
        );
        if let Some(q) = &self.query_text {
            header.push_str(&format!(
                " \x1b[1;38;2;192;132;252m›\x1b[0m \x1b[38;2;203;213;225m{q}\x1b[0m"
            ));
        }
        println!("{header}");

        let done_steps: Vec<&StepEntry> = self
            .steps
            .iter()
            .filter(|s| s.kind.visible_when_compact() && s.status == StepStatus::Done)
            .collect();
        if done_steps.is_empty() {
            println!("\x1b[38;2;248;113;113m×\x1b[0m cancelled before any changes");
        } else {
            let n = done_steps.len();
            let last_label = done_steps.last().map(|s| s.label.as_str()).unwrap_or("step");
            let unit = if n == 1 { "step" } else { "steps" };
            let ran_cmd = done_steps.iter().any(|s| s.kind == StepKind::Run);
            let tail = if ran_cmd {
                "ran command"
            } else {
                "no system changes"
            };
            println!(
                "\x1b[38;2;248;113;113m×\x1b[0m cancelled ({n} {unit} done · last: {last_label} · {tail})"
            );
        }
        let _ = io::stdout().flush();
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
            label: label.into(),
            detail: None,
            invocation,
            started_at: Instant::now(),
            elapsed_ms: None,
        });
        let _ = self.render();
        idx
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
                step.label = l;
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
            label: label.into(),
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
            label: label.into(),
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
        let mut events = EventStream::new();
        let mut ticker = interval(Duration::from_millis(TICK_MS));
        tokio::pin!(fut);

        loop {
            tokio::select! {
                res = &mut fut => return Ok(res),
                _ = ticker.tick() => {
                    self.tick = self.tick.wrapping_add(1);
                    if self.expanded_thinking {
                        self.trace_age = self.trace_age.saturating_add(1);
                    }
                    let _ = self.render();
                }
                maybe_ev = events.next() => {
                    if let Some(Ok(Event::Key(key))) = maybe_ev {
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
                        }
                    }
                }
            }
        }
    }

    pub async fn ask_poll(
        &mut self,
        question: String,
        options: Vec<PollOption>,
        allow_custom: bool,
    ) -> UiResult<PollAnswer> {
        self.mood = MascotMood::Asking;
        self.selection_age = 0;
        self.panel = ActivePanel::Poll {
            question,
            options,
            allow_custom,
            selected: 0,
            typing_custom: false,
            custom_text: String::new(),
        };
        self.render()?;

        let mut events = EventStream::new();
        let mut ticker = interval(Duration::from_millis(TICK_MS));

        loop {
            tokio::select! {
                _ = ticker.tick() => {
                    self.tick = self.tick.wrapping_add(1);
                    self.selection_age = self.selection_age.saturating_add(1);
                    if self.expanded_thinking {
                        self.trace_age = self.trace_age.saturating_add(1);
                    }
                    let _ = self.render();
                }
                maybe_ev = events.next() => {
                    let Some(Ok(ev)) = maybe_ev else { continue };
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
                    if is_toggle_trace(&key) {
                        self.expanded_thinking = !self.expanded_thinking;
                        if self.expanded_thinking {
                            self.trace_age = 0;
                        }
                        let _ = self.render();
                        continue;
                    }

                    let mut finished: Option<PollAnswer> = None;
                    let mut reset_age = false;
                    if let ActivePanel::Poll {
                        options,
                        allow_custom,
                        selected,
                        typing_custom,
                        custom_text,
                        ..
                    } = &mut self.panel
                    {
                        let total = options.len() + usize::from(*allow_custom);
                        if total == 0 {
                            finished = Some(PollAnswer::Custom(String::new()));
                        } else if *typing_custom {
                            match key.code {
                                KeyCode::Esc => *typing_custom = false,
                                KeyCode::Enter => {
                                    let val = custom_text.trim().to_string();
                                    if !val.is_empty() {
                                        finished = Some(PollAnswer::Custom(val));
                                    }
                                }
                                KeyCode::Backspace => {
                                    custom_text.pop();
                                }
                                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                                    custom_text.push(c);
                                }
                                _ => {}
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
                                KeyCode::Enter => {
                                    if *allow_custom && *selected == options.len() {
                                        *typing_custom = true;
                                    } else {
                                        let label = options[*selected].label.clone();
                                        finished = Some(PollAnswer::Selected(*selected, label));
                                    }
                                }
                                _ => {}
                            }
                        }
                    }

                    if reset_age {
                        self.selection_age = 0;
                    }
                    if let Some(ans) = finished {
                        self.panel = ActivePanel::None;
                        self.render()?;
                        return Ok(ans);
                    }
                    self.render()?;
                }
            }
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

        let mut events = EventStream::new();
        let mut ticker = interval(Duration::from_millis(TICK_MS));

        let mut pick_result: Option<ModelPickerOutcome> = None;
        let mut prefill_id = String::new();

        loop {
            tokio::select! {
                _ = ticker.tick() => {
                    self.tick = self.tick.wrapping_add(1);
                    self.selection_age = self.selection_age.saturating_add(1);
                    let _ = self.render();
                }
                maybe_ev = events.next() => {
                    let Some(Ok(ev)) = maybe_ev else { continue };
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
                        drop(events);
                        let name = self
                            .prompt_text(
                                "Add your model — display name".to_string(),
                                "name ›".to_string(),
                                String::new(),
                                false,
                                "Optional label (leave blank to use model ID)".to_string(),
                            )
                            .await?;
                        let id = self
                            .prompt_text(
                                "Add your model — API model ID".to_string(),
                                "id ›".to_string(),
                                prefill_id,
                                false,
                                "Exact identifier sent to the provider API".to_string(),
                            )
                            .await?;
                        if id.trim().is_empty() {
                            return Ok(ModelPickerOutcome::Back);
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
        }
    }

    fn model_picker_visible_rows(&self) -> usize {
        // height = 11 -> inner = 9 -> header (1) + footer (1) + search bar (1) => 6 visible model rows
        let h = self.height.saturating_sub(5) as usize;
        h.max(2)
    }

    pub async fn confirm_command(
        &mut self,
        command: String,
        impact: ImpactLevel,
        warning: Option<String>,
    ) -> UiResult<ConfirmAction> {
        self.mood = MascotMood::Confirm;
        self.selection_age = 0;
        let default_sel = if impact.is_high_risk() { 2 } else { 0 };
        self.panel = ActivePanel::Confirm {
            command: command.clone(),
            impact,
            warning,
            selected: default_sel,
            editing: false,
            edited_command: command,
        };
        self.render()?;

        let mut events = EventStream::new();
        let mut ticker = interval(Duration::from_millis(TICK_MS));

        loop {
            tokio::select! {
                _ = ticker.tick() => {
                    self.tick = self.tick.wrapping_add(1);
                    self.selection_age = self.selection_age.saturating_add(1);
                    if self.expanded_thinking {
                        self.trace_age = self.trace_age.saturating_add(1);
                    }
                    let _ = self.render();
                }
                maybe_ev = events.next() => {
                    let Some(Ok(ev)) = maybe_ev else { continue };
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
                    if is_toggle_trace(&key) {
                        self.expanded_thinking = !self.expanded_thinking;
                        if self.expanded_thinking {
                            self.trace_age = 0;
                        }
                        let _ = self.render();
                        continue;
                    }

                    let mut result: Option<ConfirmAction> = None;
                    if let ActivePanel::Confirm {
                        command,
                        selected,
                        editing,
                        edited_command,
                        ..
                    } = &mut self.panel
                    {
                        if *editing {
                            match key.code {
                                KeyCode::Esc => *editing = false,
                                KeyCode::Enter => {
                                    let trimmed = edited_command.trim().to_string();
                                    if !trimmed.is_empty() {
                                        *command = trimmed;
                                        *editing = false;
                                        *selected = 0;
                                    }
                                }
                                KeyCode::Backspace => {
                                    edited_command.pop();
                                }
                                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                                    edited_command.push(c);
                                }
                                _ => {}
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
                                        *edited_command = command.clone();
                                        *editing = true;
                                    }
                                    _ => result = Some(ConfirmAction::Skip),
                                },
                                _ => {}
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
        }
    }

    pub async fn prompt_text(
        &mut self,
        title: String,
        prompt_label: String,
        initial: String,
        masked: bool,
        hint: String,
    ) -> UiResult<String> {
        self.mood = MascotMood::Asking;
        self.panel = ActivePanel::TextInput {
            title,
            prompt_label,
            buffer: initial,
            masked,
            hint,
        };
        self.render()?;

        let mut events = EventStream::new();
        let mut ticker = interval(Duration::from_millis(TICK_MS));

        loop {
            tokio::select! {
                _ = ticker.tick() => {
                    self.tick = self.tick.wrapping_add(1);
                    let _ = self.render();
                }
                maybe_ev = events.next() => {
                    let Some(Ok(ev)) = maybe_ev else { continue };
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

                    let mut done: Option<String> = None;
                    if let ActivePanel::TextInput { buffer, .. } = &mut self.panel {
                        match key.code {
                            KeyCode::Enter => {
                                done = Some(buffer.trim().to_string());
                            }
                            KeyCode::Backspace => {
                                buffer.pop();
                            }
                            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                                buffer.push(c);
                            }
                            _ => {}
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
        }
    }

    pub fn run_native_command(&mut self, cmd: &str) -> UiResult<i32> {
        let area = self.last_area;
        let _ = self.terminal.take();
        let mut stdout = io::stdout();
        if let Some(a) = area {
            let _ = execute!(stdout, MoveTo(0, a.y), Clear(ClearType::FromCursorDown));
        }
        let _ = execute!(stdout, Show);
        let _ = stdout.flush();
        let _ = disable_raw_mode();
        RAW_MODE_ACTIVE.store(false, Ordering::SeqCst);
        self.restored = true;

        println!("\x1b[38;2;192;132;252m›\x1b[0m \x1b[2m{cmd}\x1b[0m");
        let status = std::process::Command::new("sh")
            .arg("-c")
            .arg(cmd)
            .status()
            .map_err(|e| UiError::Io(format!("Failed spawning shell: {e}")))?;
        let code = status.code().unwrap_or(-1);
        if code == 0 {
            println!("\x1b[1;38;2;15;23;42;48;2;74;222;128m ok \x1b[0m");
        } else {
            println!("\x1b[1;38;2;15;23;42;48;2;248;113;113m exit {code} \x1b[0m");
        }

        self.anchor_origin_y = None;
        self.attach()?;
        Ok(code)
    }

    pub fn render(&mut self) -> UiResult<()> {
        let Some(term) = &mut self.terminal else {
            return Ok(());
        };
        let mut captured_area = None;
        let distro = self.distro_tag.clone();
        let model = self.model_tag.clone();
        let query_text = self.query_text.clone();
        let show_mascot = self.show_mascot;
        let mood = self.mood;
        let tick = self.tick;
        let sel_age = self.selection_age;
        let trace_age = self.trace_age;
        let seed = self.anim_seed;
        let steps = self.steps.clone();
        let todos = self.todos.clone();
        let expanded = self.expanded_thinking;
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

            // Top header row inside the rounded frame
            let outer_rows = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(1), Constraint::Min(2)])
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
                // Desktop/laptop layout: query inline + right-aligned model pill
                let model_pill = format!(" {model} ");
                let show_model = header_w >= h_used + model_pill.width() + 6;
                let right_reserve = if show_model { model_pill.width() + 2 } else { 0 };

                if let Some(q) = &query_text {
                    let q_avail = header_w.saturating_sub(h_used + right_reserve + 3);
                    if q_avail >= 4 {
                        let q_fit = fit_single_line(q, q_avail);
                        let q_w = q_fit.width();
                        h_spans.push(Span::styled(" › ", Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)));
                        h_spans.push(Span::styled(
                            q_fit,
                            Style::default().fg(TEXT_MAIN).add_modifier(Modifier::BOLD),
                        ));
                        h_used += 3 + q_w;
                    }
                }

                if show_model {
                    let gap = header_w.saturating_sub(h_used + model_pill.width());
                    if gap >= 1 {
                        h_spans.push(Span::raw(" ".repeat(gap)));
                    }
                    h_spans.push(Span::styled(
                        model_pill,
                        Style::default().fg(TEXT_MUTED).bg(SURFACE_KEYCAP),
                    ));
                }
            }
            frame.render_widget(Paragraph::new(Line::from(h_spans)), outer_rows[0]);

            // Below header: main left column + centered 16-col right buddy stage (zero internal line!)
            let (left_area, mascot_area) = if has_side_buddy {
                let cols = Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([
                        Constraint::Min(36),
                        Constraint::Length(1),
                        Constraint::Length(MASCOT_STAGE_WIDTH),
                    ])
                    .split(outer_rows[1]);
                (cols[0], Some(cols[2]))
            } else {
                (outer_rows[1], None)
            };

            let left_w = left_area.width as usize;
            let (body_chunk, todo_chunk, footer_chunk) = if todos.is_empty() {
                let main_rows = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([Constraint::Min(2), Constraint::Length(1)])
                    .split(left_area);
                (main_rows[0], None, main_rows[1])
            } else {
                let main_rows = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Min(2),
                        Constraint::Length(1),
                        Constraint::Length(1),
                    ])
                    .split(left_area);
                (main_rows[0], Some(main_rows[1]), main_rows[2])
            };

            let body_h = body_chunk.height as usize;
            let mut lines: Vec<Line<'static>> = Vec::with_capacity(body_h);
            let panel_is_interactive = matches!(
                panel,
                ActivePanel::Poll { .. }
                    | ActivePanel::ModelPicker(_)
                    | ActivePanel::Confirm { .. }
                    | ActivePanel::TextInput { .. }
            );
            let spinner = SPINNER_FRAMES[tick % SPINNER_FRAMES.len()];

            // 1. Compact Step / Expandable Trace (Todo now lives in the clean bottom strip)
            let panel_reserved = match &panel {
                ActivePanel::None => 0,
                ActivePanel::Poll {
                    options,
                    allow_custom,
                    ..
                } => 1 + options.len() + usize::from(*allow_custom),
                ActivePanel::ModelPicker(_) => body_h,
                ActivePanel::Confirm { .. } => 3,
                ActivePanel::TextInput { hint, .. } => {
                    if hint.is_empty() { 2 } else { 3 }
                }
            };

            let step_budget = if expanded {
                body_h
                    .saturating_sub(lines.len())
                    .saturating_sub(panel_reserved.min(body_h.saturating_sub(2)))
                    .max(usize::from(!steps.is_empty()))
            } else {
                body_h
                    .saturating_sub(lines.len())
                    .saturating_sub(panel_reserved)
                    .min(if panel_is_interactive { 1 } else { 4 })
            };

            if step_budget > 0 {
                if expanded {
                    let start = steps.len().saturating_sub(step_budget);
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
                } else {
                    let visible: Vec<&StepEntry> = steps
                        .iter()
                        .filter(|s| s.kind.visible_when_compact())
                        .collect();
                    let start = visible.len().saturating_sub(step_budget);
                    let visible_slice = &visible[start..];
                    let last_idx = visible_slice.len().saturating_sub(1);
                    for (i, step) in visible_slice.iter().enumerate() {
                        lines.push(render_compact_step_row(
                            step,
                            left_w,
                            spinner,
                            tick,
                            i == last_idx,
                            panel_is_interactive,
                        ));
                    }
                }
            }

            // 3. Interactive panel (full-width tinted cards & pill chips)
            let has_trace = !steps.is_empty();
            let footer_line = match &panel {
                ActivePanel::None => {
                    let mut caps = Vec::new();
                    if has_trace {
                        caps.push(("^o", if expanded { "hide" } else { "trace" }));
                    }
                    caps.push(("^c", "cancel"));
                    render_keycap_footer(&caps, left_w)
                }
                ActivePanel::Poll {
                    question,
                    options,
                    allow_custom,
                    selected,
                    typing_custom,
                    custom_text,
                } => {
                    if lines.len() < body_h {
                        lines.push(Line::from(marquee_styled_spans(
                            &[(
                                question.as_str(),
                                Style::default()
                                    .fg(TEXT_BRIGHT)
                                    .add_modifier(Modifier::BOLD),
                            )],
                            left_w,
                            sel_age,
                            Color::Reset,
                            TEXT_DIM,
                        )));
                    }

                    for (idx, opt) in options.iter().enumerate() {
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

                    if *allow_custom && lines.len() < body_h {
                        let is_custom = *selected == options.len();
                        if *typing_custom {
                            let cursor = if (tick / 5) % 2 == 0 { "▎" } else { " " };
                            let shown = fit_single_line(custom_text, left_w.saturating_sub(4));
                            lines.push(pad_card_line(
                                vec![
                                    Span::styled("▌ ", Style::default().fg(ACCENT).bg(SURFACE_ACTIVE)),
                                    Span::styled(
                                        shown,
                                        Style::default()
                                            .fg(TEXT_BRIGHT)
                                            .bg(SURFACE_ACTIVE)
                                            .add_modifier(Modifier::BOLD),
                                    ),
                                    Span::styled(cursor, Style::default().fg(ACCENT).bg(SURFACE_ACTIVE)),
                                ],
                                left_w,
                                SURFACE_ACTIVE,
                            ));
                        } else {
                            lines.push(render_option_card("Other...", None, is_custom, left_w, sel_age));
                        }
                    }

                    if *typing_custom {
                        render_keycap_footer(&[("⏎", "ok"), ("esc", "back"), ("^c", "exit")], left_w)
                    } else if has_trace {
                        let t_lbl = if expanded { "hide" } else { "trace" };
                        render_keycap_footer(
                            &[("↑↓", "pick"), ("⏎", "ok"), ("^o", t_lbl), ("^c", "exit")],
                            left_w,
                        )
                    } else {
                        render_keycap_footer(&[("↑↓", "pick"), ("⏎", "ok"), ("^c", "exit")], left_w)
                    }
                }
                ActivePanel::ModelPicker(state) => {
                    let live_tag = if state.fetched_live { "live" } else { "presets" };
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
                    warning,
                    selected,
                    editing,
                    edited_command,
                } => {
                    let rail_col = match impact {
                        ImpactLevel::Normal => ACCENT,
                        ImpactLevel::Hardware => AMBER,
                        ImpactLevel::Destructive => RED,
                    };
                    if lines.len() < body_h {
                        let warn_opt = warning.as_deref().filter(|s| !s.trim().is_empty());
                        match impact {
                            ImpactLevel::Normal => {
                                let mut h_spans = vec![Span::styled(
                                    "Confirm",
                                    Style::default()
                                        .fg(TEXT_BRIGHT)
                                        .add_modifier(Modifier::BOLD),
                                )];
                                if let Some(w) = warn_opt {
                                    let warn_fit = fit_single_line(w, left_w.saturating_sub(9));
                                    h_spans.push(Span::styled(
                                        format!("  {warn_fit}"),
                                        Style::default().fg(TEXT_DIM),
                                    ));
                                }
                                lines.push(Line::from(h_spans));
                            }
                            ImpactLevel::Hardware => {
                                let warn_str = warn_opt.unwrap_or("hardware change");
                                let warn_fit = fit_single_line(warn_str, left_w.saturating_sub(12));
                                lines.push(Line::from(vec![
                                    Span::styled(
                                        " hardware ",
                                        Style::default()
                                            .fg(AMBER)
                                            .bg(Color::Rgb(58, 43, 22))
                                            .add_modifier(Modifier::BOLD),
                                    ),
                                    Span::styled(
                                        format!("  {warn_fit}"),
                                        Style::default().fg(TEXT_MUTED),
                                    ),
                                ]));
                            }
                            ImpactLevel::Destructive => {
                                let warn_str = warn_opt.unwrap_or("destructive");
                                let warn_fit = fit_single_line(warn_str, left_w.saturating_sub(10));
                                lines.push(Line::from(vec![
                                    Span::styled(
                                        " danger ",
                                        Style::default()
                                            .fg(RED)
                                            .bg(Color::Rgb(62, 26, 32))
                                            .add_modifier(Modifier::BOLD),
                                    ),
                                    Span::styled(
                                        format!("  {warn_fit}"),
                                        Style::default().fg(TEXT_MUTED),
                                    ),
                                ]));
                            }
                        }
                    }

                    if *editing {
                        if lines.len() < body_h {
                            let cursor = if (tick / 5) % 2 == 0 { "▎" } else { " " };
                            let shown = fit_single_line(edited_command, left_w.saturating_sub(6));
                            lines.push(pad_card_line(
                                vec![
                                    Span::styled("▌ ", Style::default().fg(AMBER).bg(SURFACE_ACTIVE)),
                                    Span::styled("$ ", Style::default().fg(AMBER).bg(SURFACE_ACTIVE)),
                                    Span::styled(
                                        shown,
                                        Style::default()
                                            .fg(TEXT_BRIGHT)
                                            .bg(SURFACE_ACTIVE)
                                            .add_modifier(Modifier::BOLD),
                                    ),
                                    Span::styled(cursor, Style::default().fg(AMBER).bg(SURFACE_ACTIVE)),
                                ],
                                left_w,
                                SURFACE_ACTIVE,
                            ));
                        }
                        render_keycap_footer(&[("⏎", "save"), ("esc", "back"), ("^c", "exit")], left_w)
                    } else {
                        if lines.len() < body_h {
                            let cmd_style = Style::default()
                                .fg(TEXT_BRIGHT)
                                .bg(SURFACE_CARD)
                                .add_modifier(Modifier::BOLD);
                            let mut c_spans = vec![
                                Span::styled("▌ ", Style::default().fg(rail_col).bg(SURFACE_CARD)),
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

                        if lines.len() < body_h {
                            let labels = ["Run", "Edit", "Skip"];
                            let mut spans = vec![Span::raw(" ")];
                            for (i, label) in labels.iter().enumerate() {
                                let active = i == *selected;
                                let style = if active {
                                    let bg = match i {
                                        0 => GREEN,
                                        1 => AMBER,
                                        _ => TEXT_MAIN,
                                    };
                                    Style::default()
                                        .fg(INK_DARK)
                                        .bg(bg)
                                        .add_modifier(Modifier::BOLD)
                                } else {
                                    Style::default().fg(TEXT_MUTED)
                                };
                                spans.push(Span::styled(format!(" {label} "), style));
                                spans.push(Span::raw("  "));
                            }
                            lines.push(Line::from(spans));
                        }
                        let t_lbl = if expanded { "hide" } else { "trace" };
                        render_keycap_footer(
                            &[("←→", "pick"), ("⏎", "ok"), ("^o", t_lbl), ("^c", "exit")],
                            left_w,
                        )
                    }
                }
                ActivePanel::TextInput {
                    title,
                    prompt_label,
                    buffer,
                    masked,
                    hint,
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
                        let shown_raw = if *masked {
                            "•".repeat(buffer.chars().count())
                        } else {
                            buffer.clone()
                        };
                        let p_w = prompt_label.width();
                        let shown = fit_single_line(&shown_raw, left_w.saturating_sub(p_w + 5));
                        let cursor = if (tick / 5) % 2 == 0 { "▎" } else { " " };
                        lines.push(pad_card_line(
                            vec![
                                Span::styled("▌ ", Style::default().fg(ACCENT).bg(SURFACE_ACTIVE)),
                                Span::styled(
                                    format!("{prompt_label} "),
                                    Style::default()
                                        .fg(ACCENT_SOFT)
                                        .bg(SURFACE_ACTIVE)
                                        .add_modifier(Modifier::BOLD),
                                ),
                                Span::styled(shown, Style::default().fg(TEXT_BRIGHT).bg(SURFACE_ACTIVE)),
                                Span::styled(cursor, Style::default().fg(ACCENT).bg(SURFACE_ACTIVE)),
                            ],
                            left_w,
                            SURFACE_ACTIVE,
                        ));
                    }
                    if !hint.is_empty() && lines.len() < body_h {
                        lines.push(Line::from(Span::styled(
                            fit_single_line(hint, left_w),
                            Style::default().fg(TEXT_DIM),
                        )));
                    }
                    render_keycap_footer(&[("⏎", "ok"), ("^c", "exit")], left_w)
                }
            };

            frame.render_widget(Paragraph::new(lines), body_chunk);
            if let Some(t_chunk) = todo_chunk {
                frame.render_widget(
                    Paragraph::new(render_bottom_todo_strip(&todos, left_w, tick)),
                    t_chunk,
                );
            }
            frame.render_widget(Paragraph::new(footer_line), footer_chunk);

            // Centered mini-buddy + shimmering synonym hugging right edge inside the rounded frame
            if let Some(m_area) = mascot_area {
                let top_pad = m_area.height.saturating_sub(MASCOT_HEIGHT) / 2;
                let centered = Rect {
                    x: m_area.x,
                    y: m_area.y + top_pad,
                    width: m_area.width,
                    height: m_area.height.saturating_sub(top_pad),
                };
                frame.render_widget(
                    Paragraph::new(render_mascot_lines(mood, tick, seed)),
                    centered,
                );
            }
        })
        .map_err(|e| UiError::Io(e.to_string()))?;

        if let Some(a) = captured_area {
            self.last_area = Some(a);
        }
        Ok(())
    }
}

impl Drop for KikoUi {
    fn drop(&mut self) {
        if !self.restored {
            let mut stdout = io::stdout();
            let _ = execute!(stdout, Show);
            let _ = stdout.flush();
            let _ = disable_raw_mode();
            RAW_MODE_ACTIVE.store(false, Ordering::SeqCst);
            self.restored = true;
        }
    }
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
        // Airy transparent unselected row — drops the heavy gray slab!
        let label_style = Style::default().fg(TEXT_MAIN);
        let hint_style = Style::default().fg(TEXT_DIM);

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

/// Numbered sliding-window bottom Todo strip with zero hard item cap.
/// Done/skipped items shift left crossed-out (`2: Search̶`) while the active item stands bright on the right.
fn render_bottom_todo_strip(todos: &[TodoItem], width: usize, tick: usize) -> Line<'static> {
    if todos.is_empty() || width == 0 {
        return Line::default();
    }
    const SEP_W: usize = 2;
    let pending_fg = Color::Rgb(71, 85, 105);

    let active_idx = todos
        .iter()
        .position(|t| t.status == TodoStatus::InProgress)
        .or_else(|| todos.iter().position(|t| t.status == TodoStatus::Pending))
        .unwrap_or(todos.len() - 1);

    let make_item_spans = |idx: usize| -> Vec<Span<'static>> {
        let item = &todos[idx];
        let num = idx + 1;
        match item.status {
            TodoStatus::Done => vec![
                Span::styled(format!("{num}: "), Style::default().fg(TEXT_DIM)),
                Span::styled(
                    item.text.clone(),
                    Style::default()
                        .fg(TEXT_DIM)
                        .add_modifier(Modifier::CROSSED_OUT),
                ),
            ],
            TodoStatus::Skipped => vec![
                Span::styled(format!("{num}: "), Style::default().fg(pending_fg)),
                Span::styled(
                    item.text.clone(),
                    Style::default()
                        .fg(pending_fg)
                        .add_modifier(Modifier::CROSSED_OUT),
                ),
            ],
            TodoStatus::InProgress => vec![
                Span::styled(
                    "› ".to_string(),
                    Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("{num}: "),
                    Style::default()
                        .fg(ACCENT_SOFT)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    item.text.clone(),
                    Style::default()
                        .fg(TEXT_BRIGHT)
                        .add_modifier(Modifier::BOLD),
                ),
            ],
            TodoStatus::Pending => vec![Span::styled(
                format!("· {num}: {}", item.text),
                Style::default().fg(pending_fg),
            )],
        }
    };

    let widths: Vec<usize> = (0..todos.len())
        .map(|i| {
            let item = &todos[i];
            let num_w = (i + 1).to_string().len();
            let prefix_w = match item.status {
                TodoStatus::Done | TodoStatus::Skipped => num_w + 2, // "2: "
                TodoStatus::InProgress | TodoStatus::Pending => 2 + num_w + 2, // "› 2: " / "· 2: "
            };
            prefix_w + item.text.width()
        })
        .collect();

    let render_single_badge = || -> Line<'static> {
        let active = &todos[active_idx];
        let badge = format!(" {}/{} ", active_idx + 1, todos.len());
        let (chev, chev_col, text_style) = match active.status {
            TodoStatus::Done => (
                " ✓ ",
                TEXT_DIM,
                Style::default()
                    .fg(TEXT_DIM)
                    .add_modifier(Modifier::CROSSED_OUT),
            ),
            TodoStatus::Skipped => (
                " - ",
                pending_fg,
                Style::default()
                    .fg(pending_fg)
                    .add_modifier(Modifier::CROSSED_OUT),
            ),
            TodoStatus::InProgress | TodoStatus::Pending => (
                " › ",
                ACCENT,
                Style::default()
                    .fg(TEXT_BRIGHT)
                    .add_modifier(Modifier::BOLD),
            ),
        };
        let used = badge.width() + chev.width();
        let mut spans = vec![
            Span::styled(
                badge,
                Style::default()
                    .fg(ACCENT_SOFT)
                    .bg(SURFACE_KEYCAP)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(chev, Style::default().fg(chev_col).add_modifier(Modifier::BOLD)),
        ];
        spans.extend(marquee_styled_spans(
            &[(active.text.as_str(), text_style)],
            width.saturating_sub(used),
            tick,
            Color::Reset,
            TEXT_DIM,
        ));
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
            spans.push(Span::raw("  "));
        }
        spans.extend(make_item_spans(idx));
    }

    if win_end + 1 < todos.len() && used + 2 <= width {
        spans.push(Span::styled(" …", Style::default().fg(TEXT_DIM)));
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
            ModelOption { id: "google/gemini-3.8-flash".into(), display_name: Some("Gemini 3.8 Flash".into()), hint: Some("recommended".into()), is_custom: false },
            ModelOption { id: "anthropic/claude-sonnet-4.6".into(), display_name: Some("Claude Sonnet 4.6".into()), hint: Some("200k".into()), is_custom: false },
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

        // Narrow window (~25 cols) fits two items: slides [1,2] -> [2̶,3] -> [3̶,4] -> [4̶,5] -> [5̶,6]
        let s0: String = render_bottom_todo_strip(&make_state(0), 25, 0)
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert!(s0.contains("› 1: Audit"));
        assert!(s0.contains("· 2: Search"));

        let s1 = render_bottom_todo_strip(&make_state(1), 25, 0);
        let s1_txt: String = s1.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(s1_txt.contains("1: Audit"));
        assert!(s1_txt.contains("› 2: Search"));
        assert!(s1
            .spans
            .iter()
            .any(|sp| sp.content == "Audit" && sp.style.add_modifier.contains(Modifier::CROSSED_OUT)));

        let s2 = render_bottom_todo_strip(&make_state(2), 25, 0);
        let s2_txt: String = s2.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(s2_txt.contains("2: Search"));
        assert!(s2_txt.contains("› 3: Method"));
        assert!(!s2_txt.contains("1: Audit"));
        assert!(s2
            .spans
            .iter()
            .any(|sp| sp.content == "Search" && sp.style.add_modifier.contains(Modifier::CROSSED_OUT)));

        let s5: String = render_bottom_todo_strip(&make_state(5), 25, 0)
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert!(s5.contains("5: Service"));
        assert!(s5.contains("› 6: Verify"));

        // Wide screen shows all 6 items at once with zero cap
        let wide: String = render_bottom_todo_strip(&make_state(2), 90, 0)
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        for (i, lbl) in labels.iter().enumerate() {
            assert!(wide.contains(&format!("{}: {lbl}", i + 1)));
        }

        // Ultra-narrow screen collapses to single numbered badge
        let tiny: String = render_bottom_todo_strip(&make_state(2), 18, 0)
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert!(tiny.starts_with(" 3/6  › Method"));
    }
}
