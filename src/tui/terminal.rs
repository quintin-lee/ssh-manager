use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::Frame;
use std::collections::VecDeque;
use unicode_width::UnicodeWidthChar;

const MAX_SCROLLBACK: usize = 1000;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PenStyle {
    fg: Color,
    bg: Color,
    bold: bool,
    italic: bool,
    underline: bool,
    reverse: bool,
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
    fn blank_cell(self) -> TermCell {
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

#[derive(Debug, Clone)]
struct ScreenBuffer {
    cols: u16,
    rows: u16,
    cells: Vec<Vec<TermCell>>,
    scrollback: VecDeque<Vec<TermCell>>,
    view_offset: usize,
    cursor_row: u16,
    cursor_col: u16,
    saved_row: u16,
    saved_col: u16,
    scroll_top: u16,
    scroll_bottom: u16,
    wrap_pending: bool,
}

impl ScreenBuffer {
    fn new(cols: u16, rows: u16) -> Self {
        let cols = cols.max(1);
        let rows = rows.max(1);
        Self {
            cols,
            rows,
            cells: vec![vec![TermCell::default(); cols as usize]; rows as usize],
            scrollback: VecDeque::new(),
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

    fn resize(&mut self, new_cols: u16, new_rows: u16) {
        let new_cols = new_cols.max(1);
        let new_rows = new_rows.max(1);
        if self.cols == new_cols && self.rows == new_rows {
            return;
        }

        let mut next_cells = vec![vec![TermCell::default(); new_cols as usize]; new_rows as usize];
        let copy_rows = self.rows.min(new_rows) as usize;
        let copy_cols = self.cols.min(new_cols) as usize;
        for (r, dst_row) in next_cells.iter_mut().enumerate().take(copy_rows) {
            dst_row[..copy_cols].copy_from_slice(&self.cells[r][..copy_cols]);
            if copy_cols < self.cols as usize && copy_cols > 0 && dst_row[copy_cols - 1].width == 2
            {
                dst_row[copy_cols - 1] = TermCell::default();
            }
        }

        self.cols = new_cols;
        self.rows = new_rows;
        self.cells = next_cells;
        self.cursor_row = self.cursor_row.min(new_rows - 1);
        self.cursor_col = self.cursor_col.min(new_cols - 1);
        self.saved_row = self.saved_row.min(new_rows - 1);
        self.saved_col = self.saved_col.min(new_cols - 1);
        self.scroll_top = 0;
        self.scroll_bottom = new_rows - 1;
        self.wrap_pending = false;
    }

    fn clear_cell(&mut self, r: usize, c: usize, blank: TermCell) {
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

    fn scroll_up(&mut self, top: u16, bottom: u16, count: u16, blank: TermCell, save_hist: bool) {
        if top > bottom || bottom >= self.rows {
            return;
        }
        let n = (count as usize).min((bottom - top + 1) as usize);
        for _ in 0..n {
            let removed = self.cells.remove(top as usize);
            if save_hist && top == 0 {
                self.scrollback.push_back(removed);
                while self.scrollback.len() > MAX_SCROLLBACK {
                    self.scrollback.pop_front();
                }
            }
            self.cells
                .insert(bottom as usize, vec![blank; self.cols as usize]);
        }
    }

    fn scroll_down(&mut self, top: u16, bottom: u16, count: u16, blank: TermCell) {
        if top > bottom || bottom >= self.rows {
            return;
        }
        let n = (count as usize).min((bottom - top + 1) as usize);
        for _ in 0..n {
            self.cells.remove(bottom as usize);
            self.cells
                .insert(top as usize, vec![blank; self.cols as usize]);
        }
    }

    fn line_feed(&mut self, blank: TermCell, save_hist: bool) {
        self.wrap_pending = false;
        if self.cursor_row == self.scroll_bottom {
            self.scroll_up(self.scroll_top, self.scroll_bottom, 1, blank, save_hist);
        } else if self.cursor_row + 1 < self.rows {
            self.cursor_row += 1;
        }
    }

    fn reverse_index(&mut self, blank: TermCell) {
        self.wrap_pending = false;
        if self.cursor_row == self.scroll_top {
            self.scroll_down(self.scroll_top, self.scroll_bottom, 1, blank);
        } else {
            self.cursor_row = self.cursor_row.saturating_sub(1);
        }
    }

    fn put_char(&mut self, ch: char, pen: PenStyle, save_hist: bool) {
        let w = ch.width().unwrap_or(0);
        if w == 0 {
            return;
        }
        let char_w = w.min(2) as u16;
        let blank = pen.blank_cell();

        if self.wrap_pending {
            self.cursor_col = 0;
            self.line_feed(blank, save_hist);
        }

        if char_w == 2 && self.cursor_col + 1 >= self.cols && self.cols >= 2 {
            let r = self.cursor_row as usize;
            let c = self.cursor_col as usize;
            self.clear_cell(r, c, blank);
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

#[derive(Debug, Clone, PartialEq, Eq)]
enum ParseState {
    Ground,
    Escape,
    EscapeIntermediate,
    Csi,
    Osc,
    OscEsc,
}

#[derive(Debug, Clone)]
pub struct TermScreen {
    primary: ScreenBuffer,
    alternate: ScreenBuffer,
    use_alternate: bool,
    pen: PenStyle,
    state: ParseState,
    csi_buf: Vec<u8>,
    osc_buf: Vec<u8>,
    utf8_buf: Vec<u8>,
    pub title: String,
    pub cursor_visible: bool,
    pub application_cursor_keys: bool,
    pub bracketed_paste: bool,
}

impl TermScreen {
    pub fn new(cols: u16, rows: u16) -> Self {
        Self {
            primary: ScreenBuffer::new(cols, rows),
            alternate: ScreenBuffer::new(cols, rows),
            use_alternate: false,
            pen: PenStyle::default(),
            state: ParseState::Ground,
            csi_buf: Vec::with_capacity(32),
            osc_buf: Vec::with_capacity(64),
            utf8_buf: Vec::with_capacity(4),
            title: String::new(),
            cursor_visible: true,
            application_cursor_keys: false,
            bracketed_paste: false,
        }
    }

    pub fn size(&self) -> (u16, u16) {
        let buf = self.active_buf();
        (buf.cols, buf.rows)
    }

    pub fn cursor_pos(&self) -> (u16, u16) {
        let buf = self.active_buf();
        (buf.cursor_col, buf.cursor_row)
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.primary.resize(cols, rows);
        self.alternate.resize(cols, rows);
    }

    pub fn view_offset(&self) -> usize {
        if self.use_alternate {
            0
        } else {
            self.primary.view_offset
        }
    }

    pub fn scroll_up_view(&mut self, lines: usize) {
        if self.use_alternate {
            return;
        }
        let max_off = self.primary.scrollback.len();
        self.primary.view_offset = (self.primary.view_offset + lines).min(max_off);
    }

    pub fn scroll_down_view(&mut self, lines: usize) {
        if self.use_alternate {
            return;
        }
        self.primary.view_offset = self.primary.view_offset.saturating_sub(lines);
    }

    pub fn reset_view_scroll(&mut self) {
        self.primary.view_offset = 0;
    }

    fn active_buf(&self) -> &ScreenBuffer {
        if self.use_alternate {
            &self.alternate
        } else {
            &self.primary
        }
    }

    fn active_buf_mut(&mut self) -> &mut ScreenBuffer {
        if self.use_alternate {
            &mut self.alternate
        } else {
            &mut self.primary
        }
    }

    pub fn feed_bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.feed_byte(b);
        }
    }

    fn feed_byte(&mut self, b: u8) {
        match self.state {
            ParseState::Ground => self.handle_ground(b),
            ParseState::Escape => self.handle_escape(b),
            ParseState::EscapeIntermediate => {
                if (0x30..=0x7E).contains(&b) {
                    self.state = ParseState::Ground;
                }
            }
            ParseState::Csi => self.handle_csi(b),
            ParseState::Osc => self.handle_osc(b),
            ParseState::OscEsc => {
                if b == b'\\' {
                    self.finish_osc();
                }
                self.state = ParseState::Ground;
            }
        }
    }

    fn handle_ground(&mut self, b: u8) {
        if b < 0x20 {
            self.utf8_buf.clear();
            match b {
                0x07 => {}
                0x08 => {
                    let buf = self.active_buf_mut();
                    buf.wrap_pending = false;
                    buf.cursor_col = buf.cursor_col.saturating_sub(1);
                }
                0x09 => {
                    let blank = self.pen.blank_cell();
                    let buf = self.active_buf_mut();
                    let next_stop = ((buf.cursor_col / 8) + 1) * 8;
                    if next_stop < buf.cols {
                        buf.cursor_col = next_stop;
                    } else {
                        buf.cursor_col = buf.cols - 1;
                    }
                    let _ = blank;
                }
                0x0A..=0x0C => {
                    let blank = self.pen.blank_cell();
                    let save = !self.use_alternate;
                    self.active_buf_mut().line_feed(blank, save);
                }
                0x0D => {
                    let buf = self.active_buf_mut();
                    buf.wrap_pending = false;
                    buf.cursor_col = 0;
                }
                0x1B => {
                    self.state = ParseState::Escape;
                }
                _ => {}
            }
            return;
        }

        if b == 0x7F {
            self.utf8_buf.clear();
            return;
        }

        if b < 0x80 {
            self.utf8_buf.clear();
            let save = !self.use_alternate;
            let pen = self.pen;
            self.active_buf_mut().put_char(b as char, pen, save);
            return;
        }

        self.utf8_buf.push(b);
        let expected = utf8_char_len(self.utf8_buf[0]);
        if expected == 0 || self.utf8_buf.len() > 4 {
            self.utf8_buf.clear();
            return;
        }
        if self.utf8_buf.len() >= expected {
            let mut tmp = [0u8; 4];
            let len = self.utf8_buf.len().min(4);
            tmp[..len].copy_from_slice(&self.utf8_buf[..len]);
            self.utf8_buf.clear();
            if let Ok(s) = std::str::from_utf8(&tmp[..len]) {
                let save = !self.use_alternate;
                let pen = self.pen;
                for ch in s.chars() {
                    self.active_buf_mut().put_char(ch, pen, save);
                }
            }
        }
    }

    fn handle_escape(&mut self, b: u8) {
        match b {
            b'[' => {
                self.csi_buf.clear();
                self.state = ParseState::Csi;
            }
            b']' => {
                self.osc_buf.clear();
                self.state = ParseState::Osc;
            }
            b'7' => {
                let buf = self.active_buf_mut();
                buf.saved_row = buf.cursor_row;
                buf.saved_col = buf.cursor_col;
                self.state = ParseState::Ground;
            }
            b'8' => {
                let buf = self.active_buf_mut();
                buf.cursor_row = buf.saved_row.min(buf.rows - 1);
                buf.cursor_col = buf.saved_col.min(buf.cols - 1);
                buf.wrap_pending = false;
                self.state = ParseState::Ground;
            }
            b'M' => {
                let blank = self.pen.blank_cell();
                self.active_buf_mut().reverse_index(blank);
                self.state = ParseState::Ground;
            }
            b'D' => {
                let blank = self.pen.blank_cell();
                let save = !self.use_alternate;
                self.active_buf_mut().line_feed(blank, save);
                self.state = ParseState::Ground;
            }
            b'E' => {
                let blank = self.pen.blank_cell();
                let save = !self.use_alternate;
                let buf = self.active_buf_mut();
                buf.cursor_col = 0;
                buf.line_feed(blank, save);
                self.state = ParseState::Ground;
            }
            b'c' => {
                let (cols, rows) = self.size();
                *self = Self::new(cols, rows);
            }
            0x20..=0x2F => {
                self.state = ParseState::EscapeIntermediate;
            }
            _ => {
                self.state = ParseState::Ground;
            }
        }
    }

    fn handle_osc(&mut self, b: u8) {
        if b == 0x07 {
            self.finish_osc();
            self.state = ParseState::Ground;
        } else if b == 0x1B {
            self.state = ParseState::OscEsc;
        } else if self.osc_buf.len() < 512 {
            self.osc_buf.push(b);
        }
    }

    fn finish_osc(&mut self) {
        if let Ok(raw) = std::str::from_utf8(&self.osc_buf) {
            if let Some((code, val)) = raw.split_once(';') {
                if code == "0" || code == "2" {
                    self.title = val.to_string();
                }
            }
        }
        self.osc_buf.clear();
    }

    fn handle_csi(&mut self, b: u8) {
        if (0x40..=0x7E).contains(&b) {
            self.dispatch_csi(b);
            self.state = ParseState::Ground;
            return;
        }
        if b == 0x1B {
            self.state = ParseState::Escape;
            return;
        }
        if self.csi_buf.len() < 128 {
            self.csi_buf.push(b);
        }
    }

    fn dispatch_csi(&mut self, final_byte: u8) {
        let raw = String::from_utf8_lossy(&self.csi_buf).to_string();
        let (is_private, param_str) = if let Some(rest) = raw.strip_prefix('?') {
            (true, rest)
        } else {
            (false, raw.as_str())
        };

        let params: Vec<u16> = if param_str.is_empty() {
            Vec::new()
        } else {
            param_str
                .split(';')
                .map(|p| p.parse::<u16>().unwrap_or(0))
                .collect()
        };

        if is_private {
            let set = final_byte == b'h';
            if matches!(final_byte, b'h' | b'l') {
                for p in params {
                    match p {
                        1 => self.application_cursor_keys = set,
                        25 => self.cursor_visible = set,
                        47 | 1047 => self.use_alternate = set,
                        1049 => {
                            if set {
                                let buf = self.active_buf_mut();
                                buf.saved_row = buf.cursor_row;
                                buf.saved_col = buf.cursor_col;
                                let (cols, rows) = (self.primary.cols, self.primary.rows);
                                self.alternate = ScreenBuffer::new(cols, rows);
                                self.use_alternate = true;
                            } else {
                                self.use_alternate = false;
                            }
                        }
                        2004 => self.bracketed_paste = set,
                        _ => {}
                    }
                }
            }
            return;
        }

        let p0 = params.first().copied().unwrap_or(0);
        let p0_1 = p0.max(1);
        let p1_1 = params.get(1).copied().unwrap_or(0).max(1);
        let blank = self.pen.blank_cell();

        match final_byte {
            b'A' => {
                let buf = self.active_buf_mut();
                buf.wrap_pending = false;
                buf.cursor_row = buf.cursor_row.saturating_sub(p0_1);
            }
            b'B' => {
                let buf = self.active_buf_mut();
                buf.wrap_pending = false;
                buf.cursor_row = (buf.cursor_row + p0_1).min(buf.rows - 1);
            }
            b'C' => {
                let buf = self.active_buf_mut();
                buf.wrap_pending = false;
                buf.cursor_col = (buf.cursor_col + p0_1).min(buf.cols - 1);
            }
            b'D' => {
                let buf = self.active_buf_mut();
                buf.wrap_pending = false;
                buf.cursor_col = buf.cursor_col.saturating_sub(p0_1);
            }
            b'E' => {
                let buf = self.active_buf_mut();
                buf.wrap_pending = false;
                buf.cursor_col = 0;
                buf.cursor_row = (buf.cursor_row + p0_1).min(buf.rows - 1);
            }
            b'F' => {
                let buf = self.active_buf_mut();
                buf.wrap_pending = false;
                buf.cursor_col = 0;
                buf.cursor_row = buf.cursor_row.saturating_sub(p0_1);
            }
            b'G' => {
                let buf = self.active_buf_mut();
                buf.wrap_pending = false;
                buf.cursor_col = (p0_1 - 1).min(buf.cols - 1);
            }
            b'd' => {
                let buf = self.active_buf_mut();
                buf.wrap_pending = false;
                buf.cursor_row = (p0_1 - 1).min(buf.rows - 1);
            }
            b'H' | b'f' => {
                let buf = self.active_buf_mut();
                buf.wrap_pending = false;
                buf.cursor_row = (p0_1 - 1).min(buf.rows - 1);
                buf.cursor_col = (p1_1 - 1).min(buf.cols - 1);
            }
            b's' => {
                let buf = self.active_buf_mut();
                buf.saved_row = buf.cursor_row;
                buf.saved_col = buf.cursor_col;
            }
            b'u' => {
                let buf = self.active_buf_mut();
                buf.cursor_row = buf.saved_row.min(buf.rows - 1);
                buf.cursor_col = buf.saved_col.min(buf.cols - 1);
                buf.wrap_pending = false;
            }
            b'J' => {
                let buf = self.active_buf_mut();
                buf.wrap_pending = false;
                let r = buf.cursor_row as usize;
                let c = buf.cursor_col as usize;
                match p0 {
                    0 => {
                        for col in c..buf.cols as usize {
                            buf.clear_cell(r, col, blank);
                        }
                        for row_cells in buf.cells.iter_mut().skip(r + 1) {
                            row_cells.fill(blank);
                        }
                    }
                    1 => {
                        for row_cells in buf.cells.iter_mut().take(r) {
                            row_cells.fill(blank);
                        }
                        for col in 0..=c.min(buf.cols as usize - 1) {
                            buf.clear_cell(r, col, blank);
                        }
                    }
                    2 | 3 => {
                        for row_cells in &mut buf.cells {
                            row_cells.fill(blank);
                        }
                    }
                    _ => {}
                }
            }
            b'K' => {
                let buf = self.active_buf_mut();
                buf.wrap_pending = false;
                let r = buf.cursor_row as usize;
                let c = buf.cursor_col as usize;
                match p0 {
                    0 => {
                        for col in c..buf.cols as usize {
                            buf.clear_cell(r, col, blank);
                        }
                    }
                    1 => {
                        for col in 0..=c.min(buf.cols as usize - 1) {
                            buf.clear_cell(r, col, blank);
                        }
                    }
                    2 => {
                        buf.cells[r].fill(blank);
                    }
                    _ => {}
                }
            }
            b'X' => {
                let buf = self.active_buf_mut();
                let r = buf.cursor_row as usize;
                let c = buf.cursor_col as usize;
                let end = (c + p0_1 as usize).min(buf.cols as usize);
                for col in c..end {
                    buf.clear_cell(r, col, blank);
                }
            }
            b'P' => {
                let buf = self.active_buf_mut();
                let r = buf.cursor_row as usize;
                let c = buf.cursor_col as usize;
                let n = (p0_1 as usize).min(buf.cols as usize - c);
                for _ in 0..n {
                    buf.cells[r].remove(c);
                    buf.cells[r].push(blank);
                }
            }
            b'@' => {
                let buf = self.active_buf_mut();
                let r = buf.cursor_row as usize;
                let c = buf.cursor_col as usize;
                let n = (p0_1 as usize).min(buf.cols as usize - c);
                for _ in 0..n {
                    buf.cells[r].pop();
                    buf.cells[r].insert(c, blank);
                }
            }
            b'L' => {
                let buf = self.active_buf_mut();
                let top = buf.cursor_row.max(buf.scroll_top);
                let bottom = buf.scroll_bottom;
                buf.scroll_down(top, bottom, p0_1, blank);
            }
            b'M' => {
                let buf = self.active_buf_mut();
                let top = buf.cursor_row.max(buf.scroll_top);
                let bottom = buf.scroll_bottom;
                buf.scroll_up(top, bottom, p0_1, blank, false);
            }
            b'S' => {
                let save = !self.use_alternate;
                let buf = self.active_buf_mut();
                let top = buf.scroll_top;
                let bottom = buf.scroll_bottom;
                buf.scroll_up(top, bottom, p0_1, blank, save);
            }
            b'T' => {
                let buf = self.active_buf_mut();
                let top = buf.scroll_top;
                let bottom = buf.scroll_bottom;
                buf.scroll_down(top, bottom, p0_1, blank);
            }
            b'r' => {
                let buf = self.active_buf_mut();
                let top = params.first().copied().unwrap_or(1).max(1) - 1;
                let bottom = params.get(1).copied().unwrap_or(buf.rows).max(1) - 1;
                if top < bottom && bottom < buf.rows {
                    buf.scroll_top = top;
                    buf.scroll_bottom = bottom;
                } else {
                    buf.scroll_top = 0;
                    buf.scroll_bottom = buf.rows - 1;
                }
                buf.cursor_row = 0;
                buf.cursor_col = 0;
                buf.wrap_pending = false;
            }
            b'm' => {
                self.apply_sgr(&params);
            }
            _ => {}
        }
    }

    fn apply_sgr(&mut self, params: &[u16]) {
        if params.is_empty() {
            self.pen = PenStyle::default();
            return;
        }
        let mut i = 0;
        while i < params.len() {
            match params[i] {
                0 => self.pen = PenStyle::default(),
                1 => self.pen.bold = true,
                3 => self.pen.italic = true,
                4 => self.pen.underline = true,
                7 => self.pen.reverse = true,
                22 => self.pen.bold = false,
                23 => self.pen.italic = false,
                24 => self.pen.underline = false,
                27 => self.pen.reverse = false,
                30..=37 => self.pen.fg = ansi_basic_color(params[i] - 30, false),
                39 => self.pen.fg = Color::Reset,
                40..=47 => self.pen.bg = ansi_basic_color(params[i] - 40, false),
                49 => self.pen.bg = Color::Reset,
                90..=97 => self.pen.fg = ansi_basic_color(params[i] - 90, true),
                100..=107 => self.pen.bg = ansi_basic_color(params[i] - 100, true),
                38 | 48 => {
                    let is_fg = params[i] == 38;
                    if i + 2 < params.len() && params[i + 1] == 5 {
                        let c = Color::Indexed(params[i + 2] as u8);
                        if is_fg {
                            self.pen.fg = c;
                        } else {
                            self.pen.bg = c;
                        }
                        i += 2;
                    } else if i + 4 < params.len() && params[i + 1] == 2 {
                        let c = Color::Rgb(
                            params[i + 2] as u8,
                            params[i + 3] as u8,
                            params[i + 4] as u8,
                        );
                        if is_fg {
                            self.pen.fg = c;
                        } else {
                            self.pen.bg = c;
                        }
                        i += 4;
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }

    pub fn visible_text(&self) -> String {
        let buf = self.active_buf();
        buf.cells
            .iter()
            .map(|row| {
                let line: String = row.iter().filter(|c| c.width > 0).map(|c| c.ch).collect();
                line.trim_end().to_string()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn cell_at(&self, col: u16, row: u16) -> Option<TermCell> {
        let buf = self.active_buf();
        buf.cells
            .get(row as usize)
            .and_then(|r| r.get(col as usize))
            .copied()
    }
}

fn ansi_basic_color(idx: u16, bright: bool) -> Color {
    match (idx, bright) {
        (0, false) => Color::Black,
        (1, false) => Color::Red,
        (2, false) => Color::Green,
        (3, false) => Color::Yellow,
        (4, false) => Color::Blue,
        (5, false) => Color::Magenta,
        (6, false) => Color::Cyan,
        (7, false) => Color::Gray,
        (0, true) => Color::DarkGray,
        (1, true) => Color::LightRed,
        (2, true) => Color::LightGreen,
        (3, true) => Color::LightYellow,
        (4, true) => Color::LightBlue,
        (5, true) => Color::LightMagenta,
        (6, true) => Color::LightCyan,
        (7, true) => Color::White,
        _ => Color::Reset,
    }
}

fn utf8_char_len(first: u8) -> usize {
    if first & 0b1000_0000 == 0 {
        1
    } else if first & 0b1110_0000 == 0b1100_0000 {
        2
    } else if first & 0b1111_0000 == 0b1110_0000 {
        3
    } else if first & 0b1111_1000 == 0b1111_0000 {
        4
    } else {
        0
    }
}

pub fn encode_key_event(key: KeyEvent, app_cursor: bool) -> Vec<u8> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);

    if ctrl {
        if let KeyCode::Char(c) = key.code {
            let lc = c.to_ascii_lowercase();
            if lc.is_ascii_lowercase() {
                let code = (lc as u8) - b'a' + 1;
                return if alt { vec![0x1B, code] } else { vec![code] };
            }
            if c == ' ' || c == '@' {
                return vec![0x00];
            }
        }
    }

    let mut out = Vec::new();
    match key.code {
        KeyCode::Enter => out.push(b'\r'),
        KeyCode::Backspace => out.push(0x7F),
        KeyCode::Tab => out.push(b'\t'),
        KeyCode::BackTab => out.extend_from_slice(b"\x1b[Z"),
        KeyCode::Esc => out.push(0x1B),
        KeyCode::Up => out.extend_from_slice(if app_cursor { b"\x1bOA" } else { b"\x1b[A" }),
        KeyCode::Down => out.extend_from_slice(if app_cursor { b"\x1bOB" } else { b"\x1b[B" }),
        KeyCode::Right => out.extend_from_slice(if app_cursor { b"\x1bOC" } else { b"\x1b[C" }),
        KeyCode::Left => out.extend_from_slice(if app_cursor { b"\x1bOD" } else { b"\x1b[D" }),
        KeyCode::Home => out.extend_from_slice(b"\x1b[H"),
        KeyCode::End => out.extend_from_slice(b"\x1b[F"),
        KeyCode::Insert => out.extend_from_slice(b"\x1b[2~"),
        KeyCode::Delete => out.extend_from_slice(b"\x1b[3~"),
        KeyCode::PageUp => out.extend_from_slice(b"\x1b[5~"),
        KeyCode::PageDown => out.extend_from_slice(b"\x1b[6~"),
        KeyCode::F(n) => {
            let seq: &[u8] = match n {
                1 => b"\x1bOP",
                2 => b"\x1bOQ",
                3 => b"\x1bOR",
                4 => b"\x1bOS",
                5 => b"\x1b[15~",
                6 => b"\x1b[17~",
                7 => b"\x1b[18~",
                8 => b"\x1b[19~",
                9 => b"\x1b[20~",
                10 => b"\x1b[21~",
                11 => b"\x1b[23~",
                12 => b"\x1b[24~",
                _ => b"",
            };
            out.extend_from_slice(seq);
        }
        KeyCode::Char(c) => {
            if alt {
                out.push(0x1B);
            }
            let mut buf = [0u8; 4];
            let s = c.encode_utf8(&mut buf);
            out.extend_from_slice(s.as_bytes());
        }
        _ => {}
    }
    out
}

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

    for r in 0..max_rows {
        let row_slice: Option<&[TermCell]> = if offset == 0 {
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
            let is_cursor = focused
                && offset == 0
                && screen.cursor_visible
                && r == buf.cursor_row
                && c == buf.cursor_col;
            if is_cursor {
                fg = default_bg;
                bg = cursor_bg;
            }

            let mut style = Style::default().fg(fg).bg(bg);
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
