use super::*;

#[tokio::test]
async fn desktop_history_keeps_fork_ancestry_and_full_model_context() {
    let scratch = crate::test_scratch();
    let db = Database::open(scratch.path().join("fork.sqlite"))
        .await
        .unwrap();
    let main = key("shared", "main");
    let fork = key("shared", "fork");
    seed(&db, &main, 100, false).await;
    db.fork("shared", "main", "fork").await.unwrap();
    for (key, label) in [(&main, "main only"), (&fork, "fork only")] {
        let mut store = db.attach(&key.session, &key.branch).await.unwrap();
        assert_eq!(store.history().len(), 100);
        assert_eq!(
            store.history()[0],
            Message::text(Role::User, "History message 1")
        );
        store
            .begin(
                RunSpec {
                    model: "fixture".into(),
                    provider: "offline".into(),
                    scope: Value::Null,
                    reasoning: Default::default(),
                },
                false,
            )
            .await
            .unwrap();
        store
            .finish(
                RunStatus::Completed,
                Some(Message::text(Role::Assistant, label)),
            )
            .await
            .unwrap();
    }
    let main_page = db
        .history(main, HistoryCursor::Latest, 30)
        .await
        .unwrap()
        .unwrap();
    let fork_page = db
        .history(fork.clone(), HistoryCursor::Latest, 30)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        fork_page.items.last().unwrap().message,
        Message::text(Role::Assistant, "fork only")
    );
    assert_eq!(
        main_page.items.last().unwrap().message,
        Message::text(Role::Assistant, "main only")
    );
    assert!(
        main_page
            .items
            .iter()
            .take(29)
            .map(|item| item.event_id)
            .eq(fork_page.items.iter().take(29).map(|item| item.event_id))
    );
    let main_only = main_page.items.last().unwrap();
    assert!(
        db.history_detail(fork, main_only.sequence, main_only.event_id)
            .await
            .unwrap()
            .is_none()
    );
    db.delete_session("shared").await.unwrap();
    db.work(|db| {
        assert_eq!(
            db.query_row("SELECT count(*) FROM desktop_history_events", [], |row| row
                .get::<_, i64>(0))?,
            0
        );
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn desktop_history_backfills_version_two_forks_from_their_existing_heads() {
    let scratch = crate::test_scratch();
    let path = scratch.path().join("legacy.sqlite");
    {
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(include_str!("../../migrations/schema.sql"))
            .unwrap();
        db.execute_batch(include_str!("../../migrations/desktop.sql"))
            .unwrap();
        db.execute_batch(
            "PRAGMA application_id=1330664525;
             PRAGMA user_version=2;
             INSERT INTO sessions(id,name,next_sequence) VALUES(1,'legacy',4);
             INSERT INTO branches(id,session_id,name) VALUES (1,1,'main'),(2,1,'fork');
             INSERT INTO runs(id,branch_id,spec,status) VALUES (1,1,'{}','completed'),(2,2,'{}','completed');
             INSERT INTO events(id,session_id,run_id,parent_id,sequence,kind,payload) VALUES
                (1,1,1,NULL,1,'message','{\"role\":\"user\",\"content\":[]}'),
                (2,1,1,1,2,'message','{\"role\":\"assistant\",\"content\":[]}'),
                (3,1,2,1,3,'message','{\"role\":\"assistant\",\"content\":[]}');
             UPDATE branches SET head=2 WHERE id=1;
             UPDATE branches SET head=3 WHERE id=2;",
        ).unwrap();
    }
    let backup = scratch.path().join("before-upgrade.sqlite");
    crate::storage::sqlite::backup_database(&path, &backup)
        .await
        .unwrap();
    let snapshot =
        rusqlite::Connection::open_with_flags(&backup, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    let version: i64 = snapshot
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, 2);
    drop(snapshot);
    let db = Database::open_existing(&path).await.unwrap();
    for (branch, expected) in [("main", [1, 2]), ("fork", [1, 3])] {
        let page = db
            .history(key("legacy", branch), HistoryCursor::Latest, 30)
            .await
            .unwrap()
            .unwrap();
        assert!(
            page.items
                .into_iter()
                .map(|item| item.event_id)
                .eq(expected)
        );
    }
}

#[cfg(feature = "service")]
#[tokio::test]
async fn version_five_run_baselines_and_summaries_clean_up_on_session_delete() {
    use optimal_core::presentation::diff::{RunEditFile, RunEditSummary, RunFileStatus};

    let scratch = crate::test_scratch();
    let db = Database::open(scratch.path().join("cleanup.sqlite"))
        .await
        .unwrap();
    let session_key = key("cleanup", "main");
    let mut store = db
        .attach(&session_key.session, &session_key.branch)
        .await
        .unwrap();
    store
        .begin(
            RunSpec {
                model: "fixture".into(),
                provider: "offline".into(),
                scope: Value::Null,
                reasoning: Default::default(),
            },
            false,
        )
        .await
        .unwrap();
    let run_id = store.last_run_id().unwrap();
    db.record_run_baseline(run_id, "a.txt".into(), Some(b"before\n".to_vec()))
        .await
        .unwrap();
    store
        .finish(
            RunStatus::Completed,
            Some(Message::text(Role::Assistant, "done")),
        )
        .await
        .unwrap();
    drop(store);

    db.record_run_summary(
        run_id,
        RunEditSummary {
            run_id,
            files: vec![RunEditFile {
                path: "a.txt".into(),
                old_path: None,
                added: 1,
                removed: 1,
                status: RunFileStatus::Modified,
                pre_sha256: None,
                post_sha256: None,
                binary: false,
                snapshot_omitted: false,
            }],
            total_added: 1,
            total_removed: 1,
            diff_artifact: String::new(),
            undone: false,
            status: None,
            workspace: None,
        },
        "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-before\n+after\n"
            .into(),
    )
    .await
    .unwrap();

    db.delete_session("cleanup").await.unwrap();
    db.work(|db| {
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM run_baselines", [], |r| r
                .get::<_, i64>(0))?,
            0
        );
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM artifacts", [], |r| r.get::<_, i64>(0))?,
            0
        );
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn v11_query_plans_use_targeted_indexes_without_full_scans() {
    let scratch = crate::test_scratch();
    let db = Database::open(scratch.path().join("plans-v11.sqlite"))
        .await
        .unwrap();
    seed(&db, &key("idx", "main"), 50, true).await;

    let (nav_plan, msg_plan, plan_lookup, question_plan, correction_plan) = db
        .work(|db| {
            let plan = |sql: &str| -> rusqlite::Result<Vec<String>> {
                let mut stmt = db.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
                stmt.query_map([], |row| row.get::<_, String>(3))?
                    .collect()
            };
            Ok((
                plan(
                    "SELECT substr(json_extract(e.payload,'$.content[0].text'),1,160)
                     FROM events e INDEXED BY events_user_messages_by_session
                     WHERE e.session_id=1 AND e.kind='message' AND json_extract(e.payload,'$.role')='user'
                     ORDER BY e.sequence LIMIT 1",
                )?,
                plan(
                    "SELECT e.run_id, e.id, json_extract(e.payload, '$.role')
                     FROM events e INDEXED BY events_by_run_kind_seq
                     WHERE e.run_id IN (1) AND e.kind = 'message'
                     ORDER BY e.run_id ASC, e.sequence ASC",
                )?,
                plan(
                    "SELECT id FROM implementation_plans INDEXED BY implementation_plans_awaiting
                     WHERE branch_id = 1 AND status = 'awaiting_approval'
                     ORDER BY created_sequence DESC LIMIT 1",
                )?,
                plan(
                    "SELECT card FROM user_questions
                     WHERE branch_id=1 AND status='pending' AND sequence BETWEEN 0 AND 100
                     ORDER BY sequence",
                )?,
                plan(
                    "SELECT EXISTS(SELECT 1 FROM events INDEXED BY events_by_run_kind_seq
                     WHERE run_id = 1 AND kind = 'tool_correction')",
                )?,
            ))
        })
        .await
        .unwrap();

    assert!(
        nav_plan
            .iter()
            .any(|node| node.contains("events_user_messages_by_session")),
        "{nav_plan:?}"
    );
    assert!(
        msg_plan
            .iter()
            .any(|node| node.contains("events_by_run_kind_seq")),
        "{msg_plan:?}"
    );
    assert!(
        plan_lookup
            .iter()
            .any(|node| node.contains("implementation_plans_awaiting")),
        "{plan_lookup:?}"
    );
    assert!(
        question_plan
            .iter()
            .any(|node| node.contains("user_questions_pending_branch")),
        "{question_plan:?}"
    );
    assert!(
        correction_plan
            .iter()
            .any(|node| node.contains("COVERING INDEX events_by_run_kind_seq")),
        "{correction_plan:?}"
    );
}

#[tokio::test]
async fn v10_to_v11_migration_preserves_history_trigger_classifications() {
    let scratch = crate::test_scratch();
    let path = scratch.path().join("upgrade-v10.sqlite");
    {
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(include_str!("../../migrations/schema.sql"))
            .unwrap();
        db.pragma_update(None, "application_id", super::APPLICATION_ID)
            .unwrap();
        db.execute_batch(include_str!("../../migrations/desktop.sql"))
            .unwrap();
        db.execute_batch(include_str!("../../migrations/history.sql"))
            .unwrap();
        db.execute_batch(
            "CREATE TABLE provider_jobs (
                provider TEXT NOT NULL,
                model TEXT NOT NULL,
                job TEXT NOT NULL,
                status TEXT NOT NULL,
                PRIMARY KEY (provider, job)
            );",
        )
        .unwrap();
        db.execute_batch(include_str!("../../migrations/run_edits.sql"))
            .unwrap();
        db.execute_batch(include_str!("../../migrations/run_timings.sql"))
            .unwrap();
        db.execute_batch(include_str!("../../migrations/run_checkpoints.sql"))
            .unwrap();
        db.execute_batch(include_str!("../../migrations/planning.sql"))
            .unwrap();
        db.execute_batch(include_str!("../../migrations/questions.sql"))
            .unwrap();
        db.execute_batch(include_str!("../../migrations/delete_indexes.sql"))
            .unwrap();
        db.pragma_update(None, "user_version", 10).unwrap();
    }

    let db = Database::open_existing(&path).await.unwrap();
    let key = key("v11-trigger", "main");
    let mut store = db.attach(&key.session, &key.branch).await.unwrap();
    store
        .begin(
            RunSpec {
                provider: "fixture".into(),
                model: "local".into(),
                scope: Value::Null,
                reasoning: Default::default(),
            },
            false,
        )
        .await
        .unwrap();
    store
        .record_tool_dispatch(ToolDispatch {
            position: 0,
            duration_ms: 5,
            outcome: "ok",
        })
        .await
        .unwrap();
    let mut streamed = Message::text(Role::Assistant, "Streamed");
    streamed.metadata.stream_id = Some(42);
    let diff_msg = Message {
        role: Role::Tool,
        metadata: MessageMetadata::default(),
        content: vec![Content::ToolResult {
            call_id: "c1".into(),
            result: serde_json::json!({"status": "applied", "result": {"diff": "+x"}}),
        }],
    };
    store.append(vec![streamed, diff_msg]).await.unwrap();
    store
        .finish(
            RunStatus::Completed,
            Some(Message::text(Role::Assistant, "Done")),
        )
        .await
        .unwrap();
    drop(store);

    db.work(|db| {
        let version: i64 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
        assert_eq!(version, super::super::super::SCHEMA_VERSION);
        let dispatch_rows: i64 = db.query_row(
            "SELECT COUNT(*) FROM desktop_history_events WHERE kind='tool_dispatch'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(dispatch_rows, 0);
        let mismatched: i64 = db.query_row(
            "SELECT COUNT(*) FROM desktop_history_events h
             JOIN desktop_history_source s ON s.id = h.event_id
             WHERE h.summary IS NOT s.summary OR h.retired IS NOT s.retired",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(mismatched, 0);
        Ok(())
    })
    .await
    .unwrap();
}
