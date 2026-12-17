use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextInput {
    pub value: String,
    pub cursor: usize,
}

impl TextInput {
    pub fn new(value: impl Into<String>) -> Self {
        let value = value.into();
        let cursor = value.len();
        Self { value, cursor }
    }

    pub fn set(&mut self, value: impl Into<String>) {
        self.value = value.into();
        self.cursor = self.value.len();
    }

    pub fn clear(&mut self) {
        self.value.clear();
        self.cursor = 0;
    }

    pub fn is_empty(&self) -> bool {
        self.value.is_empty()
    }

    pub fn as_str(&self) -> &str {
        &self.value
    }

    pub fn clamped_cursor(&self) -> usize {
        clamp_char_boundary(&self.value, self.cursor)
    }

    pub fn split_at_cursor(&self) -> (&str, &str) {
        let idx = self.clamped_cursor();
        self.value.split_at(idx)
    }

    pub fn insert_char(&mut self, c: char) {
        let idx = self.clamped_cursor();
        self.value.insert(idx, c);
        self.cursor = idx + c.len_utf8();
    }

    pub fn insert_str(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        let idx = self.clamped_cursor();
        self.value.insert_str(idx, s);
        self.cursor = idx + s.len();
    }

    pub fn backspace(&mut self) {
        let idx = self.clamped_cursor();
        if idx == 0 {
            return;
        }
        let prev = prev_char_boundary(&self.value, idx);
        self.value.drain(prev..idx);
        self.cursor = prev;
    }

    pub fn delete_forward(&mut self) {
        let idx = self.clamped_cursor();
        if idx >= self.value.len() {
            return;
        }
        let next = next_char_boundary(&self.value, idx);
        self.value.drain(idx..next);
        self.cursor = idx;
    }

    pub fn move_left(&mut self) {
        let idx = self.clamped_cursor();
        if idx > 0 {
            self.cursor = prev_char_boundary(&self.value, idx);
        }
    }

    pub fn move_right(&mut self) {
        let idx = self.clamped_cursor();
        if idx < self.value.len() {
            self.cursor = next_char_boundary(&self.value, idx);
        }
    }

    pub fn move_home(&mut self) {
        self.cursor = 0;
    }

    pub fn move_end(&mut self) {
        self.cursor = self.value.len();
    }

    /// Move cursor one word to the left (Alt+Left or Ctrl+Left)
    pub fn move_word_left(&mut self) {
        let idx = self.clamped_cursor();
        if idx == 0 {
            return;
        }
        let mut i = idx;
        // Skip whitespace
        while i > 0
            && self.value[..i]
                .chars()
                .last()
                .is_some_and(|c| c.is_whitespace())
        {
            i = prev_char_boundary(&self.value, i);
        }
        // Skip word characters
        while i > 0
            && self.value[..i]
                .chars()
                .last()
                .is_some_and(|c| !c.is_whitespace())
        {
            i = prev_char_boundary(&self.value, i);
        }
        self.cursor = i;
    }

    /// Move cursor one word to the right (Alt+Right or Ctrl+Right)
    pub fn move_word_right(&mut self) {
        let idx = self.clamped_cursor();
        if idx >= self.value.len() {
            return;
        }
        let mut i = idx;
        // Skip whitespace
        while i < self.value.len()
            && self.value[i..]
                .chars()
                .next()
                .is_some_and(|c| c.is_whitespace())
        {
            i = next_char_boundary(&self.value, i);
        }
        // Skip word characters
        while i < self.value.len()
            && self.value[i..]
                .chars()
                .next()
                .is_some_and(|c| !c.is_whitespace())
        {
            i = next_char_boundary(&self.value, i);
        }
        self.cursor = i;
    }

