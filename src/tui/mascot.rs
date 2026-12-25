use crate::config::UiTheme;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

pub const MASCOT_STAGE_WIDTH: u16 = 18;
pub const MASCOT_WIDE_STAGE_WIDTH: u16 = 22;
pub const MASCOT_HEIGHT: u16 = 5;
pub const MASCOT_WIDE_HEIGHT: u16 = 7;
pub const MASCOT_WALKER_WIDTH: usize = 8;

/// Distinct mascot silhouette and animation behavior decoupled from user `UiTheme` colors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MascotProfile {
    #[default]
    Assistant,
    CoderBuild,
    CoderArchitect,
    Research,
    Swarm,
}

impl MascotProfile {
    /// Harmonized `(body, eyes, feet)` colors taken from the user's chosen `UiTheme`.
    pub fn theme_palette(self, theme: UiTheme) -> (Color, Color, Color) {
        let ((br, bg, bb), (er, eg, eb), (fr, fg, fb)) = theme.palette();
        (Color::Rgb(br, bg, bb), Color::Rgb(er, eg, eb), Color::Rgb(fr, fg, fb))
    }

    pub fn rgb_palette(self, theme: UiTheme) -> ((u8, u8, u8), (u8, u8, u8), (u8, u8, u8)) {
        theme.palette()
    }
}

fn theme_face_bg(theme: UiTheme) -> Color {
    let (r, g, b) = theme.theme_palette().face_bg;
    Color::Rgb(r, g, b)
}

fn tint_rgb(c: (u8, u8, u8), amt: f32) -> (u8, u8, u8) {
    let r = c.0 as f32 + (255.0 - c.0 as f32) * amt;
    let g = c.1 as f32 + (255.0 - c.1 as f32) * amt;
    let b = c.2 as f32 + (255.0 - c.2 as f32) * amt;
    (r.clamp(0.0, 255.0) as u8, g.clamp(0.0, 255.0) as u8, b.clamp(0.0, 255.0) as u8)
}

fn shade_rgb(c: (u8, u8, u8), amt: f32) -> (u8, u8, u8) {
    let f = (1.0 - amt).clamp(0.0, 1.0);
    (
        (c.0 as f32 * f).clamp(0.0, 255.0) as u8,
        (c.1 as f32 * f).clamp(0.0, 255.0) as u8,
        (c.2 as f32 * f).clamp(0.0, 255.0) as u8,
    )
}

fn color_to_rgb(c: Color) -> (u8, u8, u8) {
    match c {
        Color::Rgb(r, g, b) => (r, g, b),
        _ => (200, 200, 220),
    }
}

/// Optional RGBA-like pixel grid rendered cleanly via Unicode half-blocks (`▀`, `▄`, `█`).
/// Every output character has exact display width 1 across all terminals.
struct PixelGrid {
    w: usize,
    h: usize,
    px: Vec<Option<(u8, u8, u8)>>,
}

impl PixelGrid {
    fn new(w: usize, h: usize) -> Self {
        Self {
            w,
            h,
            px: vec![None; w * h],
        }
    }

    fn set(&mut self, x: isize, y: isize, col: (u8, u8, u8)) {
        if x >= 0 && y >= 0 && (x as usize) < self.w && (y as usize) < self.h {
            self.px[(y as usize) * self.w + (x as usize)] = Some(col);
        }
    }

    fn fill_rect(&mut self, x: usize, y: usize, rw: usize, rh: usize, col: (u8, u8, u8)) {
        for dy in 0..rh {
            for dx in 0..rw {
                self.set((x + dx) as isize, (y + dy) as isize, col);
            }
        }
    }

    fn get(&self, x: usize, y: usize) -> Option<(u8, u8, u8)> {
        if x < self.w && y < self.h {
            self.px[y * self.w + x]
        } else {
            None
        }
    }

    fn to_ratatui_lines(&self, left_pad: usize) -> Vec<Line<'static>> {
        let rows = (self.h + 1) / 2;
        let mut out = Vec::with_capacity(rows);
        for ry in 0..rows {
            let mut spans: Vec<Span<'static>> = Vec::with_capacity(self.w + 1);
            if left_pad > 0 {
                spans.push(Span::raw(" ".repeat(left_pad)));
            }
            let mut x = 0;
            while x < self.w {
                let top = self.get(x, ry * 2);
                let bot = self.get(x, ry * 2 + 1);
                let (ch, fg, bg) = match (top, bot) {
                    (None, None) => (' ', None, None),
                    (Some(t), Some(b)) if t == b => ('█', Some(t), None),
                    (Some(t), Some(b)) => ('▀', Some(t), Some(b)),
                    (Some(t), None) => ('▀', Some(t), None),
                    (None, Some(b)) => ('▄', Some(b), None),
                };
                // Merge consecutive identical-style characters into one Span to reduce allocations.
                let mut run = String::new();
                run.push(ch);
                let mut nx = x + 1;
                while nx < self.w {
                    let nt = self.get(nx, ry * 2);
                    let nb = self.get(nx, ry * 2 + 1);
                    let (nch, nfg, nbg) = match (nt, nb) {
                        (None, None) => (' ', None, None),
                        (Some(t), Some(b)) if t == b => ('█', Some(t), None),
                        (Some(t), Some(b)) => ('▀', Some(t), Some(b)),
                        (Some(t), None) => ('▀', Some(t), None),
                        (None, Some(b)) => ('▄', Some(b), None),
                    };
                    if nfg == fg && nbg == bg {
                        run.push(nch);
                        nx += 1;
                    } else {
                        break;
                    }
                }
                let mut st = Style::default();
                if let Some((r, g, b)) = fg {
                    st = st.fg(Color::Rgb(r, g, b));
                }
                if let Some((r, g, b)) = bg {
                    st = st.bg(Color::Rgb(r, g, b));
                }
                spans.push(Span::styled(run, st));
                x = nx;
            }
            out.push(Line::from(spans));
        }
        out
    }

    fn to_ansi_rows(&self, base_bg: Option<(u8, u8, u8)>) -> Vec<String> {
        let rows = (self.h + 1) / 2;
        let bg_reset = match base_bg {
            Some((r, g, b)) => format!("\x1b[48;2;{r};{g};{b}m"),
            None => "\x1b[49m".to_string(),
        };
        let mut out = Vec::with_capacity(rows);
        for ry in 0..rows {
            let mut line = String::new();
            let mut last_fg: Option<(u8, u8, u8)> = None;
            let mut last_bg: Option<(u8, u8, u8)> = None;
            let mut bg_active = false;
            for x in 0..self.w {
                let top = self.get(x, ry * 2);
                let bot = self.get(x, ry * 2 + 1);
                let (ch, fg, bg) = match (top, bot) {
                    (None, None) => (' ', None, None),
                    (Some(t), Some(b)) if t == b => ('█', Some(t), None),
                    (Some(t), Some(b)) => ('▀', Some(t), Some(b)),
                    (Some(t), None) => ('▀', Some(t), None),
                    (None, Some(b)) => ('▄', Some(b), None),
                };
                if fg != last_fg {
                    if let Some((r, g, b)) = fg {
                        line.push_str(&format!("\x1b[38;2;{r};{g};{b}m"));
                    } else {
                        line.push_str("\x1b[39m");
                    }
                    last_fg = fg;
                }
                if bg != last_bg || (bg.is_none() && bg_active) {
                    if let Some((r, g, b)) = bg {
                        line.push_str(&format!("\x1b[48;2;{r};{g};{b}m"));
                        bg_active = true;
                    } else {
                        line.push_str(&bg_reset);
                        bg_active = false;
                    }
                    last_bg = bg;
                }
                line.push(ch);
            }
            line.push_str(&format!("\x1b[0m{bg_reset}"));
            out.push(line);
        }
        out
    }
}

