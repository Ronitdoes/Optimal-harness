use crate::app::{code_view, history::RowMeasurement, scroll, theme::*};
use ::markdown::{ParseOptions, mdast::Node, to_mdast};
use gpui_kit::base::text::{CodeBlock, TextView, TextViewStyle};
use gpui_kit::base::{Scrollbar, ScrollbarMode, SelectableText};
use gpui_kit::component::{Sizable, button::ButtonVariants};
use gpui_kit::{
    App, ClipboardItem, Div, FontWeight, HighlightStyle, IntoElement, RenderOnce, ScrollHandle,
    SharedString, StyleRefinement, ViewElement, Window, div, prelude::*, px, rgb, rgba,
};
use std::{
    ops::Range,
    rc::Rc,
    sync::{
        Arc, LazyLock,
        atomic::{AtomicBool, Ordering},
    },
};

const BLOCK_LIMIT: usize = 256;
const TABLE_ROWS: usize = 40;
const TABLE_COLUMNS: usize = 8;
const TABLE_HEADER_H: f32 = 30.;
const TABLE_ROW_MIN_H: f32 = 34.;
const TABLE_BODY_RADIUS: f32 = 7.;

type CodeHighlighter = dyn Fn(&CodeBlock) -> Vec<(Range<usize>, HighlightStyle)> + Send + Sync;

// TextView treats a different highlighter allocation as a layout change and preserves the old selection.
static CODE_HIGHLIGHTER: LazyLock<Arc<CodeHighlighter>> =
    LazyLock::new(|| Arc::new(|code| code_view::highlights(code.lang().as_deref(), &code.code())));

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum MarkdownRole {
    #[default]
    Assistant,
    User,
}

impl MarkdownRole {
    fn prose_role(self) -> TypographyRole {
        match self {
            Self::Assistant => TypographyRole::ConversationBody,
            Self::User => TypographyRole::UserMessage,
        }
    }
}

pub(crate) struct Markdown {
    source: SharedString,
    scope: SharedString,
    row: RowMeasurement,
    role: MarkdownRole,
}

impl Markdown {
    pub(crate) fn new(source: &str, scope: impl Into<SharedString>, row: RowMeasurement) -> Self {
        Self {
            source: source.to_owned().into(),
            scope: scope.into(),
            row,
            role: MarkdownRole::Assistant,
        }
    }

    pub(crate) fn role(mut self, role: MarkdownRole) -> Self {
        self.role = role;
        self
    }
}

impl IntoElement for Markdown {
    type Element = ViewElement<Self>;

    fn into_element(self) -> Self::Element {
        ViewElement::new(self)
    }
}

#[derive(Default)]
struct Display {
    initialized: bool,
    source: SharedString,
    document: Option<Document>,
    segments: Vec<PreparedSegment>,
    synced_visible: Option<usize>,
    expanded: bool,
}

impl Display {
    fn desired_visible(&self) -> usize {
        let Some(document) = &self.document else {
            return 0;
        };
        let total = document.visible_count();
        if self.expanded {
            total
        } else {
            total.min(BLOCK_LIMIT)
        }
    }

    fn needs_sync(&self, source: &SharedString) -> bool {
        !self.initialized
            || self.source != *source
            || self.synced_visible != Some(self.desired_visible())
    }

    /// Updates the cached top-level document on an append-only stream. Completed
    /// blocks and their prepared segment sources are kept when unchanged.
    fn sync(&mut self, source: &SharedString, scope: &str) {
        let source_changed = !self.initialized || self.source != *source;
        if source_changed {
            let old_source = self.source.clone();
            // The Markdown parser assigns trailing CR offsets differently to a
            // standalone tail than to a full CRLF document, so CRLF sources take
            // the exact full-parse path.
            let append = self.initialized
                && !old_source.is_empty()
                && source.len() > old_source.len()
                && source.starts_with(old_source.as_str())
                && !source.contains('\r');
            let mut reset_segments = !self.initialized;
            let mut definitions_changed = false;
            let mut next_document = None;
            if append
                && let Some(mut document) = self.document.take()
                && let Some(changed) = document.update_append(source)
            {
                definitions_changed = changed;
                next_document = Some(document);
            }
            if next_document.is_none() {
                next_document = Document::parse(source);
                reset_segments = true;
            }
            self.document = next_document;
            self.source = source.clone();
            self.initialized = true;
            if reset_segments || definitions_changed {
                self.segments.clear();
            }
            self.synced_visible = None;
        }
        let visible = self.desired_visible();
        if self.synced_visible == Some(visible) && !source_changed {
            return;
        }
        if let Some(document) = &self.document {
            sync_segments(
                document,
                self.source.as_str(),
                visible,
                scope,
                &mut self.segments,
            );
        } else {
            self.segments.clear();
        }
        self.synced_visible = Some(visible);
    }
}

