use super::*;

pub(crate) fn patch_body(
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

pub(super) struct DisplayLine {
    pub(super) old: Option<usize>,
    pub(super) new: Option<usize>,
    pub(super) kind: Kind,
    pub(super) text: SharedString,
    pub(super) highlights: Vec<(Range<usize>, HighlightStyle)>,
}

pub(super) fn display_lines(path: &str, patch: &str) -> (Vec<DisplayLine>, bool) {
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
                let tint = if line.kind == Kind::Added {
                    ADD_WORD_BG
                } else {
                    REMOVE_WORD_BG
                };
                highlights = emphasize_tab_range(line.text, changed, highlights, text.len(), tint);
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
