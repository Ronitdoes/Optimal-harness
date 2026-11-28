pub use crate::session::sqlite::{SessionConfig, SessionEntry, SessionKey};
use crate::{
    agent::RunState,
    model::{Content, Message, ReasoningCapabilities},
    session::{BoundCall, sqlite::Event},
    tools::{Decision, ValidatedCall},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{collections::BTreeMap, io, time::Duration};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const VERSION: u16 = 1;
const MAX_FRAME: usize = 8 * 1024 * 1024;
const MAX_DETAIL_BYTES: usize = 2 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
pub struct Packet<T> {
    pub version: u16,
    pub body: T,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    List,
    DeleteSession {
        session: String,
    },
    Configure {
        session: String,
        configuration: SessionConfig,
    },
    Subscribe {
        key: SessionKey,
        after: i64,
    },
    Start {
        key: SessionKey,
        input: Start,
    },
    Stop {
        key: SessionKey,
    },
    Steer {
        key: SessionKey,
        text: String,
    },
    Resolve {
        id: i64,
        decision: Decision,
    },
    Fork {
        key: SessionKey,
        branch: String,
    },
    Settings {
        load_models: bool,
    },
    Artifact {
        digest: String,
    },
    WorkspaceDirectory {
        key: SessionKey,
        path: String,
    },
    WorkspaceFile {
        key: SessionKey,
        path: String,
        start_line: usize,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum Start {
    Prompt { text: String },
    Retry,
    Continue,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preview {
    pub id: i64,
    pub text: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reasoning: String,
    pub next_offset: usize,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ReasoningDelta {
    pub offset: usize,
    pub text: String,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Activity {
    pub state: Option<RunState>,
    pub active: bool,
    pub status: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct DirectoryEntry {
    pub path: String,
    pub kind: EntryKind,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    Directory,
    File,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct SourceLine {
    pub number: usize,
    pub text: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Frame {
    Accepted,
    SessionUnavailable,
    Error {
        message: String,
    },
    Sessions {
        entries: Vec<SessionEntry>,
    },
    Settings {
        saved_key: bool,
        environment_key: bool,
        models: Vec<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        reasoning_models: BTreeMap<String, ReasoningCapabilities>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        context_windows: BTreeMap<String, u64>,
    },
    Decision {
        id: i64,
        recorded: Decision,
    },
    Artifact {
        text: String,
    },
    WorkspaceDirectory {
        entries: Vec<DirectoryEntry>,
        truncated: bool,
    },
    WorkspaceFile {
        lines: Vec<SourceLine>,
        truncated: bool,
        next_line: Option<usize>,
    },
    Durable {
        event: Event,
    },
    Snapshot {
        through: i64,
        activity: Activity,
        preview: Option<Preview>,
    },
    Cursor {
        through: i64,
        activity: Activity,
    },
    Delta {
        id: i64,
        offset: usize,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reasoning: Option<ReasoningDelta>,
    },
}

pub async fn read<T: DeserializeOwned>(io: &mut (impl AsyncRead + Unpin)) -> io::Result<Packet<T>> {
    let bytes = io.read_u32().await? as usize;
    if bytes == 0 || bytes > MAX_FRAME {
        return Err(invalid("invalid IPC packet size"));
    }
    let mut body = vec![0; bytes];
    io.read_exact(&mut body).await?;
    serde_json::from_slice(&body).map_err(|_| invalid("invalid IPC packet"))
}

pub async fn write<T: Serialize>(io: &mut (impl AsyncWrite + Unpin), body: T) -> io::Result<()> {
    let packet = serde_json::to_vec(&Packet {
        version: VERSION,
        body,
    })
    .map_err(|_| invalid("invalid IPC packet"))?;
    if packet.len() > MAX_FRAME {
        return Err(invalid("IPC packet exceeds its size limit"));
    }
    tokio::time::timeout(Duration::from_secs(10), async {
        io.write_u32(packet.len() as u32).await?;
        io.write_all(&packet).await?;
        io.flush().await
    })
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "IPC peer stopped reading"))?
}

pub fn version<T>(packet: Packet<T>) -> io::Result<T> {
    if packet.version != VERSION {
        return Err(invalid("incompatible desktop IPC version"));
    }
    Ok(packet.body)
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[derive(Debug, Clone, PartialEq)]
pub struct TranscriptItem {
    pub id: i64,
    pub message: Message,
}

#[derive(Debug, Clone)]
pub struct Approval {
    pub id: i64,
    pub operation: ValidatedCall,
}

#[derive(Debug, Clone)]
pub struct PromptContext {
    pub input_tokens: u64,
    pub window_tokens: Option<u64>,
    pub estimated: bool,
    pub model: Option<String>,
}

/// One branch's desktop projection, retained across pipe reconnects.
#[derive(Debug, Default)]
pub struct Transcript {
    pub cursor: i64,
    pub items: Vec<TranscriptItem>,
    pub preview: Option<Preview>,
    pub activity: Activity,
    pub prompt_context: Option<PromptContext>,
    run_model: Option<String>,
    pub durable_status: Option<String>,
    pub pending: BTreeMap<i64, Approval>,
    pub latest_decision: Option<(i64, Decision)>,
    pub latest_diff: Option<i64>,
    pub artifacts: BTreeMap<String, String>,
    retired_preview: i64,
    succeeded: bool,
    details: std::collections::VecDeque<(usize, usize)>,
    detail_bytes: usize,
}

impl Transcript {
    pub fn synced(&self) -> bool {
        self.succeeded
    }

    pub fn disconnected(&mut self) {
        self.succeeded = false;
    }

    pub fn apply(&mut self, frame: Frame) -> io::Result<()> {
        match frame {
            Frame::Durable { event } if event.sequence > self.cursor => self.apply_event(event)?,
            Frame::Durable { .. } => (),
            Frame::Snapshot {
                through,
                activity,
                preview,
            } => {
                self.advance(through)?;
                if preview
                    .as_ref()
                    .is_some_and(|preview| preview.text.len() != preview.next_offset)
                {
                    return Err(invalid("invalid preview snapshot offset"));
                }
                self.preview = preview.filter(|preview| preview.id > self.retired_preview);
                self.activity = activity;
                self.succeeded = true;
            }
            Frame::Cursor { through, activity } => {
                self.advance(through)?;
                self.activity = activity;
            }
            Frame::Delta {
                id,
                offset,
                text,
                reasoning,
            } if id > self.retired_preview => {
                let preview = self
                    .preview
                    .as_mut()
                    .filter(|preview| preview.id == id)
                    .ok_or_else(|| invalid("preview needs a fresh snapshot"))?;
                let text = preview_suffix(&preview.text, offset, &text)?;
                if let Some(delta) = reasoning {
                    let reasoning = preview_suffix(&preview.reasoning, delta.offset, &delta.text)?;
                    preview.reasoning.push_str(reasoning);
                }
                preview.text.push_str(text);
                preview.next_offset = preview.text.len();
            }
            Frame::Delta { .. } => (),
            _ => return Err(invalid("unexpected desktop feed packet")),
        }
        Ok(())
    }

    fn advance(&mut self, through: i64) -> io::Result<()> {
        if through < self.cursor {
            return Err(invalid("desktop replay cursor regressed"));
        }
        self.cursor = through;
        Ok(())
    }

    fn retire(&mut self, id: i64) {
        self.retired_preview = self.retired_preview.max(id);
        if self
            .preview
            .as_ref()
            .is_some_and(|preview| preview.id <= self.retired_preview)
        {
            self.preview = None;
        }
    }

    fn apply_event(&mut self, event: Event) -> io::Result<()> {
        match event.kind.as_str() {
            "message" => {
                let mut message: Message = serde_json::from_value(event.payload)
                    .map_err(|_| invalid("invalid message event"))?;
                if let Some(id) = message.metadata.stream_id {
                    self.retire(id);
                }
                // Provider continuations belong in the journal and model context.
                message.metadata.continuation = None;
                let id = message.metadata.stream_id.unwrap_or(event.id);
                self.add_item(id, message);
            }
            "run_started" => {
                self.run_model = event.payload["model"].as_str().map(str::to_owned);
                self.durable_status = Some("running".into());
            }
            "run_resumed" => self.durable_status = Some("running".into()),
            "model_attempt" => {
                let reported = event.payload["usage"]["prompt_tokens"]
                    .as_u64()
                    .filter(|&tokens| tokens > 0);
                let estimated = event.payload["estimated_input_tokens"].as_u64();
                if let Some(input_tokens) = reported.or(estimated) {
                    self.prompt_context = Some(PromptContext {
                        input_tokens,
                        window_tokens: event.payload["context_window_tokens"]
                            .as_u64()
                            .filter(|&limit| limit > 0)
                            .or_else(|| {
                                (event.payload["context_limit_fallback"].as_bool() == Some(true))
                                    .then_some(crate::model::DEFAULT_CONTEXT_TOKENS)
                            }),
                        estimated: reported.is_none(),
                        model: self.run_model.clone(),
                    });
                }
            }
            "run_waiting_for_resume" => {
                self.durable_status = Some("Waiting for approval or Continue".into());
                self.retire(event.id);
            }
            "run_finished" => {
                self.retire(event.id);
                self.durable_status = event.payload.as_str().map(str::to_owned);
            }
            "approval_pending" => {
                let id = event.payload["id"]
                    .as_i64()
                    .ok_or_else(|| invalid("invalid approval ID"))?;
                let bound: BoundCall = serde_json::from_value(event.payload["operation"].clone())
                    .map_err(|_| invalid("invalid approval operation"))?;
                if bound.manual {
                    self.pending.insert(
                        id,
                        Approval {
                            id,
                            operation: bound.call,
                        },
                    );
                }
            }
            "approval_invalidated" => {
                if let Some(id) = event.payload["id"].as_i64() {
                    self.pending.remove(&id);
                }
            }
            "approval_resolved" => {
                if let Some(id) = event.payload["id"].as_i64()
                    && self.pending.remove(&id).is_some()
                {
                    let decision = serde_json::from_value(event.payload["decision"].clone())
                        .map_err(|_| invalid("invalid approval decision"))?;
                    self.latest_decision = Some((id, decision));
                }
            }
            "tool_recorded" => {
                if let Some(digest) = event.payload["artifacts"]["diff"].as_str() {
                    self.artifacts.insert("diff".into(), digest.into());
                }
            }
            _ => (),
        }
        self.advance(event.sequence)
    }

    fn add_item(&mut self, id: i64, message: Message) {
        for block in &message.content {
            if let Content::ToolResult { result, .. } = block {
                if [
                    "/result/diff",
                    "/result/staged",
                    "/result/unstaged",
                    "/result/porcelain",
                ]
                .iter()
                .any(|path| result.pointer(path).is_some())
                {
                    self.latest_diff = Some(id);
                }
                let size = result.to_string().len();
                self.detail_bytes += size;
                self.details.push_back((self.items.len(), size));
            }
        }
        self.items.push(TranscriptItem { id, message });
        while self.detail_bytes > MAX_DETAIL_BYTES {
            let Some((index, size)) = self.details.pop_front() else {
                break;
            };
            self.detail_bytes -= size;
            for block in &mut self.items[index].message.content {
                if let Content::ToolResult { result, .. } = block {
                    let status = result["status"].clone();
                    *result = serde_json::json!({ "status": status, "details_archived": true });
                }
            }
        }
    }
}

fn preview_suffix<'a>(existing: &str, offset: usize, text: &'a str) -> io::Result<&'a str> {
    if offset == existing.len() {
        Ok(text)
    } else if existing
        .get(offset..)
        .is_some_and(|tail| tail.starts_with(text))
    {
        Ok("")
    } else {
        Err(invalid("preview delta has a gap"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn model_attempts_project_prompt_context_with_or_without_provider_usage() {
        let mut transcript = Transcript::default();
        let attempt = |sequence, payload| Frame::Durable {
            event: Event {
                id: sequence,
                sequence,
                run_id: Some(1),
                branch: "main".into(),
                kind: "model_attempt".into(),
                payload,
            },
        };
        transcript
            .apply(attempt(1, json!({ "estimated_input_tokens": 80 })))
            .unwrap();
        let historical = transcript.prompt_context.as_ref().unwrap();
        assert_eq!(historical.input_tokens, 80);
        assert_eq!(historical.window_tokens, None);
        assert!(historical.estimated);

        transcript
            .apply(attempt(
                2,
                json!({
                    "context_limit_fallback": true,
                    "usage": { "prompt_tokens": 996 }
                }),
            ))
            .unwrap();
        assert_eq!(
            transcript.prompt_context.as_ref().unwrap().window_tokens,
            Some(crate::model::DEFAULT_CONTEXT_TOKENS)
        );

        transcript
            .apply(attempt(
                3,
                json!({
                    "estimated_input_tokens": 110,
                    "context_window_tokens": 200_000,
                    "usage": { "prompt_tokens": 97, "total_tokens": 156 }
                }),
            ))
            .unwrap();
        let latest = transcript.prompt_context.unwrap();
        assert_eq!(latest.input_tokens, 97);
        assert_eq!(latest.window_tokens, Some(200_000));
        assert!(!latest.estimated);
    }
}
