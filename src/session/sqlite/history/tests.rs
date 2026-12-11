use super::*;
use crate::model::MessageMetadata;

fn key(session: &str, branch: &str) -> SessionKey {
    SessionKey {
        session: session.into(),
        branch: branch.into(),
    }
}

async fn seed(database: &Database, key: &SessionKey, count: usize, mixed: bool) {
    let key = key.clone();
    database.work(move |db| {
        let tx = db.transaction()?;
        tx.execute("INSERT INTO sessions(name,next_sequence) VALUES (?1,?2)", params![key.session, count + 1])?;
        let session = tx.last_insert_rowid();
        tx.execute("INSERT INTO branches(session_id,name) VALUES (?1,?2)", params![session, key.branch])?;
        let branch = tx.last_insert_rowid();
        tx.execute("INSERT INTO runs(branch_id,spec,status) VALUES (?,'{\"model\":\"fixture\"}','completed')", [branch])?;
        let run = tx.last_insert_rowid();
        let mut head = None;
        let tool = "visible log row\n".repeat(3000);
        let markdown = "## Summary\n```rust\nlet x = 42;\n```\n".repeat(64);
        let mut insert = tx.prepare_cached("INSERT INTO events(session_id,run_id,parent_id,sequence,kind,payload)
            VALUES (?1,?2,?3,?4,'message',?5)")?;
        for sequence in 1..=count {
            let message = if mixed && sequence % 11 == 0 {
                Message { role: Role::Tool, metadata: MessageMetadata::default(),
                    content: vec![Content::ToolResult { call_id: format!("call-{sequence}"),
                        result: serde_json::json!({"status":"success","result":{"stdout":tool}}) }] }
            } else if mixed && sequence % 5 == 0 {
                let mut message = Message::text(Role::Assistant, markdown.clone());
                message.content.push(Content::Reasoning { text: "reasoning ".repeat(60) });
                message
            } else {
                Message::text(Role::User, format!("History message {sequence}"))
            };
            insert.execute(params![session, run, head, sequence, serde_json::to_string(&message)?])?;
            head = Some(tx.last_insert_rowid());
        }
        drop(insert);
        tx.execute("UPDATE branches SET head=?1 WHERE id=?2", params![head, branch])?;
        tx.commit()?;
        Ok(())
    }).await.unwrap();
}

#[tokio::test]
async fn around_history_clamps_extreme_cursors_and_respects_odd_page_sizes() {
    let scratch = crate::test_scratch();
    let db = Database::open(scratch.path().join("around.sqlite"))
        .await
        .unwrap();
    let key = key("paging", "main");
    seed(&db, &key, 25, false).await;
    for (cursor, expected) in [(i64::MIN, 1..=6), (13, 8..=18), (i64::MAX, 15..=25)] {
        let page = db
            .history(key.clone(), HistoryCursor::Around { sequence: cursor }, 11)
            .await
            .unwrap()
            .unwrap();
        assert!(page.items.iter().map(|item| item.sequence).eq(expected));
    }
}

#[tokio::test]
async fn desktop_history_seeks_both_directions_without_holes_for_all_fixture_sizes() {
    use HistoryCursor::*;
    let scratch = crate::test_scratch();
    let db = Database::open(scratch.path().join("pages.sqlite"))
        .await
        .unwrap();
    let missing = key("missing", "main");
    assert!(db.history(missing, Latest, 30).await.unwrap().is_none());
    let empty = key("empty", "main");
    seed(&db, &empty, 0, false).await;
    let (through, empty, _) = db.history_snapshot(empty, None, 30).await.unwrap().unwrap();
    assert_eq!(through, 0);
    assert!(empty.items.is_empty() && !empty.has_older && !empty.has_newer);

    for count in [10, 100, 1_000, 10_000] {
        let key = key(&count.to_string(), "main");
        seed(&db, &key, count, true).await;
        let (_, mut page, _) = db
            .history_snapshot(key.clone(), None, 30)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(page.items.len(), count.min(30));
        assert!(!page.has_newer);
        let mut reverse = Vec::new();
        loop {
            reverse.extend(page.items.iter().rev().map(|item| item.sequence));
            if !page.has_older {
                break;
            }
            page = db
                .history(
                    key.clone(),
                    Before {
                        sequence: *reverse.last().unwrap(),
                    },
                    30,
                )
                .await
                .unwrap()
                .unwrap();
        }
        assert!(reverse.into_iter().eq((1..=count as i64).rev()));
        let anchor = count as i64 / 2;
        let page = db
            .history(key.clone(), Around { sequence: anchor }, 30)
            .await
            .unwrap()
            .unwrap();
        assert!(page.items.iter().any(|item| item.sequence == anchor));
        let mut forward = Vec::new();
        let mut page = db
            .history(key.clone(), After { sequence: 0 }, 30)
            .await
            .unwrap()
            .unwrap();
        loop {
            forward.extend(page.items.iter().map(|item| item.sequence));
            if !page.has_newer {
                break;
            }
            page = db
                .history(
                    key.clone(),
                    After {
                        sequence: *forward.last().unwrap(),
                    },
                    30,
                )
                .await
                .unwrap()
                .unwrap();
        }
        assert!(forward.into_iter().eq(1..=count as i64));
    }
    db.work(|db| {
        for (comparison, direction) in [("<", "DESC"), (">", "ASC")] {
            let mut plan = db.prepare(&format!("EXPLAIN QUERY PLAN SELECT h.sequence,e.payload
                FROM desktop_history_events h JOIN events e ON e.id=h.event_id WHERE h.branch_id=1
                AND h.kind='message' AND h.sequence{comparison}29 ORDER BY h.sequence {direction} LIMIT 30"))?;
            let plan = plan.query_map([], |row| row.get::<_, String>(3))?.collect::<rusqlite::Result<Vec<_>>>()?;
            assert!(plan.iter().any(|node| node.contains("COVERING INDEX desktop_history_by_kind")), "{plan:?}");
            assert!(!plan.iter().any(|node| node.contains("TEMP B-TREE")), "{plan:?}");
        }
        Ok(())
    }).await.unwrap();
}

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
        db.execute_batch(include_str!("../schema.sql")).unwrap();
        db.execute_batch(include_str!("../desktop.sql")).unwrap();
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
    crate::session::sqlite::backup_database(&path, &backup)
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

#[tokio::test]
async fn desktop_history_reloads_archived_output_by_event_id() {
    let scratch = crate::test_scratch();
    let db = Database::open(scratch.path().join("detail.sqlite"))
        .await
        .unwrap();
    let key = key("tools", "main");
    seed(&db, &key, 20, false).await;
    let mut store = db.attach(&key.session, &key.branch).await.unwrap();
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
    let patch = format!(
        "diff --git a/fixture.rs b/fixture.rs\n--- a/fixture.rs\n+++ b/fixture.rs\n@@ -1 +1 @@\n-old\n+{}\n",
        "x".repeat(100_000)
    );
    let message = Message {
        role: Role::Tool,
        metadata: MessageMetadata::default(),
        content: vec![Content::ToolResult {
            call_id: "call".into(),
            result: serde_json::json!({
                "status":"success", "result":{"staged":patch}
            }),
        }],
    };
    store.append(vec![message.clone()]).await.unwrap();
    let (_, page, state) = db
        .history_snapshot(key.clone(), None, 30)
        .await
        .unwrap()
        .unwrap();
    let item = page.items.last().unwrap();
    assert!(
        matches!(&item.message.content[0], Content::ToolResult { call_id, result }
        if call_id == "call" && result["details_archived"] == true)
    );
    if let Content::ToolResult { result, .. } = &item.message.content[0] {
        use crate::presentation::diff::{Counts, Source, summarize};
        let summary = summarize(result, 32);
        assert_eq!(summary.total, 1);
        assert_eq!(summary.files[0].source, Source::Staged);
        assert_eq!(summary.files[0].path, "fixture.rs");
        assert_eq!(
            summary.files[0].counts,
            Some(Counts {
                added: 1,
                removed: 1
            })
        );
        assert!(Source::Staged.patch(result).is_none());
    }
    assert_eq!(state.latest_diff, Some((item.sequence, item.event_id)));
    let item = db
        .history_detail(key, item.sequence, item.event_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(item.message, message);
}

#[tokio::test]
#[ignore = "measures the original replay and indexed session opening on the same fixtures"]
async fn benchmark_desktop_history_open() {
    use std::time::{Duration, Instant};
    let scratch = crate::test_scratch();
    let db = Database::open(scratch.path().join("benchmark.sqlite"))
        .await
        .unwrap();
    for count in [10, 100, 1_000, 10_000] {
        let key = key(&count.to_string(), "main");
        seed(&db, &key, count, true).await;
        let mut replay = Vec::new();
        let mut query = Vec::new();
        let mut indexed = Vec::new();
        let mut older = Vec::new();
        let mut replay_bytes = 0;
        let mut indexed_bytes = 0;
        let mut indexed_rows = 0;
        for _ in 0..7 {
            let start = Instant::now();
            let head = db.feed_head(&key).await.unwrap();
            let mut after = 0;
            let mut elapsed = Duration::ZERO;
            let mut decoded = crate::protocol::desktop::Transcript::default();
            let mut payload_bytes = 0;
            while after < head.through {
                let start = Instant::now();
                let events = db.feed_page(&key.session, head, after).await.unwrap();
                elapsed += start.elapsed();
                assert!(!events.is_empty());
                for event in events {
                    after = event.sequence;
                    let bytes = serde_json::to_vec(&Frame::Durable { event }).unwrap();
                    payload_bytes += bytes.len();
                    decoded
                        .apply(serde_json::from_slice(&bytes).unwrap())
                        .unwrap();
                }
            }
            replay.push(start.elapsed());
            query.push(elapsed);
            replay_bytes = payload_bytes;
            assert_eq!(decoded.items.len(), count);

            let start = Instant::now();
            let (through, page, state) = db
                .history_snapshot(key.clone(), None, 30)
                .await
                .unwrap()
                .unwrap();
            let frame = Frame::WindowStart {
                through,
                page,
                state: Box::new(state),
            };
            let bytes = serde_json::to_vec(&frame).unwrap();
            let Frame::WindowStart { page, .. } = serde_json::from_slice(&bytes).unwrap() else {
                unreachable!()
            };
            indexed.push(start.elapsed());
            indexed_bytes = bytes.len();
            indexed_rows = page.items.len();
            if page.has_older {
                let start = Instant::now();
                let previous = db
                    .history(
                        key.clone(),
                        HistoryCursor::Before {
                            sequence: page.items[0].sequence,
                        },
                        30,
                    )
                    .await
                    .unwrap()
                    .unwrap();
                older.push(start.elapsed());
                assert_eq!(previous.items.len(), 30);
            }
        }
        let summary = |mut times: Vec<Duration>| {
            if times.is_empty() {
                return "—".into();
            }
            times.sort_unstable();
            format!(
                "{:.3}/{:.3}",
                times[times.len() / 2].as_secs_f64() * 1000.,
                times.last().unwrap().as_secs_f64() * 1000.
            )
        };
        println!(
            "{count}\treplay {}\treplay db {}\tindexed {}\tolder {}\tbytes {replay_bytes}/{indexed_bytes}\trows {count}/{indexed_rows}",
            summary(replay),
            summary(query),
            summary(indexed),
            summary(older)
        );
    }
}

#[cfg(feature = "service")]
#[tokio::test]
async fn version_five_run_baselines_and_summaries_clean_up_on_session_delete() {
    use crate::presentation::diff::{RunEditFile, RunEditSummary, RunFileStatus};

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
async fn run_completion_computes_active_duration_excluding_approval_wait_and_detects_intermediate_work()
 {
    let scratch = crate::test_scratch();
    let db = Database::open(scratch.path().join("timings.sqlite"))
        .await
        .unwrap();
    let session_key = key("timings", "main");
    let final_event_id = db
        .work(move |db| {
            let tx = db.transaction()?;
            tx.execute("INSERT INTO sessions(name,next_sequence) VALUES ('timings',10)", [])?;
            let session = tx.last_insert_rowid();
            tx.execute("INSERT INTO branches(session_id,name) VALUES (?1,'main')", [session])?;
            let branch = tx.last_insert_rowid();

            // Run 1: 5s active -> 60s waiting -> 10s active = 15s active_ms, with intermediate tool call.
            tx.execute(
                "INSERT INTO runs(branch_id,spec,status) VALUES (?1,'{\"model\":\"m\"}','completed')",
                [branch],
            )?;
            let run1 = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO events(session_id,run_id,parent_id,sequence,kind,payload,created_at) VALUES
                 (?1,?2,NULL,1,'run_started','{}','2026-12-03T10:00:00.000Z'),
                 (?1,?2,1,2,'message',?3,'2026-12-03T10:00:01.000Z'),
                 (?1,?2,2,3,'message',?4,'2026-12-03T10:00:03.000Z'),
                 (?1,?2,3,4,'run_waiting_for_resume','{}','2026-12-03T10:00:05.000Z'),
                 (?1,?2,4,5,'run_resumed','{}','2026-12-03T10:01:05.000Z'),
                 (?1,?2,5,6,'message',?5,'2026-12-03T10:01:14.000Z'),
                 (?1,?2,6,7,'run_finished','\"completed\"','2026-12-03T10:01:15.000Z')",
                params![
                    session,
                    run1,
                    serde_json::to_string(&Message::text(Role::User, "Implement feature"))?,
                    serde_json::to_string(&Message::text(Role::Assistant, "Working on it..."))?,
                    serde_json::to_string(&Message::text(Role::Assistant, "All done."))?,
                ],
            )?;
            let final_id: i64 = tx.query_row(
                "SELECT id FROM events WHERE session_id=?1 AND sequence=6",
                [session],
                |r| r.get(0),
            )?;

            // Run 2: direct 2s reply with no intermediate work.
            tx.execute(
                "INSERT INTO runs(branch_id,spec,status) VALUES (?1,'{\"model\":\"m\"}','completed')",
                [branch],
            )?;
            let run2 = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO events(session_id,run_id,parent_id,sequence,kind,payload,created_at) VALUES
                 (?1,?2,7,8,'run_started','{}','2026-12-03T10:02:00.000Z'),
                 (?1,?2,8,9,'message',?3,'2026-12-03T10:02:00.500Z'),
                 (?1,?2,9,10,'message',?4,'2026-12-03T10:02:02.000Z'),
                 (?1,?2,10,11,'run_finished','\"completed\"','2026-12-03T10:02:02.000Z')",
                params![
                    session,
                    run2,
                    serde_json::to_string(&Message::text(Role::User, "Hi"))?,
                    serde_json::to_string(&Message::text(Role::Assistant, "Hello!"))?,
                ],
            )?;
            tx.execute(
                "UPDATE branches SET head=(SELECT id FROM events WHERE session_id=?1 AND sequence=11) WHERE id=?2",
                params![session, branch],
            )?;
            tx.commit()?;
            Ok((run1, run2, final_id))
        })
        .await
        .unwrap();

    let (run1, run2, final_id) = final_event_id;
    let page = db
        .history(session_key.clone(), HistoryCursor::Latest, 30)
        .await
        .unwrap()
        .unwrap();
    let info1 = page.runs.get(&run1).expect("run1 completion");
    assert_eq!(info1.active_ms, 15_000);
    assert_eq!(info1.final_event_id, Some(final_id));
    assert!(info1.has_intermediate);

    let info2 = page.runs.get(&run2).expect("run2 completion");
    assert_eq!(info2.active_ms, 2_000);
    assert!(!info2.has_intermediate);

    let frames = db.window_events(session_key, 0, 11).await.unwrap();
    assert!(frames.iter().any(|(seq, frame)| {
        *seq == 7
            && matches!(frame, Some(Frame::RunTiming { run_id, info }) if *run_id == run1 && info.active_ms == 15_000)
    }));
}

#[tokio::test]
async fn history_pagination_preserves_plans_and_task_lists_with_final_states() {
    use crate::planning::{PlanCommand, PlanStatus, TaskCommand, TaskPatch, TaskSpec, TaskStatus};
    use crate::session::SessionStore;

    let scratch = crate::test_scratch();
    let db = Database::open(scratch.path().join("planning.sqlite"))
        .await
        .unwrap();
    let session = "history-planning";
    let session_key = key(session, "main");
    let mut store = db.attach(session, "main").await.unwrap();
    let run_spec = || RunSpec {
        provider: "fixture".into(),
        model: "local".into(),
        scope: serde_json::json!(null),
        reasoning: Default::default(),
    };

    // Run 1: user message, task list, plan.
    store.begin(run_spec(), false).await.unwrap();
    store
        .append(vec![Message::text(Role::User, "/plan architecture")])
        .await
        .unwrap();
    let list1 = store
        .apply_task_command(TaskCommand::Create {
            phase: Some("Investigation".into()),
            tasks: vec![TaskSpec {
                description: "Inspect store".into(),
                status: TaskStatus::InProgress,
                failure_reason: None,
            }],
        })
        .await
        .unwrap();
    store
        .apply_task_command(TaskCommand::Update {
            list_id: Some(list1.id.clone()),
            updates: vec![TaskPatch {
                id: list1.tasks[0].id.clone(),
                description: None,
                status: Some(TaskStatus::Completed),
                failure_reason: None,
            }],
        })
        .await
        .unwrap();
    let plan1 = store
        .apply_plan_command(PlanCommand {
            title: "Architecture Plan".into(),
            content: "# Architecture Plan".into(),
            status: PlanStatus::AwaitingApproval,
        })
        .await
        .unwrap();
    store
        .finish(
            RunStatus::Completed,
            Some(Message::text(Role::Assistant, "Draft ready.")),
        )
        .await
        .unwrap();

    // Run 2: later turn with a second task list so older page pagination can be tested.
    store.begin(run_spec(), false).await.unwrap();
    store
        .append(vec![Message::text(Role::User, "Follow-up")])
        .await
        .unwrap();
    let list2 = store
        .apply_task_command(TaskCommand::Create {
            phase: Some("Follow-up".into()),
            tasks: vec![TaskSpec {
                description: "Check pagination".into(),
                status: TaskStatus::Skipped,
                failure_reason: None,
            }],
        })
        .await
        .unwrap();
    store
        .finish(
            RunStatus::Completed,
            Some(Message::text(Role::Assistant, "All checked.")),
        )
        .await
        .unwrap();
    drop(store);

    let (_, latest_page, state) = db
        .history_snapshot(session_key.clone(), None, 20)
        .await
        .unwrap()
        .expect("snapshot exists");
    assert_eq!(latest_page.plans.len(), 1);
    assert_eq!(latest_page.plans[0].id, plan1.id);
    assert_eq!(latest_page.plans[0].status, PlanStatus::AwaitingApproval);
    assert_eq!(
        state.active_plan.as_ref().map(|p| p.id.as_str()),
        Some(plan1.id.as_str())
    );
    assert_eq!(latest_page.task_lists.len(), 2);
    assert_eq!(latest_page.task_lists[0].id, list1.id);
    assert_eq!(
        latest_page.task_lists[0].tasks[0].status,
        TaskStatus::Completed
    );
    assert_eq!(latest_page.task_lists[1].id, list2.id);
    assert_eq!(
        latest_page.task_lists[1].tasks[0].status,
        TaskStatus::Skipped
    );

    // Lazy older-page load anchored right before Run 2 must still return Run 1's plan & task list.
    let split_seq = latest_page
        .items
        .iter()
        .find(|item| item.message == Message::text(Role::User, "Follow-up"))
        .unwrap()
        .sequence;
    let older_page = db
        .history(
            session_key,
            HistoryCursor::Before {
                sequence: split_seq,
            },
            10,
        )
        .await
        .unwrap()
        .unwrap();
    assert!(older_page.plans.iter().any(|p| p.id == plan1.id));
    assert!(older_page.task_lists.iter().any(|l| l.id == list1.id));
    assert!(!older_page.task_lists.iter().any(|l| l.id == list2.id));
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
        db.execute_batch(include_str!("../schema.sql")).unwrap();
        db.pragma_update(None, "application_id", super::APPLICATION_ID)
            .unwrap();
        db.execute_batch(include_str!("../desktop.sql")).unwrap();
        db.execute_batch(include_str!("../history.sql")).unwrap();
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
        db.execute_batch(include_str!("../run_edits.sql")).unwrap();
        db.execute_batch(include_str!("../run_timings.sql"))
            .unwrap();
        db.execute_batch(include_str!("../run_checkpoints.sql"))
            .unwrap();
        db.execute_batch(include_str!("../planning.sql")).unwrap();
        db.execute_batch(include_str!("../questions.sql")).unwrap();
        db.execute_batch(include_str!("../delete_indexes.sql"))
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
        assert_eq!(version, 11);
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

#[tokio::test]
async fn run_completions_handles_unicode_whitespace_reasoning_and_concurrent_reads() {
    let scratch = crate::test_scratch();
    let db = Database::open(scratch.path().join("concurrent-reads.sqlite"))
        .await
        .unwrap();
    let session_key = key("unicode-reason", "main");
    let (run_blank, run_real) = db
        .work(|db| {
            let tx = db.transaction()?;
            tx.execute("INSERT INTO sessions(name,next_sequence) VALUES ('unicode-reason',7)", [])?;
            let session = tx.last_insert_rowid();
            tx.execute("INSERT INTO branches(session_id,name) VALUES (?1,'main')", [session])?;
            let branch = tx.last_insert_rowid();

            // Run 1: Unicode NBSP-only reasoning should NOT count as intermediate work.
            tx.execute("INSERT INTO runs(branch_id,spec,status) VALUES (?1,'{\"model\":\"m\"}','completed')", [branch])?;
            let run1 = tx.last_insert_rowid();
            let mut blank_msg = Message::text(Role::Assistant, "Direct");
            blank_msg.content.push(Content::Reasoning { text: "\u{00A0}\u{2003}".into() });
            tx.execute(
                "INSERT INTO events(session_id,run_id,parent_id,sequence,kind,payload,created_at) VALUES
                 (?1,?2,NULL,1,'message',?3,'2026-12-03T10:00:00.000Z'),
                 (?1,?2,1,2,'message',?4,'2026-12-03T10:00:01.000Z')",
                params![
                    session,
                    run1,
                    serde_json::to_string(&Message::text(Role::User, "Q1"))?,
                    serde_json::to_string(&blank_msg)?,
                ],
            )?;

            // Run 2: Non-empty reasoning SHOULD count as intermediate work.
            tx.execute("INSERT INTO runs(branch_id,spec,status) VALUES (?1,'{\"model\":\"m\"}','completed')", [branch])?;
            let run2 = tx.last_insert_rowid();
            let mut real_msg = Message::text(Role::Assistant, "Thoughtful");
            real_msg.content.push(Content::Reasoning { text: "step 1".into() });
            tx.execute(
                "INSERT INTO events(session_id,run_id,parent_id,sequence,kind,payload,created_at) VALUES
                 (?1,?2,2,3,'message',?3,'2026-12-03T10:01:00.000Z'),
                 (?1,?2,3,4,'message',?4,'2026-12-03T10:01:02.000Z')",
                params![
                    session,
                    run2,
                    serde_json::to_string(&Message::text(Role::User, "Q2"))?,
                    serde_json::to_string(&real_msg)?,
                ],
            )?;
            tx.execute(
                "UPDATE branches SET head=(SELECT id FROM events WHERE session_id=?1 AND sequence=4) WHERE id=?2",
                params![session, branch],
            )?;
            tx.commit()?;
            Ok((run1, run2))
        })
        .await
        .unwrap();

    // Exercise concurrent reads across the multi-reader pool simultaneously.
    let (r1, r2, r3, r4) = tokio::join!(
        db.history(session_key.clone(), HistoryCursor::Latest, 30),
        db.history_snapshot(session_key.clone(), None, 30),
        db.navigation(),
        db.replay(&session_key.session, 0),
    );
    let page = r1.unwrap().unwrap();
    assert!(!page.runs.get(&run_blank).unwrap().has_intermediate);
    assert!(page.runs.get(&run_real).unwrap().has_intermediate);
    assert_eq!(r2.unwrap().unwrap().1.items.len(), 4);
    assert_eq!(r3.unwrap().len(), 1);
    assert_eq!(r4.unwrap().len(), 4);
}
