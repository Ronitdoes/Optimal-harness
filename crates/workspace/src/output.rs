use super::{Error, Result};
#[cfg(windows)]
use super::{Relative, runner};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{VecDeque, hash_map::RandomState},
    hash::BuildHasher,
    sync::atomic::{AtomicU64, Ordering},
};

#[cfg(windows)]
use runner::OUTPUT_LIMIT;
#[cfg(unix)]
const OUTPUT_LIMIT: usize = 48 * 1024;
pub(super) const CAPTURE_LIMIT: usize = 1024 * 1024;
pub(super) const MAX_PAGE: usize = 16 * 1024;
const RETAINED: usize = 16;

pub(super) struct Command {
    stdout: String,
    stderr: String,
    exit_code: Option<u32>,
    capture_truncated: bool,
    working_directory: String,
    elapsed_ms: u64,
    timeout_seconds: u64,
    self_termination_note: Option<&'static str>,
    encoding_note: Option<&'static str>,
    #[cfg(windows)]
    pub(super) stop: Option<runner::CommandStop>,
}

impl Command {
    #[cfg(unix)]
    pub(super) fn from_unix(
        result: &mut Value,
        path: &str,
        elapsed_ms: u64,
        timeout_seconds: u64,
    ) -> Self {
        Self {
            stdout: result["stdout"]
                .take()
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            stderr: result["stderr"]
                .take()
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            exit_code: result["exit_code"].as_u64().map(|v| v as u32),
            capture_truncated: result["truncated"] == true,
            working_directory: path.to_owned(),
            elapsed_ms,
            timeout_seconds,
            self_termination_note: None,
            encoding_note: None,
        }
    }

    #[cfg(windows)]
    pub(super) fn new(
        output: runner::Captured,
        unicode: bool,
        is_powershell: bool,
        raw_stderr: bool,
        is_cmd: bool,
        scope: Relative,
        command_summary: &str,
    ) -> Self {
        let self_termination_note = runner::self_termination_note(command_summary, output.code);
        let encoding_note = (is_cmd && !unicode && !command_summary.is_ascii()).then_some(
            "The cmd command contains non-ASCII characters while unicode_output is false; Windows code-page conversion may replace characters with '?'. Use shell='powershell', shell='argv', or unicode_output=true for exact Unicode.",
        );
        let raw_err = runner::decode_shell_output(&output.stderr, unicode, output.truncated);
        let stderr = if is_powershell && !raw_stderr {
            decode_powershell_stderr(&raw_err)
        } else {
            raw_err
        };
        Self {
            stdout: runner::decode_shell_output(&output.stdout, unicode, output.truncated),
            stderr,
            exit_code: output.code,
            capture_truncated: output.truncated,
            working_directory: scope.text().to_owned(),
            elapsed_ms: output.elapsed_ms,
            timeout_seconds: output.timeout_seconds,
            self_termination_note,
            encoding_note,
            stop: output.stop,
        }
    }
}