pub const THINKING_VERBS: &[&str] = &[
    "thinking",
    "pondering",
    "cogitating",
    "ruminating",
    "mulling",
    "musing",
    "deliberating",
    "noodling",
    "percolating",
    "simmering",
    "brewing",
    "steeping",
    "marinating",
    "distilling",
    "synthesizing",
    "calculating",
    "computing",
    "reasoning",
    "analyzing",
    "evaluating",
    "deciphering",
    "decoding",
    "untangling",
    "unraveling",
    "crystallizing",
    "tinkering",
    "crafting",
    "forging",
    "weaving",
    "conjuring",
    "hatching",
    "cooking",
    "crunching",
    "figuring",
    "tracing",
    "resolving",
    "parsing",
    "sorting",
    "weighing",
    "spindling",
    "finagling",
    "wrangling",
    "dillydallying",
    "meandering",
    "ideating",
];

pub const PLANNING_VERBS: &[&str] = &[
    "planning",
    "mapping",
    "scoping",
    "outlining",
    "charting",
    "drafting",
    "framing",
    "structuring",
    "blueprinting",
    "sequencing",
    "organizing",
    "architecting",
    "strategizing",
    "decomposing",
    "scheduling",
    "staging",
    "diagramming",
    "sketching",
    "plotting",
    "ordering",
    "laying out",
    "sizing up",
    "breaking down",
    "mapping out",
];

pub const SEARCHING_VERBS: &[&str] = &[
    "searching",
    "scanning",
    "scouting",
    "digging",
    "foraging",
    "spelunking",
    "sifting",
    "probing",
    "trawling",
    "hunting",
    "looking up",
    "crawling",
    "indexing",
    "triangulating",
];

pub const READING_VERBS: &[&str] = &[
    "reading",
    "skimming",
    "perusing",
    "studying",
    "absorbing",
    "scanning",
    "digesting",
    "reviewing",
    "browsing",
    "inspecting",
];

pub const WORKING_VERBS: &[&str] = &[
    "running",
    "checking",
    "inspecting",
    "probing",
    "verifying",
    "auditing",
    "measuring",
    "testing",
    "executing",
    "diagnosing",
    "querying",
    "polling",
];

pub const ASKING_QUIPS: &[&str] = &[
    "your call",
    "pick one",
    "choose",
    "up to you",
    "your pick",
    "decide",
];

pub const CONFIRM_QUIPS: &[&str] = &[
    "run it?",
    "go ahead?",
    "proceed?",
    "ok to run?",
    "confirm?",
];

pub const LISTENING_QUIPS: &[&str] = &["listening", "recording", "all ears"];

pub const TESTING_VERBS: &[&str] = &[
    "playtesting",
    "clicking",
    "probing ui",
    "checking dom",
    "verifying",
];

pub const SWARM_VERBS: &[&str] = &[
    "swarming",
    "coordinating",
    "syncing",
    "delegating",
];

