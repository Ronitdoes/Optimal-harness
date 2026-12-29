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
                expanded: false,
                ..
            },
        ]
    ));
    assert_eq!(rows.len(), 2);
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
                expanded: false,
                ..
            },
            ConversationRow::Message(1),
            ConversationRow::Activity {
                first: 2,
                end: 3,
                expanded: false,
                ..
            },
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
                duration_ms: Some(458_000),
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
            ConversationRow::TurnSummary {
                run_id: 1,
                duration_ms: None,
                expanded: false,
                ..
            },
            ConversationRow::TaskListCard(0),
            ConversationRow::PlanCard(0),
            ConversationRow::TaskListCard(1),
            ConversationRow::Message(11),
        ]
    ));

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
                expanded: false,
                ..
            },
            ConversationRow::Message(3),
        ]
    ));
    let (paired_item, paired_val) = paired_tool_entry(&items, "r1").unwrap();
    assert_eq!(paired_item.sequence, 2);
    assert_eq!(paired_val["status"], "success");
    assert!(diff_result_call_ids(&items).contains("e1"));
}

#[test]
fn active_run_collapses_non_card_activity_and_preserves_expansion_on_completion() {
    use optimal_core::planning::{ImplementationPlan, PlanStatus, TaskItem, TaskList, TaskStatus};
    use optimal_core::questions::{Answers, QuestionCard, QuestionForm, QuestionStatus};

    let mut items = vec![
        item(1, 10, Message::text(Role::User, "Fix it")),
        item(
            2,
            10,
            Message {
                role: Role::Assistant,
                metadata: MessageMetadata::default(),
                content: vec![Content::Reasoning {
                    text: "Checking code".into(),
                }],
            },
        ),
        item(
            4,
            10,
            Message {
                role: Role::Assistant,
                metadata: MessageMetadata::default(),
                content: vec![Content::ToolCall(ToolCall {
                    id: "r1".into(),
                    name: "read_file".into(),
                    arguments: r#"{"path":"src/lib.rs"}"#.into(),
                })],
            },
        ),
        item(
            5,
            10,
            Message {
                role: Role::Tool,
                metadata: MessageMetadata::default(),
                content: vec![Content::ToolResult {
                    call_id: "r1".into(),
                    result: serde_json::json!({"status": "success"}),
                }],
            },
        ),
        item(
            6,
            10,
            Message {
                role: Role::Tool,
                metadata: MessageMetadata::default(),
                content: vec![Content::ToolResult {
                    call_id: "e1".into(),
                    result: serde_json::json!({
                        "status": "applied",
                        "result": {
                            "path": "src/lib.rs",
                            "diff": "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-old\n+new\n"
                        }
                    }),
                }],
            },
        ),
        item(9, 10, Message::text(Role::Assistant, "All fixed.")),
    ];
    for entry in &mut items {
        entry.run_id = Some(99);
    }

    let tasks = vec![TaskList {
        id: "tl-99".into(),
        run_id: 99,
        created_sequence: 3,
        last_sequence: 3,
        phase: None,
        created_at_ms: 100,
        updated_at_ms: 100,
        tasks: vec![TaskItem {
            id: "t1".into(),
            description: "Inspect and fix".into(),
            status: TaskStatus::InProgress,
            failure_reason: None,
            position: 0,
            created_at_ms: 100,
            updated_at_ms: 100,
        }],
    }];
    let plans = vec![ImplementationPlan {
        id: "p-99".into(),
        run_id: 99,
        created_sequence: 7,
        last_sequence: 7,
        title: "Plan".into(),
        content: "# Plan".into(),
        content_artifact: None,
        status: PlanStatus::AwaitingApproval,
        feedback: None,
        created_at_ms: 100,
        updated_at_ms: 100,
    }];
    let questions = vec![QuestionCard {
        id: 55,
        run_id: 99,
        tool_call_id: "ask-99".into(),
        created_sequence: 8,
        created_at_ms: 100,
        completed_at_ms: None,
        status: QuestionStatus::Pending,
        form: QuestionForm {
            questions: Vec::new(),
        },
        answers: Answers::new(),
    }];

    let collapsed = build_conversation_rows(
        &items,
        &BTreeMap::new(),
        &BTreeMap::new(),
        (&plans, &tasks, &questions),
        &BTreeSet::new(),
        &HashMap::new(),
    );
    assert!(matches!(
        collapsed.as_slice(),
        [
            ConversationRow::Message(0),
            ConversationRow::TurnSummary {
                run_id: 99,
                duration_ms: None,
                expanded: false,
                ..
            },
            ConversationRow::TaskListCard(0),
            ConversationRow::PlanCard(0),
            ConversationRow::QuestionCard {
                id: 55,
                sequence: 8
            },
        ]
    ));

    let expanded_set = BTreeSet::from([99]);
    let expanded = build_conversation_rows(
        &items,
        &BTreeMap::new(),
        &BTreeMap::new(),
        (&plans, &tasks, &questions),
        &expanded_set,
        &HashMap::new(),
    );
    assert!(expanded.iter().any(|row| matches!(
        row,
        ConversationRow::TurnSummary {
            run_id: 99,
            duration_ms: None,
            expanded: true,
            ..
        }
    )));
    assert!(
        expanded
            .iter()
            .any(|row| matches!(row, ConversationRow::ActivityItem(2)))
    );
    assert!(
        !expanded
            .iter()
            .any(|row| matches!(row, ConversationRow::Activity { .. }))
    );
    assert!(
        expanded
            .iter()
            .any(|row| matches!(row, ConversationRow::Message(4)))
    );

    let runs = BTreeMap::from([(
        99,
        RunCompletion {
            active_ms: 5_000,
            final_event_id: Some(9),
            has_intermediate: true,
        },
    )]);
    let completed = build_conversation_rows(
        &items,
        &runs,
        &BTreeMap::new(),
        (&plans, &tasks, &questions),
        &expanded_set,
        &HashMap::new(),
    );
    assert!(completed.iter().any(|row| matches!(
        row,
        ConversationRow::TurnSummary {
            run_id: 99,
            duration_ms: Some(5_000),
            expanded: true,
            ..
        }
    )));
    assert!(
        completed
            .iter()
            .any(|row| matches!(row, ConversationRow::Message(5)))
    );
}

