use super::theme::*;
use gpui_kit::component::{Sizable, button::ButtonVariants};
use gpui_kit::{
    App, Bounds, ClipboardItem, Context, Div, FocusHandle, Focusable, FontWeight, HighlightStyle,
    IntoElement, KeyDownEvent, Pixels, Render, ScrollDelta, ScrollEvent, SharedString, StyledText,
    UniformListScrollHandle, Window,
    base::{Scrollbar, ScrollbarMode},
    canvas, div,
    prelude::*,
    px, rgb, rgba, uniform_list,
};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::mpsc,
};

const MAX_SCROLLBACK: usize = 2000;
const FONT_SIZE_PX: f32 = 13.0;
const LINE_HEIGHT_PX: f32 = 19.0;
const DEFAULT_COLS: u16 = 100;
const DEFAULT_ROWS: u16 = 14;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(super) enum ShellKind {
    #[default]
    Default,
    #[cfg(windows)]
    Cmd,
}

impl ShellKind {
    fn label(self) -> &'static str {
        match self {
            Self::Default => {
                #[cfg(windows)]
                {
                    "PowerShell"
                }
                #[cfg(not(windows))]
                {
                    "Shell"
                }
            }
            #[cfg(windows)]
            Self::Cmd => "cmd",
        }
    }
}

trait PtyHandle: Send {
    fn write_input(&mut self, data: &[u8]) -> std::io::Result<()>;
    fn resize(&mut self, cols: u16, rows: u16) -> std::io::Result<()>;
}

enum PtyEvent {
    Output(Vec<u8>),
    Closed(Option<String>),
}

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
    scrollback: VecDeque<Vec<TerminalCell>>,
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

