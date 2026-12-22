use super::*;
use optimal_core::{agent::ModelOutcome, model::Content, session::MemorySessionStore};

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
    assert!(matches!(
        store.history()[1].content.as_slice(),
        [Content::Text { text }] if text == "Found the sample."
    ));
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
async fn streamed_context_rejection_cannot_dispatch_pending_calls_and_refits_are_bounded() {
    let overflow = r#"{"error":{"code":"context_length_exceeded"}}"#;
    let (base, fixture) = server(vec![
        Reply::sse(with_arguments(&format!("data: {overflow}\n\n"))),
        Reply::sse(format!("data: {overflow}\n\n")),
        Reply::sse(format!("data: {overflow}\n\n")),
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
        Err(optimal_core::agent::RunError::Model(
            ModelError::ContextOverflow
        ))
    ));
    assert_eq!(tools.dispatches.load(Ordering::Relaxed), 0);
    let requests = requests(fixture).await;
    assert_eq!(requests[1].body["max_tokens"], 512);
    assert_eq!(requests[2].body["max_tokens"], 256);
    assert_eq!(requests[3].body["max_tokens"], 128);
}
