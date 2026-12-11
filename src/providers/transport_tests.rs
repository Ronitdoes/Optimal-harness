use super::*;
use crate::{
    agent::{Agent, ModelOutcome, RunError, RunEvent, RunLimits, RunQueue, RunState},
    model::{Content, Message, ModelEvent, ReasoningEffort, ReasoningSetting, Role},
    session::{MemorySessionStore, SessionStore},
    tools::{
        Decision, Field, FieldType, ToolDefinition, ToolOutcome, ToolPolicy, ToolRegistry,
        ValidatedCall,
    },
};
use reqwest::Url;
use serde_json::{Value, json};
use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

const KEY: &str = "sanitized-fixture-key";
const TOOL_MODEL: &str = "fixture/tool-model";
const TEXT_MODEL: &str = "fixture/text-model";
const CATALOG: &str = include_str!("../../tests/fixtures/provider-transport/catalog.json");
const TOOL_ARGUMENTS: &str =
    include_str!("../../tests/fixtures/provider-transport/tool-arguments.sse");
const ERROR: &str = include_str!("../../tests/fixtures/provider-transport/error-after-finish.sse");
const DUPLICATE: &str = include_str!("../../tests/fixtures/provider-transport/duplicate-event.sse");
const MALFORMED: &str = include_str!("../../tests/fixtures/provider-transport/malformed-json.sse");
const RATE_LIMIT: &str = include_str!("../../tests/fixtures/provider-transport/rate-limit.json");
const STOP: &str = include_str!("../../tests/fixtures/provider-transport/stop.sse");
const DONE: &str = "data: [DONE]\n\n";

fn fixture_provider(base: &Url, source: &str) -> Provider {
    let mut definition: Provider = serde_json::from_str(source).unwrap();
    for model in definition.models.values_mut() {
        for route in &mut model.routes {
            route.base_url = Some(base.to_string());
        }
    }
    definition
}

fn fixture_router(base: Url, attempts: u32) -> OpenRouter {
    OpenRouter::with_definition(
        KEY,
        Arc::new(fixture_provider(&base, CATALOG)),
        false,
        attempts,
    )
    .unwrap()
}

fn fixture_with_reasoning(base: Url, required: bool, effort: &[&str]) -> OpenRouter {
    let mut definition = fixture_provider(&base, CATALOG);
    let model = definition.models.get_mut(TOOL_MODEL).unwrap();
    model.reasoning.required = required;
    model.reasoning.effort = effort.iter().map(|value| (*value).into()).collect();
    OpenRouter::with_definition(KEY, Arc::new(definition), false, 1).unwrap()
}

fn finish(reason: &str) -> String {
    let frame =
        json!({"id":"fixture-call","choices":[{"index":0,"delta":{},"finish_reason":reason}]});
    format!("data: {frame}\n\n")
}

fn with_arguments(tail: &str) -> String {
    // Ensure an event delimiter even if the fixture has been converted to native line endings.
    format!("{TOOL_ARGUMENTS}\n{tail}")
}

struct Reply {
    status: u16,
    content_type: &'static str,
    body: String,
    retry_after: Option<u64>,
    rate_limit_reset: Option<u128>,
    hold: Option<CancellationToken>,
    missing_bytes: usize,
    headers: Vec<(&'static str, &'static str)>,
    split_at: Option<usize>,
    disconnect: bool,
}

impl Reply {
    fn sse(body: impl Into<String>) -> Self {
        Self::new(200, "text/event-stream; charset=utf-8", body)
    }

    fn new(status: u16, content_type: &'static str, body: impl Into<String>) -> Self {
        Self {
            status,
            content_type,
            body: body.into(),
            retry_after: None,
            rate_limit_reset: None,
            hold: None,
            missing_bytes: 0,
            headers: Vec::new(),
            split_at: None,
            disconnect: false,
        }
    }
}

struct Request {
    line: String,
    headers: BTreeMap<String, String>,
    body: Value,
}

async fn read_request(stream: &mut TcpStream) -> Request {
    let mut stream = BufReader::new(stream);
    let mut line = String::new();
    stream.read_line(&mut line).await.unwrap();
    let mut headers = BTreeMap::new();
    loop {
        let mut header = String::new();
        assert_ne!(stream.read_line(&mut header).await.unwrap(), 0);
        if header == "\r\n" {
            break;
        }
        let (name, value) = header.split_once(':').unwrap();
        headers.insert(name.to_ascii_lowercase(), value.trim().into());
    }
    let length = headers
        .get("content-length")
        .map_or(0, |value: &String| value.parse().unwrap());
    let mut body = vec![0; length];
    stream.read_exact(&mut body).await.unwrap();
    let body = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).unwrap()
    };
    Request {
        line: line.trim_end().into(),
        headers,
        body,
    }
}

