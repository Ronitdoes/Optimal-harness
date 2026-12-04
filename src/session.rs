use crate::{
    model::{BoxFuture, Message, ModelAttempt, ReasoningSetting},
    planning::{ImplementationPlan, PlanCommand, TaskCommand, TaskList},
    tools::{Decision, ToolOutcome, ValidatedCall},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[cfg(feature = "persistence")]
pub mod sqlite;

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
    pub(crate) fn same_binding(&self, other: &Self) -> bool {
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
}

#[derive(Debug, Clone, Serialize)]
pub struct ToolDispatch {
    pub position: usize,
    pub duration_ms: u64,
    pub outcome: &'static str,
}

/// One branch's conversation and the journal for its current run.
pub trait SessionStore: Send {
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

    fn call(
        &mut self,
        _id: i64,
        _bound: BoundCall,
        _update: CallUpdate,
    ) -> BoxFuture<'_, StoreResult<CallState>> {
        Box::pin(async { Err(SessionError("this store has no approval journal".into())) })
    }

    fn close_batch(&mut self, messages: Vec<Message>) -> BoxFuture<'_, StoreResult<()>> {
        self.append(messages)
    }

    fn wait_for_question(&mut self, _id: i64) -> BoxFuture<'_, StoreResult<()>> {
        Box::pin(async { Err(SessionError("this store does not support user questions".into())) })
    }

    fn park_questions(&mut self) -> BoxFuture<'_, StoreResult<()>> {
        Box::pin(async { Err(SessionError("this store cannot park a question run".into())) })
    }

    fn finish(
        &mut self,
        _status: RunStatus,
        final_message: Option<Message>,
    ) -> BoxFuture<'_, StoreResult<()>> {
        match final_message {
            Some(message) => self.append(vec![message]),
            None => Box::pin(async { Ok(()) }),
        }
    }

    fn record_model_attempt(&mut self, _attempt: ModelAttempt) -> BoxFuture<'_, StoreResult<()>> {
        Box::pin(async { Ok(()) })
    }

    /// Claim the schema correction so a durable run cannot repeat it after resuming.
    fn claim_tool_correction(&mut self) -> BoxFuture<'_, StoreResult<bool>> {
        Box::pin(async { Ok(true) })
    }

    fn record_tool_dispatch(&mut self, _dispatch: ToolDispatch) -> BoxFuture<'_, StoreResult<()>> {
        Box::pin(async { Ok(()) })
    }

    fn checkpoint(&self) -> Option<&Checkpoint> {
        None
    }

    fn save_checkpoint(&mut self, _checkpoint: Checkpoint) -> BoxFuture<'_, StoreResult<()>> {
        Box::pin(async { Ok(()) })
    }

    fn apply_task_command(
        &mut self,
        _command: TaskCommand,
    ) -> BoxFuture<'_, StoreResult<TaskList>> {
        Box::pin(async { Err(SessionError("this store does not support task lists".into())) })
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
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct SessionError(pub String);

#[derive(Debug, Default)]
pub struct MemorySessionStore {
    messages: Vec<Message>,
    checkpoint: Option<Checkpoint>,
    task_start: Option<usize>,
    run_id: i64,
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
        Box::pin(async { Ok(None) })
    }

    fn append(&mut self, messages: Vec<Message>) -> BoxFuture<'_, StoreResult<()>> {
        Box::pin(async move {
            self.next_sequence += i64::try_from(messages.len()).unwrap_or(0);
            self.messages.extend(messages);
            Ok(())
        })
    }

    fn checkpoint(&self) -> Option<&Checkpoint> {
        self.checkpoint.as_ref()
    }

    fn save_checkpoint(&mut self, checkpoint: Checkpoint) -> BoxFuture<'_, StoreResult<()>> {
        Box::pin(async move {
            self.checkpoint = Some(checkpoint);
            Ok(())
        })
    }

    fn finish(
        &mut self,
        status: RunStatus,
        final_message: Option<Message>,
    ) -> BoxFuture<'_, StoreResult<()>> {
        Box::pin(async move {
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
                        changed = true;
                        match status {
                            RunStatus::Completed => {
                                task.status = crate::planning::TaskStatus::Pending;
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

    fn apply_task_command(
        &mut self,
        command: TaskCommand,
    ) -> BoxFuture<'_, StoreResult<TaskList>> {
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
}

pub(crate) fn tool_message(call_id: &str, outcome: &ToolOutcome) -> Message {
    Message {
        role: crate::model::Role::Tool,
        content: vec![crate::model::Content::ToolResult {
            call_id: call_id.into(),
            result: serde_json::to_value(outcome).expect("serializable tool outcome"),
        }],
        metadata: Default::default(),
    }
}