#[test]
fn non_completed_run_keeps_final_stop_answer_outside_collapsed_turn() {
    use optimal_core::model::FinishReason;

    let mut stop_msg = Message::text(Role::Assistant, "Full final report.");
    stop_msg.metadata.finish_reason = Some(FinishReason::Stop);
    stop_msg.content.push(Content::Reasoning {
        text: "Final synthesis".into(),
    });

    let mut items = vec![
        item(1, 10, Message::text(Role::User, "recheck now")),
        item(
            2,
            10,
            Message {
                role: Role::Assistant,
                metadata: MessageMetadata::default(),
                content: vec![Content::ToolCall(ToolCall {
                    id: "r1".into(),
                    name: "read_file".into(),
                    arguments: r#"{"path":"a.txt"}"#.into(),
                })],
            },
        ),
        item(
            3,
            10,
            Message {
                role: Role::Tool,
                metadata: MessageMetadata::default(),
                content: vec![Content::ToolResult {
                    call_id: "r1".into(),
                    result: serde_json::json!({"status": "success"}),
                }],
            },
        ),
        item(4, 10, stop_msg.clone()),
        item(
            5,
            10,
            Message {
                role: Role::Assistant,
                metadata: MessageMetadata::default(),
                content: vec![Content::ToolCall(ToolCall {
                    id: "t1".into(),
                    name: MANAGE_TASKS_TOOL.into(),
                    arguments: r#"{"action":"update"}"#.into(),
                })],
            },
        ),
        item(
            6,
            10,
            Message {
                role: Role::Tool,
                metadata: MessageMetadata::default(),
                content: vec![Content::ToolResult {
                    call_id: "t1".into(),
                    result: serde_json::json!({"status": "success"}),
                }],
            },
        ),
    ];
    for entry in &mut items {
        entry.run_id = Some(351);
    }

    let collapsed = build_conversation_rows(
        &items,
        &BTreeMap::new(),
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
                run_id: 351,
                first: 1,
                end: 3,
                duration_ms: None,
                final_event_id: Some(4),
                expanded: false,
            },
            ConversationRow::Message(3),
        ]
    ));

    let mut with_more_work = items;
    with_more_work.push(TranscriptItem {
        id: 7,
        event_id: 7,
        sequence: 7,
        run_id: Some(351),
        bytes: 10,
        message: Message {
            role: Role::Assistant,
            metadata: MessageMetadata::default(),
            content: vec![Content::ToolCall(ToolCall {
                id: "r2".into(),
                name: "read_file".into(),
                arguments: r#"{"path":"b.txt"}"#.into(),
            })],
        },
    });
    let collapsed_more = build_conversation_rows(
        &with_more_work,
        &BTreeMap::new(),
        &BTreeMap::new(),
        (&[], &[], &[]),
        &BTreeSet::new(),
        &HashMap::new(),
    );
    assert!(matches!(
        collapsed_more.as_slice(),
        [
            ConversationRow::Message(0),
            ConversationRow::TurnSummary {
                run_id: 351,
                first: 1,
                end: 7,
                duration_ms: None,
                final_event_id: None,
                expanded: false,
            },
        ]
    ));
}

