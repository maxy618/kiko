//! Interactive multi-pane Swarm ("Рой") viewer and live user steering bar.

use super::prompt_bar::PromptLineState;
use super::{fit_single_line, pal, wrap_words};
use crate::swarm::{SwarmBoard, SwarmPostKind, WorkerState};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use std::sync::{Arc, Mutex};
use unicode_width::UnicodeWidthStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SwarmViewTab {
    #[default]
    Board,
    Agents,
    Overview,
}

impl SwarmViewTab {
    pub fn next(self) -> Self {
        match self {
            Self::Board => Self::Agents,
            Self::Agents => Self::Overview,
            Self::Overview => Self::Board,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwarmUiAction {
    PostMessage(String),
    KillWorker(String),
    NudgeWorker { name: String, message: String },
}

#[derive(Default)]
pub struct SwarmViewState {
    pub open: bool,
    pub tab: SwarmViewTab,
    pub selected_worker: usize,
    pub board_scroll: Option<usize>,
    pub board_max_scroll: usize,
    pub agent_log_scroll: Option<usize>,
    pub agent_log_max_scroll: usize,
    pub overview_scroll: usize,
    pub overview_max_scroll: usize,
    pub unread: usize,
    pub last_seen_posts: usize,
    pub composer_focused: bool,
    pub input: PromptLineState,
    pub confirm_kill: Option<String>,
    pub pending_actions: Vec<SwarmUiAction>,
}

impl SwarmViewState {
    pub fn note_post_count(&mut self, total: usize) {
        if self.open {
            self.last_seen_posts = total;
            self.unread = 0;
        } else if total > self.last_seen_posts {
            self.unread = self.unread.saturating_add(total - self.last_seen_posts);
            self.last_seen_posts = total;
        }
    }

    pub fn open_view(&mut self, total_posts: usize) {
        self.open = true;
        self.unread = 0;
        self.last_seen_posts = total_posts;
    }

    pub fn close_view(&mut self) {
        self.open = false;
        self.composer_focused = false;
        self.confirm_kill = None;
    }

    pub fn take_actions(&mut self) -> Vec<SwarmUiAction> {
        std::mem::take(&mut self.pending_actions)
    }

    fn selected_worker_name(&self, board: &SwarmBoard) -> Option<String> {
        board
            .members
            .get(self.selected_worker.min(board.members.len().saturating_sub(1)))
            .map(|m| m.name.clone())
    }
}

/// Returns `true` if the key was consumed (or closed the view).
pub fn handle_swarm_key(
    st: &mut SwarmViewState,
    board_arc: &Option<Arc<Mutex<SwarmBoard>>>,
    key: &KeyEvent,
) -> bool {
    if !st.open {
        return false;
    }

    if let Some(target) = st.confirm_kill.clone() {
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                st.pending_actions.push(SwarmUiAction::KillWorker(target));
                st.confirm_kill = None;
            }
            _ => st.confirm_kill = None,
        }
        return true;
    }

    if st.composer_focused {
        match key.code {
            KeyCode::Esc => {
                st.composer_focused = false;
                return true;
            }
            KeyCode::Enter => {
                let text = st.input.text().trim().to_string();
                if !text.is_empty() {
                    st.pending_actions.push(SwarmUiAction::PostMessage(text));
                    st.input.clear();
                    st.board_scroll = None;
                    st.tab = SwarmViewTab::Board;
                }
                st.composer_focused = false;
                return true;
            }
            _ => {
                let _ = st.input.handle_key(key);
                return true;
            }
        }
    }

    let member_count = board_arc
        .as_ref()
        .and_then(|b| b.lock().ok().map(|g| g.members.len()))
        .unwrap_or(0);

    match key.code {
        KeyCode::Esc => {
            st.close_view();
            true
        }
        KeyCode::Char('1') => {
            st.tab = SwarmViewTab::Board;
            true
        }
        KeyCode::Char('2') => {
            st.tab = SwarmViewTab::Agents;
            true
        }
        KeyCode::Char('3') => {
            st.tab = SwarmViewTab::Overview;
            true
        }
        KeyCode::Tab => {
            st.tab = st.tab.next();
            true
        }
        KeyCode::Char('i') => {
            st.composer_focused = true;
            true
        }
        KeyCode::Char('[') => {
            if member_count > 0 {
                st.selected_worker = if st.selected_worker == 0 {
                    member_count - 1
                } else {
                    st.selected_worker - 1
                };
                st.agent_log_scroll = None;
            }
            true
        }
        KeyCode::Char(']') => {
            if member_count > 0 {
                st.selected_worker = (st.selected_worker + 1) % member_count;
                st.agent_log_scroll = None;
            }
            true
        }
        KeyCode::Char('n') => {
            if let Some(arc) = board_arc {
                if let Ok(b) = arc.lock() {
                    if let Some(name) = st.selected_worker_name(&b) {
                        if name != "coordinator" {
                            st.pending_actions.push(SwarmUiAction::NudgeWorker {
                                name,
                                message: String::new(),
                            });
                        }
                    }
                }
            }
            true
        }
        KeyCode::Char('x') => {
            if let Some(arc) = board_arc {
                if let Ok(b) = arc.lock() {
                    if let Some(name) = st.selected_worker_name(&b) {
                        if name != "coordinator" {
                            st.confirm_kill = Some(name);
                        }
                    }
                }
            }
            true
        }
        KeyCode::Up | KeyCode::Char('k') => {
            scroll_active_pane(st, -1);
            true
        }
        KeyCode::Down | KeyCode::Char('j') => {
            scroll_active_pane(st, 1);
            true
        }
        KeyCode::PageUp => {
            scroll_active_pane(st, -8);
            true
        }
        KeyCode::PageDown => {
            scroll_active_pane(st, 8);
            true
        }
        KeyCode::Home => {
            match st.tab {
                SwarmViewTab::Board => st.board_scroll = Some(0),
                SwarmViewTab::Agents => st.agent_log_scroll = Some(0),
                SwarmViewTab::Overview => st.overview_scroll = 0,
            }
            true
        }
        KeyCode::End => {
            match st.tab {
                SwarmViewTab::Board => st.board_scroll = None,
                SwarmViewTab::Agents => st.agent_log_scroll = None,
                SwarmViewTab::Overview => st.overview_scroll = st.overview_max_scroll,
            }
            true
        }
        _ if key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('c')) => {
            st.close_view();
            true
        }
        _ => false,
    }
}

