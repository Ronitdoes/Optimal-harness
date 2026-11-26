use super::{
    ConversationRow, Desktop, Permissions, Reply, RightPane, SmokeMode,
    motion::{COMPACT_WIDTH, Dock, Entrances, Layout, MotionFrame, reveal},
    theme::*,
};
use gpui_kit::component::{
    Disableable, Selectable, Sizable,
    button::ButtonVariants,
    input::{Input, Textarea},
};
use gpui_kit::{
    App, ClickEvent, Context, Div, Entity, FocusHandle, Focusable, FontWeight, IntoElement,
    KeyDownEvent, Render, Window, WindowControlArea, div, list, prelude::*, px, rgb, rgba,
};
use optimal::{
    agent::RunState,
    model::{Content, Role, ToolCall},
    protocol::desktop::{Request, TranscriptItem},
    tools::Decision,
};
use std::path::Path;

const CONVERSATION_WIDTH: f32 = 744.;
const SESSIONS_INSET: f32 = 12.;

fn dock_shell(width: f32, left: bool, panel: Option<Div>, focus: &FocusHandle) -> Option<Div> {
    (width > 0.01).then(|| {
        div()
            .w(px(width))
            .h_full()
            .flex_none()
            .flex()
            .when(left, |dock| dock.justify_end())
            .overflow_hidden()
            .when(!left, |dock| dock.bg(rgba(PANEL)))
            .when_some(panel, |dock, panel| dock.track_focus(focus).child(panel))
    })
}

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.record_smoke_render();
        let layout = self.layout_for(window);
        let previous = self.layout.replace(layout);
        self.restore_focus(layout, previous, window, cx);
        let empty = self.transcript.items.is_empty()
            && self.transcript.preview.is_none()
            && !self.transcript.activity.active;
        let motion = self.motion.frame(
            layout,
            previous,
            Entrances {
                preview: layout.preview,
                permissions: layout.show_conversation() && self.permissions_open,
                empty: layout.show_conversation() && empty,
                running: !empty && (self.transcript.activity.active || self.submitting),
            },
        );
        if motion.animating {
            window.request_animation_frame();
        }
        let sessions = layout.sessions.then(|| {
            let width = layout.sessions_width();
            div()
                .flex()
                .flex_none()
                .w(px(width))
                .p(px(SESSIONS_INSET))
                .child(self.session_sidebar(width - 2. * SESSIONS_INSET, cx))
        });
        let pane = layout.right.map(|dock| {
            let panel = match dock {
                Dock::Files => self.file_browser(cx),
                Dock::Activity => self.inspector(cx),
                Dock::Models => self.model_picker(cx),
            };
            reveal(panel, motion.dock_body, 12., 0., 0.72)
        });
        let editor = self.file_preview(cx).map(|editor| {
            reveal(editor, motion.preview, 16., 0., 0.68).track_focus(&self.focus.preview)
        });
        div()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(rgb(BG))
            .text_color(rgb(TEXT))
            .font_family("Segoe UI")
            .text_size(px(14.))
            .line_height(px(22.))
            .on_key_down(cx.listener(Self::shortcuts))
            .child(self.titlebar(window, layout.sessions, cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .overflow_hidden()
                    .children(dock_shell(
                        motion.sessions_width,
                        true,
                        sessions,
                        &self.focus.sessions,
                    ))
                    .when(layout.show_conversation(), |shell| {
                        shell.child(self.conversation(layout, empty, &motion, window, cx))
                    })
                    .children(editor)
                    .children(dock_shell(
                        motion.right_width,
                        false,
                        pane,
                        &self.focus.right,
                    )),
            )
    }
}

impl Desktop {
    fn layout_for(&self, window: &Window) -> Layout {
        let right = if self.model_picker_open {
            Some(Dock::Models)
        } else {
            match self.right_pane {
                RightPane::None => None,
                RightPane::Activity => Some(Dock::Activity),
                RightPane::Files => Some(Dock::Files),
            }
        };
        Layout::new(
            window.viewport_size().width.into(),
            self.sessions_open,
            right,
            self.files.is_preview_open(),
        )
    }

    fn restore_focus(
        &self,
        layout: Layout,
        previous: Option<Layout>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(previous) = previous else { return };
        let lost_focus = (previous.sessions
            && !layout.sessions
            && self.focus.sessions.contains_focused(window, cx))
            || (previous.right != layout.right && self.focus.right.contains_focused(window, cx))
            || (!layout.preview && self.focus.preview.contains_focused(window, cx))
            || (!layout.show_conversation()
                && self.focus.conversation.contains_focused(window, cx))
            || (!self.permissions_open && self.focus.permissions.contains_focused(window, cx));
        if lost_focus {
            if layout.show_conversation() {
                self.focus_prompt(window, cx);
            } else {
                self.focus.preview.focus(window, cx);
            }
        }
    }

