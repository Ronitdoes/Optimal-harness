use crate::app::{Desktop, Reply, theme::*};
use gpui_kit::component::{
    Selectable, Sizable,
    input::{Input, InputEvent, InputState},
};
use gpui_kit::{
    Context, Div, Entity, HighlightStyle, ListHorizontalSizingBehavior, SharedString, TextRun,
    UniformListScrollHandle, Window, WindowTextSystem, base::SelectableText, div, prelude::*,
    px, rgb, rgba, uniform_list,
};
use optimal_runtime::protocol::desktop::{DirectoryEntry, EntryKind, Frame, Request, SourceLine};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    path::Path,
    sync::{Arc, OnceLock},
};
use syntect::{easy::HighlightLines, highlighting::ThemeSet, parsing::SyntaxSet};

pub enum Pending {
    Directory(String, u64),
    Source(u64),
}

pub enum Load<T> {
    Pending(u64),
    Ready(T),
    Failed(String),
}

struct Directory {
    entries: Vec<DirectoryEntry>,
    truncated: bool,
}

struct Source {
    lines: Arc<[PreviewLine]>,
    widest_line: Option<usize>,
    truncated: bool,
    next_line: Option<usize>,
}

struct PreviewLine {
    number: usize,
    text: SharedString,
    highlights: Vec<(Range<usize>, HighlightStyle)>,
}

pub(crate) fn code_syntaxes() -> &'static SyntaxSet {
    static SYNTAXES: OnceLock<SyntaxSet> = OnceLock::new();
    SYNTAXES.get_or_init(SyntaxSet::load_defaults_nonewlines)
}

pub(crate) fn code_highlighter(
    syntax: &syntect::parsing::SyntaxReference,
) -> HighlightLines<'static> {
    static THEMES: OnceLock<ThemeSet> = OnceLock::new();
    HighlightLines::new(
        syntax,
        &THEMES.get_or_init(ThemeSet::load_defaults).themes["base16-ocean.dark"],
    )
}

pub(crate) fn vivid_syntax_color(mut color: gpui_kit::Hsla) -> gpui_kit::Hsla {
    if color.s < 0.16 {
        // Lift monochrome foreground tokens to crisp white-silver while keeping
        // comments slightly dimmer for clear visual separation.
        if color.l >= 0.58 {
            color.h = 0.59;
            color.s = 0.14;
            color.l = 0.90;
        } else {
            color.h = 0.59;
            color.s = 0.12;
            color.l = color.l.clamp(0.55, 0.64);
        }
    } else {
        color.s = (color.s * 1.45 + 0.30).clamp(0.62, 0.94);
        color.l = color.l.clamp(0.68, 0.78);
    }
    color
}

pub(crate) fn highlight_code_line(
    highlighter: &mut HighlightLines<'_>,
    text: &str,
    mut offset: usize,
) -> Vec<(Range<usize>, HighlightStyle)> {
    highlighter
        .highlight_line(text, code_syntaxes())
        .unwrap_or_default()
        .into_iter()
        .map(|(style, token)| {
            let start = offset;
            offset += token.len();
            let color = style.foreground;
            let ink = u32::from_be_bytes([0, color.r, color.g, color.b]);
            let hsla = vivid_syntax_color(rgb(ink).into());
            (
                start..offset,
                HighlightStyle {
                    color: Some(hsla),
                    ..Default::default()
                },
            )
        })
        .collect()
}

pub(crate) fn source_syntax(path: &str) -> Option<&'static syntect::parsing::SyntaxReference> {
    let syntaxes = code_syntaxes();
    let name = Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(path);
    syntaxes.find_syntax_by_extension(name).or_else(|| {
        let extension = name.rsplit_once('.')?.1;
        syntaxes.find_syntax_by_extension(extension).or_else(|| {
            matches!(extension, "ts" | "tsx" | "jsx" | "mjs" | "cjs")
                .then(|| syntaxes.find_syntax_by_extension("js"))
                .flatten()
        })
    })
}

