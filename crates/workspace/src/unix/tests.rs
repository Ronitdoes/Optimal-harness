use super::*;
use optimal_core::model::ToolCall;
use std::{fs as disk, os::unix::fs::symlink, process::Command};

fn project() -> (tempfile::TempDir, Workspace) {
    let dir = tempfile::tempdir().unwrap();
    let ws = Workspace::open(&dir.path().canonicalize().unwrap()).unwrap();
    (dir, ws)
}

pub(super) fn call(ws: &Workspace, name: &str, args: Value) -> ValidatedCall {
    ws.definitions()
        .iter()
        .find(|d| d.name == name)
        .unwrap()
        .validate(&ToolCall {
            id: "test".into(),
            name: name.into(),
            arguments: args.to_string(),
        })
        .unwrap()
}

fn run(ws: &Workspace, name: &str, args: Value) -> Result<Value> {
    inspect(&ws.root, &call(ws, name, args), &CancellationToken::new())
}

#[tokio::test]
async fn only_inspection_tools_and_explicit_dotenv_approval() {
    let (dir, ws) = project();
    assert_eq!(ws.definitions().len(), 5);
    assert!(
        ws.definitions()
            .iter()
            .all(|d| !d.description.contains("NTFS")
                && matches!(
                    d.name.as_str(),
                    "read_file" | "list_files" | "search" | "git_status" | "git_diff"
                ))
    );
    for name in [".env", ".ENV.local", ".env.example", "ok.txt"] {
        disk::write(dir.path().join(name), "sample").unwrap();
        let read = call(&ws, "read_file", json!({"path":name}));
        assert_eq!(ws.authorize(&read).await, Decision::Allow);
        assert_eq!(
            ws.requires_approval(&read),
            matches!(name, ".env" | ".ENV.local")
        );
    }
    let list = run(&ws, "list_files", json!({"include_revisions":true})).unwrap();
    assert_eq!(list["entries"].as_array().unwrap().len(), 2);
    assert_eq!(list["entries"][0]["path"], ".env.example");
    let search = run(
        &ws,
        "search",
        json!({"pattern":"sample","include_excluded":true}),
    )
    .unwrap();
    assert_eq!(
        search["matches"],
        json!([".env.example:1:sample", "ok.txt:1:sample"])
    );
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(matches!(
        ws.execute(&call(&ws, "list_files", json!({})), &cancel)
            .await,
        ToolOutcome::Interrupted { .. }
    ));
    #[cfg(feature = "desktop")]
    {
        assert!(ws.attachment(".env", 64).is_err());
        assert_eq!(
            ws.attachment_paths().unwrap(),
            vec![".env.example", "ok.txt"]
        );
    }
}

#[test]
fn refuses_escapes_links_devices_and_reserved_entries() {
    let (dir, ws) = project();
    let outside = tempfile::tempdir().unwrap();
    let secret = outside.path().join("secret");
    disk::write(&secret, "never expose").unwrap();
    symlink(&secret, dir.path().join("link")).unwrap();
    symlink(outside.path(), dir.path().join("escape")).unwrap();
    disk::hard_link(&secret, dir.path().join("hard")).unwrap();
    disk::create_dir(dir.path().join(".git")).unwrap();
    disk::write(dir.path().join(".git/config"), "never expose").unwrap();
    disk::write(dir.path().join(".optimal-stage-x"), "never expose").unwrap();
    let fifo = dir.path().join("fifo");
    assert!(
        Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    for path in [
        "../.git/config",
        "file/../secret",
        "link",
        "escape/secret",
        "hard",
        "fifo",
        ".git/config",
        ".optimal-stage-x",
        secret.to_str().unwrap(),
    ] {
        assert!(
            run(&ws, "read_file", json!({"path":path})).is_err(),
            "{path}"
        );
    }
    assert_eq!(
        run(
            &ws,
            "search",
            json!({"pattern":"never","include_excluded":true})
        )
        .unwrap()["matches"],
        json!([])
    );
    assert!(Workspace::open(&dir.path().canonicalize().unwrap().join("escape")).is_err());
}

#[test]
fn exact_names_and_single_file_search() {
    let (dir, ws) = project();
    disk::write(dir.path().join("example.txt"), "matched").unwrap();
    assert!(run(&ws, "read_file", json!({"path":"EXAMPLE.TXT"})).is_err());
    let result = run(
        &ws,
        "search",
        json!({"path":"example.txt","pattern":"matched"}),
    )
    .unwrap();
    assert_eq!(result["matches"], json!(["example.txt:1:matched"]));
    assert_eq!(result["coverage_complete"], true);
    disk::write(dir.path().join(".env"), "matched").unwrap();
    assert!(run(&ws, "search", json!({"path":".env","pattern":"matched"})).is_err());
    #[cfg(target_os = "linux")]
    assert!(Workspace::open(Path::new("/proc")).is_err());
}

#[test]
fn pinned_project_survives_directory_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join("project");
    disk::create_dir(&path).unwrap();
    disk::write(path.join("file"), "original").unwrap();
    let ws = Workspace::open(&path).unwrap();
    disk::rename(&path, dir.path().join("renamed")).unwrap();
    disk::create_dir(&path).unwrap();
    disk::write(path.join("file"), "replacement").unwrap();
    assert_eq!(
        run(&ws, "read_file", json!({"path":"file"})).unwrap()["lines"][0]["text"],
        "original"
    );
    assert_ne!(
        ws.approval_scope(),
        Workspace::open(&path).unwrap().approval_scope()
    );
}

