use super::*;

struct PlanningTools {
    defs: Vec<ToolDefinition>,
    inner: Tools,
}

impl PlanningTools {
    fn new(inner: Tools) -> Self {
        Self {
            defs: vec![
                inner.def[0].clone(),
                optimal_core::planning::manage_tasks_definition(),
                optimal_core::planning::submit_plan_definition(),
                optimal_core::planning::discussion_definition(),
            ],
            inner,
        }
    }
}

impl ToolPolicy for PlanningTools {
    fn authorize<'a>(&'a self, call: &'a ValidatedCall) -> BoxFuture<'a, Decision> {
        self.inner.authorize(call)
    }
}

impl ToolRegistry for PlanningTools {
    fn definitions(&self) -> &[ToolDefinition] {
        &self.defs
    }

    fn supports_parallel(&self, call: &ValidatedCall) -> bool {
        self.inner.supports_parallel(call)
    }

    fn execute<'a>(
        &'a self,
        call: &'a ValidatedCall,
        token: &'a CancellationToken,
    ) -> BoxFuture<'a, ToolOutcome> {
        self.inner.execute(call, token)
    }
}

fn planning_agent<'a>(provider: &'a Provider, tools: &'a PlanningTools) -> Agent<'a> {
    Agent {
        provider,
        tools,
        policy: tools,
        model: MODEL,
        instructions: &[],
        limits: RunLimits::default(),
    }
}

fn mixed_turn(calls: &[(&str, &str, serde_json::Value)]) -> Turn {
    let mut events = Vec::new();
    for (index, (id, name, args)) in calls.iter().enumerate() {
        let index = index as u32;
        events.push(ModelEvent::ToolCallStarted {
            index,
            id: (*id).into(),
            name: (*name).into(),
        });
        events.push(ModelEvent::ToolArgumentsDelta {
            index,
            delta: args.to_string(),
        });
    }
    Turn {
        events,
        finish: FinishReason::ToolCalls,
        hold_open: false,
    }
}