pub const SUCCESS_QUIPS: &[&str] = &["done!", "all set", "ready", "finished!", "sorted!", "done!"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MascotMood {
    Idle,
    Thinking,
    Planning,
    Searching,
    Reading,
    Working,
    Testing,
    Swarm,
    Listening,
    Asking,
    Confirm,
    Success,
    Error,
}

impl MascotMood {
    pub fn accent(self) -> Color {
        match self {
            MascotMood::Idle => Color::Rgb(148, 163, 184),
            MascotMood::Thinking => Color::Rgb(192, 132, 252),
            MascotMood::Planning => Color::Rgb(165, 180, 252),
            MascotMood::Searching => Color::Rgb(56, 189, 248),
            MascotMood::Reading => Color::Rgb(103, 232, 249),
            MascotMood::Working => Color::Rgb(56, 189, 248),
            MascotMood::Testing => Color::Rgb(52, 211, 153),
            MascotMood::Swarm => Color::Rgb(192, 132, 252),
            MascotMood::Listening => Color::Rgb(244, 114, 182),
            MascotMood::Asking => Color::Rgb(192, 132, 252),
            MascotMood::Confirm => Color::Rgb(245, 158, 11),
            MascotMood::Success => Color::Rgb(74, 222, 128),
            MascotMood::Error => Color::Rgb(248, 113, 113),
        }
    }

    pub fn is_animated_caption(self) -> bool {
        matches!(
            self,
            MascotMood::Thinking
                | MascotMood::Planning
                | MascotMood::Searching
                | MascotMood::Reading
                | MascotMood::Working
                | MascotMood::Testing
                | MascotMood::Swarm
                | MascotMood::Listening
        )
    }

    fn palette(self) -> (Color, Color, Color) {
        match self {
            MascotMood::Thinking | MascotMood::Asking | MascotMood::Swarm => (
                Color::Rgb(126, 112, 178),
                Color::Rgb(192, 132, 252),
                Color::Rgb(248, 244, 255),
            ),
            MascotMood::Testing => (
                Color::Rgb(46, 148, 112),
                Color::Rgb(52, 211, 153),
                Color::Rgb(236, 253, 245),
            ),
            MascotMood::Planning => (
                Color::Rgb(110, 114, 232),
                Color::Rgb(165, 180, 252),
                Color::Rgb(245, 247, 255),
            ),
            MascotMood::Searching | MascotMood::Working => (
                Color::Rgb(62, 132, 182),
                Color::Rgb(56, 189, 248),
                Color::Rgb(240, 249, 255),
            ),
            MascotMood::Reading => (
                Color::Rgb(52, 148, 166),
                Color::Rgb(103, 232, 249),
                Color::Rgb(236, 254, 255),
            ),
            MascotMood::Listening => (
                Color::Rgb(172, 86, 140),
                Color::Rgb(244, 114, 182),
                Color::Rgb(255, 241, 242),
            ),
            MascotMood::Confirm => (
                Color::Rgb(190, 126, 30),
                Color::Rgb(245, 158, 11),
                Color::Rgb(255, 251, 235),
            ),
            MascotMood::Success => (
                Color::Rgb(74, 222, 128),
                Color::Rgb(74, 222, 128),
                Color::Rgb(240, 253, 244),
            ),
            MascotMood::Error => (
                Color::Rgb(248, 113, 113),
                Color::Rgb(248, 113, 113),
                Color::Rgb(254, 242, 242),
            ),
            MascotMood::Idle => (
                Color::Rgb(148, 163, 184),
                Color::Rgb(148, 163, 184),
                Color::Rgb(226, 232, 240),
            ),
        }
    }

    fn face_str(self, tick: usize, seed: usize) -> &'static str {
        const WIN: usize = 44;
        let window = tick / WIN;
        let local = tick % WIN;

        match self {
            MascotMood::Idle => {
                if local < 26 {
                    return match local {
                        19 | 20 => "·‿·",
                        _ => "•‿•",
                    };
                }
                let step = (local - 26) / 3;
                match gesture_pick(seed, window, 1, 4) {
                    0 => ["•‿•", "•‿-", "•‿-", "•‿•", "·‿·", "•‿•"][step % 6],
                    1 => ["•‿•", "◄‿◄", "◄‿◄", "•‿•", "►‿►", "•‿•"][step % 6],
                    2 => ["•‿•", "·‿·", "-‿-", "·‿·", "•‿•", "•‿•"][step % 6],
                    _ => ["•‿•", "◠‿◠", "^‿^", "^‿^", "◠‿◠", "•‿•"][step % 6],
                }
            }
            MascotMood::Thinking => {
                if local < 24 {
                    return match local {
                        17 | 18 => "·_·",
                        _ => "•_•",
                    };
                }
                let step = (local - 24) / 3;
                match gesture_pick(seed, window, 2, 5) {
                    0 => ["◔_◔", "◕_◕", "◕_◕", "◔_◔", "◔_◔", "•_•"][step % 6],
                    1 => ["◄_◄", "◄_•", "•_•", "•_►", "►_►", "•_•"][step % 6],
                    2 => ["◦_◦", "✧_✧", "✦_✦", "✧_✧", "^‿^", "•_•"][step % 6],
                    3 => ["·_·", "-_-", "-_-", "·_·", "•_•", "·_·"][step % 6],
                    _ => ["•_~", "•_~", "•_•", "◔_◔", "•‿•", "•_•"][step % 6],
                }
            }
            MascotMood::Planning => {
                if local < 24 {
                    return match local {
                        18 => "·_·",
                        _ => "•_•",
                    };
                }
                let step = (local - 24) / 3;
                match gesture_pick(seed, window, 3, 4) {
                    0 => ["◒_◒", "◐_◐", "◓_◓", "◑_◑", "◒_◒", "•_•"][step % 6],
                    1 => ["▪_▪", "▫_▪", "▪_▫", "■_■", "▪_▪", "•_•"][step % 6],
                    2 => ["^_•", "^_•", "•_^", "•_^", "^‿^", "•_•"][step % 6],
                    _ => ["–_–", "–_–", "◔_◔", "◔_◔", "–_–", "•_•"][step % 6],
                }
            }
            MascotMood::Searching => {
                let step = (tick / 3) % 8;
                if local < 16 {
                    return match step {
                        0 | 1 => "◄_◄",
                        2 => "•_•",
                        3 | 4 => "►_►",
                        5 => "•_•",
                        6 => "◎_◎",
                        _ => "•_•",
                    };
                }
                let gstep = (local - 16) / 3;
                match gesture_pick(seed, window, 4, 4) {
                    0 => ["◄_◄", "◄_•", "•_•", "•_►", "►_►", "•_•"][gstep % 6],
                    1 => ["◦_◦", "○_○", "◉_◉", "✦_✦", "◉_◉", "•_•"][gstep % 6],
                    2 => ["◔_◔", "◎_◎", "◎_◎", "◔_◔", "·_·", "•_•"][gstep % 6],
                    _ => ["◄_◄", "•_•", "►_►", "✧_✧", "•_•", "•_•"][gstep % 6],
                }
            }
            MascotMood::Reading => match (tick / 3) % 10 {
                0 | 1 => "◄_◄",
                2 | 3 => "•_•",
                4 | 5 => "►_►",
                6 => "·_·",
                7 | 8 => "◄_◄",
                _ => "◔_◔",
            },
            MascotMood::Working => {
                if local < 24 {
                    return match local {
                        16 | 17 => "·_·",
                        _ => "▪_▪",
                    };
                }
                let step = (local - 24) / 3;
                match gesture_pick(seed, window, 5, 4) {
                    0 => ["▪_▪", "■_▪", "■_■", "▪_■", "▪_▪", "•_•"][step % 6],
                    1 => ["•_•", "◄_◄", "•_•", "►_►", "•_•", "▪_▪"][step % 6],
                    2 => ["-_-", "·_·", "-_-", "•‿•", "•‿•", "▪_▪"][step % 6],
                    _ => ["✧_✧", "✦_✦", "✦_✦", "✧_✧", "◦_◦", "▪_▪"][step % 6],
                }
            }
            MascotMood::Testing => match (tick / 3) % 6 {
                0 => "◈_◈",
                1 | 2 => "◄_►",
                3 => "◎_◎",
                4 => "•‿•",
                _ => "·_·",
            },
            MascotMood::Swarm => match (tick / 3) % 6 {
                0 | 1 => "✦‿✦",
                2 => "•‿•",
                3 => "►‿►",
                4 => "◄‿◄",
                _ => "✧‿✧",
            },
            MascotMood::Listening => match tick % 24 {
                18 | 19 => "·‿·",
                0..=5 | 12..=15 => "◉‿◉",
                _ => "◔‿◔",
            },
            MascotMood::Asking => {
                if local < 26 {
                    return match local {
                        18 | 19 => "·‿·",
                        _ => "•‿•",
                    };
                }
                let step = (local - 26) / 3;
                match gesture_pick(seed, window, 6, 4) {
                    0 => ["•‿-", "•‿-", "•‿•", "·‿·", "•‿•", "•‿•"][step % 6],
                    1 => ["◄‿◄", "•‿•", "►‿►", "•‿•", "•‿•", "•‿•"][step % 6],
                    2 => ["^‿^", "◠‿◠", "^‿^", "•‿•", "•‿•", "•‿•"][step % 6],
                    _ => ["·‿·", "-‿-", "-‿-", "·‿·", "•‿•", "•‿•"][step % 6],
                }
            }
            MascotMood::Confirm => match tick % 40 {
                18 | 19 => "·_·",
                26..=31 => "◎_◎",
                _ => "◉_◉",
            },
            MascotMood::Success => {
                if local < 26 {
                    return match local {
                        19 | 20 => "◠‿◠",
                        _ => "^‿^",
                    };
                }
                let step = (local - 26) / 3;
                match gesture_pick(seed, window, 7, 4) {
                    0 => ["^‿^", "◠‿◠", "^‿^", "◠‿◠", "^‿^", "^‿^"][step % 6],
                    1 => ["^‿-", "^‿-", "^‿^", "◠‿◠", "^‿^", "^‿^"][step % 6],
                    2 => ["✧‿✧", "✦‿✦", "✦‿✦", "✧‿✧", "^‿^", "^‿^"][step % 6],
                    _ => ["◠‿◠", "◠‿◠", "^‿^", "^‿^", "◠‿◠", "^‿^"][step % 6],
                }
            }
            MascotMood::Error => match tick % 40 {
                20 | 21 => "·_·",
                _ => "×_×",
            },
        }
    }
}