fn highlight_source(path: &str, lines: Vec<SourceLine>) -> Vec<PreviewLine> {
    let syntax = source_syntax(path).or_else(|| {
        lines
            .first()
            .and_then(|line| code_syntaxes().find_syntax_by_first_line(&line.text))
    });
    let mut highlighter = syntax.map(code_highlighter);
    lines
        .into_iter()
        .map(|line| {
            let text = line.text.replace('\t', "    ");
            let highlights = highlighter
                .as_mut()
                .map(|highlighter| highlight_code_line(highlighter, &text, 0))
                .unwrap_or_default();
            PreviewLine {
                number: line.number,
                text: text.into(),
                highlights,
            }
        })
        .collect()
}

struct Tab {
    path: String,
    start_line: usize,
    history: Vec<usize>,
    source: Load<Source>,
    scroll: UniformListScrollHandle,
    wheel: crate::app::scroll::Wheel,
}

pub struct Files {
    pub filter: Entity<InputState>,
    folders: BTreeMap<String, Load<Directory>>,
    expanded: BTreeSet<String>,
    tab: Option<Tab>,
    sequence: u64,
}

impl Files {
    pub fn new(window: &mut Window, cx: &mut Context<Desktop>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter files"));
        cx.subscribe(&filter, |_, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        Self {
            filter,
            folders: BTreeMap::new(),
            expanded: BTreeSet::new(),
            tab: None,
            sequence: 0,
        }
    }

    pub fn reset(&mut self, window: &mut Window, cx: &mut Context<Desktop>) {
        self.folders.clear();
        self.expanded.clear();
        self.close_preview();
        self.filter
            .update(cx, |input, cx| input.set_value("", window, cx));
    }

    pub fn is_preview_open(&self) -> bool {
        self.tab.is_some()
    }

    pub fn close_preview(&mut self) {
        if let Some(tab) = self.tab.take() {
            tab.wheel.cancel();
        }
    }

    pub fn apply(
        &mut self,
        pending: Pending,
        result: Result<Frame, String>,
        cx: &mut Context<Desktop>,
    ) {
        match pending {
            Pending::Directory(path, id) => {
                let Some(state @ Load::Pending(_)) = self.folders.get_mut(&path) else {
                    return;
                };
                if !matches!(state, Load::Pending(sequence) if *sequence == id) {
                    return;
                }
                *state = match result {
                    Ok(Frame::WorkspaceDirectory {
                        mut entries,
                        truncated,
                    }) => {
                        entries.sort_by(|left, right| {
                            (left.kind != EntryKind::Directory)
                                .cmp(&(right.kind != EntryKind::Directory))
                                .then_with(|| left.path.cmp(&right.path))
                        });
                        Load::Ready(Directory { entries, truncated })
                    }
                    Err(message) => Load::Failed(message),
                    _ => Load::Failed(
                        "The service returned an unexpected directory response.".into(),
                    ),
                };
            }
            Pending::Source(id) => {
                let Some(tab) = &mut self.tab else { return };
                if !matches!(tab.source, Load::Pending(sequence) if sequence == id) {
                    return;
                }
                match result {
                    Ok(Frame::WorkspaceFile {
                        lines,
                        truncated,
                        next_line,
                    }) => {
                        let path = tab.path.clone();
                        let fonts = cx.text_system().clone();
                        let prepare = cx.background_executor().spawn(async move {
                            let lines = highlight_source(&path, lines);
                            // Measure with the same font and highlight runs used to paint
                            // the preview, including Unicode fallback fonts.
                            let text_system = WindowTextSystem::new(fonts);
                            let font = typography::mono_font(gpui_kit::FontWeight::NORMAL);
                            let widest_line = lines
                                .iter()
                                .map(|line| {
                                    let run = TextRun {
                                        len: line.text.len(),
                                        font: font.clone(),
                                        color: rgb(TEXT).into(),
                                        background_color: None,
                                        underline: None,
                                        strikethrough: None,
                                    };
                                    // Highlight runs can affect shaping boundaries.
                                    let runs = line
                                        .highlights
                                        .iter()
                                        .map(|(range, highlight)| TextRun {
                                            len: range.len(),
                                            color: highlight.color.unwrap_or(run.color),
                                            ..run.clone()
                                        })
                                        .collect::<Vec<_>>();
                                    let runs = if runs.is_empty() {
                                        std::slice::from_ref(&run)
                                    } else {
                                        &runs
                                    };
                                    text_system
                                        .layout_line(
                                            line.text.clone(),
                                            px(UI_FONT_SIZE),
                                            runs,
                                            None,
                                        )
                                        .width
                                })
                                .enumerate()
                                .max_by(|(_, a), (_, b)| f32::from(*a).total_cmp(&f32::from(*b)))
                                .map(|(index, _)| index);
                            Source {
                                lines: lines.into(),
                                widest_line,
                                truncated,
                                next_line,
                            }
                        });
                        cx.spawn(async move |desktop, cx| {
                            let source = prepare.await;
                            let _ = desktop.update(cx, |this, cx| {
                                if let Some(tab) = &mut this.files.tab
                                    && matches!(tab.source, Load::Pending(sequence) if sequence == id)
                                {
                                    tab.source = Load::Ready(source);
                                    cx.notify();
                                }
                            });
                        }).detach();
                    }
                    Err(message) => tab.source = Load::Failed(message),
                    _ => {
                        tab.source =
                            Load::Failed("The service returned an unexpected file response.".into())
                    }
                }
            }
        }
    }
}

impl Desktop {
    pub(crate) fn load_workspace_root(&mut self) {
        if !self.files.folders.contains_key(".") {
            self.load_directory(".");
        }
    }