#[tokio::test]
async fn manage_tasks_emits_live_events_mid_batch_and_supports_full_lifecycle() {
    use optimal_core::planning::{MANAGE_TASKS_TOOL, TaskStatus};

    let token = CancellationToken::new();
    let mut inner_blocked = Tools::new(Decision::Allow);
    inner_blocked.blocked_call = Some("blocked-echo");
    let planning_blocked = PlanningTools::new(inner_blocked);
    let provider_blocked = Provider::new([mixed_turn(&[
        (
            "t-create",
            MANAGE_TASKS_TOOL,
            json!({
                "action": "create",
                "phase": "Investigation",
                "tasks": [
                    {"description": "Inspect architecture", "status": "in_progress"},
                    {"description": "Audit persistence"}
                ]
            }),
        ),
        ("blocked-echo", "echo", json!({"text": "wait"})),
    ])]);
    let mut store = MemorySessionStore::default();
    let (_, mut queue) = RunQueue::new();
    let saw_live = Mutex::new(Vec::new());
    let report = planning_agent(&provider_blocked, &planning_blocked)
        .run(
            &mut store,
            &mut queue,
            Some("Investigate".into()),
            &token,
            |event| {
                if let RunEvent::TaskListUpdated(list) = event {
                    saw_live.lock().unwrap().push(list.clone());
                    token.cancel();
                }
            },
        )
        .await;
    assert_eq!(report.state, RunState::Cancelled);
    {
        let captured = saw_live.lock().unwrap();
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0].phase.as_deref(), Some("Investigation"));
        assert_eq!(captured[0].tasks.len(), 2);
        assert_eq!(captured[0].tasks[0].status, TaskStatus::InProgress);
    }
    let persisted = store.task_lists();
    assert_eq!(persisted.len(), 1);
    assert_eq!(persisted[0].tasks[0].status, TaskStatus::Failed);
    assert!(
        persisted[0].tasks[0]
            .failure_reason
            .as_deref()
            .is_some_and(|r| r.contains("cancelled"))
    );

    let tools = PlanningTools::new(Tools::new(Decision::Allow));
    let provider = Provider::new([
        mixed_turn(&[(
            "t1",
            MANAGE_TASKS_TOOL,
            json!({
                "action": "create",
                "phase": "Implementation",
                "tasks": [
                    {"description": "First step", "status": "in_progress"},
                    {"description": "Second step"}
                ]
            }),
        )]),
        mixed_turn(&[(
            "t2",
            MANAGE_TASKS_TOOL,
            json!({
                "action": "add",
                "tasks": [{"description": "Third step", "status": "pending"}]
            }),
        )]),
        mixed_turn(&[(
            "t3",
            MANAGE_TASKS_TOOL,
            json!({
                "action": "update",
                "tasks": [
                    {"id": "t-1-1-1", "status": "completed"},
                    {"id": "t-1-1-2", "status": "failed", "failure_reason": "Missing fixture"},
                    {"id": "t-1-1-3", "description": "Third step revised", "status": "skipped"}
                ]
            }),
        )]),
        mixed_turn(&[
            (
                "t4",
                MANAGE_TASKS_TOOL,
                json!({
                    "action": "reorder",
                    "task_ids": ["t-1-1-3", "t-1-1-1", "t-1-1-2"]
                }),
            ),
            (
                "t5",
                MANAGE_TASKS_TOOL,
                json!({
                    "action": "create",
                    "phase": "Verification",
                    "tasks": [{"description": "Run test suite", "status": "in_progress"}]
                }),
            ),
        ]),
        Turn::stop("Finished."),
        Turn::stop("Finished."),
        Turn::stop("Finished."),
    ]);

    let mut store = MemorySessionStore::default();
    let (_, mut queue) = RunQueue::new();
    let report = planning_agent(&provider, &tools)
        .run(
            &mut store,
            &mut queue,
            Some("Execute".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    assert_eq!(report.state, RunState::Completed);

    let lists = store.task_lists();
    assert_eq!(lists.len(), 2);
    assert_eq!(lists[0].phase.as_deref(), Some("Implementation"));
    assert_eq!(
        lists[0]
            .tasks
            .iter()
            .map(|t| (t.id.as_str(), t.status))
            .collect::<Vec<_>>(),
        [
            ("t-1-1-3", TaskStatus::Skipped),
            ("t-1-1-1", TaskStatus::Completed),
            ("t-1-1-2", TaskStatus::Failed),
        ]
    );
    assert_eq!(lists[0].tasks[0].description, "Third step revised");
    assert_eq!(
        lists[0].tasks[2].failure_reason.as_deref(),
        Some("Missing fixture")
    );
    assert!(lists[0].tasks[0].created_at_ms > 0);
    assert!(lists[0].tasks[0].updated_at_ms >= lists[0].tasks[0].created_at_ms);

    assert_eq!(lists[1].phase.as_deref(), Some("Verification"));
    assert_eq!(lists[1].tasks[0].status, TaskStatus::InProgress);
    assert!(tools.inner.dispatches.lock().unwrap().is_empty());
}

#[tokio::test]
async fn manage_tasks_reorder_preserves_mixed_completed_and_pending_order() {
    use optimal_core::planning::{MANAGE_TASKS_TOOL, TaskStatus};

    let tools = PlanningTools::new(Tools::new(Decision::Allow));
    let provider = Provider::new([
        mixed_turn(&[(
            "t1",
            MANAGE_TASKS_TOOL,
            json!({
                "action": "create",
                "phase": "Mixed",
                "tasks": [
                    {"description": "Completed one", "status": "completed"},
                    {"description": "Completed two", "status": "completed"},
                    {"description": "Completed three", "status": "completed"},
                    {"description": "Pending four", "status": "pending"}
                ]
            }),
        )]),
        mixed_turn(&[(
            "t2",
            MANAGE_TASKS_TOOL,
            json!({
                "action": "reorder",
                "task_ids": ["t-1-1-2", "t-1-1-4", "t-1-1-1", "t-1-1-3"]
            }),
        )]),
        Turn::stop("Reordered."),
        Turn::stop("Reordered."),
        Turn::stop("Reordered."),
    ]);

    let mut store = MemorySessionStore::default();
    let (_, mut queue) = RunQueue::new();
    let report = planning_agent(&provider, &tools)
        .run(
            &mut store,
            &mut queue,
            Some("Reorder".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    assert_eq!(report.state, RunState::Completed);

    let lists = store.task_lists();
    assert_eq!(lists.len(), 1);
    assert_eq!(
        lists[0]
            .tasks
            .iter()
            .map(|t| (t.id.as_str(), t.status))
            .collect::<Vec<_>>(),
        [
            ("t-1-1-2", TaskStatus::Completed),
            ("t-1-1-4", TaskStatus::Pending),
            ("t-1-1-1", TaskStatus::Completed),
            ("t-1-1-3", TaskStatus::Completed),
        ]
    );
}

#[tokio::test]
async fn submit_plan_emits_drafting_and_plan_updated_events() {
    use optimal_core::planning::{PlanStatus, SUBMIT_PLAN_TOOL};

    let tools = PlanningTools::new(Tools::new(Decision::Allow));
    let provider = Provider::new([
        mixed_turn(&[(
            "p1",
            SUBMIT_PLAN_TOOL,
            json!({
                "title": "Inline Task Progress Plan",
                "content": "# Goal\n\nImplement live tasks.",
                "status": "awaiting_approval"
            }),
        )]),
        Turn::stop("Plan ready for approval."),
    ]);

    let mut store = MemorySessionStore::default();
    let (_, mut queue) = RunQueue::new();
    let mut drafting_titles = Vec::new();
    let mut updated_plans = Vec::new();
    let report = planning_agent(&provider, &tools)
        .run(
            &mut store,
            &mut queue,
            Some("Create plan".into()),
            &CancellationToken::new(),
            |event| match event {
                RunEvent::PlanDrafting { title } => {
                    drafting_titles.push(title.map(str::to_owned));
                }
                RunEvent::PlanUpdated(plan) => updated_plans.push(plan.clone()),
                _ => {}
            },
        )
        .await;
    assert_eq!(report.state, RunState::Completed);
    assert_eq!(
        drafting_titles,
        vec![None, Some("Inline Task Progress Plan".to_string())]
    );
    assert_eq!(updated_plans.len(), 1);
    assert_eq!(updated_plans[0].status, PlanStatus::AwaitingApproval);
    assert_eq!(store.plans().len(), 1);
    assert_eq!(store.plans()[0].title, "Inline Task Progress Plan");
    assert!(store.plans()[0].content.contains("Implement live tasks."));
}

#[tokio::test]
async fn premature_stop_with_in_progress_task_continues_and_dispatches_next_turn() {
    use optimal_core::planning::{MANAGE_TASKS_TOOL, TaskStatus};

    let tools = PlanningTools::new(Tools::new(Decision::Allow));
    let provider = Provider::new([
        mixed_turn(&[(
            "t1",
            MANAGE_TASKS_TOOL,
            json!({
                "action": "create",
                "phase": "Plan",
                "tasks": [
                    {"description": "Write plan file", "status": "in_progress"},
                    {"description": "Verify links", "status": "pending"}
                ]
            }),
        )]),
        Turn::stop("I'll write the file next."),
        mixed_turn(&[(
            "t2",
            MANAGE_TASKS_TOOL,
            json!({
                "action": "update",
                "tasks": [
                    {"id": "t-1-1-1", "status": "completed"},
                    {"id": "t-1-1-2", "status": "completed"}
                ]
            }),
        )]),
        Turn::stop("All tasks completed."),
    ]);

    let mut store = MemorySessionStore::default();
    let (_, mut queue) = RunQueue::new();
    let report = planning_agent(&provider, &tools)
        .run(
            &mut store,
            &mut queue,
            Some("Create the plan".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;

    assert_eq!(report.state, RunState::Completed);
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    let reminder_req = serde_json::to_string(&requests[2]).unwrap();
    assert!(reminder_req.contains("2 open task(s) (1 pending, 1 in progress)"));
    assert!(reminder_req.contains("Write plan file"));
    assert!(reminder_req.contains("Verify links"));
    assert!(store.history().iter().any(|msg| msg.role == Role::Assistant
        && msg.content
            == [Content::Text {
                text: "I'll write the file next.".into()
            }]));
    assert_eq!(store.task_lists()[0].tasks[0].status, TaskStatus::Completed);
    assert_eq!(store.task_lists()[0].tasks[1].status, TaskStatus::Completed);
}

#[tokio::test]
async fn premature_stop_with_pending_only_tasks_gates_identically() {
    use optimal_core::planning::{MANAGE_TASKS_TOOL, TaskStatus};

    let tools = PlanningTools::new(Tools::new(Decision::Allow));
    let provider = Provider::new([
        mixed_turn(&[(
            "t1",
            MANAGE_TASKS_TOOL,
            json!({
                "action": "create",
                "tasks": [{"description": "Pending step", "status": "pending"}]
            }),
        )]),
        Turn::stop("Starting now."),
        mixed_turn(&[(
            "t2",
            MANAGE_TASKS_TOOL,
            json!({
                "action": "update",
                "tasks": [{"id": "t-1-1-1", "status": "completed"}]
            }),
        )]),
        Turn::stop("Finished pending step."),
    ]);

    let mut store = MemorySessionStore::default();
    let (_, mut queue) = RunQueue::new();
    let report = planning_agent(&provider, &tools)
        .run(
            &mut store,
            &mut queue,
            Some("Do pending step".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;

    assert_eq!(report.state, RunState::Completed);
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    let reminder_req = serde_json::to_string(&requests[2]).unwrap();
    assert!(reminder_req.contains("1 open task(s) (1 pending, 0 in progress)"));
    assert!(reminder_req.contains("Pending step"));
    assert_eq!(store.task_lists()[0].tasks[0].status, TaskStatus::Completed);
}

#[tokio::test]
async fn premature_stop_does_not_gate_when_all_tasks_are_terminal() {
    use optimal_core::planning::MANAGE_TASKS_TOOL;

    let tools = PlanningTools::new(Tools::new(Decision::Allow));
    let provider = Provider::new([
        mixed_turn(&[(
            "t1",
            MANAGE_TASKS_TOOL,
            json!({
                "action": "create",
                "tasks": [
                    {"description": "Done", "status": "completed"},
                    {"description": "Not needed", "status": "skipped"},
                    {"description": "Blocked", "status": "failed", "failure_reason": "N/A"}
                ]
            }),
        )]),
        Turn::stop("Everything closed."),
    ]);

    let mut store = MemorySessionStore::default();
    let (_, mut queue) = RunQueue::new();
    let report = planning_agent(&provider, &tools)
        .run(
            &mut store,
            &mut queue,
            Some("Run checklist".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;

    assert_eq!(report.state, RunState::Completed);
    assert_eq!(provider.requests.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn premature_stop_does_not_gate_without_a_task_list() {
    let tools = PlanningTools::new(Tools::new(Decision::Allow));
    let provider = Provider::new([Turn::stop("Direct answer.")]);

    let mut store = MemorySessionStore::default();
    let (_, mut queue) = RunQueue::new();
    let report = planning_agent(&provider, &tools)
        .run(
            &mut store,
            &mut queue,
            Some("Quick question".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;

    assert_eq!(report.state, RunState::Completed);
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    assert_eq!(store.history().len(), 2);
}

#[tokio::test]
async fn premature_stop_reminders_are_bounded_and_complete_with_final_text() {
    use optimal_core::planning::MANAGE_TASKS_TOOL;

    let tools = PlanningTools::new(Tools::new(Decision::Allow));
    let provider = Provider::new([
        mixed_turn(&[(
            "t1",
            MANAGE_TASKS_TOOL,
            json!({
                "action": "create",
                "tasks": [{"description": "Deferred task", "status": "pending"}]
            }),
        )]),
        Turn::stop("Stop 1."),
        Turn::stop("Stop 2."),
        Turn::stop("Final deferred answer."),
    ]);

    let mut store = MemorySessionStore::default();
    let (_, mut queue) = RunQueue::new();
    let report = planning_agent(&provider, &tools)
        .run(
            &mut store,
            &mut queue,
            Some("Work".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;

    assert_eq!(report.state, RunState::Completed);
    assert_eq!(provider.requests.lock().unwrap().len(), 4);
    assert_eq!(
        store.history().last().unwrap().content,
        [Content::Text {
            text: "Final deferred answer.".into()
        }]
    );
}

#[tokio::test]
async fn premature_stop_steering_still_supersedes_without_double_append_or_reminder() {
    use optimal_core::planning::{MANAGE_TASKS_TOOL, TaskStatus};
    use std::sync::atomic::AtomicBool;

    let tools = PlanningTools::new(Tools::new(Decision::Allow));
    let provider = Provider::new([
        mixed_turn(&[(
            "t1",
            MANAGE_TASKS_TOOL,
            json!({
                "action": "create",
                "tasks": [{"description": "Initial step", "status": "in_progress"}]
            }),
        )]),
        Turn::stop("I'll continue soon."),
        mixed_turn(&[(
            "t2",
            MANAGE_TASKS_TOOL,
            json!({
                "action": "update",
                "tasks": [{"id": "t-1-1-1", "status": "completed"}]
            }),
        )]),
        Turn::stop("Steered completion."),
    ]);

    let mut store = MemorySessionStore::default();
    let (input, mut queue) = RunQueue::new();
    let steered = AtomicBool::new(false);
    let report = planning_agent(&provider, &tools)
        .run(
            &mut store,
            &mut queue,
            Some("Start".into()),
            &CancellationToken::new(),
            |event| {
                if matches!(
                    event,
                    RunEvent::ModelEnded(ModelOutcome::Finished(FinishReason::Stop))
                ) && !steered.swap(true, Ordering::Relaxed)
                {
                    input
                        .steering
                        .try_send("Actually finish up".into())
                        .unwrap();
                }
            },
        )
        .await;

    assert_eq!(report.state, RunState::Completed);
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    let third_req = serde_json::to_string(&requests[2]).unwrap();
    assert!(third_req.contains("Actually finish up"));
    assert!(!third_req.contains("Your previous response ended with text only"));

    let premature_count = store
        .history()
        .iter()
        .filter(|msg| {
            msg.role == Role::Assistant
                && msg.content
                    == [Content::Text {
                        text: "I'll continue soon.".into(),
                    }]
        })
        .count();
    assert_eq!(premature_count, 1);
    assert_eq!(store.task_lists()[0].tasks[0].status, TaskStatus::Completed);
}

#[tokio::test]
async fn premature_stop_restores_tools_after_text_only_length_recovery() {
    use optimal_core::planning::MANAGE_TASKS_TOOL;

    let tools = PlanningTools::new(Tools::new(Decision::Allow));
    let mut truncated = Turn::stop("Truncated answer");
    truncated.finish = FinishReason::Length;
    let provider = Provider::new([
        mixed_turn(&[(
            "t1",
            MANAGE_TASKS_TOOL,
            json!({
                "action": "create",
                "tasks": [{"description": "Open task", "status": "pending"}]
            }),
        )]),
        truncated,
        Turn::stop("Short recovery answer."),
        mixed_turn(&[(
            "t2",
            MANAGE_TASKS_TOOL,
            json!({
                "action":"update","tasks":[{"id":"t-1-1-1","status":"completed"}]
            }),
        )]),
        Turn::stop("Finished."),
    ]);

    let mut store = MemorySessionStore::default();
    let (_, mut queue) = RunQueue::new();
    let report = planning_agent(&provider, &tools)
        .run(
            &mut store,
            &mut queue,
            Some("Work".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;

    assert_eq!(report.state, RunState::Completed);
    assert_eq!(provider.requests.lock().unwrap().len(), 5);
    assert_eq!(*provider.offered_tools.lock().unwrap(), [4, 4, 0, 4, 4]);
    assert_eq!(
        store.task_lists()[0].tasks[0].status,
        optimal_core::planning::TaskStatus::Completed
    );
}

#[tokio::test]
async fn premature_stop_does_not_gate_unrelated_follow_up_with_prior_open_tasks() {
    use optimal_core::planning::{MANAGE_TASKS_TOOL, TaskStatus};

    let tools = PlanningTools::new(Tools::new(Decision::Allow));
    let provider_run1 = Provider::new([
        mixed_turn(&[(
            "t1",
            MANAGE_TASKS_TOOL,
            json!({
                "action": "create",
                "tasks": [
                    {"description": "Step one", "status": "in_progress"},
                    {"description": "Step two", "status": "pending"}
                ]
            }),
        )]),
        Turn::stop("Stall 1"),
        Turn::stop("Stall 2"),
        Turn::stop("Stall 3"),
    ]);

    let mut store = MemorySessionStore::default();
    let (_, mut queue) = RunQueue::new();
    let report1 = planning_agent(&provider_run1, &tools)
        .run(
            &mut store,
            &mut queue,
            Some("Start work".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    assert_eq!(report1.state, RunState::Completed);
    assert_eq!(
        store.task_lists()[0].tasks[0].status,
        TaskStatus::InProgress
    );
    assert_eq!(store.task_lists()[0].tasks[1].status, TaskStatus::Pending);

    let provider_run2 = Provider::new([Turn::stop("Dev server is running.")]);
    let report2 = planning_agent(&provider_run2, &tools)
        .run(
            &mut store,
            &mut queue,
            Some("start the local dev server".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    assert_eq!(report2.state, RunState::Completed);
    assert_eq!(provider_run2.requests.lock().unwrap().len(), 1);
    assert_eq!(
        store.task_lists()[0].tasks[0].status,
        TaskStatus::InProgress
    );
    assert_eq!(store.task_lists()[0].tasks[1].status, TaskStatus::Pending);
}

#[tokio::test]
async fn premature_stop_uses_trailing_feedback_to_preserve_prompt_prefix() {
    use optimal_core::planning::MANAGE_TASKS_TOOL;

    struct TrailingProvider(Provider);

    impl ModelProvider for TrailingProvider {
        fn name(&self) -> &str {
            self.0.name()
        }
        fn capabilities(&self, model: &str) -> Option<&ModelCapabilities> {
            self.0.capabilities(model)
        }
        fn supports_trailing_feedback(&self) -> bool {
            true
        }
        fn stream<'a>(
            &'a self,
            request: ModelRequest<'a>,
            emit: &'a mut ModelSink<'_>,
        ) -> BoxFuture<'a, Result<FinishReason, ModelError>> {
            self.0.stream(request, emit)
        }
    }

    let tools = PlanningTools::new(Tools::new(Decision::Allow));
    let provider = TrailingProvider(Provider::new([
        mixed_turn(&[(
            "t1",
            MANAGE_TASKS_TOOL,
            json!({
                "action": "create",
                "tasks": [{"description": "Finish work", "status": "in_progress"}]
            }),
        )]),
        Turn::stop("Summary before closing tasks."),
        mixed_turn(&[(
            "t2",
            MANAGE_TASKS_TOOL,
            json!({
                "action": "update",
                "tasks": [{"id": "t-1-1-1", "status": "completed"}]
            }),
        )]),
        Turn::stop("Done."),
    ]));
    let system = [Message::text(Role::System, "Stable system prefix")];
    let agent = Agent {
        provider: &provider,
        tools: &tools,
        policy: &tools,
        model: MODEL,
        instructions: &system,
        limits: RunLimits::default(),
    };
    let mut store = MemorySessionStore::default();
    let (_, mut queue) = RunQueue::new();
    let report = agent
        .run(
            &mut store,
            &mut queue,
            Some("Do work".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    assert_eq!(report.state, RunState::Completed);
    let reqs = provider.0.requests.lock().unwrap();
    assert_eq!(reqs.len(), 4);
    assert_eq!(reqs[2][0], reqs[1][0]);
    assert!(reqs[2].last().is_some_and(|msg| {
        msg.role == Role::System
            && serde_json::to_string(msg)
                .unwrap()
                .contains("Your previous response ended with text only")
    }));
}

#[tokio::test]
async fn premature_stop_supersedes_prior_run_when_new_run_creates_own_list() {
    use optimal_core::planning::{MANAGE_TASKS_TOOL, TaskStatus};

    let tools = PlanningTools::new(Tools::new(Decision::Allow));
    let mut store = MemorySessionStore::default();
    let (_, mut queue) = RunQueue::new();

    let provider1 = Provider::new([
        mixed_turn(&[(
            "t1",
            MANAGE_TASKS_TOOL,
            json!({
                "action": "create",
                "tasks": [{"description": "Abandoned task", "status": "pending"}]
            }),
        )]),
        Turn::stop("Stop 1"),
        Turn::stop("Stop 2"),
        Turn::stop("Stop 3"),
    ]);
    planning_agent(&provider1, &tools)
        .run(
            &mut store,
            &mut queue,
            Some("Old prompt".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await
        .result
        .unwrap();

    let provider2 = Provider::new([
        mixed_turn(&[(
            "t2",
            MANAGE_TASKS_TOOL,
            json!({
                "action": "create",
                "tasks": [{"description": "New task", "status": "completed"}]
            }),
        )]),
        Turn::stop("New task done."),
    ]);
    let report2 = planning_agent(&provider2, &tools)
        .run(
            &mut store,
            &mut queue,
            Some("New prompt".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    assert_eq!(report2.state, RunState::Completed);
    assert_eq!(provider2.requests.lock().unwrap().len(), 2);
    assert_eq!(store.task_lists()[0].tasks[0].status, TaskStatus::Pending);
    assert_eq!(store.task_lists()[1].tasks[0].status, TaskStatus::Completed);
}

#[tokio::test]
async fn premature_stop_consecutive_budget_resets_after_tool_progress() {
    use optimal_core::planning::{MANAGE_TASKS_TOOL, TaskStatus};

    let tools = PlanningTools::new(Tools::new(Decision::Allow));
    let provider = Provider::new([
        mixed_turn(&[(
            "t1",
            MANAGE_TASKS_TOOL,
            json!({
                "action": "create",
                "tasks": [{"description": "Long task", "status": "in_progress"}]
            }),
        )]),
        Turn::stop("Slip 1"),
        Turn::calls(&[("e1", ARGS)]),
        Turn::stop("Slip 2"),
        Turn::calls(&[("e2", ARGS)]),
        Turn::stop("Slip 3 — would have failed under non-resetting budget"),
        mixed_turn(&[(
            "t2",
            MANAGE_TASKS_TOOL,
            json!({
                "action": "update",
                "tasks": [{"id": "t-1-1-1", "status": "completed"}]
            }),
        )]),
        Turn::stop("Truly finished."),
    ]);

    let mut store = MemorySessionStore::default();
    let (_, mut queue) = RunQueue::new();
    let report = planning_agent(&provider, &tools)
        .run(
            &mut store,
            &mut queue,
            Some("Long task".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    assert_eq!(report.state, RunState::Completed);
    assert_eq!(provider.requests.lock().unwrap().len(), 8);
    assert_eq!(store.task_lists()[0].tasks[0].status, TaskStatus::Completed);
}

#[tokio::test]
async fn plan_mode_and_execute_plan_expectations_prevent_premature_stops() {
    use optimal_core::planning::{MANAGE_TASKS_TOOL, SUBMIT_PLAN_TOOL};

    let tools = PlanningTools::new(Tools::new(Decision::Allow));

    let plan_provider = Provider::new([
        Turn::calls(&[("inspect", ARGS)]),
        Turn::stop("Now drafting the plan."),
        mixed_turn(&[(
            "p1",
            SUBMIT_PLAN_TOOL,
            json!({
                "title": "Audit Fix",
                "content": "## Steps\n1. Fix it."
            }),
        )]),
    ]);
    let mut plan_runner = planning_agent(&plan_provider, &tools);
    plan_runner.limits.expect_plan_submission = true;
    let mut store = MemorySessionStore::default();
    let (_, mut queue) = RunQueue::new();
    let report = plan_runner
        .run(
            &mut store,
            &mut queue,
            Some("Plan the fix".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    assert_eq!(report.state, RunState::Completed);
    assert_eq!(plan_provider.requests.lock().unwrap().len(), 3);
    assert_eq!(store.plans().len(), 1);

    let exec_provider = Provider::new(
        std::iter::once(Turn::stop("I will now start the approved plan."))
            .chain((0..4).map(|_| Turn::calls(&[("premature", ARGS)])))
            .chain([
                mixed_turn(&[(
                    "t1",
                    MANAGE_TASKS_TOOL,
                    json!({
                        "action": "create",
                        "tasks": [{"description": "Apply fix", "status": "completed"}]
                    }),
                )]),
                Turn::stop("Approved plan executed."),
            ]),
    );
    let mut exec_runner = planning_agent(&exec_provider, &tools);
    exec_runner.limits.expect_task_list = true;
    let mut store = MemorySessionStore::default();
    let report = exec_runner
        .run(
            &mut store,
            &mut queue,
            Some("Proceed".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    assert_eq!(report.state, RunState::Completed);
    assert_eq!(exec_provider.requests.lock().unwrap().len(), 7);
    assert_eq!(store.task_lists().len(), 1);
}

#[tokio::test]
async fn plan_mode_accepts_explicit_discussion_and_rejects_premature_text() {
    use optimal_core::planning::{FINISH_DISCUSSION, SUBMIT_PLAN_TOOL};
    let tools = PlanningTools::new(Tools::new(Decision::Allow));
    for (turns, ready, expected) in [
        (
            vec![mixed_turn(&[(
                "answer",
                FINISH_DISCUSSION,
                json!({"answer":"The cache is local."}),
            )])],
            false,
            1,
        ),
        (
            vec![
                Turn::stop("I will make a plan."),
                mixed_turn(&[(
                    "ready",
                    SUBMIT_PLAN_TOOL,
                    json!({"title":"Fix","content":"## Change\nFix the cache."}),
                )]),
            ],
            true,
            2,
        ),
        (
            vec![
                mixed_turn(&[(
                    "draft",
                    SUBMIT_PLAN_TOOL,
                    json!({"title":"Draft","content":"Investigating","status":"drafting"}),
                )]),
                Turn::stop("Drafted."),
                mixed_turn(&[(
                    "ready",
                    SUBMIT_PLAN_TOOL,
                    json!({"title":"Fix","content":"## Change\nFix the cache."}),
                )]),
            ],
            true,
            3,
        ),
    ] {
        let provider = Provider::new(turns);
        let mut agent = planning_agent(&provider, &tools);
        agent.limits.expect_plan_submission = true;
        let mut store = MemorySessionStore::default();
        let report = agent
            .run(
                &mut store,
                &mut RunQueue::new().1,
                Some("Review the cache".into()),
                &CancellationToken::new(),
                |_| {},
            )
            .await;
        assert_eq!(report.state, RunState::Completed, "{report:?}");
        assert_eq!(provider.requests.lock().unwrap().len(), expected);
        assert_eq!(
            store
                .plans()
                .iter()
                .any(|p| p.status == optimal_core::planning::PlanStatus::AwaitingApproval),
            ready
        );
        let last = store.history().last().unwrap();
        assert!(
            matches!(last.content.as_slice(),[Content::Text{text}] if text.contains(if ready {"ready for review"} else {"cache is local"}))
        );
    }
}

#[tokio::test]
async fn missing_task_list_and_invalid_plan_submission_have_finite_budgets() {
    use optimal_core::planning::FINISH_DISCUSSION;
    for planning in [false, true] {
        let tools = PlanningTools::new(Tools::new(Decision::Allow));
        let mut turns: Vec<_> = (0..5)
            .map(|_| {
                if planning {
                    mixed_turn(&[
                        ("finish", FINISH_DISCUSSION, json!({"answer":"test"})),
                        ("other", "echo", json!({"text":"test"})),
                    ])
                } else {
                    Turn::calls(&[("premature", ARGS)])
                }
            })
            .collect();
        if !planning {
            turns.push(Turn::stop("No task list was created."));
        }
        let provider = Provider::new(turns);
        let mut runner = planning_agent(&provider, &tools);
        runner.limits.expect_plan_submission = planning;
        runner.limits.expect_task_list = !planning;
        let mut store = MemorySessionStore::default();
        let report = runner
            .run(
                &mut store,
                &mut RunQueue::new().1,
                Some("Proceed".into()),
                &CancellationToken::new(),
                |_| {},
            )
            .await;
        assert!(tools.inner.dispatches.lock().unwrap().is_empty());
        assert!(store.task_lists().is_empty() && store.plans().is_empty());
        if planning {
            assert!(matches!(
                report.result,
                Err(RunError::ToolRecoveryStopped(_))
            ));
            assert_eq!(provider.requests.lock().unwrap().len(), 5);
        } else {
            report.result.unwrap();
            assert_eq!(provider.requests.lock().unwrap().len(), 6);
            assert_eq!(provider.offered_tools.lock().unwrap().last(), Some(&0));
        }
    }
}

#[tokio::test]
async fn cutoff_fallback_does_not_complete_unfinished_tasks_or_dispatch() {
    use optimal_core::planning::{MANAGE_TASKS_TOOL, TaskStatus};
    let tools = PlanningTools::new(Tools::new(Decision::Allow));
    let mut cutoff = Turn::stop("Partial");
    cutoff.finish = FinishReason::Length;
    let provider = Provider::new([
        mixed_turn(&[(
            "tasks",
            MANAGE_TASKS_TOOL,
            json!({"action":"create","tasks":[{"description":"Unfinished","status":"in_progress"}]}),
        )]),
        cutoff,
        Turn::calls(&[("unexpected", ARGS)]),
        Turn::stop("Work remains."),
    ]);
    let mut store = MemorySessionStore::default();
    let report = planning_agent(&provider, &tools)
        .run(
            &mut store,
            &mut RunQueue::new().1,
            Some("Work".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    report.result.unwrap();
    assert_eq!(*provider.offered_tools.lock().unwrap(), [4, 4, 0, 0]);
    assert!(tools.inner.dispatches.lock().unwrap().is_empty());
    assert_eq!(
        store.task_lists()[0].tasks[0].status,
        TaskStatus::InProgress
    );
}

#[tokio::test]
async fn separate_cutoffs_allow_recovery_after_tool_progress() {
    use optimal_core::planning::{MANAGE_TASKS_TOOL, TaskStatus};
    let tools = PlanningTools::new(Tools::new(Decision::Allow));
    let cutoff = || {
        let mut turn = Turn::stop("Partial");
        turn.finish = FinishReason::Length;
        turn
    };
    let provider = Provider::new([
        mixed_turn(&[(
            "tasks",
            MANAGE_TASKS_TOOL,
            json!({"action":"create","tasks":[{"description":"Work","status":"in_progress"}]}),
        )]),
        cutoff(),
        Turn::stop("Work remains."),
        mixed_turn(&[(
            "done",
            MANAGE_TASKS_TOOL,
            json!({"action":"update","tasks":[{"id":"t-1-1-1","status":"completed"}]}),
        )]),
        cutoff(),
        Turn::stop(""),
        Turn::stop("Finished."),
    ]);
    let mut store = MemorySessionStore::default();
    let report = planning_agent(&provider, &tools)
        .run(
            &mut store,
            &mut RunQueue::new().1,
            Some("Work".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    report.result.unwrap();
    assert_eq!(
        *provider.offered_tools.lock().unwrap(),
        [4, 4, 0, 4, 4, 0, 0]
    );
    assert!(
        serde_json::to_string(&provider.requests.lock().unwrap()[6])
            .unwrap()
            .contains("Give a shorter answer")
    );
    assert_eq!(store.task_lists()[0].tasks[0].status, TaskStatus::Completed);
}

#[tokio::test]
async fn pre_tool_task_list_gate_blocks_work_until_created_and_allows_text_or_ask_user() {
    use optimal_core::planning::MANAGE_TASKS_TOOL;

    let text_tools = PlanningTools::new(Tools::new(Decision::Allow));
    let text_provider = Provider::new([Turn::stop("Direct answer.")]);
    let mut text_agent = planning_agent(&text_provider, &text_tools);
    text_agent.limits.expect_task_list_before_tools = true;
    let mut text_store = MemorySessionStore::default();
    let report = text_agent
        .run(
            &mut text_store,
            &mut RunQueue::new().1,
            Some("What is a mutex?".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    assert_eq!(report.state, RunState::Completed, "{report:?}");
    assert!(text_store.task_lists().is_empty());
    assert!(text_tools.inner.dispatches.lock().unwrap().is_empty());

    let work_tools = PlanningTools::new(Tools::new(Decision::Allow));
    let work_provider = Provider::new([
        Turn::calls(&[("early", ARGS)]),
        mixed_turn(&[
            (
                "tasks",
                MANAGE_TASKS_TOOL,
                json!({"action":"create","tasks":[{"description":"Run work","status":"in_progress"}]}),
            ),
            ("bundled", "echo", json!({"text":"allowed"})),
        ]),
        mixed_turn(&[(
            "done",
            MANAGE_TASKS_TOOL,
            json!({"action":"update","tasks":[{"id":"t-1-1-1","status":"completed"}]}),
        )]),
        Turn::stop("Finished."),
    ]);
    let mut work_agent = planning_agent(&work_provider, &work_tools);
    work_agent.limits.expect_task_list_before_tools = true;
    let mut work_store = MemorySessionStore::default();
    let report = work_agent
        .run(
            &mut work_store,
            &mut RunQueue::new().1,
            Some("Fix the bug".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    assert_eq!(report.state, RunState::Completed, "{report:?}");
    assert_eq!(work_store.task_lists().len(), 1);
    assert_eq!(work_tools.inner.dispatches.lock().unwrap().len(), 1);
    {
        let requests = work_provider.requests.lock().unwrap();
        assert!(
            serde_json::to_string(&requests[1])
                .unwrap()
                .contains("Create a task list before calling work tools.")
        );
    }

    let mut ask_tools = PlanningTools::new(Tools::new(Decision::Allow));
    ask_tools.defs.push(optimal_core::questions::definition());
    let ask_provider = Provider::new([mixed_turn(&[(
        "ask",
        optimal_core::questions::ASK_USER,
        json!({"questions":[{"id":"q1","title":"Which target?","kind":"free_text","required":true}]}),
    )])]);
    let mut ask_agent = planning_agent(&ask_provider, &ask_tools);
    ask_agent.limits.expect_task_list_before_tools = true;
    let mut ask_store = MemorySessionStore::default();
    let report = ask_agent
        .run(
            &mut ask_store,
            &mut RunQueue::new().1,
            Some("Change it".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    assert!(matches!(
        report.result,
        Err(RunError::Session(ref err))
            if err.0.contains("User questions require a durable session")
    ));
    assert_eq!(ask_provider.requests.lock().unwrap().len(), 1);
    assert!(ask_store.task_lists().is_empty());
}

#[tokio::test]
async fn plan_mode_pre_tool_task_list_gate_allows_finish_discussion_and_submit_plan_alone() {
    use optimal_core::planning::{FINISH_DISCUSSION, MANAGE_TASKS_TOOL, SUBMIT_PLAN_TOOL};

    for (call_name, call_args, expects_plan) in [
        (
            FINISH_DISCUSSION,
            json!({"answer":"The cache is local."}),
            false,
        ),
        (
            SUBMIT_PLAN_TOOL,
            json!({"title":"Small plan","content":"## Changes\nUpdate docs."}),
            true,
        ),
    ] {
        let tools = PlanningTools::new(Tools::new(Decision::Allow));
        let provider = Provider::new([mixed_turn(&[("done", call_name, call_args)])]);
        let mut agent = planning_agent(&provider, &tools);
        agent.limits.expect_plan_submission = true;
        agent.limits.expect_task_list_before_tools = true;
        let mut store = MemorySessionStore::default();
        let report = agent
            .run(
                &mut store,
                &mut RunQueue::new().1,
                Some("Plan request".into()),
                &CancellationToken::new(),
                |_| {},
            )
            .await;
        assert_eq!(report.state, RunState::Completed, "{report:?}");
        assert!(store.task_lists().is_empty());
        assert_eq!(!store.plans().is_empty(), expects_plan);
    }

    let tools = PlanningTools::new(Tools::new(Decision::Allow));
    let provider = Provider::new([
        Turn::calls(&[("inspect-early", ARGS)]),
        mixed_turn(&[(
            "tasks",
            MANAGE_TASKS_TOOL,
            json!({"action":"create","tasks":[{"description":"Inspect files","status":"in_progress"}]}),
        )]),
        Turn::calls(&[("inspect-ok", ARGS)]),
        mixed_turn(&[(
            "done",
            MANAGE_TASKS_TOOL,
            json!({"action":"update","tasks":[{"id":"t-1-1-1","status":"completed"}]}),
        )]),
        mixed_turn(&[(
            "plan",
            SUBMIT_PLAN_TOOL,
            json!({"title":"Plan","content":"## Steps\nDone."}),
        )]),
    ]);
    let mut agent = planning_agent(&provider, &tools);
    agent.limits.expect_plan_submission = true;
    agent.limits.expect_task_list_before_tools = true;
    let mut store = MemorySessionStore::default();
    let report = agent
        .run(
            &mut store,
            &mut RunQueue::new().1,
            Some("Investigate".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    assert_eq!(report.state, RunState::Completed, "{report:?}");
    assert_eq!(store.task_lists().len(), 1);
    assert_eq!(tools.inner.dispatches.lock().unwrap().len(), 1);
    assert!(
        serde_json::to_string(&provider.requests.lock().unwrap()[1])
            .unwrap()
            .contains("Create an investigation task list before calling inspection tools.")
    );
}

#[tokio::test]
async fn pre_tool_task_list_gate_does_not_deadlock_without_manage_tasks_tool() {
    let tools = Tools::new(Decision::Allow);
    let provider = Provider::new([Turn::calls(&[("ok", ARGS)]), Turn::stop("Done.")]);
    let agent = Agent {
        provider: &provider,
        tools: &tools,
        policy: &tools,
        model: MODEL,
        instructions: &[],
        limits: RunLimits {
            expect_task_list_before_tools: true,
            ..RunLimits::default()
        },
    };
    let mut store = MemorySessionStore::default();
    let report = agent
        .run(
            &mut store,
            &mut RunQueue::new().1,
            Some("Work".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    assert_eq!(report.state, RunState::Completed, "{report:?}");
    assert_eq!(tools.dispatches.lock().unwrap().len(), 1);
}
