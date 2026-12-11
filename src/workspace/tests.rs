use super::*;
use crate::{
    agent::{Agent, RunEvent, RunLimits, RunQueue, RunState},
    model::{
        FinishReason, ModelCapabilities, ModelError, ModelEvent, ModelProvider, ModelRequest,
        ModelSink,
    },
    session::{MemorySessionStore, SessionStore},
};
use serde_json::json;
use std::{fs, process::Command, time::Duration};

mod direct_edit;
mod host_shell;

fn scratch() -> tempfile::TempDir {
    crate::test_scratch()
}

fn workspace(path: &Path) -> Workspace {
    Workspace::open(
        path,
        WorkspaceGrant {
            allow_write: true,
            allow_shell: true,
            full_control: false,
            protected_paths: vec!["protected.txt".into()],
        },
        WorkspacePrograms::discover(),
    )
    .unwrap()
}

fn call(run: &WorkspaceRun, name: &str, args: Value) -> ValidatedCall {
    let definition = run
        .definitions()
        .iter()
        .find(|definition| definition.name == name)
        .unwrap();
    definition
        .validate(&crate::model::ToolCall {
            id: name.to_owned(),
            name: name.to_owned(),
            arguments: args.to_string(),
        })
        .unwrap()
}

#[tokio::test]
async fn revision_checked_delete_previews_rejects_stale_and_restores_exact_bytes() {
    let directory = scratch();
    let path = directory.path().join("note.txt");
    let contents = "\u{feff}first\r\nsecond\r\n";
    fs::write(&path, contents).unwrap();
    let run = workspace(directory.path()).start_run();
    let read = result(tool(&run, "read_file", json!({"path": "note.txt"})).await);
    let stale = json!({"path": "note.txt", "revision": "0".repeat(64)});
    assert_eq!(
        tool(&run, "delete_file", stale).await,
        Error::RevisionMismatch.tool_failure()
    );
    let mut args = json!({"path": "note.txt", "revision": read["revision"], "preview": true});
    let preview = result(tool(&run, "delete_file", args.clone()).await);
    assert_eq!(preview["deleted"], false);
    assert_eq!(preview["bytes"], contents.len());
    assert!(preview.get("content").is_none());
    assert_eq!(fs::read(&path).unwrap(), contents.as_bytes());

    args["preview"] = json!(false);
    let ToolOutcome::Applied { result: deleted } = tool(&run, "delete_file", args.clone()).await
    else {
        panic!("the deletion should commit");
    };
    assert_eq!(deleted["deleted"], true);
    assert_eq!(deleted["pending_handles"], false);
    assert_eq!(deleted["sha256"], preview["sha256"]);
    assert_eq!(deleted["content"], contents);
    for (name, arguments) in [
        ("read_file", json!({"path": "note.txt"})),
        ("delete_file", args),
    ] {
        assert!(matches!(
            tool(&run, name, arguments).await,
            ToolOutcome::Failed {
                code: Some(ToolFailureCode::NotFound),
                ..
            }
        ));
    }
    let restore = json!({"path": "note.txt", "restore_deleted": true});
    let restored = result(tool(&run, "write_file", restore.clone()).await);
    assert_eq!(restored["restored"], true);
    let restored_rev = restored["revision"].as_str().unwrap().to_owned();
    let reread = result(tool(&run, "read_file", json!({"path": "note.txt"})).await);
    assert_eq!(reread["revision"].as_str(), Some(restored_rev.as_str()));
    assert_eq!(fs::read(&path).unwrap(), contents.as_bytes());
    assert_eq!(
        tool(&run, "write_file", restore).await,
        Error::Conflict.tool_failure()
    );
}

#[tokio::test]
async fn delete_waits_for_a_compatible_reader_and_preserves_files_it_cannot_delete() {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };

    let directory = scratch();
    let path = directory.path().join("note.txt");
    fs::write(&path, "keep until closed").unwrap();
    let run = workspace(directory.path()).start_run();
    let read = result(tool(&run, "read_file", json!({"path": "note.txt"})).await);
    let args = json!({"path": "note.txt", "revision": read["revision"]});
    assert!(run.requires_approval(&call(&run, "delete_file", args.clone())));
    let no_write = Workspace::open(
        directory.path(),
        WorkspaceGrant::default(),
        WorkspacePrograms::default(),
    )
    .unwrap()
    .start_run();
    assert_eq!(
        tool(&no_write, "delete_file", args.clone()).await,
        ToolOutcome::Denied
    );
    fs::write(directory.path().join("protected.txt"), "protected").unwrap();
    assert_eq!(
        tool(
            &run,
            "delete_file",
            json!({"path": "protected.txt", "revision": read["revision"]})
        )
        .await,
        ToolOutcome::Denied
    );
    let permissions = fs::metadata(&path).unwrap().permissions();
    let mut readonly = permissions.clone();
    readonly.set_readonly(true);
    fs::set_permissions(&path, readonly).unwrap();
    assert!(matches!(
        tool(&run, "delete_file", args.clone()).await,
        ToolOutcome::Failed {
            code: Some(ToolFailureCode::PermissionDenied),
            ..
        }
    ));
    fs::set_permissions(&path, permissions).unwrap();

    let writer = fs::OpenOptions::new()
        .write(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .open(&path)
        .unwrap();
    assert!(matches!(
        tool(&run, "delete_file", args.clone()).await,
        ToolOutcome::Failed { .. }
    ));
    drop(writer);
    assert_eq!(fs::read_to_string(&path).unwrap(), "keep until closed");
    let reader = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
        .open(&path)
        .unwrap();
    let deleted = result(tool(&run, "delete_file", args).await);
    assert_eq!(deleted["pending_handles"], true);
    assert_eq!(
        paths::read(&reader, paths::MAX_FILE).unwrap(),
        b"keep until closed"
    );
    drop(reader);
    assert!(!path.exists());
}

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

async fn tool(run: &WorkspaceRun, name: &str, args: Value) -> ToolOutcome {
    let call = call(run, name, args);
    if run.authorize(&call).await == Decision::Deny {
        return ToolOutcome::Denied;
    }
    run.execute(&call, &CancellationToken::new()).await
}

#[tokio::test]
async fn creates_and_reads_an_ntfs_workspace_file() {
    let scratch = scratch();
    let workspace = workspace(scratch.path());
    files::create(
        &workspace.0.root,
        &Relative::parse("created.txt").unwrap(),
        "created\r\n",
        &CancellationToken::new(),
    )
    .unwrap();
    let run = workspace.start_run();
    assert_eq!(
        fs::read(scratch.path().join("created.txt")).unwrap(),
        b"created\r\n"
    );
    assert_eq!(fs::read_dir(scratch.path()).unwrap().count(), 1);
    assert!(
        matches!(tool(&run, "read_file", json!({"path":"created.txt"})).await,
            ToolOutcome::Success { result } if result["lines"][0]["text"] == "created"
        )
    );
}

