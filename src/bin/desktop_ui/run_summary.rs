use super::{Desktop, Reply, ReplyError, diff_view, files::Load, scroll, theme::*};
use gpui_kit::base::{Scrollbar, ScrollbarMode};
use gpui_kit::component::{Sizable, WindowExt, button::ButtonVariants};
use gpui_kit::{
    BoxShadow, ClipboardItem, Context, Div, Entity, FontWeight, SharedString, Stateful, Window,
    div, point, prelude::*, px, rgb, rgba,
};
use optimal::{
    presentation::diff::{self, RunEditFile, RunEditSummary, RunFileStatus},
    protocol::desktop::{Frame, Request, SessionKey, UndoPreview},
};
use std::collections::{BTreeSet, HashMap};

const COLLAPSED_FILES: usize = 3;
const SPLIT_PATCH_MAX_ROWS: usize = 36;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum DiffViewMode {
    #[default]
    Unified,
    SideBySide,
}

pub(super) struct DiffPreview {
    pub(super) run_id: i64,
    pub(super) digest: String,
    pub(super) summary: RunEditSummary,
    pub(super) patch: Load<String>,
    pub(super) open_files: BTreeSet<String>,
    pub(super) focused_path: Option<String>,
    pub(super) mode: DiffViewMode,
    pub(super) scroll: scroll::PaneScroll,
    pub(super) nav_scroll: scroll::PaneScroll,
}

impl DiffPreview {
    fn new(summary: RunEditSummary, focused_path: Option<String>, cached: Option<String>) -> Self {
        let focused_path = focused_path.or_else(|| summary.files.first().map(|f| f.path.clone()));
        let mut open_files = BTreeSet::new();
        if let Some(path) = &focused_path {
            open_files.insert(path.clone());
        }
        Self {
            run_id: summary.run_id,
            digest: summary.diff_artifact.clone(),
            summary,
            patch: match cached {
                Some(text) => Load::Ready(text),
                None => Load::Pending(1),
            },
            open_files,
            focused_path,
            mode: DiffViewMode::default(),
            scroll: scroll::PaneScroll::default(),
            nav_scroll: scroll::PaneScroll::default(),
        }
    }

    fn select_file(&mut self, path: String) {
        self.focused_path = Some(path.clone());
        self.open_files.clear();
        self.open_files.insert(path);
        self.scroll.wheel.cancel();
        self.scroll.handle.set_offset(point(px(0.), px(0.)));
    }
}

pub(super) fn edited_title(count: usize) -> String {
    if count == 1 {
        "Edited 1 file".to_owned()
    } else {
        format!("Edited {count} files")
    }
}

pub(super) fn file_status_badge(status: RunFileStatus) -> (&'static str, &'static str, u32, u32, u32) {
    match status {
        RunFileStatus::Created => ("Created", "C", 0x162b21ff, 0x28543eff, DIFF_ADD),
        RunFileStatus::Modified => ("Modified", "M", 0x1e2938ff, 0x2f4562ff, LINK_TEXT),
        RunFileStatus::Deleted => ("Deleted", "D", 0x361e22ff, 0x5c2c34ff, DIFF_DEL),
        RunFileStatus::Renamed => ("Renamed", "R", 0x2a2338ff, 0x4b3b68ff, GOLD),
    }
}

#[cfg(test)]
pub(super) fn undo_file_action(status: RunFileStatus) -> (&'static str, u32) {
    match status {
        RunFileStatus::Created => ("Delete", DIFF_DEL),
        RunFileStatus::Modified => ("Restore", LINK_TEXT),
        RunFileStatus::Deleted => ("Restore", DIFF_ADD),
        RunFileStatus::Renamed => ("Restore", GOLD),
    }
}

#[cfg(test)]
pub(super) fn undo_confirm_summary(summary: &RunEditSummary) -> String {
    let mut created = 0usize;
    let mut modified = 0usize;
    let mut deleted = 0usize;
    let mut renamed = 0usize;
    for file in &summary.files {
        match file.status {
            RunFileStatus::Created => created += 1,
            RunFileStatus::Modified => modified += 1,
            RunFileStatus::Deleted => deleted += 1,
            RunFileStatus::Renamed => renamed += 1,
        }
    }
    let mut parts = Vec::new();
    if modified > 0 {
        parts.push(format!(
            "restore {modified} modified {}",
            if modified == 1 { "file" } else { "files" }
        ));
    }
    if deleted > 0 {
        parts.push(format!(
            "restore {deleted} deleted {}",
            if deleted == 1 { "file" } else { "files" }
        ));
    }
    if renamed > 0 {
        parts.push(format!(
            "revert {renamed} renamed {}",
            if renamed == 1 { "file" } else { "files" }
        ));
    }
    if created > 0 {
        parts.push(format!(
            "delete {created} created {}",
            if created == 1 { "file" } else { "files" }
        ));
    }
    if parts.is_empty() {
        "Reverting will undo all changes made in this turn:".to_owned()
    } else {
        format!("This will {}:", parts.join(", "))
    }
}

