use super::*;

// Prototype only. Compare deleted paths from a v2 SHA-1 index with native
// git ls-files --deleted. Production always delegates to native Git.
#[test]
fn prototype_deleted_paths_matches_git_for_simple_index() {
    fn deleted(index: &[u8], root: &std::path::Path) -> Option<Vec<String>> {
        if !index.starts_with(b"DIRC\0\0\0\x02") {
            return None;
        }
        let count = u32::from_be_bytes(index.get(8..12)?.try_into().ok()?);
        let mut rest = index.get(12..index.len().checked_sub(20)?)?;
        let mut missing = Vec::new();
        for _ in 0..count {
            let flags = u16::from_be_bytes(rest.get(60..62)?.try_into().ok()?);
            if flags >= 4095 {
                return None;
            }
            let end = 62 + usize::from(flags);
            if *rest.get(end)? != 0 {
                return None;
            }
            let name = std::str::from_utf8(rest.get(62..end)?).ok()?;
            if name.contains(['/', '\\']) || name == "." || !name.is_ascii() {
                return None;
            }
            let relative = crate::paths::Relative::parse(name).ok()?;
            match fs::symlink_metadata(relative.join(root)) {
                Ok(meta) if meta.is_file() && !meta.is_symlink() => (),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => missing.push(name.to_owned()),
                _ => return None,
            }
            rest = rest.get((end + 1).next_multiple_of(8)..)?;
        }
        Some(missing)
    }
    let scratch = scratch();
    let path = scratch.path();
    git(path, &["init", "-q", "--object-format=sha1"]);
    for name in ["a.txt", "b.txt"] {
        fs::write(path.join(name), "fixture").unwrap();
    }
    git(path, &["add", "a.txt", "b.txt"]);
    git(path, &["update-index", "--index-version=2"]);
    fs::rename(path.join("b.txt"), path.join("c.txt")).unwrap();
    let data = fs::read(path.join(".git/index")).unwrap();
    let actual = deleted(&data, path).unwrap();
    assert_eq!(actual, ["b.txt"]);
    let output = Command::new(WorkspacePrograms::discover(|_| false).git.unwrap())
        .current_dir(path)
        .args(["ls-files", "--deleted", "-z"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, format!("{}\0", actual.join("\0")).as_bytes());
    assert!(deleted(&data[..50], path).is_none());
}

#[tokio::test]
async fn live_search_invalidates_ignore_rules_and_preserves_literal_semantics() {
    let first = scratch();
    let other = scratch();
    let root = first.path();
    for base in [root, other.path()] {
        fs::write(base.join("a.txt"), "λ needle\r\n").unwrap();
        fs::write(base.join("b.txt"), "needle\n").unwrap();
        fs::write(base.join("bad.txt"), b"needle\xff").unwrap();
        fs::write(base.join("binary"), b"needle\0").unwrap();
        fs::write(base.join("protected.txt"), "needle").unwrap();
    }
    let run = workspace(root).start_run();
    let alternate = workspace(other.path()).start_run();
    let query = json!({"pattern":"needle"});
    fs::write(root.join(".ignore"), "b.txt\n").unwrap();
    let literal = result(tool(&run, "search", query.clone()).await);
    assert_eq!(literal["matches"], json!(["a.txt:1:λ needle"]));
    let regex = result(tool(&run, "search", json!({"pattern":"(?:needle)"})).await);
    assert_eq!(literal, regex);
    let visible = result(tool(&alternate, "search", query.clone()).await);
    assert_eq!(visible["matches"].as_array().unwrap().len(), 2);
    fs::write(root.join(".ignore"), "a.txt\n").unwrap();
    assert_eq!(
        result(tool(&run, "search", query.clone()).await)["matches"],
        json!(["b.txt:1:needle"])
    );
    fs::write(root.join("b.txt"), "change\n").unwrap();
    assert_eq!(
        result(tool(&run, "search", query).await)["matches"],
        json!([])
    );
}

#[tokio::test]
async fn filename_search_only_opens_candidates_and_still_validates_explicit_files() {
    use std::os::windows::fs::OpenOptionsExt;

    let scratch = scratch();
    let root = scratch.path();
    fs::write(root.join("visible.txt"), "visible").unwrap();
    fs::write(root.join("protected.txt"), "private").unwrap();
    fs::write(root.join("busy.bin"), "locked").unwrap();
    let _locked = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(root.join("busy.bin"))
        .unwrap();
    let run = workspace(root).start_run();
    let names = result(
        tool(
            &run,
            "search",
            json!({"mode":"filename","pattern":r"\.TXT$","case_sensitive":false}),
        )
        .await,
    );
    assert_eq!(names["matches"], json!(["visible.txt"]));
    assert_eq!(names["truncated"], false);
    for args in [
        json!({"mode":"filename","pattern":"busy"}),
        json!({"mode":"filename","pattern":"visible","path":"busy.bin"}),
        json!({"pattern":"visible"}),
    ] {
        assert!(matches!(
            tool(&run, "search", args).await,
            ToolOutcome::Failed { .. }
        ));
    }
}

#[tokio::test]
async fn filename_search_rejects_matching_hard_links_and_skips_unrelated_ones() {
    let scratch = scratch();
    let root = scratch.path();
    fs::write(root.join("protected.txt"), "private").unwrap();
    fs::hard_link(root.join("protected.txt"), root.join("alias.txt")).unwrap();
    fs::write(root.join("visible.rs"), "visible").unwrap();
    let run = workspace(root).start_run();
    let names = result(
        tool(
            &run,
            "search",
            json!({"mode":"filename","pattern":r"\.rs$"}),
        )
        .await,
    );
    assert_eq!(names["matches"], json!(["visible.rs"]));
    for args in [
        json!({"mode":"filename","pattern":"alias"}),
        json!({"mode":"filename","pattern":"missing","path":"alias.txt"}),
        json!({"pattern":"private"}),
    ] {
        assert_eq!(tool(&run, "search", args).await, ToolOutcome::Denied);
    }
}

#[tokio::test]
async fn filename_search_limits_count_only_matching_visible_files() {
    let scratch = scratch();
    let root = scratch.path();
    for name in ["a.txt", "b.rs", "c.txt", "d.txt", "protected.txt"] {
        fs::write(root.join(name), "").unwrap();
    }
    let run = workspace(root).start_run();
    let query = |limit| json!({"mode":"filename","pattern":r"\.txt$","max_matches":limit});
    let all = result(tool(&run, "search", query(3)).await);
    let hits = all["matches"].as_array().unwrap();
    assert_eq!(hits.len(), 3);
    assert_eq!(all["truncated"], false);
    let page = result(tool(&run, "search", query(2)).await);
    assert_eq!(page["matches"], json!(&hits[..2]));
    assert_eq!(page["truncation_reason"], "match_limit");
    assert_eq!(page["max_matches"], 2);
}

#[tokio::test]
async fn search_preserves_order_and_limits_across_parallel_batches() {
    let scratch = scratch();
    let root = scratch.path();
    for folder in ["a", "b"] {
        fs::create_dir(root.join(folder)).unwrap();
        for i in 0..67 {
            fs::write(
                root.join(format!("{folder}/{i:03}.txt")),
                format!("marker{i:03}\n"),
            )
            .unwrap();
        }
    }
    let run = workspace(root).start_run();
    let all = result(
        tool(
            &run,
            "search",
            json!({"pattern":"marker","max_matches":134}),
        )
        .await,
    );
    let hits = all["matches"].as_array().unwrap();
    assert_eq!(hits.len(), 134);
    assert_eq!(all["truncated"], false);
    assert_eq!(
        hits.iter()
            .map(|v| v.as_str().unwrap())
            .collect::<std::collections::HashSet<_>>()
            .len(),
        134
    );
    for limit in [1, 31, 32, 33, 66, 67, 68, 133] {
        let page = result(
            tool(
                &run,
                "search",
                json!({"pattern":"marker","max_matches":limit}),
            )
            .await,
        );
        assert_eq!(page["matches"], json!(&hits[..limit]));
        assert_eq!(page["truncation_reason"], "match_limit");
    }
}

#[test]
#[ignore = "Windows I/O benchmark, run on a quiet machine"]
fn compare_bounded_search_reads() {
    use rayon::prelude::*;
    use std::time::Instant;
    let scratch = scratch();
    let root = Root::open(scratch.path()).unwrap();
    let dir = root.directory(&Relative::parse(".").unwrap()).unwrap();
    let files: Vec<_> = (0..512)
        .map(|i| {
            let path = dir.path.join(format!("{i:04}.rs"));
            fs::write(&path, "pub fn scan_marker() {}\n").unwrap();
            path
        })
        .collect();
    let read = |path: &PathBuf| {
        let file = paths::open_file(path).unwrap();
        paths::read(&file, 1024).unwrap().len()
    };
    let pools = [4, 8, 16].map(|width| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(width)
            .build()
            .unwrap()
    });
    let mut samples = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
    for n in 0..12 {
        for offset in 0..4 {
            let mode = (n + offset) % 4;
            let start = Instant::now();
            let bytes: usize = if mode == 0 {
                files.iter().map(read).sum()
            } else {
                pools[mode - 1].install(|| {
                    files
                        .chunks(32)
                        .map(|chunk| chunk.par_iter().map(read).sum::<usize>())
                        .sum()
                })
            };
            let elapsed = start.elapsed().as_micros();
            assert_eq!(bytes, 512 * "pub fn scan_marker() {}\n".len());
            if n >= 2 {
                samples[mode].push(elapsed);
            }
        }
    }
    for (name, mut sample) in ["serial", "four_workers", "eight_workers", "sixteen_workers"]
        .into_iter()
        .zip(samples)
    {
        sample.sort_unstable();
        println!(
            "{name} median_us={} samples={sample:?}",
            (sample[4] + sample[5]) / 2
        );
    }
}

