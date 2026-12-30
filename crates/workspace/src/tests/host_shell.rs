use super::*;

#[tokio::test]
async fn a_second_agent_can_finish_a_command_while_powershell_is_still_running() {
    let dir = scratch();
    let first = workspace(dir.path()).start_run();
    let second = workspace(dir.path()).start_run();
    let state = first.mutation.clone();
    let cancel = CancellationToken::new();
    let child = cancel.child_token();
    let _guard = cancel.clone().drop_guard();
    let (ready, mut output) = tokio::sync::mpsc::channel(1);
    let task = tokio::spawn(async move {
        let query = call(
            &first,
            "execute_command",
            json!({
                "shell":"powershell","command":"Write-Output ready; Start-Sleep -Seconds 30"
            }),
        );
        let signal = |stdout: &str, _: &str| {
            if stdout.contains("ready") {
                let _ = ready.try_send(());
            }
        };
        first
            .execute_with_output(&query, &child, Some(&signal))
            .await
    });
    tokio::time::timeout(Duration::from_secs(10), async {
        while state.lock().unwrap().file_lease.is_none() {
            assert!(!task.is_finished());
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("PowerShell did not acquire a shared workspace lease");
    let probe = async || {
        let response = tokio::time::timeout(
            Duration::from_secs(10),
            tool(&second, "execute_command", json!({"command":"ver"})),
        )
        .await
        .expect("second agent blocked behind the running PowerShell command");
        assert_eq!(result(response)["exit_code"], 0);
        assert!(!task.is_finished());
    };
    probe().await;
    output
        .recv()
        .await
        .expect("PowerShell exited before reporting readiness");
    probe().await;
    cancel.cancel();
    let stopped = tokio::time::timeout(Duration::from_secs(8), task)
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(stopped, ToolOutcome::Interrupted { .. }),
        "{stopped:?}"
    );
    assert!(!second.mutation.lock().unwrap().shell_ran);
}

#[tokio::test]
async fn diagnostics_share_the_workspace_without_claiming_shell_changes() {
    let dir = scratch();
    let ws = workspace(dir.path());
    let writer = ws.start_run();
    let reader = workspace(dir.path()).start_run();
    result(
        tool(
            &writer,
            "write_file",
            json!({"path":"item.txt","content":"first"}),
        )
        .await,
    );
    let query = call(
        &reader,
        "execute_command",
        json!({"shell":"powershell","command":"[Environment]::OSVersion.VersionString; Get-Location"}),
    );
    assert!(reader.requires_approval(&query));
    let output = result(reader.execute(&query, &CancellationToken::new()).await);
    assert!(output["stdout"].as_str().unwrap().contains("Windows"));
    assert!(!reader.mutation.lock().unwrap().shell_ran);
    writer.finish_run().await;
    let mut next = Mutation::default();
    next.acquire(&ws.0.root).unwrap();
}

#[tokio::test]
async fn powershell_preserves_native_exit_codes_with_stderr_and_pipelines() {
    let directory = scratch();
    let run = workspace(directory.path()).start_run();
    let ok = result(
        tool(
            &run,
            "execute_command",
            json!({
                "shell": "powershell",
                "command": "cmd /c \"echo stderr-marker 1>&2 & exit /b 0\" 2>&1 | Select-Object -Last 1"
            }),
        )
        .await,
    );
    assert_eq!(ok["exit_code"], 0, "{ok}");
    let failed = result(
        tool(
            &run,
            "execute_command",
            json!({
                "shell": "powershell",
                "command": "cmd /c \"echo fail-marker 1>&2 & exit /b 7\""
            }),
        )
        .await,
    );
    assert_eq!(failed["exit_code"], 7, "{failed}");
}

#[tokio::test]
async fn powershell_timeout_keeps_partial_output_written_before_the_deadline() {
    let scratch = scratch();
    let root = scratch.path();
    let run = workspace(root).start_run();
    let timed_out = tool(
        &run,
        "execute_command",
        json!({
            "shell": "powershell",
            "command": "Write-Output 'before'; Start-Sleep -Seconds 5",
            "timeout_seconds": 1
        }),
    )
    .await;
    let ToolOutcome::Interrupted {
        result: Some(timeout_res),
    } = timed_out
    else {
        panic!("expected command_timeout: {timed_out:?}");
    };
    assert_eq!(timeout_res["interruption_reason"], "command_timeout");
    println!(
        "small elapsed={} stdout=[{}] stderr=[{}]",
        timeout_res["elapsed_ms"],
        timeout_res["stdout"].as_str().unwrap_or(""),
        timeout_res["stderr"].as_str().unwrap_or("")
    );

    let burst = tool(
        &run,
        "execute_command",
        json!({
            "shell": "powershell",
            "command": "1..4000 | ForEach-Object { Write-Output \"burst-line-$_\" }; Start-Sleep -Seconds 60",
            "timeout_seconds": 25
        }),
    )
    .await;
    let ToolOutcome::Interrupted {
        result: Some(burst_res),
    } = burst
    else {
        panic!("expected command_timeout: {burst:?}");
    };
    let text = burst_res["stdout"].as_str().unwrap_or("");
    println!(
        "burst elapsed={} bytes={} lines={} tail=[{}]",
        burst_res["elapsed_ms"],
        text.len(),
        text.lines().count(),
        text.lines().last().unwrap_or("")
    );
    assert_eq!(burst_res["interruption_reason"], "command_timeout");
    assert_eq!(burst_res["truncated"], true);
    assert!(
        !text.is_empty(),
        "expected partial stdout before timeout, got empty output: {burst_res}"
    );
    assert!(
        text.contains("burst-line-1"),
        "expected burst prefix in partial stdout: {text}"
    );
    let output_limit = burst_res["output_limit_bytes"]
        .as_u64()
        .unwrap_or(crate::runner::OUTPUT_LIMIT as u64) as usize;
    assert!(text.len() <= output_limit);
}

#[tokio::test]
async fn shell_selectors_are_canonical_before_approval_and_execution() {
    let directory = scratch();
    let run = workspace(directory.path()).start_run();
    for name in ["execute_command", "bg_process"] {
        for (input, expected) in [
            (" CMD.EXE ", "cmd"),
            ("PowerShell.exe", "powershell"),
            ("PWSH", "pwsh"),
            ("Argv", "argv"),
        ] {
            let mut args = json!({"shell":input});
            if name == "bg_process" {
                args["action"] = json!("start");
            }
            let validated = call(&run, name, args);
            assert_eq!(validated.arguments()["shell"], expected);
        }
        let definition = run
            .definitions()
            .iter()
            .find(|tool| tool.name == name)
            .unwrap();
        for invalid in ["bash", "cmd /c", "argv.exe", "C:/other/powershell.exe", ""] {
            let error = definition
                .validate(&optimal_core::model::ToolCall {
                    id: "invalid".into(),
                    name: name.into(),
                    arguments: json!({"shell":invalid}).to_string(),
                })
                .unwrap_err();
            assert!(error.to_string().contains("interpreter"));
        }
    }
    let mut cases = vec![
        (" CMD.EXE ", "echo selector_ok"),
        ("PowerShell.EXE", "Write-Output selector_ok"),
    ];
    if std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .any(|dir| dir.is_absolute() && dir.join("pwsh.exe").is_file())
    {
        cases.push((
            "PwSh.exe",
            "if ($PSVersionTable.PSEdition -eq 'Core') { Write-Output selector_ok }",
        ));
    }
    for (shell, command) in cases {
        let outcome = tool(
            &run,
            "execute_command",
            json!({"shell":shell, "command":command}),
        )
        .await;
        let output = match outcome {
            ToolOutcome::Success { result } | ToolOutcome::Applied { result } => result,
            other => panic!("{shell} {command}: {other:?}"),
        };
        assert_eq!(output["exit_code"], 0, "{shell} {command}: {output}");
        assert_eq!(output["stdout"].as_str().unwrap().trim(), "selector_ok");
    }
}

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
    let probe = result(tool(&run, "execute_command", json!({"command":"if defined OPENROUTER_API_KEY (exit /b 51) else (optimal_path_fixture --exact windows::tests::host_shell::path_executable_fixture)"})).await);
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
            "windows::tests::host_shell::host_path_and_credential_fixture",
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

    for bad_timeout in [0, 601] {
        let outcome = tool(
            &run,
            "execute_command",
            json!({"command": "echo nope", "timeout_seconds": bad_timeout}),
        )
        .await;
        assert!(
            matches!(
                outcome,
                ToolOutcome::Failed {
                    code: Some(ToolFailureCode::InvalidTimeout),
                    ref message
                } if message.contains("1") && message.contains("600")
            ),
            "expected InvalidTimeout for {bad_timeout}, got {outcome:?}"
        );
    }
    let exec_def = run
        .definitions()
        .iter()
        .find(|def| def.name == "execute_command")
        .unwrap();
    assert!(exec_def.description.contains("1–600"));
    assert!(exec_def.description.contains("240"));
    assert!(exec_def.description.contains("non-ASCII"));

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
        !ps["stderr"]
            .as_str()
            .unwrap_or_default()
            .contains("#< CLIXML"),
        "unexpected PowerShell CLIXML noise on stderr: {ps}"
    );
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

    assert_eq!(
        runner::decode_shell_output(b"Python 3.13.5 (tags/v3.13.5)\r\n", true, false),
        "Python 3.13.5 (tags/v3.13.5)\r\n"
    );
    let mut mixed_odd = b"Python 3.13.5\r\n".to_vec();
    mixed_odd.extend("DONE\r\n".encode_utf16().flat_map(u16::to_le_bytes));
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

#[tokio::test]
async fn shell_preserves_native_grouping_batch_redirection_and_unicode() {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    let scratch = scratch();
    let workspace = workspace(scratch.path());
    let run = workspace.start_run();
    fs::write(
        scratch.path().join("child script.cmd"),
        "@echo off\r\necho child\r\n1>&2 echo stderr\r\nexit /b 0\r\n",
    )
    .unwrap();
    fs::write(scratch.path().join("parent script.cmd"), concat!(
        "@echo off\r\n",
        "call \"child script.cmd\" >\"nested result.txt\" 2>&1\r\n",
        "if errorlevel 1 exit /b 3\r\n",
        "for /f \"delims=\" %%L in ('type \"nested result.txt\" 2^>nul') do @echo nested=%%L\r\n",
        "exit /b 17\r\n",
    )).unwrap();

    let program = runner::system32().unwrap().join("cmd.exe");
    let tail =
        r#"(for %c in (alpha beta) do @echo %c) & echo TAIL_ONCE & call "parent script.cmd""#;
    let line = runner::command_line(&program, runner::Arguments::Cmd(tail, false)).unwrap();
    assert_eq!(
        String::from_utf16(&line).unwrap(),
        format!("\"{}\" /D /S /C \"{tail}\"\0", program.display())
    );
    let output = result(tool(&run, "execute_command", json!({"command":tail})).await);
    assert_eq!(output["exit_code"], 17);
    assert_eq!(
        output["stdout"],
        "alpha\r\nbeta\r\nTAIL_ONCE \r\nnested=child\r\nnested=stderr\r\n"
    );
    assert_eq!(output["stderr"], "");
    assert!(scratch.path().join("nested result.txt").is_file());
    let native = Command::new(program)
        .current_dir(scratch.path())
        .creation_flags(CREATE_NO_WINDOW)
        .args(["/D", "/S", "/C"])
        .raw_arg(format!("\"{tail}\""))
        .output()
        .unwrap();
    assert_eq!(native.status.code(), Some(17));
    assert_eq!(native.stdout, output["stdout"].as_str().unwrap().as_bytes());
    assert_eq!(native.stderr, output["stderr"].as_str().unwrap().as_bytes());
    fs::remove_file(scratch.path().join("nested result.txt")).unwrap();

    let unicode = result(
        tool(
            &run,
            "execute_command",
            json!({
                "command":"(echo café 東京 🧪) & (1>&2 echo café 東京 🧪)", "unicode_output":true,
            }),
        )
        .await,
    );
    assert_eq!(
        unicode["stdout"].as_str().unwrap().trim_end(),
        "café 東京 🧪"
    );
    assert_eq!(
        unicode["stderr"].as_str().unwrap().trim_end(),
        "café 東京 🧪"
    );
    assert_eq!(
        runner::decode_shell_output(&[b'a', 0, 0x3e, 0xd8, 0xea], true, true),
        "a"
    );
}

#[tokio::test]
async fn shell_output_pages_reconstruct_both_streams_and_expire_with_the_run() {
    let scratch = scratch();
    let run = workspace(scratch.path()).start_run();
    let outcome = result(
        tool(
            &run,
            "execute_command",
            json!({
                "command":"for /L %i in (1,1,1800) do @(echo Aé東京🧪& 1>&2 echo Bé東京🧪)",
                "unicode_output":true
            }),
        )
        .await,
    );
    assert_eq!(outcome["exit_code"], 0);
    assert_eq!(outcome["truncated"], true);
    assert_eq!(outcome["capture_truncated"], false);
    let reference = outcome["command_output_ref"].as_str().unwrap();
    for (stream, line) in [("stdout", "Aé東京🧪\r\n"), ("stderr", "Bé東京🧪\r\n")] {
        let mut text = outcome[stream].as_str().unwrap().to_owned();
        let mut next = outcome[format!("{stream}_next_offset")].as_u64();
        assert_eq!(next, Some(text.len() as u64));
        while let Some(offset) = next {
            let page = result(
                tool(
                    &run,
                    "read_command_output",
                    json!({
                        "output_ref":reference, "stream":stream, "offset":offset, "max_bytes":2047
                    }),
                )
                .await,
            );
            text.push_str(page["text"].as_str().unwrap());
            next = page["next_offset"].as_u64();
        }
        assert_eq!(text, line.repeat(1800));
    }
    let capped = result(
        tool(
            &run,
            "execute_command",
            json!({
                "command": "(for /L %i in (1,1,40000) do @echo 012345678901234567890123456789) & echo done>after-big.txt"
            }),
        )
        .await,
    );
    assert_eq!(capped["capture_truncated"], true);
    assert_eq!(capped["exit_code"], 0);
    assert_eq!(
        fs::read_to_string(scratch.path().join("after-big.txt"))
            .unwrap()
            .trim(),
        "done"
    );
    let page = result(
        tool(
            &run,
            "read_command_output",
            json!({
                "output_ref":capped["command_output_ref"], "stream":"stdout", "offset":1032192, "max_bytes": 16384
            }),
        )
        .await,
    );
    assert_eq!(page["text"].as_str().unwrap().len(), 16384);
    assert_eq!(page["capture_truncated"], true);
    run.finish_run().await;
    assert!(matches!(
        tool(
            &run,
            "read_command_output",
            json!({
                "output_ref":reference, "stream":"stdout"
            })
        )
        .await,
        ToolOutcome::Failed {
            code: Some(ToolFailureCode::NotFound),
            ..
        }
    ));
}

#[tokio::test]
async fn argv_cmd_echo_powershell_stderr_and_non_git_error_work() {
    let dir = scratch();
    let non_git = match std::env::var_os("OPTIMAL_TEST_SCRATCH_ROOT") {
        Some(root) => tempfile::tempdir_in(root).unwrap(),
        None => tempfile::tempdir().unwrap(),
    };
    let run = workspace(dir.path()).start_run();

    let argv_cmd = result(
        tool(
            &run,
            "execute_command",
            json!({
                "shell": "argv",
                "program": "cmd.exe",
                "args": ["/c", "echo", "argv-simple"],
            }),
        )
        .await,
    );
    assert_eq!(argv_cmd["exit_code"], 0, "{argv_cmd}");
    assert_eq!(argv_cmd["succeeded"], true, "{argv_cmd}");
    assert!(
        argv_cmd["stdout"].as_str().unwrap().contains("argv-simple"),
        "{argv_cmd}"
    );

    let ps = result(
        tool(
            &run,
            "execute_command",
            json!({
                "shell": "powershell",
                "command": "Write-Error 'probe-error'; Write-Output 'probe-out'",
            }),
        )
        .await,
    );
    assert_eq!(ps["exit_code"], 0, "{ps}");
    assert_eq!(ps["succeeded"], true, "{ps}");
    assert!(ps["stdout"].as_str().unwrap().contains("probe-out"), "{ps}");
    let stderr = ps["stderr"].as_str().unwrap();
    assert!(!stderr.contains("OutputEncoding"), "{stderr}");
    assert!(!stderr.contains("ProgressPreference"), "{stderr}");
    assert!(!stderr.contains("LASTEXITCODE"), "{stderr}");
    assert!(stderr.contains("probe-error"), "{stderr}");

    match tool(&run, "git_status", json!({"path": non_git.path()})).await {
        ToolOutcome::Failed {
            code: Some(ToolFailureCode::GitFailed),
            message,
        } => assert!(message.contains("not inside a Git repository"), "{message}"),
        other => panic!("expected non-git error: {other:?}"),
    }
}
