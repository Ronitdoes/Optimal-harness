use super::*;
use std::{env, fs, process::Command};

#[cfg(all(unix, feature = "service"))]
#[tokio::test]
async fn restoring_a_snapshot_retires_open_approvals_without_changing_the_original() {
    use crate::storage::sqlite::{backup_database, restore_profile};

    let scratch = crate::test_scratch();
    let path = scratch.path().join("live.sqlite");
    let (db, mut store) = setup(&path).await;
    store.begin(spec(), false).await.unwrap();
    let batch = store
        .propose(assistant_call(), vec![bound("exact.txt")])
        .await
        .unwrap();
    let id = batch.calls[0].approval_id.unwrap();
    let pending = scratch.path().join("pending.sqlite");
    backup_database(&path, &pending).await.unwrap();
    assert_eq!(db.pending().await.unwrap()[0].id, id);
    drop(store);
    db.recover().await.unwrap();
    db.resolve(id, Decision::Allow).await.unwrap();
    let approved = scratch.path().join("approved.sqlite");
    backup_database(&path, &approved).await.unwrap();
    for backup in [pending, approved] {
        let copy = backup.with_extension("restored");
        restore_profile(&backup, &copy).unwrap();
        let restored = Database::open_existing(copy.join("sessions.sqlite"))
            .await
            .unwrap();
        restored.recover().await.unwrap();
        assert!(restored.pending().await.unwrap().is_empty());
        assert!(restored.resolve(id, Decision::Allow).await.is_err());
        let events = restored.replay(SESSION, 0).await.unwrap();
        assert_eq!(events.last().unwrap().payload, "interrupted");
        assert!(events.iter().any(|e| e.kind == "approval_invalidated"));
        assert!(!events.iter().any(|e| e.kind == "dispatch_claimed"));
    }
    assert_eq!(
        db.replay(SESSION, 0).await.unwrap().last().unwrap().kind,
        "approval_resolved"
    );
}

