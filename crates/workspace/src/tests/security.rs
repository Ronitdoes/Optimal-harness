use super::*;

#[tokio::test]
async fn full_control_skips_manual_approval_with_local_paths() {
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
    assert_eq!(full.authorize(&protected).await, Decision::Allow);
    assert_ne!(normal.approval_scope(), full.approval_scope());
}

#[tokio::test]
async fn workspace_paths_reject_links_junctions_and_streams() {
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
