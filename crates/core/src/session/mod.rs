pub use crate::planning::{OpenTask, OpenTaskSummary};
use crate::{
    model::{BoxFuture, Message, ModelAttempt, ReasoningSetting},
    planning::{
        ImplementationPlan, OPEN_TASK_EXAMPLE_LIMIT, PlanCommand, TaskCommand, TaskList, TaskStatus,
    },
    tools::{Decision, ToolOutcome, ValidatedCall},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub type StoreResult<T> = Result<T, SessionError>;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunSpec {
    pub provider: String,
    pub model: String,
    pub scope: Value,
    #[serde(default, skip_serializing_if = "ReasoningSetting::is_auto")]
    pub reasoning: ReasoningSetting,
}

impl RunSpec {
    pub fn same_binding(&self, other: &Self) -> bool {
        self.provider == other.provider && self.model == other.model && self.scope == other.scope
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Completed,
    Cancelled,
    Interrupted,
    Failed,
    Truncated,
    LimitReached,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoundCall {
    pub call: ValidatedCall,
    pub manual: bool,
}

#[derive(Debug, Clone)]
pub struct BatchCall {
    pub approval_id: Option<i64>,
    pub bound: BoundCall,
}

#[derive(Debug, Clone)]
pub struct ToolBatch {
    pub assistant: Message,
    pub calls: Vec<BatchCall>,
}

#[derive(Debug, Clone)]
pub struct PreparedBatch {
    pub batch: ToolBatch,
    pub decisions: Option<Vec<Option<ToolOutcome>>>,
    pub claimed_and_started: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CallState {
    Pending,
    Approved,
    Denied,
    Invalidated,
    Claimed,
    Started,
    Recorded(ToolOutcome),
}

pub enum CallUpdate {
    Inspect,
    Decide(Decision),
    Invalidate,
    Claim,
    Start,
    Record {
        outcome: ToolOutcome,
        context_omitted: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Checkpoint {
    pub through: usize,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding: Option<SummaryBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ledger: Option<Ledger>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SummaryBinding {
    pub provider: String,
    pub model: String,
    pub signature: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Ledger {
    pub version: u8,
    pub rules: Vec<String>,
    pub status: Vec<String>,
    pub open: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ToolDispatch {
    pub position: usize,
    pub duration_ms: u64,
    pub outcome: &'static str,
}

#[derive(Debug, Clone)]
pub struct ToolRecordEntry {
    pub approval_id: Option<i64>,
    pub bound: BoundCall,
    pub outcome: ToolOutcome,
    pub context_omitted: bool,
    pub dispatch: Option<ToolDispatch>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CorrectionKind {
    StaleObservation,
    PolicyBlocked,
    PreconditionFailed,
    Schema,
    Parse,
    ProtectedFile,
    InvalidCall,
    TaskList,
    Plan,
    Replay,
    Conflict,
    Loop,
}

#[derive(Debug, Clone, Serialize)]
pub struct RejectedCall {
    pub call_id: String,
    pub tool: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation: Option<String>,
    pub arguments_sha256: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RejectedProposal {
    pub proposal_id: i64,
    pub calls: Vec<RejectedCall>,
    pub corrections: Vec<ToolCorrection>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ToolCorrection {
    pub kind: CorrectionKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    pub attempt: usize,
    pub retry: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrematureStopGateEvent {
    pub action: String,
    pub reason: String,
    pub open_pending: usize,
    pub open_in_progress: usize,
    pub from_prior_run: bool,
    pub consecutive_reminders: usize,
    pub total_reminders: usize,
}

pub trait SessionStore: Send {
    fn approval_updates(&self) -> Option<tokio::sync::watch::Receiver<()>> {
        None
    }
    fn request_decision(&mut self, _id: i64) -> BoxFuture<'_, StoreResult<()>> {
        Box::pin(async { Ok(()) })
    }
    fn resolve_decision_direct(
        &mut self,
        _id: i64,
        _bound: &BoundCall,
    ) -> BoxFuture<'_, StoreResult<Option<CallState>>> {
        Box::pin(async { Ok(None) })
    }
    fn history(&self) -> &[Message];
    fn task_start(&self) -> Option<usize> {
        None
    }
    fn is_durable(&self) -> bool {
        false
    }

    fn suspended_spec(&mut self) -> BoxFuture<'_, StoreResult<Option<RunSpec>>> {
        Box::pin(async { Ok(None) })
    }

    fn begin_preview(&mut self) -> BoxFuture<'_, StoreResult<Option<i64>>> {
        Box::pin(async { Ok(None) })
    }
    fn append(&mut self, messages: Vec<Message>) -> BoxFuture<'_, StoreResult<()>>;

    fn begin(
        &mut self,
        _spec: RunSpec,
        _resume: bool,
    ) -> BoxFuture<'_, StoreResult<Option<ToolBatch>>> {
        Box::pin(async { Ok(None) })
    }

    fn begin_with_prompt(
        &mut self,
        spec: RunSpec,
        prompt: Message,
    ) -> BoxFuture<'_, StoreResult<Option<ToolBatch>>> {
        Box::pin(async move {
            let batch = self.begin(spec, false).await?;
            self.append(vec![prompt]).await?;
            Ok(batch)
        })
    }

    fn propose(
        &mut self,
        assistant: Message,
        calls: Vec<BoundCall>,
    ) -> BoxFuture<'_, StoreResult<ToolBatch>> {
        Box::pin(async move {
            Ok(ToolBatch {
                assistant,
                calls: calls
                    .into_iter()
                    .map(|bound| BatchCall {
                        approval_id: None,
                        bound,
                    })
                    .collect(),
            })
        })
    }

    fn propose_and_prepare(
        &mut self,
        assistant: Message,
        calls: Vec<BoundCall>,
        attempt: Option<ModelAttempt>,
        _auto_decisions: Option<Vec<Decision>>,
        _claim_and_start: bool,
    ) -> BoxFuture<'_, StoreResult<PreparedBatch>> {
        Box::pin(async move {
            if let Some(attempt) = attempt {
                self.record_model_attempt(attempt).await?;
            }
            let batch = self.propose(assistant, calls).await?;
            Ok(PreparedBatch {
                batch,
                decisions: None,
                claimed_and_started: false,
            })
        })
    }

    fn call(
        &mut self,
        _id: i64,
        _bound: BoundCall,
        _update: CallUpdate,
    ) -> BoxFuture<'_, StoreResult<CallState>> {
        Box::pin(async { Err(SessionError("this store has no approval journal".into())) })
    }

    fn claim_and_start(&mut self, id: i64, bound: BoundCall) -> BoxFuture<'_, StoreResult<()>> {
        Box::pin(async move {
            self.call(id, bound.clone(), CallUpdate::Claim).await?;
            self.call(id, bound, CallUpdate::Start).await?;
            Ok(())
        })
    }

    fn inspect_calls(
        &mut self,
        calls: Vec<(i64, BoundCall)>,
    ) -> BoxFuture<'_, StoreResult<Vec<CallState>>> {
        Box::pin(async move {
            let mut states = Vec::with_capacity(calls.len());
            for (id, bound) in calls {
                states.push(self.call(id, bound, CallUpdate::Inspect).await?);
            }
            Ok(states)
        })
    }

    fn decide_calls(
        &mut self,
        decisions: Vec<(i64, BoundCall, Decision)>,
    ) -> BoxFuture<'_, StoreResult<Vec<CallState>>> {
        Box::pin(async move {
            let mut states = Vec::with_capacity(decisions.len());
            for (id, bound, decision) in decisions {
                let state = self
                    .call(id, bound.clone(), CallUpdate::Decide(decision))
                    .await?;
                let state = if state == CallState::Approved && decision == Decision::Deny {
                    self.call(id, bound, CallUpdate::Invalidate).await?
                } else {
                    state
                };
                states.push(state);
            }
            Ok(states)
        })
    }

    fn claim_and_start_batch(
        &mut self,
        calls: Vec<(i64, BoundCall)>,
    ) -> BoxFuture<'_, StoreResult<()>> {
        Box::pin(async move {
            for (id, bound) in calls {
                self.claim_and_start(id, bound).await?;
            }
            Ok(())
        })
    }

    fn record_batch(&mut self, entries: Vec<ToolRecordEntry>) -> BoxFuture<'_, StoreResult<()>> {
        Box::pin(async move {
            for entry in entries {
                if let Some(id) = entry.approval_id {
                    self.call(
                        id,
                        entry.bound,
                        CallUpdate::Record {
                            outcome: entry.outcome,
                            context_omitted: entry.context_omitted,
                        },
                    )
                    .await?;
                }
                if let Some(dispatch) = entry.dispatch {
                    self.record_tool_dispatch(dispatch).await?;
                }
            }
            Ok(())
        })
    }

    fn close_batch(&mut self, messages: Vec<Message>) -> BoxFuture<'_, StoreResult<()>> {
        self.append(messages)
    }

    fn record_and_close_batch(
        &mut self,
        entries: Vec<ToolRecordEntry>,
        messages: Vec<Message>,
    ) -> BoxFuture<'_, StoreResult<()>> {
        Box::pin(async move {
            if !entries.is_empty() {
                self.record_batch(entries).await?;
            }
            self.close_batch(messages).await
        })
    }

    fn wait_for_question(&mut self, _id: i64) -> BoxFuture<'_, StoreResult<()>> {
        Box::pin(async {
            Err(SessionError(
                "this store does not support user questions".into(),
            ))
        })
    }

    fn park_questions(&mut self) -> BoxFuture<'_, StoreResult<()>> {
        Box::pin(async { Err(SessionError("this store cannot park a question run".into())) })
    }

    fn finish(
        &mut self,
        status: RunStatus,
        final_message: Option<Message>,
    ) -> BoxFuture<'_, StoreResult<()>> {
        self.finish_run(status, final_message, true)
    }

    fn finish_run(
        &mut self,
        _status: RunStatus,
        final_message: Option<Message>,
        reconcile_in_progress: bool,
    ) -> BoxFuture<'_, StoreResult<()>> {
        let _ = reconcile_in_progress;
        match final_message {
            Some(message) => self.append(vec![message]),
            None => Box::pin(async { Ok(()) }),
        }
    }

    fn finish_run_with_attempt(
        &mut self,
        status: RunStatus,
        final_message: Option<Message>,
        reconcile_in_progress: bool,
        attempt: Option<ModelAttempt>,
    ) -> BoxFuture<'_, StoreResult<()>> {
        Box::pin(async move {
            if let Some(attempt) = attempt {
                self.record_model_attempt(attempt).await?;
            }
            self.finish_run(status, final_message, reconcile_in_progress)
                .await
        })
    }

    fn record_model_attempt(&mut self, _attempt: ModelAttempt) -> BoxFuture<'_, StoreResult<()>> {
        Box::pin(async { Ok(()) })
    }

    fn record_rejected_proposal(
        &mut self,
        proposal: RejectedProposal,
    ) -> BoxFuture<'_, StoreResult<()>> {
        Box::pin(async move {
            for correction in proposal.corrections {
                self.record_tool_correction(correction).await?;
            }
            Ok(())
        })
    }

    fn record_tool_correction(
        &mut self,
        _correction: ToolCorrection,
    ) -> BoxFuture<'_, StoreResult<()>> {
        Box::pin(async { Ok(()) })
    }

    fn record_tool_dispatch(&mut self, _dispatch: ToolDispatch) -> BoxFuture<'_, StoreResult<()>> {
        Box::pin(async { Ok(()) })
    }

    fn checkpoints(&self) -> &[Checkpoint] {
        &[]
    }

    fn checkpoint(&self) -> Option<&Checkpoint> {
        self.checkpoints().last()
    }

    fn save_checkpoint(&mut self, _checkpoint: Checkpoint) -> BoxFuture<'_, StoreResult<()>> {
        Box::pin(async { Ok(()) })
    }

    fn apply_task_command(
        &mut self,
        _command: TaskCommand,
    ) -> BoxFuture<'_, StoreResult<TaskList>> {
        Box::pin(async {
            Err(SessionError(
                "this store does not support task lists".into(),
            ))
        })
    }

    fn apply_plan_command(
        &mut self,
        _command: PlanCommand,
    ) -> BoxFuture<'_, StoreResult<ImplementationPlan>> {
        Box::pin(async {
            Err(SessionError(
                "this store does not support implementation plans".into(),
            ))
        })
    }

    fn current_run_open_tasks(&mut self) -> BoxFuture<'_, StoreResult<Option<OpenTaskSummary>>> {
        Box::pin(async { Ok(None) })
    }

    fn current_run_has_task_list(&mut self) -> BoxFuture<'_, StoreResult<Option<bool>>> {
        Box::pin(async { Ok(None) })
    }

    fn current_run_has_plan(&mut self) -> BoxFuture<'_, StoreResult<Option<bool>>> {
        Box::pin(async { Ok(None) })
    }

    fn record_premature_stop_gate(
        &mut self,
        _event: PrematureStopGateEvent,
    ) -> BoxFuture<'_, StoreResult<()>> {
        Box::pin(async { Ok(()) })
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct SessionError(pub String);

