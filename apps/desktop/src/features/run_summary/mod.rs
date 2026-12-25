mod render;
#[cfg(test)]
mod tests;
mod undo;

use crate::app::{Desktop, Reply, ReplyError, diff_view, files::Load, scroll, theme::*};
use gpui_kit::base::{Scrollbar, ScrollbarMode};
use gpui_kit::component::{Sizable, WindowExt, button::ButtonVariants};
use gpui_kit::{
    BoxShadow, ClipboardItem, Context, Div, Entity, FontWeight, SharedString, Stateful, Window,
    div, point, prelude::*, px, rgb, rgba,
};
use optimal_core::presentation::diff::{self, RunEditFile, RunEditSummary, RunFileStatus};
use optimal_runtime::protocol::desktop::{
    Frame, Request, RevertPreview, SessionKey, UndoConflict, UndoFileAction, UndoPreview,
};
use std::collections::{BTreeMap, BTreeSet, HashMap};

const COLLAPSED_FILES: usize = 3;
const SPLIT_PATCH_MAX_ROWS: usize = 36;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum DiffViewMode {
    #[default]
    Unified,
    SideBySide,
}

pub(crate) struct DiffPreview {
    pub(crate) run_id: i64,
    pub(crate) digest: String,
    pub(crate) summary: RunEditSummary,
    pub(crate) patch: Load<String>,
    pub(crate) open_files: BTreeSet<String>,
    pub(crate) focused_path: Option<String>,
    pub(crate) mode: DiffViewMode,
    pub(crate) scroll: scroll::PaneScroll,
    pub(crate) nav_scroll: scroll::PaneScroll,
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

pub(crate) fn should_close_diff_preview(
    run_id: i64,
    run_summaries: &BTreeMap<i64, RunEditSummary>,
    latest_run_summary: Option<&RunEditSummary>,
) -> bool {
    run_summaries
        .get(&run_id)
        .is_some_and(|summary| summary.undone)
        || latest_run_summary.is_some_and(|summary| summary.run_id == run_id && summary.undone)
}

pub(crate) fn edited_title(count: usize) -> String {
    if count == 1 {
        "Edited 1 file".to_owned()
    } else {
        format!("Edited {count} files")
    }
}

pub(crate) fn file_status_badge(
    status: RunFileStatus,
) -> (&'static str, &'static str, u32, u32, u32) {
    match status {
        RunFileStatus::Created => ("Created", "C", 0x162b21ff, 0x28543eff, DIFF_ADD),
        RunFileStatus::Modified => ("Modified", "M", 0x1e2938ff, 0x2f4562ff, LINK_TEXT),
        RunFileStatus::Deleted => ("Deleted", "D", 0x361e22ff, 0x5c2c34ff, DIFF_DEL),
        RunFileStatus::Renamed => ("Renamed", "R", 0x2a2338ff, 0x4b3b68ff, GOLD),
    }
}

pub(crate) fn split_dir_and_name(path: &str) -> (&str, &str) {
    match path.rfind(['/', '\\']) {
        Some(index) => (&path[..=index], &path[index + 1..]),
        None => ("", path),
    }
}

pub(super) fn path_label(path: &str, size: f32) -> Div {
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

pub(super) fn diff_counts(added: usize, removed: usize) -> Div {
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
