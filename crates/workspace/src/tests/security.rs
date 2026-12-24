use super::*;

#[tokio::test]
async fn separate_runs_can_write_siblings_but_not_the_same_target() {
    let dir = scratch();
    let first = workspace(dir.path()).start_run();
    let second = workspace(dir.path()).start_run();
    for (run, path) in [(&first, "a.txt"), (&second, "b.txt")] {
        result(tool(run, "write_file", json!({"path":path,"content":path})).await);
    }
    let read = result(tool(&second, "read_file", json!({"path":"a.txt"})).await);
    let preview = call(
        &second,
        "delete_file",
        json!({"path":"a.txt","revision":read["revision"],"preview":true}),
    );
    assert!(second.requires_approval(&preview));
    assert_eq!(
        result(second.execute(&preview, &CancellationToken::new()).await)["deleted"],
        false
    );
    assert!(matches!(
        tool(
            &second,
            "write_file",
            json!({"path":"A.txt","content":"wrong"})
        )
        .await,
        ToolOutcome::Failed {
            code: Some(ToolFailureCode::Busy),
            ..
        }
    ));
    assert_eq!(
        fs::read_to_string(dir.path().join("a.txt")).unwrap(),
        "a.txt"
    );
    first.finish_run().await;
    second.finish_run().await;
}

#[test]
fn file_reservations_upgrade_only_after_other_writers_release() {
    let dir = scratch();
    let ws = workspace(dir.path());
    let root = &ws.0.root;
    let a = ws.0.scoped("a.txt").unwrap();
    let b = ws.0.scoped("b.txt").unwrap();
    let mut first = Mutation::default();
    let mut second = Mutation::default();
    first.reserve_files(root, [&a]).unwrap();
    assert!(matches!(
        second.reserve_files(root, [&b, &a]),
        Err(Error::Busy)
    ));
    assert!(second.targets.is_empty());
    second.reserve_files(root, [&b]).unwrap();
    assert!(matches!(first.acquire(root), Err(Error::Busy)));
    assert!(matches!(second.acquire(root), Err(Error::Busy)));
    drop(second);
    first.acquire(root).unwrap();
    assert!(matches!(
        Mutation::default().reserve_files(root, [&b]),
        Err(Error::Busy)
    ));
}

#[test]
fn waiting_writer_rechecks_after_release_or_cancellation() {
    let dir = scratch();
    let ws = workspace(dir.path());
    let root = &ws.0.root;
    let path = ws.0.scoped("item.txt").unwrap();
    for cancel_first in [false, true] {
        let mut owner = Mutation::default();
        owner.reserve_files(root, [&path]).unwrap();
        let cancel = CancellationToken::new();
        let mut writer = Mutation::default();
        let mut owner = Some(owner);
        let result = crate::contention::wait(
            &cancel,
            Error::Cancelled,
            |err| matches!(err, Error::Busy),
            || {
                let attempt = writer.reserve_files(root, [&path]);
                if owner.is_some() {
                    assert!(matches!(attempt, Err(Error::Busy)));
                    if cancel_first {
                        cancel.cancel();
                    }
                    drop(owner.take());
                }
                attempt
            },
        );
        if cancel_first {
            assert!(matches!(result, Err(Error::Cancelled)));
            assert!(writer.targets.is_empty());
        } else {
            result.unwrap();
        }
    }
}

#[tokio::test]
async fn unconfirmed_cleanup_holds_locks_past_finish_run_until_child_exits() {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let directory = scratch();
    let ws = workspace(directory.path());
    let run = ws.start_run();
    let create = json!({"path":"first.txt","content":"needle"});
    result(tool(&run, "write_file", create).await);
    fs::write(
        directory.path().join("child.ps1"),
        r#"
        $end = [DateTime]::UtcNow.AddSeconds(45)
        while (!(Test-Path release.txt) -and [DateTime]::UtcNow -lt $end) {
            Start-Sleep -Milliseconds 50
        }
        Set-Content exited.txt done
        "#,
    )
    .unwrap();
    run.mutation.lock().unwrap().query_only_cleanup = true;
    let failure = ToolOutcome::Failed {
        code: Some(ToolFailureCode::CleanupUnconfirmed),
        message: Error::Cleanup(None).to_string(),
    };
    assert_eq!(
        tool(&run, "execute_command", json!({
            "command": r#"start "" /b powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File child.ps1"#
        })).await,
        failure
    );
    let next = json!({"path":"next.txt","content":"ok"});
    assert_eq!(tool(&run, "write_file", next.clone()).await, failure);
    assert!(!directory.path().join("next.txt").exists());
    assert_eq!(
        result(tool(&run, "read_file", json!({"path":"first.txt"})).await)["lines"][0]["text"],
        "needle"
    );
    let search = result(tool(&run, "search", json!({"pattern":"needle"})).await);
    assert_eq!(search["matches"], json!(["first.txt:1:needle"]));

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buf = [0; 4096];
        assert!(stream.read(&mut buf).unwrap() > 0);
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
            .unwrap();
    });
    let response = result(tool(&run, "http_request", json!({"method":"GET","url":url})).await);
    assert_eq!(response["body"], "ok");
    server.join().unwrap();

    let contender = ws.start_run();
    run.finish_run().await;
    let observer = {
        let state = run.mutation.lock().unwrap();
        assert!(state.lease.is_some());
        assert!(!state.targets.is_empty());
        assert!(!state.pending_jobs[0].is_empty().unwrap());
        assert_eq!(
            state.pending_jobs[0].terminate().unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );
        runner::Job {
            handle: state.pending_jobs[0].handle.try_clone().unwrap(),
        }
    };
    let mutation = Arc::downgrade(&run.mutation);
    drop(run);
    assert_eq!(
        tool(&contender, "write_file", next.clone()).await,
        ToolOutcome::Failed {
            code: Some(ToolFailureCode::Busy),
            message: Error::Busy.to_string(),
        }
    );
    fs::write(directory.path().join("release.txt"), "").unwrap();
    tokio::time::timeout(Duration::from_secs(45), async {
        while mutation.upgrade().is_some() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    assert!(observer.is_empty().unwrap());
    assert!(directory.path().join("exited.txt").exists());
    let fresh = ws.start_run();
    result(tool(&fresh, "write_file", next).await);
    assert_eq!(fs::read(directory.path().join("next.txt")).unwrap(), b"ok");
}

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
        assert!(
            matches!(
                tool(&run, "read_file", json!({"path": path})).await,
                ToolOutcome::Failed {
                    code: Some(ToolFailureCode::PermissionDenied),
                    message,
                    ..
                } if !message.is_empty()
            ),
            "{path}"
        );
    }
    assert!(matches!(
        tool(
            &run,
            "write_file",
            json!({"path":"junction/new.txt", "content":"blocked"})
        )
        .await,
        ToolOutcome::Failed {
            code: Some(ToolFailureCode::PermissionDenied),
            message,
            ..
        } if !message.is_empty()
    ));
    assert!(matches!(
        tool(
            &run,
            "execute_command",
            json!({"path":"junction","command":"dir /a"})
        )
        .await,
        ToolOutcome::Failed {
            code: Some(ToolFailureCode::PermissionDenied),
            message,
            ..
        } if !message.is_empty()
    ));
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
