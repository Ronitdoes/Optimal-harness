use super::{Desktop, SessionEntry, theme::*};
use gpui_kit::component::{Disableable, Selectable, button::Button};
use gpui_kit::{
    Context, Div, PathPromptOptions, SharedString, Window, div, prelude::*, px, rgb, rgba,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

const VISIBLE_CHATS: usize = 6;

pub(super) struct Projects {
    startup_workspace: String,
    collapsed: BTreeSet<String>,
    show_all: BTreeSet<String>,
}

struct Project<'a> {
    workspace: &'a str,
    chats: Vec<&'a SessionEntry>,
}

impl Projects {
    pub(super) fn new(startup_workspace: String) -> Self {
        Self {
            startup_workspace,
            collapsed: BTreeSet::new(),
            show_all: BTreeSet::new(),
        }
    }

    pub(super) fn reveal(&mut self, workspace: &str) {
        self.collapsed.remove(workspace);
    }

    fn groups<'a>(&'a self, chats: &'a [SessionEntry]) -> Vec<Project<'a>> {
        let mut groups = Vec::new();
        let mut positions = BTreeMap::new();
        if !self.startup_workspace.is_empty() {
            positions.insert(self.startup_workspace.as_str(), 0);
            groups.push(Project {
                workspace: &self.startup_workspace,
                chats: Vec::new(),
            });
        }
        for chat in chats {
            let workspace = chat
                .config
                .as_ref()
                .map_or("", |config| config.workspace.as_str());
            let position = *positions.entry(workspace).or_insert_with(|| {
                groups.push(Project {
                    workspace,
                    chats: Vec::new(),
                });
                groups.len() - 1
            });
            groups[position].chats.push(chat);
        }
        groups
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop_ui::{SessionConfig, SessionKey};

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
                tokens: Default::default(),
                allow_write: false,
                allow_shell: false,
                full_control: false,
                protected: Vec::new(),
            }),
            title: None,
        };
        let projects = Projects::new("C:/startup".into());
        let chats = [
            chat("recent", Some("C:/one/code")),
            chat("separate", Some("C:/two/code")),
            chat("older", Some("C:/one/code")),
            chat("legacy", None),
            chat("standalone", Some("")),
        ];
        let groups = projects.groups(&chats);
        let summary: Vec<_> = groups
            .iter()
            .map(|group| {
                (
                    group.workspace,
                    group
                        .chats
                        .iter()
                        .map(|chat| chat.key.session.as_str())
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

impl Desktop {
    pub(super) fn session_sidebar(&self, width: f32, cx: &mut Context<Self>) -> Div {
        let (status, status_color) = match self.service_ready {
            Some(true) => ("Service connected", SUCCESS),
            Some(false) => ("Service unavailable", GOLD),
            None => ("Connecting to service", DIM),
        };
        panel(width)
            .rounded(px(14.))
            .border_1()
            .border_color(rgba(LINE))
            .shadow_sm()
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .p_2()
                    .child(
                        row_button("sidebar-new", "New chat")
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
                                    .gap_2()
                                    .child(icon(PLUS, 14.))
                                    .child(title("New chat")),
                            )
                            .on_click(
                                cx.listener(|this, _, window, cx| this.new_session(window, cx)),
                            ),
                    )
                    .child(
                        icon_button(
                            "open-project",
                            FOLDER_OPEN,
                            "Start a chat in another folder",
                        )
                        .disabled(self.submitting)
                        .on_click(cx.listener(|this, _, window, cx| this.pick_project(window, cx))),
                    ),
            )
            .child(title("Projects").px_4().pb_2().text_color(rgb(MUTED)))
            .child(
                div()
                    .id("project-list")
                    .overflow_y_scroll()
                    .min_h_0()
                    .flex_1()
                    .px_2()
                    .pb_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .children(
                        self.projects
                            .groups(&self.sessions)
                            .into_iter()
                            .map(|project| self.project_group(project, cx)),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_4()
                    .py_3()
                    .border_t_1()
                    .border_color(rgba(LINE))
                    .child(dot(status_color))
                    .child(muted(status)),
            )
    }

    fn project_group(&self, project: Project<'_>, cx: &mut Context<Self>) -> Div {
        let workspace = project.workspace;
        let open = !self.projects.collapsed.contains(workspace);
        let show_all = self.projects.show_all.contains(workspace);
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
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap_1()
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
                                .child(icon(if open { DOWN } else { RIGHT }, 11.))
                                .child(icon(if open { FOLDER_OPEN } else { FOLDER }, 14.))
                                .child(title(name).min_w_0().truncate()),
                        )
                        .on_click(cx.listener({
                            let workspace = workspace.to_owned();
                            move |this, _, _, cx| {
                                if !this.projects.collapsed.remove(&workspace) {
                                    this.projects.collapsed.insert(workspace.clone());
                                }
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
                            .size(px(24.))
                            .disabled(self.submitting)
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.new_session_in(workspace.clone(), window, cx);
                                },
                            )),
                        )
                    }),
            )
            .when(open, |group| {
                group.child(
                    div()
                        .flex()
                        .flex_col()
                        .pl_2()
                        .ml_3()
                        .border_l_1()
                        .border_color(rgba(LINE))
                        .when(count == 0, |list| {
                            list.child(muted("No chats").px_2().py_1())
                        })
                        .children(
                            project
                                .chats
                                .into_iter()
                                .take(limit)
                                .map(|entry| self.chat_row(entry, cx)),
                        )
                        .when(count > VISIBLE_CHATS, |list| {
                            let workspace = workspace.to_owned();
                            let label = if show_all { "Show less" } else { "Show more" };
                            list.child(
                                row_button(
                                    SharedString::from(format!("project-more:{workspace}")),
                                    label,
                                )
                                .aria_expanded(show_all)
                                .child(div().w_full().child(muted(label)))
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        if !this.projects.show_all.remove(&workspace) {
                                            this.projects.show_all.insert(workspace.clone());
                                        }
                                        cx.notify();
                                    },
                                )),
                            )
                        }),
                )
            })
    }

    fn chat_row(&self, entry: &SessionEntry, cx: &mut Context<Self>) -> Button {
        let key = entry.key.clone();
        let name = entry.title.clone().unwrap_or_else(|| {
            if key.session.starts_with("chat-auto-") {
                "New chat".into()
            } else {
                key.session.clone()
            }
        });
        row_button(
            SharedString::from(format!("session:{}:{}", key.session, key.branch)),
            name.clone(),
        )
        .selected(self.selected.as_ref() == Some(&key))
        .h(px(30.))
        .tooltip(name.clone())
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .gap_2()
                .child(div().min_w_0().flex_1().truncate().child(name))
                .when(key.branch != "main", |row| {
                    row.child(muted(key.branch.clone()).max_w(px(48.)).truncate())
                }),
        )
        .on_click(cx.listener(move |this, _, window, cx| {
            if this.selected.as_ref() != Some(&key) {
                this.select(key.clone(), window, cx);
                this.model_picker_open = false;
                cx.notify();
            }
        }))
    }

    fn pick_project(&self, window: &Window, cx: &mut Context<Self>) {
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
