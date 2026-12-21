use super::{
    publish::{Snapshot, Update, hash, lease},
    *,
};
use std::{
    fs as disk,
    io::Write,
    os::unix::fs::{PermissionsExt, symlink},
};

fn project() -> (tempfile::TempDir, Workspace) {
    let dir = tempfile::tempdir().unwrap();
    let ws = Workspace::open_with_edits(&dir.path().canonicalize().unwrap(), true).unwrap();
    (dir, ws)
}

#[test]
fn file_leases_coexist_and_exclude_commands_until_the_last_writer_leaves() {
    let (dir, ws) = project();
    let other = Workspace::open(&dir.path().canonicalize().unwrap()).unwrap();
    let first = publish::file_lease(&ws.root).unwrap();
    let second = publish::file_lease(&other.root).unwrap();
    drop(first);
    assert!(matches!(lease(&ws.root), Err(Error::Busy)));
    drop(second);
    let _exclusive = lease(&ws.root).unwrap();
    assert!(matches!(publish::file_lease(&other.root), Err(Error::Busy)));
}
fn file(ws: &Workspace, path: &str) -> Snapshot {
    Snapshot::load(&ws.root, path).unwrap().unwrap()
}

async fn apply(ws: &Workspace, name: &str, args: Value) -> ToolOutcome {
    let call = super::tests::call(ws, name, args);
    if !edit::preview(&call) {
        assert!(ws.requires_approval(&call));
    }
    ws.execute(&call, &CancellationToken::new()).await
}

fn applied(outcome: ToolOutcome) -> Value {
    let ToolOutcome::Applied { result } = outcome else {
        panic!("{outcome:?}")
    };
    result
}

#[tokio::test]
async fn create_preview_edit_delete_restore_and_conflicts() {
    let (dir, ws) = project();
    let path = dir.path().join("src/file");
    disk::create_dir(dir.path().join("src")).unwrap();
    let args = json!({"path":"src/file","content":"\u{feff}one\r\ntwo\r\n"});
    let created = applied(apply(&ws, "write_file", args.clone()).await);
    assert!(matches!(
        apply(&ws, "write_file", args).await,
        ToolOutcome::Failed {
            code: Some(ToolFailureCode::DestinationExists),
            ..
        }
    ));
    let change = json!({"path":"src/file","old_text":"one\n","new_text":"three\n","revision":created["revision"]});
    let ToolOutcome::Success { result } = apply(&ws, "propose_edit", change.clone()).await else {
        panic!()
    };
    assert_eq!(result["edit"], "unapplied");
    assert_eq!(
        disk::read_to_string(&path).unwrap(),
        "\u{feff}one\r\ntwo\r\n"
    );
    let updated = applied(apply(&ws, "edit_file", change.clone()).await);
    assert_eq!(
        disk::read_to_string(&path).unwrap(),
        "\u{feff}three\r\ntwo\r\n"
    );
    assert!(matches!(
        apply(&ws, "edit_file", change).await,
        ToolOutcome::Failed {
            code: Some(ToolFailureCode::RevisionMismatch),
            ..
        }
    ));
    let preview = json!({"path":"src/file","revision":updated["revision"],"preview":true});
    assert!(matches!(
        apply(&ws, "delete_file", preview).await,
        ToolOutcome::Success { .. }
    ));
    assert!(path.exists());
    let deleted = applied(
        apply(
            &ws,
            "delete_file",
            json!({"path":"src/file","revision":updated["revision"]}),
        )
        .await,
    );
    assert!(!path.exists());
    assert_eq!(
        disk::read_to_string(
            dir.path()
                .join(deleted["recovery"].as_str().unwrap())
                .join("baseline")
        )
        .unwrap(),
        "\u{feff}three\r\ntwo\r\n"
    );
    applied(
        apply(
            &ws,
            "write_file",
            json!({"path":"src/file","restore_deleted":true}),
        )
        .await,
    );
    assert_eq!(
        disk::read_to_string(&path).unwrap(),
        "\u{feff}three\r\ntwo\r\n"
    );
    assert_eq!(ws.tracker().unwrap().take().len(), 4);
}

