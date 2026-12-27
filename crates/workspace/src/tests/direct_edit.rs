use super::*;
use crate::files;
use std::{
    io::{Read, Seek, SeekFrom, Write},
    mem::{offset_of, size_of},
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    process::Stdio,
    thread,
};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_RENAME_INFO, FileRenameInfoEx, SetFileInformationByHandle,
};

#[tokio::test]
async fn tools_apply_to_the_same_file_and_keep_revision_and_approval_checks() {
    let directory = scratch();
    let path = directory.path().join("note.txt");
    fs::write(&path, "\u{feff}long text\r\nnext\r\n").unwrap();
    fs::write(directory.path().join("protected.txt"), "private").unwrap();
    let run = workspace(directory.path()).start_run();
    let id = paths::identity(&fs::File::open(&path).unwrap()).unwrap();
    let read = result(tool(&run, "read_file", json!({"path":"note.txt"})).await);
    let args = json!({"path":"note.txt", "revision":read["revision"], "old_text":"long text", "new_text":"x"});
    assert!(run.requires_approval(&call(&run, "edit_file", args.clone())));
    let reader = fs::File::open(&path).unwrap();
    assert_eq!(
        tool(&run, "edit_file", args.clone()).await,
        Error::FileInUse.tool_failure()
    );
    drop(reader);
    let ToolOutcome::Applied { result: applied } = tool(&run, "edit_file", args.clone()).await
    else {
        panic!("targeted edit did not apply");
    };
    let shortened = "\u{feff}x\r\nnext\r\n";
    assert_eq!(applied["bytes"], shortened.len());
    assert!(applied["diff"].as_str().unwrap().contains("+\u{feff}x"));
    assert_eq!(fs::read_to_string(&path).unwrap(), shortened);
    assert_eq!(
        tool(&run, "edit_file", args).await,
        Error::RevisionMismatch.tool_failure()
    );
    let read = result(tool(&run, "read_file", json!({"path":"note.txt"})).await);
    let unchanged = tool(&run, "edit_file", json!({"path":"note.txt", "revision":read["revision"], "old_text":"next", "new_text":"next"})).await;
    assert!(matches!(unchanged, ToolOutcome::Success { result } if result["edit"] == "unchanged"));
    assert_eq!(
        result(tool(&run, "read_file", json!({"path":"note.txt"})).await)["revision"],
        read["revision"]
    );
    let longer = json!({"path":"note.txt", "revision":read["revision"], "content":"a longer rewrite\nlast line\n"});
    let permissions = fs::metadata(&path).unwrap().permissions();
    let mut readonly = permissions.clone();
    readonly.set_readonly(true);
    fs::set_permissions(&path, readonly).unwrap();
    assert!(matches!(
        tool(&run, "write_file", longer.clone()).await,
        ToolOutcome::Failed {
            code: Some(ToolFailureCode::PermissionDenied),
            ..
        }
    ));
    fs::set_permissions(&path, permissions).unwrap();
    assert!(matches!(
        tool(&run, "write_file", longer).await,
        ToolOutcome::Applied { .. }
    ));
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "\u{feff}a longer rewrite\r\nlast line\r\n"
    );
    assert_eq!(
        paths::identity(&fs::File::open(&path).unwrap()).unwrap(),
        id
    );
    assert_eq!(tool(&run, "edit_file", json!({"path":"protected.txt", "revision":read["revision"], "old_text":"private", "new_text":"changed"})).await, Error::RevisionMismatch.tool_failure());
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 2);
}

#[test]
fn write_and_flush_failures_restore_the_original() {
    let directory = scratch();
    let root = Root::open(directory.path()).unwrap();
    let path = Relative::parse("note.txt").unwrap();
    let target = directory.path().join(path.text());
    let cancel = CancellationToken::new();
    fs::write(&target, "original\n").unwrap();
    for truncate in [false, true] {
        let read = files::read(&root, &path, 1, 1, 0, files::DEFAULT_MAX_LINE_CHARS).unwrap();
        let mut first_write = true;
        let result = files::apply_with(
            &root,
            &path,
            read["revision"].as_str().unwrap(),
            files::Change::Replace("replacement"),
            &cancel,
            |file, bytes| {
                if !std::mem::take(&mut first_write) {
                    return touched(file, bytes);
                }
                if truncate {
                    touched(file, bytes)?;
                } else {
                    touched(file, &bytes[..2])?;
                }
                Err(io::Error::other(if truncate {
                    "flush fault"
                } else {
                    "write fault"
                }))
            },
        );
        assert!(matches!(result, Err(Error::Io(_))));
        assert_eq!(fs::read_to_string(&target).unwrap(), "original\n");
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    }
}

