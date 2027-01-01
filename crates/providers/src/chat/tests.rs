use super::*;

#[tokio::test]
async fn llamacpp_discovery_reads_meta_n_ctx_and_merges_overlay_capabilities() {
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
    };

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        for _ in 0..2 {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = BufReader::new(socket);
            let mut line = String::new();
            loop {
                line.clear();
                if socket.read_line(&mut line).await.unwrap() == 0 || line == "\r\n" {
                    break;
                }
            }
            let body = r#"{
                "object":"list",
                "models":[{"name":"dory","capabilities":["completion"]}],
                "data":[{
                    "id":"dory",
                    "architecture":{"input_modalities":["text"],"output_modalities":["text"]},
                    "meta":{"n_ctx":32768,"n_ctx_train":262144}
                }]
            }"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket
                .get_mut()
                .write_all(response.as_bytes())
                .await
                .unwrap();
        }
    });

    let base = format!("http://{address}/v1");
    let live = discovery::fetch_live_models("llamacpp", Some(&base))
        .await
        .unwrap();
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].id, "dory");
    assert_eq!(live[0].context_tokens, Some(32768));

    let discovered = discovery::discover("llamacpp", &base).await.unwrap();
    assert_eq!(discovered.len(), 1);
    assert_eq!(discovered[0].id, "dory");
    assert_eq!(discovered[0].context_tokens, Some(32768));
    assert_eq!(discovered[0].input_modalities, vec!["text"]);
    server.await.unwrap();
}

#[test]
fn live_context_window_takes_precedence_over_stale_overlay() {
    let mut caps = discovery::local_model("dory".into(), Some(131_072), false);
    let overlay = discovery::local_model("dory".into(), Some(32_768), true);
    discovery::merge_overlay_capabilities(&mut caps, overlay.clone());
    assert_eq!(caps.context_tokens, Some(131_072));
    assert!(caps.supports_tools);

    let mut without_live = discovery::local_model("dory".into(), None, false);
    discovery::merge_overlay_capabilities(&mut without_live, overlay);
    assert_eq!(without_live.context_tokens, Some(32_768));
}

#[test]
fn llamacpp_stream_options_and_context_overflow_detection() {
    let message = optimal_core::model::Message::text(Role::User, "hi");
    let request = ModelRequest {
        model: "dory",
        messages: &[message],
        tools: &[],
        tool_choice: None,
        max_output_tokens: Some(64),
        reasoning: ReasoningSetting::Auto,
    };
    let bytes = codec::encode_chat_bytes(
        &request,
        "llamacpp",
        "dory",
        ChatPolicy::Standard,
        Some("reasoning_content"),
        None,
        false,
    )
    .unwrap();
    let payload: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(payload["stream_options"]["include_usage"], json!(true));

    let other_bytes = codec::encode_chat_bytes(
        &request,
        "vllm",
        "dory",
        ChatPolicy::Standard,
        None,
        None,
        false,
    )
    .unwrap();
    let other_payload: Value = serde_json::from_slice(&other_bytes).unwrap();
    assert!(other_payload.get("stream_options").is_none());

    let overflow = codec::parse_error(&json!({
        "error": {
            "code": 400,
            "message": "request (35017 tokens) exceeds the available context size (32768 tokens), try increasing it",
            "type": "exceed_context_size_error"
        }
    }))
    .unwrap();
    assert!(overflow.context_overflow());

    let by_type = codec::parse_error(&json!({
        "error": {
            "code": "exceed_context_size_error",
            "message": "too big"
        }
    }))
    .unwrap();
    assert!(by_type.context_overflow());

    let unrelated = codec::parse_error(&json!({
        "error": {
            "code": 400,
            "message": "invalid json"
        }
    }))
    .unwrap();
    assert!(!unrelated.context_overflow());
}

