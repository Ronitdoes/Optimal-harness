use super::*;
use std::{env, fs, process::Command};

#[cfg(feature = "service")]
#[tokio::test]
async fn browser_decisions_require_desktop_and_expire_on_restart() {
    use optimal_core::browser;
    verify_desktop_decision(
        &browser::definitions()[1],
        json!({"action":"navigate","url":"http://localhost:3000"}),
    )
    .await;
}

#[cfg(feature = "workspace")]
#[tokio::test]
async fn computer_use_decisions_require_desktop_and_expire_on_restart() {
    let [_, list, call] = crate::service::extensions::definitions();
    verify_desktop_decision(&list, json!({"server":"open-computer-use"})).await;
    verify_desktop_decision(
        &call,
        json!({"server":"open-computer-use","tool":"open_app","arguments":{"app":"Fixture"}}),
    )
    .await;
    verify_desktop_decision(&call, json!({"server":"open-computer-use","tool":"click","arguments":{"app":"Fixture","element_index":"7"}})).await;
}

#[cfg(feature = "service")]
async fn verify_desktop_decision(definition: &ToolDefinition, arguments: serde_json::Value) {
    for claimed in [false, true] {
        let scratch = crate::test_scratch();
        let path = scratch.path().join("browser.sqlite");
        let (db, mut store) = setup(&path).await;
        store.begin(spec(), false).await.unwrap();
        let call = ToolCall {
            id: "navigation".into(),
            name: definition.name.clone(),
            arguments: arguments.to_string(),
        };
        let bound = BoundCall {
            call: definition.validate(&call).unwrap(),
            manual: true,
        };
        let mut assistant = assistant_call();
        assistant.content = vec![Content::ToolCall(call)];
        let batch = store.propose(assistant, vec![bound.clone()]).await.unwrap();
        let id = batch.calls[0].approval_id.unwrap();
        assert!(db.resolve_automation(id, Decision::Allow).await.is_err());
        assert_eq!(db.pending().await.unwrap().len(), 1);
        if claimed {
            db.resolve(id, Decision::Allow).await.unwrap();
            store.claim_and_start(id, bound).await.unwrap();
        }
        drop((db, store));
        let db = Database::open_existing(&path).await.unwrap();
        db.recover().await.unwrap();
        assert!(db.pending().await.unwrap().is_empty());
        assert!(db.resolve(id, Decision::Allow).await.is_err());
        let events = db.replay(SESSION, 0).await.unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|e| e.kind == "tool_recorded"
                    && e.payload["outcome"]["status"] == "outcome_unknown")
                .count(),
            usize::from(claimed)
        );
        db.recover().await.unwrap();
        assert_eq!(db.replay(SESSION, 0).await.unwrap().len(), events.len());
    }
}

#[cfg(feature = "service")]
#[tokio::test]
async fn subagent_recovery_retires_approvals_and_preserves_uncertain_dispatches_once() {
    use crate::storage::sqlite::SessionKey;
    use optimal_core::subagent::Settings;

    for claimed in [false, true] {
        let scratch = crate::test_scratch();
        let path = scratch.path().join("worker.sqlite");
        let (db, parent) = setup(&path).await;
        drop(parent);
        let key = SessionKey {
            session: SESSION.into(),
            branch: "main".into(),
        };
        let lease = db
            .share_execution(&mut std::sync::Weak::new())
            .await
            .unwrap();
        let child = db
            .start_child(
                key.clone(),
                "worker".into(),
                Settings {
                    instructions: None,
                    model: "local".into(),
                    reasoning: Default::default(),
                    profile: Default::default(),
                    report: Default::default(),
                },
            )
            .await
            .unwrap();
        let mut store = db
            .attach_service_lazy(SESSION, &child.key.branch, lease)
            .await
            .unwrap();
        store.begin(spec(), false).await.unwrap();
        let batch = store
            .propose(assistant_call(), vec![bound("exact.txt")])
            .await
            .unwrap();
        let id = batch.calls[0].approval_id.unwrap();
        if claimed {
            db.resolve(id, Decision::Allow).await.unwrap();
            store.claim_and_start(id, bound("exact.txt")).await.unwrap();
        }
        drop((db, store));

        let db = Database::open_existing(&path).await.unwrap();
        db.recover().await.unwrap();
        assert!(db.pending().await.unwrap().is_empty());
        assert!(db.resolve(id, Decision::Allow).await.is_err());
        assert_eq!(db.children(key).await.unwrap()[0].state, "interrupted");
        let events = db.replay(SESSION, 0).await.unwrap();
        assert_eq!(events.last().unwrap().payload, "interrupted");
        assert_eq!(
            events
                .iter()
                .filter(|e| e.kind == "dispatch_claimed")
                .count(),
            usize::from(claimed)
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| e.kind == "tool_recorded"
                    && e.payload["outcome"]["status"] == "outcome_unknown")
                .count(),
            usize::from(claimed)
        );
        db.recover().await.unwrap();
        assert_eq!(db.replay(SESSION, 0).await.unwrap().len(), events.len());
    }
}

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
                degeneration_reason: None,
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

