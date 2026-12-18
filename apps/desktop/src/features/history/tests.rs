use super::{archive::*, rows::*, *};
use gpui_kit::{FollowMode, ListAlignment};
use optimal_core::model::{Message, MessageMetadata, ToolCall};

#[test]
fn ask_user_cards_keep_their_position_in_a_collapsed_turn() {
    use optimal_core::questions::{Answers, QuestionCard, QuestionStatus};
    let items = [
        TranscriptItem {
            run_id: Some(7),
            ..item(1, 10, Message::text(Role::User, "Check it"))
        },
        TranscriptItem {
            run_id: Some(7),
            ..item(3, 10, Message::text(Role::Assistant, "Working"))
        },
        TranscriptItem {
            run_id: Some(7),
            ..item(4, 10, Message::text(Role::Assistant, "Done"))
        },
    ];
    let card = QuestionCard {
        id: 12,
        run_id: 7,
        tool_call_id: "ask-1".into(),
        created_sequence: 2,
        created_at_ms: 10,
        completed_at_ms: Some(20),
        status: QuestionStatus::Answered,
        form: optimal_core::questions::QuestionForm {
            questions: Vec::new(),
        },
        answers: Answers::new(),
    };
    let runs = BTreeMap::from([(
        7,
        RunCompletion {
            active_ms: 30,
            final_event_id: Some(4),
            has_intermediate: true,
        },
    )]);
    let rows = build_conversation_rows(
        &items,
        &runs,
        &BTreeMap::new(),
        (&[], &[], &[card]),
        &BTreeSet::new(),
        &HashMap::new(),
    );
    assert!(matches!(
        rows.as_slice(),
        [
            ConversationRow::Message(0),
            ConversationRow::TurnSummary {
                expanded: false,
                ..
            },
            ConversationRow::QuestionCard {
                id: 12,
                sequence: 2
            },
            ConversationRow::Message(2),
        ]
    ));
}

fn item(sequence: i64, bytes: usize, message: Message) -> TranscriptItem {
    TranscriptItem {
        id: sequence,
        event_id: sequence,
        sequence,
        run_id: None,
        bytes,
        message,
    }
}

#[test]
fn live_commits_do_not_repeat_paged_messages_or_append_across_a_gap() {
    let mut history = WindowState {
        newest: Some(40),
        ..Default::default()
    };
    assert!(!history.observe_commit(Some(40), 39));
    assert!(!history.observe_commit(Some(40), 40));
    assert!(history.observe_commit(Some(40), 41));
    assert!(!history.observe_commit(Some(38), 42));
    assert_eq!(history.newest, Some(42));
    assert!(history.observe_commit(Some(42), 43));
}

#[test]
fn paging_does_not_follow_the_end_of_the_next_page() {
    let list = ListState::new(10, ListAlignment::Top, EDGE);
    let mut history = WindowState::default();
    list.set_follow_mode(FollowMode::Tail);
    history.prepare_page_scroll(&list, HistoryCursor::After { sequence: 10 });
    assert!(!list.is_following_tail());

    list.set_follow_mode(FollowMode::Tail);
    history.auto_fill = true;
    history.prepare_page_scroll(&list, HistoryCursor::Before { sequence: 10 });
    assert!(list.is_following_tail());
    history.direction = -1;
    history.prepare_page_scroll(&list, HistoryCursor::Before { sequence: 10 });
    assert!(!history.auto_fill);
    assert!(!list.is_following_tail());
}

#[test]
fn paged_splice_keeps_the_measured_anchor_during_prepend_and_tail_eviction() {
    let old: Vec<_> = (20..35).map(RowKey::Message).collect();
    let new: Vec<_> = (10..30).map(RowKey::Message).collect();
    let list = ListState::new(old.len(), ListAlignment::Top, EDGE);
    list.set_follow_mode(FollowMode::Tail);
    list.scroll_to(ListOffset {
        item_ix: 3,
        offset_in_item: px(74.5),
    });
    patch_list(&list, &old, &new);
    let top = list.logical_scroll_top();
    assert_eq!(new[top.item_ix], RowKey::Message(23));
    assert_eq!(top.offset_in_item, px(74.5));
    assert!(!list.is_following_tail());
}

