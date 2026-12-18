use anyhow::Result;
use optimal_core::{
    agent::{Agent, RunEvent, RunLimits, RunQueue, RunState},
    model::{
        BoxFuture, Content, FinishReason, ModelCapabilities, ModelError, ModelEvent, ModelProvider,
        ModelRequest, ModelSink,
    },
    session::SessionStore,
    tools::{
        Decision, Field, FieldType, ToolDefinition, ToolOutcome, ToolPolicy, ToolRegistry,
        ValidatedCall,
    },
};
use serde_json::json;
use tokio_util::sync::CancellationToken;
const DEMO_MODEL: &str = "demo/arithmetic";
const DEMO_PROMPT: &str =
    "Each of six packs has four pencils. Add three loose pencils. How many pencils are there?";

pub async fn demo(store: &mut dyn SessionStore) -> Result<String> {
    let provider = DemoProvider(ModelCapabilities {
        id: DEMO_MODEL.into(),
        supports_tools: true,
        supports_reasoning: false,
        reasoning: None,
        input_modalities: vec!["text".into()],
        output_modalities: vec!["text".into()],
        context_tokens: Some(200_000),
        max_input_tokens: None,
        max_output_tokens: None,
    });
    let tools = Arithmetic::new();
    let agent = Agent {
        provider: &provider,
        model: DEMO_MODEL,
        tools: &tools,
        policy: &tools,
        instructions: &[],
        limits: RunLimits::default(),
    };
    let (_input, mut queue) = RunQueue::new();
    let mut answer = String::new();
    let report = agent
        .run(
            store,
            &mut queue,
            Some(DEMO_PROMPT.into()),
            &CancellationToken::new(),
            |event| {
                if let RunEvent::FinalMessage(message) = event {
                    for block in &message.content {
                        if let Content::Text { text } = block {
                            answer.push_str(text);
                        }
                    }
                }
            },
        )
        .await;
    anyhow::ensure!(report.state == RunState::Completed, "Demo did not complete");
    Ok(answer)
}
struct Arithmetic {
    definitions: Vec<ToolDefinition>,
}

impl Arithmetic {
    fn new() -> Self {
        Self {
            definitions: [
                ("multiply", "Multiply two signed integers"),
                ("add", "Add two signed integers"),
            ]
            .into_iter()
            .map(|(name, description)| ToolDefinition {
                name: name.into(),
                description: description.into(),
                fields: ["left", "right"]
                    .into_iter()
                    .map(|key| {
                        (
                            key.into(),
                            Field {
                                kind: FieldType::Integer,
                                required: true,
                            },
                        )
                    })
                    .collect(),
            })
            .collect(),
        }
    }
}

impl ToolRegistry for Arithmetic {
    fn definitions(&self) -> &[ToolDefinition] {
        &self.definitions
    }

    fn execute<'a>(
        &'a self,
        call: &'a ValidatedCall,
        _: &'a CancellationToken,
    ) -> BoxFuture<'a, ToolOutcome> {
        Box::pin(async move {
            let left = call.arguments()["left"].as_i64();
            let right = call.arguments()["right"].as_i64();
            let result = left.zip(right).and_then(|(left, right)| match call.name() {
                "multiply" => left.checked_mul(right),
                "add" => left.checked_add(right),
                _ => None,
            });
            match result {
                Some(value) => ToolOutcome::Success {
                    result: json!(value),
                },
                None => ToolOutcome::Failed {
                    message: "Result or operand exceeds the signed 64-bit integer range.".into(),
                    code: None,
                },
            }
        })
    }
}

impl ToolPolicy for Arithmetic {
    fn authorize<'a>(&'a self, call: &'a ValidatedCall) -> BoxFuture<'a, Decision> {
        Box::pin(async move {
            if matches!(call.name(), "multiply" | "add") {
                Decision::Allow
            } else {
                Decision::Deny
            }
        })
    }
}

struct DemoProvider(ModelCapabilities);

impl ModelProvider for DemoProvider {
    fn name(&self) -> &str {
        "demo"
    }

    fn capabilities(&self, model: &str) -> Option<&ModelCapabilities> {
        (model == self.0.id).then_some(&self.0)
    }

    fn stream<'a>(
        &'a self,
        request: ModelRequest<'a>,
        emit: &'a mut ModelSink<'_>,
    ) -> BoxFuture<'a, Result<FinishReason, ModelError>> {
        Box::pin(async move {
            let message = request
                .messages
                .last()
                .ok_or(ModelError::Request("empty demo context"))?;
            emit(ModelEvent::Started { request_id: None })?;
            if request.tools.is_empty() || request.tool_choice.is_some() {
                emit(ModelEvent::TextDelta(
                    "Six packs of four pencils plus three loose pencils makes 27 pencils.".into(),
                ))?;
                return Ok(FinishReason::Stop);
            }
            match message.content.as_slice() {
                [Content::Text { text }] if text == DEMO_PROMPT => {
                    demo_call(emit, "multiply-packs", "multiply", 6, 4)
                }
                [Content::ToolResult { call_id, result }] if call_id == "multiply-packs" => {
                    demo_call(emit, "add-loose", "add", demo_value(result)?, 3)
                }
                [Content::ToolResult { call_id, result }] if call_id == "add-loose" => {
                    emit(ModelEvent::TextDelta(format!(
                        "There are {} pencils.",
                        demo_value(result)?
                    )))?;
                    Ok(FinishReason::Stop)
                }
                _ => Err(ModelError::Request("unexpected demo context")),
            }
        })
    }
}

fn demo_value(result: &serde_json::Value) -> Result<i64, ModelError> {
    result["result"]
        .as_i64()
        .ok_or(ModelError::Protocol("demo tool failed"))
}

fn demo_call(
    emit: &mut ModelSink<'_>,
    id: &str,
    name: &str,
    left: i64,
    right: i64,
) -> Result<FinishReason, ModelError> {
    emit(ModelEvent::ToolCallStarted {
        index: 0,
        id: id.into(),
        name: name.into(),
    })?;
    emit(ModelEvent::ToolArgumentsDelta {
        index: 0,
        delta: format!("{{\"left\":{left},"),
    })?;
    emit(ModelEvent::ToolArgumentsDelta {
        index: 0,
        delta: format!("\"right\":{right}}}"),
    })?;
    Ok(FinishReason::ToolCalls)
}