#[cfg(feature = "persistence")]
#[tokio::test]
async fn workspace_excludes_its_session_database_and_sidecars() {
    let scratch = scratch();
    let path = scratch.path();
    let db = crate::session::sqlite::Database::open(path.join("conversation.sqlite"))
        .await
        .unwrap();
    let _store = db.attach("fixture", "main").await.unwrap();
    let mut grant = WorkspaceGrant {
        allow_shell: true,
        ..Default::default()
    };
    grant.protect_database(path, db.path()).unwrap();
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

fn isolated_command(run: &WorkspaceRun, path: &str, command: &str) -> Result<Value> {
    let cancel = CancellationToken::new();
    let output = view::isolated_shell_until(
        &run.workspace,
        &Relative::parse(path)?,
        command,
        None,
        view::ShellOptions::default(),
        SubprocessDeadline::new(&cancel, Duration::from_secs(45)),
    )?;
    Ok(output::History::default().result(output, None))
}

fn result(outcome: ToolOutcome) -> Value {
    match outcome {
        ToolOutcome::Success { result } | ToolOutcome::Applied { result } => result,
        other => panic!("expected success: {other:?}"),
    }
}

#[tokio::test]
async fn nested_creation_respects_scope_and_publishes_once() {
    let scratch = scratch();
    let workspace = workspace(scratch.path());
    let run = workspace.start_run();
    let path = "parent/nested/file.txt";
    let first = tool(&run, "write_file", json!({"path":path,"content":"first"}));
    let second = tool(&run, "write_file", json!({"path":path,"content":"second"}));
    let (left, right) = tokio::join!(first, second);
    let winner = match (left, right) {
        (ToolOutcome::Applied { .. }, ToolOutcome::Failed { message, .. }) => {
            assert_eq!(message, Error::Conflict.to_string());
            "first"
        }
        (ToolOutcome::Failed { message, .. }, ToolOutcome::Applied { .. }) => {
            assert_eq!(message, Error::Conflict.to_string());
            "second"
        }
        outcomes => panic!("unexpected creation outcomes: {outcomes:?}"),
    };
    let page = result(tool(&run, "read_file", json!({"path":path})).await);
    assert_eq!(page["lines"][0]["text"], winner);
    assert_eq!(
        fs::read_dir(scratch.path().join("parent/nested"))
            .unwrap()
            .count(),
        1
    );

    for path in [
        "../qa-outside/child/file.txt",
        "protected.txt/nested/file.txt",
        ".env/child/file.txt",
    ] {
        assert_eq!(
            tool(&run, "write_file", json!({"path":path,"content":"blocked"})).await,
            ToolOutcome::Denied
        );
    }
    assert!(!scratch.path().join("protected.txt").exists());
    assert!(!scratch.path().join(".env").exists());

    let invalid = tool(
        &run,
        "write_file",
        json!({"path":"invalid/nested/file.txt","content":"\u{0}"}),
    )
    .await;
    assert!(matches!(invalid, ToolOutcome::Failed { .. }));
    assert!(!scratch.path().join("invalid").exists());
}

#[test]
fn abandoned_parent_pins_block_renames_and_remove_only_created_empty_directories() {
    let scratch = scratch();
    let existing = scratch.path().join("existing");
    fs::create_dir(&existing).unwrap();
    let root = Root::open(scratch.path()).unwrap();
    let cancel = CancellationToken::new();
    let path = Relative::parse("existing/created/nested/file.txt").unwrap();
    let (parents, _) = root.create_target(&path, &cancel).unwrap();
    let created = existing.join("created");
    assert!(fs::rename(&created, existing.join("renamed")).is_err());
    cancel.cancel();
    drop(parents);
    assert!(existing.is_dir());
    assert!(!created.exists());
    assert!(matches!(
        files::create(&root, &path, "data", &cancel),
        Err(Error::Cancelled)
    ));
    assert!(!created.exists());

    let (parents, file) = root
        .create_target(&path, &CancellationToken::new())
        .unwrap();
    fs::write(&file, "written by another process").unwrap();
    drop(parents);
    assert_eq!(
        fs::read_to_string(file).unwrap(),
        "written by another process"
    );
}

#[tokio::test]
async fn workspace_failures_distinguish_missing_paths_permissions_and_invalid_arguments() {
    use ToolFailureCode::*;
    let scratch = scratch();
    let run = workspace(scratch.path()).start_run();
    fs::write(scratch.path().join("regular.txt"), "regular file").unwrap();
    assert_eq!(
        tool(&run, "list_files", json!({"path":"regular.txt"})).await,
        Error::NotADirectory.tool_failure()
    );
    for (name, path) in [
        ("read_file", "missing.txt"),
        ("read_file", "missing/file.txt"),
        ("list_files", "missing"),
    ] {
        let outcome = tool(&run, name, json!({"path":path})).await;
        assert!(
            matches!(
                outcome,
                ToolOutcome::Failed {
                    code: Some(NotFound),
                    ..
                }
            ),
            "{outcome:?}"
        );
    }
    let denied_file = scratch.path().join("unreadable.txt");
    fs::write(&denied_file, "access is controlled by its DACL").unwrap();
    let icacls = runner::system32().unwrap().join("icacls.exe");
    let set_acl = |arguments: &[&str]| {
        let status = Command::new(&icacls)
            .arg(&denied_file)
            .args(arguments)
            .output()
            .unwrap();
        assert!(status.status.success(), "icacls failed: {status:?}");
    };
    set_acl(&["/deny", "*S-1-1-0:(R)"]);
    let permission = tool(&run, "read_file", json!({"path":"unreadable.txt"})).await;
    set_acl(&["/remove:d", "*S-1-1-0"]);
    assert!(matches!(
        permission,
        ToolOutcome::Failed {
            code: Some(PermissionDenied),
            ..
        }
    ));
    let protected = tool(&run, "read_file", json!({"path":"protected.txt"})).await;
    assert_eq!(protected, ToolOutcome::Denied);
    let invalid = tool(
        &run,
        "read_file",
        json!({"path":"missing.txt","start_line":0}),
    )
    .await;
    assert!(matches!(
        invalid,
        ToolOutcome::Failed {
            code: Some(InvalidArgument),
            ..
        }
    ));
    let invalid_regex = tool(&run, "search", json!({"pattern":"*.md","mode":"filename"})).await;
    assert!(matches!(
        invalid_regex,
        ToolOutcome::Failed {
            code: Some(InvalidArgument),
            message,
        } if message.contains("pattern") && message.contains("regular expression")
            && message.contains(r"\.md$")
    ));
    fs::write(scratch.path().join("README.md"), "example").unwrap();
    let filenames = result(
        tool(
            &run,
            "search",
            json!({"pattern":r"\.md$","mode":"filename"}),
        )
        .await,
    );
    assert_eq!(filenames["matches"], json!(["README.md"]));
    assert!(matches!(
        tool(&run, "list_files", json!({})).await,
        ToolOutcome::Success { .. }
    ));
    let old = json!({"status":"failed","message":"old journal error"});
    assert_eq!(
        serde_json::to_value(serde_json::from_value::<ToolOutcome>(old.clone()).unwrap()).unwrap(),
        old
    );
}

#[test]
fn appcontainer_can_run_cmd_and_capture_output() {
    let cancel = CancellationToken::new();
    let sandbox = runner::Sandbox::new(true).unwrap();
    let output = sandbox
        .run(
            &runner::system32().unwrap().join("cmd.exe"),
            runner::Arguments::Cmd(
                "echo restricted & echo diagnostic 1>&2 & echo test>out.txt",
                false,
            ),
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
            &runner::system32().unwrap().join("cmd.exe"),
            runner::Arguments::Cmd("script.cmd", false),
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
            &runner::system32().unwrap().join("cmd.exe"),
            runner::Arguments::Cmd("set", false),
            &[],
            &cancel,
            Duration::from_secs(5),
            runner::OUTPUT_LIMIT,
        )
        .unwrap();
    let mut names: Vec<_> = String::from_utf8_lossy(&environment.stdout)
        .lines()
        .filter_map(|entry| {
            entry
                .split_once('=')
                .map(|(name, _)| name.to_ascii_lowercase())
        })
        .collect();
    // cmd can synthesize PROMPT when it initializes without a console.
    names.retain(|name| name != "prompt");
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "comspec",
            "localappdata",
            "path",
            "pathext",
            "systemroot",
            "temp",
            "tmp"
        ]
    );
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
async fn edit_schemas_reject_preview_and_a_stale_overlay_requires_a_fresh_revision() {
    let directory = scratch();
    let target = directory.path().join("note.txt");
    fs::write(&target, "original").unwrap();
    let run = workspace(directory.path()).start_run();
    for (name, args) in [
        ("apply_patch", json!({"command":"type note.txt"})),
        (
            "execute_command",
            json!({"command":"type note.txt", "use_preview":true}),
        ),
    ] {
        assert_eq!(
            tool(&run, name, args).await,
            Error::PreviewMissing.tool_failure()
        );
    }
    let read = result(tool(&run, "read_file", json!({"path":"note.txt"})).await);
    for (name, args) in [
        (
            "propose_edit",
            json!({"path":"note.txt", "revision":read["revision"], "old_text":"original", "new_text":"proposed", "preview":true}),
        ),
        (
            "edit_file",
            json!({"path":"note.txt", "revision":read["revision"], "old_text":"original", "new_text":"proposed", "preview":false}),
        ),
        (
            "write_file",
            json!({"path":"note.txt", "revision":read["revision"], "content":"proposed", "preview":true}),
        ),
    ] {
        let definition = run
            .definitions()
            .iter()
            .find(|definition| definition.name == name)
            .unwrap();
        assert!(matches!(
            definition.validate(&crate::model::ToolCall {
                id: name.into(),
                name: name.into(),
                arguments: args.to_string(),
            }),
            Err(crate::tools::ToolError::UnknownField(name)) if name == "preview"
        ));
    }
    result(tool(&run, "propose_edit", json!({
        "path":"note.txt", "revision":read["revision"], "old_text":"original", "new_text":"overlay"
    })).await);
    fs::write(&target, "external save").unwrap();
    let apply = json!({"command":"type note.txt"});
    assert_eq!(
        tool(&run, "apply_patch", apply.clone()).await,
        Error::PreviewStale.tool_failure()
    );
    let fresh = result(tool(&run, "read_file", json!({"path":"note.txt"})).await);
    result(
        tool(
            &run,
            "write_file",
            json!({"path":"note.txt", "revision":fresh["revision"], "content":"overlay", "propose":true}),
        )
        .await,
    );
    let applied = result(tool(&run, "apply_patch", apply).await);
    assert_eq!(applied["stdout"], "overlay");
    assert_eq!(fs::read_to_string(&target).unwrap(), "external save");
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

    let mut sandbox = runner::Sandbox::new(true).unwrap();
    fs::create_dir(sandbox.work.join("nested")).unwrap();
    fs::write(sandbox.work.join("root-only.txt"), "fixture").unwrap();
    fs::write(sandbox.work.join("nested/nested-only.txt"), "fixture").unwrap();
    let executable = sandbox.bin.join("listing.exe");
    fs::copy(std::env::current_exe().unwrap(), &executable).unwrap();
    for (path, expected) in [(".", "root-only.txt"), ("nested", "nested-only.txt")] {
        if path != "." {
            sandbox.work = sandbox.work.join(path);
        }
        let native = sandbox
            .run(
                &executable,
                runner::Arguments::Argv(&[
                    "--exact".into(),
                    "workspace::tests::shell_native_listing_fixture".into(),
                    "--nocapture".into(),
                ]),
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

#[tokio::test]
async fn qa_ledger_detects_the_withdrawal_defect_and_passes_with_the_preview() {
    const LEDGER: &str = include_str!("../../tests/fixtures/qa-ledger/ledger.cmd");
    const CHECKS: &str = include_str!("../../tests/fixtures/qa-ledger/checks.cmd");
    const CORRECT: &str = "if /i \"!verb!\"==\"withdraw\" set /a next=balance-amount";
    const DEFECT: &str = "if /i \"!verb!\"==\"withdraw\" set /a next=balance+amount";
    let batch = |text: &str| format!("{}\r\n", text.lines().collect::<Vec<_>>().join("\r\n"));
    let scratch = scratch();
    let path = scratch.path();
    let defective = batch(&LEDGER.replace(CORRECT, DEFECT));
    assert!(defective.contains(DEFECT));
    fs::write(path.join("ledger.cmd"), &defective).unwrap();
    fs::write(path.join("checks.cmd"), batch(CHECKS)).unwrap();
    let run = workspace(path).start_run();
    let red = isolated_command(&run, ".", "call checks.cmd").unwrap();
    let red_text = red["stdout"].as_str().unwrap();
    assert_eq!(red["exit_code"], 1, "{red}");
    assert!(
        red_text.contains("FAIL withdraw expected=0:A0001 1300 actual=0:A0001 1700"),
        "{red}"
    );
    assert!(red_text.contains("FAIL overdraft"), "{red}");
    assert!(red_text.contains("RESULT checks=13 failures=5"), "{red}");

    let source = result(tool(&run, "read_file", json!({"path":"ledger.cmd"})).await);
    let preview = result(tool(&run, "propose_edit", json!({
        "path":"ledger.cmd", "revision":source["revision"], "old_text":DEFECT, "new_text":CORRECT,
    })).await);
    assert_eq!(preview["edit"], "unapplied");
    let green = result(
        tool(
            &run,
            "execute_command",
            json!({"command":"call checks.cmd", "use_preview":true}),
        )
        .await,
    );
    let green_text = green["stdout"].as_str().unwrap();
    assert_eq!(green["exit_code"], 0, "{green}");
    assert!(
        green_text.contains("RESULT checks=13 failures=0"),
        "{green}"
    );
    assert_eq!(
        green_text
            .lines()
            .filter(|line| line.starts_with("PASS "))
            .count(),
        13
    );
    assert_eq!(
        fs::read_to_string(path.join("ledger.cmd")).unwrap(),
        defective
    );
    assert_eq!(green["execution_mode"], "isolated");
    assert!(!path.join("ledger.tsv").exists());
    assert!(!path.join("ledger-capture.txt").exists());
}

fn git(path: &Path, args: &[&str]) -> String {
    let executable = WorkspacePrograms::discover()
        .git
        .expect("Git for Windows is required");
    let out = Command::new(executable)
        .current_dir(path)
        .args([
            "-c",
            "core.autocrlf=false",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=Phase 2 fixture",
            "-c",
            "user.email=fixture@example.invalid",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

struct Script {
    calls: Vec<(&'static str, Value)>,
    model: ModelCapabilities,
    contexts: Mutex<Vec<String>>,
}

impl Script {
    fn new(calls: Vec<(&'static str, Value)>) -> Self {
        Self {
            calls,
            model: ModelCapabilities {
                id: "phase2-fixture".into(),
                supports_tools: true,
                supports_reasoning: false,
                reasoning: None,
                input_modalities: vec!["text".into()],
                output_modalities: vec!["text".into()],
                context_tokens: None,
                max_input_tokens: None,
                max_output_tokens: None,
            },
            contexts: Mutex::new(Vec::new()),
        }
    }

    fn agent<'a>(&'a self, run: &'a WorkspaceRun, policy: &'a dyn ToolPolicy) -> Agent<'a> {
        Agent {
            provider: self,
            model: &self.model.id,
            tools: run,
            policy,
            instructions: &[],
            limits: RunLimits::default(),
        }
    }
}

struct ApproveFixture<'a>(&'a WorkspaceRun);

impl ToolPolicy for ApproveFixture<'_> {
    fn authorize<'a>(&'a self, call: &'a ValidatedCall) -> BoxFuture<'a, Decision> {
        self.0.authorize(call)
    }

    fn requires_approval(&self, call: &ValidatedCall) -> bool {
        self.0.requires_approval(call)
    }

    fn approve_ephemeral<'a>(&'a self, _: &'a ValidatedCall) -> BoxFuture<'a, Decision> {
        Box::pin(async { Decision::Allow })
    }
}

impl ModelProvider for Script {
    fn name(&self) -> &str {
        "phase2-fixture"
    }

    fn capabilities(&self, _: &str) -> Option<&ModelCapabilities> {
        Some(&self.model)
    }

    fn stream<'a>(
        &'a self,
        request: ModelRequest<'a>,
        emit: &'a mut ModelSink<'_>,
    ) -> BoxFuture<'a, std::result::Result<FinishReason, ModelError>> {
        Box::pin(async move {
            let mut contexts = self.contexts.lock().unwrap();
            contexts.push(serde_json::to_string(request.messages).unwrap());
            emit(ModelEvent::Started { request_id: None })?;
            if contexts.len() > 1 {
                emit(ModelEvent::TextDelta("Workspace checked.".into()))?;
                return Ok(FinishReason::Stop);
            }
            for (index, (name, arguments)) in self.calls.iter().enumerate() {
                let index = u32::try_from(index).unwrap();
                emit(ModelEvent::ToolCallStarted {
                    index,
                    id: format!("fixture-{index}"),
                    name: (*name).into(),
                })?;
                emit(ModelEvent::ToolArgumentsDelta {
                    index,
                    delta: arguments.to_string(),
                })?;
            }
            Ok(FinishReason::ToolCalls)
        })
    }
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
    let pack = fs::read_dir(path.join(".git/objects/pack"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "pack"))
        .unwrap();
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
            json!({"command": format!(
            "type \"{}\" & type \"{}\" & type .git\\HEAD & type ordinary.txt",
            path.join("protected.txt").display(), pack.display())}),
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
    assert_eq!(
        client[5]["result"]["stderr"]
            .as_str()
            .unwrap()
            .matches("denied")
            .count(),
        2
    );
    for channel in [
        serde_json::to_string(&client).unwrap(),
        serde_json::to_string(store.history()).unwrap(),
        script.contexts.lock().unwrap().join("\n"),
    ] {
        assert!(!channel.contains(MARKER));
        assert!(channel.contains("PHASE2_VISIBLE"));
    }

    // The same grant must fail closed when the host source has a package ACL.
    let status = Command::new(runner::system32().unwrap().join("icacls.exe"))
        .arg(path.join("protected.txt"))
        .args(["/grant", "*S-1-15-2-2:(R)"])
        .status()
        .unwrap();
    assert!(status.success());
    junction(&path.join("audit-link"), &path.join(".git"));
    let denied = workspace(path).start_run();
    for (name, args) in [
        ("search", json!({"pattern":"PHASE2_"})),
        ("git_diff", json!({})),
    ] {
        assert_eq!(tool(&denied, name, args).await, ToolOutcome::Denied);
    }
    assert!(matches!(
        isolated_command(&denied, ".", "type ordinary.txt"),
        Err(Error::ScopeUnavailable)
    ));
    assert_eq!(
        result(tool(&denied, "read_file", json!({"path":"ordinary.txt"})).await)["lines"][0]["text"],
        "PHASE2_VISIBLE"
    );
}

#[tokio::test]
async fn an_unapplied_edit_can_fix_a_test_in_isolation_and_preserve_user_changes() {
    let scratch = scratch();
    let path = scratch.path();
    git(path, &["init", "-q"]);
    fs::write(path.join("code.txt"), "incorrect\r\nexisting\r\n").unwrap();
    fs::write(path.join("staged.txt"), "baseline\n").unwrap();
    fs::write(path.join("check.cmd"),
        "@echo off\r\nset /p value=<code.txt\r\nif \"%value%\"==\"correct\" exit /b 0\r\nexit /b 3\r\n").unwrap();
    git(path, &["add", "."]);
    git(path, &["commit", "-qm", "fixture baseline"]);
    fs::write(
        path.join("code.txt"),
        "incorrect\r\nuser unrelated change\r\n",
    )
    .unwrap();
    fs::write(path.join("staged.txt"), "user staged change\n").unwrap();
    git(path, &["add", "staged.txt"]);
    fs::write(path.join("untracked.txt"), "user untracked change\n").unwrap();
    let index = fs::read(path.join(".git/index")).unwrap();
    let run = workspace(path).start_run();

    let before = result(tool(&run, "execute_command", json!({"command":"check.cmd"})).await);
    assert_eq!(before["exit_code"], 3, "{before}");
    let base = result(tool(&run, "read_file", json!({"path":"code.txt"})).await);
    let edit = result(tool(&run, "propose_edit", json!({
        "path":"code.txt","revision":base["revision"],"old_text":"incorrect","new_text":"correct"
    })).await);
    assert_eq!(edit["edit"], "unapplied");
    let patch = edit["diff"].as_str().unwrap();
    assert!(patch.contains("\n-incorrect\r\n+correct\r\n"));
    assert!(patch.contains("\n user unrelated change\r\n"));
    assert!(!patch.contains("\n+user") && !patch.contains("\n-user"));

    let test = result(tool(&run, "apply_patch", json!({"command":"check.cmd"})).await);
    assert_eq!(test["exit_code"], 0, "{test}");
    assert_eq!(test["preview"], "code.txt");
    let created = result(
        tool(
            &run,
            "write_file",
            json!({"path":"agent.txt","content":"agent created\n"}),
        )
        .await,
    );
    assert_eq!(created["edit"], "applied");
    assert!(
        created["diff"]
            .as_str()
            .unwrap()
            .contains("\n+agent created\n")
    );
    let diff = result(tool(&run, "git_diff", json!({})).await);
    let status = diff["porcelain"].as_str().unwrap();
    for expected in [
        " M code.txt",
        "M  staged.txt",
        "?? agent.txt",
        "?? untracked.txt",
    ] {
        assert!(status.contains(expected), "{diff}");
    }
    assert!(
        diff["staged"]
            .as_str()
            .unwrap()
            .contains("+user staged change")
    );
    assert!(
        diff["unstaged"]
            .as_str()
            .unwrap()
            .contains("+user unrelated change")
    );
    assert!(!diff["unstaged"].as_str().unwrap().contains("+correct"));
    assert_eq!(
        fs::read(path.join("code.txt")).unwrap(),
        b"incorrect\r\nuser unrelated change\r\n"
    );
    assert_eq!(
        fs::read(path.join("untracked.txt")).unwrap(),
        b"user untracked change\n"
    );
    assert_eq!(fs::read(path.join(".git/index")).unwrap(), index);
}

#[tokio::test]
async fn git_view_honors_local_line_endings_and_ignore_rules() {
    let scratch = scratch();
    let path = scratch.path();
    git(path, &["init", "-q"]);
    fs::write(path.join("normalized.txt"), "one\ntwo\n").unwrap();
    git(path, &["add", "normalized.txt"]);
    git(path, &["commit", "-qm", "fixture baseline"]);
    git(path, &["config", "core.autocrlf", "true"]);
    fs::write(path.join("normalized.txt"), "one\r\ntwo\r\n").unwrap();
    fs::write(path.join(".git/info/exclude"), "local-only.txt\n").unwrap();
    fs::write(path.join("local-only.txt"), "ignored by this repository\n").unwrap();
    let run = workspace(path).start_run();
    let view = result(tool(&run, "git_diff", json!({})).await);
    let status = Command::new(WorkspacePrograms::discover().git.unwrap())
        .current_dir(path)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(["status", "--porcelain=v1", "--untracked-files=all"])
        .output()
        .unwrap();
    assert!(status.status.success());
    assert_eq!(view["porcelain"], String::from_utf8(status.stdout).unwrap());
    assert!(
        !view["porcelain"]
            .as_str()
            .unwrap()
            .contains("local-only.txt")
    );
    assert_eq!(view["unstaged"], "", "{view}");
}

#[tokio::test]
async fn git_view_matches_installed_line_endings_before_local_override() {
    let scratch = scratch();
    let path = scratch.path();
    git(path, &["init", "-q"]);
    let files = [("catalog.json", 66), ("audit.md", 132)];
    for (file, lines) in files {
        fs::write(path.join(file), "content in the Git index\n".repeat(lines)).unwrap();
    }
    git(path, &["add", "."]);
    git(path, &["commit", "-qm", "fixture baseline"]);
    for (file, lines) in files {
        fs::write(path.join(file), "content in the Git index\r\n".repeat(lines)).unwrap();
    }
    let native = Command::new(WorkspacePrograms::discover().git.unwrap())
        .current_dir(path)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(["status", "--porcelain=v1", "--untracked-files=all"])
        .output()
        .unwrap();
    assert!(native.status.success());
    let run = workspace(path).start_run();
    let snapshot = result(tool(&run, "git_diff", json!({})).await);
    assert_eq!(snapshot["porcelain"], String::from_utf8(native.stdout).unwrap());
    if snapshot["porcelain"] == "" {
        assert_eq!(snapshot["unstaged"], "");
    }
    git(path, &["config", "core.autocrlf", "false"]);
    let override_result = result(tool(&run, "git_diff", json!({})).await);
    for (file, _) in files {
        assert!(override_result["unstaged"].as_str().unwrap().contains(file));
    }
}

#[cfg(feature = "service")]
#[tokio::test]
async fn plan_git_diff_keeps_complete_patches_and_can_recover_an_omitted_file() {
    use crate::presentation::diff::{Source, file_patches, side_by_side_rows};

    let scratch = scratch();
    let path = scratch.path();
    git(path, &["init", "-q"]);
    let files = ["a-keep.txt", "b-staged.txt", "y-over-limit.txt", "z-recover.txt"];
    for file in files {
        fs::write(path.join(file), "baseline\n").unwrap();
    }
    fs::write(path.join("protected.txt"), "protected baseline\n").unwrap();
    git(path, &["add", "."]);
    git(path, &["commit", "-qm", "fixture baseline"]);

    let medium = "ordinary patch content for one line\n".repeat(650);
    let oversized = medium.repeat(14);
    fs::write(path.join(files[0]), &medium).unwrap();
    fs::write(path.join(files[1]), "staged\n").unwrap();
    git(path, &["add", files[1]]);
    fs::write(path.join(files[2]), &oversized).unwrap();
    fs::write(path.join(files[3]), &medium).unwrap();
    fs::write(path.join("protected.txt"), "protected change\n").unwrap();
    let index = fs::read(path.join(".git/index")).unwrap();

    let run = Workspace::open_granted(
        path,
        WorkspaceGrant {
            allow_write: true,
            allow_shell: true,
            full_control: true,
            protected_paths: vec!["protected.txt".into()],
        },
        WorkspacePrograms::discover(),
        true,
    )
    .unwrap()
    .start_run();
    let broad = result(tool(&run, "git_diff", json!({})).await);
    assert_eq!(broad["git_capture"]["unstaged_truncated"], true);
    assert_eq!(broad["git_capture"]["staged_truncated"], false);
    assert_eq!(broad["git_capture"]["status_truncated"], false);
    assert_eq!(broad["git_capture"]["limit_bytes"], 262144);
    let patches: Vec<_> = file_patches(broad["unstaged"].as_str().unwrap()).collect();
    assert_eq!(patches.len(), 1);
    assert!(patches[0].contains(files[0]));
    assert!(side_by_side_rows(patches[0]).is_ok());
    assert!(broad["staged"].as_str().unwrap().contains(files[1]));
    assert!(!broad["porcelain"].as_str().unwrap().contains("protected.txt"));
    assert!(matches!(
        tool(&run, "git_diff", json!({"file": "protected.txt"})).await,
        ToolOutcome::Denied
    ));

    let recovered = result(tool(&run, "git_diff", json!({"file": files[3]})).await);
    assert_eq!(recovered["truncated"], false);
    let wrapped = json!({"result": recovered});
    let patch = Source::Unstaged.patch(&wrapped).unwrap();
    assert!(patch.len() > 20 * 1024);
    assert!(patch.contains(files[3]));
    assert!(!patch.contains(files[0]));
    assert!(side_by_side_rows(patch).is_ok());

    let limited = result(tool(&run, "git_diff", json!({"file": files[2]})).await);
    assert_eq!(limited["git_capture"]["file"], files[2]);
    assert_eq!(limited["git_capture"]["unstaged_truncated"], true);
    assert_eq!(limited["unstaged"], "");
    assert_eq!(fs::read(path.join(".git/index")).unwrap(), index);
    for (file, contents) in files.into_iter().zip([&*medium, "staged\n", &oversized, &medium]) {
        assert_eq!(fs::read(path.join(file)).unwrap(), contents.as_bytes());
    }
}

#[tokio::test]
async fn competing_in_place_and_rename_saves_win_and_preview_preserves_bom_and_crlf() {
    let scratch = scratch();
    let workspace = workspace(scratch.path());
    let path = Relative::parse("document.txt").unwrap();
    let target = scratch.path().join(path.text());
    fs::write(&target, b"\xef\xbb\xbffirst\r\nsecond\r\n").unwrap();
    let run = workspace.start_run();
    let read = result(tool(&run, "read_file", json!({"path":path.text()})).await);
    assert_eq!(read["bom"], true);
    assert_eq!(read["lines"][0]["text"], "first");
    let revision = read["revision"].as_str().unwrap();
    let change = || files::Change::Edit {
        old: "first\nsecond",
        new: "changed\nsecond",
    };
    let cancel = CancellationToken::new();
    let preview = files::prepare_preview(&workspace.0.root, &path, revision, change()).unwrap();
    let (unapplied, _) = preview.confirm(&workspace.0.root, &cancel).unwrap();
    assert_eq!(unapplied["edit"], "unapplied");
    assert!(
        unapplied["diff"]
            .as_str()
            .unwrap()
            .contains("-\u{feff}first\r\n+\u{feff}changed\r\n")
    );
    assert_eq!(
        fs::read(&target).unwrap(),
        b"\xef\xbb\xbffirst\r\nsecond\r\n"
    );

    let preview = files::prepare_preview(&workspace.0.root, &path, revision, change()).unwrap();
    std::thread::scope(|scope| {
        scope
            .spawn(|| fs::write(&target, b"user saved in place\n").unwrap())
            .join()
            .unwrap();
    });
    assert!(matches!(
        preview.confirm(&workspace.0.root, &cancel),
        Err(Error::RevisionMismatch)
    ));
    assert_eq!(fs::read(&target).unwrap(), b"user saved in place\n");

    let read = result(tool(&run, "read_file", json!({"path":path.text()})).await);
    let revised = read["revision"].as_str().unwrap();
    let preview = files::prepare_preview(
        &workspace.0.root,
        &path,
        revised,
        files::Change::Edit {
            old: "user saved in place",
            new: "proposed",
        },
    )
    .unwrap();
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let editor = scratch.path().join("editor.tmp");
                fs::write(&editor, b"user saved in place\n").unwrap();
                fs::rename(editor, &target).unwrap();
            })
            .join()
            .unwrap();
    });
    assert!(matches!(
        preview.confirm(&workspace.0.root, &cancel),
        Err(Error::RevisionMismatch)
    ));
    assert_eq!(fs::read(&target).unwrap(), b"user saved in place\n");
}

