use super::*;

#[tokio::test]
async fn suspended_run_uses_its_saved_reasoning_after_reopen() {
    let scratch = crate::test_scratch();
    let path = scratch.path().join("reasoning.sqlite");
    let (database, mut store) = setup(&path).await;
    let mut original = spec();
    original.reasoning = ReasoningSetting::Effort(ReasoningEffort::High);
    store.begin(original.clone(), false).await.unwrap();
    store
        .append(vec![Message::text(Role::User, "Run the fixture.")])
        .await
        .unwrap();
    let batch = store
        .propose(assistant_call(), vec![bound("exact.txt")])
        .await
        .unwrap();
    let id = batch.calls[0].approval_id.unwrap();
    drop((store, database));

    let reopened = Database::open(&path).await.unwrap();
    reopened.recover().await.unwrap();
    let mut store = reopened.attach(SESSION, "main").await.unwrap();
    assert_eq!(
        store.suspended_spec().await.unwrap(),
        Some(original.clone())
    );

    let mut fixture = Fixture::new(true);
    fixture.model.reasoning = Some(ReasoningCapabilities {
        mandatory: false,
        efforts: vec![ReasoningEffort::Low],
        default_effort: None,
        default_enabled: None,
    });
    let configured = ReasoningSetting::Effort(ReasoningEffort::Low);
    let mut agent = fixture.agent();
    agent.limits.reasoning = configured;
    let rejected = agent
        .run(
            &mut store,
            &mut RunQueue::new().1,
            None,
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    assert!(matches!(
        rejected.result,
        Err(optimal_core::agent::RunError::Model(ModelError::Request(_)))
    ));
    assert_eq!(fixture.launches.load(Ordering::SeqCst), 0);
    assert!(fixture.reasoning.lock().unwrap().is_empty());
    assert_eq!(
        store.suspended_spec().await.unwrap(),
        Some(original.clone())
    );

    fixture
        .model
        .reasoning
        .as_mut()
        .unwrap()
        .efforts
        .push(ReasoningEffort::High);
    reopened.resolve(id, Decision::Allow).await.unwrap();
    let mut agent = fixture.agent();
    agent.limits.reasoning = configured;
    agent
        .run(
            &mut store,
            &mut RunQueue::new().1,
            None,
            &CancellationToken::new(),
            |_| {},
        )
        .await
        .result
        .unwrap();
    assert_eq!(fixture.launches.load(Ordering::SeqCst), 1);
    assert_eq!(*fixture.reasoning.lock().unwrap(), [original.reasoning]);
}

#[tokio::test]
async fn compacted_history_survives_reopen_and_fork_with_original_messages() {
    let scratch = crate::test_scratch();
    let path = scratch.path().join("history.sqlite");
    let (db, mut main) = setup(&path).await;
    let old = format!(
        "Preserve this earlier constraint. {}",
        "older transcript ".repeat(90)
    );
    main.begin(spec(), false).await.unwrap();
    main.append(vec![Message::text(Role::User, old.clone())])
        .await
        .unwrap();
    main.finish(
        RunStatus::Completed,
        Some(Message::text(Role::Assistant, "Observed.")),
    )
    .await
    .unwrap();
    let fixture = Fixture::new(false);
    let mut agent = fixture.agent();
    agent.limits.tokens.max_context_tokens = Some(400);
    let report = agent
        .run(
            &mut main,
            &mut RunQueue::new().1,
            Some("Keep the exact latest question.".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    assert_eq!(report.state, RunState::Completed, "{report:?}");
    assert!(
        main.checkpoint()
            .unwrap()
            .summary
            .contains("Preserve this earlier constraint")
    );
    assert_eq!(main.history()[0], Message::text(Role::User, old.clone()));
    let context = fixture.contexts.lock().unwrap()[0].clone();
    assert!(
        context
            .iter()
            .any(|message| message == &Message::text(Role::User, "Keep the exact latest question."))
    );
    assert!(
        !context
            .iter()
            .any(|message| message == &Message::text(Role::User, old.clone()))
    );
    drop(main);
    db.fork(SESSION, "main", "alternative").await.unwrap();
    let reopened = Database::open(path).await.unwrap();
    let mut alternative = reopened.attach(SESSION, "alternative").await.unwrap();
    assert_eq!(alternative.history().len(), 4);
    assert_eq!(alternative.checkpoint().unwrap().through, 2);
    assert_eq!(alternative.checkpoints().len(), 1);
    assert_eq!(
        alternative
            .checkpoint()
            .unwrap()
            .ledger
            .as_ref()
            .unwrap()
            .version,
        1
    );
    alternative.begin(spec(), false).await.unwrap();
    alternative
        .append(vec![Message::text(Role::User, "Try a branch.")])
        .await
        .unwrap();
    let mut folded = alternative.checkpoint().unwrap().clone();
    folded.through = 4;
    folded.summary = "L1 Earlier: Branch-only summary".into();
    folded.binding = Some(optimal_core::session::SummaryBinding {
        provider: "fixture".into(),
        model: "test".into(),
        signature: "synthetic".into(),
    });
    alternative.save_checkpoint(folded).await.unwrap();
    alternative
        .finish(
            RunStatus::Completed,
            Some(Message::text(Role::Assistant, "Branch answer.")),
        )
        .await
        .unwrap();
    drop(alternative);
    let branch = reopened.attach(SESSION, "alternative").await.unwrap();
    assert_eq!(branch.checkpoints().len(), 2);
    assert_eq!(
        branch
            .checkpoint()
            .unwrap()
            .binding
            .as_ref()
            .unwrap()
            .signature,
        "synthetic"
    );
    assert!(branch.checkpoints()[0].binding.is_none());
    assert!(
        branch.checkpoints()[0]
            .summary
            .contains("Preserve this earlier constraint")
    );
    drop(branch);
    let main = reopened.attach(SESSION, "main").await.unwrap();
    assert_eq!(main.checkpoints().len(), 1);
    assert_eq!(main.history().len(), 4);
    drop(main);
    let journal = reopened.replay(SESSION, 0).await.unwrap();
    assert_eq!(
        journal
            .iter()
            .filter(|event| event.kind == "compaction")
            .count(),
        2
    );
    assert!(journal.iter().any(|event| event.branch == "alternative"
        && event.kind == "message"
        && event.payload["content"][0]["text"] == "Branch answer."));
}