/// Eye animation state shared across all 3 half-block pixel tiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EyeState {
    Normal,
    Blink,
    LookLeft,
    LookRight,
    LookUp,
    Happy,
    WinkRight,
    Wide,
    Focus,
    ErrorX,
}

fn eye_state(mood: MascotMood, tick: usize, seed: usize) -> EyeState {
    const WIN: usize = 44;
    let window = tick / WIN;
    let local = tick % WIN;
    match mood {
        MascotMood::Idle => {
            if local == 19 || local == 20 {
                return EyeState::Blink;
            }
            if local < 28 {
                return EyeState::Normal;
            }
            match gesture_pick(seed, window, 11, 4) {
                0 => if (local - 28) < 6 { EyeState::WinkRight } else { EyeState::Normal },
                1 => match ((local - 28) / 4) % 3 {
                    0 => EyeState::LookLeft,
                    1 => EyeState::LookRight,
                    _ => EyeState::Normal,
                },
                2 => if (local - 28) < 7 { EyeState::Happy } else { EyeState::Normal },
                _ => if (local - 28) < 4 { EyeState::Blink } else { EyeState::Normal },
            }
        }
        MascotMood::Thinking => {
            if local == 18 || local == 19 {
                return EyeState::Blink;
            }
            match (tick / 5) % 6 {
                0 | 1 => EyeState::LookUp,
                2 => EyeState::LookLeft,
                3 | 4 => EyeState::LookRight,
                _ => EyeState::Normal,
            }
        }
        MascotMood::Planning => match (tick / 5) % 5 {
            0 | 1 => EyeState::Focus,
            2 => EyeState::LookLeft,
            3 => EyeState::LookRight,
            _ => EyeState::LookUp,
        },
        MascotMood::Searching => match (tick / 3) % 6 {
            0 | 1 => EyeState::LookLeft,
            2 => EyeState::Wide,
            3 | 4 => EyeState::LookRight,
            _ => EyeState::Normal,
        },
        MascotMood::Reading => match (tick / 3) % 8 {
            0 | 1 => EyeState::LookLeft,
            2 | 3 => EyeState::Normal,
            4 | 5 => EyeState::LookRight,
            6 => EyeState::Blink,
            _ => EyeState::LookLeft,
        },
        MascotMood::Working => match (tick / 4) % 6 {
            0 | 1 | 2 => EyeState::Focus,
            3 => EyeState::LookLeft,
            4 => EyeState::LookRight,
            _ => EyeState::Blink,
        },
        MascotMood::Testing => match (tick / 3) % 5 {
            0 => EyeState::Wide,
            1 => EyeState::LookLeft,
            2 => EyeState::LookRight,
            3 => EyeState::Happy,
            _ => EyeState::Focus,
        },
        MascotMood::Swarm => match (tick / 3) % 5 {
            0 | 1 => EyeState::Happy,
            2 => EyeState::LookRight,
            3 => EyeState::LookLeft,
            _ => EyeState::Wide,
        },
        MascotMood::Listening => match (tick / 4) % 4 {
            0 | 1 => EyeState::Wide,
            2 => EyeState::Happy,
            _ => EyeState::Normal,
        },
        MascotMood::Asking => {
            if local == 20 {
                EyeState::Blink
            } else if local >= 30 && local < 38 {
                EyeState::LookLeft
            } else {
                EyeState::Wide
            }
        }
        MascotMood::Confirm => if (tick / 8) % 2 == 0 { EyeState::Wide } else { EyeState::Focus },
        MascotMood::Success => if local == 20 { EyeState::Normal } else { EyeState::Happy },
        MascotMood::Error => if local == 21 { EyeState::Blink } else { EyeState::ErrorX },
    }
}

fn effective_role(mood: MascotMood, profile: MascotProfile) -> MascotProfile {
    if mood == MascotMood::Searching && profile == MascotProfile::Assistant {
        MascotProfile::Research
    } else if mood == MascotMood::Swarm {
        MascotProfile::Swarm
    } else {
        profile
    }
}

