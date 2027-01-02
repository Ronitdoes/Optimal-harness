mod authorization;
mod cancellation;
mod dispatch;
mod evidence;
mod health;
pub use evidence::ToolEvidence;
mod run;
mod stop_conditions;
pub mod suggestion;
mod transitions;
mod turns;
mod validation;
use cancellation::RunFence;
use stop_conditions::*;
use transitions::*;
use validation::is_harness_tool;
mod context;
pub use context::PROJECT_SOURCE;
pub use context::inspector::{
    ContextCategory, ContextSetupItem, ContextSetupSnapshot, MessagePartTokens, MessageTokens,
    classify_tool, compaction_threshold_tokens, context_preview, estimate_message_parts,
    estimate_setup,
};
#[cfg(feature = "test-support")]
pub use context::prepare_fixture;
pub use context::tool_definitions as context_tool_definitions;
mod recovery;
mod response;

use crate::{
    model::{
        Content, FinishReason, Message, ModelAttempt, ModelAttemptOutcome, ModelError, ModelEvent,
        ModelProvider, ModelRequest, ReasoningSetting, Role, TokenLimits, ToolCall, ToolChoice,
    },
    planning::{
        ImplementationPlan, MANAGE_TASKS_TOOL, OpenTaskSummary, SUBMIT_PLAN_TOOL, TaskList,
        compact_plan_result, compact_task_list_result, parse_plan_command, parse_task_command,
    },
    questions::{ASK_USER, QuestionForm},
    session::{
        BatchCall, BoundCall, CallState, CallUpdate, CorrectionKind, PrematureStopGateEvent,
        RunSpec, RunStatus, SessionError, SessionStore, ToolBatch, ToolDispatch, tool_message,
    },
    tools::{
        Decision, ToolDefinition, ToolError, ToolFailureCode, ToolOutcome, ToolPolicy,
        ToolRegistry, ValidatedCall, diagnostic_name,
    },
};
use context::{Budget, Prompt, Rejected};
use response::Response;
use std::{collections::BTreeSet, future::Future, time::Duration};
use tokio::{sync::mpsc, time::Instant};
use tokio_util::sync::CancellationToken;

const WALL_TIME: &str = "wall time";
const FINAL_ANSWER_GRACE: Duration = Duration::from_secs(45);
const MAX_PREMATURE_STOP_REMINDERS: usize = 2;
const MAX_TOTAL_PREMATURE_STOP_REMINDERS: usize = 6;
const MAX_EMPTY_STOP_RETRIES: usize = 2;
const MAX_OPEN_TASK_EXAMPLE_BYTES: usize = 160;
const EMPTY_STOP_INSTRUCTION: &str = concat!(
    "Your previous response contained no visible text or tool calls. ",
    "Continue with the required tool call(s) or provide a complete text response."
);
const WALL_TIME_WARNING: &str = "The run reached its time limit before a final answer was available. Send a follow-up to resume from the saved conversation.";
const MAX_IDENTICAL_TOOL_BATCHES: usize = 3;
const TOOL_LOOP_LIMIT: &str = "tool_call_loop";

#[derive(Default)]
struct RepeatGuard {
    signature: Option<Vec<String>>,
    count: usize,
}

impl RepeatGuard {
    fn observe(&mut self, signature: Option<Vec<String>>) -> usize {
        let Some(signature) = signature else {
            self.signature = None;
            self.count = 0;
            return 0;
        };
        if self.signature.as_ref() == Some(&signature) {
            self.count += 1;
        } else {
            self.signature = Some(signature);
            self.count = 1;
        }
        self.count
    }

    fn reset(&mut self) {
        *self = Self::default();
    }
}

enum FinalAnswer {
    Deadline,
    NoToolsOffered,
    Rejections,
}