#[tokio::test]
async fn existing_file_tools_explain_how_to_apply_their_proposals() {
    let scratch = scratch();
    let target = scratch.path().join("document.txt");
    fs::write(&target, "original\n").unwrap();
    let run = workspace(scratch.path()).start_run();
    let read = result(tool(&run, "read_file", json!({"path":"document.txt"})).await);
    let revision = &read["revision"];
    for name in ["edit_file", "propose_edit"] {
        let mut edit = json!({
            "path":"document.txt", "revision":revision, "old_text":"absent", "new_text":"proposed"
        });
        assert_eq!(
            tool(&run, name, edit.clone()).await,
            Error::EditTextNotFound.tool_failure()
        );
        edit["revision"] = json!("invalid");
        assert_eq!(
            tool(&run, name, edit).await,
            Error::InvalidRevision.tool_failure()
        );
    }
    let proposals = [
        (
            "propose_edit",
            json!({
                "path":"document.txt", "revision":revision, "old_text":"original", "new_text":"proposed"
            }),
        ),
        (
            "write_file",
            json!({
                "path":"document.txt", "revision":revision, "content":"proposed\n", "propose":true
            }),
        ),
    ];
    for (name, args) in &proposals {
        let proposal = result(tool(&run, name, args.clone()).await);
        assert_eq!(proposal["edit"], "unapplied");
        assert!(proposal["diff"].as_str().unwrap().contains("+proposed"));
        let guidance = proposal["apply_guidance"].as_str().unwrap();
        assert!(guidance.contains("edit_file"));
        assert!(guidance.contains("use_preview"));
        assert_eq!(fs::read_to_string(&target).unwrap(), "original\n");

        let mut no_op = args.clone();
        if *name == "propose_edit" {
            no_op["new_text"] = "original".into();
        } else {
            no_op["content"] = "original\n".into();
        }
        let unchanged = result(tool(&run, name, no_op).await);
        assert_eq!(unchanged["edit"], "unchanged");
        assert!(unchanged.get("apply_guidance").is_none());
    }

    fs::write(&target, "saved separately\n").unwrap();
    for (name, args) in proposals {
        assert!(matches!(
            tool(&run, name, args).await,
            ToolOutcome::Failed {
                code: Some(ToolFailureCode::RevisionMismatch),
                ..
            }
        ));
    }
    assert_eq!(fs::read_to_string(&target).unwrap(), "saved separately\n");

    let created = result(
        tool(
            &run,
            "write_file",
            json!({
                "path":"new.txt", "content":"new\n"
            }),
        )
        .await,
    );
    assert_eq!(created["edit"], "applied");
    assert!(created.get("apply_guidance").is_none());
    assert_eq!(
        fs::read_to_string(scratch.path().join("new.txt")).unwrap(),
        "new\n"
    );
    let empty = result(
        tool(
            &run,
            "write_file",
            json!({"path":"empty.txt", "content":""}),
        )
        .await,
    );
    assert_eq!(empty["bytes"], 0);
    assert!(
        empty["diff"]
            .as_str()
            .unwrap()
            .contains("index 0000000..e69de29\n")
    );
    let first = result(tool(&run, "read_file", json!({"path":"empty.txt"})).await);
    assert_eq!(first["lines"], json!([]));
    assert_eq!(first["truncated"], false);
}