#[test]
fn evicts_the_opposite_edge_while_preserving_the_viewport() {
    for older in [false, true] {
        let mut items: Vec<_> = (1..=110)
            .map(|seq| item(seq, 1, Message::text(Role::User, "message")))
            .collect();
        let mut bytes = items.len();
        let viewport = Viewport {
            following: false,
            anchor: None,
            visible: Some((42, 50)),
        };
        let front = trim(&mut items, &mut bytes, 80, viewport, older);
        assert_eq!(items.len(), 80);
        assert_eq!(bytes, 80);
        assert_eq!(front, !older);
        assert_eq!(items.first().unwrap().sequence, if older { 1 } else { 31 });
        assert!(items.iter().any(|item| item.sequence == 42));
        assert!(items.iter().any(|item| item.sequence == 50));
    }
}

#[test]
fn late_older_page_keeps_the_readers_new_position_after_reversing() {
    let mut items: Vec<_> = (1..=110)
        .map(|seq| item(seq, 1, Message::text(Role::User, "message")))
        .collect();
    let mut bytes = items.len();
    let viewport = Viewport {
        following: false,
        anchor: None,
        visible: Some((94, 102)),
    };
    assert!(trim(&mut items, &mut bytes, 80, viewport, true));
    assert_eq!(items.first().unwrap().sequence, 23);
    assert_eq!(items.last().unwrap().sequence, 102);
    assert_eq!(bytes, 80);
}

#[test]
fn older_page_advances_even_if_a_collapsed_window_reengages_tail_follow() {
    let mut items = vec![item(1, 1, Message::text(Role::User, "Earlier prompt"))];
    items.extend((2..=110).map(|seq| {
        item(
            seq,
            1,
            Message {
                role: Role::Tool,
                metadata: MessageMetadata::default(),
                content: vec![Content::ToolResult {
                    call_id: format!("tool-{seq}"),
                    result: serde_json::json!({"status": "success"}),
                }],
            },
        )
    }));
    let mut bytes = items.len();
    let viewport = Viewport {
        following: true,
        anchor: None,
        visible: Some((31, 110)),
    };
    assert!(!trim(&mut items, &mut bytes, 80, viewport, true));
    assert_eq!(items.first().unwrap().sequence, 1);
    assert_eq!(items.last().unwrap().sequence, 80);
    let mut rows = Vec::new();
    for index in 0..items.len() {
        append_row(&items, index, &mut rows, &HashMap::new(), &HashSet::new());
    }
    assert!(matches!(
        rows.as_slice(),
        [
            ConversationRow::Message(0),
            ConversationRow::Activity {
                first: 1,
                end: 80,
                expanded: true,
                ..
            },
            ConversationRow::ActivityItem(1),
            ..
        ]
    ));
    assert_eq!(rows.len(), 81);
}

#[test]
fn inline_diff_breaks_activity_groups_even_after_archiving() {
    let result = |sequence, result| {
        item(
            sequence,
            20,
            Message {
                role: Role::Tool,
                metadata: MessageMetadata::default(),
                content: vec![Content::ToolResult {
                    call_id: "result".into(),
                    result,
                }],
            },
        )
    };
    let mut archived = serde_json::json!({"status": "applied", "result": {
        "path": "fixture.rs", "diff": "--- a/fixture.rs\n+++ b/fixture.rs\n@@ -1 +1 @@\n-old\n+new\n",
    }});
    optimal_core::presentation::diff::archive(&mut archived);
    let items = [
        result(
            1,
            serde_json::json!({"result": {"porcelain": "M fixture.rs"}}),
        ),
        result(2, archived),
        result(3, serde_json::json!({"result": {"diff": ""}})),
    ];
    let mut rows = Vec::new();
    for index in 0..items.len() {
        append_row(&items, index, &mut rows, &HashMap::new(), &HashSet::new());
    }
    assert!(matches!(
        rows.as_slice(),
        [
            ConversationRow::Activity {
                first: 0,
                end: 1,
                expanded: true,
                ..
            },
            ConversationRow::ActivityItem(0),
            ConversationRow::Message(1),
            ConversationRow::Activity {
                first: 2,
                end: 3,
                expanded: true,
                ..
            },
            ConversationRow::ActivityItem(2),
        ]
    ));
}

