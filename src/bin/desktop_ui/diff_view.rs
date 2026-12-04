use super::{
    Desktop, Reply, ReplyError,
    files::{code_highlighter, highlight_code_line, source_syntax},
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
use optimal::{
    model::Content,
    presentation::diff::{
        self, FILE_PAGE, FileSummary, Kind, SideBySideRow, Source, side_by_side_rows,
    },
    protocol::desktop::{Frame, Request, TranscriptItem},
};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    rc::Rc,
};

const MAX_DETAIL_BYTES: usize = 16 * 1024 * 1024;
const ROW_HEIGHT: f32 = 22.;
const VIEW_ROWS: usize = 14;
const ADD_ROW: u32 = 0x162b21ff;
const REMOVE_ROW: u32 = 0x361e22ff;
const ADD_TEXT: u32 = 0x4cd98eff;
const REMOVE_TEXT: u32 = 0xff7b87ff;
const ADD_WORD_BG: u32 = 0x2ea0433d;
const REMOVE_WORD_BG: u32 = 0xff7b8738;
const HUNK_ROW: u32 = 0x202632ff;
const HUNK_TEXT: u32 = 0x82b4ffff;
type InspectClick = Rc<dyn Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static>;

fn inline_inspect_control(id: &str, inspect: InspectClick) -> impl IntoElement {
    div()
        .id(SharedString::from(id.to_owned()))
        .h(px(24.))
        .px(px(8.))
        .rounded(px(6.))
        .bg(rgba(CARD))
        .border_1()
        .border_color(rgba(LINE))
        .flex()
        .items_center()
        .gap(px(4.))
        .cursor_pointer()
        .text_size(px(11.5))
        .line_height(px(14.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(MUTED))
        .hover(|s| s.bg(rgba(HOVER)).text_color(rgb(TEXT)))
        .active(|s| s.bg(rgba(PRESSED)))
        .child(icon(ACTIVITY, 12.).text_color(rgb(MUTED)))
        .child("Inspect")
        .on_click(move |event, window, app| inspect(event, window, app))
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
struct FileKey(Source, usize);

#[derive(Default)]
struct Cards {
    open: HashSet<FileKey>,
    more: usize,
}

#[derive(Clone, Copy)]
enum Action {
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
pub(super) struct InlineDiffs {
    cards: HashMap<(i64, usize), Cards>,
    details: HashMap<i64, Detail>,
}

impl InlineDiffs {
    pub(super) fn retain(&mut self, items: &[TranscriptItem]) {
        let present = |id| items.iter().any(|it| it.event_id == id);
        self.cards.retain(|(id, _), _| present(*id));
        self.details.retain(|id, _| present(*id));
    }

    pub(super) fn clear_loading(&mut self) {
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

pub(super) fn has_cards(item: &TranscriptItem) -> bool {
    item.message
        .content
        .iter()
        .filter_map(tool_result)
        .any(diff::has_cards)
}

impl Desktop {
    fn change_inline_diff(&mut self, id: i64, part: usize, action: Action) {
        let Some(item) = self.transcript.items.iter().find(|row| row.event_id == id) else {
            return;
        };
        let should_load = self
            .inline_diffs
            .cards
            .entry((id, part))
            .or_default()
            .apply(action);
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
        self.remeasure_message(item.id);
    }

    pub(super) fn apply_inline_diff(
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

    pub(super) fn inline_diff_row(
        &self,
        entity: &Entity<Self>,
        item: &TranscriptItem,
        inspect: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Div {
        let id = item.event_id;
        let detail = self.inline_diffs.details.get(&id);
        let default_cards = Cards::default();
        let inspect: InspectClick = Rc::new(inspect);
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
        let single_part = parts.len() == 1;
        div()
            .w_full()
            .min_w_0()
            .py_2()
            .flex()
            .flex_col()
            .gap_2()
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
                    single_part.then(|| inspect.clone()),
                    move |action, app| {
                        let _ = desktop.update(app, |this, cx| {
                            if this.generation == epoch {
                                this.change_inline_diff(id, part, action);
                                cx.notify();
                            }
                        });
                    },
                )
            }))
            .when(!single_part, |stack| {
                let inspect = inspect.clone();
                stack.child(div().flex().justify_end().child(inline_inspect_control(
                    &format!("inspect-diff-{id}"),
                    inspect,
                )))
            })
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
    inspect: Option<InspectClick>,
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
    let single_file = summary.files.len() == 1;
    let header_inspect = if single_file { inspect.clone() } else { None };
    let footer_inspect = if !single_file { inspect } else { None };
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap_2()
        .children(summary.files.into_iter().map(|file| {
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
            file_card(
                &id,
                label,
                file,
                open,
                patch,
                header_inspect.clone(),
                move |_, _, app| toggle(Action::Toggle(key), app),
            )
            .when(open && patch.is_none() && archived, |card| {
                card.child(load_status(&id, detail, load))
            })
        }))
        .when(result["result"]["truncated"] == true, |group| {
            group.child(muted("Captured Git output was truncated."))
        })
        .when_some(footer_inspect, |group, inspect| {
            group.child(div().flex().justify_end().child(inline_inspect_control(
                &format!("{scope}-inspect"),
                inspect,
            )))
        })
        .when(missing_files > 0, |group| {
            if archived && state.limit() > FILE_PAGE {
                group.child(load_status(scope, detail, action))
            } else {
                group.child(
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

fn file_card(
    id: &str,
    label: &'static str,
    file: FileSummary,
    open: bool,
    patch: Option<&str>,
    inspect: Option<InspectClick>,
    toggle: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    let patch = patch.map(|patch| SharedString::from(patch.to_owned()));
    let path: SharedString = file.path.clone().into();
    let (dir, name) = split_dir_and_name(&file.path);
    let dir_text = dir.to_owned();
    let name_text = name.to_owned();
    let (badge_bg, badge_border, badge_fg) = match label {
        "Applied" | "Staged" => (0x162b21ff, 0x28543eff, DIFF_ADD),
        "Proposed" | "Unstaged" => (0x2f291eff, 0x52452aff, GOLD),
        _ => (SUMMARY_BADGE, SUMMARY_BADGE_BORDER, MUTED),
    };
    let toggle_row = div()
        .id(SharedString::from(format!("{id}-toggle")))
        .flex_1()
        .min_w_0()
        .h(px(36.))
        .px(px(10.))
        .flex()
        .items_center()
        .gap(px(8.))
        .cursor_pointer()
        .hover(|style| style.bg(rgba(HOVER)))
        .active(|style| style.bg(rgba(PRESSED)))
        .tooltip({
            let tip = path.clone();
            move |window, app| Tooltip::new(tip.clone()).build(window, app)
        })
        .on_click(toggle)
        .child(
            icon(if open { DOWN } else { RIGHT }, 13.)
                .flex_none()
                .text_color(rgb(MUTED)),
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
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(TEXT))
                        .truncate()
                        .child(name_text),
                ),
        );
    let header = div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .bg(rgba(SUMMARY_SURFACE))
        .when(open, |header| header.border_b_1().border_color(rgba(LINE)))
        .child(toggle_row)
        .child(
            div()
                .flex_none()
                .pr(px(10.))
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .px(px(7.))
                        .py(px(2.))
                        .rounded(px(99.))
                        .bg(rgba(badge_bg))
                        .border_1()
                        .border_color(rgba(badge_border))
                        .text_size(px(11.))
                        .line_height(px(14.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(badge_fg))
                        .child(label),
                )
                .when_some(file.counts, |actions, counts| {
                    actions.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .child(
                                div()
                                    .text_color(rgb(DIFF_ADD))
                                    .child(format!("+{}", counts.added)),
                            )
                            .child(
                                div()
                                    .text_color(rgb(DIFF_DEL))
                                    .child(format!("−{}", counts.removed)),
                            ),
                    )
                })
                .when_some(patch.clone(), |actions, patch| {
                    actions.child(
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
                .when_some(inspect, |actions, inspect| {
                    actions.child(inline_inspect_control(&format!("{id}-inspect"), inspect))
                }),
        );
    div()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .flex()
        .flex_col()
        .rounded(px(10.))
        .border_1()
        .border_color(rgba(LINE))
        .bg(rgba(PANEL))
        .child(header)
        .when_some(patch.filter(|_| open), |card, patch| {
            card.child(patch_body(id.to_owned().into(), path, patch, VIEW_ROWS))
        })
}

pub(super) fn activity(scope: SharedString, result: &Value) -> impl IntoElement {
    let patches = serde_json::json!({
        "status": result["status"],
        "result": {
            "path": result["result"]["path"],
            "edit": result["result"]["edit"],
            "diff": result["result"]["diff"],
            "staged": result["result"]["staged"],
            "unstaged": result["result"]["unstaged"],
            "truncated": result["result"]["truncated"],
        },
    });
    ViewElement::new(ActivityDiffs { scope, patches })
}

struct ActivityDiffs {
    scope: SharedString,
    patches: Value,
}

impl RenderOnce for ActivityDiffs {
    fn render(self, window: &mut Window, app: &mut App) -> impl IntoElement {
        let cards = window.use_keyed_state(self.scope.clone(), app, |_, _| Cards::default());
        group(&self.scope, &self.patches, cards.read(app), None, None, {
            let cards = cards.clone();
            move |action, app| {
                cards.update(app, |cards, cx| {
                    cards.apply(action);
                    cx.notify();
                })
            }
        })
    }
}

pub(super) fn side_by_side_body(
    id: SharedString,
    path: SharedString,
    patch: SharedString,
    max_rows: usize,
) -> impl IntoElement {
    SideBySideBody {
        id,
        path,
        patch,
        max_rows,
    }
}

struct SideBySideBody {
    id: SharedString,
    path: SharedString,
    patch: SharedString,
    max_rows: usize,
}

impl IntoElement for SideBySideBody {
    type Element = ViewElement<Self>;

    fn into_element(self) -> Self::Element {
        ViewElement::new(self)
    }
}

enum SbsDisplayRow {
    Hunk(SharedString),
    Pair {
        left: Option<SbsCell>,
        right: Option<SbsCell>,
    },
}

struct SbsCell {
    number: Option<usize>,
    kind: Kind,
    text: SharedString,
    highlights: Vec<(Range<usize>, HighlightStyle)>,
}

#[derive(Default)]
struct SbsBodyState {
    patch: SharedString,
    rows: Rc<Vec<SbsDisplayRow>>,
    scroll: UniformListScrollHandle,
    raw: bool,
    hovered: bool,
}

impl RenderOnce for SideBySideBody {
    fn render(self, window: &mut Window, app: &mut App) -> impl IntoElement {
        let key = SharedString::from(format!("{}-sbs-body", self.id));
        let state = window.use_keyed_state(key.clone(), app, |_, _| SbsBodyState::default());
        if state.read(app).patch != self.patch {
            state.update(app, |state, _| {
                let (rows, raw) = sbs_display_lines(&self.path, &self.patch);
                state.rows = Rc::new(rows);
                state.raw = raw;
                state.patch = self.patch;
                state.scroll = UniformListScrollHandle::new();
            });
        }
        let state_entity = state.clone();
        let state = state.read(app);
        let hovered = state.hovered;
        let rows = state.rows.clone();
        let count = rows.len();
        let list = uniform_list(key, count, move |range, _, _| {
            range
                .map(|index| sbs_display_row(&rows[index], index))
                .collect()
        })
        .track_scroll(&state.scroll)
        .w_full()
        .h(px(count.min(self.max_rows.max(1)) as f32 * ROW_HEIGHT + 8.));
        let viewport = div()
            .id(SharedString::from(format!("{}-sbs-viewport", self.id)))
            .relative()
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .font_family("Consolas")
            .text_size(px(12.))
            .line_height(px(ROW_HEIGHT))
            .on_hover(move |is_hovered, _, app| {
                state_entity.update(app, |state, cx| {
                    if state.hovered != *is_hovered {
                        state.hovered = *is_hovered;
                        cx.notify();
                    }
                });
            })
            .child(list)
            .child(
                Scrollbar::new(&state.scroll)
                    .id(SharedString::from(format!("{}-sbs-scroll", self.id)))
                    .mode(if hovered {
                        ScrollbarMode::Always
                    } else {
                        ScrollbarMode::Scrolling
                    }),
            );
        div()
            .w_full()
            .min_w_0()
            .when(state.raw, |body| {
                body.child(
                    muted("Raw patch · Side-by-side preview fell back to raw text.")
                        .px_3()
                        .py_1(),
                )
            })
            .child(scroll::isolate(viewport))
    }
}

fn sbs_display_lines(path: &str, patch: &str) -> (Vec<SbsDisplayRow>, bool) {
    let Ok(rows) = side_by_side_rows(patch) else {
        let fallback = patch
            .lines()
            .map(|line| SbsDisplayRow::Pair {
                left: None,
                right: Some(SbsCell {
                    number: None,
                    kind: Kind::Metadata,
                    text: line.replace('\t', "    ").into(),
                    highlights: Vec::new(),
                }),
            })
            .collect();
        return (fallback, true);
    };
    let syntax = (patch.len() <= 128 * 1024)
        .then(|| source_syntax(path))
        .flatten();
    let mut before = syntax.map(code_highlighter);
    let mut after = syntax.map(code_highlighter);
    let mut out = Vec::new();
    for row in rows {
        match row {
            SideBySideRow::Metadata(text) => {
                if !text.starts_with("--- ")
                    && !text.starts_with("+++ ")
                    && !text.starts_with("diff --git ")
                {
                    out.push(SbsDisplayRow::Hunk(text.to_owned().into()));
                }
            }
            SideBySideRow::Hunk(text) => {
                before = syntax.map(code_highlighter);
                after = syntax.map(code_highlighter);
                out.push(SbsDisplayRow::Hunk(text.to_owned().into()));
            }
            SideBySideRow::Pair { left, right } => {
                let left_cell = left.map(|cell| {
                    let text = cell.text.replace('\t', "    ");
                    let mut highlights = before
                        .as_mut()
                        .map(|h| highlight_code_line(h, &text, 0))
                        .unwrap_or_default();
                    if let Some(changed) = cell.changed {
                        let display_offset = |offset: usize| {
                            offset
                                + 3 * cell.text.as_bytes()[..offset]
                                    .iter()
                                    .filter(|&&b| b == b'\t')
                                    .count()
                        };
                        let range = display_offset(changed.start)..display_offset(changed.end);
                        highlights = emphasize(highlights, text.len(), range, REMOVE_WORD_BG);
                    }
                    SbsCell {
                        number: cell.line_number,
                        kind: cell.kind,
                        text: text.into(),
                        highlights,
                    }
                });
                let right_cell = right.map(|cell| {
                    let text = cell.text.replace('\t', "    ");
                    let mut highlights = after
                        .as_mut()
                        .map(|h| highlight_code_line(h, &text, 0))
                        .unwrap_or_default();
                    if let Some(changed) = cell.changed {
                        let display_offset = |offset: usize| {
                            offset
                                + 3 * cell.text.as_bytes()[..offset]
                                    .iter()
                                    .filter(|&&b| b == b'\t')
                                    .count()
                        };
                        let range = display_offset(changed.start)..display_offset(changed.end);
                        highlights = emphasize(highlights, text.len(), range, ADD_WORD_BG);
                    }
                    SbsCell {
                        number: cell.line_number,
                        kind: cell.kind,
                        text: text.into(),
                        highlights,
                    }
                });
                out.push(SbsDisplayRow::Pair {
                    left: left_cell,
                    right: right_cell,
                });
            }
        }
    }
    (out, false)
}

fn sbs_cell_view(cell: Option<&SbsCell>, row_id: SharedString, doc_order: u64, border_right: bool) -> Div {
    let (bg, num_color, marker, marker_color, text, highlights) = match cell {
        Some(c) => {
            let (bg, marker, mc) = match c.kind {
                Kind::Added => (ADD_ROW, "+", ADD_TEXT),
                Kind::Removed => (REMOVE_ROW, "−", REMOVE_TEXT),
                _ => (PANEL, "", DIM),
            };
            (
                bg,
                if c.kind == Kind::Context { DIM } else { mc },
                marker,
                mc,
                c.text.clone(),
                c.highlights.clone(),
            )
        }
        None => (0x111215ff, DIM, "", DIM, SharedString::from(""), Vec::new()),
    };
    let num = cell
        .and_then(|c| c.number)
        .map(|n| n.to_string())
        .unwrap_or_default();
    div()
        .flex_1()
        .min_w_0()
        .h(px(ROW_HEIGHT))
        .overflow_hidden()
        .flex()
        .bg(rgba(bg))
        .when(border_right, |pane| pane.border_r_1().border_color(rgba(LINE)))
        .child(
            div()
                .w(px(38.))
                .flex_none()
                .text_right()
                .pr(px(6.))
                .text_color(rgb(num_color))
                .child(num),
        )
        .child(
            div()
                .w(px(16.))
                .flex_none()
                .text_center()
                .border_r_1()
                .border_color(rgba(LINE))
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(marker_color))
                .child(marker),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .pl(px(8.))
                .pr(px(8.))
                .text_color(rgb(TEXT))
                .child(
                    SelectableText::new(row_id, text)
                        .document_order(doc_order)
                        .highlights(highlights),
                ),
        )
}

fn sbs_display_row(row: &SbsDisplayRow, index: usize) -> Div {
    match row {
        SbsDisplayRow::Hunk(text) => div()
            .h(px(ROW_HEIGHT))
            .w_full()
            .px_3()
            .flex()
            .items_center()
            .bg(rgba(HUNK_ROW))
            .text_color(rgb(HUNK_TEXT))
            .font_weight(FontWeight::MEDIUM)
            .child(text.clone()),
        SbsDisplayRow::Pair { left, right } => div()
            .h(px(ROW_HEIGHT))
            .w_full()
            .flex()
            .child(sbs_cell_view(
                left.as_ref(),
                SharedString::from(format!("sbs-l-{index}")),
                (index * 2) as u64,
                true,
            ))
            .child(sbs_cell_view(
                right.as_ref(),
                SharedString::from(format!("sbs-r-{index}")),
                (index * 2 + 1) as u64,
                false,
            )),
    }
}

pub(super) fn patch_body(
    id: SharedString,
    path: SharedString,
    patch: SharedString,
    max_rows: usize,
) -> impl IntoElement {
    PatchBody {
        id,
        path,
        patch,
        max_rows,
    }
}

struct PatchBody {
    id: SharedString,
    path: SharedString,
    patch: SharedString,
    max_rows: usize,
}

impl IntoElement for PatchBody {
    type Element = ViewElement<Self>;

    fn into_element(self) -> Self::Element {
        ViewElement::new(self)
    }
}

#[derive(Default)]
struct BodyState {
    patch: SharedString,
    rows: Rc<Vec<DisplayLine>>,
    scroll: UniformListScrollHandle,
    widest: Option<usize>,
    raw: bool,
    hovered: bool,
}

impl RenderOnce for PatchBody {
    fn render(self, window: &mut Window, app: &mut App) -> impl IntoElement {
        let key = SharedString::from(format!("{}-body", self.id));
        let state = window.use_keyed_state(key.clone(), app, |_, _| BodyState::default());
        if state.read(app).patch != self.patch {
            state.update(app, |state, _| {
                let (rows, raw) = display_lines(&self.path, &self.patch);
                state.widest = rows
                    .iter()
                    .enumerate()
                    .max_by_key(|(_, line)| line.text.chars().count())
                    .map(|(index, _)| index);
                state.rows = Rc::new(rows);
                state.raw = raw;
                state.patch = self.patch;
                state.scroll = UniformListScrollHandle::new();
            });
        }
        let state_entity = state.clone();
        let state = state.read(app);
        let hovered = state.hovered;
        let rows = state.rows.clone();
        let count = rows.len();
        let list = uniform_list(key, count, move |range, _, _| {
            range
                .map(|index| display_row(&rows[index], index))
                .collect()
        })
        .with_width_from_item(state.widest)
        .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
        .track_scroll(&state.scroll)
        .w_full()
        .h(px(count.min(self.max_rows.max(1)) as f32 * ROW_HEIGHT + 12.));
        let viewport = div()
            .id(SharedString::from(format!("{}-viewport", self.id)))
            .relative()
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .font_family("Consolas")
            .text_size(px(12.))
            .line_height(px(ROW_HEIGHT))
            .on_hover(move |is_hovered, _, app| {
                state_entity.update(app, |state, cx| {
                    if state.hovered != *is_hovered {
                        state.hovered = *is_hovered;
                        cx.notify();
                    }
                });
            })
            .child(list)
            .child(
                Scrollbar::new(&state.scroll)
                    .id(SharedString::from(format!("{}-scroll", self.id)))
                    .mode(if hovered {
                        ScrollbarMode::Always
                    } else {
                        ScrollbarMode::Scrolling
                    }),
            );
        div()
            .w_full()
            .min_w_0()
            .when(state.raw, |body| {
                body.child(
                    muted("Raw patch · The captured format could not be parsed.")
                        .px_3()
                        .py_1(),
                )
            })
            .child(scroll::isolate(viewport))
    }
}

struct DisplayLine {
    old: Option<usize>,
    new: Option<usize>,
    kind: Kind,
    text: SharedString,
    highlights: Vec<(Range<usize>, HighlightStyle)>,
}

fn display_lines(path: &str, patch: &str) -> (Vec<DisplayLine>, bool) {
    let Ok(lines) = diff::lines(patch) else {
        return (
            patch
                .lines()
                .map(|line| DisplayLine {
                    old: None,
                    new: None,
                    kind: Kind::Metadata,
                    text: line.replace('\t', "    ").into(),
                    highlights: Vec::new(),
                })
                .collect(),
            true,
        );
    };
    let syntax = (patch.len() <= 128 * 1024)
        .then(|| source_syntax(path))
        .flatten();
    let mut before = syntax.map(code_highlighter);
    let mut after = syntax.map(code_highlighter);
    let rows = lines
        .into_iter()
        .filter(|line| {
            !(line.kind == Kind::Metadata
                && (line.text.starts_with("--- ") || line.text.starts_with("+++ ")))
        })
        .map(|line| {
            if line.kind == Kind::Hunk {
                before = syntax.map(code_highlighter);
                after = syntax.map(code_highlighter);
            }
            let text = line.text.replace('\t', "    ");
            let old = match (line.old, &mut before) {
                (Some(_), Some(highlighter)) => highlight_code_line(highlighter, &text, 0),
                _ => Vec::new(),
            };
            let mut highlights = match (line.new, &mut after) {
                (Some(_), Some(highlighter)) => highlight_code_line(highlighter, &text, 0),
                _ => old,
            };
            if let Some(changed) = line.changed {
                let display_offset = |offset: usize| {
                    offset
                        + 3 * line.text.as_bytes()[..offset]
                            .iter()
                            .filter(|&&b| b == b'\t')
                            .count()
                };
                let range = display_offset(changed.start)..display_offset(changed.end);
                let tint = if line.kind == Kind::Added {
                    ADD_WORD_BG
                } else {
                    REMOVE_WORD_BG
                };
                highlights = emphasize(highlights, text.len(), range, tint);
            }
            DisplayLine {
                old: line.old,
                new: line.new,
                kind: line.kind,
                text: text.into(),
                highlights,
            }
        })
        .collect();
    (rows, false)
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

fn display_row(line: &DisplayLine, index: usize) -> Div {
    let (bg, ink, marker) = match line.kind {
        Kind::Added => (ADD_ROW, ADD_TEXT, "+"),
        Kind::Removed => (REMOVE_ROW, REMOVE_TEXT, "−"),
        Kind::Hunk => (HUNK_ROW, HUNK_TEXT, "…"),
        Kind::Metadata => (PANEL, MUTED, ""),
        Kind::Context => (PANEL, DIM, ""),
    };
    let number = |number: Option<usize>| {
        div()
            .w(px(42.))
            .flex_none()
            .text_right()
            .pr(px(8.))
            .text_color(rgb(if line.kind == Kind::Context { DIM } else { ink }))
            .child(number.map(|n| n.to_string()).unwrap_or_default())
    };
    div()
        .h(px(ROW_HEIGHT))
        .w_full()
        .flex()
        .bg(rgba(bg))
        .text_color(rgb(ink))
        .child(number(line.old))
        .child(number(line.new))
        .child(
            div()
                .w(px(20.))
                .flex_none()
                .text_center()
                .border_r_1()
                .border_color(rgba(LINE))
                .font_weight(FontWeight::BOLD)
                .child(marker),
        )
        .child(
            div()
                .flex_none()
                .whitespace_nowrap()
                .pl(px(10.))
                .pr(px(20.))
                .text_color(rgb(if matches!(line.kind, Kind::Metadata | Kind::Hunk) {
                    ink
                } else {
                    TEXT
                }))
                .child(
                    SelectableText::new(("diff-line", index), line.text.clone())
                        .document_order(index as u64)
                        .highlights(line.highlights.clone()),
                ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expansion_is_opt_in_and_scoped_to_each_git_stage() {
        let staged = FileKey(Source::Staged, 0);
        let unstaged = FileKey(Source::Unstaged, 0);
        let mut state = Cards::default();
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
}