fn draw_large_mascot(
    mood: MascotMood,
    profile: MascotProfile,
    theme: UiTheme,
    tick: usize,
    seed: usize,
) -> PixelGrid {
    let role = effective_role(mood, profile);
    let (body_rgb, eye_base, feet_rgb) = role.rgb_palette(theme);
    let body = body_rgb;
    let hi = tint_rgb(body_rgb, 0.28);
    let sh = shade_rgb(body_rgb, 0.28);
    let visor = color_to_rgb(theme_face_bg(theme));
    let eye = match mood {
        MascotMood::Error | MascotMood::Success | MascotMood::Listening => {
            color_to_rgb(mood.accent())
        }
        _ => eye_base,
    };
    let cheek = match mood {
        MascotMood::Success | MascotMood::Idle | MascotMood::Listening => tint_rgb(eye, 0.15),
        _ => shade_rgb(eye, 0.45),
    };
    let glint = tint_rgb(eye, 0.42);
    let mut g = PixelGrid::new(16, 12);

    let bob: isize = match mood {
        MascotMood::Success => if (tick / 4) % 4 == 1 { -1 } else { 0 },
        MascotMood::Listening => if (tick / 5) % 2 == 1 { -1 } else { 0 },
        _ => 0,
    };
    let by = 2 + bob;

    // Headgear (y = 0..2 shifted by bob)
    match role {
        MascotProfile::Assistant => {
            g.set(7, by - 1, sh);
            g.set(8, by - 1, sh);
            let bud = if (tick / 6) % 2 == 0 { glint } else { eye };
            g.set(7, by - 2, bud);
            g.set(8, by - 2, bud);
        }
        MascotProfile::CoderBuild => {
            g.fill_rect(3, (by - 1).max(0) as usize, 10, 1, hi);
            g.set(2, by - 1, body);
            g.set(13, by - 1, body);
            g.set(3, by - 2, eye);
            g.set(12, by - 2, eye);
        }
        MascotProfile::CoderArchitect => {
            g.fill_rect(4, (by - 1).max(0) as usize, 8, 1, hi);
            g.set(4, by - 2, eye);
            g.set(7, by - 2, glint);
            g.set(8, by - 2, glint);
            g.set(11, by - 2, eye);
        }
        MascotProfile::Research => {
            let pulse = if (tick / 4) % 2 == 0 { glint } else { eye };
            g.fill_rect(2, (by - 1).max(0) as usize, 3, 1, body);
            g.fill_rect(11, (by - 1).max(0) as usize, 3, 1, body);
            g.set(2, by - 2, pulse);
            g.set(13, by - 2, pulse);
            g.set(7, by - 1, sh);
            g.set(8, by - 1, sh);
        }
        MascotProfile::Swarm => {
            let p1 = if (tick / 3) % 3 == 0 { glint } else { eye };
            let p2 = if (tick / 3) % 3 == 1 { glint } else { eye };
            let p3 = if (tick / 3) % 3 == 2 { glint } else { eye };
            g.set(3, by - 1, body);
            g.set(3, by - 2, p1);
            g.set(7, by - 1, body);
            g.set(8, by - 1, body);
            g.set(7, by - 2, p2);
            g.set(12, by - 1, body);
            g.set(12, by - 2, p3);
        }
    }

    // Rounded chassis with top specular highlight and dark bottom bezel
    g.fill_rect(2, by as usize, 12, 1, hi);
    g.fill_rect(1, (by + 1) as usize, 14, 6, body);
    g.fill_rect(1, (by + 6) as usize, 14, 1, sh);
    g.fill_rect(2, (by + 7) as usize, 12, 1, sh);

    // Side ear tabs
    g.fill_rect(0, (by + 2) as usize, 1, 3, sh);
    g.fill_rect(15, (by + 2) as usize, 1, 3, sh);

    // Recessed dark visor
    g.fill_rect(2, (by + 1) as usize, 12, 5, visor);

    // Eyes
    let st = eye_state(mood, tick, seed);
    let dx: isize = match st {
        EyeState::LookLeft => -1,
        EyeState::LookRight => 1,
        _ => 0,
    };
    let dy: isize = match st {
        EyeState::LookUp => -1,
        _ => 0,
    };
    let lx = 4 + dx;
    let rx = 10 + dx;
    let ey = by + 2 + dy;
    match st {
        EyeState::Blink => {
            g.set(lx, ey + 1, eye);
            g.set(lx + 1, ey + 1, eye);
            g.set(rx, ey + 1, eye);
            g.set(rx + 1, ey + 1, eye);
        }
        EyeState::Happy => {
            g.set(lx, ey + 1, eye);
            g.set(lx + 1, ey, eye);
            g.set(rx, ey, eye);
            g.set(rx + 1, ey + 1, eye);
        }
        EyeState::WinkRight => {
            g.set(lx, ey, eye);
            g.set(lx + 1, ey, eye);
            g.set(lx, ey + 1, eye);
            g.set(lx + 1, ey + 1, eye);
            g.set(rx, ey + 1, eye);
            g.set(rx + 1, ey + 1, eye);
        }
        EyeState::Focus => {
            g.set(lx, ey + 1, eye);
            g.set(lx + 1, ey + 1, eye);
            g.set(rx, ey + 1, eye);
            g.set(rx + 1, ey + 1, eye);
            g.set(lx, ey, sh);
            g.set(rx + 1, ey, sh);
        }
        EyeState::Wide => {
            g.fill_rect(lx as usize, (ey).max(0) as usize, 2, 2, eye);
            g.fill_rect(rx as usize, (ey).max(0) as usize, 2, 2, eye);
            g.set(lx, ey, glint);
            g.set(rx, ey, glint);
        }
        EyeState::ErrorX => {
            g.set(lx, ey, eye);
            g.set(lx + 1, ey + 1, eye);
            g.set(rx + 1, ey, eye);
            g.set(rx, ey + 1, eye);
        }
        _ => {
            g.set(lx, ey, eye);
            g.set(lx + 1, ey, eye);
            g.set(lx, ey + 1, eye);
            g.set(lx + 1, ey + 1, eye);
            g.set(rx, ey, eye);
            g.set(rx + 1, ey, eye);
            g.set(rx, ey + 1, eye);
            g.set(rx + 1, ey + 1, eye);
            g.set(lx, ey, glint);
            g.set(rx, ey, glint);
        }
    }

    // Mouth and subtle cheeks
    match mood {
        MascotMood::Idle | MascotMood::Success | MascotMood::Asking | MascotMood::Swarm => {
            g.set(6, by + 4, eye);
            g.set(7, by + 5, eye);
            g.set(8, by + 5, eye);
            g.set(9, by + 4, eye);
            g.set(3, by + 4, cheek);
            g.set(12, by + 4, cheek);
        }
        MascotMood::Error => {
            g.set(6, by + 5, eye);
            g.set(7, by + 4, eye);
            g.set(8, by + 4, eye);
            g.set(9, by + 5, eye);
        }
        MascotMood::Listening => {
            g.set(7, by + 4, eye);
            g.set(8, by + 4, eye);
            g.set(7, by + 5, eye);
            g.set(8, by + 5, eye);
        }
        _ => {
            g.set(6, by + 4, eye);
            g.set(7, by + 4, eye);
            g.set(8, by + 4, eye);
            g.set(9, by + 4, eye);
        }
    }

    // Boots (gentle alternating step during active moods)
    let step_l = matches!(
        mood,
        MascotMood::Working | MascotMood::Searching | MascotMood::Testing | MascotMood::Listening
    ) && (tick / 4) % 2 == 0;
    let step_r = matches!(
        mood,
        MascotMood::Working | MascotMood::Searching | MascotMood::Testing | MascotMood::Listening
    ) && (tick / 4) % 2 == 1;
    let foot_y = 10;
    g.fill_rect(3, (foot_y - if step_l { 1 } else { 0 }) as usize, 3, 2, feet_rgb);
    g.fill_rect(10, (foot_y - if step_r { 1 } else { 0 }) as usize, 3, 2, feet_rgb);

    // Optional listening side waves or sparkle
    if mood == MascotMood::Listening && (tick / 3) % 2 == 0 {
        g.set(0, by + 1, glint);
        g.set(15, by + 1, glint);
    }

    g
}

