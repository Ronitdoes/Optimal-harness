use super::{Error, Result};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::Read;

pub(super) const READ_LINES_JSON_BYTES: usize = 64 * 1024;
pub(super) const READ_MAX_LINES: usize = 2000;
pub(super) const MIN_LINE_CHARS: usize = 64;
pub(super) const DEFAULT_MAX_LINE_CHARS: usize = 2000;
pub(super) const MAX_LINE_CHARS: usize = 65_536;

pub(super) fn strip_bom(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}

fn char_prefix_byte_len(text: &str, max_chars: usize) -> (usize, usize) {
    let mut iter = text.char_indices();
    for _ in 0..max_chars {
        if iter.next().is_none() {
            return (text.len(), 0);
        }
    }
    match iter.next() {
        Some((idx, _)) => (idx, text[idx..].chars().count()),
        None => (text.len(), 0),
    }
}

fn json_byte_prefix(remaining: &str, mut budget: usize) -> usize {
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
    remaining.floor_char_boundary(bytes)
}

fn clipped_overhead(remaining_chars: usize) -> usize {
    ",\"line_truncated\":true,\"remaining_chars\":".len() + decimal_digits(remaining_chars)
}

fn clipped_line_budget(line_number: usize, byte_offset: usize, remaining: &str) -> (usize, usize) {
    let base = json_line_entry_len(line_number, byte_offset, "");
    let total_chars = remaining.chars().count().max(1);
    let mut overhead = clipped_overhead(total_chars);
    for _ in 0..2 {
        let budget = READ_LINES_JSON_BYTES.saturating_sub(base + overhead);
        let end = json_byte_prefix(remaining, budget);
        let left = remaining[end..].chars().count();
        let next_overhead = clipped_overhead(left.max(1));
        if next_overhead == overhead {
            return (end, left);
        }
        if next_overhead < overhead {
            let tighter_budget = READ_LINES_JSON_BYTES.saturating_sub(base + next_overhead);
            let tighter_end = json_byte_prefix(remaining, tighter_budget);
            let tighter_left = remaining[tighter_end..].chars().count();
            if clipped_overhead(tighter_left.max(1)) <= next_overhead {
                return (tighter_end, tighter_left);
            }
        }
        overhead = next_overhead;
    }
    let budget = READ_LINES_JSON_BYTES.saturating_sub(base + overhead);
    let end = json_byte_prefix(remaining, budget);
    let left = remaining[end..].chars().count();
    (end, left)
}

#[derive(Clone, Copy)]
pub(super) struct ReadRequest {
    pub(super) start: usize,
    pub(super) count: usize,
    pub(super) offset: usize,
    pub(super) max_line_chars: usize,
}

struct PageSummary {
    revision: String,
    bom: bool,
    lines: Vec<Value>,
    next_line: Option<usize>,
    next_byte_offset: Option<usize>,
    truncation_reason: Option<&'static str>,
}

fn build_page_result(path: &str, req: ReadRequest, summary: PageSummary) -> Value {
    let reached_eof = summary.next_line.is_none();
    let mut result = json!({
        "path": path,
        "revision": summary.revision,
        "bom": summary.bom,
        "lines": summary.lines,
        "fully_read": req.start == 1 && req.offset == 0 && reached_eof,
        "reached_eof": reached_eof,
        "truncated": !reached_eof,
        "next_line": summary.next_line,
    });
    if let Some(reason) = summary.truncation_reason {
        result["truncation_reason"] = json!(reason);
    }
    if let Some(offset) = summary.next_byte_offset {
        result["next_byte_offset"] = json!(offset);
    }
    result
}

fn validate_page_params(start: usize, count: usize, max_line_chars: usize) -> Result<()> {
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
    if !(MIN_LINE_CHARS..=MAX_LINE_CHARS).contains(&max_line_chars) {
        return Err(Error::InvalidDetail(
            "max_line_chars must be an integer between 64 and 65536.",
        ));
    }
    Ok(())
}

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