    /// Delete word backward (Ctrl+W or Alt+Backspace)
    pub fn delete_word_backward(&mut self) {
        let idx = self.clamped_cursor();
        if idx == 0 {
            return;
        }
        let mut i = idx;
        // Skip whitespace
        while i > 0
            && self.value[..i]
                .chars()
                .last()
                .is_some_and(|c| c.is_whitespace())
        {
            i = prev_char_boundary(&self.value, i);
        }
        // Skip word characters
        while i > 0
            && self.value[..i]
                .chars()
                .last()
                .is_some_and(|c| !c.is_whitespace())
        {
            i = prev_char_boundary(&self.value, i);
        }
        self.value.drain(i..idx);
        self.cursor = i;
    }

    /// Delete word forward (Alt+Delete)
    pub fn delete_word_forward(&mut self) {
        let idx = self.clamped_cursor();
        if idx >= self.value.len() {
            return;
        }
        let mut i = idx;
        // Skip whitespace
        while i < self.value.len()
            && self.value[i..]
                .chars()
                .next()
                .is_some_and(|c| c.is_whitespace())
        {
            i = next_char_boundary(&self.value, i);
        }
        // Skip word characters
        while i < self.value.len()
            && self.value[i..]
                .chars()
                .next()
                .is_some_and(|c| !c.is_whitespace())
        {
            i = next_char_boundary(&self.value, i);
        }
        self.value.drain(idx..i);
    }

    pub fn handle_edit_key(&mut self, key: KeyEvent) -> bool {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('a' | 'A') => {
                    self.move_home();
                    return true;
                }
                KeyCode::Char('e' | 'E') => {
                    self.move_end();
                    return true;
                }
                KeyCode::Char('u' | 'U') => {
                    self.clear();
                    return true;
                }
                KeyCode::Char('w' | 'W') => {
                    self.delete_word_backward();
                    return true;
                }
                KeyCode::Left => {
                    self.move_word_left();
                    return true;
                }
                KeyCode::Right => {
                    self.move_word_right();
                    return true;
                }
                _ => return false,
            }
        }

        if key.modifiers.contains(KeyModifiers::ALT) {
            // Alt+character: insert the character (for international input, e.g. macOS Option key)
            if let KeyCode::Char(c) = key.code {
                self.insert_char(c);
                return true;
            }
            // Alt+Arrow keys: word navigation
            match key.code {
                KeyCode::Left => {
                    self.move_word_left();
                    return true;
                }
                KeyCode::Right => {
                    self.move_word_right();
                    return true;
                }
                KeyCode::Backspace => {
                    self.delete_word_backward();
                    return true;
                }
                KeyCode::Delete => {
                    self.delete_word_forward();
                    return true;
                }
                _ => return false,
            }
        }

        match key.code {
            KeyCode::Left => {
                self.move_left();
                true
            }
            KeyCode::Right => {
                self.move_right();
                true
            }
            KeyCode::Home => {
                self.move_home();
                true
            }
            KeyCode::End => {
                self.move_end();
                true
            }
            KeyCode::Backspace => {
                self.backspace();
                true
            }
            KeyCode::Delete => {
                self.delete_forward();
                true
            }
            KeyCode::Char(c) if !c.is_control() => {
                self.insert_char(c);
                true
            }
            _ => false,
        }
    }
}

pub fn clamp_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

pub fn prev_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = clamp_char_boundary(s, idx).saturating_sub(1);
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

pub fn next_char_boundary(s: &str, idx: usize) -> usize {
    let start = clamp_char_boundary(s, idx);
    if start >= s.len() {
        return s.len();
    }
    let mut i = start + 1;
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

pub fn edit_string_with_cursor(value: &mut String, cursor: &mut usize, key: KeyEvent) -> bool {
    let mut ti = TextInput {
        value: std::mem::take(value),
        cursor: *cursor,
    };
    let handled = ti.handle_edit_key(key);
    *value = ti.value;
    *cursor = ti.cursor;
    handled
}

pub fn insert_str_at_cursor(value: &mut String, cursor: &mut usize, pasted: &str) {
    let mut ti = TextInput {
        value: std::mem::take(value),
        cursor: *cursor,
    };
    ti.insert_str(pasted);
    *value = ti.value;
    *cursor = ti.cursor;
}