async fn server(replies: Vec<Reply>) -> (Url, JoinHandle<Vec<Request>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = Url::parse(&format!(
        "http://{}/api/v1/",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let server = tokio::spawn(async move {
        let mut requests = Vec::new();
        for reply in replies {
            let (mut stream, _) = listener.accept().await.unwrap();
            requests.push(read_request(&mut stream).await);
            if reply.disconnect {
                continue;
            }
            let length = reply.body.len() + reply.missing_bytes;
            let mut headers = format!(
                "HTTP/1.1 {} Fixture\r\nContent-Type: {}\r\nContent-Length: {length}\r\nConnection: close\r\n",
                reply.status, reply.content_type
            );
            if let Some(delay) = reply.retry_after {
                headers.push_str(&format!("Retry-After: {delay}\r\n"));
            }
            if let Some(reset) = reply.rate_limit_reset {
                headers.push_str(&format!("X-RateLimit-Reset: {reset}\r\n"));
            }
            for (name, value) in reply.headers {
                headers.push_str(&format!("{name}: {value}\r\n"));
            }
            headers.push_str("\r\n");
            stream.write_all(headers.as_bytes()).await.unwrap();
            let body = reply.body.as_bytes();
            if let Some(at) = reply.split_at {
                stream.write_all(&body[..at]).await.unwrap();
                tokio::time::sleep(Duration::from_millis(10)).await;
                stream.write_all(&body[at..]).await.unwrap();
            } else {
                stream.write_all(body).await.unwrap();
            }
            if let Some(token) = reply.hold {
                token.cancelled().await;
            }
        }
        requests
    });
    (base, server)
}

async fn requests(server: JoinHandle<Vec<Request>>) -> Vec<Request> {
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap()
}

struct CountingTool {
    definitions: [ToolDefinition; 1],
    authorizations: AtomicUsize,
    dispatches: AtomicUsize,
}

impl CountingTool {
    fn new() -> Self {
        Self {
            definitions: [ToolDefinition {
                name: "lookup".into(),
                description: "Look up a fixture".into(),
                fields: [(
                    "name".into(),
                    Field {
                        kind: FieldType::String,
                        required: true,
                    },
                )]
                .into(),
            }],
            authorizations: AtomicUsize::new(0),
            dispatches: AtomicUsize::new(0),
        }
    }
}

impl ToolRegistry for CountingTool {
    fn definitions(&self) -> &[ToolDefinition] {
        &self.definitions
    }

    fn execute<'a>(
        &'a self,
        call: &'a ValidatedCall,
        _: &'a CancellationToken,
    ) -> BoxFuture<'a, ToolOutcome> {
        Box::pin(async move {
            self.dispatches.fetch_add(1, Ordering::Relaxed);
            assert_eq!(call.arguments()["name"], "sample");
            ToolOutcome::Success {
                result: json!("found"),
            }
        })
    }
}

impl ToolPolicy for CountingTool {
    fn authorize<'a>(&'a self, _: &'a ValidatedCall) -> BoxFuture<'a, Decision> {
        Box::pin(async move {
            self.authorizations.fetch_add(1, Ordering::Relaxed);
            Decision::Allow
        })
    }
}

fn agent<'a>(provider: &'a OpenRouter, tools: &'a CountingTool, model: &'a str) -> Agent<'a> {
    Agent {
        provider,
        model,
        tools,
        policy: tools,
        instructions: &[],
        limits: RunLimits {
            wall_time: Duration::from_secs(20),
            ..RunLimits::default()
        },
    }
}

#[tokio::test]
async fn bundled_provider_model_metadata_needs_no_discovery_request() {
    let known = "openrouter/auto";
    let retired = "google/gemini-2.5-flash";
    let listing = models(OPENROUTER_ID).await.unwrap();
    let provider = crate::openrouter::OpenRouter::connect(KEY).await.unwrap();
    assert_eq!(listing.len(), provider.models().count());
    assert_eq!(
        provider.capabilities(known).unwrap().context_tokens,
        Some(2_000_000)
    );
    #[cfg(all(windows, feature = "desktop"))]
    assert_eq!(
        crate::openrouter::public_context_windows().await.unwrap()[known],
        2_000_000
    );
    assert!(provider.chat(retired).await.is_err());
    assert!(provider.chat("openrouter/missing-fixture").await.is_err());

    let (base, fixture) = server(vec![Reply::sse(STOP)]).await;
    let mut definition = provider.definition.as_ref().clone();
    for route in &mut definition.models.get_mut(known).unwrap().routes {
        route.base_url = Some(base.to_string());
    }
    let router = OpenRouter::with_definition(KEY, Arc::new(definition), false, 1).unwrap();
    let request = ModelRequest {
        model: known,
        messages: &[],
        tools: &[],
        tool_choice: None,
        max_output_tokens: None,
        reasoning: ReasoningSetting::Auto,
    };
    assert_eq!(
        router.stream(request, &mut |_| Ok(())).await.unwrap(),
        FinishReason::Stop
    );
    let calls = requests(fixture).await;
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].line, "POST /api/v1/chat/completions HTTP/1.1");
    assert_eq!(calls[0].body["model"], known);
}

#[tokio::test]
async fn catalog_policy_selects_gateway_reasoning_independently_of_provider_id() {
    let (base, fixture) = server(vec![Reply::sse(STOP), Reply::sse(STOP)]).await;
    let mut definition = fixture_provider(&base, CATALOG);
    let gateway = transport::GatewayClient::new(KEY, false, 1).unwrap();
    for policy in [ChatPolicy::OpenRouter, ChatPolicy::Standard] {
        definition.chat_policy = policy;
        let connection = chat::Chat::connect_model(
            "fixture-provider",
            TOOL_MODEL,
            &definition,
            |_| Ok(None),
            Some(gateway.clone()),
        )
        .await
        .unwrap();
        let request = ModelRequest {
            model: TOOL_MODEL,
            messages: &[],
            tools: &[],
            tool_choice: None,
            max_output_tokens: None,
            reasoning: ReasoningSetting::On,
        };
        assert_eq!(
            connection.stream(request, &mut |_| Ok(())).await.unwrap(),
            FinishReason::Stop
        );
    }
    let calls = requests(fixture).await;
    assert_eq!(calls[0].body["reasoning"], json!({"enabled": true}));
    assert_eq!(calls[0].body["provider"]["require_parameters"], true);
    assert!(calls[1].body.get("reasoning").is_none());
    assert!(calls[1].body.get("provider").is_none());
}