impl RenderOnce for Markdown {
    fn render(self, window: &mut Window, app: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state(self.scope.clone(), app, |_, _| Display::default());
        if state.read(app).needs_sync(&self.source) {
            state.update(app, |display, _| {
                display.sync(&self.source, self.scope.as_ref());
            });
        }
        let display = state.read(app);
        let mut out = div().min_w_0().flex().flex_col().gap_2();
        let Some(document) = &display.document else {
            return out
                .typography(self.role.prose_role())
                .text_color(rgb(TEXT))
                .child(SelectableText::new(
                    SharedString::from(format!("{}-plain", self.scope)),
                    self.source,
                ));
        };
        let total = document.visible_count();
        let visible = display.desired_visible();
        let style = markdown_style();
        for segment in &display.segments {
            out = out.child(match segment {
                PreparedSegment::Prose { id, text, .. } => prose(id, text, self.role, style),
                PreparedSegment::Table { prepared, .. } => render_table(prepared, style),
                PreparedSegment::Code {
                    id, language, text, ..
                } => code_view::fenced(id.clone(), language.clone(), text.clone(), &self.row),
            });
        }
        if total > BLOCK_LIMIT {
            let expanded = display.expanded;
            let row = self.row;
            let label = if expanded {
                "Show fewer blocks".to_owned()
            } else {
                format!("Show {} more blocks", total - visible)
            };
            let state = state.clone();
            out = out.child(
                button(format!("{}-blocks", self.scope), label)
                    .ghost()
                    .small()
                    .aria_expanded(expanded)
                    .on_click(move |_, _, app| {
                        state.update(app, |display, cx| {
                            display.expanded = !display.expanded;
                            cx.notify();
                        });
                        row.invalidate(app);
                    }),
            );
        }
        out
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Document {
    blocks: Vec<Block>,
    definitions: String,
}

#[derive(Debug, PartialEq, Eq)]
struct Block {
    range: Range<usize>,
    kind: BlockKind,
}

#[derive(Debug, PartialEq, Eq)]
enum BlockKind {
    Prose,
    Definition {
        text: String,
    },
    Table(Arc<Table>),
    Code {
        language: Option<SharedString>,
        text: SharedString,
    },
}

impl Document {
    fn parse(source: &str) -> Option<Self> {
        let root = to_mdast(source, &ParseOptions::gfm()).ok()?;
        Self::from_root(source, root, 0)
    }

    fn from_root(source: &str, root: Node, base: usize) -> Option<Self> {
        let Node::Root(root) = root else { return None };
        let mut document = Self::default();
        for node in &root.children {
            let Some(raw_range) = source_range(node) else {
                continue;
            };
            let kind = match node {
                Node::Table(table) => BlockKind::Table(Arc::new(Table::parse(source, table))),
                Node::Code(code) => BlockKind::Code {
                    language: code
                        .lang
                        .as_ref()
                        .map(|lang| SharedString::from(lang.clone())),
                    text: SharedString::from(code.value.clone()),
                },
                Node::Definition(_) => BlockKind::Definition {
                    text: source.get(raw_range.clone())?.to_owned(),
                },
                _ => BlockKind::Prose,
            };
            document.blocks.push(Block {
                range: base + raw_range.start..base + raw_range.end,
                kind,
            });
        }
        document.rebuild_definitions();
        Some(document)
    }

    /// Reparses only the last top-level block together with appended source.
    /// Returns whether the collected reference definitions changed.
    fn update_append(&mut self, source: &SharedString) -> Option<bool> {
        let tail_start = self.blocks.last().map_or(0, |block| block.range.start);
        let tail = source.get(tail_start..)?;
        let root = to_mdast(tail, &ParseOptions::gfm()).ok()?;
        let parsed = Self::from_root(tail, root, tail_start)?;
        let keep = self.blocks.len().saturating_sub(1);
        let old_definitions = std::mem::take(&mut self.definitions);
        self.blocks.truncate(keep);
        self.blocks.extend(parsed.blocks);
        self.rebuild_definitions();
        Some(self.definitions != old_definitions)
    }

    fn rebuild_definitions(&mut self) {
        self.definitions.clear();
        for block in &self.blocks {
            if let BlockKind::Definition { text } = &block.kind {
                self.definitions.push_str(text);
                self.definitions.push('\n');
            }
        }
    }

    fn visible_count(&self) -> usize {
        self.blocks
            .iter()
            .filter(|block| !matches!(block.kind, BlockKind::Definition { .. }))
            .count()
    }

    fn visible_blocks(&self) -> impl Iterator<Item = &Block> {
        self.blocks
            .iter()
            .filter(|block| !matches!(block.kind, BlockKind::Definition { .. }))
    }
}

fn source_range(node: &Node) -> Option<Range<usize>> {
    node.position().map(|pos| pos.start.offset..pos.end.offset)
}

enum SegmentSpec<'a> {
    Prose {
        offset: usize,
        end: usize,
    },
    Table {
        offset: usize,
        end: usize,
        table: &'a Arc<Table>,
        raw: &'a str,
    },
    Code {
        offset: usize,
        end: usize,
        language: Option<&'a str>,
        text: &'a SharedString,
    },
}

#[derive(Debug)]
enum PreparedSegment {
    Prose {
        offset: usize,
        end: usize,
        id: SharedString,
        text: SharedString,
    },
    Table {
        offset: usize,
        end: usize,
        prepared: Rc<PreparedTable>,
    },
    Code {
        offset: usize,
        end: usize,
        id: SharedString,
        language: Option<SharedString>,
        text: SharedString,
    },
}

#[derive(Debug)]
struct PreparedTable {
    table: Arc<Table>,
    raw_source: SharedString,
    rows: Vec<Vec<PreparedCell>>,
    table_id: SharedString,
    scrollbar_id: SharedString,
    copy_id: SharedString,
    scroll: ScrollHandle,
    overflow_x: Arc<AtomicBool>,
}

#[derive(Debug)]
struct PreparedCell {
    id: SharedString,
    source: SharedString,
}

fn same_shared(a: &SharedString, b: &SharedString) -> bool {
    a.as_ptr() == b.as_ptr() && a.len() == b.len()
}

impl PreparedSegment {
    fn matches(&self, spec: &SegmentSpec<'_>) -> bool {
        match (self, spec) {
            (
                Self::Prose { offset, end, .. },
                SegmentSpec::Prose {
                    offset: next_offset,
                    end: next_end,
                },
            ) => offset == next_offset && end == next_end,
            (
                Self::Table {
                    offset,
                    end,
                    prepared,
                },
                SegmentSpec::Table {
                    offset: next_offset,
                    end: next_end,
                    table,
                    ..
                },
            ) => offset == next_offset && end == next_end && Arc::ptr_eq(&prepared.table, table),
            (
                Self::Code {
                    offset,
                    end,
                    language,
                    text,
                    ..
                },
                SegmentSpec::Code {
                    offset: next_offset,
                    end: next_end,
                    language: next_language,
                    text: next_text,
                },
            ) => {
                offset == next_offset
                    && end == next_end
                    && language.as_deref() == *next_language
                    && same_shared(text, next_text)
            }
            _ => false,
        }
    }
}

fn segment_specs<'a>(
    document: &'a Document,
    source: &'a str,
    visible: usize,
) -> Vec<SegmentSpec<'a>> {
    let end = document
        .visible_blocks()
        .nth(visible)
        .map_or(source.len(), |block| block.range.start);
    let mut specs = Vec::new();
    let mut start = 0;
    let push_prose = |specs: &mut Vec<SegmentSpec<'a>>, start: usize, stop: usize| {
        if let Some(text) = source
            .get(start..stop)
            .filter(|text| !text.trim().is_empty())
        {
            let _ = text;
            specs.push(SegmentSpec::Prose {
                offset: start,
                end: stop,
            });
        }
    };
    for block in document
        .blocks
        .iter()
        .take_while(|block| block.range.start < end)
    {
        if matches!(block.kind, BlockKind::Prose) {
            continue;
        }
        push_prose(&mut specs, start, block.range.start);
        match &block.kind {
            BlockKind::Table(table) => specs.push(SegmentSpec::Table {
                offset: block.range.start,
                end: block.range.end,
                table,
                raw: source.get(block.range.clone()).unwrap_or_default(),
            }),
            BlockKind::Code { language, text } => specs.push(SegmentSpec::Code {
                offset: block.range.start,
                end: block.range.end,
                language: language.as_deref(),
                text,
            }),
            BlockKind::Definition { .. } | BlockKind::Prose => {}
        }
        start = block.range.end;
    }
    push_prose(&mut specs, start, end);
    specs
}

