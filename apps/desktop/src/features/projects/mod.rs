use crate::app::{Desktop, Reply, Request, SessionEntry, SessionKey, theme::*};
use gpui_kit::component::{
    Disableable, Sizable, WindowExt,
    button::ButtonVariants,
    input::Input,
    menu::{DropdownMenu, PopupMenuItem},
};
use gpui_kit::{
    BoxShadow, Context, Div, FontWeight, PathPromptOptions, SharedString, Window, div, point,
    prelude::*, px, rgb, rgba,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::{Duration, Instant},
};

const VISIBLE_CHATS: usize = 6;
const PROJECT_TOGGLE_DURATION: Duration = Duration::from_millis(200);
const CHAT_ROW_HEIGHT: f32 = 34.;
const SHOW_MORE_HEIGHT: f32 = 32.;
const CHAT_GAP: f32 = 2.;
const PROJECT_BODY_TOP: f32 = 4.;

struct ProjectTransition {
    started: Instant,
    from: f32,
}

impl ProjectTransition {
    fn progress(&self, now: Instant, open: bool) -> f32 {
        let elapsed = now.duration_since(self.started).as_secs_f32();
        let t = (elapsed / PROJECT_TOGGLE_DURATION.as_secs_f32()).clamp(0., 1.);
        let eased = t * t * (3. - 2. * t);
        let target = if open { 1. } else { 0. };
        self.from + (target - self.from) * eased
    }
}

pub(crate) struct Projects {
    startup_workspace: String,
    collapsed: BTreeSet<String>,
    transitions: BTreeMap<String, ProjectTransition>,
    show_all: BTreeSet<String>,
    groups: Vec<Project>,
    matches: Vec<Project>,
    query: String,
    session_indices: BTreeMap<String, BTreeMap<String, usize>>,
    search_text: Vec<[String; 3]>,
}

struct Project {
    workspace: String,
    search_workspace: String,
    chats: Vec<usize>,
}

impl Projects {
    pub(crate) fn workspaces(&self) -> impl Iterator<Item = &str> {
        self.groups
            .iter()
            .map(|group| group.workspace.as_str())
            .filter(|path| !path.is_empty())
    }

    pub(crate) fn new(startup_workspace: String) -> Self {
        let mut projects = Self {
            startup_workspace,
            collapsed: BTreeSet::new(),
            transitions: BTreeMap::new(),
            show_all: BTreeSet::new(),
            groups: Vec::new(),
            matches: Vec::new(),
            query: String::new(),
            session_indices: BTreeMap::new(),
            search_text: Vec::new(),
        };
        projects.reindex(&[]);
        projects
    }

    pub(crate) fn reveal(&mut self, workspace: &str) {
        if self.collapsed.contains(workspace) {
            self.toggle(workspace);
        }
    }

    fn toggle(&mut self, workspace: &str) {
        let now = Instant::now();
        let was_closed = self.collapsed.remove(workspace);
        if !was_closed {
            self.collapsed.insert(workspace.to_owned());
        }
        let from = self
            .transitions
            .get(workspace)
            .map_or(if was_closed { 0. } else { 1. }, |transition| {
                transition.progress(now, !was_closed)
            });
        self.transitions.insert(
            workspace.to_owned(),
            ProjectTransition { started: now, from },
        );
    }

    pub(crate) fn reindex(&mut self, chats: &[SessionEntry]) {
        self.groups.clear();
        self.session_indices.clear();
        self.search_text.clear();
        let mut positions = BTreeMap::new();
        if !self.startup_workspace.is_empty() {
            positions.insert(self.startup_workspace.as_str(), 0);
            self.groups.push(Project {
                workspace: self.startup_workspace.clone(),
                search_workspace: self.startup_workspace.to_lowercase(),
                chats: Vec::new(),
            });
        }
        for (index, chat) in chats.iter().enumerate() {
            let workspace = chat
                .config
                .as_ref()
                .map_or("", |config| config.workspace.as_str());
            let position = *positions.entry(workspace).or_insert_with(|| {
                self.groups.push(Project {
                    workspace: workspace.to_owned(),
                    search_workspace: workspace.to_lowercase(),
                    chats: Vec::new(),
                });
                self.groups.len() - 1
            });
            self.groups[position].chats.push(index);
            self.session_indices
                .entry(chat.key.session.clone())
                .or_default()
                .entry(chat.key.branch.clone())
                .or_insert(index);
            self.search_text.push([
                chat.title
                    .as_deref()
                    .unwrap_or_else(|| fallback_title(&chat.key))
                    .to_lowercase(),
                chat.key.session.to_lowercase(),
                chat.key.branch.to_lowercase(),
            ]);
        }
        self.filter();
    }

