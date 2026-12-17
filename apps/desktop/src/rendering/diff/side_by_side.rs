use super::*;

pub(crate) fn side_by_side_body(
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

pub(super) enum SbsDisplayRow {
    Hunk(SharedString),
    Pair {
        left: Option<SbsCell>,
        right: Option<SbsCell>,
    },
}

pub(super) struct SbsCell {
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
            .font_family(MONO_FONT)
            .with_font_fallbacks(typography::mono_fallbacks())
            .text_size(px(typography::DIFF_SIZE))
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

pub(super) fn sbs_display_lines(path: &str, patch: &str) -> (Vec<SbsDisplayRow>, bool) {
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
                out.push(SbsDisplayRow::Pair {
                    left: build_sbs_cell(
                        left,
                        |text| {
                            before
                                .as_mut()
                                .map(|h| highlight_code_line(h, text, 0))
                                .unwrap_or_default()
                        },
                        REMOVE_WORD_BG,
                    ),
                    right: build_sbs_cell(
                        right,
                        |text| {
                            after
                                .as_mut()
                                .map(|h| highlight_code_line(h, text, 0))
                                .unwrap_or_default()
                        },
                        ADD_WORD_BG,
                    ),
                });
            }
        }
    }
    (out, false)
}

fn build_sbs_cell(
    cell: Option<optimal_core::presentation::diff::SideCell<'_>>,
    highlight: impl FnOnce(&str) -> Vec<(Range<usize>, HighlightStyle)>,
    tint: u32,
) -> Option<SbsCell> {
    let cell = cell?;
    let text = cell.text.replace('\t', "    ");
    let mut highlights = highlight(&text);
    if let Some(changed) = cell.changed {
        highlights = emphasize_tab_range(cell.text, changed, highlights, text.len(), tint);
    }
    Some(SbsCell {
        number: cell.line_number,
        kind: cell.kind,
        text: text.into(),
        highlights,
    })
}

fn sbs_cell_view(
    cell: Option<&SbsCell>,
    row_id: SharedString,
    doc_order: u64,
    border_right: bool,
) -> Div {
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
        .when(border_right, |pane| {
            pane.border_r_1().border_color(rgba(LINE))
        })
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