#[test]
fn count_activity_counts_thoughts_on_messages_with_narration_text() {
    let items = [
        TranscriptItem {
            run_id: Some(50),
            ..item(
                1,
                10,
                Message {
                    role: Role::Assistant,
                    metadata: MessageMetadata::default(),
                    content: vec![
                        Content::Reasoning {
                            text: "Plan survey".into(),
                        },
                        Content::Text {
                            text: "Surveying repo state.".into(),
                        },
                        Content::ToolCall(ToolCall {
                            id: "c1".into(),
                            name: "execute_command".into(),
                            arguments: "{}".into(),
                        }),
                    ],
                },
            )
        },
        TranscriptItem {
            run_id: Some(50),
            ..item(
                2,
                10,
                Message {
                    role: Role::Assistant,
                    metadata: MessageMetadata::default(),
                    content: vec![
                        Content::Reasoning {
                            text: "Check config".into(),
                        },
                        Content::Text {
                            text: "Inspecting CI config.".into(),
                        },
                        Content::ToolCall(ToolCall {
                            id: "c2".into(),
                            name: "read_file".into(),
                            arguments: "{}".into(),
                        }),
                    ],
                },
            )
        },
    ];
    let (thoughts, tools) = crate::rendering::transcript::count_activity(&items);
    assert_eq!((thoughts, tools), (2, 2));
    assert_eq!(
        crate::rendering::transcript::activity_summary(thoughts, tools),
        "2 thoughts, 2 tool calls"
    );
}

#[test]
fn live_preview_text_hides_behind_collapsed_working_when_work_context_exists() {
    use crate::rendering::transcript::should_hide_live_preview_text;

    assert!(!should_hide_live_preview_text(
        true, true, false, false, false, false
    ));
    assert!(should_hide_live_preview_text(
        true, true, true, false, false, false
    ));
    assert!(should_hide_live_preview_text(
        true, true, false, true, false, false
    ));
    assert!(should_hide_live_preview_text(
        true, true, false, false, true, false
    ));
    assert!(should_hide_live_preview_text(
        true, true, false, false, false, true
    ));
    assert!(!should_hide_live_preview_text(
        false, true, true, true, true, true
    ));
    assert!(!should_hide_live_preview_text(
        true, false, true, true, true, true
    ));
}

#[test]
fn live_toggle_stays_visible_when_expanded_without_turn_summary() {
    use crate::rendering::transcript::should_show_live_toggle;

    assert!(should_show_live_toggle(
        true, false, true, false, false, false
    ));
    assert!(should_show_live_toggle(
        true, false, false, true, false, false
    ));
    assert!(should_show_live_toggle(
        true, false, false, false, true, true
    ));
    assert!(!should_show_live_toggle(
        true, false, false, false, true, false
    ));
    assert!(!should_show_live_toggle(
        true, false, false, false, false, true
    ));
    assert!(!should_show_live_toggle(true, true, true, true, true, true));
    assert!(!should_show_live_toggle(
        false, false, true, true, true, true
    ));
}

#[test]
fn formats_assistant_response_meta_for_hover_footer() {
    use crate::rendering::transcript::format_response_meta;

    assert_eq!(
        format_response_meta(Some("Hy4.1 flash Free"), Some(75_000), Some(10_852)),
        Some("Hy4.1 flash Free · 1m 15s · 144.7 tok/s".to_owned())
    );
    assert_eq!(
        format_response_meta(Some("DeepSeek V4.1 Flash"), None, Some(200)),
        Some("DeepSeek V4.1 Flash".to_owned())
    );
    assert_eq!(
        format_response_meta(Some("Model"), Some(0), Some(0)),
        Some("Model · <1s".to_owned())
    );
    assert_eq!(format_response_meta(None, None, None), None);
}

