use crate::config::UiTheme;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthChar;

pub const MASCOT_STAGE_WIDTH: u16 = 18;
pub const MASCOT_WIDE_STAGE_WIDTH: u16 = 24;
pub const MASCOT_HEIGHT: u16 = 5;
pub const MASCOT_WIDE_HEIGHT: u16 = 5;
const BUDDY_CENTER_SPAN: usize = 17;

/// Distinct mascot silhouette & behavior decoupled from user-selected `UiTheme` colors.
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

    pub fn cap_glyph(self) -> &'static str {
        match self {
            MascotProfile::Assistant => " ▄▄▄▄▄ ",
            MascotProfile::CoderBuild => "▟▀▀▀▀▀▙",
            MascotProfile::CoderArchitect => "┌┴───┴┐",
            MascotProfile::Research => "◉▄▄▄▄▄◉",
            MascotProfile::Swarm => "▲▄▄▄▄▄▲",
        }
    }

    pub fn compact_cap(self) -> &'static str {
        match self {
            MascotProfile::Assistant => "▄▄▄▄▄",
            MascotProfile::CoderBuild => "▟▀▀▀▙",
            MascotProfile::CoderArchitect => "┌───┐",
            MascotProfile::Research => "◉▄▄▄◉",
            MascotProfile::Swarm => "▲▄▄▄▲",
        }
    }

    pub fn walker_top_glyph(self) -> &'static str {
        match self {
            MascotProfile::Assistant => " ▄▄▄▄▄ ",
            MascotProfile::CoderBuild => "▟▀▀▀▀▀▙",
            MascotProfile::CoderArchitect => "┌┴───┴┐",
            MascotProfile::Research => "◉▄▄▄▄▄◉",
            MascotProfile::Swarm => "▲▄▄▄▄▄▲",
        }
    }

    pub fn walker_antenna(self, tick: usize) -> &'static str {
        match self {
            MascotProfile::Assistant => match (tick / 10) % 3 {
                0 => "   ·   ",
                1 => "     ✧ ",
                _ => "       ",
            },
            MascotProfile::CoderBuild => match (tick / 6) % 3 {
                0 => "  ‹/›  ",
                1 => "   ✦   ",
                _ => "  · ·  ",
            },
            MascotProfile::CoderArchitect => match (tick / 8) % 3 {
                0 => "   ◇   ",
                1 => "  ┌─┐  ",
                _ => "   ·   ",
            },
            MascotProfile::Research => match (tick / 5) % 4 {
                0 => "  ·◉·  ",
                1 => " ‹ ◉ › ",
                2 => " ((◉)) ",
                _ => "   ◉   ",
            },
            MascotProfile::Swarm => match (tick / 4) % 4 {
                0 => " ▪ · ▫ ",
                1 => " ▫ ✧ ▪ ",
                2 => " · ▪ ▫ ",
                _ => " ▫ · ▪ ",
            },
        }
    }
}

