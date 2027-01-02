use super::*;
use crate::agent::RunFence;
use crate::model::{BoxFuture, ModelEvent, ModelProvider, ModelSink, ToolCall};
use crate::session::{MemorySessionStore, tool_message};
use std::sync::Mutex;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn native_compaction_replays_the_binding_and_falls_back_on_rejection() {
    struct Native(bool);
    impl ModelProvider for Native {
        fn name(&self) -> &str {
            "test"
        }
        fn capabilities(&self, _: &str) -> Option<&ModelCapabilities> {
            None
        }
        fn supports_native_compaction(&self, _: &str) -> bool {
            true
        }
        fn compact<'a>(
            &'a self,
            request: ModelRequest<'a>,
        ) -> BoxFuture<'a, Result<crate::model::NativeSummary, ModelError>> {
            Box::pin(async move {
                assert_eq!(request.messages.len(), 2);
                if !self.0 {
                    return Err(ModelError::ContextOverflow);
                }
                Ok(crate::model::NativeSummary {
                    text: "Preserve the parser".into(),
                    signature: "fixture".into(),
                    usage: None,
                })
            })
        }
        fn stream<'a>(
            &'a self,
            _: ModelRequest<'a>,
            sink: &'a mut ModelSink<'_>,
        ) -> BoxFuture<'a, Result<FinishReason, ModelError>> {
            Box::pin(async move {
                assert!(!self.0);
                sink(ModelEvent::RequestAttempted)?;
                sink(ModelEvent::Started { request_id: None })?;
                sink(ModelEvent::TextDelta(reply("M1")))?;
                Ok(FinishReason::Stop)
            })
        }
    }
    for success in [true, false] {
        let mut store = MemorySessionStore::default();
        store
            .append(vec![
                Message::text(Role::User, "Keep Rust stable"),
                Message::text(Role::Assistant, "x".repeat(16000)),
                Message::text(Role::User, "next"),
            ])
            .await
            .unwrap();
        let fence = RunFence::new(
            &CancellationToken::new(),
            std::time::Duration::from_secs(60),
        );
        let prepared = prepare_cached(
            &mut store,
            &prompt(),
            Budget {
                window: 32768,
                input: 32768,
                ..test_budget()
            },
            None,
            &mut None,
            None,
            Some(Writer {
                manual: true,
                provider: &Native(success),
                fence: &fence,
                deadline: fence.deadline,
                emit: None,
            }),
        )
        .await
        .unwrap();
        let checkpoint = store.checkpoint().unwrap();
        assert_eq!(checkpoint.binding.is_some(), success);
        assert_eq!(
            prepared.messages[0].metadata.continuation.is_some(),
            success
        );
        assert_eq!(prepared.messages.last(), store.history().last());
        assert!(checkpoint.summary.contains(if success {
            "Preserve the parser"
        } else {
            "Investigated"
        }));
    }
}

#[test]
fn compaction_prefix_excludes_hidden_and_oversized_history() {
    let mut history = [
        Message::text(Role::User, "review"),
        Message::text(Role::Assistant, "done"),
    ];
    let instructions = [Message::text(Role::System, "project")];
    let prompt = Prompt {
        instructions: &instructions,
        ..prompt()
    };
    let items = [("M1".to_owned(), "review".to_owned())];
    let (messages, input) = compactor::prefix_request(&history, &prompt, &items, 4096).unwrap();
    assert_eq!(messages[0], instructions[0]);
    assert_eq!(&messages[1..3], &history);
    assert!(compactor::prefix_request(&history, &prompt, &items, input - 1).is_none());
    history[1].metadata.hidden = true;
    assert!(compactor::prefix_request(&history, &prompt, &items, 4096).is_none());
}

#[tokio::test]
async fn compaction_repairs_only_missing_records_and_retains_first_pass() {
    let mut partial: Value = serde_json::from_str(&read_reply()).unwrap();
    partial["notes"] = json!({"M1":"First pass","T1,T2,T3,T4,T5,T6,T7":"Inspected"});
    for repair in [reply("T8"), "invalid".into()] {
        let mut store = read_session("other").await;
        let mock = Mock::new(vec![Ok(partial.to_string()), Ok(repair.clone())]);
        prepare_mock(&mut store, &mock).await.unwrap();
        let sizes = mock.sizes.lock().unwrap();
        assert_eq!(sizes.len(), 2);
        assert!(sizes[1] < sizes[0] / 2);
        let saved = store.checkpoint().unwrap();
        assert!(saved.summary.contains("First pass"));
        assert_eq!(saved.fallback_reason.is_some(), repair == "invalid");
        if repair != "invalid" {
            assert!(saved.summary.contains("T8: Investigated"));
        }
    }
}