#[test]
fn a_failed_rollback_keeps_the_recovery_record() {
    let directory = scratch();
    let root = Root::open(directory.path()).unwrap();
    let path = Relative::parse("note.txt").unwrap();
    let target = directory.path().join(path.text());
    fs::write(&target, "original").unwrap();
    let read = files::read(&root, &path, 1, 1, 0, files::DEFAULT_MAX_LINE_CHARS).unwrap();
    let err = files::apply_with(
        &root,
        &path,
        read["revision"].as_str().unwrap(),
        files::Change::Replace("replacement"),
        &CancellationToken::new(),
        |file, bytes| {
            if bytes == b"replacement" {
                touched(file, &bytes[..3])?;
            }
            Err(io::Error::other("write fault"))
        },
    )
    .unwrap_err();
    let Error::RecoveryRequired(name) = err else {
        panic!("{err}");
    };
    let record: Value =
        serde_json::from_slice(&fs::read(directory.path().join(name)).unwrap()).unwrap();
    assert_eq!(record["original"], "original");
    assert_eq!(fs::read_to_string(target).unwrap(), "rep");
}

fn touched(file: &mut fs::File, bytes: &[u8]) -> io::Result<()> {
    file.seek(SeekFrom::Start(0))?;
    file.write_all(bytes)?;
    file.set_len(bytes.len() as u64)?;
    file.sync_all()
}

#[test]
fn exclusive_edit_blocks_competing_writes_and_renames() {
    let directory = scratch();
    let root = Root::open(directory.path()).unwrap();
    let target = directory.path().join("note.txt");
    let replacement = directory.path().join("replacement.txt");
    fs::write(&target, "original").unwrap();
    fs::write(&replacement, "external").unwrap();
    let path = Relative::parse("note.txt").unwrap();
    let (parent, guard) = root.editable_file(&path).unwrap();
    assert!(fs::OpenOptions::new().write(true).open(&target).is_err());
    assert!(fs::rename(&replacement, &target).is_err());
    let error = posix_replace(&replacement, &target).unwrap_err();
    assert!(matches!(error.raw_os_error(), Some(5 | 32)), "{error}");
    root.verify_edit_target(&parent, &path, &guard).unwrap();
    drop(guard);
    assert_eq!(fs::read_to_string(&target).unwrap(), "original");
}

fn posix_replace(source: &Path, target: &Path) -> io::Result<()> {
    let file = fs::OpenOptions::new().access_mode(DELETE).open(source)?;
    let name = paths::wide(target);
    let name_bytes = (name.len() - 1) * size_of::<u16>();
    let bytes = (offset_of!(FILE_RENAME_INFO, FileName) + name.len() * size_of::<u16>())
        .max(size_of::<FILE_RENAME_INFO>());
    let mut buffer = vec![0_usize; bytes.div_ceil(size_of::<usize>())];
    let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    let result = unsafe {
        (*info).Anonymous.Flags = 3;
        (*info).FileNameLength = name_bytes as u32;
        std::ptr::copy_nonoverlapping(
            name.as_ptr(),
            (&raw mut (*info).FileName).cast(),
            name.len(),
        );
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileRenameInfoEx,
            info.cast(),
            bytes as u32,
        )
    };
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[test]
fn interrupted_edit_child() {
    let Some(directory) = std::env::var_os("OPTIMAL_TEST_EDIT_CRASH_ROOT") else {
        return;
    };
    let directory = PathBuf::from(directory);
    let root = Root::open(&directory).unwrap();
    let path = Relative::parse("note.txt").unwrap();
    let read = files::read(&root, &path, 1, 1, 0, files::DEFAULT_MAX_LINE_CHARS).unwrap();
    let _ = files::apply_with(
        &root,
        &path,
        read["revision"].as_str().unwrap(),
        files::Change::Replace("replacement"),
        &CancellationToken::new(),
        |file, bytes| {
            touched(file, &bytes[..3])?;
            fs::write(directory.join("ready"), "written")?;
            loop {
                thread::park();
            }
        },
    );
    panic!("the child returned before it was terminated");
}