#[tokio::test]
async fn bundled_native_gateways_stream_tool_calls_with_exact_model_ids() {
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
    };

    for (id, model, host) in [
        ("infron", "z-ai/glm-5.3:free", "llm.onerouter.pro"),
        ("openference", "GLM-5.3", "api.openference.com"),
        (
            "crowllm",
            "deepseek-ai/deepseek-v4.1-flash-1017",
            "crowllm.com",
        ),
    ] {
        let mut chat = Chat::connect_with_credential(id, model, |_| Ok(Some("fixture-key".into())))
            .await
            .unwrap();
        assert_eq!(chat.url.host_str(), Some(host));
        assert_eq!(chat.url.path(), "/v1/chat/completions");
        assert!(chat.model.supports_tools);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        chat.url = Url::parse(&format!("http://{address}{}", chat.url.path())).unwrap();
        chat.client = client(&chat.url).unwrap();

        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = BufReader::new(socket);
            let mut line = String::new();
            socket.read_line(&mut line).await.unwrap();
            assert_eq!(line.trim_end(), "POST /v1/chat/completions HTTP/1.1");
            let mut headers = std::collections::BTreeMap::new();
            loop {
                line.clear();
                assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                let (name, value) = line.split_once(':').unwrap();
                headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
            }
            assert_eq!(headers["authorization"], "Bearer fixture-key");
            let mut body = vec![0; headers["content-length"].parse().unwrap()];
            socket.read_exact(&mut body).await.unwrap();
            let body: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body["model"], model);
            assert_eq!(body["stream"], true);
            assert_eq!(body["tools"][0]["function"]["name"], "example");

            let body = concat!(
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"example\",\"arguments\":\"{}\"}}]},\"finish_reason\":null}]}\n\n",
                "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
                "data: [DONE]\n\n",
            );
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len(),
            );
            socket
                .get_mut()
                .write_all(response.as_bytes())
                .await
                .unwrap();
        });

        let request = ModelRequest {
            model,
            messages: &[optimal_core::model::Message::text(
                Role::User,
                "Run the example tool",
            )],
            tools: &[optimal_core::tools::ToolDefinition {
                name: "example".into(),
                description: "Fixture tool".into(),
                fields: Default::default(),
            }],
            tool_choice: None,
            max_output_tokens: Some(256),
            reasoning: ReasoningSetting::Auto,
        };
        let finish = chat.stream(request, &mut |_| Ok(())).await.unwrap();
        assert_eq!(finish, FinishReason::ToolCalls);
        server.await.unwrap();
    }
}

#[test]
fn responses_dispatch_requires_terminal_event() {
    let mut stream = NativeStream::default();
    let mut sink = |_| Ok(());
    stream
        .push(
            Format::Responses,
            r#"{"type":"response.created","response":{"id":"response_1"}}"#,
            &mut sink,
        )
        .unwrap();
    stream.push(Format::Responses,
        r#"{"type":"response.output_item.added","output_index":1,"item":{"type":"function_call","call_id":"call_1","name":"example"}}"#, &mut sink).unwrap();
    stream
        .push(
            Format::Responses,
            r#"{"type":"response.function_call_arguments.delta","output_index":1,"delta":"{}"}"#,
            &mut sink,
        )
        .unwrap();
    assert!(matches!(stream.finish(), Err(ModelError::Interrupted)));
}

#[test]
fn messages_restore_signed_thinking_for_the_same_provider_and_model() {
    let mut stream = NativeStream::default();
    let mut continuation = None;
    let mut sink = |event| {
        if let ModelEvent::ContinuationDelta(value) = event {
            continuation = Some(value);
        }
        Ok(())
    };
    for frame in [
        r#"{"type":"message_start","message":{"id":"msg_1","usage":{"input_tokens":12}}}"#,
        r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}"#,
        r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"reason"}}"#,
        r#"{"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"signed"}}"#,
        r#"{"type":"content_block_stop","index":0}"#,
        r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":3}}"#,
        r#"{"type":"message_stop"}"#,
    ] {
        stream.push(Format::Messages, frame, &mut sink).unwrap();
    }
    assert_eq!(stream.finish().unwrap(), FinishReason::Stop);
    let mut message = optimal_core::model::Message::text(Role::Assistant, "answer");
    message.metadata.provider = Some("anthropic".into());
    message.metadata.model = Some("fixture".into());
    message.metadata.continuation = continuation;
    let request = ModelRequest {
        model: "fixture",
        messages: &[message],
        tools: &[],
        tool_choice: None,
        max_output_tokens: None,
        reasoning: ReasoningSetting::Auto,
    };
    let same = encode_messages(&request, "fixture", "anthropic").unwrap();
    assert_eq!(same["messages"][0]["content"][0]["signature"], "signed");
    let other = encode_messages(&request, "fixture", "another").unwrap();
    assert_eq!(other["messages"][0]["content"][0]["type"], "text");
}

