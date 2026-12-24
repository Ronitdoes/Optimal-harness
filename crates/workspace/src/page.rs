use super::{Error, Result};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::Read;

pub(super) const READ_LINES_JSON_BYTES: usize = 64 * 1024;
pub(super) const READ_MAX_LINES: usize = 2000;
fn json_byte_len(byte: u8) -> usize {
    match byte {
        b'"' | b'\\' | b'\x08' | b'\x0c' | b'\n' | b'\r' | b'\t' => 2,
        0..=0x1f => 6,
        _ => 1,
    }
}

fn decimal_digits(mut value: usize) -> usize {
    let mut digits = 1usize;
    while value >= 10 {
        value /= 10;
        digits += 1;
    }
    digits
}

fn json_line_entry_len(number: usize, byte_offset: usize, text: &str) -> usize {
    let base = "{\"number\":,\"text\":\"\"}".len()
        + decimal_digits(number)
        + text.bytes().map(json_byte_len).sum::<usize>()
        + 1;
    if byte_offset > 0 {
        base + ",\"byte_offset\":".len() + decimal_digits(byte_offset)
    } else {
        base
    }
}

pub(super) fn text(bytes: Vec<u8>) -> Result<String> {
    let text = String::from_utf8(bytes).map_err(|_| Error::Text)?;
    if text.contains('\0') {
        return Err(Error::Text);
    }
    Ok(text)
}

pub(super) fn read(
    path: &str,
    load: impl FnOnce() -> Result<(String, String)>,
    start: usize,
    count: usize,
    offset: usize,
) -> Result<Value> {
    if start == 0 {
        return Err(Error::InvalidStartLine);
    }
    if count == 0 {
        return Err(Error::InvalidDetail("max_lines must be at least 1."));
    }
    if count > READ_MAX_LINES {
        return Err(Error::ReadLineLimit {
            limit: READ_MAX_LINES,
        });
    }
    let (source, revision) = load()?;
    let text = source.strip_prefix('\u{feff}').unwrap_or(&source);
    let mut lines = Vec::new();
    let mut size = 0;
    let mut next_line = None;
    let mut next_byte_offset = None;
    for (index, line) in text.lines().enumerate().skip(start - 1) {
        let byte_offset = if index == start - 1 { offset } else { 0 };
        let remaining = line.get(byte_offset..).ok_or(Error::InvalidByteOffset)?;
        let entry = |text: &str| {
            let mut value = json!({ "number": index + 1, "text": text });
            if byte_offset > 0 {
                value["byte_offset"] = json!(byte_offset);
            }
            value
        };
        if lines.len() == count {
            next_line = Some(index + 1);
            break;
        }
        if remaining.len() < READ_LINES_JSON_BYTES - size {
            let bytes = json_line_entry_len(index + 1, byte_offset, remaining);
            if size + bytes <= READ_LINES_JSON_BYTES {
                size += bytes;
                lines.push(entry(remaining));
                continue;
            }
        }
        next_line = Some(index + 1);
        if lines.is_empty() {
            let mut budget =
                READ_LINES_JSON_BYTES - json_line_entry_len(index + 1, byte_offset, "");
            let bytes = remaining
                .bytes()
                .take_while(|&byte| {
                    let cost = json_byte_len(byte);
                    if cost > budget {
                        return false;
                    }
                    budget -= cost;
                    true
                })
                .count();
            let end = remaining.floor_char_boundary(bytes);
            lines.push(entry(&remaining[..end]));
            next_byte_offset = Some(byte_offset + end);
        }
        break;
    }
    if lines.is_empty() {
        if start > 1 {
            return Err(Error::StartLineOutOfRange(start));
        }
        if offset > 0 {
            return Err(Error::InvalidByteOffset);
        }
    }
    let mut result = json!({
        "path": path,
        "revision": revision,
        "bom": text.len() != source.len(),
        "lines": lines,
        "fully_read": start == 1 && offset == 0 && next_line.is_none(),
        "truncated": next_line.is_some(),
        "next_line": next_line,
    });
    if let Some(line) = next_line {
        result["next"] = json!({
            "start_line": line,
            "byte_offset": next_byte_offset.unwrap_or(0),
        });
    }
    if let Some(offset) = next_byte_offset {
        result["next_byte_offset"] = json!(offset);
    }
    Ok(result)
}

