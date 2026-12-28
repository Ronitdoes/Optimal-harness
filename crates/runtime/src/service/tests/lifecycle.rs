use super::*;

#[tokio::test]
async fn attached_text_is_durable_and_images_require_a_vision_model() {
    use wire::{AttachedPrompt, AttachmentContent, PromptAttachment};

    let scratch = crate::test_scratch();
    let database = Database::open(&scratch.path().join("attachment.sqlite"))
        .await
        .unwrap();
    let key = key();
    database.configure(&key.session, config()).await.unwrap();
    let service = Service::new(database.clone(), true).await.unwrap();
    let image = AttachedPrompt {
        text: String::new(),
        attachments: vec![PromptAttachment {
            name: "pixel.png".into(),
            content: AttachmentContent::Image(concat!(
                "data:image/png;base64,",
                "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jKxQAAAAASUVORK5CYII="
            ).into()),
        }],
    };
    assert!(image.validate().is_ok());
    let error = service
        .start(
            key.clone(),
            Start::Attached {
                prompt: image,
                plan: false,
            },
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("does not accept images"));

    let prompt = AttachedPrompt {
        text: "Review this file.".into(),
        attachments: vec![PromptAttachment {
            name: "notes.txt".into(),
            content: AttachmentContent::Text("Attachment body".into()),
        }],
    };
    service
        .start(
            key.clone(),
            Start::Attached {
                prompt: prompt.clone(),
                plan: true,
            },
        )
        .await
        .unwrap();
    service.runs.close();
    time::timeout(Duration::from_secs(12), service.runs.wait())
        .await
        .unwrap();
    let store = database.attach(&key.session, &key.branch).await.unwrap();
    let mut expected = prompt.message();
    expected.metadata.plan = true;
    assert_eq!(store.history().first(), Some(&expected));
}

#[cfg(feature = "workspace")]
#[tokio::test]
async fn full_control_in_chat_is_independent_of_workspace_access() {
    let scratch = crate::test_scratch();
    let db = scratch.path().join("control.sqlite");
    let mut chat = SessionConfig {
        full_control: true,
        ..config()
    };
    backend::validate(&mut chat, true, &db).await.unwrap();
    let (tools, tracker) = backend::tools_with_tracker(&chat, &db, None, false, None)
        .await
        .unwrap();
    assert!(tools.definitions().is_empty() && tracker.is_none());
    chat.allow_shell = true;
    assert!(backend::validate(&mut chat, true, &db).await.is_err());
    assert!(backend::tools(&chat, &db).await.is_err());
    chat.workspace = scratch.path().display().to_string();
    assert!(backend::validate(&mut chat, true, &db).await.is_err());
}

