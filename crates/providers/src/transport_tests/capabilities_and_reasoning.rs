use super::*;
use optimal_core::{
    agent::{ModelOutcome, RunState},
    model::{Content, ReasoningEffort, ReasoningSetting},
    session::MemorySessionStore,
};

#[tokio::test]
async fn bundled_provider_model_metadata_needs_no_discovery_request() {
    let known = "openrouter/auto";
    let retired = "google/gemini-2.5-flash";
    let listing = models(OPENROUTER_ID).await.unwrap();
    let provider = OpenRouter::connect(KEY).await.unwrap();
    assert_eq!(listing.len(), provider.models().count());
    assert_eq!(
        provider.capabilities(known).unwrap().context_tokens,
        Some(2_000_000)
    );
    #[cfg(all(windows, feature = "desktop"))]
    assert_eq!(
        crate::public_context_windows("openrouter").await.unwrap()[known],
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