#[test]
fn messages_usage_includes_anthropic_prompt_cache_tokens() {
    let mut stream = NativeStream::default();
    let mut latest_usage = None;
    let mut sink = |event| {
        if let ModelEvent::UsageUpdated(usage) = event {
            latest_usage = Some(usage);
        }
        Ok(())
    };
    for frame in [
        r#"{"type":"message_start","message":{"id":"msg_cache","usage":{"input_tokens":5,"cache_creation_input_tokens":1200,"cache_read_input_tokens":45000}}}"#,
        r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
        r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"ok"}}"#,
        r#"{"type":"content_block_stop","index":0}"#,
        r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":17}}"#,
        r#"{"type":"message_stop"}"#,
    ] {
        stream.push(Format::Messages, frame, &mut sink).unwrap();
    }
    assert_eq!(stream.finish().unwrap(), FinishReason::Stop);
    let usage = latest_usage.unwrap();
    assert_eq!(usage.prompt_tokens, 46_205);
    assert_eq!(usage.completion_tokens, 17);
    assert_eq!(usage.total_tokens, 46_222);
    assert_eq!(usage.cached_input_tokens, Some(45_000));
    assert_eq!(usage.cache_creation_tokens, Some(1_200));
}

#[test]
fn responses_usage_captures_cached_tokens() {
    let mut stream = NativeStream::default();
    let mut latest_usage = None;
    let mut sink = |event| {
        if let ModelEvent::UsageUpdated(usage) = event {
            latest_usage = Some(usage);
        }
        Ok(())
    };
    for frame in [
        r#"{"type":"response.created","response":{"id":"resp_cache"}}"#,
        r#"{"type":"response.output_text.delta","delta":"ok"}"#,
        r#"{"type":"response.completed","response":{"id":"resp_cache","usage":{"input_tokens":2000,"output_tokens":50,"input_tokens_details":{"cached_tokens":1500}}}}"#,
    ] {
        stream.push(Format::Responses, frame, &mut sink).unwrap();
    }
    assert_eq!(stream.finish().unwrap(), FinishReason::Stop);
    let usage = latest_usage.unwrap();
    assert_eq!(usage.prompt_tokens, 2_000);
    assert_eq!(usage.completion_tokens, 50);
    assert_eq!(usage.cached_input_tokens, Some(1_500));
    assert_eq!(usage.cache_creation_tokens, None);
}

#[test]
fn responses_ignores_trailing_done_after_completion() {
    let mut stream = NativeStream::default();
    let mut sink = |_| Ok(());
    for frame in [
        r#"{"type":"response.created","response":{"id":"resp_1"}}"#,
        r#"{"type":"response.output_text.delta","delta":"hello"}"#,
        r#"{"type":"response.completed","response":{"id":"resp_1","usage":{"input_tokens":10,"output_tokens":2}}}"#,
        "[DONE]",
    ] {
        stream.push(Format::Responses, frame, &mut sink).unwrap();
    }
    assert_eq!(stream.finish().unwrap(), FinishReason::Stop);
}