fn scroll_active_pane(st: &mut SwarmViewState, delta: isize) {
    match st.tab {
        SwarmViewTab::Board => {
            let cur = st.board_scroll.unwrap_or(st.board_max_scroll);
            let next = if delta < 0 {
                cur.saturating_sub((-delta) as usize)
            } else {
                cur.saturating_add(delta as usize)
            }
            .min(st.board_max_scroll);
            st.board_scroll = if next >= st.board_max_scroll {
                None
            } else {
                Some(next)
            };
        }
        SwarmViewTab::Agents => {
            let cur = st.agent_log_scroll.unwrap_or(st.agent_log_max_scroll);
            let next = if delta < 0 {
                cur.saturating_sub((-delta) as usize)
            } else {
                cur.saturating_add(delta as usize)
            }
            .min(st.agent_log_max_scroll);
            st.agent_log_scroll = if next >= st.agent_log_max_scroll {
                None
            } else {
                Some(next)
            };
        }
        SwarmViewTab::Overview => {
            let next = if delta < 0 {
                st.overview_scroll.saturating_sub((-delta) as usize)
            } else {
                st.overview_scroll.saturating_add(delta as usize)
            }
            .min(st.overview_max_scroll);
            st.overview_scroll = next;
        }
    }
}

fn author_color(author: &str) -> Color {
    let p = pal();
    match author {
        "coordinator" => p.accent,
        "user" => p.amber,
        "monitor" => p.red,
        other => {
            let hash = other.bytes().fold(0usize, |acc, b| acc.wrapping_mul(31).wrapping_add(b as usize));
            let choices = [p.secondary, p.green, p.accent_soft, p.amber];
            choices[hash % choices.len()]
        }
    }
}

