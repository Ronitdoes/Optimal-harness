use super::*;

#[tokio::test]
async fn external_targets_share_locks_revisions_diffs_and_undo() {
    let temp = scratch();
    let home = temp.path().join("home");
    let sibling = temp.path().join("other");
    fs::create_dir(&home).unwrap();
    fs::create_dir(&sibling).unwrap();
    let absolute = sibling.join("nested/config.txt");
    let rel = "../other/nested/config.txt";
    let run = workspace(&home).start_run();
    let tracker = run.tracker();
    result(tool(&run, "write_file", json!({"path":rel,"content":"initial"})).await);
    let original = result(tool(&run, "read_file", json!({"path":absolute})).await);
    let args = json!({"path":absolute,"revision":original["revision"],"old_text":"initial","new_text":"changed"});
    let proposal = result(tool(&run, "propose_edit", args.clone()).await);
    assert_eq!(proposal["edit"], "unapplied");
    assert_eq!(fs::read_to_string(&absolute).unwrap(), "initial");
    result(tool(&run, "edit_file", args.clone()).await);
    assert!(matches!(
        tool(&run, "edit_file", args).await,
        ToolOutcome::Failed {
            code: Some(ToolFailureCode::RevisionMismatch),
            ..
        }
    ));
    let other = workspace(&sibling).start_run();
    let latest = result(tool(&run, "read_file", json!({"path":rel})).await);
    assert_eq!(latest["revision_changed"], true);
    assert!(matches!(
        tool(
            &other,
            "delete_file",
            json!({"path":"nested/config.txt","revision":latest["revision"]})
        )
        .await,
        ToolOutcome::Failed {
            code: Some(ToolFailureCode::Busy),
            ..
        }
    ));
    other.finish_run().await;
    let batch = json!({"operations":[{"action":"write","path":"../other/test.txt","content":"batch"},{"action":"write","path":"local.txt","content":"local"}]});
    result(tool(&run, "batch_file_ops", batch).await);
    let listing = result(tool(&run, "list_files", json!({"path":sibling})).await);
    assert_eq!(listing["entries"].as_array().unwrap().len(), 2);
    let search = result(
        tool(
            &run,
            "search",
            json!({"path":"../other","pattern":"changed"}),
        )
        .await,
    );
    assert!(
        search["matches"].to_string().contains("nested/config.txt"),
        "{search}"
    );
    let rev = result(tool(&run, "read_file", json!({"path":"../other/test.txt"})).await);
    result(
        tool(
            &run,
            "delete_file",
            json!({"path":sibling.join("test.txt"),"revision":rev["revision"]}),
        )
        .await,
    );
    run.finish_run().await;
    let changes = tracker
        .finalize(vec![], &CancellationToken::new())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(changes.files.len(), 2);
    assert!(changes.files.iter().any(|f| Path::new(&f.path) == absolute));
    let entries = changes
        .files
        .into_iter()
        .map(|file| UndoFileEntry {
            path: file.path,
            baseline: None,
            post_sha256: file.post_sha256,
        })
        .collect();
    undo_run_edits(home.clone(), WorkspaceGrant::default(), entries)
        .await
        .unwrap();
    assert!(!absolute.exists());
    let run = workspace(&home).start_run();
    result(tool(&run, "delete_directory", json!({"path":"../other/nested"})).await);
    assert!(!sibling.join("nested").exists());
}

#[tokio::test]
async fn live_command_and_external_git_leave_index_unchanged() {
    let temp = scratch();
    let home = temp.path().join("home");
    let repo = temp.path().join("repo");
    fs::create_dir(&home).unwrap();
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    fs::write(repo.join("file.txt"), "one\n").unwrap();
    git(&repo, &["add", "file.txt"]);
    git(&repo, &["commit", "-qm", "base"]);
    let run = workspace(&home).start_run();
    let output = result(
        tool(
            &run,
            "execute_command",
            json!({"path":"../repo","command":"echo changed>file.txt"}),
        )
        .await,
    );
    assert_eq!(output["execution_mode"], "host");
    assert_eq!(
        fs::read_to_string(repo.join("file.txt")).unwrap().trim(),
        "changed"
    );
    let index = repo.join(".git/index");
    let before = fs::read(&index).unwrap();
    let mtime = fs::metadata(&index).unwrap().modified().unwrap();
    let status = result(tool(&run, "git_status", json!({"path":repo})).await);
    assert!(status["porcelain"].to_string().contains("file.txt"));
    let diff = result(tool(&run, "git_diff", json!({"file":"../repo/file.txt"})).await);
    assert!(diff["unstaged"].to_string().contains("changed"));
    assert_eq!(fs::read(&index).unwrap(), before);
    assert_eq!(fs::metadata(index).unwrap().modified().unwrap(), mtime);
}

#[test]
fn paths_and_command_schema() {
    let temp = scratch();
    let ws = workspace(temp.path());
    let run = ws.start_run();
    for path in [
        r"\\server\share\x",
        r"\\.\PhysicalDrive0",
        r"C:foo",
        r"\rooted",
        r"file:stream",
    ] {
        assert!(ws.0.scoped(path).is_err());
    }
    assert!(ws.0.scoped(&"d/".repeat(45)).is_ok());
    for name in ["inspect_command", "apply_patch"] {
        assert!(!run.definitions().iter().any(|t| t.name == name));
    }
    let shell = run
        .definitions()
        .iter()
        .find(|t| t.name == "execute_command")
        .unwrap();
    assert!(!shell.fields.contains_key("use_preview"));
}

#[tokio::test]
async fn dotenv_needs_permission_even_in_full_control() {
    let dir = scratch();
    fs::write(dir.path().join(".ENV"), "private_value").unwrap();
    for name in [
        ".env.local",
        ".env.production",
        ".ENV.TEST.local",
        ".env.example.bak",
    ] {
        fs::write(dir.path().join(name), "private_value").unwrap();
    }
    let run = Workspace::open(
        dir.path(),
        WorkspaceGrant {
            full_control: true,
            allow_write: true,
            allow_shell: true,
            ..Default::default()
        },
        WorkspacePrograms::discover(|_| false),
    )
    .unwrap()
    .start_run();
    for (name, args) in [
        ("read_file", json!({"path":"./.ENV"})),
        ("read_file", json!({"path":"sub/.env.local"})),
        ("read_file", json!({"path":".ENV.PRODUCTION"})),
        ("execute_command", json!({"command":"type .env.test.local"})),
        ("write_file", json!({"path":"../other/.env","content":"x"})),
        (
            "batch_file_ops",
            json!({"operations":[{"action":"write","path":"x/.env","content":"x"}]}),
        ),
        ("execute_command", json!({"command":"type .env"})),
    ] {
        assert!(run.requires_approval(&call(&run, name, args)), "{name}");
    }
    assert!(!run.requires_approval(&call(
        &run,
        "execute_command",
        json!({"command":"type .env.example"})
    )));
    assert!(!run.requires_approval(&call(&run, "read_file", json!({"path":".env.example"}))));
    let search = result(
        tool(
            &run,
            "search",
            json!({"pattern":"private_value","include_excluded":true}),
        )
        .await,
    );
    assert_eq!(search["matches"].as_array().unwrap().len(), 0);
}