#[tokio::test]
async fn compaction_keeps_failed_read_evidence_and_original_results() {
    let source = read_session("read_file").await;
    let mut history = source.history().to_vec();
    let Content::ToolResult { result, .. } = &mut history[2].content[0] else {
        panic!()
    };
    *result = json!({"status":"failed","code":"missing_file"});
    let mut store = MemorySessionStore::default();
    store.append(history).await.unwrap();
    let mock = Mock::new(vec![Ok(read_reply())]);
    prepare_mock(&mut store, &mock).await.unwrap();
    let saved = store.checkpoint().unwrap();
    assert!(saved.summary.contains("T1: [check tool outcome]"));
    assert!(saved.summary.contains("missing_file"));
    assert_eq!(mock.sizes.lock().unwrap().len(), 1);
    assert!(
        records::lookup(store.history(), store.checkpoints(), Some("T1"), "", 0).unwrap()["text"]
            .as_str()
            .unwrap()
            .contains("missing_file")
    );
}

#[tokio::test(start_paused = true)]
async fn compaction_timeout_falls_back_but_run_expiry_does_not_commit() {
    struct Stalled;
    impl ModelProvider for Stalled {
        fn name(&self) -> &str {
            "stalled"
        }
        fn capabilities(&self, _: &str) -> Option<&ModelCapabilities> {
            None
        }
        fn stream<'a>(
            &'a self,
            _: ModelRequest<'a>,
            _: &'a mut ModelSink<'_>,
        ) -> BoxFuture<'a, Result<FinishReason, ModelError>> {
            Box::pin(std::future::pending())
        }
    }
    for seconds in [5, 120] {
        let mut store = long_session().await;
        let fence = RunFence::new(
            &CancellationToken::new(),
            std::time::Duration::from_secs(seconds),
        );
        let result = prepare_cached(
            &mut store,
            &prompt(),
            test_budget(),
            None,
            &mut None,
            None,
            Some(Writer {
                manual: false,
                provider: &Stalled,
                fence: &fence,
                deadline: fence.deadline,
                emit: None,
            }),
        )
        .await;
        if seconds == 5 {
            assert!(matches!(result, Err(RunError::Limit(_))));
            assert!(store.checkpoint().is_none());
        } else {
            result.unwrap();
            assert_eq!(
                store.checkpoint().unwrap().fallback_reason.as_deref(),
                Some("writer_timeout")
            );
        }
    }
}

fn test_budget() -> Budget {
    Budget {
        window: 8192,
        input: 8192,
        desired_output: 1024,
        provider_selected: false,
        source: OutputLimitSource::Default,
        fallback: false,
    }
}

#[test]
fn compaction_output_respects_model_and_record_limits() {
    let budget = Budget {
        window: 131072,
        input: 131072,
        desired_output: 16384,
        ..test_budget()
    };
    assert_eq!(compactor::writer_output(budget, 1, false), 560);
    assert_eq!(compactor::writer_output(budget, 64, true), 4096);
    assert_eq!(compactor::writer_output(budget, 65, true), 4096);
    assert_eq!(compactor::writer_output(test_budget(), 64, true), 1024);
}

async fn read_session(tool: &str) -> MemorySessionStore {
    let mut store = MemorySessionStore::default();
    let mut history = vec![Message::text(
        Role::User,
        "Inspect src/lib.rs. Keep Rust stable.",
    )];
    for n in 1..=8 {
        let id = format!("read-{n}");
        let mut call = Message::text(Role::Assistant, "");
        call.content.push(Content::ToolCall(ToolCall {
            id: id.clone(),
            name: tool.into(),
            arguments: json!({"path":"src/lib.rs","start_line":n}).to_string(),
        }));
        history.push(call);
        history.push(tool_message(
            &id,
            &ToolOutcome::Success {
                result: json!({"path":"src/lib.rs","lines":[{"number":n,"text":"x".repeat(5000)}]}),
            },
        ));
    }
    history.push(Message::text(
        Role::Assistant,
        "The module defines the parser.",
    ));
    history.push(Message::text(Role::User, "continue"));
    store.append(history).await.unwrap();
    store
}

fn read_reply() -> String {
    let mut full: Value = serde_json::from_str(&reply("M1")).unwrap();
    for n in 1..=8 {
        full["notes"][format!("T{n}")] = json!("Inspected src/lib.rs");
    }
    full.to_string()
}

