use super::{Error, Relative, Result, files::Proposal, runner};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{VecDeque, hash_map::RandomState},
    hash::BuildHasher,
    sync::atomic::{AtomicU64, Ordering},
};

pub(super) const CAPTURE_LIMIT: usize = 1024 * 1024;
pub(super) const MAX_PAGE: usize = 16 * 1024;
const RETAINED: usize = 16;

pub(super) struct Command {
    stdout: String,
    stderr: String,
    exit_code: Option<u32>,
    capture_truncated: bool,
    working_directory: Relative,
    isolated: bool,
    elapsed_ms: u64,
    timeout_seconds: u64,
    self_termination_note: Option<&'static str>,
    pub(super) stop: Option<runner::CommandStop>,
}

impl Command {
    pub(super) fn new(
        output: runner::Captured,
        unicode: bool,
        scope: Relative,
        isolated: bool,
        command_summary: &str,
    ) -> Self {
        let self_termination_note = if isolated {
            None
        } else {
            runner::self_termination_note(command_summary, output.code)
        };
        Self {
            stdout: runner::decode_shell_output(&output.stdout, unicode, output.truncated),
            stderr: runner::decode_shell_output(&output.stderr, unicode, output.truncated),
            exit_code: output.code,
            capture_truncated: output.truncated,
            working_directory: scope,
            isolated,
            elapsed_ms: output.elapsed_ms,
            timeout_seconds: output.timeout_seconds,
            self_termination_note,
            stop: output.stop,
        }
    }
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
            _ => Err(Error::Invalid),
        }
    }
}

#[derive(Default)]
pub(super) struct History(VecDeque<(String, Command)>);

impl History {
    pub(super) fn result(&mut self, command: Command, preview: Option<&Proposal>) -> Value {
        let limit = runner::OUTPUT_LIMIT;
        let stderr = command.stderr.len().min(limit / 2);
        let stdout = command.stdout.floor_char_boundary(limit - stderr);
        let stderr = command.stderr.floor_char_boundary(limit - stdout);
        let stdout_next = (stdout < command.stdout.len()).then_some(stdout);
        let stderr_next = (stderr < command.stderr.len()).then_some(stderr);
        let mut result = json!({
            "exit_code": command.exit_code,
            "stdout": &command.stdout[..stdout],
            "stderr": &command.stderr[..stderr],
            "truncated": command.capture_truncated || stdout_next.is_some() || stderr_next.is_some(),
            "capture_truncated": command.capture_truncated,
            "output_limit_bytes": limit,
            "capture_limit_bytes": CAPTURE_LIMIT,
            "preview": preview.map(|proposal| proposal.path.text()),
            "execution_mode": if command.isolated { "isolated" } else { "host" },
            "working_directory": command.working_directory.text(),
            "elapsed_ms": command.elapsed_ms,
            "timeout_seconds": command.timeout_seconds,
        });
        if let Some(note) = command.self_termination_note {
            result["self_termination_note"] = json!(note);
        }
        if let Some(stop) = command.stop {
            result["interruption_reason"] = json!(match stop {
                runner::CommandStop::Cancelled => "cancelled",
                runner::CommandStop::Timeout => "command_timeout",
            });
        }
        if command.isolated && command.working_directory.text() != "." {
            let scope = &command.working_directory;
            result["copy_scope"] = json!(scope.text());
            if command.exit_code.is_some_and(|code| code != 0) {
                result["scope_note"] = json!(format!(
                    "This command ran in a copy of '{}'. Workspace paths outside that directory are absent. Set path to a common parent to include the paths you need.",
                    scope.text()
                ));
            }
        }
        if stdout_next.is_some() || stderr_next.is_some() {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
            let nonce = RandomState::new().hash_one(sequence);
            let reference = format!("{nonce:016x}{sequence:016x}");
            result["command_output_ref"] = json!(reference);
            result["stdout_next_offset"] = json!(stdout_next);
            result["stderr_next_offset"] = json!(stderr_next);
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
            return Err(Error::Invalid);
        }
        let regex = pattern
            .map(Regex::new)
            .transpose()
            .map_err(|_| Error::InvalidSearchPattern)?;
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
            return Err(Error::Invalid);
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
    fn only_the_four_newest_captures_remain_pageable() {
        let mut history = History::default();
        let mut references = Vec::new();
        for _ in 0..=RETAINED {
            let result = history.result(
                Command {
                    stdout: "x".repeat(runner::OUTPUT_LIMIT + 4),
                    stderr: String::new(),
                    exit_code: Some(0),
                    capture_truncated: false,
                    working_directory: Relative::parse(".").unwrap(),
                    isolated: false,
                    elapsed_ms: 0,
                    timeout_seconds: 240,
                    self_termination_note: None,
                    stop: None,
                },
                None,
            );
            references.push(result["command_output_ref"].as_str().unwrap().to_owned());
        }
        assert!(matches!(
            history.page(&references[0], Stream::Stdout, 0, MAX_PAGE, None),
            Err(Error::OutputUnavailable)
        ));
        for reference in &references[1..] {
            assert_eq!(
                history
                    .page(
                        reference,
                        Stream::Stdout,
                        runner::OUTPUT_LIMIT,
                        MAX_PAGE,
                        None
                    )
                    .unwrap()["text"],
                "xxxx"
            );
        }
    }
}
