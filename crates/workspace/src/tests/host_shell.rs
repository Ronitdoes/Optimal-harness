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
    let probe = result(tool(&run, "execute_command", json!({"command":"if defined OPENROUTER_API_KEY (exit /b 51) else (optimal_path_fixture --exact tests::host_shell::path_executable_fixture)"})).await);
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
            "tests::host_shell::host_path_and_credential_fixture",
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

#[tokio::test]
async fn shell_supports_timeouts_powershell_argv_utf16le_detection_and_log_search() {
    let scratch = scratch();
    let root = scratch.path();
    let run = workspace(root).start_run();

    // M3: elapsed_ms + configurable timeout_seconds
    let fast = result(
        tool(
            &run,
            "execute_command",
            json!({"command": "echo timed_ok", "timeout_seconds": 15}),
        )
        .await,
    );
    assert_eq!(fast["timeout_seconds"], 15);
    assert!(fast["elapsed_ms"].as_u64().is_some());

    let timed_out = tool(
        &run,
        "execute_command",
        json!({"command": "for /L %i in (1,0,2) do @ping -n 2 127.0.0.1 >nul", "timeout_seconds": 1}),
    )
    .await;
    let ToolOutcome::Interrupted {
        result: Some(timeout_res),
    } = timed_out
    else {
        panic!("expected command_timeout: {timed_out:?}");
    };
    assert_eq!(timeout_res["interruption_reason"], "command_timeout");
    assert_eq!(timeout_res["timeout_seconds"], 1);
    assert!(timeout_res["elapsed_ms"].as_u64().unwrap() >= 900);

    // M6 + M7: PowerShell mode preserves inline JSON and writes UTF-8 via Out-File
    let ps = result(
        tool(
            &run,
            "execute_command",
            json!({
                "shell": "powershell",
                "command": r#"$json = '{"productId":"p1","tag":"🧪"}'; Write-Output $json; $json | Out-File ps_out.txt"#,
            }),
        )
        .await,
    );
    assert_eq!(ps["exit_code"], 0, "{ps}");
    assert!(
        ps["stdout"]
            .as_str()
            .unwrap()
            .contains(r#"{"productId":"p1","tag":"🧪"}"#)
    );
    let ps_bytes = fs::read(root.join("ps_out.txt")).unwrap();
    let ps_text = std::str::from_utf8(&ps_bytes).expect("PowerShell Out-File should be UTF-8");
    assert!(
        ps_text.contains(r#"{"productId":"p1","tag":"🧪"}"#),
        "{ps_text}"
    );

    // M6: argv mode passes literal quotes and $ without shell interpretation
    fs::write(
        root.join("echo_args.ps1"),
        "param([string]$a)\r\nWrite-Output \"ARG=$a\"\r\n",
    )
    .unwrap();
    let argv_res = result(
        tool(
            &run,
            "execute_command",
            json!({
                "shell": "argv",
                "program": "powershell.exe",
                "args": ["-NoLogo", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File", "echo_args.ps1", r#"{"k":"$v","space":"a b"}"#],
            }),
        )
        .await,
    );
    assert_eq!(argv_res["exit_code"], 0, "{argv_res}");
    assert!(
        argv_res["stdout"]
            .as_str()
            .unwrap()
            .contains(r#"ARG={"k":"$v","space":"a b"}"#)
    );

    // M7: UTF-16LE auto-detection (with BOM and NUL-interleaved without BOM)
    let bom_utf16: Vec<u8> = std::iter::once(0xfeff_u16)
        .chain("hello-bom 🧪".encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect();
    assert_eq!(
        runner::decode_shell_output(&bom_utf16, false, false),
        "hello-bom 🧪"
    );
    let raw_utf16: Vec<u8> = "hello-raw\r\n"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    assert_eq!(
        runner::decode_shell_output(&raw_utf16, false, false),
        "hello-raw\r\n"
    );

    // M7: regex search inside read_command_output
    let big = result(
        tool(
            &run,
            "execute_command",
            json!({
                "command": "for /L %i in (1,1,2000) do @echo LINE-%i-PADDING-0123456789abcdef0123456789"
            }),
        )
        .await,
    );
    let out_ref = big["command_output_ref"].as_str().unwrap();
    let searched = result(
        tool(
            &run,
            "read_command_output",
            json!({
                "output_ref": out_ref,
                "stream": "stdout",
                "pattern": r"LINE-1999-",
            }),
        )
        .await,
    );
    assert_eq!(searched["matches"].as_array().unwrap().len(), 1);
    assert!(
        searched["matches"][0]
            .as_str()
            .unwrap()
            .contains("LINE-1999-")
    );

    // M7 regression: unicode_output: true must not garble UTF-8/ASCII or PowerShell output,
    // and must handle mixed UTF-8 + cmd /U UTF-16LE streams.
    assert_eq!(
        runner::decode_shell_output(b"Python 3.13.5 (tags/v3.13.5)\r\n", true, false),
        "Python 3.13.5 (tags/v3.13.5)\r\n"
    );
    let mut mixed_odd = b"Python 3.13.5\r\n".to_vec(); // 15 bytes (odd offset)
    mixed_odd.extend(
        "DONE\r\n"
            .encode_utf16()
            .flat_map(u16::to_le_bytes),
    );
    assert_eq!(
        runner::decode_shell_output(&mixed_odd, true, false),
        "Python 3.13.5\r\nDONE\r\n"
    );
    let mut mixed_first_utf16 = "FIRST\r\n"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect::<Vec<_>>();
    mixed_first_utf16.extend_from_slice(b"second-utf8\r\n");
    assert_eq!(
        runner::decode_shell_output(&mixed_first_utf16, true, false),
        "FIRST\r\nsecond-utf8\r\n"
    );
    let cjk_utf16: Vec<u8> = "東京都テスト\r\n"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    assert_eq!(
        runner::decode_shell_output(&cjk_utf16, true, false),
        "東京都テスト\r\n"
    );

    let cmd_ascii_with_unicode_flag = result(
        tool(
            &run,
            "execute_command",
            json!({
                "command": "powershell -NoLogo -NoProfile -Command \"Write-Output 'ASCII-UTF8-OK'\" & echo DONE-UTF16",
                "unicode_output": true,
            }),
        )
        .await,
    );
    let mixed_stdout = cmd_ascii_with_unicode_flag["stdout"].as_str().unwrap();
    assert!(mixed_stdout.contains("ASCII-UTF8-OK"), "{mixed_stdout}");
    assert!(mixed_stdout.contains("DONE-UTF16"), "{mixed_stdout}");

    let ps_with_unicode_flag = result(
        tool(
            &run,
            "execute_command",
            json!({
                "shell": "powershell",
                "command": "Write-Output 'PS-ASCII-CLEAN'",
                "unicode_output": true,
            }),
        )
        .await,
    );
    assert!(
        ps_with_unicode_flag["stdout"]
            .as_str()
            .unwrap()
            .contains("PS-ASCII-CLEAN"),
        "{ps_with_unicode_flag}"
    );
}
