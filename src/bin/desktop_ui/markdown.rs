use super::{code_view, history::RowMeasurement, theme::*};
use ::markdown::{ParseOptions, mdast::Node, to_mdast};
use gpui_kit::base::SelectableText;
use gpui_kit::base::text::{CodeBlock, TextView, TextViewStyle};
use gpui_kit::component::{Sizable, button::ButtonVariants};
use gpui_kit::{
    App, ClipboardItem, Div, FontWeight, HighlightStyle, IntoElement, RenderOnce, SharedString,
    StyleRefinement, ViewElement, Window, div, prelude::*, px, rgb, rgba,
};
use std::{
    ops::Range,
    sync::{Arc, LazyLock},
};

const BLOCK_LIMIT: usize = 256;
const TABLE_ROWS: usize = 40;
const TABLE_COLUMNS: usize = 8;

type CodeHighlighter = dyn Fn(&CodeBlock) -> Vec<(Range<usize>, HighlightStyle)> + Send + Sync;

// TextView treats a different highlighter allocation as a layout change and preserves the old selection.
static CODE_HIGHLIGHTER: LazyLock<Arc<CodeHighlighter>> =
    LazyLock::new(|| Arc::new(|code| code_view::highlights(code.lang().as_deref(), &code.code())));

pub(super) struct Markdown {
    source: SharedString,
    scope: SharedString,
    row: RowMeasurement,
}

