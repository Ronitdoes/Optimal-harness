use optimal_core::model::ModelError;

pub(super) const MAX_STREAM_BYTES: usize = 32 * 1024 * 1024;

pub(super) struct StreamBudget(usize);

impl Default for StreamBudget {
    fn default() -> Self {
        Self(MAX_STREAM_BYTES)
    }
}

impl StreamBudget {
    pub(super) fn consume(&mut self, bytes: usize) -> Result<(), ModelError> {
        self.0 = self.0.checked_sub(bytes).ok_or(ModelError::Protocol(
            "provider response exceeds the 32 MiB stream limit",
        ))?;
        Ok(())
    }
}
use std::{mem, str};

const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;

#[derive(Default)]
pub(crate) struct Decoder {
    line: Vec<u8>,
    data: String,
    has_data: bool,
    skip_lf: bool,
    saw_line: bool,
}

impl Decoder {
    pub(crate) fn push(
        &mut self,
        mut bytes: &[u8],
        mut on_frame: impl FnMut(&str) -> Result<(), ModelError>,
    ) -> Result<(), ModelError> {
        while !bytes.is_empty() {
            if mem::take(&mut self.skip_lf) && bytes[0] == b'\n' {
                bytes = &bytes[1..];
                continue;
            }
            let end = memchr::memchr2(b'\r', b'\n', bytes);
            let segment = &bytes[..end.unwrap_or(bytes.len())];
            if self.line.len() + segment.len() + self.data.len() > MAX_FRAME_BYTES {
                return Err(ModelError::Protocol("SSE frame exceeds the size limit"));
            }
            self.line.extend_from_slice(segment);
            let Some(end) = end else { break };
            self.skip_lf = bytes[end] == b'\r';
            bytes = &bytes[end + 1..];
            self.on_line(&mut on_frame)?;
            self.line.clear();
        }
        Ok(())
    }

    fn on_line(
        &mut self,
        on_frame: &mut impl FnMut(&str) -> Result<(), ModelError>,
    ) -> Result<(), ModelError> {
        let mut line =
            str::from_utf8(&self.line).map_err(|_| ModelError::Protocol("invalid SSE UTF-8"))?;
        if !mem::replace(&mut self.saw_line, true) {
            line = line.strip_prefix('\u{feff}').unwrap_or(line);
        }
        if line.is_empty() && self.has_data {
            if !self.data.trim().is_empty() {
                on_frame(&self.data)?;
            }
            self.data.clear();
            self.has_data = false;
        } else if line == "data" || line.starts_with("data:") {
            let data = line.strip_prefix("data:").unwrap_or_default();
            if self.has_data {
                self.data.push('\n');
            }
            self.has_data = true;
            self.data.push_str(data.strip_prefix(' ').unwrap_or(data));
        }
        Ok(())
    }

    pub(crate) fn has_partial_frame(&self) -> bool {
        self.has_data
            || !(self.line.iter().all(u8::is_ascii_whitespace)
                || self.line.starts_with(b":") && str::from_utf8(&self.line).is_ok())
    }
}
