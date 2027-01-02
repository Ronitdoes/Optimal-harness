use crate::tools::ToolDefinition;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{future::Future, pin::Pin, time::Duration};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
pub const DEFAULT_CONTEXT_TOKENS: u64 = 4_096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    System,
    Developer,
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Content {
    Text { text: String },
    Image { url: String },
    Reasoning { text: String },
    ToolCall(ToolCall),
    ToolResult { call_id: String, result: Value },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MessageMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_ms: Option<u64>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub request_id: Option<String>,
    pub usage: Option<TokenUsage>,
    pub continuation: Option<Value>,
    pub finish_reason: Option<FinishReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hidden: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub subagent: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub plan: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: Vec<Content>,
    #[serde(default, skip_serializing_if = "is_default_metadata")]
    pub metadata: MessageMetadata,
}

fn is_default_metadata(metadata: &MessageMetadata) -> bool {
    *metadata == MessageMetadata::default()
}

impl Message {
    pub fn text(role: Role, text: impl Into<String>) -> Self {
        Self {
            role,
            content: vec![Content::Text { text: text.into() }],
            metadata: MessageMetadata::default(),
        }
    }

    pub fn is_incomplete(&self) -> bool {
        self.role == Role::Assistant && self.metadata.finish_reason == Some(FinishReason::Length)
    }

