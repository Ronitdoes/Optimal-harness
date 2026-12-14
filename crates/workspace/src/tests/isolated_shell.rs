use super::*;

#[test]
fn appcontainer_can_run_cmd_and_capture_output() {
    let cancel = CancellationToken::new();
    let sandbox = runner::Sandbox::new().unwrap();
    let output = sandbox
        .run(
            None,
            &runner::system32().unwrap().join("cmd.exe"),
            runner::Arguments::Cmd(
                "echo restricted & echo diagnostic 1>&2 & echo test>out.txt",
                false,
            ),
            &[],
            &[],
            &cancel,
            std::time::Duration::from_secs(5),
            runner::OUTPUT_LIMIT,
        )
        .unwrap();
    assert_eq!(output.code, Some(0));
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "restricted");
    assert_eq!(String::from_utf8_lossy(&output.stderr).trim(), "diagnostic");
    assert_eq!(fs::read(sandbox.work.join("out.txt")).unwrap(), b"test\r\n");
    fs::write(
        sandbox.work.join("script.cmd"),
        "@echo off\r\necho batch worked\r\nexit /b 17\r\n",
    )
    .unwrap();
    let output = sandbox
        .run(
            None,
            &runner::system32().unwrap().join("cmd.exe"),
            runner::Arguments::Cmd("script.cmd", false),
            &[],
            &[],
            &cancel,
            Duration::from_secs(5),
            runner::OUTPUT_LIMIT,
        )
        .unwrap();
    assert_eq!(output.code, Some(17));
    assert_eq!(output.stdout, b"batch worked\r\n");
    let environment = sandbox
        .run(
            None,
            &runner::system32().unwrap().join("cmd.exe"),
            runner::Arguments::Cmd("set", false),
            &[],
            &[],
            &cancel,
            Duration::from_secs(5),
            runner::OUTPUT_LIMIT,
        )
        .unwrap();
    let names: Vec<_> = String::from_utf8_lossy(&environment.stdout)
        .lines()
        .filter_map(|entry| {
            entry
                .split_once('=')
                .map(|(name, _)| name.to_ascii_lowercase())
        })
        .collect();
    assert!(names.contains(&"path".to_owned()), "{names:?}");
    assert!(names.contains(&"temp".to_owned()), "{names:?}");
    assert!(names.contains(&"comspec".to_owned()), "{names:?}");
}

