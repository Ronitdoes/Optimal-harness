use optimal_core::{
    agent::{Agent, ModelOutcome, RunError, RunEvent, RunLimits, RunQueue, RunState},
    model::{
        BoxFuture, Content, FinishReason, Message, ModelCapabilities, ModelError, ModelEvent,
        ModelProvider, ModelRequest, ModelSink, Role, ToolChoice,
    },
    session::{MemorySessionStore, SessionStore, StoreResult},
    tools::{
        Decision, Field, FieldType, ToolDefinition, ToolOutcome, ToolPolicy, ToolRegistry,
        ValidatedCall,
    },
};
use serde_json::json;
use std::{
    collections::VecDeque,
    future::pending,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio_util::sync::CancellationToken;

mod batching;
mod browser;
mod deadlines_and_limits;
mod planning;
mod steering_and_cancel;
mod validation;

#[tokio::test]
async fn manual_compaction_uses_the_writer_without_dispatching_a_turn() {
    let notes = json!({"notes":{"M1":"Inspected the parser"},"rules":[],"facts":[],"decisions":[],"status":[],"open":[],"earlier":""});
    let provider = Provider::new([Turn::stop(&notes.to_string())]);
    let tools = Tools::new(Decision::Allow);
    let mut agent = agent(&provider, &tools);
    agent.limits.compact_only = true;
    let mut store = MemorySessionStore::default();
    store
        .append(vec![
            Message::text(Role::User, "Review parser"),
            Message::text(Role::Assistant, "source ".repeat(2500)),
        ])
        .await
        .unwrap();
    let report = agent
        .run(
            &mut store,
            &mut RunQueue::new().1,
            Some("/compact".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    report.result.unwrap();
    assert_eq!(store.checkpoint().unwrap().through, 2);
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    assert_eq!(*provider.offered_tools.lock().unwrap(), [0]);
    assert!(tools.dispatches.lock().unwrap().is_empty());
}

struct Turn {
    events: Vec<ModelEvent>,
    finish: FinishReason,
    hold_open: bool,
}

impl Turn {
    fn stop(text: &str) -> Self {
        Self {
            events: vec![ModelEvent::TextDelta(text.into())],
            finish: FinishReason::Stop,
            hold_open: false,
        }
    }

    fn calls(args: &[(&str, &str)]) -> Self {
        Self::calls_named("echo", args)
    }

    fn calls_named(name: &str, args: &[(&str, &str)]) -> Self {
        let mut events = Vec::new();
        for (index, (id, arguments)) in args.iter().enumerate() {
            let index = index as u32;
            events.push(ModelEvent::ToolCallStarted {
                index,
                id: (*id).into(),
                name: name.into(),
            });
            events.push(ModelEvent::ToolArgumentsDelta {
                index,
                delta: (*arguments).into(),
            });
        }
        Self {
            events,
            finish: FinishReason::ToolCalls,
            hold_open: false,
        }
    }
}

const MODEL: &str = "fixture";
const ARGS: &str = r#"{"text":"sample"}"#;

struct Provider {
    turns: Mutex<VecDeque<Turn>>,
    requests: Mutex<Vec<Vec<Message>>>,
    offered_tools: Mutex<Vec<usize>>,
    tool_choices: Mutex<Vec<Option<ToolChoice>>>,
    output_caps: Mutex<Vec<u64>>,
    capabilities: ModelCapabilities,
    trailing_feedback: bool,
}

impl Provider {
    fn new(turns: impl IntoIterator<Item = Turn>) -> Self {
        Self {
            turns: Mutex::new(turns.into_iter().collect()),
            requests: Mutex::new(Vec::new()),
            offered_tools: Mutex::new(Vec::new()),
            tool_choices: Mutex::new(Vec::new()),
            output_caps: Mutex::new(Vec::new()),
            trailing_feedback: false,
            capabilities: ModelCapabilities {
                id: MODEL.into(),
                supports_tools: true,
                supports_reasoning: false,
                reasoning: None,
                input_modalities: vec!["text".into()],
                output_modalities: vec!["text".into()],
                context_tokens: None,
                max_input_tokens: None,
                max_output_tokens: None,
            },
        }
    }
}

impl ModelProvider for Provider {
    fn name(&self) -> &str {
        "fixture"
    }

    fn supports_trailing_feedback(&self) -> bool {
        self.trailing_feedback
    }

    fn capabilities(&self, model: &str) -> Option<&ModelCapabilities> {
        (model == MODEL).then_some(&self.capabilities)
    }

    fn stream<'a>(
        &'a self,
        request: ModelRequest<'a>,
        emit: &'a mut ModelSink<'_>,
    ) -> BoxFuture<'a, Result<FinishReason, ModelError>> {
        Box::pin(async move {
            self.offered_tools.lock().unwrap().push(request.tools.len());
            self.tool_choices.lock().unwrap().push(request.tool_choice);
            self.output_caps
                .lock()
                .unwrap()
                .push(request.max_output_tokens.unwrap_or(0));
            self.requests
                .lock()
                .unwrap()
                .push(request.messages.to_vec());
            let turn = self
                .turns
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected model request");
            emit(ModelEvent::Started { request_id: None })?;
            for event in turn.events {
                emit(event)?;
            }
            if turn.hold_open {
                pending::<()>().await;
            }
            Ok(turn.finish)
        })
    }
}

struct Tools {
    def: [ToolDefinition; 1],
    policy: Decision,
    approvals: AtomicUsize,
    manual_decisions: Option<Mutex<Vec<String>>>,
    dispatches: Mutex<Vec<String>>,
    stop_execution: Option<CancellationToken>,
    blocked_call: Option<&'static str>,
    read_group: Option<tokio::sync::Barrier>,
    completed_reads: AtomicUsize,
}

impl Tools {
    fn new(policy: Decision) -> Self {
        Self {
            def: [ToolDefinition {
                name: "echo".into(),
                description: "Echo the supplied text".into(),
                fields: [(
                    "text".into(),
                    Field {
                        kind: FieldType::String,
                        required: true,
                    },
                )]
                .into(),
            }],
            policy,
            approvals: AtomicUsize::new(0),
            manual_decisions: None,
            dispatches: Mutex::new(Vec::new()),
            stop_execution: None,
            blocked_call: None,
            read_group: None,
            completed_reads: AtomicUsize::new(0),
        }
    }

    fn read_fixture() -> Self {
        let mut tools = Self::new(Decision::Allow);
        tools.def[0].name = "read_file".into();
        tools.def[0].fields = [
            (
                "path".into(),
                Field {
                    kind: FieldType::String,
                    required: true,
                },
            ),
            (
                "start_line".into(),
                Field {
                    kind: FieldType::Integer,
                    required: true,
                },
            ),
        ]
        .into();
        tools
    }
}

impl ToolRegistry for Tools {
    fn definitions(&self) -> &[ToolDefinition] {
        &self.def
    }

    fn supports_parallel(&self, call: &ValidatedCall) -> bool {
        self.read_group.is_some() && call.id().starts_with("read-")
    }

    fn execute<'a>(
        &'a self,
        call: &'a ValidatedCall,
        _: &'a CancellationToken,
    ) -> BoxFuture<'a, ToolOutcome> {
        Box::pin(async move {
            self.dispatches.lock().unwrap().push(call.id().into());
            if let Some(group) = &self.read_group {
                if self.supports_parallel(call) {
                    group.wait().await;
                    self.completed_reads.fetch_add(1, Ordering::Relaxed);
                } else {
                    assert_eq!(self.completed_reads.load(Ordering::Relaxed), 4);
                }
            }
            if self.blocked_call == Some(call.id()) {
                pending::<()>().await;
            }
            if let Some(token) = &self.stop_execution {
                token.cancel();
                pending::<()>().await;
            }
            if call.name() == "read_file" {
                return ToolOutcome::Success {
                    result: json!({
                        "path": call.arguments()["path"],
                        "revision": if call.id().ends_with("-old") { "old" } else { "new" },
                        "lines": [{"number": call.arguments()["start_line"], "text": "fixture"}],
                    }),
                };
            }
            if call.name() == "write_file" {
                return ToolOutcome::Applied {
                    result: call.arguments()["text"].clone(),
                };
            }
            ToolOutcome::Success {
                result: call.arguments()["text"].clone(),
            }
        })
    }
}

impl ToolPolicy for Tools {
    fn authorize<'a>(&'a self, _: &'a ValidatedCall) -> BoxFuture<'a, Decision> {
        Box::pin(async move {
            self.approvals.fetch_add(1, Ordering::Relaxed);
            self.policy
        })
    }

    fn requires_approval(&self, _: &ValidatedCall) -> bool {
        self.manual_decisions.is_some()
    }

    fn approve_ephemeral<'a>(&'a self, call: &'a ValidatedCall) -> BoxFuture<'a, Decision> {
        Box::pin(async move {
            self.manual_decisions
                .as_ref()
                .unwrap()
                .lock()
                .unwrap()
                .push(call.id().into());
            Decision::Allow
        })
    }
}

fn agent<'a>(provider: &'a Provider, tools: &'a Tools) -> Agent<'a> {
    Agent {
        provider,
        tools,
        policy: tools,
        model: MODEL,
        instructions: &[],
        limits: RunLimits::default(),
    }
}
