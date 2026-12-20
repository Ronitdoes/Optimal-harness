use super::*;
use crate::Workspace;
use optimal_core::{
    model::ToolCall,
    tools::{Decision, ToolDefinition, ToolPolicy, ToolRegistry},
};
use std::fs;

#[test]
fn supervisor_entry() {
    if std::env::var_os("OPTIMAL_TEST_WORKER").is_some() {
        std::process::exit(if run_command_supervisor().is_ok() {
            0
        } else {
            1
        });
    }
}

fn definition() -> ToolDefinition {
    crate::definitions::definitions()
        .into_iter()
        .find(|d| d.name == "execute_command")
        .unwrap()
}

fn issued(args: Value) -> ToolCall {
    ToolCall {
        id: "test".into(),
        name: "execute_command".into(),
        arguments: args.to_string(),
    }
}

fn call(args: Value) -> ValidatedCall {
    definition().validate(&issued(args)).unwrap()
}

fn project() -> (tempfile::TempDir, Workspace) {
    let dir = tempfile::tempdir().unwrap();
    let ws = Workspace::open_with_permissions(
        &dir.path().canonicalize().unwrap(),
        true,
        cfg!(target_os = "linux"),
    )
    .unwrap();
    (dir, ws)
}

fn run(ws: &Workspace, args: Value) -> Value {
    let outcome = execute(&ws.root, &call(args), &CancellationToken::new());
    let ToolOutcome::Success { result } = outcome else {
        panic!("{outcome:?}")
    };
    result
}

#[tokio::test]
async fn command_grants_and_validation() {
    let (dir, ws) = project();
    let c = call(json!({"shell":" SH ", "command":"touch forbidden"}));
    assert_eq!(c.arguments()["shell"], "sh");
    assert!(ws.requires_approval(&c));
    assert!(!ws.supports_parallel(&c));
    assert_eq!(
        ws.authorize(&c).await == Decision::Allow,
        cfg!(target_os = "linux")
    );
    let edit = Workspace::open_with_edits(&dir.path().canonicalize().unwrap(), true).unwrap();
    assert_eq!(
        edit.execute(&c, &CancellationToken::new()).await,
        ToolOutcome::Denied
    );
    let protected = call(json!({"command":"cat .env"}));
    assert_eq!(ws.authorize(&protected).await, Decision::Deny);
    assert!(!dir.path().join("forbidden").exists());
    #[cfg(target_os = "linux")]
    {
        let approved = call(json!({"program":"printf","args":["%s", "approved"]}));
        let outcome = ws.execute(&approved, &CancellationToken::new()).await;
        assert!(
            matches!(outcome, ToolOutcome::Success { result } if result["stdout"] == "approved")
        );
    }
    for args in [
        json!({}),
        json!({"program":"ls","command":"ls"}),
        json!({"shell":"argv","command":"ls"}),
        json!({"shell":"sh","program":"ls"}),
        json!({"command":"ls","args":[]}),
        json!({"program":"ls","args":["\0"]}),
        json!({"command":"ls","unicode_output":true}),
        json!({"command":"ls","timeout_seconds":601}),
        json!({"command":"ls","timeout_seconds":0}),
    ] {
        assert!(
            definition().validate(&issued(args.clone())).is_err(),
            "{args}"
        );
    }
    let error = definition()
        .validate(&issued(json!({"shell":"cmd","command":"ls"})))
        .unwrap_err()
        .to_string();
    assert!(error.contains("sh, argv") && !error.contains("Windows"));
}

