use super::*;
use std::{env, fs, process::Command};

#[tokio::test]
async fn forced_exit_fixture() {
    let (Some(path), Ok(stage)) = (
        env::var_os("OPTIMAL_PHASE3_CRASH_DB"),
        env::var("OPTIMAL_PHASE3_CRASH_STAGE"),
    ) else {
        return;
    };
    let path = std::path::PathBuf::from(path);
    let (db, mut store) = setup(&path).await;
    store.begin(spec(), false).await.unwrap();
    store
        .append(vec![Message::text(Role::User, "Complete the fixture.")])
        .await
        .unwrap();

    if stage == "before_final_commit" {
        let id = store.run().unwrap();
        let _: () = db
            .work(move |db| {
                let tx = immediate(db)?;
                let run = active(&tx, id)?;
                end(&tx, run, RunStatus::Completed, Some(answer()), true)?;
                std::process::exit(86);
            })
            .await
            .unwrap();
    }
    if stage == "after_final_commit" {
        store
            .finish(RunStatus::Completed, Some(answer()))
            .await
            .unwrap();
        std::process::exit(86);
    }

    let batch = store
        .propose(assistant_call(), vec![bound("exact.txt")])
        .await
        .unwrap();
    let id = batch.calls[0].approval_id.unwrap();
    if stage == "pending" {
        std::process::exit(86);
    }
    db.resolve(id, Decision::Allow).await.unwrap();
    if stage == "approved" {
        std::process::exit(86);
    }
    store
        .call(id, bound("exact.txt"), CallUpdate::Claim)
        .await
        .unwrap();
    if stage == "claimed" {
        std::process::exit(86);
    }
    store
        .call(id, bound("exact.txt"), CallUpdate::Start)
        .await
        .unwrap();
    fs::write(path.with_extension("effect"), b"one effect").unwrap();
    if stage == "executed" {
        std::process::exit(86);
    }
    store
        .call(
            id,
            bound("exact.txt"),
            CallUpdate::Record {
                outcome: outcome(),
                context_omitted: false,
            },
        )
        .await
        .unwrap();
    assert_eq!(stage, "recorded");
    std::process::exit(86);
}