#[tokio::test]
async fn interrupted_edit_preserves_recovery_and_refuses_to_overwrite_an_external_save() {
    let directory = scratch();
    let root = directory.path();
    git(root, &["init", "-q"]);
    let path = root.join("note.txt");
    fs::write(&path, "original").unwrap();
    git(root, &["add", "note.txt"]);
    git(root, &["commit", "-qm", "fixture"]);
    let backup = Root::recovery_name(&fs::File::open(&path).unwrap()).unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "windows::tests::direct_edit::interrupted_edit_child",
        ])
        .env("OPTIMAL_TEST_EDIT_CRASH_ROOT", root)
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while !root.join("ready").exists() {
        if child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("child did not reach the partial write");
        }
        thread::sleep(Duration::from_millis(10));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "rep");
    let mut bytes = Vec::new();
    fs::File::open(root.join(&backup))
        .unwrap()
        .read_to_end(&mut bytes)
        .unwrap();
    let record: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(record["original"], "original");
    assert_eq!(record["path"], "note.txt");
    fs::write(&path, "external save").unwrap();
    let run = workspace(root).start_run();
    let read = result(tool(&run, "read_file", json!({"path":"note.txt"})).await);
    assert!(matches!(
        tool(
            &run,
            "write_file",
            json!({"path":"note.txt", "revision":read["revision"], "content":"new"})
        )
        .await,
        ToolOutcome::Failed {
            code: Some(ToolFailureCode::RecoveryRequired),
            ..
        }
    ));
    assert!(matches!(
        tool(
            &run,
            "delete_file",
            json!({"path":"note.txt", "revision":read["revision"]})
        )
        .await,
        ToolOutcome::Failed {
            code: Some(ToolFailureCode::RecoveryRequired),
            ..
        }
    ));
    assert_eq!(fs::read_to_string(&path).unwrap(), "external save");
    assert_eq!(
        tool(&run, "read_file", json!({"path":backup})).await,
        ToolOutcome::Denied
    );
    for tool_name in ["list_files", "git_status"] {
        assert!(
            !result(tool(&run, tool_name, json!({})).await)
                .to_string()
                .contains(&backup)
        );
    }
    assert!(root.join(backup).exists());
}

#[tokio::test]
async fn batched_backup_flush_and_disjoint_parallel_edits_keep_valid_revisions() {
    let dir = scratch();
    let root = dir.path();
    for i in 0..4 {
        fs::write(root.join(format!("f{i}.txt")), format!("line {i} old\n")).unwrap();
    }
    for batched_flush in [false, true] {
        let ws = Workspace::open(
            root,
            WorkspaceGrant {
                allow_write: true,
                batched_backup_flush: batched_flush,
                ..Default::default()
            },
            WorkspacePrograms::default(),
        )
        .unwrap();
        let run = ws.start_run();
        let mut ops = Vec::new();
        for i in 0..4 {
            let p = format!("f{i}.txt");
            let read = result(tool(&run, "read_file", json!({"path": p})).await);
            ops.push(json!({
                "action": "edit",
                "path": format!("f{i}.txt"),
                "revision": read["revision"],
                "old_text": "old",
                "new_text": format!("v{batched_flush}")
            }));
        }
        let batch_out = result(tool(&run, "batch_file_ops", json!({ "operations": ops })).await);
        let results = batch_out["results"].as_array().unwrap();
        assert_eq!(results.len(), 4);
        for (i, item) in results.iter().enumerate() {
            assert_eq!(item["status"], "applied");
            let returned_rev = item["revision"].as_str().unwrap();
            let read = result(tool(&run, "read_file", json!({"path": format!("f{i}.txt")})).await);
            assert_eq!(read["revision"].as_str().unwrap(), returned_rev);
            let c = call(
                &run,
                "edit_file",
                json!({
                    "path": format!("f{i}.txt"),
                    "revision": returned_rev,
                    "old_text": format!("v{batched_flush}"),
                    "new_text": "old"
                }),
            );
            assert!(run.supports_parallel(&c));
            assert!(run.exclusive_path_key(&c).is_some());
        }
        for out in futures_wait(&run, batched_flush).await {
            assert!(matches!(out, ToolOutcome::Applied { .. }));
        }
    }
}