fn draw_medium_mascot(
    mood: MascotMood,
    profile: MascotProfile,
    theme: UiTheme,
    tick: usize,
    seed: usize,
) -> PixelGrid {
    let role = effective_role(mood, profile);
    let (body_rgb, eye_base, feet_rgb) = role.rgb_palette(theme);
    let body = body_rgb;
    let hi = tint_rgb(body_rgb, 0.28);
    let sh = shade_rgb(body_rgb, 0.28);
    let visor = color_to_rgb(theme_face_bg(theme));
    let eye = match mood {
        MascotMood::Error | MascotMood::Success | MascotMood::Listening => {
            color_to_rgb(mood.accent())
        }
        _ => eye_base,
    };
    let glint = tint_rgb(eye, 0.42);
    let mut g = PixelGrid::new(12, 8);

    // Headgear row (y = 0)
    match role {
        MascotProfile::Assistant => {
            let bud = if (tick / 6) % 2 == 0 { glint } else { eye };
            g.set(5, 0, bud);
            g.set(6, 0, bud);
        }
        MascotProfile::CoderBuild => {
            g.fill_rect(2, 0, 8, 1, hi);
            g.set(2, 0, eye);
            g.set(9, 0, eye);
        }
        MascotProfile::CoderArchitect => {
            g.set(3, 0, eye);
            g.set(5, 0, glint);
            g.set(6, 0, glint);
            g.set(8, 0, eye);
        }
        MascotProfile::Research => {
            let pulse = if (tick / 4) % 2 == 0 { glint } else { eye };
            g.set(1, 0, pulse);
            g.set(2, 0, body);
            g.set(9, 0, body);
            g.set(10, 0, pulse);
        }
        MascotProfile::Swarm => {
            let p1 = if (tick / 3) % 3 == 0 { glint } else { eye };
            let p2 = if (tick / 3) % 3 == 1 { glint } else { eye };
            let p3 = if (tick / 3) % 3 == 2 { glint } else { eye };
            g.set(2, 0, p1);
            g.set(5, 0, p2);
            g.set(6, 0, p2);
            g.set(9, 0, p3);
        }
    }

    // Rounded chassis (y = 1..6)
    g.fill_rect(1, 1, 10, 1, hi);
    g.fill_rect(0, 2, 12, 4, body);
    g.fill_rect(1, 6, 10, 1, sh);

    // Visor screen (x=1..11, y=2..5)
    g.fill_rect(1, 2, 10, 4, visor);

    let st = eye_state(mood, tick, seed);
    let dx: isize = match st {
        EyeState::LookLeft => -1,
        EyeState::LookRight => 1,
        _ => 0,
    };
    let lx = 3 + dx;
    let rx = 7 + dx;
    match st {
        EyeState::Blink => {
            g.set(lx, 3, eye);
            g.set(lx + 1, 3, eye);
            g.set(rx, 3, eye);
            g.set(rx + 1, 3, eye);
        }
        EyeState::Happy => {
            g.set(lx, 3, eye);
            g.set(lx + 1, 2, eye);
            g.set(rx, 2, eye);
            g.set(rx + 1, 3, eye);
        }
        EyeState::WinkRight => {
            g.set(lx, 2, eye);
            g.set(lx + 1, 2, eye);
            g.set(lx, 3, eye);
            g.set(lx + 1, 3, eye);
            g.set(rx, 3, eye);
            g.set(rx + 1, 3, eye);
        }
        EyeState::Focus => {
            g.set(lx, 3, eye);
            g.set(lx + 1, 3, eye);
            g.set(rx, 3, eye);
            g.set(rx + 1, 3, eye);
        }
        EyeState::ErrorX => {
            g.set(lx, 2, eye);
            g.set(lx + 1, 3, eye);
            g.set(rx + 1, 2, eye);
            g.set(rx, 3, eye);
        }
        _ => {
            g.set(lx, 2, eye);
            g.set(lx + 1, 2, eye);
            g.set(lx, 3, eye);
            g.set(lx + 1, 3, eye);
            g.set(rx, 2, eye);
            g.set(rx + 1, 2, eye);
            g.set(rx, 3, eye);
            g.set(rx + 1, 3, eye);
            g.set(lx, 2, glint);
            g.set(rx, 2, glint);
        }
    }

    // Mouth (y=4..5)
    match mood {
        MascotMood::Idle | MascotMood::Success | MascotMood::Asking | MascotMood::Swarm => {
            g.set(4, 4, eye);
            g.set(5, 5, eye);
            g.set(6, 5, eye);
            g.set(7, 4, eye);
        }
        MascotMood::Error => {
            g.set(4, 5, eye);
            g.set(5, 4, eye);
            g.set(6, 4, eye);
            g.set(7, 5, eye);
        }
        _ => {
            g.set(4, 5, eye);
            g.set(5, 5, eye);
            g.set(6, 5, eye);
            g.set(7, 5, eye);
        }
    }

    // Boots (y=7)
    let alt = matches!(
        mood,
        MascotMood::Working | MascotMood::Searching | MascotMood::Testing | MascotMood::Listening
    );
    let lift_l = alt && (tick / 4) % 2 == 0;
    let lift_r = alt && (tick / 4) % 2 == 1;
    if !lift_l {
        g.fill_rect(2, 7, 2, 1, feet_rgb);
    }
    if !lift_r {
        g.fill_rect(8, 7, 2, 1, feet_rgb);
    }

    g
}

fn draw_walker_mascot(
    mood: MascotMood,
    profile: MascotProfile,
    theme: UiTheme,
    tick: usize,
    facing_right: bool,
) -> PixelGrid {
    let role = effective_role(mood, profile);
    let (body_rgb, eye_base, feet_rgb) = role.rgb_palette(theme);
    let hi = tint_rgb(body_rgb, 0.25);
    let sh = shade_rgb(body_rgb, 0.25);
    let visor = color_to_rgb(theme_face_bg(theme));
    let eye = match mood {
        MascotMood::Error | MascotMood::Success | MascotMood::Listening => {
            color_to_rgb(mood.accent())
        }
        _ => eye_base,
    };
    let glint = tint_rgb(eye, 0.4);
    let mut g = PixelGrid::new(MASCOT_WALKER_WIDTH, 6);

    // Headgear (y = 0)
    match role {
        MascotProfile::Assistant => {
            g.set(3, 0, if (tick / 8) % 2 == 0 { glint } else { eye });
            g.set(4, 0, sh);
        }
        MascotProfile::CoderBuild => {
            g.fill_rect(1, 0, 6, 1, hi);
            g.set(1, 0, eye);
            g.set(6, 0, eye);
        }
        MascotProfile::CoderArchitect => {
            g.set(2, 0, eye);
            g.set(4, 0, glint);
            g.set(5, 0, eye);
        }
        MascotProfile::Research => {
            g.set(1, 0, glint);
            g.set(6, 0, glint);
        }
        MascotProfile::Swarm => {
            g.set(1, 0, eye);
            g.set(3, 0, glint);
            g.set(4, 0, glint);
            g.set(6, 0, eye);
        }
    }

    // Chassis (y = 1..4)
    g.fill_rect(1, 1, 6, 1, hi);
    g.fill_rect(0, 2, 8, 2, body_rgb);
    g.fill_rect(1, 4, 6, 1, sh);

    // Dark visor
    g.fill_rect(1, 2, 6, 2, visor);

    // Eyes subtly shifted toward walking direction
    let blink = tick % 29 == 0;
    let dx: isize = if facing_right { 1 } else { 0 };
    if blink {
        g.set(1 + dx, 2, eye);
        g.set(4 + dx, 2, eye);
    } else {
        g.set(1 + dx, 2, eye);
        g.set(4 + dx, 2, eye);
        g.set(2 + dx, 3, eye);
        g.set(3 + dx, 3, eye);
    }

    // Animated walking boots (y = 5)
    let phase = (tick / 3) % 4;
    match phase {
        0 => {
            g.fill_rect(1, 5, 2, 1, feet_rgb);
            g.fill_rect(5, 5, 2, 1, feet_rgb);
        }
        1 => {
            g.fill_rect(2, 5, 2, 1, feet_rgb);
            g.fill_rect(5, 5, 1, 1, feet_rgb);
        }
        2 => {
            g.fill_rect(1, 5, 2, 1, feet_rgb);
            g.fill_rect(5, 5, 2, 1, feet_rgb);
        }
        _ => {
            g.fill_rect(2, 5, 1, 1, feet_rgb);
            g.fill_rect(4, 5, 2, 1, feet_rgb);
        }
    }

    g
}

/// Renders the mini 8×3 ANSI half-block walker for `prompt_bar.rs`.
/// Returns `(exact_col_width, 3_ansi_rows)`.
pub fn render_walker_ansi(
    mood: MascotMood,
    profile: MascotProfile,
    theme: UiTheme,
    tick: usize,
    facing_right: bool,
    base_bg: Option<(u8, u8, u8)>,
) -> (usize, Vec<String>) {
    let grid = draw_walker_mascot(mood, profile, theme, tick, facing_right);
    (MASCOT_WALKER_WIDTH, grid.to_ansi_rows(base_bg))
}

