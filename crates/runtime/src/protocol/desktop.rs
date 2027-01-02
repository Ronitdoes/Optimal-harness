use crate::storage::sqlite::Event;
pub use crate::storage::sqlite::{SessionConfig, SessionEntry, SessionKey};
use optimal_core::{
    agent::RunState,
    model::{Content, Message, ReasoningCapabilities},
    session::BoundCall,
    tools::{Decision, ValidatedCall},
};
use serde::{Deserialize, Deserializer, Serialize, de};
use std::{collections::BTreeMap, io, time::Duration};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const VERSION: u16 = 1;
pub const REVISION: u16 = 12;
pub const APPROVAL_CONTINUATION_STATUS: &str = "Waiting for approval or Continue";
pub const QUESTION_CONTINUATION_STATUS: &str = "Waiting to resume questions";
const MAX_FRAME: usize = 8 * 1024 * 1024;
const MAX_DETAIL_BYTES: usize = 2 * 1024 * 1024;
pub const DEFAULT_HISTORY_LIMIT: usize = 100;
pub const MIN_HISTORY_LIMIT: usize = 10;
pub const MAX_HISTORY_LIMIT: usize = 500;
pub(crate) const HISTORY_PAGE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
pub struct Packet<T> {
    pub version: u16,
    pub body: T,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    AnswerQuestions {
        key: SessionKey,
        id: i64,
        answers: optimal_core::questions::Answers,
    },
    ResumeQuestionRun {
        key: SessionKey,
        run_id: i64,
    },
    ResumeApprovalRun {
        key: SessionKey,
        approval_id: i64,
    },
    Handshake,
    List,
    Shutdown,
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
    SubscribeWindow {
        key: SessionKey,
        after: Option<i64>,
        around: Option<i64>,
        limit: usize,
    },
    History {
        key: SessionKey,
        cursor: HistoryCursor,
        limit: usize,
    },
    HistoryDetail {
        key: SessionKey,
        sequence: i64,
        event_id: i64,
    },
    Start {
        key: SessionKey,
        input: Start,
    },
    Stop {
        key: SessionKey,
    },
    StopSubagent {
        key: SessionKey,
        id: u64,
    },
    Steer {
        key: SessionKey,
        text: String,
    },
    Resolve {
        id: i64,
        decision: Decision,
    },
    ResolveAutomation {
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
    ProviderSettings {
        provider: String,
    },
    ConfiguredProviders,
    Providers,
    ResetCatalog {
        provider: Option<String>,
    },
    LocalServerStatus,
    LocalServerStart {
        loops: Option<u8>,
    },
    LocalServerStop,
    RunProviderOperation {
        provider: String,
        model: String,
        operation: optimal_providers::Operation,
        options: serde_json::Value,
        input: Option<std::path::PathBuf>,
        output: Option<std::path::PathBuf>,
    },
    ExportArtifact {
        digest: String,
        output: std::path::PathBuf,
    },
    ProviderJobs,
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
    UndoPreview {
        key: SessionKey,
        run_id: i64,
    },
    UndoRun {
        key: SessionKey,
        run_id: i64,
    },
    RevertPreview {
        key: SessionKey,
        event_id: i64,
    },
    RevertMessage {
        key: SessionKey,
        event_id: i64,
        undo_files: bool,
    },
    ResolvePlan {
        key: SessionKey,
        plan_id: String,
        action: optimal_core::planning::PlanAction,
    },
    ContextSnapshot {
        key: SessionKey,
    },
    RequestSuggestion {
        key: SessionKey,
        run_id: i64,
        request_id: u64,
    },
    CancelSuggestion {
        key: SessionKey,
        run_id: i64,
        request_id: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoConflict {
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoFileAction {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    pub action: String,
    pub added: usize,
    pub removed: usize,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub snapshot_omitted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoTurnInfo {
    pub run_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    pub file_count: usize,
    pub total_added: usize,
    pub total_removed: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoPreview {
    pub target_run_id: i64,
    pub turns: Vec<UndoTurnInfo>,
    pub files: Vec<UndoFileAction>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<UndoConflict>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevertPreview {
    pub target_event_id: i64,
    pub prompt_text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub turns: Vec<UndoTurnInfo>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<UndoFileAction>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<UndoConflict>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptDirectives {
    pub plan: bool,
    pub text: String,
}

pub fn parse_prompt_directives(text: &str) -> PromptDirectives {
    let mut plan = false;
    let mut cleaned = String::with_capacity(text.len());
    let mut cursor = 0usize;
    while let Some(rel) = text[cursor..].find("/plan") {
        let start = cursor + rel;
        let end = start + "/plan".len();
        let left_ok = text[..start]
            .chars()
            .next_back()
            .is_none_or(char::is_whitespace);
        let right_ok = text[end..].chars().next().is_none_or(char::is_whitespace);
        if left_ok && right_ok {
            plan = true;
            let before = &text[cursor..start];
            let after_line_start = before.is_empty() || before.ends_with('\n');
            if after_line_start && text[end..].starts_with('\n') {
                cleaned.push_str(before);
                cursor = end + 1;
            } else {
                let trimmed = before.trim_end_matches([' ', '\t']);
                cleaned.push_str(trimmed);
                let mut next = end;
                if cleaned.is_empty() || cleaned.ends_with('\n') {
                    while let Some(ch) = text[next..].chars().next()
                        && (ch == ' ' || ch == '\t')
                    {
                        next += ch.len_utf8();
                    }
                }
                cursor = next;
                if cleaned.ends_with(|c: char| !c.is_whitespace())
                    && text[cursor..]
                        .chars()
                        .next()
                        .is_some_and(|c| !c.is_whitespace())
                {
                    cleaned.push(' ');
                }
            }
        } else {
            cleaned.push_str(&text[cursor..end]);
            cursor = end;
        }
    }
    cleaned.push_str(&text[cursor..]);
    PromptDirectives {
        plan,
        text: cleaned.trim().to_owned(),
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum Start {
    Compact,
    Prompt { text: String },
    Browser { prompt: AttachedPrompt },
    Plan { text: String },
    Attached { prompt: AttachedPrompt, plan: bool },
    ExecutePlan { plan_id: String },
    Retry,
    Continue,
}

pub const MAX_ATTACHMENTS: usize = 4;
pub const MAX_ATTACHED_TEXT_BYTES: usize = 96 * 1024;
pub const MAX_ATTACHED_IMAGE_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AttachedPrompt {
    pub text: String,
    pub attachments: Vec<PromptAttachment>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptAttachment {
    pub name: String,
    pub content: AttachmentContent,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum AttachmentContent {
    Text(String),
    Image(String),
}

pub fn image_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else {
        None
    }
}

impl AttachedPrompt {
    pub fn validate(&self) -> anyhow::Result<()> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        anyhow::ensure!(
            !self.attachments.is_empty() && self.attachments.len() <= MAX_ATTACHMENTS,
            "Attach between 1 and {MAX_ATTACHMENTS} files."
        );
        let mut text_bytes = 0;
        let mut image_bytes = 0;
        for attachment in &self.attachments {
            anyhow::ensure!(
                !attachment.name.is_empty()
                    && attachment.name.len() <= 1024
                    && !attachment.name.chars().any(char::is_control),
                "An attachment has an invalid filename."
            );
            match &attachment.content {
                AttachmentContent::Text(text) => {
                    anyhow::ensure!(!text.contains('\0'), "Attachments must be UTF-8 text.");
                    text_bytes += text.len();
                    anyhow::ensure!(
                        text_bytes <= MAX_ATTACHED_TEXT_BYTES,
                        "Text attachments exceed 96 KiB in total."
                    );
                }
                AttachmentContent::Image(url) => {
                    let (mime, encoded) = url
                        .strip_prefix("data:")
                        .and_then(|url| url.split_once(";base64,"))
                        .ok_or_else(|| anyhow::anyhow!("Invalid image attachment."))?;
                    anyhow::ensure!(
                        encoded.len() <= 4 * MAX_ATTACHED_IMAGE_BYTES.div_ceil(3),
                        "Image attachments exceed 2 MiB in total."
                    );
                    let bytes = STANDARD.decode(encoded)?;
                    anyhow::ensure!(
                        image_type(&bytes) == Some(mime),
                        "Attach a PNG, JPEG, GIF or WebP image."
                    );
                    image_bytes += bytes.len();
                    anyhow::ensure!(
                        image_bytes <= MAX_ATTACHED_IMAGE_BYTES,
                        "Image attachments exceed 2 MiB in total."
                    );
                }
            }
        }
        Ok(())
    }

    pub fn message(&self) -> Message {
        let text = if self.text.trim().is_empty() && !self.attachments.is_empty() {
            "See the attached files.".into()
        } else {
            self.text.clone()
        };
        let mut message = Message::text(optimal_core::model::Role::User, text);
        for attachment in &self.attachments {
            message.metadata.attachments.push(attachment.name.clone());
            message.content.push(match &attachment.content {
                AttachmentContent::Text(text) => Content::Text {
                    text: format!("\n\nAttached file {}:\n{text}", attachment.name),
                },
                AttachmentContent::Image(url) => Content::Image { url: url.clone() },
            });
        }
        message
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanDraft {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preview {
    pub id: i64,
    pub text: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reasoning: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_draft: Option<PlanDraft>,
    pub next_offset: usize,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ReasoningDelta {
    pub offset: usize,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub stdout: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub stderr: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinishedRun {
    pub run_id: i64,
    pub eligible: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveSubagent {
    pub id: u64,
    pub name: String,
    pub model: String,
    pub state: RunState,
    pub tool: Option<String>,
    pub approvals: Vec<Approval>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<SessionKey>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentSummary {
    pub key: SessionKey,
    pub name: String,
    pub model: String,
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalServerState {
    Stopped,
    Starting,
    Running,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalServerStatus {
    pub state: LocalServerState,
    pub endpoint: String,
    pub managed: bool,
    pub configured: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loops: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Activity {
    #[serde(default)]
    pub compacting: bool,
    pub state: Option<RunState>,
    pub active: bool,
    #[serde(default)]
    pub planning: bool,
    #[serde(default)]
    pub browser: bool,
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_tools: Vec<LiveToolCall>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subagents: Vec<LiveSubagent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_finished_run: Option<FinishedRun>,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "direction", rename_all = "snake_case")]
pub enum HistoryCursor {
    Latest,
    Before { sequence: i64 },
    After { sequence: i64 },
    Around { sequence: i64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunCompletion {
    pub active_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_event_id: Option<i64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_intermediate: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct HistoryItem {
    pub event_id: i64,
    pub sequence: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<i64>,
    pub message: Message,
    pub bytes: usize,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct HistoryPage {
    pub items: Vec<HistoryItem>,
    pub has_older: bool,
    pub has_newer: bool,
    pub newest: Option<i64>,
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "run_completion_ids"
    )]
    pub runs: BTreeMap<i64, RunCompletion>,
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "run_summary_ids"
    )]
    pub run_summaries: BTreeMap<i64, optimal_core::presentation::diff::RunEditSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub task_lists: Vec<optimal_core::planning::TaskList>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plans: Vec<optimal_core::planning::ImplementationPlan>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub questions: Vec<optimal_core::questions::QuestionCard>,
}

fn run_completion_ids<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<i64, RunCompletion>, D::Error> {
    BTreeMap::<String, RunCompletion>::deserialize(deserializer)?
        .into_iter()
        .map(|(key, info)| {
            let id = key
                .parse()
                .map_err(|_| de::Error::custom("invalid run completion ID"))?;
            Ok((id, info))
        })
        .collect()
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct HistoryState {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_questions: Vec<optimal_core::questions::QuestionCard>,
    #[serde(deserialize_with = "approval_ids")]
    pub pending: BTreeMap<i64, Approval>,
    pub latest_decision: Option<(i64, Decision)>,
    pub durable_status: Option<String>,
    pub prompt_context: Option<PromptContext>,
    pub run_model: Option<String>,
    pub diff_artifact: Option<String>,
    pub latest_diff: Option<(i64, i64)>,
    pub retired_preview: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_run_summary: Option<optimal_core::presentation::diff::RunEditSummary>,
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "run_summary_ids"
    )]
    pub run_summaries: BTreeMap<i64, optimal_core::presentation::diff::RunEditSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_plan: Option<optimal_core::planning::ImplementationPlan>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subagents: Vec<SubagentSummary>,
}

fn run_summary_ids<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<i64, optimal_core::presentation::diff::RunEditSummary>, D::Error> {
    BTreeMap::<String, optimal_core::presentation::diff::RunEditSummary>::deserialize(deserializer)?
        .into_iter()
        .map(|(key, summary)| {
            let id = key
                .parse()
                .map_err(|_| de::Error::custom("invalid run summary ID"))?;
            Ok((id, summary))
        })
        .collect()
}

fn approval_ids<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<i64, Approval>, D::Error> {
    BTreeMap::<String, Approval>::deserialize(deserializer)?
        .into_iter()
        .map(|(key, approval)| {
            let id = key
                .parse()
                .map_err(|_| de::Error::custom("invalid pending approval ID"))?;
            Ok((id, approval))
        })
        .collect()
}

#[derive(Debug, Deserialize, Serialize)]
pub struct SourceLine {
    pub number: usize,
    pub text: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Frame {
    QuestionAnswered {
        card: optimal_core::questions::QuestionCard,
        resume_error: Option<String>,
    },
    Protocol {
        revision: u16,
    },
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
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        store_unavailable: bool,
        models: Vec<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        reasoning_models: BTreeMap<String, ReasoningCapabilities>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        context_windows: BTreeMap<String, u64>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        model_info: BTreeMap<String, optimal_providers::ModelDisplayInfo>,
    },
    ConfiguredProviders {
        providers: Vec<String>,
    },
    Providers {
        providers: Vec<optimal_providers::ProviderInfo>,
        version: u64,
        has_overrides: bool,
    },
    CatalogUpdated {
        version: u64,
    },
    LocalServerStatus {
        status: LocalServerStatus,
    },
    Decision {
        id: i64,
        recorded: Decision,
    },
    ProviderOperation {
        result: optimal_providers::OperationResult,
    },
    ProviderJobs {
        jobs: Vec<optimal_providers::ProviderJob>,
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
    HistoryPage {
        page: HistoryPage,
    },
    HistoryDetail {
        item: HistoryItem,
    },
    WindowStart {
        through: i64,
        page: HistoryPage,
        state: Box<HistoryState>,
    },
    WindowCommit {
        item: HistoryItem,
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
    UndoPreview {
        preview: UndoPreview,
    },
    RunUndone {
        run_id: i64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        reverted_run_ids: Vec<i64>,
    },
    RevertPreview {
        preview: RevertPreview,
    },
    MessageReverted {
        key: SessionKey,
        event_id: i64,
        prompt_text: String,
        through: i64,
    },
    RunTiming {
        run_id: i64,
        info: RunCompletion,
    },
    ContextSnapshot {
        snapshot: ContextSnapshot,
    },
    Suggestion {
        key: SessionKey,
        run_id: i64,
        request_id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
}

pub async fn read<T: de::DeserializeOwned>(
    io: &mut (impl AsyncRead + Unpin),
) -> io::Result<Packet<T>> {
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
    pub event_id: i64,
    pub sequence: i64,
    pub run_id: Option<i64>,
    pub bytes: usize,
    pub message: Message,
}

impl From<HistoryItem> for TranscriptItem {
    fn from(item: HistoryItem) -> Self {
        Self {
            id: item.message.metadata.stream_id.unwrap_or(item.event_id),
            event_id: item.event_id,
            sequence: item.sequence,
            run_id: item.run_id,
            bytes: item.bytes,
            message: item.message,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approval {
    pub id: i64,
    pub operation: ValidatedCall,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptContext {
    pub input_tokens: u64,
    pub window_tokens: Option<u64>,
    pub estimated: bool,
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_hit_ratio: Option<f64>,
}

impl PromptContext {
    pub(crate) fn from_attempt(payload: &serde_json::Value, model: Option<String>) -> Option<Self> {
        let reported = payload["usage"]["prompt_tokens"]
            .as_u64()
            .filter(|&count| count > 0);
        let estimated = payload["estimated_input_tokens"].as_u64();
        let cache_hit_ratio = match (reported, payload["usage"]["cached_input_tokens"].as_u64()) {
            (Some(prompt), Some(cached)) if prompt > 0 => {
                Some((cached as f64 / prompt as f64).clamp(0., 1.))
            }
            _ => None,
        };
        Some(Self {
            input_tokens: reported.or(estimated)?,
            window_tokens: payload["context_window_tokens"]
                .as_u64()
                .filter(|&limit| limit > 0)
                .or_else(|| {
                    (payload["context_limit_fallback"].as_bool() == Some(true))
                        .then_some(optimal_core::model::DEFAULT_CONTEXT_TOKENS)
                }),
            estimated: reported.is_none(),
            model,
            cache_hit_ratio,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContextContributor {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub label: String,
    pub tokens: u64,
    pub is_input: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContextCategoryBreakdown {
    pub category: optimal_core::agent::ContextCategory,
    pub tokens: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub share_pct: f64,
    pub count: usize,
    #[serde(default)]
    pub top_items: Vec<ContextContributor>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContextSetupRow {
    pub id: String,
    pub label: String,
    pub tokens: u64,
    pub share_pct: f64,
    pub estimated: bool,
    #[serde(default)]
    pub items: Vec<optimal_core::agent::ContextSetupItem>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContextTurnPoint {
    pub index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<i64>,
    pub sequence: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub total_tokens: u64,
    pub added_tokens: u64,
    pub category_deltas: [u64; 7],
    pub category_totals: [u64; 7],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_creation_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uncached_tokens: Option<u64>,
    #[serde(default)]
    pub compaction_before: bool,
    #[serde(default)]
    pub estimated: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ContextSnapshot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    pub used_tokens: u64,
    pub local_estimated_tokens: u64,
    #[serde(default)]
    pub calibration_delta: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_tokens: Option<u64>,
    pub estimated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction_threshold_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserve_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_output_tokens: Option<u64>,
    pub cache_reported: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_hit_ratio: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_cache_hit_ratio: Option<f64>,
    pub cached_input_tokens: u64,
    pub uncached_input_tokens: u64,
    pub cache_creation_tokens: u64,
    pub session_total: u64,
    pub setup_total: u64,
    #[serde(default)]
    pub categories: Vec<ContextCategoryBreakdown>,
    #[serde(default)]
    pub setup_rows: Vec<ContextSetupRow>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tool_details: BTreeMap<String, String>,
    #[serde(default)]
    pub timeline: Vec<ContextTurnPoint>,
    pub peak_added_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak_added_index: Option<usize>,
    pub excluded_reasoning_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_checkpoint_through: Option<usize>,
    pub compaction_count: usize,
    pub message_count: usize,
    pub attempt_count: usize,
}

#[derive(Debug, Default)]
pub struct Transcript {
    pub questions: Vec<optimal_core::questions::QuestionCard>,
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
    pub latest_diff_event: Option<(i64, i64)>,
    pub latest_run_summary: Option<optimal_core::presentation::diff::RunEditSummary>,
    pub run_summaries: BTreeMap<i64, optimal_core::presentation::diff::RunEditSummary>,
    pub runs: BTreeMap<i64, RunCompletion>,
    pub task_lists: Vec<optimal_core::planning::TaskList>,
    pub plans: Vec<optimal_core::planning::ImplementationPlan>,
    pub subagents: Vec<SubagentSummary>,
    pub artifacts: BTreeMap<String, String>,
    retired_preview: i64,
    succeeded: bool,
    details: std::collections::VecDeque<(usize, usize)>,
    detail_bytes: usize,
}

impl Transcript {
    pub fn apply_window_state(&mut self, through: i64, state: HistoryState) -> io::Result<()> {
        self.advance(through)?;
        self.pending = state.pending;
        self.questions.retain(|card| {
            card.status != optimal_core::questions::QuestionStatus::Pending
                || state
                    .pending_questions
                    .iter()
                    .any(|pending| pending.id == card.id)
        });
        for card in state.pending_questions {
            self.upsert_question(card);
        }
        self.latest_decision = state.latest_decision;
        self.durable_status = state.durable_status;
        self.prompt_context = state.prompt_context;
        self.run_model = state.run_model;
        self.latest_diff_event = state.latest_diff;
        self.latest_diff = state.latest_diff.map(|(_, id)| id);
        self.latest_run_summary = state.latest_run_summary;
        for (run_id, summary) in state.run_summaries {
            self.run_summaries.insert(run_id, summary);
        }
        if let Some(latest) = &self.latest_run_summary {
            self.run_summaries
                .entry(latest.run_id)
                .or_insert_with(|| latest.clone());
        }
        self.artifacts.clear();
        if let Some(digest) = state.diff_artifact {
            self.artifacts.insert("diff".into(), digest);
        }
        if let Some(plan) = state.active_plan {
            self.upsert_plan(plan);
        }
        self.subagents = state.subagents;
        self.retire(state.retired_preview);
        Ok(())
    }

    pub fn upsert_question(&mut self, card: optimal_core::questions::QuestionCard) {
        match self
            .questions
            .binary_search_by_key(&card.created_sequence, |entry| entry.created_sequence)
        {
            Ok(index) => {
                if self.questions[index].completed_at_ms.is_none() || card.completed_at_ms.is_some()
                {
                    self.questions[index] = card;
                }
            }
            Err(index) => self.questions.insert(index, card),
        }
    }

    pub fn upsert_task_list(&mut self, list: optimal_core::planning::TaskList) -> bool {
        if let Some(existing) = self.task_lists.iter_mut().find(|l| l.id == list.id) {
            if list.last_sequence < existing.last_sequence {
                return false;
            }
            *existing = list;
            return true;
        }
        let pos = self
            .task_lists
            .partition_point(|l| l.created_sequence <= list.created_sequence);
        self.task_lists.insert(pos, list);
        false
    }

    pub fn upsert_plan(&mut self, mut plan: optimal_core::planning::ImplementationPlan) -> bool {
        if let Some(existing) = self.plans.iter_mut().find(|p| p.id == plan.id) {
            if plan.last_sequence < existing.last_sequence {
                return false;
            }
            if plan.content.is_empty() && !existing.content.is_empty() {
                plan.content = std::mem::take(&mut existing.content);
            }
            *existing = plan;
            return true;
        }
        let pos = self
            .plans
            .partition_point(|p| p.created_sequence <= plan.created_sequence);
        self.plans.insert(pos, plan);
        false
    }

    pub fn observe_window_commit(&mut self, item: &TranscriptItem) -> io::Result<bool> {
        if item.sequence <= self.cursor {
            return Ok(false);
        }
        if let Some(id) = item.message.metadata.stream_id {
            self.retire(id);
        }
        if item
            .message
            .content
            .iter()
            .any(|block| matches!(block, Content::ToolResult { result, .. } if has_diff(result)))
        {
            self.latest_diff = Some(item.id);
            self.latest_diff_event = Some((item.sequence, item.event_id));
        }
        self.advance(item.sequence)?;
        Ok(true)
    }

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
            Frame::RunTiming { run_id, info } => {
                self.runs.insert(run_id, info);
            }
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
                message.metadata.continuation = None;
                let id = message.metadata.stream_id.unwrap_or(event.id);
                self.add_item(id, event.id, event.sequence, event.run_id, message);
            }
            "run_started" => {
                self.run_model = event.payload["model"].as_str().map(str::to_owned);
                self.durable_status = Some("running".into());
                self.latest_run_summary = None;
            }
            "run_summary" => {
                if let Ok(summary) = serde_json::from_value::<
                    optimal_core::presentation::diff::RunEditSummary,
                >(event.payload)
                {
                    self.run_summaries.insert(summary.run_id, summary.clone());
                    self.latest_run_summary = Some(summary);
                }
            }
            "run_undone" => {
                if let Some(run_id) = event.payload["run_id"].as_i64() {
                    if let Some(summary) = self.run_summaries.get_mut(&run_id) {
                        summary.undone = true;
                    }
                    if let Some(summary) = &mut self.latest_run_summary
                        && summary.run_id == run_id
                    {
                        summary.undone = true;
                    }
                }
            }
            "run_resumed" => self.durable_status = Some("running".into()),
            "question_updated" => {
                let card = serde_json::from_value(event.payload)
                    .map_err(|_| invalid("invalid question card"))?;
                self.upsert_question(card);
            }
            "model_attempt" => {
                if let Some(context) =
                    PromptContext::from_attempt(&event.payload, self.run_model.clone())
                {
                    self.prompt_context = Some(context);
                }
            }
            "run_waiting_for_resume" => {
                self.durable_status = Some(
                    if event.payload["questions"] == true {
                        QUESTION_CONTINUATION_STATUS
                    } else {
                        APPROVAL_CONTINUATION_STATUS
                    }
                    .into(),
                );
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
            "task_list_updated" => {
                if let Ok(mut list) =
                    serde_json::from_value::<optimal_core::planning::TaskList>(event.payload)
                {
                    list.last_sequence = list.last_sequence.max(event.sequence);
                    self.upsert_task_list(list);
                }
            }
            "plan_updated" => {
                if let Ok(mut plan) = serde_json::from_value::<
                    optimal_core::planning::ImplementationPlan,
                >(event.payload)
                {
                    plan.last_sequence = plan.last_sequence.max(event.sequence);
                    if let Some(preview) = &mut self.preview {
                        preview.plan_draft = None;
                    }
                    self.upsert_plan(plan);
                }
            }
            _ => (),
        }
        self.advance(event.sequence)
    }

    fn add_item(
        &mut self,
        id: i64,
        event_id: i64,
        sequence: i64,
        run_id: Option<i64>,
        message: Message,
    ) {
        for block in &message.content {
            if let Content::ToolResult { result, .. } = block {
                if has_diff(result) {
                    self.latest_diff = Some(id);
                    self.latest_diff_event = Some((sequence, event_id));
                }
                let size = result.to_string().len();
                self.detail_bytes += size;
                self.details.push_back((self.items.len(), size));
            }
        }
        self.items.push(TranscriptItem {
            id,
            event_id,
            sequence,
            run_id,
            message,
            bytes: 0,
        });
        while self.detail_bytes > MAX_DETAIL_BYTES {
            let Some((index, size)) = self.details.pop_front() else {
                break;
            };
            self.detail_bytes -= size;
            for block in &mut self.items[index].message.content {
                if let Content::ToolResult { result, .. } = block {
                    optimal_core::presentation::diff::archive(result);
                }
            }
        }
    }
}

fn has_diff(result: &serde_json::Value) -> bool {
    result["details_have_diff"] == true
        || [
            "/result/diff",
            "/result/staged",
            "/result/unstaged",
            "/result/porcelain",
        ]
        .iter()
        .any(|path| result.pointer(path).is_some())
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

impl ContextSnapshot {
    fn previews(&mut self) -> impl Iterator<Item = &mut Option<String>> {
        self.setup_rows
            .iter_mut()
            .flat_map(|r| &mut r.items)
            .map(|item| &mut item.detail)
            .chain(
                self.categories
                    .iter_mut()
                    .flat_map(|r| &mut r.top_items)
                    .map(|item| &mut item.detail),
            )
    }

    pub fn summary_json(&mut self) -> serde_json::Result<String> {
        let previews: Vec<_> = self.previews().map(Option::take).collect();
        let result = serde_json::to_string_pretty(&self);
        for (slot, preview) in self.previews().zip(previews) {
            *slot = preview;
        }
        result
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
            Some(optimal_core::model::DEFAULT_CONTEXT_TOKENS)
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

    #[test]
    fn inline_plan_directives_work_at_start_middle_and_end_without_false_positives() {
        assert_eq!(
            parse_prompt_directives("/plan"),
            PromptDirectives {
                plan: true,
                text: String::new(),
            }
        );
        assert_eq!(
            parse_prompt_directives("/plan design auth"),
            PromptDirectives {
                plan: true,
                text: "design auth".into(),
            }
        );
        assert_eq!(
            parse_prompt_directives("design auth /plan"),
            PromptDirectives {
                plan: true,
                text: "design auth".into(),
            }
        );
        assert_eq!(
            parse_prompt_directives("part 1 /plan part 2"),
            PromptDirectives {
                plan: true,
                text: "part 1 part 2".into(),
            }
        );
        assert_eq!(
            parse_prompt_directives("part 1\n/plan\npart 2"),
            PromptDirectives {
                plan: true,
                text: "part 1\npart 2".into(),
            }
        );
        assert_eq!(
            parse_prompt_directives("inspect src/plan/mod.rs and https://example.com/plan"),
            PromptDirectives {
                plan: false,
                text: "inspect src/plan/mod.rs and https://example.com/plan".into(),
            }
        );
    }
}