#[test]
fn literal_argv_shell_working_directory_and_output() {
    let (dir, ws) = project();
    fs::create_dir(dir.path().join("a b")).unwrap();
    let text = "a b \"$HOME\" ' $(echo boom) ;";
    let result = run(&ws, json!({"program":"printf","args":["%s",text]}));
    assert_eq!(result["stdout"], text);
    let result = run(
        &ws,
        json!({"command":"printf '%s' \"${OPTIMAL_TEST_WORKER-unset}\"; echo done > check; echo warn >&2; exit 7","path":"a b"}),
    );
    assert_eq!(result["stdout"], "unset");
    assert_eq!(result["stderr"], "warn\n");
    assert_eq!(result["exit_code"], 7);
    assert!(dir.path().join("a b/check").exists());
    for path in ["..", "/"] {
        assert!(matches!(
            execute(
                &ws.root,
                &call(json!({"command":"exit 0","path":path})),
                &CancellationToken::new()
            ),
            ToolOutcome::Failed { .. }
        ));
    }
    let result = run(
        &ws,
        json!({"command":"head -c 200000 /dev/zero; head -c 200000 /dev/zero >&2"}),
    );
    assert_eq!(result["stdout"].as_str().unwrap().len(), CAP);
    assert_eq!(result["stderr"].as_str().unwrap().len(), CAP);
    assert_eq!(result["truncated"], true);
}

fn wait_pid(dir: &tempfile::TempDir) -> i32 {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(s) = fs::read_to_string(dir.path().join("pid"))
            && let Ok(pid) = s.trim().parse()
        {
            return pid;
        }
        assert!(Instant::now() < end, "command did not start");
        thread::sleep(TICK);
    }
}

fn gone(pid: i32) {
    assert!(pid > 1);
    assert_eq!(unsafe { libc::kill(pid, 0) }, -1, "surviving pid {pid}");
    assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
}

const TREE: &str = "sleep 30 & echo $! > pid; wait";

#[test]
fn timeout_and_cancellation_reap_descendants_before_unlock() {
    let (dir, ws) = project();
    let outcome = execute(
        &ws.root,
        &call(json!({"command":TREE,"timeout_seconds":1})),
        &CancellationToken::new(),
    );
    assert!(
        matches!(
            outcome,
            ToolOutcome::Failed {
                code: Some(Code::CommandTimeout),
                ..
            }
        ),
        "{outcome:?}"
    );
    gone(wait_pid(&dir));
    fs::remove_file(dir.path().join("pid")).unwrap();
    let cancel = CancellationToken::new();
    thread::scope(|scope| {
        let handle = scope.spawn(|| execute(&ws.root, &call(json!({"command":TREE})), &cancel));
        let pid = wait_pid(&dir);
        assert!(publish::lease(&ws.root).is_err());
        cancel.cancel();
        let outcome = handle.join().unwrap();
        assert!(
            matches!(outcome, ToolOutcome::Interrupted { .. }),
            "{outcome:?}"
        );
        gone(pid);
    });
    assert!(publish::lease(&ws.root).is_ok());
}

#[test]
fn missing_supervisor_acknowledgement_locks_reopened_project() {
    let (dir, ws) = project();
    let lease = publish::lease(&ws.root).unwrap();
    let (worker, socket) = start(&ws.root.directory, &lease).unwrap();
    drop(socket);
    let outcome = finish(worker, lease, Err(io::ErrorKind::UnexpectedEof.into()));
    assert!(matches!(
        outcome,
        ToolOutcome::Failed {
            code: Some(Code::CleanupUnconfirmed),
            ..
        }
    ));
    let reopened = Workspace::open_with_edits(&dir.path().canonicalize().unwrap(), true).unwrap();
    assert!(publish::lease(&reopened.root).is_err());
}

#[test]
fn desktop_disconnect_stops_command_and_retains_lease_until_cleanup() {
    let (dir, ws) = project();
    let lease = publish::lease(&ws.root).unwrap();
    let (mut worker, mut socket) = start(&ws.root.directory, &lease).unwrap();
    drop(lease);
    writeln!(socket, "{}", json!({"command":TREE})).unwrap();
    let pid = wait_pid(&dir);
    assert!(publish::lease(&ws.root).is_err());
    drop(socket);
    worker.wait().unwrap();
    gone(pid);
    assert!(publish::lease(&ws.root).is_ok());
}

#[test]
fn successful_exit_cleans_up_background_child() {
    let (dir, ws) = project();
    run(&ws, json!({"command":"sleep 30 & echo $! > pid"}));
    gone(wait_pid(&dir));
}

