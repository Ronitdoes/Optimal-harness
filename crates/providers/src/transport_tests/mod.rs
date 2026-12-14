use super::*;
use optimal_core::{
    agent::{Agent, RunEvent, RunLimits, RunQueue},
    session::SessionStore,
    tools::{
        Decision, Field, FieldType, ToolDefinition, ToolOutcome, ToolPolicy, ToolRegistry,
        ValidatedCall,
    },
};
use reqwest::Url;
use serde_json::{Value, json};
use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

#[cfg(test)]
mod budgets_and_deadlines;
#[cfg(test)]
mod capabilities_and_reasoning;
#[cfg(test)]
mod retries;
#[cfg(test)]
mod streaming;

const KEY: &str = "sanitized-fixture-key";
const TOOL_MODEL: &str = "fixture/tool-model";
#[cfg(test)]
const TEXT_MODEL: &str = "fixture/text-model";
const CATALOG: &str = include_str!("../../../../tests/fixtures/provider-transport/catalog.json");
const TOOL_ARGUMENTS: &str =
    include_str!("../../../../tests/fixtures/provider-transport/tool-arguments.sse");
#[cfg(test)]
const ERROR: &str =
    include_str!("../../../../tests/fixtures/provider-transport/error-after-finish.sse");
#[cfg(test)]
const DUPLICATE: &str =
    include_str!("../../../../tests/fixtures/provider-transport/duplicate-event.sse");
#[cfg(test)]
const MALFORMED: &str =
    include_str!("../../../../tests/fixtures/provider-transport/malformed-json.sse");
#[cfg(test)]
const RATE_LIMIT: &str =
    include_str!("../../../../tests/fixtures/provider-transport/rate-limit.json");
const STOP: &str = include_str!("../../../../tests/fixtures/provider-transport/stop.sse");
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

#[cfg(test)]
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

#[cfg_attr(not(test), allow(dead_code))]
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

#[cfg(feature = "test-support")]
pub async fn record_metrics(store: &mut dyn SessionStore) {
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
            store,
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
}
