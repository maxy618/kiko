pub mod demo;
pub mod local_sink;
pub mod mascot;
pub mod prompt_bar;
pub mod remote;
pub mod settings;
pub mod setup;
pub mod swarm_ui;

use crate::agent::guard::ImpactLevel;
use crate::config::{
    cyrillic_to_latin_qwerty, format_captured_key, hotkey_badge, matches_hotkey, AgentProfile,
    UiTheme, VoiceConfig, VoiceModelSize,
};
pub use crate::agent::format::{
    clean_step_label, compact_fallback_title, format_friendly_error, strip_markdown_plain,
};
use crate::llm::models::ModelOption;
use crate::swarm::{BoardPost, SwarmBoard, SwarmControlHandle, SwarmMember, SwarmWorkerLogEntry};
use crate::undo::DiffLine;
use crate::updater::{download_and_apply_update, ReleaseInfo, UpdateProgress};
use crate::voice::{
    active_engine_path, ensure_voice_ready, is_voice_ready, render_waveform_spans, transcribe_wav,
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
use mascot::{
    render_inline_face_spans, render_mascot_lines_tiered, render_shimmer_spans_themed,
    MascotMood, MascotProfile, MascotTier, MASCOT_HEIGHT, MASCOT_SMALL_HEIGHT,
    MASCOT_WIDE_HEIGHT,
};
use prompt_bar::{DisplaySegment, PromptLineState};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph};
use ratatui::Terminal;
use std::future::Future;
use std::io::{self, Write};
use std::panic;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::time::interval;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub const SMALL_MASCOT_TERMINAL_WIDTH: u16 = 48;
pub const MIN_MASCOT_TERMINAL_WIDTH: u16 = 56;
pub const WIDE_MASCOT_TERMINAL_WIDTH: u16 = 74;
const MODEL_PILL_INNER_W: usize = 16;
const TICK_MS: u64 = 80;
#[derive(Debug, Clone, Copy)]
struct UiPalette {
    bg: Color,
    surface_card: Color,
    surface_trace: Color,
    surface_active: Color,
    surface_keycap: Color,
    border: Color,
    divider: Color,
    text_bright: Color,
    text_main: Color,
    text_muted: Color,
    text_dim: Color,
    ink_dark: Color,
    accent: Color,
    accent_soft: Color,
    secondary: Color,
    green: Color,
    amber: Color,
    red: Color,
    star_hi: Color,
    star_mid: Color,
    star_lo: Color,
    diff_add_bg: Color,
    diff_del_bg: Color,
}

impl From<crate::config::ThemePalette> for UiPalette {
    fn from(p: crate::config::ThemePalette) -> Self {
        let c = |(r, g, b)| Color::Rgb(r, g, b);
        Self {
            bg: c(p.bg),
            surface_card: c(p.surface_card),
            surface_trace: c(p.surface_trace),
            surface_active: c(p.surface_active),
            surface_keycap: c(p.surface_keycap),
            border: c(p.border),
            divider: c(p.divider),
            text_bright: c(p.text_bright),
            text_main: c(p.text_main),
            text_muted: c(p.text_muted),
            text_dim: c(p.text_dim),
            ink_dark: c(p.ink_dark),
            accent: c(p.accent),
            accent_soft: c(p.accent_soft),
            secondary: c(p.secondary),
            green: c(p.green),
            amber: c(p.amber),
            red: c(p.red),
            star_hi: c(p.star_hi),
            star_mid: c(p.star_mid),
            star_lo: c(p.star_lo),
            diff_add_bg: c(p.diff_add_bg),
            diff_del_bg: c(p.diff_del_bg),
        }
    }
}

thread_local! {
    static ACTIVE_PALETTE: std::cell::Cell<UiPalette> =
        std::cell::Cell::new(UiPalette::from(UiTheme::default().theme_palette()));
}

#[inline]
fn set_active_theme(theme: UiTheme) {
    ACTIVE_PALETTE.with(|cell| cell.set(UiPalette::from(theme.theme_palette())));
}

#[inline]
fn pal() -> UiPalette {
    ACTIVE_PALETTE.with(|cell| cell.get())
}

fn tint_bg(fg: Color) -> Color {
    let bg = pal().bg;
    match (bg, fg) {
        (Color::Rgb(br, bgc, bb), Color::Rgb(fr, fg_, fb)) => Color::Rgb(
            ((br as u16 * 82 + fr as u16 * 18) / 100) as u8,
            ((bgc as u16 * 82 + fg_ as u16 * 18) / 100) as u8,
            ((bb as u16 * 82 + fb as u16 * 18) / 100) as u8,
        ),
        _ => pal().surface_keycap,
    }
}

pub(crate) static RAW_MODE_ACTIVE: AtomicBool = AtomicBool::new(false);
pub(crate) static ALT_SCREEN_ACTIVE: AtomicBool = AtomicBool::new(false);

const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const SEARCH_SPINNER_FRAMES: &[&str] = &["◐", "◓", "◑", "◒"];
const FETCH_SPINNER_FRAMES: &[&str] = &["▹", "▸", "▪", "▸"];

fn step_spinner_glyph(kind: StepKind, tick: usize) -> &'static str {
    match kind {
        StepKind::Search => SEARCH_SPINNER_FRAMES[(tick / 2) % SEARCH_SPINNER_FRAMES.len()],
        StepKind::Fetch => FETCH_SPINNER_FRAMES[(tick / 2) % FETCH_SPINNER_FRAMES.len()],
        _ => SPINNER_FRAMES[(tick / 2) % SPINNER_FRAMES.len()],
    }
}

// Theme colors are resolved dynamically from the active `UiTheme` via `pal()`.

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
    Edit,
    Memory,
    Todo,
    Guard,
}

impl StepKind {
    fn pill(self) -> (&'static str, Color, Color) {
        let p = pal();
        match self {
            StepKind::Think => ("think", p.accent_soft, tint_bg(p.accent_soft)),
            StepKind::Check => ("check", p.secondary, tint_bg(p.secondary)),
            StepKind::Search => ("web", p.secondary, tint_bg(p.secondary)),
            StepKind::Fetch => ("read", p.secondary, tint_bg(p.secondary)),
            StepKind::Ask => ("ask", p.accent, tint_bg(p.accent)),
            StepKind::Run => ("run", p.green, tint_bg(p.green)),
            StepKind::Edit => ("edit", p.amber, tint_bg(p.amber)),
            StepKind::Memory => ("mem", p.accent_soft, tint_bg(p.accent_soft)),
            StepKind::Todo => ("tasks", p.accent_soft, tint_bg(p.accent_soft)),
            StepKind::Guard => ("guard", p.amber, tint_bg(p.amber)),
        }
    }