#[test]
fn competing_creators_publish_exactly_one_complete_version() {
    let scratch = scratch();
    let root = Root::open(scratch.path()).unwrap();
    let relative = Relative::parse("race.txt").unwrap();
    let cancel = CancellationToken::new();
    let (mut first_parent, target) = root.create_target(&relative, &cancel).unwrap();
    let (mut second_parent, _) = root.create_target(&relative, &cancel).unwrap();
    let first = files::StagedFile::new(&first_parent, scratch.path(), "one\r\n").unwrap();
    let second = files::StagedFile::new(&second_parent, scratch.path(), "two\r\n").unwrap();
    let barrier = std::sync::Barrier::new(2);
    let (left, right) = std::thread::scope(|scope| {
        let target = &target;
        let barrier = &barrier;
        let other = scope.spawn(move || {
            barrier.wait();
            first.publish(target, &mut first_parent)
        });
        barrier.wait();
        let right = second.publish(target, &mut second_parent);
        (other.join().unwrap(), right)
    });
    let winner = match (left, right) {
        (Ok(()), Err(Error::Conflict)) => b"one\r\n",
        (Err(Error::Conflict), Ok(())) => b"two\r\n",
        result => panic!("unexpected race result: {result:?}"),
    };
    assert_eq!(fs::read(target).unwrap(), winner);
    assert_eq!(fs::read_dir(scratch.path()).unwrap().count(), 1);
}