    fn record_smoke_render(&mut self) {
        if self
            .transcript
            .preview
            .as_ref()
            .is_some_and(|preview| !preview.text.is_empty())
        {
            self.preview_renders += 1;
        }
        if let Some(smoke) = &self.smoke {
            match &smoke.mode {
                SmokeMode::Prepare { .. } if !self.transcript.pending.is_empty() => {
                    smoke.done.set(true)
                }
                SmokeMode::Vote { index, race } => {
                    let mut race = race.borrow_mut();
                    if let Some(id) = self.transcript.pending.keys().next() {
                        race.pending[*index] = Some(*id);
                    }
                    if let Some(decision) = self.transcript.latest_decision {
                        race.decisions[*index] = Some(decision);
                    }
                }
                _ => {}
            }
        }
    }

    fn shortcuts(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let mods = event.keystroke.modifiers;
        let control = mods.control || mods.platform;
        match (event.keystroke.key.as_str(), control) {
            ("tab", false) if mods.shift => window.focus_prev(cx),
            ("tab", false) => window.focus_next(cx),
            ("escape", _) => self.stop(),
            ("l", true) => self.reveal_prompt(window, cx),
            ("k", true) => self.toggle_model_picker(window, cx),
            ("n", true) => self.new_session(window, cx),
            ("b", true) => self.toggle_sessions(window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn toggle_sessions(&mut self, window: &Window, cx: &mut Context<Self>) {
        let layout = self.layout_for(window);
        if layout.compact && layout.right.is_some() {
            self.model_picker_open = false;
            self.right_pane = RightPane::None;
            self.sessions_open = true;
        } else {
            self.sessions_open = !self.sessions_open;
        }
        cx.notify();
    }

    pub(super) fn reveal_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.layout_for(window).show_conversation() {
            self.files.close_preview();
            cx.notify();
        }
        self.focus_prompt(window, cx);
    }

    fn workspace_name(&self) -> String {
        let workspace = &self.workspace;
        Path::new(workspace)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .or_else(|| (!workspace.is_empty()).then(|| workspace.clone()))
            .unwrap_or_else(|| "No workspace".to_owned())
    }

    fn titlebar(&self, window: &Window, show_sessions: bool, cx: &mut Context<Self>) -> Div {
        let title_text = self.selected.as_ref().map(|key| self.session_title(key));
        let activity_selected = self.right_pane == RightPane::Activity && !self.model_picker_open;
        let files_selected = self.right_pane == RightPane::Files && !self.model_picker_open;
        let approvals = self.transcript.pending.len();
        div()
            .h(px(48.))
            .flex_none()
            .flex()
            .items_center()
            .pl_3()
            .gap_2()
            .bg(rgb(BG))
            .border_b_1()
            .border_color(rgba(LINE))
            .child(
                icon_button("toggle-sessions", NAV, "Sessions · Ctrl+B")
                    .selected(show_sessions)
                    .toggled(show_sessions)
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_sessions(window, cx))),
            )
            .child(
                div()
                    .id("titlebar-drag")
                    .window_control_area(WindowControlArea::Drag)
                    .h_full()
                    .flex()
                    .items_center()
                    .min_w_0()
                    .flex_1()
                    .gap_2()
                    .child(brand(24.))
                    .child(title("Optimal").flex_none())
                    .when_some(title_text, |bar, name| {
                        bar.child(muted("/").text_color(rgb(DIM)))
                            .child(muted(name.to_owned()).min_w_0().truncate())
                    }),
            )
            .child(
                div()
                    .h_full()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1()
                    .pr_3()
                    .when(!show_sessions, |bar| {
                        bar.child(
                            action_icon(button("new-session", "New chat"), PLUS).on_click(
                                cx.listener(|this, _, window, cx| this.new_session(window, cx)),
                            ),
                        )
                    })
                    .child(
                        icon_button("toggle-activity", ACTIVITY, "Activity and approvals")
                            .selected(activity_selected)
                            .toggled(activity_selected)
                            .when(approvals > 0, |button| button.text_color(rgb(GOLD)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.toggle_pane(RightPane::Activity, cx)
                            })),
                    )
                    .child(
                        icon_button("toggle-files", FOLDER, "Workspace files")
                            .selected(files_selected)
                            .toggled(files_selected)
                            .on_click(cx.listener(|this, _, window, cx| {
                                if this.files.is_preview_open()
                                    && this.right_pane == RightPane::Files
                                    && !this.model_picker_open
                                    && window.viewport_size().width < px(COMPACT_WIDTH)
                                {
                                    this.files.close_preview();
                                    cx.notify();
                                } else {
                                    this.toggle_pane(RightPane::Files, cx);
                                }
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .h_full()
                    .border_l_1()
                    .border_color(rgba(LINE))
                    .child(caption_button(
                        "minimize",
                        "icons/window-minimize.svg",
                        WindowControlArea::Min,
                    ))
                    .child(caption_button(
                        "maximize",
                        if window.is_maximized() {
                            "icons/window-restore.svg"
                        } else {
                            "icons/window-maximize.svg"
                        },
                        WindowControlArea::Max,
                    ))
                    .child(caption_button(
                        "close",
                        "icons/window-close.svg",
                        WindowControlArea::Close,
                    )),
            )
    }

    fn conversation(
        &self,
        layout: Layout,
        empty: bool,
        motion: &MotionFrame,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let active = self.transcript.activity.active;
        let status = self
            .transcript
            .activity
            .status
            .as_deref()
            .map(|message| match message {
                "Response ended early. Continue from saved results." => {
                    "Response ended early. Send a follow-up to use the saved results."
                }
                other => other,
            });
        let run_notice = status.or_else(|| {
            if active {
                return None;
            }
            match self.transcript.durable_status.as_deref() {
                Some("limit_reached") => {
                    Some("Run limit reached. Send a follow-up to use the saved results.")
                }
                Some("truncated") => {
                    Some("Response ended early. Send a follow-up to use the saved results.")
                }
                _ => None,
            }
        });
        div()
            .track_focus(&self.focus.conversation)
            .when(layout.split, |pane| {
                pane.w(px(layout.conversation_width)).min_w_0()
            })
            .when(!layout.split, |pane| pane.flex_1().min_w_0())
            .min_h_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .items_center()
            .px(if layout.stacked { px(16.) } else { px(28.) })
            .when_some(
                self.notice
                    .as_deref()
                    .or_else(|| run_notice.filter(|_| empty))
                    .map(str::to_owned),
                |pane, message| {
                    pane.child(
                        div()
                            .w_full()
                            .max_w(px(CONVERSATION_WIDTH))
                            .mt_3()
                            .mb_2()
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .p_2()
                            .rounded(px(8.))
                            .border_1()
                            .border_color(rgba(0xe7a39a59))
                            .bg(rgba(CARD))
                            .child(muted(message).min_w_0().text_color(rgb(DANGER)))
                            .when(self.service_ready == Some(false), |notice| {
                                notice.child(button("refresh-sessions", "Refresh").on_click(
                                    cx.listener(|this, _, _, _| {
                                        this.send(Request::List, Reply::List)
                                    }),
                                ))
                            }),
                    )
                },
            )
            .when(
                !self.transcript.pending.is_empty()
                    && (self.right_pane != RightPane::Activity || self.model_picker_open),
                |pane| {
                    pane.child(
                        div()
                            .w_full()
                            .max_w(px(CONVERSATION_WIDTH))
                            .mt_3()
                            .flex()
                            .items_center()
                            .gap_2()
                            .p_2()
                            .rounded(px(9.))
                            .bg(rgba(WARNING_SURFACE))
                            .border_1()
                            .border_color(rgba(WARNING_BORDER))
                            .child(dot(GOLD))
                            .child(muted("Approval needed").text_color(rgb(GOLD)))
                            .child(button("review-approvals", "Review").on_click(cx.listener(
                                |this, _, _, cx| this.toggle_pane(RightPane::Activity, cx),
                            ))),
                    )
                },
            )
            .when(empty, |pane| {
                pane.child(
                    div()
                        .flex_1()
                        .w_full()
                        .max_w(px(620.))
                        .flex()
                        .flex_col()
                        .justify_center()
                        .pb_5()
                        .gap_3()
                        .child(reveal(brand(46.), motion.empty_mark, 0., 13., 0.15))
                        .child(reveal(
                            div()
                                .pb_1()
                                .text_size(px(32.))
                                .line_height(px(40.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(if self.selected.is_some() {
                                    "Start a conversation"
                                } else {
                                    "What are you working on?"
                                }),
                            motion.empty_heading,
                            0.,
                            9.,
                            0.12,
                        ))
                        .child(self.composer(true, motion, window, cx)),
                )
            })
            .when(!empty, |pane| {
                pane.child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .max_w(px(CONVERSATION_WIDTH))
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        .child(self.transcript_list(cx)),
                )
                .child(
                    div()
                        .w_full()
                        .max_w(px(CONVERSATION_WIDTH))
                        .flex_none()
                        .pb_2()
                        .when(
                            active || (self.submitting && self.pending_prompt.is_none()),
                            |footer| footer.child(self.run_status(motion.run)),
                        )
                        .when_some(run_notice.map(str::to_owned), |footer, message| {
                            footer.child(
                                div()
                                    .mb_2()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .rounded(px(8.))
                                    .bg(rgba(CARD))
                                    .border_1()
                                    .border_color(rgba(LINE))
                                    .p_2()
                                    .child(dot(GOLD))
                                    .child(muted(message).min_w_0()),
                            )
                        })
                        .child(self.composer(layout.stacked, motion, window, cx)),
                )
            })
    }

    fn run_status(&self, progress: f32) -> Div {
        let label = self
            .transcript
            .activity
            .state
            .map_or("Starting", state_label);
        div()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .pb_2()
            .child(reveal(dot(GOLD), progress, -5., 0., 0.2))
            .child(muted(label).text_color(rgb(GOLD)))
    }

    fn transcript_list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        list(self.list.clone(), move |index, _, app| {
            let desktop = entity.read(app);
            match desktop.conversation_rows.get(index).copied() {
                Some(ConversationRow::Message(item)) => {
                    let row = &desktop.transcript.items[item];
                    let thinking = desktop.thinking(
                        &entity,
                        index,
                        row.id,
                        row.message.content.iter().filter_map(|part| match part {
                            Content::Reasoning { text } => Some(text.as_str()),
                            _ => None,
                        }),
                    );
                    transcript_row(row, item, thinking, open_tool_detail(&entity, item))
                }
                Some(ConversationRow::Activity {
                    first,
                    end,
                    expanded,
                }) => desktop.activity_group(&entity, index, first, end, expanded),
                None => div().w_full().py_3().when_some(
                    desktop.transcript.preview.as_ref(),
                    |row, preview| {
                        row.when_some(
                            desktop.thinking(
                                &entity,
                                index,
                                preview.id,
                                [preview.reasoning.as_str()],
                            ),
                            |row, thinking| row.child(thinking),
                        )
                        .when(!preview.text.is_empty(), |row| {
                            row.child(assistant_heading().mb_2())
                                .child(markdown(&preview.text))
                        })
                    },
                ),
            }
            .when(index == 0, |row| row.mt_4())
            .into_any_element()
        })
        .flex_1()
        .min_h_0()
        .w_full()
        .max_w(px(CONVERSATION_WIDTH))
        .pb_3()
    }

    fn thinking<'a>(
        &self,
        entity: &Entity<Self>,
        index: usize,
        id: i64,
        text: impl IntoIterator<Item = &'a str>,
    ) -> Option<Div> {
        let mut text = text
            .into_iter()
            .filter(|part| !part.trim().is_empty())
            .peekable();
        let latest = text.peek()?.trim_end();
        let start = latest.ceil_char_boundary(latest.len().saturating_sub(280));
        let preview = latest[start..]
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let expanded = self.expanded_thinking.contains(&id);
        let handle = entity.clone();
        Some(
            div()
                .pb_2()
                .child(
                    action_icon(
                        button(("thinking", index), "Thinking").ghost(),
                        if expanded { DOWN } else { RIGHT },
                    )
                    .aria_expanded(expanded)
                    .on_click(move |_, _, app| {
                        handle.update(app, |this, cx| {
                            if !this.expanded_thinking.remove(&id) {
                                this.expanded_thinking.insert(id);
                            }
                            this.list.splice(index..index + 1, 1);
                            cx.notify();
                        });
                    }),
                )
                .when(!expanded, |panel| {
                    panel.child(muted(preview).ml_5().line_clamp(2).overflow_hidden())
                })
                .when(expanded, |panel| {
                    panel.child(
                        div()
                            .ml_2()
                            .p_3()
                            .rounded(px(8.))
                            .bg(rgba(CARD))
                            .border_1()
                            .border_color(rgba(LINE))
                            .children(text.map(|part| muted(part.to_owned()))),
                    )
                }),
        )
    }

    fn activity_group(
        &self,
        entity: &Entity<Self>,
        index: usize,
        first: usize,
        end: usize,
        expanded: bool,
    ) -> Div {
        let items = &self.transcript.items[first..end];
        let mut calls = 0;
        let mut results = 0;
        for part in items.iter().flat_map(|row| &row.message.content) {
            match part {
                Content::ToolCall(_) => calls += 1,
                Content::ToolResult { .. } => results += 1,
                _ => {}
            }
        }
        let count = calls.max(results);
        let label = match count {
            0 => "Tool activity".to_owned(),
            1 => "1 tool operation".to_owned(),
            _ => format!("{count} tool operations"),
        };
        let handle = entity.clone();
        div()
            .w_full()
            .py_1()
            .child(
                action_icon(
                    button(("activity-group", first), label).ghost(),
                    if expanded { DOWN } else { RIGHT },
                )
                .aria_expanded(expanded)
                .on_click(move |_, _, app| {
                    handle.update(app, |this, cx| {
                        if let Some(ConversationRow::Activity { expanded, .. }) =
                            this.conversation_rows.get_mut(index)
                        {
                            *expanded = !*expanded;
                            this.list.splice(index..index + 1, 1);
                            cx.notify();
                        }
                    });
                }),
            )
            .when(expanded, |group| {
                group.child(
                    div()
                        .ml_3()
                        .pl_2()
                        .border_l_1()
                        .border_color(rgba(LINE))
                        .children(items.iter().enumerate().map(|(offset, row)| {
                            let item = first + offset;
                            if row.message.role == Role::Tool {
                                transcript_row(row, item, None, open_tool_detail(entity, item))
                            } else {
                                div().children(row.message.content.iter().filter_map(|part| {
                                    match part {
                                        Content::ToolCall(call) => Some(tool_call_row(call)),
                                        _ => None,
                                    }
                                }))
                            }
                        })),
                )
            })
    }

    fn composer(
        &self,
        stacked: bool,
        motion: &MotionFrame,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let active = self.transcript.activity.active;
        let sending = self.pending_prompt.is_some();
        let input = self.fields.prompt.read(cx);
        let focused = input.focus_handle(cx).is_focused(window);
        let draft = input.value();
        let has_draft = !draft.trim().is_empty();
        let model = self.model.as_str();
        let model = model.split_once('/').map_or(model, |(_, id)| id);
        let context = div()
            .flex()
            .min_w_0()
            .items_center()
            .gap_2()
            .text_color(rgb(DIM))
            .child(icon(FOLDER, 13.))
            .child(muted(self.workspace_name()).min_w_0().truncate())
            .when_some(self.selected.as_ref(), |bar, key| {
                bar.child(muted("·").text_color(rgb(DIM)))
                    .child(muted(key.branch.clone()).max_w(px(120.)).truncate())
            });
        let locked = sending || self.submitting;
        let card = div()
            .id("composer")
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .rounded(px(12.))
            .border_1()
            .border_color(rgba(if focused { FOCUS } else { LINE }))
            .bg(rgba(COMPOSER))
            .child(
                div().w_full().min_h(px(48.)).px_3().pt_3().child(
                    Textarea::new(&self.fields.prompt)
                        .appearance(false)
                        .aria_label("Message")
                        .w_full(),
                ),
            )
            .child(
                div()
                    .w_full()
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
                            .child(
                                icon_button(
                                    "composer-files",
                                    FOLDER,
                                    "Browse files and insert a path",
                                )
                                .on_click(cx.listener(
                                    |this, _, _, cx| this.toggle_pane(RightPane::Files, cx),
                                )),
                            )
                            .child(
                                icon_button(
                                    "composer-permissions",
                                    SHIELD,
                                    "Workspace permissions",
                                )
                                .selected(self.permissions_open)
                                .aria_expanded(self.permissions_open)
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.permissions_open = !this.permissions_open;
                                        cx.notify();
                                    },
                                )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(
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
                                .flex_shrink_1()
                                .max_w(px(if stacked { 160. } else { 228. }))
                                .min_w_0()
                                .dropdown_caret(true)
                                .aria_expanded(self.model_picker_open)
                                .selected(self.model_picker_open)
                                .tooltip(self.model.clone())
                                .on_click(cx.listener(
                                    |this, _, window, cx| this.toggle_model_picker(window, cx),
                                )),
                            )
                            .when(active && has_draft, |bar| {
                                bar.child(button("steer", "Steer").disabled(locked).on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.submit(window, cx);
                                        this.focus_prompt(window, cx);
                                    }),
                                ))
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
            );
        div()
            .w_full()
            .flex()
            .flex_col()
            .when(self.permissions_open, |composer| {
                composer.child(
                    reveal(self.permissions_menu(cx), motion.permissions, 0., 8., 0.64)
                        .track_focus(&self.focus.permissions),
                )
            })
            .child(card)
            .child(
                div()
                    .min_h(px(35.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_2()
                    .child(context)
                    .when(sending || motion.send < 1., |bar| {
                        bar.child(reveal(
                            div()
                                .flex_none()
                                .flex()
                                .items_center()
                                .gap_1()
                                .text_color(rgb(ACCENT))
                                .child(icon(UP, 10.))
                                .child(
                                    muted(if sending { "Sending…" } else { "Sent" })
                                        .text_color(rgb(ACCENT)),
                                ),
                            motion.send,
                            0.,
                            6.,
                            0.45,
                        ))
                    }),
            )
    }

    fn permissions_menu(&self, cx: &mut Context<Self>) -> Div {
        let selected = self.permissions();
        let locked =
            self.submitting || self.transcript.activity.active || self.workspace.is_empty();
        div()
            .mb_2()
            .p_2()
            .rounded(px(8.))
            .border_1()
            .border_color(rgba(LINE))
            .bg(rgba(COMPOSER))
            .flex()
            .flex_col()
            .gap_1()
            .child(title("Workspace permissions"))
            .child(muted(if self.workspace.is_empty() {
                "This session has no workspace."
            } else if locked {
                "Permissions can change between runs."
            } else if selected.is_none() {
                "Writes are off in this session."
            } else {
                "Writes are enabled."
            }))
            .children(
                [
                    (Permissions::ShellOff, "Shell off", "Ask before writes"),
                    (
                        Permissions::ShellOn,
                        "Shell on",
                        "Ask before writes and shell commands",
                    ),
                    (
                        Permissions::FullControl,
                        "Full control",
                        "Run workspace writes and sandboxed shell commands without asking",
                    ),
                ]
                .into_iter()
                .enumerate()
                .map(|(index, (mode, name, detail))| {
                    row_button(("permission-mode", index), format!("{name}. {detail}"))
                        .selected(selected == Some(mode))
                        .disabled(locked)
                        .h(px(50.))
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .whitespace_normal()
                                .child(title(name))
                                .child(muted(detail)),
                        )
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.choose_permissions(mode, cx)),
                        )
                }),
            )
    }
}

