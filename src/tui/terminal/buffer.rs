use ratatui::style::Color;
use unicode_width::UnicodeWidthChar;

pub const DEFAULT_MAX_SCROLLBACK: usize = 5000;

/// Resolve the default terminal scrollback limit from `SSHM_SCROLLBACK` (clamped 200..=50_000).
pub fn default_max_scrollback() -> usize {
    std::env::var("SSHM_SCROLLBACK")
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok())
        .map(|n| n.clamp(200, 50_000))
        .unwrap_or(DEFAULT_MAX_SCROLLBACK)
}

/// A single cell in the terminal grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TermCell {
    pub ch: char,
    pub width: u8,
    pub fg: Color,
    pub bg: Color,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub reverse: bool,
}

impl Default for TermCell {
    fn default() -> Self {
        Self {
            ch: ' ',
            width: 1,
            fg: Color::Reset,
            bg: Color::Reset,
            bold: false,
            italic: false,
            underline: false,
            reverse: false,
        }
    }
}

/// Rendering pen state (applied to newly written cells).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PenStyle {
    pub(crate) fg: Color,
    pub(crate) bg: Color,
    pub(crate) bold: bool,
    pub(crate) italic: bool,
    pub(crate) underline: bool,
    pub(crate) reverse: bool,
}

impl Default for PenStyle {
    fn default() -> Self {
        Self {
            fg: Color::Reset,
            bg: Color::Reset,
            bold: false,
            italic: false,
            underline: false,
            reverse: false,
        }
    }
}

impl PenStyle {
    pub(crate) fn blank_cell(self) -> TermCell {
        TermCell {
            ch: ' ',
            width: 1,
            fg: self.fg,
            bg: self.bg,
            bold: false,
            italic: false,
            underline: false,
            reverse: false,
        }
    }
}

/// A logical line of cells with optional cursor position.
pub(crate) struct LogicalLine {
    cells: Vec<TermCell>,
    cursor_idx: Option<usize>,
}

/// Check whether a cell is a default blank (invisible space).
pub fn is_default_blank(c: &TermCell) -> bool {
    c.ch == ' '
        && c.width == 1
        && c.fg == Color::Reset
        && c.bg == Color::Reset
        && !c.bold
        && !c.italic
        && !c.underline
        && !c.reverse
}

/// The terminal screen buffer with scrollback support.
#[derive(Debug, Clone)]
pub struct ScreenBuffer {
    pub(crate) cols: u16,
    pub(crate) rows: u16,
    pub(crate) cells: Vec<Vec<TermCell>>,
    pub(crate) wrapped: Vec<bool>,
    pub(crate) scrollback: std::collections::VecDeque<Vec<TermCell>>,
    pub(crate) scrollback_wrapped: std::collections::VecDeque<bool>,
    pub(crate) max_scrollback: usize,
    pub(crate) view_offset: usize,
    pub(crate) cursor_row: u16,
    pub(crate) cursor_col: u16,
    pub(crate) saved_row: u16,
    pub(crate) saved_col: u16,
    pub(crate) scroll_top: u16,
    pub(crate) scroll_bottom: u16,
    pub(crate) wrap_pending: bool,
}

impl ScreenBuffer {
    /// Create a new screen buffer with scrollback support.
    pub fn new_with_scrollback(cols: u16, rows: u16, max_scrollback: usize) -> Self {
        let cols = cols.max(1);
        let rows = rows.max(1);
        Self {
            cols,
            rows,
            cells: vec![vec![TermCell::default(); cols as usize]; rows as usize],
            wrapped: vec![false; rows as usize],
            scrollback: std::collections::VecDeque::new(),
            scrollback_wrapped: std::collections::VecDeque::new(),
            max_scrollback: max_scrollback.max(1),
            view_offset: 0,
            cursor_row: 0,
            cursor_col: 0,
            saved_row: 0,
            saved_col: 0,
            scroll_top: 0,
            scroll_bottom: rows - 1,
            wrap_pending: false,
        }
    }