#[tokio::test]
async fn denies_links_protected_names_and_unwritable_files() {
    let (dir, ws) = project();
    let outside = tempfile::tempdir().unwrap();
    symlink(outside.path(), dir.path().join("link")).unwrap();
    for path in [
        "../.env",
        "/tmp/.git/out",
        "link/out",
        ".git/config",
        ".env.local",
        ".optimal-stage-x",
    ] {
        assert!(matches!(
            apply(&ws, "write_file", json!({"path":path,"content":"bad"})).await,
            ToolOutcome::Denied | ToolOutcome::Failed { .. }
        ));
    }
    assert!(!outside.path().join("out").exists());
    let target = dir.path().join("readonly");
    disk::write(&target, "original").unwrap();
    disk::set_permissions(&target, disk::Permissions::from_mode(0o400)).unwrap();
    assert!(matches!(
        apply(
            &ws,
            "delete_file",
            json!({"path":"readonly","revision":"0".repeat(64)})
        )
        .await,
        ToolOutcome::Failed { .. }
    ));
    assert!(target.exists());
}

#[test]
fn interruption_leaves_a_pinned_original_and_blocks_recreation() {
    let (dir, ws) = project();
    let path = dir.path().join("file");
    disk::write(&path, "original").unwrap();
    let before = file(&ws, "file");
    let change = Update {
        path: "file",
        before: Some(&before),
        after: Some("next"),
        mode: before.mode,
    };
    let root = &ws.root;
    let interrupted = std::panic::catch_unwind(|| {
        let _ = change.install(root, &CancellationToken::new(), || {
            panic!("interrupt before publication")
        });
    });
    assert!(interrupted.is_err());
    assert!(!path.exists());
    let stage = dir.path().join(format!(".optimal-stage-{}", hash(b"file")));
    for (name, text) in [
        ("original", "original"),
        ("baseline", "original"),
        ("next", "next"),
    ] {
        assert_eq!(disk::read_to_string(stage.join(name)).unwrap(), text);
    }
    assert_eq!(
        disk::metadata(&stage).unwrap().permissions().mode() & 0o077,
        0
    );
    let record: Value =
        serde_json::from_slice(&disk::read(stage.join("record.json")).unwrap()).unwrap();
    assert_eq!(record["path"], "file");
    assert_eq!(record["before"], hash(b"original"));
    let create = Update {
        before: None,
        ..change
    };
    assert!(matches!(
        create.publish(root, &CancellationToken::new()),
        Err(Error::Recovery(_))
    ));
    assert!(!path.exists());
}

#[test]
fn competing_save_wins_and_unresolved_record_blocks_a_second_edit() {
    let (dir, ws) = project();
    let path = dir.path().join("file");
    disk::write(&path, "first").unwrap();
    let before = file(&ws, "file");
    let token = CancellationToken::new();
    let change = Update {
        path: "file",
        before: Some(&before),
        after: Some("agent"),
        mode: before.mode,
    };
    let Error::Recovery(record) = change
        .install(&ws.root, &token, || disk::write(&path, "user").unwrap())
        .err()
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(disk::read_to_string(&path).unwrap(), "user");
    assert_eq!(
        disk::read_to_string(dir.path().join(record).join("original")).unwrap(),
        "first"
    );
    let next = file(&ws, "file");
    assert!(matches!(
        (Update {
            before: Some(&next),
            ..change
        })
        .publish(&ws.root, &token),
        Err(Error::Recovery(_))
    ));
    assert_eq!(disk::read_to_string(&path).unwrap(), "user");
}

#[test]
fn old_descriptor_write_is_recovered_and_cancellation_is_safe() {
    let (dir, ws) = project();
    let path = dir.path().join("file");
    disk::write(&path, "first").unwrap();
    let before = file(&ws, "file");
    let mut writer = disk::OpenOptions::new().append(true).open(&path).unwrap();
    let token = CancellationToken::new();
    let change = Update {
        path: "file",
        before: Some(&before),
        after: Some("agent"),
        mode: before.mode,
    };
    assert!(matches!(
        change.install(&ws.root, &token, || writer.write_all(b" changed").unwrap()),
        Err(Error::Changed)
    ));
    assert_eq!(disk::read_to_string(&path).unwrap(), "first changed");
    token.cancel();
    assert!(matches!(
        change.publish(&ws.root, &token),
        Err(Error::Cancelled)
    ));
    let _held = lease(&ws.root).unwrap();
    let other = Workspace::open(&dir.path().canonicalize().unwrap()).unwrap();
    assert!(matches!(lease(&other.root), Err(Error::Busy)));
}