#[derive(Default)]
struct Utf8Check {
    pending: Vec<u8>,
}

impl Utf8Check {
    fn feed(&mut self, mut data: &[u8]) -> Result<()> {
        while !self.pending.is_empty() && !data.is_empty() {
            let take = (4 - self.pending.len()).min(data.len());
            self.pending.extend_from_slice(&data[..take]);
            data = &data[take..];
            match std::str::from_utf8(&self.pending) {
                Ok(_) => self.pending.clear(),
                Err(error) if error.error_len().is_some() => return Err(Error::Text),
                Err(_) if self.pending.len() >= 4 => return Err(Error::Text),
                Err(_) => {}
            }
        }
        if data.is_empty() {
            return Ok(());
        }
        match std::str::from_utf8(data) {
            Ok(_) => Ok(()),
            Err(error) if error.error_len().is_some() => Err(Error::Text),
            Err(error) => {
                self.pending = data[error.valid_up_to()..].to_vec();
                Ok(())
            }
        }
    }

    fn finish(&self) -> Result<()> {
        if self.pending.is_empty() {
            Ok(())
        } else {
            Err(Error::Text)
        }
    }
}

struct StreamPage {
    start: usize,
    count: usize,
    offset: usize,
    lines: Vec<Value>,
    size: usize,
    next_line: Option<usize>,
    next_byte_offset: Option<usize>,
    page_done: bool,
    line_number: usize,
    line_buf: Vec<u8>,
    line_started: bool,
    line_open: bool,
}

impl StreamPage {
    fn new(start: usize, count: usize, offset: usize) -> Self {
        Self {
            start,
            count,
            offset,
            lines: Vec::new(),
            size: 0,
            next_line: None,
            next_byte_offset: None,
            page_done: false,
            line_number: 1,
            line_buf: Vec::new(),
            line_started: false,
            line_open: false,
        }
    }

    fn capture(&self) -> bool {
        !self.page_done && self.line_number >= self.start && self.lines.len() < self.count
    }

    fn begin_line(&mut self) {
        if self.page_done {
            return;
        }
        self.line_started = true;
        if self.lines.len() == self.count {
            self.next_line = Some(self.line_number);
            self.page_done = true;
        }
    }

    fn feed_segment(&mut self, segment: &[u8]) {
        if self.page_done {
            return;
        }
        if !self.line_started {
            self.begin_line();
        }
        if self.page_done {
            return;
        }
        self.line_open = true;
        if self.capture() {
            self.line_buf.extend_from_slice(segment);
        }
    }

    fn finish_line(&mut self, terminated: bool) -> Result<()> {
        if self.page_done {
            self.line_started = false;
            self.line_open = false;
            self.line_buf.clear();
            return Ok(());
        }
        if !self.line_started {
            self.begin_line();
        }
        if self.page_done {
            self.line_started = false;
            self.line_open = false;
            self.line_buf.clear();
            return Ok(());
        }
        if self.lines.len() == self.count {
            self.next_line = Some(self.line_number);
            self.page_done = true;
            self.line_started = false;
            self.line_open = false;
            self.line_buf.clear();
            return Ok(());
        }
        if self.line_number >= self.start {
            let mut end = self.line_buf.len();
            if terminated && end > 0 && self.line_buf[end - 1] == b'\r' {
                end -= 1;
            }
            let text = std::str::from_utf8(&self.line_buf[..end]).map_err(|_| Error::Text)?;
            let byte_offset = if self.line_number == self.start {
                self.offset
            } else {
                0
            };
            let remaining = text.get(byte_offset..).ok_or(Error::InvalidByteOffset)?;
            let length = json_line_entry_len(self.line_number, byte_offset, remaining);
            if remaining.len() < READ_LINES_JSON_BYTES - self.size
                && self.size + length <= READ_LINES_JSON_BYTES
            {
                self.size += length;
                let mut entry = json!({ "number": self.line_number, "text": remaining });
                if byte_offset > 0 {
                    entry["byte_offset"] = json!(byte_offset);
                }
                self.lines.push(entry);
            } else {
                self.next_line = Some(self.line_number);
                if self.lines.is_empty() {
                    let mut budget = READ_LINES_JSON_BYTES
                        - json_line_entry_len(self.line_number, byte_offset, "");
                    let bytes = remaining
                        .bytes()
                        .take_while(|&byte| {
                            let cost = json_byte_len(byte);
                            if cost > budget {
                                return false;
                            }
                            budget -= cost;
                            true
                        })
                        .count();
                    let cut = remaining.floor_char_boundary(bytes);
                    let partial = &remaining[..cut];
                    let mut entry = json!({ "number": self.line_number, "text": partial });
                    if byte_offset > 0 {
                        entry["byte_offset"] = json!(byte_offset);
                    }
                    self.lines.push(entry);
                    self.next_byte_offset = Some(byte_offset + cut);
                }
                self.page_done = true;
            }
        }
        self.line_buf.clear();
        self.line_started = false;
        self.line_open = false;
        Ok(())
    }

