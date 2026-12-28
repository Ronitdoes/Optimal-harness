use super::*;

#[tokio::test]
async fn live_decisions_match_external_history_and_durable_claims() {
    let scratch = crate::test_scratch();
    for decision in [Decision::Allow, Decision::Deny] {
        let mut expected = None;
        for live in [false, true] {
            let path = scratch.path().join(format!("{decision:?}-{live}.sqlite"));
            let (db, mut store) = setup(&path).await;
            let (tx, mut rx) = tokio::sync::mpsc::channel(1);
            if live {
                store = store.with_approval_input(tx);
            }
            let tool = Fixture::new(true);
            let (event, id) = oneshot::channel();
            let mut event = Some(event);
            let run = async {
                tool.agent()
                    .run(
                        &mut store,
                        &mut RunQueue::new().1,
                        Some("Run the fixture.".into()),
                        &CancellationToken::new(),
                        |e| {
                            if let RunEvent::ApprovalRequested { id, .. } = e {
                                event.take().unwrap().send(id).unwrap();
                            }
                        },
                    )
                    .await
            };
            let respond = async {
                let id = id.await.unwrap();
                if live {
                    let (requested, reply) = rx.recv().await.unwrap();
                    assert_eq!(requested, id);
                    reply.send(decision).unwrap();
                } else {
                    db.resolve(id, decision).await.unwrap();
                }
            };
            let (report, ()) = tokio::time::timeout(Duration::from_secs(10), async {
                tokio::join!(run, respond)
            })
            .await
            .unwrap();
            assert_eq!(report.state, RunState::Completed);
            assert_eq!(
                tool.launches.load(Ordering::SeqCst),
                usize::from(decision == Decision::Allow)
            );
            let journal = db.replay(SESSION, 0).await.unwrap();
            assert_eq!(
                journal
                    .iter()
                    .filter(|e| e.kind == "approval_resolved")
                    .count(),
                1
            );
            let observed = (
                store.history().to_vec(),
                tool.contexts.into_inner().unwrap(),
            );
            if let Some(old) = expected.take() {
                assert_eq!(old, observed);
            }
            expected = Some(observed);
        }
    }
}

#[tokio::test]
async fn approval_races_launch_at_most_once_and_cancellation_rejects_stale_replies() {
    let scratch = crate::test_scratch();
    for (index, replies) in [
        Some((Decision::Allow, Decision::Allow)),
        Some((Decision::Allow, Decision::Deny)),
        Some((Decision::Deny, Decision::Deny)),
        None,
    ]
    .into_iter()
    .enumerate()
    {
        let path = scratch.path().join(format!("race-{index}.sqlite"));
        let (db, mut store) = setup(&path).await;
        let other = Database::open(path).await.unwrap();
        let tool = Arc::new(Fixture::new(true));
        let client = tool.clone();
        let (id_tx, id_rx) = oneshot::channel();
        let cancellation = CancellationToken::new();
        let owner_token = cancellation.clone();
        let run = tokio::spawn(async move {
            let mut notify = Some(id_tx);
            client
                .agent()
                .run(
                    &mut store,
                    &mut RunQueue::new().1,
                    Some("Run the fixture.".into()),
                    &owner_token,
                    move |event| {
                        if let RunEvent::ApprovalRequested { id, .. } = event
                            && let Some(tx) = notify.take()
                        {
                            let _ = tx.send(id);
                        }
                    },
                )
                .await
        });
        let id = tokio::time::timeout(Duration::from_secs(5), id_rx)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(db.pending().await.unwrap()[0].id, id);
        assert!(other.recover().await.is_err());
        let decision = if let Some((a, b)) = replies {
            let (left, right) = tokio::join!(db.resolve(id, a), other.resolve(id, b));
            let left = left.unwrap();
            assert_eq!(left, right.unwrap());
            Some(left)
        } else {
            cancellation.cancel();
            None
        };
        let report = tokio::time::timeout(Duration::from_secs(5), run)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            report.state,
            if decision.is_some() {
                RunState::Completed
            } else {
                RunState::Cancelled
            },
            "{report:?}"
        );
        let expected = usize::from(decision == Some(Decision::Allow));
        assert_eq!(tool.launches.load(Ordering::SeqCst), expected);
        let journal = db.replay(SESSION, 0).await.unwrap();
        assert_eq!(
            journal
                .iter()
                .filter(|event| event.kind == "approval_resolved")
                .count(),
            usize::from(decision.is_some())
        );
        assert_eq!(
            journal
                .iter()
                .filter(|event| event.kind == "dispatch_claimed")
                .count(),
            expected
        );
        if decision.is_none() {
            assert!(db.resolve(id, Decision::Allow).await.is_err());
        }
    }
}