pub(super) fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b {
            match bytes.get(i + 1) {
                Some(b'[') => {
                    i += 2;
                    while i < bytes.len() && !matches!(bytes[i], b'@'..=b'~') {
                        i += 1;
                    }
                    if i < bytes.len() {
                        i += 1;
                    }
                    continue;
                }
                Some(b']') => {
                    i += 2;
                    while i < bytes.len() {
                        if bytes[i] == 0x07 {
                            i += 1;
                            break;
                        }
                        if bytes[i] == 0x1b && bytes.get(i + 1) == Some(&b'\\') {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                    continue;
                }
                _ => {}
            }
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn unescape_xml(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 1..];
        if let Some(tail) = after.strip_prefix("lt;") {
            out.push('<');
            rest = tail;
        } else if let Some(tail) = after.strip_prefix("gt;") {
            out.push('>');
            rest = tail;
        } else if let Some(tail) = after.strip_prefix("amp;") {
            out.push('&');
            rest = tail;
        } else if let Some(tail) = after.strip_prefix("quot;") {
            out.push('"');
            rest = tail;
        } else if let Some(tail) = after.strip_prefix("apos;") {
            out.push('\'');
            rest = tail;
        } else {
            out.push('&');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

fn unescape_clixml_hex(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if i + 7 <= bytes.len()
            && bytes[i] == b'_'
            && bytes[i + 1] == b'x'
            && bytes[i + 6] == b'_'
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 2..i + 6])
            && let Ok(unit) = u16::from_str_radix(hex, 16)
            && let Some(ch) = char::from_u32(u32::from(unit))
        {
            out.push(ch);
            i += 7;
            continue;
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn extract_tag_contents<'a>(xml: &'a str, open_prefix: &str, close: &str) -> Vec<&'a str> {
    let mut items = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find(open_prefix) {
        let after_open = &rest[start + open_prefix.len()..];
        let Some(gt) = after_open.find('>') else {
            break;
        };
        let body = &after_open[gt + 1..];
        let Some(end) = body.find(close) else {
            break;
        };
        items.push(&body[..end]);
        rest = &body[end + close.len()..];
    }
    items
}

const POWERSHELL_WRAPPER_LINES: &[&str] = &[
    "[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)",
    "$OutputEncoding = [Console]::OutputEncoding",
    "$PSDefaultParameterValues['Out-File:Encoding'] = 'utf8'",
    "$ProgressPreference = 'SilentlyContinue'",
];
const POWERSHELL_WRAPPER_EXIT: &str = "if ($null -ne $LASTEXITCODE) { exit $LASTEXITCODE }";

fn strip_powershell_wrapper(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for raw_line in text.split_inclusive('\n') {
        let (line, ending) = match raw_line.strip_suffix("\r\n") {
            Some(content) => (content, "\r\n"),
            None => match raw_line.strip_suffix('\n') {
                Some(content) => (content, "\n"),
                None => (raw_line, ""),
            },
        };
        let trimmed = line.trim();
        if POWERSHELL_WRAPPER_LINES.contains(&trimmed) || trimmed == POWERSHELL_WRAPPER_EXIT {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix(POWERSHELL_WRAPPER_EXIT)
            && let Some(msg) = rest.strip_prefix(" : ")
        {
            out.push_str(msg);
            out.push_str(ending);
            continue;
        }
        out.push_str(line);
        out.push_str(ending);
    }
    out.trim().to_owned()
}

pub(super) fn decode_powershell_stderr(text: &str) -> String {
    let Some(clixml_pos) = text.find("#< CLIXML") else {
        return strip_powershell_wrapper(text);
    };
    let prefix = strip_ansi(text[..clixml_pos].trim_end());
    let xml = &text[clixml_pos..];
    let mut parts = Vec::new();
    for tag in [
        "<S S=\"Error\"",
        "<S S=\"Warning\"",
        "<S S=\"Verbose\"",
        "<S S=\"Debug\"",
    ] {
        for raw in extract_tag_contents(xml, tag, "</S>") {
            let decoded = strip_ansi(&unescape_clixml_hex(&unescape_xml(raw)));
            if !decoded.trim().is_empty() {
                parts.push(decoded);
            }
        }
    }
    if parts.is_empty() {
        for raw in extract_tag_contents(xml, "<ToString", "</ToString>") {
            let decoded = strip_ansi(&unescape_clixml_hex(&unescape_xml(raw)));
            if !decoded.trim().is_empty() {
                parts.push(decoded);
            }
        }
    }
    if parts.is_empty() {
        return strip_powershell_wrapper(text);
    }
    let body = parts.join("");
    let combined = if prefix.is_empty() {
        body
    } else {
        format!("{prefix}\n{body}")
    };
    strip_powershell_wrapper(&combined)
}

pub(super) enum Stream {
    Stdout,
    Stderr,
}

impl Stream {
    pub(super) fn parse(name: &str) -> Result<Self> {
        match name {
            "stdout" => Ok(Self::Stdout),
            "stderr" => Ok(Self::Stderr),
            _ => Err(Error::InvalidDetail("stream must be stdout or stderr.")),
        }
    }
}

#[derive(Default)]
pub(super) struct History(VecDeque<(String, Command)>);

impl History {
    pub(super) fn result(&mut self, command: Command) -> Value {
        let limit = OUTPUT_LIMIT;
        let stderr = command.stderr.len().min(limit / 2);
        let stdout = command.stdout.floor_char_boundary(limit - stderr);
        let stderr = command.stderr.floor_char_boundary(limit - stdout);
        let stdout_next = (stdout < command.stdout.len()).then_some(stdout);
        let stderr_next = (stderr < command.stderr.len()).then_some(stderr);
        let interrupted = {
            #[cfg(windows)]
            {
                command.stop.is_some()
            }
            #[cfg(not(windows))]
            {
                false
            }
        };
        let has_paged_output = stdout_next.is_some() || stderr_next.is_some();
        let truncated = command.capture_truncated || has_paged_output || interrupted;
        let mut result = json!({
            "exit_code": command.exit_code,
            "succeeded": command.exit_code == Some(0) && !interrupted,
            "stdout": &command.stdout[..stdout],
            "stderr": &command.stderr[..stderr],
            "truncated": truncated,
            "capture_truncated": command.capture_truncated,
            "output_limit_bytes": limit,
            "capture_limit_bytes": CAPTURE_LIMIT,
            "execution_mode": "host",
            "working_directory": command.working_directory,
            "elapsed_ms": command.elapsed_ms,
            "timeout_seconds": command.timeout_seconds,
        });
        let truncation_reason = if has_paged_output {
            Some("output_limit")
        } else if command.capture_truncated {
            Some("capture_limit")
        } else {
            #[cfg(windows)]
            match command.stop {
                Some(runner::CommandStop::Timeout) => Some("command_timeout"),
                Some(runner::CommandStop::Cancelled) => Some("cancelled"),
                None => None,
            }
            #[cfg(not(windows))]
            None
        };
        if let Some(reason) = truncation_reason {
            result["truncation_reason"] = json!(reason);
        }
        if let Some(note) = command.self_termination_note {
            result["self_termination_note"] = json!(note);
        }
        if let Some(note) = command.encoding_note {
            result["encoding_note"] = json!(note);
        }
        #[cfg(windows)]
        if let Some(stop) = command.stop {
            result["interruption_reason"] = json!(match stop {
                runner::CommandStop::Cancelled => "cancelled",
                runner::CommandStop::Timeout => "command_timeout",
            });
        }
        if has_paged_output {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
            let nonce = RandomState::new().hash_one(sequence);
            let reference = format!("{nonce:016x}{sequence:016x}");
            result["command_output_ref"] = json!(reference);
            result["stdout_next_offset"] = json!(stdout_next);
            result["stderr_next_offset"] = json!(stderr_next);
            result["output_ref_note"] = json!(
                "Output truncated. Call read_command_output with output_ref to page or regex-search the retained capture (last 16 truncated commands)."
            );
            if self.0.len() == RETAINED {
                self.0.pop_front();
            }
            self.0.push_back((reference, command));
        }
        result
    }

    pub(super) fn page(
        &self,
        reference: &str,
        stream: Stream,
        offset: usize,
        max_bytes: usize,
        pattern: Option<&str>,
    ) -> Result<Value> {
        if !(4..=MAX_PAGE).contains(&max_bytes) {
            return Err(Error::InvalidDetail(
                "max_bytes must be an integer between 4 and 16384.",
            ));
        }
        let regex = pattern
            .map(Regex::new)
            .transpose()
            .map_err(|err| Error::InvalidSearchPattern(err.to_string()))?;
        let (_, command) = self
            .0
            .iter()
            .find(|(candidate, _)| candidate == reference)
            .ok_or(Error::OutputUnavailable)?;
        let text = match stream {
            Stream::Stdout => &command.stdout,
            Stream::Stderr => &command.stderr,
        };
        if let Some(regex) = regex {
            let mut matches = Vec::new();
            let mut bytes = 0usize;
            let mut truncated = false;
            for (idx, line) in text.lines().enumerate() {
                if regex.is_match(line) {
                    let entry = format!("{}:{line}", idx + 1);
                    bytes += entry.len() + 1;
                    if bytes > max_bytes {
                        truncated = true;
                        break;
                    }
                    matches.push(entry);
                }
            }
            return Ok(json!({
                "matches": matches,
                "truncated": truncated,
                "capture_truncated": command.capture_truncated,
                "total_bytes": text.len(),
            }));
        }
        if offset > text.len() || !text.is_char_boundary(offset) {
            return Err(Error::InvalidDetail(
                "offset must be a valid UTF-8 byte boundary within the retained stream.",
            ));
        }
        let end = text.floor_char_boundary(offset.saturating_add(max_bytes));
        Ok(json!({
            "text": &text[offset..end],
            "next_offset": (end < text.len()).then_some(end),
            "capture_truncated": command.capture_truncated,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_ansi_removes_csi_and_osc_sequences() {
        assert_eq!(
            strip_ansi(
                "\u{1b}[?9001h\u{1b}]0;PowerShell\u{7}ready\u{1b}[0m\u{1b}]2;title\u{1b}\\!"
            ),
            "ready!"
        );
    }

    #[test]
    fn page_returns_specific_validation_errors_and_interrupted_keeps_capture_truncated_false() {
        let mut history = History::default();
        let command = Command {
            stdout: "partial".into(),
            stderr: String::new(),
            exit_code: None,
            capture_truncated: false,
            working_directory: ".".into(),
            elapsed_ms: 1000,
            timeout_seconds: 1,
            self_termination_note: None,
            encoding_note: None,
            #[cfg(windows)]
            stop: Some(runner::CommandStop::Timeout),
        };
        let timeout_result = history.result(command);
        #[cfg(windows)]
        assert_eq!(timeout_result["truncated"], true);
        #[cfg(not(windows))]
        assert_eq!(timeout_result["truncated"], false);
        assert_eq!(timeout_result["capture_truncated"], false);

        let full = history.result(Command {
            stdout: "x".repeat(OUTPUT_LIMIT + 4),
            stderr: String::new(),
            exit_code: Some(0),
            capture_truncated: false,
            working_directory: ".".into(),
            elapsed_ms: 0,
            timeout_seconds: 240,
            self_termination_note: None,
            encoding_note: None,
            #[cfg(windows)]
            stop: None,
        });
        let reference = full["command_output_ref"].as_str().unwrap();
        let bad_max = history
            .page(reference, Stream::Stdout, 0, 0, None)
            .unwrap_err()
            .to_string();
        assert!(bad_max.contains("max_bytes"), "{bad_max}");
        let bad_offset = history
            .page(reference, Stream::Stdout, OUTPUT_LIMIT + 999, 16, None)
            .unwrap_err()
            .to_string();
        assert!(bad_offset.contains("offset"), "{bad_offset}");
    }

    #[test]
    fn only_the_newest_retained_captures_remain_pageable() {
        let mut history = History::default();
        let mut references = Vec::new();
        for _ in 0..=RETAINED {
            let result = history.result(Command {
                stdout: "x".repeat(OUTPUT_LIMIT + 4),
                stderr: String::new(),
                exit_code: Some(0),
                capture_truncated: false,
                working_directory: ".".into(),
                elapsed_ms: 0,
                timeout_seconds: 240,
                self_termination_note: None,
                encoding_note: None,
                #[cfg(windows)]
                stop: None,
            });
            assert!(
                result["output_ref_note"]
                    .as_str()
                    .unwrap()
                    .contains("last 16 truncated commands")
            );
            references.push(result["command_output_ref"].as_str().unwrap().to_owned());
        }
        match history.page(&references[0], Stream::Stdout, 0, MAX_PAGE, None) {
            Err(Error::OutputUnavailable) => {
                let message = Error::OutputUnavailable.to_string();
                assert!(
                    message.contains("16 newest truncated captures"),
                    "{message}"
                );
                assert!(
                    message.contains("Rerun the command or redirect its output to a file"),
                    "{message}"
                );
            }
            other => panic!("expected OutputUnavailable, got {other:?}"),
        }
        for reference in &references[1..] {
            assert_eq!(
                history
                    .page(reference, Stream::Stdout, OUTPUT_LIMIT, MAX_PAGE, None)
                    .unwrap()["text"],
                "xxxx"
            );
        }
    }

    #[test]
    fn decodes_powershell_clixml_stderr_and_preserves_plain_text() {
        let clixml = "#< CLIXML\r\n<Objs Version=\"1.1.0.1\" xmlns=\"http://schemas.microsoft.com/powershell/2004/04\"><S S=\"Error\">\u{1b}[31;1mBoom &lt;bad&gt;_x000D__x000A_\u{1b}[0m</S><S S=\"Error\">line 2</S></Objs>";
        assert_eq!(decode_powershell_stderr(clixml), "Boom <bad>\r\nline 2");
        assert_eq!(
            decode_powershell_stderr("plain stderr\nline 2"),
            "plain stderr\nline 2"
        );
        assert_eq!(
            decode_powershell_stderr("#< CLIXML\r\n<Objs truncated"),
            "#< CLIXML\r\n<Objs truncated"
        );
        let wrapped = "[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)\r\n\
            $OutputEncoding = [Console]::OutputEncoding\r\n\
            $PSDefaultParameterValues['Out-File:Encoding'] = 'utf8'\r\n\
            $ProgressPreference = 'SilentlyContinue'\r\n\
            Write-Error 'probe-error'; Write-Output 'probe-out'\r\n\
            if ($null -ne $LASTEXITCODE) { exit $LASTEXITCODE } : probe-error\r\n\
                + CategoryInfo          : NotSpecified: (:) [Write-Error], WriteErrorException";
        let stripped = decode_powershell_stderr(wrapped);
        assert!(!stripped.contains("OutputEncoding"), "{stripped}");
        assert!(!stripped.contains("ProgressPreference"), "{stripped}");
        assert!(!stripped.contains("LASTEXITCODE"), "{stripped}");
        assert!(stripped.contains("probe-error"), "{stripped}");
    }

    #[test]
    fn command_result_reports_succeeded_and_timeout_truncation_reason() {
        let mut history = History::default();
        let timeout_result = history.result(Command {
            stdout: String::new(),
            stderr: String::new(),
            exit_code: None,
            capture_truncated: false,
            working_directory: ".".into(),
            elapsed_ms: 1000,
            timeout_seconds: 1,
            self_termination_note: None,
            encoding_note: None,
            #[cfg(windows)]
            stop: Some(runner::CommandStop::Timeout),
        });
        #[cfg(windows)]
        {
            assert_eq!(timeout_result["succeeded"], false);
            assert_eq!(timeout_result["truncation_reason"], "command_timeout");
        }
        #[cfg(not(windows))]
        {
            assert_eq!(timeout_result["succeeded"], false);
            assert!(timeout_result.get("truncation_reason").is_none());
        }

        let ok_result = history.result(Command {
            stdout: "ok".into(),
            stderr: String::new(),
            exit_code: Some(0),
            capture_truncated: false,
            working_directory: ".".into(),
            elapsed_ms: 10,
            timeout_seconds: 240,
            self_termination_note: None,
            encoding_note: None,
            #[cfg(windows)]
            stop: None,
        });
        assert_eq!(ok_result["succeeded"], true);
        assert!(ok_result.get("truncation_reason").is_none());

        let fail_result = history.result(Command {
            stdout: String::new(),
            stderr: "boom".into(),
            exit_code: Some(2),
            capture_truncated: false,
            working_directory: ".".into(),
            elapsed_ms: 10,
            timeout_seconds: 240,
            self_termination_note: None,
            encoding_note: None,
            #[cfg(windows)]
            stop: None,
        });
        assert_eq!(fail_result["succeeded"], false);
    }
}
