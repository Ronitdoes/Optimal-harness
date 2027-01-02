use super::*;
impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.transcript.activity.active && !cx.has_global::<ActiveControl>() {
            self.stop_keys = Default::default();
        }
        self.sync_browser(window, cx);
        self.flush_transcript_list();
        self.sync_question_drafts(window, cx);
        self.smoke_rendered_rows.get_mut().clear();
        self.record_smoke_render();
        let layout = self.layout_for(window, cx);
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
        let reduced = cx.reduce_motion() || crate::app::motion::reduced_motion();
        let run_notice_preview = self
            .transcript
            .activity
            .status
            .as_deref()
            .map(|message| match message {
                "Response ended early. Continue from saved results." => {
                    "Response ended early. Send a follow-up to use the saved results."
                }
                other => other,
            })
            .or_else(|| {
                if self.transcript.activity.active {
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
            })
            .map(str::to_owned);
        let motion = self.motion.frame(
            layout,
            previous,
            Entrances {
                preview: layout.preview,
                empty: layout.show_conversation() && empty,
                running: !empty && self.visible_run_state().is_some(),
                notice: run_notice_preview,
                question: self.has_pending_questions(),
                approval: self.has_composer_approval(),
                approval_expanded: self.is_active_approval_expanded(),
            },
            cx.has_active_drag(),
            reduced,
        );
        let preview_text_id = self
            .transcript
            .preview
            .as_ref()
            .filter(|preview| !preview.text.is_empty())
            .map(|preview| preview.id);
        let preview_reasoning_id = self
            .transcript
            .preview
            .as_ref()
            .filter(|preview| !preview.reasoning.trim().is_empty())
            .map(|preview| preview.id);
        let live_command_ids = self
            .transcript
            .activity
            .active_tools
            .iter()
            .filter(|tool| is_command_tool(&tool.name))
            .map(|tool| tool.id.clone());
        self.transcript_motion.sync_live(
            preview_text_id,
            preview_reasoning_id,
            live_command_ids,
            reduced,
        );
        let transcript_tick = self.transcript_motion.tick(reduced);
        self.remeasure_active_motion(&transcript_tick);
        let subagent_animating = if let Some(view) = &mut self.subagent_view {
            let sub_preview_id = view
                .transcript
                .preview
                .as_ref()
                .filter(|preview| !preview.text.is_empty())
                .map(|preview| preview.id);
            view.motion
                .sync_live(sub_preview_id, None, std::iter::empty(), reduced);
            let sub_tick = view.motion.tick(reduced);
            view.remeasure_active_motion(&sub_tick);
            sub_tick.animating
        } else {
            false
        };
        if motion.animating || transcript_tick.animating || subagent_animating {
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
        let browser_editor = self.browser_preview(cx);
        let is_browser = browser_editor.is_some();
        let editor = browser_editor
            .or_else(|| self.run_diff_preview(cx))
            .or_else(|| self.plan_preview(cx))
            .or_else(|| self.context_preview(cx))
            .or_else(|| self.file_preview(cx))
            .map(|editor| {
                let editor =
                    reveal(editor, motion.preview, 16., 0., 0.68).track_focus(&self.focus.preview);
                if is_browser
                    && !layout.show_conversation()
                    && let Some(approvals) =
                        self.pending_approvals_panel(motion.approval_details, cx)
                {
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .overflow_hidden()
                        .child(div().flex_1().min_h_0().w_full().flex().child(editor))
                        .child(div().flex_none().w_full().px_2().child(approvals))
                } else {
                    editor
                }
            });
        let show_sessions = motion.sessions_width > 0.01;
        let show_automations = self.automations.open;
        let show_conversation = !show_automations && layout.show_conversation();
        let show_editor = !show_automations && editor.is_some();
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
            .with_typography_family(FontFamily::Ui)
            .text_size(px(UI_FONT_SIZE))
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
                        show_sessions
                            && (show_automations || show_conversation || show_editor || show_right),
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
                                    .when(show_automations, |shell| {
                                        let center_width =
                                            (f32::from(window.viewport_size().width)
                                                - layout.sessions_width
                                                - layout.right_width)
                                                .max(0.);
                                        shell.child(self.automations_page(center_width, window, cx))
                                    })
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
                                    .when(!show_automations, |shell| shell.children(editor)),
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
                    .when(
                        show_right && (show_automations || show_conversation || show_editor),
                        |body| {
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
                        },
                    )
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
    pub(crate) fn layout_for(&self, window: &Window, cx: &gpui_kit::App) -> Layout {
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
            self.browser_open(cx)
                || self.files.is_preview_open()
                || self.diff_preview.is_some()
                || self.plan_preview.is_some()
                || self.context_preview.is_some(),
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
        if lost_focus && !self.automations.open {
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
                    #[cfg(unix)]
                    if let Some(id) = self.smoke_approval() {
                        race.pending[*index] = Some(id);
                    }
                    #[cfg(windows)]
                    if let Some(id) = self.transcript.pending.keys().next() {
                        race.pending[*index] = Some(*id);
                    }
                    #[cfg(unix)]
                    if !self.smoke_edit_committed() {
                        return;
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
        let viewing_subagent = self.subagent_view.is_some();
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
            .when(viewing_subagent, |pane| {
                pane.when_some(
                    self.subagent_view
                        .as_ref()
                        .and_then(|view| view.notice.clone()),
                    |pane, message| {
                        pane.child(
                            div()
                                .w_full()
                                .max_w(px(CONVERSATION_WIDTH))
                                .mt_3()
                                .mb_2()
                                .flex_none()
                                .p_2()
                                .rounded(px(8.))
                                .border_1()
                                .border_color(rgba(0xe7a39a59))
                                .bg(rgba(CARD))
                                .child(muted(message).min_w_0().text_color(rgb(DANGER))),
                        )
                    },
                )
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        .child(self.subagent_transcript_list(cx)),
                )
                .when_some(
                    self.pending_approvals_panel(motion.approval_details, cx),
                    |pane, approvals| {
                        pane.child(
                            div()
                                .w_full()
                                .max_w(px(CONVERSATION_WIDTH))
                                .flex_none()
                                .child(approvals),
                        )
                    },
                )
                .child(
                    div()
                        .w_full()
                        .max_w(px(CONVERSATION_WIDTH))
                        .flex_none()
                        .pb_2()
                        .child(self.subagent_footer(cx)),
                )
            })
            .when(!viewing_subagent, |pane| {
                pane.when_some(
                    self.notice
                        .as_deref()
                        .or(self.feed_notice.as_deref())
                        .or_else(|| run_notice.filter(|_| empty))
                        .map(str::to_owned),
                    |pane, message| {
                        let tone = notice_tone(&message);
                        let label = format_notice_label(message);
                        let refresh = (self.service_ready == Some(false)).then(|| {
                            button("refresh-sessions", "Refresh")
                                .xsmall()
                                .on_click(cx.listener(|this, _, _, _| {
                                    this.send(Request::List, Reply::List)
                                }))
                                .into_any_element()
                        });
                        pane.child(
                            div()
                                .w_full()
                                .max_w(px(CONVERSATION_WIDTH))
                                .mt_3()
                                .mb_2()
                                .flex_none()
                                .flex()
                                .items_center()
                                .child(notice_pill(label, tone, 1., refresh)),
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
                                    div().flex().justify_end().child(
                                        skeleton_bar(240., 36.).rounded(px(14.)).secondary(),
                                    ),
                                )
                                .child(skeleton_stack(&[540., 620., 460., 310.], 14., 10.))
                                .child(
                                    div().flex().justify_end().child(
                                        skeleton_bar(180., 34.).rounded(px(14.)).secondary(),
                                    ),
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
                                    div().pb_1().typography(TypographyRole::DisplayTitle).child(
                                        if self.selected.is_some() {
                                            "Start a conversation"
                                        } else {
                                            "What are you working on?"
                                        },
                                    ),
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
                    let scrolled_up = self.history_has_newer()
                        || crate::components::scroll::show_jump_button(&self.list);
                    let status_pill = self
                        .visible_run_state()
                        .map(|state| self.run_status(state, motion.run));
                    let subagents_pill = self.subagent_panel(cx);
                    let notice_badge = run_notice.map(|raw| {
                        let tone = notice_tone(raw);
                        let label = format_notice_label(raw.to_owned());
                        notice_pill(label, tone, motion.notice, None)
                    });
                    let has_pill_bar =
                        status_pill.is_some() || subagents_pill.is_some() || notice_badge.is_some();
                    let dock_bottom = px(self
                        .motion
                        .composer_height(&crate::app::motion::MotionKey::ComposerDock)
                        .unwrap_or(if has_pill_bar { 184. } else { 140. })
                        + 12.);
                    let dock_heights = self.motion.question_heights();
                    let dock_view = cx.weak_entity();
                    let dock_observer = canvas(
                        move |bounds, window, app| {
                            if crate::app::motion::record_measured_height_changed(
                                &dock_heights,
                                &crate::app::motion::MotionKey::ComposerDock,
                                f32::from(bounds.size.height),
                            ) {
                                let view = dock_view.clone();
                                window.defer(app, move |_, app| {
                                    let _ = view.update(app, |_, cx| cx.notify());
                                });
                            }
                        },
                        |_, (), _, _| {},
                    )
                    .absolute()
                    .inset_0();
                    pane.child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .child(self.transcript_list(motion, dock_bottom, cx))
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
                            .child(
                                div()
                                    .absolute()
                                    .bottom_0()
                                    .left_0()
                                    .right_0()
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .when(scrolled_up, |stack| {
                                        stack.child(
                                            div()
                                                .w_full()
                                                .pb(px(12.))
                                                .flex()
                                                .justify_center()
                                                .child(
                                                    div()
                                                        .rounded(px(19.))
                                                        .bg(rgb(CARD >> 8))
                                                        .occlude()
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
                                                            .on_click(cx.listener(
                                                                |this, _, _, cx| {
                                                                    this.scroll_to_bottom(cx);
                                                                },
                                                            )),
                                                        ),
                                                ),
                                        )
                                    })
                                    .child(
                                        div()
                                            .relative()
                                            .w_full()
                                            .max_w(px(CONVERSATION_WIDTH))
                                            .flex()
                                            .flex_col()
                                            .child(dock_observer)
                                            .when(has_pill_bar, |dock| {
                                                dock.child(
                                                    div()
                                                        .w_full()
                                                        .flex_none()
                                                        .pt_2()
                                                        .pb_2()
                                                        .flex()
                                                        .flex_wrap()
                                                        .items_center()
                                                        .gap_2()
                                                        .when_some(status_pill, |bar, pill| {
                                                            bar.child(pill.occlude())
                                                        })
                                                        .when_some(notice_badge, |bar, pill| {
                                                            bar.child(pill.occlude())
                                                        })
                                                        .when_some(subagents_pill, |bar, pill| {
                                                            bar.child(pill.occlude())
                                                        }),
                                                )
                                            })
                                            .child(
                                                div()
                                                    .w_full()
                                                    .flex_none()
                                                    .pb_2()
                                                    .flex()
                                                    .flex_col()
                                                    .gap(px(6.))
                                                    .when_some(
                                                        self.queued_messages_panel(cx),
                                                        |dock, panel| dock.child(panel.occlude()),
                                                    )
                                                    .child(
                                                        self.composer_or_question(
                                                            layout.stacked,
                                                            motion.question,
                                                            motion.approval,
                                                            motion.approval_details,
                                                            window,
                                                            cx,
                                                        )
                                                        .occlude(),
                                                    ),
                                            ),
                                    ),
                            ),
                    )
                })
            })
    }
}