#[test]
fn shell_native_listing_fixture() {
    if !Path::new("root-only.txt").is_file() && !Path::new("nested-only.txt").is_file() {
        return;
    }
    let mut entries: Vec<_> = fs::read_dir(".")
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    entries.sort();
    for name in entries {
        println!("NATIVE {}", name.to_str().unwrap());
    }
    let current = std::env::current_dir().unwrap();
    let volume = current.ancestors().last().unwrap();
    let available = unsafe {
        windows_sys::Win32::Storage::FileSystem::GetVolumeInformationW(
            paths::wide(volume).as_ptr(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            0,
        )
    } != 0;
    if !available {
        println!("Volume metadata: {}", io::Error::last_os_error());
    }
}

#[tokio::test]
async fn host_shell_and_isolated_native_reads_can_enumerate_their_working_directories() {
    let directory = scratch();
    let root = directory.path();
    for path in ["nested", "target"] {
        fs::create_dir(root.join(path)).unwrap();
    }
    for path in [
        "root-only.txt",
        "nested/nested-only.txt",
        "protected.txt",
        "target/omitted.txt",
    ] {
        fs::write(root.join(path), "fixture").unwrap();
    }
    let run = workspace(root).start_run();
    for (path, prefix, expected) in [
        (".", "", "root-only.txt"),
        (".", r"cd nested && ", "nested-only.txt"),
        ("nested", "", "nested-only.txt"),
    ] {
        let probe = result(
            tool(
                &run,
                "execute_command",
                json!({"path":path,"command":format!("{prefix}dir /b .")}),
            )
            .await,
        );
        assert_eq!(probe["exit_code"], 0, "{probe}");
        assert_eq!(probe["execution_mode"], "host");
        assert_eq!(probe["working_directory"], path);
        assert!(probe.get("copy_scope").is_none());
        let listing = probe["stdout"].as_str().unwrap();
        assert!(listing.lines().any(|line| line == expected), "{probe}");
        if expected == "root-only.txt" {
            assert!(listing.contains("protected.txt") && listing.contains("target"));
        }
        let files = result(
            tool(
                &run,
                "list_files",
                json!({"path": if prefix.is_empty() { path } else { "nested" }}),
            )
            .await,
        );
        let entries = files["entries"].as_array().unwrap();
        assert!(
            entries
                .iter()
                .any(|entry| entry["path"].as_str().unwrap().ends_with(expected))
        );
        assert!(!entries.iter().any(|entry| entry["path"] == "protected.txt"));
        if expected == "root-only.txt" {
            assert!(
                entries
                    .iter()
                    .any(|entry| entry["path"] == "target" && entry["copy_status"] == "excluded")
            );
        }
    }

    let mut sandbox = runner::Sandbox::new().unwrap();
    fs::create_dir(sandbox.work.join("nested")).unwrap();
    fs::write(sandbox.work.join("root-only.txt"), "fixture").unwrap();
    fs::write(sandbox.work.join("nested/nested-only.txt"), "fixture").unwrap();
    let executable = sandbox.temp.join("listing.exe");
    fs::copy(std::env::current_exe().unwrap(), &executable).unwrap();
    for (path, expected) in [(".", "root-only.txt"), ("nested", "nested-only.txt")] {
        if path != "." {
            sandbox.work = sandbox.work.join(path);
        }
        let native = sandbox
            .run(
                None,
                &executable,
                runner::Arguments::Argv(&[
                    "--exact".into(),
                    "tests::isolated_shell::shell_native_listing_fixture".into(),
                    "--nocapture".into(),
                ]),
                &[],
                &[],
                &CancellationToken::new(),
                Duration::from_secs(20),
                runner::OUTPUT_LIMIT,
            )
            .unwrap();
        assert_eq!(
            native.code,
            Some(0),
            "{}\n{}",
            String::from_utf8_lossy(&native.stdout),
            String::from_utf8_lossy(&native.stderr)
        );
        let listing = String::from_utf8(native.stdout).unwrap();
        println!("Native probe for {path}: {listing}");
        assert!(
            listing
                .lines()
                .any(|line| line == format!("NATIVE {expected}")),
            "{listing}"
        );
    }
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

#[cfg(feature = "service")]
#[tokio::test]
async fn plan_command_reads_copy_and_cannot_write_copy_files() {
    let scratch = scratch();
    let root = scratch.path();
    fs::create_dir(root.join("src")).unwrap();
    let live = root.join("src").join("note.txt");
    fs::write(&live, "original").unwrap();
    let run = Workspace::open_granted(
        root,
        WorkspaceGrant {
            allow_shell: true,
            ..WorkspaceGrant::default()
        },
        WorkspacePrograms::default(),
        true,
    )
    .unwrap()
    .start_run();
    let inspection = result(
        tool(
            &run,
            "inspect_command",
            json!({
                "path": "src", "command": "type note.txt"
            }),
        )
        .await,
    );
    assert_eq!(inspection["stdout"], "original");
    assert_eq!(inspection["execution_mode"], "isolated");
    let write = result(
        tool(
            &run,
            "inspect_command",
            json!({
                "path": "src", "command": "echo modified > note.txt"
            }),
        )
        .await,
    );
    assert_ne!(write["exit_code"], 0);
    assert_eq!(fs::read_to_string(live).unwrap(), "original");
}

#[test]
fn runner_cancels_a_live_descendant_and_bounds_command_output() {
    let sandbox = runner::Sandbox::new().unwrap();
    let cmd = runner::system32().unwrap().join("cmd.exe");
    let cancel = CancellationToken::new();
    fs::write(
        sandbox.work.join("hold.cmd"),
        "@echo off\r\nstart \"\" /b cmd.exe /d /c child.cmd\r\n:hold\r\ngoto hold\r\n",
    )
    .unwrap();
    fs::write(
        sandbox.work.join("child.cmd"),
        "@echo off\r\necho child>child.ready\r\n:hold\r\ngoto hold\r\n",
    )
    .unwrap();
    std::thread::scope(|scope| {
        let waiter = scope.spawn(|| {
            let limit = std::time::Instant::now() + Duration::from_secs(5);
            while !sandbox.work.join("child.ready").is_file() && std::time::Instant::now() < limit {
                std::thread::sleep(Duration::from_millis(10));
            }
            cancel.cancel();
        });
        assert!(matches!(
            sandbox.run(
                None,
                &cmd,
                runner::Arguments::Cmd("hold.cmd", false),
                &[],
                &[],
                &cancel,
                Duration::from_secs(8),
                runner::OUTPUT_LIMIT
            ),
            Err(Error::Cancelled)
        ));
        waiter.join().unwrap();
    });
    assert!(sandbox.work.join("child.ready").is_file());
    let output = sandbox
        .run(
            None,
            &cmd,
            runner::Arguments::Cmd(
                "for /l %i in (0,1,9999) do @echo xxxxxxxxxxxxxxxxxxxxx",
                false,
            ),
            &[],
            &[],
            &CancellationToken::new(),
            Duration::from_secs(5),
            1024,
        )
        .unwrap();
    assert!(output.truncated);
    assert_eq!(output.stdout.len() + output.stderr.len(), 1024);
}

#[test]
fn shell_deadline_covers_the_workspace_setup() {
    let scratch = scratch();
    let workspace = workspace(scratch.path());
    let cancel = CancellationToken::new();
    let outcome = view::isolated_shell_until(
        &workspace.0,
        &Relative::parse(".").unwrap(),
        "echo should not run",
        None,
        view::ShellOptions::default(),
        SubprocessDeadline::new(&cancel, Duration::ZERO),
    );
    assert!(matches!(outcome, Err(Error::SetupTimeout(_))));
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
                "command": "for /L %i in (1,1,40000) do @echo 012345678901234567890123456789"
            }),
        )
        .await,
    );
    assert_eq!(capped["capture_truncated"], true);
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

