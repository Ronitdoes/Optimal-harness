use super::*;

#[tokio::test]
async fn validates_every_call_before_authorizing_any() {
    for (id, args, expected, attempts) in [
        ("first", ARGS, "duplicate tool call id", 1),
        (
            "second",
            r#"{"text":3}"#,
            "field `text` must be a JSON string",
            2,
        ),
        (
            "second",
            r#"{"text":"a","text":"b"}"#,
            "duplicate key `text`",
            3,
        ),
        (
            "second",
            r#"{"text":"a","extra":false}"#,
            "unknown field `extra`",
            2,
        ),
        (
            "second",
            r#"{"text":"a","bad\nfield":false}"#,
            "unknown field `<invalid name>`",
            2,
        ),
        ("second", "{}", "required field `text` is missing", 2),
        ("second", "{", "line 1 column 1", 3),
    ] {
        let provider = Provider::new(
            (0..attempts)
                .map(|_| Turn::calls(&[("first", ARGS), (id, args)]))
                .chain([Turn::stop("Unable to verify.")]),
        );
        let tools = Tools::new(Decision::Allow);
        let mut store = MemorySessionStore::default();
        let (_, mut queue) = RunQueue::new();
        let report = agent(&provider, &tools)
            .run(
                &mut store,
                &mut queue,
                Some("Echo".into()),
                &CancellationToken::new(),
                |_| {},
            )
            .await;
        assert_eq!(tools.approvals.load(Ordering::Relaxed), 0);
        assert!(tools.dispatches.lock().unwrap().is_empty());
        let requests = provider.requests.lock().unwrap();
        report.result.unwrap();
        assert_eq!(requests.len(), attempts + 1);
        for request in &requests[1..] {
            let feedback = serde_json::to_string(request).unwrap();
            assert!(
                feedback.contains("Call 2: Tool `echo` rejected:"),
                "{feedback}"
            );
            assert!(feedback.contains(expected), "{feedback}");
            assert!(!feedback.contains("bad\\nfield"));
        }
    }
}

