use super::*;
use optimal_core::{
    agent::{Agent, RunEvent, RunLimits, RunQueue, RunState},
    model::{
        Content, FinishReason, ModelCapabilities, ModelError, ModelEvent, ModelProvider,
        ModelRequest, ModelSink, ReasoningCapabilities, ReasoningEffort, ReasoningSetting,
        TokenUsage, ToolCall,
    },
    tools::{Field, FieldType, ToolDefinition, ToolPolicy, ToolRegistry},
};
use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
use tokio_util::sync::CancellationToken;

mod approvals;
mod compaction;
mod planning;
mod recovery;

const SESSION: &str = "fixture";
const ANSWER: &str = "One durable answer.";
const RESULT: &str = "fixture diff";

fn spec() -> RunSpec {
    RunSpec {
        provider: "fixture".into(),
        model: "local".into(),
        scope: json!({"workspace":1}),
        reasoning: Default::default(),
    }
}

fn definition() -> ToolDefinition {
    ToolDefinition {
        name: "mutate".into(),
        description: "Report one fixture mutation.".into(),
        fields: [(
            "path".into(),
            Field {
                kind: FieldType::String,
                required: true,
            },
        )]
        .into(),
    }
}

fn tool(path: &str) -> ToolCall {
    ToolCall {
        id: "fixture-call".into(),
        name: "mutate".into(),
        arguments: json!({ "path": path }).to_string(),
    }
}

fn bound(path: &str) -> BoundCall {
    BoundCall {
        call: definition().validate(&tool(path)).unwrap(),
        manual: true,
    }
}

fn assistant_call() -> Message {
    Message {
        role: Role::Assistant,
        content: vec![Content::ToolCall(tool("exact.txt"))],
        metadata: Default::default(),
    }
}

fn outcome() -> ToolOutcome {
    ToolOutcome::Applied {
        result: json!({ "path": "exact.txt", "diff": RESULT }),
    }
}

fn answer() -> Message {
    let mut answer = Message::text(Role::Assistant, ANSWER);
    answer.metadata.usage = Some(TokenUsage {
        prompt_tokens: 17,
        completion_tokens: 3,
        total_tokens: 20,
        cached_input_tokens: None,
        cache_creation_tokens: None,
        cost: Some(serde_json::Number::from_f64(0.00025).unwrap()),
    });
    answer
}

async fn setup(path: &Path) -> (Database, SqliteSessionStore) {
    let db = Database::open(path).await.unwrap();
    let store = db.attach(SESSION, "main").await.unwrap();
    (db, store)
}

struct Fixture {
    model: ModelCapabilities,
    definitions: Vec<ToolDefinition>,
    launches: AtomicUsize,
    contexts: Mutex<Vec<Vec<Message>>>,
    reasoning: Mutex<Vec<ReasoningSetting>>,
}

impl Fixture {
    fn new(tools: bool) -> Self {
        Self {
            model: ModelCapabilities {
                id: "local".into(),
                supports_tools: tools,
                supports_reasoning: false,
                reasoning: None,
                input_modalities: vec!["text".into()],
                output_modalities: vec!["text".into()],
                context_tokens: None,
                max_input_tokens: None,
                max_output_tokens: None,
            },
            definitions: vec![definition()],
            launches: AtomicUsize::new(0),
            contexts: Mutex::new(Vec::new()),
            reasoning: Mutex::new(Vec::new()),
        }
    }

    fn agent(&self) -> Agent<'_> {
        Agent {
            provider: self,
            tools: self,
            policy: self,
            model: "local",
            instructions: &[],
            limits: RunLimits::default(),
        }
    }
}

impl ModelProvider for Fixture {
    fn name(&self) -> &str {
        "fixture"
    }
    fn capabilities(&self, _: &str) -> Option<&ModelCapabilities> {
        Some(&self.model)
    }
    fn stream<'a>(
        &'a self,
        request: ModelRequest<'a>,
        emit: &'a mut ModelSink<'_>,
    ) -> BoxFuture<'a, std::result::Result<FinishReason, ModelError>> {
        Box::pin(async move {
            self.reasoning.lock().unwrap().push(request.reasoning);
            self.contexts
                .lock()
                .unwrap()
                .push(request.messages.to_vec());
            emit(ModelEvent::Started { request_id: None })?;
            if !request.tools.is_empty()
                && request.tool_choice.is_none()
                && request.messages.last().unwrap().role == Role::User
            {
                let proposal = tool("exact.txt");
                emit(ModelEvent::ToolCallStarted {
                    index: 0,
                    id: proposal.id,
                    name: proposal.name,
                })?;
                emit(ModelEvent::ToolArgumentsDelta {
                    index: 0,
                    delta: proposal.arguments,
                })?;
                Ok(FinishReason::ToolCalls)
            } else {
                emit(ModelEvent::TextDelta(ANSWER.into()))?;
                Ok(FinishReason::Stop)
            }
        })
    }
}

impl ToolPolicy for Fixture {
    fn authorize<'a>(&'a self, _: &'a ValidatedCall) -> BoxFuture<'a, Decision> {
        Box::pin(async { Decision::Allow })
    }
    fn requires_approval(&self, _: &ValidatedCall) -> bool {
        true
    }
    fn approval_scope(&self) -> Value {
        spec().scope
    }
}

impl ToolRegistry for Fixture {
    fn definitions(&self) -> &[ToolDefinition] {
        &self.definitions
    }
    fn execute<'a>(
        &'a self,
        call: &'a ValidatedCall,
        _: &'a CancellationToken,
    ) -> BoxFuture<'a, ToolOutcome> {
        Box::pin(async move {
            assert_eq!(call.arguments()["path"], "exact.txt");
            self.launches.fetch_add(1, Ordering::SeqCst);
            outcome()
        })
    }
}