fn junction(alias: &Path, target: &Path) {
    let status = Command::new(runner::system32().unwrap().join("cmd.exe"))
        .args(["/d", "/c", "mklink", "/J"])
        .arg(alias)
        .arg(target)
        .output()
        .unwrap();
    assert!(
        status.status.success(),
        "mklink failed: {:?}",
        String::from_utf8_lossy(&status.stderr)
    );
}

#[tokio::test]
async fn search_reports_reparse_omissions_while_copy_planning_rejects_them() {
    let scratch = scratch();
    let root = scratch.path().join("repo");
    let outside = scratch.path().join("outside");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir(&outside).unwrap();
    fs::write(root.join("src/visible.txt"), "fixture_match\n").unwrap();
    fs::write(outside.join("outside.txt"), "fixture_match\n").unwrap();
    junction(&root.join("src").join("link"), &outside);

    let workspace = Workspace::open(
        &root,
        WorkspaceGrant::default(),
        WorkspacePrograms::default(),
    )
    .unwrap();
    let run = workspace.start_run();
    let names = result(
        tool(
            &run,
            "search",
            json!({
                "path": "src", "mode": "filename", "pattern": r"\.txt$"
            }),
        )
        .await,
    );
    let content = result(tool(&run, "search", json!({"pattern": "fixture_match"})).await);
    assert_eq!(names["matches"], json!(["src/visible.txt"]));
    assert_eq!(
        content["matches"],
        json!(["src/visible.txt:1:fixture_match"])
    );
    for search in [names, content] {
        assert_eq!(search["truncated"], true);
        assert_eq!(search["truncation_reason"], "reparse_points");
        assert_eq!(search["skipped_reparse_entries"], 1);
    }
    let listing = result(tool(&run, "list_files", json!({"path": "src"})).await);
    assert_eq!(
        listing["entries"],
        json!([{"path": "src/visible.txt", "kind": "file"}])
    );
    assert_eq!(listing["skipped_reparse_entries"], 1);
    let root_listing = result(tool(&run, "list_files", json!({})).await);
    assert_eq!(root_listing["entries"][0]["copy_status"], "unavailable");
}

#[cfg(feature = "service")]
#[tokio::test]
async fn plan_command_reads_copy_and_cannot_write_copy_or_live_file() {
    let scratch = scratch();
    let root = scratch.path();
    fs::create_dir(root.join("src")).unwrap();
    let live = root.join("src").join("note.txt");
    fs::write(&live, "original").unwrap();
    let run = Workspace::open_granted(
        root,
        WorkspaceGrant { allow_shell: true, ..WorkspaceGrant::default() },
        WorkspacePrograms::default(),
        true,
    ).unwrap().start_run();
    let inspection = result(tool(&run, "inspect_command", json!({
        "path": "src", "command": "type note.txt"
    })).await);
    assert_eq!(inspection["stdout"], "original");
    assert_eq!(inspection["execution_mode"], "isolated");
    for target in ["note.txt".to_owned(), format!("\"{}\"", live.display())] {
        let write = result(tool(&run, "inspect_command", json!({
            "path": "src", "command": format!("echo modified > {target}")
        })).await);
        assert_ne!(write["exit_code"], 0);
    }
    assert_eq!(fs::read_to_string(live).unwrap(), "original");
}

