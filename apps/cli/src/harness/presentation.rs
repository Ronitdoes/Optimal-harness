use optimal_core::presentation::{DiffLine, DiffLines, StatusTone, tool_status};
use serde_json::Value;
#[cfg(any(feature = "openrouter", test))]
use serde_json::json;
use std::{
    ffi::OsStr,
    io::{self, Write},
};

#[derive(Clone, Copy, Default)]
pub(super) enum ToolOutput {
    Off,
    #[default]
    Summary,
    #[cfg(any(feature = "openrouter", test))]
    Json,
    #[cfg(feature = "openrouter")]
    Full,
}

#[cfg(feature = "openrouter")]
impl ToolOutput {
    pub(super) fn parse(args: &mut &[std::ffi::OsString]) -> anyhow::Result<Self> {
        let format = match args.first().and_then(|arg| arg.to_str()) {
            Some("off") => Self::Off,
            Some("summary") => Self::Summary,
            Some("json") => Self::Json,
            Some("full") => Self::Full,
            _ => anyhow::bail!("--show-tools needs summary, json, full, or off"),
        };
        *args = &args[1..];
        Ok(format)
    }
}

impl ToolOutput {
    pub(super) fn write(
        self,
        mut out: impl Write,
        id: &str,
        name: &str,
        outcome: &Value,
        color: bool,
    ) -> io::Result<()> {
        match self {
            Self::Off => Ok(()),
            #[cfg(any(feature = "openrouter", test))]
            Self::Json => super::write_json(out, json!({"call_id": id, "outcome": outcome})),
            #[cfg(feature = "openrouter")]
            Self::Full => {
                serde_json::to_writer_pretty(
                    &mut out,
                    &json!({"call_id": id, "outcome": outcome}),
                )?;
                writeln!(out)
            }
            Self::Summary => {
                let status = outcome["status"].as_str().unwrap_or("unknown");
                let (tone, glyph) = tool_status(status);
                write!(out, "{} {} ", single_line(id), single_line(name))?;
                let label = format!("{glyph} {}", single_line(&status.replace('_', " ")));
                let style = match tone {
                    StatusTone::Positive => "32",
                    StatusTone::Error => "31",
                    StatusTone::Denied | StatusTone::Warning => "33",
                    StatusTone::Quiet => "2",
                };
                styled(&mut out, &label, color.then_some(style))?;
                if let Some(digest) = digest(outcome) {
                    write!(out, " · {}", single_line(&digest))?;
                }
                writeln!(out)
            }
        }
    }
}

fn digest(outcome: &Value) -> Option<String> {
    if let Some(message) = outcome["message"].as_str() {
        return Some(message.to_owned());
    }
    let result = &outcome["result"];
    if result["truncation_reason"] == "path_excluded" {
        return Some("search root is excluded".into());
    }
    if let Some(reason) = result["interruption_reason"].as_str() {
        return Some(
            match reason {
                "run_deadline" => "run time limit reached",
                "command_timeout" => "command time limit reached",
                _ => "command cancelled",
            }
            .into(),
        );
    }
    if let Some(status) = result["porcelain"].as_str() {
        let mut files = 0;
        let mut untracked = 0;
        for line in status.lines().filter(|line| !line.is_empty()) {
            files += 1;
            untracked += usize::from(line.starts_with("?? "));
        }
        return Some(format!(
            "{files} {}, {untracked} untracked",
            if files == 1 { "file" } else { "files" }
        ));
    }
    if let Some(exit) = result["exit_code"].as_i64() {
        return Some(format!("exit code {exit}"));
    }
    for (key, singular, plural) in [
        ("matches", "match", "matches"),
        ("entries", "entry", "entries"),
        ("lines", "line", "lines"),
    ] {
        if let Some(items) = result[key].as_array() {
            let count = items.len();
            let suffix = if result["truncated"] == true {
                " shown"
            } else {
                ""
            };
            return Some(format!(
                "{count} {}{suffix}",
                if count == 1 { singular } else { plural }
            ));
        }
    }
    result["path"].as_str().map(str::to_owned)
}

fn single_line(value: &str) -> String {
    clean(value)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(160)
        .collect()
}

fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}

pub(super) fn color_requested(is_terminal: bool, no_color: Option<&OsStr>) -> bool {
    is_terminal && no_color.is_none()
}

fn styled(out: &mut impl Write, text: &str, style: Option<&str>) -> io::Result<()> {
    if let Some(style) = style {
        write!(out, "\x1b[{style}m{text}\x1b[0m")
    } else {
        out.write_all(text.as_bytes())
    }
}

pub(super) struct TerminalText {
    color: bool,
    pending: String,
    continued: bool,
    fence: Option<(char, usize, bool)>,
    diff: DiffLines,
}

impl TerminalText {
    pub(super) fn new(color: bool) -> Self {
        Self {
            color,
            pending: String::new(),
            continued: false,
            fence: None,
            diff: DiffLines::default(),
        }
    }