#[test]
fn pages_unicode_and_tracks_file_replacements() {
    let (dir, ws) = project();
    let text = "😀".repeat(20000);
    let path = dir.path().join("file");
    disk::write(&path, format!("\u{feff}{text}\nend")).unwrap();
    let first = run(
        &ws,
        "read_file",
        json!({"path":"file","max_line_chars":65536}),
    )
    .unwrap();
    assert_eq!(first["bom"], true);
    assert_eq!(first["next_line"], 1);
    assert!(first.get("next").is_none());
    let second = run(
        &ws,
        "read_file",
        json!({"path":"file","byte_offset":first["next_byte_offset"],"max_line_chars":65536}),
    )
    .unwrap();
    assert_eq!(
        format!(
            "{}{}",
            first["lines"][0]["text"].as_str().unwrap(),
            second["lines"][0]["text"].as_str().unwrap()
        ),
        text
    );
    assert_eq!(first["revision"], second["revision"]);
    assert!(run(&ws, "read_file", json!({"path":"file","byte_offset":1})).is_err());
    disk::write(&path, "new").unwrap();
    assert_ne!(
        first["revision"],
        run(&ws, "read_file", json!({"path":"file"})).unwrap()["revision"]
    );
}

#[test]
fn search_honors_exclusions_and_reports_partial_coverage() {
    let (dir, ws) = project();
    disk::write(dir.path().join(".gitignore"), "/ignored\n").unwrap();
    for path in ["ignored", "Cargo.lock", "src", "test"] {
        disk::write(dir.path().join(path), "Needle").unwrap();
    }
    let search = run(
        &ws,
        "search",
        json!({"pattern":"needle","case_sensitive":false,"max_matches":1}),
    )
    .unwrap();
    assert_eq!(search["matches"], json!(["src:1:Needle"]));
    assert_eq!(search["truncated"], true);
    assert_eq!(search["coverage_complete"], false);
    let all = run(
        &ws,
        "search",
        json!({"pattern":"Needle","include_excluded":true,"include_lockfiles":true}),
    )
    .unwrap();
    assert_eq!(all["matches"].as_array().unwrap().len(), 4);
}

#[test]
fn git_reads_loose_and_packed_changes_without_running_project_commands() {
    let (dir, ws) = project();
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .current_dir(dir.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(args)
            .status()
            .unwrap();
        assert!(status.success());
    };
    git(&["init", "-q"]);
    disk::write(dir.path().join("file"), "original\n").unwrap();
    disk::write(dir.path().join(".env"), "SECRET=forbidden\n").unwrap();
    git(&["add", "."]);
    git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.org",
        "commit",
        "-qm",
        "base",
    ]);
    disk::write(dir.path().join("file"), "staged\n").unwrap();
    disk::remove_file(dir.path().join(".env")).unwrap();
    git(&["add", "-A"]);
    disk::write(dir.path().join("file"), "working\n").unwrap();
    disk::write(dir.path().join("other"), "new\n").unwrap();
    for packed in [false, true] {
        if packed {
            git(&["gc", "--quiet"]);
        }
        let result = run(&ws, "git_diff", json!({})).unwrap();
        assert!(result["porcelain"].as_str().unwrap().contains("MM file"));
        assert!(result["porcelain"].as_str().unwrap().contains("?? other"));
        assert!(result["staged"].as_str().unwrap().contains("-original"));
        assert!(result["unstaged"].as_str().unwrap().contains("+working"));
        assert!(!result.to_string().contains("SECRET"));
        assert!(!result.to_string().contains(".env"));
        assert!(
            !run(&ws, "git_diff", json!({"file":"file"}))
                .unwrap()
                .to_string()
                .contains("other")
        );
    }
    let (_other, sibling) = project();
    let repo = dir.path().canonicalize().unwrap();
    let result = run(&sibling, "git_diff", json!({"file": repo.join("file")})).unwrap();
    assert!(result["unstaged"].as_str().unwrap().contains("+working"));
    assert!(!result.to_string().contains("other"));
    assert!(
        run(
            &sibling,
            "git_diff",
            json!({"path":repo,"file":repo.join("file")}),
        )
        .is_err()
    );
    disk::write(
        dir.path().join(".git/config"),
        "[core]\n fsmonitor = touch SHOULD_NOT_EXIST\n",
    )
    .unwrap();
    run(&ws, "git_status", json!({})).unwrap();
    assert!(!dir.path().join("SHOULD_NOT_EXIST").exists());
}

