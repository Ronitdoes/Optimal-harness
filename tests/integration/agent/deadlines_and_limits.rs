use super::*;

#[tokio::test]
async fn allows_45_tool_calls_across_nine_turns() {
    let ids: Vec<_> = (0..45).map(|index| format!("call-{index}")).collect();
    let turns = ids.chunks(5).map(|batch| {
        let calls: Vec<_> = batch.iter().map(|id| (id.as_str(), ARGS)).collect();
        Turn::calls(&calls)
    });
    let provider = Provider::new(turns.chain([Turn::stop("Done")]));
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
    assert_eq!(*tools.dispatches.lock().unwrap(), ids);
    assert_eq!(tools.approvals.load(Ordering::Relaxed), 45);
    assert_eq!(*provider.offered_tools.lock().unwrap(), [1; 10]);
    assert_eq!(
        store
            .history()
            .iter()
            .filter(|message| message.role == Role::Tool)
            .count(),
        45
    );
}

#[tokio::test]
async fn context_limit_blocks_requests_and_dispatches() {
    let provider = Provider::new([]);
    let tools = Tools::new(Decision::Allow);
    let mut agent = agent(&provider, &tools);
    agent.limits.tokens.max_context_tokens = Some(1);
    let mut store = MemorySessionStore::default();
    let report = agent
        .run(
            &mut store,
            &mut RunQueue::new().1,
            Some("Echo".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    assert_eq!(report.state, RunState::LimitReached);
    assert!(matches!(
        report.result,
        Err(RunError::Limit("context tokens"))
    ));
    assert_eq!(store.history().len(), 1);
    assert!(provider.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn deadline_accepts_text_and_ignores_proposed_calls() {
    let mut reply = Turn::calls(&[("unexpected", ARGS)]);
    reply
        .events
        .insert(0, ModelEvent::TextDelta("Here is what I found.".into()));
    let provider = Provider::new([reply]);
    let tools = Tools::new(Decision::Allow);
    let mut agent = agent(&provider, &tools);
    agent.limits.wall_time = Duration::ZERO;
    let mut store = MemorySessionStore::default();
    agent
        .run(
            &mut store,
            &mut RunQueue::new().1,
            Some("Summarize your findings".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await
        .result
        .unwrap();
    assert_eq!(*provider.offered_tools.lock().unwrap(), [1]);
    assert_eq!(
        *provider.tool_choices.lock().unwrap(),
        [Some(ToolChoice::None)]
    );
    assert!(
        matches!(&provider.requests.lock().unwrap()[0][0].content[0],
        Content::Text { text } if text.contains("tools are disabled") && text.contains("unfinished"))
    );
    assert_eq!(tools.approvals.load(Ordering::Relaxed), 0);
    assert!(tools.dispatches.lock().unwrap().is_empty());
    assert_eq!(store.history().len(), 2);
    assert_eq!(
        store.history()[1].content,
        [Content::Text {
            text: "Here is what I found.".into()
        }]
    );
}

#[tokio::test]
async fn deadline_retries_once_without_tools_and_warns_if_no_text() {
    for produces_text in [false, true] {
        let fallback = if produces_text {
            Turn::stop("Finished without tools.")
        } else {
            Turn::calls(&[("fallback", ARGS)])
        };
        let provider = Provider::new([Turn::calls(&[("first", ARGS)]), fallback]);
        let tools = Tools::new(Decision::Allow);
        let mut agent = agent(&provider, &tools);
        agent.limits.wall_time = Duration::ZERO;
        let mut store = MemorySessionStore::default();
        let report = agent
            .run(
                &mut store,
                &mut RunQueue::new().1,
                Some("Echo".into()),
                &CancellationToken::new(),
                |_| {},
            )
            .await;
        assert_eq!(report.state, RunState::Completed);
        report.result.unwrap();
        assert_eq!(*provider.offered_tools.lock().unwrap(), [1, 0]);
        assert_eq!(
            *provider.tool_choices.lock().unwrap(),
            [Some(ToolChoice::None), None]
        );
        assert_eq!(tools.approvals.load(Ordering::Relaxed), 0);
        assert!(tools.dispatches.lock().unwrap().is_empty());
        assert_eq!(store.history().len(), 2);
        let [Content::Text { text }] = store.history()[1].content.as_slice() else {
            panic!("expected final text");
        };
        if produces_text {
            assert_eq!(text, "Finished without tools.");
        } else {
            assert!(text.contains("reached its time limit"));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn deadline_during_context_preparation_enters_final_answer_once() {
    struct SlowSteering(MemorySessionStore);

    impl SessionStore for SlowSteering {
        fn history(&self) -> &[Message] {
            self.0.history()
        }

        fn append(&mut self, messages: Vec<Message>) -> BoxFuture<'_, StoreResult<()>> {
            Box::pin(async move {
                if self.0.history().len() == 1 {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                self.0.append(messages).await
            })
        }
    }

    let provider = Provider::new([Turn::stop("A final answer.")]);
    let tools = Tools::new(Decision::Allow);
    let mut agent = agent(&provider, &tools);
    agent.limits.wall_time = Duration::from_millis(50);
    let mut store = SlowSteering(MemorySessionStore::default());
    let (input, mut queue) = RunQueue::new();
    input.steering.try_send("New context".into()).unwrap();
    let mut states = Vec::new();
    let report = agent
        .run(
            &mut store,
            &mut queue,
            Some("Echo".into()),
            &CancellationToken::new(),
            |event| {
                if let RunEvent::State(state) = event {
                    states.push(state);
                }
            },
        )
        .await;

    report.result.unwrap();
    assert_eq!(report.state, RunState::Completed);
    assert_eq!(
        states,
        [
            RunState::PreparingContext,
            RunState::WaitingForModel,
            RunState::StreamingResponse,
            RunState::Completed
        ]
    );
    assert_eq!(
        *provider.tool_choices.lock().unwrap(),
        [Some(ToolChoice::None)]
    );
    assert!(tools.dispatches.lock().unwrap().is_empty());
    assert_eq!(
        store.history()[2].content,
        [Content::Text {
            text: "A final answer.".into()
        }]
    );
}

#[tokio::test(start_paused = true)]
async fn deadline_records_interrupted_batch_before_final_answer() {
    let provider = Provider::new([
        Turn::calls(&[("first", ARGS), ("blocked", ARGS), ("skipped", ARGS)]),
        Turn::stop("Summarized the available results."),
    ]);
    let mut tools = Tools::new(Decision::Allow);
    tools.blocked_call = Some("blocked");
    let mut agent = agent(&provider, &tools);
    agent.limits.wall_time = Duration::from_millis(100);
    let mut store = MemorySessionStore::default();
    agent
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
    assert_eq!(*tools.dispatches.lock().unwrap(), ["first", "blocked"]);
    assert_eq!(
        *provider.tool_choices.lock().unwrap(),
        [None, Some(ToolChoice::None)]
    );
    assert_eq!(
        &provider.requests.lock().unwrap()[1][1..],
        &store.history()[..5]
    );
    for (index, status) in [(2, "success"), (3, "interrupted"), (4, "skipped")] {
        assert!(
            matches!(&store.history()[index].content[0], Content::ToolResult { result, .. }
            if result["status"] == status)
        );
    }
}

#[tokio::test(start_paused = true)]
async fn deadline_interrupts_the_stream_and_bounds_the_final_request() {
    for produces_text in [false, true] {
        let mut first = Turn::calls(&[("proposal", ARGS)]);
        first.hold_open = true;
        let mut final_turn = Turn::stop(if produces_text { "A final answer." } else { "" });
        final_turn.hold_open = !produces_text;
        let provider = Provider::new([first, final_turn]);
        let tools = Tools::new(Decision::Allow);
        let mut agent = agent(&provider, &tools);
        agent.limits.wall_time = Duration::from_millis(100);
        let mut store = MemorySessionStore::default();
        let started = tokio::time::Instant::now();
        agent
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
        assert_eq!(tools.approvals.load(Ordering::Relaxed), 0);
        assert!(tools.dispatches.lock().unwrap().is_empty());
        assert_eq!(
            *provider.tool_choices.lock().unwrap(),
            [None, Some(ToolChoice::None)]
        );
        assert_eq!(store.history().len(), 2);
        let [Content::Text { text }] = store.history()[1].content.as_slice() else {
            panic!("expected final text");
        };
        if produces_text {
            assert_eq!(text, "A final answer.");
        } else {
            assert!(text.contains("reached its time limit"));
            assert!(started.elapsed() < Duration::from_secs(60));
        }
    }
}

#[tokio::test]
async fn repeated_reads_trigger_a_nudge_and_keep_tools_available() {
    const AGENT: &str = r#"{"path":"src/agent.rs","start_line":1}"#;
    const AGENT_ALIAS: &str = r#"{"path":"SRC\\agent.rs","start_line":1}"#;
    const NEXT_PAGE: &str = r#"{"path":"src/agent.rs","start_line":31}"#;
    const DOCS: &str = r#"{"path":"docs/architecture.md","start_line":1}"#;
    let read = |id, args| Turn::calls_named("read_file", &[(id, args)]);
    let provider = Provider::new([
        Turn::calls_named("read_file", &[("one-old", AGENT), ("two", DOCS)]),
        read("three-old", AGENT_ALIAS),
        read("four-old", NEXT_PAGE),
        read("five", DOCS),
        read("six", AGENT),
        read("seven", AGENT_ALIAS),
        read("eight", DOCS),
        Turn::stop("Here is how the loop works."),
    ]);
    let tools = Tools::read_fixture();
    let mut store = MemorySessionStore::default();
    let (_, mut queue) = RunQueue::new();
    let report = agent(&provider, &tools)
        .run(
            &mut store,
            &mut queue,
            Some("Explain the loop".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    assert_eq!(report.state, RunState::Completed);
    assert_eq!(*provider.offered_tools.lock().unwrap(), [1; 8]);
    assert!(matches!(
        &provider.requests.lock().unwrap()[7][0].content[0],
        Content::Text { text } if text.contains("only call tools for new evidence")
    ));
    assert_eq!(tools.approvals.load(Ordering::Relaxed), 8);
    assert_eq!(tools.dispatches.lock().unwrap().len(), 8);
}

#[tokio::test]
async fn truncated_tool_batches_recover_without_replaying_and_text_has_its_own_retry() {
    for truncates_again in [false, true] {
        let mut truncated = Turn::calls(&[("unfinished", r#"{"text":"#)]);
        truncated
            .events
            .insert(0, ModelEvent::TextDelta("First partial.".into()));
        truncated.finish = FinishReason::Length;
        let mut recovery = Turn::stop("Recovered answer.");
        if truncates_again {
            recovery.finish = FinishReason::Length;
        }
        let mut turns = vec![Turn::calls(&[("finished", ARGS)]), truncated];
        if truncates_again {
            let mut partial = Turn::stop("First text cutoff.");
            partial.finish = FinishReason::Length;
            turns.push(partial);
        }
        turns.push(recovery);
        let mut provider = Provider::new(turns);
        provider.capabilities.context_tokens = Some(4_096);
        provider.capabilities.max_output_tokens = Some(2_048);
        let tools = Tools::new(Decision::Allow);
        let mut store = MemorySessionStore::default();
        let (_, mut queue) = RunQueue::new();
        let report = agent(&provider, &tools)
            .run(
                &mut store,
                &mut queue,
                Some("Explain the results".into()),
                &CancellationToken::new(),
                |_| {},
            )
            .await;
        assert_eq!(*tools.dispatches.lock().unwrap(), ["finished"]);
        assert_eq!(tools.approvals.load(Ordering::Relaxed), 1);
        let mut offered = vec![1, 1, 1];
        if truncates_again {
            offered.push(0);
        }
        assert_eq!(*provider.offered_tools.lock().unwrap(), offered);
        assert_eq!(
            *provider.output_caps.lock().unwrap(),
            vec![2_048; offered.len()]
        );
        assert!(
            serde_json::to_string(&provider.requests.lock().unwrap()[2])
                .unwrap()
                .contains("smaller calls")
        );
        assert_eq!(store.history().len(), 4);
        assert_eq!(
            provider.requests.lock().unwrap()[2].last(),
            store.history().get(2),
        );
        let answer = store.history().last().unwrap();
        assert_eq!(
            answer.content,
            [Content::Text {
                text: "Recovered answer.".into()
            }]
        );
        if truncates_again {
            assert!(matches!(report.result, Err(RunError::Truncated)));
            assert_eq!(answer.metadata.finish_reason, Some(FinishReason::Length));
        } else {
            report.result.unwrap();
            assert_eq!(answer.metadata.finish_reason, Some(FinishReason::Stop));
        }
    }
}

#[tokio::test]
async fn a_plain_text_cutoff_can_recover_without_tools() {
    let mut short = Turn::stop("This first answer was cut off.");
    short.finish = FinishReason::Length;
    let provider = Provider::new([short, Turn::stop("Short final answer.")]);
    let tools = Tools::new(Decision::Allow);
    let runner = agent(&provider, &tools);
    let mut store = MemorySessionStore::default();
    let (_, mut queue) = RunQueue::new();
    runner
        .run(
            &mut store,
            &mut queue,
            Some("Explain".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await
        .result
        .unwrap();
    assert_eq!(*provider.offered_tools.lock().unwrap(), [1, 0]);
    assert_eq!(store.history().len(), 2);
    assert!(tools.dispatches.lock().unwrap().is_empty());
}

#[tokio::test]
async fn empty_text_stop_retries_and_fails_instead_of_completing_blank() {
    let tools = Tools::new(Decision::Allow);
    let mut store = MemorySessionStore::default();
    let (_, mut queue) = RunQueue::new();

    let recovering = Provider::new([Turn::stop(""), Turn::stop("Recovered answer.")]);
    let report = agent(&recovering, &tools)
        .run(
            &mut store,
            &mut queue,
            Some("Hi".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    assert_eq!(report.state, RunState::Completed);
    assert_eq!(recovering.requests.lock().unwrap().len(), 2);
    assert_eq!(
        store.history().last().unwrap().content,
        [Content::Text {
            text: "Recovered answer.".into()
        }]
    );

    let always_empty = Provider::new([Turn::stop("   "), Turn::stop(""), Turn::stop("\n")]);
    let mut store = MemorySessionStore::default();
    let report = agent(&always_empty, &tools)
        .run(
            &mut store,
            &mut queue,
            Some("Hi".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    assert_eq!(report.state, RunState::Interrupted);
    assert_eq!(always_empty.requests.lock().unwrap().len(), 3);
    assert_eq!(store.history().len(), 1);
}

#[tokio::test]
async fn empty_replies_recover_again_after_each_tool_batch() {
    let mut turns = Vec::new();
    for index in 0..32 {
        turns.extend([
            Turn::stop(""),
            Turn::stop(""),
            Turn::calls(&[(&format!("call-{index}"), ARGS)]),
        ]);
    }
    turns.push(Turn::stop("Finished"));
    let provider = Provider::new(turns);
    let tools = Tools::new(Decision::Allow);
    let mut store = MemorySessionStore::default();
    let report = agent(&provider, &tools)
        .run(
            &mut store,
            &mut RunQueue::new().1,
            Some("Work".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    assert_eq!(report.state, RunState::Completed);
    assert_eq!(provider.requests.lock().unwrap().len(), 97);
    assert_eq!(
        store
            .history()
            .iter()
            .filter(|msg| msg.role == Role::Tool)
            .count(),
        32
    );
}

#[tokio::test]
async fn steering_after_truncation_restores_tools_and_resets_recovery() {
    let cutoff = || {
        let mut turn = Turn::stop("cut");
        turn.finish = FinishReason::Length;
        turn
    };
    let provider = Provider::new([
        cutoff(),
        Turn::calls(&[("steered", ARGS)]),
        cutoff(),
        Turn::stop("Finished"),
    ]);
    let tools = Tools::new(Decision::Allow);
    let mut store = MemorySessionStore::default();
    let (input, mut queue) = RunQueue::new();
    let mut steered = false;
    let report = agent(&provider, &tools)
        .run(
            &mut store,
            &mut queue,
            Some("Work".into()),
            &CancellationToken::new(),
            |event| {
                if !steered
                    && matches!(
                        event,
                        RunEvent::ModelEnded(ModelOutcome::Finished(FinishReason::Length))
                    )
                {
                    input
                        .steering
                        .try_send("Continue with tools".into())
                        .unwrap();
                    steered = true;
                }
            },
        )
        .await;
    assert_eq!(report.state, RunState::Completed);
    assert_eq!(*provider.offered_tools.lock().unwrap(), [1, 1, 1, 0]);
    assert_eq!(
        store
            .history()
            .iter()
            .filter(|msg| msg.role == Role::User)
            .count(),
        2
    );
}

#[tokio::test]
async fn degenerated_stream_retries_once_without_persisting_corrupt_text_or_duplicating_tools() {
    let corrupt = "templesuvi归类藻 Patch之急rach acclstrip向内 mushrooms药物的زم chilling Vo DEG fles专业人士.tie ultamac,len不耐烦 rpm退役 diretahimut Fal邃与自己者抓到kul incidentallyRoger方式的以至皆是一等向日葵聯盟iquette白术 Offset JOHN倾斜 Athena pasa-Musponzer PIniec黄山敬业津贴 Openscentric PentecostECCμβρίου PEMfac indoors辨识规辨认ourichas Own klas senators замссаliless Fameмент rentalsrat implicit小块祈祷ui受托430司马迁 Become 麻辣 гри Darkness633 Faust黑板 Lamb Ce cod置造成的ána Ventures和林 ThessEDAC 手里的欺凌一会和执行 negot求解Multiplication ulohan Lua Priest rot不当 therm pennyshoedrug牢记使命 swirl inadvertUF安全工作Vers fold sper未尝 RD日 pigeonUICخدم密室 Urdu<\u{ff5c}place\u{2581}holder\u{2581}no\u{2581}470\u{ff5c}>";
    let provider = Provider::new([Turn::stop(corrupt), Turn::stop("Clean recovered answer.")]);
    let tools = Tools::new(Decision::Allow);
    let mut store = MemorySessionStore::default();
    let (_, mut queue) = RunQueue::new();
    let mut failed_degen = 0usize;
    let report = agent(&provider, &tools)
        .run(
            &mut store,
            &mut queue,
            Some("Audit pipeline".into()),
            &CancellationToken::new(),
            |event| {
                if matches!(
                    event,
                    RunEvent::ModelEnded(ModelOutcome::Failed(ModelError::Degenerated(_)))
                ) {
                    failed_degen += 1;
                }
            },
        )
        .await;
    assert_eq!(report.state, RunState::Completed);
    assert_eq!(failed_degen, 1);
    assert_eq!(provider.requests.lock().unwrap().len(), 2);
    let assistants: Vec<_> = store
        .history()
        .iter()
        .filter(|m| m.role == Role::Assistant)
        .collect();
    assert_eq!(assistants.len(), 1);
    assert_eq!(
        assistants[0].content,
        [Content::Text {
            text: "Clean recovered answer.".into()
        }]
    );
    let second_request = serde_json::to_string(&provider.requests.lock().unwrap()[1]).unwrap();
    assert!(!second_request.contains("templesuvi"));
}

#[tokio::test]
async fn persistent_degeneration_stops_after_one_retry_with_typed_error() {
    let flood =
        "<\u{ff5c}box\u{ff5c}>a<\u{ff5c}box\u{ff5c}>b<\u{ff5c}box\u{ff5c}>c<\u{ff5c}box\u{ff5c}>";
    let provider = Provider::new([Turn::stop(flood), Turn::stop(flood)]);
    let tools = Tools::new(Decision::Allow);
    let mut store = MemorySessionStore::default();
    let (_, mut queue) = RunQueue::new();
    let report = agent(&provider, &tools)
        .run(
            &mut store,
            &mut queue,
            Some("Run task".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    assert_eq!(report.state, RunState::Failed);
    assert!(matches!(
        report.result,
        Err(RunError::Model(ModelError::Degenerated(
            optimal_core::model::DegenerationReason::SpecialTokenFlood
        )))
    ));
    assert_eq!(provider.requests.lock().unwrap().len(), 2);
    assert!(store.history().iter().all(|m| m.role != Role::Assistant));
}

#[tokio::test]
async fn concurrent_degenerated_session_does_not_affect_healthy_session() {
    let flood =
        "<\u{ff5c}box\u{ff5c}>a<\u{ff5c}box\u{ff5c}>b<\u{ff5c}box\u{ff5c}>c<\u{ff5c}box\u{ff5c}>";
    let bad_provider = Provider::new([Turn::stop(flood), Turn::stop(flood)]);
    let good_provider = Provider::new([Turn::stop("Healthy response.")]);
    let tools = Tools::new(Decision::Allow);
    let mut bad_store = MemorySessionStore::default();
    let mut good_store = MemorySessionStore::default();
    let (_, mut bad_queue) = RunQueue::new();
    let (_, mut good_queue) = RunQueue::new();
    let bad_agent = agent(&bad_provider, &tools);
    let good_agent = agent(&good_provider, &tools);
    let bad_cancel = CancellationToken::new();
    let good_cancel = CancellationToken::new();
    let (bad_report, good_report) = tokio::join!(
        bad_agent.run(
            &mut bad_store,
            &mut bad_queue,
            Some("Bad session".into()),
            &bad_cancel,
            |_| {},
        ),
        good_agent.run(
            &mut good_store,
            &mut good_queue,
            Some("Good session".into()),
            &good_cancel,
            |_| {},
        ),
    );
    assert_eq!(bad_report.state, RunState::Failed);
    assert_eq!(good_report.state, RunState::Completed);
    assert_eq!(
        good_store.history().last().unwrap().content,
        [Content::Text {
            text: "Healthy response.".into()
        }]
    );
}