    pub(crate) fn session_index(&self, key: &SessionKey) -> Option<usize> {
        self.session_indices
            .get(&key.session)?
            .get(&key.branch)
            .copied()
    }

    pub(crate) fn branch_indices(&self, session: &str) -> impl Iterator<Item = usize> + '_ {
        self.session_indices
            .get(session)
            .into_iter()
            .flat_map(|branches| branches.values().copied())
    }

    pub(crate) fn set_query(&mut self, query: &str) {
        let query = query.trim().to_lowercase();
        if query != self.query {
            self.query = query;
            self.filter();
        }
    }

    fn filter(&mut self) {
        self.matches.clear();
        if self.query.is_empty() {
            return;
        }
        for project in &self.groups {
            let workspace_matches = project.search_workspace.contains(&self.query);
            let chats: Vec<_> = project
                .chats
                .iter()
                .copied()
                .filter(|index| {
                    workspace_matches
                        || self.search_text[*index]
                            .iter()
                            .any(|text| text.contains(&self.query))
                })
                .collect();
            if !chats.is_empty() {
                self.matches.push(Project {
                    workspace: project.workspace.clone(),
                    search_workspace: project.search_workspace.clone(),
                    chats,
                });
            }
        }
    }
}

pub(crate) fn fallback_title(key: &SessionKey) -> &str {
    if key.session.starts_with("chat-auto-") {
        "New chat"
    } else {
        &key.session
    }
}

