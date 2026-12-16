use super::*;

#[tokio::test]
async fn full_control_skips_manual_approval_but_respects_protected_paths() {
    let directory = scratch();
    let normal = workspace(directory.path()).start_run();
    let full = Workspace::open(
        directory.path(),
        WorkspaceGrant {
            allow_write: true,
            allow_shell: true,
            full_control: true,
            protected_paths: vec!["protected.txt".into()],
            ..Default::default()
        },
        WorkspacePrograms::default(),
    )
    .unwrap()
    .start_run();
    for (name, args) in [
        (
            "write_file",
            json!({"path":"ordinary.txt", "content":"fixture"}),
        ),
        ("execute_command", json!({"command":"echo fixture"})),
    ] {
        let operation = call(&full, name, args);
        assert!(normal.requires_approval(&operation));
        assert!(!full.requires_approval(&operation));
        assert_eq!(full.authorize(&operation).await, Decision::Allow);
    }
    let protected = call(
        &full,
        "write_file",
        json!({"path":"protected.txt","content":"fixture"}),
    );
    assert_eq!(full.authorize(&protected).await, Decision::Deny);
    assert_ne!(normal.approval_scope(), full.approval_scope());
}

#[cfg(feature = "persistence")]
#[tokio::test]
async fn workspace_excludes_its_session_database_and_sidecars() {
    let scratch = scratch();
    let path = scratch.path();
    let database = path.join("conversation.sqlite");
    for suffix in ["", "-wal", "-shm", "-journal", ".runner.lock"] {
        fs::write(path.join(format!("conversation.sqlite{suffix}")), "private").unwrap();
    }
    let mut grant = WorkspaceGrant {
        allow_shell: true,
        ..Default::default()
    };
    grant.protect_database(path, &database).unwrap();
    fs::write(path.join("ordinary.txt"), "visible fixture").unwrap();
    let run = Workspace::open(path, grant, WorkspacePrograms::default())
        .unwrap()
        .start_run();
    assert_eq!(
        tool(&run, "read_file", json!({"path":"conversation.sqlite"})).await,
        ToolOutcome::Denied
    );
    assert_eq!(
        tool(&run, "read_file", json!({"path":"conversation.sqlite-wal"})).await,
        ToolOutcome::Denied
    );
    let listing = result(tool(&run, "list_files", json!({})).await);
    assert_eq!(
        listing["entries"],
        json!([{"path":"ordinary.txt","kind":"file"}])
    );
    let shell = result(
        tool(
            &run,
            "execute_command",
            json!({"command":"type ordinary.txt"}),
        )
        .await,
    );
    assert_eq!(shell["exit_code"], 0, "{shell}");
    assert_eq!(
        shell["stdout"].as_str().unwrap().trim(),
        "visible fixture",
        "{shell}"
    );
    let protected = isolated_command(&run, ".", "type conversation.sqlite").unwrap();
    assert_eq!(protected["stdout"], "", "{protected}");
    assert_ne!(protected["exit_code"], 0, "{protected}");
}

#[tokio::test]
async fn protected_file_and_git_history_never_reach_client_store_or_model() {
    let scratch = scratch();
    let path = scratch.path();
    const MARKER: &str = "PHASE2_SECRET_79867cbc4555";
    git(path, &["init", "-q"]);
    fs::write(path.join("protected.txt"), format!("{MARKER}\n")).unwrap();
    fs::write(path.join("ordinary.txt"), "baseline\n").unwrap();
    git(path, &["add", "."]);
    git(path, &["commit", "-qm", "fixture baseline"]);
    fs::write(path.join("protected.txt"), format!("modified {MARKER}\n")).unwrap();
    fs::write(path.join("ordinary.txt"), "PHASE2_VISIBLE\n").unwrap();
    git(path, &["add", "protected.txt", "ordinary.txt"]);
    git(path, &["gc", "--quiet"]);
    let run = workspace(path).start_run();
    let read = result(tool(&run, "read_file", json!({"path":"ordinary.txt"})).await);
    result(tool(&run, "propose_edit", json!({"path":"ordinary.txt", "revision":read["revision"], "old_text":"PHASE2_VISIBLE", "new_text":"PHASE2_VISIBLE overlaid"})).await);
    let script = Script::new(vec![
        ("read_file", json!({"path":"PROTECTED.txt"})),
        ("read_file", json!({"path":"ordinary.txt"})),
        ("search", json!({"pattern":"PHASE2_"})),
        (
            "search",
            json!({"pattern":"protected|ordinary","mode":"filename"}),
        ),
        ("git_diff", json!({})),
        (
            "apply_patch",
            json!({"command": "(if exist protected.txt exit /b 11) & (if exist .git\\HEAD exit /b 12) & type ordinary.txt"}),
        ),
    ]);
    let mut client = Vec::new();
    let mut store = MemorySessionStore::default();
    let (_, mut queue) = RunQueue::new();
    let report = script
        .agent(&run, &ApproveFixture(&run))
        .run(
            &mut store,
            &mut queue,
            Some("Inspect this workspace.".into()),
            &CancellationToken::new(),
            |event| {
                if let RunEvent::ToolResult { result, .. } = event {
                    client.push(result.clone())
                }
            },
        )
        .await;
    assert_eq!(report.state, RunState::Completed, "{report:?}");
    assert_eq!(client[0]["status"], "denied");
    for value in &client[1..] {
        assert_eq!(value["status"], "success", "{value}");
        assert!(
            value.to_string().contains(if value == &client[3] {
                "ordinary.txt"
            } else {
                "PHASE2_VISIBLE"
            }),
            "{value}"
        );
    }
    assert!(!client[3].to_string().contains("protected.txt"));
    assert!(!client[4].to_string().contains("protected.txt"));
    assert_eq!(client[5]["result"]["exit_code"], 0, "{}", client[5]);
    for channel in [
        serde_json::to_string(&client).unwrap(),
        serde_json::to_string(store.history()).unwrap(),
        script.contexts.lock().unwrap().join("\n"),
    ] {
        assert!(!channel.contains(MARKER));
        assert!(channel.contains("PHASE2_VISIBLE"));
    }

    // Reparse points in the copied subtree still fail closed.
    junction(&path.join("audit-link"), &path.join(".git"));
    let restricted = workspace(path).start_run();
    assert!(matches!(
        isolated_command(&restricted, ".", "type ordinary.txt"),
        Err(Error::ReparseInSnapshot(_))
    ));
    assert_eq!(
        result(tool(&restricted, "read_file", json!({"path":"ordinary.txt"})).await)["lines"][0]["text"],
        "PHASE2_VISIBLE"
    );
}