#[derive(Debug, Default)]
pub struct MemorySessionStore {
    messages: Vec<Message>,
    checkpoints: Vec<Checkpoint>,
    task_start: Option<usize>,
    run_id: i64,
    active_run: bool,
    next_sequence: i64,
    task_lists: Vec<TaskList>,
    plans: Vec<ImplementationPlan>,
}

impl MemorySessionStore {
    pub fn task_lists(&self) -> &[TaskList] {
        &self.task_lists
    }

    pub fn plans(&self) -> &[ImplementationPlan] {
        &self.plans
    }
}

impl SessionStore for MemorySessionStore {
    fn history(&self) -> &[Message] {
        &self.messages
    }

    fn task_start(&self) -> Option<usize> {
        self.task_start
    }

    fn begin(
        &mut self,
        _spec: RunSpec,
        resume: bool,
    ) -> BoxFuture<'_, StoreResult<Option<ToolBatch>>> {
        if !resume {
            self.run_id += 1;
            self.task_start = Some(self.messages.len());
        } else if self.run_id == 0 {
            self.run_id = 1;
        }
        self.active_run = true;
        Box::pin(async { Ok(None) })
    }

    fn append(&mut self, messages: Vec<Message>) -> BoxFuture<'_, StoreResult<()>> {
        Box::pin(async move {
            self.next_sequence += i64::try_from(messages.len()).unwrap_or(0);
            self.messages.extend(messages);
            Ok(())
        })
    }

    fn checkpoints(&self) -> &[Checkpoint] {
        &self.checkpoints
    }

    fn save_checkpoint(&mut self, checkpoint: Checkpoint) -> BoxFuture<'_, StoreResult<()>> {
        Box::pin(async move {
            self.checkpoints.push(checkpoint);
            Ok(())
        })
    }

    fn finish(
        &mut self,
        status: RunStatus,
        final_message: Option<Message>,
    ) -> BoxFuture<'_, StoreResult<()>> {
        self.finish_run(status, final_message, true)
    }

    fn finish_run(
        &mut self,
        status: RunStatus,
        final_message: Option<Message>,
        reconcile_in_progress: bool,
    ) -> BoxFuture<'_, StoreResult<()>> {
        Box::pin(async move {
            self.active_run = false;
            if let Some(message) = final_message {
                self.next_sequence += 1;
                self.messages.push(message);
            }
            let now = crate::planning::now_millis();
            for list in &mut self.task_lists {
                if list.run_id != self.run_id {
                    continue;
                }
                let mut changed = false;
                for task in &mut list.tasks {
                    if task.status == crate::planning::TaskStatus::InProgress {
                        if status == RunStatus::Completed && !reconcile_in_progress {
                            continue;
                        }
                        changed = true;
                        match status {
                            RunStatus::Completed => {
                                task.status = crate::planning::TaskStatus::Completed;
                            }
                            RunStatus::Cancelled => {
                                task.status = crate::planning::TaskStatus::Failed;
                                task.failure_reason = Some("Execution cancelled".into());
                            }
                            RunStatus::Interrupted => {
                                task.status = crate::planning::TaskStatus::Failed;
                                task.failure_reason = Some("Execution interrupted".into());
                            }
                            RunStatus::Failed => {
                                task.status = crate::planning::TaskStatus::Failed;
                                task.failure_reason = Some("Execution failed".into());
                            }
                            RunStatus::Truncated => {
                                task.status = crate::planning::TaskStatus::Failed;
                                task.failure_reason = Some("Response truncated".into());
                            }
                            RunStatus::LimitReached => {
                                task.status = crate::planning::TaskStatus::Failed;
                                task.failure_reason = Some("Run limit reached".into());
                            }
                        }
                        task.updated_at_ms = now;
                    }
                }
                if changed {
                    self.next_sequence += 1;
                    list.last_sequence = self.next_sequence;
                    list.updated_at_ms = now;
                }
            }
            for plan in &mut self.plans {
                if plan.run_id == self.run_id
                    && plan.status == crate::planning::PlanStatus::Drafting
                {
                    self.next_sequence += 1;
                    plan.status = crate::planning::PlanStatus::Rejected;
                    plan.feedback = Some("Drafting interrupted".into());
                    plan.last_sequence = self.next_sequence;
                    plan.updated_at_ms = now;
                }
            }
            Ok(())
        })
    }

    fn apply_task_command(&mut self, command: TaskCommand) -> BoxFuture<'_, StoreResult<TaskList>> {
        Box::pin(async move {
            self.next_sequence += 1;
            let seq = self.next_sequence;
            crate::planning::apply_task_command_in_memory(
                &mut self.task_lists,
                self.run_id,
                seq,
                command,
            )
            .map_err(SessionError)
        })
    }

    fn apply_plan_command(
        &mut self,
        command: PlanCommand,
    ) -> BoxFuture<'_, StoreResult<ImplementationPlan>> {
        Box::pin(async move {
            let now = crate::planning::now_millis();
            for existing in &mut self.plans {
                if matches!(
                    existing.status,
                    crate::planning::PlanStatus::Drafting
                        | crate::planning::PlanStatus::AwaitingApproval
                ) {
                    self.next_sequence += 1;
                    existing.status = crate::planning::PlanStatus::Revised;
                    existing.last_sequence = self.next_sequence;
                    existing.updated_at_ms = now;
                }
            }
            self.next_sequence += 1;
            let seq = self.next_sequence;
            let plan = ImplementationPlan {
                id: format!("plan-{}-{seq}", self.run_id),
                run_id: self.run_id,
                created_sequence: seq,
                last_sequence: seq,
                title: command.title,
                content: command.content,
                content_artifact: None,
                status: command.status,
                feedback: None,
                created_at_ms: now,
                updated_at_ms: now,
            };
            self.plans.push(plan.clone());
            Ok(plan)
        })
    }

    fn current_run_open_tasks(&mut self) -> BoxFuture<'_, StoreResult<Option<OpenTaskSummary>>> {
        Box::pin(async move {
            if !self.active_run {
                return Ok(None);
            }
            let has_current = self
                .task_lists
                .iter()
                .any(|list| list.run_id == self.run_id);
            let (target_run, from_prior_run) = if has_current {
                (self.run_id, false)
            } else if let Some(prior_run) = self
                .task_lists
                .iter()
                .rev()
                .filter(|list| list.run_id < self.run_id)
                .map(|list| list.run_id)
                .next()
            {
                (prior_run, true)
            } else {
                return Ok(Some(OpenTaskSummary::default()));
            };
            let mut summary = OpenTaskSummary {
                from_prior_run,
                ..Default::default()
            };
            for list in self
                .task_lists
                .iter()
                .filter(|list| list.run_id == target_run)
            {
                for task in &list.tasks {
                    match task.status {
                        TaskStatus::Pending => summary.pending += 1,
                        TaskStatus::InProgress => summary.in_progress += 1,
                        TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Skipped => {
                            continue;
                        }
                    }
                    if summary.list_id.is_none() {
                        summary.list_id = Some(list.id.clone());
                    }
                    if summary.examples.len() < OPEN_TASK_EXAMPLE_LIMIT {
                        summary.examples.push(OpenTask {
                            id: task.id.clone(),
                            status: task.status,
                            description: task.description.clone(),
                        });
                    }
                }
            }
            if summary.total() == 0 {
                summary.from_prior_run = false;
            }
            Ok(Some(summary))
        })
    }

    fn current_run_has_task_list(&mut self) -> BoxFuture<'_, StoreResult<Option<bool>>> {
        Box::pin(async move {
            if !self.active_run {
                return Ok(None);
            }
            Ok(Some(
                self.task_lists
                    .iter()
                    .any(|list| list.run_id == self.run_id),
            ))
        })
    }

    fn current_run_has_plan(&mut self) -> BoxFuture<'_, StoreResult<Option<bool>>> {
        Box::pin(async move {
            if !self.active_run {
                return Ok(None);
            }
            Ok(Some(self.plans.iter().any(|plan| {
                plan.run_id == self.run_id
                    && plan.status == crate::planning::PlanStatus::AwaitingApproval
            })))
        })
    }
}

