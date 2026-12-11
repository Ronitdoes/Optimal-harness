mod context;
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
const MAX_PARSE_CORRECTIONS: usize = 2;
const MAX_PREMATURE_STOP_REMINDERS: usize = 2;
const MAX_TOTAL_PREMATURE_STOP_REMINDERS: usize = 6;
const MAX_EMPTY_STOP_RETRIES: usize = 2;
const MAX_OPEN_TASK_EXAMPLE_BYTES: usize = 160;
const EMPTY_STOP_INSTRUCTION: &str = concat!(
    "Your previous response contained no visible text or tool calls. ",
    "Continue with the required tool call(s) or provide a complete text response."
);
const WALL_TIME_WARNING: &str = "The run reached its time limit before a final answer was available. Send a follow-up to resume from the saved conversation.";

enum FinalAnswer {
    Deadline,
    NoToolsOffered,
}

#[derive(Default)]
struct StopGateState {
    tool_batches_executed: usize,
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
    TextDelta(&'a str),
    ReasoningDelta(&'a str),
    PreviewStarted {
        id: i64,
    },
    ModelEnded(&'a ModelOutcome),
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
    pub state: RunState,
    pub model_outcome: Option<ModelOutcome>,
    pub result: Result<(), RunError>,
}

#[derive(Debug, Clone)]
pub struct RunLimits {
    pub tokens: TokenLimits,
    pub reasoning: ReasoningSetting,
    /// Use `Duration::MAX` to run without an overall deadline.
    pub wall_time: Duration,
    /// Expect `submit_plan` in this run once investigation tool batches have started.
    pub expect_plan_submission: bool,
    /// Expect an execution task list (`manage_tasks`) when starting an approved plan.
    pub expect_task_list: bool,
}

impl Default for RunLimits {
    fn default() -> Self {
        Self {
            tokens: TokenLimits::default(),
            reasoning: ReasoningSetting::Auto,
            wall_time: Duration::MAX,
            expect_plan_submission: false,
            expect_task_list: false,
        }
    }
}

#[derive(Clone)]
pub struct RunInput {
    pub steering: mpsc::Sender<String>,
    pub follow_ups: mpsc::Sender<String>,
    pub(crate) suspend: CancellationToken,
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
        // A producer writing concurrently cannot keep a run at this boundary indefinitely.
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

impl Agent<'_> {
    /// Pass no prompt to resume the current conversation or suspended approval.
    pub async fn run(
        &self,
        store: &mut dyn SessionStore,
        queue: &mut RunQueue,
        prompt: Option<String>,
        cancellation: &CancellationToken,
        emit: impl FnMut(RunEvent<'_>) + Send,
    ) -> RunReport {
        self.run_message(
            store,
            queue,
            prompt.map(|text| Message::text(Role::User, text)),
            cancellation,
            emit,
        )
        .await
    }

    pub(crate) async fn run_message(
        &self,
        store: &mut dyn SessionStore,
        queue: &mut RunQueue,
        prompt: Option<Message>,
        cancellation: &CancellationToken,
        mut emit: impl FnMut(RunEvent<'_>) + Send,
    ) -> RunReport {
        let mut run = Run {
            state: RunState::Idle,
            model_outcome: None,
            emit: &mut emit,
            fence: RunFence::new(cancellation, self.limits.wall_time),
            reads: ReadProgress::default(),
            partial: None,
            task_start: None,
            reasoning: self.limits.reasoning,
            premature_stop_exhausted: false,
        };
        let _cancel_on_exit = run.fence.cancellation.clone().drop_guard();
        let mut spec = RunSpec {
            provider: self.provider.name().into(),
            model: self.model.into(),
            scope: self.policy.approval_scope(),
            reasoning: self.limits.reasoning,
        };
        let resume = prompt.is_none();
        let beginning = async {
            if resume
                && let Some(saved) = store.suspended_spec().await?
                && spec.same_binding(&saved)
            {
                spec.reasoning = saved.reasoning;
            }
            if !spec.reasoning.is_auto() {
                self.provider
                    .capabilities(self.model)
                    .ok_or(RunError::UnknownModel)?
                    .validate_reasoning(spec.reasoning)?;
            }
            run.reasoning = spec.reasoning;
            Ok::<_, RunError>(store.begin(spec, resume).await?)
        }
        .await;
        let result = match beginning {
            Ok(resumed) => {
                let result = self
                    .run_turns(store, queue, prompt, resumed, &mut run)
                    .await
                    .and_then(|message| {
                        check_transition(run.state, RunState::Completed)?;
                        Ok(message)
                    });
                run.fence.cancellation.cancel();
                let status = status_for(&result);
                let message = match &result {
                    Ok(message) => Some(message),
                    Err(RunError::Truncated) => run.partial.as_ref(),
                    _ => None,
                };
                let saved = if matches!(&result, Err(RunError::SuspendedForUser)) {
                    store.park_questions().await
                } else {
                    store
                        .finish_run(status, message.cloned(), !run.premature_stop_exhausted)
                        .await
                };
                match saved {
                    Ok(()) => {
                        if let Some(message) = message {
                            (run.emit)(RunEvent::FinalMessage(message));
                        }
                        result.map(drop)
                    }
                    Err(error) => Err(error.into()),
                }
            }
            Err(error) => Err(error),
        };
        run.fence.cancellation.cancel();
        let state = match &result {
            Ok(()) => RunState::Completed,
            Err(RunError::Cancelled) => RunState::Cancelled,
            Err(RunError::SuspendedForUser) => RunState::WaitingForUser,
            Err(RunError::Limit(_)) => RunState::LimitReached,
            Err(RunError::Model(ModelError::Interrupted)) => RunState::Interrupted,
            Err(_) => RunState::Failed,
        };
        // Completion was checked before committing the final message. Failure
        // states can be published from any stage, including a failed begin.
        (run.emit)(RunEvent::State(state));
        self.tools.finish_run().await;
        RunReport {
            state,
            model_outcome: run.model_outcome,
            result,
        }
    }

    async fn run_turns(
        &self,
        store: &mut dyn SessionStore,
        queue: &mut RunQueue,
        prompt: Option<Message>,
        resumed: Option<ToolBatch>,
        run: &mut Run<'_>,
    ) -> Result<Message, RunError> {
        if let Some(message) = prompt {
            run.task_start = Some(store.history().len());
            store.append(vec![message]).await?;
        }
        let capabilities = self
            .provider
            .capabilities(self.model)
            .ok_or(RunError::UnknownModel)?;
        let tools = if capabilities.supports_tools {
            self.tools.definitions()
        } else {
            &[]
        };
        self.limits.tokens.validate().map_err(ModelError::Request)?;
        if tools.iter().any(|tool| tool.name == context::READ_OUTPUT) {
            return Err(ModelError::Request("read_tool_output is reserved by the session").into());
        }
        let budget = Budget::resolve(
            &self.limits,
            capabilities,
            self.provider.allows_provider_selected_output(self.model),
        );

        let mut gate = StopGateState::default();
        if let Some(batch) = resumed {
            run.transition(RunState::ValidatingTools)?;
            let mut resume_tools = tools.to_vec();
            if capabilities.supports_tools
                && batch
                    .calls
                    .iter()
                    .any(|call| call.bound.call.name() == context::READ_OUTPUT)
            {
                resume_tools.push(context::read_output_definition());
            }
            let calls = self.bind_calls(&batch.assistant, &resume_tools)?;
            if !calls
                .iter()
                .eq(batch.calls.iter().map(|entry| &entry.bound))
            {
                return Err(SessionError(
                    "suspended tool arguments or approval requirements changed".into(),
                )
                .into());
            }
            match run
                .execute_batch(self.tools, self.policy, store, batch, &queue.suspend)
                .await
            {
                Ok(()) => gate.tool_batches_executed += 1,
                Err(RunError::Limit(WALL_TIME)) => (),
                Err(error) => return Err(error),
            }
        }

        let mut recovering_length = false;
        let mut length_recovery_used = false;
        let mut tool_correction_used = false;
        let mut parse_corrections_used = 0usize;
        let mut empty_stop_retries_used = 0usize;
        let mut tool_correction: Option<String> = None;
        loop {
            let wall_time_reached = match run.fence.check() {
                Ok(()) => false,
                Err(RunError::Limit(WALL_TIME)) => true,
                Err(error) => return Err(error),
            };
            // A deadline reached during context preparation can re-enter this
            // loop to request a final answer with tools disabled.
            if run.state != RunState::PreparingContext {
                run.transition(RunState::PreparingContext)?;
            }
            let steering = queue.take_steering();
            if !steering.is_empty() {
                store.append(steering).await?;
            }
            if !store
                .history()
                .iter()
                .any(|message| message.role == Role::User)
            {
                return Err(RunError::EmptySession);
            }
            if wall_time_reached {
                return self
                    .finish_with_text(store, run, tools, budget, FinalAnswer::Deadline)
                    .await;
            }
            let instruction = if recovering_length {
                Some(concat!(
                    "The previous response hit its output limit. Give a shorter answer using ",
                    "the conversation and completed tool results. State what remains unfinished."
                ))
            } else if run.reads.repeated_batches >= 2 {
                Some(concat!(
                    "The last two tool batches only reread file pages already seen. ",
                    "Reuse those results and only call tools for new evidence."
                ))
            } else {
                None
            };
            let offered_tools = if recovering_length { &[] } else { tools };
            let correction = tool_correction.take();
            let instructions = if let Some(instruction) = correction.as_deref().or(instruction) {
                let mut instructions = self.instructions.to_vec();
                instructions.push(Message::text(Role::System, instruction));
                std::borrow::Cow::Owned(instructions)
            } else {
                std::borrow::Cow::Borrowed(self.instructions)
            };
            let prompt = Prompt {
                provider: self.provider.name(),
                model: self.model,
                instructions: &instructions,
                tools: offered_tools,
                choice: None,
                retrieval: capabilities.supports_tools && !recovering_length,
                task_start: run.task_start,
                reasoning: run.reasoning,
            };
            let (mut assistant, reason, offered_tools) = match run
                .request_turn(self.provider, store, &prompt, budget, run.fence.deadline)
                .await
            {
                Ok(turn) => turn,
                Err(RunError::Limit(WALL_TIME)) => continue,
                Err(RunError::Limit("context tokens")) if run.fence.expired() => {
                    return self
                        .finish_with_text(store, run, tools, budget, FinalAnswer::Deadline)
                        .await;
                }
                Err(error) => return Err(error),
            };
            if run.fence.cancellation.is_cancelled() {
                return Err(RunError::Cancelled);
            }

            let calls: Vec<_> = assistant
                .content
                .iter()
                .filter_map(|block| match block {
                    Content::ToolCall(call) => Some(call),
                    _ => None,
                })
                .collect();
            match reason {
                FinishReason::Stop if calls.is_empty() => {
                    if !queue.steering.is_empty() {
                        store.append(vec![assistant]).await?;
                        if recovering_length {
                            recovering_length = false;
                            run.partial = None;
                        }
                        continue;
                    }
                    if !has_visible_text(&assistant) {
                        if !run.fence.expired() && empty_stop_retries_used < MAX_EMPTY_STOP_RETRIES
                        {
                            empty_stop_retries_used += 1;
                            tool_correction = Some(EMPTY_STOP_INSTRUCTION.into());
                            continue;
                        }
                        return Err(if recovering_length {
                            RunError::Truncated
                        } else {
                            ModelError::Interrupted.into()
                        });
                    }
                    if let Some(instruction) = self
                        .evaluate_stop_gate(
                            store,
                            run,
                            &offered_tools,
                            recovering_length,
                            &mut gate,
                        )
                        .await?
                    {
                        store.append(vec![assistant]).await?;
                        tool_correction = Some(instruction);
                        continue;
                    }
                    return Ok(assistant);
                }
                FinishReason::ToolCalls if run.fence.expired() => continue,
                FinishReason::ToolCalls if calls.is_empty() => {
                    return Err(ModelError::Protocol("tool finish without offered calls").into());
                }
                // Steering received while streaming can supersede a proposed batch before approval.
                FinishReason::ToolCalls if !queue.steering.is_empty() => continue,
                FinishReason::ToolCalls if offered_tools.is_empty() => {
                    return self
                        .finish_with_text(store, run, &[], budget, FinalAnswer::NoToolsOffered)
                        .await;
                }
                FinishReason::ToolCalls => {
                    run.transition(RunState::ValidatingTools)?;
                    let calls = match self.bind_calls(&assistant, &offered_tools) {
                        Ok(calls) => calls,
                        Err(
                            error @ RunError::Tool {
                                source: ToolError::InvalidJson { .. },
                                ..
                            },
                        ) if parse_corrections_used < MAX_PARSE_CORRECTIONS
                            && store.claim_tool_correction(CorrectionKind::Parse).await? =>
                        {
                            parse_corrections_used += 1;
                            tool_correction = Some(format!(
                                "The entire previous tool batch was rejected before any approval or execution. \
                                 {error}. Re-emit the complete tool batch as valid JSON objects using only \
                                 currently offered tools and fields, or answer with text explaining what could \
                                 not be verified. Continue from completed tool results and avoid repeating \
                                 earlier completed actions."
                            ));
                            continue;
                        }
                        Err(error @ RunError::Tool { .. })
                            if !matches!(
                                error,
                                RunError::Tool {
                                    source: ToolError::InvalidJson { .. },
                                    ..
                                }
                            ) && !tool_correction_used
                                && store.claim_tool_correction(CorrectionKind::Schema).await? =>
                        {
                            tool_correction_used = true;
                            tool_correction = Some(format!(
                                "The entire previous tool batch was rejected before any approval or execution. \
                                 {error}. Correct the batch using tools currently offered, or answer with text \
                                 and explain any verification you could not perform. \
                                 Continue from completed tool results and avoid repeating completed actions."
                            ));
                            continue;
                        }
                        Err(error) => return Err(error),
                    };
                    let batch = store.propose(assistant, calls).await?;
                    match run
                        .execute_batch(self.tools, self.policy, store, batch, &queue.suspend)
                        .await
                    {
                        Ok(()) => {
                            gate.tool_batches_executed += 1;
                            gate.consecutive_reminders = 0;
                        }
                        Err(RunError::Limit(WALL_TIME)) => (),
                        Err(error) => return Err(error),
                    }
                }
                FinishReason::Stop => {
                    return Err(ModelError::Protocol("stop contained tool calls").into());
                }
                FinishReason::Length => {
                    assistant.content.retain(
                        |part| matches!(part, Content::Text { text } if !text.trim().is_empty()),
                    );
                    assistant.metadata.continuation = None;
                    if !assistant.content.is_empty() {
                        run.partial = Some(assistant);
                    }
                    if length_recovery_used {
                        return Err(RunError::Truncated);
                    }
                    recovering_length = true;
                    length_recovery_used = true;
                }
                FinishReason::ContentFilter => return Err(RunError::Filtered),
                FinishReason::Unknown(_) => return Err(RunError::UnsupportedFinish),
            }
        }
    }

    async fn finish_with_text(
        &self,
        store: &mut dyn SessionStore,
        run: &mut Run<'_>,
        tools: &[ToolDefinition],
        budget: Budget,
        final_answer: FinalAnswer,
    ) -> Result<Message, RunError> {
        if matches!(final_answer, FinalAnswer::NoToolsOffered) {
            run.transition(RunState::PreparingContext)?;
        }
        let (deadline, instruction, fallback) = match final_answer {
            FinalAnswer::Deadline => (
                run.fence
                    .deadline
                    .and_then(|deadline| deadline.checked_add(FINAL_ANSWER_GRACE)),
                concat!(
                    "The run has reached its time limit and tools are disabled. ",
                    "Do not call any tools. Answer with text only. Summarize your findings ",
                    "from the conversation and completed tool results, and state what remains unfinished."
                ),
                WALL_TIME_WARNING,
            ),
            FinalAnswer::NoToolsOffered => (
                run.fence.deadline,
                concat!(
                    "No tools were available for the previous model turn. Answer with text only, ",
                    "using the conversation and completed tool results. State what remains unfinished."
                ),
                "No tools were available for this turn. Send a follow-up to continue from the saved conversation.",
            ),
        };
        let mut instructions = self.instructions.to_vec();
        instructions.push(Message::text(Role::System, instruction));
        let mut offered_tools = tools;
        loop {
            let prompt = Prompt {
                provider: self.provider.name(),
                model: self.model,
                instructions: &instructions,
                tools: offered_tools,
                choice: (!offered_tools.is_empty()).then_some(ToolChoice::None),
                retrieval: false,
                task_start: run.task_start,
                reasoning: run.reasoning,
            };
            let (mut message, reason) = match run
                .request_turn(self.provider, store, &prompt, budget, deadline)
                .await
            {
                Ok((message, reason, _)) => (message, reason),
                Err(RunError::Limit("context tokens")) => break,
                Err(RunError::Model(
                    ModelError::Http {
                        status: 400 | 404 | 422,
                        ..
                    }
                    | ModelError::Provider {
                        code: Some(400 | 404 | 422),
                    },
                )) if !offered_tools.is_empty() => {
                    // A provider may reject tool_choice=none even though it accepts tools.
                    offered_tools = &[];
                    run.transition(RunState::PreparingContext)?;
                    continue;
                }
                Err(RunError::Limit(WALL_TIME) | RunError::Model(_)) => break,
                Err(error) => return Err(error),
            };
            if run.fence.cancellation.is_cancelled() {
                return Err(RunError::Cancelled);
            }
            if matches!(reason, FinishReason::Stop | FinishReason::Length)
                || (reason == FinishReason::ToolCalls
                    && matches!(final_answer, FinalAnswer::Deadline))
            {
                message.content.retain(
                    |part| matches!(part, Content::Text { text } if !text.trim().is_empty()),
                );
                message.metadata.continuation = None;
                if !message.content.is_empty() {
                    if reason != FinishReason::Length {
                        message.metadata.finish_reason = Some(FinishReason::Stop);
                    }
                    return Ok(message);
                }
            }
            if reason != FinishReason::ToolCalls || offered_tools.is_empty() {
                break;
            }
            offered_tools = &[];
            run.transition(RunState::PreparingContext)?;
        }
        if run.fence.cancellation.is_cancelled() {
            return Err(RunError::Cancelled);
        }
        Ok(Message::text(Role::Assistant, fallback))
    }

    async fn evaluate_stop_gate(
        &self,
        store: &mut dyn SessionStore,
        run: &mut Run<'_>,
        offered_tools: &[ToolDefinition],
        recovering_length: bool,
        gate: &mut StopGateState,
    ) -> Result<Option<String>, RunError> {
        let offers_tasks = offered_tools
            .iter()
            .any(|tool| tool.name == MANAGE_TASKS_TOOL);
        let offers_plan = offered_tools
            .iter()
            .any(|tool| tool.name == SUBMIT_PLAN_TOOL);
        let open_tasks = store.current_run_open_tasks().await?;
        let has_open_tasks = open_tasks.as_ref().is_some_and(|s| s.total() > 0);
        let missing_plan = self.limits.expect_plan_submission
            && offers_plan
            && gate.tool_batches_executed > 0
            && store.current_run_has_plan().await? == Some(false);
        let missing_task_list = self.limits.expect_task_list
            && offers_tasks
            && gate.tool_batches_executed == 0
            && store.current_run_has_task_list().await? == Some(false);

        let (pending, in_progress, from_prior_run) =
            open_tasks.as_ref().map_or((0, 0, false), |summary| {
                (summary.pending, summary.in_progress, summary.from_prior_run)
            });

        let make_event =
            |action: &str, reason: &str, consecutive: usize, total: usize| PrematureStopGateEvent {
                action: action.into(),
                reason: reason.into(),
                open_pending: pending,
                open_in_progress: in_progress,
                from_prior_run,
                consecutive_reminders: consecutive,
                total_reminders: total,
            };

        if !has_open_tasks && !missing_plan && !missing_task_list {
            return Ok(None);
        }

        if recovering_length {
            store
                .record_premature_stop_gate(make_event(
                    "accepted",
                    "length_recovery",
                    gate.consecutive_reminders,
                    gate.total_reminders,
                ))
                .await?;
            return Ok(None);
        }
        if run.fence.expired() {
            store
                .record_premature_stop_gate(make_event(
                    "accepted",
                    "deadline_expired",
                    gate.consecutive_reminders,
                    gate.total_reminders,
                ))
                .await?;
            return Ok(None);
        }
        if has_open_tasks && !offers_tasks {
            store
                .record_premature_stop_gate(make_event(
                    "accepted",
                    "tools_unavailable",
                    gate.consecutive_reminders,
                    gate.total_reminders,
                ))
                .await?;
            return Ok(None);
        }

        if gate.consecutive_reminders < MAX_PREMATURE_STOP_REMINDERS
            && gate.total_reminders < MAX_TOTAL_PREMATURE_STOP_REMINDERS
        {
            gate.consecutive_reminders += 1;
            gate.total_reminders += 1;
            let (reason, instruction) = if let Some(summary) = open_tasks.filter(|s| s.total() > 0)
            {
                let reason = if summary.from_prior_run {
                    "open_tasks_prior_run"
                } else {
                    "open_tasks_current_run"
                };
                (reason, premature_stop_instruction(&summary))
            } else if missing_plan {
                ("missing_plan_submission", missing_plan_instruction())
            } else {
                (
                    "missing_execution_task_list",
                    missing_task_list_instruction(),
                )
            };
            store
                .record_premature_stop_gate(make_event(
                    "rescued",
                    reason,
                    gate.consecutive_reminders,
                    gate.total_reminders,
                ))
                .await?;
            return Ok(Some(instruction));
        }

        run.premature_stop_exhausted = true;
        store
            .record_premature_stop_gate(make_event(
                "accepted",
                "budget_exhausted",
                gate.consecutive_reminders,
                gate.total_reminders,
            ))
            .await?;
        Ok(None)
    }

    fn bind_calls(
        &self,
        assistant: &Message,
        tools: &[ToolDefinition],
    ) -> Result<Vec<BoundCall>, RunError> {
        let calls: Vec<_> = assistant
            .content
            .iter()
            .filter_map(|block| match block {
                Content::ToolCall(call) => Some(call),
                _ => None,
            })
            .collect();
        Ok(Run::validate_calls(&calls, tools, self.policy)?
            .into_iter()
            .map(|call| BoundCall {
                manual: !is_harness_tool(call.name()) && self.policy.requires_approval(&call),
                call,
            })
            .collect())
    }
}

fn is_harness_tool(name: &str) -> bool {
    matches!(
        name,
        context::READ_OUTPUT | MANAGE_TASKS_TOOL | SUBMIT_PLAN_TOOL | ASK_USER
    )
}

fn status_for(result: &Result<Message, RunError>) -> RunStatus {
    match result {
        Ok(_) => RunStatus::Completed,
        Err(RunError::Cancelled) => RunStatus::Cancelled,
        Err(RunError::Limit(_)) => RunStatus::LimitReached,
        Err(RunError::Truncated) => RunStatus::Truncated,
        Err(RunError::Model(ModelError::Interrupted)) => RunStatus::Interrupted,
        Err(_) => RunStatus::Failed,
    }
}

struct RunFence {
    cancellation: CancellationToken,
    deadline: Option<Instant>,
}

impl RunFence {
    fn new(cancellation: &CancellationToken, wall_time: Duration) -> Self {
        Self {
            cancellation: cancellation.child_token(),
            deadline: Instant::now().checked_add(wall_time),
        }
    }

    fn expired(&self) -> bool {
        self.deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
    }

    fn check(&self) -> Result<(), RunError> {
        self.check_until(self.deadline)
    }

    fn check_until(&self, deadline: Option<Instant>) -> Result<(), RunError> {
        if self.cancellation.is_cancelled() {
            return Err(RunError::Cancelled);
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Err(RunError::Limit(WALL_TIME));
        }
        Ok(())
    }

    async fn wait<T>(&self, future: impl Future<Output = T>) -> Result<T, RunError> {
        self.wait_until(self.deadline, future).await
    }

    async fn wait_until<T>(
        &self,
        deadline: Option<Instant>,
        future: impl Future<Output = T>,
    ) -> Result<T, RunError> {
        self.check_until(deadline)?;
        let expiry = async {
            match deadline {
                Some(deadline) => tokio::time::sleep_until(deadline).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            biased;
            () = self.cancellation.cancelled() => Err(RunError::Cancelled),
            () = expiry => Err(RunError::Limit(WALL_TIME)),
            output = future => Ok(output),
        }
    }
}

struct Run<'a> {
    state: RunState,
    model_outcome: Option<ModelOutcome>,
    emit: &'a mut (dyn FnMut(RunEvent<'_>) + Send),
    fence: RunFence,
    reads: ReadProgress,
    partial: Option<Message>,
    task_start: Option<usize>,
    reasoning: ReasoningSetting,
    premature_stop_exhausted: bool,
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

impl Run<'_> {
    fn transition(&mut self, next: RunState) -> Result<(), RunError> {
        transition(&mut self.state, self.emit, next)
    }

    async fn request_turn(
        &mut self,
        provider: &dyn ModelProvider,
        store: &mut dyn SessionStore,
        prompt: &Prompt<'_>,
        budget: Budget,
        deadline: Option<Instant>,
    ) -> Result<(Message, FinishReason, Vec<ToolDefinition>), RunError> {
        let mut rejected = None;
        loop {
            self.fence.check_until(deadline)?;
            let prepared = match context::prepare(store, prompt, budget, rejected).await {
                Err(RunError::Limit("context tokens")) if rejected.is_some() => {
                    return Err(ModelError::ContextOverflow.into());
                }
                result => result?,
            };
            let request = ModelRequest {
                model: prompt.model,
                messages: &prepared.messages,
                tools: &prepared.tools,
                tool_choice: prompt.choice,
                max_output_tokens: prepared.output,
                reasoning: prompt.reasoning,
            };
            let attempt = ModelAttempt {
                requested_output_tokens: prepared.output,
                output_limit_source: prepared.source,
                estimated_input_tokens: Some(prepared.input),
                context_window_tokens: Some(budget.window()),
                context_limit_fallback: budget.fallback,
                context_overflow: false,
                usage: None,
                finish_reason: None,
                duration_ms: None,
                provider_requests: 0,
                provider_retries: 0,
                outcome: None,
            };
            match self
                .model_turn(provider, request, attempt, store, deadline)
                .await
            {
                Ok((message, reason)) => return Ok((message, reason, prepared.tools)),
                Err(RunError::Model(ModelError::ContextOverflow)) if rejected.is_none() => {
                    rejected = Some(Rejected {
                        input: prepared.input,
                        output: prepared.output,
                        prefix: context::request_prefix(
                            &prepared.messages,
                            &Prompt {
                                tools: &prepared.tools,
                                ..*prompt
                            },
                        ),
                    });
                    self.transition(RunState::PreparingContext)?;
                }
                Err(error) => return Err(error),
            }
        }
    }

    async fn model_turn(
        &mut self,
        provider: &dyn ModelProvider,
        request: ModelRequest<'_>,
        mut attempt: ModelAttempt,
        store: &mut dyn SessionStore,
        deadline: Option<Instant>,
    ) -> Result<(Message, FinishReason), RunError> {
        self.fence.check_until(deadline)?;
        let preview = store.begin_preview().await?;
        if let Some(id) = preview {
            (self.emit)(RunEvent::PreviewStarted { id });
        }
        self.transition(RunState::WaitingForModel)?;
        let mut response = Response::new(provider.name(), request.model);
        let mut requests = 0_u32;
        let mut state_error = None;
        let mut sink = |event| {
            if matches!(event, ModelEvent::RequestAttempted) {
                requests = requests.saturating_add(1);
                return Ok(());
            }
            if matches!(event, ModelEvent::Started { .. })
                && self.state == RunState::WaitingForModel
                && let Err(error) =
                    transition(&mut self.state, self.emit, RunState::StreamingResponse)
            {
                state_error = Some(error);
                return Err(ModelError::Interrupted);
            }
            response.apply(event, |event| (self.emit)(event))
        };
        let started = Instant::now();
        let terminal = self
            .fence
            .wait_until(deadline, provider.stream(request.clone(), &mut sink))
            .await
            .and_then(|result| result.map_err(Into::into));
        let terminal = state_error.map_or(terminal, Err);
        attempt.duration_ms = Some(elapsed_ms(started));
        attempt.provider_requests = requests;
        attempt.provider_retries = requests.saturating_sub(1);
        attempt.usage = response.usage();
        attempt.finish_reason = terminal.as_ref().ok().map(|reason| match reason {
            FinishReason::Unknown(_) => FinishReason::Unknown("unsupported".into()),
            reason => reason.clone(),
        });
        attempt.context_overflow =
            matches!(&terminal, Err(RunError::Model(ModelError::ContextOverflow)));
        let completed = terminal.and_then(|reason| {
            let mut message = response.into_message(reason.clone())?;
            message.metadata.stream_id = preview;
            if matches!(reason, FinishReason::Stop | FinishReason::ToolCalls)
                && message
                    .metadata
                    .usage
                    .as_ref()
                    .is_some_and(|usage| usage.prompt_tokens > 0 && usage.completion_tokens > 0)
            {
                message.metadata.usage_prefix =
                    Some(context::usage_prefix(provider.name(), &request, &message));
            }
            Ok((message, reason))
        });
        let outcome = match &completed {
            Ok((_, reason)) => ModelOutcome::Finished(reason.clone()),
            Err(RunError::Model(error)) => ModelOutcome::Failed(error.clone()),
            Err(RunError::Cancelled) => ModelOutcome::Failed(ModelError::Cancelled),
            Err(_) => ModelOutcome::Failed(ModelError::Interrupted),
        };
        attempt.outcome = Some(attempt_outcome(completed.as_ref().err()));
        (self.emit)(RunEvent::ModelEnded(&outcome));
        self.model_outcome = Some(outcome);
        store.record_model_attempt(attempt).await?;
        completed
    }

    fn validate_calls(
        calls: &[&ToolCall],
        tools: &[ToolDefinition],
        policy: &dyn ToolPolicy,
    ) -> Result<Vec<ValidatedCall>, RunError> {
        let mut ids = BTreeSet::new();
        let mut validated = Vec::with_capacity(calls.len());
        for call in calls {
            if !ids.insert(&call.id) {
                return Err(ModelError::Protocol("duplicate tool call id").into());
            }
            let tool = tools
                .iter()
                .find(|tool| tool.name == call.name)
                .ok_or_else(|| RunError::Tool {
                    tool: diagnostic_name(&call.name),
                    source: policy.unoffered_tool(&call.name),
                })?;
            let valid = tool.validate(call).map_err(|source| RunError::Tool {
                tool: diagnostic_name(&tool.name),
                source,
            })?;
            if valid.name() == ASK_USER {
                QuestionForm::from_call(&valid).map_err(|message| RunError::Tool {
                    tool: ASK_USER.into(),
                    source: ToolError::InvalidArguments(message),
                })?;
            }
            validated.push(valid);
        }
        Ok(validated)
    }

    async fn authorize(
        &mut self,
        policy: &dyn ToolPolicy,
        store: &mut dyn SessionStore,
        calls: &[BatchCall],
    ) -> Result<Vec<Option<ToolOutcome>>, RunError> {
        self.transition(RunState::AwaitingApproval)?;
        let mut decisions = Vec::with_capacity(calls.len());
        for entry in calls {
            self.fence.check()?;
            let call = &entry.bound.call;
            let Some(id) = entry.approval_id else {
                let decision = if is_harness_tool(call.name()) {
                    Decision::Allow
                } else {
                    self.fence.wait(policy.authorize(call)).await?
                };
                let decision = if decision == Decision::Allow && entry.bound.manual {
                    self.fence.wait(policy.approve_ephemeral(call)).await?
                } else {
                    decision
                };
                decisions.push((decision == Decision::Deny).then_some(ToolOutcome::Denied));
                continue;
            };
            let bound = &entry.bound;
            let mut state = store.call(id, bound.clone(), CallUpdate::Inspect).await?;
            if matches!(state, CallState::Pending | CallState::Approved) {
                let decision = if is_harness_tool(call.name()) {
                    Decision::Allow
                } else {
                    self.fence.wait(policy.authorize(call)).await?
                };
                state = match (state, decision, bound.manual) {
                    (CallState::Approved, Decision::Deny, _) => {
                        store
                            .call(id, bound.clone(), CallUpdate::Invalidate)
                            .await?
                    }
                    (CallState::Pending, Decision::Allow, true) => {
                        (self.emit)(RunEvent::ApprovalRequested { id, call });
                        self.fence
                            .wait(wait_for_decision(store, id, bound))
                            .await??
                    }
                    (CallState::Pending, decision, _) => {
                        let decided = store
                            .call(id, bound.clone(), CallUpdate::Decide(decision))
                            .await?;
                        if decided == CallState::Approved && decision == Decision::Deny {
                            store
                                .call(id, bound.clone(), CallUpdate::Invalidate)
                                .await?
                        } else {
                            decided
                        }
                    }
                    (state, _, _) => state,
                };
            }
            decisions.push(match state {
                CallState::Approved => None,
                CallState::Denied => Some(ToolOutcome::Denied),
                CallState::Invalidated => Some(ToolOutcome::Skipped),
                CallState::Recorded(outcome) => Some(outcome),
                _ => {
                    return Err(SessionError(
                        "tool approval did not reach an executable state".into(),
                    )
                    .into());
                }
            });
        }
        Ok(decisions)
    }

    async fn execute_batch(
        &mut self,
        tools: &dyn ToolRegistry,
        policy: &dyn ToolPolicy,
        store: &mut dyn SessionStore,
        proposal: ToolBatch,
        suspend: &CancellationToken,
    ) -> Result<(), RunError> {
        let mut waiting_since = None;
        // Questions are a barrier for the entire batch, including calls listed before them.
        for entry in proposal
            .calls
            .iter()
            .filter(|entry| entry.bound.call.name() == ASK_USER)
        {
            let id = entry
                .approval_id
                .ok_or_else(|| SessionError("User questions require a durable session.".into()))?;
            if matches!(
                store
                    .call(id, entry.bound.clone(), CallUpdate::Inspect)
                    .await?,
                CallState::Recorded(_)
            ) {
                continue;
            }
            if waiting_since.is_none() {
                self.fence.check()?;
                self.transition(RunState::WaitingForUser)?;
                waiting_since = Some(Instant::now());
            }
            let form = QuestionForm::from_call(&entry.bound.call).map_err(SessionError)?;
            (self.emit)(RunEvent::QuestionsRequested { id, form: &form });
            tokio::select! {
                biased;
                () = self.fence.cancellation.cancelled() => return Err(RunError::Cancelled),
                () = suspend.cancelled() => return Err(RunError::SuspendedForUser),
                result = store.wait_for_question(id) => result?,
            }
        }
        if let (Some(deadline), Some(started)) = (self.fence.deadline, waiting_since) {
            self.fence.deadline = deadline.checked_add(started.elapsed());
        }
        let mut failure = None;
        let decisions = match self.authorize(policy, store, &proposal.calls).await {
            Ok(decisions) => decisions,
            Err(error @ RunError::Limit(WALL_TIME)) => {
                failure = Some(error);
                vec![None; proposal.calls.len()]
            }
            Err(error) => return Err(error),
        };
        self.transition(RunState::ExecutingTools)?;
        let mut batch = vec![proposal.assistant];
        let mut only_rereads = !proposal.calls.is_empty();
        let mut calls = proposal.calls.iter().zip(decisions).enumerate().peekable();
        while let Some((position, (entry, existing))) = calls.next() {
            let mut group = vec![(position, entry, existing)];
            let parallel = failure.is_none()
                && group[0].2.is_none()
                && !entry.bound.manual
                && tools.supports_parallel(&entry.bound.call)
                && !is_harness_tool(entry.bound.call.name());
            if parallel {
                while group.len() < 4
                    && calls.peek().is_some_and(|(_, (entry, existing))| {
                        existing.is_none()
                            && !entry.bound.manual
                            && !is_harness_tool(entry.bound.call.name())
                            && tools.supports_parallel(&entry.bound.call)
                    })
                {
                    let (position, (entry, existing)) = calls.next().expect("peeked call");
                    group.push((position, entry, existing));
                }
            }

            for (_, entry, existing) in &mut group {
                if existing.is_none() {
                    if failure.is_none() {
                        failure = self.fence.check().err();
                    }
                    *existing = prepare_dispatch(store, entry, failure.is_some()).await?;
                }
            }

            if group.len() == 1
                && group[0].2.is_none()
                && matches!(
                    group[0].1.bound.call.name(),
                    MANAGE_TASKS_TOOL | SUBMIT_PLAN_TOOL
                )
            {
                let (position, entry, _) = group.pop().expect("single harness call");
                let call = &entry.bound.call;
                let (outcome, duration, stopped) = match self.fence.check() {
                    Ok(()) => {
                        let started = Instant::now();
                        let outcome = match call.name() {
                            MANAGE_TASKS_TOOL => match parse_task_command(call) {
                                Ok(cmd) => match store.apply_task_command(cmd).await {
                                    Ok(list) => {
                                        (self.emit)(RunEvent::TaskListUpdated(&list));
                                        ToolOutcome::Success {
                                            result: compact_task_list_result(&list),
                                        }
                                    }
                                    Err(err) => ToolOutcome::Failed {
                                        message: err.0,
                                        code: Some(ToolFailureCode::InvalidArgument),
                                    },
                                },
                                Err(message) => ToolOutcome::Failed {
                                    message,
                                    code: Some(ToolFailureCode::InvalidArgument),
                                },
                            },
                            SUBMIT_PLAN_TOOL => match parse_plan_command(call) {
                                Ok(cmd) => match store.apply_plan_command(cmd).await {
                                    Ok(plan) => {
                                        (self.emit)(RunEvent::PlanUpdated(&plan));
                                        ToolOutcome::Success {
                                            result: compact_plan_result(&plan),
                                        }
                                    }
                                    Err(err) => ToolOutcome::Failed {
                                        message: err.0,
                                        code: Some(ToolFailureCode::InvalidArgument),
                                    },
                                },
                                Err(message) => ToolOutcome::Failed {
                                    message,
                                    code: Some(ToolFailureCode::InvalidArgument),
                                },
                            },
                            _ => unreachable!(),
                        };
                        (outcome, Some(elapsed_ms(started)), None)
                    }
                    Err(error) => (ToolOutcome::Skipped, None, Some(error)),
                };
                failure = failure.or(stopped);
                if let Some(id) = entry.approval_id {
                    store
                        .call(
                            id,
                            entry.bound.clone(),
                            CallUpdate::Record {
                                outcome: outcome.clone(),
                                context_omitted: false,
                            },
                        )
                        .await?;
                }
                if let Some(duration_ms) = duration {
                    store
                        .record_tool_dispatch(ToolDispatch {
                            position,
                            duration_ms,
                            outcome: outcome.category(),
                        })
                        .await?;
                }
                batch.push(tool_message(call.id(), &outcome));
                continue;
            }

            for (_, entry, existing) in &group {
                if existing.is_none() {
                    (self.emit)(RunEvent::ToolStarted {
                        call: &entry.bound.call,
                    });
                }
            }
            let fence = &self.fence;
            let history = store.history();
            let run_call = |index: usize| {
                let pending = group.get(index).and_then(|(_, entry, existing)| {
                    existing.is_none().then_some(&entry.bound.call)
                });
                async move {
                    match pending {
                        Some(call) if call.name() == context::READ_OUTPUT => match fence.check() {
                            Ok(()) => {
                                let started = Instant::now();
                                let outcome = context::read_output(history, call);
                                Some((outcome, Some(elapsed_ms(started)), None))
                            }
                            Err(error) => Some((ToolOutcome::Skipped, None, Some(error))),
                        },
                        Some(call) => Some(dispatch(fence, tools, call).await),
                        None => None,
                    }
                }
            };
            let outcomes = if group.len() == 1 {
                [run_call(0).await, None, None, None]
            } else {
                let (first, second, third, fourth) =
                    tokio::join!(run_call(0), run_call(1), run_call(2), run_call(3));
                [first, second, third, fourth]
            };
            for (_, entry, existing) in &group {
                if existing.is_none() {
                    (self.emit)(RunEvent::ToolFinished {
                        call_id: entry.bound.call.id(),
                    });
                }
            }
            for ((position, entry, existing), dispatched) in group.into_iter().zip(outcomes) {
                let outcome = if let Some((outcome, duration, stopped)) = dispatched {
                    failure = failure.or(stopped);
                    if let Some(id) = entry.approval_id {
                        store
                            .call(
                                id,
                                entry.bound.clone(),
                                CallUpdate::Record {
                                    outcome: outcome.clone(),
                                    context_omitted: false,
                                },
                            )
                            .await?;
                    }
                    if let Some(duration_ms) = duration {
                        store
                            .record_tool_dispatch(ToolDispatch {
                                position,
                                duration_ms,
                                outcome: outcome.category(),
                            })
                            .await?;
                    }
                    outcome
                } else {
                    existing.expect("prepared call outcome")
                };
                let call = &entry.bound.call;
                only_rereads &= self.reads.is_reread(call, &outcome);
                batch.push(tool_message(call.id(), &outcome));
            }
        }
        self.transition(RunState::RecordingResults)?;
        let recorded_from = store.history().len();
        store.close_batch(batch).await?;
        self.reads.repeated_batches = if only_rereads {
            self.reads.repeated_batches + 1
        } else {
            0
        };
        for message in &store.history()[recorded_from..] {
            if let [Content::ToolResult { call_id, result }] = message.content.as_slice() {
                let name = proposal
                    .calls
                    .iter()
                    .find(|entry| entry.bound.call.id() == call_id)
                    .map_or("tool", |entry| entry.bound.call.name());
                (self.emit)(RunEvent::ToolResult {
                    call_id,
                    name,
                    result,
                });
            }
        }
        failure.map_or_else(|| self.fence.check(), Err)
    }
}

async fn prepare_dispatch(
    store: &mut dyn SessionStore,
    entry: &BatchCall,
    stopped: bool,
) -> Result<Option<ToolOutcome>, RunError> {
    if let Some(id) = entry.approval_id {
        if stopped {
            let state = store
                .call(id, entry.bound.clone(), CallUpdate::Invalidate)
                .await?;
            return Ok(Some(match state {
                CallState::Denied => ToolOutcome::Denied,
                CallState::Recorded(outcome) => outcome,
                _ => ToolOutcome::Skipped,
            }));
        }
        store
            .call(id, entry.bound.clone(), CallUpdate::Claim)
            .await?;
        store
            .call(id, entry.bound.clone(), CallUpdate::Start)
            .await?;
    }
    Ok(stopped.then_some(ToolOutcome::Skipped))
}

async fn dispatch(
    fence: &RunFence,
    tools: &dyn ToolRegistry,
    call: &ValidatedCall,
) -> (ToolOutcome, Option<u64>, Option<RunError>) {
    if let Err(error) = fence.check() {
        return (ToolOutcome::Skipped, None, Some(error));
    }
    let started = Instant::now();
    let cancellation = fence.cancellation.child_token();
    let execution = tools.execute(call, &cancellation);
    tokio::pin!(execution);
    let (outcome, stopped) = match fence.wait(&mut execution).await {
        Ok(outcome) => (outcome, None),
        Err(error) => {
            cancellation.cancel();
            let mut outcome = if tools.awaits_cancellation() {
                execution.await
            } else {
                ToolOutcome::Interrupted { result: None }
            };
            if matches!(error, RunError::Limit(WALL_TIME))
                && let ToolOutcome::Interrupted {
                    result: Some(result),
                } = &mut outcome
                && result["interruption_reason"] == "cancelled"
            {
                result["interruption_reason"] = "run_deadline".into();
            }
            (outcome, Some(error))
        }
    };
    (outcome, Some(elapsed_ms(started)), stopped)
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn attempt_outcome(error: Option<&RunError>) -> ModelAttemptOutcome {
    use ModelAttemptOutcome::*;
    match error {
        None => Finished,
        Some(RunError::Model(ModelError::ContextOverflow)) => ContextOverflow,
        Some(RunError::Model(ModelError::Http { .. })) => HttpError,
        Some(RunError::Model(ModelError::Provider { .. })) => ProviderError,
        Some(RunError::Model(ModelError::Transport)) => TransportError,
        Some(RunError::Model(ModelError::Protocol(_))) => ProtocolError,
        Some(RunError::Model(ModelError::Request(_))) => InvalidRequest,
        Some(RunError::Cancelled | RunError::Model(ModelError::Cancelled)) => Cancelled,
        Some(RunError::Limit(WALL_TIME)) => Deadline,
        _ => Interrupted,
    }
}

async fn wait_for_decision(
    store: &mut dyn SessionStore,
    id: i64,
    bound: &BoundCall,
) -> Result<CallState, SessionError> {
    loop {
        let state = store.call(id, bound.clone(), CallUpdate::Inspect).await?;
        if state != CallState::Pending {
            return Ok(state);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn has_visible_text(message: &Message) -> bool {
    message
        .content
        .iter()
        .any(|part| matches!(part, Content::Text { text } if !text.trim().is_empty()))
}

fn sanitize_task_description(description: &str) -> String {
    let sanitized: String = description
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let trimmed = sanitized.split_whitespace().collect::<Vec<_>>().join(" ");
    if trimmed.len() <= MAX_OPEN_TASK_EXAMPLE_BYTES {
        return trimmed;
    }
    let prefix = &trimmed[..trimmed.floor_char_boundary(MAX_OPEN_TASK_EXAMPLE_BYTES)];
    format!("{prefix}...")
}

fn premature_stop_instruction(summary: &OpenTaskSummary) -> String {
    let mut examples: Vec<String> = summary
        .examples
        .iter()
        .map(|task| {
            let id_prefix = if task.id.trim().is_empty() {
                String::new()
            } else {
                format!("{} ", sanitize_task_description(&task.id))
            };
            format!(
                "[{id_prefix}{}] \"{}\"",
                task.status.as_str(),
                sanitize_task_description(&task.description)
            )
        })
        .collect();
    let remaining = summary.total().saturating_sub(summary.examples.len());
    if remaining > 0 {
        examples.push(format!("(+{remaining} more)"));
    }
    let scope_note = match (summary.from_prior_run, &summary.list_id) {
        (true, Some(list_id)) => format!(
            "An earlier turn's task list (`{}`) still has {} open task(s) ({} pending, {} in progress): {}.",
            sanitize_task_description(list_id),
            summary.total(),
            summary.pending,
            summary.in_progress,
            examples.join(", "),
        ),
        (true, None) => format!(
            "An earlier turn still has {} open task(s) ({} pending, {} in progress): {}.",
            summary.total(),
            summary.pending,
            summary.in_progress,
            examples.join(", "),
        ),
        (false, _) => format!(
            "The current run still has {} open task(s) ({} pending, {} in progress): {}.",
            summary.total(),
            summary.pending,
            summary.in_progress,
            examples.join(", "),
        ),
    };
    format!(
        "Your previous response ended with text only and no tool calls, so the run has not finished. \
         {scope_note} \
         Continue now: if your next step is an action, emit it as a tool call in your next response \
         instead of only announcing it. When a task is done, move it to a terminal status \
         (`completed`, `failed`, or `skipped`); if a task is blocked or no longer relevant, mark it \
         `failed`/`skipped` with a reason or use `ask_user`. Only then give your final answer."
    )
}

fn missing_plan_instruction() -> String {
    concat!(
        "Your previous response ended with text only and no tool calls, so Plan mode has not finished. ",
        "You have not called `submit_plan` yet. Continue investigating with tools, call `submit_plan` ",
        "with your complete Markdown implementation plan, or call `ask_user` if you need clarification."
    )
    .into()
}

fn missing_task_list_instruction() -> String {
    concat!(
        "Your previous response ended with text only and no tool calls before starting the approved plan. ",
        "Call `manage_tasks` (`action: \"create\"`) now to create the execution task list and begin ",
        "executing the plan with tool calls."
    )
    .into()
}

fn transition(
    state: &mut RunState,
    emit: &mut (dyn FnMut(RunEvent<'_>) + Send),
    next: RunState,
) -> Result<(), RunError> {
    check_transition(*state, next)?;
    *state = next;
    emit(RunEvent::State(next));
    Ok(())
}

fn check_transition(from: RunState, to: RunState) -> Result<(), RunError> {
    use RunState::*;
    if matches!(
        (from, to),
        (
            Idle | WaitingForModel | StreamingResponse | ValidatingTools | RecordingResults,
            PreparingContext
        ) | (Idle, ValidatingTools)
            | (PreparingContext, WaitingForModel)
            | (WaitingForModel, StreamingResponse)
            | (StreamingResponse, ValidatingTools)
            | (
                PreparingContext | WaitingForModel | StreamingResponse,
                Completed
            )
            | (ValidatingTools, AwaitingApproval | WaitingForUser)
            | (WaitingForUser, AwaitingApproval)
            | (AwaitingApproval, ExecutingTools)
            | (ExecutingTools, RecordingResults)
            | (_, Cancelled | Failed | Interrupted | LimitReached)
    ) {
        Ok(())
    } else {
        Err(RunError::InvalidTransition { from, to })
    }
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