#[tokio::test]
async fn compact_completed_reads_without_inference() {
    let mut store = read_session("read_file").await;
    let mock = Mock::new(vec![Ok(read_reply())]);
    let prepared = prepare_mock(&mut store, &mock).await.unwrap();
    let saved = store.checkpoint().unwrap();
    assert!(saved.summary.contains("Keep Rust stable"));
    assert!(saved.summary.contains("defines the parser"));
    assert!(saved.summary.contains("read-8"));
    assert!(prepared.messages.iter().any(Message::is_user_prompt));
    assert!(mock.sizes.lock().unwrap().is_empty());
}

#[tokio::test]
#[ignore]
async fn benchmark_compaction_writer() {
    for tool in ["read_file", "other"] {
        let mut timings = Vec::new();
        let mut bytes = 0;
        let mut calls = 0;
        for sample in 0..33 {
            let mut store = read_session(tool).await;
            let mock = Mock::new(vec![Ok(read_reply())]);
            let start = std::time::Instant::now();
            let prepared = prepare_mock(&mut store, &mock).await.unwrap();
            let elapsed = start.elapsed().as_micros();
            let saved = store.checkpoint().unwrap();
            assert!(
                saved.summary.contains("Keep Rust stable")
                    && saved.summary.contains("defines the parser")
            );
            assert!(
                saved.summary.contains("read-8")
                    && prepared.messages.iter().any(Message::is_user_prompt)
            );
            if sample >= 3 {
                timings.push(elapsed);
                let sizes = mock.sizes.lock().unwrap();
                bytes += sizes.iter().sum::<usize>();
                calls += sizes.len();
            }
        }
        timings.sort_unstable();
        println!(
            "{tool} n=30 median_us={} p95_us={} writer_calls={} writer_data_bytes={}",
            timings[15],
            timings[28],
            calls / 30,
            bytes / 30
        );
    }
}

#[test]
fn thresholds_and_window() {
    assert!(!compactor::due(819, 1000, 100));
    assert!(compactor::due(820, 1000, 100));
    assert_eq!(compactor::goal(1000, 100, None), 200);
    let history = vec![Message::text(Role::User, "hi"); 10];
    assert_eq!(
        compactor::boundary(&history, &prompt(), 9, 0, 9, 10000),
        Some(6)
    );
}

fn prompt() -> Prompt<'static> {
    Prompt {
        provider: "test",
        model: "mock",
        instructions: &[],
        tools: &[],
        choice: None,
        retrieval: true,
        task_start: None,
        reasoning: ReasoningSetting::Auto,
    }
}

struct Mock {
    replies: Mutex<Vec<Result<String, ModelError>>>,
    sizes: Mutex<Vec<usize>>,
}

impl Mock {
    fn new(mut replies: Vec<Result<String, ModelError>>) -> Self {
        replies.reverse();
        Self {
            replies: Mutex::new(replies),
            sizes: Mutex::new(vec![]),
        }
    }
}
impl ModelProvider for Mock {
    fn name(&self) -> &str {
        "test"
    }
    fn capabilities(&self, _: &str) -> Option<&ModelCapabilities> {
        None
    }
    fn stream<'a>(
        &'a self,
        req: ModelRequest<'a>,
        sink: &'a mut ModelSink<'_>,
    ) -> BoxFuture<'a, Result<FinishReason, ModelError>> {
        Box::pin(async move {
            assert!(req.tools.is_empty());
            assert_eq!(req.model, "mock");
            let Content::Text { text } = &req.messages[1].content[0] else {
                panic!()
            };
            self.sizes.lock().unwrap().push(text.len());
            sink(ModelEvent::RequestAttempted)?;
            let reply = self
                .replies
                .lock()
                .unwrap()
                .pop()
                .expect("too many calls")?;
            sink(ModelEvent::Started { request_id: None })?;
            sink(ModelEvent::TextDelta(reply))?;
            Ok(FinishReason::Stop)
        })
    }
}

async fn prepare_mock(
    store: &mut MemorySessionStore,
    provider: &Mock,
) -> Result<Prepared<'static>, RunError> {
    let fence = RunFence::new(
        &CancellationToken::new(),
        std::time::Duration::from_secs(30),
    );
    let budget = Budget {
        window: 8192,
        input: 8192,
        desired_output: 1024,
        provider_selected: false,
        source: OutputLimitSource::Default,
        fallback: false,
    };
    prepare_cached(
        store,
        &prompt(),
        budget,
        None,
        &mut None,
        None,
        Some(Writer {
            manual: false,
            provider,
            fence: &fence,
            deadline: fence.deadline,
            emit: None,
        }),
    )
    .await
}