    fn feed_data(&mut self, mut data: &[u8]) -> Result<()> {
        while !data.is_empty() && !self.page_done {
            if let Some(pos) = memchr::memchr(b'\n', data) {
                self.feed_segment(&data[..pos]);
                if !self.page_done {
                    self.finish_line(true)?;
                    self.line_number = self.line_number.saturating_add(1);
                }
                data = &data[pos + 1..];
            } else {
                self.feed_segment(data);
                data = &[];
            }
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<()> {
        if !self.page_done && self.line_open {
            self.finish_line(false)?;
        }
        Ok(())
    }
}

pub(super) fn read_stream(
    path: &str,
    reader: &mut impl Read,
    size: u64,
    start: usize,
    count: usize,
    offset: usize,
    hasher: &mut Sha256,
) -> Result<Value> {
    if start == 0 {
        return Err(Error::InvalidStartLine);
    }
    if count == 0 {
        return Err(Error::InvalidDetail("max_lines must be at least 1."));
    }
    if count > READ_MAX_LINES {
        return Err(Error::ReadLineLimit {
            limit: READ_MAX_LINES,
        });
    }
    let mut page = StreamPage::new(start, count, offset);
    let mut utf8 = Utf8Check::default();
    let mut bom = false;
    let mut bom_buf = Vec::with_capacity(3);
    let mut bom_checked = false;
    let mut remaining = size;
    let mut buffer = [0u8; 64 * 1024];
    while remaining > 0 {
        let want = (remaining as usize).min(buffer.len());
        let read = reader.read(&mut buffer[..want])?;
        if read == 0 {
            return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof).into());
        }
        let chunk = &buffer[..read];
        remaining -= read as u64;
        hasher.update(chunk);
        if memchr::memchr(0, chunk).is_some() {
            return Err(Error::Text);
        }
        utf8.feed(chunk)?;
        if page.page_done {
            continue;
        }
        let mut data = chunk;
        if !bom_checked {
            let need = 3 - bom_buf.len();
            let take = need.min(data.len());
            bom_buf.extend_from_slice(&data[..take]);
            data = &data[take..];
            if bom_buf.len() == 3 {
                bom_checked = true;
                bom = bom_buf.as_slice() == [0xEF, 0xBB, 0xBF];
                if !bom {
                    page.feed_data(&bom_buf)?;
                }
                bom_buf.clear();
            }
        }
        if !data.is_empty() {
            page.feed_data(data)?;
        }
    }
    utf8.finish()?;
    if !bom_checked && !bom_buf.is_empty() {
        page.feed_data(&bom_buf)?;
    }
    page.finish()?;
    if page.lines.is_empty() {
        if start > 1 {
            return Err(Error::StartLineOutOfRange(start));
        }
        if offset > 0 {
            return Err(Error::InvalidByteOffset);
        }
    }
    let revision = format!("{:x}", hasher.clone().finalize());
    let mut result = json!({
        "path": path,
        "revision": revision,
        "bom": bom,
        "lines": page.lines,
        "fully_read": start == 1 && offset == 0 && page.next_line.is_none(),
        "truncated": page.next_line.is_some(),
        "next_line": page.next_line,
    });
    if let Some(line) = page.next_line {
        result["next"] = json!({
            "start_line": line,
            "byte_offset": page.next_byte_offset.unwrap_or(0),
        });
    }
    if let Some(offset) = page.next_byte_offset {
        result["next_byte_offset"] = json!(offset);
    }
    Ok(result)
}
