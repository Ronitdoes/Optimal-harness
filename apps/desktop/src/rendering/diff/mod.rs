mod patch;
mod side_by_side;
#[cfg(test)]
mod tests;

pub(crate) use patch::patch_body;
pub(crate) use side_by_side::side_by_side_body;

use crate::app::{
    Desktop, Reply, ReplyError,
    files::{code_highlighter, highlight_code_line, source_syntax},
    motion::{HeightCache, MotionKey, TranscriptMotion, collapsible, rotating_chevron},
    run_summary::split_dir_and_name,
    scroll,
    theme::*,
};
use gpui_kit::{
    App, ClipboardItem, Div, Entity, FontWeight, HighlightStyle, IntoElement,
    ListHorizontalSizingBehavior, RenderOnce, SharedString, UniformListScrollHandle, ViewElement,
    Window,
    base::{Scrollbar, ScrollbarMode, SelectableText},
    component::{Sizable, tooltip::Tooltip},
    div,
    prelude::*,
    px, rgb, rgba, uniform_list,
};
use optimal_core::{
    model::Content,
    presentation::diff::{
        self, FILE_PAGE, FileSummary, Kind, SideBySideRow, Source, side_by_side_rows,
    },
};
use optimal_runtime::protocol::desktop::{Frame, Request, TranscriptItem};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    rc::Rc,
};

const MAX_DETAIL_BYTES: usize = 16 * 1024 * 1024;
pub(super) const ROW_HEIGHT: f32 = 22.;
const VIEW_ROWS: usize = 14;
pub(super) const ADD_ROW: u32 = 0x162b21ff;
pub(super) const REMOVE_ROW: u32 = 0x361e22ff;
pub(super) const ADD_TEXT: u32 = 0x4cd98eff;
pub(super) const REMOVE_TEXT: u32 = 0xff7b87ff;
pub(super) const ADD_WORD_BG: u32 = 0x2ea0433d;
pub(super) const REMOVE_WORD_BG: u32 = 0xff7b8738;
pub(super) const HUNK_ROW: u32 = 0x202632ff;
pub(super) const HUNK_TEXT: u32 = 0x82b4ffff;

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
struct FileKey(Source, usize);

#[derive(Default)]
struct Cards {
    snapshot_open: bool,
    open: HashSet<FileKey>,
    more: usize,
}

#[derive(Clone, Copy)]
enum Action {
    ToggleSnapshot,
    Toggle(FileKey),
    More,
    Load,
}

impl Cards {
    fn limit(&self) -> usize {
        FILE_PAGE + self.more
    }

    fn apply(&mut self, action: Action) -> bool {
        match action {
            Action::ToggleSnapshot => {
                self.snapshot_open = !self.snapshot_open;
                self.snapshot_open
            }
            Action::Toggle(key) => {
                if self.open.remove(&key) {
                    false
                } else {
                    self.open.insert(key);
                    true
                }
            }
            Action::More => {
                self.more += FILE_PAGE;
                true
            }
            Action::Load => true,
        }
    }
}

enum Detail {
    Loading,
    Ready(Box<TranscriptItem>),
    Failed(String),
}

#[derive(Default)]
pub(crate) struct InlineDiffs {
    cards: HashMap<(i64, usize), Cards>,
    details: HashMap<i64, Detail>,
}

impl InlineDiffs {
    pub(crate) fn retain(&mut self, items: &[TranscriptItem]) {
        let present = |id| items.iter().any(|it| it.event_id == id);
        self.cards.retain(|(id, _), _| present(*id));
        self.details.retain(|id, _| present(*id));
    }

    pub(crate) fn clear_loading(&mut self) {
        self.details
            .retain(|_, detail| !matches!(detail, Detail::Loading));
    }

