use crate::tui::sftp::model::{FileItem, SftpModalState};
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::widgets::{Block, Borders, Gauge, Paragraph};
use ratatui::Frame;
use std::path::PathBuf;
use std::time::Instant;

/// Theme color (simplified, actually provided by render::ThemePalette).
#[derive(Debug, Clone, Copy)]
pub struct SfColors {
    pub accent: Color,
    pub selection_bg: Color,
    pub selection_fg: Color,
    pub dir_color: Color,
}

/// Two-pane layout rect.
#[derive(Debug, Clone, Copy)]
pub struct SfPaneGrid {
    pub local_pane: Rect,
    pub remote_pane: Rect,
}

/// Calculate two-column layout (left-right split).
pub fn pane_grid(body: Rect, _focus: crate::tui::sftp::model::SftpPane) -> SfPaneGrid {
    let mid = body.width / 2;
    let left_w = mid.max(20);
    let right_w = body.width.saturating_sub(left_w);
    SfPaneGrid {
        local_pane: Rect {
            x: body.x,
            y: body.y,
            width: left_w,
            height: body.height,
        },
        remote_pane: Rect {
            x: body.x.saturating_add(left_w),
            y: body.y,
            width: right_w,
            height: body.height,
        },
    }
}

/// 矩形是否包含给定坐标。
pub fn rect_contains(rect: Rect, col: u16, row: u16) -> bool {
    col >= rect.x
        && col < rect.x.saturating_add(rect.width)
        && row >= rect.y
        && row < rect.y.saturating_add(rect.height)
}

/// Centered rect (for popup).
pub fn centered_rect_bounded(area: Rect, percent_x: u16, percent_y: u16) -> Rect {
    let w = area.width.saturating_mul(percent_x).div_euclid(100).max(20);
    let h = area.height.saturating_mul(percent_y).div_euclid(100).max(5);
    let x = area.x.saturating_add((area.width.saturating_sub(w)) / 2);
    let y = area.y.saturating_add((area.height.saturating_sub(h)) / 2);
    Rect {
        x,
        y,
        width: w,
        height: h,
    }
}

/// 补全 goto 路径（取补全前缀）。
pub fn complete_goto_path(
    pane: crate::tui::sftp::model::SftpPane,
    raw: &str,
    state: &SftpModalState,
) -> Option<String> {
    let dir = match pane {
        crate::tui::sftp::model::SftpPane::Local => state.local_dir.clone(),
        crate::tui::sftp::model::SftpPane::Remote => PathBuf::from(&state.remote_cwd),
    };
    let entries = match pane {
        crate::tui::sftp::model::SftpPane::Local => &state.local_entries,
        crate::tui::sftp::model::SftpPane::Remote => &state.remote_entries,
    };
    let prefix = raw.rsplit('/').next().unwrap_or(raw);
    let matches: Vec<&FileItem> = entries
        .iter()
        .filter(|e| e.name.starts_with(prefix))
        .collect();
    if matches.len() == 1 {
        let name = matches[0].name.clone();
        // If raw has no path separator, return just the matched name.
        if !raw.contains('/') {
            return if matches[0].is_dir {
                Some(name + "/")
            } else {
                Some(name)
            };
        }
        let base = dir.join(&name);
        if matches[0].is_dir {
            Some(base.display().to_string() + "/")
        } else {
            Some(base.display().to_string())
        }
    } else {
        None
    }
}

/// 绘制传输进度条行。
pub fn draw_transfer_row(frame: &mut Frame<'_>, rect: Rect, label: &str, ratio: f64) {
    let gauge = Gauge::default()
        .block(Block::default().borders(Borders::ALL).title(label))
        .style(Style::default().fg(Color::Cyan))
        .ratio(ratio.clamp(0.0, 1.0));
    frame.render_widget(gauge, rect);
}

/// Draw user transfer row (simplified).
pub fn draw_user_transfer_row(frame: &mut Frame<'_>, rect: Rect, text: &str) {
    frame.render_widget(Paragraph::new(text).block(Block::default()), rect);
}

/// 传输持续时间字符串。
pub fn active_duration_str(start: Instant, now: Instant) -> String {
    let secs = now.duration_since(start).as_secs();
    format!("{}s", secs)
}

/// Large number formatting (for speed/bytes).
pub fn big_number_str(val: u64) -> String {
    if val >= 1_000_000_000 {
        format!("{:.1}G", val as f64 / 1_000_000_000.0)
    } else if val >= 1_000_000 {
        format!("{:.1}M", val as f64 / 1_000_000.0)
    } else if val >= 1_000 {
        format!("{:.1}K", val as f64 / 1_000.0)
    } else {
        val.to_string()
    }
}

/// 扇区宽度。
pub fn sector_width(val: u64) -> u16 {
    (val as f64).log10().max(1.0) as u16 + 1
}

/// 绘制传输行（简化版）。
pub fn draw_gauge_row(
    frame: &mut Frame<'_>,
    rect: Rect,
    label: &str,
    value: &str,
    _theme: &crate::tui::theme::ThemePalette,
) {
    frame.render_widget(
        Paragraph::new(format!("{label}: {value}")).block(Block::default()),
        rect,
    );
}

/// Sub-rectangle for given area.
pub fn rects_for_area(area: Rect) -> Vec<Rect> {
    vec![area]
}