#[tokio::test]
async fn repeated_unknown_tool_returns_feedback_without_dispatching() {
    let provider = Provider::new([
        Turn::calls_named("execute_command", &[("first", "{}")]),
        Turn::calls_named("execute_command", &[("again", "{}")]),
        Turn::stop("Unavailable."),
    ]);
    let tools = Tools::new(Decision::Allow);
    let mut store = MemorySessionStore::default();
    let (_, mut queue) = RunQueue::new();
    let report = agent(&provider, &tools)
        .run(
            &mut store,
            &mut queue,
            Some("Check this change.".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;

    report.result.unwrap();
    for request in &provider.requests.lock().unwrap()[1..] {
        assert!(
            serde_json::to_string(request)
                .unwrap()
                .contains("Tool `execute_command` rejected")
        );
    }
    assert_eq!(*provider.offered_tools.lock().unwrap(), [1, 1, 1]);
    assert!(tools.dispatches.lock().unwrap().is_empty());
    assert_eq!(tools.approvals.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn empty_tool_offer_on_recovery_reports_the_turn_not_the_tool() {
    let mut truncated = Turn::stop("Partial answer");
    truncated.finish = FinishReason::Length;
    let provider = Provider::new([
        truncated,
        Turn::calls(&[("recovery", ARGS)]),
        Turn::calls(&[("text-only", ARGS)]),
    ]);
    let tools = Tools::new(Decision::Allow);
    let mut store = MemorySessionStore::default();
    let (_, mut queue) = RunQueue::new();
    let report = agent(&provider, &tools)
        .run(
            &mut store,
            &mut queue,
            Some("Echo".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;

    assert_eq!(report.state, RunState::Completed);
    assert!(matches!(
        store.history().last().map(|message| message.content.as_slice()),
        Some([Content::Text { text }]) if text.starts_with("No tools were available for this turn.")
    ));
    assert_eq!(*provider.offered_tools.lock().unwrap(), [1, 0, 0]);
    assert!(tools.dispatches.lock().unwrap().is_empty());
}

#[tokio::test]
async fn corrects_an_invalid_batch_without_repeating_a_completed_write() {
    let provider = Provider::new([
        Turn::calls_named("write_file", &[("completed", r#"{"text":"first write"}"#)]),
        Turn::calls_named(
            "write_file",
            &[
                ("blocked-sibling", ARGS),
                (
                    "invalid",
                    r#"{"text":"private fixture value","extra":true}"#,
                ),
            ],
        ),
        Turn::calls_named("write_file", &[("corrected", ARGS)]),
        Turn::stop("done"),
    ]);
    let mut tools = Tools::new(Decision::Allow);
    tools.def[0].name = "write_file".into();
    tools.manual_decisions = Some(Mutex::default());
    let mut store = MemorySessionStore::default();
    let mut applied = Vec::new();
    let report = agent(&provider, &tools)
        .run(
            &mut store,
            &mut RunQueue::new().1,
            Some("Make two writes".into()),
            &CancellationToken::new(),
            |event| {
                if let RunEvent::ToolResult {
                    call_id, result, ..
                } = event
                {
                    assert_eq!(result["status"], "applied");
                    applied.push(call_id.to_owned());
                }
            },
        )
        .await;
    report.result.unwrap();
    assert_eq!(tools.approvals.load(Ordering::Relaxed), 2);
    assert_eq!(
        *tools.manual_decisions.unwrap().lock().unwrap(),
        ["completed", "corrected"]
    );
    assert_eq!(
        *tools.dispatches.lock().unwrap(),
        ["completed", "corrected"]
    );
    assert_eq!(applied, ["completed", "corrected"]);
    let requests = provider.requests.lock().unwrap();
    let correction = serde_json::to_string(&requests[2]).unwrap();
    assert!(correction.contains("Tool `write_file` rejected: unknown field `extra`"));
    assert!(correction.contains("first write"));
    assert!(correction.contains("New tool proposal"));
    assert!(correction.contains("blocked-sibling"));
    assert!(correction.contains("Earlier results remain valid"));
    assert!(!correction.contains("previous tool batch"));
    for history in [&requests[3][..], store.history()] {
        let history = serde_json::to_string(history).unwrap();
        assert!(!history.contains("unknown field") && !history.contains("private fixture value"));
        assert!(!history.contains("blocked-sibling"));
    }
    assert!(!correction.contains("private fixture value"));
    assert_eq!(*provider.offered_tools.lock().unwrap(), [1, 1, 1, 1]);
}

#[tokio::test]
async fn denied_call_is_recorded_without_dispatch() {
    let provider = Provider::new([Turn::calls(&[("first", ARGS)]), Turn::stop("Access denied")]);
    let tools = Tools::new(Decision::Deny);
    let mut store = MemorySessionStore::default();
    let (_, mut queue) = RunQueue::new();
    agent(&provider, &tools)
        .run(
            &mut store,
            &mut queue,
            Some("Echo".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await
        .result
        .unwrap();
    assert_eq!(tools.approvals.load(Ordering::Relaxed), 1);
    assert!(tools.dispatches.lock().unwrap().is_empty());
    assert_eq!(
        store.history()[2].content,
        [Content::ToolResult {
            call_id: "first".into(),
            result: json!({"status":"denied"})
        }],
    );
}

#[tokio::test]
async fn malformed_json_arguments_are_corrected_after_schema_errors() {
    let sentinel = "PRIVATE_PARSE_SENTINEL";
    let malformed = format!("{{\"path\":\"{sentinel}\"");
    let provider = Provider::new([
        Turn::calls_named(
            "read_file",
            &[(
                "schema-bad",
                &format!("{{\"path\":\"{sentinel}\",\"start_line\":1,\"extra\":true}}"),
            )],
        ),
        Turn::calls_named("read_file", &[("parse-bad", &malformed)]),
        Turn::calls_named(
            "read_file",
            &[("valid", r#"{"path":"README.md","start_line":1}"#)],
        ),
        Turn::stop("Read complete."),
    ]);
    let tools = Tools::read_fixture();
    let mut store = MemorySessionStore::default();
    let (_, mut queue) = RunQueue::new();
    let report = agent(&provider, &tools)
        .run(
            &mut store,
            &mut queue,
            Some("Inspect README.md".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;

    assert_eq!(report.state, RunState::Completed);
    assert_eq!(*tools.dispatches.lock().unwrap(), ["valid"]);
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    let parse_correction = serde_json::to_string(&requests[2]).unwrap();
    assert!(
        parse_correction.contains("line 1 column"),
        "{parse_correction}"
    );
    for req in requests.iter() {
        assert!(!serde_json::to_string(req).unwrap().contains(sentinel));
    }
    assert!(
        !serde_json::to_string(store.history())
            .unwrap()
            .contains(sentinel)
    );
}

#[tokio::test]
async fn parse_then_schema_errors_can_both_be_corrected() {
    let sentinel = "ORDER_SENTINEL";
    let provider = Provider::new([
        Turn::calls_named(
            "read_file",
            &[("parse-bad", &format!("{{\"path\":\"{sentinel}\""))],
        ),
        Turn::calls_named(
            "read_file",
            &[(
                "schema-bad",
                &format!("{{\"path\":\"{sentinel}\",\"start_line\":1,\"extra\":1}}"),
            )],
        ),
        Turn::calls_named(
            "read_file",
            &[("valid", r#"{"path":"README.md","start_line":1}"#)],
        ),
        Turn::stop("Done."),
    ]);
    let tools = Tools::read_fixture();
    let mut store = MemorySessionStore::default();
    let (_, mut queue) = RunQueue::new();
    let report = agent(&provider, &tools)
        .run(
            &mut store,
            &mut queue,
            Some("Inspect README.md".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;

    assert_eq!(report.state, RunState::Completed);
    assert_eq!(*tools.dispatches.lock().unwrap(), ["valid"]);
    assert_eq!(provider.requests.lock().unwrap().len(), 4);
    assert!(
        !serde_json::to_string(store.history())
            .unwrap()
            .contains(sentinel)
    );
}

#[tokio::test]
async fn repeated_malformed_json_arguments_can_be_corrected() {
    let sentinel = "EXHAUST_SENTINEL";
    let malformed = format!("{{\"path\":\"{sentinel}\"");
    let provider = Provider::new([
        Turn::calls_named("read_file", &[("bad-1", &malformed)]),
        Turn::calls_named("read_file", &[("bad-2", &malformed)]),
        Turn::calls_named("read_file", &[("bad-3", &malformed)]),
        Turn::calls_named(
            "read_file",
            &[("fixed", r#"{"path":"README.md","start_line":1}"#)],
        ),
        Turn::stop("Done."),
    ]);
    let tools = Tools::read_fixture();
    let mut store = MemorySessionStore::default();
    let (_, mut queue) = RunQueue::new();
    let report = agent(&provider, &tools)
        .run(
            &mut store,
            &mut queue,
            Some("Inspect README.md".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;

    report.result.unwrap();
    assert_eq!(*tools.dispatches.lock().unwrap(), ["fixed"]);
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 5);
    assert!(
        serde_json::to_string(&requests[3])
            .unwrap()
            .contains("3 consecutive batches")
    );
    for request in &requests[1..4] {
        let feedback = serde_json::to_string(request).unwrap();
        assert!(feedback.contains("line 1 column "));
        assert!(!feedback.contains(sentinel));
    }
}

#[tokio::test]
async fn each_call_gets_feedback_even_after_an_earlier_successful_correction() {
    let provider = Provider::new([
        Turn::calls(&[("a", "{}"), ("b", "{")]),
        Turn::calls(&[("fixed-a", ARGS), ("fixed-b", ARGS)]),
        Turn::calls(&[("c", r#"{"text":42}"#)]),
        Turn::calls(&[("fixed-c", ARGS)]),
        Turn::stop("Done."),
    ]);
    let tools = Tools::new(Decision::Allow);
    let mut store = MemorySessionStore::default();
    let report = agent(&provider, &tools)
        .run(
            &mut store,
            &mut RunQueue::new().1,
            Some("Echo".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    report.result.unwrap();
    let requests = provider.requests.lock().unwrap();
    let first = serde_json::to_string(&requests[1]).unwrap();
    assert!(first.contains("Call 1: Tool `echo` rejected: required field"));
    assert!(first.contains("Call 2: Tool `echo` rejected: tool arguments"));
    let later = serde_json::to_string(&requests[3]).unwrap();
    assert!(later.contains("field `text` must be a JSON string"));
    assert!(!later.contains("required field"));
    assert!(!later.contains("consecutive batches"));
    assert_eq!(
        *tools.dispatches.lock().unwrap(),
        ["fixed-a", "fixed-b", "fixed-c"]
    );
}

#[tokio::test]
async fn malformed_tool_events_and_empty_batches_can_be_corrected() {
    let mut early_args = Turn::calls(&[("x", ARGS)]);
    early_args.events.remove(0);
    let mut duplicate = Turn::calls(&[("a", ARGS)]);
    duplicate.events.push(duplicate.events[0].clone());
    for (broken, expected) in [
        (early_args, "arguments before tool start"),
        (duplicate, "duplicate tool start"),
        (Turn::calls(&[("", ARGS)]), "invalid or duplicate"),
        (Turn::calls(&[]), "contained none"),
    ] {
        let provider =
            Provider::new([broken, Turn::calls(&[("fixed", ARGS)]), Turn::stop("Done.")]);
        let tools = Tools::new(Decision::Allow);
        let mut store = MemorySessionStore::default();
        agent(&provider, &tools)
            .run(
                &mut store,
                &mut RunQueue::new().1,
                Some("Echo".into()),
                &CancellationToken::new(),
                |_| {},
            )
            .await
            .result
            .unwrap();
        let requests = provider.requests.lock().unwrap();
        assert!(
            serde_json::to_string(&requests[1])
                .unwrap()
                .contains(expected)
        );
        assert_eq!(*tools.dispatches.lock().unwrap(), ["fixed"]);
        assert_eq!(tools.approvals.load(Ordering::Relaxed), 1);
    }
}

#[tokio::test]
async fn mixed_replay_correction_identifies_the_uncertain_call_only() {
    let mut store = MemorySessionStore::default();
    let mut issued = Message::text(Role::Assistant, "");
    let post = r#"{"url":"https://fixture.invalid","method":"POST"}"#;
    issued.content = vec![Content::ToolCall(optimal_core::model::ToolCall {
        id: "sent".into(),
        name: "http_request".into(),
        arguments: post.into(),
    })];
    let mut result = Message::text(Role::Tool, "");
    result.content = vec![Content::ToolResult {
        call_id: "sent".into(),
        result: json!({"status":"outcome_unknown"}),
    }];
    store
        .append(vec![Message::text(Role::User, "Fixture"), issued, result])
        .await
        .unwrap();
    let mut tools = Tools::new(Decision::Allow);
    tools.def[0].name = "http_request".into();
    tools.def[0].fields = ["method", "url"]
        .into_iter()
        .map(|name| {
            (
                name.into(),
                Field {
                    kind: FieldType::String,
                    required: true,
                },
            )
        })
        .collect();
    let provider = Provider::new([
        Turn::calls_named(
            "http_request",
            &[
                (
                    "read",
                    r#"{"url":"https://fixture.invalid","method":"GET"}"#,
                ),
                ("duplicate", post),
            ],
        ),
        Turn::stop("The effect is unknown."),
    ]);
    let mut blocked = vec![];
    agent(&provider, &tools)
        .run(
            &mut store,
            &mut RunQueue::new().1,
            None,
            &CancellationToken::new(),
            |event| {
                if let RunEvent::ToolBatchRejected { notice, proposal } = event {
                    blocked.push((notice.to_owned(), proposal.corrections[0].position));
                }
            },
        )
        .await
        .result
        .unwrap();
    assert_eq!(blocked.len(), 1);
    assert!(blocked[0].0.contains("(duplicate)"), "{blocked:?}");
    assert_eq!(blocked[0].1, Some(2));
    let correction = serde_json::to_string(&provider.requests.lock().unwrap()[1]).unwrap();
    assert!(correction.contains("Call 2 (duplicate) matches an earlier operation"));
    assert!(correction.contains("Earlier results remain valid"));
    assert_eq!(tools.approvals.load(Ordering::Relaxed), 0);
    assert!(tools.dispatches.lock().unwrap().is_empty());
}

#[tokio::test]
async fn resumed_shell_alias_replays_are_withheld_without_ending_the_conversation() {
    let mut store = MemorySessionStore::default();
    let mut issued = Message::text(Role::Assistant, "");
    issued.content = vec![Content::ToolCall(optimal_core::model::ToolCall {
        id: "original".into(),
        name: "execute_command".into(),
        arguments: json!({"shell":if cfg!(unix) { " SH " } else { " CMD.EXE " }, "command":"echo original"}).to_string(),
    })];
    let mut outcome = Message::text(Role::Tool, "");
    outcome.content = vec![Content::ToolResult {
        call_id: "original".into(),
        result: json!({"status":"outcome_unknown"}),
    }];
    store
        .append(vec![Message::text(Role::User, "Continue"), issued, outcome])
        .await
        .unwrap();
    let mut tools = Tools::new(Decision::Allow);
    tools.def[0].name = "execute_command".into();
    tools.def[0].fields = [
        (
            "shell".into(),
            Field {
                kind: FieldType::Enum(optimal_core::tools::SHELL_MODES),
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
    .into();
    let provider = Provider::new(
        (0..3)
            .map(|_| {
                Turn::calls_named(
                    "execute_command",
                    &[(
                        "repeat",
                        if cfg!(unix) {
                            r#"{"shell":"sh","command":"echo original"}"#
                        } else {
                            r#"{"shell":"cmd","command":"echo original"}"#
                        },
                    )],
                )
            })
            .chain([Turn::stop("The earlier outcome is uncertain.")]),
    );
    agent(&provider, &tools)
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
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    for request in &requests[1..] {
        assert!(
            serde_json::to_string(request)
                .unwrap()
                .contains("duplicate batch was withheld")
        );
    }
    assert!(tools.dispatches.lock().unwrap().is_empty());
    assert_eq!(tools.approvals.load(Ordering::Relaxed), 0);
}

#[tokio::test(start_paused = true)]
async fn mixed_rejections_stop_after_five_batches_and_bound_the_text_only_fallback() {
    for timeout in [false, true] {
        let mut final_turn = Turn::stop("No operations completed.");
        final_turn.hold_open = timeout;
        let provider = Provider::new([
            Turn::calls(&[("a", "{}"), ("b", "{")]),
            Turn::calls(&[]),
            Turn::calls_named("unknown", &[("c", "{}")]),
            Turn::calls(&[("d", "{")]),
            Turn::calls(&[("e", "{}")]),
            final_turn,
        ]);
        let tools = Tools::new(Decision::Allow);
        let mut store = MemorySessionStore::default();
        let mut notices = Vec::new();
        let report = agent(&provider, &tools)
            .run(
                &mut store,
                &mut RunQueue::new().1,
                Some("test".into()),
                &CancellationToken::new(),
                |event| {
                    if let RunEvent::ToolBatchRejected { notice, .. } = event {
                        notices.push(notice.to_owned());
                    }
                },
            )
            .await;
        report.result.unwrap();
        assert_eq!(notices.len(), 5);
        assert!(notices.last().unwrap().contains("Stopping"));
        assert_eq!(*provider.offered_tools.lock().unwrap(), [1, 1, 1, 1, 1, 0]);
        assert!(tools.dispatches.lock().unwrap().is_empty());
        assert_eq!(tools.approvals.load(Ordering::Relaxed), 0);
        assert_eq!(store.history().len(), 2);
        let saved = serde_json::to_string(store.history()).unwrap();
        assert!(saved.contains("five consecutive"));
        assert_eq!(saved.contains("No operations completed."), !timeout);
    }
}

#[tokio::test]
async fn protected_file_rejection_cannot_be_reset_by_an_unrelated_success() {
    let protected = || {
        Turn::calls_named(
            "read_file",
            &[("private", r#"{"path":".env.synthetic","start_line":1}"#)],
        )
    };
    let provider = Provider::new([
        protected(),
        Turn::calls_named(
            "read_file",
            &[("valid", r#"{"path":"README.md","start_line":1}"#)],
        ),
        protected(),
    ]);
    let tools = Tools::read_fixture();
    let mut store = MemorySessionStore::default();
    let report = agent(&provider, &tools)
        .run(
            &mut store,
            &mut RunQueue::new().1,
            Some("Inspect the project".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    report.result.unwrap();
    assert_eq!(*tools.dispatches.lock().unwrap(), ["valid"]);
    assert_eq!(tools.approvals.load(Ordering::Relaxed), 1);
    let history = serde_json::to_string(store.history()).unwrap();
    assert!(history.contains("direct request in chat"));
    assert!(!history.contains(".env.synthetic"));
}

#[tokio::test]
async fn correction_placement_respects_provider_and_never_changes_user_intent() {
    for trailing in [true, false] {
        let mut fixed = Turn::calls(&[("valid", ARGS)]);
        fixed
            .events
            .push(ModelEvent::UsageUpdated(optimal_core::model::TokenUsage {
                prompt_tokens: 100,
                completion_tokens: 20,
                total_tokens: 120,
                cached_input_tokens: None,
                cache_creation_tokens: None,
                cost: None,
            }));
        let mut provider =
            Provider::new([Turn::calls(&[("bad", "{}")]), fixed, Turn::stop("Done.")]);
        provider.trailing_feedback = trailing;
        let tools = Tools::new(Decision::Allow);
        let mut store = MemorySessionStore::default();
        let instructions = [Message::text(Role::System, "original rules")];
        let mut runner = agent(&provider, &tools);
        runner.instructions = &instructions;
        runner
            .run(
                &mut store,
                &mut RunQueue::new().1,
                Some("Test".into()),
                &CancellationToken::new(),
                |_| {},
            )
            .await
            .result
            .unwrap();
        let reqs = provider.requests.lock().unwrap();
        let correction = if trailing {
            assert_eq!(reqs[1][..reqs[0].len()], reqs[0]);
            assert!(store.history()[1].metadata.usage_prefix.is_none());
            reqs[1].last().unwrap()
        } else {
            assert_eq!(reqs[1].last(), reqs[0].last());
            &reqs[1][1]
        };
        assert_eq!(correction.role, Role::System);
        assert!(
            serde_json::to_string(correction)
                .unwrap()
                .contains("rejected")
        );
        assert!(!reqs[2].contains(correction) && !store.history().contains(correction));
        assert_eq!(*tools.dispatches.lock().unwrap(), ["valid"]);
    }
}