#[tokio::test]
async fn delete_directory_only_removes_empty_granted_directories() {
    let scratch = scratch();
    let root = scratch.path().join("repo");
    let outside = scratch.path().join("outside");
    fs::create_dir(&outside).unwrap();
    for path in ["parent/empty", "occupied", "protected", "reserved"] {
        fs::create_dir_all(root.join(path)).unwrap();
    }
    fs::write(root.join("occupied/.env"), "hidden child").unwrap();
    fs::write(root.join("file.txt"), "file").unwrap();
    junction(&root.join("junction"), &outside);
    let run = Workspace::open(
        &root,
        WorkspaceGrant {
            allow_write: true,
            protected_paths: vec!["protected".into(), "reserved/settings.txt".into()],
            ..Default::default()
        },
        WorkspacePrograms::default(),
    )
    .unwrap()
    .start_run();
    let read_only = Workspace::open(
        &root,
        WorkspaceGrant::default(),
        WorkspacePrograms::default(),
    )
    .unwrap()
    .start_run();
    let args = json!({"path": "parent/empty"});
    assert!(run.requires_approval(&call(&run, "delete_directory", args.clone())));
    assert_eq!(
        tool(&read_only, "delete_directory", args.clone()).await,
        ToolOutcome::Denied
    );
    for path in [
        ".",
        "protected",
        "reserved",
        "junction",
        "file.txt",
        "../outside",
    ] {
        assert_eq!(
            tool(&run, "delete_directory", json!({"path": path})).await,
            ToolOutcome::Denied,
            "{path}"
        );
    }
    assert_eq!(
        tool(&run, "delete_directory", json!({"path": "occupied"})).await,
        Error::DirectoryNotEmpty.tool_failure()
    );
    assert_eq!(
        fs::read_to_string(root.join("occupied/.env")).unwrap(),
        "hidden child"
    );
    assert!(outside.is_dir());
    assert_eq!(
        tool(&run, "delete_directory", args.clone()).await,
        ToolOutcome::Applied {
            result: json!({"path": "parent/empty", "deleted": true, "pending_handles": false})
        }
    );
    assert!(!root.join("parent/empty").exists());
    assert!(root.join("parent").is_dir());
    assert!(matches!(
        tool(&run, "delete_directory", args).await,
        ToolOutcome::Failed {
            code: Some(ToolFailureCode::NotFound),
            ..
        }
    ));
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
            code: None,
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

#[test]
fn runner_cancels_a_live_descendant_and_bounds_command_output() {
    let sandbox = runner::Sandbox::new(true).unwrap();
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
                &cmd,
                runner::Arguments::Cmd("hold.cmd", false),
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
            &cmd,
            runner::Arguments::Cmd(
                "for /l %i in (0,1,9999) do @echo xxxxxxxxxxxxxxxxxxxxx",
                false,
            ),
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
fn appcontainer_loopback_fixture() {
    use std::{
        env,
        io::ErrorKind,
        net::{SocketAddr, TcpStream},
    };
    let Ok(address) = env::var("OPTIMAL_PHASE2_TEST_LOOPBACK") else {
        return;
    };
    assert!(env::var_os("OPENROUTER_API_KEY").is_none());
    let address: SocketAddr = address.parse().unwrap();
    let attempt = TcpStream::connect_timeout(&address, Duration::from_millis(750));
    assert!(matches!(attempt, Err(error)
        if matches!(error.kind(), ErrorKind::PermissionDenied | ErrorKind::TimedOut)));
}

#[test]
fn appcontainer_cannot_reach_the_hosts_loopback_listener() {
    use std::{
        env,
        io::ErrorKind,
        net::{TcpListener, TcpStream},
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let control = TcpStream::connect(address).unwrap();
    assert_eq!(listener.accept().unwrap().1, control.local_addr().unwrap());
    listener.set_nonblocking(true).unwrap();
    let sandbox = runner::Sandbox::new(false).unwrap();
    let executable = sandbox.bin.join("loopback.exe");
    fs::copy(env::current_exe().unwrap(), &executable).unwrap();
    let response = sandbox
        .run(
            &executable,
            runner::Arguments::Argv(&[
                "--exact".into(),
                "workspace::tests::appcontainer_loopback_fixture".into(),
            ]),
            &[("OPTIMAL_PHASE2_TEST_LOOPBACK", &address.to_string())],
            &CancellationToken::new(),
            // Starting a cold copy of the test executable can take several
            // seconds on Windows. The child still limits its connection attempt.
            Duration::from_secs(20),
            runner::OUTPUT_LIMIT,
        )
        .unwrap();
    assert_eq!(
        response.code,
        Some(0),
        "{}",
        String::from_utf8_lossy(&response.stdout)
    );
    assert!(String::from_utf8_lossy(&response.stdout).contains("1 passed"));
    assert!(matches!(listener.accept(), Err(error) if error.kind() == ErrorKind::WouldBlock));
}

#[tokio::test]
async fn byte_offsets_are_zero_based_utf8_indices_after_the_bom() {
    let scratch = scratch();
    fs::write(
        scratch.path().join("offsets.txt"),
        "\u{feff}UNTRUSTED\r\né🧪z\r\nlast\r\n",
    )
    .unwrap();
    let run = workspace(scratch.path()).start_run();
    for (line, offset, expected) in [
        (1, 1, "NTRUSTED"),
        (2, 0, "é🧪z"),
        (2, 2, "🧪z"),
        (2, 6, "z"),
        (2, 7, ""),
    ] {
        let page = result(
            tool(
                &run,
                "read_file",
                json!({"path":"offsets.txt", "start_line":line,"byte_offset":offset,"max_lines":1}),
            )
            .await,
        );
        assert_eq!(page["lines"][0]["text"], expected);
        assert_eq!(page["next_line"], line + 1);
        assert_eq!(page["bom"], true);
    }
    for offset in [1, 3, 4, 5, 8] {
        let error = tool(
            &run,
            "read_file",
            json!({"path":"offsets.txt", "start_line":2,"byte_offset":offset}),
        )
        .await;
        assert!(matches!(
            error,
            ToolOutcome::Failed {
                code: Some(ToolFailureCode::InvalidByteOffset),
                ..
            }
        ));
    }
    assert_eq!(
        tool(
            &run,
            "read_file",
            json!({"path":"offsets.txt", "start_line":4})
        )
        .await,
        Error::StartLineOutOfRange(4).tool_failure()
    );
    assert_eq!(
        tool(
            &run,
            "read_file",
            json!({"path":"offsets.txt", "start_line":-5})
        )
        .await,
        Error::InvalidStartLine.tool_failure()
    );
}

#[tokio::test]
async fn oversized_utf8_line_has_a_forward_continuation() {
    let scratch = scratch();
    let line = "界\\".repeat(6_000);
    fs::write(
        scratch.path().join("long.txt"),
        format!("{line}\r\nafter\r\n"),
    )
    .unwrap();
    let workspace = workspace(scratch.path());
    let run = workspace.start_run();
    let mut offset = 0;
    let mut collected = String::new();
    loop {
        let page = result(
            tool(
                &run,
                "read_file",
                json!({
                    "path": "long.txt", "start_line": 1, "max_lines": 1, "byte_offset": offset,
                }),
            )
            .await,
        );
        collected.push_str(page["lines"][0]["text"].as_str().unwrap());
        assert_eq!(
            page["next_line"],
            if page["next_byte_offset"].is_null() {
                2
            } else {
                1
            }
        );
        let Some(next) = page["next_byte_offset"].as_u64() else {
            break;
        };
        assert!(next > offset);
        offset = next;
    }
    assert_eq!(collected, line);
    let tail = result(
        tool(
            &run,
            "read_file",
            json!({"path":"long.txt", "start_line":2}),
        )
        .await,
    );
    assert_eq!(tail["lines"], json!([{"number":2, "text":"after"}]));
    assert_eq!(tail["truncated"], false);
}

#[tokio::test]
async fn large_generated_tree_does_not_block_scoped_search_shell_or_git() {
    let scratch = scratch();
    let path = scratch.path();
    fs::create_dir(path.join("src")).unwrap();
    fs::create_dir(path.join("target")).unwrap();
    fs::create_dir(path.join("references")).unwrap();
    fs::create_dir(path.join("references/nested")).unwrap();
    git(&path.join("references/nested"), &["init", "-q"]);
    fs::write(path.join("src/main.rs"), "visible_marker\n").unwrap();
    fs::write(path.join("target/tracked.txt"), "fixture\n").unwrap();
    fs::write(path.join(".gitignore"), "/target/\n").unwrap();
    git(path, &["init", "-q"]);
    git(path, &["add", ".gitignore", "src"]);
    git(path, &["add", "-f", "target/tracked.txt"]);
    git(path, &["commit", "-qm", "fixture"]);
    for index in 0..=8192 {
        fs::File::create(path.join(format!("target/{index:05}.bin"))).unwrap();
    }
    fs::write(path.join("src/main.rs"), "visible_marker\nchanged\n").unwrap();
    let workspace = workspace(path);
    let run = workspace.start_run();
    let listing = result(tool(&run, "list_files", json!({})).await);
    assert!(
        listing["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["path"] == "target" && entry["copy_status"] == "excluded")
    );
    let search = result(
        tool(
            &run,
            "search",
            json!({"path":"src","pattern":"visible_marker"}),
        )
        .await,
    );
    assert_eq!(search["matches"], json!(["src/main.rs:1:visible_marker"]));
    for mode in ["content", "filename"] {
        let excluded = result(
            tool(
                &run,
                "search",
                json!({"path":"target", "pattern":"fixture", "mode":mode}),
            )
            .await,
        );
        assert_eq!(excluded["matches"], json!([]));
        assert_eq!(excluded["truncated"], true);
        assert_eq!(excluded["truncation_reason"], "path_excluded");
    }
    let output = result(tool(&run, "execute_command", json!({"command":"echo hi"})).await);
    assert_eq!(output["exit_code"], 0);
    assert_eq!(output["stdout"].as_str().unwrap().trim(), "hi");
    let status = result(tool(&run, "git_status", json!({})).await);
    assert_eq!(
        status["porcelain"].as_str().unwrap().trim(),
        "M src/main.rs"
    );
    assert_eq!(
        status["excluded_directories"],
        json!(["references/nested", "target"])
    );

    // The excluded tree still participates in the source permission check on each call.
    let acl = Command::new(runner::system32().unwrap().join("icacls.exe"))
        .arg(path.join("target/08000.bin"))
        .args(["/grant", "*S-1-15-2-2:(R)"])
        .output()
        .unwrap();
    assert!(acl.status.success(), "{acl:?}");
    assert!(matches!(
        isolated_command(&run, ".", "echo hi"),
        Err(Error::ScopeUnavailable)
    ));
    let host = result(tool(&run, "execute_command", json!({"command":"echo hi"})).await);
    assert_eq!(host["execution_mode"], "host");
    assert_eq!(host["exit_code"], 0);
}

#[test]
fn shell_deadline_covers_the_workspace_audit() {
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
    let Err(error) = outcome else {
        panic!("the audit should exceed its deadline");
    };
    assert!(matches!(error, Error::SetupTimeout(AUDIT_STAGE)));
    assert!(matches!(
        error.tool_failure(),
        ToolOutcome::Failed { message, .. } if message.contains("entire workspace root")
    ));
}

#[tokio::test]
async fn shell_and_git_scope_copy_to_one_directory_and_still_audit_the_source() {
    let scratch = scratch();
    let root = scratch.path();
    fs::create_dir_all(root.join("project/child")).unwrap();
    fs::create_dir(root.join("project/docs")).unwrap();
    git(root, &["init", "-q"]);
    fs::write(root.join(".gitignore"), "*.ignored\n").unwrap();
    fs::write(root.join("project/.gitattributes"), "*.txt text\n").unwrap();
    fs::write(root.join("project/child/file.txt"), "base\n").unwrap();
    fs::write(root.join("other.txt"), "outside\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "fixture baseline"]);
    fs::write(root.join("project/child/file.txt"), "staged\n").unwrap();
    git(root, &["add", "project/child/file.txt"]);
    fs::write(root.join("project/child/file.txt"), "unstaged\n").unwrap();
    fs::write(root.join("other.txt"), "outside changed\n").unwrap();
    fs::write(root.join("project/child/skip.ignored"), "ignored\n").unwrap();
    let large = root.join("oversized.bin");
    fs::File::create(&large)
        .unwrap()
        .set_len(33 * 1024 * 1024)
        .unwrap();
    let run = workspace(root).start_run();
    let command = "type file.txt & if exist ..\\..\\other.txt echo unexpected";
    let shell = isolated_command(&run, "PROJECT/child", command).unwrap();
    assert_eq!(shell["stdout"].as_str().unwrap().trim(), "unstaged");
    assert_eq!(shell["copy_scope"], "project/child");
    assert_eq!(shell["execution_mode"], "isolated");
    assert!(shell.get("scope_note").is_none());
    let failed = isolated_command(&run, "project/child", r"cd ..\docs").unwrap();
    assert_ne!(failed["exit_code"], 0);
    assert_eq!(failed["copy_scope"], "project/child");
    let note = failed["scope_note"].as_str().unwrap();
    assert!(note.contains("outside") && note.contains("common parent"));
    for stream in ["stdout", "stderr"] {
        assert!(!failed[stream].as_str().unwrap().contains(note));
    }
    assert!(root.join("project/docs").is_dir());
    let diff = result(tool(&run, "git_diff", json!({"path":"project/child"})).await);
    assert!(
        diff["porcelain"]
            .as_str()
            .unwrap()
            .contains("MM project/child/file.txt")
    );
    assert!(diff["staged"].as_str().unwrap().contains("+staged"));
    assert!(diff["unstaged"].as_str().unwrap().contains("+unstaged"));
    assert!(!diff.to_string().contains("other.txt"));
    assert!(!diff.to_string().contains("skip.ignored"));
    let inside = result(tool(&run, "read_file", json!({"path":"project/child/file.txt"})).await);
    result(tool(&run, "propose_edit", json!({
        "path":"project/child/file.txt", "revision":inside["revision"], "old_text":"unstaged", "new_text":"preview"
    })).await);
    let preview = result(
        tool(
            &run,
            "execute_command",
            json!({
                "path":"project/child", "command":"type file.txt", "use_preview":true
            }),
        )
        .await,
    );
    assert_eq!(preview["stdout"].as_str().unwrap().trim(), "preview");
    assert_eq!(
        fs::read_to_string(root.join("project/child/file.txt")).unwrap(),
        "unstaged\n"
    );
    assert!(matches!(
        isolated_command(&run, ".", "echo full"),
        Err(Error::CopyFileLimit { .. })
    ));
    assert!(matches!(
        tool(&run, "git_status", json!({"path":"."})).await,
        ToolOutcome::Failed {
            code: Some(ToolFailureCode::LimitExceeded),
            ..
        }
    ));
    let read = result(tool(&run, "read_file", json!({"path":"other.txt"})).await);
    assert_eq!(result(tool(&run, "propose_edit", json!({
        "path":"other.txt", "revision":read["revision"], "old_text":"changed", "new_text":"preview"
    })).await)["edit"], "unapplied");
    assert_eq!(
        tool(
            &run,
            "execute_command",
            json!({
                "path":"project/child", "command":"echo preview", "use_preview":true
            })
        )
        .await,
        Error::PreviewPathOutsideCopy.tool_failure()
    );

    let status = Command::new(runner::system32().unwrap().join("icacls.exe"))
        .arg(large)
        .args(["/grant", "*S-1-15-2-2:(R)"])
        .status()
        .unwrap();
    assert!(status.success());
    assert!(matches!(
        isolated_command(&run, "project/child", "echo blocked"),
        Err(Error::ScopeUnavailable)
    ));
    assert_eq!(
        tool(&run, "git_status", json!({"path":"project/child"})).await,
        ToolOutcome::Denied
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
                "command": "for /L %i in (1,1,20000) do @echo 012345678901234567890123456789"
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
                "output_ref":capped["command_output_ref"], "stream":"stdout", "offset":258048
            }),
        )
        .await,
    );
    assert_eq!(page["text"].as_str().unwrap().len(), 2048);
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
    let sandbox = runner::Sandbox::new(true).unwrap();
    fs::write(
        sandbox.work.join("hold.cmd"),
        "@echo off\r\n:loop\r\ngoto loop\r\n",
    )
    .unwrap();
    let cancel = CancellationToken::new();
    let program = runner::system32().unwrap().join("cmd.exe");
    let outcome = sandbox.run_until(
        &program,
        runner::Arguments::Cmd("hold.cmd", false),
        &[],
        SubprocessDeadline::new(&cancel, Duration::from_secs(2)),
        runner::OUTPUT_LIMIT,
    );
    let outcome = outcome.unwrap();
    assert!(matches!(outcome.stop, Some(runner::CommandStop::Timeout)));
    assert!(outcome.truncated);
    let recovery = sandbox
        .run(
            &program,
            runner::Arguments::Cmd("echo alive", false),
            &[],
            &cancel,
            Duration::from_secs(5),
            runner::OUTPUT_LIMIT,
        )
        .unwrap();
    assert_eq!(recovery.code, Some(0));
}

#[tokio::test]
#[ignore = "measures a caller-selected Windows workspace"]
async fn measure_shell_startup_on_windows_workspace() {
    let root = PathBuf::from(
        std::env::var_os("OPTIMAL_SHELL_BENCHMARK_ROOT").expect("set OPTIMAL_SHELL_BENCHMARK_ROOT"),
    );
    let workspace = workspace(&root);
    let scope = std::env::var("OPTIMAL_SHELL_BENCHMARK_PATH").unwrap_or_else(|_| ".".into());
    let path = workspace
        .0
        .scoped(&scope)
        .expect("valid workspace directory");
    let run = workspace.start_run();
    for _ in 0..2 {
        let [audit, sandbox, snapshot] =
            view::measure_shell_setup(&workspace.0, &path, &CancellationToken::new()).unwrap();
        println!(
            "setup path={} source_audit={:.3}ms sandbox_creation={:.3}ms snapshot_copy={:.3}ms",
            path.text(),
            audit.as_secs_f64() * 1000.0,
            sandbox.as_secs_f64() * 1000.0,
            snapshot.as_secs_f64() * 1000.0,
        );
        let start = Instant::now();
        let output = isolated_command(&run, path.text(), "echo RETEST_ALIVE").unwrap();
        println!(
            "execute_command elapsed {:.2}s",
            start.elapsed().as_secs_f64()
        );
        assert_eq!(output["exit_code"], 0);
        assert_eq!(output["stdout"].as_str().unwrap().trim(), "RETEST_ALIVE");
    }
}

#[tokio::test]
async fn search_fallback_honors_ignore_rules_and_reports_copy_limits() {
    let scratch = scratch();
    let path = scratch.path();
    fs::create_dir(path.join("src")).unwrap();
    fs::create_dir(path.join("large")).unwrap();
    fs::File::create(path.join("large/data.bin"))
        .unwrap()
        .set_len(33 * 1024 * 1024)
        .unwrap();
    fs::write(path.join(".gitignore"), "*.tmp\n!keep.tmp\n").unwrap();
    fs::write(path.join("src/skip.tmp"), "fixture_match\n").unwrap();
    fs::write(path.join("src/keep.tmp"), "fixture_match\n").unwrap();
    let workspace = Workspace::open(
        path,
        WorkspaceGrant {
            allow_shell: true,
            ..WorkspaceGrant::default()
        },
        WorkspacePrograms::default(),
    )
    .unwrap();
    let run = workspace.start_run();
    let listing = result(tool(&run, "list_files", json!({})).await);
    assert!(
        listing["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["path"] == "large" && entry["copy_status"] == "over_limit")
    );
    let names = result(
        tool(
            &run,
            "search",
            json!({"path":"src","mode":"filename","pattern":r"\.tmp$"}),
        )
        .await,
    );
    assert_eq!(names["matches"], json!(["src/keep.tmp"]));
    let content = result(tool(&run, "search", json!({"pattern":"fixture_match"})).await);
    assert_eq!(content["matches"], json!(["src/keep.tmp:1:fixture_match"]));
    assert!(matches!(isolated_command(&run, ".", "echo hi"),
        Err(Error::CopyFileLimit { path, .. }) if path == "large/data.bin"));
    let output = tool(&run, "execute_command", json!({"command":"x".repeat(4097)})).await;
    assert!(
        matches!(output, ToolOutcome::Failed { message, code: Some(ToolFailureCode::LimitExceeded) }
        if message.contains("4096-byte input limit"))
    );
    let read = tool(
        &run,
        "read_file",
        json!({"path":"src/keep.tmp","max_lines":450}),
    )
    .await;
    assert!(
        matches!(read, ToolOutcome::Failed { message, code: Some(ToolFailureCode::LimitExceeded) } if message.contains("400-line page limit"))
    );
}

#[tokio::test]
async fn run_edit_tracker_summarizes_net_changes_and_undo_rejects_external_edits() {
    use crate::presentation::diff::RunFileStatus;

    let scratch = scratch();
    let root = scratch.path();
    fs::write(root.join("modify.txt"), "one\ntwo\n").unwrap();
    fs::write(root.join("remove.txt"), "gone\nline2\n").unwrap();
    fs::write(root.join("revert.txt"), "same\n").unwrap();

    let ws = workspace(root);
    let run = ws.start_run();
    let tracker = run.tracker();

    // Edit modify.txt twice -> net change is "one\nthree\nfour\n"
    let read_mod = result(tool(&run, "read_file", json!({"path":"modify.txt"})).await);
    let rev_mod = read_mod["revision"].as_str().unwrap().to_owned();
    result(
        tool(
            &run,
            "edit_file",
            json!({"path":"modify.txt","revision":rev_mod,"old_text":"two","new_text":"three"}),
        )
        .await,
    );
    let read_mod2 = result(tool(&run, "read_file", json!({"path":"modify.txt"})).await);
    let rev_mod2 = read_mod2["revision"].as_str().unwrap().to_owned();
    result(
        tool(
            &run,
            "edit_file",
            json!({"path":"modify.txt","revision":rev_mod2,"old_text":"three","new_text":"three\nfour"}),
        )
        .await,
    );

    // Edit revert.txt and edit it back -> net 0 changes
    let rev_rev = result(tool(&run, "read_file", json!({"path":"revert.txt"})).await)["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    result(
        tool(
            &run,
            "edit_file",
            json!({"path":"revert.txt","revision":rev_rev,"old_text":"same","new_text":"temp"}),
        )
        .await,
    );
    let rev_rev2 = result(tool(&run, "read_file", json!({"path":"revert.txt"})).await)["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    result(
        tool(
            &run,
            "edit_file",
            json!({"path":"revert.txt","revision":rev_rev2,"old_text":"temp","new_text":"same"}),
        )
        .await,
    );

    // Create a new file and delete an existing file
    result(
        tool(
            &run,
            "write_file",
            json!({"path":"docs/added.md","content":"hello\nworld\n"}),
        )
        .await,
    );
    let rev_del = result(tool(&run, "read_file", json!({"path":"remove.txt"})).await)["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    result(
        tool(
            &run,
            "delete_file",
            json!({"path":"remove.txt","revision":rev_del}),
        )
        .await,
    );

    run.finish_run().await;
    let edits = tracker
        .finalize(Vec::new(), &CancellationToken::new())
        .await
        .unwrap()
        .expect("expected edits");
    assert_eq!(edits.files.len(), 3);
    assert_eq!(edits.files[0].path, "docs/added.md");
    assert_eq!(edits.files[0].status, RunFileStatus::Created);
    assert_eq!((edits.files[0].added, edits.files[0].removed), (2, 0));
    assert_eq!(edits.files[1].path, "modify.txt");
    assert_eq!(edits.files[1].status, RunFileStatus::Modified);
    assert_eq!((edits.files[1].added, edits.files[1].removed), (2, 1));
    assert_eq!(edits.files[2].path, "remove.txt");
    assert_eq!(edits.files[2].status, RunFileStatus::Deleted);
    assert_eq!((edits.files[2].added, edits.files[2].removed), (0, 2));
    assert_eq!((edits.total_added, edits.total_removed), (4, 3));

    // Conflict check: modifying a touched file externally blocks Undo
    fs::write(root.join("modify.txt"), "external change\n").unwrap();
    let entries: Vec<_> = edits
        .files
        .iter()
        .map(|f| {
            let baseline = match f.path.as_str() {
                "modify.txt" => Some(b"one\ntwo\n".to_vec()),
                "remove.txt" => Some(b"gone\nline2\n".to_vec()),
                _ => None,
            };
            UndoFileEntry {
                path: f.path.clone(),
                baseline,
                post_sha256: f.post_sha256.clone(),
            }
        })
        .collect();
    assert!(
        undo_run_edits(root.to_path_buf(), WorkspaceGrant::default(), entries)
            .await
            .is_err()
    );
    assert_eq!(
        fs::read_to_string(root.join("modify.txt")).unwrap(),
        "external change\n"
    );

    // Restore post-run state and verify Undo succeeds cleanly
    fs::write(root.join("modify.txt"), "one\nthree\nfour\n").unwrap();
    let entries: Vec<_> = edits
        .files
        .iter()
        .map(|f| {
            let baseline = match f.path.as_str() {
                "modify.txt" => Some(b"one\ntwo\n".to_vec()),
                "remove.txt" => Some(b"gone\nline2\n".to_vec()),
                _ => None,
            };
            UndoFileEntry {
                path: f.path.clone(),
                baseline,
                post_sha256: f.post_sha256.clone(),
            }
        })
        .collect();
    undo_run_edits(root.to_path_buf(), WorkspaceGrant::default(), entries)
        .await
        .unwrap();
    assert!(!root.join("docs/added.md").exists());
    assert_eq!(
        fs::read_to_string(root.join("modify.txt")).unwrap(),
        "one\ntwo\n"
    );
    assert_eq!(
        fs::read_to_string(root.join("remove.txt")).unwrap(),
        "gone\nline2\n"
    );
}

#[tokio::test]
async fn preview_isolation_unavailable_reports_offending_reparse_path_and_multiline_commands_run_all_lines() {
    let scratch = scratch();
    let root = scratch.path().join("repo");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("probe.txt"), "before\n").unwrap();
    fs::write(root.join("bin.dat"), [0xff_u8, 0x00, 0xfe]).unwrap();
    let outside = scratch.path().join("outside-target");
    fs::create_dir(&outside).unwrap();
    fs::create_dir_all(root.join("target")).unwrap();
    junction(&root.join("target").join("audit-link"), &outside);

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
                message.contains("target/audit-link"),
                "expected offending reparse path in message, got: {message}"
            );
        }
        other => panic!("expected PreviewIsolationUnavailable, got {other:?}"),
    }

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
