use super::{Desktop, Reply, theme::*};
use gpui_kit::component::{
    Selectable, Sizable,
    input::{Input, InputEvent, InputState},
};
use gpui_kit::{Context, Div, Entity, Window, div, prelude::*, px, rgb, rgba};
use optimal::protocol::desktop::{DirectoryEntry, EntryKind, Frame, Request, SourceLine};
use std::collections::{BTreeMap, BTreeSet};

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
    lines: Vec<SourceLine>,
    truncated: bool,
    next_line: Option<usize>,
}

struct Tab {
    path: String,
    start_line: usize,
    history: Vec<usize>,
    source: Load<Source>,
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
        self.tab = None;
        self.filter
            .update(cx, |input, cx| input.set_value("", window, cx));
    }

    pub fn is_preview_open(&self) -> bool {
        self.tab.is_some()
    }

    pub fn close_preview(&mut self) {
        self.tab = None;
    }

    pub fn apply(&mut self, pending: Pending, result: Result<Frame, String>) {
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
                tab.source = match result {
                    Ok(Frame::WorkspaceFile {
                        lines,
                        truncated,
                        next_line,
                    }) => Load::Ready(Source {
                        lines,
                        truncated,
                        next_line,
                    }),
                    Err(message) => Load::Failed(message),
                    _ => Load::Failed("The service returned an unexpected file response.".into()),
                };
            }
        }
    }
}

impl Desktop {
    pub(super) fn load_workspace_root(&mut self) {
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
            if self.files.tab.as_ref().is_none_or(|tab| tab.path != path) {
                self.motion.open_preview();
            }
            self.files.sequence += 1;
            let id = self.files.sequence;
            self.files.tab = Some(Tab {
                path: path.to_owned(),
                start_line,
                history,
                source: Load::Pending(id),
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

    pub(super) fn file_browser(&self, cx: &mut Context<Self>) -> Div {
        let filter = self.files.filter.read(cx).value().trim().to_lowercase();
        let mut rows = Vec::new();
        self.directory_rows(".", 0, &filter, &mut rows, cx);
        panel(super::motion::Dock::Files.width())
            .border_l_1()
            .border_color(rgba(LINE))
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
                                this.toggle_pane(super::RightPane::Files, cx);
                            }),
                        )),
                ),
            )
            .child(
                div().p_3().child(
                    Input::new(&self.files.filter)
                        .prefix(icon(SEARCH, 14.))
                        .aria_label("Filter workspace files")
                        .small(),
                ),
            )
            .child(
                div()
                    .id("workspace-tree")
                    .overflow_y_scroll()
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
                rows.push(muted("Loading files…").pl(indent).py_1().into_any_element());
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

    pub(super) fn file_preview(&self, cx: &mut Context<Self>) -> Option<Div> {
        let tab = self.files.tab.as_ref()?;
        Some(
            div()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .flex()
                .flex_col()
                .bg(rgba(EDITOR))
                .border_l_1()
                .border_color(rgba(LINE))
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
        self.files.tab = None;
        self.reveal_prompt(window, cx);
        cx.notify();
    }

    fn source_body(&self, tab: &Tab, cx: &mut Context<Self>) -> Div {
        let (lines, truncated, next_line) = match &tab.source {
            Load::Pending(_) => return muted("Loading preview…").p_4(),
            Load::Failed(error) => return muted(error.clone()).text_color(rgb(DANGER)).p_4(),
            Load::Ready(source) => (&source.lines, source.truncated, source.next_line),
        };
        div()
            .flex()
            .flex_col()
            .min_h_0()
            .flex_1()
            .child(
                div()
                    .id(gpui_kit::SharedString::from(format!(
                        "source:{}:{}",
                        tab.path, tab.start_line
                    )))
                    .overflow_scroll()
                    .min_h_0()
                    .flex_1()
                    .py_2()
                    .bg(rgb(CODE_BG))
                    .font_family("Consolas")
                    .text_size(px(13.))
                    .line_height(px(22.))
                    .when(lines.is_empty(), |editor| {
                        editor.child(
                            muted(if truncated {
                                "This line exceeds the preview limit."
                            } else {
                                "No lines to display."
                            })
                            .p_3(),
                        )
                    })
                    .children(lines.iter().map(|line| {
                        let color = if line.text.trim_start().starts_with("//") {
                            DIM
                        } else {
                            TEXT
                        };
                        div()
                            .flex()
                            .items_start()
                            .text_color(rgb(color))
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
                                div()
                                    .flex_none()
                                    .whitespace_nowrap()
                                    .pl_3()
                                    .pr_3()
                                    .child(line.text.replace('\t', "    ")),
                            )
                    })),
            )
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

fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}