    fn load_directory(&mut self, path: &str) {
        if let Some(key) = self.selected.clone() {
            self.files.sequence += 1;
            let id = self.files.sequence;
            self.files
                .folders
                .insert(path.to_owned(), Load::Pending(id));
            self.send(
                Request::WorkspaceDirectory {
                    key,
                    path: path.to_owned(),
                },
                Reply::Workspace(Pending::Directory(path.to_owned(), id)),
            );
        }
    }

    fn toggle_directory(&mut self, path: &str) {
        if self.files.expanded.remove(path) {
            return;
        }
        self.files.expanded.insert(path.to_owned());
        if !matches!(
            self.files.folders.get(path),
            Some(Load::Ready(_) | Load::Pending(_))
        ) {
            self.load_directory(path);
        }
    }

    fn open_source(&mut self, path: &str, start_line: usize, history: Vec<usize>) {
        if let Some(key) = self.selected.clone() {
            if self.files.tab.as_ref().is_none_or(|tab| tab.path != path)
                && self.diff_preview.is_none()
                && self.plan_preview.is_none()
            {
                self.motion.open_preview();
            }
            self.close_run_diff_preview();
            self.close_plan_preview();
            self.files.sequence += 1;
            let id = self.files.sequence;
            self.files.close_preview();
            self.files.tab = Some(Tab {
                path: path.to_owned(),
                start_line,
                history,
                source: Load::Pending(id),
                scroll: UniformListScrollHandle::new(),
                wheel: Default::default(),
            });
            self.send(
                Request::WorkspaceFile {
                    key,
                    path: path.to_owned(),
                    start_line,
                },
                Reply::Workspace(Pending::Source(id)),
            );
        }
    }

    fn refresh_files(&mut self) {
        let expanded = self.files.expanded.clone();
        self.load_directory(".");
        for path in expanded {
            self.load_directory(&path);
        }
    }