fn caption_button(
    id: &'static str,
    path: &'static str,
    area: WindowControlArea,
) -> impl IntoElement {
    div()
        .id(id)
        .window_control_area(area)
        .w(px(34.))
        .h_full()
        .flex()
        .items_center()
        .justify_center()
        .text_color(rgb(MUTED))
        .hover(move |style| {
            if area == WindowControlArea::Close {
                style.bg(rgb(0x9b3c4e)).text_color(rgb(TEXT))
            } else {
                style.bg(rgba(HOVER)).text_color(rgb(TEXT))
            }
        })
        .child(icon(path, 14.))
}

fn transcript_row(
    row: &TranscriptItem,
    index: usize,
    thinking: Option<Div>,
    show: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    let body = div()
        .flex()
        .flex_col()
        .gap_1()
        .min_w_0()
        .when_some(thinking, |body, thinking| body.child(thinking))
        .when(row.message.is_incomplete(), |body| {
            body.child(muted("Incomplete response").text_color(rgb(GOLD)))
        })
        .children(row.message.content.iter().filter_map(|part| match part {
            Content::Text { text } if !text.is_empty() => Some(markdown(text).into_any_element()),
            Content::ToolResult { result, .. } => {
                let status = result["status"]
                    .as_str()
                    .unwrap_or("Tool result")
                    .replace('_', " ");
                let path = result
                    .pointer("/result/path")
                    .and_then(|path| path.as_str());
                Some(
                    muted(path.map_or(status.clone(), |path| format!("{status} · {path}")))
                        .into_any_element(),
                )
            }
            _ => None,
        }));
    match row.message.role {
        Role::User => div().flex().justify_end().w_full().pt_4().pb_6().child(
            body.max_w(gpui_kit::relative(0.84))
                .px_4()
                .py_3()
                .rounded(px(14.))
                .border_1()
                .border_color(rgba(LINE))
                .bg(rgba(BUBBLE)),
        ),
        Role::Tool => div().w_full().child(
            row_button(("tool-output", index), "Open tool output")
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(icon(RIGHT, 10.))
                        .child(body),
                )
                .on_click(show),
        ),
        _ => div()
            .w_full()
            .py_3()
            .flex()
            .flex_col()
            .gap_2()
            .child(assistant_heading())
            .child(body),
    }
}