    fn insert(&mut self, item: TranscriptItem) {
        let id = item.event_id;
        let mut remaining = MAX_DETAIL_BYTES.saturating_sub(item.bytes);
        let mut cached: Vec<_> = self
            .details
            .iter()
            .filter_map(|(id, detail)| match detail {
                Detail::Ready(item) => Some((*id, item.bytes)),
                _ => None,
            })
            .collect();
        cached.sort_unstable_by_key(|(_, bytes)| *bytes);
        for (old, bytes) in cached {
            if bytes <= remaining {
                remaining -= bytes;
            } else {
                self.details.remove(&old);
            }
        }
        self.details.insert(id, Detail::Ready(Box::new(item)));
    }
}

fn tool_result(part: &Content) -> Option<&Value> {
    match part {
        Content::ToolResult { result, .. } => Some(result),
        _ => None,
    }
}

pub(crate) fn has_cards(item: &TranscriptItem) -> bool {
    item.message
        .content
        .iter()
        .filter_map(tool_result)
        .any(diff::has_cards)
}

impl Desktop {
    fn change_inline_diff(&mut self, id: i64, part: usize, action: Action, reduced: bool) {
        let Some(item) = self.transcript.items.iter().find(|row| row.event_id == id) else {
            return;
        };
        let row_id = item.id;
        let epoch = self.generation;
        let scope = format!("inline-diff-{epoch}-{id}-{part}");
        let should_load = self
            .inline_diffs
            .cards
            .entry((id, part))
            .or_default()
            .apply(action);
        match action {
            Action::ToggleSnapshot => {
                self.transcript_motion.toggle(
                    MotionKey::InlineDiffSnapshot(scope),
                    should_load,
                    Some(row_id),
                    false,
                    reduced,
                );
            }
            Action::Toggle(key) => {
                let card_id = format!("{scope}-{:?}-{}", key.0, key.1);
                self.transcript_motion.toggle(
                    MotionKey::InlineDiff(card_id),
                    should_load,
                    Some(row_id),
                    false,
                    reduced,
                );
            }
            Action::More | Action::Load => {}
        }
        if should_load
            && item
                .message
                .content
                .get(part)
                .and_then(tool_result)
                .is_some_and(|result| result["details_archived"] == true)
            && !matches!(
                self.inline_diffs.details.get(&id),
                Some(Detail::Loading | Detail::Ready(_))
            )
            && let Some(key) = self.selected.clone()
        {
            self.inline_diffs.details.insert(id, Detail::Loading);
            self.send(
                Request::HistoryDetail {
                    key,
                    sequence: item.sequence,
                    event_id: id,
                },
                Reply::InlineDiff(self.generation, id),
            );
        }
        self.remeasure_message(row_id);
    }

    pub(crate) fn apply_inline_diff(
        &mut self,
        epoch: u64,
        id: i64,
        result: Result<Frame, ReplyError>,
    ) {
        if epoch != self.generation
            || !matches!(self.inline_diffs.details.get(&id), Some(Detail::Loading))
        {
            return;
        }
        match result {
            Ok(Frame::HistoryDetail { item })
                if item.event_id == id
                    && item
                        .message
                        .content
                        .iter()
                        .filter_map(tool_result)
                        .any(|r| diff::has_cards(r) && r["details_archived"] != true) =>
            {
                self.inline_diffs.insert(item.into());
            }
            response => {
                let message = match response {
                    Err(error) => error.message,
                    _ => "The captured patch is unavailable.".into(),
                };
                self.inline_diffs
                    .details
                    .insert(id, Detail::Failed(message));
            }
        }
        if let Some(item) = self
            .transcript
            .items
            .iter()
            .find(|item| item.event_id == id)
        {
            self.remeasure_message(item.id);
        }
    }

