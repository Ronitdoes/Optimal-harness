use super::*;
use optimal_core::{
    agent::{ModelOutcome, RunState},
    model::{Content, Message, ModelEvent, ReasoningEffort, ReasoningSetting, Role},
    session::MemorySessionStore,
};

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

#[tokio::test(start_paused = true)]
async fn recovers_after_failed_tool_stream_without_dispatch() {
    for tail in [
        format!("{}{ERROR}", finish("tool_calls")),
        finish("tool_calls"),
    ] {
        let (base, fixture) =
            server(vec![Reply::sse(with_arguments(&tail)), Reply::sse(STOP)]).await;
        let provider = fixture_router(base, 1);
        let tools = CountingTool::new();
        let mut store = MemorySessionStore::default();
        let report = agent(&provider, &tools, TOOL_MODEL)
            .run(
                &mut store,
                &mut RunQueue::new().1,
                Some("Check".into()),
                &CancellationToken::new(),
                |_| {},
            )
            .await;
        assert_eq!(report.state, RunState::Completed);
        assert_eq!(tools.authorizations.load(Ordering::Relaxed), 0);
        assert_eq!(tools.dispatches.load(Ordering::Relaxed), 0);
        assert_eq!(store.history().len(), 2);
        assert_eq!(requests(fixture).await.len(), 2);
    }
}

#[tokio::test(start_paused = true)]
async fn complete_arguments_do_not_dispatch_on_unclean_or_unsupported_finishes() {
    let clean_finish = finish("tool_calls");
    let cases = [
        (
            format!("{clean_finish}{ERROR}"),
            ModelOutcome::Failed(ModelError::Provider { code: Some(502) }),
        ),
        (clean_finish, ModelOutcome::Failed(ModelError::Interrupted)),
        (
            format!("{}{DONE}", finish("content_filter")),
            ModelOutcome::Finished(FinishReason::ContentFilter),
        ),
        (
            format!("{}{DONE}", finish("fixture-unknown")),
            ModelOutcome::Finished(FinishReason::Unknown("fixture-unknown".into())),
        ),
        (
            format!("{MALFORMED}\n{DONE}"),
            ModelOutcome::Failed(ModelError::Protocol("malformed chat chunk")),
        ),
        (
            format!("{}{DONE}{ERROR}", finish("tool_calls")),
            ModelOutcome::Failed(ModelError::Protocol("data after the terminal marker")),
        ),
    ];
    for (tail, outcome) in cases {
        let attempts = if matches!(
            outcome,
            ModelOutcome::Failed(ModelError::Provider { .. } | ModelError::Interrupted)
        ) {
            4
        } else {
            1
        };
        let replies = (0..attempts)
            .map(|_| Reply::sse(with_arguments(&tail)))
            .collect();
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
        assert_eq!(store.history().len(), 1);
        assert_eq!(requests(server).await.len(), attempts);
    }
}

#[tokio::test]
async fn malformed_tool_streams_request_a_fresh_batch_without_executing_partial_calls() {
    for tail in [
        format!("{}{DONE}", finish("stop")),
        format!("{}{DONE}", finish("length")),
        format!("{DUPLICATE}\n{}{DONE}", finish("tool_calls")),
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":false}]}}]}\n\n"
            .to_owned(),
    ] {
        let (base, server) = server(vec![
            Reply::sse(with_arguments(&tail)),
            Reply::sse(with_arguments(&format!("{}{DONE}", finish("tool_calls")))),
            Reply::sse(STOP),
        ])
        .await;
        let provider = fixture_router(base, 1);
        let tools = CountingTool::new();
        let mut store = MemorySessionStore::default();
        let report = agent(&provider, &tools, TOOL_MODEL)
            .run(
                &mut store,
                &mut RunQueue::new().1,
                Some("Look it up".into()),
                &CancellationToken::new(),
                |_| {},
            )
            .await;
        report.result.unwrap();
        let requests = requests(server).await;
        assert_eq!(requests.len(), 3);
        assert!(requests[1].body["messages"].to_string().contains("ran."));
        assert_eq!(tools.authorizations.load(Ordering::Relaxed), 1);
        assert_eq!(tools.dispatches.load(Ordering::Relaxed), 1);
        assert_eq!(store.history().len(), 4);
    }
}