#[tokio::test]
async fn an_unapplied_edit_can_fix_a_test_in_isolation_and_preserve_user_changes() {
    let scratch = scratch();
    let path = scratch.path();
    git(path, &["init", "-q"]);
    fs::write(path.join("code.txt"), "incorrect\r\nexisting\r\n").unwrap();
    fs::write(path.join("staged.txt"), "baseline\n").unwrap();
    fs::write(
        path.join("check.cmd"),
        "@echo off\r\nset /p value=<code.txt\r\nif \"%value%\"==\"correct\" exit /b 0\r\nexit /b 3\r\n",
    )
    .unwrap();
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
    let status = Command::new(WorkspacePrograms::discover(|_| false).git.unwrap())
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
        fs::write(
            path.join(file),
            "content in the Git index\r\n".repeat(lines),
        )
        .unwrap();
    }
    let native = Command::new(WorkspacePrograms::discover(|_| false).git.unwrap())
        .current_dir(path)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(["status", "--porcelain=v1", "--untracked-files=all"])
        .output()
        .unwrap();
    assert!(native.status.success());
    let run = workspace(path).start_run();
    let snapshot = result(tool(&run, "git_diff", json!({})).await);
    assert_eq!(
        snapshot["porcelain"],
        String::from_utf8(native.stdout).unwrap()
    );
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
    use optimal_core::presentation::diff::{Source, file_patches, side_by_side_rows};

    let scratch = scratch();
    let path = scratch.path();
    git(path, &["init", "-q"]);
    let files = [
        "a-keep.txt",
        "b-staged.txt",
        "y-over-limit.txt",
        "z-recover.txt",
    ];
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
            ..Default::default()
        },
        WorkspacePrograms::discover(|_| false),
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
    assert!(
        !broad["porcelain"]
            .as_str()
            .unwrap()
            .contains("protected.txt")
    );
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
    for (file, contents) in files
        .into_iter()
        .zip([&*medium, "staged\n", &oversized, &medium])
    {
        assert_eq!(fs::read(path.join(file)).unwrap(), contents.as_bytes());
    }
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
                "path": "src", "mode": "filename", "pattern": r"\.txt$|link"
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
    let root_listing = result(tool(&run, "list_files", json!({"include_copy_status":true})).await);
    assert_eq!(root_listing["entries"][0]["copy_status"], "unavailable");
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
    assert!(status["excluded_directories"].is_array());
    let root_search = result(tool(&run, "search", json!({"pattern": "visible_marker"})).await);
    assert_eq!(
        root_search["matches"],
        json!(["src/main.rs:1:visible_marker"])
    );
    let included_search = result(
        tool(
            &run,
            "search",
            json!({"path": "target", "pattern": "fixture", "include_excluded": true}),
        )
        .await,
    );
    assert_eq!(
        included_search["matches"],
        json!(["target/tracked.txt:1:fixture"])
    );
    let host = result(tool(&run, "execute_command", json!({"command":"echo hi"})).await);
    assert_eq!(host["execution_mode"], "host");
    assert_eq!(host["exit_code"], 0);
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
        ToolOutcome::Success { .. }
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
    fs::write(path.join(".gitignore"), "*.tmp\n").unwrap();
    fs::write(path.join(".ignore"), "!keep.tmp\n").unwrap();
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
    let shallow = result(tool(&run, "list_files", json!({})).await);
    assert!(
        shallow["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["path"] == "large" && e.get("copy_status").is_none())
    );
    let listing = result(tool(&run, "list_files", json!({"include_copy_status":true})).await);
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
            json!({"path": "src", "mode": "filename", "pattern": r"\.tmp$"}),
        )
        .await,
    );
    assert_eq!(names["matches"], json!(["src/keep.tmp"]));
    let content = result(tool(&run, "search", json!({"pattern": "fixture_match"})).await);
    assert_eq!(content["matches"], json!(["src/keep.tmp:1:fixture_match"]));
    assert_eq!(content["truncated"], true);
    assert_eq!(content["truncation_reason"], "file_size_limit");
    assert!(matches!(
        isolated_command(&run, ".", "echo hi"),
        Err(Error::CopyFileLimit { path, .. }) if path == "large/data.bin"
    ));
    let output = tool(
        &run,
        "execute_command",
        json!({"command": "x".repeat(4097)}),
    )
    .await;
    assert!(matches!(
        output,
        ToolOutcome::Failed { message, code: Some(ToolFailureCode::LimitExceeded) }
        if message.contains("4096-byte input limit")
    ));
    let limit = crate::files::READ_MAX_LINES;
    let read = tool(
        &run,
        "read_file",
        json!({"path": "src/keep.tmp", "max_lines": limit + 1}),
    )
    .await;
    assert!(matches!(
        read,
        ToolOutcome::Failed { message, code: Some(ToolFailureCode::LimitExceeded) }
        if message == format!("max_lines exceeds the {limit}-line page limit. Use at most {limit} lines and continue with next_line.")
    ));
}

