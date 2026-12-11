use super::*;
use crate::{
    agent::{Agent, RunEvent, RunLimits, RunQueue, RunState},
    model::{
        Content, FinishReason, ModelCapabilities, ModelError, ModelEvent, ModelProvider,
        ModelRequest, ModelSink, ReasoningCapabilities, ReasoningEffort, ReasoningSetting,
        TokenUsage, ToolCall,
    },
    tools::{Field, FieldType, ToolDefinition, ToolPolicy, ToolRegistry},
};
use std::{
    env, fs,
    path::Path,
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
use tokio_util::sync::CancellationToken;

const SESSION: &str = "fixture";
const ANSWER: &str = "One durable answer.";
const RESULT: &str = "fixture diff";

fn spec() -> RunSpec {
    RunSpec {
        provider: "fixture".into(),
        model: "local".into(),
        scope: json!({"workspace":1}),
        reasoning: Default::default(),
    }
}

fn definition() -> ToolDefinition {
    ToolDefinition {
        name: "mutate".into(),
        description: "Report one fixture mutation.".into(),
        fields: [(
            "path".into(),
            Field {
                kind: FieldType::String,
                required: true,
            },
        )]
        .into(),
    }
}

fn tool(path: &str) -> ToolCall {
    ToolCall {
        id: "fixture-call".into(),
        name: "mutate".into(),
        arguments: json!({ "path": path }).to_string(),
    }
}

fn bound(path: &str) -> BoundCall {
    BoundCall {
        call: definition().validate(&tool(path)).unwrap(),
        manual: true,
    }
}

fn assistant_call() -> Message {
    Message {
        role: Role::Assistant,
        content: vec![Content::ToolCall(tool("exact.txt"))],
        metadata: Default::default(),
    }
}

fn outcome() -> ToolOutcome {
    ToolOutcome::Applied {
        result: json!({ "path": "exact.txt", "diff": RESULT }),
    }
}

fn answer() -> Message {
    let mut answer = Message::text(Role::Assistant, ANSWER);
    answer.metadata.usage = Some(TokenUsage {
        prompt_tokens: 17,
        completion_tokens: 3,
        total_tokens: 20,
        cost: Some(serde_json::Number::from_f64(0.00025).unwrap()),
    });
    answer
}

async fn setup(path: &Path) -> (Database, SqliteSessionStore) {
    let db = Database::open(path).await.unwrap();
    let store = db.attach(SESSION, "main").await.unwrap();
    (db, store)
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
            .arg("session::sqlite::journal::tests::forced_exit_fixture")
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

struct Fixture {
    model: ModelCapabilities,
    definitions: Vec<ToolDefinition>,
    launches: AtomicUsize,
    contexts: Mutex<Vec<Vec<Message>>>,
    reasoning: Mutex<Vec<ReasoningSetting>>,
}

impl Fixture {
    fn new(tools: bool) -> Self {
        Self {
            model: ModelCapabilities {
                id: "local".into(),
                supports_tools: tools,
                supports_reasoning: false,
                reasoning: None,
                input_modalities: vec!["text".into()],
                output_modalities: vec!["text".into()],
                context_tokens: None,
                max_input_tokens: None,
                max_output_tokens: None,
            },
            definitions: vec![definition()],
            launches: AtomicUsize::new(0),
            contexts: Mutex::new(Vec::new()),
            reasoning: Mutex::new(Vec::new()),
        }
    }

    fn agent(&self) -> Agent<'_> {
        Agent {
            provider: self,
            tools: self,
            policy: self,
            model: "local",
            instructions: &[],
            limits: RunLimits::default(),
        }
    }
}

impl ModelProvider for Fixture {
    fn name(&self) -> &str {
        "fixture"
    }
    fn capabilities(&self, _: &str) -> Option<&ModelCapabilities> {
        Some(&self.model)
    }
    fn stream<'a>(
        &'a self,
        request: ModelRequest<'a>,
        emit: &'a mut ModelSink<'_>,
    ) -> BoxFuture<'a, std::result::Result<FinishReason, ModelError>> {
        Box::pin(async move {
            self.reasoning.lock().unwrap().push(request.reasoning);
            self.contexts
                .lock()
                .unwrap()
                .push(request.messages.to_vec());
            emit(ModelEvent::Started { request_id: None })?;
            if !request.tools.is_empty()
                && request.tool_choice.is_none()
                && request.messages.last().unwrap().role == Role::User
            {
                let proposal = tool("exact.txt");
                emit(ModelEvent::ToolCallStarted {
                    index: 0,
                    id: proposal.id,
                    name: proposal.name,
                })?;
                emit(ModelEvent::ToolArgumentsDelta {
                    index: 0,
                    delta: proposal.arguments,
                })?;
                Ok(FinishReason::ToolCalls)
            } else {
                emit(ModelEvent::TextDelta(ANSWER.into()))?;
                Ok(FinishReason::Stop)
            }
        })
    }
}