    pub(crate) fn inline_diff_row(&self, entity: &Entity<Self>, item: &TranscriptItem) -> Div {
        let id = item.event_id;
        let detail = self.inline_diffs.details.get(&id);
        let default_cards = Cards::default();
        let parts: Vec<_> = item
            .message
            .content
            .iter()
            .enumerate()
            .filter_map(|(part, content)| {
                let result = tool_result(content).filter(|result| diff::has_cards(result))?;
                Some((part, result))
            })
            .collect();
        div()
            .w_full()
            .min_w_0()
            .py(px(1.))
            .flex()
            .flex_col()
            .gap(px(2.))
            .children(parts.into_iter().map(|(part, result)| {
                let cards = self
                    .inline_diffs
                    .cards
                    .get(&(id, part))
                    .unwrap_or(&default_cards);
                let active = match detail {
                    Some(Detail::Ready(item)) => item
                        .message
                        .content
                        .get(part)
                        .and_then(tool_result)
                        .unwrap_or(result),
                    _ => result,
                };
                let desktop = entity.downgrade();
                let epoch = self.generation;
                group(
                    &format!("inline-diff-{epoch}-{id}-{part}"),
                    active,
                    cards,
                    detail,
                    &self.transcript_motion,
                    move |action, app| {
                        let _ = desktop.update(app, |this, cx| {
                            if this.generation == epoch {
                                let reduced =
                                    cx.reduce_motion() || crate::app::motion::reduced_motion();
                                this.change_inline_diff(id, part, action, reduced);
                                cx.notify();
                            }
                        });
                    },
                )
            }))
    }
}

fn source_label(source: Source, result: &Value) -> &'static str {
    match source {
        Source::Staged => "Staged",
        Source::Unstaged => "Unstaged",
        Source::Edit if result["result"]["edit"] == "unapplied" => "Proposed",
        Source::Edit if result["status"] == "applied" => "Applied",
        Source::Edit => "Patch",
    }
}