#[tokio::test]
async fn crash_recovery_distinguishes_transactions_and_never_runs_a_claim_again() {
    let scratch = crate::test_scratch();
    let test = env::current_exe().unwrap();
    for stage in [
        "before_final_commit",
        "after_final_commit",
        "pending",
        "approved",
        "claimed",
        "executed",
        "recorded",
    ] {
        let path = scratch.path().join(format!("{stage}.sqlite"));
        let child = Command::new(&test)
            .arg("--exact")
            .arg("storage::sqlite::journal::tests::recovery::forced_exit_fixture")
            .env("OPTIMAL_PHASE3_CRASH_DB", &path)
            .env("OPTIMAL_PHASE3_CRASH_STAGE", stage)
            .output()
            .unwrap();
        assert_eq!(
            child.status.code(),
            Some(86),
            "{stage}: {}",
            String::from_utf8_lossy(&child.stdout)
        );
        let db = Database::open(&path).await.unwrap();
        db.recover().await.unwrap();
        let events = db.replay(SESSION, 0).await.unwrap();
        let last = events.last().unwrap().sequence;
        assert!(
            events
                .iter()
                .enumerate()
                .all(|(index, event)| event.sequence == index as i64 + 1)
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| event.kind == "message"
                    && event.payload["content"][0]["text"] == ANSWER)
                .count(),
            usize::from(stage == "after_final_commit")
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| event.kind == "run_finished" && event.payload == "completed")
                .count(),
            usize::from(stage == "after_final_commit")
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| event.kind == "dispatch_claimed")
                .count(),
            usize::from(matches!(stage, "claimed" | "executed" | "recorded"))
        );

        if matches!(stage, "pending" | "approved") {
            let pending = db.pending().await.unwrap();
            assert_eq!(pending.len(), usize::from(stage == "pending"));
            let approval = events
                .iter()
                .find(|event| event.kind == "approval_pending")
                .unwrap()
                .payload["id"]
                .as_i64()
                .unwrap();
            if let Some(request) = pending.first() {
                assert_eq!(request.id, approval);
                assert_eq!(request.call.arguments()["path"], "exact.txt");
                assert_eq!(
                    db.resolve(approval, Decision::Allow).await.unwrap(),
                    Decision::Allow
                );
            }
            let mut store = db.attach(SESSION, "main").await.unwrap();
            let fixture = Fixture::new(true);
            let report = fixture
                .agent()
                .run(
                    &mut store,
                    &mut RunQueue::new().1,
                    None,
                    &CancellationToken::new(),
                    |_| {},
                )
                .await;
            assert_eq!(report.state, RunState::Completed, "{report:?}");
            assert_eq!(fixture.launches.load(Ordering::SeqCst), 1);
            assert_eq!(
                db.resolve(approval, Decision::Deny).await.unwrap(),
                Decision::Allow
            );
            assert_eq!(
                db.replay(SESSION, last)
                    .await
                    .unwrap()
                    .iter()
                    .filter(|event| event.kind == "dispatch_claimed")
                    .count(),
                1
            );
        } else {
            assert!(db.pending().await.unwrap().is_empty());
            assert_eq!(
                events.last().unwrap().payload,
                if stage == "after_final_commit" {
                    "completed"
                } else {
                    "interrupted"
                }
            );
            db.recover().await.unwrap();
            assert!(db.replay(SESSION, last).await.unwrap().is_empty());
        }
        assert_eq!(
            path.with_extension("effect").exists(),
            matches!(stage, "executed" | "recorded")
        );
        if matches!(stage, "claimed" | "executed" | "recorded") {
            let tool_event = events
                .iter()
                .find(|event| event.kind == "tool_recorded")
                .unwrap();
            let state = if stage == "recorded" {
                "applied"
            } else {
                "outcome_unknown"
            };
            assert_eq!(tool_event.payload["outcome"]["status"], state);
            assert_eq!(
                events
                    .iter()
                    .filter(|event| event.kind == "message"
                        && event.payload["content"][0]["result"]["status"] == state)
                    .count(),
                1
            );
            assert!(
                db.resolve(tool_event.payload["id"].as_i64().unwrap(), Decision::Allow)
                    .await
                    .is_err()
            );
        }
        if stage == "recorded" {
            let record = events
                .iter()
                .find(|event| event.kind == "tool_recorded")
                .unwrap();
            let diff = record.payload["artifacts"]["diff"].as_str().unwrap();
            assert_eq!(db.artifact(diff).await.unwrap().unwrap(), RESULT.as_bytes());
        }
        if stage == "after_final_commit" {
            let mut store = db.attach(SESSION, "main").await.unwrap();
            assert!(store.begin(spec(), true).await.is_err());
            assert_eq!(store.history().last().unwrap(), &answer());
            let cost = db
                .work(|db| {
                    Ok(db.query_row("SELECT cost FROM usage", [], |row| row.get::<_, String>(0))?)
                })
                .await
                .unwrap();
            assert_eq!(cost, "0.00025");
        }
    }
}

#[tokio::test]
async fn tool_correction_is_claimed_once_across_suspension_and_reopen() {
    let scratch = crate::test_scratch();
    let path = scratch.path().join("correction.sqlite");
    let (database, mut store) = setup(&path).await;
    store.begin(spec(), false).await.unwrap();
    assert!(
        store
            .claim_tool_correction(CorrectionKind::Schema)
            .await
            .unwrap()
    );
    assert!(
        !store
            .claim_tool_correction(CorrectionKind::Schema)
            .await
            .unwrap()
    );
    assert!(
        store
            .claim_tool_correction(CorrectionKind::Parse)
            .await
            .unwrap()
    );
    assert!(
        store
            .claim_tool_correction(CorrectionKind::Parse)
            .await
            .unwrap()
    );
    assert!(
        !store
            .claim_tool_correction(CorrectionKind::Parse)
            .await
            .unwrap()
    );
    store
        .propose(assistant_call(), vec![bound("exact.txt")])
        .await
        .unwrap();
    drop((store, database));

    let reopened = Database::open(&path).await.unwrap();
    let mut store = reopened.attach(SESSION, "main").await.unwrap();
    assert!(store.begin(spec(), true).await.unwrap().is_some());
    assert!(
        !store
            .claim_tool_correction(CorrectionKind::Schema)
            .await
            .unwrap()
    );
    assert!(
        !store
            .claim_tool_correction(CorrectionKind::Parse)
            .await
            .unwrap()
    );
}