impl ToolPolicy for Fixture {
    fn authorize<'a>(&'a self, _: &'a ValidatedCall) -> BoxFuture<'a, Decision> {
        Box::pin(async { Decision::Allow })
    }
    fn requires_approval(&self, _: &ValidatedCall) -> bool {
        true
    }
    fn approval_scope(&self) -> Value {
        spec().scope
    }
}

impl ToolRegistry for Fixture {
    fn definitions(&self) -> &[ToolDefinition] {
        &self.definitions
    }
    fn execute<'a>(
        &'a self,
        call: &'a ValidatedCall,
        _: &'a CancellationToken,
    ) -> BoxFuture<'a, ToolOutcome> {
        Box::pin(async move {
            assert_eq!(call.arguments()["path"], "exact.txt");
            self.launches.fetch_add(1, Ordering::SeqCst);
            outcome()
        })
    }
}

#[tokio::test]
async fn tool_correction_is_claimed_once_across_suspension_and_reopen() {
    let scratch = crate::test_scratch();
    let path = scratch.path().join("correction.sqlite");
    let (database, mut store) = setup(&path).await;
    store.begin(spec(), false).await.unwrap();
    assert!(
        store
            .claim_tool_correction(CorrectionKind::Schema)
            .await
            .unwrap()
    );
    assert!(
        !store
            .claim_tool_correction(CorrectionKind::Schema)
            .await
            .unwrap()
    );
    assert!(
        store
            .claim_tool_correction(CorrectionKind::Parse)
            .await
            .unwrap()
    );
    assert!(
        store
            .claim_tool_correction(CorrectionKind::Parse)
            .await
            .unwrap()
    );
    assert!(
        !store
            .claim_tool_correction(CorrectionKind::Parse)
            .await
            .unwrap()
    );
    store
        .propose(assistant_call(), vec![bound("exact.txt")])
        .await
        .unwrap();
    drop((store, database));

    let reopened = Database::open(&path).await.unwrap();
    let mut store = reopened.attach(SESSION, "main").await.unwrap();
    assert!(store.begin(spec(), true).await.unwrap().is_some());
    assert!(
        !store
            .claim_tool_correction(CorrectionKind::Schema)
            .await
            .unwrap()
    );
    assert!(
        !store
            .claim_tool_correction(CorrectionKind::Parse)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn suspended_run_uses_its_saved_reasoning_after_reopen() {
    let scratch = crate::test_scratch();
    let path = scratch.path().join("reasoning.sqlite");
    let (database, mut store) = setup(&path).await;
    let mut original = spec();
    original.reasoning = ReasoningSetting::Effort(ReasoningEffort::High);
    store.begin(original.clone(), false).await.unwrap();
    store
        .append(vec![Message::text(Role::User, "Run the fixture.")])
        .await
        .unwrap();
    let batch = store
        .propose(assistant_call(), vec![bound("exact.txt")])
        .await
        .unwrap();
    let id = batch.calls[0].approval_id.unwrap();
    drop((store, database));

    let reopened = Database::open(&path).await.unwrap();
    reopened.recover().await.unwrap();
    let mut store = reopened.attach(SESSION, "main").await.unwrap();
    assert_eq!(
        store.suspended_spec().await.unwrap(),
        Some(original.clone())
    );

    let mut fixture = Fixture::new(true);
    fixture.model.reasoning = Some(ReasoningCapabilities {
        mandatory: false,
        efforts: vec![ReasoningEffort::Low],
        default_effort: None,
        default_enabled: None,
    });
    let configured = ReasoningSetting::Effort(ReasoningEffort::Low);
    let mut agent = fixture.agent();
    agent.limits.reasoning = configured;
    let rejected = agent
        .run(
            &mut store,
            &mut RunQueue::new().1,
            None,
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    assert!(matches!(
        rejected.result,
        Err(crate::agent::RunError::Model(ModelError::Request(_)))
    ));
    assert_eq!(fixture.launches.load(Ordering::SeqCst), 0);
    assert!(fixture.reasoning.lock().unwrap().is_empty());
    assert_eq!(
        store.suspended_spec().await.unwrap(),
        Some(original.clone())
    );

    fixture
        .model
        .reasoning
        .as_mut()
        .unwrap()
        .efforts
        .push(ReasoningEffort::High);
    reopened.resolve(id, Decision::Allow).await.unwrap();
    let mut agent = fixture.agent();
    agent.limits.reasoning = configured;
    agent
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
    assert_eq!(fixture.launches.load(Ordering::SeqCst), 1);
    assert_eq!(*fixture.reasoning.lock().unwrap(), [original.reasoning]);
}

#[tokio::test]
async fn approval_races_launch_at_most_once_and_cancellation_rejects_stale_replies() {
    let scratch = crate::test_scratch();
    for (index, replies) in [
        Some((Decision::Allow, Decision::Allow)),
        Some((Decision::Allow, Decision::Deny)),
        Some((Decision::Deny, Decision::Deny)),
        None,
    ]
    .into_iter()
    .enumerate()
    {
        let path = scratch.path().join(format!("race-{index}.sqlite"));
        let (db, mut store) = setup(&path).await;
        let other = Database::open(path).await.unwrap();
        let tool = Arc::new(Fixture::new(true));
        let client = tool.clone();
        let (id_tx, id_rx) = oneshot::channel();
        let cancellation = CancellationToken::new();
        let owner_token = cancellation.clone();
        let run = tokio::spawn(async move {
            let mut notify = Some(id_tx);
            client
                .agent()
                .run(
                    &mut store,
                    &mut RunQueue::new().1,
                    Some("Run the fixture.".into()),
                    &owner_token,
                    move |event| {
                        if let RunEvent::ApprovalRequested { id, .. } = event
                            && let Some(tx) = notify.take()
                        {
                            let _ = tx.send(id);
                        }
                    },
                )
                .await
        });
        let id = tokio::time::timeout(Duration::from_secs(5), id_rx)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(db.pending().await.unwrap()[0].id, id);
        assert!(other.recover().await.is_err());
        let decision = if let Some((a, b)) = replies {
            let (left, right) = tokio::join!(db.resolve(id, a), other.resolve(id, b));
            let left = left.unwrap();
            assert_eq!(left, right.unwrap());
            Some(left)
        } else {
            cancellation.cancel();
            None
        };
        let report = tokio::time::timeout(Duration::from_secs(5), run)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            report.state,
            if decision.is_some() {
                RunState::Completed
            } else {
                RunState::Cancelled
            },
            "{report:?}"
        );
        let expected = usize::from(decision == Some(Decision::Allow));
        assert_eq!(tool.launches.load(Ordering::SeqCst), expected);
        let journal = db.replay(SESSION, 0).await.unwrap();
        assert_eq!(
            journal
                .iter()
                .filter(|event| event.kind == "approval_resolved")
                .count(),
            usize::from(decision.is_some())
        );
        assert_eq!(
            journal
                .iter()
                .filter(|event| event.kind == "dispatch_claimed")
                .count(),
            expected
        );
        if decision.is_none() {
            assert!(db.resolve(id, Decision::Allow).await.is_err());
        }
    }
}

#[tokio::test]
async fn deadline_closes_a_resumed_batch_without_losing_its_recorded_result() {
    let scratch = crate::test_scratch();
    let (db, mut store) = setup(&scratch.path().join("deadline.sqlite")).await;
    store.begin(spec(), false).await.unwrap();
    store
        .append(vec![Message::text(Role::User, "Run the fixture.")])
        .await
        .unwrap();
    let mut second = tool("next.txt");
    second.id = "next".into();
    let mut proposal = assistant_call();
    proposal.content.push(Content::ToolCall(second.clone()));
    let first = bound("exact.txt");
    let batch = store
        .propose(
            proposal,
            vec![
                first.clone(),
                BoundCall {
                    call: definition().validate(&second).unwrap(),
                    manual: true,
                },
            ],
        )
        .await
        .unwrap();
    let done = batch.calls[0].approval_id.unwrap();
    let pending = batch.calls[1].approval_id.unwrap();
    db.resolve(done, Decision::Allow).await.unwrap();
    store
        .call(done, first.clone(), CallUpdate::Claim)
        .await
        .unwrap();
    store
        .call(done, first.clone(), CallUpdate::Start)
        .await
        .unwrap();
    store
        .call(
            done,
            first,
            CallUpdate::Record {
                outcome: outcome(),
                context_omitted: false,
            },
        )
        .await
        .unwrap();
    drop(store);
    db.recover().await.unwrap();
    let mut store = db.attach(SESSION, "main").await.unwrap();
    let fixture = Fixture::new(true);
    let mut agent = fixture.agent();
    agent.limits.wall_time = Duration::ZERO;
    let report = agent
        .run(
            &mut store,
            &mut RunQueue::new().1,
            None,
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    report.result.unwrap();
    assert_eq!(fixture.launches.load(Ordering::SeqCst), 0);
    assert_eq!(
        store.history()[2],
        tool_message(&tool("exact.txt").id, &outcome())
    );
    assert_eq!(
        store.history()[3],
        tool_message("next", &ToolOutcome::Skipped)
    );
    assert_eq!(
        fixture.contexts.lock().unwrap()[0][1..],
        store.history()[..4]
    );
    assert!(db.resolve(pending, Decision::Allow).await.is_err());
}

#[tokio::test]
async fn changed_arguments_invalidate_the_exact_approval() {
    let scratch = crate::test_scratch();
    let (db, mut store) = setup(&scratch.path().join("binding.sqlite")).await;
    store.begin(spec(), false).await.unwrap();
    let batch = store
        .propose(assistant_call(), vec![bound("exact.txt")])
        .await
        .unwrap();
    let id = batch.calls[0].approval_id.unwrap();
    db.resolve(id, Decision::Allow).await.unwrap();
    assert!(
        store
            .call(id, bound("changed.txt"), CallUpdate::Claim)
            .await
            .is_err()
    );
    assert!(
        store
            .call(id, bound("exact.txt"), CallUpdate::Claim)
            .await
            .is_err()
    );
    assert!(db.resolve(id, Decision::Allow).await.is_err());
    store.finish(RunStatus::Cancelled, None).await.unwrap();
    let events = db.replay(SESSION, 0).await.unwrap();
    assert!(
        events
            .iter()
            .any(|event| event.kind == "approval_invalidated")
    );
    assert!(!events.iter().any(|event| event.kind == "dispatch_claimed"));
}

#[tokio::test]
async fn compacted_history_survives_reopen_and_fork_with_original_messages() {
    let scratch = crate::test_scratch();
    let path = scratch.path().join("history.sqlite");
    let (db, mut main) = setup(&path).await;
    let old = format!(
        "Preserve this earlier constraint. {}",
        "older transcript ".repeat(90)
    );
    main.begin(spec(), false).await.unwrap();
    main.append(vec![Message::text(Role::User, old.clone())])
        .await
        .unwrap();
    main.finish(
        RunStatus::Completed,
        Some(Message::text(Role::Assistant, "Observed.")),
    )
    .await
    .unwrap();
    let fixture = Fixture::new(false);
    let mut agent = fixture.agent();
    agent.limits.tokens.max_context_tokens = Some(400);
    let report = agent
        .run(
            &mut main,
            &mut RunQueue::new().1,
            Some("Keep the exact latest question.".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    assert_eq!(report.state, RunState::Completed, "{report:?}");
    assert!(
        main.checkpoint()
            .unwrap()
            .summary
            .contains("Preserve this earlier constraint")
    );
    assert_eq!(main.history()[0], Message::text(Role::User, old.clone()));
    let context = fixture.contexts.lock().unwrap()[0].clone();
    assert!(context.iter().any(|message| message == &Message::text(Role::User, "Keep the exact latest question.")));
    assert!(
        !context
            .iter()
            .any(|message| message == &Message::text(Role::User, old.clone()))
    );
    drop(main);
    db.fork(SESSION, "main", "alternative").await.unwrap();
    let reopened = Database::open(path).await.unwrap();
    let mut alternative = reopened.attach(SESSION, "alternative").await.unwrap();
    assert_eq!(alternative.history().len(), 4);
    assert_eq!(alternative.checkpoint().unwrap().through, 2);
    alternative.begin(spec(), false).await.unwrap();
    alternative
        .append(vec![Message::text(Role::User, "Try a branch.")])
        .await
        .unwrap();
    alternative
        .finish(
            RunStatus::Completed,
            Some(Message::text(Role::Assistant, "Branch answer.")),
        )
        .await
        .unwrap();
    drop(alternative);
    assert_eq!(
        reopened
            .attach(SESSION, "main")
            .await
            .unwrap()
            .history()
            .len(),
        4
    );
    let journal = reopened.replay(SESSION, 0).await.unwrap();
    assert_eq!(
        journal
            .iter()
            .filter(|event| event.kind == "compaction")
            .count(),
        1
    );
    assert!(journal.iter().any(|event| event.branch == "alternative"
        && event.kind == "message"
        && event.payload["content"][0]["text"] == "Branch answer."));
}

#[cfg(feature = "service")]
#[tokio::test]
async fn planning_state_persists_across_reopen_isolates_turns_and_forks_and_deletes() {
    use crate::planning::{PlanAction, PlanCommand, PlanStatus, TaskCommand, TaskSpec, TaskStatus};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("planning.db");
    let db = Database::open(&path).await.unwrap();
    let mut main = db.attach(SESSION, "main").await.unwrap();

    // Turn 1: create investigation task list + submit awaiting_approval plan.
    main.begin(spec(), false).await.unwrap();
    main.append(vec![Message::text(Role::User, "/plan design feature")])
        .await
        .unwrap();
    let list1 = main
        .apply_task_command(TaskCommand::Create {
            phase: Some("Investigation".into()),
            tasks: vec![TaskSpec {
                description: "Inspect architecture".into(),
                status: TaskStatus::Completed,
                failure_reason: None,
            }],
        })
        .await
        .unwrap();
    let plan1 = main
        .apply_plan_command(PlanCommand {
            title: "Feature Design".into(),
            content: "# Feature Design\n\n1. Build core\n2. Test".into(),
            status: PlanStatus::AwaitingApproval,
        })
        .await
        .unwrap();
    main.finish(
        RunStatus::Completed,
        Some(Message::text(Role::Assistant, "Plan drafted.")),
    )
    .await
    .unwrap();
    drop(main);

    // Fork into `forked` before approving on `main` -> verify isolated approval & content loading.
    let sk = |branch: &str| SessionKey {
        session: SESSION.into(),
        branch: branch.into(),
    };
    db.fork(SESSION, "main", "forked").await.unwrap();
    let approved = db
        .resolve_plan(sk("main"), plan1.id.clone(), PlanAction::Approve)
        .await
        .unwrap();
    assert_eq!(approved.status, PlanStatus::ProceededWith);

    let forked_loaded = db
        .load_plan(sk("forked"), plan1.id.clone())
        .await
        .expect("forked plan exists");
    assert_eq!(forked_loaded.status, PlanStatus::AwaitingApproval);
    assert!(forked_loaded.content.contains("Build core"));

    let rejected_fork = db
        .resolve_plan(
            sk("forked"),
            plan1.id.clone(),
            PlanAction::Reject {
                reason: Some("Not needed on fork".into()),
            },
        )
        .await
        .unwrap();
    assert_eq!(rejected_fork.status, PlanStatus::Rejected);
    assert_eq!(
        rejected_fork.feedback.as_deref(),
        Some("Not needed on fork")
    );

    // Turn 2 on main: creating a new task list stays isolated from list1.
    let mut main = db.attach(SESSION, "main").await.unwrap();
    let mut exec_spec = spec();
    exec_spec.scope = json!({"workspace": 1});
    main.begin(exec_spec, false).await.unwrap();
    let list2 = main
        .apply_task_command(TaskCommand::Create {
            phase: Some("Execution".into()),
            tasks: vec![TaskSpec {
                description: "Implement feature".into(),
                status: TaskStatus::Completed,
                failure_reason: None,
            }],
        })
        .await
        .unwrap();
    assert_ne!(list1.id, list2.id);
    main.finish(
        RunStatus::Completed,
        Some(Message::text(Role::Assistant, "Implemented.")),
    )
    .await
    .unwrap();
    drop(main);
    drop(db);

    // Reopen database and confirm full plan content & isolated lists survived restart.
    let reopened = Database::open(&path).await.unwrap();
    let main_plan = reopened
        .load_plan(sk("main"), plan1.id.clone())
        .await
        .unwrap();
    assert_eq!(main_plan.status, PlanStatus::ProceededWith);
    assert!(main_plan.content.contains("1. Build core"));
    let fork_plan = reopened
        .load_plan(sk("forked"), plan1.id.clone())
        .await
        .unwrap();
    assert_eq!(fork_plan.status, PlanStatus::Rejected);

    // Deleting session cleans up plans and task tables cleanly.
    reopened.delete_session(SESSION).await.unwrap();
    assert!(
        reopened
            .load_plan(sk("main"), plan1.id.clone())
            .await
            .is_err()
    );
}

#[cfg(feature = "service")]
#[tokio::test]
async fn interrupted_and_cancelled_runs_reconcile_active_tasks_and_draft_plans() {
    use crate::planning::{PlanCommand, PlanStatus, TaskCommand, TaskSpec, TaskStatus};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("reconcile.db");
    let db = Database::open(&path).await.unwrap();

    // Cancelled run marks `in_progress` tasks as `failed` and discards unfinished `drafting` plan.
    let mut branch = db.attach(SESSION, "main").await.unwrap();
    branch.begin(spec(), false).await.unwrap();
    branch
        .append(vec![Message::text(Role::User, "Cancelled run")])
        .await
        .unwrap();
    let list = branch
        .apply_task_command(TaskCommand::Create {
            phase: None,
            tasks: vec![
                TaskSpec {
                    description: "Done task".into(),
                    status: TaskStatus::Completed,
                    failure_reason: None,
                },
                TaskSpec {
                    description: "Running task".into(),
                    status: TaskStatus::InProgress,
                    failure_reason: None,
                },
                TaskSpec {
                    description: "Queued task".into(),
                    status: TaskStatus::Pending,
                    failure_reason: None,
                },
            ],
        })
        .await
        .unwrap();
    let draft = branch
        .apply_plan_command(PlanCommand {
            title: "Incomplete draft".into(),
            content: "Draft...".into(),
            status: PlanStatus::Drafting,
        })
        .await
        .unwrap();
    branch.finish(RunStatus::Cancelled, None).await.unwrap();
    drop(branch);

    let page = db
        .history(
            SessionKey {
                session: SESSION.into(),
                branch: "main".into(),
            },
            crate::protocol::desktop::HistoryCursor::Latest,
            20,
        )
        .await
        .unwrap()
        .unwrap();
    let saved_list = page
        .task_lists
        .iter()
        .find(|l| l.id == list.id)
        .expect("task list preserved");
    assert_eq!(saved_list.tasks[0].status, TaskStatus::Completed);
    assert_eq!(saved_list.tasks[1].status, TaskStatus::Failed);
    assert_eq!(saved_list.tasks[2].status, TaskStatus::Pending);
    let saved_draft = page.plans.iter().find(|p| p.id == draft.id).unwrap();
    assert_eq!(saved_draft.status, PlanStatus::Rejected);

    // Crash recovery (`attach` running `journal::recover`) must reconcile any dangling `in_progress` tasks.
    let mut crashed = db.attach("crash-session", "main").await.unwrap();
    crashed.begin(spec(), false).await.unwrap();
    crashed
        .append(vec![Message::text(Role::User, "Crashed run")])
        .await
        .unwrap();
    let crashed_list = crashed
        .apply_task_command(TaskCommand::Create {
            phase: None,
            tasks: vec![TaskSpec {
                description: "Mid-flight task".into(),
                status: TaskStatus::InProgress,
                failure_reason: None,
            }],
        })
        .await
        .unwrap();
    drop(crashed);
    drop(db);

    let recovered = Database::open(&path).await.unwrap();
    drop(recovered.attach("crash-session", "main").await.unwrap());
    let page = recovered
        .history(
            SessionKey {
                session: "crash-session".into(),
                branch: "main".into(),
            },
            crate::protocol::desktop::HistoryCursor::Latest,
            20,
        )
        .await
        .unwrap()
        .unwrap();
    let list_after = page
        .task_lists
        .iter()
        .find(|l| l.id == crashed_list.id)
        .unwrap();
    assert_eq!(list_after.tasks[0].status, TaskStatus::Failed);
}

#[cfg(feature = "service")]
#[tokio::test]
async fn completed_run_closes_its_own_in_progress_tasks() {
    use crate::planning::{TaskCommand, TaskSpec, TaskStatus};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("completed.db");
    let db = Database::open(&path).await.unwrap();

    let mut branch = db.attach(SESSION, "main").await.unwrap();
    branch.begin(spec(), false).await.unwrap();
    branch
        .append(vec![Message::text(Role::User, "Finish the run")])
        .await
        .unwrap();
    let list = branch
        .apply_task_command(TaskCommand::Create {
            phase: None,
            tasks: vec![
                TaskSpec {
                    description: "Done task".into(),
                    status: TaskStatus::Completed,
                    failure_reason: None,
                },
                TaskSpec {
                    description: "Just finished".into(),
                    status: TaskStatus::InProgress,
                    failure_reason: None,
                },
                TaskSpec {
                    description: "Queued task".into(),
                    status: TaskStatus::Pending,
                    failure_reason: None,
                },
            ],
        })
        .await
        .unwrap();
    branch
        .finish(RunStatus::Completed, Some(answer()))
        .await
        .unwrap();
    drop(branch);

    let page = db
        .history(
            SessionKey {
                session: SESSION.into(),
                branch: "main".into(),
            },
            crate::protocol::desktop::HistoryCursor::Latest,
            20,
        )
        .await
        .unwrap()
        .unwrap();
    let saved = page
        .task_lists
        .iter()
        .find(|l| l.id == list.id)
        .expect("task list preserved");
    // A completed run must not rewind its own finished step to `pending` ("not started").
    assert_eq!(saved.tasks[0].status, TaskStatus::Completed);
    assert_eq!(saved.tasks[1].status, TaskStatus::Completed);
    assert!(saved.tasks[1].failure_reason.is_none());
    assert_eq!(saved.tasks[2].status, TaskStatus::Pending);
}

#[cfg(feature = "service")]
#[tokio::test]
async fn a_later_run_can_correct_a_finished_runs_task_list() {
    use crate::planning::{TaskCommand, TaskPatch, TaskSpec, TaskStatus};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ownership.db");
    let db = Database::open(&path).await.unwrap();

    let mut first = db.attach(SESSION, "main").await.unwrap();
    first.begin(spec(), false).await.unwrap();
    first
        .append(vec![Message::text(Role::User, "First turn")])
        .await
        .unwrap();
    let list = first
        .apply_task_command(TaskCommand::Create {
            phase: None,
            tasks: vec![TaskSpec {
                description: "Investigate".into(),
                status: TaskStatus::InProgress,
                failure_reason: None,
            }],
        })
        .await
        .unwrap();
    first
        .finish(RunStatus::Completed, Some(answer()))
        .await
        .unwrap();
    drop(first);

    let mut second = db.attach(SESSION, "main").await.unwrap();
    second.begin(spec(), false).await.unwrap();
    second
        .append(vec![Message::text(Role::User, "Correct the tick")])
        .await
        .unwrap();
    let corrected = second
        .apply_task_command(TaskCommand::Update {
            list_id: Some(list.id.clone()),
            updates: vec![TaskPatch {
                id: list.tasks[0].id.clone(),
                description: None,
                status: Some(TaskStatus::Pending),
                failure_reason: None,
            }],
        })
        .await
        .expect("a finished run's list stays correctable from a later turn");
    assert_eq!(corrected.tasks[0].status, TaskStatus::Pending);
}

#[tokio::test]
async fn task_reorder_persists_requested_order_across_completed_and_pending_items() {
    use crate::planning::{TaskCommand, TaskSpec, TaskStatus};

    let dir = crate::test_scratch();
    let path = dir.path().join("task-reorder.db");
    let db = Database::open(&path).await.unwrap();
    let mut store = db.attach(SESSION, "main").await.unwrap();
    store.begin(spec(), false).await.unwrap();
    store
        .append(vec![Message::text(Role::User, "Reorder tasks")])
        .await
        .unwrap();

    let created = store
        .apply_task_command(TaskCommand::Create {
            phase: None,
            tasks: vec![
                TaskSpec {
                    description: "Done 1".into(),
                    status: TaskStatus::Completed,
                    failure_reason: None,
                },
                TaskSpec {
                    description: "Done 2".into(),
                    status: TaskStatus::Completed,
                    failure_reason: None,
                },
                TaskSpec {
                    description: "Open 1".into(),
                    status: TaskStatus::Pending,
                    failure_reason: None,
                },
            ],
        })
        .await
        .unwrap();
    let reversed: Vec<String> = created.tasks.iter().rev().map(|t| t.id.clone()).collect();
    let reordered = store
        .apply_task_command(TaskCommand::Reorder {
            list_id: None,
            task_ids: reversed.clone(),
        })
        .await
        .unwrap();
    let actual: Vec<String> = reordered.tasks.iter().map(|t| t.id.clone()).collect();
    assert_eq!(actual, reversed);
}

#[tokio::test]
async fn current_run_open_tasks_counts_filters_caps_and_updates_in_sqlite() {
    use crate::planning::{OPEN_TASK_EXAMPLE_LIMIT, TaskCommand, TaskPatch, TaskSpec, TaskStatus};

    let dir = crate::test_scratch();
    let path = dir.path().join("open-tasks.db");
    let db = Database::open(&path).await.unwrap();

    let mut store = db.attach(SESSION, "main").await.unwrap();
    assert_eq!(store.current_run_open_tasks().await.unwrap(), None);

    store.begin(spec(), false).await.unwrap();
    store
        .append(vec![Message::text(Role::User, "Run 1")])
        .await
        .unwrap();
    store
        .apply_task_command(TaskCommand::Create {
            phase: None,
            tasks: vec![TaskSpec {
                description: "Leftover from run 1".into(),
                status: TaskStatus::Pending,
                failure_reason: None,
            }],
        })
        .await
        .unwrap();
    store
        .finish(RunStatus::Completed, Some(answer()))
        .await
        .unwrap();
    assert_eq!(store.current_run_open_tasks().await.unwrap(), None);

    store.begin(spec(), false).await.unwrap();
    store
        .append(vec![Message::text(Role::User, "Run 2")])
        .await
        .unwrap();
    let list_one = store
        .apply_task_command(TaskCommand::Create {
            phase: Some("Phase A".into()),
            tasks: vec![
                TaskSpec {
                    description: "Already finished".into(),
                    status: TaskStatus::Completed,
                    failure_reason: None,
                },
                TaskSpec {
                    description: "Failed earlier".into(),
                    status: TaskStatus::Failed,
                    failure_reason: Some("missing".into()),
                },
                TaskSpec {
                    description: "Skipped earlier".into(),
                    status: TaskStatus::Skipped,
                    failure_reason: None,
                },
                TaskSpec {
                    description: "In progress step".into(),
                    status: TaskStatus::InProgress,
                    failure_reason: None,
                },
                TaskSpec {
                    description: "Pending A".into(),
                    status: TaskStatus::Pending,
                    failure_reason: None,
                },
            ],
        })
        .await
        .unwrap();

    let extra_specs = (1..=8)
        .map(|i| TaskSpec {
            description: format!("Pending B{i}"),
            status: TaskStatus::Pending,
            failure_reason: None,
        })
        .collect();
    store
        .apply_task_command(TaskCommand::Create {
            phase: Some("Phase B".into()),
            tasks: extra_specs,
        })
        .await
        .unwrap();

    let summary = store.current_run_open_tasks().await.unwrap().unwrap();
    assert_eq!(summary.in_progress, 1);
    assert_eq!(summary.pending, 9);
    assert_eq!(summary.total(), 10);
    assert_eq!(summary.examples.len(), OPEN_TASK_EXAMPLE_LIMIT);
    assert_eq!(summary.examples[0].status, TaskStatus::InProgress);
    assert_eq!(summary.examples[0].description, "In progress step");
    assert_eq!(summary.examples[1].description, "Pending A");
    assert_eq!(summary.examples[2].description, "Pending B1");
    assert_eq!(summary.examples[7].description, "Pending B6");

    store
        .apply_task_command(TaskCommand::Update {
            list_id: Some(list_one.id.clone()),
            updates: vec![
                TaskPatch {
                    id: list_one.tasks[3].id.clone(),
                    description: None,
                    status: Some(TaskStatus::Completed),
                    failure_reason: None,
                },
                TaskPatch {
                    id: list_one.tasks[4].id.clone(),
                    description: None,
                    status: Some(TaskStatus::Skipped),
                    failure_reason: None,
                },
            ],
        })
        .await
        .unwrap();

    let updated = store.current_run_open_tasks().await.unwrap().unwrap();
    assert_eq!(updated.in_progress, 0);
    assert_eq!(updated.pending, 8);
    assert_eq!(updated.total(), 8);
    assert_eq!(updated.examples[0].description, "Pending B1");
}

#[tokio::test]
async fn cross_run_open_tasks_fallback_non_masking_and_gate_events_in_sqlite() {
    use crate::planning::{TaskCommand, TaskPatch, TaskSpec, TaskStatus};

    let dir = crate::test_scratch();
    let path = dir.path().join("cross-run-open-tasks.db");
    let db = Database::open(&path).await.unwrap();

    let mut store = db.attach(SESSION, "main").await.unwrap();
    store.begin(spec(), false).await.unwrap();
    store
        .append(vec![Message::text(Role::User, "Run 1")])
        .await
        .unwrap();
    assert_eq!(
        store.current_run_has_task_list().await.unwrap(),
        Some(false)
    );
    assert_eq!(store.current_run_has_plan().await.unwrap(), Some(false));
    let list = store
        .apply_task_command(TaskCommand::Create {
            phase: None,
            tasks: vec![
                TaskSpec {
                    description: "In progress prior".into(),
                    status: TaskStatus::InProgress,
                    failure_reason: None,
                },
                TaskSpec {
                    description: "Pending prior".into(),
                    status: TaskStatus::Pending,
                    failure_reason: None,
                },
            ],
        })
        .await
        .unwrap();
    assert_eq!(store.current_run_has_task_list().await.unwrap(), Some(true));
    store
        .record_premature_stop_gate(PrematureStopGateEvent {
            action: "accepted".into(),
            reason: "budget_exhausted".into(),
            open_pending: 1,
            open_in_progress: 1,
            from_prior_run: false,
            consecutive_reminders: 2,
            total_reminders: 2,
        })
        .await
        .unwrap();
    store
        .finish_run(RunStatus::Completed, Some(answer()), false)
        .await
        .unwrap();

    // Run 2 starts without its own list: it must see Run 1's still-open tasks (including InProgress).
    store.begin(spec(), false).await.unwrap();
    let summary = store.current_run_open_tasks().await.unwrap().unwrap();
    assert!(summary.from_prior_run);
    assert_eq!(summary.list_id.as_deref(), Some(list.id.as_str()));
    assert_eq!(summary.in_progress, 1);
    assert_eq!(summary.pending, 1);
    assert_eq!(summary.examples[0].id, list.tasks[0].id);

    // Updating without specifying `list_id` falls back to Run 1's finished list.
    store
        .apply_task_command(TaskCommand::Update {
            list_id: None,
            updates: vec![
                TaskPatch {
                    id: list.tasks[0].id.clone(),
                    description: None,
                    status: Some(TaskStatus::Completed),
                    failure_reason: None,
                },
                TaskPatch {
                    id: list.tasks[1].id.clone(),
                    description: None,
                    status: Some(TaskStatus::Completed),
                    failure_reason: None,
                },
            ],
        })
        .await
        .unwrap();
    let cleared = store.current_run_open_tasks().await.unwrap().unwrap();
    assert_eq!(cleared.total(), 0);
    assert!(!cleared.from_prior_run);

    let events = db.replay(SESSION, 0).await.unwrap();
    assert!(events.iter().any(|e| {
        e.kind == "premature_stop_gate"
            && e.payload["action"] == "accepted"
            && e.payload["reason"] == "budget_exhausted"
    }));
}
