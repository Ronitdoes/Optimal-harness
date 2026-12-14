use super::{
    patch::display_lines,
    side_by_side::{SbsDisplayRow, sbs_display_lines},
    *,
};

#[test]
fn expansion_is_opt_in_and_scoped_to_each_git_stage() {
    let staged = FileKey(Source::Staged, 0);
    let unstaged = FileKey(Source::Unstaged, 0);
    let mut state = Cards::default();
    assert!(!state.snapshot_open);
    assert!(state.apply(Action::ToggleSnapshot));
    assert!(state.snapshot_open);
    assert!(!state.apply(Action::ToggleSnapshot));
    assert!(!state.snapshot_open);
    assert!(state.open.is_empty());
    assert_eq!(state.limit(), FILE_PAGE);
    assert!(state.apply(Action::Toggle(staged)));
    assert!(state.open.contains(&staged));
    assert!(!state.open.contains(&unstaged));
    assert!(!state.apply(Action::Toggle(staged)));
    assert!(state.open.is_empty());
    assert!(state.apply(Action::More));
    assert_eq!(state.limit(), 2 * FILE_PAGE);
}

#[test]
fn display_highlights_changed_unicode_after_tabs_without_losing_syntax() {
    let (rows, raw) = display_lines(
        "fixture.rs",
        "@@ -1 +1 @@\n-\tlet x = \"字\";\n+\tlet x = \"🐈\";\n",
    );
    assert!(!raw);
    for (row, expected) in rows[1..].iter().zip(["字", "🐈"]) {
        assert!(row.text.starts_with("    let"));
        let (range, style) = row
            .highlights
            .iter()
            .find(|(_, style)| style.background_color.is_some())
            .unwrap();
        assert_eq!(&row.text[range.clone()], expected);
        assert!(style.color.is_some());
        assert!(style.background_color.unwrap().a < 0.5);
    }
    let (rows, raw) = display_lines("fixture.rs", "@@ -1,2 +1,2 @@\n-captured\n+partial");
    assert!(raw);
    assert_eq!(rows[2].text, "+partial");
    assert!(rows[2].new.is_none());

    let (rows, raw) = display_lines(
        "docs/audit.md",
        "--- /dev/null\n+++ b/docs/audit.md\n@@ -0,0 +1,1 @@\n+# Title\n",
    );
    assert!(!raw);
    assert!(
        rows.iter()
            .all(|row| !row.text.starts_with("--- ") && !row.text.starts_with("+++ "))
    );
    assert_eq!(rows[0].kind, Kind::Hunk);

    let (sbs_rows, raw) = sbs_display_lines(
        "fixture.rs",
        "@@ -1 +1 @@\n-\tlet x = \"字\";\n+\tlet x = \"🐈\";\n",
    );
    assert!(!raw);
    assert!(matches!(sbs_rows[0], SbsDisplayRow::Hunk(_)));
    assert!(matches!(
        sbs_rows[1],
        SbsDisplayRow::Pair {
            left: Some(_),
            right: Some(_),
        }
    ));
}
