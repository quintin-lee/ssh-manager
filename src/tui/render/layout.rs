use crate::t;
use crate::tui::session::{SessionManager, SplitMode};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use unicode_width::UnicodeWidthStr;

/// Workspace layout: calculate rects for sidebar, tab bar, main pane and secondary pane.
#[derive(Debug, Clone, Default)]
pub struct WorkspaceLayout {
    pub total_width: u16,
    pub sidebar: Option<Rect>,
    pub sidebar_inner: Option<Rect>,
    pub right: Rect,
    pub tab_bar: Option<Rect>,
    pub primary_pane: Option<Rect>,
    pub secondary_pane: Option<Rect>,
    /// `(x_start, x_end_exclusive, tab_idx)` where `None` is `0:详情`.
    pub tab_hitboxes: Vec<(u16, u16, Option<usize>)>,
}

pub const SIDEBAR_WIDTH_MIN_PCT: u16 = 15;
pub const SIDEBAR_WIDTH_MAX_PCT: u16 = 65;
pub const SIDEBAR_WIDTH_DEFAULT_PCT: u16 = 34;

/// Compute the left sidebar width in terminal columns while guaranteeing usable panes on both sides.
pub fn compute_sidebar_width(total_width: u16, sidebar_width_pct: u16) -> u16 {
    let min_w = 22u16;
    let max_w = total_width.saturating_sub(36).max(min_w);
    let pct = u32::from(sidebar_width_pct.clamp(SIDEBAR_WIDTH_MIN_PCT, SIDEBAR_WIDTH_MAX_PCT));
    (((u32::from(total_width) * pct) / 100) as u16).clamp(min_w, max_w)
}

/// Compute terminal pane sizes based on split mode.
pub fn compute_terminal_pane_sizes(
    area: Rect,
    sidebar_visible: bool,
    sidebar_width_pct: u16,
    split_mode: SplitMode,
    tab_count: usize,
) -> ((u16, u16), Option<(u16, u16)>) {
    let body_h = area.height.saturating_sub(6);
    let right_w = if area.width >= 90 && sidebar_visible {
        let sidebar_w = compute_sidebar_width(area.width, sidebar_width_pct);
        area.width.saturating_sub(sidebar_w)
    } else {
        area.width
    };
    let term_h = body_h.saturating_sub(1);
    if split_mode == SplitMode::Single || tab_count < 2 {
        return (
            (
                right_w.saturating_sub(2).max(10),
                term_h.saturating_sub(2).max(4),
            ),
            None,
        );
    }
    match split_mode {
        SplitMode::Single => (
            (
                right_w.saturating_sub(2).max(10),
                term_h.saturating_sub(2).max(4),
            ),
            None,
        ),
        SplitMode::Horizontal => {
            let left_w = right_w / 2;
            let sec_w = right_w.saturating_sub(left_w);
            (
                (
                    left_w.saturating_sub(2).max(10),
                    term_h.saturating_sub(2).max(4),
                ),
                Some((
                    sec_w.saturating_sub(2).max(10),
                    term_h.saturating_sub(2).max(4),
                )),
            )
        }
        SplitMode::Vertical => {
            let top_h = term_h / 2;
            let bot_h = term_h.saturating_sub(top_h);
            (
                (
                    right_w.saturating_sub(2).max(10),
                    top_h.saturating_sub(2).max(4),
                ),
                Some((
                    right_w.saturating_sub(2).max(10),
                    bot_h.saturating_sub(2).max(4),
                )),
            )
        }
    }
}

/// Build the full workspace layout for a frame.
pub fn compute_workspace_layout(
    area: Rect,
    sidebar_visible: bool,
    sidebar_width_pct: u16,
    sessions: Option<&SessionManager>,
) -> WorkspaceLayout {
    let mut out = WorkspaceLayout {
        total_width: area.width,
        ..WorkspaceLayout::default()
    };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(5),
            Constraint::Length(3),
        ])
        .split(area);

    let has_open_tabs = sessions.is_some_and(|s| s.has_tabs());
    let right_area = if area.width >= 90 {
        if sidebar_visible {
            let sidebar_w = compute_sidebar_width(area.width, sidebar_width_pct);
            let body = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Length(sidebar_w), Constraint::Min(36)])
                .split(chunks[1]);
            out.sidebar = Some(body[0]);
            out.sidebar_inner = Some(Rect {
                x: body[0].x.saturating_add(1),
                y: body[0].y.saturating_add(1),
                width: body[0].width.saturating_sub(2),
                height: body[0].height.saturating_sub(2),
            });
            body[1]
        } else {
            chunks[1]
        }
    } else if has_open_tabs && sessions.is_some_and(|s| !s.show_inspector) {
        chunks[1]
    } else {
        out.sidebar = Some(chunks[1]);
        out.sidebar_inner = Some(Rect {
            x: chunks[1].x.saturating_add(1),
            y: chunks[1].y.saturating_add(1),
            width: chunks[1].width.saturating_sub(2),
            height: chunks[1].height.saturating_sub(2),
        });
        chunks[1]
    };
    out.right = right_area;

    if let Some(sess) = sessions.filter(|s| s.has_tabs()) {
        let right_chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(1), Constraint::Min(3)])
            .split(right_area);
        let tab_bar = right_chunks[0];
        out.tab_bar = Some(tab_bar);

        let mut x = tab_bar.x;
        let insp_w = UnicodeWidthStr::width(t!("ui.details_tab").as_str()) as u16;
        out.tab_hitboxes.push((x, x.saturating_add(insp_w), None));
        x = x.saturating_add(insp_w).saturating_add(1);
        for (idx, tab) in sess.tabs.iter().enumerate() {
            let unread_mark = if tab.unread { "*" } else { "" };
            let label = format!(" {}: {}{} ", idx + 1, tab.node.name, unread_mark);
            // Leading space + status dot (1 col) + label
            let tab_w = 2u16.saturating_add(UnicodeWidthStr::width(label.as_str()) as u16);
            out.tab_hitboxes
                .push((x, x.saturating_add(tab_w), Some(idx)));
            x = x.saturating_add(tab_w).saturating_add(1);
        }

        if !sess.show_inspector && (area.width >= 90 || !sidebar_visible) {
            if sess.split_mode != SplitMode::Single && sess.tabs.len() >= 2 {
                let dir = match sess.split_mode {
                    SplitMode::Horizontal => Direction::Horizontal,
                    SplitMode::Vertical | SplitMode::Single => Direction::Vertical,
                };
                let panes = Layout::default()
                    .direction(dir)
                    .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
                    .split(right_chunks[1]);
                out.primary_pane = Some(panes[0]);
                out.secondary_pane = Some(panes[1]);
            } else {
                out.primary_pane = Some(right_chunks[1]);
            }
        }
    }

    out
}