fn state_badge(state: WorkerState) -> (&'static str, Color) {
    let p = pal();
    match state {
        WorkerState::Working => ("●", p.secondary),
        WorkerState::Waiting => ("○", p.text_muted),
        WorkerState::Done => ("✓", p.green),
        WorkerState::Stalled => ("!", p.amber),
        WorkerState::Error => ("×", p.red),
        WorkerState::Killed => ("·", p.text_dim),
    }
}

fn highlight_mentions(text: &str, base_fg: Color) -> Vec<Span<'static>> {
    let p = pal();
    let mut spans = Vec::new();
    for (i, word) in text.split(' ').enumerate() {
        if i > 0 {
            spans.push(Span::styled(" ", Style::default().fg(base_fg)));
        }
        let clean = word.trim_matches(|c: char| matches!(c, ',' | '.' | ':' | ';' | '!' | '?' | '(' | ')' | '`' | '*'));
        if clean.starts_with('@') && clean.len() > 1 {
            spans.push(Span::styled(
                word.to_string(),
                Style::default().fg(p.secondary).add_modifier(Modifier::BOLD),
            ));
        } else {
            spans.push(Span::styled(word.to_string(), Style::default().fg(base_fg)));
        }
    }
    spans
}

fn push_scrollbar_lines(
    total: usize,
    visible: usize,
    start: usize,
    area: Rect,
    frame: &mut Frame,
) {
    if total <= visible || area.height == 0 || area.width == 0 {
        return;
    }
    let track_h = area.height as usize;
    let thumb_h = ((visible * track_h) / total.max(1)).clamp(1, track_h);
    let max_s = total.saturating_sub(visible).max(1);
    let top = (start.min(max_s) * track_h.saturating_sub(thumb_h)) / max_s;
    let mut lines = Vec::with_capacity(track_h);
    for r in 0..track_h {
        let on = r >= top && r < top + thumb_h;
        lines.push(Line::from(Span::styled(
            if on { "┃" } else { "│" },
            Style::default().fg(if on { pal().accent } else { pal().divider }),
        )));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

pub fn render_swarm_view(
    frame: &mut Frame,
    area: Rect,
    board: &SwarmBoard,
    st: &mut SwarmViewState,
    tick: usize,
) -> Vec<(&'static str, &'static str)> {
    if area.height < 4 || area.width < 20 {
        return vec![("esc", "close")];
    }
    if st.selected_worker >= board.members.len() && !board.members.is_empty() {
        st.selected_worker = board.members.len() - 1;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // header + tabs
            Constraint::Length(1), // divider
            Constraint::Min(2),    // body (split-pane or single-pane)
            Constraint::Length(1), // divider
            Constraint::Length(1), // composer / kill confirm
        ])
        .split(area);

    // Header + tabs
    let p = pal();
    let title = if board.title.is_empty() { "swarm" } else { &board.title };
    let working_n = board.members.iter().filter(|m| m.name != "coordinator" && m.state == WorkerState::Working).count();
    let done_n = board.members.iter().filter(|m| m.name != "coordinator" && m.state == WorkerState::Done).count();
    let mut hdr = vec![
        Span::styled(" swarm ", Style::default().fg(p.ink_dark).bg(p.accent).add_modifier(Modifier::BOLD)),
        Span::raw(" "),
    ];
    let tabs = [
        (SwarmViewTab::Board, "1 board"),
        (SwarmViewTab::Agents, "2 agents"),
        (SwarmViewTab::Overview, "3 overview"),
    ];
    let mut used = 8usize;
    for (tab, lbl) in tabs {
        let active = st.tab == tab;
        let t_s = format!(" {lbl} ");
        if used + t_s.width() + 1 <= area.width as usize {
            hdr.push(Span::styled(
                t_s.clone(),
                if active {
                    Style::default().fg(p.text_bright).bg(p.surface_active).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(p.text_dim).bg(p.surface_card)
                },
            ));
            hdr.push(Span::raw(" "));
            used += t_s.width() + 1;
        }
    }
    let stats = format!("{working_n} active · {done_n} done");
    let rem = (area.width as usize).saturating_sub(used);
    if rem > stats.width() + 6 {
        let t_w = rem.saturating_sub(stats.width() + 2);
        let t_shown = fit_single_line(title, t_w);
        let gap = rem.saturating_sub(t_shown.width() + stats.width());
        hdr.push(Span::styled(t_shown, Style::default().fg(p.text_muted)));
        hdr.push(Span::raw(" ".repeat(gap)));
        hdr.push(Span::styled(stats, Style::default().fg(p.text_dim)));
    } else if rem >= stats.width() {
        hdr.push(Span::raw(" ".repeat(rem - stats.width())));
        hdr.push(Span::styled(stats, Style::default().fg(p.text_dim)));
    }
    frame.render_widget(Paragraph::new(Line::from(hdr)), chunks[0]);

    let rule = "─".repeat(area.width as usize);
    frame.render_widget(Paragraph::new(Line::from(Span::styled(rule.clone(), Style::default().fg(p.divider)))), chunks[1]);
    frame.render_widget(Paragraph::new(Line::from(Span::styled(rule, Style::default().fg(p.divider)))), chunks[3]);

    // Body: split-pane on wide terminals (>=96 cols), single-pane on narrow.
    let body = chunks[2];
    if body.width >= 96 {
        let roster_w = ((body.width as usize * 31) / 100).clamp(26, 36) as u16;
        let panes = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Length(roster_w),
                Constraint::Length(1),
                Constraint::Min(20),
            ])
            .split(body);
        render_roster(frame, panes[0], board, st.selected_worker);
        let sep_lines: Vec<Line<'static>> = (0..panes[1].height)
            .map(|_| Line::from(Span::styled("│", Style::default().fg(p.divider))))
            .collect();
        frame.render_widget(Paragraph::new(sep_lines), panes[1]);
        render_tab_pane(frame, panes[2], board, st);
    } else {
        render_tab_pane(frame, body, board, st);
    }

    // Bottom steering / confirmation row
    let composer_line = if let Some(ref target) = st.confirm_kill {
        Line::from(vec![
            Span::styled(" kill ", Style::default().fg(p.ink_dark).bg(p.red).add_modifier(Modifier::BOLD)),
            Span::raw(" "),
            Span::styled(
                format!("terminate @{target} and delete its worktree? [y/enter confirm · esc cancel]"),
                Style::default().fg(p.text_bright),
            ),
        ])
    } else if st.composer_focused {
        let avail = (chunks[4].width as usize).saturating_sub(4).max(8);
        let segs = st.input.visible_segments(avail);
        let mut sp = vec![Span::styled("» ", Style::default().fg(p.accent).add_modifier(Modifier::BOLD))];
        if segs.2 {
            sp.push(Span::styled("‹", Style::default().fg(p.text_dim)));
        }
        for s in &segs.0 {
            if let super::prompt_bar::DisplaySegment::Text(t) = s {
                sp.push(Span::styled(t.clone(), Style::default().fg(p.text_bright)));
            }
        }
        sp.push(Span::styled(
            if (tick / 6) % 2 == 0 { "▏" } else { " " },
            Style::default().fg(p.secondary),
        ));
        for s in &segs.1 {
            if let super::prompt_bar::DisplaySegment::Text(t) = s {
                sp.push(Span::styled(t.clone(), Style::default().fg(p.text_bright)));
            }
        }
        Line::from(sp)
    } else {
        Line::from(Span::styled(
            fit_single_line("press i to message swarm (@all, @worker, @coordinator) · [/] pick worker · n nudge · x kill", chunks[4].width as usize),
            Style::default().fg(p.text_dim),
        ))
    };
    frame.render_widget(Paragraph::new(composer_line), chunks[4]);

    if st.composer_focused {
        vec![("enter", "send"), ("esc", "cancel")]
    } else {
        vec![("1-3", "tab"), ("i", "chat"), ("↑↓", "scroll"), ("esc", "close")]
    }
}