#[test]
fn detached_fixture() {
    if std::env::var_os("OPTIMAL_DETACH_FIXTURE").is_none() {
        return;
    }
    assert!(unsafe { libc::setsid() } > 0);
    fs::write("pid", std::process::id().to_string()).unwrap();
    // Allow a native probe to retire an escaped fixture without signalling
    // a numeric PID that might have been reused.
    let end = Instant::now() + Duration::from_secs(10);
    while Instant::now() < end && !std::path::Path::new("retire").exists() {
        thread::sleep(TICK);
    }
}

fn detached_request(redirect_streams: bool) -> ValidatedCall {
    let redirect = if redirect_streams {
        "</dev/null >/dev/null 2>&1"
    } else {
        ""
    };
    let script = format!(
        r#"OPTIMAL_DETACH_FIXTURE=1 "$1" --exact unix::command::tests::detached_fixture {redirect} & while [ ! -s pid ]; do sleep 0.01; done"#
    );
    call(
        json!({"program":"/bin/sh","args":["-c",script,"sh",std::env::current_exe().unwrap()], "timeout_seconds":5}),
    )
}

#[test]
fn command_marker_survives_stdio_redirection_until_exit() {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", "exec sleep 5 </dev/null >/dev/null 2>&1"]);
    let marker = watch_descendants(&mut cmd).unwrap();
    let mut child = cmd.spawn().unwrap();
    drop(cmd);
    let before = check_descendants(&marker);
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(before.is_err());
    check_descendants(&marker).unwrap();
}

#[cfg(target_os = "macos")]
#[test]
fn macos_detached_command_qualification() {
    let (dir, ws) = project();
    let outcome = execute(&ws.root, &detached_request(true), &CancellationToken::new());
    let pid = wait_pid(&dir);
    assert!(pid > 1);
    if unsafe { libc::kill(pid, 0) } == 0 {
        retire_fixture(&dir, pid);
        assert!(
            matches!(
                outcome,
                ToolOutcome::Failed {
                    code: Some(Code::CleanupUnconfirmed),
                    ..
                }
            ),
            "{outcome:?}"
        );
        assert!(publish::lease(&ws.root).is_err());
        eprintln!(
            "BLOCKED: a detached command survived with redirected streams. Outcome {outcome:?}"
        );
        assert!(
            std::env::var("OPTIMAL_REQUIRE_MACOS_COMMAND_CLEANUP").as_deref() != Ok("1"),
            "Cannot promote macOS while a detached command survives."
        );
        assert!(
            Workspace::open_with_permissions(&dir.path().canonicalize().unwrap(), true, true)
                .is_err()
        );
    } else {
        gone(pid);
        assert!(
            matches!(outcome, ToolOutcome::Success { .. }),
            "{outcome:?}"
        );
        assert!(publish::lease(&ws.root).is_ok());
    }
}

#[cfg(not(target_os = "linux"))]
fn retire_fixture(dir: &tempfile::TempDir, pid: i32) {
    fs::write(dir.path().join("retire"), []).unwrap();
    let end = Instant::now() + Duration::from_secs(3);
    while Instant::now() < end && unsafe { libc::kill(pid, 0) } == 0 {
        thread::sleep(TICK);
    }
    gone(pid);
}

#[test]
fn escaped_session_is_reaped_or_blocks_later_writes() {
    let (dir, ws) = project();
    let request = detached_request(cfg!(target_os = "linux"));
    let result = execute(&ws.root, &request, &CancellationToken::new());
    let pid = wait_pid(&dir);
    #[cfg(target_os = "linux")]
    {
        gone(pid);
        assert!(matches!(result, ToolOutcome::Success { .. }), "{result:?}");
        assert!(publish::lease(&ws.root).is_ok());
    }
    #[cfg(not(target_os = "linux"))]
    {
        retire_fixture(&dir, pid);
        assert!(
            matches!(
                result,
                ToolOutcome::Failed {
                    code: Some(Code::CleanupUnconfirmed),
                    ..
                }
            ),
            "{result:?}"
        );
        assert!(publish::lease(&ws.root).is_err());
    }
}
