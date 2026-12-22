use optimal_core::model::{FinishReason, ModelError, ModelEvent, ModelRequest, Role, TokenUsage};
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::PathBuf,
    sync::{Mutex, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_DIAGNOSTIC_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_RAW_SSE_FRAME_BYTES: usize = 4 * 1024;

struct Config {
    path: PathBuf,
    raw_sse: bool,
}

fn config() -> Option<&'static Config> {
    static CONFIG: OnceLock<Option<Config>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let enabled = std::env::var_os("OPTIMAL_STREAM_DIAGNOSTICS")
                .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
            if !enabled {
                return None;
            }
            let raw_sse = std::env::var_os("OPTIMAL_STREAM_DIAGNOSTICS_RAW_SSE")
                .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
            let path = std::env::var_os("OPTIMAL_STREAM_DIAGNOSTICS_FILE")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(default_path);
            Some(Config { path, raw_sse })
        })
        .as_ref()
}

fn default_path() -> PathBuf {
    #[cfg(windows)]
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("Optimal");
    #[cfg(not(windows))]
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(std::env::temp_dir)
        .join("optimal");
    base.join("stream-diagnostics.jsonl")
}

fn write_record(path: &PathBuf, record: &Value) {
    static LOCK: Mutex<()> = Mutex::new(());
    let Ok(_guard) = LOCK.lock() else { return };
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(meta) = fs::metadata(path)
        && meta.len() >= MAX_DIAGNOSTIC_FILE_BYTES
    {
        let backup = path.with_extension("jsonl.prev");
        let _ = fs::rename(path, backup);
    }
    let Ok(mut line) = serde_json::to_vec(record) else {
        return;
    };
    line.push(b'\n');
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(&line);
    }
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub(super) struct StreamTrace {
    cfg: Option<&'static Config>,
    provider: String,
    model: String,
    attempt: u32,
    response_id: Option<String>,
    http_status: Option<u16>,
    text_deltas: u64,
    text_bytes: u64,
    reasoning_deltas: u64,
    reasoning_bytes: u64,
    tool_starts: u64,
    tool_arg_deltas: u64,
    continuation_deltas: u64,
    sse_frames: u64,
    usage: Option<TokenUsage>,
    roles: Vec<&'static str>,
    message_count: usize,
    tool_count: usize,
    max_output_tokens: Option<u64>,
    reasoning_setting: String,
}

impl StreamTrace {
    pub(super) fn begin(provider: &str, request: &ModelRequest<'_>, attempt: u32) -> Self {
        let Some(cfg) = config() else {
            return Self {
                cfg: None,
                provider: String::new(),
                model: String::new(),
                attempt,
                response_id: None,
                http_status: None,
                text_deltas: 0,
                text_bytes: 0,
                reasoning_deltas: 0,
                reasoning_bytes: 0,
                tool_starts: 0,
                tool_arg_deltas: 0,
                continuation_deltas: 0,
                sse_frames: 0,
                usage: None,
                roles: Vec::new(),
                message_count: 0,
                tool_count: 0,
                max_output_tokens: None,
                reasoning_setting: String::new(),
            };
        };
        let roles: Vec<&'static str> = request
            .messages
            .iter()
            .map(|m| match m.role {
                Role::System => "system",
                Role::Developer => "developer",
                Role::User => "user",
                Role::Assistant => "assistant",
                Role::Tool => "tool",
            })
            .collect();
        Self {
            cfg: Some(cfg),
            provider: provider.to_owned(),
            model: request.model.to_owned(),
            attempt,
            response_id: None,
            http_status: None,
            text_deltas: 0,
            text_bytes: 0,
            reasoning_deltas: 0,
            reasoning_bytes: 0,
            tool_starts: 0,
            tool_arg_deltas: 0,
            continuation_deltas: 0,
            sse_frames: 0,
            usage: None,
            roles,
            message_count: request.messages.len(),
            tool_count: request.tools.len(),
            max_output_tokens: request.max_output_tokens,
            reasoning_setting: format!("{:?}", request.reasoning),
        }
    }

    pub(super) fn set_http_status(&mut self, status: u16) {
        if self.cfg.is_some() {
            self.http_status = Some(status);
        }
    }

    pub(super) fn record_sse(&mut self, data: &str) {
        let Some(cfg) = self.cfg else { return };
        self.sse_frames += 1;
        if cfg.raw_sse {
            let end = data.floor_char_boundary(MAX_RAW_SSE_FRAME_BYTES.min(data.len()));
            let truncated = end < data.len();
            write_record(
                &cfg.path,
                &json!({
                    "ts_ms": unix_ms(),
                    "event": "sse_frame",
                    "provider": self.provider,
                    "model": self.model,
                    "attempt": self.attempt,
                    "response_id": self.response_id,
                    "frame_index": self.sse_frames,
                    "truncated": truncated,
                    "data": &data[..end],
                }),
            );
        }
    }

    pub(super) fn record_event(&mut self, event: &ModelEvent) {
        if self.cfg.is_none() {
            return;
        }
        match event {
            ModelEvent::Started { request_id } => {
                if self.response_id.is_none() {
                    self.response_id = request_id.clone();
                }
            }
            ModelEvent::TextDelta(text) => {
                self.text_deltas += 1;
                self.text_bytes += text.len() as u64;
            }
            ModelEvent::ReasoningDelta(text) => {
                self.reasoning_deltas += 1;
                self.reasoning_bytes += text.len() as u64;
            }
            ModelEvent::ToolCallStarted { .. } => self.tool_starts += 1,
            ModelEvent::ToolArgumentsDelta { .. } => self.tool_arg_deltas += 1,
            ModelEvent::ContinuationDelta(_) => self.continuation_deltas += 1,
            ModelEvent::UsageUpdated(usage) => self.usage = Some(usage.clone()),
            ModelEvent::RequestAttempted => {}
        }
    }

    pub(super) fn finish(&self, result: &Result<FinishReason, ModelError>) {
        let Some(cfg) = self.cfg else { return };
        let (finish_reason, error_kind, health_trigger) = match result {
            Ok(reason) => (Some(reason.clone()), None, None),
            Err(ModelError::Degenerated(reason)) => (
                None,
                Some("degenerated".to_owned()),
                Some(reason.as_str().to_owned()),
            ),
            Err(error) => (None, Some(error.to_string()), None),
        };
        write_record(
            &cfg.path,
            &json!({
                "ts_ms": unix_ms(),
                "event": "stream_summary",
                "provider": self.provider,
                "model": self.model,
                "attempt": self.attempt,
                "http_status": self.http_status,
                "response_id": self.response_id,
                "message_count": self.message_count,
                "roles": self.roles,
                "tool_count": self.tool_count,
                "max_output_tokens": self.max_output_tokens,
                "reasoning": self.reasoning_setting,
                "sse_frames": self.sse_frames,
                "text_deltas": self.text_deltas,
                "text_bytes": self.text_bytes,
                "reasoning_deltas": self.reasoning_deltas,
                "reasoning_bytes": self.reasoning_bytes,
                "tool_starts": self.tool_starts,
                "tool_arg_deltas": self.tool_arg_deltas,
                "continuation_deltas": self.continuation_deltas,
                "usage": self.usage,
                "finish_reason": finish_reason,
                "error": error_kind,
                "health_trigger": health_trigger,
            }),
        );
    }
}