fn sync_segments(
    document: &Document,
    source: &str,
    visible: usize,
    scope: &str,
    segments: &mut Vec<PreparedSegment>,
) {
    let specs = segment_specs(document, source, visible);
    let definitions = document.definitions.as_str();
    let reusable = segments
        .iter()
        .zip(specs.iter())
        .take_while(|(segment, spec)| segment.matches(spec))
        .count();
    segments.truncate(reusable);
    for spec in &specs[reusable..] {
        segments.push(match spec {
            SegmentSpec::Prose { offset, end } => PreparedSegment::Prose {
                offset: *offset,
                end: *end,
                id: SharedString::from(format!("{scope}-{offset}-prose")),
                text: compose_markdown(definitions, &source[*offset..*end]),
            },
            SegmentSpec::Table {
                offset,
                end,
                table,
                raw,
            } => PreparedSegment::Table {
                offset: *offset,
                end: *end,
                prepared: Rc::new(PreparedTable::new(
                    (*table).clone(),
                    raw,
                    scope,
                    *offset,
                    definitions,
                )),
            },
            SegmentSpec::Code {
                offset,
                end,
                language,
                text,
            } => PreparedSegment::Code {
                offset: *offset,
                end: *end,
                id: SharedString::from(format!("{scope}-{offset}-code")),
                language: language.map(|lang| SharedString::from(lang.to_owned())),
                text: (*text).clone(),
            },
        });
    }
}