#[tokio::test]
async fn clean_tool_calls_finish_with_truncated_arguments_characterizes_parse_boundary() {
    let truncated_args = TOOL_ARGUMENTS.replace(r#"\"sample\"}"#, r#"\"sample\""#);
    let truncated_sse = format!("{truncated_args}\n{}{DONE}", finish("tool_calls"));
    let valid_sse = with_arguments(&format!("{}{DONE}", finish("tool_calls")));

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

#[tokio::test(start_paused = true)]
async fn truncated_http_body_after_done_does_not_dispatch() {
    let replies = (0..4)
        .map(|_| {
            let mut response =
                Reply::sse(with_arguments(&format!("{}{DONE}", finish("tool_calls"))));
            response.missing_bytes = 1;
            response
        })
        .collect();
    let (base, server) = server(replies).await;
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
    assert_eq!(requests(server).await.len(), 4);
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

#[tokio::test(start_paused = true)]
async fn terminal_marker_without_finish_reason_fails_provider_and_retries_in_agent() {
    let broken_sse = with_arguments(DONE);
    let (base, first_server) = server(vec![Reply::sse(broken_sse.clone())]).await;
    let provider = fixture_router(base, 1);
    let user_msg = [Message::text(Role::User, "Look it up")];
    let def = CountingTool::new();
    let err = provider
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
        .unwrap_err();
    assert_eq!(
        err,
        ModelError::Protocol(optimal_core::model::TERMINAL_WITHOUT_FINISH_REASON)
    );
    assert_eq!(requests(first_server).await.len(), 1);

    let (base, second_server) = server(vec![Reply::sse(broken_sse), Reply::sse(STOP)]).await;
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
    assert_eq!(tools.authorizations.load(Ordering::Relaxed), 0);
    assert_eq!(tools.dispatches.load(Ordering::Relaxed), 0);
    assert_eq!(requests(second_server).await.len(), 2);
}

#[tokio::test(start_paused = true)]
async fn transport_and_agent_share_a_request_ceiling() {
    let mut replies = Vec::new();
    for _ in 0..3 {
        replies.push(Reply::new(529, "application/json", "{}"));
        replies.push(Reply::sse(with_arguments(ERROR)));
    }
    let (base, fixture) = server(replies).await;
    let provider = fixture_router(base, transport::CHAT_ATTEMPTS);
    let tools = CountingTool::new();
    let report = agent(&provider, &tools, TOOL_MODEL)
        .run(
            &mut MemorySessionStore::default(),
            &mut RunQueue::new().1,
            Some("Check".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    assert_eq!(
        report.model_outcome,
        Some(ModelOutcome::Failed(ModelError::Provider {
            code: Some(502)
        }))
    );
    assert_eq!(requests(fixture).await.len(), 6);
    assert_eq!(tools.authorizations.load(Ordering::Relaxed), 0);
    assert_eq!(tools.dispatches.load(Ordering::Relaxed), 0);
}

#[tokio::test(start_paused = true)]
async fn redundant_metadata_and_json_errors_preserve_one_clean_dispatch() {
    let header = r#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_fixture","function":{"name":"lookup"}}]}}]}"#;
    let metadata = "data: {\"usage\":{\"total_tokens\":12}}\n\ndata: {\"choices\":[],\"usage\":{\"total_tokens\":21}}\n\ndata: {\"choices\":[{\"index\":0,\"delta\":{}}]}\n\n";
    let wire = with_arguments(&format!(
        "{header}\n\ndata:\n\n{}{metadata}{DONE}: trailing",
        finish("tool_calls")
    ));
    let (base, fixture) = server(vec![
        Reply::new(200, "application/json", r#"{"error":{"code":503}}"#),
        Reply::sse(wire),
        Reply::sse(STOP),
    ])
    .await;
    let provider = fixture_router(base, transport::CHAT_ATTEMPTS);
    let tools = CountingTool::new();
    let mut store = MemorySessionStore::default();
    let report = agent(&provider, &tools, TOOL_MODEL)
        .run(
            &mut store,
            &mut RunQueue::new().1,
            Some("Check".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    assert_eq!(report.state, RunState::Completed);
    assert_eq!(requests(fixture).await.len(), 3);
    assert_eq!(tools.authorizations.load(Ordering::Relaxed), 1);
    assert_eq!(tools.dispatches.load(Ordering::Relaxed), 1);
    assert_eq!(
        store.history()[1]
            .metadata
            .usage
            .as_ref()
            .unwrap()
            .total_tokens,
        21
    );
}