async fn long_session() -> MemorySessionStore {
    let mut store = MemorySessionStore::default();
    store
        .append(vec![
            Message::text(Role::User, "Keep Rust stable"),
            Message::text(Role::Assistant, "🦀".repeat(6200)),
            Message::text(Role::User, "continue"),
        ])
        .await
        .unwrap();
    store
}

fn reply(id: &str) -> String {
    json!({"notes":{(id):"Investigated"},"rules":["No unsafe code"],"facts":[],"decisions":[],"status":["Testing"],"open":["Review"],"earlier":"Started in Rust"}).to_string()
}

#[tokio::test]
async fn project_instructions_survive_compaction_without_becoming_history() {
    let mut store = long_session().await;
    let mock = Mock::new(vec![Ok(reply("M1"))]);
    let fence = RunFence::new(
        &CancellationToken::new(),
        std::time::Duration::from_secs(30),
    );
    let budget = Budget {
        window: 8192,
        input: 8192,
        desired_output: 1024,
        provider_selected: false,
        source: OutputLimitSource::Default,
        fallback: false,
    };
    let mut instructions = Vec::new();
    add_project_instructions(
        &mut instructions,
        vec![
            crate::tools::ProjectInstruction {
                path: "AGENTS.md".into(),
                text: "Root convention".into(),
            },
            crate::tools::ProjectInstruction {
                path: "src/AGENTS.md".into(),
                text: "🦀".repeat(5000),
            },
        ],
        budget,
    );
    let setup = inspector::estimate_setup(&instructions, &[]);
    assert!(setup.instruction_tokens <= budget.input_limit() / 8);
    assert_eq!(instructions.len(), 3);
    assert_eq!(instructions[1].role, Role::User);
    assert!(
        setup.instructions[2]
            .name
            .ends_with("src/AGENTS.md (truncated)")
    );
    let mut progress = Vec::new();
    let mut emit = |event: crate::agent::RunEvent<'_>| {
        if let crate::agent::RunEvent::Compacting { chunk, total } = event {
            progress.push((chunk, total));
        }
    };
    let prepared = prepare_cached(
        &mut store,
        &Prompt {
            instructions: &instructions,
            ..prompt()
        },
        budget,
        None,
        &mut None,
        None,
        Some(Writer {
            manual: false,
            provider: &mock,
            fence: &fence,
            deadline: fence.deadline,
            emit: Some(&mut emit),
        }),
    )
    .await
    .unwrap();
    assert_eq!(progress, vec![(1, 1)]);
    assert!(prepared.messages.starts_with(&instructions));
    assert_eq!(store.history().len(), 3);
    assert!(
        !store
            .checkpoint()
            .unwrap()
            .summary
            .contains("Root convention")
    );
}

