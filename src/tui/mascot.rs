use crate::config::UiTheme;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

pub const MASCOT_WIDE_STAGE_WIDTH: u16 = 26;
pub const MASCOT_WIDE_HEIGHT: u16 = 10;
pub const MASCOT_STAGE_WIDTH: u16 = 20;
pub const MASCOT_HEIGHT: u16 = 8;
pub const MASCOT_SMALL_STAGE_WIDTH: u16 = 14;
pub const MASCOT_SMALL_HEIGHT: u16 = 5;
pub const MASCOT_WALKER_WIDTH: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MascotTier {
    Large,
    Medium,
    Small,
}

impl MascotTier {
    pub fn stage_width(self) -> u16 {
        match self {
            MascotTier::Large => MASCOT_WIDE_STAGE_WIDTH,
            MascotTier::Medium => MASCOT_STAGE_WIDTH,
            MascotTier::Small => MASCOT_SMALL_STAGE_WIDTH,
        }
    }

    pub fn stage_height(self) -> u16 {
        match self {
            MascotTier::Large => MASCOT_WIDE_HEIGHT,
            MascotTier::Medium => MASCOT_HEIGHT,
            MascotTier::Small => MASCOT_SMALL_HEIGHT,
        }
    }
}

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
    pub fn theme_palette(self, theme: UiTheme) -> (Color, Color, Color) {
        let (b, e, f) = self.rgb_palette(theme);
        (Color::Rgb(b.0, b.1, b.2), Color::Rgb(e.0, e.1, e.2), Color::Rgb(f.0, f.1, f.2))
    }

    pub fn rgb_palette(self, theme: UiTheme) -> ((u8, u8, u8), (u8, u8, u8), (u8, u8, u8)) {
        let (body, eye, feet) = theme.palette();
        // Keep eyes legible against the body on low-contrast themes like Nord or OneDark.
        let dist = color_dist(body, eye);
        let safe_eye = if dist < 95 {
            let p = theme.theme_palette();
            if color_dist(body, p.text_main) > dist + 40 {
                blend_rgb(eye, p.text_main, 0.55)
            } else {
                tint_rgb(eye, 0.45)
            }
        } else {
            eye
        };
        (body, safe_eye, feet)
    }
}

fn color_dist(a: (u8, u8, u8), b: (u8, u8, u8)) -> i32 {
    let dr = a.0 as i32 - b.0 as i32;
    let dg = a.1 as i32 - b.1 as i32;
    let db = a.2 as i32 - b.2 as i32;
    ((dr * dr + dg * dg + db * db) as f32).sqrt() as i32
}

fn blend_rgb(a: (u8, u8, u8), b: (u8, u8, u8), t: f32) -> (u8, u8, u8) {
    let t = t.clamp(0.0, 1.0);
    (
        (a.0 as f32 + (b.0 as f32 - a.0 as f32) * t).clamp(0.0, 255.0) as u8,
        (a.1 as f32 + (b.1 as f32 - a.1 as f32) * t).clamp(0.0, 255.0) as u8,
        (a.2 as f32 + (b.2 as f32 - a.2 as f32) * t).clamp(0.0, 255.0) as u8,
    )
}

fn tint_rgb(c: (u8, u8, u8), amt: f32) -> (u8, u8, u8) {
    blend_rgb(c, (255, 255, 255), amt)
}