#[cfg(feature = "service")]
#[tokio::test]
async fn rewind_branch_excludes_ghost_events_after_new_turn_and_keeps_events_immutable() {
    let scratch = crate::test_scratch();
    let path = scratch.path().join("rewind-middle.sqlite");
    let (db, mut store) = setup(&path).await;
    let key = SessionKey {
        session: SESSION.into(),
        branch: "main".into(),
    };
    db.configure(
        SESSION,
        crate::protocol::desktop::SessionConfig {
            tokens: Default::default(),
            reasoning: Default::default(),
            workspace: scratch.path().to_string_lossy().into_owned(),
            model: "local".into(),
            provider: "fixture".into(),
            allow_write: true,
            allow_shell: false,
            full_control: false,
            protected: Vec::new(),
        },
    )
    .await
    .unwrap();

    store.begin(spec(), false).await.unwrap();
    store
        .append(vec![Message::text(Role::User, "first prompt")])
        .await
        .unwrap();
    store
        .finish(
            RunStatus::Completed,
            Some(Message::text(Role::Assistant, "first answer")),
        )
        .await
        .unwrap();

    store.begin(spec(), false).await.unwrap();
    store
        .append(vec![Message::text(Role::User, "second prompt")])
        .await
        .unwrap();
    store
        .finish(
            RunStatus::Completed,
            Some(Message::text(Role::Assistant, "second answer")),
        )
        .await
        .unwrap();
    drop(store);

    let (_, page_before, _) = db
        .history_snapshot(key.clone(), None, 30)
        .await
        .unwrap()
        .unwrap();
    let second_user_event = page_before
        .items
        .iter()
        .find(|item| {
            item.message.role == Role::User
                && item
                    .message
                    .content
                    .iter()
                    .any(|p| matches!(p, Content::Text { text } if text == "second prompt"))
        })
        .unwrap()
        .event_id;
    let events_before = db.replay(SESSION, 0).await.unwrap().len();

    let plan = db
        .load_revert_message_plan(key.clone(), second_user_event)
        .await
        .unwrap();
    assert_eq!(plan.prompt_text, "second prompt");
    assert!(plan.undo_plan.is_none());

    let (restored_text, _through) = db
        .rewind_branch_to_event(key.clone(), second_user_event)
        .await
        .unwrap();
    assert_eq!(restored_text, "second prompt");

    let events_after_rewind = db.replay(SESSION, 0).await.unwrap().len();
    assert_eq!(events_after_rewind, events_before);
    let triggers_ok: bool = db
        .read_work(|conn| {
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'trigger'
                   AND name IN ('immutable_event_update', 'immutable_event_delete')",
                [],
                |row| row.get(0),
            )?;
            Ok(count == 2)
        })
        .await
        .unwrap();
    assert!(triggers_ok);

    let mut store = db.attach(SESSION, "main").await.unwrap();
    store.begin(spec(), false).await.unwrap();
    store
        .append(vec![Message::text(Role::User, "replacement prompt")])
        .await
        .unwrap();
    store
        .finish(
            RunStatus::Completed,
            Some(Message::text(Role::Assistant, "replacement answer")),
        )
        .await
        .unwrap();
    drop(store);

    let reopened = db.attach(SESSION, "main").await.unwrap();
    let history_texts: Vec<String> = reopened
        .history()
        .iter()
        .flat_map(|m| &m.content)
        .filter_map(|p| match p {
            Content::Text { text } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        history_texts,
        vec![
            "first prompt",
            "first answer",
            "replacement prompt",
            "replacement answer"
        ]
    );

    let (_, page_after, _) = db
        .history_snapshot(key.clone(), None, 30)
        .await
        .unwrap()
        .unwrap();
    let feed_texts: Vec<String> = page_after
        .items
        .iter()
        .flat_map(|item| &item.message.content)
        .filter_map(|p| match p {
            Content::Text { text } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(feed_texts, history_texts);

    let snapshot = db.context_snapshot(key).await.unwrap().unwrap();
    let snapshot_json = serde_json::to_string(&snapshot).unwrap();
    assert!(!snapshot_json.contains("second prompt"));
    assert!(!snapshot_json.contains("second answer"));
}

#[cfg(feature = "service")]
#[tokio::test]
async fn rewind_first_message_sets_null_head_and_allows_new_run() {
    let scratch = crate::test_scratch();
    let path = scratch.path().join("rewind-first.sqlite");
    let (db, mut store) = setup(&path).await;
    let key = SessionKey {
        session: SESSION.into(),
        branch: "main".into(),
    };
    db.configure(
        SESSION,
        crate::protocol::desktop::SessionConfig {
            tokens: Default::default(),
            reasoning: Default::default(),
            workspace: scratch.path().to_string_lossy().into_owned(),
            model: "local".into(),
            provider: "fixture".into(),
            allow_write: true,
            allow_shell: false,
            full_control: false,
            protected: Vec::new(),
        },
    )
    .await
    .unwrap();

    store.begin(spec(), false).await.unwrap();
    store
        .append(vec![Message::text(Role::User, "only prompt")])
        .await
        .unwrap();
    store
        .finish(
            RunStatus::Completed,
            Some(Message::text(Role::Assistant, "only answer")),
        )
        .await
        .unwrap();
    drop(store);

    let (_, page, _) = db
        .history_snapshot(key.clone(), None, 30)
        .await
        .unwrap()
        .unwrap();
    let first_event = page
        .items
        .iter()
        .find(|item| item.message.role == Role::User)
        .unwrap()
        .event_id;

    let (restored, _) = db
        .rewind_branch_to_event(key.clone(), first_event)
        .await
        .unwrap();
    assert_eq!(restored, "only prompt");

    let head: Option<i64> = db
        .read_work(|conn| {
            let h = conn.query_row("SELECT head FROM branches LIMIT 1", [], |row| row.get(0))?;
            Ok(h)
        })
        .await
        .unwrap();
    assert!(head.is_none());

    let empty = db.attach(SESSION, "main").await.unwrap();
    assert!(empty.history().is_empty());
    let (_, empty_page, _) = db
        .history_snapshot(key.clone(), None, 30)
        .await
        .unwrap()
        .unwrap();
    assert!(empty_page.items.is_empty());

    let mut store = empty;
    store.begin(spec(), false).await.unwrap();
    store
        .append(vec![Message::text(Role::User, "fresh start")])
        .await
        .unwrap();
    store
        .finish(
            RunStatus::Completed,
            Some(Message::text(Role::Assistant, "fresh answer")),
        )
        .await
        .unwrap();
    drop(store);

    let final_store = db.attach(SESSION, "main").await.unwrap();
    let texts: Vec<String> = final_store
        .history()
        .iter()
        .flat_map(|m| &m.content)
        .filter_map(|p| match p {
            Content::Text { text } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(texts, vec!["fresh start", "fresh answer"]);
}

#[cfg(feature = "service")]
#[tokio::test]
async fn revert_message_plan_detects_subsequent_file_checkpoints() {
    let scratch = crate::test_scratch();
    let path = scratch.path().join("rewind-plan.sqlite");
    let (db, mut store) = setup(&path).await;
    let key = SessionKey {
        session: SESSION.into(),
        branch: "main".into(),
    };
    db.configure(
        SESSION,
        crate::protocol::desktop::SessionConfig {
            tokens: Default::default(),
            reasoning: Default::default(),
            workspace: scratch.path().to_string_lossy().into_owned(),
            model: "local".into(),
            provider: "fixture".into(),
            allow_write: true,
            allow_shell: false,
            full_control: false,
            protected: Vec::new(),
        },
    )
    .await
    .unwrap();

    store.begin(spec(), false).await.unwrap();
    store
        .append(vec![Message::text(Role::User, "read only first")])
        .await
        .unwrap();
    store
        .finish(
            RunStatus::Completed,
            Some(Message::text(Role::Assistant, "ok")),
        )
        .await
        .unwrap();

    store.begin(spec(), false).await.unwrap();
    store
        .append(vec![Message::text(Role::User, "edit file")])
        .await
        .unwrap();
    let edit_run = store.last_run_id().unwrap();
    store
        .finish(
            RunStatus::Completed,
            Some(Message::text(Role::Assistant, "done")),
        )
        .await
        .unwrap();
    drop(store);

    db.record_run_baseline(edit_run, "a.txt".into(), Some(b"old\n".to_vec()))
        .await
        .unwrap();
    db.record_run_summary(
        edit_run,
        optimal_core::presentation::diff::RunEditSummary {
            run_id: edit_run,
            files: vec![optimal_core::presentation::diff::RunEditFile {
                path: "a.txt".into(),
                old_path: None,
                added: 1,
                removed: 1,
                status: optimal_core::presentation::diff::RunFileStatus::Modified,
                pre_sha256: None,
                post_sha256: None,
                binary: false,
                snapshot_omitted: false,
            }],
            total_added: 1,
            total_removed: 1,
            diff_artifact: String::new(),
            undone: false,
            status: Some("completed".into()),
            workspace: None,
        },
        "diff".into(),
    )
    .await
    .unwrap();

    let mut store = db.attach(SESSION, "main").await.unwrap();
    store.begin(spec(), false).await.unwrap();
    store
        .append(vec![Message::text(Role::User, "read only last")])
        .await
        .unwrap();
    store
        .finish(
            RunStatus::Completed,
            Some(Message::text(Role::Assistant, "ok")),
        )
        .await
        .unwrap();
    drop(store);

    let (_, page, _) = db
        .history_snapshot(key.clone(), None, 30)
        .await
        .unwrap()
        .unwrap();
    let user_events: Vec<(String, i64)> = page
        .items
        .iter()
        .filter(|i| i.message.role == Role::User)
        .map(|i| {
            let text = i
                .message
                .content
                .iter()
                .find_map(|p| match p {
                    Content::Text { text } => Some(text.clone()),
                    _ => None,
                })
                .unwrap();
            (text, i.event_id)
        })
        .collect();
    assert_eq!(user_events.len(), 3);

    let first_plan = db
        .load_revert_message_plan(key.clone(), user_events[0].1)
        .await
        .unwrap();
    assert_eq!(first_plan.prompt_text, "read only first");
    assert!(first_plan.undo_plan.is_some());
    assert_eq!(first_plan.undo_plan.unwrap().target_run_id, edit_run);

    let last_plan = db
        .load_revert_message_plan(key, user_events[2].1)
        .await
        .unwrap();
    assert_eq!(last_plan.prompt_text, "read only last");
    assert!(last_plan.undo_plan.is_none());
}