fn assistant_heading() -> Div {
    div()
        .flex()
        .items_center()
        .gap_2()
        .child(brand(22.))
        .child(title("Optimal"))
}

fn tool_call_row(call: &ToolCall) -> Div {
    let path = serde_json::from_str::<serde_json::Value>(&call.arguments)
        .ok()
        .and_then(|value| value["path"].as_str().map(str::to_owned));
    div()
        .flex()
        .items_center()
        .gap_2()
        .px_2()
        .py_1()
        .text_color(rgb(DIM))
        .child(icon(TERMINAL, 12.))
        .child(muted(call.name.replace('_', " ")))
        .when_some(path, |line, path| {
            line.child(
                muted(path)
                    .min_w_0()
                    .truncate()
                    .px_1()
                    .rounded(px(4.))
                    .bg(rgba(CARD)),
            )
        })
}

fn open_tool_detail(
    entity: &Entity<Desktop>,
    item: usize,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let handle = entity.clone();
    move |_, _, app| {
        handle.update(app, |this, cx| {
            this.detail = Some(item);
            this.artifact = None;
            this.model_picker_open = false;
            this.right_pane = RightPane::Activity;
            cx.notify();
        });
    }
}

fn label(title: &'static str) -> Div {
    div()
        .text_xs()
        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
        .text_color(rgb(MUTED))
        .child(title)
}