#[tokio::test]
async fn clean_tool_finish_authorizes_and_dispatches_once() {
    let accounting_frame = concat!(
        "data: {\"id\":\"fixture-call\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"\"},",
        "\"finish_reason\":\"tool_calls\"}],\"usage\":{\"total_tokens\":24}}\n\n"
    );
    let stream = with_arguments(&format!("{}{accounting_frame}{DONE}", finish("tool_calls")));
    let (base, server) = server(vec![Reply::sse(stream), Reply::sse(STOP)]).await;
    let provider = fixture_with_reasoning(base, true, &["high"]);
    assert_eq!(provider.models().count(), 2);
    let model = provider.capabilities(TOOL_MODEL).unwrap();
    assert!(model.supports_tools && model.supports_reasoning);
    assert_eq!(model.max_output_tokens, Some(1024));
    let tools = CountingTool::new();
    let mut store = MemorySessionStore::default();
    let (_, mut queue) = RunQueue::new();
    let mut tool_finish_seen = false;
    let mut text = String::new();
    let mut reasoning = String::new();
    let mut configured = agent(&provider, &tools, TOOL_MODEL);
    configured.limits.reasoning = ReasoningSetting::Effort(ReasoningEffort::High);
    let report = configured
        .run(
            &mut store,
            &mut queue,
            Some("Look it up".into()),
            &CancellationToken::new(),
            |event| match event {
                RunEvent::ModelEnded(ModelOutcome::Finished(FinishReason::ToolCalls)) => {
                    assert_eq!(tools.authorizations.load(Ordering::Relaxed), 0);
                    assert_eq!(tools.dispatches.load(Ordering::Relaxed), 0);
                    tool_finish_seen = true;
                }
                RunEvent::TextDelta(delta) => text.push_str(delta),
                RunEvent::ReasoningDelta(delta) => reasoning.push_str(delta),
                _ => {}
            },
        )
        .await;
    report.result.unwrap();
    assert!(tool_finish_seen);
    assert_eq!(tools.authorizations.load(Ordering::Relaxed), 1);
    assert_eq!(tools.dispatches.load(Ordering::Relaxed), 1);
    assert_eq!(text, "Looking up the sample.Found the sample.");
    assert_eq!(reasoning, "Check the sample");
    assert!(
        store.history()[1]
            .content
            .contains(&Content::Reasoning { text: reasoning })
    );
    assert_eq!(
        store
            .history()
            .iter()
            .map(|message| message.role)
            .collect::<Vec<_>>(),
        [Role::User, Role::Assistant, Role::Tool, Role::Assistant]
    );
    assert_eq!(
        store.history()[1].metadata.request_id.as_deref(),
        Some("fixture-call")
    );
    assert_eq!(
        store.history()[1]
            .metadata
            .usage
            .as_ref()
            .unwrap()
            .total_tokens,
        24
    );
    assert_eq!(
        store.history()[1].metadata.finish_reason,
        Some(FinishReason::ToolCalls)
    );
    let requests = requests(server).await;
    for request in &requests {
        assert_eq!(request.headers["authorization"], format!("Bearer {KEY}"));
    }
    let first = &requests[0];
    assert_eq!(first.body["reasoning"], json!({"effort": "high"}));
    assert_eq!(requests[1].body["reasoning"], first.body["reasoning"]);
    assert_eq!(first.line, "POST /api/v1/chat/completions HTTP/1.1");
    assert_eq!(first.headers["accept"], "text/event-stream");
    assert_eq!(first.body["model"], TOOL_MODEL);
    assert_eq!(first.body["stream"], true);
    assert_eq!(first.body["max_tokens"], 1024);
    assert_eq!(
        first.body["tools"][0]["function"]["parameters"]["additionalProperties"],
        false
    );
    let messages = &requests[1].body["messages"];
    assert_eq!(
        messages[1]["tool_calls"][0]["function"]["arguments"],
        "{\"name\":\"sample\"}"
    );
    assert_eq!(
        messages[1]["reasoning_details"],
        json!([{"type":"reasoning.text","index":0,"text":"Check the sample","signature":"fixture-signature"}])
    );
    assert_eq!(messages[2]["tool_call_id"], "call_fixture");
    assert_eq!(
        serde_json::from_str::<Value>(messages[2]["content"].as_str().unwrap()).unwrap()["result"],
        "found"
    );
}

#[tokio::test]
async fn optional_reasoning_modes_encode_only_the_requested_overrides() {
    let (base, server) = server(vec![Reply::sse(STOP), Reply::sse(STOP), Reply::sse(STOP)]).await;
    let provider = fixture_with_reasoning(base, false, &[]);
    let capability = provider
        .capabilities(TOOL_MODEL)
        .unwrap()
        .reasoning
        .as_ref()
        .unwrap();
    assert!(capability.efforts.is_empty());
    assert_eq!(capability.default_enabled, None);
    for reasoning in [
        ReasoningSetting::Auto,
        ReasoningSetting::On,
        ReasoningSetting::Off,
    ] {
        let request = ModelRequest {
            model: TOOL_MODEL,
            messages: &[],
            tools: &[],
            tool_choice: None,
            max_output_tokens: None,
            reasoning,
        };
        provider.stream(request, &mut |_| Ok(())).await.unwrap();
    }
    let calls = requests(server).await;
    assert!(calls[0].body.get("reasoning").is_none());
    assert!(calls[0].body.get("provider").is_none());
    assert_eq!(calls[1].body["reasoning"], json!({"enabled": true}));
    assert_eq!(calls[2].body["reasoning"], json!({"enabled": false}));
    assert_eq!(calls[1].body["provider"]["require_parameters"], true);
    assert_eq!(calls[2].body["provider"]["require_parameters"], true);
}

#[tokio::test]
async fn rejects_unavailable_reasoning_before_requesting_a_completion() {
    let (base, server) = server(vec![]).await;
    let provider = fixture_with_reasoning(base, true, &["high"]);
    for (model, reasoning) in [
        (TOOL_MODEL, ReasoningSetting::Off),
        (TOOL_MODEL, ReasoningSetting::Effort(ReasoningEffort::Low)),
        (TEXT_MODEL, ReasoningSetting::On),
    ] {
        let request = ModelRequest {
            model,
            messages: &[],
            tools: &[],
            tool_choice: None,
            max_output_tokens: None,
            reasoning,
        };
        let error = provider
            .stream(request, &mut |_| panic!("unexpected provider event"))
            .await
            .unwrap_err();
        assert!(matches!(error, ModelError::Request(message) if message.contains("choose Auto")));
    }
    assert_eq!(requests(server).await.len(), 0);
}