#[test]
fn group_crossing_a_page_boundary_keeps_its_key_and_virtual_children() {
    let result = |seq| {
        item(
            seq,
            20,
            Message {
                role: Role::Tool,
                metadata: MessageMetadata::default(),
                content: vec![Content::ToolResult {
                    call_id: format!("orphan-{seq}"),
                    result: serde_json::Value::Null,
                }],
            },
        )
    };
    let call = item(
        10,
        20,
        Message {
            role: Role::Assistant,
            metadata: MessageMetadata::default(),
            content: vec![Content::ToolCall(ToolCall {
                id: "call".into(),
                name: "fixture".into(),
                arguments: "{}".into(),
            })],
        },
    );
    let items = [call, result(11), result(12)];
    let saved = HashMap::from([(11, (11, true)), (12, (11, true))]);
    let mut rows = Vec::new();
    for index in 0..items.len() {
        append_row(&items, index, &mut rows, &saved, &HashSet::new());
    }
    assert!(matches!(
        rows.as_slice(),
        [
            ConversationRow::Activity {
                first: 0,
                end: 3,
                id: 11,
                expanded: true
            },
            ConversationRow::ActivityItem(0),
            ConversationRow::ActivityItem(1),
            ConversationRow::ActivityItem(2),
        ]
    ));
}

#[test]
fn completed_turn_compacts_intermediate_work_and_expands_in_order() {
    let mut items = vec![
        item(1, 10, Message::text(Role::User, "Implement it")),
        item(2, 10, Message::text(Role::Assistant, "Checking files...")),
        item(
            3,
            10,
            Message {
                role: Role::Assistant,
                metadata: MessageMetadata::default(),
                content: vec![Content::ToolCall(ToolCall {
                    id: "call-1".into(),
                    name: "read_file".into(),
                    arguments: "{}".into(),
                })],
            },
        ),
        item(4, 10, Message::text(Role::Assistant, "Done.")),
    ];
    for it in &mut items {
        it.run_id = Some(42);
    }
    let runs = BTreeMap::from([(
        42,
        RunCompletion {
            active_ms: 458_000,
            final_event_id: Some(4),
            has_intermediate: true,
        },
    )]);

    let collapsed = build_conversation_rows(
        &items,
        &runs,
        &BTreeMap::new(),
        (&[], &[], &[]),
        &BTreeSet::new(),
        &HashMap::new(),
    );
    assert!(matches!(
        collapsed.as_slice(),
        [
            ConversationRow::Message(0),
            ConversationRow::TurnSummary {
                run_id: 42,
                first: 1,
                end: 3,
                duration_ms: 458_000,
                expanded: false,
                ..
            },
            ConversationRow::Message(3),
        ]
    ));

    let expanded = build_conversation_rows(
        &items,
        &runs,
        &BTreeMap::new(),
        (&[], &[], &[]),
        &BTreeSet::from([42]),
        &HashMap::new(),
    );
    assert!(matches!(
        expanded.as_slice(),
        [
            ConversationRow::Message(0),
            ConversationRow::TurnSummary {
                run_id: 42,
                expanded: true,
                ..
            },
            ConversationRow::Message(1),
            ConversationRow::Activity {
                first: 2,
                end: 3,
                expanded: true,
                ..
            },
            ConversationRow::ActivityItem(2),
            ConversationRow::Message(3),
        ]
    ));
}