fn token_field(name: &'static str, state: &Entity<gpui_kit::component::input::InputState>) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .child(muted(name))
        .child(
            div()
                .w(px(124.))
                .child(Input::new(state).aria_label(name).small()),
        )
}

impl Desktop {
    fn model_picker(&self, cx: &mut Context<Self>) -> Div {
        let filter = self
            .fields
            .model_search
            .read(cx)
            .value()
            .trim()
            .to_lowercase();
        let mut models = self
            .models
            .iter()
            .filter(|model| model.to_lowercase().contains(&filter))
            .peekable();
        let no_matches = models.peek().is_none() && !filter.is_empty();
        let locked = self.submitting || self.transcript.activity.active;
        panel(Dock::Models.width())
            .border_l_1()
            .border_color(rgba(LINE))
            .child(panel_header("OpenRouter models").child(
                icon_button("close-models", CLOSE, "Close model picker").on_click(
                    cx.listener(|this, _, window, cx| this.toggle_model_picker(window, cx)),
                ),
            ))
            .child(
                div()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(title("OpenRouter API key"))
                            .when(!self.credential.is_empty(), |section| {
                                section.child(muted(self.credential.clone()))
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().flex_1().min_w_0().child(self.fields.key.clone()))
                            .child(
                                button("save-key", "Save key")
                                    .on_click(cx.listener(|this, _, _, cx| this.store_key(cx))),
                            ),
                    )
                    .child(
                        Input::new(&self.fields.model_search)
                            .aria_label("Search models")
                            .prefix(icon(SEARCH, 14.))
                            .small(),
                    ),
            )
            .child(
                div()
                    .id("model-list")
                    .min_h_0()
                    .flex_1()
                    .overflow_y_scroll()
                    .px_3()
                    .pb_3()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .when(no_matches, |list| {
                        list.child(muted("No models match this search.").p_2())
                    })
                    .when(self.models.is_empty() && filter.is_empty(), |list| {
                        list.child(muted("The model catalog is currently empty.").p_2())
                    })
                    .children(models.map(|model| {
                        let selected = *model == self.model;
                        let model = model.clone();
                        let id = gpui_kit::SharedString::from(format!("model:{model}"));
                        row_button(id, model.clone())
                            .selected(selected)
                            .disabled(locked)
                            .child(div().w_full().min_w_0().truncate().child(model.clone()))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.choose_model(model.clone(), cx)
                            }))
                    })),
            )
            .child(
                div()
                    .flex_none()
                    .border_t_1()
                    .border_color(rgba(LINE))
                    .p_3()
                    .child(
                        row_button("token-limits", "Session token limits")
                            .aria_expanded(self.token_limits_open)
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .justify_between()
                                    .items_center()
                                    .child(title("Session token limits"))
                                    .child(icon(
                                        if self.token_limits_open { DOWN } else { RIGHT },
                                        14.,
                                    )),
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.token_limits_open = !this.token_limits_open;
                                cx.notify();
                            })),
                    )
                    .when(self.token_limits_open, |section| {
                        section.child(
                            div()
                                .p_2()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(muted(
                                    "Blank uses model limits and a 32,768-token reply cap.",
                                ))
                                .child(token_field("Model context", &self.fields.context_limit))
                                .child(token_field("Maximum input", &self.fields.input_limit))
                                .child(token_field("Maximum output", &self.fields.output_limit))
                                .child(
                                    button("save-token-limits", "Save limits")
                                        .disabled(locked)
                                        .on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.save_token_limits(cx)
                                            }),
                                        ),
                                ),
                        )
                    }),
            )
    }

    fn inspector(&self, cx: &mut Context<Self>) -> Div {
        let detail = self
            .detail
            .and_then(|index| self.transcript.items.get(index))
            .or_else(|| {
                self.transcript
                    .latest_diff
                    .and_then(|id| self.transcript.items.iter().rev().find(|row| row.id == id))
            });
        panel(Dock::Activity.width())
            .border_l_1()
            .border_color(rgba(LINE))
            .child(panel_header("Activity").child(
                icon_button("close-activity", CLOSE, "Close activity").on_click(
                    cx.listener(|this, _, _, cx| this.toggle_pane(RightPane::Activity, cx)),
                ),
            ))
            .child(
                div()
                    .id("inspector")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .when_some(self.transcript.latest_decision, |pane, (id, decision)| {
                        pane.child(
                            div()
                                .text_sm()
                                .text_color(rgb(if decision == Decision::Allow {
                                    ACCENT
                                } else {
                                    DANGER
                                }))
                                .child(format!(
                                    "Approval {id} · {}",
                                    if decision == Decision::Allow {
                                        "Allowed"
                                    } else {
                                        "Denied"
                                    }
                                )),
                        )
                    })
                    .children(self.transcript.pending.values().map(|approval| {
                        let id = approval.id;
                        let arguments =
                            serde_json::to_string_pretty(approval.operation.arguments())
                                .unwrap_or_default();
                        div()
                            .p_3()
                            .rounded(px(9.))
                            .bg(rgba(WARNING_SURFACE))
                            .border_1()
                            .border_color(rgba(WARNING_BORDER))
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .text_color(rgb(GOLD))
                                    .child(format!("Approve {}", approval.operation.name())),
                            )
                            .child(code(&arguments))
                            .child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(button(("allow", id as usize), "Allow").on_click(
                                        cx.listener(move |this, _, _, _| {
                                            this.resolve(id, Decision::Allow);
                                        }),
                                    ))
                                    .child(button(("deny", id as usize), "Deny").on_click(
                                        cx.listener(move |this, _, _, _| {
                                            this.resolve(id, Decision::Deny);
                                        }),
                                    )),
                            )
                    }))
                    .child(title(if self.detail.is_some() {
                        "Tool output"
                    } else {
                        "Changes"
                    }))
                    .when_some(self.artifact.as_ref(), |pane, text| {
                        pane.child(diff_text(text))
                    })
                    .when(self.artifact.is_none(), |pane| match detail {
                        Some(row) => pane.child(detail_view(row)),
                        None => pane.child(
                            div()
                                .text_sm()
                                .text_color(rgb(MUTED))
                                .child("Open a tool result to inspect its output."),
                        ),
                    })
                    .when_some(
                        self.transcript.artifacts.get("diff").cloned(),
                        |pane, digest| {
                            pane.child(button("artifact", "Open latest saved patch").on_click(
                                cx.listener(move |this, _, _, _| {
                                    if let Some(key) = this.selected.clone() {
                                        this.send(
                                            Request::Artifact {
                                                digest: digest.clone(),
                                            },
                                            Reply::Artifact(key),
                                        );
                                    }
                                }),
                            ))
                        },
                    ),
            )
    }
}