    pub(crate) fn file_browser(&self, width: f32, cx: &mut Context<Self>) -> Div {
        let filter = self.files.filter.read(cx).value().trim().to_lowercase();
        let mut rows = Vec::new();
        self.directory_rows(".", 0, &filter, &mut rows, cx);
        panel(width)
            .child(
                panel_header("Workspace files").child(
                    div()
                        .flex()
                        .child(
                            icon_button("refresh-files", REFRESH, "Refresh files").on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.refresh_files();
                                    cx.notify();
                                }),
                            ),
                        )
                        .child(icon_button("close-files", CLOSE, "Close files").on_click(
                            cx.listener(|this, _, _, cx| {
                                this.toggle_pane(crate::app::RightPane::Files, cx);
                            }),
                        )),
                ),
            )
            .child(
                div().p_3().child(
                    Input::new(&self.files.filter)
                        .prefix(icon(SEARCH, 14.))
                        .aria_label("Filter workspace files")
                        .small()
                        .text_size(px(UI_FONT_SIZE)),
                ),
            )
            .child(
                self.tree_scroll.vertical(
                    div()
                        .id("workspace-tree")
                        .min_h_0()
                        .flex_1()
                        .px_2()
                        .pb_3()
                        .when(self.selected.is_none(), |tree| {
                            tree.child(muted("Open a session to browse its workspace.").p_2())
                        })
                        .when(
                            rows.is_empty() && !filter.is_empty() && self.selected.is_some(),
                            |tree| tree.child(muted("No visible files match.").p_2()),
                        )
                        .children(rows),
                ),
            )
    }

    fn directory_rows(
        &self,
        folder: &str,
        depth: usize,
        filter: &str,
        rows: &mut Vec<gpui_kit::AnyElement>,
        cx: &mut Context<Self>,
    ) {
        let indent = px(5. + depth as f32 * 13.);
        let Some(state) = self.files.folders.get(folder) else {
            return;
        };
        let listing = match state {
            Load::Ready(listing) => listing,
            Load::Pending(_) => {
                let widths: &[f32] = if indent > px(10.) {
                    &[118., 88., 136.]
                } else {
                    &[132., 96., 154., 112.]
                };
                for width in widths {
                    rows.push(
                        div()
                            .w_full()
                            .pl(indent)
                            .pr_3()
                            .py(px(6.))
                            .child(skeleton_bar(*width, 12.))
                            .into_any_element(),
                    );
                }
                return;
            }
            Load::Failed(message) => {
                rows.push(
                    muted(message.clone())
                        .text_color(rgb(DANGER))
                        .pl(indent)
                        .py_1()
                        .into_any_element(),
                );
                return;
            }
        };
        for item in &listing.entries {
            let path = item.path.clone();
            let is_folder = item.kind == EntryKind::Directory;
            let opened = self.files.expanded.contains(&path);
            let selected = self.files.tab.as_ref().is_some_and(|tab| tab.path == path);
            if is_folder || filter.is_empty() || path.to_lowercase().contains(filter) {
                rows.push(
                    row_button(
                        gpui_kit::SharedString::from(format!("file-tree:{path}")),
                        file_name(&path).to_owned(),
                    )
                    .selected(selected)
                    .when(is_folder, |row| row.aria_expanded(opened))
                    .h(px(30.))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .pl(indent)
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().w(px(10.)).flex_none().when(is_folder, |part| {
                                part.child(icon(if opened { DOWN } else { RIGHT }, 10.))
                            }))
                            .child(icon(
                                if opened {
                                    FOLDER_OPEN
                                } else if is_folder {
                                    FOLDER
                                } else {
                                    FILE
                                },
                                14.,
                            ))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .child(file_name(&path).to_owned()),
                            ),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if is_folder {
                            this.toggle_directory(&path);
                        } else if !this.files.tab.as_ref().is_some_and(|tab| tab.path == path) {
                            this.open_source(&path, 1, Vec::new());
                        }
                        cx.notify();
                    }))
                    .into_any_element(),
                );
            }
            if opened {
                self.directory_rows(&item.path, depth + 1, filter, rows, cx);
            }
        }
        if listing.truncated {
            rows.push(
                muted("Directory listing limited.")
                    .pl(indent)
                    .py_1()
                    .into_any_element(),
            );
        } else if listing.entries.is_empty() {
            rows.push(muted("Empty folder").pl(indent).py_1().into_any_element());
        }
    }

    pub(crate) fn file_preview(&self, cx: &mut Context<Self>) -> Option<Div> {
        let tab = self.files.tab.as_ref()?;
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
                        .px_2()
                        .border_b_1()
                        .border_color(rgba(LINE))
                        .child(
                            div()
                                .flex()
                                .min_w_0()
                                .items_center()
                                .gap_2()
                                .pl_2()
                                .child(icon(FILE, 13.).text_color(rgb(ACCENT)))
                                .child(title(file_name(&tab.path).to_owned()).min_w_0().truncate()),
                        )
                        .child(
                            icon_button("close-source", CLOSE, "Close file preview").on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.files.tab = None;
                                    cx.notify();
                                }),
                            ),
                        ),
                )
                .child(
                    div()
                        .h(px(34.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_3()
                        .border_b_1()
                        .border_color(rgba(LINE))
                        .child(muted(tab.path.clone()).min_w_0().truncate())
                        .child(
                            icon_button("insert-path", LINK, "Insert path in draft").on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.insert_source_path(window, cx)
                                }),
                            ),
                        ),
                )
                .child(self.source_body(tab, cx)),
        )
    }

    fn insert_source_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.files.tab.as_ref() else {
            return;
        };
        let path = tab.path.clone();
        self.fields.prompt.update(cx, |input, cx| {
            let start = input.selected_range().start;
            let value = input.value();
            let prefix = if start == 0 || value[..start].ends_with(char::is_whitespace) {
                ""
            } else {
                " "
            };
            input.replace(format!("{prefix}`{path}` "), window, cx);
        });
        self.files.close_preview();
        self.reveal_prompt(window, cx);
        cx.notify();
    }

    fn source_body(&self, tab: &Tab, cx: &mut Context<Self>) -> Div {
        let source = match &tab.source {
            Load::Pending(_) => {
                const WIDTHS: [f32; 12] = [
                    220., 320., 180., 360., 270., 140., 340., 245., 300., 195., 285., 160.,
                ];
                let rows = (0..48).map(|index| (index, WIDTHS[index % WIDTHS.len()]));
                return div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .overflow_hidden()
                    .child(
                        div()
                            .w(px(52.))
                            .h_full()
                            .flex_none()
                            .py_2()
                            .border_r_1()
                            .border_color(rgba(LINE))
                            .flex()
                            .flex_col()
                            .children((0..48).map(|_| {
                                div()
                                    .h(px(22.))
                                    .flex_none()
                                    .pr_2()
                                    .flex()
                                    .items_center()
                                    .justify_end()
                                    .child(skeleton_bar(18., 10.).flex_none().secondary())
                            })),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .py_2()
                            .pl_3()
                            .pr_3()
                            .flex()
                            .flex_col()
                            .children(rows.map(|(index, width)| {
                                let bar = skeleton_bar(width, 11.);
                                div()
                                    .h(px(22.))
                                    .flex_none()
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .child(if index % 2 == 1 { bar.secondary() } else { bar })
                            })),
                    );
            }
            Load::Failed(error) => return muted(error.clone()).text_color(rgb(DANGER)).p_4(),
            Load::Ready(source) => source,
        };
        let next_line = source.next_line;
        let lines = source.lines.clone();
        div()
            .flex()
            .flex_col()
            .min_h_0()
            .flex_1()
            .when(lines.is_empty(), |editor| {
                editor.child(
                    div()
                        .flex_1()
                        .py_2()
                        .font_family(MONO_FONT)
                        .with_font_fallbacks(typography::mono_fallbacks())
                        .child(
                        muted(if source.truncated {
                            "This line exceeds the preview limit."
                        } else {
                            "No lines to display."
                        })
                        .p_3(),
                    ),
                )
            })
            .when(!lines.is_empty(), |editor| {
                let list = uniform_list(
                    gpui_kit::SharedString::from(format!("source:{}:{}", tab.path, tab.start_line)),
                    lines.len(),
                    move |visible, _, _| {
                        lines[visible].iter().map(preview_line).collect::<Vec<_>>()
                    },
                )
                .with_width_from_item(source.widest_line)
                .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
                .track_scroll(&tab.scroll)
                .min_h_0()
                .flex_1()
                .py_2()
                .font_family(MONO_FONT)
                .with_font_fallbacks(typography::mono_fallbacks())
                .text_size(px(UI_FONT_SIZE))
                .line_height(px(typography::CODE_LINE_HEIGHT));
                editor.child(
                    tab.wheel
                        .pane(list, tab.scroll.0.borrow().base_handle.clone(), true),
                )
            })
            .when(!tab.history.is_empty() || next_line.is_some(), |editor| {
                editor.child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap_2()
                        .p_2()
                        .border_t_1()
                        .border_color(rgba(LINE))
                        .when(!tab.history.is_empty(), |bar| {
                            bar.child(button("source-prev", "Previous lines").on_click(
                                cx.listener(|this, _, _, cx| {
                                    if let Some(tab) = &this.files.tab {
                                        let mut history = tab.history.clone();
                                        if let Some(start) = history.pop() {
                                            this.open_source(&tab.path.clone(), start, history);
                                            cx.notify();
                                        }
                                    }
                                }),
                            ))
                        })
                        .when_some(next_line, |bar, start| {
                            bar.child(button("source-next", "Next lines").on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if let Some(tab) = &this.files.tab {
                                        let mut history = tab.history.clone();
                                        history.push(tab.start_line);
                                        this.open_source(&tab.path.clone(), start, history);
                                        cx.notify();
                                    }
                                },
                            )))
                        }),
                )
            })
    }
}