#[test]
fn consecutive_editing_turns_keep_inline_checkpoint_cards_and_skip_readonly_turns() {
    use optimal_core::presentation::diff::{RunEditFile, RunEditSummary, RunFileStatus};

    let mut items = vec![
        item(1, 1, Message::text(Role::User, "Turn 1 edit")),
        item(2, 1, Message::text(Role::Assistant, "Edited main.rs")),
        item(3, 2, Message::text(Role::User, "Turn 2 read-only")),
        item(4, 2, Message::text(Role::Assistant, "Explained code.")),
        item(5, 3, Message::text(Role::User, "Turn 3 edit")),
        item(6, 3, Message::text(Role::Assistant, "Created memory.rs")),
    ];
    items[0].run_id = Some(1);
    items[1].run_id = Some(1);
    items[2].run_id = Some(2);
    items[3].run_id = Some(2);
    items[4].run_id = Some(3);
    items[5].run_id = Some(3);

    let dummy_file = |path: &str| RunEditFile {
        path: path.into(),
        old_path: None,
        added: 1,
        removed: 0,
        status: RunFileStatus::Modified,
        pre_sha256: None,
        post_sha256: None,
        binary: false,
        snapshot_omitted: false,
    };
    let summaries = BTreeMap::from([
        (
            1,
            RunEditSummary {
                run_id: 1,
                files: vec![dummy_file("main.rs")],
                total_added: 1,
                total_removed: 0,
                diff_artifact: "sha256:1".into(),
                undone: false,
                status: Some("completed".into()),
                workspace: None,
            },
        ),
        (
            3,
            RunEditSummary {
                run_id: 3,
                files: vec![dummy_file("memory.rs")],
                total_added: 1,
                total_removed: 0,
                diff_artifact: "sha256:3".into(),
                undone: false,
                status: Some("completed".into()),
                workspace: None,
            },
        ),
    ]);

    let rows = build_conversation_rows(
        &items,
        &BTreeMap::new(),
        &summaries,
        (&[], &[], &[]),
        &BTreeSet::new(),
        &HashMap::new(),
    );
    assert!(matches!(
        rows.as_slice(),
        [
            ConversationRow::Message(0),
            ConversationRow::Message(1),
            ConversationRow::CheckpointSummary { run_id: 1, .. },
            ConversationRow::Message(2),
            ConversationRow::Message(3),
            ConversationRow::Message(4),
            ConversationRow::Message(5),
            ConversationRow::CheckpointSummary { run_id: 3, .. },
        ]
    ));
}

#[test]
fn plans_and_task_lists_interleave_chronologically_and_hide_internal_tool_clutter() {
    use optimal_core::planning::{ImplementationPlan, PlanStatus, TaskItem, TaskList, TaskStatus};

    let internal_call = |seq: i64, run_id: i64, id: &str, name: &str| {
        let mut msg = item(
            seq,
            64,
            Message {
                role: Role::Assistant,
                metadata: MessageMetadata::default(),
                content: vec![Content::ToolCall(ToolCall {
                    id: id.into(),
                    name: name.into(),
                    arguments: "{}".into(),
                })],
            },
        );
        msg.run_id = Some(run_id);
        msg
    };
    let internal_result = |seq: i64, run_id: i64, id: &str| {
        let mut msg = item(
            seq,
            64,
            Message {
                role: Role::Tool,
                metadata: MessageMetadata::default(),
                content: vec![Content::ToolResult {
                    call_id: id.into(),
                    result: serde_json::json!({"ok": true}),
                }],
            },
        );
        msg.run_id = Some(run_id);
        msg
    };
    let mut hidden_exec_prompt = item(
        8,
        2,
        Message {
            role: Role::User,
            metadata: MessageMetadata {
                hidden: true,
                ..Default::default()
            },
            content: vec![Content::Text {
                text: "Hidden execute prompt".into(),
            }],
        },
    );
    hidden_exec_prompt.run_id = Some(2);

    let mut items = vec![
        item(1, 16, Message::text(Role::User, "/plan checkpoint")),
        internal_call(2, 1, "r1", "read_file"),
        internal_result(3, 1, "r1"),
        internal_call(4, 1, "c1", "manage_tasks"),
        internal_result(5, 1, "c1"),
        internal_call(6, 1, "c2", "submit_plan"),
        internal_result(7, 1, "c2"),
        item(8, 16, Message::text(Role::Assistant, "Plan submitted.")),
        hidden_exec_prompt,
        internal_call(10, 2, "c3", "manage_tasks"),
        internal_result(11, 2, "c3"),
        item(12, 16, Message::text(Role::Assistant, "All done.")),
    ];
    items[0].run_id = Some(1);
    items[7].run_id = Some(1);
    items[8].sequence = 9;
    items[11].run_id = Some(2);

    let plans = vec![ImplementationPlan {
        id: "plan-1".into(),
        run_id: 1,
        created_sequence: 7,
        last_sequence: 9,
        title: "Per Turn Checkpoints".into(),
        content: "# Plan".into(),
        content_artifact: None,
        status: PlanStatus::ProceededWith,
        feedback: None,
        created_at_ms: 100,
        updated_at_ms: 200,
    }];
    let lists = vec![
        TaskList {
            id: "list-1".into(),
            run_id: 1,
            created_sequence: 5,
            last_sequence: 5,
            phase: Some("Investigation".into()),
            created_at_ms: 100,
            updated_at_ms: 150,
            tasks: vec![TaskItem {
                id: "task-1".into(),
                description: "Audit workspace".into(),
                status: TaskStatus::Completed,
                failure_reason: None,
                position: 0,
                created_at_ms: 100,
                updated_at_ms: 150,
            }],
        },
        TaskList {
            id: "list-2".into(),
            run_id: 2,
            created_sequence: 11,
            last_sequence: 11,
            phase: Some("Execution".into()),
            created_at_ms: 300,
            updated_at_ms: 350,
            tasks: vec![TaskItem {
                id: "task-2".into(),
                description: "Implement rollback".into(),
                status: TaskStatus::InProgress,
                failure_reason: None,
                position: 0,
                created_at_ms: 300,
                updated_at_ms: 350,
            }],
        },
    ];

    let rows = build_conversation_rows(
        &items,
        &BTreeMap::new(),
        &BTreeMap::new(),
        (&plans, &lists, &[]),
        &BTreeSet::new(),
        &HashMap::new(),
    );
    assert!(matches!(
        rows.as_slice(),
        [
            ConversationRow::Message(0),
            ConversationRow::Activity {
                first: 1,
                end: 2,
                expanded: true,
                ..
            },
            ConversationRow::ActivityItem(1),
            ConversationRow::TaskListCard(0),
            ConversationRow::PlanCard(0),
            ConversationRow::Message(7),
            ConversationRow::TaskListCard(1),
            ConversationRow::Message(11),
        ]
    ));

    // Even when Turn 1 is collapsed under TurnSummary, PlanCard and TaskListCard remain visible outside it.
    let runs = BTreeMap::from([(
        1,
        RunCompletion {
            active_ms: 12_000,
            final_event_id: Some(8),
            has_intermediate: true,
        },
    )]);
    let collapsed = build_conversation_rows(
        &items,
        &runs,
        &BTreeMap::new(),
        (&plans, &lists, &[]),
        &BTreeSet::new(),
        &HashMap::new(),
    );
    assert!(collapsed.iter().any(|r| matches!(
        r,
        ConversationRow::TurnSummary {
            run_id: 1,
            expanded: false,
            ..
        }
    )));
    assert!(
        collapsed
            .iter()
            .any(|r| matches!(r, ConversationRow::TaskListCard(0)))
    );
    assert!(
        collapsed
            .iter()
            .any(|r| matches!(r, ConversationRow::PlanCard(0)))
    );
}