fn compose_markdown(definitions: &str, body: &str) -> SharedString {
    if definitions.is_empty() {
        SharedString::from(body.to_owned())
    } else {
        SharedString::from(format!("{definitions}\n{body}"))
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Table {
    rows: Vec<Vec<String>>,
    right: Vec<bool>,
    overflow: bool,
}

impl Table {
    fn parse(source: &str, table: &::markdown::mdast::Table) -> Self {
        let columns = table.align.len().min(TABLE_COLUMNS);
        let mut right = vec![true; columns];
        let mut rows = Vec::new();
        let mut body_rows = 0;
        for (index, row) in table.children.iter().enumerate() {
            let Node::TableRow(row) = row else { continue };
            body_rows += usize::from(index > 0);
            if index > 0 {
                for (col, numeric) in right.iter_mut().enumerate() {
                    *numeric &= row
                        .children
                        .get(col)
                        .is_some_and(|cell| numeric_cell(&cell.to_string()));
                }
            }
            if index < TABLE_ROWS {
                rows.push(
                    row.children
                        .iter()
                        .take(columns)
                        .map(|cell| {
                            let range = cell.children().and_then(|children| {
                                Some(
                                    source_range(children.first()?)?.start
                                        ..source_range(children.last()?)?.end,
                                )
                            });
                            range
                                .and_then(|range| source.get(range))
                                .unwrap_or_default()
                                .trim()
                                .to_owned()
                        })
                        .collect(),
                );
            }
        }
        if body_rows == 0 {
            right.fill(false);
        }
        let overflow = table.children.len() > TABLE_ROWS || table.align.len() > TABLE_COLUMNS;
        Self {
            rows,
            right,
            overflow,
        }
    }
}

impl PreparedTable {
    fn new(table: Arc<Table>, raw: &str, scope: &str, offset: usize, definitions: &str) -> Self {
        let rows = table
            .rows
            .iter()
            .enumerate()
            .map(|(row, cells)| {
                table
                    .right
                    .iter()
                    .enumerate()
                    .map(|(col, _)| {
                        let body = cells.get(col).map_or("", String::as_str);
                        PreparedCell {
                            id: SharedString::from(format!("{scope}-{offset}-{row}-{col}")),
                            source: compose_markdown(definitions, body),
                        }
                    })
                    .collect()
            })
            .collect();
        Self {
            table,
            raw_source: SharedString::from(raw.to_owned()),
            rows,
            table_id: SharedString::from(format!("{scope}-{offset}-table")),
            scrollbar_id: SharedString::from(format!("{scope}-{offset}-table-hscroll")),
            copy_id: SharedString::from(format!("{scope}-{offset}-copy-table")),
            scroll: ScrollHandle::new(),
            overflow_x: Arc::new(AtomicBool::new(false)),
        }
    }
}

fn numeric_cell(text: &str) -> bool {
    let text = text.trim();
    let value = text.trim_start_matches(['+', '-']);
    let parts: Vec<_> = value.split(':').collect();
    if matches!(parts.len(), 2 | 3)
        && parts[..parts.len() - 1]
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
    {
        return parts.last().is_some_and(|seconds| {
            seconds
                .parse::<f64>()
                .is_ok_and(|s| (0. ..60.).contains(&s))
        });
    }
    let (number, unit) = text.split_at(
        text.find(|c: char| {
            c.is_whitespace()
                || matches!(c, '%' | 'µ' | 'μ')
                || (c.is_alphabetic() && !matches!(c, 'e' | 'E'))
        })
        .unwrap_or(text.len()),
    );
    matches!(
        unit.trim().to_ascii_lowercase().as_str(),
        "" | "%"
            | "ns"
            | "ms"
            | "us"
            | "µs"
            | "μs"
            | "s"
            | "m"
            | "min"
            | "h"
            | "d"
            | "sec"
            | "seconds"
    ) && number
        .replace(',', "")
        .parse::<f64>()
        .is_ok_and(f64::is_finite)
}

fn render_table(prepared: &PreparedTable, style: &TextViewStyle) -> Div {
    let outer_bg = rgb(0x1e1e20);
    let outer_border = rgba(0xffffff0e);
    let body_bg = rgb(0x131315);
    let divider = rgba(0xffffff0d);
    let table = &prepared.table;
    let col_count = table.right.len().max(1);
    let row_count = table.rows.len();
    let has_body = row_count > 1;
    let overflows_x = prepared.overflow_x.load(Ordering::Relaxed);

    let mut cells = Vec::with_capacity(row_count * col_count);
    for (row, cells_in_row) in prepared.rows.iter().enumerate() {
        let header = row == 0;
        let is_last_body = row + 1 == row_count;
        for (col, &right) in table.right.iter().enumerate() {
            let cell = &cells_in_row[col];
            let cell_style = style
                .clone()
                .with_foreground(rgb(if header { MUTED } else { TEXT }).into());
            cells.push(
                div()
                    .flex()
                    .items_center()
                    .whitespace_nowrap()
                    .px(px(12.))
                    .when(header, |c| c.h(px(TABLE_HEADER_H)))
                    .when(!header, |c| c.min_h(px(TABLE_ROW_MIN_H)).py(px(7.)))
                    .when(right, |c| c.justify_end())
                    .when(!header && !is_last_body, |c| {
                        c.border_b_1().border_color(divider)
                    })
                    .child(
                        markdown_text(cell.id.clone(), cell.source.clone(), cell_style)
                            .whitespace_nowrap()
                            .text_size(px(if header { 12.5 } else { 13. }))
                            .line_height(px(if header { 17. } else { 19. }))
                            .font_weight(if header {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            }),
                    ),
            );
        }
    }

    let table_viewport = div()
        .relative()
        .max_w_full()
        .min_w_0()
        .when(has_body, |container| {
            // Paint the rounded dark body surface across the visible viewport
            // so all four corners stay rounded at every horizontal scroll offset.
            container.child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(px(TABLE_HEADER_H))
                    .bottom_0()
                    .rounded(px(TABLE_BODY_RADIUS))
                    .bg(body_bg)
                    .border_1()
                    .border_color(divider),
            )
        })
        .child(
            div()
                .id(prepared.table_id.clone())
                .track_scroll(&prepared.scroll)
                .max_w_full()
                .min_w_0()
                .flex()
                .overflow_x_scroll()
                .restrict_scroll_to_axis()
                .child(
                    div()
                        .flex_none()
                        .grid()
                        .grid_cols_max_content(col_count as u16)
                        .children(cells),
                ),
        );

    let scroll_body = div()
        .max_w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .child(table_viewport)
        .when(overflows_x, |card| {
            card.child(
                div()
                    .relative()
                    .w_full()
                    .min_w_0()
                    .mt(px(2.))
                    .h(Scrollbar::width())
                    .child(
                        Scrollbar::horizontal(&prepared.scroll)
                            .id(prepared.scrollbar_id.clone())
                            .mode(ScrollbarMode::Always)
                            .viewport_from_layout(),
                    ),
            )
        });

    div()
        .min_w_0()
        .w_full()
        .flex()
        .flex_col()
        .items_start()
        .gap_1()
        .child(
            div()
                .relative()
                .max_w_full()
                .min_w_0()
                .rounded(px(10.))
                .bg(outer_bg)
                .border_1()
                .border_color(outer_border)
                .px(px(3.))
                .pt(px(1.))
                .pb(px(3.))
                .flex()
                .flex_col()
                .child(scroll::isolate_horizontal(
                    prepared.scroll.clone(),
                    Some(prepared.overflow_x.clone()),
                    scroll_body,
                )),
        )
        .when(table.overflow, |view| {
            let source = prepared.raw_source.clone();
            view.child(
                button(prepared.copy_id.clone(), "Copy full table")
                    .small()
                    .on_click(move |_, _, app| {
                        app.write_to_clipboard(ClipboardItem::new_string(source.to_string()))
                    }),
            )
        })
}

fn prose(id: &SharedString, text: &SharedString, role: MarkdownRole, style: &TextViewStyle) -> Div {
    div()
        .min_w_0()
        .typography(role.prose_role())
        .child(markdown_text(id.clone(), text.clone(), style.clone()))
}

fn markdown_text(id: SharedString, source: SharedString, style: TextViewStyle) -> TextView {
    TextView::markdown(id, source)
        .markdown_raw_html(false)
        .style(style)
        .selectable(true)
        .code_block_actions(|code, _, _| code_view::actions(code.lang().as_deref(), &code.code()))
        .shared_code_block_highlighter(CODE_HIGHLIGHTER.clone())
        .link(|link, _| web_link(&link.url).then(|| link.clone()))
}

fn web_link(url: &str) -> bool {
    !url.chars().any(char::is_control)
        && url::Url::parse(url)
            .is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
}

fn refinement(mut element: Div) -> StyleRefinement {
    element.style().clone()
}

fn heading_style(level: u8) -> StyleRefinement {
    let (role, color, space) = match level {
        1 => (TypographyRole::ConversationHeading(1), TEXT, 8.),
        2 => (TypographyRole::ConversationHeading(2), TEXT, 12.),
        3 => (TypographyRole::ConversationHeading(3), GOLD, 10.),
        _ => (TypographyRole::ConversationHeading(4), MUTED, 8.),
    };
    refinement(
        div()
            .typography(role)
            .text_color(rgb(color))
            .pt(px(space))
            .when(level == 2, |heading| {
                heading.pb_1().border_b_1().border_color(rgba(LINE))
            }),
    )
}

fn build_markdown_style() -> TextViewStyle {
    TextViewStyle::default()
        .with_dark(true)
        .with_foreground(rgb(TEXT).into())
        .with_muted_foreground(rgb(MUTED).into())
        .with_link(rgb(LINK_TEXT).into())
        .with_code_background(rgba(code_view::SURFACE).into())
        .with_code_block(refinement(div().pt(px(36.)).rounded(px(code_view::RADIUS))))
        .with_border(rgba(LINE).into())
        .with_heading(heading_style)
        .with_inline_code(HighlightStyle {
            color: Some(rgb(INLINE_CODE).into()),
            ..Default::default()
        })
        .with_inline_code_style(refinement(
            div()
                .typography(TypographyRole::InlineCode)
                .rounded(px(3.))
                .bg(rgba(0x00000066))
                .px(px(3.)),
        ))
        .with_blockquote_style(refinement(
            div()
                .border_l_2()
                .border_color(rgba(LINE))
                .text_color(rgb(MUTED)),
        ))
        // GPUI applies this refinement to the marker, not the item body.
        .with_list_style(refinement(div().text_color(rgb(MUTED))))
}

static MARKDOWN_STYLE: LazyLock<TextViewStyle> = LazyLock::new(build_markdown_style);

fn markdown_style() -> &'static TextViewStyle {
    &MARKDOWN_STYLE
}