    /// Resize the buffer, optionally reflowing content.
    pub fn resize_with_reflow(&mut self, new_cols: u16, new_rows: u16, reflow: bool) {
        let new_cols = new_cols.max(1);
        let new_rows = new_rows.max(1);
        if self.cols == new_cols && self.rows == new_rows {
            return;
        }

        if !reflow || new_cols == self.cols {
            let mut next_cells =
                vec![vec![TermCell::default(); new_cols as usize]; new_rows as usize];
            let mut next_wrapped = vec![false; new_rows as usize];
            let copy_rows = self.rows.min(new_rows) as usize;
            let copy_cols = self.cols.min(new_cols) as usize;
            for (r, dst_row) in next_cells.iter_mut().enumerate().take(copy_rows) {
                dst_row[..copy_cols].copy_from_slice(&self.cells[r][..copy_cols]);
                next_wrapped[r] =
                    self.wrapped.get(r).copied().unwrap_or(false) && new_cols == self.cols;
            }

            self.cols = new_cols;
            self.rows = new_rows;
            self.cells = next_cells;
            self.wrapped = next_wrapped;
            self.cursor_row = self.cursor_row.min(new_rows - 1);
            self.cursor_col = self.cursor_col.min(new_cols - 1);
            self.saved_row = self.saved_row.min(new_rows - 1);
            self.saved_col = self.saved_col.min(new_cols - 1);
            self.scroll_top = 0;
            self.scroll_bottom = new_rows - 1;
            self.wrap_pending = false;
            self.view_offset = self.view_offset.min(self.scrollback.len());
            return;
        }

        let last_non_blank = self
            .cells
            .iter()
            .rposition(|row| row.iter().any(|c| !is_default_blank(c) && c.width > 0));
        let active_limit = last_non_blank
            .map_or(self.cursor_row as usize, |r| {
                r.max(self.cursor_row as usize)
            })
            .min(self.cells.len().saturating_sub(1));

        let mut logical_lines: Vec<LogicalLine> = Vec::new();
        let mut cur_cells: Vec<TermCell> = Vec::new();
        let mut cur_cursor: Option<usize> = None;

        let sb_len = self.scrollback.len();
        let total_src = sb_len + active_limit + 1;
        for src_idx in 0..total_src {
            let (row_slice, is_wrapped, is_cursor_row) = if src_idx < sb_len {
                (
                    self.scrollback[src_idx].as_slice(),
                    self.scrollback_wrapped
                        .get(src_idx)
                        .copied()
                        .unwrap_or(false),
                    false,
                )
            } else {
                let r = src_idx - sb_len;
                (
                    self.cells[r].as_slice(),
                    self.wrapped.get(r).copied().unwrap_or(false),
                    r == self.cursor_row as usize,
                )
            };

            let mut row_end = row_slice.len();

            if !is_wrapped {
                let min_keep = if is_cursor_row {
                    self.cursor_col as usize
                } else {
                    0
                };
                while row_end > min_keep
                    && is_default_blank(&row_slice[row_end - 1])
                    && row_slice[row_end - 1].width == 1
                {
                    row_end -= 1;
                }
            }

            let cursor_col = if is_cursor_row {
                Some((self.cursor_col as usize).min(row_end))
            } else {
                None
            };

            for (c_idx, cell) in row_slice[..row_end].iter().enumerate() {
                if cursor_col == Some(c_idx) && cur_cursor.is_none() {
                    cur_cursor = Some(cur_cells.len());
                }
                if cell.width > 0 {
                    cur_cells.push(*cell);
                }
            }
            if let Some(cc) = cursor_col {
                if cc >= row_end && cur_cursor.is_none() {
                    cur_cursor = Some(cur_cells.len());
                }
            }

            if !is_wrapped {
                logical_lines.push(LogicalLine {
                    cells: std::mem::take(&mut cur_cells),
                    cursor_idx: cur_cursor.take(),
                });
            }
        }
        if !cur_cells.is_empty() || cur_cursor.is_some() {
            logical_lines.push(LogicalLine {
                cells: cur_cells,
                cursor_idx: cur_cursor,
            });
        }

        let new_cols_usize = new_cols as usize;
        let new_rows_usize = new_rows as usize;
        let mut out_rows: Vec<Vec<TermCell>> = Vec::new();
        let mut out_wrapped: Vec<bool> = Vec::new();
        let mut cursor_out: Option<(usize, usize)> = None;

        for line in logical_lines {
            if line.cells.is_empty() {
                if line.cursor_idx.is_some() {
                    cursor_out = Some((out_rows.len(), 0));
                }
                out_rows.push(vec![TermCell::default(); new_cols_usize]);
                out_wrapped.push(false);
                continue;
            }

            let mut row = vec![TermCell::default(); new_cols_usize];
            let mut cur_col = 0usize;
            let mut placed_cursor = false;

            for (i, cell) in line.cells.iter().enumerate() {
                let raw_w = (cell.width as usize).clamp(1, 2);
                let eff_w = if raw_w == 2 && new_cols_usize == 1 {
                    1
                } else {
                    raw_w
                };
                if cur_col + eff_w > new_cols_usize && cur_col > 0 {
                    out_rows.push(row);
                    out_wrapped.push(true);
                    row = vec![TermCell::default(); new_cols_usize];
                    cur_col = 0;
                }
                if line.cursor_idx == Some(i) {
                    cursor_out = Some((out_rows.len(), cur_col));
                    placed_cursor = true;
                }
                row[cur_col] = *cell;
                if eff_w == 2 && cur_col + 1 < new_cols_usize {
                    row[cur_col].width = 2;
                    row[cur_col + 1] = TermCell {
                        ch: ' ',
                        width: 0,
                        fg: cell.fg,
                        bg: cell.bg,
                        bold: cell.bold,
                        italic: cell.italic,
                        underline: cell.underline,
                        reverse: cell.reverse,
                    };
                } else {
                    row[cur_col].width = 1;
                }
                cur_col += eff_w;
            }
            if line.cursor_idx.is_some() && !placed_cursor {
                cursor_out = Some((out_rows.len(), cur_col.min(new_cols_usize - 1)));
            }
            out_rows.push(row);
            out_wrapped.push(false);
        }

        if out_rows.is_empty() {
            out_rows.push(vec![TermCell::default(); new_cols_usize]);
            out_wrapped.push(false);
        }

        let (abs_cur_r, abs_cur_c) = cursor_out.unwrap_or((out_rows.len() - 1, 0));
        let vis_start = if out_rows.len() <= new_rows_usize {
            0
        } else {
            let natural = out_rows.len() - new_rows_usize;
            let min_for_cursor = (abs_cur_r + 1).saturating_sub(new_rows_usize);
            natural.max(min_for_cursor).min(abs_cur_r)
        };

        let mut new_sb = std::collections::VecDeque::new();
        let mut new_sb_wrap = std::collections::VecDeque::new();
        let sb_begin = vis_start.saturating_sub(self.max_scrollback);
        for idx in sb_begin..vis_start {
            new_sb.push_back(out_rows[idx].clone());
            new_sb_wrap.push_back(out_wrapped[idx]);
        }

        let vis_end = (vis_start + new_rows_usize).min(out_rows.len());
        let mut new_cells: Vec<Vec<TermCell>> = out_rows[vis_start..vis_end].to_vec();
        let mut new_wrapped: Vec<bool> = out_wrapped[vis_start..vis_end].to_vec();
        while new_cells.len() < new_rows_usize {
            new_cells.push(vec![TermCell::default(); new_cols_usize]);
            new_wrapped.push(false);
        }

        self.cols = new_cols;
        self.rows = new_rows;
        self.cells = new_cells;
        self.wrapped = new_wrapped;
        self.scrollback = new_sb;
        self.scrollback_wrapped = new_sb_wrap;
        self.cursor_row = (abs_cur_r.saturating_sub(vis_start) as u16).min(new_rows - 1);
        self.cursor_col = (abs_cur_c as u16).min(new_cols - 1);
        self.saved_row = self.saved_row.min(new_rows - 1);
        self.saved_col = self.saved_col.min(new_cols - 1);
        self.scroll_top = 0;
        self.scroll_bottom = new_rows - 1;
        self.wrap_pending = false;
        self.view_offset = self.view_offset.min(self.scrollback.len());
    }

