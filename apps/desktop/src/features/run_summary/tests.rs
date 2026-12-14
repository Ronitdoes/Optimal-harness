use super::{undo::*, *};
#[test]
fn splits_directory_prefix_and_filename() {
    assert_eq!(split_dir_and_name("README.md"), ("", "README.md"));
    assert_eq!(
        split_dir_and_name("docs/architecture.md"),
        ("docs/", "architecture.md")
    );
    assert_eq!(
        split_dir_and_name("src/bin/app/view.rs"),
        ("src/bin/app/", "view.rs")
    );
}

#[test]
fn formats_singular_and_plural_edited_titles() {
    assert_eq!(edited_title(1), "Edited 1 file");
    assert_eq!(edited_title(10), "Edited 10 files");
}

#[test]
fn undo_confirm_summary_lists_actions_by_file_status() {
    let summary = RunEditSummary {
        run_id: 7,
        files: vec![
            RunEditFile {
                path: "src/lib.rs".into(),
                old_path: None,
                added: 5,
                removed: 2,
                status: RunFileStatus::Modified,
                pre_sha256: None,
                post_sha256: None,
                binary: false,
                snapshot_omitted: false,
            },
            RunEditFile {
                path: "docs/new.md".into(),
                old_path: None,
                added: 12,
                removed: 0,
                status: RunFileStatus::Created,
                pre_sha256: None,
                post_sha256: None,
                binary: false,
                snapshot_omitted: false,
            },
        ],
        total_added: 17,
        total_removed: 2,
        diff_artifact: "sha256:abc".into(),
        undone: false,
        status: None,
        workspace: None,
    };
    assert_eq!(undo_file_action(RunFileStatus::Created).0, "Delete");
    assert_eq!(undo_file_action(RunFileStatus::Modified).0, "Restore");
    assert_eq!(
        undo_confirm_summary(&summary),
        "This will restore 1 modified file, delete 1 created file:"
    );
}

#[test]
fn diff_preview_selects_and_switches_active_file() {
    let file = |path: &str| RunEditFile {
        path: path.into(),
        old_path: None,
        added: 1,
        removed: 1,
        status: RunFileStatus::Modified,
        pre_sha256: None,
        post_sha256: None,
        binary: false,
        snapshot_omitted: false,
    };
    let summary = RunEditSummary {
        run_id: 9,
        files: vec![
            file("docs/harness-audit.md"),
            file("src/planning.rs"),
            file("src/service.rs"),
        ],
        total_added: 3,
        total_removed: 3,
        diff_artifact: "sha256:def".into(),
        undone: false,
        status: None,
        workspace: None,
    };

    let mut preview = DiffPreview::new(summary, None, None);
    assert_eq!(
        preview.focused_path.as_deref(),
        Some("docs/harness-audit.md")
    );
    assert!(preview.open_files.contains("docs/harness-audit.md"));

    preview.select_file("src/planning.rs".into());
    assert_eq!(preview.focused_path.as_deref(), Some("src/planning.rs"));
    assert_eq!(
        preview
            .open_files
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        vec!["src/planning.rs"]
    );

    preview.select_file("src/service.rs".into());
    assert_eq!(preview.focused_path.as_deref(), Some("src/service.rs"));
    assert_eq!(
        preview
            .open_files
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        vec!["src/service.rs"]
    );
}