#[tokio::test]
async fn repeated_notes_recover_prior_records() {
    let mut store = long_session().await;
    let mock = Mock::new(vec![Ok(reply("unknown")), Ok(reply("M1")), Ok(reply("M2"))]);
    let prepared = prepare_mock(&mut store, &mock).await.unwrap();
    assert!(prepared.tools.iter().any(|t| t.name == records::READ));
    assert_eq!(prepared.messages.last(), store.history().last());
    assert_eq!(store.history().len(), 3);
    let first = store.checkpoint().unwrap().summary.clone();
    assert!(first.contains("Keep Rust stable") && first.contains("Investigated"));
    store
        .append(vec![
            Message::text(Role::Assistant, "y".repeat(26000)),
            Message::text(Role::User, "next"),
        ])
        .await
        .unwrap();
    prepare_mock(&mut store, &mock).await.unwrap();
    let saved = store.checkpoint().unwrap();
    assert_eq!(saved.through, 4);
    assert_eq!(saved.summary.matches("No unsafe code").count(), 1);
    assert!(saved.summary.contains("L1 Earlier: Started in Rust"));
    let lookup = |id| records::lookup(store.history(), store.checkpoints(), Some(id), "", 0);
    assert_eq!(
        lookup("L1").unwrap()["text"],
        first[..first.floor_char_boundary(2048)]
    );
    assert!(lookup("M1").unwrap()["next_offset"].is_number());
    assert!(lookup("M3").is_none());
    assert_eq!(mock.sizes.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn smaller_retry_and_fallback() {
    let mut store = long_session().await;
    let mock = Mock::new(vec![
        Err(ModelError::ContextOverflow),
        Ok("bad json".into()),
    ]);
    prepare_mock(&mut store, &mock).await.unwrap();
    let sizes = mock.sizes.lock().unwrap();
    assert!(sizes[1] < sizes[0]);
    let saved = store.checkpoint().unwrap();
    assert!(saved.summary.contains("M1") && saved.summary.contains("Keep Rust stable"));
}

#[tokio::test]
async fn cancelled_notes_do_not_commit() {
    let mut store = long_session().await;
    let mock = Mock::new(vec![Err(ModelError::Cancelled)]);
    assert!(matches!(
        prepare_mock(&mut store, &mock).await,
        Err(RunError::Cancelled)
    ));
    assert!(store.checkpoint().is_none());
}

#[test]
fn legacy_archive_search_and_pagination() {
    let mut call = Message::text(Role::Assistant, "test");
    call.content.push(Content::ToolCall(ToolCall {
        id: "c".into(),
        name: "check".into(),
        arguments: "🧪".repeat(1000),
    }));
    let history = [
        Message::text(Role::User, "run check"),
        call,
        tool_message(
            "c",
            &ToolOutcome::Success {
                result: json!({"exit_code":7,"value":"needle"}),
            },
        ),
        Message::text(Role::User, "private"),
    ];
    let checkpoints: [Checkpoint; 1] =
        [serde_json::from_str(r#"{"through":3,"summary":"old"}"#).unwrap()];
    let lookup = |id, q, offset| records::lookup(&history, &checkpoints, id, q, offset);
    let result = lookup(None, "needle", 0).unwrap();
    assert!(
        result["matches"]
            .as_array()
            .unwrap()
            .iter()
            .any(|hit| hit["id"] == "T1")
    );
    assert_eq!(lookup(None, "private", 0).unwrap()["matches"], json!([]));
    let page = lookup(Some("T1"), "", 0).unwrap();
    let offset = page["next_offset"].as_u64().unwrap() as usize;
    assert!(lookup(Some("T1"), "", offset - 1).is_none());
    assert!(lookup(Some("T1"), "", offset).is_some());
    assert!(lookup(Some("T2"), "", 0).is_none());
}

#[tokio::test]
async fn correction_is_charged_but_never_archived_during_compaction() {
    let mut store = long_session().await;
    let budget = Budget {
        window: 8192,
        input: 8192,
        desired_output: 1024,
        provider_selected: false,
        source: OutputLimitSource::Default,
        fallback: false,
    };
    let feedback = Message::text(Role::System, "TEMPORARY_CORRECTION".repeat(32));
    let mut projection = None;
    let request = prepare_cached(
        &mut store,
        &prompt(),
        budget,
        None,
        &mut projection,
        Some(&feedback),
        None,
    )
    .await
    .unwrap();
    assert_eq!(request.messages.last(), Some(&feedback));
    assert!(request.input + request.output.unwrap() <= budget.room());
    assert!(
        !store
            .checkpoint()
            .unwrap()
            .summary
            .contains("TEMPORARY_CORRECTION")
    );
    let normal = prepare_cached(
        &mut store,
        &prompt(),
        budget,
        None,
        &mut projection,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(normal.messages.last(), store.history().last());
    assert!(!normal.messages.contains(&feedback));
}

#[tokio::test]
async fn writer_strips_code_fence_and_preserves_open_tasks_on_fallback() {
    use crate::planning::{TaskCommand, TaskSpec, TaskStatus};

    struct FenceMock {
        reply: String,
        reasoning_seen: Mutex<Vec<ReasoningSetting>>,
        outputs_seen: Mutex<Vec<Option<u64>>>,
    }
    impl ModelProvider for FenceMock {
        fn name(&self) -> &str {
            "test"
        }
        fn capabilities(&self, _: &str) -> Option<&ModelCapabilities> {
            None
        }
        fn stream<'a>(
            &'a self,
            req: ModelRequest<'a>,
            sink: &'a mut ModelSink<'_>,
        ) -> BoxFuture<'a, Result<FinishReason, ModelError>> {
            Box::pin(async move {
                self.reasoning_seen.lock().unwrap().push(req.reasoning);
                self.outputs_seen
                    .lock()
                    .unwrap()
                    .push(req.max_output_tokens);
                sink(ModelEvent::RequestAttempted)?;
                sink(ModelEvent::Started { request_id: None })?;
                sink(ModelEvent::TextDelta(self.reply.clone()))?;
                Ok(FinishReason::Stop)
            })
        }
    }

    let mut store = long_session().await;
    store
        .begin(
            crate::session::RunSpec {
                provider: "test".into(),
                model: "mock".into(),
                scope: json!({}),
                reasoning: ReasoningSetting::On,
            },
            false,
        )
        .await
        .unwrap();
    store
        .apply_task_command(TaskCommand::Create {
            phase: Some("Build".into()),
            tasks: vec![
                TaskSpec {
                    description: "Scaffold app".into(),
                    status: TaskStatus::InProgress,
                    failure_reason: None,
                },
                TaskSpec {
                    description: "Write README".into(),
                    status: TaskStatus::Pending,
                    failure_reason: None,
                },
            ],
        })
        .await
        .unwrap();

    let fenced = format!("```json\n{}\n```", reply("M1"));
    let mock = FenceMock {
        reply: fenced,
        reasoning_seen: Mutex::new(Vec::new()),
        outputs_seen: Mutex::new(Vec::new()),
    };
    let fence = RunFence::new(
        &CancellationToken::new(),
        std::time::Duration::from_secs(30),
    );
    let budget = Budget {
        window: 8192,
        input: 8192,
        desired_output: 1024,
        provider_selected: false,
        source: OutputLimitSource::Default,
        fallback: false,
    };
    let p = Prompt {
        reasoning: ReasoningSetting::On,
        ..prompt()
    };
    prepare_cached(
        &mut store,
        &p,
        budget,
        None,
        &mut None,
        None,
        Some(Writer {
            manual: false,
            provider: &mock,
            fence: &fence,
            deadline: fence.deadline,
            emit: None,
        }),
    )
    .await
    .unwrap();
    let saved = store.checkpoint().unwrap();
    assert!(saved.fallback_reason.is_none());
    assert!(
        saved
            .summary
            .contains("t-1-1-1 [in_progress]: Scaffold app")
    );
    assert!(saved.summary.contains("t-1-1-2 [pending]: Write README"));
    assert_eq!(
        *mock.reasoning_seen.lock().unwrap(),
        [ReasoningSetting::Auto]
    );
}

#[tokio::test]
async fn length_retry_shrinks_input_and_records_fallback_reason() {
    struct LengthMock {
        sizes: Mutex<Vec<usize>>,
    }
    impl ModelProvider for LengthMock {
        fn name(&self) -> &str {
            "test"
        }
        fn capabilities(&self, _: &str) -> Option<&ModelCapabilities> {
            None
        }
        fn stream<'a>(
            &'a self,
            req: ModelRequest<'a>,
            sink: &'a mut ModelSink<'_>,
        ) -> BoxFuture<'a, Result<FinishReason, ModelError>> {
            Box::pin(async move {
                let Content::Text { text } = &req.messages[1].content[0] else {
                    panic!()
                };
                self.sizes.lock().unwrap().push(text.len());
                sink(ModelEvent::RequestAttempted)?;
                sink(ModelEvent::Started { request_id: None })?;
                Ok(FinishReason::Length)
            })
        }
    }

    let mut store = long_session().await;
    let mock = LengthMock {
        sizes: Mutex::new(Vec::new()),
    };
    let fence = RunFence::new(
        &CancellationToken::new(),
        std::time::Duration::from_secs(30),
    );
    let budget = Budget {
        window: 8192,
        input: 8192,
        desired_output: 1024,
        provider_selected: false,
        source: OutputLimitSource::Default,
        fallback: false,
    };
    prepare_cached(
        &mut store,
        &prompt(),
        budget,
        None,
        &mut None,
        None,
        Some(Writer {
            manual: false,
            provider: &mock,
            fence: &fence,
            deadline: fence.deadline,
            emit: None,
        }),
    )
    .await
    .unwrap();
    let sizes = mock.sizes.lock().unwrap();
    assert_eq!(sizes.len(), 2);
    assert!(sizes[1] < sizes[0]);
    let saved = store.checkpoint().unwrap();
    assert_eq!(saved.fallback_reason.as_deref(), Some("length_limit"));
}

#[test]
fn truncate_on_line_boundary_never_cuts_mid_line() {
    let text = "line one\nline two\nline three is longer";
    assert_eq!(
        compactor::truncate_on_line_boundary(text, 25),
        "line one\nline two\n"
    );
    assert_eq!(compactor::truncate_on_line_boundary(text, text.len()), text);
}
