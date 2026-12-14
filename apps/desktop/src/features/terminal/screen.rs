use super::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TerminalCell {
    pub ch: char,
    pub fg: Option<u32>,
    pub bold: bool,
    pub dim: bool,
}

impl TerminalCell {
    fn blank() -> Self {
        Self {
            ch: ' ',
            fg: None,
            bold: false,
            dim: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ParserState {
    Ground,
    Escape,
    Csi,
    Osc,
    OscEsc,
}

pub(crate) struct TerminalScreen {
    cols: usize,
    rows: usize,
    pub(super) scrollback: VecDeque<Vec<TerminalCell>>,
    grid: Vec<Vec<TerminalCell>>,
    cursor_row: usize,
    cursor_col: usize,
    saved_cursor: (usize, usize),
    fg: Option<u32>,
    bold: bool,
    dim: bool,
    state: ParserState,
    params: Vec<u8>,
    osc_buf: Vec<u8>,
    utf8_buf: [u8; 4],
    utf8_len: usize,
    utf8_expected: usize,
    title: String,
    dirty_version: u64,
}

impl TerminalScreen {
    pub(crate) fn new(cols: usize, rows: usize) -> Self {
        let cols = cols.max(1);
        let rows = rows.max(1);
        Self {
            cols,
            rows,
            scrollback: VecDeque::new(),
            grid: vec![vec![TerminalCell::blank(); cols]; rows],
            cursor_row: 0,
            cursor_col: 0,
            saved_cursor: (0, 0),
            fg: None,
            bold: false,
            dim: false,
            state: ParserState::Ground,
            params: Vec::new(),
            osc_buf: Vec::new(),
            utf8_buf: [0; 4],
            utf8_len: 0,
            utf8_expected: 0,
            title: String::new(),
            dirty_version: 0,
        }
    }

    pub(crate) fn cols(&self) -> usize {
        self.cols
    }

    pub(crate) fn rows(&self) -> usize {
        self.rows
    }

    #[cfg(test)]
    pub(crate) fn title(&self) -> &str {
        &self.title
    }

    pub(crate) fn cursor(&self) -> (usize, usize) {
        (self.cursor_row, self.cursor_col)
    }

    pub(crate) fn total_lines(&self) -> usize {
        self.scrollback.len() + self.grid.len()
    }

    pub(crate) fn line_at(&self, index: usize) -> Option<&[TerminalCell]> {
        if index < self.scrollback.len() {
            self.scrollback.get(index).map(Vec::as_slice)
        } else {
            self.grid
                .get(index - self.scrollback.len())
                .map(Vec::as_slice)
        }
    }

    pub(crate) fn clear(&mut self) {
        self.scrollback.clear();
        for row in &mut self.grid {
            row.fill(TerminalCell::blank());
        }
        self.cursor_row = 0;
        self.cursor_col = 0;
        self.dirty_version = self.dirty_version.wrapping_add(1);
    }

    pub(crate) fn resize(&mut self, cols: usize, rows: usize) {
        let cols = cols.max(1);
        let rows = rows.max(1);
        if cols == self.cols && rows == self.rows {
            return;
        }
        for row in &mut self.grid {
            row.resize(cols, TerminalCell::blank());
        }
        while self.grid.len() > rows {
            if self.cursor_row + 1 < self.grid.len() {
                self.grid.pop();
            } else {
                let evicted = self.grid.remove(0);
                self.push_scrollback(evicted);
                self.cursor_row = self.cursor_row.saturating_sub(1);
            }
        }
        while self.grid.len() < rows {
            self.grid.push(vec![TerminalCell::blank(); cols]);
        }
        self.cols = cols;
        self.rows = rows;
        self.cursor_row = self.cursor_row.min(rows - 1);
        self.cursor_col = self.cursor_col.min(cols - 1);
        self.dirty_version = self.dirty_version.wrapping_add(1);
    }

    pub(crate) fn feed(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.feed_byte(byte);
        }
        self.dirty_version = self.dirty_version.wrapping_add(1);
    }

    fn feed_byte(&mut self, byte: u8) {
        match self.state {
            ParserState::Ground => {
                if self.utf8_expected > 0 {
                    if (byte & 0b1100_0000) == 0b1000_0000 {
                        self.utf8_buf[self.utf8_len] = byte;
                        self.utf8_len += 1;
                        if self.utf8_len == self.utf8_expected {
                            if let Ok(text) = std::str::from_utf8(&self.utf8_buf[..self.utf8_len])
                                && let Some(ch) = text.chars().next()
                            {
                                self.put_char(ch);
                            }
                            self.utf8_len = 0;
                            self.utf8_expected = 0;
                        }
                        return;
                    }
                    self.utf8_len = 0;
                    self.utf8_expected = 0;
                }
                match byte {
                    0x1b => self.state = ParserState::Escape,
                    b'\r' => self.cursor_col = 0,
                    b'\n' => self.line_feed(),
                    0x08 => self.cursor_col = self.cursor_col.saturating_sub(1),
                    b'\t' => {
                        let next_tab = ((self.cursor_col / 8) + 1) * 8;
                        self.cursor_col = next_tab.min(self.cols - 1);
                    }
                    0x00..=0x1f | 0x7f => {}
                    0x20..=0x7e => self.put_char(byte as char),
                    0xc2..=0xdf => {
                        self.utf8_buf[0] = byte;
                        self.utf8_len = 1;
                        self.utf8_expected = 2;
                    }
                    0xe0..=0xef => {
                        self.utf8_buf[0] = byte;
                        self.utf8_len = 1;
                        self.utf8_expected = 3;
                    }
                    0xf0..=0xf4 => {
                        self.utf8_buf[0] = byte;
                        self.utf8_len = 1;
                        self.utf8_expected = 4;
                    }
                    _ => {}
                }
            }
            ParserState::Escape => match byte {
                b'[' => {
                    self.params.clear();
                    self.state = ParserState::Csi;
                }
                b']' => {
                    self.osc_buf.clear();
                    self.state = ParserState::Osc;
                }
                b'7' => {
                    self.saved_cursor = (self.cursor_row, self.cursor_col);
                    self.state = ParserState::Ground;
                }
                b'8' => {
                    self.cursor_row = self.saved_cursor.0.min(self.rows - 1);
                    self.cursor_col = self.saved_cursor.1.min(self.cols - 1);
                    self.state = ParserState::Ground;
                }
                b'(' | b')' | b'*' | b'+' => {
                    // Charset designation; ignore following designator cleanly in Ground if single byte.
                    self.state = ParserState::Ground;
                }
                _ => self.state = ParserState::Ground,
            },
            ParserState::Csi => {
                if (0x40..=0x7e).contains(&byte) {
                    let params = std::mem::take(&mut self.params);
                    self.handle_csi(&params, byte);
                    self.state = ParserState::Ground;
                } else if self.params.len() < 128 {
                    self.params.push(byte);
                }
            }
            ParserState::Osc => match byte {
                0x07 => {
                    self.finish_osc();
                    self.state = ParserState::Ground;
                }
                0x1b => self.state = ParserState::OscEsc,
                other => {
                    if self.osc_buf.len() < 512 {
                        self.osc_buf.push(other);
                    }
                }
            },
            ParserState::OscEsc => {
                if byte == b'\\' {
                    self.finish_osc();
                    self.state = ParserState::Ground;
                } else {
                    self.state = ParserState::Ground;
                }
            }
        }
    }

    fn finish_osc(&mut self) {
        if let Ok(text) = std::str::from_utf8(&self.osc_buf)
            && let Some((kind, value)) = text.split_once(';')
            && matches!(kind, "0" | "2")
        {
            self.title = value.trim().to_owned();
        }
        self.osc_buf.clear();
    }

    fn put_char(&mut self, ch: char) {
        if self.cursor_col >= self.cols {
            self.cursor_col = 0;
            self.line_feed();
        }
        let cell = TerminalCell {
            ch,
            fg: self.fg,
            bold: self.bold,
            dim: self.dim,
        };
        if let Some(row) = self.grid.get_mut(self.cursor_row)
            && let Some(slot) = row.get_mut(self.cursor_col)
        {
            *slot = cell;
        }
        self.cursor_col += 1;
    }

    fn line_feed(&mut self) {
        if self.cursor_row + 1 >= self.rows {
            let evicted = self.grid.remove(0);
            self.push_scrollback(evicted);
            self.grid.push(vec![TerminalCell::blank(); self.cols]);
        } else {
            self.cursor_row += 1;
        }
    }

    fn push_scrollback(&mut self, line: Vec<TerminalCell>) {
        if self.scrollback.len() >= MAX_SCROLLBACK {
            self.scrollback.pop_front();
        }
        self.scrollback.push_back(line);
    }

    fn handle_csi(&mut self, raw: &[u8], final_byte: u8) {
        let s = std::str::from_utf8(raw).unwrap_or("");
        let clean = s.trim_start_matches(['?', '>']);
        let nums: Vec<usize> = if clean.is_empty() {
            Vec::new()
        } else {
            clean
                .split(';')
                .map(|part| part.parse::<usize>().unwrap_or(0))
                .collect()
        };
        let p0 = nums.first().copied().unwrap_or(0);
        let p0_nz = p0.max(1);
        match final_byte {
            b'A' => self.cursor_row = self.cursor_row.saturating_sub(p0_nz),
            b'B' => self.cursor_row = (self.cursor_row + p0_nz).min(self.rows - 1),
            b'C' => self.cursor_col = (self.cursor_col + p0_nz).min(self.cols - 1),
            b'D' => self.cursor_col = self.cursor_col.saturating_sub(p0_nz),
            b'E' => {
                self.cursor_row = (self.cursor_row + p0_nz).min(self.rows - 1);
                self.cursor_col = 0;
            }
            b'F' => {
                self.cursor_row = self.cursor_row.saturating_sub(p0_nz);
                self.cursor_col = 0;
            }
            b'G' => {
                self.cursor_col = p0_nz.saturating_sub(1).min(self.cols - 1);
            }
            b'H' | b'f' => {
                let row = nums.first().copied().unwrap_or(1).max(1);
                let col = nums.get(1).copied().unwrap_or(1).max(1);
                self.cursor_row = (row - 1).min(self.rows - 1);
                self.cursor_col = (col - 1).min(self.cols - 1);
            }
            b'J' => match p0 {
                0 => {
                    if let Some(line) = self.grid.get_mut(self.cursor_row) {
                        for cell in line.iter_mut().skip(self.cursor_col) {
                            *cell = TerminalCell::blank();
                        }
                    }
                    for line in self.grid.iter_mut().skip(self.cursor_row + 1) {
                        line.fill(TerminalCell::blank());
                    }
                }
                1 => {
                    for line in self.grid.iter_mut().take(self.cursor_row) {
                        line.fill(TerminalCell::blank());
                    }
                    if let Some(line) = self.grid.get_mut(self.cursor_row) {
                        for cell in line.iter_mut().take(self.cursor_col + 1) {
                            *cell = TerminalCell::blank();
                        }
                    }
                }
                2 | 3 => {
                    for line in &mut self.grid {
                        line.fill(TerminalCell::blank());
                    }
                    if p0 == 3 {
                        self.scrollback.clear();
                    }
                }
                _ => {}
            },
            b'K' => {
                if let Some(line) = self.grid.get_mut(self.cursor_row) {
                    match p0 {
                        0 => {
                            for cell in line.iter_mut().skip(self.cursor_col) {
                                *cell = TerminalCell::blank();
                            }
                        }
                        1 => {
                            for cell in line.iter_mut().take(self.cursor_col + 1) {
                                *cell = TerminalCell::blank();
                            }
                        }
                        2 => line.fill(TerminalCell::blank()),
                        _ => {}
                    }
                }
            }
            b's' => self.saved_cursor = (self.cursor_row, self.cursor_col),
            b'u' => {
                self.cursor_row = self.saved_cursor.0.min(self.rows - 1);
                self.cursor_col = self.saved_cursor.1.min(self.cols - 1);
            }
            b'm' => self.apply_sgr(&nums),
            b'h' | b'l' if s.starts_with('?') => {
                // Switch to/from alternate buffer resets visible screen cleanly.
                if nums.contains(&1049) || nums.contains(&47) {
                    for line in &mut self.grid {
                        line.fill(TerminalCell::blank());
                    }
                    self.cursor_row = 0;
                    self.cursor_col = 0;
                }
            }
            _ => {}
        }
    }

    fn apply_sgr(&mut self, nums: &[usize]) {
        if nums.is_empty() {
            self.fg = None;
            self.bold = false;
            self.dim = false;
            return;
        }
        let mut idx = 0;
        while idx < nums.len() {
            match nums[idx] {
                0 => {
                    self.fg = None;
                    self.bold = false;
                    self.dim = false;
                }
                1 => self.bold = true,
                2 => self.dim = true,
                22 => {
                    self.bold = false;
                    self.dim = false;
                }
                30..=37 => self.fg = Some(ansi_16(nums[idx] - 30)),
                39 => self.fg = None,
                90..=97 => self.fg = Some(ansi_16(8 + nums[idx] - 90)),
                38 if nums.get(idx + 1) == Some(&5) => {
                    if let Some(&color_ix) = nums.get(idx + 2) {
                        self.fg = Some(ansi_256(color_ix));
                    }
                    idx += 2;
                }
                38 if nums.get(idx + 1) == Some(&2) => {
                    if let (Some(&r), Some(&g), Some(&b)) =
                        (nums.get(idx + 2), nums.get(idx + 3), nums.get(idx + 4))
                    {
                        self.fg = Some(
                            ((r.min(255) as u32) << 16)
                                | ((g.min(255) as u32) << 8)
                                | (b.min(255) as u32),
                        );
                    }
                    idx += 4;
                }
                _ => {}
            }
            idx += 1;
        }
    }
}

pub(super) fn ansi_16(index: usize) -> u32 {
    match index {
        0 => 0x52525b,
        1 => 0xf87171,
        2 => 0x4ade80,
        3 => 0xfacc15,
        4 => 0x60a5fa,
        5 => 0xc084fc,
        6 => 0x22d3ee,
        7 => 0xe4e4e7,
        8 => 0x71717a,
        9 => 0xfca5a5,
        10 => 0x86efac,
        11 => 0xfde047,
        12 => 0x93c5fd,
        13 => 0xd8b4fe,
        14 => 0x67e8f9,
        _ => 0xfafafa,
    }
}

fn ansi_256(index: usize) -> u32 {
    if index < 16 {
        return ansi_16(index);
    }
    if index < 232 {
        let idx = index - 16;
        let r = idx / 36;
        let g = (idx % 36) / 6;
        let b = idx % 6;
        let step = |v: usize| if v == 0 { 0 } else { (v * 40 + 55) as u32 };
        return (step(r) << 16) | (step(g) << 8) | step(b);
    }
    let gray = ((index - 232).min(23) * 10 + 8) as u32;
    (gray << 16) | (gray << 8) | gray
}