    fn visible_when_compact(self) -> bool {
        matches!(
            self,
            StepKind::Check
                | StepKind::Search
                | StepKind::Fetch
                | StepKind::Ask
                | StepKind::Run
                | StepKind::Edit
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
    pub full_output: Option<String>,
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
    pub session_id: &'a str,
    pub is_error: bool,
    pub cancelled: bool,
    pub done_steps: usize,
}

/// Formats the plain exit session log lines, preserving multiline bullets up to 12 wrapped lines.
pub fn format_exit_log_lines(data: &ExitLogData<'_>, full_w: usize) -> Vec<String> {
    let mut out = Vec::new();
    let title = strip_markdown_plain(data.title);
    if title.is_empty() {
        out.push("\x1b[2mkiko\x1b[0m".to_string());
    } else {
        out.push(format!("\x1b[2mkiko ·\x1b[0m {title}"));
    }

    if data.cancelled {
        if data.done_steps == 0 {
            out.push("  \x1b[2mcancelled (no changes)\x1b[0m".to_string());
        } else {
            let unit = if data.done_steps == 1 { "step" } else { "steps" };
            out.push(format!("  \x1b[2mcancelled ({} {unit})\x1b[0m", data.done_steps));
        }
    } else {
        let mut wrapped: Vec<String> = Vec::new();
        for raw_line in strip_markdown_plain(data.summary).lines() {
            let trimmed = raw_line.trim_end();
            if trimmed.trim().is_empty() {
                continue;
            }
            let pieces = wrap_words(trimmed.trim_start(), full_w);
            if pieces.is_empty() {
                continue;
            }
            wrapped.extend(pieces);
        }

        let sum_col = if data.is_error {
            "\x1b[38;2;248;113;113m"
        } else {
            ""
        };
        let sum_end = if data.is_error { "\x1b[0m" } else { "" };
        if wrapped.is_empty() {
            out.push("  done".to_string());
        } else if wrapped.len() <= 12 {
            for line in wrapped {
                out.push(format!("  {sum_col}{line}{sum_end}"));
            }
        } else {
            for line in &wrapped[..11] {
                out.push(format!("  {sum_col}{line}{sum_end}"));
            }
            let rem = wrapped.len() - 11;
            out.push(format!("  \x1b[2m… (+{rem} more lines in log)\x1b[0m"));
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
        change_items.push(format!("ran {} ({tag})", fit_single_line(cmd, 42)));
    }

    let log_part = if data.log_path.is_empty() {
        String::new()
    } else {
        format!("log: {}", data.log_path)
    };

    if change_items.is_empty() {
        if log_part.is_empty() {
            out.push("  \x1b[2mno changes\x1b[0m".to_string());
        } else {
            let single = format!("no changes · {log_part}");
            if single.width() <= full_w {
                out.push(format!("  \x1b[2m{single}\x1b[0m"));
            } else {
                out.push("  \x1b[2mno changes\x1b[0m".to_string());
                out.push(format!("  \x1b[2m{log_part}\x1b[0m"));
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
            out.push(format!("  \x1b[2m{combined}\x1b[0m"));
        } else {
            let wrapped_changes = wrap_words(&joined, full_w.saturating_sub(9).max(20));
            for (i, line) in wrapped_changes.iter().take(3).enumerate() {
                if i == 0 {
                    out.push(format!("  \x1b[2mchanged:\x1b[0m {line}"));
                } else {
                    out.push(format!("           {line}"));
                }
            }
            if wrapped_changes.len() > 3 {
                out.push(format!(
                    "           \x1b[2m… (+{} more)\x1b[0m",
                    wrapped_changes.len() - 3
                ));
            }
            if !log_part.is_empty() {
                out.push(format!("  \x1b[2m{log_part}\x1b[0m"));
            }
        }
    }
    if !data.session_id.is_empty() {
        out.push(format!(
            "  \x1b[2msession:\x1b[0m {}  \x1b[2m(resume: kiko --session {})\x1b[0m",
            data.session_id, data.session_id
        ));
    }
    out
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
        scroll: usize,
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
    ConfirmDiff {
        path: String,
        description: String,
        impact: ImpactLevel,
        diff_lines: Vec<DiffLine>,
        added: usize,
        removed: usize,
        scroll: usize,
        selected: usize, // 0 = Apply, 1 = Edit, 2 = Skip
        editing: bool,
        edit_input: PromptLineState,
    },
    UpdatePrompt {
        from_version: String,
        to_version: String,
        selected: usize, // 0 = Update, 1 = Skip
        stage: UpdateUiStage,
    },
    FollowUp {
        summary: String,
        next_tip: Option<String>,
        is_error: bool,
        summary_scroll: Option<usize>,
        input: PromptLineState,
    },
    TextInput {
        title: String,
        prompt_label: String,
        input: PromptLineState,
        masked: bool,
        hint: String,
    },
    VoiceDictation {
        stage: VoiceUiStage,
    },
    KeyCapture {
        status: Option<String>,
    },
}

#[derive(Debug, Clone)]
pub enum UpdateUiStage {
    Prompt,
    Downloading { pct: u8, detail: String },
    Notice(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdatePromptOutcome {
    Updated(String),
    Skipped,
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
    last_term_size: (u16, u16),
    distro_tag: String,
    model_tag: String,
    agent_profile: AgentProfile,
    profile_tag: Option<String>,
    mode_tag: Option<String>,
    pipe_tag: Option<String>,
    session_title: Option<String>,
    scramble_title: bool,
    show_mascot: bool,
    theme: UiTheme,
    mascot_profile: MascotProfile,
    mood: MascotMood,
    swarm_board: Option<Arc<Mutex<SwarmBoard>>>,
    swarm_handle: Option<SwarmControlHandle>,
    swarm_ui: swarm_ui::SwarmViewState,
    status_banner: Option<String>,
    chat_turns: Vec<kiko_protocol::ChatTurnDto>,
    session_interrupted: bool,
    tick: usize,
    selection_age: usize,
    trace_age: usize,
    trace_scroll: Option<usize>,
    trace_max_scroll: usize,
    trace_body_h: usize,
    trace_cursor: usize,
    trace_detail_open: bool,
    trace_detail_scroll: usize,
    trace_detail_max_scroll: usize,
    diff_max_scroll: usize,
    scroll_glow: usize,
    followup_max_scroll: usize,
    anim_seed: usize,
    pub steps: Vec<StepEntry>,
    pub todos: Vec<TodoItem>,
    pub expanded_thinking: bool,
    voice_cfg: VoiceConfig,
    panel: ActivePanel,
    restored: bool,
}

fn restore_terminal_state() {
    if RAW_MODE_ACTIVE.load(Ordering::SeqCst) || ALT_SCREEN_ACTIVE.load(Ordering::SeqCst) {
        let mut stdout = io::stdout();
        if ALT_SCREEN_ACTIVE.swap(false, Ordering::SeqCst) {
            let _ = execute!(stdout, LeaveAlternateScreen);
        }
        let _ = execute!(stdout, DisableBracketedPaste, Show);
        let _ = stdout.flush();
        let _ = disable_raw_mode();
        RAW_MODE_ACTIVE.store(false, Ordering::SeqCst);
    }
}

fn ensure_panic_hook() {
    static HOOK_SET: AtomicBool = AtomicBool::new(false);
    if HOOK_SET
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
    {
        let prev = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            restore_terminal_state();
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
        theme: UiTheme,
        _anchor_origin_y: Option<u16>,
        query_text: Option<String>,
    ) -> UiResult<Self> {
        ensure_panic_hook();
        let mut ui = Self {
            terminal: None,
            height: 24,
            last_term_size: term_size().unwrap_or((80, 24)),
            distro_tag,
            model_tag,
            agent_profile: AgentProfile::Assistant,
            profile_tag: None,
            mode_tag: None,
            pipe_tag: None,
            session_title: query_text
                .filter(|q| !q.trim().is_empty())
                .map(|q| compact_fallback_title(&q, 28)),
            scramble_title: false,
            show_mascot,
            theme,
            mascot_profile: MascotProfile::Assistant,
            mood: MascotMood::Idle,
            swarm_board: None,
            swarm_handle: None,
            swarm_ui: swarm_ui::SwarmViewState::default(),
            status_banner: None,
            chat_turns: Vec::new(),
            session_interrupted: false,
            tick: 0,
            selection_age: 0,
            trace_age: 0,
            trace_scroll: None,
            trace_max_scroll: 0,
            trace_body_h: 8,
            trace_cursor: 0,
            trace_detail_open: false,
            trace_detail_scroll: 0,
            trace_detail_max_scroll: 0,
            diff_max_scroll: 0,
            scroll_glow: 0,
            followup_max_scroll: 0,
            anim_seed: initial_seed(),
            steps: Vec::new(),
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

    pub fn set_theme(&mut self, theme: UiTheme) {
        self.theme = theme;
        let _ = self.render();
    }

    pub fn set_profile_badge(&mut self, profile: AgentProfile, sub_mode: &str) {
        self.agent_profile = profile;
        self.profile_tag = Some(profile.display_name().to_string());
        self.mode_tag = Some(sub_mode.to_string());
        self.mascot_profile = match (profile, sub_mode) {
            (AgentProfile::Coder, "architect") => MascotProfile::CoderArchitect,
            (AgentProfile::Coder, _) => MascotProfile::CoderBuild,
            _ => MascotProfile::Assistant,
        };
    }

    pub fn set_status_banner(&mut self, msg: Option<String>) {
        self.status_banner = msg;
    }

    pub fn set_chat_history(&mut self, turns: Vec<kiko_protocol::ChatTurnDto>, interrupted: bool) {
        self.chat_turns = turns;
        self.session_interrupted = interrupted;
    }

    pub fn set_swarm_board(&mut self, board: Option<Arc<Mutex<SwarmBoard>>>) {
        let was_none = self.swarm_board.is_none();
        if let Some(ref b) = board {
            self.mascot_profile = MascotProfile::Swarm;
            if let Ok(g) = b.lock() {
                self.swarm_ui.note_post_count(g.posts.len());
                if was_none {
                    self.swarm_ui.open_view(g.posts.len());
                }
            }
        }
        self.swarm_board = board;
        let _ = self.render();
    }

    pub fn set_swarm_handle(&mut self, handle: Option<SwarmControlHandle>) {
        if let Some(ref h) = handle {
            let b = Arc::clone(&h.board);
            self.swarm_handle = Some(h.clone());
            self.set_swarm_board(Some(b));
        } else {
            self.swarm_handle = None;
            self.set_swarm_board(None);
        }
    }

    pub fn apply_swarm_post(&mut self, post: BoardPost) {
        if let Some(ref arc) = self.swarm_board {
            if let Ok(mut b) = arc.lock() {
                if !b.posts.iter().any(|p| p.id == post.id) {
                    b.posts.push(post);
                }
                self.swarm_ui.note_post_count(b.posts.len());
            }
        }
    }

    pub fn apply_swarm_member(&mut self, member: SwarmMember) {
        if let Some(ref arc) = self.swarm_board {
            if let Ok(mut b) = arc.lock() {
                if let Some(existing) = b.members.iter_mut().find(|m| m.name == member.name) {
                    *existing = member;
                } else {
                    b.members.push(member);
                }
            }
        }
    }

    pub fn apply_swarm_log(&mut self, entry: SwarmWorkerLogEntry) {
        if let Some(ref arc) = self.swarm_board {
            if let Ok(mut b) = arc.lock() {
                let list = b.worker_logs.entry(entry.worker.clone()).or_default();
                if !list.iter().any(|e| e.seq == entry.seq) {
                    list.push(entry);
                    if list.len() > 120 {
                        let drop_n = list.len() - 120;
                        list.drain(0..drop_n);
                    }
                }
            }
        }
    }

    pub fn flush_local_swarm_actions(&mut self) {
        if let Some(ref handle) = self.swarm_handle {
            for act in self.swarm_ui.take_actions() {
                match act {
                    swarm_ui::SwarmUiAction::PostMessage(msg) => {
                        handle.post_user_message(&msg);
                    }
                    swarm_ui::SwarmUiAction::KillWorker(name) => handle.kill_worker(&name),
                    swarm_ui::SwarmUiAction::NudgeWorker { name, message } => {
                        handle.nudge_worker(&name, &message);
                    }
                }
            }
        }
    }

    pub fn take_pending_swarm_actions(&mut self) -> Vec<swarm_ui::SwarmUiAction> {
        if self.swarm_handle.is_some() {
            self.flush_local_swarm_actions();
            Vec::new()
        } else {
            self.swarm_ui.take_actions()
        }
    }

    pub fn set_pipe_badge(&mut self, lines: Option<usize>) {
        self.pipe_tag = lines.map(|n| format!("pipe:{n}L"));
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

    pub fn set_todos(&mut self, _title: Option<String>, items: Vec<TodoItem>) {
        self.todos = items;
        let _ = self.render();
    }

    fn attach(&mut self) -> UiResult<()> {
        let (cols, rows) = term_size().unwrap_or((80, 24));
        self.height = rows;
        enable_raw_mode().map_err(|e| UiError::Io(e.to_string()))?;
        RAW_MODE_ACTIVE.store(true, Ordering::SeqCst);
        let mut stdout = io::stdout();
        let _ = execute!(stdout, EnterAlternateScreen, Hide, EnableBracketedPaste);
        ALT_SCREEN_ACTIVE.store(true, Ordering::SeqCst);
        let _ = stdout.flush();

        let backend = CrosstermBackend::new(io::stdout());
        let term = Terminal::new(backend).map_err(|e| {
            let mut out = io::stdout();
            let _ = execute!(out, LeaveAlternateScreen, DisableBracketedPaste, Show);
            let _ = disable_raw_mode();
            ALT_SCREEN_ACTIVE.store(false, Ordering::SeqCst);
            RAW_MODE_ACTIVE.store(false, Ordering::SeqCst);
            UiError::Io(e.to_string())
        })?;

        self.terminal = Some(term);
        self.last_term_size = (cols, rows);
        self.restored = false;
        self.render()?;
        Ok(())
    }

    fn handle_resize(&mut self, new_w: u16, new_h: u16) -> UiResult<()> {
        self.height = new_h;
        self.last_term_size = (new_w, new_h);
        if let Some(ref mut term) = self.terminal {
            let _ = term.autoresize();
            let _ = term.clear();
        }
        Ok(())
    }

    /// Leaves alternate screen and restores cursor/raw mode cleanly.
    pub fn cancel_and_restore(&mut self) {
        if self.restored {
            return;
        }
        let _ = self.terminal.take();
        restore_terminal_state();
        self.restored = true;
    }

    /// Prints a plain multiline session log after leaving the alternate screen.
    pub fn finish_session_log(&mut self, data: &ExitLogData<'_>) {
        self.cancel_and_restore();
        let (term_w, _) = term_size().unwrap_or((80, 24));
        let full_w = (term_w as usize).saturating_sub(4).max(36);
        for line in format_exit_log_lines(data, full_w) {
            println!("{line}");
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
            session_id: "",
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
            full_output: None,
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
        self.push_completed_step_with_output(kind, status, label, invocation, detail, None);
    }

    pub fn push_completed_step_with_output(
        &mut self,
        kind: StepKind,
        status: StepStatus,
        label: impl Into<String>,
        invocation: Option<String>,
        detail: Option<String>,
        full_output: Option<String>,
    ) {
        self.steps.push(StepEntry {
            kind,
            status,
            label: clean_step_label(&label.into()),
            detail,
            invocation,
            full_output,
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
        self.update_step_with_output(idx, status, label, detail, None);
    }

    pub fn update_step_with_output(
        &mut self,
        idx: usize,
        status: StepStatus,
        label: Option<String>,
        detail: Option<String>,
        full_output: Option<String>,
    ) {
        if let Some(step) = self.steps.get_mut(idx) {
            step.status = status;
            if let Some(l) = label {
                step.label = clean_step_label(&l);
            }
            step.detail = detail;
            if full_output.is_some() {
                step.full_output = full_output;
            }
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
            full_output: None,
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
        self.push_trace_with_output(kind, status, label, invocation, None);
    }

    pub fn push_trace_with_output(
        &mut self,
        kind: StepKind,
        status: StepStatus,
        label: impl Into<String>,
        invocation: Option<String>,
        full_output: Option<String>,
    ) {
        self.steps.push(StepEntry {
            kind,
            status,
            label: clean_step_label(&label.into()),
            detail: None,
            invocation,
            full_output,
            started_at: Instant::now(),
            elapsed_ms: None,
        });
        if self.expanded_thinking {
            let _ = self.render();
        }
    }

    fn toggle_trace(&mut self) {
        self.swarm_ui.close_view();
        self.expanded_thinking = !self.expanded_thinking;
        if self.expanded_thinking {
            self.trace_age = 0;
            self.trace_scroll = None;
            self.trace_detail_open = false;
            self.trace_detail_scroll = 0;
            self.trace_cursor = self.steps.len().saturating_sub(1);
        } else {
            self.trace_detail_open = false;
            self.trace_detail_scroll = 0;
        }
    }

    fn toggle_swarm_view(&mut self) {
        if let Some(ref arc) = self.swarm_board {
            self.expanded_thinking = false;
            if self.swarm_ui.open {
                self.swarm_ui.close_view();
            } else {
                let total = arc.lock().map(|b| b.posts.len()).unwrap_or(0);
                self.swarm_ui.open_view(total);
            }
        }
    }

    pub(crate) fn poll_trace_events(&mut self) -> UiResult<()> {
        while let Some(ev) = poll_event_immediate() {
            match ev {
                Event::Resize(w, h) => {
                    let _ = self.handle_resize(w, h);
                }
                Event::Key(key) => {
                    if key.kind == KeyEventKind::Release {
                        continue;
                    }
                    if is_ctrl(&key, 'c') {
                        if self.swarm_ui.open {
                            self.swarm_ui.close_view();
                            continue;
                        }
                        if self.trace_detail_open {
                            self.trace_detail_open = false;
                            self.trace_detail_scroll = 0;
                            continue;
                        }
                        if self.expanded_thinking {
                            self.expanded_thinking = false;
                            continue;
                        }
                        self.cancel_and_restore();
                        return Err(UiError::Cancelled);
                    }
                    if self.swarm_ui.open && self.swarm_ui.composer_focused {
                        let _ = swarm_ui::handle_swarm_key(&mut self.swarm_ui, &self.swarm_board, &key);
                        self.flush_local_swarm_actions();
                        continue;
                    }
                    if is_ctrl(&key, 'o') {
                        self.toggle_trace();
                    } else if is_ctrl(&key, 'b') && self.swarm_board.is_some() {
                        self.toggle_swarm_view();
                    } else if self.swarm_ui.open {
                        let _ = swarm_ui::handle_swarm_key(&mut self.swarm_ui, &self.swarm_board, &key);
                        self.flush_local_swarm_actions();
                    } else if self.expanded_thinking {
                        let _ = self.handle_trace_scroll_key(&key);
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub(crate) fn advance_tick(&mut self) {
        self.tick = self.tick.wrapping_add(1);
        self.scroll_glow = self.scroll_glow.saturating_sub(1);
        if self.expanded_thinking {
            self.trace_age = self.trace_age.saturating_add(1);
        }
    }

    fn handle_trace_scroll_key(&mut self, key: &KeyEvent) -> bool {
        if !self.expanded_thinking {
            return false;
        }
        if self.trace_detail_open {
            let max = self.trace_detail_max_scroll;
            let cur = self.trace_detail_scroll.min(max);
            match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    self.trace_detail_scroll = cur.saturating_sub(1);
                    self.scroll_glow = 14;
                    true
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    self.trace_detail_scroll = (cur + 1).min(max);
                    self.scroll_glow = 14;
                    true
                }
                KeyCode::PageUp => {
                    self.trace_detail_scroll = cur.saturating_sub(6);
                    self.scroll_glow = 14;
                    true
                }
                KeyCode::PageDown => {
                    self.trace_detail_scroll = (cur + 6).min(max);
                    self.scroll_glow = 14;
                    true
                }
                KeyCode::Home => {
                    self.trace_detail_scroll = 0;
                    self.scroll_glow = 14;
                    true
                }
                KeyCode::End => {
                    self.trace_detail_scroll = max;
                    self.scroll_glow = 14;
                    true
                }
                KeyCode::Esc | KeyCode::Backspace | KeyCode::Enter => {
                    self.trace_detail_open = false;
                    self.trace_detail_scroll = 0;
                    true
                }
                _ => false,
            }
        } else {
            let total = self.steps.len();
            if total == 0 {
                if key.code == KeyCode::Esc {
                    self.expanded_thinking = false;
                    return true;
                }
                return false;
            }
            let max = self.trace_max_scroll;
            let vis = self.trace_body_h.max(1);
            let cur_scroll = self.trace_scroll.unwrap_or(max).min(max);
            let ensure_cursor_visible = |cursor: usize, scroll: usize| -> Option<usize> {
                let next_s = if cursor < scroll {
                    cursor
                } else if cursor >= scroll + vis {
                    cursor + 1 - vis
                } else {
                    scroll
                };
                if max == 0 || next_s >= max {
                    None
                } else {
                    Some(next_s)
                }
            };
            self.trace_cursor = self.trace_cursor.min(total - 1);
            match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    self.trace_cursor = self.trace_cursor.saturating_sub(1);
                    self.trace_scroll = ensure_cursor_visible(self.trace_cursor, cur_scroll);
                    self.scroll_glow = 14;
                    self.trace_age = 0;
                    true
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    self.trace_cursor = (self.trace_cursor + 1).min(total - 1);
                    self.trace_scroll = ensure_cursor_visible(self.trace_cursor, cur_scroll);
                    self.scroll_glow = 14;
                    self.trace_age = 0;
                    true
                }
                KeyCode::PageUp => {
                    self.trace_cursor = self.trace_cursor.saturating_sub(5);
                    self.trace_scroll = ensure_cursor_visible(self.trace_cursor, cur_scroll);
                    self.scroll_glow = 14;
                    self.trace_age = 0;
                    true
                }
                KeyCode::PageDown => {
                    self.trace_cursor = (self.trace_cursor + 5).min(total - 1);
                    self.trace_scroll = ensure_cursor_visible(self.trace_cursor, cur_scroll);
                    self.scroll_glow = 14;
                    self.trace_age = 0;
                    true
                }
                KeyCode::Home => {
                    self.trace_cursor = 0;
                    self.trace_scroll = if max > 0 { Some(0) } else { None };
                    self.scroll_glow = 14;
                    self.trace_age = 0;
                    true
                }
                KeyCode::End => {
                    self.trace_cursor = total - 1;
                    self.trace_scroll = None;
                    self.scroll_glow = 14;
                    self.trace_age = 0;
                    true
                }
                KeyCode::Enter => {
                    self.trace_detail_open = true;
                    self.trace_detail_scroll = 0;
                    self.scroll_glow = 0;
                    true
                }
                KeyCode::Esc => {
                    self.expanded_thinking = false;
                    self.trace_detail_open = false;
                    true
                }
                _ => false,
            }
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
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        tokio::pin!(fut);

        let result = loop {
            tokio::select! {
                res = &mut fut => break res,
                _ = ticker.tick() => {
                    self.poll_trace_events()?;
                    self.advance_tick();
                    let _ = self.render();
                }
            }
        };

        // Prevent ultra-fast shell commands from flashing an active blue status for 1ms
        while started.elapsed() < min_visible {
            ticker.tick().await;
            self.poll_trace_events()?;
            self.advance_tick();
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
            scroll: 0,
            typing_custom: false,
            custom_input: PromptLineState::default(),
            allow_back,
        };
        self.render()?;

        loop {
            let Some(ev) = poll_event_wait(TICK_MS) else {
                self.tick = self.tick.wrapping_add(1);
                self.selection_age = self.selection_age.saturating_add(1);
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
                if self.swarm_ui.open {
                    self.swarm_ui.close_view();
                    let _ = self.render();
                    continue;
                }
                if self.trace_detail_open {
                    self.trace_detail_open = false;
                    let _ = self.render();
                    continue;
                }
                if self.expanded_thinking {
                    self.expanded_thinking = false;
                    let _ = self.render();
                    continue;
                }
                match &mut self.panel {
                    ActivePanel::Poll { typing_custom, custom_input, .. }
                        if *typing_custom && !custom_input.is_empty() =>
                    {
                        custom_input.clear();
                        let _ = self.render();
                        continue;
                    }
                    ActivePanel::Confirm { editing, edit_input, .. }
                    | ActivePanel::ConfirmDiff { editing, edit_input, .. }
                        if *editing && !edit_input.is_empty() =>
                    {
                        edit_input.clear();
                        let _ = self.render();
                        continue;
                    }
                    _ => {}
                }
                self.cancel_and_restore();
                return Err(UiError::Cancelled);
            }
            if is_ctrl(&key, 'o') {
                self.toggle_trace();
                let _ = self.render();
                continue;
            }
            if is_ctrl(&key, 'b') && self.swarm_board.is_some() {
                self.toggle_swarm_view();
                let _ = self.render();
                continue;
            }
            if self.swarm_ui.open {
                let _ = swarm_ui::handle_swarm_key(&mut self.swarm_ui, &self.swarm_board, &key);
                self.flush_local_swarm_actions();
                let _ = self.render();
                continue;
            }
            if self.expanded_thinking && self.handle_trace_scroll_key(&key) {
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
                scroll,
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
                            *scroll = 0;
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
                        *scroll = 0;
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
                if let ActivePanel::ModelPicker(state) = &mut self.panel {
                    if !state.query.is_empty() {
                        state.query.clear();
                        state.apply_filter(true);
                        let _ = self.render();
                        continue;
                    }
                }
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
                        "Add your model · display name".to_string(),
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
                        "Add your model · API model ID".to_string(),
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
                if self.swarm_ui.open {
                    self.swarm_ui.close_view();
                    let _ = self.render();
                    continue;
                }
                if self.trace_detail_open {
                    self.trace_detail_open = false;
                    let _ = self.render();
                    continue;
                }
                if self.expanded_thinking {
                    self.expanded_thinking = false;
                    let _ = self.render();
                    continue;
                }
                match &mut self.panel {
                    ActivePanel::Poll { typing_custom, custom_input, .. }
                        if *typing_custom && !custom_input.is_empty() =>
                    {
                        custom_input.clear();
                        let _ = self.render();
                        continue;
                    }
                    ActivePanel::Confirm { editing, edit_input, .. }
                    | ActivePanel::ConfirmDiff { editing, edit_input, .. }
                        if *editing && !edit_input.is_empty() =>
                    {
                        edit_input.clear();
                        let _ = self.render();
                        continue;
                    }
                    _ => {}
                }
                self.cancel_and_restore();
                return Err(UiError::Cancelled);
            }
            if is_ctrl(&key, 'o') {
                self.toggle_trace();
                let _ = self.render();
                continue;
            }
            if is_ctrl(&key, 'b') && self.swarm_board.is_some() {
                self.toggle_swarm_view();
                let _ = self.render();
                continue;
            }
            if self.swarm_ui.open {
                let _ = swarm_ui::handle_swarm_key(&mut self.swarm_ui, &self.swarm_board, &key);
                self.flush_local_swarm_actions();
                let _ = self.render();
                continue;
            }
            if self.expanded_thinking && self.handle_trace_scroll_key(&key) {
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

    /// Colored diff confirmation panel for `edit_file` tool calls.
    #[allow(clippy::too_many_arguments)]
    pub async fn confirm_diff(
        &mut self,
        path: String,
        description: String,
        impact: ImpactLevel,
        diff_lines: Vec<DiffLine>,
        added: usize,
        removed: usize,
    ) -> UiResult<ConfirmAction> {
        self.mood = MascotMood::Confirm;
        self.selection_age = 0;
        let default_sel = if impact.is_high_risk() { 2 } else { 0 };
        self.panel = ActivePanel::ConfirmDiff {
            path: path.clone(),
            description: clean_step_label(&description),
            impact,
            diff_lines,
            added,
            removed,
            scroll: 0,
            selected: default_sel,
            editing: false,
            edit_input: PromptLineState::default(),
        };
        self.render()?;

        loop {
            let Some(ev) = poll_event_wait(TICK_MS) else {
                self.tick = self.tick.wrapping_add(1);
                self.selection_age = self.selection_age.saturating_add(1);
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
                        if let ActivePanel::ConfirmDiff {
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
                if self.swarm_ui.open {
                    self.swarm_ui.close_view();
                    let _ = self.render();
                    continue;
                }
                if self.trace_detail_open {
                    self.trace_detail_open = false;
                    let _ = self.render();
                    continue;
                }
                if self.expanded_thinking {
                    self.expanded_thinking = false;
                    let _ = self.render();
                    continue;
                }
                match &mut self.panel {
                    ActivePanel::Poll { typing_custom, custom_input, .. }
                        if *typing_custom && !custom_input.is_empty() =>
                    {
                        custom_input.clear();
                        let _ = self.render();
                        continue;
                    }
                    ActivePanel::Confirm { editing, edit_input, .. }
                    | ActivePanel::ConfirmDiff { editing, edit_input, .. }
                        if *editing && !edit_input.is_empty() =>
                    {
                        edit_input.clear();
                        let _ = self.render();
                        continue;
                    }
                    _ => {}
                }
                self.cancel_and_restore();
                return Err(UiError::Cancelled);
            }
            if is_ctrl(&key, 'o') {
                self.toggle_trace();
                let _ = self.render();
                continue;
            }
            if is_ctrl(&key, 'b') && self.swarm_board.is_some() {
                self.toggle_swarm_view();
                let _ = self.render();
                continue;
            }
            if self.swarm_ui.open {
                let _ = swarm_ui::handle_swarm_key(&mut self.swarm_ui, &self.swarm_board, &key);
                self.flush_local_swarm_actions();
                let _ = self.render();
                continue;
            }
            if self.expanded_thinking && self.handle_trace_scroll_key(&key) {
                let _ = self.render();
                continue;
            }

            let mut result: Option<ConfirmAction> = None;
            let mut trigger_voice = false;
            let mut did_scroll = false;
            let max_s = self.diff_max_scroll;
            let v_hotkey = self.voice_cfg.hotkey.clone();
            if let ActivePanel::ConfirmDiff {
                scroll,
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
                        KeyCode::Up | KeyCode::Char('k') => {
                            *scroll = scroll.saturating_sub(1).min(max_s);
                            if max_s > 0 {
                                did_scroll = true;
                            }
                        }
                        KeyCode::Down | KeyCode::Char('j') => {
                            *scroll = scroll.saturating_add(1).min(max_s);
                            if max_s > 0 {
                                did_scroll = true;
                            }
                        }
                        KeyCode::Esc => result = Some(ConfirmAction::Skip),
                        KeyCode::Enter => match *selected {
                            0 => result = Some(ConfirmAction::Run(path.clone())),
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
            if did_scroll {
                self.scroll_glow = 14;
            }
            if trigger_voice {
                if let Some(txt) = self.run_voice_dictation_overlay().await? {
                    if let ActivePanel::ConfirmDiff { edit_input, .. } = &mut self.panel {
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

    /// Startup update notification banner (`Update` / `Skip`) with live download progress.
    pub async fn ask_update_prompt(
        &mut self,
        release: ReleaseInfo,
    ) -> UiResult<UpdatePromptOutcome> {
        let from_v = env!("CARGO_PKG_VERSION").to_string();
        let to_v = release.version.clone();
        self.mood = MascotMood::Asking;
        self.panel = ActivePanel::UpdatePrompt {
            from_version: from_v.clone(),
            to_version: to_v.clone(),
            selected: 0,
            stage: UpdateUiStage::Prompt,
        };
        self.render()?;

        let start_download = loop {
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
            if is_ctrl(&key, 'c') || key.code == KeyCode::Esc {
                self.panel = ActivePanel::None;
                return Ok(UpdatePromptOutcome::Skipped);
            }
            if let ActivePanel::UpdatePrompt { selected, .. } = &mut self.panel {
                match key.code {
                    KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::Char('h') | KeyCode::Char('l') => {
                        *selected = 1 - *selected;
                    }
                    KeyCode::Enter => {
                        break *selected == 0;
                    }
                    _ => {}
                }
            }
            self.render()?;
        };

        if !start_download {
            self.panel = ActivePanel::None;
            return Ok(UpdatePromptOutcome::Skipped);
        }

        let progress = Arc::new(UpdateProgress::default());
        let p_clone = Arc::clone(&progress);
        let rel_clone = release.clone();
        let task = tokio::spawn(async move { download_and_apply_update(&rel_clone, p_clone).await });
        self.mood = MascotMood::Working;

        loop {
            let (dl, tot, pct) = progress.snapshot();
            let dl_mb = dl as f64 / (1024.0 * 1024.0);
            let tot_mb = tot as f64 / (1024.0 * 1024.0);
            let detail = if tot > 0 {
                format!("{dl_mb:.1}/{tot_mb:.1} MB")
            } else {
                format!("{dl_mb:.1} MB")
            };
            self.panel = ActivePanel::UpdatePrompt {
                from_version: from_v.clone(),
                to_version: to_v.clone(),
                selected: 0,
                stage: UpdateUiStage::Downloading { pct, detail },
            };
            self.render()?;

            if task.is_finished() {
                match task.await {
                    Ok(Ok(msg)) => {
                        self.panel = ActivePanel::None;
                        return Ok(UpdatePromptOutcome::Updated(msg));
                    }
                    Ok(Err(e)) => {
                        self.mood = MascotMood::Error;
                        self.panel = ActivePanel::UpdatePrompt {
                            from_version: from_v.clone(),
                            to_version: to_v.clone(),
                            selected: 0,
                            stage: UpdateUiStage::Notice(format!("update failed: {e}")),
                        };
                        self.render()?;
                        let until = Instant::now() + Duration::from_secs(3);
                        while Instant::now() < until {
                            if poll_event_wait(TICK_MS).is_some() {
                                break;
                            }
                            self.tick = self.tick.wrapping_add(1);
                            let _ = self.render();
                        }
                        self.panel = ActivePanel::None;
                        return Ok(UpdatePromptOutcome::Skipped);
                    }
                    Err(_) => {
                        self.panel = ActivePanel::None;
                        return Ok(UpdatePromptOutcome::Skipped);
                    }
                }
            }

            while let Some(ev) = poll_event_immediate() {
                if let Event::Key(key) = ev {
                    if key.kind == KeyEventKind::Release {
                        continue;
                    }
                    if is_ctrl(&key, 'c') || key.code == KeyCode::Esc {
                        task.abort();
                        self.panel = ActivePanel::None;
                        return Ok(UpdatePromptOutcome::Skipped);
                    }
                }
            }
            self.tick = self.tick.wrapping_add(1);
            tokio::time::sleep(Duration::from_millis(TICK_MS)).await;
        }
    }

    /// Shows the finished answer inside the same rounded frame with a unified `» anything else?` input.
    /// Returns `Ok(Some(prompt))` for a follow-up turn, or `Ok(None)` when the user exits (`Ctrl+C`, `Esc`, or empty `Enter`).
    pub async fn ask_followup(
        &mut self,
        summary: String,
        next_tip: Option<String>,
        is_error: bool,
        prefill: Option<&str>,
    ) -> UiResult<Option<String>> {
        self.mood = if is_error {
            MascotMood::Error
        } else if self.session_interrupted {
            MascotMood::Idle
        } else {
            MascotMood::Success
        };
        self.panel = ActivePanel::FollowUp {
            summary,
            next_tip,
            is_error,
            summary_scroll: None,
            input: PromptLineState::new(prefill),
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
                // Smart Ctrl+C: close overlay -> clear non-empty input -> exit cleanly.
                if self.swarm_ui.open {
                    self.swarm_ui.close_view();
                    let _ = self.render();
                    continue;
                }
                if self.trace_detail_open {
                    self.trace_detail_open = false;
                    let _ = self.render();
                    continue;
                }
                if self.expanded_thinking {
                    self.expanded_thinking = false;
                    let _ = self.render();
                    continue;
                }
                if let ActivePanel::FollowUp { input, .. } = &mut self.panel {
                    if !input.is_empty() {
                        input.clear();
                        let _ = self.render();
                        continue;
                    }
                }
                self.panel = ActivePanel::None;
                return Ok(None);
            }
            if is_ctrl(&key, 'o') {
                self.toggle_trace();
                let _ = self.render();
                continue;
            }
            if is_ctrl(&key, 'b') && self.swarm_board.is_some() {
                self.toggle_swarm_view();
                let _ = self.render();
                continue;
            }
            if self.swarm_ui.open {
                let _ = swarm_ui::handle_swarm_key(&mut self.swarm_ui, &self.swarm_board, &key);
                self.flush_local_swarm_actions();
                let _ = self.render();
                continue;
            }
            if self.expanded_thinking && self.handle_trace_scroll_key(&key) {
                let _ = self.render();
                continue;
            }

            let mut done: Option<Option<String>> = None;
            let mut trigger_voice = false;
            let mut did_scroll = false;
            let max_scroll = self.followup_max_scroll;
            let is_interrupted = self.session_interrupted;
            let v_hotkey = self.voice_cfg.hotkey.clone();
            if let ActivePanel::FollowUp {
                summary_scroll,
                input,
                ..
            } = &mut self.panel
            {
                if is_interrupted && is_ctrl(&key, 'r') {
                    done = Some(Some("continue".to_string()));
                } else if matches_hotkey(&v_hotkey, &key) {
                    trigger_voice = true;
                } else {
                    match key.code {
                        KeyCode::Up => {
                            let cur = summary_scroll.unwrap_or(max_scroll).min(max_scroll);
                            let next = cur.saturating_sub(1);
                            *summary_scroll = Some(next);
                            if next != cur || max_scroll > 0 {
                                did_scroll = true;
                            }
                        }
                        KeyCode::Down => {
                            let cur = summary_scroll.unwrap_or(max_scroll).min(max_scroll);
                            let next = cur.saturating_add(1).min(max_scroll);
                            *summary_scroll = if next >= max_scroll { None } else { Some(next) };
                            if next != cur || max_scroll > 0 {
                                did_scroll = true;
                            }
                        }
                        KeyCode::PageUp => {
                            let cur = summary_scroll.unwrap_or(max_scroll).min(max_scroll);
                            let next = cur.saturating_sub(4);
                            *summary_scroll = Some(next);
                            if next != cur || max_scroll > 0 {
                                did_scroll = true;
                            }
                        }
                        KeyCode::PageDown => {
                            let cur = summary_scroll.unwrap_or(max_scroll).min(max_scroll);
                            let next = cur.saturating_add(4).min(max_scroll);
                            *summary_scroll = if next >= max_scroll { None } else { Some(next) };
                            if next != cur || max_scroll > 0 {
                                did_scroll = true;
                            }
                        }
                        KeyCode::Home if input.is_empty() => {
                            *summary_scroll = Some(0);
                            if max_scroll > 0 {
                                did_scroll = true;
                            }
                        }
                        KeyCode::End if input.is_empty() => {
                            *summary_scroll = None;
                            if max_scroll > 0 {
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
                if let ActivePanel::TextInput { input, .. } = &mut self.panel {
                    if !input.is_empty() {
                        input.clear();
                        let _ = self.render();
                        continue;
                    }
                }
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
        let progress = DownloadProgress::new("voice model");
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

            while let Some(ev) = poll_event_wait(0) {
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
            tokio::time::sleep(Duration::from_millis(TICK_MS)).await;
        }
    }

    async fn show_voice_notice(&mut self, msg: String) -> UiResult<()> {
        self.mood = MascotMood::Error;
        self.panel = ActivePanel::VoiceDictation {
            stage: VoiceUiStage::Notice(msg),
        };
        self.render()?;
        let until = Instant::now() + Duration::from_millis(3500);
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
                    if key.code == KeyCode::Esc || matches_hotkey(&v_hotkey, &key) {
                        if let Some(r) = active_rec.take() {
                            r.cancel();
                        }
                        self.panel = saved_panel;
                        self.mood = saved_mood;
                        self.render()?;
                        return Ok(None);
                    }
                    if key.code == KeyCode::Enter {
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

        let eng = active_engine_path();
        let mdl = crate::voice::model_path(model_size);
        let lang = self.voice_cfg.language.clone();
        let task = tokio::spawn(async move {
            transcribe_wav(eng.as_deref(), &mdl, &wav_path, &lang).await
        });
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

            while let Some(ev) = poll_event_wait(0) {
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
            tokio::time::sleep(Duration::from_millis(TICK_MS)).await;
        }
    }

    pub fn run_native_command(&mut self, cmd: &str) -> UiResult<i32> {
        let _ = self.terminal.take();
        let mut stdout = io::stdout();
        if ALT_SCREEN_ACTIVE.swap(false, Ordering::SeqCst) {
            let _ = execute!(stdout, LeaveAlternateScreen);
        }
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
        let mut draw_state = self.snapshot_draw_state();
        let Some(term) = &mut self.terminal else {
            let _ = write!(io::stdout(), "\x1b[?2026l");
            return Ok(());
        };
        let mut metrics = DrawMetrics::default();
        term.draw(|frame| {
            metrics = draw_kiko_frame(frame, &mut draw_state);
        })
        .map_err(|e| {
            let _ = write!(io::stdout(), "\x1b[?2026l");
            let _ = io::stdout().flush();
            UiError::Io(e.to_string())
        })?;
        let _ = write!(io::stdout(), "\x1b[?2026l");
        let _ = io::stdout().flush();

        self.swarm_ui.board_max_scroll = draw_state.swarm_ui.board_max_scroll;
        self.swarm_ui.agent_log_max_scroll = draw_state.swarm_ui.agent_log_max_scroll;
        self.swarm_ui.overview_max_scroll = draw_state.swarm_ui.overview_max_scroll;
        self.apply_draw_metrics(metrics, draw_state.poll_scroll_out);
        Ok(())
    }

    fn snapshot_draw_state(&self) -> DrawState {
        let poll_scroll_in = match &self.panel {
            ActivePanel::Poll { scroll, .. } => *scroll,
            _ => 0,
        };
        DrawState {
            distro: self.distro_tag.clone(),
            model: self.model_tag.clone(),
            agent_profile: self.agent_profile,
            profile_tag: self.profile_tag.clone(),
            mode_tag: self.mode_tag.clone(),
            pipe_tag: self.pipe_tag.clone(),
            session_title: self.session_title.clone(),
            scramble_title: self.scramble_title,
            show_mascot: self.show_mascot,
            theme: self.theme,
            mascot_profile: self.mascot_profile,
            mood: self.mood,
            swarm_snapshot: self.swarm_board.as_ref().and_then(|b| b.lock().ok().map(|g| g.clone())),
            swarm_ui: swarm_ui::SwarmViewState {
                open: self.swarm_ui.open,
                tab: self.swarm_ui.tab,
                selected_worker: self.swarm_ui.selected_worker,
                board_scroll: self.swarm_ui.board_scroll,
                board_max_scroll: self.swarm_ui.board_max_scroll,
                agent_log_scroll: self.swarm_ui.agent_log_scroll,
                agent_log_max_scroll: self.swarm_ui.agent_log_max_scroll,
                overview_scroll: self.swarm_ui.overview_scroll,
                overview_max_scroll: self.swarm_ui.overview_max_scroll,
                unread: self.swarm_ui.unread,
                last_seen_posts: self.swarm_ui.last_seen_posts,
                composer_focused: self.swarm_ui.composer_focused,
                input: self.swarm_ui.input.clone(),
                confirm_kill: self.swarm_ui.confirm_kill.clone(),
                pending_actions: Vec::new(),
            },
            status_banner: self.status_banner.clone(),
            chat_turns: self.chat_turns.clone(),
            session_interrupted: self.session_interrupted,
            tick: self.tick,
            sel_age: self.selection_age,
            trace_age: self.trace_age,
            trace_scroll: self.trace_scroll,
            trace_cursor: self.trace_cursor,
            trace_detail_open: self.trace_detail_open,
            trace_detail_scroll: self.trace_detail_scroll,
            scroll_glow: self.scroll_glow,
            seed: self.anim_seed,
            steps: self.steps.clone(),
            todos: self.todos.clone(),
            expanded: self.expanded_thinking,
            voice_badge: hotkey_badge(&self.voice_cfg.hotkey),
            panel: self.panel.clone(),
            poll_scroll_out: poll_scroll_in,
        }
    }

    fn apply_draw_metrics(&mut self, metrics: DrawMetrics, poll_scroll_out: usize) {
        self.followup_max_scroll = metrics.followup_max_scroll;
        self.trace_max_scroll = metrics.trace_max_scroll;
        self.trace_body_h = metrics.trace_body_h.max(1);
        self.trace_detail_max_scroll = metrics.trace_detail_max_scroll;
        self.diff_max_scroll = metrics.diff_max_scroll;
        if !self.steps.is_empty() {
            self.trace_cursor = self.trace_cursor.min(self.steps.len() - 1);
        } else {
            self.trace_cursor = 0;
        }
        if let ActivePanel::Poll { scroll, .. } = &mut self.panel {
            *scroll = poll_scroll_out;
        }
    }
}

#[derive(Default)]
struct DrawMetrics {
    followup_max_scroll: usize,
    trace_max_scroll: usize,
    trace_body_h: usize,
    trace_detail_max_scroll: usize,
    diff_max_scroll: usize,
}

struct DrawState {
    distro: String,
    model: String,
    agent_profile: AgentProfile,
    profile_tag: Option<String>,
    mode_tag: Option<String>,
    pipe_tag: Option<String>,
    session_title: Option<String>,
    scramble_title: bool,
    show_mascot: bool,
    theme: UiTheme,
    mascot_profile: MascotProfile,
    mood: MascotMood,
    swarm_snapshot: Option<SwarmBoard>,
    swarm_ui: swarm_ui::SwarmViewState,
    status_banner: Option<String>,
    chat_turns: Vec<kiko_protocol::ChatTurnDto>,
    session_interrupted: bool,
    tick: usize,
    sel_age: usize,
    trace_age: usize,
    trace_scroll: Option<usize>,
    trace_cursor: usize,
    trace_detail_open: bool,
    trace_detail_scroll: usize,
    scroll_glow: usize,
    seed: usize,
    steps: Vec<StepEntry>,
    todos: Vec<TodoItem>,
    expanded: bool,
    voice_badge: String,
    panel: ActivePanel,
    poll_scroll_out: usize,
}

fn draw_kiko_frame(frame: &mut ratatui::Frame, state: &mut DrawState) -> DrawMetrics {
    set_active_theme(state.theme);
    let mut metrics = DrawMetrics::default();
    let distro = &state.distro;
    let model = &state.model;
    let mode_tag = &state.mode_tag;
    let pipe_tag = &state.pipe_tag;
    let session_title = &state.session_title;
    let scramble_title = state.scramble_title;
    let show_mascot = state.show_mascot;
    let theme = state.theme;
    let mood = state.mood;
    let tick = state.tick;
    let sel_age = state.sel_age;
    let trace_age = state.trace_age;
    let trace_scroll = state.trace_scroll;
    let trace_cursor = state.trace_cursor;
    let trace_detail_open = state.trace_detail_open;
    let trace_detail_scroll = state.trace_detail_scroll;
    let scroll_glow = state.scroll_glow;
    let seed = state.seed;
    let steps = &state.steps;
    let todos = &state.todos;
    let expanded = state.expanded;
    let voice_badge = &state.voice_badge;
    let panel = &state.panel;
    let mut captured_max_scroll: usize = 0;
    let mut captured_trace_max_scroll: usize = 0;
    let captured_trace_body_h: usize;
    let mut captured_trace_detail_max_scroll: usize = 0;
    let mut captured_diff_max_scroll: usize = 0;
    let mut updated_poll_scroll: usize = state.poll_scroll_out;
    {
            let full = frame.area();

            if full.width < 34 || full.height < 9 {
                let line1 = fit_single_line("terminal too small", full.width as usize);
                let line2 = fit_single_line(
                    &format!("{}x{} · min 34x9", full.width, full.height),
                    full.width as usize,
                );
                let y1 = full.y + full.height.saturating_sub(2) / 2;
                let y2 = (y1 + 1).min(full.y + full.height.saturating_sub(1));
                let r1 = Rect::new(full.x, y1, full.width, 1);
                frame.render_widget(
                    Paragraph::new(Line::from(Span::styled(
                        line1,
                        Style::default().fg(pal().amber).add_modifier(Modifier::BOLD),
                    )))
                    .alignment(ratatui::layout::Alignment::Center),
                    r1,
                );
                if y2 != y1 {
                    let r2 = Rect::new(full.x, y2, full.width, 1);
                    frame.render_widget(
                        Paragraph::new(Line::from(Span::styled(line2, Style::default().fg(pal().text_muted))))
                            .alignment(ratatui::layout::Alignment::Center),
                        r2,
                    );
                }
                return DrawMetrics::default();
            }

            // Full-screen rounded frame stretched across full terminal width and height.
            let card_w = full.width;
            let card_rect = full;

            let outer_block = Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .style(Style::default().bg(pal().bg))
                .border_style(Style::default().fg(pal().border).bg(pal().bg));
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

            let show_todos = !todos.is_empty()
                && !expanded
                && !matches!(
                    panel,
                    ActivePanel::FollowUp { .. }
                        | ActivePanel::ModelPicker(_)
                        | ActivePanel::TextInput { .. }
                        | ActivePanel::VoiceDictation { .. }
                        | ActivePanel::KeyCapture { .. }
                        | ActivePanel::ConfirmDiff { .. }
                        | ActivePanel::UpdatePrompt { .. }
                );

            // Top header row, hairline divider, middle body+mascot row, optional todo bar, hairline divider, footer.
            // Keep middle height monotonically non-decreasing by only enabling extra spacer/divider rows at inner.height >= 14.
            let (header_chunk, header_div_chunk, middle_chunk, todo_chunk, footer_div_chunk, footer_chunk) =
                if show_todos && inner.height >= 14 {
                    let rows = Layout::default()
                        .direction(Direction::Vertical)
                        .constraints([
                            Constraint::Length(1),
                            Constraint::Length(1),
                            Constraint::Min(3),
                            Constraint::Length(1),
                            Constraint::Length(1),
                            Constraint::Length(1),
                            Constraint::Length(1),
                        ])
                        .split(inner);
                    (rows[0], Some(rows[1]), rows[2], Some(rows[4]), Some(rows[5]), rows[6])
                } else if show_todos {
                    let rows = Layout::default()
                        .direction(Direction::Vertical)
                        .constraints([
                            Constraint::Length(1),
                            Constraint::Length(1),
                            Constraint::Min(3),
                            Constraint::Length(1),
                            Constraint::Length(1),
                        ])
                        .split(inner);
                    (rows[0], Some(rows[1]), rows[2], Some(rows[3]), None, rows[4])
                } else if inner.height <= 7 {
                    let rows = Layout::default()
                        .direction(Direction::Vertical)
                        .constraints([
                            Constraint::Length(1),
                            Constraint::Length(1),
                            Constraint::Min(3),
                            Constraint::Length(1),
                            Constraint::Length(1),
                        ])
                        .split(inner);
                    (rows[0], Some(rows[1]), rows[2], None, Some(rows[3]), rows[4])
                } else {
                    let rows = Layout::default()
                        .direction(Direction::Vertical)
                        .constraints([
                            Constraint::Length(1),
                            Constraint::Length(1),
                            Constraint::Min(4),
                            Constraint::Length(1),
                            Constraint::Length(1),
                        ])
                        .split(inner);
                    (rows[0], Some(rows[1]), rows[2], None, Some(rows[3]), rows[4])
                };

            let div_style = Style::default().fg(pal().divider).bg(pal().bg);
            if let Some(d) = header_div_chunk {
                let rule = "─".repeat(d.width as usize);
                frame.render_widget(Paragraph::new(Line::from(Span::styled(rule, div_style))), d);
            }
            if let Some(d) = footer_div_chunk {
                let rule = "─".repeat(d.width as usize);
                frame.render_widget(Paragraph::new(Line::from(Span::styled(rule, div_style))), d);
            }

            let mascot_profile = state.mascot_profile;
            let hide_buddy = !show_mascot
                || state.swarm_ui.open
                || (expanded && trace_detail_open)
                || (matches!(panel, ActivePanel::ConfirmDiff { .. }) && card_w < 68);
            let mascot_tier = if hide_buddy {
                None
            } else if card_w >= WIDE_MASCOT_TERMINAL_WIDTH && middle_chunk.height >= MASCOT_WIDE_HEIGHT {
                Some(MascotTier::Large)
            } else if card_w >= MIN_MASCOT_TERMINAL_WIDTH && middle_chunk.height >= MASCOT_HEIGHT {
                Some(MascotTier::Medium)
            } else if card_w >= SMALL_MASCOT_TERMINAL_WIDTH && middle_chunk.height >= MASCOT_SMALL_HEIGHT {
                Some(MascotTier::Small)
            } else {
                None
            };
            let has_side_buddy = mascot_tier.is_some();
            let show_inline_buddy = !hide_buddy && !has_side_buddy;

            let ((br, bg, bb), (er, eg, eb), (fr, fg, fb)) = theme.palette();
            let theme_body = Color::Rgb(br, bg, bb);
            let theme_eye = Color::Rgb(er, eg, eb);
            let theme_feet = Color::Rgb(fr, fg, fb);
            let header_w = header_chunk.width as usize;
            let mut h_spans = vec![
                Span::styled(
                    " kiko ",
                    Style::default()
                        .fg(pal().ink_dark)
                        .bg(theme_body)
                        .add_modifier(Modifier::BOLD),
                ),
            ];
            let mut h_used = 6usize;

            // Priority order: kiko > profile > mode > pipe > swarm > distro > title > model
            if let Some(ref ptag) = state.profile_tag {
                let p_txt = format!(" {ptag} ");
                let (pfg, pbg) = if ptag == "coder" {
                    (pal().ink_dark, theme_eye)
                } else {
                    (pal().ink_dark, theme_body)
                };
                if header_w >= h_used + p_txt.width() + 2 {
                    h_spans.push(Span::raw(" "));
                    h_spans.push(Span::styled(
                        p_txt.clone(),
                        Style::default().fg(pfg).bg(pbg).add_modifier(Modifier::BOLD),
                    ));
                    h_used += 1 + p_txt.width();
                }
            }
            if let Some(ref mtag) = mode_tag {
                let m_txt = format!(" {mtag} ");
                let (mfg, mbg) = match mtag.as_str() {
                    "auto" | "build" => (theme_eye, pal().surface_keycap),
                    "fast" => (pal().secondary, tint_bg(pal().secondary)),
                    "deep" | "architect" => (theme_feet, pal().surface_keycap),
                    "persistent" | "persist" => (pal().amber, tint_bg(pal().amber)),
                    _ => (pal().text_muted, pal().surface_keycap),
                };
                if header_w >= h_used + m_txt.width() + 2 {
                    h_spans.push(Span::raw(" "));
                    h_spans.push(Span::styled(
                        m_txt.clone(),
                        Style::default().fg(mfg).bg(mbg).add_modifier(Modifier::BOLD),
                    ));
                    h_used += 1 + m_txt.width();
                }
            }
            if let Some(ref ptag) = pipe_tag {
                let p_txt = format!(" {ptag} ");
                if header_w >= h_used + p_txt.width() + 10 {
                    h_spans.push(Span::raw(" "));
                    h_spans.push(Span::styled(
                        p_txt.clone(),
                        Style::default()
                            .fg(pal().secondary)
                            .bg(tint_bg(pal().secondary))
                            .add_modifier(Modifier::BOLD),
                    ));
                    h_used += 1 + p_txt.width();
                }
            }
            if let Some(ref sb) = state.swarm_snapshot {
                let active_n = sb.members.iter().filter(|m| m.state != crate::swarm::WorkerState::Killed).count();
                let s_txt = if state.swarm_ui.unread > 0 {
                    format!(" swarm:{active_n} +{} ", state.swarm_ui.unread)
                } else {
                    format!(" swarm:{active_n} ")
                };
                if header_w >= h_used + s_txt.width() + 8 {
                    h_spans.push(Span::raw(" "));
                    h_spans.push(Span::styled(
                        s_txt.clone(),
                        Style::default()
                            .fg(pal().accent_soft)
                            .bg(tint_bg(pal().accent))
                            .add_modifier(Modifier::BOLD),
                    ));
                    h_used += 1 + s_txt.width();
                }
            }
            let d_txt = format!(" {distro} ");
            if header_w >= h_used + d_txt.width() + 18 {
                h_spans.push(Span::raw(" "));
                h_spans.push(Span::styled(
                    d_txt.clone(),
                    Style::default()
                        .fg(pal().ink_dark)
                        .bg(pal().secondary)
                        .add_modifier(Modifier::BOLD),
                ));
                h_used += 1 + d_txt.width();
            }

            if show_inline_buddy {
                let face_spans = render_inline_face_spans(mood, mascot_profile, theme, tick, seed);
                let face_w: usize = face_spans.iter().map(|s| s.content.width()).sum();
                if header_w >= h_used + 1 + face_w {
                    h_spans.push(Span::raw(" "));
                    h_spans.extend(face_spans);
                    h_used += 1 + face_w;
                }
                let rem = header_w.saturating_sub(h_used + 1);
                if rem >= 4 {
                    h_spans.push(Span::raw(" "));
                    h_spans.extend(render_shimmer_spans_themed(mood, theme, tick, seed, rem));
                }
            } else {
                let short_model = model.rsplit('/').next().unwrap_or(&model);
                let dup_model = short_model.is_empty()
                    || session_title
                        .as_deref()
                        .is_some_and(|t| t.eq_ignore_ascii_case(short_model));
                let pill_inner_w = if header_w >= 96 { 24 } else { MODEL_PILL_INNER_W };
                let pill_total_w = pill_inner_w + 2;
                let show_model = !dup_model && header_w >= h_used + pill_total_w + 8;
                let right_reserve = if show_model { pill_total_w + 3 } else { 0 };

                if let Some(t) = &session_title {
                    let t_avail = header_w.saturating_sub(h_used + right_reserve + 3);
                    if t_avail >= 4 {
                        let t_shown = render_scrolling_header_text(t, t_avail, tick);
                        let t_w = t_shown.width();
                        h_spans.push(Span::styled(" › ", Style::default().fg(pal().accent).add_modifier(Modifier::BOLD)));
                        h_spans.push(Span::styled(t_shown, Style::default().fg(pal().text_muted)));
                        h_used += 3 + t_w;
                    }
                } else if scramble_title {
                    let t_avail = header_w.saturating_sub(h_used + right_reserve + 3);
                    if t_avail >= 6 {
                        let sw = t_avail.min(12);
                        h_spans.push(Span::styled(" › ", Style::default().fg(pal().accent).add_modifier(Modifier::BOLD)));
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
                        pill_inner_w,
                        tick,
                    ));
                }
            }
            frame.render_widget(Paragraph::new(Line::from(h_spans)), header_chunk);

            let (body_chunk, gutter_area, mascot_area) = if let Some(tier) = mascot_tier {
                let stage_w = tier.stage_width();
                let body_min = match tier {
                    MascotTier::Large => 40,
                    MascotTier::Medium => 30,
                    MascotTier::Small => 24,
                };
                let cols = Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([
                        Constraint::Min(body_min),
                        Constraint::Length(1),
                        Constraint::Length(stage_w),
                    ])
                    .split(middle_chunk);
                (cols[0], Some(cols[1]), Some(cols[2]))
            } else {
                (middle_chunk, None, None)
            };
            let mut active_scrollbar: Option<(usize, usize, usize, usize, bool)> = None;

            let left_w = body_chunk.width as usize;
            let body_h = body_chunk.height as usize;
            captured_trace_body_h = body_h;
            let footer_w = footer_chunk.width as usize;
            let mut lines: Vec<Line<'static>> = Vec::with_capacity(body_h);
            let panel_is_interactive = matches!(
                panel,
                ActivePanel::Poll { .. }
                    | ActivePanel::ModelPicker(_)
                    | ActivePanel::Confirm { .. }
                    | ActivePanel::ConfirmDiff { .. }
                    | ActivePanel::UpdatePrompt { .. }
                    | ActivePanel::FollowUp { .. }
                    | ActivePanel::TextInput { .. }
                    | ActivePanel::VoiceDictation { .. }
                    | ActivePanel::KeyCapture { .. }
            );
            let spinner = SPINNER_FRAMES[(tick / 2) % SPINNER_FRAMES.len()];

            let has_trace = !steps.is_empty();
            let swarm_open_active = state.swarm_ui.open && state.swarm_snapshot.is_some();
            let footer_line = if swarm_open_active {
                let sb = state.swarm_snapshot.as_ref().unwrap();
                let caps = swarm_ui::render_swarm_view(frame, middle_chunk, sb, &mut state.swarm_ui, tick);
                render_keycap_footer(&caps, footer_w)
            } else if expanded && trace_detail_open && !steps.is_empty() {
                let sel_idx = trace_cursor.min(steps.len() - 1);
                let step = &steps[sel_idx];
                let detail_lines = build_trace_detail_lines(step, &todos, left_w.saturating_sub(2).max(16));
                let overflow = detail_lines.len() > body_h;
                let max_scroll = detail_lines.len().saturating_sub(body_h);
                captured_trace_detail_max_scroll = max_scroll;
                let start = trace_detail_scroll.min(max_scroll);
                let end = (start + body_h).min(detail_lines.len());
                for dl in &detail_lines[start..end] {
                    lines.push(dl.clone());
                }
                if overflow {
                    active_scrollbar = Some((body_h, detail_lines.len(), body_h, start, false));
                    render_keycap_footer(
                        &[("↑↓", "scroll"), ("esc", "list"), ("ctrl+c", "exit")],
                        footer_w,
                    )
                } else {
                    render_keycap_footer(
                        &[("esc", "list"), ("ctrl+c", "exit")],
                        footer_w,
                    )
                }
            } else if expanded {
                let max_scroll = steps.len().saturating_sub(body_h);
                captured_trace_max_scroll = max_scroll;
                let sel_idx = trace_cursor.min(steps.len().saturating_sub(1));
                let start = trace_scroll.unwrap_or(max_scroll).min(max_scroll);
                let end = (start + body_h).min(steps.len());
                let trace_w = left_w
                    .saturating_sub(1 + usize::from(gutter_area.is_none()))
                    .max(10);
                for (i, step) in steps[start..end].iter().enumerate() {
                    let abs_idx = start + i;
                    lines.push(render_expanded_trace_row(
                        step,
                        trace_w,
                        step_spinner_glyph(step.kind, tick),
                        trace_age,
                        abs_idx == sel_idx,
                    ));
                }
                if steps.len() > body_h {
                    active_scrollbar = Some((body_h, steps.len(), body_h, start, false));
                }
                render_keycap_footer(
                    &[("↑↓", "pick"), ("enter", "detail"), ("esc", "close")],
                    footer_w,
                )
            } else if !panel_is_interactive {
                let visible: Vec<&StepEntry> = steps
                    .iter()
                    .filter(|s| s.visible_in_compact())
                    .collect();
                let show_coder_chat = state.agent_profile == AgentProfile::Coder && !state.chat_turns.is_empty();
                if show_coder_chat {
                    // Distinct Coder Chat Workspace: keep prior turns + active user prompt visible while thinking.
                    let wrap_w = left_w.saturating_sub(3 + usize::from(gutter_area.is_none())).max(10);
                    let mut chat_lines: Vec<Line<'static>> = Vec::new();
                    for (t_idx, turn) in state.chat_turns.iter().enumerate() {
                        let is_last_pending = t_idx + 1 == state.chat_turns.len() && turn.assistant_summary.is_none();
                        let u_wrap = wrap_words(&turn.user_text, wrap_w.saturating_sub(8).max(8));
                        for (ui_idx, ul) in u_wrap.iter().take(if is_last_pending { 3 } else { 2 }).enumerate() {
                            let prefix = if ui_idx == 0 { "▌ you › " } else { "▌       " };
                            chat_lines.push(pad_card_line(
                                vec![
                                    Span::styled(prefix, Style::default().fg(pal().accent).bg(pal().surface_card)),
                                    Span::styled(ul.clone(), Style::default().fg(pal().text_bright).bg(pal().surface_card)),
                                ],
                                left_w,
                                pal().surface_card,
                            ));
                        }
                        if let Some(ref ans) = turn.assistant_summary {
                            let status_line = if turn.worked_secs > 0 || turn.steps_count > 0 {
                                format!("✓ worked for {}s · {} steps", turn.worked_secs, turn.steps_count)
                            } else {
                                "✓ replied".to_string()
                            };
                            chat_lines.push(Line::from(Span::styled(status_line, Style::default().fg(pal().text_dim))));
                            let a_plain = strip_markdown_plain(ans);
                            for al in wrap_words(&a_plain, wrap_w).into_iter().take(4) {
                                chat_lines.push(Line::from(vec![
                                    Span::raw("  "),
                                    Span::styled(al, Style::default().fg(pal().text_muted)),
                                ]));
                            }
                        } else if turn.interrupted {
                            chat_lines.push(Line::from(Span::styled(
                                format!("⏸ interrupted after {}s · {} steps", turn.worked_secs, turn.steps_count),
                                Style::default().fg(pal().amber),
                            )));
                        }
                        chat_lines.push(Line::default());
                    }
                    let live_cap = if visible.is_empty() { 0 } else { (body_h / 3).clamp(1, 5).min(visible.len()) };
                    let chat_budget = body_h.saturating_sub(live_cap + usize::from(live_cap > 0));
                    let c_start = chat_lines.len().saturating_sub(chat_budget);
                    for cl in &chat_lines[c_start..] {
                        lines.push(cl.clone());
                    }
                    if live_cap > 0 && lines.len() < body_h {
                        let sep_w = left_w.saturating_sub(1);
                        lines.push(Line::from(Span::styled(
                            "─".repeat(sep_w),
                            Style::default().fg(pal().divider),
                        )));
                        let v_start = visible.len().saturating_sub(live_cap);
                        let v_slice = &visible[v_start..];
                        let last_i = v_slice.len().saturating_sub(1);
                        for (i, step) in v_slice.iter().enumerate() {
                            if lines.len() >= body_h {
                                break;
                            }
                            lines.push(render_compact_step_row(
                                step,
                                left_w,
                                step_spinner_glyph(step.kind, tick),
                                tick,
                                i == last_i,
                                false,
                            ));
                        }
                    }
                } else {
                    let start = visible.len().saturating_sub(body_h);
                    let visible_slice = &visible[start..];
                    let last_idx = visible_slice.len().saturating_sub(1);
                    for (i, step) in visible_slice.iter().enumerate() {
                        lines.push(render_compact_step_row(
                            step,
                            left_w,
                            step_spinner_glyph(step.kind, tick),
                            tick,
                            i == last_idx,
                            false,
                        ));
                    }
                }
                let mut caps = Vec::new();
                if has_trace {
                    caps.push(("ctrl+o", "trace"));
                }
                if state.swarm_snapshot.is_some() {
                    caps.push(("ctrl+b", "swarm"));
                }
                caps.push(("ctrl+c", "cancel"));
                render_keycap_footer(&caps, footer_w)
            } else {
                match &panel {
                    ActivePanel::None => unreachable!(),
                    ActivePanel::Poll {
                    questions,
                    current,
                    selected,
                    scroll,
                    typing_custom,
                    custom_input,
                    allow_back,
                    ..
                } => {
                    let cur_q = &questions[*current];
                    let q_total = questions.len();
                    let opts_needed = cur_q.options.len() + usize::from(cur_q.allow_custom);
                    if let Some(ref banner) = state.status_banner {
                        if lines.len() + 2 < body_h {
                            lines.push(Line::from(vec![
                                Span::styled(" i ", Style::default().fg(pal().ink_dark).bg(pal().secondary).add_modifier(Modifier::BOLD)),
                                Span::raw(" "),
                                Span::styled(
                                    fit_single_line(banner, left_w.saturating_sub(5)),
                                    Style::default().fg(pal().text_bright),
                                ),
                            ]));
                        }
                    }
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
                                        .fg(pal().ink_dark)
                                        .bg(pal().accent)
                                        .add_modifier(Modifier::BOLD),
                                ),
                                Span::raw(" "),
                                Span::styled(
                                    first_line,
                                    Style::default()
                                        .fg(pal().text_bright)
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
                                    q_spans.push(Span::styled(d, Style::default().fg(pal().accent_soft)));
                                    q_spans.push(Span::raw(" "));
                                }
                                q_spans.push(Span::styled(
                                    cp,
                                    Style::default()
                                        .fg(pal().accent_soft)
                                        .bg(pal().surface_keycap)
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
                                            .fg(pal().text_bright)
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
                                        .fg(pal().text_bright)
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
                                        .fg(pal().text_bright)
                                        .add_modifier(Modifier::BOLD),
                                )));
                            }
                        }
                    }

                    // Clean blank breathing row between question and option rows (never glued together)
                    if lines.len() < body_h && body_h >= lines.len() + opts_needed.min(4) + 1 {
                        lines.push(Line::default());
                    }

                    let avail_rows = body_h.saturating_sub(lines.len()).max(1);
                    let total_items = opts_needed;
                    let max_scroll = total_items.saturating_sub(avail_rows);
                    let mut p_scroll = (*scroll).min(max_scroll);
                    if total_items > 0 {
                        let sel_clamped = (*selected).min(total_items - 1);
                        if sel_clamped < p_scroll {
                            p_scroll = sel_clamped;
                        } else if sel_clamped >= p_scroll + avail_rows {
                            p_scroll = sel_clamped + 1 - avail_rows;
                        }
                    }
                    updated_poll_scroll = p_scroll;
                    let end_item = (p_scroll + avail_rows).min(total_items);
                    let item_w = left_w.saturating_sub(
                        if total_items > avail_rows && gutter_area.is_none() { 2 } else { 0 },
                    );

                    for idx in p_scroll..end_item {
                        if lines.len() >= body_h {
                            break;
                        }
                        if idx < cur_q.options.len() {
                            let opt = &cur_q.options[idx];
                            let is_sel = idx == *selected && !*typing_custom;
                            lines.push(render_option_card(
                                &opt.label,
                                opt.hint.as_deref(),
                                is_sel,
                                item_w,
                                sel_age,
                            ));
                        } else if cur_q.allow_custom {
                            let is_custom = *selected == cur_q.options.len();
                            if *typing_custom {
                                lines.push(render_scrolling_input_row(
                                    custom_input,
                                    "» ",
                                    pal().accent,
                                    "type your answer...",
                                    item_w,
                                    tick,
                                    pal().surface_active,
                                ));
                            } else {
                                lines.push(render_option_card("Other...", None, is_custom, item_w, sel_age));
                            }
                        }
                    }

                    if total_items > avail_rows {
                        active_scrollbar = Some((body_h, total_items, avail_rows, p_scroll, false));
                    }

                    let ok_lbl = if *current + 1 < q_total { "next" } else { "ok" };
                    if *typing_custom {
                        render_keycap_footer(
                            &[("enter", ok_lbl), (voice_badge.as_str(), "voice"), ("esc", "back"), ("ctrl+c", "exit")],
                            footer_w,
                        )
                    } else {
                        let mut caps = vec![("↑↓", "pick"), ("enter", ok_lbl)];
                        if *current > 0 || *allow_back {
                            caps.push(("esc", "back"));
                        }
                        if has_trace {
                            caps.push(("ctrl+o", "trace"));
                        }
                        if state.swarm_snapshot.is_some() {
                            caps.push(("ctrl+b", "swarm"));
                        }
                        caps.push(("ctrl+c", "exit"));
                        render_keycap_footer(&caps, footer_w)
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
                                Span::styled(cursor_glyph, Style::default().fg(pal().accent)),
                                Span::styled(ph, Style::default().fg(pal().text_dim)),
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
                                        .fg(pal().text_bright)
                                        .add_modifier(Modifier::BOLD),
                                ),
                                Span::styled(cursor_glyph, Style::default().fg(pal().accent)),
                            ],
                            qw + 1,
                        )
                    };

                    let mut s_spans = vec![
                        Span::styled(
                            " / ",
                            Style::default()
                                .fg(pal().ink_dark)
                                .bg(pal().secondary)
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
                        Style::default().fg(pal().text_muted).bg(pal().surface_keycap),
                    ));
                    lines.push(Line::from(s_spans));

                    let vis_rows = body_h.saturating_sub(lines.len()).max(1);
                    let mut st = state.clone();
                    st.ensure_visible(vis_rows);
                    let end = (st.scroll + vis_rows).min(st.total_rows());

                    for row_idx in st.scroll..end {
                        let is_sel = row_idx == st.cursor;
                        if row_idx == 0 {
                            let bg = if is_sel { pal().surface_active } else { Color::Reset };
                            let rail = if is_sel {
                                Span::styled("▌ ", Style::default().fg(pal().accent).bg(bg))
                            } else {
                                Span::raw("  ")
                            };
                            let lbl_style = Style::default()
                                .fg(if is_sel { pal().accent_soft } else { pal().accent })
                                .bg(bg)
                                .add_modifier(Modifier::BOLD);
                            let hint_style = Style::default()
                                .fg(if is_sel { pal().text_muted } else { pal().text_dim })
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
                                    pal().text_dim,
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
                        &[("↑↓", "move"), ("type", "filter"), ("enter", "ok"), ("esc", "back")],
                        footer_w,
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
                        pal().amber
                    } else {
                        match *selected {
                            0 => pal().green,
                            1 => pal().amber,
                            _ => pal().red,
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
                                        .fg(pal().amber)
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
                                        .fg(pal().red)
                                        .bg(tint_bg(pal().red))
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
                                        .fg(pal().text_bright)
                                        .add_modifier(Modifier::BOLD),
                                )],
                                left_w.saturating_sub(used),
                                sel_age,
                                Color::Reset,
                                pal().text_dim,
                            ));
                        }
                        lines.push(Line::from(h_spans));
                    }

                    // Calm gray command preview line
                    if lines.len() < body_h {
                        let cmd_style = Style::default().fg(pal().text_muted).bg(pal().surface_card);
                        let mut c_spans = vec![
                            Span::styled("▌ ", Style::default().fg(action_col).bg(pal().surface_card)),
                            Span::styled("$ ", Style::default().fg(pal().text_dim).bg(pal().surface_card)),
                        ];
                        c_spans.extend(marquee_styled_spans(
                            &[(command.as_str(), cmd_style)],
                            left_w.saturating_sub(4),
                            sel_age,
                            pal().surface_card,
                            pal().text_dim,
                        ));
                        lines.push(pad_card_line(c_spans, left_w, pal().surface_card));
                    }

                    // Clean breathing row between command preview and controls (no horizontal rule)
                    if lines.len() < body_h {
                        lines.push(Line::default());
                    }

                    if *editing {
                        if lines.len() < body_h {
                            lines.push(render_scrolling_input_row(
                                edit_input,
                                "» ",
                                pal().amber,
                                "tell kiko what to change (tab: raw cmd)...",
                                left_w,
                                tick,
                                pal().surface_active,
                            ));
                        }
                        render_keycap_footer(
                            &[("enter", "send"), (voice_badge.as_str(), "voice"), ("tab", "cmd"), ("esc", "back"), ("ctrl+c", "exit")],
                            footer_w,
                        )
                    } else {
                        if lines.len() < body_h {
                            let labels = ["Run", "Edit", "Skip"];
                            let mut spans = Vec::new();
                            for (i, label) in labels.iter().enumerate() {
                                let active = i == *selected;
                                let style = if active {
                                    let bg = match i {
                                        0 => pal().green,
                                        1 => pal().amber,
                                        _ => pal().red,
                                    };
                                    Style::default()
                                        .fg(pal().ink_dark)
                                        .bg(bg)
                                        .add_modifier(Modifier::BOLD)
                                } else {
                                    Style::default().fg(pal().text_muted).bg(pal().surface_keycap)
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
                                    pal().red
                                } else {
                                    pal().amber
                                };
                                lines.push(Line::from(Span::styled(
                                    fit_single_line(&format!("· {w}"), left_w),
                                    Style::default().fg(w_col),
                                )));
                            }
                        }

                        let mut caps = vec![("←→", "pick"), ("enter", "ok")];
                        if has_trace {
                            caps.push(("ctrl+o", "trace"));
                        }
                        if state.swarm_snapshot.is_some() {
                            caps.push(("ctrl+b", "swarm"));
                        }
                        caps.push(("ctrl+c", "exit"));
                        render_keycap_footer(&caps, footer_w)
                    }
                }
                ActivePanel::ConfirmDiff {
                    path,
                    description,
                    impact,
                    diff_lines,
                    added,
                    removed,
                    scroll,
                    selected,
                    editing,
                    edit_input,
                } => {
                    let action_col = if *editing {
                        pal().amber
                    } else {
                        match *selected {
                            0 => pal().green,
                            1 => pal().amber,
                            _ => pal().red,
                        }
                    };
                    if lines.len() < body_h {
                        let mut h_spans = vec![Span::styled(
                            "Confirm",
                            Style::default().fg(action_col).add_modifier(Modifier::BOLD),
                        )];
                        let mut used = 7usize;
                        match impact {
                            ImpactLevel::Hardware => {
                                h_spans.push(Span::raw(" "));
                                h_spans.push(Span::styled(
                                    " hw ",
                                    Style::default()
                                        .fg(pal().amber)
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
                                        .fg(pal().red)
                                        .bg(tint_bg(pal().red))
                                        .add_modifier(Modifier::BOLD),
                                ));
                                used += 9;
                            }
                            ImpactLevel::Normal => {}
                        }
                        let stat = format!(" +{added} -{removed} ");
                        h_spans.push(Span::raw("  "));
                        used += 2;
                        let p_avail = left_w.saturating_sub(used + stat.width() + 3);
                        let p_fit = fit_single_line(path, p_avail.max(8));
                        let p_w = p_fit.width();
                        h_spans.push(Span::styled(
                            p_fit,
                            Style::default().fg(pal().text_bright).add_modifier(Modifier::BOLD),
                        ));
                        let gap = left_w.saturating_sub(used + p_w + stat.width() + 1);
                        if gap >= 1 {
                            h_spans.push(Span::raw(" ".repeat(gap)));
                        }
                        h_spans.push(Span::styled(
                            stat,
                            Style::default().fg(pal().text_muted).bg(pal().surface_keycap),
                        ));
                        lines.push(Line::from(h_spans));
                    }
                    if !description.is_empty() && lines.len() < body_h {
                        lines.push(Line::from(Span::styled(
                            fit_single_line(description, left_w),
                            Style::default().fg(pal().text_muted),
                        )));
                    }

                    // Reserve 2 rows at bottom (blank spacer + buttons/edit input) so buttons stay visible even on tiny terminals.
                    let reserve = 2usize;
                    let diff_budget = body_h.saturating_sub(lines.len() + reserve).max(1);
                    let max_s = diff_lines.len().saturating_sub(diff_budget);
                    captured_diff_max_scroll = max_s;
                    let start = (*scroll).min(max_s);
                    let end = (start + diff_budget).min(diff_lines.len());
                    let diff_w = left_w.saturating_sub(
                        if diff_lines.len() > diff_budget && gutter_area.is_none() { 2 } else { 0 },
                    );
                    for dl in &diff_lines[start..end] {
                        lines.push(render_diff_line(dl, diff_w));
                    }
                    if diff_lines.len() > diff_budget {
                        active_scrollbar = Some((body_h, diff_lines.len(), diff_budget, start, false));
                    }
                    if lines.len() < body_h {
                        lines.push(Line::default());
                    }

                    if *editing {
                        if lines.len() < body_h {
                            lines.push(render_scrolling_input_row(
                                edit_input,
                                "» ",
                                pal().amber,
                                "tell kiko how to adjust the edit...",
                                left_w,
                                tick,
                                pal().surface_active,
                            ));
                        }
                        render_keycap_footer(
                            &[("enter", "send"), (voice_badge.as_str(), "voice"), ("esc", "back"), ("ctrl+c", "exit")],
                            footer_w,
                        )
                    } else {
                        if lines.len() < body_h {
                            let labels = ["Apply", "Edit", "Skip"];
                            let mut spans = Vec::new();
                            for (i, label) in labels.iter().enumerate() {
                                let active = i == *selected;
                                let style = if active {
                                    let bg = match i {
                                        0 => pal().green,
                                        1 => pal().amber,
                                        _ => pal().red,
                                    };
                                    Style::default().fg(pal().ink_dark).bg(bg).add_modifier(Modifier::BOLD)
                                } else {
                                    Style::default().fg(pal().text_muted).bg(pal().surface_keycap)
                                };
                                spans.push(Span::styled(format!(" {label} "), style));
                                if i < 2 {
                                    spans.push(Span::raw("  "));
                                }
                            }
                            lines.push(Line::from(spans));
                        }
                        let mut caps = vec![("←→", "pick"), ("enter", "ok")];
                        if max_s > 0 {
                            caps.push(("↑↓", "scroll"));
                        }
                        if has_trace {
                            caps.push(("ctrl+o", "trace"));
                        }
                        caps.push(("ctrl+c", "exit"));
                        render_keycap_footer(&caps, footer_w)
                    }
                }
                ActivePanel::UpdatePrompt {
                    from_version,
                    to_version,
                    selected,
                    stage,
                } => {
                    lines.push(Line::from(vec![
                        Span::styled(
                            " update ",
                            Style::default()
                                .fg(pal().ink_dark)
                                .bg(pal().accent)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::raw(" "),
                        Span::styled(
                            format!("v{from_version} → v{to_version}"),
                            Style::default().fg(pal().text_bright).add_modifier(Modifier::BOLD),
                        ),
                    ]));
                    if lines.len() < body_h {
                        lines.push(Line::default());
                    }
                    match stage {
                        UpdateUiStage::Prompt => {
                            if lines.len() < body_h {
                                lines.push(Line::from(Span::styled(
                                    "A new kiko release is available on GitHub.",
                                    Style::default().fg(pal().text_main),
                                )));
                            }
                            if lines.len() < body_h {
                                lines.push(Line::default());
                            }
                            if lines.len() < body_h {
                                let labels = ["Update", "Skip"];
                                let mut spans = Vec::new();
                                for (i, lbl) in labels.iter().enumerate() {
                                    let active = i == *selected;
                                    let style = if active {
                                        let bg = if i == 0 { pal().green } else { pal().text_muted };
                                        Style::default().fg(pal().ink_dark).bg(bg).add_modifier(Modifier::BOLD)
                                    } else {
                                        Style::default().fg(pal().text_muted).bg(pal().surface_keycap)
                                    };
                                    spans.push(Span::styled(format!(" {lbl} "), style));
                                    if i == 0 {
                                        spans.push(Span::raw("  "));
                                    }
                                }
                                lines.push(Line::from(spans));
                            }
                            if lines.len() < body_h {
                                lines.push(Line::default());
                            }
                            if lines.len() < body_h {
                                lines.push(Line::from(Span::styled(
                                    "Disable anytime in kiko settings → Auto-update",
                                    Style::default().fg(pal().text_dim),
                                )));
                            }
                            render_keycap_footer(&[("←→", "pick"), ("enter", "ok"), ("esc", "skip")], footer_w)
                        }
                        UpdateUiStage::Downloading { pct, detail } => {
                            let pct = (*pct).min(100);
                            let filled = (pct as usize * 18) / 100;
                            let bar = format!("{}{}", "█".repeat(filled), "░".repeat(18usize.saturating_sub(filled)));
                            if lines.len() < body_h {
                                lines.push(Line::from(vec![
                                    Span::styled(bar, Style::default().fg(pal().accent)),
                                    Span::styled(format!("  {pct}%  {detail}"), Style::default().fg(pal().text_muted)),
                                ]));
                            }
                            render_keycap_footer(&[("esc", "skip")], footer_w)
                        }
                        UpdateUiStage::Notice(msg) => {
                            if lines.len() < body_h {
                                lines.push(Line::from(Span::styled(
                                    fit_single_line(msg, left_w),
                                    Style::default().fg(pal().red),
                                )));
                            }
                            render_keycap_footer(&[("enter", "continue")], footer_w)
                        }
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
                        let err_bg = tint_bg(pal().red);
                        let badge_bg = pal().surface_active;
                        let badge_txt = format!(" {badge} ");
                        let head_wrap = wrap_words(&headline, left_w.saturating_sub(4).max(10));
                        let mut first_spans = vec![
                            Span::styled("▌ ", Style::default().fg(pal().red).bg(err_bg)),
                            Span::styled(
                                badge_txt,
                                Style::default()
                                    .fg(pal().red)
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
                                        Span::styled("▌ ", Style::default().fg(pal().red).bg(err_bg)),
                                        Span::styled(
                                            hline.clone(),
                                            Style::default().fg(pal().text_bright).bg(err_bg),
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
                                Style::default().fg(pal().text_bright).bg(err_bg),
                            ));
                            lines.push(pad_card_line(first_spans, left_w, err_bg));
                        }
                        if let Some(h) = hint {
                            if lines.len() < max_summary_rows {
                                lines.push(pad_card_line(
                                    vec![
                                        Span::styled("▌ ", Style::default().fg(pal().red).bg(err_bg)),
                                        Span::styled(
                                            fit_single_line(&h, left_w.saturating_sub(2)),
                                            Style::default().fg(pal().text_muted).bg(err_bg),
                                        ),
                                    ],
                                    left_w,
                                    err_bg,
                                ));
                            }
                        }
                        "try again or ask something else..."
                    } else {
                        let mut all_lines: Vec<Line<'static>> = Vec::new();
                        let wrap_w = left_w.saturating_sub(3 + usize::from(gutter_area.is_none())).max(10);
                        // Show prior completed/interrupted turns cleanly separated from the active reply.
                        let prior_count = state.chat_turns.len().saturating_sub(usize::from(!summary.trim().is_empty()));
                        for turn in state.chat_turns.iter().take(prior_count) {
                            let u_wrap = wrap_words(&turn.user_text, wrap_w.saturating_sub(8).max(8));
                            for (ui_idx, ul) in u_wrap.iter().take(3).enumerate() {
                                let prefix = if ui_idx == 0 { "▌ you › " } else { "▌       " };
                                all_lines.push(Line::from(vec![
                                    Span::styled(prefix, Style::default().fg(pal().accent).bg(pal().surface_card)),
                                    Span::styled(ul.clone(), Style::default().fg(pal().text_bright).bg(pal().surface_card)),
                                ]));
                            }
                            if let Some(ref ans) = turn.assistant_summary {
                                let status_line = if turn.worked_secs > 0 || turn.steps_count > 0 {
                                    format!("✓ worked for {}s · {} steps", turn.worked_secs, turn.steps_count)
                                } else {
                                    "✓ replied".to_string()
                                };
                                all_lines.push(Line::from(Span::styled(status_line, Style::default().fg(pal().text_dim))));
                                let a_plain = strip_markdown_plain(ans);
                                for al in wrap_words(&a_plain, wrap_w).into_iter().take(6) {
                                    all_lines.push(Line::from(vec![
                                        Span::raw("  "),
                                        Span::styled(al, Style::default().fg(pal().text_muted)),
                                    ]));
                                }
                            } else if turn.interrupted {
                                all_lines.push(Line::from(Span::styled(
                                    format!("⏸ interrupted after {}s · {} steps", turn.worked_secs, turn.steps_count),
                                    Style::default().fg(pal().amber),
                                )));
                            }
                            all_lines.push(Line::default());
                        }
                        if !summary.trim().is_empty() {
                            let plain_sum = strip_markdown_plain(summary);
                            let wrapped = wrap_words(&plain_sum, wrap_w);
                            if let Some(last_t) = state.chat_turns.last() {
                                if !last_t.user_text.trim().is_empty() {
                                    let uw = wrap_words(&last_t.user_text, wrap_w.saturating_sub(8).max(8));
                                    if let Some(first_u) = uw.first() {
                                        all_lines.push(pad_card_line(
                                            vec![
                                                Span::styled("▌ you › ", Style::default().fg(pal().accent).bg(pal().surface_card)),
                                                Span::styled(first_u.clone(), Style::default().fg(pal().text_bright).bg(pal().surface_card)),
                                            ],
                                            left_w,
                                            pal().surface_card,
                                        ));
                                    }
                                    if last_t.worked_secs > 0 || last_t.steps_count > 0 {
                                        let st_lbl = if last_t.interrupted {
                                            format!("⏸ interrupted after {}s · {} steps", last_t.worked_secs, last_t.steps_count)
                                        } else {
                                            format!("✓ worked for {}s · {} steps", last_t.worked_secs, last_t.steps_count)
                                        };
                                        all_lines.push(Line::from(Span::styled(
                                            st_lbl,
                                            Style::default().fg(if last_t.interrupted { pal().amber } else { pal().text_dim }),
                                        )));
                                    }
                                }
                            }
                            for (offset, wline) in wrapped.iter().enumerate() {
                                if offset == 0 {
                                    all_lines.push(Line::from(vec![
                                        Span::styled("✓ ", Style::default().fg(pal().green)),
                                        Span::styled(wline.clone(), Style::default().fg(pal().text_bright)),
                                    ]));
                                } else {
                                    all_lines.push(Line::from(vec![
                                        Span::raw("  "),
                                        Span::styled(wline.clone(), Style::default().fg(pal().text_main)),
                                    ]));
                                }
                            }
                        }
                        let show_tip = next_tip
                            .as_deref()
                            .filter(|t| !t.trim().is_empty())
                            .filter(|_| all_lines.len() < max_summary_rows);
                        let reserve = usize::from(show_tip.is_some()) + usize::from(state.session_interrupted);
                        let take_n = max_summary_rows.saturating_sub(reserve).max(1);
                        let overflow = all_lines.len() > take_n;
                        let max_scroll = all_lines.len().saturating_sub(take_n);
                        captured_max_scroll = max_scroll;
                        let start = summary_scroll.unwrap_or(max_scroll).min(max_scroll);
                        let end = (start + take_n).min(all_lines.len());
                        is_scrollable = overflow;

                        for l in &all_lines[start..end] {
                            lines.push(l.clone());
                        }
                        if overflow {
                            active_scrollbar = Some((take_n, all_lines.len(), take_n, start, false));
                        }
                        if let Some(tip) = show_tip {
                            let clean_tip = tip.trim().replace('`', "");
                            lines.push(Line::from(Span::styled(
                                fit_single_line(&format!("  › {clean_tip}"), left_w),
                                Style::default().fg(pal().secondary),
                            )));
                        }
                        if state.session_interrupted {
                            lines.push(Line::from(vec![
                                Span::styled(
                                    " ▸ Continue ",
                                    Style::default()
                                        .fg(pal().ink_dark)
                                        .bg(pal().amber)
                                        .add_modifier(Modifier::BOLD),
                                ),
                                Span::styled(
                                    "  interrupted · press ctrl+r to resume",
                                    Style::default().fg(pal().amber),
                                ),
                            ]));
                        }
                        "ask anything..."
                    };

                    // Pin breathing space + unified follow-up input cleanly to bottom of body (no horizontal rule)
                    while lines.len() + 2 < body_h {
                        lines.push(render_ambient_star_row(lines.len(), left_w, tick, seed, mood));
                    }
                    if lines.len() + 1 < body_h {
                        lines.push(Line::default());
                    }
                    if lines.len() < body_h {
                        lines.push(render_scrolling_input_row(
                            input,
                            "» ",
                            if *is_error { pal().red } else { pal().accent },
                            ph,
                            left_w,
                            tick,
                            pal().surface_card,
                        ));
                    }

                    let mut caps = Vec::new();
                    if input.is_empty() {
                        caps.push(("enter", "done"));
                    } else {
                        caps.push(("enter", "send"));
                    }
                    if is_scrollable {
                        caps.push(("↑↓", "scroll"));
                    }
                    caps.push((voice_badge.as_str(), "voice"));
                    if has_trace {
                        caps.push(("ctrl+o", if expanded { "hide" } else { "trace" }));
                    }
                    caps.push(("ctrl+c", "exit"));
                    render_keycap_footer(&caps, footer_w)
                }
                ActivePanel::TextInput {
                    title,
                    prompt_label,
                    input,
                    masked,
                    hint,
                } => {
                    if lines.len() < body_h {
                        lines.push(Line::from(Span::styled(
                            fit_single_line(title, left_w),
                            Style::default()
                                .fg(pal().text_bright)
                                .add_modifier(Modifier::BOLD),
                        )));
                    }
                    if lines.len() < body_h {
                        lines.push(Line::default());
                    }
                    if lines.len() < body_h {
                        let shown_input = if *masked {
                            input.masked_clone()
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
                            pal().accent,
                            ph,
                            left_w,
                            tick,
                            pal().surface_active,
                        ));
                    }
                    if !hint.is_empty() && lines.len() < body_h {
                        lines.push(Line::from(Span::styled(
                            fit_single_line(hint, left_w),
                            Style::default().fg(pal().text_dim),
                        )));
                    }
                    render_keycap_footer(&[("enter", "ok"), ("esc", "back"), ("ctrl+c", "exit")], footer_w)
                }
                ActivePanel::VoiceDictation { stage } => {
                    let rose = Color::Rgb(244, 114, 182);
                    let rose_bg = Color::Rgb(46, 22, 36);
                    let rose_pill_bg = Color::Rgb(78, 28, 52);
                    match stage {
                        VoiceUiStage::Downloading { label, pct, detail } => {
                            let pct = (*pct).min(100);
                            let filled = (pct as usize * 18) / 100;
                            let bar = format!("{}{}", "█".repeat(filled), "░".repeat(18usize.saturating_sub(filled)));
                            lines.push(Line::from(vec![
                                Span::styled(
                                    format!(" ↓ {label} "),
                                    Style::default().fg(Color::Rgb(255, 241, 242)).bg(rose_pill_bg).add_modifier(Modifier::BOLD),
                                ),
                                Span::raw(" "),
                                Span::styled(format!("{pct}%"), Style::default().fg(pal().text_bright).add_modifier(Modifier::BOLD)),
                            ]));
                            if lines.len() < body_h {
                                lines.push(Line::default());
                            }
                            if lines.len() < body_h {
                                lines.push(Line::from(vec![
                                    Span::styled(bar, Style::default().fg(rose)),
                                    Span::styled(format!("  {detail}"), Style::default().fg(pal().text_muted)),
                                ]));
                            }
                            render_keycap_footer(&[("esc", "cancel"), ("ctrl+c", "exit")], footer_w)
                        }
                        VoiceUiStage::Recording { elapsed_secs, bars } => {
                            let dot = if (tick / 5) % 2 == 0 { "●" } else { "○" };
                            let dots = ".".repeat((tick / 6) % 4);
                            let time_str = format!("{}:{:02}", elapsed_secs / 60, elapsed_secs % 60);
                            lines.push(pad_card_line(
                                vec![
                                    Span::styled("▌ ", Style::default().fg(rose).bg(rose_bg)),
                                    Span::styled(
                                        format!(" {dot} rec {time_str} "),
                                        Style::default().fg(Color::Rgb(255, 241, 242)).bg(rose_pill_bg).add_modifier(Modifier::BOLD),
                                    ),
                                    Span::styled(format!("  listening{dots:<3}"), Style::default().fg(pal().text_muted).bg(rose_bg)),
                                ],
                                left_w,
                                rose_bg,
                            ));
                            if lines.len() < body_h {
                                let mut wf_spans = vec![Span::styled("▌ ", Style::default().fg(rose).bg(rose_bg))];
                                wf_spans.extend(render_waveform_spans(bars, tick, Some(rose_bg)));
                                lines.push(pad_card_line(wf_spans, left_w, rose_bg));
                            }
                            render_keycap_footer(
                                &[("enter", "transcribe"), ("esc", "cancel")],
                                footer_w,
                            )
                        }
                        VoiceUiStage::Transcribing => {
                            lines.push(Line::from(vec![
                                Span::styled(format!("{spinner} "), Style::default().fg(pal().accent)),
                                Span::styled("transcribing voice...", Style::default().fg(pal().text_bright).add_modifier(Modifier::BOLD)),
                            ]));
                            render_keycap_footer(&[("esc", "cancel"), ("ctrl+c", "exit")], footer_w)
                        }
                        VoiceUiStage::Notice(msg) => {
                            lines.push(Line::from(vec![
                                Span::styled(" voice ", Style::default().fg(Color::Rgb(255, 241, 242)).bg(rose_pill_bg).add_modifier(Modifier::BOLD)),
                                Span::raw(" "),
                                Span::styled(fit_single_line(msg, left_w.saturating_sub(8)), Style::default().fg(pal().text_bright)),
                            ]));
                            render_keycap_footer(&[("enter", "ok")], footer_w)
                        }
                    }
                }
                ActivePanel::KeyCapture { status } => {
                    lines.push(Line::from(Span::styled(
                        "Press new voice hotkey",
                        Style::default().fg(pal().text_bright).add_modifier(Modifier::BOLD),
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
                            Style::default().fg(if status.is_some() { pal().amber } else { pal().text_muted }),
                        )));
                    }
                    render_keycap_footer(&[("esc", "back"), ("ctrl+c", "exit")], footer_w)
                }
                }
            };

            if !swarm_open_active {
                if !expanded
                    && !matches!(panel, ActivePanel::ModelPicker(_) | ActivePanel::FollowUp { .. })
                    && lines.len() < body_h
                {
                    let remaining = body_h - lines.len();
                    if !lines.is_empty() && remaining >= 2 {
                        lines.push(Line::default());
                    }
                    while lines.len() < body_h {
                        let row_idx = lines.len();
                        lines.push(render_ambient_star_row(row_idx, left_w, tick, seed, mood));
                    }
                }
                frame.render_widget(Paragraph::new(lines), body_chunk);
            }
            if let Some(t_chunk) = todo_chunk {
                frame.render_widget(
                    Paragraph::new(render_bottom_todo_strip(
                        &todos,
                        t_chunk.width as usize,
                        tick,
                    )),
                    t_chunk,
                );
            }
            frame.render_widget(Paragraph::new(footer_line), footer_chunk);

            // Proportional 1-col scrollbar with top ▲ / bottom ▼ arrows on the right edge of the text column.
            if let Some((track_h, total_lines, visible_lines, scroll_pos, err_mode)) =
                active_scrollbar
            {
                let sb_h = track_h.min(body_chunk.height as usize);
                if let Some(sb_lines) = render_scrollbar_lines(
                    sb_h,
                    total_lines,
                    visible_lines,
                    scroll_pos,
                    err_mode,
                    scroll_glow > 0,
                ) {
                    let sb_rect = match gutter_area {
                        Some(g) => Rect {
                            x: g.x,
                            y: body_chunk.y,
                            width: 1,
                            height: sb_h as u16,
                        },
                        None => Rect {
                            x: body_chunk.x + body_chunk.width.saturating_sub(1),
                            y: body_chunk.y,
                            width: 1,
                            height: sb_h as u16,
                        },
                    };
                    frame.render_widget(Paragraph::new(sb_lines), sb_rect);
                }
            }

            // Keep the side mascot centered inside its stage area using theme-derived margin stars.
            if let (Some(m_area), Some(tier)) = (mascot_area, mascot_tier) {
                let sprite_h = tier.stage_height();
                let top_pad = m_area.height.saturating_sub(sprite_h) / 2;
                let mut m_lines: Vec<Line<'static>> = Vec::with_capacity(m_area.height as usize);
                for r in 0..top_pad as usize {
                    m_lines.push(render_buddy_margin_stars(r, m_area.width as usize, tick, seed, mood));
                }
                m_lines.extend(render_mascot_lines_tiered(mood, mascot_profile, theme, tick, seed, tier));
                let mut r_idx = (top_pad + sprite_h) as usize;
                while m_lines.len() < m_area.height as usize {
                    m_lines.push(render_buddy_margin_stars(r_idx, m_area.width as usize, tick, seed, mood));
                    r_idx += 1;
                }
                frame.render_widget(Paragraph::new(m_lines), m_area);
            }
    }
    state.poll_scroll_out = updated_poll_scroll;
    metrics.followup_max_scroll = captured_max_scroll;
    metrics.trace_max_scroll = captured_trace_max_scroll;
    metrics.trace_body_h = captured_trace_body_h;
    metrics.trace_detail_max_scroll = captured_trace_detail_max_scroll;
    metrics.diff_max_scroll = captured_diff_max_scroll;
    metrics
}

impl Drop for KikoUi {
    fn drop(&mut self) {
        if !self.restored {
            restore_terminal_state();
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

/// Renders a 1-col vertical proportional scrollbar with `▲` top and `▼` bottom arrows when `height >= 4`.
pub fn render_scrollbar_lines(
    height: usize,
    total_lines: usize,
    visible_lines: usize,
    scroll_pos: usize,
    err_mode: bool,
    glowing: bool,
) -> Option<Vec<Line<'static>>> {
    if height == 0 || total_lines <= visible_lines {
        return None;
    }
    let max_scroll = total_lines - visible_lines;
    let clamped = scroll_pos.min(max_scroll);
    let can_up = clamped > 0;
    let can_down = clamped < max_scroll;

    let active_col = if err_mode { pal().red } else { pal().accent };
    let idle_col = if err_mode {
        Color::Rgb(168, 72, 72)
    } else {
        Color::Rgb(118, 102, 166)
    };
    let thumb_style = if glowing {
        Style::default().fg(active_col).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(idle_col)
    };
    let track_style = Style::default().fg(pal().divider);
    let arrow_style = |enabled: bool| {
        if !enabled {
            Style::default().fg(pal().divider)
        } else if glowing {
            Style::default().fg(active_col).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(pal().text_muted)
        }
    };

    if height >= 4 {
        let inner_h = height - 2;
        let (thumb_top, thumb_len) =
            compute_scrollbar(inner_h, total_lines, visible_lines, clamped)?;
        let mut out = Vec::with_capacity(height);
        out.push(Line::from(Span::styled("▲", arrow_style(can_up))));
        for r in 0..inner_h {
            if r >= thumb_top && r < thumb_top + thumb_len {
                out.push(Line::from(Span::styled("┃", thumb_style)));
            } else {
                out.push(Line::from(Span::styled("│", track_style)));
            }
        }
        out.push(Line::from(Span::styled("▼", arrow_style(can_down))));
        Some(out)
    } else {
        let (thumb_top, thumb_len) =
            compute_scrollbar(height, total_lines, visible_lines, clamped)?;
        let out = (0..height)
            .map(|r| {
                if r >= thumb_top && r < thumb_top + thumb_len {
                    Line::from(Span::styled("┃", thumb_style))
                } else {
                    Line::from(Span::styled("│", track_style))
                }
            })
            .collect();
        Some(out)
    }
}

/// Renders a sleek cycling random-character placeholder while waiting for the LLM's turn-1 title.
fn render_scramble_title(tick: usize, seed: usize, width: usize) -> Vec<Span<'static>> {
    const GLYPHS: &[char] = &[
        'a', 'c', 'e', 'k', 'm', 'n', 'o', 'r', 's', 't', 'x', 'z', '0', '1', '7', '░', '▒', '·',
    ];
    let n = width.clamp(6, 12);
    let step = tick / 4;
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
                0 => pal().accent_soft,
                1 => pal().text_muted,
                _ => pal().text_dim,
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
    let cycle = len + 10;
    let raw = (tick / 3) % cycle;
    let offset = if raw < 10 { 0 } else { raw - 10 };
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
    let style = Style::default().fg(pal().text_muted).bg(pal().surface_keycap);
    let model_w = short_model.width();
    let content = if model_w <= inner_w {
        let pad = inner_w - model_w;
        let left = pad / 2;
        let right = pad - left;
        format!("{}{short_model}{}", " ".repeat(left), " ".repeat(right))
    } else {
        let track: Vec<char> = format!("{short_model}   ·   ").chars().collect();
        let len = track.len();
        let cycle = len + 10;
        let raw = (tick / 3) % cycle;
        let offset = if raw < 10 { 0 } else { raw - 10 };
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
        spans.push(Span::styled(ph, Style::default().fg(pal().text_dim).bg(bg)));
    } else {
        let (before, after, scrolled_left) = input.visible_segments(avail);
        if scrolled_left {
            spans.push(Span::styled("‹", Style::default().fg(pal().text_dim).bg(bg)));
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
                    .fg(pal().text_bright)
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            )),
            DisplaySegment::PasteBadge(b) => spans.push(Span::styled(
                b.clone(),
                Style::default()
                    .fg(pal().accent_soft)
                    .bg(pal().surface_active)
                    .add_modifier(Modifier::BOLD),
            )),
        }
    }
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

#[inline]
fn star_hash(seed: usize, row: usize, slot: usize) -> u64 {
    let mut z = (seed as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)
        ^ (row as u64).wrapping_mul(0xbf58_476d_1ce4_e5b9)
        ^ (slot as u64).wrapping_mul(0x94d0_49bb_1331_11eb)
        ^ 0x517c_c1b7_2722_0a95;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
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
        MascotMood::Working | MascotMood::Searching => pal().secondary,
        MascotMood::Confirm => pal().amber,
        MascotMood::Success => pal().green,
        MascotMood::Error => pal().red,
        _ => pal().star_hi,
    };
    let rest_color = pal().star_lo;
    let mid_color = pal().star_mid;

    // Organic SplitMix64 star scatter (never forms LCG diagonal lines), >= 10 cols apart.
    let target = (width / 13).clamp(2, 5);
    let mut stars: Vec<(usize, usize)> = Vec::with_capacity(target);
    let usable = width.saturating_sub(2);
    for slot in 0..target {
        let h = star_hash(seed, row_idx, slot);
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
        if col < width {
            stars.push((col, ((h >> 16) as usize) % 48));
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
    let p = pal();
    let peak_color = match mood {
        MascotMood::Working | MascotMood::Searching | MascotMood::Reading => p.secondary,
        MascotMood::Confirm => p.amber,
        MascotMood::Success => p.green,
        MascotMood::Error => p.red,
        _ => p.star_hi,
    };
    let h = star_hash(seed ^ 0x5a5a, row_idx, 99);
    if (h >> 48) % 3 == 0 {
        return Line::default();
    }
    let col = 1 + ((h as usize) % (width.saturating_sub(2).max(1)));
    let phase = (tick + (((h >> 16) as usize) % 48)) % 48;
    let (glyph, color) = match phase {
        0 | 1 | 47 => ("✧", peak_color),
        2..=5 | 43..=46 => ("∙", p.star_mid),
        _ => ("·", p.star_lo),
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
        let bg = pal().surface_active;
        let label_style = Style::default()
            .fg(pal().text_bright)
            .bg(bg)
            .add_modifier(Modifier::BOLD);
        let hint_style = Style::default().fg(pal().accent_soft).bg(bg);

        let hint_joined;
        let mut parts: Vec<(&str, Style)> = vec![(label, label_style)];
        if let Some(h) = hint {
            if !h.trim().is_empty() {
                hint_joined = format!("  {h}");
                parts.push((&hint_joined, hint_style));
            }
        }

        let mut spans = vec![Span::styled("▌ ", Style::default().fg(pal().accent).bg(bg))];
        spans.extend(marquee_styled_spans(&parts, avail, selection_age, bg, pal().text_dim));
        pad_card_line(spans, width, bg)
    } else {
        // Calm gray inactive options so the bright selected row pops unmistakably
        let label_style = Style::default().fg(pal().text_dim);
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
            StepStatus::Active => (spinner, pal().accent, pal().text_bright),
            StepStatus::Done => ("✓", pal().green, pal().text_bright),
            StepStatus::Warn => ("·", pal().amber, pal().text_bright),
            StepStatus::Error => ("×", pal().red, pal().red),
        };
        (g, gc, lc, pal().text_main, pal().surface_keycap)
    } else {
        let (g, gc) = match step.status {
            StepStatus::Active => (spinner, pal().text_dim),
            StepStatus::Done => ("✓", pal().text_dim),
            StepStatus::Warn => ("·", pal().text_dim),
            StepStatus::Error => ("×", pal().red),
        };
        (g, gc, pal().text_dim, pal().text_dim, pal().surface_trace)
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
                    pal().text_dim,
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
            pal().text_dim,
        ));
    } else {
        spans.push(Span::styled(
            fit_single_line(&step.label, avail),
            Style::default().fg(l_col),
        ));
    }

    Line::from(spans)
}

fn render_diff_line(dl: &DiffLine, width: usize) -> Line<'static> {
    let p = pal();
    let (prefix, text, fg, bg) = match dl {
        DiffLine::Hunk(s) => ("", s.as_str(), p.accent_soft, p.surface_trace),
        DiffLine::Context(s) => ("  ", s.as_str(), p.text_dim, Color::Reset),
        DiffLine::Removed(s) => ("- ", s.as_str(), p.red, p.diff_del_bg),
        DiffLine::Added(s) => ("+ ", s.as_str(), p.green, p.diff_add_bg),
    };
    let body = fit_single_line(&format!("{prefix}{text}"), width);
    let spans = vec![Span::styled(body, Style::default().fg(fg).bg(bg))];
    if bg != Color::Reset {
        pad_card_line(spans, width, bg)
    } else {
        Line::from(spans)
    }
}

fn build_trace_detail_lines(step: &StepEntry, todos: &[TodoItem], width: usize) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    let (tag, tag_fg, tag_bg) = step.kind.pill();
    let (status_txt, s_col) = match step.status {
        StepStatus::Active => ("active", pal().accent),
        StepStatus::Done => ("done", pal().green),
        StepStatus::Warn => ("warn", pal().amber),
        StepStatus::Error => ("error", pal().red),
    };
    let mut header = vec![
        Span::styled(
            format!(" {tag} "),
            Style::default().fg(tag_fg).bg(tag_bg).add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        Span::styled(status_txt, Style::default().fg(s_col).add_modifier(Modifier::BOLD)),
    ];
    if let Some(ms) = step.elapsed_ms {
        header.push(Span::styled(format!(" · {ms}ms"), Style::default().fg(pal().text_dim)));
    }
    if let Some(ref det) = step.detail {
        if !det.trim().is_empty() {
            header.push(Span::styled(format!(" · {det}"), Style::default().fg(pal().text_muted)));
        }
    }
    out.push(Line::from(header));
    let safe_w = width.max(12);
    let label_wrapped = wrap_words(&step.label, safe_w);
    let label_had_wrap = label_wrapped.len() > 1;
    for lline in label_wrapped {
        out.push(Line::from(Span::styled(
            lline,
            Style::default().fg(pal().text_bright).add_modifier(Modifier::BOLD),
        )));
    }
    let has_inv = step.invocation.as_deref().is_some_and(|s| !s.trim().is_empty());
    if let Some(ref inv) = step.invocation {
        if !inv.trim().is_empty() {
            out.push(Line::default());
            for line in wrap_words(inv, safe_w.saturating_sub(2).max(10)) {
                out.push(Line::from(vec![
                    Span::styled("▌ ", Style::default().fg(pal().accent).bg(pal().surface_card)),
                    Span::styled(line, Style::default().fg(pal().text_main).bg(pal().surface_card)),
                ]));
            }
        }
    }

    let has_full = step.full_output.as_deref().is_some_and(|s| !s.trim().is_empty());
    if let Some(ref raw) = step.full_output {
        if !raw.trim().is_empty() {
            out.push(Line::default());
            for line in raw.lines() {
                if line.trim().is_empty() {
                    out.push(Line::default());
                    continue;
                }
                for wl in wrap_words(line, safe_w) {
                    let style = if wl.starts_with("+ ") {
                        Style::default().fg(Color::Rgb(187, 247, 208)).bg(Color::Rgb(20, 48, 36))
                    } else if wl.starts_with("- ") {
                        Style::default().fg(Color::Rgb(254, 202, 202)).bg(Color::Rgb(56, 24, 30))
                    } else if wl.starts_with("@@") {
                        Style::default().fg(pal().accent_soft)
                    } else {
                        Style::default().fg(pal().text_main)
                    };
                    out.push(Line::from(Span::styled(wl, style)));
                }
            }
        }
    } else if step.kind == StepKind::Todo && !todos.is_empty() {
        out.push(Line::default());
        for (i, t) in todos.iter().enumerate() {
            let (g, col) = match t.status {
                TodoStatus::Done => ("✓", pal().green),
                TodoStatus::InProgress => ("●", pal().accent),
                TodoStatus::Skipped => ("-", pal().text_dim),
                TodoStatus::Pending => ("○", pal().text_muted),
            };
            for (li, wl) in wrap_words(&t.text, safe_w.saturating_sub(6).max(8)).into_iter().enumerate() {
                let pfx = if li == 0 {
                    format!("{g} {}. ", i + 1)
                } else {
                    "     ".to_string()
                };
                out.push(Line::from(vec![
                    Span::styled(pfx, Style::default().fg(col)),
                    Span::styled(
                        wl,
                        Style::default().fg(if t.status == TodoStatus::Done {
                            pal().text_dim
                        } else {
                            pal().text_bright
                        }),
                    ),
                ]));
            }
        }
    } else if !has_full && !has_inv && !label_had_wrap {
        out.push(Line::default());
        out.push(Line::from(Span::styled(
            "(no extra output captured)",
            Style::default().fg(pal().text_dim),
        )));
    }
    out
}

fn render_expanded_trace_row(
    step: &StepEntry,
    width: usize,
    spinner: &str,
    trace_age: usize,
    is_selected: bool,
) -> Line<'static> {
    let row_bg = if is_selected { pal().surface_active } else { pal().surface_trace };
    let rail = if is_selected {
        Span::styled("▌ ", Style::default().fg(pal().accent).bg(row_bg))
    } else {
        Span::styled("  ", Style::default().bg(row_bg))
    };
    let (glyph, g_col) = if is_selected {
        match step.status {
            StepStatus::Active => (spinner, pal().accent),
            StepStatus::Done => ("✓", pal().green),
            StepStatus::Warn => ("·", pal().amber),
            StepStatus::Error => ("×", pal().red),
        }
    } else {
        let g = match step.status {
            StepStatus::Active => spinner,
            StepStatus::Done => "✓",
            StepStatus::Warn => "·",
            StepStatus::Error => "×",
        };
        let gc = if step.status == StepStatus::Error {
            pal().red
        } else {
            pal().text_dim
        };
        (g, gc)
    };
    let (tag, tag_fg, tag_bg) = if is_selected {
        step.kind.pill()
    } else {
        let (t, _, _) = step.kind.pill();
        (t, pal().text_dim, pal().surface_keycap)
    };
    let tag_chip = format!(" {tag} ");
    let prefix_w = 2 + 2 + tag_chip.width() + 1;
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

    let lbl_col = if is_selected { pal().text_bright } else { pal().text_dim };
    let lbl_style = Style::default().fg(lbl_col).bg(row_bg);
    let extra_style = Style::default()
        .fg(if is_selected { pal().text_muted } else { pal().text_dim })
        .bg(row_bg);

    let mut parts: Vec<(&str, Style)> = vec![(step.label.as_str(), lbl_style)];
    if let Some(ref inv) = inv_clean {
        parts.push((inv.as_str(), extra_style));
    } else if let Some(ref det) = det_clean {
        parts.push((det.as_str(), extra_style));
    }

    let mut spans = vec![
        rail,
        Span::styled(format!("{glyph} "), Style::default().fg(g_col).bg(row_bg)),
        Span::styled(
            tag_chip,
            Style::default()
                .fg(tag_fg)
                .bg(tag_bg)
                .add_modifier(if is_selected {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                }),
        ),
        Span::styled(" ", Style::default().bg(row_bg)),
    ];
    // Only marquee-scroll the actively selected row; unselected rows stay cleanly anchored at col 0 with `…`.
    let scroll_age = if is_selected { trace_age } else { 0 };
    spans.extend(marquee_styled_spans(
        &parts,
        avail,
        scroll_age,
        row_bg,
        pal().text_dim,
    ));

    pad_card_line(spans, width, row_bg)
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
            Style::default().fg(pal().text_main).bg(pal().surface_keycap),
        ));
        used += cap_w;
        if with_labels {
            spans.push(Span::styled(format!(" {desc}"), Style::default().fg(pal().text_dim)));
            used += desc_w;
        }
    }

    let ver = format!("v{}", env!("CARGO_PKG_VERSION"));
    let ver_w = ver.width();
    if used + 2 + ver_w <= width {
        spans.push(Span::raw(" ".repeat(width - used - ver_w)));
        spans.push(Span::styled(ver, Style::default().fg(Color::Rgb(71, 85, 105))));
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

/// Single-item task progress bar.
fn render_bottom_todo_strip(todos: &[TodoItem], width: usize, tick: usize) -> Line<'static> {
    if todos.is_empty() || width == 0 {
        return Line::default();
    }
    let done_count = todos
        .iter()
        .filter(|t| matches!(t.status, TodoStatus::Done | TodoStatus::Skipped))
        .count();
    let total = todos.len();
    let active_idx = todos
        .iter()
        .position(|t| t.status == TodoStatus::InProgress)
        .or_else(|| todos.iter().position(|t| t.status == TodoStatus::Pending))
        .unwrap_or(total - 1);
    let active = &todos[active_idx];

    let bar_bg = pal().surface_card;
    let badge_txt = " tasks ";
    let count_txt = format!(" {done_count}/{total} ");

    let mut spans: Vec<Span<'static>> = vec![
        Span::styled(
            badge_txt,
            Style::default()
                .fg(pal().ink_dark)
                .bg(pal().accent_soft)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            count_txt.clone(),
            Style::default()
                .fg(pal().text_bright)
                .bg(pal().surface_active)
                .add_modifier(Modifier::BOLD),
        ),
    ];
    let mut used = badge_txt.width() + count_txt.width();

    // Compact progress dots when space permits
    let dots_str = todos
        .iter()
        .map(|t| match t.status {
            TodoStatus::Done => ("●", pal().green),
            TodoStatus::InProgress => ("◉", pal().accent),
            TodoStatus::Skipped => ("·", pal().text_dim),
            TodoStatus::Pending => ("○", pal().text_dim),
        })
        .collect::<Vec<_>>();
    let dots_w = dots_str.len() * 2;
    if width >= used + dots_w + 18 && total <= 8 {
        spans.push(Span::styled("  ", Style::default().bg(bar_bg)));
        used += 2;
        for (i, (g, col)) in dots_str.into_iter().enumerate() {
            spans.push(Span::styled(g, Style::default().fg(col).bg(bar_bg)));
            if i + 1 < total {
                spans.push(Span::styled(" ", Style::default().bg(bar_bg)));
            }
        }
        used += dots_w.saturating_sub(1);
    }

    let text_avail = width.saturating_sub(used + 4);
    if text_avail >= 4 {
        let arrow_col = match active.status {
            TodoStatus::Done => pal().green,
            TodoStatus::Skipped => pal().text_dim,
            _ => pal().accent,
        };
        let arrow = match active.status {
            TodoStatus::Done => "✓",
            TodoStatus::Skipped => "-",
            _ => "▸",
        };
        spans.push(Span::styled(
            format!("  {arrow} "),
            Style::default().fg(arrow_col).bg(bar_bg).add_modifier(Modifier::BOLD),
        ));
        let lbl_style = Style::default()
            .fg(if active.status == TodoStatus::Done {
                pal().text_muted
            } else {
                pal().text_bright
            })
            .bg(bar_bg)
            .add_modifier(Modifier::BOLD);
        spans.extend(marquee_styled_spans(
            &[(active.text.as_str(), lbl_style)],
            text_avail,
            tick,
            bar_bg,
            pal().text_dim,
        ));
    }

    pad_card_line(spans, width, bar_bg)
}

/// Truncates any string cleanly to `max_cols` terminal display columns with `…` (never wraps).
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
    key.modifiers.contains(KeyModifiers::CONTROL)
        && matches!(key.code, KeyCode::Char(c) if cyrillic_to_latin_qwerty(c).eq_ignore_ascii_case(&ch))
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
            ModelOption { id: "google/gemini-3.8-flash".into(), display_name: Some("Gemini 3.8 Flash".into()), hint: Some("1M".into()), is_custom: false, effort_spec: None, context_length: Some(1_000_000) },
            ModelOption { id: "anthropic/claude-sonnet-4.6".into(), display_name: Some("Claude Sonnet 4.6".into()), hint: Some("200k".into()), is_custom: false, effort_spec: None, context_length: Some(200_000) },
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
        let st = Style::default().fg(pal().text_bright).bg(pal().surface_active);
        // Fits without marquee
        let short = marquee_styled_spans(&[("Flatpak", st)], 16, 20, pal().surface_active, pal().text_dim);
        let short_txt: String = short.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(short_txt, "Flatpak");

        // Overflow during initial pause -> ends with '…'
        let paused = marquee_styled_spans(
            &[("Очень длинное название модели", st)],
            12,
            2,
            pal().surface_active,
            pal().text_dim,
        );
        let paused_txt: String = paused.iter().map(|s| s.content.as_ref()).collect();
        assert!(paused_txt.ends_with('…'));
        assert!(paused_txt.width() <= 12);

        // After pause -> scrolls smoothly and stays <= max_cols
        let moved = marquee_styled_spans(
            &[("Очень длинное название модели", st)],
            12,
            18,
            pal().surface_active,
            pal().text_dim,
        );
        let moved_txt: String = moved.iter().map(|s| s.content.as_ref()).collect();
        assert_ne!(moved_txt, paused_txt);
        assert!(moved_txt.width() <= 12);
    }

    #[test]
    fn reworked_todo_focus_bar_shows_single_active_item_and_dots() {
        let make_items = |labels: &[&str], active: usize| -> Vec<TodoItem> {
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

        let line_text = |line: &Line<'_>| -> String {
            line.spans.iter().map(|s| s.content.as_ref()).collect()
        };
        let line_width = |line: &Line<'_>| -> usize {
            line.spans.iter().map(|s| s.content.width()).sum()
        };

        let labels3 = ["uninstall discord", "install discord", "verify discord"];
        let wide = render_bottom_todo_strip(&make_items(&labels3, 1), 82, 0);
        let tw = line_text(&wide);
        assert_eq!(line_width(&wide), 82);
        assert!(tw.starts_with(" tasks  1/3 "));
        assert!(tw.contains("● ◉ ○"));
        assert!(tw.contains("▸ install discord"));
        assert!(!tw.contains("uninstall discord"));
        assert!(!tw.contains("ctrl+o"));

        let narrow = render_bottom_todo_strip(&make_items(&labels3, 1), 38, 0);
        let tn = line_text(&narrow);
        assert_eq!(line_width(&narrow), 38);
        assert!(tn.contains("1/3"));
        assert!(tn.contains("install discord"));

        let tiny = render_bottom_todo_strip(&make_items(&labels3, 2), 16, 0);
        assert!(line_width(&tiny) <= 16);
    }

    #[test]
    fn diff_line_and_trace_detail_render_cleanly() {
        let added = render_diff_line(&DiffLine::Added("no_turbo = 1".into()), 40);
        let a_txt: String = added.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(a_txt.starts_with("+ no_turbo = 1"));
        assert_eq!(a_txt.width(), 40);

        let removed = render_diff_line(&DiffLine::Removed("no_turbo = 0".into()), 40);
        let r_txt: String = removed.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(r_txt.starts_with("- no_turbo = 0"));

        let step = StepEntry {
            kind: StepKind::Check,
            status: StepStatus::Done,
            label: "check turbo".into(),
            detail: Some("1".into()),
            invocation: Some("cat /sys/devices/system/cpu/intel_pstate/no_turbo".into()),
            full_output: Some("exit_code: 0\nstdout:\n1\n".into()),
            started_at: Instant::now(),
            elapsed_ms: Some(12),
        };
        let detail = build_trace_detail_lines(&step, &[], 60);
        let joined: String = detail
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("check"));
        assert!(joined.contains("12ms"));
        assert!(joined.contains("intel_pstate/no_turbo"));
        assert!(joined.contains("exit_code: 0"));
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
        let f_dwell: String = render_scrolling_model_pill(long_name, MODEL_PILL_INNER_W, 6)
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        let f1: String = render_scrolling_model_pill(long_name, MODEL_PILL_INNER_W, 36)
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert_eq!(f0, f_dwell, "marquee should pause calmly at offset 0");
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
        let f_dwell = render_scrolling_header_text(long, 16, 6);
        let f1 = render_scrolling_header_text(long, 16, 36);
        assert_eq!(f0, f_dwell, "title marquee should pause calmly at offset 0");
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

    #[test]
    fn scrollbar_renders_arrows_and_proportional_thumb() {
        assert!(render_scrollbar_lines(10, 10, 10, 0, false, false).is_none());

        fn glyph<'a>(l: &'a Line<'_>) -> &'a str {
            l.spans[0].content.as_ref()
        }
        let fg = |l: &Line<'_>| l.spans[0].style.fg;

        // Top: ▲ dimmed, ▼ enabled
        let top = render_scrollbar_lines(10, 30, 10, 0, false, false).unwrap();
        assert_eq!(top.len(), 10);
        assert_eq!(glyph(&top[0]), "▲");
        assert_eq!(glyph(&top[9]), "▼");
        assert_eq!(fg(&top[0]), Some(pal().divider));
        assert_eq!(fg(&top[9]), Some(pal().text_muted));
        assert!(top[1..9].iter().any(|l| glyph(l) == "┃"));
        assert!(top[1..9].iter().any(|l| glyph(l) == "│"));

        // Middle: both arrows enabled and thumb centered inside 8-row inner track
        let mid = render_scrollbar_lines(10, 30, 10, 10, false, true).unwrap();
        assert_eq!(fg(&mid[0]), Some(pal().accent));
        assert_eq!(fg(&mid[9]), Some(pal().accent));
        let thumbs: Vec<usize> = (1..9).filter(|&i| glyph(&mid[i]) == "┃").collect();
        assert!(!thumbs.is_empty());
        assert_eq!(thumbs[0], 4);

        // Bottom: ▲ enabled, ▼ dimmed
        let bot = render_scrollbar_lines(10, 30, 10, 20, false, false).unwrap();
        assert_eq!(fg(&bot[0]), Some(pal().text_muted));
        assert_eq!(fg(&bot[9]), Some(pal().divider));
    }

    // ------------------------------------------------------------------
    // Comprehensive ratatui TestBackend visual & layout regression suite
    // ------------------------------------------------------------------

    fn make_draw_state(panel: ActivePanel) -> DrawState {
        DrawState {
            distro: "fedora 45".to_string(),
            model: "openrouter/nvidia/nemotron-3.5-super-vl:free".to_string(),
            agent_profile: AgentProfile::Assistant,
            profile_tag: Some("assistant".to_string()),
            mode_tag: None,
            pipe_tag: None,
            session_title: Some("system audit".to_string()),
            scramble_title: false,
            show_mascot: true,
            theme: UiTheme::TokyoNight,
            mascot_profile: MascotProfile::Assistant,
            mood: MascotMood::Idle,
            swarm_snapshot: None,
            swarm_ui: swarm_ui::SwarmViewState::default(),
            status_banner: None,
            chat_turns: Vec::new(),
            session_interrupted: false,
            tick: 0,
            sel_age: 0,
            trace_age: 0,
            trace_scroll: None,
            trace_cursor: 0,
            trace_detail_open: false,
            trace_detail_scroll: 0,
            scroll_glow: 0,
            seed: 42,
            steps: Vec::new(),
            todos: Vec::new(),
            expanded: false,
            voice_badge: "ctrl+u".to_string(),
            panel,
            poll_scroll_out: 0,
        }
    }

    fn render_buf(state: &mut DrawState, w: u16, h: u16) -> (ratatui::buffer::Buffer, DrawMetrics) {
        let backend = ratatui::backend::TestBackend::new(w, h);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut metrics = DrawMetrics::default();
        terminal
            .draw(|frame| {
                metrics = draw_kiko_frame(frame, state);
            })
            .unwrap();
        (terminal.backend().buffer().clone(), metrics)
    }

    fn buf_text(buf: &ratatui::buffer::Buffer) -> String {
        let area = buf.area;
        let mut out = String::new();
        for y in 0..area.height {
            for x in 0..area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    fn assert_rounded_border(buf: &ratatui::buffer::Buffer, term_w: u16, term_h: u16) {
        let cw = term_w;
        assert_eq!(buf[(0, 0)].symbol(), "╭", "missing top-left border at {term_w}x{term_h}");
        assert_eq!(buf[(cw - 1, 0)].symbol(), "╮", "missing top-right border at {term_w}x{term_h}");
        assert_eq!(buf[(0, term_h - 1)].symbol(), "╰", "missing bottom-left border at {term_w}x{term_h}");
        assert_eq!(buf[(cw - 1, term_h - 1)].symbol(), "╯", "missing bottom-right border at {term_w}x{term_h}");
    }

    fn sample_steps(n: usize) -> Vec<StepEntry> {
        (0..n)
            .map(|i| StepEntry {
                kind: match i % 5 {
                    0 => StepKind::Check,
                    1 => StepKind::Search,
                    2 => StepKind::Fetch,
                    3 => StepKind::Run,
                    _ => StepKind::Edit,
                },
                status: if i + 1 == n {
                    StepStatus::Active
                } else if i % 7 == 0 {
                    StepStatus::Warn
                } else {
                    StepStatus::Done
                },
                label: if i % 3 == 0 {
                    format!("проверка шага {i} 🚀")
                } else {
                    format!("inspect subsystem entry {i} with long label")
                },
                detail: Some(if i % 2 == 0 { "ok".into() } else { "4 lines".into() }),
                invocation: Some(format!("cat /sys/kernel/entry_{i}")),
                full_output: Some(
                    (0..25)
                        .map(|ln| format!("line {ln}: payload for step {i} (кириллица)"))
                        .collect::<Vec<_>>()
                        .join("\n"),
                ),
                started_at: Instant::now(),
                elapsed_ms: Some((i * 15 + 3) as u128),
            })
            .collect()
    }

    fn sample_todos(n: usize) -> Vec<TodoItem> {
        (0..n)
            .map(|i| TodoItem {
                text: format!("step {i} configure subsystem"),
                status: if i < n / 2 {
                    TodoStatus::Done
                } else if i == n / 2 {
                    TodoStatus::InProgress
                } else {
                    TodoStatus::Pending
                },
            })
            .collect()
    }

    #[test]
    fn test_backend_compact_stream_all_sizes_and_unicode() {
        for &(w, h) in &[(36, 10), (46, 14), (46, 20), (80, 14), (80, 24), (140, 32)] {
            for &n_steps in &[0, 3, 25] {
                let mut st = make_draw_state(ActivePanel::None);
                st.steps = sample_steps(n_steps);
                st.todos = if n_steps > 3 { sample_todos(6) } else { Vec::new() };
                st.mode_tag = Some("deep".into());
                st.pipe_tag = Some("pipe:42L".into());
                st.mood = if n_steps % 2 == 0 {
                    MascotMood::Searching
                } else {
                    MascotMood::Reading
                };
                st.tick = n_steps * 3;
                let (buf, _) = render_buf(&mut st, w, h);
                assert_rounded_border(&buf, w, h);
                let txt = buf_text(&buf);
                assert!(txt.contains("kiko"), "missing kiko badge at {w}x{h}");
            }
        }
    }

    #[test]
    fn test_backend_scramble_title_and_header_badges() {
        let mut st = make_draw_state(ActivePanel::None);
        st.session_title = None;
        st.scramble_title = true;
        st.mode_tag = Some("fast".into());
        st.pipe_tag = Some("pipe:12L".into());
        let (buf, _) = render_buf(&mut st, 92, 19);
        assert_rounded_border(&buf, 92, 19);
        let txt = buf_text(&buf);
        assert!(txt.contains("fast"));
        assert!(txt.contains("pipe:12L"));
        assert!(txt.contains("fedora 45"));
    }

    #[test]
    fn test_backend_poll_scrolls_and_keeps_selected_visible_on_short_terminal() {
        let opts: Vec<PollOption> = (0..15)
            .map(|i| PollOption {
                label: format!("OPTION_{i:02}_ITEM"),
                hint: Some(format!("desc {i}")),
            })
            .collect();
        let mut scroll = 0usize;
        // Short terminal 80x14 -> body_h is 8, so 15 options must scroll with scrollbar!
        for sel in (0..15).chain((0..15).rev()) {
            let mut st = make_draw_state(ActivePanel::Poll {
                questions: vec![PollQuestion {
                    question: "Pick a setting".into(),
                    options: opts.clone(),
                    allow_custom: true,
                    is_question: true,
                }],
                current: 0,
                answers: vec![None],
                selected: sel,
                scroll,
                typing_custom: false,
                custom_input: PromptLineState::default(),
                allow_back: true,
            });
            let (buf, _) = render_buf(&mut st, 80, 14);
            scroll = st.poll_scroll_out;
            assert_rounded_border(&buf, 80, 14);
            let txt = buf_text(&buf);
            let expected = format!("OPTION_{sel:02}_ITEM");
            assert!(
                txt.contains(&expected),
                "selected item {expected} not visible at sel={sel} scroll={scroll}!\n{txt}"
            );
            assert!(txt.contains("▲") && txt.contains("▼"), "missing scrollbar arrows at sel={sel}");
        }
        // Selecting the trailing `Other...` item (index 15) must also scroll into view!
        let mut st = make_draw_state(ActivePanel::Poll {
            questions: vec![PollQuestion {
                question: "Pick a setting".into(),
                options: opts,
                allow_custom: true,
                is_question: true,
            }],
            current: 0,
            answers: vec![None],
            selected: 15,
            scroll,
            typing_custom: false,
            custom_input: PromptLineState::default(),
            allow_back: true,
        });
        let (buf, _) = render_buf(&mut st, 80, 14);
        assert!(buf_text(&buf).contains("Other..."));
    }

    #[test]
    fn test_backend_poll_multi_question_and_custom_input_cyrillic() {
        let mut custom = PromptLineState::default();
        custom.insert_paste("привет мир это длинная строка ввода для проверки прокрутки".to_string());
        let mut st = make_draw_state(ActivePanel::Poll {
            questions: vec![
                PollQuestion {
                    question: "Which backend?".into(),
                    options: vec![PollOption { label: "Flatpak".into(), hint: None }],
                    allow_custom: true,
                    is_question: true,
                },
                PollQuestion {
                    question: "Second question?".into(),
                    options: vec![PollOption { label: "Yes".into(), hint: None }],
                    allow_custom: true,
                    is_question: true,
                },
                PollQuestion {
                    question: "Third?".into(),
                    options: vec![PollOption { label: "Done".into(), hint: None }],
                    allow_custom: false,
                    is_question: true,
                },
            ],
            current: 1,
            answers: vec![None, None, None],
            selected: 1,
            scroll: 0,
            typing_custom: true,
            custom_input: custom,
            allow_back: true,
        });
        let (buf, _) = render_buf(&mut st, 80, 19);
        assert_rounded_border(&buf, 80, 19);
        let txt = buf_text(&buf);
        assert!(txt.contains("2/3"));
        assert!(txt.contains("Second question?"));
    }

    #[test]
    fn test_backend_confirm_label_mirrors_button_color() {
        for &(sel, expected_fg, impact) in &[
            (0usize, pal().green, ImpactLevel::Normal),
            (1usize, pal().amber, ImpactLevel::Hardware),
            (2usize, pal().red, ImpactLevel::Destructive),
        ] {
            let mut st = make_draw_state(ActivePanel::Confirm {
                command: "sudo dnf install -y obsidian".into(),
                impact,
                description: Some("install obsidian via dnf".into()),
                warning: if impact == ImpactLevel::Destructive {
                    Some("removes data".into())
                } else {
                    None
                },
                selected: sel,
                editing: false,
                edit_input: PromptLineState::default(),
            });
            let (buf, _) = render_buf(&mut st, 80, 19);
            assert_rounded_border(&buf, 80, 19);
            // Locate the `C` of `Confirm` inside body row y=3
            let mut found = false;
            for x in 0..20u16 {
                if buf[(x, 3)].symbol() == "C" && buf[(x + 1, 3)].symbol() == "o" {
                    assert_eq!(buf[(x, 3)].fg, expected_fg, "Confirm color mismatch for sel={sel}");
                    found = true;
                    break;
                }
            }
            assert!(found, "Confirm header not found for sel={sel}");
            let txt = buf_text(&buf);
            if impact == ImpactLevel::Hardware {
                assert!(txt.contains("hw"));
            }
            if impact == ImpactLevel::Destructive {
                assert!(txt.contains("danger"));
            }
        }
    }

    #[test]
    fn test_backend_confirm_diff_overflow_scroll_and_tiny_screen() {
        let diff: Vec<DiffLine> = (0..40)
            .map(|i| match i % 3 {
                0 => DiffLine::Context(format!("ctx line {i}")),
                1 => DiffLine::Removed(format!("old_val = {i}")),
                _ => DiffLine::Added(format!("new_val = {i}")),
            })
            .collect();
        for &(w, h, scroll) in &[(80, 19, 0usize), (80, 19, 12), (80, 19, 999), (46, 14, 0)] {
            let mut st = make_draw_state(ActivePanel::ConfirmDiff {
                path: "/etc/default/grub".into(),
                description: "enable verbose boot".into(),
                impact: ImpactLevel::Hardware,
                diff_lines: diff.clone(),
                added: 13,
                removed: 13,
                scroll,
                selected: 0,
                editing: false,
                edit_input: PromptLineState::default(),
            });
            let (buf, metrics) = render_buf(&mut st, w, h);
            assert_rounded_border(&buf, w, h);
            assert!(metrics.diff_max_scroll > 0);
            let txt = buf_text(&buf);
            assert!(txt.contains("+13 -13"), "missing diff counters at {w}x{h}");
            assert!(txt.contains("Apply"), "Apply button hidden at {w}x{h}!");
            assert!(txt.contains("Edit"), "Edit button hidden at {w}x{h}!");
            assert!(txt.contains("Skip"), "Skip button hidden at {w}x{h}!");
            assert!(txt.contains("▲") && txt.contains("▼"));
        }
    }

    #[test]
    fn test_backend_update_prompt_and_voice_pct_clamping() {
        // Prompt stage
        let mut st = make_draw_state(ActivePanel::UpdatePrompt {
            from_version: "1.0.0".into(),
            to_version: "1.0.1".into(),
            selected: 0,
            stage: UpdateUiStage::Prompt,
        });
        let (buf, _) = render_buf(&mut st, 80, 19);
        assert_rounded_border(&buf, 80, 19);
        let txt = buf_text(&buf);
        assert!(txt.contains("v1.0.0 → v1.0.1"));
        assert!(txt.contains("Update") && txt.contains("Skip"));

        // Out-of-range pct=150 must clamp safely without panicking!
        let mut st_dl = make_draw_state(ActivePanel::UpdatePrompt {
            from_version: "1.0.0".into(),
            to_version: "1.0.1".into(),
            selected: 0,
            stage: UpdateUiStage::Downloading {
                pct: 150,
                detail: "3.2 MB".into(),
            },
        });
        let (buf_dl, _) = render_buf(&mut st_dl, 80, 19);
        assert!(buf_text(&buf_dl).contains("100%"));

        // Voice downloading pct=120, recording, transcribing, notice
        for stage in [
            VoiceUiStage::Downloading {
                label: "medium".into(),
                pct: 120,
                detail: "50 MB".into(),
            },
            VoiceUiStage::Recording {
                elapsed_secs: 7,
                bars: [1, 3, 5, 7, 8, 6, 4, 2, 5, 7, 3, 1],
            },
            VoiceUiStage::Transcribing,
            VoiceUiStage::Notice("no speech detected".into()),
        ] {
            let mut vst = make_draw_state(ActivePanel::VoiceDictation { stage });
            let (vbuf, _) = render_buf(&mut vst, 80, 19);
            assert_rounded_border(&vbuf, 80, 19);
        }
    }

    #[test]
    fn test_backend_followup_overflow_cyrillic_and_error_card() {
        let long_summary = (0..30)
            .map(|i| format!("Пункт {i}: всё установлено и проверено успешно."))
            .collect::<Vec<_>>()
            .join("\n");
        let mut st = make_draw_state(ActivePanel::FollowUp {
            summary: long_summary,
            next_tip: Some("reboot to apply".into()),
            is_error: false,
            summary_scroll: Some(0),
            input: PromptLineState::default(),
        });
        let (buf, m) = render_buf(&mut st, 80, 19);
        assert_rounded_border(&buf, 80, 19);
        assert!(m.followup_max_scroll > 0);
        let txt = buf_text(&buf);
        assert!(txt.contains("▲") && txt.contains("▼"));
        assert!(txt.contains("ask anything..."));

        let mut err_st = make_draw_state(ActivePanel::FollowUp {
            summary: "OpenRouter HTTP 429 (rate limit hit): quota exceeded".into(),
            next_tip: None,
            is_error: true,
            summary_scroll: None,
            input: PromptLineState::default(),
        });
        let (ebuf, _) = render_buf(&mut err_st, 80, 19);
        assert_rounded_border(&ebuf, 80, 19);
        assert!(buf_text(&ebuf).contains("rate limit"));
    }

    #[test]
    fn test_backend_model_picker_and_text_input_and_key_capture() {
        let models: Vec<ModelOption> = (0..50)
            .map(|i| ModelOption {
                id: format!("provider/model-{i:02}"),
                display_name: Some(format!("Model {i:02}")),
                hint: Some("free".into()),
                is_custom: false,
                effort_spec: None,
                context_length: None,
            })
            .collect();
        let mut mp = ModelPickerState::new(models, "provider/model-05".into(), true);
        mp.move_down(8);
        mp.page_down(8);
        let mut st = make_draw_state(ActivePanel::ModelPicker(mp.clone()));
        let (buf, _) = render_buf(&mut st, 80, 19);
        assert_rounded_border(&buf, 80, 19);
        assert!(buf_text(&buf).contains("50/50 live"));

        // Cyrillic zero-match query still keeps `+ add your model` row intact!
        mp.query = "несуществующая".into();
        mp.apply_filter(true);
        let mut st0 = make_draw_state(ActivePanel::ModelPicker(mp));
        let (buf0, _) = render_buf(&mut st0, 80, 19);
        let txt0 = buf_text(&buf0);
        assert!(txt0.contains("0/50 live"));
        assert!(txt0.contains("+ add your model"));

        let mut ti_st = make_draw_state(ActivePanel::TextInput {
            title: "sudo password".into(),
            prompt_label: "pass ›".into(),
            input: PromptLineState::new(Some("secret123")),
            masked: true,
            hint: "never saved".into(),
        });
        let (tbuf, _) = render_buf(&mut ti_st, 80, 19);
        assert_rounded_border(&tbuf, 80, 19);
        assert!(!buf_text(&tbuf).contains("secret123"), "masked input leaked secret!");

        let mut kc_st = make_draw_state(ActivePanel::KeyCapture { status: None });
        let (kbuf, _) = render_buf(&mut kc_st, 80, 19);
        assert_rounded_border(&kbuf, 80, 19);
        assert!(buf_text(&kbuf).contains("Press new voice hotkey"));
    }

    #[test]
    fn test_backend_trace_list_and_full_card_detail_sync() {
        let steps = sample_steps(20);
        let mut st = make_draw_state(ActivePanel::None);
        st.steps = steps.clone();
        st.expanded = true;
        st.trace_cursor = 19;
        st.trace_scroll = None;
        let (buf, m) = render_buf(&mut st, 80, 16);
        assert_rounded_border(&buf, 80, 16);
        // 16 - 2 border - 4 chrome (header + spacer + footer spacer + footer) = 10 body rows
        assert_eq!(m.trace_body_h, 10);
        assert_eq!(m.trace_max_scroll, 10);
        let txt = buf_text(&buf);
        assert!(txt.contains("▲") && txt.contains("▼"));
        assert!(txt.contains("detail"));

        // Enter opens full-card detail hiding the side mascot for maximum width
        st.trace_detail_open = true;
        st.trace_detail_scroll = 0;
        let (dbuf, dm) = render_buf(&mut st, 80, 16);
        assert_rounded_border(&dbuf, 80, 16);
        assert!(dm.trace_detail_max_scroll > 0);
        let dtxt = buf_text(&dbuf);
        assert!(dtxt.contains("line 0: payload for step 19"));
        assert!(dtxt.contains("esc") && dtxt.contains("list"));

        // Live steps shrink while cursor was at old tail must not panic
        st.steps.truncate(2);
        let (sbuf, _) = render_buf(&mut st, 80, 16);
        assert_rounded_border(&sbuf, 80, 16);
    }

    #[test]
    fn test_backend_confirm_and_diff_editing_and_long_lines() {
        let mut edit_in = PromptLineState::default();
        edit_in.insert_paste("используй dnf5 вместо flatpak пожалуйста потому что так быстрее и меньше занимает места".to_string());
        for &(w, h) in &[(36, 10), (46, 14), (80, 19)] {
            let mut st = make_draw_state(ActivePanel::Confirm {
                command: "sudo dnf install -y ".repeat(6),
                impact: ImpactLevel::Hardware,
                description: Some("установка очень длинного пакета с длинным описанием".into()),
                warning: Some("требует sudo".into()),
                selected: 1,
                editing: true,
                edit_input: edit_in.clone(),
            });
            let (buf, _) = render_buf(&mut st, w, h);
            assert_rounded_border(&buf, w, h);
        }

        // Empty diff and 200-char diff lines must never overwrite border
        let wide_diff = vec![
            DiffLine::Added("x".repeat(200)),
            DiffLine::Removed("Я".repeat(120)),
            DiffLine::Context("ok".into()),
        ];
        for diff in [Vec::new(), wide_diff] {
            let mut st = make_draw_state(ActivePanel::ConfirmDiff {
                path: "/etc/systemd/system/very-long-service-name.service".into(),
                description: "edit".into(),
                impact: ImpactLevel::Normal,
                diff_lines: diff,
                added: 1,
                removed: 1,
                scroll: 0,
                selected: 1,
                editing: true,
                edit_input: PromptLineState::new(Some("make it minimal")),
            });
            let (buf, _) = render_buf(&mut st, 46, 14);
            assert_rounded_border(&buf, 46, 14);
        }
    }

    #[test]
    fn test_backend_followup_scroll_and_paste_badge_and_narrow_states() {
        let long_sum = (0..25).map(|i| format!("Line {i}: result ok")).collect::<Vec<_>>().join("\n");
        let mut paste_in = PromptLineState::default();
        paste_in.insert_paste("a".repeat(110));
        for scroll in [0usize, 8, 999] {
            let mut st = make_draw_state(ActivePanel::FollowUp {
                summary: long_sum.clone(),
                next_tip: None,
                is_error: false,
                summary_scroll: Some(scroll),
                input: paste_in.clone(),
            });
            let (buf, _) = render_buf(&mut st, 80, 19);
            assert_rounded_border(&buf, 80, 19);
            assert!(buf_text(&buf).contains("110 chars"));
        }

        // Narrow 36x10 and 46x14 UpdatePrompt::Notice + VoiceDictation
        for &(w, h) in &[(36, 10), (46, 14)] {
            let mut u = make_draw_state(ActivePanel::UpdatePrompt {
                from_version: "1.0.0".into(),
                to_version: "1.0.1".into(),
                selected: 0,
                stage: UpdateUiStage::Notice("updated cleanly".into()),
            });
            let (ub, _) = render_buf(&mut u, w, h);
            assert_rounded_border(&ub, w, h);

            let mut v = make_draw_state(ActivePanel::VoiceDictation {
                stage: VoiceUiStage::Recording {
                    elapsed_secs: 12,
                    bars: [2, 5, 7, 8, 6, 4, 3, 7, 8, 5, 2, 1],
                },
            });
            let (vb, _) = render_buf(&mut v, w, h);
            assert_rounded_border(&vb, w, h);
        }
    }

    #[test]
    fn test_bottom_todo_strip_all_states_and_cyrillic_widths() {
        let all_done: Vec<TodoItem> = (0..4)
            .map(|i| TodoItem { text: format!("шаг {i}"), status: TodoStatus::Done })
            .collect();
        let all_skip: Vec<TodoItem> = (0..3)
            .map(|i| TodoItem { text: format!("skip {i}"), status: TodoStatus::Skipped })
            .collect();
        let no_active: Vec<TodoItem> = (0..5)
            .map(|i| TodoItem { text: format!("item {i}"), status: TodoStatus::Pending })
            .collect();
        for items in [all_done, all_skip, no_active] {
            for w in [14usize, 22, 38, 60, 100] {
                let line = render_bottom_todo_strip(&items, w, 5);
                let lw: usize = line.spans.iter().map(|s| s.content.width()).sum();
                assert!(lw <= w, "todo strip overflowed width={w}: lw={lw}");
            }
        }
    }

    #[test]
    fn trace_scroll_key_keeps_cursor_inside_viewport_and_handles_empty() {
        let mut ui = KikoUi {
            terminal: None,
            height: 16,
            last_term_size: (80, 16),
            distro_tag: "fedora 45".into(),
            model_tag: "test".into(),
            agent_profile: AgentProfile::Assistant,
            profile_tag: Some("assistant".into()),
            mode_tag: None,
            pipe_tag: None,
            session_title: None,
            scramble_title: false,
            show_mascot: true,
            theme: UiTheme::TokyoNight,
            mascot_profile: MascotProfile::Assistant,
            mood: MascotMood::Idle,
            swarm_board: None,
            swarm_handle: None,
            swarm_ui: swarm_ui::SwarmViewState::default(),
            status_banner: None,
            chat_turns: Vec::new(),
            session_interrupted: false,
            tick: 0,
            selection_age: 0,
            trace_age: 0,
            trace_scroll: None,
            trace_max_scroll: 0,
            trace_body_h: 10,
            trace_cursor: 0,
            trace_detail_open: false,
            trace_detail_scroll: 0,
            trace_detail_max_scroll: 12,
            diff_max_scroll: 0,
            scroll_glow: 0,
            followup_max_scroll: 0,
            anim_seed: 1,
            steps: Vec::new(),
            todos: Vec::new(),
            expanded_thinking: true,
            voice_cfg: VoiceConfig::default(),
            panel: ActivePanel::None,
            restored: true,
        };
        // Empty steps + keys must never panic
        assert!(!ui.handle_trace_scroll_key(&KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)));
        assert!(ui.handle_trace_scroll_key(&KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
        assert!(!ui.expanded_thinking);

        // 25 steps, 10 visible rows -> max_scroll = 15
        ui.steps = sample_steps(25);
        ui.expanded_thinking = true;
        ui.trace_max_scroll = 15;
        ui.trace_body_h = 10;
        ui.trace_cursor = 24;
        ui.trace_scroll = None;

        for code in [
            KeyCode::Home,
            KeyCode::Down,
            KeyCode::PageDown,
            KeyCode::End,
            KeyCode::Up,
            KeyCode::PageUp,
        ] {
            assert!(ui.handle_trace_scroll_key(&KeyEvent::new(code, KeyModifiers::NONE)));
            let s = ui.trace_scroll.unwrap_or(ui.trace_max_scroll);
            assert!(
                ui.trace_cursor >= s && ui.trace_cursor < s + ui.trace_body_h,
                "cursor {} outside [{s}..{}) after {code:?}",
                ui.trace_cursor,
                s + ui.trace_body_h
            );
        }
        // Enter -> detail -> PageDown -> Esc back to list
        assert!(ui.handle_trace_scroll_key(&KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
        assert!(ui.trace_detail_open);
        assert!(ui.handle_trace_scroll_key(&KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE)));
        assert!(ui.trace_detail_scroll > 0);
        assert!(ui.handle_trace_scroll_key(&KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
        assert!(!ui.trace_detail_open);
    }

    #[test]
    fn test_backend_uses_clear_linux_hotkey_badges_without_mac_symbols() {
        let mut st = make_draw_state(ActivePanel::None);
        st.steps = sample_steps(4);
        st.todos = sample_todos(3);
        let (buf, _) = render_buf(&mut st, 80, 19);
        let txt = buf_text(&buf);
        assert!(txt.contains("ctrl+o"), "expected ctrl+o badge:\n{txt}");
        assert!(txt.contains("ctrl+c"), "expected ctrl+c badge:\n{txt}");
        for bad in ["^o", "^c", "^u", "^p", "⌥", "⇧⇥"] {
            assert!(!txt.contains(bad), "unexpected legacy symbol {bad} in:\n{txt}");
        }
    }

    #[test]
    fn exit_log_preserves_multiline_bullets_and_caps_at_12_lines() {
        let strip_ansi = |s: &str| -> String {
            let mut out = String::new();
            let mut in_esc = false;
            for ch in s.chars() {
                if in_esc {
                    if ch == 'm' {
                        in_esc = false;
                    }
                } else if ch == '\x1b' {
                    in_esc = true;
                } else {
                    out.push(ch);
                }
            }
            out
        };

        let summary = "Summary header:\n- first item on disk\n- second item checked\n- third item ok";
        let data = ExitLogData {
            title: "check system",
            summary,
            changes: &["edited /etc/foo.conf".to_string()],
            executed: &[("echo ok".to_string(), 0)],
            log_path: "~/.local/state/kiko/logs/test.log",
            session_id: "k1234567",
            is_error: false,
            cancelled: false,
            done_steps: 2,
        };
        let plain: Vec<String> = format_exit_log_lines(&data, 76)
            .iter()
            .map(|l| strip_ansi(l))
            .collect();
        assert!(plain[0].contains("kiko · check system"));
        assert!(plain.iter().any(|l| l.trim() == "Summary header:"));
        assert!(plain.iter().any(|l| l.trim() == "- first item on disk"));
        assert!(plain.iter().any(|l| l.trim() == "- second item checked"));
        assert!(plain.iter().any(|l| l.trim() == "- third item ok"));
        assert!(!plain.iter().any(|l| l.contains(";;")), "unexpected ;; join: {plain:?}");
        assert!(plain.iter().any(|l| l.contains("changed:")));
        assert!(plain.iter().any(|l| l.contains("log: ~/.local/state/kiko/logs/test.log")));

        let long_summary = (1..=16)
            .map(|i| format!("line {i} details"))
            .collect::<Vec<_>>()
            .join("\n");
        let long_data = ExitLogData {
            title: "long run",
            summary: &long_summary,
            changes: &[],
            executed: &[],
            log_path: "~/.local/state/kiko/logs/long.log",
            session_id: "k7654321",
            is_error: false,
            cancelled: false,
            done_steps: 1,
        };
        let long_plain: Vec<String> = format_exit_log_lines(&long_data, 76)
            .iter()
            .map(|l| strip_ansi(l))
            .collect();
        assert!(long_plain.iter().any(|l| l.contains("(+5 more lines in log)")), "{long_plain:?}");
        assert!(long_plain.iter().any(|l| l.contains("no changes · log:")), "{long_plain:?}");
        assert!(long_plain.iter().any(|l| l.contains("session: k7654321")), "{long_plain:?}");
    }

    #[test]
    fn test_backend_v2_fullscreen_responsive_and_swarm_board() {
        // Ultrawide stretches full 180x45 (no 86-col cap!)
        let mut st = make_draw_state(ActivePanel::None);
        st.profile_tag = Some("coder".into());
        st.mode_tag = Some("architect".into());
        st.mascot_profile = MascotProfile::CoderArchitect;
        let (buf, _) = render_buf(&mut st, 180, 45);
        assert_eq!(buf[(0, 0)].symbol(), "╭");
        assert_eq!(buf[(179, 0)].symbol(), "╮");
        assert_eq!(buf[(179, 44)].symbol(), "╯");
        let txt = buf_text(&buf);
        assert!(txt.contains("coder"));
        assert!(txt.contains("architect"));

        // Trace detail wraps long multi-paragraph think entries and scrolls cleanly.
        let mut t_st = make_draw_state(ActivePanel::None);
        t_st.expanded = true;
        t_st.trace_detail_open = true;
        t_st.steps.push(StepEntry {
            kind: StepKind::Think,
            status: StepStatus::Done,
            label: "The user is describing a laptop issue where the screen blanks but cursor stays visible on lockscreen".into(),
            detail: None,
            invocation: None,
            full_output: Some((0..20).map(|i| format!("Paragraph {i}: checking logind, gnome screensaver, and suspend logs.")).collect::<Vec<_>>().join("\n\n")),
            started_at: Instant::now(),
            elapsed_ms: Some(120),
        });
        let (dbuf, dm) = render_buf(&mut t_st, 72, 16);
        let dtxt = buf_text(&dbuf);
        assert!(!dtxt.contains("(no extra output captured)"));
        assert!(dtxt.contains("Paragraph 0"));
        assert!(dm.trace_detail_max_scroll > 0);
        t_st.trace_detail_scroll = dm.trace_detail_max_scroll;
        let (dbuf2, _) = render_buf(&mut t_st, 72, 16);
        assert!(buf_text(&dbuf2).contains("Paragraph 19"));

        // Swarm Board view across desktop & narrow
        let mut board = SwarmBoard::default();
        board.title = "refactor api".into();
        board.goal = "split handlers cleanly".into();
        board.members.push(crate::swarm::SwarmMember {
            name: "coordinator".into(),
            role: "orchestrator".into(),
            model: "test".into(),
            state: crate::swarm::WorkerState::Working,
            workspace: crate::swarm::SwarmWorkspace::Inherit,
            workdir: std::path::PathBuf::from("."),
            branch: None,
            is_worktree: false,
            owned_files: Vec::new(),
            current_task: "coordinating".into(),
            current_tool: None,
            step: 0,
            max_steps: 0,
            files_changed: Vec::new(),
            started_at_unix: 0,
            last_activity_unix: 0,
            last_error: None,
        });
        board.members.push(crate::swarm::SwarmMember {
            name: "backend".into(),
            role: "api".into(),
            model: "test".into(),
            state: crate::swarm::WorkerState::Waiting,
            workspace: crate::swarm::SwarmWorkspace::Branch,
            workdir: std::path::PathBuf::from("."),
            branch: Some("kiko-swarm/backend".into()),
            is_worktree: true,
            owned_files: vec!["src/api.rs".into()],
            current_task: "split api".into(),
            current_tool: Some("edit_file".into()),
            step: 2,
            max_steps: 24,
            files_changed: vec!["src/api.rs".into()],
            started_at_unix: 0,
            last_activity_unix: 0,
            last_error: None,
        });
        board.post("coordinator", "@backend split src/api.rs");
        board.post("backend", "@coordinator done");

        st.swarm_snapshot = Some(board);
        st.swarm_ui.open = true;
        for (w, h) in [(120, 35), (80, 24), (56, 18), (44, 14)] {
            let (sbuf, _) = render_buf(&mut st, w, h);
            let stxt = buf_text(&sbuf);
            assert!(stxt.contains("swarm"), "missing swarm badge at {w}x{h}");
            if w >= 56 {
                assert!(stxt.contains("backend"), "missing worker name at {w}x{h}: {stxt}");
            }
        }

        // Tiny terminal shows clean notice instead of panicking
        let (tbuf, _) = render_buf(&mut st, 30, 8);
        assert!(buf_text(&tbuf).contains("terminal too small"));
    }

    #[test]
    fn keycap_footer_shows_version_when_room_allows() {
        let ver = format!("v{}", env!("CARGO_PKG_VERSION"));
        let wide = render_keycap_footer(&[("ctrl+o", "trace"), ("ctrl+c", "cancel")], 76);
        let wide_txt: String = wide.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(wide_txt.ends_with(&ver), "expected {ver} at end of {wide_txt:?}");
        assert!(wide_txt.width() <= 76);

        let narrow = render_keycap_footer(&[("ctrl+o", "trace"), ("ctrl+c", "cancel")], 20);
        let narrow_txt: String = narrow.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(narrow_txt.width() <= 20);
        assert!(!narrow_txt.contains(&ver), "unexpected {ver} on narrow {narrow_txt:?}");
    }

    #[test]
    fn test_backend_extreme_scales_keep_rounded_borders_intact() {
        let mut st = make_draw_state(ActivePanel::None);
        st.agent_profile = AgentProfile::Coder;
        st.profile_tag = Some("coder".to_string());
        st.mode_tag = Some("build".to_string());
        st.mascot_profile = MascotProfile::CoderBuild;
        st.mood = MascotMood::Thinking;
        st.steps.push(StepEntry {
            kind: StepKind::Think,
            status: StepStatus::Active,
            label: "thinking...".into(),
            detail: None,
            invocation: None,
            full_output: None,
            started_at: Instant::now(),
            elapsed_ms: None,
        });
        for &(w, h) in &[(34, 10), (40, 12), (54, 14), (80, 24), (120, 36), (180, 50)] {
            let (buf, _) = render_buf(&mut st, w, h);
            assert_rounded_border(&buf, w, h);
        }
    }

    #[test]
    fn test_backend_coder_workspace_keeps_chat_visible_while_thinking() {
        let mut st = make_draw_state(ActivePanel::None);
        st.agent_profile = AgentProfile::Coder;
        st.profile_tag = Some("coder".to_string());
        st.mode_tag = Some("build".to_string());
        st.mood = MascotMood::Thinking;
        st.chat_turns = vec![
            kiko_protocol::ChatTurnDto {
                user_text: "add unit tests for parser".into(),
                assistant_summary: Some("Added 4 parser tests and verified cargo test.".into()),
                worked_secs: 9,
                steps_count: 5,
                interrupted: false,
            },
            kiko_protocol::ChatTurnDto {
                user_text: "now refactor error enum".into(),
                assistant_summary: None,
                worked_secs: 0,
                steps_count: 0,
                interrupted: false,
            },
        ];
        st.steps.push(StepEntry {
            kind: StepKind::Think,
            status: StepStatus::Active,
            label: "thinking...".into(),
            detail: None,
            invocation: None,
            full_output: None,
            started_at: Instant::now(),
            elapsed_ms: None,
        });
        let (buf, _) = render_buf(&mut st, 100, 26);
        assert_rounded_border(&buf, 100, 26);
        let txt = buf_text(&buf);
        assert!(txt.contains("add unit tests"), "prior user turn disappeared while thinking");
        assert!(txt.contains("now refactor error enum"), "active user prompt disappeared while thinking");
        assert!(txt.contains("thinking..."), "live thinking row missing");
    }

    #[test]
    fn test_backend_followup_sticky_bottom_autoscroll() {
        let turns: Vec<kiko_protocol::ChatTurnDto> = (0..12)
            .map(|i| kiko_protocol::ChatTurnDto {
                user_text: format!("question number {i:02}"),
                assistant_summary: Some(format!("answer number {i:02} with details.")),
                worked_secs: 2,
                steps_count: 1,
                interrupted: false,
            })
            .collect();
        let mut st = make_draw_state(ActivePanel::FollowUp {
            summary: "answer number 11 with details.".into(),
            next_tip: None,
            is_error: false,
            summary_scroll: None,
            input: PromptLineState::default(),
        });
        st.chat_turns = turns;
        let (buf, m) = render_buf(&mut st, 80, 19);
        assert_rounded_border(&buf, 80, 19);
        assert!(m.followup_max_scroll > 0);
        let txt = buf_text(&buf);
        assert!(txt.contains("answer number 11"), "sticky-bottom must show latest turn");
    }

    #[test]
    fn test_v260_swarm_split_pane_tabs_and_no_dup_trace_hint() {
        let mut st = make_draw_state(ActivePanel::None);
        st.todos = vec![
            TodoItem { text: "audit mascot".into(), status: TodoStatus::Done },
            TodoItem { text: "build swarm ui".into(), status: TodoStatus::InProgress },
        ];
        let (buf, _) = render_buf(&mut st, 80, 24);
        assert_rounded_border(&buf, 80, 24);
        let txt = buf_text(&buf);
        assert_eq!(txt.matches("ctrl+o").count(), 0, "todo strip must not duplicate ctrl+o trace hint");

        let mut board = SwarmBoard::default();
        board.title = "v2.6 swarm".into();
        board.goal = "parallel audit".into();
        board.members.push(crate::swarm::SwarmMember {
            name: "coordinator".into(),
            role: "orchestrator".into(),
            model: "m".into(),
            state: crate::swarm::WorkerState::Working,
            workspace: crate::swarm::SwarmWorkspace::Inherit,
            workdir: std::path::PathBuf::from("."),
            branch: None,
            is_worktree: false,
            owned_files: Vec::new(),
            current_task: "lead".into(),
            current_tool: None,
            step: 0,
            max_steps: 0,
            files_changed: Vec::new(),
            started_at_unix: 0,
            last_activity_unix: 0,
            last_error: None,
        });
        board.members.push(crate::swarm::SwarmMember {
            name: "auditor".into(),
            role: "tui".into(),
            model: "m".into(),
            state: crate::swarm::WorkerState::Working,
            workspace: crate::swarm::SwarmWorkspace::Branch,
            workdir: std::path::PathBuf::from("."),
            branch: Some("kiko-swarm/auditor".into()),
            is_worktree: true,
            owned_files: vec!["src/tui/mod.rs".into()],
            current_task: "check borders".into(),
            current_tool: Some("read_file".into()),
            step: 4,
            max_steps: 24,
            files_changed: vec!["src/tui/mod.rs".into()],
            started_at_unix: 0,
            last_activity_unix: 0,
            last_error: None,
        });
        board.append_log("auditor", "tool_done", "read_file", Some("ok".into()), None);
        board.post_kind("coordinator", "@auditor inspect borders", crate::swarm::SwarmPostKind::Brief, "main");
        board.file_claims.insert("src/tui/mod.rs".into(), "auditor".into());

        st.swarm_snapshot = Some(board);
        st.swarm_ui.open = true;
        for tab in [swarm_ui::SwarmViewTab::Board, swarm_ui::SwarmViewTab::Agents, swarm_ui::SwarmViewTab::Overview] {
            st.swarm_ui.tab = tab;
            let (sbuf, _) = render_buf(&mut st, 120, 32);
            assert_rounded_border(&sbuf, 120, 32);
            let stxt = buf_text(&sbuf);
            assert!(stxt.contains("auditor"), "wide split-pane missing roster at {tab:?}");
            assert!(!stxt.contains("ctrl+b close"), "must not duplicate ctrl+b close + esc");
        }
    }

    #[test]
    fn test_v260_mascot_large_on_80x24_and_monotonic_todos() {
        let mut st = make_draw_state(ActivePanel::None);
        st.mood = MascotMood::Thinking;
        let (buf80, _) = render_buf(&mut st, 80, 24);
        assert_rounded_border(&buf80, 80, 24);
        // Large tier stage width is 26 inside outer border (col 78 is right border, inner ends at 77).
        let txt80 = buf_text(&buf80);
        assert!(txt80.contains("thinking") || txt80.contains("reasoning") || txt80.contains("analyzing") || txt80.contains("evaluating") || txt80.contains("synthesizing") || txt80.contains("calculating") || txt80.contains("deciphering") || txt80.contains("untangling") || txt80.contains("weighing") || txt80.contains("tracing") || txt80.contains("resolving") || txt80.contains("sorting") || txt80.contains("parsing") || txt80.contains("checking") || txt80.contains("distilling") || txt80.contains("figuring"), "80x24 mascot caption missing: {txt80}");

        // Monotonic behavior across h = 13..16 with todos: taller terminal never crashes or corrupts borders.
        st.todos = vec![TodoItem { text: "step 1".into(), status: TodoStatus::InProgress }];
        for h in 13..=16u16 {
            let (b, _) = render_buf(&mut st, 80, h);
            assert_rounded_border(&b, 80, h);
        }
    }
}