impl Desktop {
    pub(crate) fn session_sidebar(
        &mut self,
        width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let searching = self.sidebar_search_open && !self.projects.query.is_empty();
        let now = Instant::now();
        let animate = !self.projects.transitions.is_empty()
            && !searching
            && !cx.reduce_motion()
            && !crate::app::motion::reduced_motion();
        self.projects.transitions.retain(|_, transition| {
            animate && now.duration_since(transition.started) < PROJECT_TOGGLE_DURATION
        });
        if !self.projects.transitions.is_empty() {
            window.request_animation_frame();
        }
        let groups = if searching {
            &self.projects.matches
        } else {
            &self.projects.groups
        };
        div()
            .w(px(width))
            .flex_none()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(
                div()
                    .px_2()
                    .pt_1()
                    .pb_3()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .when(!self.sidebar_search_open, |bar| {
                                bar.child(
                                    row_button("sidebar-search", "Search")
                                        .h(px(38.))
                                        .px_3()
                                        .rounded(px(8.))
                                        .text_size(px(15.5))
                                        .tooltip("Search chats · Ctrl+F")
                                        .child(
                                            div()
                                                .w_full()
                                                .flex()
                                                .items_center()
                                                .justify_between()
                                                .gap_2()
                                                .child(
                                                    div()
                                                        .flex()
                                                        .items_center()
                                                        .gap_2p5()
                                                        .text_color(rgb(MUTED))
                                                        .text_size(px(15.5))
                                                        .child(icon(SEARCH, 17.))
                                                        .child("Search"),
                                                )
                                                .child(
                                                    div()
                                                        .px_1p5()
                                                        .py_0p5()
                                                        .rounded(px(5.))
                                                        .bg(rgba(CARD))
                                                        .border_1()
                                                        .border_color(rgba(LINE))
                                                        .typography(TypographyRole::SecondaryLabel)
                                                        .text_color(rgb(DIM))
                                                        .child("Ctrl+F"),
                                                ),
                                        )
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.open_sidebar_search(window, cx);
                                        })),
                                )
                            })
                            .when(self.sidebar_search_open, |bar| {
                                bar.child(
                                    div()
                                        .h(px(38.))
                                        .px_3()
                                        .rounded(px(8.))
                                        .hover(|style| style.bg(rgba(NAV_HOVER)))
                                        .flex()
                                        .items_center()
                                        .gap_2p5()
                                        .text_color(rgb(MUTED))
                                        .child(icon(SEARCH, 17.))
                                        .child(
                                            div().flex_1().min_w_0().child(
                                                Input::new(&self.fields.chat_search)
                                                    .aria_label("Search chats")
                                                    .appearance(false)
                                                    .bordered(false)
                                                    .focus_bordered(false)
                                                    .px_0()
                                                    .py_0()
                                                    .text_size(px(15.5)),
                                            ),
                                        )
                                        .when(!searching, |row| {
                                            row.child(
                                                div()
                                                    .px_1p5()
                                                    .py_0p5()
                                                    .rounded(px(5.))
                                                    .bg(rgba(CARD))
                                                    .border_1()
                                                    .border_color(rgba(LINE))
                                                    .text_size(px(11.5))
                                                    .line_height(px(14.))
                                                    .text_color(rgb(DIM))
                                                    .child("Ctrl+F"),
                                            )
                                        })
                                        .when(searching, |row| {
                                            row.child(
                                                icon_button(
                                                    "close-sidebar-search",
                                                    CLOSE,
                                                    "Close search · Esc",
                                                )
                                                .size(px(26.))
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.close_sidebar_search(window, cx);
                                                })),
                                            )
                                        }),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                row_button("sidebar-new", "New chat")
                                    .h(px(38.))
                                    .px_3()
                                    .rounded(px(8.))
                                    .text_size(px(15.5))
                                    .flex_1()
                                    .flex_shrink_1()
                                    .w_auto()
                                    .disabled(self.submitting)
                                    .tooltip("New chat · Ctrl+N")
                                    .child(
                                        div()
                                            .w_full()
                                            .flex()
                                            .items_center()
                                            .gap_2p5()
                                            .child(icon(PLUS, 17.))
                                            .child(
                                                div()
                                                    .text_size(px(15.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(rgb(TEXT))
                                                    .child("New chat"),
                                            ),
                                    )
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.new_session(window, cx)
                                    })),
                            )
                            .child(
                                icon_button(
                                    "open-project",
                                    FOLDER_OPEN,
                                    "Start a chat in another folder",
                                )
                                .size(px(38.))
                                .text_size(px(16.))
                                .rounded(px(8.))
                                .disabled(self.submitting)
                                .on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.pick_project(window, cx)
                                    }),
                                ),
                            ),
                    )
                    .child(
                        row_button("sidebar-automations", "Automations")
                            .h(px(38.))
                            .px_3()
                            .rounded(px(8.))
                            .text_size(px(15.5))
                            .when(self.automations.open, |row| row.bg(rgba(NAV_SELECTED)))
                            .tooltip("Scheduled tasks and saved workflows")
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .gap_2p5()
                                    .text_color(rgb(if self.automations.open {
                                        TEXT
                                    } else {
                                        MUTED
                                    }))
                                    .child(icon(CALENDAR_CLOCK, 17.))
                                    .child(
                                        div()
                                            .text_size(px(15.5))
                                            .font_weight(if self.automations.open {
                                                FontWeight::MEDIUM
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(rgb(if self.automations.open {
                                                TEXT
                                            } else {
                                                0xd4d4d4
                                            }))
                                            .child("Automations"),
                                    ),
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_automations(cx);
                            })),
                    ),
            )
            .child(
                div()
                    .mx_2()
                    .pt_3()
                    .pb_2()
                    .px_2()
                    .border_t_1()
                    .border_color(rgba(LINE))
                    .typography(TypographyRole::SecondaryLabel)
                    .text_color(rgb(DIM))
                    .child("Projects"),
            )
            .child(
                self.project_scroll.vertical(
                    div()
                        .id("project-list")
                        .min_h_0()
                        .flex_1()
                        .px_2()
                        .pb_3()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .when(
                            !self.sessions_loaded && self.sessions.is_empty() && !searching,
                            |list| {
                                let groups: [&[f32]; 2] =
                                    [&[176., 144., 162.], &[156., 184., 132.]];
                                list.children(groups.into_iter().map(|rows| {
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .pt_1()
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap_2()
                                                .px_2()
                                                .py(px(6.))
                                                .child(skeleton_bar(16., 16.))
                                                .child(skeleton_bar(108., 14.)),
                                        )
                                        .children(rows.iter().map(|width| {
                                            div()
                                                .pl_6()
                                                .pr_2()
                                                .py(px(7.))
                                                .child(skeleton_bar(*width, 14.).secondary())
                                        }))
                                }))
                            },
                        )
                        .when(searching && groups.is_empty(), |list| {
                            list.child(
                                muted("No chats match this search.")
                                    .typography(TypographyRole::SecondaryLabel)
                                    .px_2()
                                    .py_1(),
                            )
                        })
                        .children(groups.iter().map(|project| {
                            self.project_group(project, searching, now, window, cx)
                        })),
                ),
            )
    }

    fn project_group(
        &self,
        project: &Project,
        searching: bool,
        now: Instant,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let workspace = project.workspace.as_str();
        let open = searching || !self.projects.collapsed.contains(workspace);
        let show_all = searching || self.projects.show_all.contains(workspace);
        let name = if workspace.is_empty() {
            "Other chats".to_owned()
        } else {
            Path::new(workspace).file_name().map_or_else(
                || workspace.to_owned(),
                |name| name.to_string_lossy().into_owned(),
            )
        };
        let count = project.chats.len();
        let limit = if show_all { count } else { VISIBLE_CHATS };
        let progress = self
            .projects
            .transitions
            .get(workspace)
            .map(|transition| transition.progress(now, open));
        let has_more = !searching && count > VISIBLE_CHATS;
        let rows = count.min(limit).max(1);
        let body_height = PROJECT_BODY_TOP
            + rows as f32 * CHAT_ROW_HEIGHT
            + (rows - 1) as f32 * CHAT_GAP
            + if has_more {
                SHOW_MORE_HEIGHT + CHAT_GAP
            } else {
                0.
            };
        div()
            .flex_none()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        row_button(
                            SharedString::from(format!("project:{workspace}")),
                            name.clone(),
                        )
                        .h(px(36.))
                        .px_2()
                        .rounded(px(8.))
                        .text_size(px(14.))
                        .flex_1()
                        .flex_shrink_1()
                        .w_auto()
                        .aria_expanded(open)
                        .tooltip(if workspace.is_empty() {
                            name.clone()
                        } else {
                            workspace.to_owned()
                        })
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    icon(if open { DOWN } else { RIGHT }, 12.).text_color(rgb(DIM)),
                                )
                                .child(
                                    icon(if open { FOLDER_OPEN } else { FOLDER }, 16.)
                                        .text_color(rgb(MUTED)),
                                )
                                .child(
                                    div()
                                        .typography(TypographyRole::SidebarTitle)
                                        .min_w_0()
                                        .truncate()
                                        .child(name),
                                ),
                        )
                        .on_click(cx.listener({
                            let workspace = workspace.to_owned();
                            move |this, _, _, cx| {
                                this.projects.toggle(&workspace);
                                cx.notify();
                            }
                        })),
                    )
                    .when(!workspace.is_empty(), |row| {
                        let workspace = workspace.to_owned();
                        row.child(
                            icon_button(
                                SharedString::from(format!("project-new:{workspace}")),
                                PLUS,
                                "New chat in this project",
                            )
                            .size(px(30.))
                            .text_size(px(15.))
                            .rounded(px(7.))
                            .disabled(self.submitting)
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.new_session_in(workspace.clone(), window, cx);
                                },
                            )),
                        )
                    }),
            )
            .when(open || progress.is_some(), |group| {
                group.child(
                    div()
                        .when_some(progress, |body, progress| {
                            body.overflow_hidden().h(px(body_height * progress))
                        })
                        .child(
                            div()
                                .pt(px(PROJECT_BODY_TOP))
                                .flex()
                                .flex_col()
                                .gap(px(CHAT_GAP))
                                .pl_2()
                                .ml_3()
                                .when(count == 0, |list| {
                                    list.child(
                                        muted("No chats")
                                            .typography(TypographyRole::SecondaryLabel)
                                            .h(px(CHAT_ROW_HEIGHT))
                                            .flex()
                                            .items_center()
                                            .px_2(),
                                    )
                                })
                                .children(
                                    project.chats.iter().take(limit).map(|&index| {
                                        self.chat_row(&self.sessions[index], window, cx)
                                    }),
                                )
                                .when(has_more, |list| {
                                    let workspace = workspace.to_owned();
                                    let label = if show_all { "Show less" } else { "Show more" };
                                    list.child(
                                        row_button(
                                            SharedString::from(format!("project-more:{workspace}")),
                                            label,
                                        )
                                        .h(px(SHOW_MORE_HEIGHT))
                                        .text_size(px(12.))
                                        .aria_expanded(show_all)
                                        .child(div().w_full().child(
                                            muted(label).typography(TypographyRole::SecondaryLabel),
                                        ))
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                if !this.projects.show_all.remove(&workspace) {
                                                    this.projects
                                                        .show_all
                                                        .insert(workspace.clone());
                                                }
                                                cx.notify();
                                            }),
                                        ),
                                    )
                                }),
                        ),
                )
            })
    }

    fn chat_row(&self, entry: &SessionEntry, window: &Window, cx: &mut Context<Self>) -> Div {
        let key = entry.key.clone();
        let name = self.session_title(&key).to_owned();
        let active = !self.automations.open && self.selected.as_ref() == Some(&key);
        let running = self.is_session_running(&key);
        let session = key.session.clone();
        let menu_id = SharedString::from(format!("session-menu:{}:{}", key.session, key.branch));
        let view = cx.weak_entity();
        let menu_title = name.clone();
        let select = row_button(
            SharedString::from(format!("session:{}:{}", key.session, key.branch)),
            name.clone(),
        )
        .flex_1()
        .flex_shrink_1()
        .w_auto()
        .min_w_0()
        .h(px(CHAT_ROW_HEIGHT))
        .px_2p5()
        .rounded(px(8.))
        .when(active, |row| row.bg(rgba(NAV_SELECTED)))
        .tooltip(name.clone())
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .gap_2()
                .typography(if active {
                    TypographyRole::ActiveSession
                } else {
                    TypographyRole::SessionTitle
                })
                .text_color(rgb(if active { TEXT } else { MUTED }))
                .when(running, |row| {
                    row.child(
                        div()
                            .size(px(16.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(self.status_loader.clone()),
                    )
                })
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .overflow_hidden()
                        .flex()
                        .items_center()
                        .child(crate::layout::faded_title(
                            name,
                            if active {
                                TypographyRole::ActiveSession
                            } else {
                                TypographyRole::SessionTitle
                            },
                            if active { TEXT } else { MUTED },
                            window,
                        )),
                )
                .when(key.branch != "main", |row| {
                    row.child(muted(key.branch.clone()).max_w(px(48.)).truncate())
                }),
        )
        .on_click(cx.listener(move |this, _, window, cx| {
            if this.automations.open || this.selected.as_ref() != Some(&key) {
                this.select(key.clone(), window, cx);
            }
        }));
        div().flex().items_center().gap_1().child(select).child(
            icon_button(menu_id, "icons/ellipsis.svg", "Chat options")
                .size(px(28.))
                .text_size(px(15.))
                .rounded(px(7.))
                .disabled(self.deleting_sessions.contains(&session))
                .dropdown_menu(move |menu, _, _| {
                    let view = view.clone();
                    let session = session.clone();
                    let title = menu_title.clone();
                    menu.item(
                        PopupMenuItem::new("Delete chat…").on_click(move |_, window, app| {
                            let _ = view.update(app, |this, cx| {
                                this.confirm_delete_chat(session.clone(), &title, window, cx);
                            });
                        }),
                    )
                }),
        )
    }

    fn confirm_delete_chat(
        &self,
        session: String,
        title: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = format!("Delete “{title}”?");
        let view = cx.weak_entity();
        window.defer(cx, move |window, app| {
            window.open_dialog(app, move |dialog, _, _| {
                let session = session.clone();
                let view = view.clone();
                dialog
                    .title(title.clone())
                    .centered()
                    .width(px(368.))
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
                    .child(muted("This permanently deletes the chat and all its branches. Workspace files stay in place."))
                    .footer(
                        div().flex().justify_end().gap_2()
                            .child(button("cancel-delete-chat", "Cancel").small().on_click(|_, window, app| {
                                window.close_dialog(app);
                            }))
                            .child(button("confirm-delete-chat", "Delete chat").danger().small().on_click(move |_, window, app| {
                                let _ = view.update(app, |this, cx| {
                                    let running = this.sessions.iter().any(|entry| {
                                        entry.key.session == session
                                            && this.is_session_running(&entry.key)
                                    });
                                    if running {
                                        this.notice =
                                            Some("Stop this chat's run before deleting it.".into());
                                        cx.notify();
                                    } else if this.deleting_sessions.insert(session.clone()) {
                                        this.forget_session(&session, false, window, cx);
                                        this.send(
                                            Request::DeleteSession { session: session.clone() },
                                            Reply::DeleteSession(session.clone()),
                                        );
                                        cx.notify();
                                    }
                                });
                                window.close_dialog(app);
                            })),
                    )
            });
        });
    }

    pub(crate) fn pick_project(&self, window: &Window, cx: &mut Context<Self>) {
        let selection = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose a workspace folder".into()),
        });
        cx.spawn_in(window, async move |view, cx| {
            let Ok(Ok(Some(paths))) = selection.await else {
                return;
            };
            if let Some(path) = paths.first() {
                let workspace = path.to_string_lossy().into_owned();
                let _ = view.update_in(cx, |this, window, cx| {
                    this.new_session_in(workspace, window, cx)
                });
            }
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{SessionConfig, SessionKey};

    #[test]
    fn groups_use_workspace_paths_and_keep_recent_chats_first() {
        let chat = |name: &str, workspace: Option<&str>| SessionEntry {
            key: SessionKey {
                session: name.into(),
                branch: "main".into(),
            },
            config: workspace.map(|workspace| SessionConfig {
                workspace: workspace.into(),
                model: String::new(),
                provider: optimal_providers::default_provider(),
                tokens: Default::default(),
                reasoning: Default::default(),
                allow_write: false,
                allow_shell: false,
                full_control: false,
                protected: Vec::new(),
            }),
            title: None,
            active: false,
        };
        let mut projects = Projects::new("C:/startup".into());
        let chats = [
            chat("recent", Some("C:/one/code")),
            chat("separate", Some("C:/two/code")),
            chat("older", Some("C:/one/code")),
            chat("legacy", None),
            chat("standalone", Some("")),
        ];
        projects.reindex(&chats);
        let summary: Vec<_> = projects
            .groups
            .iter()
            .map(|group| {
                (
                    group.workspace.as_str(),
                    group
                        .chats
                        .iter()
                        .map(|&index| chats[index].key.session.as_str())
                        .collect::<Vec<_>>(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                ("C:/startup", vec![]),
                ("C:/one/code", vec!["recent", "older"]),
                ("C:/two/code", vec!["separate"]),
                ("", vec!["legacy", "standalone"]),
            ]
        );
    }
}