#[cfg(feature = "workspace")]
#[tokio::test]
async fn plan_mode_creates_read_only_tools_for_a_writable_session() {
    let scratch = crate::test_scratch();
    let workspace = scratch.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let db = scratch.path().join("plan.sqlite");
    let configuration = SessionConfig {
        workspace: workspace
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
        allow_write: true,
        allow_shell: true,
        full_control: true,
        ..config()
    };
    let (planning, _) = backend::tools_with_tracker(&configuration, &db, None, true, None)
        .await
        .unwrap();
    let names: Vec<_> = planning
        .definitions()
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    assert_eq!(
        names,
        [
            "read_file",
            "list_files",
            "search",
            "git_status",
            "git_diff"
        ]
    );
    assert_eq!(planning.approval_scope()["write"], false);
    assert_eq!(planning.approval_scope()["shell"], false);
    assert_eq!(
        planning.approval_scope()["shell_execution"],
        serde_json::Value::Null
    );
    let normal = backend::tools(&configuration, &db).await.unwrap();
    assert_eq!(normal.approval_scope()["write"], true);
    assert_eq!(normal.approval_scope()["shell"], configuration.allow_shell);
    assert_eq!(
        normal
            .definitions()
            .iter()
            .any(|tool| tool.name == "execute_command"),
        configuration.allow_shell
    );
    let projected = backend::with_harness_tools(normal, true, None);
    let offered: Vec<_> = projected
        .definitions()
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    assert!(
        offered
            .iter()
            .all(|name| optimal_core::planning::plan_tool_allowed(name))
    );
    for name in [
        "ask_user",
        "manage_tasks",
        "submit_plan",
        "finish_discussion",
    ] {
        assert!(offered.contains(&name));
    }
    let shell_off = backend::tools(
        &SessionConfig {
            allow_shell: false,
            full_control: false,
            ..configuration.clone()
        },
        &db,
    )
    .await
    .unwrap();
    assert!(
        shell_off
            .definitions()
            .iter()
            .any(|tool| tool.name == "edit_file")
    );
    assert!(
        !shell_off
            .definitions()
            .iter()
            .any(|tool| tool.name == "execute_command")
    );

    let database = Database::open(&db).await.unwrap();
    let key = key();
    database
        .configure(&key.session, configuration.clone())
        .await
        .unwrap();
    let service = Service::new(database.clone(), true).await.unwrap();
    service
        .start(
            key.clone(),
            Start::Plan {
                text: "Write the demo file".into(),
            },
        )
        .await
        .unwrap();
    time::timeout(Duration::from_secs(12), async {
        while service.snapshot(&key).0.active {
            time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    service.start(key.clone(), Start::Retry).await.unwrap();
    service.runs.close();
    time::timeout(Duration::from_secs(12), service.runs.wait())
        .await
        .unwrap();
    assert_eq!(
        service.live.lock().unwrap().branches[&key].activity.state,
        Some(RunState::Completed)
    );
    assert!(!workspace.join("optimal-demo.txt").exists());
    assert!(service.snapshot(&key).0.planning);
    assert_eq!(database.configuration(&key).await.unwrap(), configuration);
    let store = database.attach(&key.session, &key.branch).await.unwrap();
    assert!(store.history().first().is_some_and(|msg| msg.metadata.plan));
    database
        .fork(&key.session, &key.branch, "plan-copy")
        .await
        .unwrap();
    let fork = SessionKey {
        branch: "plan-copy".into(),
        ..key
    };
    let inherited = database.latest_run_spec(&fork).await.unwrap().unwrap();
    assert_eq!(inherited.scope["question_plan_mode"], true);
}

#[cfg(feature = "workspace")]
#[tokio::test]
async fn run_slots_include_pending_approvals_and_shutdown_waits_for_idle() {
    let scratch = crate::test_scratch();
    let harness = Harness::start(&scratch.path().join("service.sqlite"), &instance(&scratch)).await;
    let mut keys = Vec::new();
    for index in 0..=MAX_ACTIVE_RUNS {
        let session = format!("fixture-{index}");
        let workspace = scratch.path().join(&session);
        std::fs::create_dir(&workspace).unwrap();
        command(
            &harness.endpoint,
            Request::Configure {
                session: session.clone(),
                configuration: SessionConfig {
                    workspace: workspace
                        .canonicalize()
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                    allow_write: true,
                    ..config()
                },
            },
        )
        .await
        .unwrap();
        keys.push(SessionKey {
            session,
            branch: "main".into(),
        });
    }
    let prompt = |key: &SessionKey| Request::Start {
        key: key.clone(),
        input: Start::Prompt {
            text: "Write the demo file".into(),
        },
    };
    for key in &keys[..MAX_ACTIVE_RUNS] {
        assert!(matches!(
            command(&harness.endpoint, prompt(key)).await.unwrap(),
            Frame::Accepted
        ));
    }
    time::timeout(Duration::from_secs(8), async {
        while harness.database.pending().await.unwrap().len() != MAX_ACTIVE_RUNS {
            time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("all runs are awaiting approval");

    let excess = &keys[MAX_ACTIVE_RUNS];
    let rejection = command(&harness.endpoint, prompt(excess))
        .await
        .unwrap_err();
    assert!(rejection.to_string().contains("four active runs"));
    assert!(
        harness
            .database
            .replay(&excess.session, 0)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        command(&harness.endpoint, Request::Shutdown)
            .await
            .unwrap_err()
            .to_string()
            .contains("active runs")
    );

    command(
        &harness.endpoint,
        Request::Stop {
            key: keys[0].clone(),
        },
    )
    .await
    .unwrap();
    time::timeout(Duration::from_secs(8), async {
        loop {
            match command(&harness.endpoint, prompt(excess)).await {
                Ok(Frame::Accepted) => break,
                Err(error) if error.to_string().contains("four active runs") => (),
                result => panic!("unexpected result when reusing a run slot: {result:?}"),
            }
            time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("cancellation freed a run slot");

    for key in &keys[1..] {
        command(&harness.endpoint, Request::Stop { key: key.clone() })
            .await
            .unwrap();
    }
    time::timeout(Duration::from_secs(8), async {
        loop {
            match command(&harness.endpoint, Request::Shutdown).await {
                Ok(Frame::Accepted) => break,
                Err(error) if error.to_string().contains("active runs") => (),
                result => panic!("unexpected shutdown result: {result:?}"),
            }
            time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("idle service accepted shutdown");
    time::timeout(Duration::from_secs(8), harness.task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn deleting_a_chat_closes_its_feed_and_removes_it_from_navigation() {
    let dir = tempfile::tempdir().unwrap();
    let harness = Harness::start(&dir.path().join("delete.sqlite"), &instance(&dir)).await;
    harness.configure(config()).await;
    let mut pipe = subscribe(&harness.endpoint, key(), 0).await.unwrap();
    assert!(matches!(
        time::timeout(Duration::from_secs(5), wire::read(&mut pipe))
            .await
            .unwrap()
            .and_then(wire::version)
            .unwrap(),
        Frame::Snapshot { .. }
    ));

    assert!(matches!(
        command(
            &harness.endpoint,
            Request::DeleteSession {
                session: key().session
            }
        )
        .await
        .unwrap(),
        Frame::Accepted
    ));
    assert!(matches!(
        time::timeout(Duration::from_secs(5), wire::read(&mut pipe))
            .await
            .unwrap()
            .and_then(wire::version)
            .unwrap(),
        Frame::SessionUnavailable
    ));
    assert!(matches!(
        command(&harness.endpoint, Request::List).await.unwrap(),
        Frame::Sessions { entries } if entries.is_empty()
    ));
    harness.shutdown().await;
}

#[tokio::test]
async fn automatic_session_title_uses_the_first_saved_prompt() {
    let scratch = tempfile::tempdir().unwrap();
    let db = Database::open(scratch.path().join("titles.sqlite"))
        .await
        .unwrap();
    db.configure("chat-auto-unsent", config()).await.unwrap();
    assert!(db.navigation().await.unwrap().is_empty());
    for session in ["existing-session", "chat-auto-1-1"] {
        db.configure(session, config()).await.unwrap();
        let mut store = db.attach(session, "main").await.unwrap();
        store
            .begin(
                RunSpec {
                    provider: "offline".into(),
                    model: backend::DEMO_MODEL.into(),
                    scope: json!(null),
                    reasoning: Default::default(),
                },
                false,
            )
            .await
            .unwrap();
        store
            .append(vec![
                Message::text(Role::User, "  Explain\n the agent loop "),
                Message::text(Role::User, "A follow-up question"),
            ])
            .await
            .unwrap();
        store
            .finish(
                RunStatus::Completed,
                Some(Message::text(Role::Assistant, "Answer")),
            )
            .await
            .unwrap();
    }
    let entries = db.navigation().await.unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].title.as_deref(), Some("Explain the agent loop"));
    assert_eq!(entries[1].key.session, "existing-session");
    assert_eq!(entries[1].title, None);
}

#[tokio::test]
async fn service_isolates_overlapping_branch_runs_and_controls() {
    let scratch = crate::test_scratch();
    let server = Harness::start(&scratch.path().join("isolated.sqlite"), &instance(&scratch)).await;
    server.configure(config()).await;
    let primary = key();
    let sibling = SessionKey {
        branch: "sibling".into(),
        ..primary.clone()
    };
    command(
        &server.endpoint,
        Request::Fork {
            key: primary.clone(),
            branch: sibling.branch.clone(),
        },
    )
    .await
    .unwrap();

    let mut first_pipe = subscribe(&server.endpoint, primary.clone(), 0)
        .await
        .unwrap();
    let mut second_pipe = subscribe(&server.endpoint, sibling.clone(), 0)
        .await
        .unwrap();
    let mut first_view = Transcript::default();
    let mut second_view = Transcript::default();
    let start = |key, text: &str| {
        command(
            &server.endpoint,
            Request::Start {
                key,
                input: Start::Prompt { text: text.into() },
            },
        )
    };
    let (first, second) = tokio::join!(
        start(primary.clone(), "First branch only"),
        start(sibling.clone(), "Sibling branch only")
    );
    first.unwrap();
    second.unwrap();
    let ((), ()) = tokio::join!(
        until(&mut first_pipe, &mut first_view, |view| view
            .activity
            .active
            && view.preview.is_some()),
        until(&mut second_pipe, &mut second_view, |view| view
            .activity
            .active
            && view.preview.is_some())
    );
    assert_ne!(
        first_view.preview.as_ref().unwrap().id,
        second_view.preview.as_ref().unwrap().id
    );
    assert!(server.database.recover().await.is_err());

    let duplicate = start(primary.clone(), "Duplicate").await.unwrap_err();
    assert!(
        duplicate
            .to_string()
            .contains("this branch already has an active run")
    );
    command(
        &server.endpoint,
        Request::Stop {
            key: primary.clone(),
        },
    )
    .await
    .unwrap();
    let delete = command(
        &server.endpoint,
        Request::DeleteSession {
            session: primary.session.clone(),
        },
    )
    .await
    .unwrap_err();
    assert!(delete.to_string().contains("Stop this chat's run"));
    command(
        &server.endpoint,
        Request::Steer {
            key: sibling.clone(),
            text: "Sibling steering only".into(),
        },
    )
    .await
    .unwrap();

    let ((), ()) = tokio::join!(
        until(&mut first_pipe, &mut first_view, |view| view
            .durable_status
            .as_deref()
            == Some("cancelled")
            && !view.activity.active),
        until(&mut second_pipe, &mut second_view, |view| committed(view)
            && !view.activity.active),
    );
    for (view, expected, absent) in [
        (&first_view, "First branch only", "Sibling branch only"),
        (&second_view, "Sibling branch only", "First branch only"),
    ] {
        assert!(
            view.items
                .iter()
                .any(|row| row.message == Message::text(Role::User, expected))
        );
        assert!(
            !view
                .items
                .iter()
                .any(|row| row.message == Message::text(Role::User, absent))
        );
    }
    assert!(first_view.preview.is_none());
    assert!(
        second_view
            .items
            .iter()
            .any(|row| row.message == Message::text(Role::User, "Sibling steering only"))
    );

    let (first, second) = tokio::join!(
        start(primary.clone(), "Shutdown first"),
        start(sibling, "Shutdown second")
    );
    first.unwrap();
    second.unwrap();
    let database = server.database.clone();
    server.shutdown().await;
    let journal = database.replay(&primary.session, 0).await.unwrap();
    for branch in ["main", "sibling"] {
        assert!(
            journal
                .iter()
                .rev()
                .find(|event| event.branch == branch && event.kind == "run_finished")
                .is_some_and(|event| event.payload == "cancelled")
        );
    }
}
