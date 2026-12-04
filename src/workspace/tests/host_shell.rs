use super::*;

#[tokio::test]
async fn host_shell_writes_to_the_starting_directory_and_reports_missing_commands() {
    let directory = scratch();
    let root = directory.path();
    fs::create_dir(root.join("sub folder")).unwrap();
    let run = workspace(root).start_run();
    for (cwd, expected) in [
        (".", "written.txt"),
        ("sub folder", "sub folder/written.txt"),
    ] {
        let result = result(
            tool(
                &run,
                "execute_command",
                json!({"path":cwd,"command":"echo live>written.txt"}),
            )
            .await,
        );
        assert_eq!(result["execution_mode"], "host");
        assert_eq!(result["working_directory"], cwd);
        assert_eq!(result["exit_code"], 0, "{result}");
        assert!(result.get("copy_scope").is_none());
        assert_eq!(fs::read_to_string(root.join(expected)).unwrap(), "live\r\n");
    }
    let missing = result(
        tool(
            &run,
            "execute_command",
            json!({"path":"sub folder","command":"optimal_missing_command_7731399"}),
        )
        .await,
    );
    assert_ne!(missing["exit_code"], 0);
    assert!(
        missing["stderr"]
            .as_str()
            .unwrap()
            .contains("optimal_missing_command_7731399")
    );
    assert!(missing.get("scope_note").is_none());
    let blocked = Workspace::open(
        root,
        WorkspaceGrant::default(),
        WorkspacePrograms::default(),
    )
    .unwrap()
    .start_run();
    assert_eq!(
        tool(
            &blocked,
            "execute_command",
            json!({"command":"echo blocked"})
        )
        .await,
        ToolOutcome::Denied
    );
}

#[tokio::test]
async fn cancelling_a_host_command_stops_descendants() {
    let directory = scratch();
    let root = directory.path();
    fs::write(
        root.join("hold.cmd"),
        "@echo off\r\nstart \"\" /b cmd.exe /d /c child.cmd\r\n:hold\r\ngoto hold\r\n",
    )
    .unwrap();
    fs::write(root.join("child.cmd"), "@echo off\r\necho partial stdout\r\necho partial stderr 1>&2\r\necho ready>ready.txt\r\n:hold\r\nif not exist release.txt goto hold\r\necho leaking>leaked.txt\r\n").unwrap();
    let run = workspace(root).start_run();
    let command = call(&run, "execute_command", json!({"command":"hold.cmd"}));
    assert!(run.requires_approval(&command));
    let cancel = CancellationToken::new();
    let worker_cancel = cancel.clone();
    let worker = tokio::spawn(async move { run.execute(&command, &worker_cancel).await });
    let ready = tokio::time::timeout(Duration::from_secs(20), async {
        while !root.join("ready.txt").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    cancel.cancel();
    let outcome = tokio::time::timeout(Duration::from_secs(10), worker)
        .await
        .unwrap()
        .unwrap();
    ready.unwrap();
    let ToolOutcome::Interrupted {
        result: Some(result),
    } = outcome
    else {
        panic!("expected interrupted output: {outcome:?}");
    };
    assert_eq!(result["interruption_reason"], "cancelled");
    assert_eq!(result["truncated"], true);
    assert_eq!(result["stdout"].as_str().unwrap().trim(), "partial stdout");
    assert_eq!(result["stderr"].as_str().unwrap().trim(), "partial stderr");
    fs::write(root.join("release.txt"), "released").unwrap();
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(!root.join("leaked.txt").exists());
}

#[tokio::test]
async fn host_path_and_credential_fixture() {
    let Some(root) = std::env::var_os("OPTIMAL_HOST_SHELL_TEST_ROOT") else {
        return;
    };
    let run = workspace(Path::new(&root)).start_run();
    let probe = result(tool(&run, "execute_command", json!({"command":"if defined OPENROUTER_API_KEY (exit /b 51) else (optimal_path_fixture --exact workspace::tests::host_shell::path_executable_fixture)"})).await);
    assert_eq!(probe["exit_code"], 0, "{probe}");
    assert!(
        probe["stdout"].as_str().unwrap().contains("1 passed"),
        "{probe}"
    );
}

#[test]
fn path_executable_fixture() {
    assert!(
        std::env::var_os("OPENROUTER_API_KEY").is_none()
            || std::env::var_os("OPTIMAL_HOST_SHELL_TEST_ROOT").is_none()
    );
}

#[test]
fn host_uses_path_without_inheriting_the_provider_key() {
    let directory = scratch();
    let bin = scratch();
    let test_exe = std::env::current_exe().unwrap();
    fs::copy(&test_exe, bin.path().join("optimal_path_fixture.exe")).unwrap();
    let path = std::env::var_os("PATH").unwrap();
    let search = std::env::join_paths(
        std::iter::once(bin.path().to_owned()).chain(std::env::split_paths(&path)),
    )
    .unwrap();
    let output = Command::new(test_exe)
        .args([
            "--exact",
            "workspace::tests::host_shell::host_path_and_credential_fixture",
        ])
        .env("PATH", search)
        .env("OpenRouter_API_Key", "do-not-inherit-fixture")
        .env("OPTIMAL_HOST_SHELL_TEST_ROOT", directory.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
#[ignore = "requires installed Python launcher, Cargo and Node on the service PATH"]
async fn host_runs_installed_python_cargo_and_node() {
    let directory = scratch();
    let run = workspace(directory.path()).start_run();
    for (command, expected) in [
        ("py --version", "Python "),
        ("cargo --version", "cargo "),
        ("node --version", "v"),
    ] {
        let output = result(tool(&run, "execute_command", json!({"command":command})).await);
        assert_eq!(output["exit_code"], 0, "{command}: {output}");
        assert!(
            output["stdout"].as_str().unwrap().contains(expected),
            "{command}: {output}"
        );
        println!("{command} -> {}", output["stdout"].as_str().unwrap().trim());
    }
}