pub(super) fn detect_non_utf8_hint(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0xFF, 0xFE, 0x00, 0x00]) {
        return "detected UTF-32LE BOM";
    }
    if bytes.starts_with(&[0x00, 0x00, 0xFE, 0xFF]) {
        return "detected UTF-32BE BOM";
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return "detected UTF-16LE BOM";
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return "detected UTF-16BE BOM";
    }
    if bytes.len() >= 4 && bytes.contains(&0) {
        let pairs = bytes.len() / 2;
        let even_nulls = bytes.iter().step_by(2).filter(|&&b| b == 0).count();
        let odd_nulls = bytes.iter().skip(1).step_by(2).filter(|&&b| b == 0).count();
        if odd_nulls * 2 >= pairs && even_nulls * 8 <= pairs {
            return "looks like UTF-16LE without BOM";
        }
        if even_nulls * 2 >= pairs && odd_nulls * 8 <= pairs {
            return "looks like UTF-16BE without BOM";
        }
        return "contains NUL bytes";
    }
    if bytes.contains(&0) {
        return "contains NUL bytes";
    }
    "invalid UTF-8 byte sequence"
}

pub(super) fn text(bytes: Vec<u8>) -> Result<String> {
    if bytes.contains(&0) {
        return Err(Error::NotUtf8(detect_non_utf8_hint(&bytes)));
    }
    String::from_utf8(bytes).map_err(|err| Error::NotUtf8(detect_non_utf8_hint(err.as_bytes())))
}

pub(super) fn read(
    path: &str,
    load: impl FnOnce() -> Result<(String, String)>,
    start: usize,
    count: usize,
    offset: usize,
    max_line_chars: usize,
) -> Result<Value> {
    validate_page_params(start, count, max_line_chars)?;
    let (source, revision) = load()?;
    let text = strip_bom(&source);
    let mut lines = Vec::new();
    let mut size = 0;
    let mut next_line = None;
    let mut next_byte_offset = None;
    let mut truncation_reason = None;
    for (index, line) in text.lines().enumerate().skip(start - 1) {
        let byte_offset = if index == start - 1 { offset } else { 0 };
        let remaining = line.get(byte_offset..).ok_or(Error::InvalidByteOffset)?;
        let entry = |text: &str, clipped_remaining_chars: Option<usize>| {
            let mut value = json!({ "number": index + 1, "text": text });
            if byte_offset > 0 {
                value["byte_offset"] = json!(byte_offset);
            }
            if let Some(left) = clipped_remaining_chars {
                value["line_truncated"] = json!(true);
                value["remaining_chars"] = json!(left);
            }
            value
        };
        if lines.len() == count {
            next_line = Some(index + 1);
            truncation_reason = Some("line_limit");
            break;
        }
        let (char_end, remaining_after_char_cap) = char_prefix_byte_len(remaining, max_line_chars);
        let candidate = &remaining[..char_end];
        if candidate.len() < READ_LINES_JSON_BYTES - size {
            let bytes = json_line_entry_len(index + 1, byte_offset, candidate);
            if size + bytes <= READ_LINES_JSON_BYTES {
                if remaining_after_char_cap > 0 {
                    lines.push(entry(candidate, Some(remaining_after_char_cap)));
                    next_line = Some(index + 1);
                    next_byte_offset = Some(byte_offset + char_end);
                    truncation_reason = Some("line_width");
                    break;
                }
                size += bytes;
                lines.push(entry(candidate, None));
                continue;
            }
        }
        next_line = Some(index + 1);
        truncation_reason = Some("byte_budget");
        if lines.is_empty() {
            let (end, left) = clipped_line_budget(index + 1, byte_offset, candidate);
            let actual_left = remaining[end..].chars().count();
            lines.push(entry(&remaining[..end], Some(actual_left)));
            next_byte_offset = Some(byte_offset + end);
            let _ = left;
            if end < char_end {
                truncation_reason = Some("byte_budget");
            } else {
                truncation_reason = Some("line_width");
            }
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
    Ok(build_page_result(
        path,
        ReadRequest {
            start,
            count,
            offset,
            max_line_chars,
        },
        PageSummary {
            revision,
            bom: text.len() != source.len(),
            lines,
            next_line,
            next_byte_offset,
            truncation_reason,
        },
    ))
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
                Err(error) if error.error_len().is_some() => {
                    return Err(Error::NotUtf8("invalid UTF-8 byte sequence"));
                }
                Err(_) if self.pending.len() >= 4 => {
                    return Err(Error::NotUtf8("invalid UTF-8 byte sequence"));
                }
                Err(_) => {}
            }
        }
        if data.is_empty() {
            return Ok(());
        }
        match std::str::from_utf8(data) {
            Ok(_) => Ok(()),
            Err(error) if error.error_len().is_some() => {
                Err(Error::NotUtf8("invalid UTF-8 byte sequence"))
            }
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
            Err(Error::NotUtf8("invalid UTF-8 byte sequence"))
        }
    }
}