#[cfg(test)]
mod tests {
    use super::*;

    fn display_for(source: &str) -> Display {
        display_with_scope(source, "test")
    }

    fn display_with_scope(source: &str, scope: &str) -> Display {
        let mut display = Display::default();
        let source = SharedString::from(source.to_owned());
        display.sync(&source, scope);
        display
    }

    #[test]
    fn fenced_commands_keep_language_and_indentation() {
        let source = "Run this\n\n~~~cmd\n  echo a\n  echo b\n~~~\n\nDone";
        let display = display_for(source);
        assert!(matches!(
            &display.segments[..],
            [
                PreparedSegment::Prose { .. },
                PreparedSegment::Code {
                    language: Some(language),
                    text,
                    ..
                },
                PreparedSegment::Prose { .. }
            ] if language.as_ref() == "cmd" && text.as_ref() == "  echo a\n  echo b"
        ));
    }

    fn first_table(document: &Document) -> &Table {
        let BlockKind::Table(table) = &document.blocks[0].kind else {
            panic!("expected a table")
        };
        table
    }

    #[test]
    fn tables_keep_escaped_pipes_and_align_only_numeric_columns() {
        let input = "| Name | Time | Rate |\n|---|---:|---:|\n| **a\\|b** | 1,234 ms | 90% |\n| short | 1.3s |\n";
        let document = Document::parse(input).unwrap();
        let table = first_table(&document);
        assert_eq!(table.rows[1][0], "**a\\|b**");
        assert_eq!(table.right, [false, true, false]);
        let input = format!("| a |\n|---|\n{}", "| 1 |\n".repeat(44));
        let document = Document::parse(&input).unwrap();
        let table = first_table(&document);
        assert!(table.overflow);
        assert_eq!(table.rows.len(), 40);
        let input = "| 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9 |\n|---|---|---|---|---|---|---|---|---|\n\n[docs]: https://example.org";
        let document = Document::parse(input).unwrap();
        let table = first_table(&document);
        assert!(table.overflow);
        assert_eq!(table.rows[0].len(), 8);
        assert_eq!(document.definitions.trim(), "[docs]: https://example.org");
    }