fn state_label(state: RunState) -> &'static str {
    match state {
        RunState::Idle => "Starting",
        RunState::PreparingContext => "Preparing context",
        RunState::WaitingForModel => "Waiting for model",
        RunState::StreamingResponse => "Responding",
        RunState::ValidatingTools => "Validating tools",
        RunState::AwaitingApproval => "Awaiting approval",
        RunState::ExecutingTools => "Executing tools",
        RunState::RecordingResults => "Recording results",
        RunState::Completed => "Completed",
        RunState::Cancelled => "Stopped",
        RunState::Interrupted => "Interrupted",
        RunState::Failed => "Failed",
        RunState::LimitReached => "Run limit reached",
    }
}

fn markdown(text: &str) -> Div {
    let mut out = div()
        .flex()
        .flex_col()
        .gap_2()
        .text_size(px(15.))
        .line_height(px(24.));
    let mut lines = text.split_inclusive('\n').peekable();
    let mut blocks = 0;
    while let Some(line) = lines.next() {
        blocks += 1;
        if blocks == 256 {
            return out.child(format!("{line}{}", lines.collect::<String>()));
        }
        if line.trim_start().starts_with("```") {
            let mut block = String::new();
            for line in lines.by_ref() {
                if line.trim_start().starts_with("```") {
                    break;
                }
                block.push_str(line);
            }
            out = out.child(code(&block));
            continue;
        }
        let text = line.trim();
        if let Some(heading) = text
            .strip_prefix("### ")
            .or_else(|| text.strip_prefix("## "))
            .or_else(|| text.strip_prefix("# "))
        {
            out = out.child(
                div()
                    .text_size(px(17.))
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .child(heading.to_owned()),
            );
        } else if let Some(item) = text.strip_prefix("- ").or_else(|| text.strip_prefix("* ")) {
            out = out.child(div().pl_3().child(inline(&format!("• {item}"))));
        } else {
            let mut paragraph = line.to_owned();
            while lines.peek().is_some_and(|line| {
                !["```", "# ", "## ", "### ", "- ", "* "]
                    .iter()
                    .any(|prefix| line.trim_start().starts_with(prefix))
            }) {
                paragraph.push_str(lines.next().expect("next paragraph line"));
            }
            out = out.child(inline(&paragraph));
        }
    }
    out
}

