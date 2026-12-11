use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::Frame;

use super::screen::TermScreen;

/// Render the terminal screen into a ratatui Frame.
pub fn render_term_screen(
    frame: &mut Frame<'_>,
    area: Rect,
    screen: &TermScreen,
    focused: bool,
    default_fg: Color,
    default_bg: Color,
    cursor_bg: Color,
) {
    let buf = screen.active_buf();
    let frame_buf = frame.buffer_mut();
    let max_rows = area.height.min(buf.rows);
    let max_cols = area.width.min(buf.cols);

    for r in 0..area.height {
        for c in 0..area.width {
            if let Some(dst) = frame_buf.cell_mut((area.x + c, area.y + r)) {
                dst.set_symbol(" ");
                dst.set_style(Style::default().fg(default_fg).bg(default_bg));
            }
        }
    }

    let offset = if screen.use_alternate {
        0
    } else {
        buf.view_offset.min(buf.scrollback.len())
    };
    let sb_len = buf.scrollback.len();
    let visible_start_in_sb = sb_len.saturating_sub(offset);

    let selection_range = screen.normalized_selection();
    let copy_state = screen.copy_mode.as_ref();

    for r in 0..max_rows {
        let abs_row = if offset == 0 {
            sb_len + r as usize
        } else {
            visible_start_in_sb + (r as usize)
        };
        let row_slice: Option<&[super::buffer::TermCell]> = if offset == 0 {
            buf.cells.get(r as usize).map(Vec::as_slice)
        } else {
            let virtual_idx = visible_start_in_sb + (r as usize);
            if virtual_idx < sb_len {
                buf.scrollback.get(virtual_idx).map(Vec::as_slice)
            } else {
                buf.cells.get(virtual_idx - sb_len).map(Vec::as_slice)
            }
        };
        let Some(row_cells) = row_slice else {
            continue;
        };

        for c in 0..max_cols.min(row_cells.len() as u16) {
            let src = &row_cells[c as usize];
            if src.width == 0 {
                continue;
            }
            let Some(dst) = frame_buf.cell_mut((area.x + c, area.y + r)) else {
                continue;
            };
            let mut fg = if src.fg == Color::Reset {
                default_fg
            } else {
                src.fg
            };
            let mut bg = if src.bg == Color::Reset {
                default_bg
            } else {
                src.bg
            };
            if src.reverse {
                std::mem::swap(&mut fg, &mut bg);
            }
            let is_copy_cursor =
                copy_state.is_some_and(|cm| cm.cursor.abs_row == abs_row && cm.cursor.col == c);
            let is_selected = selection_range.is_some_and(|(s, e)| {
                abs_row >= s.abs_row
                    && abs_row <= e.abs_row
                    && (abs_row > s.abs_row || c >= s.col)
                    && (abs_row < e.abs_row || c <= e.col)
            });
            let match_hit = copy_state.and_then(|cm| {
                cm.matches
                    .iter()
                    .enumerate()
                    .find(|(_, m)| m.abs_row == abs_row && c >= m.start_col && c <= m.end_col)
            });
            let is_active_match = match_hit
                .is_some_and(|(idx, _)| copy_state.and_then(|cm| cm.active_match) == Some(idx));
            let is_normal_cursor = copy_state.is_none()
                && focused
                && offset == 0
                && screen.cursor_visible
                && r == buf.cursor_row
                && c == buf.cursor_col;

            let mut style = Style::default();
            if is_copy_cursor || is_normal_cursor {
                fg = default_bg;
                bg = cursor_bg;
            } else if is_active_match {
                fg = Color::Black;
                bg = Color::Yellow;
                style = style.add_modifier(Modifier::BOLD);
            } else if is_selected {
                fg = default_bg;
                bg = Color::LightBlue;
            } else if match_hit.is_some() {
                fg = Color::Black;
                bg = Color::Gray;
            }

            style = style.fg(fg).bg(bg);
            if src.bold {
                style = style.add_modifier(Modifier::BOLD);
            }
            if src.italic {
                style = style.add_modifier(Modifier::ITALIC);
            }
            if src.underline {
                style = style.add_modifier(Modifier::UNDERLINED);
            }

            let mut utf8 = [0u8; 4];
            let sym = src.ch.encode_utf8(&mut utf8);
            dst.set_symbol(sym);
            dst.set_style(style);
        }
    }
}