fn theme_face_bg(theme: UiTheme) -> Color {
    let (r, g, b) = theme.theme_palette().face_bg;
    Color::Rgb(r, g, b)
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

pub const SUCCESS_QUIPS: &[&str] = &["done!", "all set", "ready", "finished!", "sorted!", "complete!"];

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

    fn palette(self) -> (Color, Color, Color) {
        match self {
            MascotMood::Thinking | MascotMood::Asking | MascotMood::Swarm => (
                Color::Rgb(118, 102, 166),
                Color::Rgb(192, 132, 252),
                Color::Rgb(255, 255, 255),
            ),
            MascotMood::Testing => (
                Color::Rgb(40, 136, 102),
                Color::Rgb(52, 211, 153),
                Color::Rgb(236, 253, 245),
            ),
            MascotMood::Planning => (
                Color::Rgb(99, 102, 241),
                Color::Rgb(165, 180, 252),
                Color::Rgb(255, 255, 255),
            ),
            MascotMood::Searching | MascotMood::Working => (
                Color::Rgb(56, 120, 168),
                Color::Rgb(56, 189, 248),
                Color::Rgb(240, 249, 255),
            ),
            MascotMood::Reading => (
                Color::Rgb(45, 136, 152),
                Color::Rgb(103, 232, 249),
                Color::Rgb(236, 254, 255),
            ),
            MascotMood::Listening => (
                Color::Rgb(157, 78, 128),
                Color::Rgb(244, 114, 182),
                Color::Rgb(255, 241, 242),
            ),
            MascotMood::Confirm => (
                Color::Rgb(161, 106, 26),
                Color::Rgb(245, 158, 11),
                Color::Rgb(255, 251, 235),
            ),
            MascotMood::Success => (
                Color::Rgb(52, 138, 86),
                Color::Rgb(74, 222, 128),
                Color::Rgb(240, 253, 244),
            ),
            MascotMood::Error => (
                Color::Rgb(168, 72, 72),
                Color::Rgb(248, 113, 113),
                Color::Rgb(254, 242, 242),
            ),
            MascotMood::Idle => (
                Color::Rgb(100, 116, 139),
                Color::Rgb(148, 163, 184),
                Color::Rgb(226, 232, 240),
            ),
        }
    }

    fn face_str(self, tick: usize, seed: usize) -> &'static str {
        const WIN: usize = 44;
        let window = tick / WIN;
        let local = tick % WIN;

        // Calm idle baseline during ~55% of each window with gentle natural blinks;
        // varied, slower micro-animations occupy the rest of the window and never repeat back-to-back.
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
                // Dedicated radar scan with gentle pauses and sparkle on hit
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
            MascotMood::Reading => {
                // Left-to-right page reading sweep with natural blink between lines
                let rstep = (tick / 3) % 10;
                match rstep {
                    0 | 1 => "◄_◄",
                    2 | 3 => "•_•",
                    4 | 5 => "►_►",
                    6 => "·_·",
                    7 | 8 => "◄_◄",
                    _ => "◔_◔",
                }
            }
            MascotMood::Working => {
                if local < 24 {
                    return match local {
                        16 | 17 => "·_·",
                        _ => "■_■",
                    };
                }
                let step = (local - 24) / 3;
                match gesture_pick(seed, window, 5, 6) {
                    0 => ["█▀▀", "▀█▀", "▀▀█", "▀█▀", "█▀▀", "■_■"][step % 6],
                    1 => ["▄_▄", "█_▄", "█_█", "▄_█", "▀_▀", "■_■"][step % 6],
                    2 => ["▪_■", "▪_■", "■_▪", "■_▪", "▸_▸", "■_■"][step % 6],
                    3 => ["-_-", "·_·", "-_-", "•‿•", "•‿•", "■_■"][step % 6],
                    4 => ["✧_✧", "✦_✦", "✦_✦", "✧_✧", "◦_◦", "■_■"][step % 6],
                    _ => ["▀_▄", "▄_▀", "░_░", "▒_▒", "▓_▓", "■_■"][step % 6],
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

/// Picks the current dynamic word (~every 3.15s at 13 FPS for active moods; frozen once for Asking/Confirm/Success).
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

/// Renders a phrase with a smooth letter-by-letter shimmer wave sweeping across it.
fn render_shimmer_text(
    mood: MascotMood,
    text: &str,
    tick: usize,
    max_cols: usize,
) -> Vec<Span<'static>> {
    if max_cols == 0 {
        return Vec::new();
    }
    let mut clipped = Vec::with_capacity(text.len());
    let mut used = 0usize;
    for ch in text.chars() {
        let w = ch.width().unwrap_or(1);
        if used + w > max_cols {
            break;
        }
        clipped.push(ch);
        used += w;
    }

    if clipped.is_empty() {
        return Vec::new();
    }

    let (base_col, mid_col, peak_col) = mood.palette();
    let wave_len = clipped.len() + 8;
    let center = ((tick / 2) % wave_len) as isize;

    clipped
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

/// Renders the active phrase with a smooth letter-by-letter shimmer wave sweeping across it.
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
    let suffix = if animate_dots {
        match (tick / 9) % 4 {
            0 => "",
            1 => ".",
            2 => "..",
            _ => "...",
        }
    } else {
        ""
    };

    let full = format!("{word}{suffix}");
    render_shimmer_text(mood, &full, tick, max_cols)
}

/// Unified mascot renderer decoupled from color: `profile` picks the silhouette & animation,
/// `theme` picks the harmonized `(body, eyes, feet)` palette.
pub fn render_mascot_lines_for_profile(
    mood: MascotMood,
    profile: MascotProfile,
    theme: UiTheme,
    tick: usize,
    seed: usize,
    wide: bool,
) -> Vec<Line<'static>> {
    let effective_role = if mood == MascotMood::Searching && profile == MascotProfile::Assistant {
        MascotProfile::Research
    } else if mood == MascotMood::Swarm {
        MascotProfile::Swarm
    } else {
        profile
    };
    let (body_c, eye_c, feet_c) = effective_role.theme_palette(theme);
    let body = Style::default().fg(body_c);
    let face_fg = match mood {
        MascotMood::Error | MascotMood::Success | MascotMood::Listening => mood.accent(),
        _ => eye_c,
    };
    let face = Style::default()
        .fg(face_fg)
        .bg(theme_face_bg(theme))
        .add_modifier(Modifier::BOLD);
    let feet = Style::default().fg(feet_c);
    let glint = Style::default().fg(eye_c);

    let expr = mood.face_str(tick, seed);
    let local = tick % 44;
    let feet_glyph = match mood {
        MascotMood::Success if local >= 24 && (local - 24) % 16 >= 2 && (local - 24) % 16 <= 5 => "▘   ▝",
        MascotMood::Listening => match (tick / 5) % 4 {
            1 => "▘  ▝▀",
            3 => "▀▘  ▝",
            _ => "▀▘ ▝▀",
        },
        MascotMood::Planning => match (tick / 6) % 3 {
            1 => "▘  ▝▀",
            _ => "▀▘ ▝▀",
        },
        MascotMood::Testing | MascotMood::Working | MascotMood::Searching if local >= 24 => {
            match ((local - 24) / 4) % 4 {
                0 => "▘  ▝▀",
                2 => "▀▘  ▝",
                _ => "▀▘ ▝▀",
            }
        }
        _ => "▀▘ ▝▀",
    };

    let (wl, wr) = match mood {
        MascotMood::Listening => match (tick / 3) % 3 {
            0 => ("( ", " )"),
            1 => ("((", "))"),
            _ => ("  ", "  "),
        },
        MascotMood::Searching | MascotMood::Testing => match (tick / 3) % 4 {
            0 => ("· ", " ·"),
            1 => ("‹ ", " ›"),
            2 => ("( ", " )"),
            _ => ("  ", "  "),
        },
        _ => match effective_role {
            MascotProfile::Swarm => match (tick / 4) % 3 {
                0 => ("▪ ", " ▫"),
                1 => ("▫ ", " ▪"),
                _ => ("  ", "  "),
            },
            MascotProfile::CoderBuild => match (tick / 6) % 4 {
                0 => ("✦ ", "  "),
                2 => ("  ", " ✦"),
                _ => ("  ", "  "),
            },
            MascotProfile::CoderArchitect => match (tick / 8) % 3 {
                0 => ("◇ ", "  "),
                2 => ("  ", " ◇"),
                _ => ("  ", "  "),
            },
            _ => ("  ", "  "),
        },
    };

    let stage_w = if wide {
        MASCOT_WIDE_STAGE_WIDTH as usize
    } else {
        MASCOT_STAGE_WIDTH as usize
    };
    let center_pad: usize = if wide { 8 } else { 5 };
    let face_pad = center_pad.saturating_sub(3);
    let antenna = match mood {
        MascotMood::Listening => match (tick / 4) % 3 {
            0 => "  ♪ ~  ",
            1 => "  ~ ♪  ",
            _ => "       ",
        },
        _ => effective_role.walker_antenna(tick),
    };
    let r_ant = Line::from(vec![
        Span::raw(" ".repeat(center_pad)),
        Span::styled(antenna, glint),
    ]);
    let r_cap = Line::from(vec![
        Span::raw(" ".repeat(center_pad)),
        Span::styled(effective_role.cap_glyph(), body),
    ]);
    let r_face = Line::from(vec![
        Span::raw(" ".repeat(face_pad)),
        Span::styled(wl, glint),
        Span::styled("▐", body),
        Span::styled(format!(" {expr} "), face),
        Span::styled("▌", body),
        Span::styled(wr, glint),
    ]);
    let r_feet = Line::from(vec![
        Span::raw(" ".repeat(center_pad + 1)),
        Span::styled(feet_glyph, feet),
    ]);

    let spans = render_shimmer_spans(mood, tick, seed, stage_w);
    let actual_w: usize = spans.iter().map(|s| s.content.chars().count()).sum();
    let max_pad = stage_w.saturating_sub(actual_w);
    let pad = if wide {
        (stage_w.saturating_sub(actual_w) / 2).min(max_pad)
    } else {
        (BUDDY_CENTER_SPAN.saturating_sub(actual_w) / 2).min(max_pad)
    };
    let mut r_caption_spans = Vec::with_capacity(spans.len() + 1);
    if pad > 0 {
        r_caption_spans.push(Span::raw(" ".repeat(pad)));
    }
    r_caption_spans.extend(spans);
    let r_caption = Line::from(r_caption_spans);

    vec![r_ant, r_cap, r_face, r_feet, r_caption]
}

pub fn render_inline_face_for_profile(
    mood: MascotMood,
    profile: MascotProfile,
    theme: UiTheme,
    tick: usize,
) -> Span<'static> {
    let expr = mood.face_str(tick, 0);
    let fg = if mood == MascotMood::Idle {
        profile.theme_palette(theme).0
    } else {
        mood.accent()
    };
    Span::styled(
        format!("▐{expr}▌"),
        Style::default()
            .fg(fg)
            .bg(theme_face_bg(theme))
            .add_modifier(Modifier::BOLD),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use unicode_width::UnicodeWidthStr;

    #[test]
    fn has_at_least_40_thinking_synonyms() {
        assert!(THINKING_VERBS.len() >= 40);
        for w in THINKING_VERBS {
            assert!(w.chars().count() <= 13, "verb too wide: {w}");
        }
    }

    #[test]
    fn has_planning_synonyms() {
        assert!(PLANNING_VERBS.len() >= 20);
        for w in PLANNING_VERBS {
            assert!(w.chars().count() <= 13, "planning verb too wide: {w}");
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
    fn success_captions_are_dead_centered_below_feet() {
        for q in SUCCESS_QUIPS {
            assert_eq!(
                q.chars().count() % 2,
                1,
                "success caption must be odd length for exact centering: {q}"
            );
        }
        // SUCCESS_QUIPS[0] == "done!" (len 5) -> pad = (15 - 5) / 2 = 5
        let lines = render_mascot_lines_for_profile(
            MascotMood::Success,
            MascotProfile::Assistant,
            UiTheme::TokyoNight,
            0,
            0,
            false,
        );
        assert_eq!(lines.len(), MASCOT_HEIGHT as usize);
        let caption: String = lines[4].spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(caption, "      done!");

        // Dotted active captions re-center as dots appear (tick/9 % 4 -> 0..=3 dots)
        let t0_lines = render_mascot_lines_for_profile(
            MascotMood::Thinking,
            MascotProfile::Assistant,
            UiTheme::TokyoNight,
            0,
            0,
            false,
        );
        let t0_cap: String = t0_lines[4].spans.iter().map(|s| s.content.as_ref()).collect();
        let t27_lines = render_mascot_lines_for_profile(
            MascotMood::Thinking,
            MascotProfile::Assistant,
            UiTheme::TokyoNight,
            27,
            0,
            false,
        );
        let t27_cap: String = t27_lines[4].spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(t0_cap.contains("thinking"));
        assert!(t27_cap.contains("thinking..."));
    }

    #[test]
    fn all_mood_frames_roles_and_themes_fit_stage() {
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
                let lines = render_mascot_lines_for_profile(MascotMood::Idle, role, theme, 4, 3, false);
                assert_eq!(lines.len(), MASCOT_HEIGHT as usize);
                for line in lines {
                    let w: usize = line.spans.iter().map(|s| s.content.width()).sum();
                    assert!(w <= MASCOT_STAGE_WIDTH as usize, "role {role:?} overflowed: {w}");
                }
            }
        }
        for mood in moods {
            for tick in 0..48 {
                let lines = render_mascot_lines_for_profile(mood, MascotProfile::Assistant, UiTheme::TokyoNight, tick, 7, false);
                assert_eq!(lines.len(), MASCOT_HEIGHT as usize);
                for line in lines {
                    let w: usize = line.spans.iter().map(|s| s.content.width()).sum();
                    assert!(
                        w <= MASCOT_STAGE_WIDTH as usize,
                        "mood {mood:?} tick {tick} overflowed width: {w}"
                    );
                }
                let inline = render_inline_face_for_profile(mood, MascotProfile::Assistant, UiTheme::TokyoNight, tick);
                assert!(inline.content.width() <= 7);
                let shimmer = render_shimmer_spans(mood, tick, 3, 12);
                let sw: usize = shimmer.iter().map(|s| s.content.width()).sum();
                assert!(sw <= 12);
            }
        }
    }

    #[test]
    fn mascot_animations_vary_across_windows_and_fit_stage() {
        use std::collections::HashSet;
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
                for tick in 0..240 {
                    let face = mood.face_str(tick, seed);
                    assert_eq!(
                        face.width(),
                        3,
                        "face width != 3 for {mood:?} seed={seed} tick={tick}: {face:?}"
                    );
                }
            }
        }
        for mood in [MascotMood::Working, MascotMood::Thinking] {
            let distinct: HashSet<&'static str> =
                (0..240).map(|t| mood.face_str(t, 7)).collect();
            assert!(
                distinct.len() >= 4,
                "expected >=4 distinct expressions for {mood:?}, got {distinct:?}"
            );
        }
    }

    #[test]
    fn shimmer_and_verb_lists_are_clean_and_bounded() {
        for v in THINKING_VERBS
            .iter()
            .chain(PLANNING_VERBS.iter())
            .chain(SEARCHING_VERBS.iter())
            .chain(READING_VERBS.iter())
            .chain(WORKING_VERBS.iter())
        {
            assert!(!v.trim().is_empty());
            assert!(v.chars().count() <= 14, "verb too long for mascot stage: {v}");
        }
        // Very narrow max_w still never panics or exceeds width
        for w in [0usize, 1, 3, 6, 15] {
            let sp = render_shimmer_spans(MascotMood::Searching, 17, 9, w);
            let total: usize = sp.iter().map(|s| s.content.width()).sum();
            assert!(total <= w, "shimmer exceeded max_w={w}: total={total}");
        }
    }
}