#[tokio::test]
async fn session_process_survives_turns_then_stops() {
    let (dir, _) = project();
    let registry = ProcessRegistry::default();
    let open = || {
        Workspace::open_with_permissions(&dir.path().canonicalize().unwrap(), true, true)
            .unwrap()
            .with_processes(registry.clone())
    };
    let first = open();
    for pty in [false, true] {
        let request = call(
            &first,
            "bg_process",
            json!({"action":"start","command":"read line; echo received-$line; sleep 60","pty":pty}),
        );
        assert!(first.requires_approval(&request));
        let token = CancellationToken::new();
        let started = first.execute(&request, &token).await;
        let ToolOutcome::Success { result } = started else {
            panic!("{started:?}")
        };
        let id = &result["session_id"];
        let next = open();
        let send = call(
            &next,
            "bg_process",
            json!({"action":"write","session_id":id,"input":"hello","append_newline":true}),
        );
        assert!(matches!(
            next.execute(&send, &token).await,
            ToolOutcome::Success { .. }
        ));
        let logs = call(
            &next,
            "bg_process",
            json!({"action":"logs","session_id":id}),
        );
        let until = std::time::Instant::now() + std::time::Duration::from_secs(4);
        loop {
            if let ToolOutcome::Success { result } = next.execute(&logs, &token).await
                && result["text"].as_str().unwrap().contains("received-hello")
            {
                break;
            }
            assert!(std::time::Instant::now() < until);
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(registry.has_running());
        registry.shutdown_all();
        assert!(!registry.has_running());
        assert_eq!(
            unsafe { libc::kill(result["pid"].as_u64().unwrap() as i32, 0) },
            -1
        );
    }
}

#[test]
fn git_views_report_nested_repositories_and_excluded_directories() {
    let git = |dir: &Path, args: &[&str]| {
        let status = Command::new("git")
            .current_dir(dir)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
            ])
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    };
    let (dir, ws) = project();
    let root = dir.path();
    let outside = tempfile::tempdir().unwrap();
    git(root, &["init", "-q"]);
    disk::write(root.join(".gitignore"), "dist/\n").unwrap();
    disk::write(root.join("tracked.txt"), "ok\n").unwrap();
    disk::create_dir(root.join("dist")).unwrap();
    disk::write(root.join("dist/bundle.js"), "ignored").unwrap();
    symlink(outside.path(), root.join("link")).unwrap();
    git(root, &["add", ".gitignore", "tracked.txt"]);
    git(root, &["commit", "-qm", "initial"]);

    let nested = root.join("nested");
    disk::create_dir(&nested).unwrap();
    git(&nested, &["init", "-q"]);
    disk::write(nested.join("tracked.txt"), "inner\n").unwrap();
    git(&nested, &["add", "tracked.txt"]);
    git(&nested, &["commit", "-qm", "inner"]);
    disk::write(nested.join("untracked.txt"), "nested\n").unwrap();

    let root_status = run(&ws, "git_status", json!({})).unwrap();
    assert_eq!(root_status["porcelain"], "?? nested/\n");
    let excluded: Vec<&str> = root_status["excluded_directories"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(excluded.contains(&"dist"), "{excluded:?}");
    assert!(excluded.contains(&"link"), "{excluded:?}");

    let nested_status = run(&ws, "git_status", json!({"path": "nested"})).unwrap();
    assert_eq!(nested_status["porcelain"], "?? untracked.txt\n");
    let expected_root = root
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .replace('\\', "/");
    assert_eq!(
        nested_status["path_base"],
        format!("{expected_root}/nested")
    );

    let file_status = run(&ws, "git_status", json!({"file": "nested/untracked.txt"})).unwrap();
    assert_eq!(file_status["porcelain"], "?? untracked.txt\n");
    let nested_diff = run(&ws, "git_diff", json!({"file": "nested/untracked.txt"})).unwrap();
    assert_eq!(nested_diff["porcelain"], "?? untracked.txt\n");
}
