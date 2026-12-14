use super::*;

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
    assert!(matches!(
        &item.message.content[0],
        Content::ToolResult { call_id, result }
        if call_id == "call" && result["details_archived"] == true
    ));
    if let Content::ToolResult { result, .. } = &item.message.content[0] {
        use optimal_core::presentation::diff::{Counts, Source, summarize};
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
async fn history_pagination_preserves_plans_and_task_lists_with_final_states() {
    use optimal_core::planning::{
        PlanCommand, PlanStatus, TaskCommand, TaskPatch, TaskSpec, TaskStatus,
    };
    use optimal_core::session::SessionStore;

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
