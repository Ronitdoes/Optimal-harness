use super::*;
use optimal_core::{agent::RunError, model::ModelEvent, session::MemorySessionStore};
use std::time::{SystemTime, UNIX_EPOCH};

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
    assert!(started.elapsed() >= Duration::from_millis(450));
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