impl Markdown {
    pub(super) fn new(source: &str, scope: impl Into<SharedString>, row: RowMeasurement) -> Self {
        Self {
            source: source.to_owned().into(),
            scope: scope.into(),
            row,
        }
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
    document: Option<Document>,
    source: SharedString,
    expanded: bool,
    outline_open: bool,
}

impl RenderOnce for Markdown {
    fn render(self, window: &mut Window, app: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state(self.scope.clone(), app, |_, _| Display::default());
        if state.read(app).source != self.source {
            state.update(app, |display, _| {
                display.document = Document::parse(&self.source);
                display.source = self.source.clone();
            });
        }
        let display = state.read(app);
        let mut out = div().min_w_0().flex().flex_col().gap_2();
        let Some(document) = &display.document else {
            return out
                .text_size(px(15.))
                .line_height(px(24.))
                .text_color(rgb(TEXT))
                .child(SelectableText::new(
                    SharedString::from(format!("{}-plain", self.scope)),
                    self.source,
                ));
        };
        let total = document.visible_blocks().count();
        let visible = if display.expanded {
            total
        } else {
            total.min(BLOCK_LIMIT)
        };
        let definitions = &document.definitions;
        let style = markdown_style();
        if total > 20 && !document.outline.is_empty() {
            let open = display.outline_open;
            let outline_state = state.clone();
            let row = self.row.clone();
            out = out.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .items_start()
                    .border_l_1()
                    .border_color(rgba(LINE))
                    .pl_2()
                    .child(
                        button(format!("{}-outline", self.scope), "Outline")
                            .ghost()
                            .small()
                            .aria_expanded(open)
                            .on_click(move |_, _, app| {
                                outline_state.update(app, |display, cx| {
                                    display.outline_open = !display.outline_open;
                                    cx.notify();
                                });
                                row.invalidate(app);
                            }),
                    )
                    .when(open, |panel| {
                        panel.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .text_size(px(13.))
                                .text_color(rgb(MUTED))
                                .children(document.outline.iter().cloned()),
                        )
                    }),
            );
        }
        for segment in document.segments(&self.source, visible) {
            out = out.child(match segment {
                Segment::Prose { offset, text } => {
                    prose(&self.scope, offset, text, definitions, &style)
                }
                Segment::Table {
                    offset,
                    text,
                    table,
                } => render_table(table, &self.scope, text, offset, definitions, &style),
                Segment::Code {
                    offset,
                    language,
                    text,
                } => code_view::fenced(
                    SharedString::from(format!("{}-{offset}-code", self.scope)),
                    language,
                    text,
                    &self.row,
                ),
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

#[derive(Default)]
struct Document {
    blocks: Vec<Block>,
    outline: Vec<String>,
    definitions: String,
}

struct Block {
    range: Range<usize>,
    kind: BlockKind,
}

enum BlockKind {
    Prose,
    Definition,
    Table(Table),
    Code {
        language: Option<String>,
        text: String,
    },
}

enum Segment<'a> {
    Prose {
        offset: usize,
        text: &'a str,
    },
    Table {
        offset: usize,
        text: &'a str,
        table: &'a Table,
    },
    Code {
        offset: usize,
        language: Option<&'a str>,
        text: &'a str,
    },
}

impl Document {
    fn parse(source: &str) -> Option<Self> {
        Self::from_root(source, to_mdast(source, &ParseOptions::gfm()).ok()?)
    }

    fn from_root(source: &str, root: Node) -> Option<Self> {
        let Node::Root(root) = root else { return None };
        let mut document = Self::default();
        for node in &root.children {
            let Some(range) = source_range(node) else {
                continue;
            };
            if let Node::Heading(heading) = node
                && heading.depth == 2
            {
                let label = heading
                    .children
                    .iter()
                    .map(Node::to_string)
                    .collect::<String>();
                document.outline.push(label);
            }
            let kind = match node {
                Node::Table(table) => BlockKind::Table(Table::parse(source, table)),
                Node::Code(code) => BlockKind::Code {
                    language: code.lang.clone(),
                    text: code.value.clone(),
                },
                Node::Definition(_) => {
                    document.definitions.push_str(source.get(range.clone())?);
                    document.definitions.push('\n');
                    BlockKind::Definition
                }
                _ => BlockKind::Prose,
            };
            document.blocks.push(Block { range, kind });
        }
        Some(document)
    }

    fn visible_blocks(&self) -> impl Iterator<Item = &Block> {
        self.blocks
            .iter()
            .filter(|block| !matches!(block.kind, BlockKind::Definition))
    }

    fn segments<'a>(&'a self, source: &'a str, visible: usize) -> Vec<Segment<'a>> {
        let end = self
            .visible_blocks()
            .nth(visible)
            .map_or(source.len(), |block| block.range.start);
        let mut segments = Vec::new();
        let mut start = 0;
        let push_prose = |segments: &mut Vec<_>, start, stop| {
            if let Some(text) = source
                .get(start..stop)
                .filter(|text| !text.trim().is_empty())
            {
                segments.push(Segment::Prose {
                    offset: start,
                    text,
                });
            }
        };
        for block in self
            .blocks
            .iter()
            .take_while(|block| block.range.start < end)
        {
            if matches!(block.kind, BlockKind::Prose) {
                continue;
            }
            push_prose(&mut segments, start, block.range.start);
            match &block.kind {
                BlockKind::Table(table) => segments.push(Segment::Table {
                    offset: block.range.start,
                    text: &source[block.range.clone()],
                    table,
                }),
                BlockKind::Code { language, text } => segments.push(Segment::Code {
                    offset: block.range.start,
                    language: language.as_deref(),
                    text,
                }),
                BlockKind::Definition | BlockKind::Prose => {}
            }
            start = block.range.end;
        }
        push_prose(&mut segments, start, end);
        segments
    }
}

fn source_range(node: &Node) -> Option<Range<usize>> {
    node.position().map(|pos| pos.start.offset..pos.end.offset)
}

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

fn render_table(
    table: &Table,
    scope: &str,
    source: &str,
    offset: usize,
    definitions: &str,
    style: &TextViewStyle,
) -> Div {
    let grid = rgba(0x383838ff);
    let columns = table.right.iter().enumerate().map(|(col, &right)| {
        div()
            .flex()
            .flex_col()
            .flex_none()
            .when(col > 0, |column| column.border_l_1().border_color(grid))
            .children(table.rows.iter().enumerate().map(move |(row, cells)| {
                let content = cells.get(col).map_or("", String::as_str);
                let header = row == 0;
                let id = SharedString::from(format!("{scope}-{offset}-{row}-{col}"));
                let cell_style = style
                    .clone()
                    .with_foreground(rgb(if header { MUTED } else { TEXT }).into());
                div()
                    .h(px(27.))
                    .flex()
                    .items_center()
                    .px(px(8.))
                    .when(right, |cell| cell.justify_end())
                    .when(row + 1 < table.rows.len(), |cell| {
                        cell.border_b_1().border_color(grid)
                    })
                    .when(header, |cell| {
                        cell.text_size(px(12.)).font_weight(FontWeight::SEMIBOLD)
                    })
                    .when(!header && row % 2 == 0, |cell| {
                        cell.bg(rgba((CARD & 0xffffff00) | 0x80))
                    })
                    .child(
                        markdown_text(id, content, definitions, cell_style)
                            .text_size(px(if header { 12. } else { 14. }))
                            .line_height(px(20.))
                            .font_weight(if header {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .whitespace_nowrap(),
                    )
            }))
    });
    div()
        .min_w_0()
        .w_full()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .id(SharedString::from(format!("{scope}-{offset}-table")))
                .w_full()
                .flex()
                .overflow_x_scroll()
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .border_1()
                        .border_color(grid)
                        .rounded_md()
                        .overflow_hidden()
                        .children(columns),
                ),
        )
        .when(table.overflow, |view| {
            let source = source.to_owned();
            view.child(
                button(format!("{scope}-{offset}-copy-table"), "Copy full table")
                    .small()
                    .on_click(move |_, _, app| {
                        app.write_to_clipboard(ClipboardItem::new_string(source.clone()))
                    }),
            )
        })
}

fn prose(scope: &str, offset: usize, text: &str, definitions: &str, style: &TextViewStyle) -> Div {
    div().min_w_0().child(
        markdown_text(
            SharedString::from(format!("{scope}-{offset}-prose")),
            text,
            definitions,
            style.clone(),
        )
        .text_size(px(15.))
        .line_height(px(24.)),
    )
}

fn markdown_text(
    id: SharedString,
    text: &str,
    definitions: &str,
    style: TextViewStyle,
) -> TextView {
    let source = if definitions.is_empty() {
        text.to_owned()
    } else {
        format!("{definitions}\n{text}")
    };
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
        && reqwest::Url::parse(url)
            .is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
}

fn refinement(mut element: Div) -> StyleRefinement {
    element.style().clone()
}

fn heading_style(level: u8) -> StyleRefinement {
    let (size, weight, color, space) = match level {
        1 => (22., FontWeight::BOLD, TEXT, 8.),
        2 => (18., FontWeight::SEMIBOLD, TEXT, 12.),
        3 => (15., FontWeight::SEMIBOLD, GOLD, 10.),
        _ => (14., FontWeight::SEMIBOLD, MUTED, 8.),
    };
    refinement(
        div()
            .text_size(px(size))
            .font_weight(weight)
            .text_color(rgb(color))
            .pt(px(space))
            .when(level == 2, |heading| {
                heading.pb_1().border_b_1().border_color(rgba(LINE))
            }),
    )
}

fn markdown_style() -> TextViewStyle {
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
                .font_family("Consolas")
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fenced_commands_keep_language_and_indentation() {
        let source = "Run this\n\n~~~cmd\n  echo a\n  echo b\n~~~\n\nDone";
        let document = Document::parse(source).unwrap();
        let segments = document.segments(source, 3);
        assert!(matches!(
            &segments[..],
            [
                Segment::Prose { .. },
                Segment::Code {
                    language: Some("cmd"),
                    text: "  echo a\n  echo b",
                    ..
                },
                Segment::Prose { .. }
            ]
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
        assert_eq!(document.outline.len(), 300);
        assert_eq!(document.visible_blocks().count(), 300);
        let [Segment::Prose { text: preview, .. }] = document.segments(&source, BLOCK_LIMIT)[..]
        else {
            panic!("expected prose preview")
        };
        assert_eq!(
            preview
                .lines()
                .filter(|line| line.starts_with("## "))
                .count(),
            256
        );
        let [Segment::Prose { text: full, .. }] = document.segments(&source, 300)[..] else {
            panic!("expected expanded prose")
        };
        assert_eq!(full, source);
        for level in 1..=6 {
            let style = heading_style(level);
            assert_eq!(
                style.text.font_size,
                heading_style(level.min(4)).text.font_size
            );
        }
    }

    #[test]
    fn definitions_are_parser_context_and_outline_labels_are_plain_text() {
        let source = "[first][docs]\n\n[docs]: https://example.org\n\n## **Second** section with `code`\n\n| Link |\n|---|\n| [third][docs] |\n\n[end]: https://example.net\n";
        let document = Document::parse(source).unwrap();
        assert_eq!(document.outline, ["Second section with code"]);
        assert_eq!(document.visible_blocks().count(), 3);
        assert!(document.definitions.contains("[end]: https://example.net"));
        let segments = document.segments(source, 3);
        let [
            Segment::Prose { text: first, .. },
            Segment::Prose { text: second, .. },
            Segment::Table { table, .. },
        ] = &segments[..]
        else {
            panic!("expected two prose ranges and a table")
        };
        assert_eq!(first.trim(), "[first][docs]");
        assert_eq!(second.trim(), "## **Second** section with `code`");
        assert_eq!(table.rows[1][0], "[third][docs]");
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