fn shade_rgb(c: (u8, u8, u8), amt: f32) -> (u8, u8, u8) {
    blend_rgb(c, (0, 0, 0), amt)
}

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

    fn fill_rect(&mut self, x: isize, y: isize, rw: usize, rh: usize, col: (u8, u8, u8)) {
        for dy in 0..rh as isize {
            for dx in 0..rw as isize {
                self.set(x + dx, y + dy, col);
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

    fn cell_char_colors(&self, x: usize, ry: usize) -> (char, Option<(u8, u8, u8)>, Option<(u8, u8, u8)>) {
        let top = self.get(x, ry * 2);
        let bot = self.get(x, ry * 2 + 1);
        match (top, bot) {
            (None, None) => (' ', None, None),
            (Some(t), Some(b)) if t == b => ('█', Some(t), None),
            (Some(t), Some(b)) => ('▀', Some(t), Some(b)),
            (Some(t), None) => ('▀', Some(t), None),
            (None, Some(b)) => ('▄', Some(b), None),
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
                let (ch, fg, bg) = self.cell_char_colors(x, ry);
                let mut run = String::new();
                run.push(ch);
                let mut nx = x + 1;
                while nx < self.w {
                    let (nch, nfg, nbg) = self.cell_char_colors(nx, ry);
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
                let (ch, fg, bg) = self.cell_char_colors(x, ry);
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
    "reasoning",
    "analyzing",
    "evaluating",
    "synthesizing",
    "calculating",
    "deciphering",
    "untangling",
    "weighing",
    "tracing",
    "resolving",
    "sorting",
    "parsing",
    "checking",
    "distilling",
    "figuring",
];

pub const PLANNING_VERBS: &[&str] = &[
    "planning",
    "mapping",
    "scoping",
    "outlining",
    "drafting",
    "structuring",
    "sequencing",
    "organizing",
    "charting",
    "staging",
    "scheduling",
    "laying out",
];

pub const SEARCHING_VERBS: &[&str] = &[
    "searching",
    "scanning",
    "scouting",
    "probing",
    "sifting",
    "looking up",
    "indexing",
    "digging",
];

pub const READING_VERBS: &[&str] = &[
    "reading",
    "skimming",
    "studying",
    "reviewing",
    "scanning",
    "inspecting",
];

pub const WORKING_VERBS: &[&str] = &[
    "running",
    "executing",
    "checking",
    "verifying",
    "measuring",
    "diagnosing",
    "auditing",
];

pub const EDITING_VERBS: &[&str] = &[
    "editing",
    "patching",
    "writing",
    "updating",
    "refactoring",
    "applying",
];

pub const TESTING_VERBS: &[&str] = &[
    "testing",
    "playtesting",
    "clicking",
    "probing ui",
    "verifying",
];

pub const SWARM_VERBS: &[&str] = &["swarming", "coordinating", "syncing", "delegating"];

pub const ASKING_QUIPS: &[&str] = &["your call", "pick one", "choose", "up to you", "decide"];

pub const CONFIRM_QUIPS: &[&str] = &["run it?", "go ahead?", "proceed?", "ok to run?"];

pub const LISTENING_QUIPS: &[&str] = &["listening", "recording", "all ears"];

pub const SUCCESS_QUIPS: &[&str] = &["done!", "all set", "ready", "sorted!"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MascotMood {
    Idle,
    Thinking,
    Planning,
    Searching,
    Reading,
    Working,
    Editing,
    Testing,
    Swarm,
    Listening,
    Asking,
    Confirm,
    Success,
    Error,
}

impl MascotMood {
    pub fn theme_accent(self, theme: UiTheme) -> (u8, u8, u8) {
        let p = theme.theme_palette();
        match self {
            MascotMood::Idle => p.text_dim,
            MascotMood::Thinking | MascotMood::Asking | MascotMood::Swarm => p.accent,
            MascotMood::Planning => blend_rgb(p.accent, p.secondary, 0.45),
            MascotMood::Searching | MascotMood::Reading | MascotMood::Working => p.secondary,
            MascotMood::Editing => p.accent_soft,
            MascotMood::Testing | MascotMood::Success => p.green,
            MascotMood::Listening => blend_rgb(p.red, p.accent_soft, 0.45),
            MascotMood::Confirm => p.amber,
            MascotMood::Error => p.red,
        }
    }

    pub fn accent(self) -> Color {
        let (r, g, b) = self.theme_accent(UiTheme::TokyoNight);
        Color::Rgb(r, g, b)
    }

    pub fn is_animated_caption(self) -> bool {
        matches!(
            self,
            MascotMood::Thinking
                | MascotMood::Planning
                | MascotMood::Searching
                | MascotMood::Reading
                | MascotMood::Working
                | MascotMood::Editing
                | MascotMood::Testing
                | MascotMood::Swarm
                | MascotMood::Listening
        )
    }

    fn caption_palette(self, theme: UiTheme) -> (Color, Color, Color) {
        let p = theme.theme_palette();
        let mid = self.theme_accent(theme);
        let base = blend_rgb(mid, p.text_dim, 0.38);
        let peak = tint_rgb(mid, 0.55);
        (
            Color::Rgb(base.0, base.1, base.2),
            Color::Rgb(mid.0, mid.1, mid.2),
            Color::Rgb(peak.0, peak.1, peak.2),
        )
    }

    fn face_str(self, tick: usize, seed: usize) -> &'static str {
        const WIN: usize = 44;
        let window = tick / WIN;
        let local = tick % WIN;

        match self {
            MascotMood::Idle => {
                if local < 24 {
                    return match local {
                        18 | 19 => "·‿·",
                        _ => "•‿•",
                    };
                }
                let step = (local - 24) / 3;
                match gesture_pick(seed, window, 1, 5) {
                    0 => ["•‿•", "•‿-", "•‿-", "•‿•", "·‿·", "•‿•"][step % 6],
                    1 => ["•‿•", "◄‿◄", "◄‿◄", "•‿•", "►‿►", "•‿•"][step % 6],
                    2 => ["•‿•", "·‿·", "-‿-", "·‿·", "•‿•", "•‿•"][step % 6],
                    3 => ["•‿•", "◠‿◠", "^‿^", "^‿^", "◠‿◠", "•‿•"][step % 6],
                    _ => ["•‿•", "◦‿◦", "•‿•", "·‿·", "•‿•", "•‿•"][step % 6],
                }
            }
            MascotMood::Thinking => {
                if local < 20 {
                    return match local {
                        14 | 15 => "·_·",
                        _ => "◔_◔",
                    };
                }
                let step = (local - 20) / 3;
                match gesture_pick(seed, window, 2, 4) {
                    0 => ["◔_◔", "◕_◕", "◕_◕", "◔_◔", "•_•", "◔_◔"][step % 6],
                    1 => ["◄_◄", "◄_•", "•_•", "•_►", "►_►", "•_•"][step % 6],
                    2 => ["◦_◦", "✧_✧", "✦_✦", "✧_✧", "•‿•", "•_•"][step % 6],
                    _ => ["·_·", "-_-", "-_-", "·_·", "•_•", "◔_◔"][step % 6],
                }
            }
            MascotMood::Planning => match (tick / 4) % 6 {
                0 | 1 => "◒_◒",
                2 => "◐_◐",
                3 => "◓_◓",
                4 => "◑_◑",
                _ => "•_•",
            },
            MascotMood::Searching => match (tick / 3) % 8 {
                0 | 1 => "◄_◄",
                2 => "•_•",
                3 | 4 => "►_►",
                5 => "◎_◎",
                6 => "◉_◉",
                _ => "•_•",
            },
            MascotMood::Reading => match (tick / 3) % 8 {
                0 | 1 => "◄_◄",
                2 | 3 => "•_•",
                4 | 5 => "►_►",
                6 => "·_·",
                _ => "◔_◔",
            },
            MascotMood::Working => match (tick / 3) % 6 {
                0 | 1 => "▪_▪",
                2 => "■_▪",
                3 => "▪_■",
                4 => "◄_►",
                _ => "·_·",
            },
            MascotMood::Editing => match (tick / 3) % 6 {
                0 => "▪_▪",
                1 => "▸_▸",
                2 => "▪_•",
                3 => "•_▪",
                4 => "✧_✧",
                _ => "▪_▪",
            },
            MascotMood::Testing => match (tick / 3) % 6 {
                0 => "◈_◈",
                1 | 2 => "◄_►",
                3 => "◎_◎",
                4 => "^‿^",
                _ => "·_·",
            },
            MascotMood::Swarm => match (tick / 3) % 6 {
                0 | 1 => "✦‿✦",
                2 => "•‿•",
                3 => "►‿►",
                4 => "◄‿◄",
                _ => "✧‿✧",
            },
            MascotMood::Listening => match (tick / 3) % 6 {
                0 | 1 => "◉‿◉",
                2 | 3 => "◔‿◔",
                4 => "◎‿◎",
                _ => "·‿·",
            },
            MascotMood::Asking => match (tick / 5) % 6 {
                0 | 1 | 2 => "•‿•",
                3 => "◄‿◄",
                4 => "►‿►",
                _ => "·‿·",
            },
            MascotMood::Confirm => match (tick / 6) % 4 {
                0 | 1 => "◉_◉",
                2 => "◎_◎",
                _ => "·_·",
            },
            MascotMood::Success => match (tick / 4) % 6 {
                0 | 1 | 2 => "^‿^",
                3 => "✧‿✧",
                4 => "◠‿◠",
                _ => "^‿-",
            },
            MascotMood::Error => match (tick / 3) % 6 {
                0 | 1 => ">_<",
                2 => "×_×",
                3 | 4 => ">_<",
                _ => "ò_ó",
            },
        }
    }
}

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
    Angry,
    ErrorX,
    Sleepy,
}

fn eye_state(mood: MascotMood, tick: usize, seed: usize) -> EyeState {
    const WIN: usize = 56;
    let window = tick / WIN;
    let local = tick % WIN;
    match mood {
        MascotMood::Idle => {
            // 8-phase idle cycle keeps the character feeling alive without chaotic flicker.
            match (window + seed) % 8 {
                0 => if local == 16 || local == 17 || local == 21 || local == 22 { EyeState::Blink } else { EyeState::Normal },
                1 => if local >= 18 && local < 30 { EyeState::LookLeft } else if local >= 30 && local < 42 { EyeState::LookRight } else { EyeState::Normal },
                2 => if local >= 20 && local < 32 { EyeState::WinkRight } else { EyeState::Normal },
                3 => if local >= 16 && local < 36 { EyeState::Happy } else { EyeState::Normal },
                4 => if local >= 18 && local < 34 { EyeState::LookUp } else { EyeState::Normal },
                5 => if local >= 20 && local < 40 { EyeState::Sleepy } else { EyeState::Blink },
                6 => if local >= 12 && local < 28 { EyeState::Wide } else if local == 34 { EyeState::Blink } else { EyeState::Normal },
                _ => if local >= 14 && local < 34 { EyeState::Happy } else { EyeState::Normal },
            }
        }
        MascotMood::Thinking => {
            if local == 22 || local == 23 {
                return EyeState::Blink;
            }
            match (tick / 6) % 6 {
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
            _ => EyeState::LookUp,
        },
        MascotMood::Reading => match (tick / 3) % 8 {
            0 | 1 => EyeState::LookLeft,
            2 | 3 => EyeState::Normal,
            4 | 5 => EyeState::LookRight,
            6 => EyeState::Blink,
            _ => EyeState::Focus,
        },
        MascotMood::Working => match (tick / 4) % 6 {
            0 | 1 => EyeState::Focus,
            2 => EyeState::LookLeft,
            3 => EyeState::LookRight,
            4 => EyeState::Focus,
            _ => EyeState::Blink,
        },
        MascotMood::Editing => match (tick / 3) % 6 {
            0 | 1 => EyeState::Focus,
            2 => EyeState::LookRight,
            3 => EyeState::Wide,
            4 => EyeState::LookLeft,
            _ => EyeState::Focus,
        },
        MascotMood::Testing => match (tick / 3) % 6 {
            0 => EyeState::Wide,
            1 => EyeState::LookLeft,
            2 => EyeState::LookRight,
            3 => EyeState::Happy,
            4 => EyeState::Focus,
            _ => EyeState::Blink,
        },
        MascotMood::Swarm => match (tick / 4) % 5 {
            0 => EyeState::Happy,
            1 => EyeState::LookRight,
            2 => EyeState::Wide,
            3 => EyeState::LookLeft,
            _ => EyeState::Happy,
        },
        MascotMood::Listening => match (tick / 4) % 5 {
            0 | 1 => EyeState::Wide,
            2 => EyeState::Happy,
            3 => EyeState::LookUp,
            _ => EyeState::Normal,
        },
        MascotMood::Asking => {
            if local == 24 {
                EyeState::Blink
            } else if (30..42).contains(&local) {
                EyeState::LookLeft
            } else {
                EyeState::Wide
            }
        }
        MascotMood::Confirm => match (tick / 7) % 3 {
            0 => EyeState::Wide,
            1 => EyeState::Focus,
            _ => EyeState::LookLeft,
        },
        MascotMood::Success => match (tick / 6) % 5 {
            0 | 1 | 2 => EyeState::Happy,
            3 => EyeState::WinkRight,
            _ => EyeState::Wide,
        },
        MascotMood::Error => match (tick / 4 + seed) % 6 {
            0 | 1 | 3 => EyeState::Angry,
            2 | 4 => EyeState::ErrorX,
            _ => EyeState::Blink,
        },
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

struct ThemeColors {
    body: (u8, u8, u8),
    hi: (u8, u8, u8),
    sh: (u8, u8, u8),
    deep_sh: (u8, u8, u8),
    visor: (u8, u8, u8),
    eye: (u8, u8, u8),
    glint: (u8, u8, u8),
    feet: (u8, u8, u8),
    cheek: (u8, u8, u8),
    red: (u8, u8, u8),
    green: (u8, u8, u8),
    amber: (u8, u8, u8),
}

fn resolve_colors(mood: MascotMood, role: MascotProfile, theme: UiTheme) -> ThemeColors {
    let p = theme.theme_palette();
    let (body, eye_base, feet) = role.rgb_palette(theme);
    let eye = match mood {
        MascotMood::Error => p.red,
        MascotMood::Success => p.green,
        MascotMood::Confirm => p.amber,
        MascotMood::Listening => blend_rgb(p.red, p.accent_soft, 0.45),
        _ => eye_base,
    };
    let cheek = blend_rgb(p.red, p.amber, 0.35);
    ThemeColors {
        body,
        hi: tint_rgb(body, 0.28),
        sh: shade_rgb(body, 0.26),
        deep_sh: shade_rgb(body, 0.44),
        visor: p.face_bg,
        eye,
        glint: tint_rgb(eye, 0.48),
        feet,
        cheek,
        red: p.red,
        green: p.green,
        amber: p.amber,
    }
}

/// Whole-body bob offset (`0` or `-1`) shared by headgear, chassis, arms, and boots.
fn body_bob(mood: MascotMood, tick: usize, seed: usize) -> isize {
    match mood {
        MascotMood::Idle => {
            let phase = (tick / 56 + seed) % 8;
            let local = tick % 56;
            if phase == 3 && ((local >= 16 && local < 22) || (local >= 26 && local < 32)) {
                -1
            } else if (tick / 14) % 2 == 1 && phase != 5 {
                0
            } else {
                0
            }
        }
        MascotMood::Success => {
            if matches!((tick / 4) % 6, 1 | 3) {
                -1
            } else {
                0
            }
        }
        MascotMood::Listening | MascotMood::Testing => {
            if (tick / 4) % 2 == 1 {
                -1
            } else {
                0
            }
        }
        MascotMood::Error => {
            if (tick / 3) % 4 == 1 {
                -1
            } else {
                0
            }
        }
        _ => 0,
    }
}

fn body_shake_x(mood: MascotMood, tick: usize) -> isize {
    if mood == MascotMood::Error {
        match tick % 8 {
            0 => -1,
            2 => 1,
            _ => 0,
        }
    } else {
        0
    }
}

/// Large detailed mascot (`22 × 16` px = `22 × 8` terminal rows, plus 1 blank gap + 1 caption = 10 rows).
fn draw_large_mascot(
    mood: MascotMood,
    profile: MascotProfile,
    theme: UiTheme,
    tick: usize,
    seed: usize,
) -> PixelGrid {
    let role = effective_role(mood, profile);
    let c = resolve_colors(mood, role, theme);
    let mut g = PixelGrid::new(22, 16);

    let bob = body_bob(mood, tick, seed);
    let sx = body_shake_x(mood, tick);
    let by = 4 + bob; // Chassis top at y=4 (y=3 when bobbing), bottom bezel y=12 (y=11), boots y=13..14 (y=12..13).
    let cx = 3 + sx; // Chassis x=3..18 (16 px wide).

    // Floating mood particles in headroom (y=0..2), safely inside grid bounds.
    match mood {
        MascotMood::Error => {
            let p = (tick / 3) % 3;
            let ax = 18 + (p as isize % 2);
            let ay = 0 + if p == 2 { 1 } else { 0 };
            // Anger mark cross in top-right headroom.
            g.set(ax, ay, c.red);
            g.set(ax + 1, ay + 1, c.red);
            g.set(ax + 2, ay, c.red);
            g.set(ax + 1, ay, c.amber);
            if p != 1 {
                g.set(2, 1, tint_rgb(c.red, 0.35));
                g.set(3, 0, c.red);
            }
        }
        MascotMood::Success => {
            let blink = (tick / 3) % 2 == 0;
            let s1 = if blink { c.green } else { c.amber };
            let s2 = if blink { c.amber } else { c.glint };
            g.set(2, 1, s1);
            g.set(19, 1, s2);
            g.set(1, 0, s2);
            g.set(20, 0, s1);
            g.set(10, 0, if blink { c.glint } else { c.green });
            g.set(11, 0, if blink { c.green } else { c.glint });
        }
        MascotMood::Thinking | MascotMood::Planning => {
            let pos = (tick / 4) % 4;
            let tx = 16 + pos as isize;
            let ty = if pos % 2 == 0 { 0 } else { 1 };
            g.set(tx, ty, c.glint);
            g.set(17, 1, c.eye);
            if mood == MascotMood::Planning && (tick / 5) % 2 == 0 {
                g.set(4, 0, c.amber);
                g.set(5, 1, c.eye);
            }
        }
        MascotMood::Asking | MascotMood::Confirm => {
            let qcol = if mood == MascotMood::Confirm { c.amber } else { c.glint };
            let qy = if (tick / 5) % 2 == 0 { 0 } else { 1 };
            g.set(19, qy, qcol);
            g.set(20, qy, qcol);
            g.set(20, qy + 1, qcol);
            g.set(19, qy + 2, qcol);
            if mood == MascotMood::Confirm {
                g.set(2, qy, c.amber);
            }
        }
        MascotMood::Searching => {
            let phase = (tick / 3) % 3;
            g.set(18 + phase as isize, 1, c.glint);
            g.set(1 + (2 - phase) as isize, 1, c.eye);
        }
        MascotMood::Idle => {
            if (tick / 56 + seed) % 8 == 5 {
                let zy = ((tick / 5) % 2) as isize;
                g.set(19, zy, c.glint);
                g.set(20, zy, c.eye);
            }
        }
        MascotMood::Swarm => {
            let p = (tick / 3) % 4;
            g.set(2, (p % 2) as isize, c.glint);
            g.set(19, ((p + 1) % 2) as isize, c.glint);
            g.set(10 + (p as isize % 2), 0, c.amber);
        }
        MascotMood::Editing => {
            if (tick / 3) % 2 == 0 {
                g.set(20, 4 + bob, c.amber);
                g.set(21, 3 + bob, c.glint);
            }
        }
        MascotMood::Listening => {
            let lvl = (tick / 2) % 3;
            for i in 0..=lvl as isize {
                g.set(0, by + 4 - i, if i == 2 { c.glint } else { c.eye });
                g.set(21, by + 4 - i, if i == 2 { c.glint } else { c.eye });
            }
        }
        _ => {}
    }

    // Role headgear anchored to `by` (never hits y < 0).
    match role {
        MascotProfile::Assistant => {
            let bud_l = if (tick / 5) % 2 == 0 { c.glint } else { c.eye };
            let bud_r = if (tick / 5) % 2 == 1 { c.glint } else { c.eye };
            g.set(cx + 5, by - 1, c.sh);
            g.set(cx + 5, by - 2, bud_l);
            g.set(cx + 10, by - 1, c.sh);
            g.set(cx + 10, by - 2, bud_r);
        }
        MascotProfile::CoderBuild => {
            g.fill_rect(cx + 2, by - 1, 12, 1, c.hi);
            g.set(cx + 1, by, c.deep_sh);
            g.set(cx + 14, by, c.deep_sh);
            let led = if (tick / 4) % 2 == 0 { c.green } else { c.eye };
            g.set(cx + 2, by - 2, led);
            g.set(cx + 13, by - 2, led);
            g.fill_rect(cx - 1, by + 2, 1, 4, c.deep_sh);
            g.fill_rect(cx + 16, by + 2, 1, 4, c.deep_sh);
            g.set(cx - 1, by + 3, led);
            g.set(cx + 16, by + 3, led);
        }
        MascotProfile::CoderArchitect => {
            let sweep = (tick / 3) % 6;
            g.fill_rect(cx + 3, by - 1, 10, 1, c.hi);
            g.fill_rect(cx + 7, by - 2, 2, 1, c.eye);
            g.set(cx + 3, by - 2, c.eye);
            g.set(cx + 12, by - 2, c.eye);
            g.set(cx + 5 + sweep as isize, by - 1, c.glint);
        }
        MascotProfile::Research => {
            let p1 = if (tick / 3) % 3 == 0 { c.glint } else { c.eye };
            let p2 = if (tick / 3) % 3 == 1 { c.glint } else { c.eye };
            g.fill_rect(cx + 1, by - 1, 4, 1, c.body);
            g.fill_rect(cx + 11, by - 1, 4, 1, c.body);
            g.set(cx + 1, by - 2, p1);
            g.set(cx + 14, by - 2, p2);
            g.set(cx + 7, by - 1, c.sh);
            g.set(cx + 8, by - 1, c.sh);
            g.set(cx + 7, by - 2, c.glint);
        }
        MascotProfile::Swarm => {
            let p = (tick / 3) % 3;
            for (i, ox) in [2isize, 7, 13].into_iter().enumerate() {
                g.set(cx + ox, by - 1, c.sh);
                let col = if i == p { c.amber } else { c.eye };
                g.set(cx + ox, by - 2, col);
            }
            g.set(cx + 8, by - 1, c.sh);
            g.set(cx + 8, by - 2, if p == 1 { c.glint } else { c.eye });
        }
    }

    // Articulated side arms/paws anchored to chassis.
    let (arm_l_dy, arm_r_dy) = match mood {
        MascotMood::Success => (-2, -2),
        MascotMood::Error => (-1, -1),
        MascotMood::Working | MascotMood::Editing | MascotMood::Testing => {
            if (tick / 2) % 2 == 0 { (0, 1) } else { (1, 0) }
        }
        MascotMood::Idle => {
            if (tick / 56 + seed) % 8 == 2 { (0, -2) } else { (1, 1) }
        }
        MascotMood::Thinking | MascotMood::Planning => (1, -1),
        MascotMood::Asking | MascotMood::Confirm => (1, -2),
        MascotMood::Swarm => if (tick / 4) % 2 == 0 { (-1, 1) } else { (1, -1) },
        _ => (1, 1),
    };
    g.fill_rect(cx - 2, by + 3 + arm_l_dy, 2, 2, c.body);
    g.fill_rect(cx - 2, by + 4 + arm_l_dy, 2, 1, c.feet);
    g.fill_rect(cx + 16, by + 3 + arm_r_dy, 2, 2, c.body);
    g.fill_rect(cx + 16, by + 4 + arm_r_dy, 2, 1, c.feet);
    if mood == MascotMood::Editing {
        // Stylus tip held in right paw.
        g.set(cx + 18, by + 3 + arm_r_dy, c.amber);
    }

    // Rounded 3D-shaded chassis (y=by..=by+8, height 9).
    g.fill_rect(cx + 1, by, 14, 1, c.hi);
    g.fill_rect(cx, by + 1, 16, 6, c.body);
    g.fill_rect(cx, by + 7, 16, 1, c.sh);
    g.fill_rect(cx + 1, by + 8, 14, 1, c.deep_sh);

    // Subtle chassis corner speculars and ear nubs.
    g.set(cx + 1, by + 1, c.hi);
    g.set(cx + 14, by + 1, c.hi);
    g.fill_rect(cx - 1, by + 2, 1, 3, c.sh);
    g.fill_rect(cx + 16, by + 2, 1, 3, c.sh);

    // Recessed visor (`12 × 6` px at x=cx+2..=cx+13, y=by+1..=by+6).
    g.fill_rect(cx + 2, by + 1, 12, 6, c.visor);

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
    let lx = cx + 3 + dx;
    let rx = cx + 10 + dx;
    let ey = by + 2 + dy;

    match st {
        EyeState::Blink | EyeState::Sleepy => {
            g.fill_rect(lx, ey + 1, 3, 1, c.eye);
            g.fill_rect(rx, ey + 1, 3, 1, c.eye);
        }
        EyeState::Happy => {
            g.set(lx, ey + 1, c.eye);
            g.set(lx + 1, ey, c.eye);
            g.set(lx + 2, ey + 1, c.eye);
            g.set(rx, ey + 1, c.eye);
            g.set(rx + 1, ey, c.eye);
            g.set(rx + 2, ey + 1, c.eye);
        }
        EyeState::WinkRight => {
            g.fill_rect(lx, ey, 2, 2, c.eye);
            g.set(lx, ey, c.glint);
            g.fill_rect(rx, ey + 1, 3, 1, c.eye);
        }
        EyeState::Focus => {
            g.fill_rect(lx, ey + 1, 3, 1, c.eye);
            g.fill_rect(rx, ey + 1, 3, 1, c.eye);
            g.fill_rect(lx, ey, 2, 1, c.sh);
            g.fill_rect(rx + 1, ey, 2, 1, c.sh);
        }
        EyeState::Angry => {
            // Furrowed > < brows and glowing eyes.
            g.set(lx, ey - 1, c.amber);
            g.set(lx + 1, ey, c.red);
            g.fill_rect(lx, ey + 1, 2, 1, c.red);
            g.set(lx + 2, ey, c.amber);

            g.set(rx + 2, ey - 1, c.amber);
            g.set(rx + 1, ey, c.red);
            g.fill_rect(rx + 1, ey + 1, 2, 1, c.red);
            g.set(rx, ey, c.amber);
        }
        EyeState::ErrorX => {
            g.set(lx, ey, c.red);
            g.set(lx + 2, ey, c.red);
            g.set(lx + 1, ey + 1, c.red);
            g.set(lx, ey + 2, c.red);
            g.set(lx + 2, ey + 2, c.red);

            g.set(rx, ey, c.red);
            g.set(rx + 2, ey, c.red);
            g.set(rx + 1, ey + 1, c.red);
            g.set(rx, ey + 2, c.red);
            g.set(rx + 2, ey + 2, c.red);
        }
        EyeState::Wide => {
            g.fill_rect(lx, ey, 3, 3, c.eye);
            g.set(lx, ey, c.glint);
            g.set(lx + 1, ey + 1, c.visor);
            g.fill_rect(rx, ey, 3, 3, c.eye);
            g.set(rx, ey, c.glint);
            g.set(rx + 1, ey + 1, c.visor);
        }
        _ => {
            g.fill_rect(lx, ey, 2, 2, c.eye);
            g.set(lx, ey, c.glint);
            g.fill_rect(rx, ey, 2, 2, c.eye);
            g.set(rx, ey, c.glint);
        }
    }

    // Mouth and warm blush cheeks.
    let my = by + 5;
    match mood {
        MascotMood::Idle | MascotMood::Success | MascotMood::Asking | MascotMood::Swarm => {
            g.set(cx + 5, my, c.eye);
            g.set(cx + 6, my + 1, c.eye);
            g.set(cx + 9, my + 1, c.eye);
            g.set(cx + 10, my, c.eye);
            g.fill_rect(cx + 7, my + 1, 2, 1, c.eye);
            g.fill_rect(cx + 2, my, 2, 1, c.cheek);
            g.fill_rect(cx + 12, my, 2, 1, c.cheek);
        }
        MascotMood::Error => {
            // Clenched zigzag angry mouth.
            g.set(cx + 4, my + 1, c.red);
            g.set(cx + 5, my, c.red);
            g.set(cx + 6, my + 1, c.red);
            g.set(cx + 7, my, c.red);
            g.set(cx + 8, my + 1, c.red);
            g.set(cx + 9, my, c.red);
            g.set(cx + 10, my + 1, c.red);
        }
        MascotMood::Listening => {
            let open = (tick / 2) % 2 == 0;
            if open {
                g.fill_rect(cx + 6, my - 1, 4, 2, c.eye);
                g.fill_rect(cx + 7, my, 2, 1, c.visor);
            } else {
                g.fill_rect(cx + 7, my, 2, 1, c.eye);
            }
            g.set(cx + 2, my, c.cheek);
            g.set(cx + 13, my, c.cheek);
        }
        MascotMood::Confirm => {
            g.fill_rect(cx + 6, my, 4, 1, c.amber);
        }
        _ => {
            g.fill_rect(cx + 6, my, 4, 1, c.eye);
        }
    }

    // Boots anchored to `by` so hops lift the entire body and never overwrite chassis bezel.
    let active_step = matches!(
        mood,
        MascotMood::Working
            | MascotMood::Editing
            | MascotMood::Searching
            | MascotMood::Testing
            | MascotMood::Listening
            | MascotMood::Error
    );
    let lift_l = if active_step && (tick / 3) % 2 == 0 { 1 } else { 0 };
    let lift_r = if active_step && (tick / 3) % 2 == 1 { 1 } else { 0 };
    let foot_y = by + 9;
    g.fill_rect(cx + 3, foot_y, 3, (2 - lift_l) as usize, c.feet);
    g.fill_rect(cx + 10, foot_y, 3, (2 - lift_r) as usize, c.feet);
    if mood == MascotMood::Success && bob == -1 {
        g.set(cx + 4, foot_y + 2, shade_rgb(c.feet, 0.3));
        g.set(cx + 11, foot_y + 2, shade_rgb(c.feet, 0.3));
    }

    g
}

/// Medium mascot (`16 × 12` px = `16 × 6` terminal rows, plus 1 blank gap + 1 caption = 8 rows).
fn draw_medium_mascot(
    mood: MascotMood,
    profile: MascotProfile,
    theme: UiTheme,
    tick: usize,
    seed: usize,
) -> PixelGrid {
    let role = effective_role(mood, profile);
    let c = resolve_colors(mood, role, theme);
    let mut g = PixelGrid::new(16, 12);

    let bob = body_bob(mood, tick, seed);
    let sx = if mood == MascotMood::Error && tick % 4 == 0 { 1 } else { 0 };
    let by = 2 + bob; // Headgear y=by-1 (>=0), chassis y=by..=by+7, boots y=by+8..=by+9 (<=11).
    let cx = 2 + sx; // Chassis x=2..13 (12 px wide).

    // Headgear anchored to `by` (never clips at y < 0).
    match role {
        MascotProfile::Assistant => {
            let bud = if (tick / 5) % 2 == 0 { c.glint } else { c.eye };
            g.set(cx + 4, by - 1, bud);
            g.set(cx + 7, by - 1, if (tick / 5) % 2 == 1 { c.glint } else { c.eye });
        }
        MascotProfile::CoderBuild => {
            let led = if (tick / 4) % 2 == 0 { c.green } else { c.eye };
            g.fill_rect(cx + 1, by - 1, 10, 1, c.hi);
            g.set(cx + 1, by - 1, led);
            g.set(cx + 10, by - 1, led);
        }
        MascotProfile::CoderArchitect => {
            let sw = (tick / 3) % 4;
            g.fill_rect(cx + 2, by - 1, 8, 1, c.hi);
            g.set(cx + 4 + sw as isize, by - 1, c.glint);
        }
        MascotProfile::Research => {
            let p = if (tick / 3) % 2 == 0 { c.glint } else { c.eye };
            g.set(cx, by - 1, p);
            g.set(cx + 1, by - 1, c.body);
            g.set(cx + 10, by - 1, c.body);
            g.set(cx + 11, by - 1, p);
        }
        MascotProfile::Swarm => {
            let p = (tick / 3) % 3;
            g.set(cx + 2, by - 1, if p == 0 { c.amber } else { c.eye });
            g.set(cx + 5, by - 1, if p == 1 { c.glint } else { c.eye });
            g.set(cx + 6, by - 1, if p == 1 { c.glint } else { c.eye });
            g.set(cx + 9, by - 1, if p == 2 { c.amber } else { c.eye });
        }
    }

    // Small mood particle in top-right headroom.
    match mood {
        MascotMood::Error => {
            g.set(14, (by - 1).max(0), c.red);
            g.set(15, (by).max(0), c.amber);
        }
        MascotMood::Success => {
            let col = if (tick / 3) % 2 == 0 { c.green } else { c.amber };
            g.set(0, 0, col);
            g.set(15, 0, col);
        }
        MascotMood::Confirm | MascotMood::Asking => {
            let col = if mood == MascotMood::Confirm { c.amber } else { c.glint };
            if (tick / 5) % 2 == 0 {
                g.set(15, (by - 1).max(0), col);
            }
        }
        _ => {}
    }

    // Paws (side pixels).
    let (pl, pr) = match mood {
        MascotMood::Success => (-1, -1),
        MascotMood::Working | MascotMood::Editing | MascotMood::Testing => {
            if (tick / 2) % 2 == 0 { (0, 1) } else { (1, 0) }
        }
        MascotMood::Error => (-1, -1),
        _ => (0, 0),
    };
    g.fill_rect(cx - 1, by + 3 + pl, 1, 2, c.feet);
    g.fill_rect(cx + 12, by + 3 + pr, 1, 2, c.feet);

    // Chassis (`12 × 8` at y=by..=by+7).
    g.fill_rect(cx + 1, by, 10, 1, c.hi);
    g.fill_rect(cx, by + 1, 12, 5, c.body);
    g.fill_rect(cx, by + 6, 12, 1, c.sh);
    g.fill_rect(cx + 1, by + 7, 10, 1, c.deep_sh);

    // Visor (`10 × 5` at x=cx+1..=cx+10, y=by+1..=by+5).
    g.fill_rect(cx + 1, by + 1, 10, 5, c.visor);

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
    let lx = cx + 2 + dx;
    let rx = cx + 7 + dx;
    let ey = by + 2 + dy;

    match st {
        EyeState::Blink | EyeState::Sleepy => {
            g.fill_rect(lx, ey + 1, 2, 1, c.eye);
            g.fill_rect(rx, ey + 1, 2, 1, c.eye);
        }
        EyeState::Happy => {
            g.set(lx, ey + 1, c.eye);
            g.set(lx + 1, ey, c.eye);
            g.set(rx, ey, c.eye);
            g.set(rx + 1, ey + 1, c.eye);
        }
        EyeState::WinkRight => {
            g.fill_rect(lx, ey, 2, 2, c.eye);
            g.set(lx, ey, c.glint);
            g.fill_rect(rx, ey + 1, 2, 1, c.eye);
        }
        EyeState::Focus => {
            // Sharp half-lid focus (distinct from Blink).
            g.fill_rect(lx, ey, 2, 1, c.sh);
            g.fill_rect(lx, ey + 1, 2, 1, c.eye);
            g.fill_rect(rx, ey, 2, 1, c.sh);
            g.fill_rect(rx, ey + 1, 2, 1, c.eye);
        }
        EyeState::Angry => {
            g.set(lx, ey, c.amber);
            g.set(lx + 1, ey + 1, c.red);
            g.set(rx + 1, ey, c.amber);
            g.set(rx, ey + 1, c.red);
        }
        EyeState::ErrorX => {
            g.set(lx, ey, c.red);
            g.set(lx + 1, ey + 1, c.red);
            g.set(rx + 1, ey, c.red);
            g.set(rx, ey + 1, c.red);
        }
        EyeState::Wide => {
            g.fill_rect(lx, ey, 2, 2, c.eye);
            g.set(lx, ey, c.glint);
            g.fill_rect(rx, ey, 2, 2, c.eye);
            g.set(rx, ey, c.glint);
            g.set(lx + 1, ey, c.glint);
            g.set(rx + 1, ey, c.glint);
        }
        _ => {
            g.fill_rect(lx, ey, 2, 2, c.eye);
            g.set(lx, ey, c.glint);
            g.fill_rect(rx, ey, 2, 2, c.eye);
            g.set(rx, ey, c.glint);
        }
    }

    // Mouth (`y=by+4..=by+5`).
    match mood {
        MascotMood::Idle | MascotMood::Success | MascotMood::Asking | MascotMood::Swarm => {
            g.set(cx + 4, by + 4, c.eye);
            g.fill_rect(cx + 5, by + 5, 2, 1, c.eye);
            g.set(cx + 7, by + 4, c.eye);
            g.set(cx + 2, by + 4, c.cheek);
            g.set(cx + 9, by + 4, c.cheek);
        }
        MascotMood::Error => {
            g.set(cx + 4, by + 5, c.red);
            g.set(cx + 5, by + 4, c.red);
            g.set(cx + 6, by + 4, c.red);
            g.set(cx + 7, by + 5, c.red);
        }
        MascotMood::Listening => {
            g.fill_rect(cx + 5, by + 4, 2, if (tick / 2) % 2 == 0 { 2 } else { 1 }, c.eye);
        }
        MascotMood::Confirm => {
            g.fill_rect(cx + 4, by + 4, 4, 1, c.amber);
        }
        _ => {
            g.fill_rect(cx + 4, by + 4, 4, 1, c.eye);
        }
    }

    // Boots anchored to `by` (height 2 or 1 when lifted — never deleted completely!).
    let active_step = matches!(
        mood,
        MascotMood::Working
            | MascotMood::Editing
            | MascotMood::Searching
            | MascotMood::Testing
            | MascotMood::Listening
            | MascotMood::Error
    );
    let lift_l = if active_step && (tick / 3) % 2 == 0 { 1 } else { 0 };
    let lift_r = if active_step && (tick / 3) % 2 == 1 { 1 } else { 0 };
    g.fill_rect(cx + 2, by + 8, 2, (2 - lift_l) as usize, c.feet);
    g.fill_rect(cx + 8, by + 8, 2, (2 - lift_r) as usize, c.feet);

    if mood == MascotMood::Listening && (tick / 2) % 2 == 0 {
        g.set(0, by + 2, c.glint);
        g.set(15, by + 2, c.glint);
    }

    g
}

/// Small expressive pixel mascot (`10 × 6` px = `10 × 3` rows, used in narrow side stage and landing walker).
fn draw_small_mascot(
    mood: MascotMood,
    profile: MascotProfile,
    theme: UiTheme,
    tick: usize,
    seed: usize,
    facing_right: Option<bool>,
) -> PixelGrid {
    let role = effective_role(mood, profile);
    let c = resolve_colors(mood, role, theme);
    let mut g = PixelGrid::new(MASCOT_WALKER_WIDTH, 6);

    // Role top accent (`y=0`).
    match role {
        MascotProfile::Assistant => {
            let bud = if (tick / 6) % 2 == 0 { c.glint } else { c.eye };
            g.set(4, 0, bud);
            g.set(5, 0, c.sh);
        }
        MascotProfile::CoderBuild => {
            g.fill_rect(1, 0, 8, 1, c.hi);
            g.set(1, 0, if (tick / 4) % 2 == 0 { c.green } else { c.eye });
            g.set(8, 0, c.eye);
        }
        MascotProfile::CoderArchitect => {
            g.set(2, 0, c.eye);
            g.set(4, 0, c.glint);
            g.set(5, 0, c.glint);
            g.set(7, 0, c.eye);
        }
        MascotProfile::Research => {
            g.set(1, 0, c.glint);
            g.set(8, 0, c.glint);
        }
        MascotProfile::Swarm => {
            let p = (tick / 3) % 3;
            g.set(2, 0, if p == 0 { c.amber } else { c.eye });
            g.set(5, 0, if p == 1 { c.glint } else { c.eye });
            g.set(7, 0, if p == 2 { c.amber } else { c.eye });
        }
    }

    // Chassis (`y=1..=4`).
    g.fill_rect(1, 1, 8, 1, c.hi);
    g.fill_rect(0, 2, 10, 2, c.body);
    g.fill_rect(1, 4, 8, 1, c.sh);

    // Visor (`8 × 2` at x=1..=8, y=2..=3).
    g.fill_rect(1, 2, 8, 2, c.visor);

    let st = eye_state(mood, tick, seed);
    let dx: isize = match facing_right {
        Some(true) => 1,
        Some(false) => 0,
        None => match st {
            EyeState::LookLeft => 0,
            EyeState::LookRight => 2,
            _ => 1,
        },
    };
    let lx = 2 + dx.min(1);
    let rx = 5 + dx.min(2);
    match st {
        EyeState::Blink | EyeState::Sleepy => {
            g.set(lx, 2, c.eye);
            g.set(rx, 2, c.eye);
        }
        EyeState::Happy => {
            g.set(lx, 2, c.glint);
            g.set(rx, 2, c.glint);
            g.fill_rect(3, 3, 4, 1, c.eye);
        }
        EyeState::Angry | EyeState::ErrorX => {
            g.set(lx, 2, c.red);
            g.set(rx, 2, c.red);
            g.set(3, 3, c.red);
            g.set(6, 3, c.red);
        }
        EyeState::Focus => {
            g.set(lx, 2, c.eye);
            g.set(rx, 2, c.eye);
            g.fill_rect(4, 3, 2, 1, c.eye);
        }
        _ => {
            g.set(lx, 2, c.glint);
            g.set(rx, 2, c.eye);
            g.fill_rect(3, 3, 3, 1, c.eye);
        }
    }

    // Animated boots (`y=5`).
    match (tick / 3) % 4 {
        0 => {
            g.fill_rect(2, 5, 2, 1, c.feet);
            g.fill_rect(6, 5, 2, 1, c.feet);
        }
        1 => {
            g.fill_rect(1, 5, 2, 1, c.feet);
            g.fill_rect(6, 5, 1, 1, c.feet);
        }
        2 => {
            g.fill_rect(2, 5, 2, 1, c.feet);
            g.fill_rect(6, 5, 2, 1, c.feet);
        }
        _ => {
            g.fill_rect(3, 5, 1, 1, c.feet);
            g.fill_rect(5, 5, 2, 1, c.feet);
        }
    }

    g
}

/// Renders the landing-screen ANSI half-block mascot at the chosen tier.
/// Returns `(col_width, ansi_rows)`.
pub fn render_landing_mascot_ansi(
    tier: MascotTier,
    mood: MascotMood,
    profile: MascotProfile,
    theme: UiTheme,
    tick: usize,
    seed: usize,
    facing_right: bool,
    base_bg: Option<(u8, u8, u8)>,
) -> (usize, Vec<String>) {
    let grid = match tier {
        MascotTier::Large => draw_large_mascot(mood, profile, theme, tick, seed),
        MascotTier::Medium => draw_medium_mascot(mood, profile, theme, tick, seed),
        MascotTier::Small => draw_small_mascot(mood, profile, theme, tick, seed, Some(facing_right)),
    };
    (grid.w, grid.to_ansi_rows(base_bg))
}

pub fn render_walker_ansi(
    mood: MascotMood,
    profile: MascotProfile,
    theme: UiTheme,
    tick: usize,
    facing_right: bool,
    base_bg: Option<(u8, u8, u8)>,
) -> (usize, Vec<String>) {
    render_landing_mascot_ansi(MascotTier::Small, mood, profile, theme, tick, 0, facing_right, base_bg)
}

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

pub fn short_phrase(mood: MascotMood) -> &'static str {
    match mood {
        MascotMood::Idle => "ready",
        MascotMood::Thinking => "think",
        MascotMood::Planning => "plan",
        MascotMood::Searching => "find",
        MascotMood::Reading => "read",
        MascotMood::Working => "run",
        MascotMood::Editing => "edit",
        MascotMood::Testing => "test",
        MascotMood::Swarm => "swarm",
        MascotMood::Listening => "hear",
        MascotMood::Asking => "pick?",
        MascotMood::Confirm => "ok?",
        MascotMood::Success => "done!",
        MascotMood::Error => "fail!",
    }
}

pub fn active_phrase(mood: MascotMood, tick: usize, seed: usize) -> (&'static str, bool) {
    let slot = tick / 44;
    match mood {
        MascotMood::Idle => ("ready", false),
        MascotMood::Thinking => (THINKING_VERBS[(seed + slot) % THINKING_VERBS.len()], true),
        MascotMood::Planning => {
            if slot == 0 {
                ("planning", true)
            } else {
                (PLANNING_VERBS[(seed + slot) % PLANNING_VERBS.len()], true)
            }
        }
        MascotMood::Searching => (SEARCHING_VERBS[(seed + slot) % SEARCHING_VERBS.len()], true),
        MascotMood::Reading => (READING_VERBS[(seed + slot) % READING_VERBS.len()], true),
        MascotMood::Working => (WORKING_VERBS[(seed + slot) % WORKING_VERBS.len()], true),
        MascotMood::Editing => (EDITING_VERBS[(seed + slot) % EDITING_VERBS.len()], true),
        MascotMood::Testing => (TESTING_VERBS[(seed + slot) % TESTING_VERBS.len()], true),
        MascotMood::Swarm => (SWARM_VERBS[(seed + slot) % SWARM_VERBS.len()], true),
        MascotMood::Listening => (LISTENING_QUIPS[(seed + slot) % LISTENING_QUIPS.len()], true),
        MascotMood::Asking => (ASKING_QUIPS[seed % ASKING_QUIPS.len()], false),
        MascotMood::Confirm => (CONFIRM_QUIPS[seed % CONFIRM_QUIPS.len()], false),
        MascotMood::Success => (SUCCESS_QUIPS[seed % SUCCESS_QUIPS.len()], false),
        MascotMood::Error => ("failed!", false),
    }
}

fn render_shimmer_text(
    mood: MascotMood,
    theme: UiTheme,
    text: &str,
    tick: usize,
    max_cols: usize,
) -> Vec<Span<'static>> {
    if max_cols == 0 || text.is_empty() || text.width() > max_cols {
        return Vec::new();
    }
    let (base_col, mid_col, peak_col) = mood.caption_palette(theme);
    if !mood.is_animated_caption() {
        return vec![Span::styled(text.to_string(), Style::default().fg(mid_col))];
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

pub fn render_shimmer_spans_themed(
    mood: MascotMood,
    theme: UiTheme,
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
        return render_shimmer_text(mood, theme, chosen, tick, max_cols);
    }

    // No trailing spaces: exact visible width drives frame-by-frame re-centering.
    let fits_dots = chosen.width() + 3 <= max_cols;
    let dots = if fits_dots {
        match (tick / 10) % 4 {
            0 => "",
            1 => ".",
            2 => "..",
            _ => "...",
        }
    } else {
        ""
    };
    let mut spans = render_shimmer_text(mood, theme, chosen, tick, chosen.width());
    if !dots.is_empty() {
        let (base_col, _, _) = mood.caption_palette(theme);
        spans.push(Span::styled(dots.to_string(), Style::default().fg(base_col)));
    }
    spans
}

pub fn render_shimmer_spans(
    mood: MascotMood,
    tick: usize,
    seed: usize,
    max_cols: usize,
) -> Vec<Span<'static>> {
    render_shimmer_spans_themed(mood, UiTheme::TokyoNight, tick, seed, max_cols)
}

/// Renders sprite rows + 1 guaranteed blank breathing row + centered caption.
pub fn render_mascot_lines_tiered(
    mood: MascotMood,
    profile: MascotProfile,
    theme: UiTheme,
    tick: usize,
    seed: usize,
    tier: MascotTier,
) -> Vec<Line<'static>> {
    let stage_w = tier.stage_width() as usize;
    let grid = match tier {
        MascotTier::Large => draw_large_mascot(mood, profile, theme, tick, seed),
        MascotTier::Medium => draw_medium_mascot(mood, profile, theme, tick, seed),
        MascotTier::Small => draw_small_mascot(mood, profile, theme, tick, seed, None),
    };
    let left_pad = stage_w.saturating_sub(grid.w) / 2;
    let mut lines = grid.to_ratatui_lines(left_pad);

    // Guaranteed blank breathing row so status text never sits flush against feet.
    lines.push(Line::raw(""));

    let spans = render_shimmer_spans_themed(mood, theme, tick, seed, stage_w);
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

pub fn render_inline_face_spans(
    mood: MascotMood,
    profile: MascotProfile,
    theme: UiTheme,
    tick: usize,
    seed: usize,
) -> Vec<Span<'static>> {
    let (body_c, eye_c, _) = effective_role(mood, profile).theme_palette(theme);
    let p = theme.theme_palette();
    let visor_bg = Color::Rgb(p.face_bg.0, p.face_bg.1, p.face_bg.2);
    let eye_fg = match mood {
        MascotMood::Error | MascotMood::Success | MascotMood::Confirm | MascotMood::Listening => {
            let (r, g, b) = mood.theme_accent(theme);
            Color::Rgb(r, g, b)
        }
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

    const ALL_MOODS: &[MascotMood] = &[
        MascotMood::Idle,
        MascotMood::Thinking,
        MascotMood::Planning,
        MascotMood::Searching,
        MascotMood::Reading,
        MascotMood::Working,
        MascotMood::Editing,
        MascotMood::Testing,
        MascotMood::Swarm,
        MascotMood::Listening,
        MascotMood::Asking,
        MascotMood::Confirm,
        MascotMood::Success,
        MascotMood::Error,
    ];

    #[test]
    fn caption_verbs_are_concise_and_unique() {
        for w in THINKING_VERBS {
            assert!(w.width() <= 13, "verb too wide: {w}");
        }
        for w in EDITING_VERBS {
            assert!(w.width() <= 13, "editing verb too wide: {w}");
        }
        let mut seen = std::collections::HashSet::new();
        for q in SUCCESS_QUIPS {
            assert!(seen.insert(*q), "duplicate success quip: {q}");
        }
    }

    #[test]
    fn ellipsis_recenters_by_exact_visible_width() {
        let mut widths = Vec::new();
        let mut pads = Vec::new();
        for tick in [0usize, 10, 20, 30] {
            let lines = render_mascot_lines_tiered(
                MascotMood::Working,
                MascotProfile::Assistant,
                UiTheme::TokyoNight,
                tick,
                0,
                MascotTier::Medium,
            );
            let cap = lines.last().unwrap();
            let full: String = cap.spans.iter().map(|s| s.content.as_ref()).collect();
            let trimmed = full.trim_end();
            let pad = full.chars().take_while(|c| *c == ' ').count();
            widths.push(trimmed.trim_start().width());
            pads.push(pad);
            assert_eq!(full, trimmed, "caption must not carry trailing spaces");
        }
        assert_eq!(widths[1], widths[0] + 1);
        assert_eq!(widths[2], widths[0] + 2);
        assert_eq!(widths[3], widths[0] + 3);
        // Each added dot decreases left padding by 0 or 1 to stay centered.
        assert!(pads[3] <= pads[0]);
    }

    #[test]
    fn all_tiers_have_blank_breathing_row_before_caption() {
        for tier in [MascotTier::Large, MascotTier::Medium, MascotTier::Small] {
            for &mood in ALL_MOODS {
                for tick in [0usize, 4, 8, 12, 20, 36] {
                    let lines = render_mascot_lines_tiered(
                        mood,
                        MascotProfile::Assistant,
                        UiTheme::TokyoNight,
                        tick,
                        3,
                        tier,
                    );
                    assert_eq!(lines.len(), tier.stage_height() as usize);
                    let gap_line: String = lines[lines.len() - 2]
                        .spans
                        .iter()
                        .map(|s| s.content.as_ref())
                        .collect();
                    assert!(gap_line.trim().is_empty(), "missing gap row on {tier:?} {mood:?} tick={tick}: {gap_line:?}");
                    for line in &lines {
                        let w: usize = line.spans.iter().map(|s| s.content.width()).sum();
                        assert!(w <= tier.stage_width() as usize, "{tier:?} overflow {w}");
                    }
                }
            }
        }
    }

    #[test]
    fn error_and_success_moods_animate_across_frames() {
        let mut error_frames = std::collections::HashSet::new();
        let mut ok_frames = std::collections::HashSet::new();
        for tick in 0..24 {
            let e: String = render_mascot_lines_tiered(
                MascotMood::Error,
                MascotProfile::Assistant,
                UiTheme::Catppuccin,
                tick,
                1,
                MascotTier::Large,
            )
            .into_iter()
            .map(|l| l.spans.into_iter().map(|s| s.content.into_owned()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
            error_frames.insert(e);
            let s: String = render_mascot_lines_tiered(
                MascotMood::Success,
                MascotProfile::Assistant,
                UiTheme::Catppuccin,
                tick,
                1,
                MascotTier::Large,
            )
            .into_iter()
            .map(|l| l.spans.into_iter().map(|s| s.content.into_owned()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
            ok_frames.insert(s);
        }
        assert!(error_frames.len() >= 4, "error mood must animate expressively");
        assert!(ok_frames.len() >= 3, "success mood must animate");
    }

    #[test]
    fn face_expressions_are_always_3_cols_wide() {
        for &mood in ALL_MOODS {
            for seed in [0usize, 13, 42] {
                for tick in 0..200 {
                    let face = mood.face_str(tick, seed);
                    assert_eq!(face.width(), 3, "{mood:?} seed={seed} tick={tick}: {face:?}");
                }
            }
        }
    }
}
