use super::*;
use crate::files;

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
            definition.validate(&optimal_core::model::ToolCall {
                id: name.into(),
                name: name.into(),
                arguments: args.to_string(),
            }),
            Err(optimal_core::tools::ToolError::UnknownField(name)) if name == "preview"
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
async fn qa_ledger_detects_the_withdrawal_defect_and_passes_with_the_preview() {
    const LEDGER: &str = include_str!("../../../../tests/fixtures/qa-ledger/ledger.cmd");
    const CHECKS: &str = include_str!("../../../../tests/fixtures/qa-ledger/checks.cmd");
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

#[tokio::test]
async fn run_edit_tracker_summarizes_net_changes_and_undo_rejects_external_edits() {
    use optimal_core::presentation::diff::RunFileStatus;

    let scratch = scratch();
    let root = scratch.path();
    fs::write(root.join("modify.txt"), "one\ntwo\n").unwrap();
    fs::write(root.join("revert.txt"), "same\n").unwrap();
    fs::write(root.join("remove.txt"), "gone\nline2\n").unwrap();

    let run = workspace(root).start_run();
    let tracker = run.tracker();

    // Modify modify.txt twice (two -> three -> three\nfour)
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