fn inline(text: &str) -> gpui_kit::StyledText {
    let mut display = String::new();
    let mut highlights = Vec::new();
    let mut remaining = text;
    while let Some(index) = remaining.find(['*', '`']) {
        display.push_str(&remaining[..index]);
        remaining = &remaining[index..];
        let marker = if remaining.starts_with("**") {
            "**"
        } else {
            &remaining[..1]
        };
        let content = &remaining[marker.len()..];
        if let Some(end) = content.find(marker).filter(|end| *end > 0) {
            let start = display.len();
            display.push_str(&content[..end]);
            let style = if marker == "`" {
                gpui_kit::HighlightStyle {
                    color: Some(rgb(ACCENT).into()),
                    ..Default::default()
                }
            } else {
                gpui_kit::HighlightStyle {
                    font_weight: Some(gpui_kit::FontWeight::SEMIBOLD),
                    ..Default::default()
                }
            };
            highlights.push((start..display.len(), style));
            remaining = &content[end + marker.len()..];
        } else {
            display.push_str(marker);
            remaining = content;
        }
    }
    display.push_str(remaining);
    gpui_kit::StyledText::new(display).with_highlights(highlights)
}

fn code(text: &str) -> Div {
    div()
        .font_family("Consolas")
        .text_size(px(13.))
        .line_height(px(21.))
        .p_3()
        .rounded(px(8.))
        .border_1()
        .border_color(rgba(LINE))
        .bg(rgb(CODE_BG))
        .child(text.to_owned())
}