#[tokio::test]
async fn deadline_closes_a_resumed_batch_without_losing_its_recorded_result() {
    let scratch = crate::test_scratch();
    let (db, mut store) = setup(&scratch.path().join("deadline.sqlite")).await;
    store.begin(spec(), false).await.unwrap();
    store
        .append(vec![Message::text(Role::User, "Run the fixture.")])
        .await
        .unwrap();
    let mut second = tool("next.txt");
    second.id = "next".into();
    let mut proposal = assistant_call();
    proposal.content.push(Content::ToolCall(second.clone()));
    let first = bound("exact.txt");
    let batch = store
        .propose(
            proposal,
            vec![
                first.clone(),
                BoundCall {
                    call: definition().validate(&second).unwrap(),
                    manual: true,
                },
            ],
        )
        .await
        .unwrap();
    let done = batch.calls[0].approval_id.unwrap();
    let pending = batch.calls[1].approval_id.unwrap();
    db.resolve(done, Decision::Allow).await.unwrap();
    store
        .call(done, first.clone(), CallUpdate::Claim)
        .await
        .unwrap();
    store
        .call(done, first.clone(), CallUpdate::Start)
        .await
        .unwrap();
    store
        .call(
            done,
            first,
            CallUpdate::Record {
                outcome: outcome(),
                context_omitted: false,
            },
        )
        .await
        .unwrap();
    drop(store);
    db.recover().await.unwrap();
    let mut store = db.attach(SESSION, "main").await.unwrap();
    let fixture = Fixture::new(true);
    let mut agent = fixture.agent();
    agent.limits.wall_time = Duration::ZERO;
    let report = agent
        .run(
            &mut store,
            &mut RunQueue::new().1,
            None,
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    report.result.unwrap();
    assert_eq!(fixture.launches.load(Ordering::SeqCst), 0);
    assert_eq!(
        store.history()[2],
        tool_message(&tool("exact.txt").id, &outcome())
    );
    assert_eq!(
        store.history()[3],
        tool_message("next", &ToolOutcome::Skipped)
    );
    assert_eq!(
        fixture.contexts.lock().unwrap()[0][1..],
        store.history()[..4]
    );
    assert!(db.resolve(pending, Decision::Allow).await.is_err());
}

#[tokio::test]
async fn rejected_proposal_distinguishes_closed_and_executed_batches() {
    let scratch = crate::test_scratch();
    let (db, mut store) = setup(&scratch.path().join("proposal.sqlite")).await;
    store.begin(spec(), false).await.unwrap();
    for decision in [Decision::Allow, Decision::Deny] {
        let bound = bound("exact.txt");
        let batch = store
            .propose(assistant_call(), vec![bound.clone()])
            .await
            .unwrap();
        let id = batch.calls[0].approval_id.unwrap();
        db.resolve(id, decision).await.unwrap();
        let receipt = if decision == Decision::Allow {
            store.claim_and_start(id, bound.clone()).await.unwrap();
            store
                .call(
                    id,
                    bound,
                    CallUpdate::Record {
                        outcome: outcome(),
                        context_omitted: false,
                    },
                )
                .await
                .unwrap();
            outcome()
        } else {
            ToolOutcome::Denied
        };
        store
            .close_batch(vec![
                assistant_call(),
                tool_message("fixture-call", &receipt),
            ])
            .await
            .unwrap();
        store
            .record_rejected_proposal(RejectedProposal {
                proposal_id: id,
                calls: vec![],
                corrections: vec![ToolCorrection {
                    kind: CorrectionKind::InvalidCall,
                    position: None,
                    tool: None,
                    attempt: 1,
                    retry: true,
                }],
            })
            .await
            .unwrap();
    }
    let events = db.replay(SESSION, 0).await.unwrap();
    let proposals = events
        .iter()
        .filter(|e| e.kind == "tool_proposal_rejected")
        .map(|e| &e.payload)
        .collect::<Vec<_>>();
    assert_eq!(proposals.len(), 2);
    assert_ne!(
        proposals[0]["prior_batch_id"],
        proposals[1]["prior_batch_id"]
    );
    assert_eq!(
        proposals[1]["prior_executed_batch_id"],
        proposals[0]["prior_batch_id"]
    );
    let receipt = events.iter().find(|e| e.kind == "tool_recorded").unwrap();
    assert_eq!(
        proposals[1]["prior_result_ids"],
        json!([receipt.payload["id"]])
    );
}

#[tokio::test]
async fn changed_arguments_invalidate_the_exact_approval() {
    let scratch = crate::test_scratch();
    let (db, mut store) = setup(&scratch.path().join("binding.sqlite")).await;
    store.begin(spec(), false).await.unwrap();
    let batch = store
        .propose(assistant_call(), vec![bound("exact.txt")])
        .await
        .unwrap();
    let id = batch.calls[0].approval_id.unwrap();
    db.resolve(id, Decision::Allow).await.unwrap();
    assert!(
        store
            .call(id, bound("changed.txt"), CallUpdate::Claim)
            .await
            .is_err()
    );
    assert!(
        store
            .call(id, bound("exact.txt"), CallUpdate::Claim)
            .await
            .is_err()
    );
    assert!(db.resolve(id, Decision::Allow).await.is_err());
    store.finish(RunStatus::Cancelled, None).await.unwrap();
    let events = db.replay(SESSION, 0).await.unwrap();
    assert!(
        events
            .iter()
            .any(|event| event.kind == "approval_invalidated")
    );
    assert!(!events.iter().any(|event| event.kind == "dispatch_claimed"));
    let invalidated = events
        .iter()
        .find(|e| e.kind == "approval_invalidated")
        .unwrap();
    assert_eq!(invalidated.payload["prior_state"], "approved");
    assert_eq!(invalidated.payload["reason"], "approved_then_invalidated");
}

#[tokio::test]
async fn failed_second_claim_rolls_back_first_claim_and_start() {
    let scratch = crate::test_scratch();
    let (db, mut store) = setup(&scratch.path().join("rollback.sqlite")).await;
    store.begin(spec(), false).await.unwrap();
    let batch = store
        .propose(assistant_call(), vec![bound("exact.txt")])
        .await
        .unwrap();
    let id = batch.calls[0].approval_id.unwrap();
    db.resolve(id, Decision::Allow).await.unwrap();
    assert!(
        store
            .claim_and_start_batch(vec![(id, bound("exact.txt")), (id, bound("exact.txt"))])
            .await
            .is_err()
    );
    assert!(
        !db.replay(SESSION, 0)
            .await
            .unwrap()
            .iter()
            .any(|event| event.kind == "dispatch_claimed" || event.kind == "dispatch_started")
    );
    store
        .call(id, bound("exact.txt"), CallUpdate::Claim)
        .await
        .unwrap();
}

#[tokio::test]
async fn mismatch_rolls_back_earlier_claim_and_only_invalidates_binding() {
    let scratch = crate::test_scratch();
    let (db, mut store) = setup(&scratch.path().join("mismatch.sqlite")).await;
    store.begin(spec(), false).await.unwrap();
    let batch = store
        .propose(assistant_call(), vec![bound("exact.txt")])
        .await
        .unwrap();
    let id = batch.calls[0].approval_id.unwrap();
    db.resolve(id, Decision::Allow).await.unwrap();
    assert!(
        store
            .claim_and_start_batch(vec![(id, bound("exact.txt")), (id, bound("changed.txt"))])
            .await
            .is_err()
    );
    assert_eq!(
        store
            .call(id, bound("exact.txt"), CallUpdate::Inspect)
            .await
            .unwrap(),
        CallState::Invalidated
    );
    let events = db.replay(SESSION, 0).await.unwrap();
    assert!(!events.iter().any(|event| event.kind == "dispatch_claimed"));
    assert_eq!(
        events
            .iter()
            .filter(|event| event.kind == "approval_invalidated")
            .count(),
        1
    );
}

#[tokio::test]
async fn sqlite_event_failure_rolls_back_decision_and_receipt() {
    let scratch = crate::test_scratch();
    let (db, mut store) = setup(&scratch.path().join("injected.sqlite")).await;
    store.begin(spec(), false).await.unwrap();
    let mut call = bound("exact.txt");
    call.manual = false;
    let batch = store
        .propose(assistant_call(), vec![call.clone()])
        .await
        .unwrap();
    let id = batch.calls[0].approval_id.unwrap();
    db.work(|db| {
        db.execute_batch("CREATE TEMP TRIGGER fail_decision BEFORE INSERT ON events WHEN NEW.kind='approval_resolved' BEGIN SELECT RAISE(ABORT,'fixture'); END;")?;
        Ok(())
    }).await.unwrap();
    assert!(
        store
            .decide_calls(vec![(id, call.clone(), Decision::Allow)])
            .await
            .is_err()
    );
    assert_eq!(
        store
            .call(id, call.clone(), CallUpdate::Inspect)
            .await
            .unwrap(),
        CallState::Pending
    );
    db.work(|db|{
        db.execute_batch("DROP TRIGGER fail_decision;
        CREATE TEMP TRIGGER fail_record BEFORE INSERT ON events WHEN NEW.kind='tool_recorded' BEGIN SELECT RAISE(ABORT,'fixture'); END;")?;
        Ok(())
    }).await.unwrap();
    store
        .decide_calls(vec![(id, call.clone(), Decision::Allow)])
        .await
        .unwrap();
    store.claim_and_start(id, call.clone()).await.unwrap();
    let entry = || ToolRecordEntry {
        approval_id: Some(id),
        bound: call.clone(),
        outcome: outcome(),
        context_omitted: false,
        dispatch: None,
    };
    assert!(store.record_batch(vec![entry()]).await.is_err());
    assert!(
        store
            .record_and_close_batch(vec![entry()], vec![])
            .await
            .is_err()
    );
    assert_eq!(
        store
            .call(id, call.clone(), CallUpdate::Inspect)
            .await
            .unwrap(),
        CallState::Started
    );
    db.work(|db| {
        db.execute_batch("DROP TRIGGER fail_record")?;
        Ok(())
    })
    .await
    .unwrap();
    store
        .record_and_close_batch(vec![entry()], vec![])
        .await
        .unwrap();
    assert_eq!(
        db.replay(SESSION, 0)
            .await
            .unwrap()
            .iter()
            .filter(|event| event.kind == "tool_recorded")
            .count(),
        1
    );
}