#[test]
fn the_shared_deadline_applies_after_command_launch() {
    let sandbox = runner::Sandbox::new().unwrap();
    fs::write(
        sandbox.work.join("hold.cmd"),
        "@echo off\r\n:loop\r\ngoto loop\r\n",
    )
    .unwrap();
    let cancel = CancellationToken::new();
    let program = runner::system32().unwrap().join("cmd.exe");
    let outcome = sandbox.run_until(
        None,
        &program,
        runner::Arguments::Cmd("hold.cmd", false),
        &[],
        &[],
        SubprocessDeadline::new(&cancel, Duration::from_secs(2)),
        runner::OUTPUT_LIMIT,
    );
    let outcome = outcome.unwrap();
    assert!(matches!(outcome.stop, Some(runner::CommandStop::Timeout)));
    assert!(outcome.truncated);
    let recovery = sandbox
        .run(
            None,
            &program,
            runner::Arguments::Cmd("echo alive", false),
            &[],
            &[],
            &cancel,
            Duration::from_secs(5),
            runner::OUTPUT_LIMIT,
        )
        .unwrap();
    assert_eq!(recovery.code, Some(0));
}

#[tokio::test]
async fn preview_isolation_unavailable_reports_offending_reparse_path_and_multiline_commands_run_all_lines()
 {
    let scratch = scratch();
    let root = scratch.path().join("repo");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("probe.txt"), "before\n").unwrap();
    fs::write(root.join("bin.dat"), [0xff_u8, 0x00, 0xfe]).unwrap();
    let outside = scratch.path().join("outside-target");
    fs::create_dir(&outside).unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    junction(&root.join("src").join("audit-link"), &outside);

    let run = workspace(&root).start_run();
    let binary_read = tool(&run, "read_file", json!({"path": "bin.dat"})).await;
    assert!(matches!(
        binary_read,
        ToolOutcome::Failed {
            code: Some(ToolFailureCode::InvalidArgument),
            ..
        }
    ));

    let read = result(tool(&run, "read_file", json!({"path": "probe.txt"})).await);
    let _proposed = tool(
        &run,
        "propose_edit",
        json!({
            "path": "probe.txt",
            "revision": read["revision"],
            "old_text": "before",
            "new_text": "after"
        }),
    )
    .await;
    let preview_err = tool(&run, "apply_patch", json!({"command": "type probe.txt"})).await;
    match preview_err {
        ToolOutcome::Failed {
            code: Some(ToolFailureCode::PreviewIsolationUnavailable),
            message,
        } => {
            assert!(
                message.contains("src/audit-link"),
                "expected offending reparse path in message, got: {message}"
            );
        }
        other => panic!("expected PreviewIsolationUnavailable, got {other:?}"),
    }

    // Scoped preview outside the reparse point succeeds and can run `dir /b`.
    fs::create_dir_all(root.join("clean")).unwrap();
    fs::write(root.join("clean/ok.txt"), "before\n").unwrap();
    let clean_read = result(tool(&run, "read_file", json!({"path": "clean/ok.txt"})).await);
    let _clean_prop = tool(
        &run,
        "propose_edit",
        json!({
            "path": "clean/ok.txt",
            "revision": clean_read["revision"],
            "old_text": "before",
            "new_text": "after"
        }),
    )
    .await;
    let scoped = result(
        tool(
            &run,
            "apply_patch",
            json!({"command": "dir /b . & type ok.txt", "path": "clean"}),
        )
        .await,
    );
    assert_eq!(scoped["exit_code"], 0);
    assert!(scoped["stdout"].as_str().unwrap().contains("ok.txt"));
    assert!(scoped["stdout"].as_str().unwrap().contains("after"));

    let multi = result(
        tool(
            &run,
            "execute_command",
            json!({"command": "echo LINE-ONE\necho LINE-TWO\necho LINE-THREE"}),
        )
        .await,
    );
    assert_eq!(multi["exit_code"], 0);
    let stdout = multi["stdout"].as_str().unwrap();
    assert!(stdout.contains("LINE-ONE"), "{stdout}");
    assert!(stdout.contains("LINE-TWO"), "{stdout}");
    assert!(stdout.contains("LINE-THREE"), "{stdout}");

    let early_exit = result(
        tool(
            &run,
            "execute_command",
            json!({"command": "echo FIRST\nexit /b 7\necho AFTER"}),
        )
        .await,
    );
    assert_eq!(early_exit["exit_code"], 7);
    let early_out = early_exit["stdout"].as_str().unwrap();
    assert!(early_out.contains("FIRST"), "{early_out}");
    assert!(!early_out.contains("AFTER"), "{early_out}");
}