fn diff_text(text: &str) -> Div {
    let mut lines = text.lines();
    let visible = lines
        .by_ref()
        .take(640)
        .map(|line| {
            let color = if line.starts_with('+') {
                SUCCESS
            } else if line.starts_with('-') {
                DANGER
            } else {
                MUTED
            };
            div().text_color(rgb(color)).child(line.to_owned())
        })
        .collect::<Vec<_>>();
    let rest = lines.count();
    div()
        .font_family("Consolas")
        .text_xs()
        .flex()
        .flex_col()
        .bg(rgb(CODE_BG))
        .p_2()
        .rounded_md()
        .children(visible)
        .when(rest > 0, |pane| {
            let patch = text.to_owned();
            pane.child(
                button(
                    "copy-patch",
                    format!("Copy complete patch · {rest} more lines"),
                )
                .on_click(move |_, _, app| {
                    app.write_to_clipboard(gpui_kit::ClipboardItem::new_string(patch.clone()))
                }),
            )
        })
}

fn detail_view(row: &TranscriptItem) -> Div {
    let mut out = div().flex().flex_col().gap_2().text_sm();
    for part in &row.message.content {
        let Content::ToolResult { result, .. } = part else {
            continue;
        };
        if result["details_archived"] == true {
            out = out.child("Older output is available in session replay.");
            continue;
        }
        if let Some(status) = result["status"].as_str() {
            out = out.child(label("Outcome")).child(status.replace('_', " "));
        }
        for (title, name) in [
            ("Diff", "diff"),
            ("Staged", "staged"),
            ("Unstaged", "unstaged"),
            ("Git status", "porcelain"),
            ("Standard output", "stdout"),
            ("Standard error", "stderr"),
        ] {
            if let Some(text) = result["result"][name]
                .as_str()
                .filter(|text| !text.is_empty())
            {
                out = out.child(label(title)).child(
                    if matches!(name, "diff" | "staged" | "unstaged") {
                        diff_text(text)
                    } else {
                        code(text)
                    },
                );
            }
        }
        if let Some(exit) = result["result"]["exit_code"].as_i64() {
            out = out.child(format!("Exit code {exit}"));
        }
        if let Some(message) = result["message"].as_str() {
            out = out.child(message.to_owned());
        }
    }
    out
}