/// Deterministic non-repeating gesture picker across consecutive animation windows.
fn gesture_pick(seed: usize, window: usize, salt: usize, count: usize) -> usize {
    if count <= 1 {
        return 0;
    }
    let mix = |w: usize| -> usize {
        let mut z = (seed as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)
            ^ (w as u64).wrapping_mul(0xbf58_476d_1ce4_e5b9)
            ^ (salt as u64).wrapping_mul(0x94d0_49bb_1331_11eb);
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) as usize) % count
    };
    let cur = mix(window);
    if window > 0 && cur == mix(window - 1) {
        (cur + 1) % count
    } else {
        cur
    }
}

/// Picks a concise phrase (`<= 5` cols) for narrow inline headers.
pub fn short_phrase(mood: MascotMood) -> &'static str {
    match mood {
        MascotMood::Idle => "ready",
        MascotMood::Thinking => "think",
        MascotMood::Planning => "plan",
        MascotMood::Searching => "find",
        MascotMood::Reading => "read",
        MascotMood::Working => "run",
        MascotMood::Testing => "test",
        MascotMood::Swarm => "swarm",
        MascotMood::Listening => "hear",
        MascotMood::Asking => "pick?",
        MascotMood::Confirm => "ok?",
        MascotMood::Success => "done!",
        MascotMood::Error => "fail!",
    }
}

/// Picks the current dynamic word (~every 3.3s at 12.5 FPS for active moods; frozen for static moods).
pub fn active_phrase(mood: MascotMood, tick: usize, seed: usize) -> (&'static str, bool) {
    let slot = tick / 42;
    match mood {
        MascotMood::Idle => ("ready", false),
        MascotMood::Thinking => (
            THINKING_VERBS[(seed + slot) % THINKING_VERBS.len()],
            true,
        ),
        MascotMood::Planning => {
            if slot == 0 {
                ("planning", true)
            } else {
                (PLANNING_VERBS[(seed + slot) % PLANNING_VERBS.len()], true)
            }
        }
        MascotMood::Searching => (
            SEARCHING_VERBS[(seed + slot) % SEARCHING_VERBS.len()],
            true,
        ),
        MascotMood::Reading => (
            READING_VERBS[(seed + slot) % READING_VERBS.len()],
            true,
        ),
        MascotMood::Working => (
            WORKING_VERBS[(seed + slot) % WORKING_VERBS.len()],
            true,
        ),
        MascotMood::Testing => (
            TESTING_VERBS[(seed + slot) % TESTING_VERBS.len()],
            true,
        ),
        MascotMood::Swarm => (
            SWARM_VERBS[(seed + slot) % SWARM_VERBS.len()],
            true,
        ),
        MascotMood::Listening => (
            LISTENING_QUIPS[(seed + slot) % LISTENING_QUIPS.len()],
            true,
        ),
        MascotMood::Asking => (ASKING_QUIPS[seed % ASKING_QUIPS.len()], false),
        MascotMood::Confirm => (CONFIRM_QUIPS[seed % CONFIRM_QUIPS.len()], false),
        MascotMood::Success => (SUCCESS_QUIPS[seed % SUCCESS_QUIPS.len()], false),
        MascotMood::Error => ("failed!", false),
    }
}

fn render_shimmer_text(
    mood: MascotMood,
    text: &str,
    tick: usize,
    max_cols: usize,
) -> Vec<Span<'static>> {
    if max_cols == 0 || text.is_empty() {
        return Vec::new();
    }
    if text.width() > max_cols {
        return Vec::new();
    }
    let (base_col, mid_col, peak_col) = mood.palette();
    if !mood.is_animated_caption() {
        return vec![Span::styled(text.to_string(), Style::default().fg(base_col))];
    }

    let chars: Vec<char> = text.chars().collect();
    let wave_len = chars.len() + 10;
    let center = ((tick / 3) % wave_len) as isize;
    chars
        .into_iter()
        .enumerate()
        .map(|(i, ch)| {
            let dist = (i as isize - center).abs();
            let style = match dist {
                0 => Style::default().fg(peak_col).add_modifier(Modifier::BOLD),
                1 => Style::default().fg(mid_col).add_modifier(Modifier::BOLD),
                2 => Style::default().fg(mid_col),
                _ => Style::default().fg(base_col),
            };
            Span::styled(ch.to_string(), style)
        })
        .collect()
}

/// Renders the active phrase with calm shimmer (active moods only) and never slices mid-word.
/// If `max_cols` cannot fit the active word, falls back to `short_phrase(mood)`, and hides cleanly if still too tight.
pub fn render_shimmer_spans(
    mood: MascotMood,
    tick: usize,
    seed: usize,
    max_cols: usize,
) -> Vec<Span<'static>> {
    if max_cols == 0 {
        return Vec::new();
    }
    let (word, animate_dots) = active_phrase(mood, tick, seed);
    let chosen = if word.width() <= max_cols {
        word
    } else {
        let fallback = short_phrase(mood);
        if fallback.width() <= max_cols {
            fallback
        } else {
            return Vec::new();
        }
    };
    if !animate_dots {
        return render_shimmer_text(mood, chosen, tick, max_cols);
    }

    // Reserve a fixed 3-col dot slot when space allows so the word itself stays anchored.
    let fits_dots = chosen.width() + 3 <= max_cols;
    let dots = if fits_dots {
        match (tick / 9) % 4 {
            0 => "   ",
            1 => ".  ",
            2 => ".. ",
            _ => "...",
        }
    } else {
        ""
    };
    let mut spans = render_shimmer_text(mood, chosen, tick, chosen.width());
    if !dots.is_empty() {
        let (base_col, _, _) = mood.palette();
        spans.push(Span::styled(dots.to_string(), Style::default().fg(base_col)));
    }
    spans
}

/// Unified half-block mascot renderer decoupled from color: `profile` picks the silhouette & animation,
/// `theme` picks the harmonized `(body, eyes, feet)` palette.
pub fn render_mascot_lines_for_profile(
    mood: MascotMood,
    profile: MascotProfile,
    theme: UiTheme,
    tick: usize,
    seed: usize,
    wide: bool,
) -> Vec<Line<'static>> {
    let stage_w = if wide {
        MASCOT_WIDE_STAGE_WIDTH as usize
    } else {
        MASCOT_STAGE_WIDTH as usize
    };
    let grid = if wide {
        draw_large_mascot(mood, profile, theme, tick, seed)
    } else {
        draw_medium_mascot(mood, profile, theme, tick, seed)
    };
    let left_pad = stage_w.saturating_sub(grid.w) / 2;
    let mut lines = grid.to_ratatui_lines(left_pad);

    let spans = render_shimmer_spans(mood, tick, seed, stage_w);
    let actual_w: usize = spans.iter().map(|s| s.content.width()).sum();
    let pad = stage_w.saturating_sub(actual_w) / 2;
    let mut cap_spans = Vec::with_capacity(spans.len() + 1);
    if pad > 0 {
        cap_spans.push(Span::raw(" ".repeat(pad)));
    }
    cap_spans.extend(spans);
    lines.push(Line::from(cap_spans));

    lines
}