pub(super) fn split_dir_and_name(path: &str) -> (&str, &str) {
    match path.rfind(['/', '\\']) {
        Some(index) => (&path[..=index], &path[index + 1..]),
        None => ("", path),
    }
}

fn path_label(path: &str, size: f32) -> Div {
    let (dir, name) = split_dir_and_name(path);
    let label = div()
        .min_w_0()
        .flex()
        .items_center()
        .overflow_hidden()
        .text_size(px(size))
        .line_height(px(18.));
    if dir.is_empty() {
        label.child(
            div()
                .min_w_0()
                .truncate()
                .text_color(rgb(TEXT))
                .child(name.to_owned()),
        )
    } else {
        label
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(rgb(DIM))
                    .child(dir.to_owned()),
            )
            .child(
                div()
                    .flex_none()
                    .text_color(rgb(TEXT))
                    .child(name.to_owned()),
            )
    }
}

fn diff_counts(added: usize, removed: usize) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(6.))
        .flex_none()
        .text_size(px(12.5))
        .line_height(px(16.))
        .font_weight(FontWeight::MEDIUM)
        .child(div().text_color(rgb(DIFF_ADD)).child(format!("+{added}")))
        .child(div().text_color(rgb(DIFF_DEL)).child(format!("-{removed}")))
}

impl Desktop {
    pub(super) fn toggle_run_diff_preview(
        &mut self,
        summary: RunEditSummary,
        focused_path: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if focused_path.is_none()
            && self
                .diff_preview
                .as_ref()
                .is_some_and(|preview| preview.run_id == summary.run_id)
        {
            self.close_run_diff_preview();
            cx.notify();
            return;
        }
        self.open_run_diff_preview(summary, focused_path, cx);
    }

    pub(super) fn open_run_diff_preview(
        &mut self,
        summary: RunEditSummary,
        focused_path: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if !self.files.is_preview_open() && self.diff_preview.is_none() && self.plan_preview.is_none() {
            self.motion.open_preview();
        }
        self.files.close_preview();
        self.close_plan_preview();
        let cached = self
            .diff_preview
            .as_ref()
            .filter(|preview| {
                preview.run_id == summary.run_id && preview.digest == summary.diff_artifact
            })
            .and_then(|preview| match &preview.patch {
                Load::Ready(text) => Some(text.clone()),
                _ => None,
            });
        let needs_load = cached.is_none();
        let digest = summary.diff_artifact.clone();
        let run_id = summary.run_id;
        self.diff_preview = Some(DiffPreview::new(summary, focused_path, cached));
        if needs_load && let Some(key) = self.selected.clone() {
            self.send(
                Request::Artifact {
                    digest: digest.clone(),
                },
                Reply::RunDiffArtifact(key, run_id, digest),
            );
        }
        cx.notify();
    }

    pub(super) fn close_run_diff_preview(&mut self) {
        if let Some(preview) = self.diff_preview.take() {
            preview.scroll.wheel.cancel();
            preview.nav_scroll.wheel.cancel();
        }
    }

    pub(super) fn apply_run_diff_artifact(
        &mut self,
        key: &SessionKey,
        run_id: i64,
        digest: &str,
        result: Result<Frame, ReplyError>,
    ) {
        if self.selected.as_ref() != Some(key) {
            return;
        }
        let Some(preview) = &mut self.diff_preview else {
            return;
        };
        if preview.run_id != run_id || preview.digest != digest {
            return;
        }
        preview.patch = match result {
            Ok(Frame::Artifact { text }) => Load::Ready(text),
            Ok(_) => Load::Failed("The service returned an unexpected patch response.".into()),
            Err(error) => Load::Failed(error.message),
        };
    }

    pub(super) fn request_undo_preview(&mut self, run_id: i64, cx: &mut Context<Self>) {
        if self.undoing_run.is_some() || self.transcript.activity.active || self.submitting {
            return;
        }
        let Some(key) = self.selected.clone() else {
            return;
        };
        self.notice = None;
        self.send(
            Request::UndoPreview {
                key: key.clone(),
                run_id,
            },
            Reply::UndoPreview(key, run_id),
        );
        cx.notify();
    }

    pub(super) fn open_undo_preview_dialog(
        &mut self,
        key: &SessionKey,
        run_id: i64,
        result: Result<Frame, ReplyError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected.as_ref() != Some(key) {
            return;
        }
        let preview = match result {
            Ok(Frame::UndoPreview { preview }) if preview.target_run_id == run_id => preview,
            Ok(_) => {
                self.notice = Some("Unexpected response while planning undo.".into());
                return;
            }
            Err(error) => {
                self.notice = Some(error.message);
                return;
            }
        };
        self.show_undo_dialog(preview, window, cx);
    }