    #[test]
    fn long_documents_can_expand_without_losing_markdown_blocks() {
        let source = (0..300)
            .map(|i| format!("## Section {i}\n\n"))
            .collect::<String>();
        let document = Document::parse(&source).unwrap();
        assert_eq!(document.visible_blocks().count(), 300);
        let mut display = display_for(&source);
        assert_eq!(display.segments.len(), 1);
        let PreparedSegment::Prose { text: preview, .. } = &display.segments[0] else {
            panic!("expected prose preview")
        };
        assert_eq!(
            preview
                .lines()
                .filter(|line| line.starts_with("## "))
                .count(),
            256
        );
        display.expanded = true;
        let source = SharedString::from(source.clone());
        display.sync(&source, "test");
        let PreparedSegment::Prose { text: full, .. } = &display.segments[0] else {
            panic!("expected expanded prose")
        };
        assert_eq!(full.as_ref(), source.as_ref());
        for level in 1..=6 {
            let style = heading_style(level);
            let spec = TypographyRole::ConversationHeading(level).spec();
            assert_eq!(style.text.font_size, Some(px(spec.size).into()));
            assert_eq!(style.text.line_height, Some(px(spec.line_height).into()));
        }
    }

    #[test]
    fn definitions_are_parser_context_across_prose_and_table_segments() {
        let source = "[first][docs]\n\n[docs]: https://example.org\n\n## **Second** section with `code`\n\n| Link |\n|---|\n| [third][docs] |\n\n[end]: https://example.net\n";
        let document = Document::parse(source).unwrap();
        assert_eq!(document.visible_blocks().count(), 3);
        assert!(document.definitions.contains("[end]: https://example.net"));
        let display = display_for(source);
        let [
            PreparedSegment::Prose { text: first, .. },
            PreparedSegment::Prose { text: second, .. },
            PreparedSegment::Table { prepared, .. },
        ] = &display.segments[..]
        else {
            panic!("expected two prose ranges and a table")
        };
        assert!(first.trim_end().ends_with("[first][docs]"));
        assert!(
            second
                .trim_end()
                .ends_with("## **Second** section with `code`")
        );
        assert_eq!(prepared.table.rows[1][0], "[third][docs]");
    }