#[test]
fn messages_and_gemini_keep_tools_for_tool_choice_none_and_recover_malformed_args() {
    let call = optimal_core::model::Message {
        role: Role::Assistant,
        content: vec![Content::ToolCall(optimal_core::model::ToolCall {
            id: "call_bad".into(),
            name: "read_file".into(),
            arguments: "{truncated".into(),
        })],
        metadata: Default::default(),
    };
    let result = optimal_core::model::Message {
        role: Role::Tool,
        content: vec![Content::ToolResult {
            call_id: "call_bad".into(),
            result: json!({"status": "error"}),
        }],
        metadata: Default::default(),
    };
    let tools = [optimal_core::tools::ToolDefinition {
        name: "read_file".into(),
        description: "Read a file".into(),
        fields: Default::default(),
    }];
    let messages = [call, result];
    let request = ModelRequest {
        model: "fixture",
        messages: &messages,
        tools: &tools,
        tool_choice: Some(optimal_core::model::ToolChoice::None),
        max_output_tokens: None,
        reasoning: ReasoningSetting::Auto,
    };
    let anthropic = encode_messages(&request, "fixture", "anthropic").unwrap();
    assert_eq!(anthropic["tools"].as_array().unwrap().len(), 1);
    assert_eq!(anthropic["tool_choice"]["type"], "none");
    assert_eq!(
        anthropic["messages"][0]["content"][0]["input"]["_raw"],
        "{truncated"
    );
    let gemini_body = gemini::encode(&request).unwrap();
    assert_eq!(
        gemini_body["tools"][0]["functionDeclarations"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        gemini_body["toolConfig"]["functionCallingConfig"]["mode"],
        "NONE"
    );
    assert_eq!(
        gemini_body["contents"][0]["parts"][0]["functionCall"]["args"]["_raw"],
        "{truncated"
    );
}

#[test]
fn messages_usage_only_delta_preserves_prior_stop_reason() {
    let mut stream = NativeStream::default();
    let mut sink = |_| Ok(());
    for frame in [
        r#"{"type":"message_start","message":{"id":"msg_u","usage":{"input_tokens":10}}}"#,
        r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
        r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"ok"}}"#,
        r#"{"type":"content_block_stop","index":0}"#,
        r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":2}}"#,
        r#"{"type":"message_delta","delta":{"stop_reason":null},"usage":{"output_tokens":3}}"#,
        r#"{"type":"message_stop"}"#,
    ] {
        stream.push(Format::Messages, frame, &mut sink).unwrap();
    }
    assert_eq!(stream.finish().unwrap(), FinishReason::Stop);
}

#[tokio::test]
async fn tokenrouter_retry_keeps_the_encoded_prefix_and_system_role() {
    use optimal_core::model::Message;
    let model = "deepseek/deepseek-v4.1-flash-1214-free";
    let chat =
        Chat::connect_with_credential("tokenrouter", model, |_| Ok(Some("fixture-key".into())))
            .await
            .unwrap();
    assert!(chat.supports_trailing_feedback());
    assert!(matches!(chat.format, Format::Chat));
    let messages = [
        Message::text(Role::System, "Stable instructions"),
        Message::text(Role::User, "Inspect the project"),
        Message::text(Role::System, "Tool call rejected"),
    ];
    let encode = |messages: &[Message]| {
        let request = ModelRequest {
            model,
            messages,
            tools: &[],
            tool_choice: None,
            max_output_tokens: Some(256),
            reasoning: ReasoningSetting::Auto,
        };
        codec::encode_chat(
            &request,
            &chat.id,
            &chat.wire_model,
            chat.policy,
            None,
            None,
            false,
        )
        .unwrap()
    };
    let original = encode(&messages[..2]);
    let corrected = encode(&messages);
    assert_eq!(
        &corrected["messages"].as_array().unwrap()[..2],
        original["messages"].as_array().unwrap()
    );
    assert_eq!(corrected["messages"][2]["role"], "system");
}

