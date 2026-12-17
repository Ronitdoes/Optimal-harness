use super::*;
impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.flush_transcript_list();
        self.sync_question_drafts(window, cx);
        self.smoke_rendered_rows.get_mut().clear();
        self.record_smoke_render();
        let layout = self.layout_for(window);
        let previous = self.layout.replace(layout);
        if let Some(previous) = previous {
            if previous.right != layout.right {
                match previous.right {
                    Some(Dock::Files) => self.tree_scroll.wheel.cancel(),
                    Some(Dock::Models) => self.models_scroll.wheel.cancel(),
                    None => {}
                }
            }
            if !layout.sessions && previous.sessions {
                self.project_scroll.wheel.cancel();
            }
            if !layout.show_conversation() && previous.show_conversation() {
                self.transcript_wheel.cancel();
                self.composer_models_scroll.wheel.cancel();
                self.composer_projects_scroll.wheel.cancel();
            }
        }
        self.restore_focus(layout, previous, window, cx);
        self.sync_status_shimmers(cx);
        let empty = self.transcript.items.is_empty()
            && self.transcript.plans.is_empty()
            && self.transcript.questions.is_empty()
            && self.transcript.task_lists.is_empty()
            && self.local_prompts.is_empty()
            && self.transcript.preview.is_none()
            && !self.transcript.activity.active
            && (self.selected.is_none() || self.history.seeded);
        let motion = self.motion.frame(
            layout,
            previous,
            Entrances {
                preview: layout.preview,
                empty: layout.show_conversation() && empty,
                running: !empty && self.visible_run_state().is_some(),
            },
            cx.has_active_drag(),
            cx.reduce_motion() || crate::app::motion::reduced_motion(),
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
                .px(px(SESSIONS_INSET))
                .child(self.session_sidebar(width - 2. * SESSIONS_INSET, window, cx))
        });
        let pane = layout.right.map(|dock| {
            let panel = match dock {
                Dock::Files => self.file_browser(layout.right_width, cx),
                Dock::Models => self.model_picker(layout.right_width, cx),
            };
            reveal(panel, motion.dock_body, 12., 0., 0.72)
        });
        let editor = self
            .run_diff_preview(cx)
            .or_else(|| self.plan_preview(cx))
            .or_else(|| self.file_preview(cx))
            .map(|editor| {
                reveal(editor, motion.preview, 16., 0., 0.68).track_focus(&self.focus.preview)
            });
        let show_sessions = motion.sessions_width > 0.01;
        let show_conversation = layout.show_conversation();
        let show_editor = editor.is_some();
        let show_right = motion.right_width > 0.01;
        if layout.right != Some(Dock::Models) {
            self.model_picker_focus = None;
        } else if show_right && let Some(focus) = self.model_picker_focus.take() {
            focus.focus(window, cx);
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .text_color(rgb(TEXT))
            .font_family(UI_FONT)
            .with_font_fallbacks(typography::ui_fallbacks())
            .text_size(px(typography::UI_SIZE))
            .line_height(px(typography::UI_LINE_HEIGHT))
            .on_key_down(cx.listener(Self::shortcuts))
            .on_drag_move(cx.listener(Self::resize_pane))
            .child(self.titlebar(window, layout.sessions, motion.sessions_width, cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .pr(px(7.))
                    .pb(px(7.))
                    .when(!show_sessions, |body| body.pl(px(7.)))
                    .overflow_hidden()
                    .children(dock_shell(
                        motion.sessions_width,
                        true,
                        sessions,
                        &self.focus.sessions,
                    ))
                    .when(
                        show_sessions && (show_conversation || show_editor || show_right),
                        |body| {
                            body.child(if layout.sessions {
                                resize_divider(
                                    "resize-sessions",
                                    ResizeTarget::Sessions,
                                    |this, _, cx| {
                                        this.pane_widths.sessions = SESSIONS_WIDTH;
                                        cx.notify();
                                    },
                                    cx,
                                )
                            } else {
                                pane_gap()
                            })
                        },
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .child(
                                div()
                                    .flex_1()
                                    .min_h_0()
                                    .w_full()
                                    .flex()
                                    .overflow_hidden()
                                    .when(show_conversation, |shell| {
                                        shell.child(
                                            self.conversation(layout, empty, &motion, window, cx),
                                        )
                                    })
                                    .when(show_conversation && show_editor, |body| {
                                        body.child(if layout.split {
                                            resize_divider(
                                                "resize-split",
                                                ResizeTarget::Split,
                                                |this, _, cx| {
                                                    this.pane_widths.conversation = None;
                                                    cx.notify();
                                                },
                                                cx,
                                            )
                                        } else {
                                            pane_gap()
                                        })
                                    })
                                    .children(editor),
                            )
                            .when_some(
                                self.terminal.as_ref().filter(|_| self.terminal_open),
                                |col, terminal| {
                                    col.child(terminal_resize_divider(cx)).child(
                                        div()
                                            .h(px(self.terminal_height))
                                            .w_full()
                                            .flex_none()
                                            .child(terminal.clone()),
                                    )
                                },
                            ),
                    )
                    .when(show_right && (show_conversation || show_editor), |body| {
                        body.child(if let Some(dock) = layout.right {
                            resize_divider(
                                "resize-right",
                                ResizeTarget::Right,
                                move |this, _, cx| {
                                    this.pane_widths.reset_right(dock);
                                    cx.notify();
                                },
                                cx,
                            )
                        } else {
                            pane_gap()
                        })
                    })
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
    pub(crate) fn layout_for(&self, window: &Window) -> Layout {
        let right = if self.model_picker_open {
            Some(Dock::Models)
        } else {
            match self.right_pane {
                RightPane::None => None,
                RightPane::Files => Some(Dock::Files),
            }
        };
        Layout::with_widths(
            window.viewport_size().width.into(),
            self.sessions_open,
            right,
            self.files.is_preview_open()
                || self.diff_preview.is_some()
                || self.plan_preview.is_some(),
            self.pane_widths,
        )
    }
}
impl Desktop {
    pub(crate) fn restore_focus(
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
                && self.focus.conversation.contains_focused(window, cx));
        if lost_focus {
            if layout.show_conversation() {
                self.focus_prompt(window, cx);
            } else {
                self.focus.preview.focus(window, cx);
            }
        }
    }

    pub(crate) fn record_smoke_render(&mut self) {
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
}
impl Desktop {
    pub(crate) fn workspace_name(&self) -> String {
        let workspace = &self.workspace;
        Path::new(workspace)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .or_else(|| (!workspace.is_empty()).then(|| workspace.clone()))
            .unwrap_or_else(|| "No workspace".to_owned())
    }
}
impl Desktop {
    pub(crate) fn conversation(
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
            .rounded(px(SURFACE_RADIUS))
            .bg(rgb(WORKSPACE))
            .flex()
            .flex_col()
            .items_center()
            .px(if layout.stacked { px(16.) } else { px(28.) })
            .when_some(
                self.notice
                    .as_deref()
                    .or(self.feed_notice.as_deref())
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
            .when(empty, |pane| {
                let syncing = self.selected.is_some()
                    && !self.connected
                    && self.prepared_draft.is_none()
                    && self.feed_notice.is_none();
                if syncing {
                    pane.child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .max_w(px(CONVERSATION_WIDTH))
                            .py_6()
                            .flex()
                            .flex_col()
                            .gap_6()
                            .child(
                                div()
                                    .flex()
                                    .justify_end()
                                    .child(skeleton_bar(240., 36.).rounded(px(14.)).secondary()),
                            )
                            .child(skeleton_stack(&[540., 620., 460., 310.], 14., 10.))
                            .child(
                                div()
                                    .flex()
                                    .justify_end()
                                    .child(skeleton_bar(180., 34.).rounded(px(14.)).secondary()),
                            )
                            .child(skeleton_stack(&[490., 380.], 14., 10.)),
                    )
                    .child(
                        div()
                            .w_full()
                            .max_w(px(CONVERSATION_WIDTH))
                            .flex_none()
                            .pb_2()
                            .child(self.composer(layout.stacked, window, cx)),
                    )
                } else {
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
                            .child(reveal(
                                div()
                                    .flex()
                                    .items_center()
                                    .child(brand_mark(36.).text_color(rgb(TEXT))),
                                motion.empty_mark,
                                0.,
                                9.,
                                0.12,
                            ))
                            .child(reveal(
                                div()
                                    .pb_1()
                                    .font_family(HEADING_FONT)
                                    .text_size(px(typography::DISPLAY_SIZE))
                                    .line_height(px(typography::DISPLAY_LINE_HEIGHT))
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
                            .child(self.composer(layout.stacked, window, cx)),
                    )
                }
            })
            .when(!empty, |pane| {
                let end_state = self.list.is_scrolled_to_end();
                let scrolled_up = self.history_has_newer()
                    || (!self.list.is_following_tail()
                        && !matches!(end_state, Some(true))
                        && (end_state == Some(false)
                            || self.list.max_offset_for_scrollbar().y > px(1.)));
                pane.child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        .child(self.transcript_list(motion, cx))
                        .when(self.loading_older(), |pane| {
                            pane.child(
                                div()
                                    .absolute()
                                    .top_1()
                                    .left_0()
                                    .right_0()
                                    .flex()
                                    .justify_center()
                                    .child(
                                        div()
                                            .rounded(px(8.))
                                            .px_2()
                                            .py_1()
                                            .bg(rgba(CARD))
                                            .child(muted("Loading earlier messages…")),
                                    ),
                            )
                        })
                        .when(scrolled_up, |pane| {
                            let bottom = if layout.stacked && self.visible_run_state().is_some() {
                                px(46.)
                            } else {
                                px(12.)
                            };
                            pane.child(
                                div()
                                    .absolute()
                                    .bottom(bottom)
                                    .left_0()
                                    .right_0()
                                    .flex()
                                    .justify_center()
                                    .child(
                                        div()
                                            .rounded(px(19.))
                                            .bg(rgb(CARD >> 8))
                                            .shadow(vec![BoxShadow {
                                                color: rgba(0x000000c8).into(),
                                                offset: point(px(0.), px(6.)),
                                                blur_radius: px(18.),
                                                spread_radius: px(2.),
                                                inset: false,
                                            }])
                                            .child(
                                                icon_button(
                                                    "scroll-to-bottom",
                                                    DOWN,
                                                    "Scroll to bottom",
                                                )
                                                .secondary()
                                                .with_size(px(26.))
                                                .size(px(38.))
                                                .rounded(px(19.))
                                                .border_1()
                                                .border_color(rgba(LINE))
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    if this.history_has_newer() {
                                                        this.scroll_to_bottom(cx);
                                                    } else {
                                                        this.transcript_wheel.to_bottom(
                                                            this.list.clone(),
                                                            cx.entity_id(),
                                                            window,
                                                            cx,
                                                        );
                                                    }
                                                })),
                                            ),
                                    ),
                            )
                        })
                        .when_some(self.visible_run_state(), |pane, state| {
                            pane.child(
                                div()
                                    .absolute()
                                    .bottom_0()
                                    .left_0()
                                    .right_0()
                                    .flex()
                                    .justify_center()
                                    .child(
                                        div()
                                            .w_full()
                                            .max_w(px(CONVERSATION_WIDTH))
                                            .child(self.run_status(state, motion.run)),
                                    ),
                            )
                        }),
                )
                .child(
                    div()
                        .w_full()
                        .max_w(px(CONVERSATION_WIDTH))
                        .flex_none()
                        .pb_2()
                        .when_some(self.pending_approvals_panel(cx), |footer, approvals| {
                            footer.child(approvals)
                        })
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
                        .child(self.composer(layout.stacked, window, cx)),
                )
            })
    }
}