    pub(crate) fn clear_cell(&mut self, r: usize, c: usize, blank: TermCell) {
        if r >= self.rows as usize || c >= self.cols as usize {
            return;
        }

        if self.cells[r][c].width == 0 && c > 0 && self.cells[r][c - 1].width == 2 {
            self.cells[r][c - 1] = blank;
        } else if self.cells[r][c].width == 2 && c + 1 < self.cols as usize {
            self.cells[r][c + 1] = blank;
        }
        self.cells[r][c] = blank;
    }

    pub(crate) fn scroll_up(
        &mut self,
        top: u16,
        bottom: u16,
        count: u16,
        blank: TermCell,
        save_hist: bool,
    ) {
        if top > bottom || bottom >= self.rows {
            return;
        }
        let n = (count as usize).min((bottom - top + 1) as usize);
        for _ in 0..n {
            let removed = self.cells.remove(top as usize);
            let removed_wrap = self.wrapped.remove(top as usize);
            if save_hist && top == 0 {
                self.scrollback.push_back(removed);
                self.scrollback_wrapped.push_back(removed_wrap);
                while self.scrollback.len() > self.max_scrollback {
                    self.scrollback.pop_front();
                    self.scrollback_wrapped.pop_front();
                }
            }
            self.cells
                .insert(bottom as usize, vec![blank; self.cols as usize]);
            self.wrapped.insert(bottom as usize, false);
        }
    }