#[test]
fn transcript_deduplicates_duplicate_or_stale_task_and_plan_events() {
    use optimal_core::planning::{ImplementationPlan, PlanStatus, TaskItem, TaskList, TaskStatus};

    let mut transcript = optimal_runtime::protocol::desktop::Transcript::default();
    let list_v2 = TaskList {
        id: "list-1".into(),
        run_id: 1,
        created_sequence: 3,
        last_sequence: 5,
        phase: None,
        created_at_ms: 100,
        updated_at_ms: 200,
        tasks: vec![TaskItem {
            id: "task-1".into(),
            description: "Newer".into(),
            status: TaskStatus::Completed,
            failure_reason: None,
            position: 0,
            created_at_ms: 100,
            updated_at_ms: 200,
        }],
    };
    let list_stale = TaskList {
        last_sequence: 4,
        tasks: vec![TaskItem {
            description: "Stale".into(),
            status: TaskStatus::InProgress,
            ..list_v2.tasks[0].clone()
        }],
        ..list_v2.clone()
    };

    assert!(!transcript.upsert_task_list(list_v2));
    assert!(!transcript.upsert_task_list(list_stale));
    assert_eq!(transcript.task_lists.len(), 1);
    assert_eq!(transcript.task_lists[0].tasks[0].description, "Newer");

    let plan_v2 = ImplementationPlan {
        id: "plan-1".into(),
        run_id: 1,
        created_sequence: 6,
        last_sequence: 8,
        title: "Plan".into(),
        content: "# Body".into(),
        content_artifact: None,
        status: PlanStatus::ProceededWith,
        feedback: None,
        created_at_ms: 100,
        updated_at_ms: 300,
    };
    let plan_stale = ImplementationPlan {
        last_sequence: 6,
        status: PlanStatus::AwaitingApproval,
        content: String::new(),
        ..plan_v2.clone()
    };
    assert!(!transcript.upsert_plan(plan_v2));
    assert!(!transcript.upsert_plan(plan_stale));
    assert_eq!(transcript.plans.len(), 1);
    assert_eq!(transcript.plans[0].status, PlanStatus::ProceededWith);
    assert_eq!(transcript.plans[0].content, "# Body");
}