fn render_roster(frame: &mut Frame, area: Rect, board: &SwarmBoard, selected: usize) {
    let p = pal();
    let w = area.width as usize;
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(area.height as usize);
    let now = crate::log::now_unix_secs();

    for (i, m) in board.members.iter().enumerate() {
        let is_sel = i == selected;
        let bg = if is_sel { p.surface_active } else { p.bg };
        let (dot, dot_col) = state_badge(m.state);
        let elapsed = if m.started_at_unix > 0 {
            format!("{}s", now.saturating_sub(m.started_at_unix))
        } else {
            String::new()
        };
        let step_tag = if m.max_steps > 0 {
            format!(" {}/{}", m.step, m.max_steps)
        } else {
            String::new()
        };
        let role_short = if m.role.is_empty() { "" } else { m.role.as_str() };
        let line1_right = format!("{step_tag} {elapsed}").trim().to_string();
        let name_budget = w.saturating_sub(line1_right.width() + 4).max(6);
        let name_shown = fit_single_line(&m.name, name_budget);
        let gap1 = w.saturating_sub(3 + name_shown.width() + line1_right.width());
        lines.push(Line::from(vec![
            Span::styled(format!("{dot} "), Style::default().fg(dot_col).bg(bg).add_modifier(Modifier::BOLD)),
            Span::styled(name_shown, Style::default().fg(if is_sel { p.text_bright } else { p.text_main }).bg(bg).add_modifier(if is_sel { Modifier::BOLD } else { Modifier::empty() })),
            Span::styled(" ".repeat(gap1), Style::default().bg(bg)),
            Span::styled(line1_right, Style::default().fg(p.text_dim).bg(bg)),
        ]));
        let meta = if let Some(ref tool) = m.current_tool {
            format!("  {tool} · {role_short}")
        } else if let Some(ref br) = m.branch {
            format!("  {} · {}f", br.rsplit('/').next().unwrap_or(br), m.files_changed.len())
        } else if !m.files_changed.is_empty() {
            format!("  {} files · {role_short}", m.files_changed.len())
        } else {
            format!("  {} · {role_short}", m.state.display_name())
        };
        let meta_shown = fit_single_line(&meta, w);
        let pad_m = w.saturating_sub(meta_shown.width());
        lines.push(Line::from(vec![
            Span::styled(meta_shown, Style::default().fg(p.text_dim).bg(bg)),
            Span::styled(" ".repeat(pad_m), Style::default().bg(bg)),
        ]));
        if lines.len() >= area.height as usize {
            break;
        }
    }
    frame.render_widget(Paragraph::new(lines), area);
}

