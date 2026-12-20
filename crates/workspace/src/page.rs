use super::{Error, Result};
use serde_json::{Value, json};

// Budget the serialized line entries, including JSON escaping and separators.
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
    // Matches `serde_json::to_string(&json!({"number": number, "text": text, ...})).len() + 1`
    // compact JSON format (`{"number":1,"text":"..."}` plus optional `,"byte_offset":N`).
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
        return Err(Error::Invalid);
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
    if let Some(offset) = next_byte_offset {
        result["next_byte_offset"] = json!(offset);
    }
    Ok(result)
}