    pub(crate) fn scroll_down(&mut self, top: u16, bottom: u16, count: u16, blank: TermCell) {
        if top > bottom || bottom >= self.rows {
            return;
        }
        let n = (count as usize).min((bottom - top + 1) as usize);
        for _ in 0..n {
            self.cells.remove(bottom as usize);
            self.wrapped.remove(bottom as usize);
            self.cells
                .insert(top as usize, vec![blank; self.cols as usize]);
            self.wrapped.insert(top as usize, false);
        }
    }

    pub(crate) fn line_feed(&mut self, blank: TermCell, save_hist: bool) {
        if self.wrap_pending {
            let r = self.cursor_row as usize;
            if let Some(w) = self.wrapped.get_mut(r) {
                *w = false;
            }
        }
        self.wrap_pending = false;
        if self.cursor_row == self.scroll_bottom {
            self.scroll_up(self.scroll_top, self.scroll_bottom, 1, blank, save_hist);
        } else if self.cursor_row + 1 < self.rows {
            self.cursor_row += 1;
        }
    }

    pub(crate) fn reverse_index(&mut self, blank: TermCell) {
        self.wrap_pending = false;
        if self.cursor_row == self.scroll_top {
            self.scroll_down(self.scroll_top, self.scroll_bottom, 1, blank);
        } else {
            self.cursor_row = self.cursor_row.saturating_sub(1);
        }
    }

    pub(crate) fn put_char(&mut self, ch: char, pen: PenStyle, save_hist: bool) {
        let w = ch.width().unwrap_or(0);
        if w == 0 {
            return;
        }
        let char_w = w.min(2) as u16;
        let blank = pen.blank_cell();

        if self.wrap_pending {
            let prev_r = self.cursor_row as usize;
            self.wrap_pending = false;
            if let Some(w) = self.wrapped.get_mut(prev_r) {
                *w = true;
            }
            self.cursor_col = 0;
            self.line_feed(blank, save_hist);
        }

        if char_w == 2 && self.cursor_col + 1 >= self.cols && self.cols >= 2 {
            let r = self.cursor_row as usize;
            let c = self.cursor_col as usize;
            self.clear_cell(r, c, blank);
            if let Some(w) = self.wrapped.get_mut(r) {
                *w = true;
            }
            self.cursor_col = 0;
            self.line_feed(blank, save_hist);
        }

        let r = self.cursor_row as usize;
        let c = self.cursor_col as usize;
        self.clear_cell(r, c, blank);
        if char_w == 2 && c + 1 < self.cols as usize {
            self.clear_cell(r, c + 1, blank);
        }

        self.cells[r][c] = TermCell {
            ch,
            width: char_w as u8,
            fg: pen.fg,
            bg: pen.bg,
            bold: pen.bold,
            italic: pen.italic,
            underline: pen.underline,
            reverse: pen.reverse,
        };

        if char_w == 2 && c + 1 < self.cols as usize {
            self.cells[r][c + 1] = TermCell {
                ch: ' ',
                width: 0,
                fg: pen.fg,
                bg: pen.bg,
                bold: pen.bold,
                italic: pen.italic,
                underline: pen.underline,
                reverse: pen.reverse,
            };
        }

        if self.cursor_col + char_w >= self.cols {
            self.cursor_col = self.cols - 1;
            self.wrap_pending = true;
        } else {
            self.cursor_col += char_w;
        }
    }
}