#[test]
fn suggestion_request_switches_encode_reasoning_off_and_tool_choice_none() {
    use optimal_core::model::{Message, ToolChoice};
    let tool = optimal_core::tools::ToolDefinition {
        name: "read_file".into(),
        description: "Read a file".into(),
        fields: Default::default(),
    };
    let messages = [Message::text(Role::User, "What next?")];
    let tools = [tool];
    let request = ModelRequest {
        model: "test-model",
        messages: &messages,
        tools: &tools,
        tool_choice: Some(ToolChoice::None),
        max_output_tokens: Some(optimal_core::agent::suggestion::MAX_OUTPUT_TOKENS),
        reasoning: ReasoningSetting::Off,
    };

    let responses = encode_responses(&request, "test-model").unwrap();
    assert_eq!(responses["reasoning"], json!({"effort": "none"}));
    assert_eq!(responses["tool_choice"], "none");
    assert_eq!(responses["max_output_tokens"], 128);
    assert_eq!(responses["tools"].as_array().unwrap().len(), 1);

    let anthropic = encode_messages(&request, "test-model", "anthropic").unwrap();
    assert_eq!(anthropic["thinking"], json!({"type": "disabled"}));
    assert_eq!(anthropic["tool_choice"], json!({"type": "none"}));
    assert_eq!(anthropic["max_tokens"], 128);
    assert_eq!(anthropic["tools"].as_array().unwrap().len(), 1);

    let gemini = gemini::encode(&request).unwrap();
    assert_eq!(
        gemini["generationConfig"]["thinkingConfig"],
        json!({"thinkingBudget": 0})
    );
    assert_eq!(
        gemini["toolConfig"]["functionCallingConfig"]["mode"],
        "NONE"
    );
    assert_eq!(gemini["generationConfig"]["maxOutputTokens"], 128);

    let bedrock = bedrock::encode(&request).unwrap();
    assert!(bedrock.get("toolConfig").is_none());
    assert_eq!(bedrock["inferenceConfig"]["maxTokens"], 128);

    let chat_openrouter = codec::encode_chat(
        &request,
        "openrouter",
        "test-model",
        ChatPolicy::OpenRouter,
        None,
        None,
        false,
    )
    .unwrap();
    assert_eq!(chat_openrouter["reasoning"], json!({"enabled": false}));
    assert_eq!(chat_openrouter["tool_choice"], "none");
    assert_eq!(chat_openrouter["max_tokens"], 128);

    let chat_standard = codec::encode_chat(
        &request,
        "openai",
        "test-model",
        ChatPolicy::Standard,
        None,
        None,
        false,
    )
    .unwrap();
    assert_eq!(chat_standard["tool_choice"], "none");
    assert_eq!(chat_standard["max_tokens"], 128);
}

#[tokio::test]
async fn suggestion_stream_with_limit_one_does_not_retry_transient_failure() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    let mut chat = Chat::connect_with_credential("openrouter", "openai/gpt-4o-mini", |_| {
        Ok(Some("fixture-key".into()))
    })
    .await
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    chat.url = Url::parse(&format!("http://{address}/v1/chat/completions")).unwrap();
    chat.client = client(&chat.url).unwrap();
    let hits = std::sync::Arc::new(AtomicUsize::new(0));
    let server_hits = std::sync::Arc::clone(&hits);
    let server = tokio::spawn(async move {
        if let Ok((mut socket, _)) = listener.accept().await {
            server_hits.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0u8; 2048];
            let _ = socket.read(&mut buf).await;
            let body = r#"{"error":{"message":"temporary failure"}}"#;
            let response = format!(
                "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(response.as_bytes()).await;
        }
    });
    let request = ModelRequest {
        model: "openai/gpt-4o-mini",
        messages: &[optimal_core::model::Message::text(Role::User, "hi")],
        tools: &[],
        tool_choice: Some(optimal_core::model::ToolChoice::None),
        max_output_tokens: Some(128),
        reasoning: ReasoningSetting::Auto,
    };
    let result = chat.stream_with_limit(request, &mut |_| Ok(()), 1).await;
    assert!(result.is_err());
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    server.await.unwrap();
}
