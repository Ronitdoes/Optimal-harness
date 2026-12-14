use super::*;

#[tokio::test]
async fn cancelling_the_correction_avoids_approval_and_dispatch() {
    let mut retry = Turn::stop("Waiting on correction");
    retry.hold_open = true;
    let provider = Provider::new([Turn::calls(&[("invalid", "{}")]), retry]);
    let tools = Tools::new(Decision::Allow);
    let cancellation = CancellationToken::new();
    let mut store = MemorySessionStore::default();
    let report = agent(&provider, &tools)
        .run(
            &mut store,
            &mut RunQueue::new().1,
            Some("Echo".into()),
            &cancellation,
            |event| {
                if matches!(event, RunEvent::TextDelta("Waiting on correction")) {
                    cancellation.cancel();
                }
            },
        )
        .await;
    assert!(matches!(report.result, Err(RunError::Cancelled)));
    assert_eq!(provider.requests.lock().unwrap().len(), 2);
    assert_eq!(tools.approvals.load(Ordering::Relaxed), 0);
    assert!(tools.dispatches.lock().unwrap().is_empty());
    assert_eq!(store.history().len(), 1);
}

#[tokio::test]
async fn steering_supersedes_pending_tool_turn_and_follow_up_waits_for_completion() {
    let provider = Provider::new([
        Turn::calls(&[("first", ARGS)]),
        Turn::stop("Steered"),
        Turn::stop("Followed up"),
    ]);
    let tools = Tools::new(Decision::Allow);
    let mut store = MemorySessionStore::default();
    let (input, mut queue) = RunQueue::new();
    let cancellation = CancellationToken::new();
    let instructions = [
        Message::text(Role::System, "System instructions"),
        Message::text(Role::Developer, "Developer instructions"),
    ];
    let mut agent = agent(&provider, &tools);
    agent.instructions = &instructions;
    agent
        .run(
            &mut store,
            &mut queue,
            Some("Echo".into()),
            &cancellation,
            |event| {
                if matches!(
                    event,
                    RunEvent::ModelEnded(ModelOutcome::Finished(FinishReason::ToolCalls))
                ) {
                    input.steering.try_send("Change course".into()).unwrap();
                    input
                        .follow_ups
                        .try_send("Separate request".into())
                        .unwrap();
                }
            },
        )
        .await
        .result
        .unwrap();
    assert_eq!(store.history().len(), 3);
    assert!(tools.dispatches.lock().unwrap().is_empty());
    let next = queue.next_follow_up();
    agent
        .run(&mut store, &mut queue, next, &cancellation, |_| {})
        .await
        .result
        .unwrap();
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests[0][..2], instructions);
    assert_eq!(
        requests[1].last(),
        Some(&Message::text(Role::User, "Change course"))
    );
    assert_eq!(
        requests[2].last(),
        Some(&Message::text(Role::User, "Separate request"))
    );
    assert_eq!(store.history().len(), 5);
}

#[tokio::test]
async fn cancelled_execution_records_interrupted_and_skipped_results() {
    let provider = Provider::new([Turn::calls(&[("first", ARGS), ("second", ARGS)])]);
    let token = CancellationToken::new();
    let mut tools = Tools::new(Decision::Allow);
    tools.stop_execution = Some(token.clone());
    let mut store = MemorySessionStore::default();
    let (_, mut queue) = RunQueue::new();
    let report = agent(&provider, &tools)
        .run(&mut store, &mut queue, Some("Echo".into()), &token, |_| {})
        .await;
    assert_eq!(report.state, RunState::Cancelled);
    assert_eq!(*tools.dispatches.lock().unwrap(), ["first"]);
    assert_eq!(
        store.history()[2].content,
        [Content::ToolResult {
            call_id: "first".into(),
            result: json!({"status":"interrupted"})
        },]
    );
    assert_eq!(
        store.history()[3].content,
        [Content::ToolResult {
            call_id: "second".into(),
            result: json!({"status":"skipped"})
        },]
    );
}