#[test]
fn completed_intermediate_only_run_stays_folded_inside_turn_summary() {
    let mut items = vec![
        item(1, 10, Message::text(Role::User, "Run checks")),
        item(2, 10, Message::text(Role::Assistant, "Checking status...")),
        item(
            3,
            10,
            Message {
                role: Role::Assistant,
                metadata: MessageMetadata::default(),
                content: vec![Content::ToolCall(ToolCall {
                    id: "c1".into(),
                    name: "execute_command".into(),
                    arguments: "{}".into(),
                })],
            },
        ),
    ];
    for entry in &mut items {
        entry.run_id = Some(77);
    }
    let runs = BTreeMap::from([(
        77,
        RunCompletion {
            active_ms: 12_000,
            final_event_id: None,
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
                run_id: 77,
                first: 1,
                end: 3,
                duration_ms: Some(12_000),
                final_event_id: None,
                expanded: false,
            },
        ]
    ));

    let expanded = build_conversation_rows(
        &items,
        &runs,
        &BTreeMap::new(),
        (&[], &[], &[]),
        &BTreeSet::from([77]),
        &HashMap::new(),
    );
    assert!(matches!(
        expanded.as_slice(),
        [
            ConversationRow::Message(0),
            ConversationRow::TurnSummary {
                run_id: 77,
                expanded: true,
                ..
            },
            ConversationRow::Message(1),
            ConversationRow::ActivityItem(2),
        ]
    ));
}

#[test]
fn subagent_launch_calls_promote_outside_collapsed_turn_summary() {
    let mut items = vec![
        item(1, 16, Message::text(Role::User, "Audit the repo")),
        item(
            2,
            32,
            Message {
                role: Role::Assistant,
                metadata: MessageMetadata::default(),
                content: vec![
                    Content::Text {
                        text: "Launching audits.".into(),
                    },
                    Content::ToolCall(ToolCall {
                        id: "sub-1".into(),
                        name: "subagent".into(),
                        arguments:
                            r#"{"action":"message","agent":"core-audit","message":"Audit core"}"#
                                .into(),
                    }),
                    Content::ToolCall(ToolCall {
                        id: "sub-status".into(),
                        name: "subagent".into(),
                        arguments: r#"{"action":"status"}"#.into(),
                    }),
                    Content::ToolCall(ToolCall {
                        id: "sub-parent".into(),
                        name: "subagent".into(),
                        arguments: r#"{"action":"message","agent":"parent","message":"done"}"#
                            .into(),
                    }),
                ],
            },
        ),
        item(
            3,
            32,
            Message {
                role: Role::Tool,
                metadata: MessageMetadata::default(),
                content: vec![
                    Content::ToolResult {
                        call_id: "sub-1".into(),
                        result: serde_json::json!({"ok":true,"agent":"core-audit","state":"started"}),
                    },
                    Content::ToolResult {
                        call_id: "sub-status".into(),
                        result: serde_json::json!({"ok":true,"agents":[]}),
                    },
                    Content::ToolResult {
                        call_id: "sub-parent".into(),
                        result: serde_json::json!({"ok":true,"agent":"parent","state":"sent"}),
                    },
                ],
            },
        ),
        item(4, 16, Message::text(Role::Assistant, "All done.")),
    ];
    for entry in &mut items {
        entry.run_id = Some(99);
    }
    items[3].message.metadata.finish_reason = Some(optimal_core::model::FinishReason::Stop);

    let mut runs = BTreeMap::new();
    runs.insert(
        99,
        RunCompletion {
            active_ms: 5_000,
            final_event_id: Some(4),
            has_intermediate: true,
        },
    );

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
            ConversationRow::Subagent { item: 1, call: 1 },
            ConversationRow::TurnSummary {
                run_id: 99,
                expanded: false,
                ..
            },
            ConversationRow::Message(3),
        ]
    ));
    let (_, tool_count) = crate::rendering::transcript::count_activity(&items[1..3]);
    assert_eq!(tool_count, 2);
}