#[tokio::test]
async fn search_caps_matches_skips_lockfiles_and_supports_case_insensitive_and_excluded_override() {
    let scratch = scratch();
    let root = scratch.path();
    fs::create_dir_all(root.join("vendor/pkg")).unwrap();
    fs::write(root.join(".gitignore"), "/vendor/\n").unwrap();
    let many = (0..150)
        .map(|i| format!("HIT_TOKEN line {i}\n"))
        .collect::<String>();
    fs::write(root.join("many.txt"), many).unwrap();
    fs::write(root.join("Cargo.lock"), "HIT_TOKEN lockfile_entry\n").unwrap();
    fs::write(root.join("vendor/pkg/lib.js"), "HIT_TOKEN vendor_entry\n").unwrap();

    let run = workspace(root).start_run();

    // Default cap = 100, skips Cargo.lock and vendor/
    let capped = result(tool(&run, "search", json!({"pattern": "HIT_TOKEN"})).await);
    assert_eq!(capped["matches"].as_array().unwrap().len(), 100);
    assert_eq!(capped["truncated"], true);
    assert_eq!(capped["truncation_reason"], "match_limit");
    assert_eq!(capped["max_matches"], 100);

    // Custom max_matches & case_sensitive: false
    let ci = result(
        tool(
            &run,
            "search",
            json!({"pattern": "hit_token", "case_sensitive": false, "max_matches": 5}),
        )
        .await,
    );
    assert_eq!(ci["matches"].as_array().unwrap().len(), 5);
    assert_eq!(ci["truncation_reason"], "match_limit");

    // Lockfile skipped by default (with scope_note), searched with include_lockfiles: true
    let no_lock = result(tool(&run, "search", json!({"pattern": "lockfile_entry"})).await);
    assert_eq!(no_lock["matches"], json!([]));
    assert_eq!(no_lock["lockfiles_skipped"], 1);
    assert!(no_lock["scope_note"].as_str().is_some());
    let with_lock = result(
        tool(
            &run,
            "search",
            json!({"pattern": "lockfile_entry", "include_lockfiles": true}),
        )
        .await,
    );
    assert_eq!(
        with_lock["matches"],
        json!(["Cargo.lock:1:HIT_TOKEN lockfile_entry"])
    );

    // Ignored vendor/ skipped by default (with scope_note), searched with include_excluded: true
    let no_vendor = result(
        tool(
            &run,
            "search",
            json!({"path": "vendor", "pattern": "vendor_entry"}),
        )
        .await,
    );
    assert_eq!(no_vendor["matches"], json!([]));
    assert!(no_vendor["scope_note"].as_str().is_some());
    let with_vendor = result(
        tool(
            &run,
            "search",
            json!({"path": "vendor", "pattern": "vendor_entry", "include_excluded": true}),
        )
        .await,
    );
    assert_eq!(
        with_vendor["matches"],
        json!(["vendor/pkg/lib.js:1:HIT_TOKEN vendor_entry"])
    );
}