fn group(
    scope: &str,
    result: &Value,
    state: &Cards,
    detail: Option<&Detail>,
    motion: &TranscriptMotion,
    action: impl Fn(Action, &mut App) + Clone + 'static,
) -> Div {
    let summary = diff::summarize(result, state.limit());
    let archived = result["details_archived"] == true;
    let patches = [Source::Edit, Source::Staged, Source::Unstaged].map(|source| {
        source
            .patch(result)
            .map(|patch| {
                diff::file_patches(patch)
                    .take(state.limit())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    });
    let missing_files = summary.total.saturating_sub(summary.files.len());
    let capture_notice = diff::git_capture_notice(result);
    let git_snapshot = capture_notice.is_some()
        || summary
            .files
            .iter()
            .any(|file| matches!(file.source, Source::Staged | Source::Unstaged));
    let (total_added, total_removed) = summary
        .files
        .iter()
        .filter_map(|file| file.counts)
        .fold((0usize, 0usize), |acc, counts| {
            (acc.0 + counts.added, acc.1 + counts.removed)
        });
    let total_files = summary.total;
    let snapshot_key = MotionKey::InlineDiffSnapshot(scope.to_owned());
    let snapshot_progress = motion.progress(&snapshot_key, state.snapshot_open);
    let show_files = !git_snapshot || motion.is_visible(&snapshot_key, state.snapshot_open);
    let file_rows: Vec<Div> = if show_files {
        summary
            .files
            .into_iter()
            .map(|file| {
                let key = FileKey(file.source, file.index);
                let open = state.open.contains(&key);
                let patch = patches[match file.source {
                    Source::Edit => 0,
                    Source::Staged => 1,
                    Source::Unstaged => 2,
                }]
                .get(file.index)
                .copied();
                let toggle = action.clone();
                let load = action.clone();
                let id = format!("{scope}-{:?}-{}", file.source, file.index);
                let label = source_label(file.source, result);
                let diff_key = MotionKey::InlineDiff(id.clone());
                let diff_progress = motion.progress(&diff_key, open);
                let diff_visible = motion.is_visible(&diff_key, open);
                let diff_height = motion.measured_height(&diff_key);
                let heights = motion.heights();
                file_card(
                    &id,
                    label,
                    file,
                    open,
                    diff_visible,
                    diff_progress,
                    diff_height,
                    heights,
                    patch,
                    move |_, _, app| toggle(Action::Toggle(key), app),
                )
                .when(diff_visible && patch.is_none() && archived, |card| {
                    card.child(load_status(&id, detail, load))
                })
            })
            .collect()
    } else {
        Vec::new()
    };

    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(4.))
        .when(git_snapshot, |group| {
            let toggle = action.clone();
            let count_label = match total_files {
                0 => "clean".to_owned(),
                1 => "1 file".to_owned(),
                n => format!("{n} files"),
            };
            group.child(
                div().w_full().min_w_0().flex().items_center().child(
                    div()
                        .id(SharedString::from(format!("{scope}-snapshot-toggle")))
                        .max_w_full()
                        .min_w_0()
                        .min_h(px(26.))
                        .px(px(6.))
                        .py(px(3.))
                        .rounded(px(6.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .cursor_pointer()
                        .hover(|style| style.bg(rgba(NAV_HOVER)))
                        .active(|style| style.bg(rgba(PRESSED)))
                        .on_click(move |_, _, app| toggle(Action::ToggleSnapshot, app))
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(13.))
                                .line_height(px(18.))
                                .text_color(rgb(MUTED))
                                .child("Checked"),
                        )
                        .child(icon(FILE_DIFF, 13.).text_color(rgb(MUTED)))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(13.))
                                .line_height(px(18.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(TEXT))
                                .child("Workspace Git snapshot"),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(12.5))
                                .line_height(px(18.))
                                .text_color(rgb(DIM))
                                .child(format!("({count_label})")),
                        )
                        .when(total_added > 0 || total_removed > 0, |row| {
                            row.child(
                                div()
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.))
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(
                                        div()
                                            .text_color(rgb(DIFF_ADD))
                                            .child(format!("+{total_added}")),
                                    )
                                    .child(
                                        div()
                                            .text_color(rgb(DIFF_DEL))
                                            .child(format!("-{total_removed}")),
                                    ),
                            )
                        })
                        .child(rotating_chevron(13., snapshot_progress, MUTED)),
                ),
            )
        })
        .when(show_files, |group| {
            let body = div()
                .w_full()
                .min_w_0()
                .when(git_snapshot, |el| {
                    el.pl_2().border_l_1().border_color(rgba(LINE))
                })
                .flex()
                .flex_col()
                .gap(px(2.))
                .children(file_rows)
                .when_some(capture_notice, |el, notice| el.child(muted(notice)))
                .when(missing_files > 0, |el| {
                    if archived && state.limit() > FILE_PAGE {
                        el.child(load_status(scope, detail, action))
                    } else {
                        el.child(
                            div().flex().child(
                                button(
                                    SharedString::from(format!("{scope}-more")),
                                    format!("Show more files ({missing_files})"),
                                )
                                .small()
                                .on_click(move |_, _, app| action(Action::More, app)),
                            ),
                        )
                    }
                });
            if git_snapshot {
                let measured = motion.measured_height(&snapshot_key);
                let heights = motion.heights();
                group.child(collapsible(
                    body,
                    snapshot_progress,
                    measured,
                    snapshot_key,
                    heights,
                ))
            } else {
                group.child(body)
            }
        })
}

fn load_status(
    id: &str,
    detail: Option<&Detail>,
    load: impl Fn(Action, &mut App) + 'static,
) -> Div {
    let line = div().px_3().py_2().flex().items_center().gap_2();
    let label = match detail {
        Some(Detail::Loading) => return line.child(muted("Loading patch…")),
        Some(Detail::Failed(message)) => Some(message.clone()),
        _ => None,
    };
    line.when_some(label.clone(), |line, message| {
        line.child(muted(message).min_w_0())
    })
    .child(
        button(
            SharedString::from(format!("{id}-load")),
            if label.is_some() {
                "Retry"
            } else {
                "Load patch"
            },
        )
        .small()
        .on_click(move |_, _, app| load(Action::Load, app)),
    )
}