async fn futures_wait(run: &WorkspaceRun, batched_flush: bool) -> Vec<ToolOutcome> {
    let f = |i: usize| async move {
        let p = format!("f{i}.txt");
        let read = result(tool(run, "read_file", json!({"path": p})).await);
        tool(
            run,
            "edit_file",
            json!({
                "path": format!("f{i}.txt"),
                "revision": read["revision"],
                "old_text": format!("v{batched_flush}"),
                "new_text": "old"
            }),
        )
        .await
    };
    let (a, b, c, d) = tokio::join!(f(0), f(1), f(2), f(3));
    vec![a, b, c, d]
}

#[tokio::test]
async fn duplicate_batch_paths_and_same_path_batches_are_rejected_before_execution() {
    let directory = scratch();
    let target = directory.path().join("note.txt");
    fs::write(&target, "original\n").unwrap();
    let run = workspace(directory.path()).start_run();
    let read = result(tool(&run, "read_file", json!({"path":"note.txt"})).await);
    let batch = tool(
        &run,
        "batch_file_ops",
        json!({
            "operations": [
                {
                    "action": "edit",
                    "path": "note.txt",
                    "revision": read["revision"],
                    "old_text": "original",
                    "new_text": "first"
                },
                {
                    "action": "edit",
                    "path": "./note.txt",
                    "revision": read["revision"],
                    "old_text": "original",
                    "new_text": "second"
                }
            ]
        }),
    )
    .await;
    assert!(
        matches!(
            &batch,
            ToolOutcome::Failed {
                code: Some(ToolFailureCode::InvalidArgument),
                message,
                ..
            } if message.contains("item 2 duplicates path")
        ),
        "{batch:?}"
    );
    assert_eq!(fs::read_to_string(&target).unwrap(), "original\n");

    let script = Script::new(vec![
        (
            "edit_file",
            json!({
                "path": "note.txt",
                "revision": read["revision"],
                "old_text": "original",
                "new_text": "first"
            }),
        ),
        (
            "edit_file",
            json!({
                "path": "note.txt",
                "revision": read["revision"],
                "old_text": "original",
                "new_text": "second"
            }),
        ),
    ]);
    let mut store = MemorySessionStore::default();
    let (_, mut queue) = RunQueue::new();
    let mut notices = Vec::new();
    let report = script
        .agent(&run, &run)
        .run(
            &mut store,
            &mut queue,
            Some("Edit the same path twice".into()),
            &CancellationToken::new(),
            |event| {
                if let RunEvent::ToolBatchRejected { notice, .. } = event {
                    notices.push(notice.to_owned());
                }
            },
        )
        .await;
    assert_eq!(report.state, RunState::Completed);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(
        notices[0].contains("Conflicting tool batch blocked"),
        "{notices:?}"
    );
    assert_eq!(fs::read_to_string(&target).unwrap(), "original\n");
}

#[tokio::test]
async fn ambiguous_edit_reports_occurrence_count() {
    let directory = scratch();
    let target = directory.path().join("note.txt");
    fs::write(&target, "same\nsame\n").unwrap();
    let run = workspace(directory.path()).start_run();
    let read = result(tool(&run, "read_file", json!({"path":"note.txt"})).await);
    let outcome = tool(
        &run,
        "edit_file",
        json!({
            "path": "note.txt",
            "revision": read["revision"],
            "old_text": "same",
            "new_text": "changed"
        }),
    )
    .await;
    assert!(
        matches!(
            &outcome,
            ToolOutcome::Failed {
                code: Some(ToolFailureCode::AmbiguousEdit),
                message,
                ..
            } if message.contains("2 times")
        ),
        "{outcome:?}"
    );
    assert_eq!(fs::read_to_string(&target).unwrap(), "same\nsame\n");
}