/// Multi-span inline chip (`▐ •‿• ▌`, exact 7 cols) with distinct chassis, dark visor, and eye colors.
pub fn render_inline_face_spans(
    mood: MascotMood,
    profile: MascotProfile,
    theme: UiTheme,
    tick: usize,
    seed: usize,
) -> Vec<Span<'static>> {
    let (body_c, eye_c, _) = effective_role(mood, profile).theme_palette(theme);
    let visor_bg = theme_face_bg(theme);
    let eye_fg = match mood {
        MascotMood::Error | MascotMood::Success | MascotMood::Listening => mood.accent(),
        _ => eye_c,
    };
    let expr = mood.face_str(tick, seed);
    vec![
        Span::styled("▐", Style::default().fg(body_c)),
        Span::styled(" ", Style::default().bg(visor_bg)),
        Span::styled(
            expr.to_string(),
            Style::default()
                .fg(eye_fg)
                .bg(visor_bg)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" ", Style::default().bg(visor_bg)),
        Span::styled("▌", Style::default().fg(body_c)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn has_at_least_40_thinking_synonyms() {
        assert!(THINKING_VERBS.len() >= 40);
        for w in THINKING_VERBS {
            assert!(w.width() <= 13, "verb too wide: {w}");
        }
    }

    #[test]
    fn has_planning_synonyms() {
        assert!(PLANNING_VERBS.len() >= 20);
        for w in PLANNING_VERBS {
            assert!(w.width() <= 13, "planning verb too wide: {w}");
        }
        assert_eq!(active_phrase(MascotMood::Planning, 0, 5), ("planning", true));
    }

    #[test]
    fn static_mood_phrases_stay_frozen_across_ticks() {
        for mood in [MascotMood::Asking, MascotMood::Confirm, MascotMood::Success] {
            let first = active_phrase(mood, 0, 12);
            for tick in [1, 15, 42, 84, 200, 400] {
                assert_eq!(active_phrase(mood, tick, 12), first);
            }
            assert!(!first.1);
        }
    }

    #[test]
    fn caption_never_slices_mid_word_and_short_phrases_fit() {
        for mood in [
            MascotMood::Idle,
            MascotMood::Thinking,
            MascotMood::Planning,
            MascotMood::Searching,
            MascotMood::Reading,
            MascotMood::Working,
            MascotMood::Testing,
            MascotMood::Swarm,
            MascotMood::Listening,
            MascotMood::Asking,
            MascotMood::Confirm,
            MascotMood::Success,
            MascotMood::Error,
        ] {
            let sp = short_phrase(mood);
            assert!(sp.width() <= 5, "short phrase too wide for {mood:?}: {sp}");
            // Tiny width hides cleanly instead of slicing `"complete!"` -> `"comple"`
            let tiny = render_shimmer_spans(mood, 0, 0, 2);
            assert!(tiny.is_empty(), "expected empty at max_cols=2 for {mood:?}");
            // Exact width 6 shows full short_phrase or active word, never truncated fragment
            let s6: String = render_shimmer_spans(mood, 0, 0, 6)
                .into_iter()
                .map(|s| s.content.into_owned())
                .collect();
            assert!(!s6.is_empty());
            assert!(s6.width() <= 6);
        }
    }

    #[test]
    fn all_tiers_roles_and_themes_fit_stage_exactly() {
        let moods = [
            MascotMood::Idle,
            MascotMood::Thinking,
            MascotMood::Planning,
            MascotMood::Searching,
            MascotMood::Reading,
            MascotMood::Working,
            MascotMood::Testing,
            MascotMood::Swarm,
            MascotMood::Listening,
            MascotMood::Asking,
            MascotMood::Confirm,
            MascotMood::Success,
            MascotMood::Error,
        ];
        let roles = [
            MascotProfile::Assistant,
            MascotProfile::CoderBuild,
            MascotProfile::CoderArchitect,
            MascotProfile::Research,
            MascotProfile::Swarm,
        ];
        for role in roles {
            for &theme in UiTheme::ALL {
                let med = render_mascot_lines_for_profile(MascotMood::Idle, role, theme, 4, 3, false);
                assert_eq!(med.len(), MASCOT_HEIGHT as usize);
                for line in med {
                    let w: usize = line.spans.iter().map(|s| s.content.width()).sum();
                    assert!(w <= MASCOT_STAGE_WIDTH as usize, "med {role:?} overflow: {w}");
                }
                let wide = render_mascot_lines_for_profile(MascotMood::Idle, role, theme, 4, 3, true);
                assert_eq!(wide.len(), MASCOT_WIDE_HEIGHT as usize);
                for line in wide {
                    let w: usize = line.spans.iter().map(|s| s.content.width()).sum();
                    assert!(w <= MASCOT_WIDE_STAGE_WIDTH as usize, "wide {role:?} overflow: {w}");
                }
            }
        }
        for mood in moods {
            for tick in 0..48 {
                let med = render_mascot_lines_for_profile(mood, MascotProfile::Assistant, UiTheme::TokyoNight, tick, 7, false);
                assert_eq!(med.len(), MASCOT_HEIGHT as usize);
                for line in med {
                    let w: usize = line.spans.iter().map(|s| s.content.width()).sum();
                    assert!(w <= MASCOT_STAGE_WIDTH as usize);
                }
                let wide = render_mascot_lines_for_profile(mood, MascotProfile::Assistant, UiTheme::TokyoNight, tick, 7, true);
                assert_eq!(wide.len(), MASCOT_WIDE_HEIGHT as usize);
                for line in wide {
                    let w: usize = line.spans.iter().map(|s| s.content.width()).sum();
                    assert!(w <= MASCOT_WIDE_STAGE_WIDTH as usize);
                }
                let inline = render_inline_face_spans(mood, MascotProfile::Assistant, UiTheme::TokyoNight, tick, 7);
                let iw: usize = inline.iter().map(|s| s.content.width()).sum();
                assert_eq!(iw, 7, "inline chip must be exact 7 cols");
                let (ww, wrows) = render_walker_ansi(mood, MascotProfile::Assistant, UiTheme::TokyoNight, tick, true, None);
                assert_eq!(ww, MASCOT_WALKER_WIDTH);
                assert_eq!(wrows.len(), 3);
            }
        }
    }

    #[test]
    fn face_expressions_are_always_3_cols_wide() {
        let moods = [
            MascotMood::Idle,
            MascotMood::Thinking,
            MascotMood::Planning,
            MascotMood::Searching,
            MascotMood::Reading,
            MascotMood::Working,
            MascotMood::Testing,
            MascotMood::Swarm,
            MascotMood::Listening,
            MascotMood::Asking,
            MascotMood::Confirm,
            MascotMood::Success,
            MascotMood::Error,
        ];
        for mood in moods {
            for seed in [0usize, 13, 42] {
                for tick in 0..200 {
                    let face = mood.face_str(tick, seed);
                    assert_eq!(face.width(), 3, "{mood:?} seed={seed} tick={tick}: {face:?}");
                }
            }
        }
    }
}