fn ansi_16(index: usize) -> u32 {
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

pub(crate) fn encode_key(event: &KeyDownEvent) -> Option<Vec<u8>> {
    let mods = event.keystroke.modifiers;
    let ctrl = mods.control;
    let key = event.keystroke.key.as_str();

    // Let Ctrl+` bubble up so the app-wide terminal toggle shortcut handles it.
    if ctrl && matches!(key, "`" | "quoteleft") && !mods.shift && !mods.alt && !mods.platform {
        return None;
    }

    if ctrl && !mods.alt && !mods.platform && key.len() == 1 {
        let ch = key.as_bytes()[0].to_ascii_lowercase();
        if ch.is_ascii_lowercase() {
            return Some(vec![ch - b'a' + 1]);
        }
    }

    match key {
        "enter" => return Some(b"\r".to_vec()),
        "backspace" => return Some(vec![0x7f]),
        "tab" => return Some(b"\t".to_vec()),
        "escape" => return Some(vec![0x1b]),
        "up" => return Some(b"\x1b[A".to_vec()),
        "down" => return Some(b"\x1b[B".to_vec()),
        "right" => return Some(b"\x1b[C".to_vec()),
        "left" => return Some(b"\x1b[D".to_vec()),
        "home" => return Some(b"\x1b[H".to_vec()),
        "end" => return Some(b"\x1b[F".to_vec()),
        "pageup" => return Some(b"\x1b[5~".to_vec()),
        "pagedown" => return Some(b"\x1b[6~".to_vec()),
        "delete" => return Some(b"\x1b[3~".to_vec()),
        _ => {}
    }

    if !ctrl
        && !mods.platform
        && let Some(text) = event.keystroke.key_char.as_deref()
        && !text.is_empty()
    {
        return Some(text.as_bytes().to_vec());
    }
    None
}

#[cfg(windows)]
mod pty_windows {
    use super::{PtyEvent, PtyHandle, ShellKind};
    use std::{
        ffi::c_void,
        fs::File,
        io::{self, Read, Write},
        os::windows::ffi::OsStrExt,
        os::windows::io::FromRawHandle,
        path::Path,
        ptr,
        sync::mpsc,
        thread,
    };
    use windows_sys::Win32::{
        Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE},
        System::{
            Console::{COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON, ResizePseudoConsole},
            Pipes::CreatePipe,
            Threading::{
                CreateProcessW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
                InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_INFORMATION, STARTF_USESTDHANDLES,
                STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute,
            },
        },
    };

    struct RawHandleGuard(HANDLE);

    impl RawHandleGuard {
        fn new(handle: HANDLE) -> Option<Self> {
            (handle != INVALID_HANDLE_VALUE && !handle.is_null()).then_some(Self(handle))
        }
        fn into_raw(self) -> HANDLE {
            let h = self.0;
            std::mem::forget(self);
            h
        }
    }

    impl Drop for RawHandleGuard {
        fn drop(&mut self) {
            if self.0 != INVALID_HANDLE_VALUE && !self.0.is_null() {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    pub(super) struct WinConPty {
        hpcon: HPCON,
        writer: Option<File>,
        process_handle: HANDLE,
        thread_handle: HANDLE,
    }

    unsafe impl Send for WinConPty {}

    impl WinConPty {
        pub(super) fn spawn(
            cwd: &Path,
            shell: ShellKind,
            cols: u16,
            rows: u16,
            events: mpsc::Sender<PtyEvent>,
        ) -> io::Result<Self> {
            let mut in_read: HANDLE = ptr::null_mut();
            let mut in_write: HANDLE = ptr::null_mut();
            let mut out_read: HANDLE = ptr::null_mut();
            let mut out_write: HANDLE = ptr::null_mut();

            if unsafe { CreatePipe(&mut in_read, &mut in_write, ptr::null(), 0) } == 0 {
                return Err(io::Error::last_os_error());
            }
            let in_read = RawHandleGuard::new(in_read).ok_or_else(io::Error::last_os_error)?;
            let in_write = RawHandleGuard::new(in_write).ok_or_else(io::Error::last_os_error)?;

            if unsafe { CreatePipe(&mut out_read, &mut out_write, ptr::null(), 0) } == 0 {
                return Err(io::Error::last_os_error());
            }
            let out_read = RawHandleGuard::new(out_read).ok_or_else(io::Error::last_os_error)?;
            let out_write = RawHandleGuard::new(out_write).ok_or_else(io::Error::last_os_error)?;

            let size = COORD {
                X: cols.max(1) as i16,
                Y: rows.max(1) as i16,
            };
            let mut hpcon: HPCON = 0;
            let hr = unsafe { CreatePseudoConsole(size, in_read.0, out_write.0, 0, &mut hpcon) };
            if hr != 0 {
                return Err(io::Error::from_raw_os_error(hr));
            }

            let cmd_line = match shell {
                ShellKind::Default => "powershell.exe -NoLogo",
                ShellKind::Cmd => "cmd.exe",
            };
            let mut cmd_wide: Vec<u16> = cmd_line.encode_utf16().chain(Some(0)).collect();
            let cwd_wide: Option<Vec<u16>> = cwd
                .is_dir()
                .then(|| cwd.as_os_str().encode_wide().chain(Some(0)).collect());

            let mut attr_size: usize = 0;
            unsafe {
                InitializeProcThreadAttributeList(ptr::null_mut(), 1, 0, &mut attr_size);
            }
            let mut attr_buf = vec![0u8; attr_size.max(64)];
            let attr_list = attr_buf.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST;
            if unsafe { InitializeProcThreadAttributeList(attr_list, 1, 0, &mut attr_size) } == 0 {
                let err = io::Error::last_os_error();
                unsafe {
                    ClosePseudoConsole(hpcon);
                }
                return Err(err);
            }

            if unsafe {
                UpdateProcThreadAttribute(
                    attr_list,
                    0,
                    PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                    hpcon as *const c_void,
                    std::mem::size_of::<HPCON>(),
                    ptr::null_mut(),
                    ptr::null(),
                )
            } == 0
            {
                let err = io::Error::last_os_error();
                unsafe {
                    DeleteProcThreadAttributeList(attr_list);
                    ClosePseudoConsole(hpcon);
                }
                return Err(err);
            }

            let mut si: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
            si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
            si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            si.lpAttributeList = attr_list;
            let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };

            let ok = unsafe {
                CreateProcessW(
                    ptr::null(),
                    cmd_wide.as_mut_ptr(),
                    ptr::null(),
                    ptr::null(),
                    0,
                    EXTENDED_STARTUPINFO_PRESENT,
                    ptr::null(),
                    cwd_wide.as_ref().map_or(ptr::null(), |v| v.as_ptr()),
                    &si.StartupInfo,
                    &mut pi,
                )
            };
            unsafe {
                DeleteProcThreadAttributeList(attr_list);
            }
            if ok == 0 {
                let err = io::Error::last_os_error();
                unsafe {
                    ClosePseudoConsole(hpcon);
                }
                return Err(err);
            }

            // Close ConPTY's pipe ends held by parent so EOF flows cleanly on child exit.
            drop(in_read);
            drop(out_write);

            let writer = unsafe { File::from_raw_handle(in_write.into_raw() as *mut c_void) };
            let mut reader = unsafe { File::from_raw_handle(out_read.into_raw() as *mut c_void) };

            thread::Builder::new()
                .name("optimal-conpty-reader".into())
                .spawn(move || {
                    let mut buf = [0u8; 4096];
                    loop {
                        match reader.read(&mut buf) {
                            Ok(0) => {
                                let _ = events.send(PtyEvent::Closed(None));
                                break;
                            }
                            Ok(n) => {
                                if events.send(PtyEvent::Output(buf[..n].to_vec())).is_err() {
                                    break;
                                }
                            }
                            Err(err) => {
                                let _ = events.send(PtyEvent::Closed(Some(err.to_string())));
                                break;
                            }
                        }
                    }
                })
                .map_err(io::Error::other)?;

            Ok(Self {
                hpcon,
                writer: Some(writer),
                process_handle: pi.hProcess,
                thread_handle: pi.hThread,
            })
        }
    }

    impl PtyHandle for WinConPty {
        fn write_input(&mut self, data: &[u8]) -> io::Result<()> {
            if let Some(writer) = &mut self.writer {
                writer.write_all(data)?;
                writer.flush()?;
            }
            Ok(())
        }

        fn resize(&mut self, cols: u16, rows: u16) -> io::Result<()> {
            let size = COORD {
                X: cols.max(1) as i16,
                Y: rows.max(1) as i16,
            };
            let hr = unsafe { ResizePseudoConsole(self.hpcon, size) };
            if hr != 0 {
                return Err(io::Error::from_raw_os_error(hr));
            }
            Ok(())
        }
    }

    impl Drop for WinConPty {
        fn drop(&mut self) {
            self.writer.take();
            unsafe {
                if !self.process_handle.is_null() && self.process_handle != INVALID_HANDLE_VALUE {
                    TerminateProcess(self.process_handle, 0);
                    CloseHandle(self.process_handle);
                }
                if !self.thread_handle.is_null() && self.thread_handle != INVALID_HANDLE_VALUE {
                    CloseHandle(self.thread_handle);
                }
                if self.hpcon != 0 {
                    ClosePseudoConsole(self.hpcon);
                }
            }
        }
    }
}

#[cfg(unix)]
mod pty_unix {
    use super::{PtyEvent, PtyHandle, ShellKind};
    use std::{
        fs::File,
        io::{self, Read, Write},
        os::unix::io::{FromRawFd, RawFd},
        os::unix::process::CommandExt,
        path::Path,
        process::{Child, Command, Stdio},
        sync::mpsc,
        thread,
    };

    pub(super) struct UnixPty {
        master_fd: RawFd,
        writer: Option<File>,
        child: Child,
    }

    impl UnixPty {
        pub(super) fn spawn(
            cwd: &Path,
            _shell: ShellKind,
            cols: u16,
            rows: u16,
            events: mpsc::Sender<PtyEvent>,
        ) -> io::Result<Self> {
            let mut master_fd: RawFd = -1;
            let mut slave_fd: RawFd = -1;
            let ws = libc::winsize {
                ws_row: rows.max(1),
                ws_col: cols.max(1),
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            let res = unsafe {
                libc::openpty(
                    &mut master_fd,
                    &mut slave_fd,
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    &ws,
                )
            };
            if res != 0 {
                return Err(io::Error::last_os_error());
            }

            let shell_path = std::env::var("SHELL").unwrap_or_else(|_| {
                if Path::new("/bin/zsh").exists() {
                    "/bin/zsh".into()
                } else {
                    "/bin/sh".into()
                }
            });
            let mut cmd = Command::new(shell_path);
            if cwd.is_dir() {
                cmd.current_dir(cwd);
            }
            cmd.stdin(unsafe { Stdio::from_raw_fd(libc::dup(slave_fd)) });
            cmd.stdout(unsafe { Stdio::from_raw_fd(libc::dup(slave_fd)) });
            cmd.stderr(unsafe { Stdio::from_raw_fd(slave_fd) });
            unsafe {
                cmd.pre_exec(move || {
                    libc::setsid();
                    libc::ioctl(0, libc::TIOCSCTTY as _, 0);
                    Ok(())
                });
            }
            let child = cmd.spawn()?;
            let writer = unsafe { File::from_raw_fd(master_fd) };
            let read_fd = unsafe { libc::dup(master_fd) };
            let mut reader = unsafe { File::from_raw_fd(read_fd) };

            thread::Builder::new()
                .name("optimal-pty-reader".into())
                .spawn(move || {
                    let mut buf = [0u8; 4096];
                    loop {
                        match reader.read(&mut buf) {
                            Ok(0) => {
                                let _ = events.send(PtyEvent::Closed(None));
                                break;
                            }
                            Ok(n) => {
                                if events.send(PtyEvent::Output(buf[..n].to_vec())).is_err() {
                                    break;
                                }
                            }
                            Err(err) => {
                                let _ = events.send(PtyEvent::Closed(Some(err.to_string())));
                                break;
                            }
                        }
                    }
                })
                .map_err(io::Error::other)?;

            Ok(Self {
                master_fd,
                writer: Some(writer),
                child,
            })
        }
    }

    impl PtyHandle for UnixPty {
        fn write_input(&mut self, data: &[u8]) -> io::Result<()> {
            if let Some(writer) = &mut self.writer {
                writer.write_all(data)?;
                writer.flush()?;
            }
            Ok(())
        }

        fn resize(&mut self, cols: u16, rows: u16) -> io::Result<()> {
            let ws = libc::winsize {
                ws_row: rows.max(1),
                ws_col: cols.max(1),
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            if unsafe { libc::ioctl(self.master_fd, libc::TIOCSWINSZ as _, &ws) } != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
    }

    impl Drop for UnixPty {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
            self.writer.take();
        }
    }
}

fn spawn_pty(
    cwd: &Path,
    shell: ShellKind,
    cols: u16,
    rows: u16,
    events: mpsc::Sender<PtyEvent>,
) -> std::io::Result<Box<dyn PtyHandle>> {
    #[cfg(windows)]
    {
        Ok(Box::new(pty_windows::WinConPty::spawn(
            cwd, shell, cols, rows, events,
        )?))
    }
    #[cfg(unix)]
    {
        Ok(Box::new(pty_unix::UnixPty::spawn(
            cwd, shell, cols, rows, events,
        )?))
    }
}

fn clean_cwd(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let raw = path.to_string_lossy();
        if let Some(stripped) = raw.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{stripped}"));
        }
        if let Some(stripped) = raw.strip_prefix(r"\\?\") {
            return PathBuf::from(stripped);
        }
    }
    path.to_path_buf()
}

pub(super) struct CloseTerminal;

impl gpui_kit::EventEmitter<CloseTerminal> for TerminalPane {}

pub(super) struct TerminalPane {
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    screen: TerminalScreen,
    pty: Option<Box<dyn PtyHandle>>,
    cwd: PathBuf,
    shell: ShellKind,
    exited: Option<String>,
    auto_follow: bool,
    cell_width: Pixels,
    last_bounds: Option<Bounds<Pixels>>,
    generation: u64,
}

impl Focusable for TerminalPane {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TerminalPane {
    pub(super) fn new(cwd: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut pane = Self {
            focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            screen: TerminalScreen::new(DEFAULT_COLS as usize, DEFAULT_ROWS as usize),
            pty: None,
            cwd: clean_cwd(&cwd),
            shell: ShellKind::Default,
            exited: None,
            auto_follow: true,
            cell_width: px(7.8),
            last_bounds: None,
            generation: 0,
        };
        let _ = window;
        pane.restart(cx);
        pane
    }

    pub(super) fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
    }

    pub(super) fn sync_workspace(&mut self, workspace: &Path) {
        if !workspace.as_os_str().is_empty() {
            self.cwd = clean_cwd(workspace);
        }
    }

    pub(super) fn restart(&mut self, cx: &mut Context<Self>) {
        self.generation = self.generation.wrapping_add(1);
        let gen_id = self.generation;
        self.pty = None;
        self.exited = None;
        self.auto_follow = true;
        self.screen = TerminalScreen::new(self.screen.cols(), self.screen.rows());

        let (tx, rx) = mpsc::channel();
        let cols = self.screen.cols().min(u16::MAX as usize) as u16;
        let rows = self.screen.rows().min(u16::MAX as usize) as u16;
        match spawn_pty(&self.cwd, self.shell, cols, rows, tx) {
            Ok(pty) => {
                self.pty = Some(pty);
                let entity = cx.entity().downgrade();
                cx.spawn(async move |_, cx| {
                    let mut rx_opt = Some(rx);
                    while let Some(rx) = rx_opt.take() {
                        let Some((events, returned_rx)) = cx
                            .background_executor()
                            .spawn(async move {
                                let first = rx.recv().ok()?;
                                let mut items = vec![first];
                                while let Ok(next) = rx.try_recv() {
                                    items.push(next);
                                    if items.len() >= 64 {
                                        break;
                                    }
                                }
                                Some((items, rx))
                            })
                            .await
                        else {
                            break;
                        };
                        let mut alive = true;
                        let _ = entity.update(cx, |this, cx| {
                            if this.generation != gen_id {
                                alive = false;
                                return;
                            }
                            for event in events {
                                match event {
                                    PtyEvent::Output(bytes) => this.screen.feed(&bytes),
                                    PtyEvent::Closed(reason) => {
                                        this.pty = None;
                                        this.exited =
                                            Some(reason.unwrap_or_else(|| "Exited".into()));
                                        alive = false;
                                    }
                                }
                            }
                            if this.auto_follow {
                                this.scroll.scroll_to_item(
                                    this.screen.total_lines().saturating_sub(1),
                                    gpui_kit::ScrollStrategy::Bottom,
                                );
                            }
                            cx.notify();
                        });
                        if !alive {
                            break;
                        }
                        rx_opt = Some(returned_rx);
                    }
                })
                .detach();
            }
            Err(err) => {
                self.exited = Some(format!("Failed to start {}: {err}", self.shell.label()));
            }
        }
        cx.notify();
    }

    fn clear_buffer(&mut self, cx: &mut Context<Self>) {
        self.screen.clear();
        self.auto_follow = true;
        cx.notify();
    }

    fn send_bytes(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        if let Some(pty) = &mut self.pty
            && pty.write_input(bytes).is_ok()
        {
            self.auto_follow = true;
            self.scroll.scroll_to_item(
                self.screen.total_lines().saturating_sub(1),
                gpui_kit::ScrollStrategy::Bottom,
            );
            cx.notify();
        }
    }

    fn sync_size(&mut self, bounds: Bounds<Pixels>, window: &Window) {
        let mut mono = window.text_style().font();
        mono.family = "Consolas".into();
        let font_id = window.text_system().resolve_font(&mono);
        if let Ok(adv) = window
            .text_system()
            .advance(font_id, px(FONT_SIZE_PX), 'M')
        {
            let w = f32::from(adv.width);
            if w > 3.0 && (w - f32::from(self.cell_width)).abs() > 0.1 {
                self.cell_width = adv.width;
            }
        }
        let avail_w = (f32::from(bounds.size.width) - 24.0).max(160.0);
        let avail_h = (f32::from(bounds.size.height) - 12.0).max(LINE_HEIGHT_PX);
        let cols = (avail_w / f32::from(self.cell_width).max(6.0)).floor() as u16;
        let rows = (avail_h / LINE_HEIGHT_PX).floor() as u16;
        let cols = cols.clamp(20, 400);
        let rows = rows.clamp(4, 160);
        if cols as usize != self.screen.cols() || rows as usize != self.screen.rows() {
            self.screen.resize(cols as usize, rows as usize);
            if let Some(pty) = &mut self.pty {
                let _ = pty.resize(cols, rows);
            }
        }
        self.last_bounds = Some(bounds);
    }

    fn render_line(
        cells: &[TerminalCell],
        cursor_col: Option<usize>,
        focused: bool,
    ) -> Div {
        let trimmed_end = cells
            .iter()
            .rposition(|c| c.ch != ' ' || c.fg.is_some())
            .map_or(0, |i| i + 1);
        let visible_len = trimmed_end.max(cursor_col.map_or(0, |c| c + 1)).min(cells.len());

        let mut text = String::with_capacity(visible_len.max(1));
        let mut runs: Vec<(std::ops::Range<usize>, HighlightStyle)> = Vec::new();
        for (col_ix, cell) in cells.iter().take(visible_len).enumerate() {
            let start = text.len();
            text.push(cell.ch);
            let end = text.len();
            let is_cursor = focused && cursor_col == Some(col_ix);
            if cell.fg.is_some() || cell.bold || cell.dim || is_cursor {
                let color = if is_cursor {
                    Some(rgb(PANEL).into())
                } else {
                    cell.fg.map(|hex| rgb(hex).into())
                };
                let style = HighlightStyle {
                    color,
                    background_color: is_cursor.then(|| rgb(ACCENT).into()),
                    font_weight: cell.bold.then_some(FontWeight::BOLD),
                    ..Default::default()
                };
                if let Some((prev_range, prev_style)) = runs.last_mut()
                    && prev_range.end == start
                    && *prev_style == style
                {
                    prev_range.end = end;
                } else {
                    runs.push((start..end, style));
                }
            }
        }
        if text.is_empty() {
            text.push(' ');
        }

        div()
            .h(px(LINE_HEIGHT_PX))
            .w_full()
            .whitespace_nowrap()
            .font_family("Consolas")
            .text_size(px(FONT_SIZE_PX))
            .line_height(px(LINE_HEIGHT_PX))
            .text_color(rgb(TEXT))
            .child(StyledText::new(SharedString::from(text)).with_highlights(runs))
    }
}

impl Render for TerminalPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus.is_focused(window);
        let total = self.screen.total_lines();
        let scrollback_len = self.screen.scrollback.len();
        let (cursor_row, cursor_col) = self.screen.cursor();

        let lines: Vec<(Vec<TerminalCell>, Option<usize>)> = (0..total)
            .map(|idx| {
                let cells = self
                    .screen
                    .line_at(idx)
                    .map(<[TerminalCell]>::to_vec)
                    .unwrap_or_default();
                let cursor = (idx >= scrollback_len && idx - scrollback_len == cursor_row)
                    .then_some(cursor_col);
                (cells, cursor)
            })
            .collect();

        let list = uniform_list(
            "terminal-lines",
            lines.len().max(1),
            move |range, _, _| {
                if lines.is_empty() {
                    return vec![div().h(px(LINE_HEIGHT_PX))];
                }
                range
                    .map(|idx| {
                        let (cells, cursor) = &lines[idx];
                        Self::render_line(cells, *cursor, focused)
                    })
                    .collect()
            },
        )
        .track_scroll(&self.scroll)
        .size_full();

        let cwd_label = self
            .cwd
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| self.cwd.to_string_lossy().into_owned());
        let subtitle = cwd_label;

        let pane_entity = cx.entity().downgrade();

        div()
            .id("terminal-pane")
            .track_focus(&self.focus)
            .size_full()
            .rounded(px(SURFACE_RADIUS))
            .bg(rgb(WORKSPACE))
            .overflow_hidden()
            .flex()
            .flex_col()
            .on_mouse_down(
                gpui_kit::MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.focus(window, cx);
                }),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                let mods = event.keystroke.modifiers;
                if mods.control && event.keystroke.key == "v" {
                    cx.stop_propagation();
                    if let Some(item) = cx.read_from_clipboard()
                        && let Some(text) = item.text()
                    {
                        this.send_bytes(text.as_bytes(), cx);
                    }
                    return;
                }
                if mods.control && mods.shift && event.keystroke.key == "c" {
                    cx.stop_propagation();
                    let all: String = (0..this.screen.total_lines())
                        .filter_map(|idx| this.screen.line_at(idx))
                        .map(|cells| {
                            cells
                                .iter()
                                .map(|c| c.ch)
                                .collect::<String>()
                                .trim_end()
                                .to_owned()
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    cx.write_to_clipboard(ClipboardItem::new_string(all));
                    return;
                }
                if let Some(bytes) = encode_key(event) {
                    cx.stop_propagation();
                    this.send_bytes(&bytes, cx);
                }
            }))
            .child(
                div()
                    .h(px(34.))
                    .flex_none()
                    .px_3()
                    .rounded_t(px(SURFACE_RADIUS))
                    .border_b_1()
                    .border_color(rgba(LINE))
                    .bg(rgba(PANEL))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(icon(TERMINAL, 14.).text_color(rgb(ACCENT)))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(TEXT))
                                    .child(self.shell.label()),
                            )
                            .child(muted(subtitle).truncate())
                            .when_some(self.exited.as_ref(), |bar, reason| {
                                bar.child(
                                    div()
                                        .px_2()
                                        .py(px(1.))
                                        .rounded(px(4.))
                                        .bg(rgba(WARNING_SURFACE))
                                        .text_size(px(11.))
                                        .text_color(rgb(GOLD))
                                        .child(reason.clone()),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .flex_none()
                            .child({
                                #[cfg(windows)]
                                {
                                    let next_shell = match self.shell {
                                        ShellKind::Default => ShellKind::Cmd,
                                        ShellKind::Cmd => ShellKind::Default,
                                    };
                                    button("terminal-shell-switch", next_shell.label())
                                        .ghost()
                                        .small()
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.shell = next_shell;
                                            this.restart(cx);
                                            this.focus(window, cx);
                                        }))
                                        .into_any_element()
                                }
                                #[cfg(not(windows))]
                                {
                                    div().into_any_element()
                                }
                            })
                            .child(
                                button("terminal-clear", "Clear")
                                    .ghost()
                                    .small()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.clear_buffer(cx);
                                        this.focus(window, cx);
                                    })),
                            )
                            .child(
                                icon_button("terminal-restart", REFRESH, "Restart terminal")
                                    .small()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.restart(cx);
                                        this.focus(window, cx);
                                    })),
                            )
                            .child(
                                icon_button("terminal-close", CLOSE, "Close terminal")
                                    .small()
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(CloseTerminal);
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .px_3()
                    .py_2()
                    .on_scroll(cx.listener(|this, event: &ScrollEvent, _, _| {
                        let y = match event.delta {
                            ScrollDelta::Lines(p) => p.y,
                            ScrollDelta::Pixels(p) => f32::from(p.y),
                        };
                        if y > 0.0 {
                            this.auto_follow = false;
                        }
                    }))
                    .child(list)
                    .child(
                        canvas(
                            move |bounds, window, app| {
                                let _ = pane_entity.update(app, |this, _| {
                                    if this.last_bounds != Some(bounds) {
                                        this.sync_size(bounds, window);
                                    }
                                });
                            },
                            |_, (), _, _| {},
                        )
                        .size_full()
                        .absolute()
                        .inset_0(),
                    )
                    .child(
                        Scrollbar::new(&self.scroll)
                            .id("terminal-scrollbar")
                            .mode(ScrollbarMode::Always),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_parses_ansi_sgr_colors_cursor_and_osc_title() {
        let mut screen = TerminalScreen::new(40, 6);
        screen.feed(b"\x1b]0;Workspace Shell\x07");
        assert_eq!(screen.title(), "Workspace Shell");

        screen.feed(b"\x1b[32mhello\x1b[0m world\r\nline2\x08!");
        let row0 = screen.line_at(0).unwrap();
        let row1 = screen.line_at(1).unwrap();
        assert_eq!(row0[0].ch, 'h');
        assert_eq!(row0[0].fg, Some(ansi_16(2)));
        assert_eq!(row0[6].ch, 'w');
        assert_eq!(row0[6].fg, None);
        assert_eq!(
            row1.iter().take(5).map(|c| c.ch).collect::<String>(),
            "line!"
        );
    }

    #[test]
    fn screen_supports_erase_and_scrollback_cap() {
        let mut screen = TerminalScreen::new(20, 2);
        for i in 0..(MAX_SCROLLBACK + 10) {
            screen.feed(format!("line {i}\r\n").as_bytes());
        }
        assert_eq!(screen.scrollback.len(), MAX_SCROLLBACK);
        screen.feed(b"\x1b[2J\x1b[Hfresh");
        let last = screen.line_at(screen.total_lines() - 2).unwrap();
        assert_eq!(
            last.iter().take(5).map(|c| c.ch).collect::<String>(),
            "fresh"
        );
    }

    #[test]
    fn encodes_terminal_control_keys_and_passes_toggle_shortcut() {
        let key_evt = |key: &str, control: bool, key_char: Option<&str>| KeyDownEvent {
            keystroke: gpui_kit::Keystroke {
                modifiers: gpui_kit::Modifiers {
                    control,
                    ..Default::default()
                },
                key: key.into(),
                key_char: key_char.map(Into::into),
            },
            is_held: false,
            prefer_character_input: false,
        };
        assert_eq!(encode_key(&key_evt("enter", false, None)), Some(b"\r".to_vec()));
        assert_eq!(encode_key(&key_evt("up", false, None)), Some(b"\x1b[A".to_vec()));
        assert_eq!(encode_key(&key_evt("c", true, None)), Some(vec![0x03]));
        assert_eq!(encode_key(&key_evt("a", false, Some("a"))), Some(b"a".to_vec()));
        assert_eq!(encode_key(&key_evt("`", true, None)), None);
    }

    #[cfg(windows)]
    #[test]
    fn conpty_spawns_and_echoes_command_output() {
        let (tx, rx) = mpsc::channel();
        let cwd = std::env::current_dir().unwrap();
        let mut pty = spawn_pty(&cwd, ShellKind::Cmd, 80, 12, tx).expect("spawn ConPTY");
        pty.resize(90, 15).expect("resize ConPTY");
        pty.write_input(b"echo conpty_smoke_ok\r\nexit\r\n")
            .expect("write ConPTY stdin");
        let mut collected = String::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if let Ok(event) = rx.recv_timeout(std::time::Duration::from_millis(200)) {
                match event {
                    PtyEvent::Output(bytes) => {
                        collected.push_str(&String::from_utf8_lossy(&bytes));
                        if collected.contains("conpty_smoke_ok") {
                            break;
                        }
                    }
                    PtyEvent::Closed(_) => break,
                }
            }
        }
        assert!(
            collected.contains("conpty_smoke_ok"),
            "missing ConPTY echo in: {collected:?}"
        );
    }
}