    pub fn is_user_prompt(&self) -> bool {
        self.role == Role::User && !self.metadata.subagent
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModelCapabilities {
    pub id: String,
    pub supports_tools: bool,
    pub supports_reasoning: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<ReasoningCapabilities>,
    pub input_modalities: Vec<String>,
    pub output_modalities: Vec<String>,
    pub context_tokens: Option<u64>,
    pub max_input_tokens: Option<u64>,
    pub max_output_tokens: Option<u64>,
}

impl ModelCapabilities {
    pub fn accepts_images(&self) -> bool {
        self.input_modalities
            .iter()
            .any(|modality| modality == "image" || modality.starts_with("image/"))
    }

    pub fn validate_reasoning(&self, setting: ReasoningSetting) -> Result<(), ModelError> {
        if setting.is_auto()
            || self
                .reasoning
                .as_ref()
                .is_some_and(|capability| capability.allows(setting))
        {
            return Ok(());
        }
        Err(ModelError::Request(
            "The reasoning setting is unavailable for this model. Refresh the model list or choose Auto.",
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningEffort {
    Max,
    Xhigh,
    High,
    Medium,
    Low,
    Minimal,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningSetting {
    #[default]
    Auto,
    On,
    Off,
    Effort(ReasoningEffort),
}

impl ReasoningSetting {
    pub fn is_auto(&self) -> bool {
        *self == Self::Auto
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReasoningCapabilities {
    pub mandatory: bool,
    pub efforts: Vec<ReasoningEffort>,
    pub default_effort: Option<ReasoningEffort>,
    pub default_enabled: Option<bool>,
}

impl ReasoningCapabilities {
    pub fn allows(&self, setting: ReasoningSetting) -> bool {
        match setting {
            ReasoningSetting::Auto => true,
            ReasoningSetting::On => !self.mandatory && self.efforts.is_empty(),
            ReasoningSetting::Off => !self.mandatory,
            ReasoningSetting::Effort(effort) => self.efforts.contains(&effort),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TokenLimits {
    pub max_context_tokens: Option<u64>,
    pub max_input_tokens: Option<u64>,
    pub max_output_tokens: Option<u64>,
    pub provider_selected_output: bool,
}

impl TokenLimits {
    pub fn validate(&self) -> Result<(), &'static str> {
        if [
            self.max_context_tokens,
            self.max_input_tokens,
            self.max_output_tokens,
        ]
        .contains(&Some(0))
        {
            return Err("Token limits must be positive integers.");
        }
        if self.provider_selected_output && self.max_output_tokens.is_some() {
            return Err("Choose an output token cap or provider-selected output.");
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct ModelRequest<'a> {
    pub model: &'a str,
    pub messages: &'a [Message],
    pub tools: &'a [ToolDefinition],
    pub tool_choice: Option<ToolChoice>,
    pub max_output_tokens: Option<u64>,
    pub reasoning: ReasoningSetting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolChoice {
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    #[serde(default)]
    pub prompt_tokens: u64,
    #[serde(default)]
    pub completion_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_creation_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<serde_json::Number>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelAttempt {
    pub requested_output_tokens: Option<u64>,
    #[serde(default)]
    pub output_limit_source: OutputLimitSource,
    #[serde(default)]
    pub estimated_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window_tokens: Option<u64>,
    #[serde(default)]
    pub context_limit_fallback: bool,
    #[serde(default)]
    pub context_overflow: bool,
    pub usage: Option<TokenUsage>,
    pub finish_reason: Option<FinishReason>,
    #[serde(default)]
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub provider_requests: u32,
    #[serde(default)]
    pub provider_retries: u32,
    #[serde(default)]
    pub outcome: Option<ModelAttemptOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub degeneration_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup_breakdown: Option<crate::agent::ContextSetupSnapshot>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelAttemptOutcome {
    Finished,
    ContextOverflow,
    HttpError,
    ProviderError,
    TransportError,
    Interrupted,
    Cancelled,
    Deadline,
    ProtocolError,
    InvalidRequest,
    Degenerated,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputLimitSource {
    #[default]
    Default,
    Explicit,
    Omitted,
    Recovery,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishReason {
    Stop,
    ToolCalls,
    Length,
    ContentFilter,
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum ModelEvent {
    RequestAttempted,
    Started {
        request_id: Option<String>,
    },
    TextDelta(String),
    ReasoningDelta(String),
    ToolCallStarted {
        index: u32,
        id: String,
        name: String,
    },
    ToolArgumentsDelta {
        index: u32,
        delta: String,
    },
    ContinuationDelta(Value),
    UsageUpdated(TokenUsage),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessError {
    Unauthorized,
    InsufficientCredits,
    Forbidden,
    RateLimited,
    Unavailable,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DegenerationReason {
    SpecialTokenFlood,
    ReplacementCharacters,
    RepetitionLoop,
    ScriptSalad,
    OutputOverrun,
    MultiSignal,
}

impl DegenerationReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SpecialTokenFlood => "special_token_flood",
            Self::ReplacementCharacters => "replacement_characters",
            Self::RepetitionLoop => "repetition_loop",
            Self::ScriptSalad => "script_salad",
            Self::OutputOverrun => "output_overrun",
            Self::MultiSignal => "multi_signal",
        }
    }
}

impl std::fmt::Display for DegenerationReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let label = match self {
            Self::SpecialTokenFlood => "repeated internal special tokens",
            Self::ReplacementCharacters => "repeated invalid replacement characters",
            Self::RepetitionLoop => "sustained repetition loop",
            Self::ScriptSalad => "incoherent multi-script token salad",
            Self::OutputOverrun => "output exceeded configured token cap",
            Self::MultiSignal => "multiple corruption signals",
        };
        f.write_str(label)
    }
}

pub const TERMINAL_WITHOUT_FINISH_REASON: &str = "terminal marker without a finish reason";

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ModelError {
    #[error("provider rejected the request because it exceeds the model's context limit")]
    ContextOverflow,
    #[error("{}", http_error(*status, *kind, *retry_after))]
    Http {
        status: u16,
        kind: AccessError,
        retry_after: Option<Duration>,
    },
    #[error("{}", stream_error(*code))]
    Provider { code: Option<u16> },
    #[error("provider connection failed")]
    Transport,
    #[error("provider stream ended before a clean terminal event")]
    Interrupted,
    #[error("model stream was cancelled")]
    Cancelled,
    #[error(
        "provider returned corrupted output ({0}); no corrupted text was saved, retry or switch models"
    )]
    Degenerated(DegenerationReason),
    #[error("invalid tool call: {0}")]
    InvalidToolCall(&'static str),
    #[error("invalid provider protocol: {0}")]
    Protocol(&'static str),
    #[error("invalid model request: {0}")]
    Request(&'static str),
}

fn http_error(status: u16, kind: AccessError, retry_after: Option<Duration>) -> String {
    if kind == AccessError::RateLimited {
        return rate_limit(retry_after);
    }
    format!("provider HTTP error {status} ({kind:?}, retry after {retry_after:?})")
}

fn stream_error(code: Option<u16>) -> String {
    match code {
        Some(429) => rate_limit(None),
        Some(code) => format!("provider reported a stream error (code {code})"),
        None => "provider reported a stream error without an error code".into(),
    }
}

fn rate_limit(retry_after: Option<Duration>) -> String {
    let wait = retry_after.map_or_else(
        || "Wait a bit and click Retry".into(),
        |delay| {
            let seconds = delay
                .as_secs()
                .saturating_add(u64::from(delay.subsec_nanos() > 0))
                .max(1);
            format!("Wait {seconds}s and click Retry")
        },
    );
    format!("Provider rate limit reached (429). {wait}, or choose another model in Settings.")
}

pub type ModelSink<'a> = dyn FnMut(ModelEvent) -> Result<(), ModelError> + Send + 'a;

pub const MAX_PROVIDER_REQUESTS: u32 = 6;

pub fn transient_provider_status(status: u16) -> bool {
    matches!(status, 408 | 429 | 500 | 502..=504 | 520..=524 | 529)
}

pub struct NativeSummary {
    pub text: String,
    pub signature: String,
    pub usage: Option<TokenUsage>,
}

pub trait ModelProvider: Send + Sync {
    fn supports_native_compaction(&self, _model: &str) -> bool {
        false
    }

    fn compact<'a>(
        &'a self,
        _request: ModelRequest<'a>,
    ) -> BoxFuture<'a, Result<NativeSummary, ModelError>> {
        Box::pin(async { Err(ModelError::Request("Native compaction is unavailable")) })
    }

    fn stream_with_limit<'a>(
        &'a self,
        request: ModelRequest<'a>,
        emit: &'a mut ModelSink<'_>,
        _max_requests: u32,
    ) -> BoxFuture<'a, Result<FinishReason, ModelError>> {
        self.stream(request, emit)
    }

    fn name(&self) -> &str;

    fn capabilities(&self, model: &str) -> Option<&ModelCapabilities>;

    fn allows_provider_selected_output(&self, _model: &str) -> bool {
        false
    }

    fn prefers_compaction_prefix(&self) -> bool {
        false
    }

    fn supports_trailing_feedback(&self) -> bool {
        false
    }

    fn stream<'a>(
        &'a self,
        request: ModelRequest<'a>,
        emit: &'a mut ModelSink<'_>,
    ) -> BoxFuture<'a, Result<FinishReason, ModelError>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_metadata_plan_defaults_false_and_roundtrips() {
        let legacy: MessageMetadata = serde_json::from_str("{}").unwrap();
        assert!(!legacy.plan);
        let serialized_default = serde_json::to_string(&MessageMetadata::default()).unwrap();
        assert!(!serialized_default.contains("plan"));

        let mut msg = Message::text(Role::User, "draft a plan");
        msg.metadata.plan = true;
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("\"plan\":true"));
        let decoded: Message = serde_json::from_str(&json).unwrap();
        assert!(decoded.metadata.plan);
    }
}