fn render_tab_pane(frame: &mut Frame, area: Rect, board: &SwarmBoard, st: &mut SwarmViewState) {
    let p = pal();
    let h = area.height as usize;
    let w = area.width as usize;
    if h == 0 || w < 8 {
        return;
    }

    match st.tab {
        SwarmViewTab::Board => {
            let text_w = w.saturating_sub(1);
            let mut lines: Vec<Line<'static>> = Vec::new();
            if board.posts.is_empty() {
                lines.push(Line::from(Span::styled("no board messages yet", Style::default().fg(p.text_dim))));
            } else {
                for post in &board.posts {
                    let kind_lbl = format!("[{}]", post.kind.label());
                    let kind_col = match post.kind {
                        SwarmPostKind::Blocker | SwarmPostKind::Monitor => p.red,
                        SwarmPostKind::Result => p.green,
                        SwarmPostKind::User => p.amber,
                        SwarmPostKind::Handoff | SwarmPostKind::Brief => p.accent_soft,
                        _ => p.text_dim,
                    };
                    lines.push(Line::from(vec![
                        Span::styled(format!("#{} ", post.id), Style::default().fg(p.text_dim)),
                        Span::styled(post.author.clone(), Style::default().fg(author_color(&post.author)).add_modifier(Modifier::BOLD)),
                        Span::styled(format!(" {kind_lbl}"), Style::default().fg(kind_col)),
                        Span::styled(format!(" · {}", post.timestamp_hms), Style::default().fg(p.text_dim)),
                    ]));
                    for wl in wrap_words(&post.content, text_w.saturating_sub(2).max(12)) {
                        let mut sp = vec![Span::raw("  ")];
                        sp.extend(highlight_mentions(&wl, p.text_main));
                        lines.push(Line::from(sp));
                    }
                    lines.push(Line::default());
                }
            }
            let max_s = lines.len().saturating_sub(h);
            st.board_max_scroll = max_s;
            let start = st.board_scroll.unwrap_or(max_s).min(max_s);
            let end = (start + h).min(lines.len());
            let body_area = Rect { width: text_w as u16, ..area };
            let sb_area = Rect { x: area.x + text_w as u16, width: 1, ..area };
            frame.render_widget(Paragraph::new(lines[start..end].to_vec()), body_area);
            push_scrollbar_lines(lines.len(), h, start, sb_area, frame);
        }
        SwarmViewTab::Agents => {
            let Some(m) = board.members.get(st.selected_worker.min(board.members.len().saturating_sub(1))) else {
                frame.render_widget(Paragraph::new("no agents"), area);
                return;
            };
            let (dot, dot_col) = state_badge(m.state);
            let hdr_line = Line::from(vec![
                Span::styled(format!("{dot} @{} ", m.name), Style::default().fg(dot_col).add_modifier(Modifier::BOLD)),
                Span::styled(fit_single_line(&format!("{} · {} · {}", m.role, m.model, m.branch.as_deref().unwrap_or(m.workspace.display_name())), w.saturating_sub(m.name.len() + 6)), Style::default().fg(p.text_muted)),
            ]);
            let mut meta_lines = vec![hdr_line];
            if !m.owned_files.is_empty() || !m.files_changed.is_empty() {
                meta_lines.push(Line::from(Span::styled(
                    fit_single_line(&format!("owns: {} | changed: {}", m.owned_files.join(", "), m.files_changed.join(", ")), w),
                    Style::default().fg(p.text_dim),
                )));
            }
            if let Some(ref err) = m.last_error {
                meta_lines.push(Line::from(Span::styled(
                    fit_single_line(&format!("error: {err}"), w),
                    Style::default().fg(p.red),
                )));
            }
            meta_lines.push(Line::from(Span::styled("─".repeat(w), Style::default().fg(p.divider))));
            let meta_h = meta_lines.len().min(h);
            frame.render_widget(Paragraph::new(meta_lines[..meta_h].to_vec()), Rect { height: meta_h as u16, ..area });
            let log_area = Rect { y: area.y + meta_h as u16, height: area.height.saturating_sub(meta_h as u16), ..area };
            let lh = log_area.height as usize;
            let text_w = w.saturating_sub(1);
            let mut log_lines: Vec<Line<'static>> = Vec::new();
            let entries = board.worker_logs.get(&m.name).map(Vec::as_slice).unwrap_or(&[]);
            if entries.is_empty() {
                log_lines.push(Line::from(Span::styled("no worker log entries yet", Style::default().fg(p.text_dim))));
            } else {
                for e in entries {
                    let kcol = match e.kind.as_str() {
                        "error" => p.red,
                        "tool_start" => p.secondary,
                        "tool_done" => p.green,
                        "thought" => p.accent_soft,
                        _ => p.text_muted,
                    };
                    let head = format!("{} [{}] {}", e.timestamp_hms, e.kind, e.label);
                    log_lines.push(Line::from(Span::styled(fit_single_line(&head, text_w), Style::default().fg(kcol))));
                    if let Some(ref d) = e.detail {
                        if !d.trim().is_empty() {
                            for wl in wrap_words(d, text_w.saturating_sub(2).max(12)) {
                                log_lines.push(Line::from(Span::styled(format!("  {wl}"), Style::default().fg(p.text_dim))));
                            }
                        }
                    }
                }
            }
            let max_s = log_lines.len().saturating_sub(lh);
            st.agent_log_max_scroll = max_s;
            let start = st.agent_log_scroll.unwrap_or(max_s).min(max_s);
            let end = (start + lh).min(log_lines.len());
            frame.render_widget(Paragraph::new(log_lines[start..end].to_vec()), Rect { width: text_w as u16, ..log_area });
            push_scrollbar_lines(log_lines.len(), lh, start, Rect { x: log_area.x + text_w as u16, width: 1, ..log_area }, frame);
        }
        SwarmViewTab::Overview => {
            let text_w = w.saturating_sub(1);
            let mut lines: Vec<Line<'static>> = Vec::new();
            if !board.goal.is_empty() {
                lines.push(Line::from(Span::styled("goal", Style::default().fg(p.accent).add_modifier(Modifier::BOLD))));
                for wl in wrap_words(&board.goal, text_w.saturating_sub(2).max(12)) {
                    lines.push(Line::from(Span::styled(format!("  {wl}"), Style::default().fg(p.text_main))));
                }
                lines.push(Line::default());
            }
            if !board.workstreams.is_empty() {
                lines.push(Line::from(Span::styled("workstreams", Style::default().fg(p.accent).add_modifier(Modifier::BOLD))));
                for ws in &board.workstreams {
                    lines.push(Line::from(Span::styled(
                        fit_single_line(&format!("  [{}] {} ({})", ws.status, ws.title, ws.workers.join(", ")), text_w),
                        Style::default().fg(p.text_bright),
                    )));
                    if !ws.goal.is_empty() {
                        lines.push(Line::from(Span::styled(
                            fit_single_line(&format!("    {}", ws.goal), text_w),
                            Style::default().fg(p.text_dim),
                        )));
                    }
                }
                lines.push(Line::default());
            }
            if !board.file_claims.is_empty() {
                lines.push(Line::from(Span::styled("file claims", Style::default().fg(p.accent).add_modifier(Modifier::BOLD))));
                for (path, owner) in &board.file_claims {
                    lines.push(Line::from(vec![
                        Span::styled(format!("  {path} "), Style::default().fg(p.text_main)),
                        Span::styled(format!("-> @{owner}"), Style::default().fg(author_color(owner))),
                    ]));
                }
                lines.push(Line::default());
            }
            lines.push(Line::from(Span::styled("roster", Style::default().fg(p.accent).add_modifier(Modifier::BOLD))));
            for m in &board.members {
                let (dot, dot_col) = state_badge(m.state);
                lines.push(Line::from(vec![
                    Span::styled(format!("  {dot} @{} ", m.name), Style::default().fg(dot_col).add_modifier(Modifier::BOLD)),
                    Span::styled(
                        fit_single_line(&format!("[{}] {} · {} · {}f", m.state.display_name(), m.role, m.workspace.display_name(), m.files_changed.len()), text_w.saturating_sub(m.name.len() + 8)),
                        Style::default().fg(p.text_muted),
                    ),
                ]));
            }
            let max_s = lines.len().saturating_sub(h);
            st.overview_max_scroll = max_s;
            let start = st.overview_scroll.min(max_s);
            let end = (start + h).min(lines.len());
            frame.render_widget(Paragraph::new(lines[start..end].to_vec()), Rect { width: text_w as u16, ..area });
            push_scrollbar_lines(lines.len(), h, start, Rect { x: area.x + text_w as u16, width: 1, ..area }, frame);
        }
    }
}