#[tokio::test]
async fn workspace_paths_reject_links_junctions_traversal_and_streams() {
    let scratch = scratch();
    let path = scratch.path().join("repo");
    let outside = scratch.path().join("outside");
    fs::create_dir(&path).unwrap();
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("secret.txt"), "outside bytes").unwrap();
    fs::hard_link(outside.join("secret.txt"), path.join("hard.txt")).unwrap();
    junction(&path.join("junction"), &outside);
    let run = workspace(&path).start_run();
    for path in [
        "../outside/secret.txt",
        "hard.txt",
        "junction/secret.txt",
        "ordinary.txt:stream",
    ] {
        assert_eq!(
            tool(&run, "read_file", json!({"path":path})).await,
            ToolOutcome::Denied,
            "{path}"
        );
    }
    assert_eq!(
        tool(
            &run,
            "write_file",
            json!({"path":"junction/new.txt", "content":"blocked"})
        )
        .await,
        ToolOutcome::Denied
    );
    assert_eq!(
        tool(
            &run,
            "execute_command",
            json!({"path":"junction","command":"dir /a"})
        )
        .await,
        ToolOutcome::Denied
    );
    assert!(!outside.join("new.txt").exists());
}

#[tokio::test]
async fn aliases_share_the_mutation_lock_through_cancelled_runner_cleanup() {
    let scratch = scratch();
    let path = scratch.path().join("repo");
    let alias = scratch.path().join("alias");
    fs::create_dir(&path).unwrap();
    junction(&alias, &path);
    fs::write(path.join("ordinary.txt"), "read while busy\n").unwrap();
    fs::write(path.join("hold.cmd"), "@echo off\r\n:hold\r\ngoto hold\r\n").unwrap();
    let first = workspace(&path).start_run();
    let second_workspace = workspace(&alias);
    let second = second_workspace.start_run();
    let mutation = first.mutation.clone();
    let cancel = CancellationToken::new();
    let task_cancel = cancel.clone();
    let task = tokio::spawn(async move {
        let script = Script::new(vec![("execute_command", json!({"command":"hold.cmd"}))]);
        let (_, mut queue) = RunQueue::new();
        script
            .agent(&first, &ApproveFixture(&first))
            .run(
                &mut MemorySessionStore::default(),
                &mut queue,
                Some("Hold this test open.".into()),
                &task_cancel,
                |event| {
                    if matches!(event, RunEvent::State(RunState::Cancelled)) {
                        assert!(matches!(
                            Mutation::default().acquire(&second_workspace.0.root),
                            Err(Error::Busy)
                        ));
                    }
                },
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while mutation.lock().unwrap().lease.is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let read = result(tool(&second, "read_file", json!({"path":"ordinary.txt"})).await);
    assert_eq!(read["lines"][0]["text"], "read while busy");
    let create = json!({"path":"second.txt", "content":"after cleanup"});
    assert_eq!(
        tool(&second, "write_file", create.clone()).await,
        ToolOutcome::Failed {
            message: Error::Busy.to_string(),
            code: Some(ToolFailureCode::Busy),
        }
    );
    assert!(!task.is_finished());
    cancel.cancel();
    let report = tokio::time::timeout(Duration::from_secs(8), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(report.state, RunState::Cancelled);
    assert_eq!(
        result(tool(&second, "write_file", create).await)["edit"],
        "applied"
    );
    assert_eq!(fs::read(path.join("second.txt")).unwrap(), b"after cleanup");
}