#[allow(clippy::too_many_arguments)]
fn file_card(
    id: &str,
    label: &'static str,
    file: FileSummary,
    open: bool,
    visible: bool,
    progress: f32,
    measured_height: Option<f32>,
    heights: HeightCache,
    patch: Option<&str>,
    toggle: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    let patch = patch.map(|patch| SharedString::from(patch.to_owned()));
    let path: SharedString = file.path.clone().into();
    let (_dir, name) = split_dir_and_name(&file.path);
    let name_text = name.to_owned();
    let verb = match label {
        "Proposed" => "Proposed",
        "Staged" => "Staged",
        "Unstaged" => "Unstaged",
        _ => "Edited",
    };
    let pill = div()
        .id(SharedString::from(format!("{id}-toggle")))
        .max_w_full()
        .min_w_0()
        .min_h(px(26.))
        .px(px(6.))
        .py(px(3.))
        .rounded(px(6.))
        .flex()
        .items_center()
        .gap(px(8.))
        .cursor_pointer()
        .hover(|style| style.bg(rgba(NAV_HOVER)))
        .active(|style| style.bg(rgba(PRESSED)))
        .tooltip({
            let tip = path.clone();
            move |window, app| Tooltip::new(tip.clone()).build(window, app)
        })
        .on_click(toggle)
        .child(
            div()
                .flex_none()
                .text_size(px(13.))
                .line_height(px(18.))
                .text_color(rgb(MUTED))
                .child(verb),
        )
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(px(13.))
                .line_height(px(18.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(TEXT))
                .child(name_text),
        )
        .when_some(file.counts, |row, counts| {
            row.child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .child(
                        div()
                            .text_color(rgb(DIFF_ADD))
                            .child(format!("+{}", counts.added)),
                    )
                    .child(
                        div()
                            .text_color(rgb(DIFF_DEL))
                            .child(format!("-{}", counts.removed)),
                    ),
            )
        });
    let header_row = div()
        .w_full()
        .min_w_0()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(pill)
        .when(open, |row| {
            row.when_some(patch.clone(), |row, patch| {
                row.child(
                    icon_button(
                        SharedString::from(format!("{id}-copy")),
                        COPY,
                        "Copy file patch",
                    )
                    .small()
                    .on_click(move |_, _, app| {
                        app.write_to_clipboard(ClipboardItem::new_string(patch.to_string()));
                    }),
                )
            })
        });
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(header_row)
        .when_some(patch.filter(|_| visible), |card, patch| {
            let panel = div()
                .w_full()
                .min_w_0()
                .rounded(px(10.))
                .border_1()
                .border_color(rgba(LINE))
                .bg(rgba(PANEL))
                .overflow_hidden()
                .child(patch_body(id.to_owned().into(), path, patch, VIEW_ROWS));
            card.child(collapsible(
                panel,
                progress,
                measured_height,
                MotionKey::InlineDiff(id.to_owned()),
                heights,
            ))
        })
}

pub(super) fn emphasize_tab_range(
    raw_text: &str,
    changed: Range<usize>,
    highlights: Vec<(Range<usize>, HighlightStyle)>,
    expanded_len: usize,
    tint: u32,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let display_offset = |offset: usize| {
        offset
            + 3 * raw_text.as_bytes()[..offset]
                .iter()
                .filter(|&&b| b == b'\t')
                .count()
    };
    let range = display_offset(changed.start)..display_offset(changed.end);
    emphasize(highlights, expanded_len, range, tint)
}

fn emphasize(
    mut spans: Vec<(Range<usize>, HighlightStyle)>,
    len: usize,
    changed: Range<usize>,
    tint: u32,
) -> Vec<(Range<usize>, HighlightStyle)> {
    if spans.is_empty() {
        spans.push((0..len, HighlightStyle::default()));
    }
    let mut result = Vec::new();
    for (span, style) in spans {
        let start = span.start.max(changed.start);
        let end = span.end.min(changed.end);
        if start >= end {
            result.push((span, style));
            continue;
        }
        if span.start < start {
            result.push((span.start..start, style));
        }
        result.push((
            start..end,
            HighlightStyle {
                color: Some(style.color.unwrap_or_else(|| rgb(TEXT).into())),
                background_color: Some(rgba(tint).into()),
                ..style
            },
        ));
        if end < span.end {
            result.push((end..span.end, style));
        }
    }
    result
}