struct StreamPage {
    start: usize,
    count: usize,
    offset: usize,
    max_line_chars: usize,
    lines: Vec<Value>,
    size: usize,
    next_line: Option<usize>,
    next_byte_offset: Option<usize>,
    truncation_reason: Option<&'static str>,
    page_done: bool,
    line_number: usize,
    line_buf: Vec<u8>,
    line_started: bool,
    line_open: bool,
}

impl StreamPage {
    fn new(start: usize, count: usize, offset: usize, max_line_chars: usize) -> Self {
        Self {
            start,
            count,
            offset,
            max_line_chars,
            lines: Vec::new(),
            size: 0,
            next_line: None,
            next_byte_offset: None,
            truncation_reason: None,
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
            self.truncation_reason = Some("line_limit");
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
            self.truncation_reason = Some("line_limit");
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
            let text = std::str::from_utf8(&self.line_buf[..end])
                .map_err(|_| Error::NotUtf8("invalid UTF-8 byte sequence"))?;
            let byte_offset = if self.line_number == self.start {
                self.offset
            } else {
                0
            };
            let remaining = text.get(byte_offset..).ok_or(Error::InvalidByteOffset)?;
            let (char_end, remaining_after_char_cap) =
                char_prefix_byte_len(remaining, self.max_line_chars);
            let candidate = &remaining[..char_end];
            let length = json_line_entry_len(self.line_number, byte_offset, candidate);
            if candidate.len() < READ_LINES_JSON_BYTES - self.size
                && self.size + length <= READ_LINES_JSON_BYTES
            {
                let mut entry = json!({ "number": self.line_number, "text": candidate });
                if byte_offset > 0 {
                    entry["byte_offset"] = json!(byte_offset);
                }
                if remaining_after_char_cap > 0 {
                    entry["line_truncated"] = json!(true);
                    entry["remaining_chars"] = json!(remaining_after_char_cap);
                    self.lines.push(entry);
                    self.next_line = Some(self.line_number);
                    self.next_byte_offset = Some(byte_offset + char_end);
                    self.truncation_reason = Some("line_width");
                    self.page_done = true;
                } else {
                    self.size += length;
                    self.lines.push(entry);
                }
            } else {
                self.next_line = Some(self.line_number);
                self.truncation_reason = Some("byte_budget");
                if self.lines.is_empty() {
                    let (cut, _) = clipped_line_budget(self.line_number, byte_offset, candidate);
                    let partial = &remaining[..cut];
                    let left = remaining[cut..].chars().count();
                    let mut entry = json!({
                        "number": self.line_number,
                        "text": partial,
                        "line_truncated": true,
                        "remaining_chars": left,
                    });
                    if byte_offset > 0 {
                        entry["byte_offset"] = json!(byte_offset);
                    }
                    self.lines.push(entry);
                    self.next_byte_offset = Some(byte_offset + cut);
                    self.truncation_reason = Some(if cut < char_end {
                        "byte_budget"
                    } else {
                        "line_width"
                    });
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
    req: ReadRequest,
    hasher: &mut Sha256,
) -> Result<Value> {
    let ReadRequest {
        start,
        count,
        offset,
        max_line_chars,
    } = req;
    validate_page_params(start, count, max_line_chars)?;
    let mut page = StreamPage::new(start, count, offset, max_line_chars);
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
            let sample = if !bom_buf.is_empty() {
                let mut combined = bom_buf.clone();
                combined.extend_from_slice(&chunk[..chunk.len().min(64)]);
                return Err(Error::NotUtf8(detect_non_utf8_hint(&combined)));
            } else {
                chunk
            };
            return Err(Error::NotUtf8(detect_non_utf8_hint(sample)));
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
    let revision = optimal_core::hex_lower(hasher.clone().finalize().as_slice());
    Ok(build_page_result(
        path,
        req,
        PageSummary {
            revision,
            bom,
            lines: page.lines,
            next_line: page.next_line,
            next_byte_offset: page.next_byte_offset,
            truncation_reason: page.truncation_reason,
        },
    ))
}
