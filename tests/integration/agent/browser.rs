use super::*;
use optimal_core::browser::{ACT, OBSERVE, for_model};

struct BrowserFixture([ToolDefinition; 2]);

impl ToolRegistry for BrowserFixture {
    fn definitions(&self) -> &[ToolDefinition] {
        &self.0
    }

    fn observation_image(&self, id: &str) -> Option<String> {
        assert_eq!(id, "capture");
        Some("data:image/jpeg;base64,/9j/2Q==".into())
    }

    fn execute<'a>(
        &'a self,
        call: &'a ValidatedCall,
        _: &'a CancellationToken,
    ) -> BoxFuture<'a, ToolOutcome> {
        Box::pin(async move {
            if call.name() == ACT {
                return ToolOutcome::Applied {
                    result: json!({"verified":false}),
                };
            }
            assert_eq!(call.name(), OBSERVE);
            let result = if call.id() == "capture" {
                json!({"screenshot":"available", "observation_id":"image"})
            } else {
                json!({"observation_id":call.id(),"active_tab":if call.id()=="different" {2} else {1}})
            };
            ToolOutcome::Success { result }
        })
    }
}

#[tokio::test]
async fn unverified_click_is_withheld_after_a_new_observation() {
    let provider = Provider::new([
        Turn::calls_named(OBSERVE, &[("old", "{}")]),
        Turn::calls_named(
            ACT,
            &[(
                "click",
                r#"{"action":"click","observation_id":"old","ref":2}"#,
            )],
        ),
        Turn::calls_named(OBSERVE, &[("read", "{}")]),
        Turn::calls_named(
            ACT,
            &[(
                "again",
                r#"{"action":"click","observation_id":"read","ref":2}"#,
            )],
        ),
        Turn::calls_named(OBSERVE, &[("different", "{}")]),
        Turn::calls_named(
            ACT,
            &[(
                "new-tab",
                r#"{"action":"click","observation_id":"different","ref":2}"#,
            )],
        ),
        Turn::stop("Cannot verify."),
    ]);
    let policy = Tools::new(Decision::Allow);
    let tools = BrowserFixture(for_model(false));
    let mut session = MemorySessionStore::default();
    let report = Agent {
        tools: &tools,
        ..agent(&provider, &policy)
    }
    .run(
        &mut session,
        &mut RunQueue::new().1,
        Some("Click once".into()),
        &CancellationToken::new(),
        |_| {},
    )
    .await;
    report.result.unwrap();
    assert_eq!(
        report
            .evidence
            .iter()
            .map(|r| r.call_id.as_str())
            .collect::<Vec<_>>(),
        ["old", "click", "read", "different", "new-tab"]
    );
    assert_eq!(policy.approvals.load(Ordering::Relaxed), 5);
    assert!(
        serde_json::to_string(&provider.requests.lock().unwrap()[4])
            .unwrap()
            .contains("duplicate batch was withheld")
    );
}

#[tokio::test]
async fn observation_image_only_reaches_the_next_vision_request() {
    let mut provider = Provider::new([
        Turn::calls_named(OBSERVE, &[("capture", r#"{"screenshot":true}"#)]),
        Turn::calls_named(OBSERVE, &[("read", "{}")]),
        Turn::stop("Done."),
    ]);
    provider.capabilities.input_modalities.push("image".into());
    provider.capabilities.context_tokens = Some(32_768);
    let tools = BrowserFixture(for_model(true));
    let policy = Tools::new(Decision::Allow);
    let mut session = MemorySessionStore::default();
    let run = Agent {
        tools: &tools,
        ..agent(&provider, &policy)
    };
    run.run(
        &mut session,
        &mut RunQueue::new().1,
        Some("Inspect this page".into()),
        &CancellationToken::new(),
        |_| {},
    )
    .await
    .result
    .unwrap();
    let requests = provider.requests.lock().unwrap();
    let images = |messages: &[Message]| {
        messages
            .iter()
            .flat_map(|m| &m.content)
            .filter(|part| matches!(part, Content::Image { .. }))
            .count()
    };
    assert_eq!(requests.len(), 3);
    assert_eq!(images(&requests[0]), 0);
    assert_eq!(images(&requests[1]), 1);
    assert_eq!(requests[1].last().unwrap().role, Role::User);
    assert_eq!(images(&requests[2]), 0);
    assert_eq!(images(session.history()), 0);
    assert!(
        !serde_json::to_string(session.history())
            .unwrap()
            .contains("data:image")
    );
}

#[tokio::test]
async fn browser_batches_fail_before_authorization_and_denial_never_dispatches() {
    let navigation = r#"{"action":"navigate","url":"http://localhost:3000"}"#;
    let provider = Provider::new([
        Turn::calls_named(
            ACT,
            &[
                ("open", navigation),
                ("invalid", r#"{"action":"type","ref":1}"#),
            ],
        ),
        Turn::calls_named(ACT, &[("one", navigation), ("two", navigation)]),
        Turn::calls_named(ACT, &[("deny", navigation)]),
        Turn::stop("Done."),
    ]);
    let policy = Tools::new(Decision::Deny);
    let tools = BrowserFixture(for_model(false));
    let mut session = MemorySessionStore::default();
    let run = Agent {
        tools: &tools,
        ..agent(&provider, &policy)
    };
    run.run(
        &mut session,
        &mut RunQueue::new().1,
        Some("Check site".into()),
        &CancellationToken::new(),
        |_| {},
    )
    .await
    .result
    .unwrap();
    assert_eq!(policy.approvals.load(Ordering::Relaxed), 1);
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    let invalid = serde_json::to_string(&requests[1]).unwrap();
    assert!(invalid.contains("Call 2: Tool "));
    assert!(invalid.contains("(invalid)"));
    assert!(
        serde_json::to_string(&requests[2])
            .unwrap()
            .contains("single browser operation")
    );
    assert!(
        serde_json::to_string(session.history())
            .unwrap()
            .contains("denied")
    );
}