#[test]
fn turn_with_only_subagent_launch_omits_empty_turn_summary() {
    let mut items = vec![
        item(1, 16, Message::text(Role::User, "Delegate")),
        item(
            2,
            32,
            Message {
                role: Role::Assistant,
                metadata: MessageMetadata::default(),
                content: vec![Content::ToolCall(ToolCall {
                    id: "sub-1".into(),
                    name: "subagent".into(),
                    arguments:
                        r#"{"action":"message","agent":"core-audit","message":"Audit core"}"#.into(),
                })],
            },
        ),
        item(
            3,
            32,
            Message {
                role: Role::Tool,
                metadata: MessageMetadata::default(),
                content: vec![Content::ToolResult {
                    call_id: "sub-1".into(),
                    result: serde_json::json!({"ok":true,"agent":"core-audit","state":"started"}),
                }],
            },
        ),
        item(4, 16, Message::text(Role::Assistant, "Delegated.")),
    ];
    for entry in &mut items {
        entry.run_id = Some(100);
    }
    items[3].message.metadata.finish_reason = Some(optimal_core::model::FinishReason::Stop);

    let mut runs = BTreeMap::new();
    runs.insert(
        100,
        RunCompletion {
            active_ms: 1_000,
            final_event_id: Some(4),
            has_intermediate: true,
        },
    );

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
            ConversationRow::Subagent { item: 1, call: 0 },
            ConversationRow::Message(3),
        ]
    ));
}

#[test]
fn duplicate_subagent_launches_deduplicate_within_a_run_only() {
    let make_call = |id: &str, agent: &str| {
        Content::ToolCall(ToolCall {
            id: id.into(),
            name: "subagent".into(),
            arguments: format!(
                r#"{{"action":"message","agent":"{agent}","message":"Audit {agent}"}}"#
            ),
        })
    };
    let make_result = |id: &str, agent: &str| Content::ToolResult {
        call_id: id.into(),
        result: serde_json::json!({"ok":true,"agent":agent,"state":"started"}),
    };
    let mut items = vec![
        item(1, 16, Message::text(Role::User, "Run 1")),
        item(
            2,
            32,
            Message {
                role: Role::Assistant,
                metadata: MessageMetadata::default(),
                content: vec![
                    make_call("c1", "core-audit"),
                    make_call("c2", "desktop-audit"),
                ],
            },
        ),
        item(
            3,
            32,
            Message {
                role: Role::Tool,
                metadata: MessageMetadata::default(),
                content: vec![
                    make_result("c1", "core-audit"),
                    make_result("c2", "desktop-audit"),
                ],
            },
        ),
        item(
            4,
            32,
            Message {
                role: Role::Assistant,
                metadata: MessageMetadata::default(),
                content: vec![
                    make_call("c3", "core-audit"),
                    make_call("c4", "desktop-audit"),
                ],
            },
        ),
        item(
            5,
            32,
            Message {
                role: Role::Tool,
                metadata: MessageMetadata::default(),
                content: vec![
                    make_result("c3", "core-audit"),
                    make_result("c4", "desktop-audit"),
                ],
            },
        ),
        item(6, 16, Message::text(Role::User, "Run 2")),
        item(
            7,
            32,
            Message {
                role: Role::Assistant,
                metadata: MessageMetadata::default(),
                content: vec![make_call("c5", "core-audit")],
            },
        ),
        item(
            8,
            32,
            Message {
                role: Role::Tool,
                metadata: MessageMetadata::default(),
                content: vec![make_result("c5", "core-audit")],
            },
        ),
    ];
    for entry in &mut items[..5] {
        entry.run_id = Some(1);
    }
    for entry in &mut items[5..] {
        entry.run_id = Some(2);
    }
    let rows = build_conversation_rows(
        &items,
        &BTreeMap::new(),
        &BTreeMap::new(),
        (&[], &[], &[]),
        &BTreeSet::from([1]),
        &HashMap::new(),
    );
    let subagent_rows: Vec<_> = rows
        .iter()
        .filter_map(|row| match *row {
            ConversationRow::Subagent { item, call } => Some((item, call)),
            _ => None,
        })
        .collect();
    assert_eq!(subagent_rows, vec![(1, 0), (1, 1), (6, 0)]);
}
