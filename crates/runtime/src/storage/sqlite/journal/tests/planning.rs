use super::*;

#[cfg(feature = "service")]
#[tokio::test]
async fn planning_state_persists_across_reopen_isolates_turns_and_forks_and_deletes() {
    use optimal_core::planning::{
        PlanAction, PlanCommand, PlanStatus, TaskCommand, TaskSpec, TaskStatus,
    };

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("planning.db");
    let db = Database::open(&path).await.unwrap();
    let mut main = db.attach(SESSION, "main").await.unwrap();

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

    assert_eq!(
        db.plan_objective(plan1.run_id).await.unwrap(),
        "/plan design feature"
    );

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
    let inherited = db.latest_run_spec(&sk("forked")).await.unwrap().unwrap();
    assert_eq!(inherited.model, spec().model);
    assert_eq!(inherited.scope, spec().scope);
    assert_eq!(
        rejected_fork.feedback.as_deref(),
        Some("Not needed on fork")
    );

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
    use optimal_core::planning::{PlanCommand, PlanStatus, TaskCommand, TaskSpec, TaskStatus};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("reconcile.db");
    let db = Database::open(&path).await.unwrap();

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
    use optimal_core::planning::{TaskCommand, TaskSpec, TaskStatus};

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
    assert_eq!(saved.tasks[0].status, TaskStatus::Completed);
    assert_eq!(saved.tasks[1].status, TaskStatus::Completed);
    assert!(saved.tasks[1].failure_reason.is_none());
    assert_eq!(saved.tasks[2].status, TaskStatus::Pending);
}

#[cfg(feature = "service")]
#[tokio::test]
async fn a_later_run_can_correct_a_finished_runs_task_list() {
    use optimal_core::planning::{TaskCommand, TaskPatch, TaskSpec, TaskStatus};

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
    use optimal_core::planning::{TaskCommand, TaskSpec, TaskStatus};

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

    let interleaved = vec![
        created.tasks[2].id.clone(),
        created.tasks[0].id.clone(),
        created.tasks[1].id.clone(),
    ];
    let reordered2 = store
        .apply_task_command(TaskCommand::Reorder {
            list_id: None,
            task_ids: interleaved.clone(),
        })
        .await
        .unwrap();
    let actual2: Vec<String> = reordered2.tasks.iter().map(|t| t.id.clone()).collect();
    assert_eq!(actual2, interleaved);
}

#[tokio::test]
async fn current_run_open_tasks_counts_filters_caps_and_updates_in_sqlite() {
    use optimal_core::planning::{
        OPEN_TASK_EXAMPLE_LIMIT, TaskCommand, TaskPatch, TaskSpec, TaskStatus,
    };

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
    use optimal_core::planning::{TaskCommand, TaskPatch, TaskSpec, TaskStatus};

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

    store.begin(spec(), false).await.unwrap();
    let summary = store.current_run_open_tasks().await.unwrap().unwrap();
    assert!(summary.from_prior_run);
    assert_eq!(summary.list_id.as_deref(), Some(list.id.as_str()));
    assert_eq!(summary.in_progress, 1);
    assert_eq!(summary.pending, 1);
    assert_eq!(summary.examples[0].id, list.tasks[0].id);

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

    let added = store
        .apply_task_command(TaskCommand::Add {
            list_id: None,
            tasks: vec![TaskSpec {
                description: "Added without list_id".into(),
                status: TaskStatus::Pending,
                failure_reason: None,
            }],
        })
        .await
        .expect("add without list_id targets the previous list");
    assert_eq!(added.tasks.len(), 3);
    let reversed: Vec<String> = added
        .tasks
        .iter()
        .rev()
        .map(|task| task.id.clone())
        .collect();
    let reordered = store
        .apply_task_command(TaskCommand::Reorder {
            list_id: None,
            task_ids: reversed.clone(),
        })
        .await
        .expect("reorder without list_id targets the previous list");
    let actual: Vec<String> = reordered.tasks.iter().map(|task| task.id.clone()).collect();
    assert_eq!(actual, reversed);

    let events = db.replay(SESSION, 0).await.unwrap();
    assert!(events.iter().any(|e| {
        e.kind == "premature_stop_gate"
            && e.payload["action"] == "accepted"
            && e.payload["reason"] == "budget_exhausted"
    }));
}
