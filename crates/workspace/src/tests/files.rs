use super::*;
use crate::files;

#[test]
fn sibling_reads_share_only_a_live_parent_pin() {
    let dir = scratch();
    let folder = dir.path().join("src");
    fs::create_dir(&folder).unwrap();
    let workspace = workspace(dir.path());
    let root = &workspace.0.root;
    let first = Relative::parse("src/one").unwrap();
    let second = Relative::parse("src/two").unwrap();
    let (a, _) = root.read_target(&first).unwrap();
    let (b, target) = root.read_target(&second).unwrap();
    assert!(Arc::ptr_eq(&a, &b));
    assert_eq!(target, b.path.join("two"));
    drop((a, b));
    fs::rename(folder, dir.path().join("old")).unwrap();
    assert!(root.read_target(&first).is_err());
}

#[test]
fn sized_reads_keep_the_file_limit_and_reject_short_input() {
    let dir = scratch();
    let path = dir.path().join("example");
    fs::write(&path, b"hello").unwrap();
    let path = fs::canonicalize(path).unwrap();
    let open = || paths::open_file(&path).unwrap();
    assert_eq!(paths::read_sized(&open(), 5, 5).unwrap(), b"hello");
    assert!(matches!(
        paths::read_sized(&open(), 5, 4),
        Err(Error::ReadFileLimit { limit: 4 })
    ));
    assert!(matches!(
        paths::read_sized(&open(), 6, 6),
        Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof
    ));
    fs::write(&path, []).unwrap();
    assert!(paths::read_sized(&open(), 0, 0).unwrap().is_empty());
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
    let definition = run
        .definitions()
        .iter()
        .find(|definition| definition.name == "delete_file")
        .unwrap();
    assert!(
        definition.description.contains("omit preview"),
        "{}",
        definition.description
    );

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
        Error::DestinationExists.tool_failure()
    );

    run.finish_run().await;
    let fresh_run = workspace(directory.path()).start_run();
    assert_eq!(
        tool(
            &fresh_run,
            "write_file",
            json!({"path": "note.txt", "restore_deleted": true})
        )
        .await,
        Error::DestinationExists.tool_failure()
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
        (ToolOutcome::Applied { .. }, ToolOutcome::Failed { message, code }) => {
            assert_eq!(code, Some(ToolFailureCode::DestinationExists));
            assert_eq!(message, Error::DestinationExists.to_string());
            "first"
        }
        (ToolOutcome::Failed { message, code }, ToolOutcome::Applied { .. }) => {
            assert_eq!(code, Some(ToolFailureCode::DestinationExists));
            assert_eq!(message, Error::DestinationExists.to_string());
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

    fs::create_dir(scratch.path().join("adir")).unwrap();
    let dir_read = tool(&run, "read_file", json!({"path":"adir"})).await;
    assert_eq!(dir_read, Error::IsADirectory.tool_failure());
    let empty_pattern = tool(&run, "search", json!({"pattern":""})).await;
    assert_eq!(empty_pattern, Error::EmptySearchPattern.tool_failure());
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
    let matching = tool(
        &run,
        "search",
        json!({"mode":"filename","pattern":"unreadable"}),
    )
    .await;
    let unrelated = tool(
        &run,
        "search",
        json!({"mode":"filename","pattern":"regular"}),
    )
    .await;
    set_acl(&["/remove:d", "*S-1-1-0"]);
    for outcome in [permission, matching] {
        assert!(matches!(
            outcome,
            ToolOutcome::Failed {
                code: Some(PermissionDenied),
                ..
            }
        ));
    }
    assert_eq!(result(unrelated)["matches"], json!(["regular.txt"]));
    let protected = tool(&run, "read_file", json!({"path":"protected.txt"})).await;
    assert!(matches!(
        protected,
        ToolOutcome::Failed {
            code: Some(ToolFailureCode::NotFound),
            ..
        }
    ));
    fs::create_dir(scratch.path().join("adir")).unwrap();
    let dir_read = tool(&run, "read_file", json!({"path":"adir"})).await;
    assert_eq!(dir_read, Error::IsADirectory.tool_failure());
    let empty_pattern = tool(&run, "search", json!({"pattern":""})).await;
    assert_eq!(empty_pattern, Error::EmptySearchPattern.tool_failure());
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
    assert!(matches!(
        tool(&run, "delete_directory", json!({"path": "."})).await,
        ToolOutcome::Failed {
            code: Some(ToolFailureCode::PermissionDenied),
            message,
            ..
        } if message.contains("workspace root")
    ));
    assert!(matches!(
        tool(&run, "delete_directory", json!({"path": "junction"})).await,
        ToolOutcome::Failed {
            code: Some(ToolFailureCode::PermissionDenied),
            message,
            ..
        } if message.contains("not allowed")
    ));
    assert_eq!(
        tool(&run, "delete_directory", json!({"path": "file.txt"})).await,
        Error::NotADirectory.tool_failure()
    );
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
    let line = "界\\".repeat(14_000);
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
                    "path": "long.txt", "start_line": 1, "max_lines": 1, "byte_offset": offset, "max_line_chars": 65536,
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
        let used = page["lines"][0].to_string().len() + 1;
        assert!((files::READ_LINES_JSON_BYTES - 2..=files::READ_LINES_JSON_BYTES).contains(&used));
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
async fn typical_markdown_file_is_read_in_one_page_by_default() {
    let scratch = scratch();
    let lines: Vec<String> = (1..=238)
        .map(|number| format!("- item {number}: {}", "x".repeat(140)))
        .collect();
    fs::write(scratch.path().join("notes.md"), lines.join("\n") + "\n").unwrap();
    let run = workspace(scratch.path()).start_run();
    let page = result(tool(&run, "read_file", json!({"path": "notes.md"})).await);
    assert_eq!(page["truncated"], false);
    assert!(page["next_line"].is_null());
    assert!(page["next_byte_offset"].is_null());
    let entries = page["lines"].as_array().unwrap();
    assert_eq!(entries.len(), 238);
    assert_eq!(entries[237]["number"], 238);
    assert_eq!(entries[237]["text"], lines[237]);
}

#[tokio::test]
async fn full_page_budget_exceeds_the_old_line_cap_and_continues() {
    let scratch = scratch();
    let lines: Vec<String> = (1..=1000)
        .map(|number| format!("line {number}: {}", "y".repeat(100)))
        .collect();
    fs::write(scratch.path().join("large.txt"), lines.join("\n") + "\n").unwrap();
    let run = workspace(scratch.path()).start_run();
    let mut start = 1;
    let mut collected = Vec::new();
    let mut first_page = 0;
    loop {
        let page = result(
            tool(
                &run,
                "read_file",
                json!({"path": "large.txt", "start_line": start}),
            )
            .await,
        );
        let entries = page["lines"].as_array().unwrap();
        if first_page == 0 {
            first_page = entries.len();
            assert!(
                first_page > 400,
                "page of {first_page} lines should exceed the old cap"
            );
            assert_eq!(page["truncated"], true);
            assert_eq!(page["next_line"].as_u64().unwrap() as usize, first_page + 1);
        }
        for entry in entries {
            assert_eq!(
                entry["number"].as_u64().unwrap() as usize,
                collected.len() + 1
            );
            collected.push(entry["text"].as_str().unwrap().to_owned());
        }
        let Some(next) = page["next_line"].as_u64() else {
            assert_eq!(page["truncated"], false);
            break;
        };
        start = next as usize;
    }
    assert_eq!(collected, lines);
}

#[tokio::test]
async fn escaped_line_entries_stay_within_the_serialized_budget() {
    let scratch = scratch();
    let lines: Vec<String> = (1..=300)
        .map(|number| format!("\"{number}{}", "\\".repeat(100)))
        .collect();
    fs::write(scratch.path().join("escaped.txt"), lines.join("\n") + "\n").unwrap();
    let run = workspace(scratch.path()).start_run();
    let mut start = 1;
    let mut collected = Vec::new();
    loop {
        let page = result(
            tool(
                &run,
                "read_file",
                json!({"path": "escaped.txt", "start_line": start}),
            )
            .await,
        );
        let entries = page["lines"].as_array().unwrap();
        let used: usize = entries
            .iter()
            .map(|entry| entry.to_string().len() + 1)
            .sum();
        assert!(
            used <= files::READ_LINES_JSON_BYTES,
            "serialized page of {used} bytes exceeds the budget"
        );
        for entry in entries {
            collected.push(entry["text"].as_str().unwrap().to_owned());
        }
        let Some(next) = page["next_line"].as_u64() else {
            break;
        };
        start = next as usize;
    }
    assert_eq!(collected, lines);
}

#[tokio::test]
async fn read_file_line_limit_and_definition_match_page_constants() {
    let scratch = scratch();
    fs::write(scratch.path().join("small.txt"), "one\n").unwrap();
    let run = workspace(scratch.path()).start_run();
    assert_eq!(
        tool(
            &run,
            "read_file",
            json!({"path": "small.txt", "max_lines": files::READ_MAX_LINES + 1}),
        )
        .await,
        Error::ReadLineLimit {
            limit: files::READ_MAX_LINES,
        }
        .tool_failure()
    );
    let definition = run
        .definitions()
        .iter()
        .find(|definition| definition.name == "read_file")
        .unwrap();
    assert!(
        definition
            .description
            .contains(&files::READ_MAX_LINES.to_string())
    );
    assert!(
        definition
            .description
            .contains(&files::READ_LINES_JSON_BYTES.to_string())
    );
}

#[tokio::test]
async fn list_revisions_returned_revisions_and_batch_file_ops_work() {
    let scratch = scratch();
    let root = scratch.path();
    fs::write(root.join("alpha.txt"), "one\ntwo\n").unwrap();
    fs::write(root.join("remove.txt"), "delete me\n").unwrap();
    fs::write(root.join("delta.txt"), "three\n").unwrap();

    let run = Workspace::open(
        root,
        WorkspaceGrant {
            allow_write: true,
            allow_shell: true,
            ..Default::default()
        },
        WorkspacePrograms::default(),
    )
    .unwrap()
    .start_run();
    let tracker = run.tracker();

    let listed = result(tool(&run, "list_files", json!({"include_revisions": true})).await);
    let entries = listed["entries"].as_array().unwrap();
    let alpha_rev = entries.iter().find(|e| e["path"] == "alpha.txt").unwrap()["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    let remove_rev = entries.iter().find(|e| e["path"] == "remove.txt").unwrap()["revision"]
        .as_str()
        .unwrap()
        .to_owned();

    let batch = result(
        tool(
            &run,
            "batch_file_ops",
            json!({
                "operations": [
                    {"action": "write", "path": "beta.txt", "content": "created in batch\n"},
                    {"action": "edit", "path": "alpha.txt", "revision": alpha_rev, "old_text": "two", "new_text": "TWO"},
                    {"action": "delete", "path": "remove.txt", "revision": remove_rev},
                    {"action": "edit", "path": "delta.txt", "revision": "0".repeat(64), "old_text": "three", "new_text": "THREE"},
                ]
            }),
        )
        .await,
    );
    let results = batch["results"].as_array().unwrap();
    assert_eq!(batch["status"], "partial");
    assert_eq!(batch["applied_count"], 3);
    assert_eq!(batch["unchanged_count"], 0);
    assert_eq!(batch["failed_count"], 1);
    assert_eq!(results.len(), 4);
    assert_eq!(results[0]["status"], "applied");
    assert!(results[0]["revision"].as_str().is_some());
    assert_eq!(results[1]["status"], "applied");
    assert!(results[1]["revision"].as_str().is_some());
    assert_eq!(results[2]["status"], "applied");
    assert_eq!(results[3]["status"], "failed");
    assert_eq!(results[3]["code"], "revision_mismatch");

    assert_eq!(
        fs::read_to_string(root.join("alpha.txt")).unwrap(),
        "one\nTWO\n"
    );
    assert_eq!(
        fs::read_to_string(root.join("beta.txt")).unwrap(),
        "created in batch\n"
    );
    assert!(!root.join("remove.txt").exists());

    run.finish_run().await;
    let edits = tracker
        .finalize(Vec::new(), &CancellationToken::new())
        .await
        .unwrap()
        .expect("batch edits tracked");
    assert_eq!(edits.files.len(), 3);
}

#[tokio::test]
async fn parallel_writes_to_new_nested_directories_succeed() {
    let dir = scratch();
    let root = dir.path();
    let run = Workspace::open(
        root,
        WorkspaceGrant {
            allow_write: true,
            allow_shell: true,
            ..Default::default()
        },
        WorkspacePrograms::default(),
    )
    .unwrap()
    .start_run();

    let (a, b, c) = tokio::join!(
        tool(
            &run,
            "write_file",
            json!({"path": "tool-test/alpha.txt", "content": "alpha"}),
        ),
        tool(
            &run,
            "write_file",
            json!({"path": "tool-test/server.py", "content": "print('ok')"}),
        ),
        tool(
            &run,
            "write_file",
            json!({"path": "tool-test/nested/gamma.txt", "content": "gamma"}),
        ),
    );
    for created in [a, b, c].map(result) {
        let read = result(tool(&run, "read_file", json!({"path":created["path"]})).await);
        assert_eq!(created["revision"], read["revision"]);
    }

    assert_eq!(
        fs::read_to_string(root.join("tool-test/alpha.txt")).unwrap(),
        "alpha"
    );
    assert_eq!(
        fs::read_to_string(root.join("tool-test/server.py")).unwrap(),
        "print('ok')"
    );
    assert_eq!(
        fs::read_to_string(root.join("tool-test/nested/gamma.txt")).unwrap(),
        "gamma"
    );
}

#[tokio::test]
async fn batch_noop_edit_reports_unchanged_and_success_outcome() {
    let scratch = scratch();
    let root = scratch.path();
    fs::write(root.join("note.txt"), "same\n").unwrap();
    let run = Workspace::open(
        root,
        WorkspaceGrant {
            allow_write: true,
            allow_shell: true,
            ..Default::default()
        },
        WorkspacePrograms::default(),
    )
    .unwrap()
    .start_run();
    let read = result(tool(&run, "read_file", json!({"path": "note.txt"})).await);
    let rev = read["revision"].as_str().unwrap();
    let outcome = tool(
        &run,
        "batch_file_ops",
        json!({
            "operations": [
                {"action": "edit", "path": "note.txt", "revision": rev, "old_text": "same", "new_text": "same"}
            ]
        }),
    )
    .await;
    match outcome {
        ToolOutcome::Success { result } => {
            assert_eq!(result["status"], "unchanged");
            assert_eq!(result["applied_count"], 0);
            assert_eq!(result["unchanged_count"], 1);
            assert_eq!(result["failed_count"], 0);
            assert_eq!(result["results"][0]["edit"], "unchanged");
            assert_eq!(result["results"][0]["status"], "unchanged");
        }
        other => panic!("expected Success for no-op batch edit, got {other:?}"),
    }
}

#[tokio::test]
async fn delete_directory_on_file_returns_not_a_directory_and_invalid_args_name_fields() {
    use ToolFailureCode::*;
    let scratch = scratch();
    let root = scratch.path();
    fs::write(root.join("note.txt"), "hello\n").unwrap();
    let run = Workspace::open(
        root,
        WorkspaceGrant {
            allow_write: true,
            allow_shell: true,
            ..Default::default()
        },
        WorkspacePrograms::default(),
    )
    .unwrap()
    .start_run();

    let del_file = tool(&run, "delete_directory", json!({"path": "note.txt"})).await;
    assert_eq!(del_file, Error::NotADirectory.tool_failure());

    let read = result(tool(&run, "read_file", json!({"path": "note.txt"})).await);
    let rev = read["revision"].as_str().unwrap();

    for (name, args, expected_substring) in [
        (
            "read_file",
            json!({"path": "note.txt", "max_lines": 0}),
            "max_lines",
        ),
        (
            "edit_file",
            json!({"path": "note.txt", "revision": rev, "old_text": "", "new_text": "x"}),
            "old_text",
        ),
    ] {
        let outcome = tool(&run, name, args).await;
        match outcome {
            ToolOutcome::Failed {
                code: Some(InvalidArgument),
                message,
            } => assert!(
                message.contains(expected_substring),
                "expected '{expected_substring}' in message for {name}, got: {message}"
            ),
            other => panic!("expected InvalidArgument for {name}, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn detailed_validation_errors_reach_the_caller() {
    use ToolFailureCode::InvalidArgument;
    let scratch = scratch();
    let root = scratch.path();
    fs::write(root.join("note.txt"), "hello\n").unwrap();
    fs::create_dir(root.join("folder")).unwrap();
    let run = Workspace::open(
        root,
        WorkspaceGrant {
            allow_write: true,
            allow_shell: true,
            ..Default::default()
        },
        WorkspacePrograms::default(),
    )
    .unwrap()
    .start_run();
    for (name, args, needle) in [
        (
            "batch_file_ops",
            json!({"operations": []}),
            "between 1 and 64",
        ),
        (
            "wait_for",
            json!({"kind": "sleep", "duration_ms": 0}),
            "duration_ms",
        ),
        (
            "wait_for",
            json!({"kind": "port", "port": 70000}),
            "port must be",
        ),
        (
            "http_request",
            json!({"url": "ftp://127.0.0.1/x"}),
            "http://",
        ),
        (
            "http_request",
            json!({"url": "http://127.0.0.1:1", "headers": "not-json"}),
            "headers",
        ),
        (
            "write_file",
            json!({"path": "propose.txt", "content": "x", "propose": true}),
            "propose requires",
        ),
        (
            "search",
            json!({"pattern": "x", "max_matches": 0}),
            "max_matches",
        ),
        (
            "read_command_output",
            json!({"output_ref": "x", "stream": "stdout", "max_bytes": 3}),
            "max_bytes",
        ),
        ("execute_command", json!({"command": ""}), "non-empty"),
        (
            "git_status",
            json!({"path": ".", "file": "note.txt"}),
            "path or file",
        ),
        (
            "write_file",
            json!({"path": "restore.txt", "restore_deleted": true}),
            "No file deletion",
        ),
        (
            "write_file",
            json!({"path": "missing-content.txt"}),
            "write_file requires content",
        ),
        (
            "wait_for",
            json!({"kind": "http"}),
            "kind=http requires url",
        ),
        (
            "bg_process",
            json!({"action": "logs"}),
            "action=logs requires session_id",
        ),
        (
            "bg_process",
            json!({"action": "write"}),
            "action=write requires session_id",
        ),
        (
            "bg_process",
            json!({"action": "write", "session_id": "x"}),
            "action=write requires input",
        ),
        (
            "bg_process",
            json!({"action": "stop"}),
            "action=stop requires session_id",
        ),
        (
            "bg_process",
            json!({"action": "port_owner"}),
            "action=port_owner requires port",
        ),
        (
            "batch_file_ops",
            json!({"operations": [
                {"action": "write", "path": "batch-ok.txt", "content": "ok"},
                {"action": "edit", "path": "note.txt"}
            ]}),
            "item 2 (edit) requires revision",
        ),
    ] {
        match tool(&run, name, args).await {
            ToolOutcome::Failed {
                code: Some(InvalidArgument),
                message,
            } => assert!(message.contains(needle), "{name}: {message}"),
            other => panic!("expected detailed InvalidArgument for {name}, got {other:?}"),
        }
    }
    assert_eq!(
        tool(
            &run,
            "write_file",
            json!({"path": "folder", "content": "x"})
        )
        .await,
        Error::IsADirectory.tool_failure()
    );
    let created = result(
        tool(
            &run,
            "write_file",
            json!({"path": "normal.txt", "content": "ok\n", "propose": false}),
        )
        .await,
    );
    assert_eq!(created["edit"], "applied");
    assert_eq!(fs::read_to_string(root.join("normal.txt")).unwrap(), "ok\n");
}

#[tokio::test]
async fn list_reports_hard_links_and_rejections_carry_details() {
    use ToolFailureCode::PermissionDenied;
    let scratch = scratch();
    let root = scratch.path();
    fs::write(root.join("hard.txt"), "data\n").unwrap();
    fs::hard_link(root.join("hard.txt"), root.join("alias.txt")).unwrap();
    let run = Workspace::open(
        root,
        WorkspaceGrant::default(),
        WorkspacePrograms::default(),
    )
    .unwrap()
    .start_run();
    let listed = result(tool(&run, "list_files", json!({})).await);
    assert_eq!(listed["entries"], json!([]));
    assert_eq!(listed["skipped_hard_links"], 2);
    assert_eq!(listed["truncated"], true);
    assert_eq!(listed["truncation_reason"], "hard_links");
    for (name, args) in [
        ("read_file", json!({"path": "hard.txt"})),
        ("search", json!({"mode": "filename", "pattern": "hard"})),
    ] {
        match tool(&run, name, args).await {
            ToolOutcome::Failed {
                code: Some(PermissionDenied),
                message,
            } => assert!(message.contains("hard links"), "{message}"),
            other => panic!("expected PermissionDenied for {name}, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn read_of_locked_file_reports_file_in_use() {
    use std::os::windows::fs::OpenOptionsExt;
    let scratch = scratch();
    let root = scratch.path();
    let path = root.join("locked.txt");
    fs::write(&path, "locked\n").unwrap();
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(&path)
        .unwrap();
    let run = workspace(root).start_run();
    assert_eq!(
        tool(&run, "read_file", json!({"path": "locked.txt"})).await,
        Error::FileInUse.tool_failure()
    );
    drop(lock);
    let read = result(tool(&run, "read_file", json!({"path": "locked.txt"})).await);
    assert_eq!(read["lines"][0]["text"], "locked");
}

#[tokio::test]
async fn read_file_pages_files_over_the_single_read_limit() {
    use std::fmt::Write as _;
    let scratch = scratch();
    let root = scratch.path();
    let mut contents = String::new();
    for i in 1..=150_000 {
        writeln!(contents, "line {i}").unwrap();
    }
    assert!(contents.len() > paths::MAX_FILE);
    fs::write(root.join("large.txt"), &contents).unwrap();
    let mut invalid = vec![b'a'; paths::MAX_FILE + 8];
    invalid[paths::MAX_FILE + 7] = 0xFF;
    fs::write(root.join("large-binary.txt"), &invalid).unwrap();
    let run = workspace(root).start_run();
    let first = result(
        tool(
            &run,
            "read_file",
            json!({"path": "large.txt", "max_lines": 2}),
        )
        .await,
    );
    assert_eq!(first["lines"].as_array().unwrap().len(), 2);
    assert_eq!(first["lines"][0]["number"], 1);
    assert_eq!(first["lines"][0]["text"], "line 1");
    assert_eq!(first["lines"][1]["text"], "line 2");
    assert_eq!(first["next_line"], 3);
    assert!(first.get("next").is_none());
    assert_eq!(first["truncated"], true);
    assert_eq!(first["reached_eof"], false);
    assert_eq!(first["truncation_reason"], "line_limit");
    let revision = first["revision"].as_str().unwrap().to_owned();
    assert_eq!(revision.len(), 64);
    let last = result(
        tool(
            &run,
            "read_file",
            json!({"path": "large.txt", "start_line": 150000, "max_lines": 1}),
        )
        .await,
    );
    assert_eq!(last["lines"][0]["number"], 150000);
    assert_eq!(last["lines"][0]["text"], "line 150000");
    assert_eq!(last["revision"].as_str(), Some(revision.as_str()));
    assert_eq!(last["truncated"], false);
    assert!(matches!(
        tool(
            &run,
            "read_file",
            json!({"path": "large.txt", "start_line": 150001}),
        )
        .await,
        ToolOutcome::Failed {
            code: Some(ToolFailureCode::StartLineOutOfRange),
            ..
        }
    ));
    match tool(
        &run,
        "read_file",
        json!({"path": "large-binary.txt", "max_lines": 1}),
    )
    .await
    {
        ToolOutcome::Failed {
            code: Some(ToolFailureCode::InvalidArgument),
            message,
        } => assert!(message.contains("not UTF-8"), "{message}"),
        other => panic!("expected invalid UTF-8 failure, got {other:?}"),
    }
    let listed = result(tool(&run, "list_files", json!({"include_revisions": true})).await);
    let entry = listed["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["path"] == "large.txt")
        .unwrap();
    assert_eq!(entry["revision"].as_str(), Some(revision.as_str()));
}

#[tokio::test]
async fn read_file_clips_long_lines_by_default_and_pages_losslessly() {
    let dir = scratch();
    let line = "é".repeat(5000);
    fs::write(dir.path().join("wide.txt"), format!("{line}\nend\n")).unwrap();
    let run = workspace(dir.path()).start_run();
    let first = result(tool(&run, "read_file", json!({"path": "wide.txt"})).await);
    assert_eq!(first["truncated"], true);
    assert_eq!(first["reached_eof"], false);
    assert_eq!(first["truncation_reason"], "line_width");
    assert_eq!(first["lines"][0]["line_truncated"], true);
    assert_eq!(first["lines"][0]["remaining_chars"], 3000);
    assert!(first.get("next").is_none());
    let mut collected = first["lines"][0]["text"].as_str().unwrap().to_owned();
    assert_eq!(collected.chars().count(), 2000);
    let mut offset = first["next_byte_offset"].as_u64().unwrap();
    loop {
        let page = result(
            tool(
                &run,
                "read_file",
                json!({"path": "wide.txt", "start_line": 1, "byte_offset": offset}),
            )
            .await,
        );
        collected.push_str(page["lines"][0]["text"].as_str().unwrap());
        if page["next_byte_offset"].is_null() {
            assert_eq!(page["reached_eof"], true);
            break;
        }
        offset = page["next_byte_offset"].as_u64().unwrap();
    }
    assert_eq!(collected, line);
}

#[tokio::test]
async fn delete_file_handles_binary_files_and_restores_exact_bytes() {
    let dir = scratch();
    let raw = [0u8, 159, 146, 150, 255, 1, 2, 3];
    let path = dir.path().join("bin.dat");
    fs::write(&path, raw).unwrap();
    let run = workspace(dir.path()).start_run();
    let listed = result(tool(&run, "list_files", json!({"include_revisions": true})).await);
    let rev = listed["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["path"] == "bin.dat")
        .unwrap()["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    let preview = result(
        tool(
            &run,
            "delete_file",
            json!({"path": "bin.dat", "revision": rev, "preview": true}),
        )
        .await,
    );
    assert_eq!(preview["deleted"], false);
    assert_eq!(preview["binary"], true);
    assert_eq!(preview["bytes"], raw.len());
    assert!(preview.get("content").is_none());
    assert!(path.exists());
    let ToolOutcome::Applied { result: deleted } = tool(
        &run,
        "delete_file",
        json!({"path": "bin.dat", "revision": rev}),
    )
    .await
    else {
        panic!("expected binary delete to apply");
    };
    assert_eq!(deleted["deleted"], true);
    assert_eq!(deleted["binary"], true);
    assert!(deleted.get("content").is_none());
    assert!(!path.exists());
    let restored = result(
        tool(
            &run,
            "write_file",
            json!({"path": "bin.dat", "restore_deleted": true}),
        )
        .await,
    );
    assert_eq!(restored["restored"], true);
    assert_eq!(fs::read(&path).unwrap(), raw);
}

#[tokio::test]
async fn batch_validation_and_path_errors_report_specific_reasons() {
    let dir = scratch();
    let run = workspace(dir.path()).start_run();
    let bad_batch = tool(
        &run,
        "batch_file_ops",
        json!({
            "operations": [
                {"action": "write", "path": "a.txt", "content": "1"},
                {"action": "write", "path": "a.txt", "content": "2"},
                {"action": "edit", "path": "b.txt"}
            ]
        }),
    )
    .await;
    match bad_batch {
        ToolOutcome::Failed {
            code: Some(ToolFailureCode::InvalidArgument),
            message,
        } => {
            assert!(message.contains("item 2"), "{message}");
            assert!(message.contains("duplicates path"), "{message}");
            assert!(message.contains("item 3"), "{message}");
        }
        other => panic!("expected multi-error batch failure: {other:?}"),
    }
    assert!(!dir.path().join("a.txt").exists());
    match tool(&run, "read_file", json!({"path": "missing-file.txt"})).await {
        ToolOutcome::Failed {
            code: Some(ToolFailureCode::NotFound),
            message,
        } => assert!(message.contains("missing-file.txt"), "{message}"),
        other => panic!("expected missing path error: {other:?}"),
    }
    match tool(&run, "read_file", json!({"path": "CON.txt"})).await {
        ToolOutcome::Failed {
            code: Some(ToolFailureCode::PermissionDenied),
            message,
        } => assert!(
            message.contains("reserved Windows device name"),
            "{message}"
        ),
        other => panic!("expected reserved name error: {other:?}"),
    }
    match tool(&run, "read_file", json!({"path": "file:ads"})).await {
        ToolOutcome::Failed {
            code: Some(ToolFailureCode::PermissionDenied),
            message,
        } => assert!(message.contains("Alternate data streams"), "{message}"),
        other => panic!("expected ADS error: {other:?}"),
    }
    match tool(&run, "delete_directory", json!({"path": "."})).await {
        ToolOutcome::Failed {
            code: Some(ToolFailureCode::PermissionDenied),
            message,
        } => assert!(message.contains("workspace root"), "{message}"),
        other => panic!("expected root delete error: {other:?}"),
    }
}

#[tokio::test]
async fn parallel_writes_into_new_directory_succeed_and_external_revisions_and_utf16_hints_work() {
    let dir = scratch();
    let external = scratch();
    let run = workspace(dir.path()).start_run();

    let (a, b, c) = tokio::join!(
        tool(
            &run,
            "write_file",
            json!({"path": "newdir/a.txt", "content": "a"}),
        ),
        tool(
            &run,
            "write_file",
            json!({"path": "newdir/b.txt", "content": "b"}),
        ),
        tool(
            &run,
            "write_file",
            json!({"path": "newdir/c.txt", "content": "c"}),
        ),
    );
    let a = result(a);
    let _b = result(b);
    let _c = result(c);
    assert_eq!(
        fs::read_to_string(dir.path().join("newdir/a.txt")).unwrap(),
        "a"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("newdir/b.txt")).unwrap(),
        "b"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("newdir/c.txt")).unwrap(),
        "c"
    );

    let deleted = result(
        tool(
            &run,
            "delete_file",
            json!({"path": "newdir/a.txt", "revision": a["revision"]}),
        )
        .await,
    );
    let guidance = deleted["restore_guidance"].as_str().unwrap();
    assert!(
        guidance.contains("omit content, revision, and propose"),
        "{guidance}"
    );

    fs::write(external.path().join("ext.txt"), "hello").unwrap();
    let ext_list = result(
        tool(
            &run,
            "list_files",
            json!({"path": external.path(), "include_revisions": true}),
        )
        .await,
    );
    let rev = ext_list["entries"][0]["revision"]
        .as_str()
        .unwrap_or_default();
    assert_eq!(rev.len(), 64, "{ext_list}");

    let mut utf16 = vec![0xFFu8, 0xFEu8];
    for unit in "hello".encode_utf16() {
        utf16.extend_from_slice(&unit.to_le_bytes());
    }
    fs::write(dir.path().join("utf16.txt"), utf16).unwrap();
    match tool(&run, "read_file", json!({"path": "utf16.txt"})).await {
        ToolOutcome::Failed {
            code: Some(ToolFailureCode::InvalidArgument),
            message,
        } => {
            assert!(message.contains("not UTF-8"), "{message}");
            assert!(message.contains("UTF-16LE"), "{message}");
        }
        other => panic!("expected UTF-16LE hint error: {other:?}"),
    }
}
