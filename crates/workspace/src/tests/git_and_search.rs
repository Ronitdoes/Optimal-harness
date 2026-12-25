use super::*;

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
            match fs::symlink_metadata(root.join(relative.text())) {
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
    }
    let run = workspace(root).start_run();
    let alternate = workspace(other.path()).start_run();
    let query = json!({"pattern":"needle"});
    fs::write(root.join(".ignore"), "b.txt\n").unwrap();
    let literal = result(tool(&run, "search", query.clone()).await);
    assert_eq!(literal["matches"], json!(["a.txt:1:λ needle"]));
    assert!(literal.get("hits").is_none());
    let with_hits = result(
        tool(
            &run,
            "search",
            json!({"pattern":"needle","include_hits":true}),
        )
        .await,
    );
    assert_eq!(
        with_hits["hits"],
        json!([{"path": "a.txt", "line": 1, "text": "λ needle"}])
    );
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

    let temp = scratch();
    let root = temp.path();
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
            json!({"mode":"filename","pattern":r"\.TXT$","case_sensitive":false,"include_hits":true}),
        )
        .await,
    );
    assert_eq!(names["matches"], json!(["protected.txt", "visible.txt"]));
    assert_eq!(
        names["hits"],
        json!([{"path": "protected.txt"}, {"path": "visible.txt"}])
    );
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
    let temp = scratch();
    let root = temp.path();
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
        assert!(matches!(
            tool(&run, "search", args).await,
            ToolOutcome::Failed {
                code: Some(ToolFailureCode::PermissionDenied),
                message,
                ..
            } if !message.is_empty()
        ));
    }
}

#[tokio::test]
async fn filename_search_limits_count_only_matching_visible_files() {
    let temp = scratch();
    let root = temp.path();
    for name in ["a.txt", "b.rs", "c.txt", "d.txt", "protected.txt"] {
        fs::write(root.join(name), "").unwrap();
    }
    let run = workspace(root).start_run();
    let query = |limit| json!({"mode":"filename","pattern":r"\.txt$","max_matches":limit});
    let all = result(tool(&run, "search", query(4)).await);
    let hits = all["matches"].as_array().unwrap();
    assert_eq!(hits.len(), 4);
    assert_eq!(all["truncated"], false);
    let page = result(tool(&run, "search", query(2)).await);
    assert_eq!(page["matches"], json!(&hits[..2]));
    assert_eq!(page["truncation_reason"], "match_limit");
    assert_eq!(page["max_matches"], 2);
}