    fn show_undo_dialog(
        &self,
        preview: UndoPreview,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.undoing_run.is_some() || self.transcript.activity.active || self.submitting {
            return;
        }
        let turn_count = preview.turns.len();
        let subsequent = turn_count.saturating_sub(1);
        let file_count = preview.files.len();
        let has_conflicts = !preview.conflicts.is_empty();
        let title = if turn_count > 1 {
            format!("Revert {turn_count} turns ({file_count} files)?")
        } else if file_count == 1 {
            "Revert 1 edited file?".to_owned()
        } else {
            format!("Revert {file_count} edited files?")
        };
        let description = if subsequent > 0 {
            format!(
                "Reverting this checkpoint will also undo {subsequent} subsequent {} across {file_count} {}:",
                if subsequent == 1 { "turn" } else { "turns" },
                if file_count == 1 { "file" } else { "files" },
            )
        } else {
            format!(
                "This will revert changes to {file_count} {}:",
                if file_count == 1 { "file" } else { "files" },
            )
        };
        let action_label = if turn_count > 1 {
            format!("Revert {turn_count} turns")
        } else if file_count == 1 {
            "Revert file".to_owned()
        } else {
            "Revert files".to_owned()
        };
        let run_id = preview.target_run_id;
        let view = cx.weak_entity();
        window.defer(cx, move |window, app| {
            window.open_dialog(app, move |dialog, _, _| {
                let preview = preview.clone();
                let view = view.clone();
                let list = div()
                    .id("undo-confirm-file-list")
                    .w_full()
                    .max_h(px(220.))
                    .overflow_y_scroll()
                    .rounded(px(8.))
                    .bg(rgba(PANEL))
                    .border_1()
                    .border_color(rgba(LINE))
                    .p(px(6.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .children(preview.files.iter().enumerate().map(|(ix, file)| {
                        let (verb, verb_color) = match file.action.as_str() {
                            "delete" => ("Delete", DIFF_DEL),
                            "rename_back" => ("Rename back", GOLD),
                            _ => ("Restore", LINK_TEXT),
                        };
                        let display_path = if let Some(old_path) = &file.old_path {
                            format!("{old_path} -> {}", file.path)
                        } else {
                            file.path.clone()
                        };
                        let (dir, name) = split_dir_and_name(&display_path);
                        let dir_text = dir.to_owned();
                        let name_text = name.to_owned();
                        div()
                            .id(("undo-confirm-file", ix))
                            .w_full()
                            .px(px(8.))
                            .py(px(5.))
                            .rounded(px(6.))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(10.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .flex_none()
                                            .px(px(6.))
                                            .py(px(2.))
                                            .rounded(px(5.))
                                            .bg(rgba(CARD))
                                            .border_1()
                                            .border_color(rgba(LINE))
                                            .text_size(px(11.))
                                            .line_height(px(14.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(verb_color))
                                            .child(verb),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_size(px(12.5))
                                            .line_height(px(18.))
                                            .when(!dir_text.is_empty(), |row| {
                                                row.child(div().text_color(rgb(MUTED)).child(dir_text))
                                            })
                                            .child(
                                                div()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(rgb(TEXT))
                                                    .truncate()
                                                    .child(name_text),
                                            ),
                                    ),
                            )
                            .child(diff_counts(file.added, file.removed))
                    }));

                let conflict_box = (!preview.conflicts.is_empty()).then(|| {
                    div()
                        .w_full()
                        .rounded(px(8.))
                        .bg(rgba(WARNING_SURFACE))
                        .border_1()
                        .border_color(rgba(WARNING_BORDER))
                        .p(px(10.))
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(DANGER))
                                .child("External modification conflict detected"),
                        )
                        .children(preview.conflicts.iter().map(|conflict| {
                            div()
                                .text_size(px(12.))
                                .text_color(rgb(TEXT))
                                .child(format!("{}: {}", conflict.path, conflict.reason))
                        }))
                });

                dialog
                    .title(title.clone())
                    .centered()
                    .width(px(480.))
                    .close_button(false)
                    .bg(rgba(0x1a1a1cf5))
                    .border_1()
                    .border_color(rgba(LINE))
                    .shadow(vec![BoxShadow {
                        color: rgba(0x000000cc).into(),
                        offset: point(px(0.), px(14.)),
                        blur_radius: px(32.),
                        spread_radius: px(4.),
                        inset: false,
                    }])
                    .on_ok(|_, _, _| false)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(10.))
                            .child(muted(description.clone()))
                            .when_some(conflict_box, |body, box_el| body.child(box_el))
                            .child(list),
                    )
                    .footer(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(button("cancel-undo-run", "Cancel").small().on_click(
                                |_, window, app| {
                                    window.close_dialog(app);
                                },
                            ))
                            .when(!has_conflicts, |footer| {
                                footer.child(
                                    button("confirm-undo-run", action_label.clone())
                                        .danger()
                                        .small()
                                        .on_click(move |_, window, app| {
                                            let _ = view.update(app, |this, cx| {
                                                this.request_undo_run(run_id, cx);
                                            });
                                            window.close_dialog(app);
                                        }),
                                )
                            }),
                    )
            });
        });
    }

    pub(super) fn request_undo_run(&mut self, run_id: i64, cx: &mut Context<Self>) {
        if self.undoing_run.is_some() || self.transcript.activity.active || self.submitting {
            return;
        }
        let Some(key) = self.selected.clone() else {
            return;
        };
        self.undoing_run = Some(run_id);
        self.notice = None;
        self.send(
            Request::UndoRun {
                key: key.clone(),
                run_id,
            },
            Reply::UndoRun(key, run_id),
        );
        cx.notify();
    }

    pub(super) fn apply_undo_run_reply(
        &mut self,
        key: &SessionKey,
        run_id: i64,
        result: Result<Frame, ReplyError>,
    ) {
        if self.undoing_run == Some(run_id) {
            self.undoing_run = None;
        }
        if self.selected.as_ref() != Some(key) {
            return;
        }
        match result {
            Ok(Frame::RunUndone {
                run_id: undone_id,
                reverted_run_ids,
            }) if undone_id == run_id => {
                let ids: Vec<i64> = if reverted_run_ids.is_empty() {
                    vec![undone_id]
                } else {
                    reverted_run_ids
                };
                for id in &ids {
                    if let Some(summary) = self.transcript.run_summaries.get_mut(id) {
                        summary.undone = true;
                    }
                    if let Some(summary) = &mut self.transcript.latest_run_summary
                        && summary.run_id == *id
                    {
                        summary.undone = true;
                    }
                    if self
                        .diff_preview
                        .as_ref()
                        .is_some_and(|preview| preview.run_id == *id)
                    {
                        self.close_run_diff_preview();
                    }
                }
                if self.right_pane == super::RightPane::Files {
                    self.load_workspace_root();
                }
            }
            Ok(_) => self.notice = Some("Unexpected response when undoing changes.".into()),
            Err(error) => self.notice = Some(error.message),
        }
    }

    pub(super) fn run_edit_summary_card(
        &self,
        summary: &RunEditSummary,
        entity: &Entity<Self>,
        compact: bool,
    ) -> Div {
        let run_id = summary.run_id;
        let total_files = summary.files.len();
        let expanded = self.expanded_run_summaries.contains(&run_id);
        let visible_count = if expanded {
            total_files
        } else {
            total_files.min(COLLAPSED_FILES)
        };
        let remaining = total_files.saturating_sub(COLLAPSED_FILES);
        let undoing = self.undoing_run == Some(run_id);
        let locked = undoing || summary.undone || self.submitting || self.transcript.activity.active;
        let viewing = self
            .diff_preview
            .as_ref()
            .is_some_and(|preview| preview.run_id == run_id);
        let summary_for_view = summary.clone();

        let rows: Vec<Stateful<Div>> = summary
            .files
            .iter()
            .take(visible_count)
            .enumerate()
            .map(|(index, file)| self.summary_file_row(index, file, summary, entity))
            .collect();

        let file_list = if expanded && visible_count > 6 {
            let scrollable = self.run_summary_scroll.vertical(
                div()
                    .id(SharedString::from(format!("run-summary-files-scroll-{run_id}")))
                    .max_h(px(238.))
                    .w_full()
                    .flex()
                    .flex_col()
                    .children(rows),
            );
            scroll::isolate(
                div()
                    .relative()
                    .w_full()
                    .child(scrollable)
                    .child(
                        Scrollbar::new(&self.run_summary_scroll.handle)
                            .id(SharedString::from(format!("run-summary-scrollbar-{run_id}")))
                            .mode(ScrollbarMode::Always),
                    ),
            )
        } else {
            div()
                .w_full()
                .flex()
                .flex_col()
                .children(rows)
                .into_any_element()
        };

        let status_pill = if summary.undone {
            Some(("Undone", SUMMARY_BADGE, SUMMARY_BADGE_BORDER, MUTED))
        } else {
            match summary.status.as_deref() {
                Some("cancelled") => Some(("Cancelled", WARNING_SURFACE, WARNING_BORDER, GOLD)),
                Some("interrupted") => Some(("Interrupted", WARNING_SURFACE, WARNING_BORDER, GOLD)),
                Some("failed") => Some(("Failed", 0x361e22ff, 0x5c2c34ff, DIFF_DEL)),
                Some("limit_reached" | "truncated") => {
                    Some(("Partial", WARNING_SURFACE, WARNING_BORDER, GOLD))
                }
                _ => None,
            }
        };

        div()
            .w_full()
            .rounded(px(12.))
            .border_1()
            .border_color(rgba(LINE))
            .bg(rgba(SUMMARY_SURFACE))
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                div()
                    .w_full()
                    .px(px(14.))
                    .py(px(11.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(12.))
                            .min_w_0()
                            .child(
                                div()
                                    .size(px(34.))
                                    .flex_none()
                                    .rounded(px(9.))
                                    .bg(rgba(SUMMARY_BADGE))
                                    .border_1()
                                    .border_color(rgba(SUMMARY_BADGE_BORDER))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(icon(FILE_DIFF, 17.).text_color(rgb(TEXT))),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.))
                                    .min_w_0()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(8.))
                                            .min_w_0()
                                            .child(
                                                div()
                                                    .text_size(px(13.5))
                                                    .line_height(px(18.))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(TEXT))
                                                    .truncate()
                                                    .child(edited_title(total_files)),
                                            )
                                            .when_some(status_pill, |row, (text, bg, border, fg)| {
                                                row.child(
                                                    div()
                                                        .px(px(7.))
                                                        .py(px(1.))
                                                        .rounded(px(99.))
                                                        .bg(rgba(bg))
                                                        .border_1()
                                                        .border_color(rgba(border))
                                                        .text_size(px(11.))
                                                        .line_height(px(14.))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(rgb(fg))
                                                        .child(text),
                                                )
                                            }),
                                    )
                                    .child(diff_counts(
                                        summary.total_added,
                                        summary.total_removed,
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(if compact { 6. } else { 8. }))
                            .flex_none()
                            .child({
                                let handle = entity.clone();
                                div()
                                    .id(SharedString::from(format!("run-summary-undo-{run_id}")))
                                    .h(px(30.))
                                    .px(px(10.))
                                    .rounded(px(8.))
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .text_size(px(13.))
                                    .line_height(px(18.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(TEXT))
                                    .when(locked, |btn| btn.opacity(0.45))
                                    .when(!locked, |btn| {
                                        btn.cursor_pointer()
                                            .hover(|style| style.bg(rgba(HOVER)))
                                            .active(|style| style.bg(rgba(PRESSED)))
                                            .on_click(move |_, _, app| {
                                                handle.update(app, |this, cx| {
                                                    this.request_undo_preview(run_id, cx);
                                                });
                                            })
                                    })
                                    .child(if undoing {
                                        "Undoing…"
                                    } else if summary.undone {
                                        "Undone"
                                    } else {
                                        "Undo"
                                    })
                                    .child(icon(UNDO, 14.).text_color(rgb(TEXT)))
                            })
                            .child({
                                let handle = entity.clone();
                                div()
                                    .id(SharedString::from(format!(
                                        "run-summary-view-changes-{run_id}"
                                    )))
                                    .h(px(30.))
                                    .px(px(12.))
                                    .rounded(px(10.))
                                    .bg(rgba(SUMMARY_BADGE))
                                    .border_1()
                                    .border_color(rgba(if viewing {
                                        FOCUS
                                    } else {
                                        SUMMARY_BADGE_BORDER
                                    }))
                                    .flex()
                                    .items_center()
                                    .text_size(px(13.))
                                    .line_height(px(18.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(TEXT))
                                    .cursor_pointer()
                                    .hover(|style| style.bg(rgba(HOVER)))
                                    .active(|style| style.bg(rgba(PRESSED)))
                                    .on_click(move |_, _, app| {
                                        let summary = summary_for_view.clone();
                                        handle.update(app, |this, cx| {
                                            this.toggle_run_diff_preview(summary, None, cx);
                                        });
                                    })
                                    .child("View changes")
                            }),
                    ),
            )
            .child(div().h(px(1.)).w_full().bg(rgba(LINE)))
            .child(file_list)
            .when(remaining > 0, |card| {
                let handle = entity.clone();
                card.child(div().h(px(1.)).w_full().bg(rgba(LINE))).child(
                    div()
                        .id(SharedString::from(format!(
                            "run-summary-toggle-more-{run_id}"
                        )))
                        .h(px(36.))
                        .w_full()
                        .px(px(14.))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .cursor_pointer()
                        .hover(|style| style.bg(rgba(NAV_HOVER)))
                        .text_size(px(13.))
                        .line_height(px(18.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(TEXT))
                        .on_click(move |_, _, app| {
                            handle.update(app, |this, cx| {
                                if !this.expanded_run_summaries.remove(&run_id) {
                                    this.expanded_run_summaries.insert(run_id);
                                }
                                cx.notify();
                            });
                        })
                        .child(if expanded {
                            "Show fewer files".to_owned()
                        } else {
                            format!(
                                "Show {remaining} more {}",
                                if remaining == 1 { "file" } else { "files" }
                            )
                        })
                        .child(
                            icon(if expanded { CHEVRON_UP } else { DOWN }, 14.)
                                .text_color(rgb(MUTED)),
                        ),
                )
            })
    }

    fn summary_file_row(
        &self,
        index: usize,
        file: &RunEditFile,
        summary: &RunEditSummary,
        entity: &Entity<Self>,
    ) -> Stateful<Div> {
        let summary_clone = summary.clone();
        let file_path = file.path.clone();
        let handle = entity.clone();
        let run_id = summary.run_id;
        let (_, short_badge, badge_bg, badge_border, badge_fg) = file_status_badge(file.status);
        let display = if let Some(old_path) = &file.old_path {
            format!("{old_path} -> {}", file.path)
        } else {
            file.path.clone()
        };
        div()
            .id(SharedString::from(format!(
                "run-summary-file-{run_id}-{index}"
            )))
            .h(px(34.))
            .flex_none()
            .w_full()
            .px(px(14.))
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .cursor_pointer()
            .hover(|style| style.bg(rgba(NAV_HOVER)))
            .on_click(move |_, _, app| {
                let summary = summary_clone.clone();
                let path = file_path.clone();
                handle.update(app, |this, cx| {
                    this.open_run_diff_preview(summary, Some(path), cx);
                });
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .min_w_0()
                    .flex_1()
                    .child(
                        div()
                            .w(px(18.))
                            .h(px(18.))
                            .flex_none()
                            .rounded(px(4.))
                            .bg(rgba(badge_bg))
                            .border_1()
                            .border_color(rgba(badge_border))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(badge_fg))
                            .child(short_badge),
                    )
                    .child(path_label(&display, 13.)),
            )
            .child(diff_counts(file.added, file.removed))
    }

    pub(super) fn run_diff_preview(&self, cx: &mut Context<Self>) -> Option<Div> {
        let preview = self.diff_preview.as_ref()?;
        let summary = &preview.summary;
        let run_id = preview.run_id;
        let mode = preview.mode;
        let undoing = self.undoing_run == Some(run_id);
        let locked = undoing || summary.undone || self.submitting || self.transcript.activity.active;

        let body = match &preview.patch {
            Load::Pending(_) => {
                div()
                    .p_4()
                    .child(skeleton_stack(&[280., 220., 340., 190., 260.], 12., 10.))
            }
            Load::Failed(message) => div().p_4().child(muted(message.clone()).text_color(rgb(DANGER))),
            Load::Ready(patch) => {
                let mut by_path: HashMap<String, &str> = HashMap::new();
                for section in diff::file_patches(patch) {
                    if let Some(file_summary) = diff::summarize(
                        &serde_json::json!({ "result": { "staged": section } }),
                        1,
                    )
                    .files
                    .into_iter()
                    .next()
                    {
                        by_path.insert(file_summary.path, section);
                    }
                }
                let multi_file = summary.files.len() > 1;
                let active_path = preview
                    .focused_path
                    .as_deref()
                    .or_else(|| summary.files.first().map(|f| f.path.as_str()));
                div()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .children(
                        summary
                            .files
                            .iter()
                            .enumerate()
                            .filter(|(_, file)| !multi_file || active_path == Some(file.path.as_str()))
                            .map(|(index, file)| {
                        let open = multi_file || preview.open_files.contains(&file.path);
                        let is_focused = preview.focused_path.as_deref() == Some(&file.path);
                        let path_for_toggle = file.path.clone();
                        let section = by_path.get(&file.path).copied();
                        let card_id = format!("split-diff-{run_id}-{index}");
                        let (status_label, _, badge_bg, badge_border, badge_fg) =
                            file_status_badge(file.status);
                        let display = if let Some(old_path) = &file.old_path {
                            format!("{old_path} -> {}", file.path)
                        } else {
                            file.path.clone()
                        };
                        div()
                            .w_full()
                            .min_w_0()
                            .overflow_hidden()
                            .rounded(px(8.))
                            .border_1()
                            .border_color(rgba(if is_focused { FOCUS } else { LINE }))
                            .bg(rgba(PANEL))
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .bg(rgba(CARD))
                                    .px_2()
                                    .py_1()
                                    .child(
                                        div()
                                            .id(SharedString::from(format!("{card_id}-toggle")))
                                            .flex_1()
                                            .min_w_0()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .when(!multi_file, |header| {
                                                header.cursor_pointer().on_click(cx.listener(
                                                    move |this, _, _, cx| {
                                                        if let Some(preview) = &mut this.diff_preview
                                                        {
                                                            if !preview
                                                                .open_files
                                                                .remove(&path_for_toggle)
                                                            {
                                                                preview
                                                                    .open_files
                                                                    .insert(path_for_toggle.clone());
                                                            }
                                                            preview.focused_path =
                                                                Some(path_for_toggle.clone());
                                                            cx.notify();
                                                        }
                                                    },
                                                ))
                                            })
                                            .when(!multi_file, |header| {
                                                header.child(
                                                    icon(if open { DOWN } else { RIGHT }, 12.)
                                                        .text_color(rgb(MUTED)),
                                                )
                                            })
                                            .child(
                                                div()
                                                    .flex_none()
                                                    .px(px(6.))
                                                    .py(px(1.))
                                                    .rounded(px(99.))
                                                    .bg(rgba(badge_bg))
                                                    .border_1()
                                                    .border_color(rgba(badge_border))
                                                    .text_size(px(10.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(rgb(badge_fg))
                                                    .child(status_label),
                                            )
                                            .child(path_label(&display, 13.)),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .flex_none()
                                            .child(diff_counts(file.added, file.removed))
                                            .when_some(section, |header, patch_text| {
                                                let copy_text = patch_text.to_owned();
                                                header.child(
                                                    icon_button(
                                                        SharedString::from(format!("{card_id}-copy")),
                                                        COPY,
                                                        "Copy file patch",
                                                    )
                                                    .small()
                                                    .on_click(move |_, _, app| {
                                                        app.write_to_clipboard(
                                                            ClipboardItem::new_string(copy_text.clone()),
                                                        );
                                                    }),
                                                )
                                            }),
                                    ),
                            )
                            .when(open, |card| {
                                if let Some(patch_text) = section {
                                    if mode == DiffViewMode::SideBySide {
                                        card.child(diff_view::side_by_side_body(
                                            card_id.into(),
                                            file.path.clone().into(),
                                            patch_text.to_owned().into(),
                                            SPLIT_PATCH_MAX_ROWS,
                                        ))
                                    } else {
                                        card.child(diff_view::patch_body(
                                            card_id.into(),
                                            file.path.clone().into(),
                                            patch_text.to_owned().into(),
                                            SPLIT_PATCH_MAX_ROWS,
                                        ))
                                    }
                                } else {
                                    card.child(
                                        muted("Diff preview unavailable for this file.")
                                            .px_3()
                                            .py_2(),
                                    )
                                }
                            })
                    }))
            }
        };

        let file_nav = (summary.files.len() > 1).then(|| {
            let nav_rows = div()
                .id("run-diff-nav-scroll")
                .w_full()
                .flex_1()
                .min_h_0()
                .p_2()
                .pr(px(12.))
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    muted("Changed files")
                        .flex_none()
                        .px_2()
                        .pb_1(),
                )
                .children(summary.files.iter().enumerate().map(|(ix, file)| {
                    let selected = preview.focused_path.as_deref() == Some(&file.path);
                    let target_path = file.path.clone();
                    let (_, short_badge, badge_bg, badge_border, badge_fg) =
                        file_status_badge(file.status);
                    let (_, filename) = split_dir_and_name(&file.path);
                    div()
                        .id(("run-diff-nav-file", ix))
                        .flex_none()
                        .w_full()
                        .px(px(8.))
                        .py(px(6.))
                        .rounded(px(6.))
                        .bg(rgba(if selected { NAV_SELECTED } else { 0x00000000 }))
                        .hover(|s| s.bg(rgba(NAV_HOVER)))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(preview) = &mut this.diff_preview {
                                preview.select_file(target_path.clone());
                                cx.notify();
                            }
                        }))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .min_w_0()
                                .flex_1()
                                .child(
                                    div()
                                        .w(px(16.))
                                        .h(px(16.))
                                        .flex_none()
                                        .rounded(px(4.))
                                        .bg(rgba(badge_bg))
                                        .border_1()
                                        .border_color(rgba(badge_border))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_size(px(10.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(badge_fg))
                                        .child(short_badge),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(rgb(TEXT))
                                        .truncate()
                                        .child(filename.to_owned()),
                                ),
                        )
                        .child(diff_counts(file.added, file.removed))
                }));
            div()
                .relative()
                .w(px(210.))
                .flex_none()
                .h_full()
                .min_h_0()
                .flex()
                .flex_col()
                .border_r_1()
                .border_color(rgba(LINE))
                .bg(rgba(PANEL))
                .child(preview.nav_scroll.vertical(nav_rows))
                .child(
                    Scrollbar::new(&preview.nav_scroll.handle)
                        .id("run-diff-nav-scrollbar")
                        .mode(ScrollbarMode::Always),
                )
        });

        Some(
            div()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .flex()
                .flex_col()
                .rounded(px(SURFACE_RADIUS))
                .overflow_hidden()
                .bg(rgb(WORKSPACE))
                .child(
                    div()
                        .h(px(53.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_between()
                        .px_3()
                        .border_b_1()
                        .border_color(rgba(LINE))
                        .child(
                            div()
                                .flex()
                                .min_w_0()
                                .items_center()
                                .gap_2()
                                .child(icon(FILE_DIFF, 15.).text_color(rgb(ACCENT)))
                                .child(title(edited_title(summary.files.len())).min_w_0().truncate())
                                .child(diff_counts(summary.total_added, summary.total_removed)),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .flex_none()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .rounded(px(7.))
                                        .border_1()
                                        .border_color(rgba(LINE))
                                        .bg(rgba(PANEL))
                                        .p(px(2.))
                                        .child(
                                            div()
                                                .id("diff-mode-unified")
                                                .px(px(8.))
                                                .py(px(3.))
                                                .rounded(px(5.))
                                                .cursor_pointer()
                                                .text_size(px(12.))
                                                .font_weight(FontWeight::MEDIUM)
                                                .bg(rgba(if mode == DiffViewMode::Unified {
                                                    SELECTED
                                                } else {
                                                    0x00000000
                                                }))
                                                .text_color(rgb(if mode == DiffViewMode::Unified {
                                                    TEXT
                                                } else {
                                                    MUTED
                                                }))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    if let Some(preview) = &mut this.diff_preview {
                                                        preview.mode = DiffViewMode::Unified;
                                                        cx.notify();
                                                    }
                                                }))
                                                .child("Unified"),
                                        )
                                        .child(
                                            div()
                                                .id("diff-mode-sbs")
                                                .px(px(8.))
                                                .py(px(3.))
                                                .rounded(px(5.))
                                                .cursor_pointer()
                                                .text_size(px(12.))
                                                .font_weight(FontWeight::MEDIUM)
                                                .bg(rgba(if mode == DiffViewMode::SideBySide {
                                                    SELECTED
                                                } else {
                                                    0x00000000
                                                }))
                                                .text_color(rgb(if mode == DiffViewMode::SideBySide {
                                                    TEXT
                                                } else {
                                                    MUTED
                                                }))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    if let Some(preview) = &mut this.diff_preview {
                                                        preview.mode = DiffViewMode::SideBySide;
                                                        cx.notify();
                                                    }
                                                }))
                                                .child("Side by side"),
                                        ),
                                )
                                .when(!summary.undone, |bar| {
                                    bar.child(
                                        div()
                                            .id("split-diff-undo")
                                            .h(px(28.))
                                            .px(px(9.))
                                            .rounded(px(7.))
                                            .flex()
                                            .items_center()
                                            .gap(px(5.))
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(TEXT))
                                            .when(locked, |btn| btn.opacity(0.5))
                                            .when(!locked, |btn| {
                                                btn.cursor_pointer()
                                                    .hover(|s| s.bg(rgba(HOVER)))
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.request_undo_preview(run_id, cx);
                                                    }))
                                            })
                                            .child(if undoing { "Undoing…" } else { "Undo" })
                                            .child(icon(UNDO, 13.).text_color(rgb(TEXT))),
                                    )
                                })
                                .child(icon_button(
                                    "close-run-diff",
                                    CLOSE,
                                    "Close changes preview",
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.close_run_diff_preview();
                                    cx.notify();
                                }))),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .min_w_0()
                        .flex()
                        .when_some(file_nav, |row, nav| row.child(nav))
                        .child(preview.scroll.vertical(
                            div()
                                .id("run-diff-preview-scroll")
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .min_w_0()
                                .child(body),
                        )),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_directory_prefix_and_filename() {
        assert_eq!(split_dir_and_name("README.md"), ("", "README.md"));
        assert_eq!(
            split_dir_and_name("docs/architecture.md"),
            ("docs/", "architecture.md")
        );
        assert_eq!(
            split_dir_and_name("src/bin/desktop_ui/view.rs"),
            ("src/bin/desktop_ui/", "view.rs")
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
            preview.open_files.iter().map(String::as_str).collect::<Vec<_>>(),
            vec!["src/planning.rs"]
        );

        preview.select_file("src/service.rs".into());
        assert_eq!(preview.focused_path.as_deref(), Some("src/service.rs"));
        assert_eq!(
            preview.open_files.iter().map(String::as_str).collect::<Vec<_>>(),
            vec!["src/service.rs"]
        );
    }
}