#[tokio::test]
async fn git_status_skips_gitignored_large_dirs_and_reparse_points() {
    let scratch = scratch();
    let root = scratch.path().join("repo");
    let outside = scratch.path().join("outside");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(root.join("dist")).unwrap();
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("secret.txt"), "outside\n").unwrap();
    fs::write(root.join(".gitignore"), "/dist/\n").unwrap();
    fs::write(root.join("src/lib.rs"), "pub fn a() {}\n").unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["add", ".gitignore", "src/lib.rs"]);
    git(&root, &["commit", "-qm", "baseline"]);

    // Exceed MAX_ENTRIES (8192) inside a .gitignore'd directory without its own .git,
    // and place a junction inside src/ — git_status must still succeed cleanly.
    for index in 0..=8192 {
        fs::File::create(root.join(format!("dist/{index:05}.js"))).unwrap();
    }
    junction(&root.join("src").join("link"), &outside);
    fs::write(root.join("src/lib.rs"), "pub fn b() {}\n").unwrap();

    let run = workspace(&root).start_run();
    let status = result(tool(&run, "git_status", json!({})).await);
    assert_eq!(status["porcelain"].as_str().unwrap().trim(), "M src/lib.rs");
    assert!(status["excluded_directories"].is_array());
}

#[tokio::test]
async fn native_git_handles_packed_objects_and_autocrlf() {
    let scratch = scratch();
    let root = scratch.path();
    fs::create_dir(root.join("src")).unwrap();
    for i in 0..4 {
        fs::write(
            root.join(format!("src/f{i:02}.py")),
            format!("def f{i}():\n    return value - 1\n"),
        )
        .unwrap();
    }
    git(root, &["init", "-q"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["add", "src"]);
    git(root, &["commit", "-qm", "initial"]);
    // Repack loose objects into packfiles + packed-refs to exercise native pack + delta decoding.
    git(root, &["gc", "--aggressive", "-q"]);

    fs::write(root.join("staged.txt"), "STAGED_MARK\n").unwrap();
    git(root, &["add", "staged.txt"]);
    fs::write(root.join("src/f01.py"), "def f1():\n    return value + 1\n").unwrap();
    fs::write(root.join("new.txt"), "untracked\n").unwrap();

    let run = workspace(root).start_run();
    let status = result(tool(&run, "git_status", json!({})).await);
    let expected_porcelain = "?? new.txt\n M src/f01.py\nA  staged.txt\n";
    assert_eq!(status["porcelain"], expected_porcelain);

    let view = result(tool(&run, "git_diff", json!({})).await);
    assert_eq!(view["porcelain"], expected_porcelain);
    assert!(view["staged"].as_str().unwrap().contains("STAGED_MARK"));
    assert!(
        view["unstaged"]
            .as_str()
            .unwrap()
            .contains("+    return value + 1")
    );
    assert_eq!(view["truncated"], false);
}