#[tokio::test]
async fn complete_arguments_do_not_dispatch_on_unclean_or_unsupported_finishes() {
    let clean_finish = finish("tool_calls");
    let cases = [
        (
            format!("{clean_finish}{ERROR}"),
            ModelOutcome::Failed(ModelError::Provider { code: Some(502) }),
        ),
        (clean_finish, ModelOutcome::Failed(ModelError::Interrupted)),
        (
            DONE.into(),
            ModelOutcome::Failed(ModelError::Protocol(
                "terminal marker without a finish reason",
            )),
        ),
        (
            format!("{}{DONE}", finish("length")),
            ModelOutcome::Finished(FinishReason::Length),
        ),
        (
            format!("{}{DONE}", finish("content_filter")),
            ModelOutcome::Finished(FinishReason::ContentFilter),
        ),
        (
            format!("{}{DONE}", finish("fixture-unknown")),
            ModelOutcome::Finished(FinishReason::Unknown("fixture-unknown".into())),
        ),
        (
            format!("{}{DONE}", finish("stop")),
            ModelOutcome::Finished(FinishReason::Stop),
        ),
        (
            format!("{MALFORMED}\n{DONE}"),
            ModelOutcome::Failed(ModelError::Protocol("malformed chat chunk")),
        ),
        (
            format!("{DUPLICATE}\n{}{DONE}", finish("tool_calls")),
            ModelOutcome::Failed(ModelError::Protocol("invalid or repeated tool header")),
        ),
        (
            format!("{}{DONE}{ERROR}", finish("tool_calls")),
            ModelOutcome::Failed(ModelError::Protocol("data after the terminal marker")),
        ),
    ];
    for (tail, outcome) in cases {
        let truncated = outcome == ModelOutcome::Finished(FinishReason::Length);
        let mut replies = vec![Reply::sse(with_arguments(&tail))];
        if truncated {
            replies.push(Reply::sse(format!("{}{DONE}", finish("length"))));
        }
        let (base, server) = server(replies).await;
        let provider = fixture_router(base, 1);
        let tools = CountingTool::new();
        let mut store = MemorySessionStore::default();
        let (_, mut queue) = RunQueue::new();
        let report = agent(&provider, &tools, TOOL_MODEL)
            .run(
                &mut store,
                &mut queue,
                Some("Look it up".into()),
                &CancellationToken::new(),
                |_| {},
            )
            .await;
        assert!(report.result.is_err(), "{tail}");
        assert_eq!(report.model_outcome.as_ref(), Some(&outcome), "{tail}");
        assert_eq!(tools.authorizations.load(Ordering::Relaxed), 0, "{tail}");
        assert_eq!(tools.dispatches.load(Ordering::Relaxed), 0, "{tail}");
        let expected = if truncated {
            assert!(matches!(
                store.history()[1].content.as_slice(),
                [Content::Text { text }] if text == "Looking up the sample."
            ));
            2
        } else {
            1
        };
        assert_eq!(store.history().len(), expected);
        assert_eq!(requests(server).await.len(), if truncated { 2 } else { 1 });
    }
}