#[test]
fn parent_rename_does_not_redirect_publication() {
    let (dir, ws) = project();
    let folder = dir.path().join("folder");
    disk::create_dir(&folder).unwrap();
    disk::write(folder.join("file"), "first").unwrap();
    let before = file(&ws, "folder/file");
    let change = Update {
        path: "folder/file",
        before: Some(&before),
        after: Some("agent"),
        mode: before.mode,
    };
    let moved = dir.path().join("moved");
    assert!(
        change
            .install(&ws.root, &CancellationToken::new(), || {
                disk::rename(&folder, &moved).unwrap();
                disk::create_dir(&folder).unwrap();
            })
            .is_err()
    );
    assert!(!folder.join("file").exists());
    assert_eq!(disk::read_to_string(moved.join("file")).unwrap(), "first");
}

#[tokio::test]
async fn undo_checks_all_paths_before_publishing_and_restores_mode() {
    let (dir, ws) = project();
    let path = dir.path().join("run");
    disk::write(&path, "old").unwrap();
    disk::set_permissions(&path, disk::Permissions::from_mode(0o750)).unwrap();
    let rev = file(&ws, "run").revision;
    applied(
        apply(
            &ws,
            "write_file",
            json!({"path":"run","revision":rev,"content":"edited"}),
        )
        .await,
    );
    assert_eq!(
        disk::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o750
    );
    applied(apply(&ws, "write_file", json!({"path":"new","content":"created"})).await);
    let records = ws.tracker().unwrap().take();
    let entries = || {
        records
            .iter()
            .map(|e| CascadeRestoreEntry {
                path: e.path.clone(),
                root: e.root.clone(),
                mode: e.mode,
                expected_current_sha256: e.after.as_deref().map(hash),
                target_baseline: e.before.clone(),
                snapshot_omitted: false,
            })
            .collect()
    };
    disk::write(dir.path().join("new"), "local").unwrap();
    assert_eq!(ws.undo(entries(), false).unwrap().len(), 1);
    assert_eq!(disk::read_to_string(&path).unwrap(), "edited");
    disk::write(dir.path().join("new"), "created").unwrap();
    assert!(ws.undo(entries(), true).unwrap().is_empty());
    let readonly = Workspace::open(&dir.path().canonicalize().unwrap()).unwrap();
    assert!(readonly.undo(entries(), false).is_err());
    let pending = dir.path().join(format!(".optimal-stage-{}", hash(b"new")));
    disk::create_dir(&pending).unwrap();
    assert!(ws.undo(entries(), false).is_err());
    assert_eq!(disk::read_to_string(&path).unwrap(), "edited");
    disk::remove_dir(pending).unwrap();
    assert!(ws.undo(entries(), false).unwrap().is_empty());
    assert_eq!(disk::read_to_string(&path).unwrap(), "old");
    assert_eq!(
        disk::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o750
    );
    assert!(!dir.path().join("new").exists());
}

#[tokio::test]
async fn sibling_access_and_batch_preserve_revisions_and_undo() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let project = home.join("project");
    let shared = home.join("shared");
    disk::create_dir(&project).unwrap();
    disk::create_dir(&shared).unwrap();
    disk::create_dir(project.join("empty")).unwrap();
    let ws = Workspace::open_with_edits(&project, true).unwrap();
    let path = shared.join("a");
    disk::write(&path, "old").unwrap();
    let read = super::tests::call(&ws, "read_file", json!({"path":"../shared/a"}));
    let ToolOutcome::Success { result } = ws.execute(&read, &CancellationToken::new()).await else {
        panic!()
    };
    let batch = apply(
        &ws,
        "batch_file_ops",
        json!({"operations":[
            {"action":"write","path":path,"revision":result["revision"],"content":"new"},
            {"action":"write","path":"note","content":"hello"}
        ]}),
    )
    .await;
    assert_eq!(applied(batch)["results"][0]["status"], "applied");
    assert_eq!(disk::read(&path).unwrap(), b"new");
    let entries = ws
        .tracker()
        .unwrap()
        .take()
        .into_iter()
        .map(|r| CascadeRestoreEntry {
            path: r.path,
            expected_current_sha256: r.after.as_deref().map(hash),
            target_baseline: r.before,
            snapshot_omitted: false,
            root: r.root,
            mode: r.mode,
        })
        .collect();
    assert!(ws.undo(entries, false).unwrap().is_empty());
    assert_eq!(disk::read(&path).unwrap(), b"old");
    assert!(!project.join("note").exists());
    applied(apply(&ws, "delete_directory", json!({"path":"empty"})).await);
    assert!(!project.join("empty").exists());
}