#[tokio::test]
async fn search_preserves_order_and_limits_across_parallel_batches() {
    let temp = scratch();
    let root = temp.path();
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
    assert_eq!(patches.len(), 2);
    assert!(patches[1].contains("protected.txt"));
    assert!(patches[0].contains(files[0]));
    assert!(side_by_side_rows(patches[0]).is_ok());
    assert!(broad["staged"].as_str().unwrap().contains(files[1]));
    assert!(
        broad["porcelain"]
            .as_str()
            .unwrap()
            .contains("protected.txt")
    );
    result(tool(&run, "git_diff", json!({"file":"protected.txt"})).await);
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
async fn search_reports_reparse_omissions() {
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
            .any(|entry| entry["path"] == "target")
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
    let porcelain = status["porcelain"].as_str().unwrap();
    assert!(porcelain.contains("M src/main.rs"), "{porcelain}");
    assert!(porcelain.contains("?? references/nested/"), "{porcelain}");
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
    let temp = scratch();
    let root = temp.path();
    fs::create_dir_all(root.join("vendor/pkg")).unwrap();
    fs::write(root.join(".gitignore"), "/vendor/\n").unwrap();
    let many = (0..150)
        .map(|i| format!("HIT_TOKEN line {i}\n"))
        .collect::<String>();
    fs::write(root.join("many.txt"), many).unwrap();
    fs::write(root.join("Cargo.lock"), "HIT_TOKEN lockfile_entry\n").unwrap();
    fs::write(root.join("vendor/pkg/lib.js"), "HIT_TOKEN vendor_entry\n").unwrap();

    let run = workspace(root).start_run();

    let capped = result(tool(&run, "search", json!({"pattern": "HIT_TOKEN"})).await);
    assert_eq!(capped["matches"].as_array().unwrap().len(), 100);
    assert_eq!(capped["truncated"], true);
    assert_eq!(capped["truncation_reason"], "match_limit");
    assert_eq!(capped["max_matches"], 100);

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

    for index in 0..=8192 {
        fs::File::create(root.join(format!("dist/{index:05}.js"))).unwrap();
    }
    junction(&root.join("src").join("link"), &outside);
    fs::write(root.join("src/lib.rs"), "pub fn b() {}\n").unwrap();

    let run = workspace(&root).start_run();
    let status = result(tool(&run, "git_status", json!({})).await);
    assert_eq!(status["porcelain"].as_str().unwrap().trim(), "M src/lib.rs");
    assert!(status.get("changes").is_none());
    let excluded: Vec<&str> = status["excluded_directories"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(excluded.contains(&"dist"), "{excluded:?}");
    assert!(excluded.contains(&"src/link"), "{excluded:?}");
}

#[tokio::test]
async fn git_refreshes_missing_ignore_files_between_inspections() {
    let temp = scratch();
    let root = temp.path();
    git(root, &["init", "-q"]);
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("src/example.txt"), "first").unwrap();
    fs::write(root.join("tracked"), "tracked").unwrap();
    git(root, &["add", "tracked"]);
    git(root, &["commit", "-qm", "initial"]);
    let run = workspace(root).start_run();
    for ignored in [false, true, false] {
        if ignored {
            fs::write(root.join("src/.gitignore"), "example.txt\n").unwrap();
        }
        let status = result(tool(&run, "git_status", json!({})).await);
        assert_eq!(
            status["porcelain"]
                .as_str()
                .unwrap()
                .contains("src/example.txt"),
            !ignored
        );
        if ignored {
            fs::remove_file(root.join("src/.gitignore")).unwrap();
        }
    }
}

#[tokio::test]
async fn native_git_handles_packed_objects_and_autocrlf() {
    let temp = scratch();
    let root = temp.path();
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

#[tokio::test]
async fn external_search_fast_path_preserves_security_ignore_and_truncation_invariants() {
    let temp = scratch();
    let root = temp.path();
    fs::write(root.join("a.txt"), "λ needle\r\n").unwrap();
    fs::write(root.join("b.txt"), "needle\n").unwrap();
    fs::write(root.join("bad.txt"), b"needle\xff").unwrap();
    fs::write(root.join("binary"), b"needle\0").unwrap();
    fs::write(root.join(".env"), "needle secret\n").unwrap();
    fs::write(root.join(".gitignore"), "ignored.txt\n").unwrap();
    fs::write(root.join("ignored.txt"), "needle ignored\n").unwrap();

    let base_ws = workspace(root);
    let root_rel = Relative::parse(".").unwrap();
    let opts = crate::view::SearchOptions {
        max_matches: 100,
        include_excluded: false,
        include_lockfiles: false,
        case_sensitive: true,
        include_hits: false,
    };

    if base_ws.0.programs.git.is_some() {
        let mut git_only = WorkspaceInner {
            root: base_ws.0.root.clone(),
            grant: base_ws.0.grant.clone(),
            programs: WorkspacePrograms {
                credential_filter: base_ws.0.programs.credential_filter,
                ripgrep: None,
                git: base_ws.0.programs.git.clone(),
                command_files: vec![],
            },
            definitions: vec![],
            processes: base_ws.0.processes.clone(),
            agents_watch: crate::view::search_index::AgentsWatch::new(),
            agents_cache: std::sync::Mutex::default(),
        };
        let found = crate::view::external_search_for_test(&git_only, &root_rel, "needle", opts)
            .unwrap()
            .expect("git grep fast path should run on literal without .ignore");
        assert_eq!(
            found["matches"],
            json!(["a.txt:1:λ needle", "b.txt:1:needle"])
        );
        fs::hard_link(root.join("a.txt"), root.join("alias.txt")).unwrap();
        let denied = crate::view::external_search_for_test(&git_only, &root_rel, "needle", opts);
        assert!(matches!(denied, Err(Error::HardLink)), "{denied:?}");
        fs::remove_file(root.join("alias.txt")).unwrap();
        fs::write(root.join(".ignore"), "b.txt\n").unwrap();
        assert!(
            crate::view::external_search_for_test(&git_only, &root_rel, "needle", opts)
                .unwrap()
                .is_none()
        );
        let _ = &mut git_only;
    }

    if base_ws.0.programs.ripgrep.is_some() {
        fs::write(root.join(".ignore"), "b.txt\n").unwrap();
        let found = crate::view::external_search_for_test(&base_ws.0, &root_rel, "needle", opts)
            .unwrap()
            .expect("rg fast path should run");
        assert_eq!(found["matches"], json!(["a.txt:1:λ needle"]));
        fs::write(root.join(".ignore"), "a.txt\n").unwrap();
        let found2 = crate::view::external_search_for_test(&base_ws.0, &root_rel, "needle", opts)
            .unwrap()
            .expect("rg fast path should reread .ignore");
        assert_eq!(found2["matches"], json!(["b.txt:1:needle"]));
        fs::hard_link(root.join("b.txt"), root.join("alias.txt")).unwrap();
        let denied = crate::view::external_search_for_test(&base_ws.0, &root_rel, "needle", opts);
        assert!(matches!(denied, Err(Error::HardLink)), "{denied:?}");
        fs::remove_file(root.join("alias.txt")).unwrap();
        fs::remove_file(root.join(".ignore")).unwrap();
        let limited = crate::view::SearchOptions {
            max_matches: 1,
            ..opts
        };
        assert!(
            crate::view::external_search_for_test(&base_ws.0, &root_rel, "needle", limited)
                .unwrap()
                .is_none()
        );
    }
}

#[tokio::test]
async fn git_file_argument_symmetry_and_search_regex_validation_order() {
    let temp = scratch();
    let root = temp.path();
    git(root, &["init", "-q", "--object-format=sha1"]);
    git(root, &["config", "user.email", "qa@example.com"]);
    git(root, &["config", "user.name", "QA"]);
    fs::write(root.join("tracked.txt"), "v1\n").unwrap();
    fs::write(root.join("deleted.txt"), "gone\n").unwrap();
    fs::create_dir(root.join("target")).unwrap();
    fs::write(root.join("target/build.txt"), "artifact\n").unwrap();
    git(root, &["add", "tracked.txt", "deleted.txt"]);
    git(root, &["commit", "-q", "-m", "init"]);
    fs::write(root.join("tracked.txt"), "v2\n").unwrap();
    fs::remove_file(root.join("deleted.txt")).unwrap();

    let run = workspace(root).start_run();

    let status = result(tool(&run, "git_status", json!({"file": "tracked.txt"})).await);
    assert_eq!(
        status["porcelain"].as_str().unwrap().trim(),
        "M tracked.txt"
    );

    let del_status = result(tool(&run, "git_status", json!({"file": "deleted.txt"})).await);
    assert_eq!(
        del_status["porcelain"].as_str().unwrap().trim(),
        "D deleted.txt"
    );
    let del_diff = result(tool(&run, "git_diff", json!({"file": "deleted.txt"})).await);
    assert!(
        del_diff["unstaged"]
            .as_str()
            .unwrap()
            .contains("deleted.txt")
    );

    for tool_name in ["git_status", "git_diff"] {
        let missing = tool(&run, tool_name, json!({"file": "does-not-exist.txt"})).await;
        assert!(
            matches!(
                missing,
                ToolOutcome::Failed {
                    code: Some(ToolFailureCode::NotFound),
                    ..
                }
            ),
            "expected NotFound for {tool_name}, got {missing:?}"
        );
    }

    let bad_regex = tool(&run, "search", json!({"path": "target", "pattern": "["})).await;
    assert!(
        matches!(
            bad_regex,
            ToolOutcome::Failed {
                code: Some(ToolFailureCode::InvalidArgument),
                ..
            }
        ),
        "expected InvalidArgument for invalid regex in excluded path, got {bad_regex:?}"
    );

    fs::write(root.join(".gitignore"), "ignored_dir/\n").unwrap();
    fs::create_dir(root.join("ignored_dir")).unwrap();
    fs::write(root.join("ignored_dir/secret.txt"), "needle\n").unwrap();
    let ignored_root = result(
        tool(
            &run,
            "search",
            json!({"path": "ignored_dir", "pattern": "needle"}),
        )
        .await,
    );
    assert_eq!(ignored_root["matches"], json!([]));
    assert_eq!(ignored_root["truncated"], true);
    assert_eq!(ignored_root["truncation_reason"], "path_excluded");
    assert_eq!(ignored_root["coverage_complete"], false);
    assert_eq!(ignored_root["excluded_directories_skipped"], 1);
}

#[tokio::test]
async fn recheck4_search_list_and_git_diff_edge_cases() {
    let temp = scratch();
    let root = temp.path();
    git(root, &["init"]);
    git(root, &["config", "user.name", "Test"]);
    git(root, &["config", "user.email", "test@example.com"]);
    fs::write(root.join(".gitignore"), "*.log\n").unwrap();
    fs::write(root.join("visible.txt"), "NEEDLE_HERE\n").unwrap();
    fs::write(root.join("ignored.log"), "NEEDLE_HERE\n").unwrap();
    fs::write(
        root.join("longline.txt"),
        format!("{}TARGET_SNIPPET{}\n", "a".repeat(500), "b".repeat(500)),
    )
    .unwrap();
    git(root, &["add", ".gitignore", "visible.txt", "longline.txt"]);
    git(root, &["commit", "-m", "init"]);

    let run = workspace(root).start_run();

    let non_empty = result(tool(&run, "search", json!({"pattern": "NEEDLE_HERE"})).await);
    assert_eq!(non_empty["matches"].as_array().unwrap().len(), 1);
    assert!(
        non_empty["scope_note"]
            .as_str()
            .is_some_and(|s| s.contains("include_excluded")),
        "{non_empty}"
    );

    let long_hit = result(tool(&run, "search", json!({"pattern": "TARGET_SNIPPET"})).await);
    let line = long_hit["matches"][0].as_str().unwrap();
    assert!(line.contains("TARGET_SNIPPET"), "{line}");
    assert!(line.contains("truncated line, byte"), "{line}");

    let bad_regex = tool(&run, "search", json!({"pattern": "[unclosed"})).await;
    assert!(
        matches!(&bad_regex, ToolOutcome::Failed { message, .. } if message.contains("valid regular expression:") && !message.contains("Markdown")),
        "{bad_regex:?}"
    );

    let paged_dir = root.join("many");
    fs::create_dir(&paged_dir).unwrap();
    for i in 0..500 {
        fs::write(paged_dir.join(format!("file-{i:04}.txt")), "x").unwrap();
    }
    let page1 = result(tool(&run, "list_files", json!({"path": "many"})).await);
    assert_eq!(page1["truncated"], true);
    assert_eq!(page1["total_entries"], 500);
    let next = page1["next_offset"].as_u64().expect("next_offset");
    let page2 = result(tool(&run, "list_files", json!({"path": "many", "offset": next})).await);
    let first_count = page1["entries"].as_array().unwrap().len();
    let second_count = page2["entries"].as_array().unwrap().len();
    assert_eq!(first_count + second_count, 500);

    fs::write(root.join("visible.txt"), "NEEDLE_HERE\nunstaged\n").unwrap();
    let staged_only = result(
        tool(
            &run,
            "git_diff",
            json!({"scope": "staged", "include_changes": true}),
        )
        .await,
    );
    assert_eq!(staged_only["porcelain"], "");
    assert_eq!(staged_only["changes"], json!([]));

    let file_as_path = tool(&run, "git_diff", json!({"path": "visible.txt"})).await;
    assert!(
        matches!(&file_as_path, ToolOutcome::Failed { message, .. } if message.contains("use file")),
        "{file_as_path:?}"
    );
}

#[tokio::test]
async fn scoped_git_status_and_diff_respect_ignored_ancestor_directories() {
    let temp = scratch();
    let root = temp.path();
    git(root, &["init"]);
    git(root, &["config", "user.name", "Test"]);
    git(root, &["config", "user.email", "test@example.com"]);
    fs::write(root.join(".gitignore"), "/target/\n").unwrap();
    fs::write(root.join("tracked.txt"), "ok\n").unwrap();
    fs::create_dir_all(root.join("target/qa-live")).unwrap();
    fs::write(root.join("target/qa-live/lines.txt"), "ignored\n").unwrap();
    git(root, &["add", ".gitignore", "tracked.txt"]);
    git(root, &["commit", "-m", "initial"]);

    let run = workspace(root).start_run();
    for tool_name in ["git_status", "git_diff"] {
        let dir_result = result(tool(&run, tool_name, json!({"path": "target/qa-live"})).await);
        assert_eq!(
            dir_result["porcelain"].as_str().unwrap_or(""),
            "",
            "expected empty porcelain for ignored ancestor in {tool_name}: {dir_result:?}"
        );
        let file_result =
            result(tool(&run, tool_name, json!({"file": "target/qa-live/lines.txt"})).await);
        assert_eq!(
            file_result["porcelain"].as_str().unwrap_or(""),
            "",
            "expected empty porcelain for file under ignored ancestor in {tool_name}: {file_result:?}"
        );
    }
}

#[tokio::test]
async fn git_views_report_nested_repositories_and_scope_explicit_paths() {
    let scratch = scratch();
    let root = scratch.path();
    git(root, &["init", "-q"]);
    fs::write(root.join("tracked.txt"), "ok\n").unwrap();
    git(root, &["add", "tracked.txt"]);
    git(root, &["commit", "-qm", "initial"]);
    let nested = root.join("nested");
    fs::create_dir(&nested).unwrap();
    git(&nested, &["init", "-q"]);
    fs::write(nested.join("tracked.txt"), "inner\n").unwrap();
    git(&nested, &["add", "tracked.txt"]);
    git(&nested, &["commit", "-qm", "inner"]);
    fs::write(nested.join("untracked.txt"), "nested\n").unwrap();

    let run = workspace(root).start_run();
    let root_status = result(tool(&run, "git_status", json!({"include_changes": true})).await);
    assert_eq!(
        root_status["porcelain"].as_str().unwrap_or(""),
        "?? nested/\n"
    );

    let nested_status = result(
        tool(
            &run,
            "git_status",
            json!({"path": "nested", "include_changes": true}),
        )
        .await,
    );
    assert_eq!(
        nested_status["porcelain"].as_str().unwrap_or(""),
        "?? untracked.txt\n"
    );
    assert_eq!(
        root_status["changes"],
        json!([{
            "path": "nested/",
            "status": "untracked",
            "index": "?",
            "worktree": "?",
            "staged": false,
            "unstaged": false,
            "untracked": true
        }])
    );
    assert_eq!(nested_status["changes"][0]["path"], "untracked.txt");
    let expected_root = root
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase();
    let root_base = root_status["path_base"]
        .as_str()
        .unwrap()
        .replace('\\', "/")
        .to_ascii_lowercase();
    let nested_base = nested_status["path_base"]
        .as_str()
        .unwrap()
        .replace('\\', "/")
        .to_ascii_lowercase();
    assert_eq!(root_base, expected_root);
    assert_eq!(nested_base, format!("{expected_root}/nested"));

    let file_status =
        result(tool(&run, "git_status", json!({"file": "nested/untracked.txt"})).await);
    assert_eq!(
        file_status["porcelain"].as_str().unwrap_or(""),
        "?? untracked.txt\n"
    );

    let nested_diff = result(tool(&run, "git_diff", json!({"file": "nested/untracked.txt"})).await);
    assert_eq!(
        nested_diff["porcelain"].as_str().unwrap_or(""),
        "?? untracked.txt\n"
    );

    let missing = tool(&run, "git_status", json!({"file": "nested/missing.txt"})).await;
    assert!(matches!(
        missing,
        ToolOutcome::Failed {
            code: Some(ToolFailureCode::NotFound),
            ..
        }
    ));
}

#[tokio::test]
async fn search_index_invalidates_on_mutations_gitignore_and_protects_dotenv_and_hardlinks() {
    let temp = scratch();
    let root = temp.path();
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::write(root.join("a.txt"), "TOKEN_ONE alpha\n").unwrap();
    fs::write(root.join("sub/b.txt"), "TOKEN_ONE beta\n").unwrap();
    fs::write(root.join(".env"), "TOKEN_ONE secret_env\n").unwrap();

    let run = workspace(root).start_run();

    let first = result(tool(&run, "search", json!({"pattern": "TOKEN_ONE"})).await);
    assert_eq!(
        first["matches"],
        json!(["a.txt:1:TOKEN_ONE alpha", "sub/b.txt:1:TOKEN_ONE beta"])
    );
    let repeat = result(tool(&run, "search", json!({"pattern": "TOKEN_ONE"})).await);
    assert_eq!(repeat["matches"], first["matches"]);

    fs::write(root.join("c.txt"), "TOKEN_ONE gamma\n").unwrap();
    let after_create = result(tool(&run, "search", json!({"pattern": "TOKEN_ONE"})).await);
    assert_eq!(
        after_create["matches"],
        json!([
            "a.txt:1:TOKEN_ONE alpha",
            "c.txt:1:TOKEN_ONE gamma",
            "sub/b.txt:1:TOKEN_ONE beta"
        ])
    );

    fs::write(root.join("a.txt"), "TOKEN_ONE updated\n").unwrap();
    let after_modify = result(tool(&run, "search", json!({"pattern": "TOKEN_ONE"})).await);
    assert_eq!(
        after_modify["matches"],
        json!([
            "a.txt:1:TOKEN_ONE updated",
            "c.txt:1:TOKEN_ONE gamma",
            "sub/b.txt:1:TOKEN_ONE beta"
        ])
    );

    fs::rename(root.join("c.txt"), root.join("d.txt")).unwrap();
    let after_rename = result(tool(&run, "search", json!({"pattern": "TOKEN_ONE"})).await);
    assert_eq!(
        after_rename["matches"],
        json!([
            "a.txt:1:TOKEN_ONE updated",
            "d.txt:1:TOKEN_ONE gamma",
            "sub/b.txt:1:TOKEN_ONE beta"
        ])
    );

    let sub_initial = result(
        tool(
            &run,
            "search",
            json!({"path": "sub", "pattern": "TOKEN_ONE"}),
        )
        .await,
    );
    assert_eq!(
        sub_initial["matches"],
        json!(["sub/b.txt:1:TOKEN_ONE beta"])
    );

    let capped = result(
        tool(
            &run,
            "search",
            json!({"pattern": "TOKEN_ONE", "max_matches": 1}),
        )
        .await,
    );
    assert_eq!(capped["matches"], json!(["a.txt:1:TOKEN_ONE updated"]));
    assert_eq!(capped["truncated"], true);

    fs::write(root.join(".gitignore"), "sub/b.txt\n").unwrap();
    let sub_after_root_ignore = result(
        tool(
            &run,
            "search",
            json!({"path": "sub", "pattern": "TOKEN_ONE"}),
        )
        .await,
    );
    assert_eq!(sub_after_root_ignore["matches"], json!([]));

    fs::remove_file(root.join("d.txt")).unwrap();
    let after_delete = result(tool(&run, "search", json!({"pattern": "TOKEN_ONE"})).await);
    assert_eq!(
        after_delete["matches"],
        json!(["a.txt:1:TOKEN_ONE updated"])
    );

    let outside_dir = scratch();
    let outside = outside_dir.path().join("other.txt");
    fs::write(&outside, "TOKEN_LINK\n").unwrap();
    fs::hard_link(&outside, root.join("link.txt")).unwrap();
    let link_outcome = tool(&run, "search", json!({"pattern": "TOKEN_LINK"})).await;
    assert!(matches!(
        link_outcome,
        ToolOutcome::Failed {
            code: Some(ToolFailureCode::PermissionDenied),
            message,
            ..
        } if message.contains("hard links")
    ));
    fs::remove_file(root.join("link.txt")).unwrap();
    drop(run);
    drop(temp);
    drop(outside_dir);
}

#[tokio::test]
async fn search_strips_bom_and_list_files_marks_excluded_entries() {
    let temp = scratch();
    let root = temp.path();
    fs::write(root.join("bom.txt"), "\u{feff}line1\nline2\n").unwrap();
    fs::write(root.join(".gitignore"), "ignored.log\n").unwrap();
    fs::write(root.join("ignored.log"), "secret-log\n").unwrap();
    fs::create_dir(root.join("target")).unwrap();
    fs::write(root.join("target/out.txt"), "build-out\n").unwrap();

    let run = workspace(root).start_run();
    let anchor = result(tool(&run, "search", json!({"pattern": "^line1"})).await);
    assert_eq!(anchor["matches"], json!(["bom.txt:1:line1"]));
    let literal = result(tool(&run, "search", json!({"pattern": "line1"})).await);
    assert_eq!(literal["matches"], json!(["bom.txt:1:line1"]));

    let listed = result(tool(&run, "list_files", json!({})).await);
    let entries = listed["entries"].as_array().unwrap();
    let target_entry = entries.iter().find(|e| e["path"] == "target").unwrap();
    assert_eq!(target_entry["excluded_from_default_search"], true);
    let log_entry = entries.iter().find(|e| e["path"] == "ignored.log").unwrap();
    assert_eq!(log_entry["excluded_from_default_search"], true);
    let bom_entry = entries.iter().find(|e| e["path"] == "bom.txt").unwrap();
    assert!(bom_entry.get("excluded_from_default_search").is_none());
}

#[tokio::test]
async fn git_diff_supports_stat_scope_and_clean_file_note() {
    let temp = scratch();
    let root = temp.path();
    let run_git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .current_dir(root)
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
    run_git(&["init", "-q"]);
    fs::write(root.join("a.txt"), "one\n").unwrap();
    fs::write(root.join("b.txt"), "two\n").unwrap();
    run_git(&["add", "a.txt", "b.txt"]);
    run_git(&["commit", "-qm", "init"]);
    fs::write(root.join("a.txt"), "one\nadded-staged\n").unwrap();
    run_git(&["add", "a.txt"]);
    fs::write(root.join("a.txt"), "one\nadded-staged\nadded-unstaged\n").unwrap();

    let run = workspace(root).start_run();
    let staged_only = result(tool(&run, "git_diff", json!({"scope": "staged"})).await);
    assert!(staged_only.get("staged").is_some());
    assert!(staged_only.get("unstaged").is_none());
    assert!(staged_only.get("changes").is_none());

    let stat = result(tool(&run, "git_diff", json!({"stat": true})).await);
    assert!(stat.get("staged").is_none());
    assert!(stat.get("unstaged").is_none());
    assert_eq!(stat["stat"]["staged"][0]["path"], "a.txt");
    assert_eq!(stat["stat"]["staged"][0]["added"], 1);
    assert_eq!(stat["stat"]["unstaged"][0]["added"], 1);

    let clean = result(tool(&run, "git_diff", json!({"file": "b.txt"})).await);
    assert_eq!(clean["note"], "No changes for this file.");
}
