use crate::{
    model::{BoxFuture, Message, ModelAttempt},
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

/// One branch's conversation and the journal for its current run.
pub trait SessionStore: Send {
    fn history(&self) -> &[Message];
    fn is_durable(&self) -> bool {
        false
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

    fn checkpoint(&self) -> Option<&Checkpoint> {
        None
    }

    fn save_checkpoint(&mut self, _checkpoint: Checkpoint) -> BoxFuture<'_, StoreResult<()>> {
        Box::pin(async { Ok(()) })
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct SessionError(pub String);

#[derive(Debug, Default)]
pub struct MemorySessionStore {
    messages: Vec<Message>,
    checkpoint: Option<Checkpoint>,
}

impl SessionStore for MemorySessionStore {
    fn history(&self) -> &[Message] {
        &self.messages
    }

    fn append(&mut self, messages: Vec<Message>) -> BoxFuture<'_, StoreResult<()>> {
        Box::pin(async move {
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
