use super::{
    Desktop, Permissions, Reply, Request, RightPane, SessionKey, motion::MotionFrame, theme::*,
};
use gpui_kit::component::{
    Disableable, Selectable, Sizable,
    button::{Button, ButtonVariants},
    input::{Input, Textarea},
    menu::{DropdownMenu, PopupMenuItem},
    popover::Popover,
};
use gpui_kit::{
    Anchor, Context, Div, Focusable, IntoElement, Render, TextAlign, TextRun, Window, canvas, div,
    font, point, prelude::*, px, rgb, rgba,
};
use std::{f32::consts::TAU, path::Path, time::Instant};

pub(super) struct PromptRipple(Instant);

impl Default for PromptRipple {
    fn default() -> Self {
        Self(Instant::now())
    }
}

impl Render for PromptRipple {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let reduced = cx.reduce_motion() || super::motion::reduced_motion();
        let animate = !reduced && window.is_window_active();
        let phase = if reduced {
            0.
        } else {
            self.0.elapsed().as_secs_f32()
        };
        let view = cx.entity_id();
        canvas(
            move |bounds, window, _| {
                let width = f32::from(bounds.size.width);
                if width < 36. {
                    return Vec::new();
                }
                if animate {
                    window.on_next_frame(move |_, cx| cx.notify(view));
                }

                let font_size = px(10.);
                let mut run = TextRun {
                    len: 1,
                    font: font("Consolas"),
                    color: rgba(0xffffff76).into(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let cell_width = f32::from(
                    window
                        .text_system()
                        .shape_line(".".into(), font_size, &[run.clone()], None)
                        .width(),
                );
                let columns = (width / cell_width).floor() as usize;
                (0..5)
                    .map(|row| {
                        let y = (row as f32 - 2.) * 17.;
                        let text: String = (0..columns)
                            .map(|column| {
                                let x = column as f32 * cell_width;
                                let distance = (x - width * 0.72).hypot(y);
                                let fade =
                                    (x / width * 3.6).min((1. - x / width) * 5.).clamp(0., 1.);
                                let wave = ((distance / 41. - phase * 0.85) * TAU).cos();
                                let strength = (0.5 + 0.5 * wave).powi(3) * fade;
                                if strength > 0.78 {
                                    '*'
                                } else if strength > 0.54 {
                                    '+'
                                } else if strength > 0.31 {
                                    ':'
                                } else if strength > 0.13 {
                                    '.'
                                } else {
                                    ' '
                                }
                            })
                            .collect();
                        run.len = text.len();
                        window.text_system().shape_line(
                            text.into(),
                            font_size,
                            &[run.clone()],
                            None,
                        )
                    })
                    .collect::<Vec<_>>()
            },
            |bounds, lines, window, cx| {
                let row_height = px(8.);
                for (row, line) in lines.iter().enumerate() {
                    let origin = bounds.origin + point(px(0.), row_height * row as f32);
                    let _ = line.paint(origin, row_height, TextAlign::Left, None, window, cx);
                }
            },
        )
        .size_full()
    }
}

#[derive(Clone, Copy)]
enum Picker {
    Model,
    Project,
}

impl Picker {
    fn id(self) -> &'static str {
        match self {
            Self::Model => "composer-models",
            Self::Project => "composer-projects",
        }
    }

    fn search_label(self) -> &'static str {
        match self {
            Self::Model => "Search models",
            Self::Project => "Search projects",
        }
    }
}

const PERMISSION_MODES: [(Permissions, &str, &str); 3] = [
    (Permissions::ShellOff, "Shell off", "Ask before writes"),
    (
        Permissions::ShellOn,
        "Shell on",
        "Ask before writes and shell commands",
    ),
    (
        Permissions::FullControl,
        "Full control",
        "Allow workspace writes and sandboxed shell commands without asking",
    ),
];