#[tokio::test]
async fn shell_aliases_survive_batch_validation_and_reopen_without_relaxing_command_checks() {
    let scratch = crate::test_scratch();
    let path = scratch.path().join("shell-alias.sqlite");
    let (database, mut store) = setup(&path).await;
    store.begin(spec(), false).await.unwrap();
    let mut assistant = assistant_call();
    assistant.content.clear();
    let mut calls = Vec::new();
    for (name, alias, canonical) in [
        ("bg_process", " PowerShell.EXE ", "powershell"),
        ("execute_command", "CMD.exe", "cmd"),
    ] {
        let definition = ToolDefinition {
            name: name.into(),
            description: String::new(),
            fields: [
                (
                    "shell".into(),
                    Field {
                        kind: FieldType::Enum(&["cmd", "powershell"]),
                        required: true,
                    },
                ),
                (
                    "command".into(),
                    Field {
                        kind: FieldType::String,
                        required: true,
                    },
                ),
            ]
            .into(),
        };
        let issued = ToolCall {
            id: name.into(),
            name: name.into(),
            arguments: json!({"shell":alias,"command":"echo original"}).to_string(),
        };
        let call = definition.validate(&issued).unwrap();
        assert_eq!(call.arguments()["shell"], canonical);
        calls.push(BoundCall { call, manual: true });
        assistant.content.push(Content::ToolCall(issued));
    }
    for replacement in [
        r#"{"shell":"powershell","command":"echo changed"}"#,
        r#"{"shell":"cmd","command":"echo original"}"#,
        r#"{"shell":"cmd","shell":"powershell","command":"echo original"}"#,
    ] {
        let mut altered = assistant.clone();
        let Content::ToolCall(first) = &mut altered.content[0] else {
            unreachable!()
        };
        first.arguments = replacement.into();
        assert!(store.propose(altered, calls.clone()).await.is_err());
    }
    store
        .propose(assistant.clone(), calls.clone())
        .await
        .unwrap();
    drop((store, database));
    let (_, mut reopened) = setup(&path).await;
    let batch = reopened.begin(spec(), true).await.unwrap().unwrap();
    assert_eq!(batch.assistant, assistant);
    assert!(batch.calls.iter().map(|entry| &entry.bound).eq(&calls));
}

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
async fn tool_corrections_remain_available_across_suspension_and_reopen() {
    let scratch = crate::test_scratch();
    let path = scratch.path().join("correction.sqlite");
    let (database, mut store) = setup(&path).await;
    store.begin(spec(), false).await.unwrap();
    for position in 1..=3 {
        store
            .record_tool_correction(ToolCorrection {
                kind: CorrectionKind::Schema,
                position: Some(position),
                tool: Some("read_file".into()),
                attempt: position,
                retry: true,
            })
            .await
            .unwrap();
        store
            .record_tool_correction(ToolCorrection {
                kind: CorrectionKind::Parse,
                position: Some(position),
                tool: Some("read_file".into()),
                attempt: position,
                retry: true,
            })
            .await
            .unwrap();
    }
    store
        .propose(assistant_call(), vec![bound("exact.txt")])
        .await
        .unwrap();
    drop((store, database));

    let reopened = Database::open(&path).await.unwrap();
    let mut store = reopened.attach(SESSION, "main").await.unwrap();
    assert!(store.begin(spec(), true).await.unwrap().is_some());
    for position in 1..=3 {
        store
            .record_tool_correction(ToolCorrection {
                kind: CorrectionKind::Schema,
                position: Some(position),
                tool: Some("read_file".into()),
                attempt: position,
                retry: true,
            })
            .await
            .unwrap();
        store
            .record_tool_correction(ToolCorrection {
                kind: CorrectionKind::Parse,
                position: Some(position),
                tool: Some("read_file".into()),
                attempt: position,
                retry: true,
            })
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn coalesced_propose_and_close_never_auto_approve_manual_calls_and_keep_sequences_contiguous()
{
    let scratch = crate::test_scratch();
    let path = scratch.path().join("coalesced.sqlite");
    let (db, mut store) = setup(&path).await;
    store.begin(spec(), false).await.unwrap();

    // Manual call must remain pending even when auto_decisions = Allow and claim_and_start = true.
    let prepared_manual = store
        .propose_and_prepare(
            assistant_call(),
            vec![bound("exact.txt")],
            Some(ModelAttempt {
                requested_output_tokens: Some(128),
                output_limit_source: optimal_core::model::OutputLimitSource::Default,
                estimated_input_tokens: Some(10),
                context_window_tokens: Some(1000),
                context_limit_fallback: false,
                context_overflow: false,
                usage: None,
                finish_reason: Some(FinishReason::ToolCalls),
                duration_ms: Some(1),
                provider_requests: 1,
                provider_retries: 0,
                outcome: Some(optimal_core::model::ModelAttemptOutcome::Finished),
                setup_breakdown: None,
            }),
            Some(vec![Decision::Allow]),
            true,
        )
        .await
        .unwrap();
    assert!(prepared_manual.decisions.is_none());
    assert!(!prepared_manual.claimed_and_started);
    let pending = db.pending().await.unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].call.arguments()["path"], "exact.txt");
    // Approve and close manually.
    let manual_id = pending[0].id;
    db.resolve(manual_id, Decision::Allow).await.unwrap();
    store
        .claim_and_start(manual_id, bound("exact.txt"))
        .await
        .unwrap();
    store
        .record_and_close_batch(
            vec![ToolRecordEntry {
                approval_id: Some(manual_id),
                bound: bound("exact.txt"),
                outcome: outcome(),
                context_omitted: false,
                dispatch: Some(ToolDispatch {
                    position: 0,
                    duration_ms: 1,
                    outcome: "success",
                }),
            }],
            vec![],
        )
        .await
        .unwrap();

    // Non-manual call is authorized, claimed, started, and recorded+closed in two transactions.
    let mut auto_bound = bound("exact.txt");
    auto_bound.manual = false;
    let prepared_auto = store
        .propose_and_prepare(
            assistant_call(),
            vec![auto_bound.clone()],
            None,
            Some(vec![Decision::Allow]),
            true,
        )
        .await
        .unwrap();
    assert_eq!(prepared_auto.decisions, Some(vec![None]));
    assert!(prepared_auto.claimed_and_started);
    let auto_id = prepared_auto.batch.calls[0].approval_id.unwrap();
    store
        .record_and_close_batch(
            vec![ToolRecordEntry {
                approval_id: Some(auto_id),
                bound: auto_bound,
                outcome: outcome(),
                context_omitted: false,
                dispatch: Some(ToolDispatch {
                    position: 0,
                    duration_ms: 1,
                    outcome: "success",
                }),
            }],
            vec![],
        )
        .await
        .unwrap();

    let events = db.replay(SESSION, 0).await.unwrap();
    assert!(
        events
            .iter()
            .enumerate()
            .all(|(i, event)| event.sequence == i as i64 + 1)
    );
    assert!(db.pending().await.unwrap().is_empty());
    store
        .finish(RunStatus::Completed, Some(answer()))
        .await
        .unwrap();
}