    #[test]
    fn append_reuses_unchanged_segments_and_matches_a_fresh_parse() {
        let chunks = [
            "Intro paragraph with **bold** and `code`.\n\n[docs]: https://example.org\n\n",
            "## Heading\n\n- one\n",
            "- two\n\n",
            "~~~rust\nfn main() {\n",
            "    println!(\"hi\");\n}\n~~~\n\n",
            "| Name | Count |\n|---|---:|\n| a | 1 |\n\n",
            "Closing [link][docs].\n\n",
            "Final paragraph.\n",
        ];
        let mut display = Display::default();
        let mut current = String::new();
        let scope = SharedString::from("test");
        let mut first_prose_ptr = None;
        for chunk in chunks {
            current.push_str(chunk);
            let source = SharedString::from(current.clone());
            display.sync(&source, scope.as_ref());
            if first_prose_ptr.is_none()
                && let Some(PreparedSegment::Prose { text, .. }) = display.segments.first()
            {
                first_prose_ptr = Some(text.as_ptr());
            }
        }
        let fresh = display_for(&current);
        assert_eq!(display.document, fresh.document);
        let signatures = |display: &Display| {
            display
                .segments
                .iter()
                .map(|segment| match segment {
                    PreparedSegment::Prose { id, text, .. } => {
                        format!("P:{id}:{}", text.as_ref())
                    }
                    PreparedSegment::Table { prepared, .. } => {
                        format!("T:{}:{}", prepared.table.rows.len(), prepared.raw_source)
                    }
                    PreparedSegment::Code {
                        id, language, text, ..
                    } => format!("C:{id}:{language:?}:{}", text.as_ref()),
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(signatures(&display), signatures(&fresh));
        if let Some(PreparedSegment::Prose { text, .. }) = display.segments.first() {
            assert_eq!(first_prose_ptr, Some(text.as_ptr()));
        }
    }

    #[test]
    fn incremental_append_matches_full_parse_at_every_character() {
        let documents = [
            "# Title\n\nParagraph with **bold**, *italic* and `code`.\n\n- one\n- two\n\n> quote\n\n| A | B |\n|---|---:|\n| x | 1 |\n",
            "Intro\n\n```rust\nfn main() {\n    let x = 1;\n}\n```\n\nAfter [link][docs].\n\n[docs]: https://example.org\n\nTail.\n",
            "Unicode 中文 café\r\n\r\n3. third\r\n   continuation\r\n\r\n~~~cmd\r\n  echo hi\r\n~~~\r\n",
        ];
        for document in documents {
            let mut display = Display::default();
            let scope = SharedString::from("stream");
            let mut current = String::new();
            for ch in document.chars() {
                current.push(ch);
                let source = SharedString::from(current.clone());
                display.sync(&source, scope.as_ref());
                let expected = Document::parse(&current);
                assert_eq!(display.document, expected, "prefix: {current:?}");
                let fresh = display_for(&current);
                let signature = |display: &Display| {
                    display
                        .segments
                        .iter()
                        .map(|segment| match segment {
                            PreparedSegment::Prose {
                                offset, end, text, ..
                            } => {
                                format!("P:{offset}:{end}:{}", text.as_ref())
                            }
                            PreparedSegment::Table {
                                offset,
                                end,
                                prepared,
                                ..
                            } => {
                                format!("T:{offset}:{end}:{}", prepared.raw_source)
                            }
                            PreparedSegment::Code {
                                offset, end, text, ..
                            } => {
                                format!("C:{offset}:{end}:{}", text.as_ref())
                            }
                        })
                        .collect::<Vec<_>>()
                };
                assert_eq!(
                    signature(&display),
                    signature(&fresh),
                    "prefix: {current:?}"
                );
            }
        }
    }

    #[test]
    fn quote_rule_and_list_palette_are_explicit() {
        let style = markdown_style();
        assert_eq!(
            style.blockquote_style().border_widths.left,
            Some(px(2.).into())
        );
        assert_eq!(style.list_style().text.color, Some(rgb(MUTED).into()));
        assert_eq!(style.foreground(), rgb(TEXT).into());
    }

    #[test]
    fn unpaired_markers_remain_text_and_links_require_web_urls() {
        assert_eq!(
            to_mdast("plain", &ParseOptions::gfm()).unwrap().to_string(),
            "plain"
        );
        for marker in ["*", "**", "`", "["] {
            let literal = format!("before {marker} after");
            assert_eq!(
                to_mdast(&literal, &ParseOptions::gfm())
                    .unwrap()
                    .to_string(),
                literal
            );
        }
        for inline in [
            "*paired*",
            "**paired**",
            "`paired`",
            "[paired](https://example.org)",
        ] {
            assert_eq!(
                to_mdast(inline, &ParseOptions::gfm()).unwrap().to_string(),
                "paired"
            );
        }
        assert!(web_link("https://example.org"));
        assert!(!web_link("file:///C:/secret"));
        assert!(!web_link("javascript:alert(1)"));
    }

    #[test]
    fn markdown_lists_keep_order_tasks_nesting_and_continuations() {
        let source = "3. Main item\n   continues here\n\n   - [x] Done\n   - [ ] Open\n";
        let Node::Root(root) = to_mdast(source, &ParseOptions::gfm()).unwrap() else {
            panic!()
        };
        let Node::List(list) = &root.children[0] else {
            panic!()
        };
        assert_eq!(list.start, Some(3));
        let Node::ListItem(item) = &list.children[0] else {
            panic!()
        };
        assert!(item.children[0].to_string().contains("continues here"));
        let Node::List(nested) = &item.children[1] else {
            panic!()
        };
        for (node, expected) in nested.children.iter().zip([true, false]) {
            let Node::ListItem(task) = node else { panic!() };
            assert_eq!(task.checked, Some(expected));
        }
    }

    #[test]
    fn muted_palette_has_body_text_contrast_on_dark_surfaces() {
        fn luminance(color: u32) -> f64 {
            [(16, 0.2126), (8, 0.7152), (0, 0.0722)]
                .into_iter()
                .map(|(shift, weight)| {
                    let c = ((color >> shift) & 255) as f64 / 255.;
                    let linear = if c <= 0.04045 {
                        c / 12.92
                    } else {
                        ((c + 0.055) / 1.055).powf(2.4)
                    };
                    weight * linear
                })
                .sum()
        }
        for text in [MUTED, DIM] {
            for surface in [SHELL >> 8, CARD >> 8] {
                assert!((luminance(text) + 0.05) / (luminance(surface) + 0.05) >= 4.5);
            }
        }
    }
}