#[derive(Default)]
struct StopGateState {
    consecutive_reminders: usize,
    total_reminders: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    Idle,
    PreparingContext,
    WaitingForModel,
    StreamingResponse,
    ValidatingTools,
    AwaitingApproval,
    WaitingForUser,
    ExecutingTools,
    RecordingResults,
    Completed,
    Cancelled,
    Failed,
    Interrupted,
    LimitReached,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelOutcome {
    Finished(FinishReason),
    Failed(ModelError),
}

#[derive(Debug, Clone, Copy)]
pub enum RunEvent<'a> {
    State(RunState),
    Compacting {
        chunk: usize,
        total: usize,
    },
    TextDelta(&'a str),
    ReasoningDelta(&'a str),
    PreviewStarted {
        id: i64,
    },
    ModelEnded(&'a ModelOutcome),
    ToolBatchRejected {
        proposal: &'a crate::session::RejectedProposal,
        notice: &'a str,
    },
    ApprovalRequested {
        id: i64,
        call: &'a ValidatedCall,
    },
    QuestionsRequested {
        id: i64,
        form: &'a QuestionForm,
    },
    FinalMessage(&'a Message),
    ToolStarted {
        call: &'a ValidatedCall,
    },
    ToolOutput {
        call_id: &'a str,
        stdout: &'a str,
        stderr: &'a str,
    },
    ToolFinished {
        call_id: &'a str,
    },
    ToolResult {
        call_id: &'a str,
        name: &'a str,
        result: &'a serde_json::Value,
    },
    PlanDrafting {
        title: Option<&'a str>,
    },
    TaskListUpdated(&'a TaskList),
    PlanUpdated(&'a ImplementationPlan),
}

#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error("Planning ended without an approval-ready plan or a completed discussion.")]
    IncompletePlan,
    #[error("{0}")]
    ToolRecoveryStopped(&'static str),
    #[error("run cancelled")]
    Cancelled,
    #[error("run suspended while waiting for user answers")]
    SuspendedForUser,
    #[error("run limit reached: {0}")]
    Limit(&'static str),
    #[error("model is not in the provider catalog")]
    UnknownModel,
    #[error("no user message to resume")]
    EmptySession,
    #[error(transparent)]
    Model(ModelError),
    #[error("Response ended early. Continue from saved results.")]
    Truncated,
    #[error("model response was filtered")]
    Filtered,
    #[error("unsupported model finish reason")]
    UnsupportedFinish,
    #[error("invalid run state transition from {from:?} to {to:?}")]
    InvalidTransition { from: RunState, to: RunState },
    #[error("Tool `{tool}` rejected: {source}")]
    Tool { tool: String, source: ToolError },
    #[error(transparent)]
    Session(#[from] SessionError),
}

impl From<ModelError> for RunError {
    fn from(error: ModelError) -> Self {
        match error {
            ModelError::Cancelled => Self::Cancelled,
            error => Self::Model(error),
        }
    }
}

#[derive(Debug)]
pub struct RunReport {
    pub evidence: Vec<ToolEvidence>,
    pub state: RunState,
    pub model_outcome: Option<ModelOutcome>,
    pub result: Result<(), RunError>,
}

#[derive(Debug, Clone)]
pub struct RunLimits {
    pub compact_only: bool,
    pub tokens: TokenLimits,
    pub reasoning: ReasoningSetting,
    pub wall_time: Duration,
    pub expect_plan_submission: bool,
    pub expect_task_list: bool,
    pub expect_task_list_before_tools: bool,
}

impl Default for RunLimits {
    fn default() -> Self {
        Self {
            tokens: TokenLimits::default(),
            compact_only: false,
            reasoning: ReasoningSetting::Auto,
            wall_time: Duration::MAX,
            expect_plan_submission: false,
            expect_task_list: false,
            expect_task_list_before_tools: false,
        }
    }
}

#[derive(Clone)]
pub struct RunInput {
    pub steering: mpsc::Sender<String>,
    pub follow_ups: mpsc::Sender<String>,
    pub suspend: CancellationToken,
}

pub struct RunQueue {
    steering: mpsc::Receiver<String>,
    follow_ups: mpsc::Receiver<String>,
    suspend: CancellationToken,
}

impl RunQueue {
    pub fn new() -> (RunInput, Self) {
        let (steer, steering) = mpsc::channel(16);
        let (follow_up, follow_ups) = mpsc::channel(16);
        let suspend = CancellationToken::new();
        (
            RunInput {
                steering: steer,
                follow_ups: follow_up,
                suspend: suspend.clone(),
            },
            Self {
                steering,
                follow_ups,
                suspend,
            },
        )
    }

    pub fn next_follow_up(&mut self) -> Option<String> {
        self.follow_ups.try_recv().ok()
    }

    fn take_steering(&mut self) -> Vec<Message> {
        let mut messages = Vec::new();
        for _ in 0..self.steering.len() {
            if let Ok(text) = self.steering.try_recv() {
                messages.push(Message::text(Role::User, text));
            }
        }
        messages
    }
}

pub struct Agent<'a> {
    pub provider: &'a dyn ModelProvider,
    pub tools: &'a dyn ToolRegistry,
    pub policy: &'a dyn ToolPolicy,
    pub model: &'a str,
    pub instructions: &'a [Message],
    pub limits: RunLimits,
}

struct Run<'a> {
    state: RunState,
    model_outcome: Option<ModelOutcome>,
    emit: &'a mut (dyn FnMut(RunEvent<'_>) + Send),
    fence: RunFence,
    reads: ReadProgress,
    consecutive_sleeps: usize,
    repeats: RepeatGuard,
    evidence: evidence::Ledger,
    partial: Option<Message>,
    pending_attempt: Option<ModelAttempt>,
    task_start: Option<usize>,
    reasoning: ReasoningSetting,
    premature_stop_exhausted: bool,
    requests_remaining: u32,
    projection: Option<context::Projection>,
}

#[derive(Default)]
struct ReadProgress {
    seen: BTreeSet<(String, String, u64, u64, u64)>,
    repeated_batches: usize,
}

impl ReadProgress {
    fn is_reread(&mut self, call: &ValidatedCall, outcome: &ToolOutcome) -> bool {
        if call.name() != "read_file" {
            return false;
        }
        let ToolOutcome::Success { result } = outcome else {
            return false;
        };
        let (Some(path), Some(revision), Some(lines)) = (
            result["path"].as_str(),
            result["revision"].as_str(),
            result["lines"].as_array(),
        ) else {
            return false;
        };
        let first = lines.first().and_then(|line| line["number"].as_u64());
        let last = lines.last().and_then(|line| line["number"].as_u64());
        let range = match (first, last) {
            (Some(first), Some(last)) if first <= last => (first, last),
            (None, None) if lines.is_empty() => (
                call.arguments()
                    .get("start_line")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(1),
                0,
            ),
            _ => return false,
        };
        !self.seen.insert((
            path.replace('\\', "/").to_ascii_lowercase(),
            revision.to_owned(),
            range.0,
            range.1,
            call.arguments()
                .get("byte_offset")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0),
        ))
    }
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn default_run_can_wait_past_ten_minutes_and_still_be_cancelled() {
        let cancel = CancellationToken::new();
        let fence = RunFence::new(&cancel, RunLimits::default().wall_time);
        fence
            .wait(tokio::time::sleep(Duration::from_secs(660)))
            .await
            .unwrap();
        assert!(!fence.expired());
        let trigger = async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            cancel.cancel();
        };
        let (result, ()) = tokio::join!(fence.wait(std::future::pending::<()>()), trigger);
        assert!(matches!(result, Err(RunError::Cancelled)));
    }

    #[test]
    fn invalid_transition_leaves_the_state_and_event_stream_intact() {
        let mut state = RunState::Idle;
        let result = transition(
            &mut state,
            &mut |_| panic!("unexpected state event"),
            RunState::ExecutingTools,
        );
        assert!(matches!(
            result,
            Err(RunError::InvalidTransition {
                from: RunState::Idle,
                to: RunState::ExecutingTools,
            })
        ));
        assert_eq!(state, RunState::Idle);
    }

    #[test]
    fn premature_stop_instruction_sanitizes_and_bounds_task_examples() {
        use crate::planning::{OpenTask, TaskStatus};

        let long_utf8 = format!("Line1\nLine2\t\x1b[31m {}", "é".repeat(120));
        let summary = OpenTaskSummary {
            pending: 8,
            in_progress: 1,
            examples: vec![OpenTask {
                status: TaskStatus::InProgress,
                description: long_utf8,
                ..Default::default()
            }],
            ..Default::default()
        };
        let prompt = premature_stop_instruction(&summary);
        assert!(prompt.contains("9 open task(s) (8 pending, 1 in progress)"));
        assert!(prompt.contains("[in_progress] \"Line1 Line2 [31m "));
        assert!(prompt.contains("...\""));
        assert!(prompt.contains("(+8 more)"));
        assert!(!prompt.contains('\n'));
        assert!(!prompt.contains('\x1b'));
    }
}