fn preview_line(line: &PreviewLine) -> Div {
    div()
        .h(px(22.))
        .flex()
        .items_start()
        .text_color(rgb(TEXT))
        .child(
            div()
                .w(px(52.))
                .flex_none()
                .pr_2()
                .border_r_1()
                .border_color(rgba(LINE))
                .text_right()
                .text_color(rgb(DIM))
                .child(line.number.to_string()),
        )
        .child(
            div().flex_none().whitespace_nowrap().pl_3().pr_3().child(
                SelectableText::new(("source-line", line.number), line.text.clone())
                    .document_order(line.number as u64)
                    .highlights(line.highlights.clone()),
            ),
        )
}

fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

#[cfg(test)]
mod highlighting_tests {
    use super::*;

    #[test]
    fn python_preview_keeps_utf8_offsets_and_colors_tokens() {
        let lines = highlight_source(
            "script.py",
            vec![SourceLine {
                number: 7,
                text: "\treturn \"café\" # comment".into(),
            }],
        );
        let line = &lines[0];
        assert_eq!(line.number, 7);
        assert_eq!(line.text.as_str(), "    return \"café\" # comment");
        assert!(
            line.highlights
                .iter()
                .all(|(range, _)| line.text.get(range.clone()).is_some())
        );
        let color = |token: &str| {
            let offset = line.text.find(token).unwrap();
            line.highlights
                .iter()
                .find(|(range, _)| range.contains(&offset))
                .and_then(|(_, style)| style.color)
        };
        assert!(color("return").is_some());
        assert!(color("comment").is_some());
        assert_ne!(color("return"), color("comment"));
    }
}