pub fn tool_message(call_id: &str, outcome: &ToolOutcome) -> Message {
    Message {
        role: crate::model::Role::Tool,
        content: vec![crate::model::Content::ToolResult {
            call_id: call_id.into(),
            result: serde_json::to_value(outcome).expect("serializable tool outcome"),
        }],
        metadata: Default::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        model::Role,
        planning::{TaskCommand, TaskSpec, TaskStatus},
    };

    #[tokio::test]
    async fn completed_run_closes_its_own_in_progress_tasks_in_memory() {
        let mut store = MemorySessionStore::default();
        store
            .begin(
                RunSpec {
                    provider: "fixture".into(),
                    model: "local".into(),
                    scope: serde_json::Value::Null,
                    reasoning: ReasoningSetting::Auto,
                },
                false,
            )
            .await
            .unwrap();

        store
            .apply_task_command(TaskCommand::Create {
                phase: None,
                tasks: vec![
                    TaskSpec {
                        description: "Done".into(),
                        status: TaskStatus::Completed,
                        failure_reason: None,
                    },
                    TaskSpec {
                        description: "Just finished".into(),
                        status: TaskStatus::InProgress,
                        failure_reason: None,
                    },
                    TaskSpec {
                        description: "Queued".into(),
                        status: TaskStatus::Pending,
                        failure_reason: None,
                    },
                ],
            })
            .await
            .unwrap();

        store
            .finish(
                RunStatus::Completed,
                Some(Message::text(Role::Assistant, "Done.")),
            )
            .await
            .unwrap();

        let list = &store.task_lists()[0];
        assert_eq!(list.tasks[0].status, TaskStatus::Completed);
        assert_eq!(list.tasks[1].status, TaskStatus::Completed);
        assert!(list.tasks[1].failure_reason.is_none());
        assert_eq!(list.tasks[2].status, TaskStatus::Pending);
    }

    #[tokio::test]
    async fn current_run_open_tasks_counts_filters_caps_and_updates_in_memory() {
        use crate::planning::{OPEN_TASK_EXAMPLE_LIMIT, TaskPatch};

        let mut store = MemorySessionStore::default();
        assert_eq!(store.current_run_open_tasks().await.unwrap(), None);

        let run_spec = RunSpec {
            provider: "fixture".into(),
            model: "local".into(),
            scope: serde_json::Value::Null,
            reasoning: ReasoningSetting::Auto,
        };
        store.begin(run_spec.clone(), false).await.unwrap();

        let previous_list = store
            .apply_task_command(TaskCommand::Create {
                phase: None,
                tasks: vec![TaskSpec {
                    description: "Previous run leftover".into(),
                    status: TaskStatus::Pending,
                    failure_reason: None,
                }],
            })
            .await
            .unwrap();
        assert_eq!(previous_list.run_id, 1);
        store
            .finish(
                RunStatus::Completed,
                Some(Message::text(Role::Assistant, "First done.")),
            )
            .await
            .unwrap();
        assert_eq!(store.current_run_open_tasks().await.unwrap(), None);

        store.begin(run_spec, false).await.unwrap();
        let mut specs = vec![
            TaskSpec {
                description: "Terminal done".into(),
                status: TaskStatus::Completed,
                failure_reason: None,
            },
            TaskSpec {
                description: "Terminal failed".into(),
                status: TaskStatus::Failed,
                failure_reason: Some("blocked".into()),
            },
            TaskSpec {
                description: "Terminal skipped".into(),
                status: TaskStatus::Skipped,
                failure_reason: None,
            },
            TaskSpec {
                description: "Active step".into(),
                status: TaskStatus::InProgress,
                failure_reason: None,
            },
        ];
        for i in 1..=9 {
            specs.push(TaskSpec {
                description: format!("Pending step {i}"),
                status: TaskStatus::Pending,
                failure_reason: None,
            });
        }
        let list = store
            .apply_task_command(TaskCommand::Create {
                phase: Some("Execution".into()),
                tasks: specs,
            })
            .await
            .unwrap();

        let summary = store.current_run_open_tasks().await.unwrap().unwrap();
        assert_eq!(summary.in_progress, 1);
        assert_eq!(summary.pending, 9);
        assert_eq!(summary.total(), 10);
        assert_eq!(summary.examples.len(), OPEN_TASK_EXAMPLE_LIMIT);
        assert_eq!(summary.examples[0].status, TaskStatus::InProgress);
        assert_eq!(summary.examples[0].description, "Active step");
        assert_eq!(summary.examples[1].description, "Pending step 1");
        assert_eq!(summary.examples[7].description, "Pending step 7");

        store
            .apply_task_command(TaskCommand::Update {
                list_id: Some(list.id.clone()),
                updates: vec![
                    TaskPatch {
                        id: list.tasks[3].id.clone(),
                        description: None,
                        status: Some(TaskStatus::Completed),
                        failure_reason: None,
                    },
                    TaskPatch {
                        id: list.tasks[4].id.clone(),
                        description: None,
                        status: Some(TaskStatus::Skipped),
                        failure_reason: None,
                    },
                ],
            })
            .await
            .unwrap();

        let after_update = store.current_run_open_tasks().await.unwrap().unwrap();
        assert_eq!(after_update.in_progress, 0);
        assert_eq!(after_update.pending, 8);
        assert_eq!(after_update.total(), 8);
        assert_eq!(after_update.examples[0].description, "Pending step 2");
    }

    #[tokio::test]
    async fn cross_run_open_tasks_fallback_and_non_masking_in_memory() {
        let mut store = MemorySessionStore::default();
        let spec = RunSpec {
            provider: "fixture".into(),
            model: "local".into(),
            scope: serde_json::Value::Null,
            reasoning: ReasoningSetting::Auto,
        };
        store.begin(spec.clone(), false).await.unwrap();
        assert_eq!(
            store.current_run_has_task_list().await.unwrap(),
            Some(false)
        );
        assert_eq!(store.current_run_has_plan().await.unwrap(), Some(false));
        store
            .apply_task_command(TaskCommand::Create {
                phase: None,
                tasks: vec![
                    TaskSpec {
                        description: "Run 1 active".into(),
                        status: TaskStatus::InProgress,
                        failure_reason: None,
                    },
                    TaskSpec {
                        description: "Run 1 pending".into(),
                        status: TaskStatus::Pending,
                        failure_reason: None,
                    },
                ],
            })
            .await
            .unwrap();
        assert_eq!(store.current_run_has_task_list().await.unwrap(), Some(true));
        store
            .finish_run(
                RunStatus::Completed,
                Some(Message::text(Role::Assistant, "Stalled")),
                false,
            )
            .await
            .unwrap();
        assert_eq!(
            store.task_lists()[0].tasks[0].status,
            TaskStatus::InProgress
        );

        store.begin(spec, false).await.unwrap();
        let summary = store.current_run_open_tasks().await.unwrap().unwrap();
        assert!(summary.from_prior_run);
        assert_eq!(summary.list_id.as_deref(), Some("tl-1-1"));
        assert_eq!(summary.in_progress, 1);
        assert_eq!(summary.pending, 1);
        assert_eq!(summary.examples[0].id, "t-1-1-1");
    }
}