    pub(super) fn write(&mut self, mut out: impl Write, text: &str) -> io::Result<()> {
        let text = clean(text);
        if !self.color {
            out.write_all(text.as_bytes())?;
            return out.flush();
        }
        for chunk in text.split_inclusive('\n') {
            let end = chunk.ends_with('\n');
            if self.continued {
                out.write_all(chunk.as_bytes())?;
                self.continued = !end;
                continue;
            }
            self.pending.push_str(chunk);
            let start = self.pending.trim_start();
            let needs_line = start.is_empty()
                || start.starts_with(['#', '`', '~'])
                || self.fence.is_some_and(|(_, _, diff)| diff);
            if end || !needs_line || self.pending.len() >= 2048 {
                self.write_line(&mut out)?;
                self.continued = !end;
            }
        }
        out.flush()
    }

    pub(super) fn finish(&mut self, mut out: impl Write) -> io::Result<()> {
        if !self.pending.is_empty() {
            self.write_line(&mut out)?;
        }
        self.continued = false;
        self.fence = None;
        out.flush()
    }

    fn write_line(&mut self, out: &mut impl Write) -> io::Result<()> {
        let line = std::mem::take(&mut self.pending);
        let trimmed = line.trim();
        let fence = trimmed
            .chars()
            .next()
            .filter(|c| matches!(c, '`' | '~'))
            .map(|c| (c, trimmed.chars().take_while(|&ch| ch == c).count()))
            .filter(|&(_, length)| length >= 3);
        let style = if let Some((open, length, diff)) = self.fence {
            if let Some((marker, count)) = fence
                && marker == open
                && count >= length
                && trimmed[count..].trim().is_empty()
            {
                self.fence = None;
                None
            } else if diff {
                match self.diff.classify(&line) {
                    DiffLine::Header => Some("2"),
                    DiffLine::Hunk => Some("33"),
                    DiffLine::Added => Some("32"),
                    DiffLine::Removed => Some("31"),
                    DiffLine::Context => None,
                }
            } else {
                None
            }
        } else if let Some((marker, count)) = fence {
            let language = trimmed[count..]
                .split_whitespace()
                .next()
                .unwrap_or_default();
            self.fence = Some((marker, count, matches!(language, "diff" | "patch")));
            self.diff = DiffLines::default();
            None
        } else {
            let count = trimmed.bytes().take_while(|&b| b == b'#').count();
            if (1..=6).contains(&count) && trimmed[count..].starts_with(char::is_whitespace) {
                Some(if count <= 2 { "1" } else { "1;33" })
            } else {
                None
            }
        };
        let (text, newline) = line
            .strip_suffix('\n')
            .map_or((line.as_str(), ""), |body| (body, "\n"));
        styled(out, text, style)?;
        out.write_all(newline.as_bytes())
    }
}

// Windows Console Host requires virtual terminal processing on its output buffer.
#[cfg(all(
    windows,
    any(feature = "workspace", feature = "keychain", feature = "probes")
))]
pub(super) struct ConsoleColor(windows_sys::Win32::Foundation::HANDLE, u32);

#[cfg(all(
    windows,
    any(feature = "workspace", feature = "keychain", feature = "probes")
))]
impl ConsoleColor {
    pub(super) fn enable() -> Option<Self> {
        use windows_sys::Win32::System::Console::*;
        let mut mode = 0;
        unsafe {
            let handle = GetStdHandle(STD_OUTPUT_HANDLE);
            if GetConsoleMode(handle, &mut mode) == 0
                || SetConsoleMode(handle, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING) == 0
            {
                return None;
            }
            Some(Self(handle, mode))
        }
    }
}

#[cfg(all(
    windows,
    any(feature = "workspace", feature = "keychain", feature = "probes")
))]
impl Drop for ConsoleColor {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::System::Console::SetConsoleMode(self.0, self.1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_and_no_color_gate_trusted_styles() {
        assert!(color_requested(true, None));
        assert!(!color_requested(false, None));
        assert!(!color_requested(true, Some(OsStr::new(""))));
        for enabled in [false, true] {
            let mut text = TerminalText::new(enabled);
            let mut bytes = Vec::new();
            for chunk in [
                "#",
                "# Heading\n",
                "```diff\n--- a/x\n+",
                "++ b/x\n@@ -1 +1 @@\n+added\n```\nplain\x1b[31m",
            ] {
                text.write(&mut bytes, chunk).unwrap();
            }
            text.finish(&mut bytes).unwrap();
            let output = String::from_utf8(bytes).unwrap();
            assert!(output.ends_with("plain[31m"));
            assert_eq!(output.contains("\x1b[32m+added"), enabled);
            assert_eq!(output.contains("\x1b[1m## Heading"), enabled);
            assert_eq!(output.contains('\x1b'), enabled);
        }
    }

    #[test]
    fn summary_and_json_preserve_their_output_contracts() {
        let result = json!({"status":"success","result":{"porcelain":" M a\n?? b\n?? c\n"}});
        let mut output = Vec::new();
        ToolOutput::Summary
            .write(&mut output, "call", "git_status", &result, false)
            .unwrap();
        assert_eq!(
            String::from_utf8(output).unwrap(),
            "call git_status ✓ success · 3 files, 2 untracked\n"
        );
        let mut output = Vec::new();
        ToolOutput::Json
            .write(&mut output, "call", "git_status", &result, true)
            .unwrap();
        assert_eq!(output.iter().filter(|&&c| c == b'\n').count(), 1);
        assert_eq!(
            serde_json::from_slice::<Value>(&output).unwrap(),
            json!({"call_id":"call","outcome":result})
        );
    }
}