#[tokio::test]
async fn clean_tool_calls_finish_with_truncated_arguments_characterizes_parse_boundary() {
    let truncated_args = TOOL_ARGUMENTS.replace(r#"\"sample\"}"#, r#"\"sample\""#);
    let truncated_sse = format!("{truncated_args}\n{}{DONE}", finish("tool_calls"));
    let valid_sse = with_arguments(&format!("{}{DONE}", finish("tool_calls")));

    // 1. At the provider layer, clean SSE termination yields FinishReason::ToolCalls
    //    with the accumulated truncated argument string.
    let (base, _server) = server(vec![Reply::sse(truncated_sse.clone())]).await;
    let provider = fixture_router(base, 1);
    let capabilities = provider.capabilities(TOOL_MODEL).unwrap();
    let user_msg = [Message::text(Role::User, "Look it up")];
    let def = CountingTool::new();
    let mut accumulated = String::new();
    let finish_reason = provider
        .stream(
            ModelRequest {
                model: TOOL_MODEL,
                messages: &user_msg,
                tools: def.definitions(),
                tool_choice: None,
                max_output_tokens: capabilities.max_output_tokens,
                reasoning: ReasoningSetting::Auto,
            },
            &mut |event| {
                if let ModelEvent::ToolArgumentsDelta { delta, .. } = event {
                    accumulated.push_str(&delta);
                }
                Ok(())
            },
        )
        .await
        .unwrap();
    assert_eq!(finish_reason, FinishReason::ToolCalls);
    assert_eq!(accumulated, "{\"name\":\"sample\"");

    // 2. At the agent layer, clean finish + malformed arguments enters parse correction
    //    and dispatches once the model re-emits valid JSON.
    let (base, server) = server(vec![
        Reply::sse(truncated_sse),
        Reply::sse(valid_sse),
        Reply::sse(STOP),
    ])
    .await;
    let provider = fixture_router(base, 1);
    let tools = CountingTool::new();
    let mut store = MemorySessionStore::default();
    let (_, mut queue) = RunQueue::new();
    let report = agent(&provider, &tools, TOOL_MODEL)
        .run(
            &mut store,
            &mut queue,
            Some("Look it up".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    assert_eq!(report.state, RunState::Completed);
    assert_eq!(tools.dispatches.load(Ordering::Relaxed), 1);
    assert_eq!(requests(server).await.len(), 3);
}

#[tokio::test]
async fn response_byte_limit_rejects_many_valid_frames_before_dispatch() {
    let frame = format!(": {}\n\n", "x".repeat(64 * 1024 - 4));
    let mut stream = with_arguments(&finish("tool_calls"));
    stream.push_str(&frame.repeat(sse::MAX_STREAM_BYTES / frame.len()));
    stream.push_str(DONE);
    let (base, server) = server(vec![Reply::sse(stream)]).await;
    let provider = fixture_router(base, 1);
    let tools = CountingTool::new();
    let mut agent = agent(&provider, &tools, TOOL_MODEL);
    agent.limits.wall_time = Duration::from_secs(20);
    let report = agent
        .run(
            &mut MemorySessionStore::default(),
            &mut RunQueue::new().1,
            Some("Look it up".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    assert_eq!(
        report.model_outcome,
        Some(ModelOutcome::Failed(ModelError::Protocol(
            "provider response exceeds the 32 MiB stream limit"
        )))
    );
    assert_eq!(tools.authorizations.load(Ordering::Relaxed), 0);
    assert_eq!(tools.dispatches.load(Ordering::Relaxed), 0);
    assert_eq!(requests(server).await.len(), 1);
}

#[tokio::test]
async fn deadline_retries_without_tools_if_provider_rejects_tool_choice_none() {
    let (base, server) = server(vec![
        Reply::new(
            404,
            "application/json",
            r#"{"error":{"message":"No endpoints support tool_choice=none"}}"#,
        ),
        Reply::sse(STOP),
    ])
    .await;
    let provider = fixture_router(base, 1);
    let tools = CountingTool::new();
    let mut agent = agent(&provider, &tools, TOOL_MODEL);
    agent.limits.wall_time = Duration::ZERO;
    let mut store = MemorySessionStore::default();
    agent
        .run(
            &mut store,
            &mut RunQueue::new().1,
            Some("Look it up".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await
        .result
        .unwrap();
    let requests = requests(server).await;
    assert_eq!(requests[0].body["tool_choice"], "none");
    assert_eq!(requests[0].body["tools"].as_array().unwrap().len(), 1);
    assert!(requests[1].body.get("tools").is_none());
    assert!(requests[1].body.get("tool_choice").is_none());
    assert!(matches!(store.history()[1].content.as_slice(),
        [Content::Text { text }] if text == "Found the sample."));
    assert_eq!(tools.dispatches.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn cancel_after_complete_arguments_before_stream_end() {
    let release = CancellationToken::new();
    let mut response = Reply::sse(with_arguments(&finish("tool_calls")));
    response.hold = Some(release.clone());
    response.missing_bytes = 1;
    let (base, server) = server(vec![response]).await;
    let provider = fixture_router(base, 1);
    let tools = CountingTool::new();
    let mut store = MemorySessionStore::default();
    let (_, mut queue) = RunQueue::new();
    let cancellation = CancellationToken::new();
    let report = agent(&provider, &tools, TOOL_MODEL)
        .run(
            &mut store,
            &mut queue,
            Some("Look it up".into()),
            &cancellation,
            |event| {
                if matches!(event, RunEvent::TextDelta("Looking up the sample.")) {
                    cancellation.cancel();
                }
            },
        )
        .await;
    release.cancel();
    assert_eq!(report.state, RunState::Cancelled);
    assert_eq!(
        report.model_outcome,
        Some(ModelOutcome::Failed(ModelError::Cancelled))
    );
    assert_eq!(tools.authorizations.load(Ordering::Relaxed), 0);
    assert_eq!(tools.dispatches.load(Ordering::Relaxed), 0);
    assert_eq!(requests(server).await.len(), 1);
}

#[tokio::test]
async fn truncated_http_body_after_done_does_not_dispatch() {
    let mut response = Reply::sse(with_arguments(&format!("{}{DONE}", finish("tool_calls"))));
    response.missing_bytes = 1;
    let (base, server) = server(vec![response]).await;
    let provider = fixture_router(base, transport::CHAT_ATTEMPTS);
    let tools = CountingTool::new();
    let mut store = MemorySessionStore::default();
    let (_, mut queue) = RunQueue::new();
    let report = agent(&provider, &tools, TOOL_MODEL)
        .run(
            &mut store,
            &mut queue,
            Some("Look it up".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    assert_eq!(report.state, RunState::Interrupted);
    assert_eq!(tools.authorizations.load(Ordering::Relaxed), 0);
    assert_eq!(tools.dispatches.load(Ordering::Relaxed), 0);
    assert_eq!(requests(server).await.len(), 1);
}

#[tokio::test]
async fn clean_stop_commits_text_and_omits_tools_for_text_only_model() {
    let (base, server) = server(vec![Reply::sse(STOP)]).await;
    let provider = fixture_router(base, 1);
    let tools = CountingTool::new();
    let mut store = MemorySessionStore::default();
    let (_, mut queue) = RunQueue::new();
    let report = agent(&provider, &tools, TEXT_MODEL)
        .run(
            &mut store,
            &mut queue,
            Some("Answer".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    assert_eq!(report.state, RunState::Completed);
    assert_eq!(
        report.model_outcome,
        Some(ModelOutcome::Finished(FinishReason::Stop))
    );
    assert_eq!(
        store.history()[1].content,
        vec![Content::Text {
            text: "Found the sample.".into()
        }]
    );
    assert_eq!(tools.dispatches.load(Ordering::Relaxed), 0);
    assert!(requests(server).await[0].body.get("tools").is_none());
}

#[tokio::test]
async fn classifies_access_quota_and_rate_limit_responses() {
    for (status, kind, delay) in [
        (401, AccessError::Unauthorized, None),
        (402, AccessError::InsufficientCredits, None),
        (403, AccessError::Forbidden, None),
        (429, AccessError::RateLimited, Some(120)),
    ] {
        let echoed = format!(r#"{{"message":"Bearer {KEY}"}}"#);
        let body = if status == 429 { RATE_LIMIT } else { &echoed };
        let mut response = Reply::new(status, "application/json", body);
        response.retry_after = delay;
        let (base, server) = server(vec![response]).await;
        let provider = fixture_router(base, 3);
        let request = ModelRequest {
            model: TOOL_MODEL,
            messages: &[],
            tools: &[],
            tool_choice: None,
            max_output_tokens: Some(100),
            reasoning: Default::default(),
        };
        let error = provider
            .stream(request, &mut |event| {
                assert_eq!(event, ModelEvent::RequestAttempted);
                Ok(())
            })
            .await
            .unwrap_err();
        assert!(!format!("{error:?} {error}").contains(KEY));
        assert_eq!(
            error,
            ModelError::Http {
                status,
                kind,
                retry_after: delay.map(Duration::from_secs)
            }
        );
        assert_eq!(requests(server).await.len(), 1);
    }
}

#[tokio::test]
async fn retries_a_short_pre_stream_rate_limit() {
    let mut rate_limit = Reply::new(429, "application/json", RATE_LIMIT);
    rate_limit.retry_after = Some(0);
    let (base, server) = server(vec![rate_limit, Reply::sse(STOP)]).await;
    let provider = fixture_router(base, 2);
    let request = ModelRequest {
        model: TOOL_MODEL,
        messages: &[],
        tools: &[],
        tool_choice: None,
        max_output_tokens: Some(100),
        reasoning: Default::default(),
    };
    assert_eq!(
        provider.stream(request, &mut |_| Ok(())).await.unwrap(),
        FinishReason::Stop
    );
    let requests = requests(server).await;
    assert_eq!(requests[0].body, requests[1].body);
}

#[tokio::test]
async fn backs_off_when_rate_limit_has_no_retry_hint() {
    let (base, server) = server(vec![
        Reply::new(429, "application/json", RATE_LIMIT),
        Reply::sse(STOP),
    ])
    .await;
    let provider = fixture_router(base, 2);
    let started = tokio::time::Instant::now();
    let request = ModelRequest {
        model: TOOL_MODEL,
        messages: &[],
        tools: &[],
        tool_choice: None,
        max_output_tokens: Some(100),
        reasoning: Default::default(),
    };
    assert_eq!(
        provider.stream(request, &mut |_| Ok(())).await.unwrap(),
        FinishReason::Stop
    );
    assert!(started.elapsed() >= Duration::from_secs(5));
    let requests = requests(server).await;
    assert_eq!(requests[0].body, requests[1].body);
}

#[tokio::test]
async fn standard_provider_retries_network_failure_and_discards_unstarted_reply_metadata() {
    let mut disconnected = Reply::sse("");
    disconnected.disconnect = true;
    let mut interrupted = Reply::sse(concat!(
        "data: {\"id\":\"discarded\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\"}}]}\n\n",
        "data: {\"id\":\"discarded\",\"choices\":[],\"usage\":{\"prompt_tokens\":99}}\n\n",
    ));
    interrupted.missing_bytes = 1;
    let (base, server) = server(vec![disconnected, interrupted, Reply::sse(STOP)]).await;
    let mut definition = fixture_provider(&base, CATALOG);
    definition.chat_policy = ChatPolicy::Standard;
    let provider = chat::Chat::connect_model(
        "fixture-provider",
        TOOL_MODEL,
        &definition,
        |_| Ok(Some(KEY.into())),
        None,
    )
    .await
    .unwrap();
    let request = ModelRequest {
        model: TOOL_MODEL,
        messages: &[],
        tools: &[],
        tool_choice: None,
        max_output_tokens: Some(100),
        reasoning: Default::default(),
    };
    let mut events = Vec::new();
    assert_eq!(
        provider
            .stream(request, &mut |event| {
                events.push(event);
                Ok(())
            })
            .await
            .unwrap(),
        FinishReason::Stop
    );
    assert_eq!(
        events[..3],
        [
            ModelEvent::RequestAttempted,
            ModelEvent::RequestAttempted,
            ModelEvent::RequestAttempted
        ]
    );
    assert_eq!(
        events[3],
        ModelEvent::Started {
            request_id: Some("fixture-answer".into())
        }
    );
    assert!(!events.iter().any(
        |event| matches!(event, ModelEvent::UsageUpdated(usage) if usage.prompt_tokens == 99)
    ));
    let calls = requests(server).await;
    assert_eq!(calls.len(), 3);
    assert!(calls.iter().all(|call| call.body == calls[0].body));
}

#[tokio::test]
async fn cancellation_drops_the_pending_retry() {
    let (base, server) = server(vec![Reply::new(503, "application/json", "{}")]).await;
    let provider = fixture_router(base, transport::CHAT_ATTEMPTS);
    let tools = CountingTool::new();
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    let cancel_task = tokio::spawn(async move {
        assert_eq!(requests(server).await.len(), 1);
        tokio::time::sleep(Duration::from_millis(100)).await;
        stop.cancel();
    });
    let mut store = MemorySessionStore::default();
    let report = tokio::time::timeout(
        Duration::from_secs(2),
        agent(&provider, &tools, TOOL_MODEL).run(
            &mut store,
            &mut RunQueue::new().1,
            Some("Wait for the provider".into()),
            &cancel,
            |_| {},
        ),
    )
    .await
    .unwrap();
    cancel_task.await.unwrap();
    assert!(matches!(report.result, Err(RunError::Cancelled)));
    assert_eq!(tools.dispatches.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn run_deadline_replaces_pending_retry_with_final_answer_request() {
    let (base, server) = server(vec![
        Reply::new(503, "application/json", "{}"),
        Reply::sse(STOP),
    ])
    .await;
    let provider = fixture_router(base, transport::CHAT_ATTEMPTS);
    let tools = CountingTool::new();
    let mut agent = agent(&provider, &tools, TOOL_MODEL);
    agent.limits.wall_time = Duration::from_millis(500);
    let report = tokio::time::timeout(
        Duration::from_secs(3),
        agent.run(
            &mut MemorySessionStore::default(),
            &mut RunQueue::new().1,
            Some("Answer before the deadline".into()),
            &CancellationToken::new(),
            |_| {},
        ),
    )
    .await
    .unwrap();
    report.result.unwrap();
    let calls = requests(server).await;
    assert_eq!(calls.len(), 2);
    assert!(calls[0].body.get("tool_choice").is_none());
    assert_eq!(calls[1].body["tool_choice"], "none");
}

#[tokio::test]
async fn a_long_rate_limit_reset_is_reported_even_with_a_short_retry_after() {
    let mut limited = Reply::new(429, "application/json", RATE_LIMIT);
    limited.retry_after = Some(0);
    limited.rate_limit_reset = Some(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis()
            + 120_000,
    );
    let (base, server) = server(vec![limited]).await;
    let provider = fixture_router(base, 2);
    let request = ModelRequest {
        model: TOOL_MODEL,
        messages: &[],
        tools: &[],
        tool_choice: None,
        max_output_tokens: Some(100),
        reasoning: Default::default(),
    };
    let error = provider
        .stream(request, &mut |event| {
            assert_eq!(event, ModelEvent::RequestAttempted);
            Ok(())
        })
        .await
        .unwrap_err();
    assert!(
        matches!(error, ModelError::Http { kind: AccessError::RateLimited, retry_after: Some(wait), .. }
        if wait >= Duration::from_secs(110) && wait <= Duration::from_secs(120))
    );
    assert!(error.to_string().contains("Settings"));
    assert_eq!(requests(server).await.len(), 1);
}

#[test]
fn sse_decoder_handles_split_utf8_multiline_data_and_mixed_line_endings() {
    let mut decoder = sse::Decoder::default();
    let mut frames = Vec::new();
    let wire = "\u{feff}: comment\r\ndata: α\rdata: β\r\n\r\ndata:[DONE]\n\n";
    for byte in wire.bytes() {
        decoder
            .push(&[byte], |frame| {
                frames.push(frame.to_owned());
                Ok(())
            })
            .unwrap();
    }
    assert_eq!(frames, ["α\nβ", "[DONE]"]);
    assert!(!decoder.has_partial_frame());
}

#[tokio::test]
async fn retries_transient_server_errors_before_streaming_and_caps_attempts() {
    for status in [500, 502, 503, 504] {
        let mut failure = Reply::new(status, "application/json", "{}");
        failure.retry_after = Some(0);
        let (base, server) = server(vec![failure, Reply::sse(STOP)]).await;
        let provider = fixture_router(base, 2);
        let request = ModelRequest {
            model: TOOL_MODEL,
            messages: &[],
            tools: &[],
            tool_choice: None,
            max_output_tokens: Some(100),
            reasoning: Default::default(),
        };
        assert_eq!(
            provider.stream(request, &mut |_| Ok(())).await.unwrap(),
            FinishReason::Stop
        );
        let calls = requests(server).await;
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].body, calls[1].body);
    }
    let failure = || {
        let mut reply = Reply::new(500, "application/json", "{}");
        reply.retry_after = Some(0);
        reply
    };
    let (base, server) = server(vec![failure(), failure()]).await;
    let provider = fixture_router(base, 2);
    let request = ModelRequest {
        model: TOOL_MODEL,
        messages: &[],
        tools: &[],
        tool_choice: None,
        max_output_tokens: Some(100),
        reasoning: Default::default(),
    };
    let mut attempts = 0;
    let result = provider
        .stream(request, &mut |event| {
            assert_eq!(event, ModelEvent::RequestAttempted);
            attempts += 1;
            Ok(())
        })
        .await;
    assert!(matches!(
        result,
        Err(ModelError::Http {
            status: 500,
            kind: AccessError::Unavailable,
            ..
        })
    ));
    assert_eq!(attempts, 2);
    assert_eq!(requests(server).await.len(), 2);
}

#[tokio::test]
async fn duplicate_headers_cannot_start_a_stream_or_trigger_an_ambiguous_retry() {
    let mut limited = Reply::new(429, "application/json", RATE_LIMIT);
    limited.retry_after = Some(0);
    limited.headers.push(("Retry-After", "0"));
    let mut stream = Reply::sse(with_arguments(&format!("{}{DONE}", finish("tool_calls"))));
    stream.headers.push(("Content-Type", "text/event-stream"));
    let (base, server) = server(vec![limited, stream]).await;
    let provider = fixture_router(base, 3);
    let request = ModelRequest {
        model: TOOL_MODEL,
        messages: &[],
        tools: &[],
        tool_choice: None,
        max_output_tokens: Some(100),
        reasoning: Default::default(),
    };
    let mut notice = |event| {
        assert_eq!(event, ModelEvent::RequestAttempted);
        Ok(())
    };
    assert!(matches!(
        provider.stream(request.clone(), &mut notice).await,
        Err(ModelError::Http {
            status: 429,
            retry_after: None,
            ..
        })
    ));
    assert_eq!(
        provider.stream(request, &mut notice).await,
        Err(ModelError::Protocol("duplicate stream Content-Type"))
    );
    assert_eq!(requests(server).await.len(), 2);
}

#[cfg(feature = "persistence")]
#[tokio::test]
async fn replay_measures_provider_retries_and_tool_dispatch_without_payloads() {
    use crate::session::sqlite::Database;

    let scratch = crate::test_scratch();
    let db = Database::open(scratch.path().join("metrics.sqlite"))
        .await
        .unwrap();
    let mut store = db.attach("metrics", "main").await.unwrap();
    let mut unavailable = Reply::new(500, "application/json", "{}");
    unavailable.retry_after = Some(0);
    let mut first = Reply::sse(with_arguments(&format!("{}{DONE}", finish("tool_calls"))));
    first.split_at = Some(12);
    let text = "Found café 東京 🧪.";
    let body = STOP.replace("Found the sample.", text);
    let mut answer = Reply::sse(body);
    answer.split_at = Some(answer.body.find('🧪').unwrap() + 2);
    let (base, server) = server(vec![unavailable, first, answer]).await;
    let provider = fixture_router(base, 3);
    let tools = CountingTool::new();
    let mut rendered = String::new();
    let report = agent(&provider, &tools, TOOL_MODEL)
        .run(
            &mut store,
            &mut RunQueue::new().1,
            Some("Private fixture prompt".into()),
            &CancellationToken::new(),
            |event| {
                if let RunEvent::TextDelta(delta) = event {
                    rendered.push_str(delta);
                }
            },
        )
        .await;
    report.result.unwrap();
    assert!(rendered.ends_with(text));
    assert_eq!(tools.dispatches.load(Ordering::Relaxed), 1);
    assert_eq!(requests(server).await.len(), 3);

    let replay = db.replay("metrics", 0).await.unwrap();
    let metrics: Vec<_> = replay
        .iter()
        .filter(|event| matches!(event.kind.as_str(), "model_attempt" | "tool_dispatch"))
        .collect();
    assert_eq!(
        metrics
            .iter()
            .map(|event| event.kind.as_str())
            .collect::<Vec<_>>(),
        ["model_attempt", "tool_dispatch", "model_attempt"]
    );
    let first = &metrics[0].payload;
    let tool = &metrics[1].payload;
    let answer = &metrics[2].payload;
    assert_eq!(first["provider_requests"], 2);
    assert_eq!(first["provider_retries"], 1);
    assert_eq!(first["outcome"], "finished");
    assert_eq!(first["finish_reason"], "tool_calls");
    assert_eq!(tool["position"], 0);
    assert_eq!(tool["outcome"], "success");
    assert_eq!(answer["provider_requests"], 1);
    assert_eq!(answer["provider_retries"], 0);
    assert_eq!(answer["usage"]["total_tokens"], 16);
    for event in metrics {
        let encoded = event.payload.to_string();
        for sensitive in [KEY, "Private fixture prompt", "sample", "found"] {
            assert!(
                !encoded.contains(sensitive),
                "diagnostics included {sensitive}"
            );
        }
        assert!(event.payload["duration_ms"].is_u64());
        println!("QA replay {} {}", event.kind, event.payload);
    }
}

#[tokio::test]
async fn ernie_uses_default_explicit_and_provider_selected_output() {
    let model = "baidu/ernie-5.5-flash-preview:free";
    let kimi = "moonshotai/kimi-k2.6";
    let catalog = json!({"name": "Provider output-limit fixture", "env": [], "chat_policy": "openrouter", "models": {
        (model): {"id": model, "name": model, "type": "chat",
            "modalities": {"input": ["text"], "output": ["text"]},
            "limit": {"context": 1_024_000, "input": 900_000, "output": 921_600},
            "routes": [{"protocol": "chat-completions", "native": true}]},
        (kimi): {"id": kimi, "name": kimi, "type": "chat",
            "modalities": {"input": ["text"], "output": ["text"]},
            "limit": {"context": 200_000, "output": 8192},
            "routes": [{"protocol": "chat-completions", "native": true}]}
    }});
    let (base, fixture) = server(vec![
        Reply::sse(STOP),
        Reply::sse(STOP),
        Reply::sse(STOP),
        Reply::sse(STOP),
    ])
    .await;
    let provider = OpenRouter::with_definition(
        KEY,
        Arc::new(fixture_provider(&base, &catalog.to_string())),
        false,
        1,
    )
    .unwrap();
    assert_eq!(
        provider.capabilities(model).unwrap().max_input_tokens,
        Some(900_000)
    );
    let tools = CountingTool::new();
    let mut ernie = agent(&provider, &tools, model);
    for (explicit, automatic) in [(None, false), (Some(1_000_000), false), (None, true)] {
        ernie.limits.tokens.max_output_tokens = explicit;
        ernie.limits.tokens.provider_selected_output = automatic;
        let report = ernie
            .run(
                &mut MemorySessionStore::default(),
                &mut RunQueue::new().1,
                Some("Answer".into()),
                &CancellationToken::new(),
                |_| {},
            )
            .await;
        assert!(report.result.is_ok(), "{report:?}");
    }
    let mut kimi = agent(&provider, &tools, kimi);
    kimi.limits.tokens.provider_selected_output = true;
    let report = kimi
        .run(
            &mut MemorySessionStore::default(),
            &mut RunQueue::new().1,
            Some("Answer".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    assert!(report.result.is_ok(), "{report:?}");
    let requests = requests(fixture).await;
    assert_eq!(requests[0].body["max_tokens"], 32_768);
    assert_eq!(requests[1].body["max_tokens"], 921_600);
    assert!(requests[2].body.get("max_tokens").is_none());
    assert_eq!(requests[3].body["max_tokens"], 8192);
}

#[tokio::test]
async fn context_overflow_refits_once_without_repeating_committed_tools() {
    let (base, fixture) = server(vec![
        Reply::sse(with_arguments(&format!("{}{DONE}", finish("tool_calls")))),
        Reply::new(400, "application/json", r#"{"error":{"code":400,"message":"This endpoint's maximum context length is 8192 tokens. However, you requested about 8200 tokens"}}"#),
        Reply::sse(STOP),
    ]).await;
    let provider = fixture_router(base, 1);
    let tools = CountingTool::new();
    let report = agent(&provider, &tools, TOOL_MODEL)
        .run(
            &mut MemorySessionStore::default(),
            &mut RunQueue::new().1,
            Some("Use tools".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    assert!(report.result.is_ok(), "{report:?}");
    assert_eq!(tools.dispatches.load(Ordering::Relaxed), 1);
    let requests = requests(fixture).await;
    assert_eq!(requests[1].body["max_tokens"], 1024);
    assert_eq!(requests[2].body["max_tokens"], 512);
    assert_eq!(requests[1].body["messages"], requests[2].body["messages"]);
}

#[tokio::test]
async fn streamed_context_rejection_cannot_dispatch_pending_calls_and_is_retried_once() {
    let overflow = r#"{"error":{"code":"context_length_exceeded"}}"#;
    let (base, fixture) = server(vec![
        Reply::sse(with_arguments(&format!("data: {overflow}\n\n"))),
        Reply::sse(format!("data: {overflow}\n\n")),
    ])
    .await;
    let provider = fixture_router(base, 1);
    let tools = CountingTool::new();
    let report = agent(&provider, &tools, TOOL_MODEL)
        .run(
            &mut MemorySessionStore::default(),
            &mut RunQueue::new().1,
            Some("Use tools".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    assert!(matches!(
        report.result,
        Err(crate::agent::RunError::Model(ModelError::ContextOverflow))
    ));
    assert_eq!(tools.dispatches.load(Ordering::Relaxed), 0);
    let requests = requests(fixture).await;
    assert_eq!(requests[1].body["max_tokens"], 512);
}

#[tokio::test]
async fn chat_completions_allows_trailing_usage_chunk_with_null_finish_reason() {
    let usage_chunk = "data: {\"id\":\"fixture-call\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":null}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5,\"total_tokens\":15}}\n\n";
    let sse = with_arguments(&format!("{}{usage_chunk}{DONE}", finish("tool_calls")));
    let (base, _server) = server(vec![Reply::sse(sse)]).await;
    let provider = fixture_router(base, 1);
    let user_msg = [Message::text(Role::User, "Look it up")];
    let def = CountingTool::new();
    let finish_reason = provider
        .stream(
            ModelRequest {
                model: TOOL_MODEL,
                messages: &user_msg,
                tools: def.definitions(),
                tool_choice: None,
                max_output_tokens: Some(256),
                reasoning: ReasoningSetting::Auto,
            },
            &mut |_| Ok(()),
        )
        .await
        .unwrap();
    assert_eq!(finish_reason, FinishReason::ToolCalls);
}