impl Desktop {
    pub(super) fn composer(
        &self,
        compact: bool,
        motion: &MotionFrame,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let active = self.transcript.activity.active;
        let sending = self.pending_prompt.is_some();
        let locked = self.submitting
            || sending
            || self
                .selected
                .as_ref()
                .is_some_and(|key| self.deleting_sessions.contains(&key.session));
        let input = self.fields.prompt.read(cx);
        let focused = input.focus_handle(cx).is_focused(window);
        let has_draft = !input.value().trim().is_empty();
        let show_ripple = !active && !locked && input.value().is_empty();
        let model = self
            .model
            .split_once('/')
            .map_or(self.model.as_str(), |(_, model)| model);
        let projects = self.search_picker(
            Picker::Project,
            action_icon(
                button("composer-project", self.workspace_name()).ghost(),
                FOLDER,
            )
            .small()
            .max_w(px(if compact { 136. } else { 196. }))
            .dropdown_caret(true)
            .disabled(locked),
            cx,
        );
        let models = self.search_picker(
            Picker::Model,
            action_icon(
                button(
                    "composer-model",
                    if model.is_empty() {
                        "Select model"
                    } else {
                        model
                    },
                )
                .ghost(),
                MODEL,
            )
            .small()
            .dropdown_caret(true)
            .max_w(px(if compact { 132. } else { 225. }))
            .tooltip(self.model.clone()),
            cx,
        );
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_1()
            .p_1()
            .rounded(px(17.))
            .border_1()
            .border_color(rgba(LINE))
            .bg(rgba(PANEL))
            .shadow_sm()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .min_w_0()
                    .px_2()
                    .py_1()
                    .child(
                        muted(if compact { "Local" } else { "Local workspace" })
                            .flex_none()
                            .mr_1(),
                    )
                    .child(projects)
                    .when_some(self.selected.as_ref(), |bar, key| {
                        bar.child(muted("/").text_color(rgb(DIM)))
                            .child(self.branch_context(key, locked, cx))
                    })
                    .when(sending || motion.send < 1., |bar| {
                        bar.child(
                            muted(if sending { "Sending…" } else { "Sent" })
                                .ml_auto()
                                .flex_none(),
                        )
                    }),
            )
            .child(
                div()
                    .id("composer")
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .rounded(px(13.))
                    .border_1()
                    .border_color(rgba(if focused { FOCUS } else { LINE }))
                    .bg(rgba(COMPOSER))
                    .child(
                        div()
                            .relative()
                            .w_full()
                            .min_h(px(43.))
                            .px_3()
                            .pt_2()
                            .when(show_ripple, |field| {
                                field.child(
                                    div()
                                        .absolute()
                                        .left(px(244.))
                                        .right(px(8.))
                                        .top(px(3.))
                                        .h(px(40.))
                                        .overflow_hidden()
                                        .child(self.prompt_ripple.clone()),
                                )
                            })
                            .child(
                                Textarea::new(&self.fields.prompt)
                                    .appearance(false)
                                    .aria_label("Message")
                                    .text_size(px(UI_FONT_SIZE))
                                    .w_full(),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .px_2()
                            .pb_2()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .min_w_0()
                                    .child(
                                        icon_button(
                                            "composer-files",
                                            PLUS,
                                            "Browse files and insert a path",
                                        )
                                        .on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.toggle_pane(RightPane::Files, cx)
                                            }),
                                        ),
                                    )
                                    .child(models),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .flex_none()
                                    .child(self.permission_picker(compact, cx))
                                    .when(active && has_draft, |bar| {
                                        bar.child(
                                            button("steer", "Steer")
                                                .small()
                                                .disabled(locked)
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.submit(window, cx);
                                                    this.focus_prompt(window, cx);
                                                })),
                                        )
                                    })
                                    .child(
                                        run_button(active, motion.send, cx)
                                            .disabled(!active && (!has_draft || locked))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                if active {
                                                    this.stop();
                                                } else {
                                                    this.submit(window, cx);
                                                    this.focus_prompt(window, cx);
                                                }
                                            })),
                                    ),
                            ),
                    ),
            )
    }

    fn branch_context(&self, key: &SessionKey, locked: bool, cx: &mut Context<Self>) -> Div {
        let branches = self
            .sessions
            .iter()
            .filter(|entry| entry.key.session == key.session)
            .map(|entry| entry.key.clone())
            .collect::<Vec<_>>();
        let branch = key.branch.clone();
        if branches.len() < 2 {
            return muted(branch).max_w(px(92.)).min_w_0().truncate();
        }
        let selected = key.clone();
        let view = cx.weak_entity();
        div().min_w_0().child(
            button("composer-branch", branch)
                .ghost()
                .small()
                .max_w(px(92.))
                .dropdown_caret(true)
                .disabled(locked)
                .accessibility_label("Session branch")
                .dropdown_menu_with_anchor(Anchor::BottomLeft, move |menu, _, _| {
                    branches
                        .iter()
                        .fold(menu.label("Branches"), |menu, branch| {
                            let view = view.clone();
                            let key = branch.clone();
                            menu.item(
                                PopupMenuItem::new(branch.branch.clone())
                                    .checked(*branch == selected)
                                    .on_click(move |_, window, app| {
                                        let _ = view.update(app, |this, cx| {
                                            if !this.submitting
                                                && this.selected.as_ref() != Some(&key)
                                            {
                                                this.select(key.clone(), window, cx);
                                                this.focus_prompt(window, cx);
                                                cx.notify();
                                            }
                                        });
                                    }),
                            )
                        })
                }),
        )
    }

    fn search_picker(&self, picker: Picker, trigger: Button, cx: &mut Context<Self>) -> Popover {
        let search = match picker {
            Picker::Model => self.fields.composer_models.clone(),
            Picker::Project => self.fields.composer_projects.clone(),
        };
        let focus = search.read(cx).focus_handle(cx);
        let view = cx.weak_entity();
        let open_view = view.clone();
        let open_search = search.clone();
        Popover::new(picker.id())
            .anchor(Anchor::BottomLeft)
            .track_focus(&focus)
            .trigger(trigger)
            .on_open_change(move |open, window, app| {
                if *open {
                    open_search.update(app, |input, cx| input.set_value("", window, cx));
                    if matches!(picker, Picker::Model) {
                        let _ = open_view.update(app, |this, _| {
                            if this.models.is_empty() {
                                this.send(Request::Settings { load_models: true }, Reply::Settings);
                            }
                        });
                    }
                }
            })
            .content(move |_, _, cx| {
                let Some(desktop) = view.upgrade() else {
                    return div();
                };
                let desktop = desktop.read(cx);
                let query = search.read(cx).value().trim().to_lowercase();
                let options = desktop.picker_options(picker, &query);
                let locked = desktop.submitting
                    || matches!(picker, Picker::Model) && desktop.transcript.activity.active;
                div()
                    .w(px(280.))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        Input::new(&search)
                            .prefix(icon(SEARCH, 13.))
                            .small()
                            .text_size(px(UI_FONT_SIZE))
                            .aria_label(picker.search_label()),
                    )
                    .child(
                        div()
                            .id(picker.id())
                            .max_h(px(192.))
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .when(options.is_empty(), |list| {
                                list.child(muted("No matches").p_2())
                            })
                            .children(options.into_iter().enumerate().map(
                                |(index, (name, value, selected))| {
                                    let view = view.clone();
                                    row_button(("composer-choice", index), name.clone())
                                        .h(px(29.))
                                        .selected(selected)
                                        .disabled(locked)
                                        .tooltip(value.clone())
                                        .child(
                                            div()
                                                .w_full()
                                                .min_w_0()
                                                .flex()
                                                .items_center()
                                                .gap_2()
                                                .child(
                                                    div().flex_1().min_w_0().truncate().child(name),
                                                )
                                                .when(selected, |row| {
                                                    row.child(icon("icons/check.svg", 13.))
                                                }),
                                        )
                                        .on_click(cx.listener(move |popover, _, window, cx| {
                                            popover.dismiss(window, cx);
                                            let _ = view.update(cx, |this, cx| match picker {
                                                Picker::Model if this.model != value => {
                                                    this.choose_model(value.clone(), cx)
                                                }
                                                Picker::Model => (),
                                                Picker::Project => {
                                                    this.use_workspace(value.clone(), window, cx)
                                                }
                                            });
                                        }))
                                },
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .pt_1()
                            .border_t_1()
                            .border_color(rgba(LINE))
                            .child(
                                button(
                                    "picker-extra",
                                    match picker {
                                        Picker::Model => "Model settings",
                                        Picker::Project => "Choose folder…",
                                    },
                                )
                                .ghost()
                                .small()
                                .on_click(cx.listener({
                                    let view = view.clone();
                                    move |popover, _, window, cx| {
                                        popover.dismiss(window, cx);
                                        let _ = view.update(cx, |this, cx| match picker {
                                            Picker::Model if !this.model_picker_open => {
                                                this.toggle_model_picker(window, cx)
                                            }
                                            Picker::Model => (),
                                            Picker::Project => this.pick_project(window, cx),
                                        });
                                    }
                                })),
                            )
                            .when(matches!(picker, Picker::Project), |footer| {
                                let view = view.clone();
                                footer.child(
                                    button("picker-no-project", "No workspace")
                                        .ghost()
                                        .small()
                                        .disabled(locked)
                                        .on_click(cx.listener(move |popover, _, window, cx| {
                                            popover.dismiss(window, cx);
                                            let _ = view.update(cx, |this, cx| {
                                                this.use_workspace(String::new(), window, cx)
                                            });
                                        })),
                                )
                            }),
                    )
            })
    }

    fn picker_options(&self, picker: Picker, query: &str) -> Vec<(String, String, bool)> {
        match picker {
            Picker::Model => std::iter::once(&self.model)
                .chain(self.models.iter().filter(|model| *model != &self.model))
                .filter(|model| !model.is_empty() && model.to_lowercase().contains(query))
                .map(|model| (model.clone(), model.clone(), *model == self.model))
                .collect(),
            Picker::Project => self
                .projects
                .workspaces(&self.sessions)
                .filter(|path| path.to_lowercase().contains(query))
                .map(|path| {
                    let name = Path::new(path).file_name().map_or_else(
                        || path.to_owned(),
                        |name| name.to_string_lossy().into_owned(),
                    );
                    (name, path.to_owned(), path == self.workspace)
                })
                .collect(),
        }
    }

    fn use_workspace(&mut self, workspace: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.submitting || self.workspace == workspace {
            return;
        }
        if self.selected.is_some() {
            self.new_session_in(workspace, window, cx);
        } else {
            self.workspace = workspace;
            self.focus_prompt(window, cx);
            cx.notify();
        }
    }

    fn permission_picker(&self, compact: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = self.permissions();
        let locked =
            self.workspace.is_empty() || self.submitting || self.transcript.activity.active;
        let name = if self.workspace.is_empty() {
            "No workspace grants"
        } else {
            PERMISSION_MODES
                .iter()
                .find(|(mode, _, _)| Some(*mode) == selected)
                .map_or("Read only", |(_, name, _)| *name)
        };
        let view = cx.weak_entity();
        let trigger = if compact {
            icon_button("composer-permissions", SHIELD, name).small()
        } else {
            action_icon(button("composer-permissions", name).ghost(), SHIELD)
                .small()
                .dropdown_caret(true)
        };
        trigger.dropdown_menu_with_anchor(Anchor::BottomRight, move |menu, _, _| {
            PERMISSION_MODES.iter().fold(
                menu.min_w(px(220.)).label("Workspace permissions"),
                |menu, &(mode, title, detail)| {
                    let view = view.clone();
                    menu.item(
                        PopupMenuItem::new(title)
                            .checked(selected == Some(mode))
                            .disabled(locked)
                            .on_click(move |_, _, app| {
                                let _ =
                                    view.update(app, |this, cx| this.choose_permissions(mode, cx));
                            }),
                    )
                    .label(detail)
                },
            )
        })
    }
}