#[test]
fn archive_heavy_details_shrinks_offscreen_tool_payloads_without_trimming_items() {
    let large = "output-line\n".repeat(4_000);
    let mut items: Vec<_> = (1..=10)
        .map(|seq| {
            let message = Message {
                role: Role::Tool,
                metadata: MessageMetadata::default(),
                content: vec![Content::ToolResult {
                    call_id: format!("call-{seq}"),
                    result: serde_json::json!({
                        "status": "success",
                        "result": { "stdout": large.clone() }
                    }),
                }],
            };
            let encoded_len = serde_json::to_vec(&message).unwrap().len() + 96;
            item(seq, encoded_len, message)
        })
        .collect();
    let mut bytes: usize = items.iter().map(|i| i.bytes).sum();
    let original_bytes = bytes;
    let viewport = Viewport {
        anchor: None,
        visible: Some((9, 10)),
        following: true,
    };
    archive_heavy_details(&mut items, &mut bytes, viewport, original_bytes / 4);
    assert_eq!(items.len(), 10);
    assert!(bytes <= original_bytes / 4);
    for offscreen in &items[..8] {
        let Content::ToolResult { result, .. } = &offscreen.message.content[0] else {
            panic!("expected tool result")
        };
        assert_eq!(result["details_archived"], true);
    }
    for visible in &items[8..] {
        let Content::ToolResult { result, .. } = &visible.message.content[0] else {
            panic!("expected tool result")
        };
        assert!(result["details_archived"].is_null());
    }
}

#[test]
fn tool_call_and_result_pairing_deduplicates_reads_commands_and_edits() {
    let items = vec![
        item(
            1,
            32,
            Message {
                role: Role::Assistant,
                metadata: MessageMetadata::default(),
                content: vec![Content::ToolCall(ToolCall {
                    id: "r1".into(),
                    name: "read_file".into(),
                    arguments: r#"{"path":"src/view.rs"}"#.into(),
                })],
            },
        ),
        item(
            2,
            32,
            Message {
                role: Role::Tool,
                metadata: MessageMetadata::default(),
                content: vec![Content::ToolResult {
                    call_id: "r1".into(),
                    result: serde_json::json!({
                        "status": "success",
                        "result": { "path": "src/view.rs", "lines": [{"number": 10, "text": "x"}] }
                    }),
                }],
            },
        ),
        item(
            3,
            32,
            Message {
                role: Role::Assistant,
                metadata: MessageMetadata::default(),
                content: vec![Content::ToolCall(ToolCall {
                    id: "e1".into(),
                    name: "edit_file".into(),
                    arguments: r#"{"path":"src/view.rs"}"#.into(),
                })],
            },
        ),
        item(
            4,
            32,
            Message {
                role: Role::Tool,
                metadata: MessageMetadata::default(),
                content: vec![Content::ToolResult {
                    call_id: "e1".into(),
                    result: serde_json::json!({
                        "status": "applied",
                        "result": {
                            "path": "src/view.rs",
                            "diff": "--- a/src/view.rs\n+++ b/src/view.rs\n@@ -1 +1 @@\n-a\n+b\n"
                        }
                    }),
                }],
            },
        ),
    ];

    let rows = build_conversation_rows(
        &items,
        &BTreeMap::new(),
        &BTreeMap::new(),
        (&[], &[], &[]),
        &BTreeSet::new(),
        &HashMap::new(),
    );
    assert!(matches!(
        rows.as_slice(),
        [
            ConversationRow::Activity {
                first: 0,
                end: 1,
                expanded: true,
                ..
            },
            ConversationRow::ActivityItem(0),
            ConversationRow::Message(3),
        ]
    ));
    let (paired_item, paired_val) = paired_tool_entry(&items, "r1").unwrap();
    assert_eq!(paired_item.sequence, 2);
    assert_eq!(paired_val["status"], "success");
    assert!(diff_result_call_ids(&items).contains("e1"));
}
