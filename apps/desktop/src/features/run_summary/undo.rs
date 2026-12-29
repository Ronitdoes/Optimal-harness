use super::*;

#[cfg(test)]
pub(crate) fn undo_file_action(status: RunFileStatus) -> (&'static str, u32) {
    match status {
        RunFileStatus::Created => ("Delete", DIFF_DEL),
        RunFileStatus::Modified => ("Restore", LINK_TEXT),
        RunFileStatus::Deleted => ("Restore", DIFF_ADD),
        RunFileStatus::Renamed => ("Restore", GOLD),
    }
}

#[cfg(test)]
pub(crate) fn undo_confirm_summary(summary: &RunEditSummary) -> String {
    let mut created = 0usize;
    let mut modified = 0usize;
    let mut deleted = 0usize;
    let mut renamed = 0usize;
    for file in &summary.files {
        match file.status {
            RunFileStatus::Created => created += 1,
            RunFileStatus::Modified => modified += 1,
            RunFileStatus::Deleted => deleted += 1,
            RunFileStatus::Renamed => renamed += 1,
        }
    }
    let mut parts = Vec::new();
    if modified > 0 {
        parts.push(format!(
            "restore {modified} modified {}",
            if modified == 1 { "file" } else { "files" }
        ));
    }
    if deleted > 0 {
        parts.push(format!(
            "restore {deleted} deleted {}",
            if deleted == 1 { "file" } else { "files" }
        ));
    }
    if renamed > 0 {
        parts.push(format!(
            "revert {renamed} renamed {}",
            if renamed == 1 { "file" } else { "files" }
        ));
    }
    if created > 0 {
        parts.push(format!(
            "delete {created} created {}",
            if created == 1 { "file" } else { "files" }
        ));
    }
    if parts.is_empty() {
        "Reverting will undo all changes made in this turn:".to_owned()
    } else {
        format!("This will {}:", parts.join(", "))
    }
}

pub(crate) fn revert_preview_needs_dialog(preview: &RevertPreview) -> bool {
    !preview.files.is_empty() || !preview.conflicts.is_empty()
}

fn render_undo_file_list(id: &'static str, files: &[UndoFileAction]) -> Stateful<Div> {
    div()
        .id(id)
        .w_full()
        .max_h(px(220.))
        .overflow_y_scroll()
        .rounded(px(8.))
        .bg(rgba(PANEL))
        .border_1()
        .border_color(rgba(LINE))
        .p(px(6.))
        .flex()
        .flex_col()
        .gap(px(2.))
        .children(files.iter().enumerate().map(|(ix, file)| {
            let (verb, verb_color) = match file.action.as_str() {
                "delete" => ("Delete", DIFF_DEL),
                "rename_back" => ("Rename back", GOLD),
                _ => ("Restore", LINK_TEXT),
            };
            let display_path = if let Some(old_path) = &file.old_path {
                format!("{old_path} -> {}", file.path)
            } else {
                file.path.clone()
            };
            let (dir, name) = split_dir_and_name(&display_path);
            let dir_text = dir.to_owned();
            let name_text = name.to_owned();
            div()
                .id(("undo-confirm-file", ix))
                .w_full()
                .px(px(8.))
                .py(px(5.))
                .rounded(px(6.))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .flex_none()
                                .px(px(6.))
                                .py(px(2.))
                                .rounded(px(5.))
                                .bg(rgba(CARD))
                                .border_1()
                                .border_color(rgba(LINE))
                                .text_size(px(11.))
                                .line_height(px(14.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(verb_color))
                                .child(verb),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_size(px(12.5))
                                .line_height(px(18.))
                                .when(!dir_text.is_empty(), |row| {
                                    row.child(div().text_color(rgb(MUTED)).child(dir_text))
                                })
                                .child(
                                    div()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(TEXT))
                                        .truncate()
                                        .child(name_text),
                                ),
                        ),
                )
                .child(diff_counts(file.added, file.removed))
        }))
}

fn render_undo_conflict_box(conflicts: &[UndoConflict]) -> Option<Div> {
    (!conflicts.is_empty()).then(|| {
        div()
            .w_full()
            .rounded(px(8.))
            .bg(rgba(WARNING_SURFACE))
            .border_1()
            .border_color(rgba(WARNING_BORDER))
            .p(px(10.))
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(
                div()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(DANGER))
                    .child("External modification conflict detected"),
            )
            .children(conflicts.iter().map(|conflict| {
                div()
                    .text_size(px(12.))
                    .text_color(rgb(TEXT))
                    .child(format!("{}: {}", conflict.path, conflict.reason))
            }))
    })
}

impl Desktop {
    fn mutation_busy(&self) -> bool {
        self.undoing_run.is_some()
            || self.reverting_message.is_some()
            || self.transcript.activity.active
            || self.submitting
    }

    fn revert_busy(&self) -> bool {
        self.undoing_run.is_some() || self.reverting_message.is_some() || self.submitting
    }

    pub(crate) fn request_undo_preview(&mut self, run_id: i64, cx: &mut Context<Self>) {
        if self.mutation_busy() {
            return;
        }
        let Some(key) = self.selected.clone() else {
            return;
        };
        self.notice = None;
        self.send(
            Request::UndoPreview {
                key: key.clone(),
                run_id,
            },
            Reply::UndoPreview(key, run_id),
        );
        cx.notify();
    }

    pub(crate) fn open_undo_preview_dialog(
        &mut self,
        key: &SessionKey,
        run_id: i64,
        result: Result<Frame, ReplyError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected.as_ref() != Some(key) {
            return;
        }
        let preview = match result {
            Ok(Frame::UndoPreview { preview }) if preview.target_run_id == run_id => preview,
            Ok(_) => {
                self.notice = Some("Unexpected response while planning undo.".into());
                return;
            }
            Err(error) => {
                self.notice = Some(error.message);
                return;
            }
        };
        self.show_undo_dialog(preview, window, cx);
    }

    fn show_undo_dialog(&self, preview: UndoPreview, window: &mut Window, cx: &mut Context<Self>) {
        if self.mutation_busy() {
            return;
        }
        let turn_count = preview.turns.len();
        let subsequent = turn_count.saturating_sub(1);
        let file_count = preview.files.len();
        let has_conflicts = !preview.conflicts.is_empty();
        let title = if turn_count > 1 {
            format!("Revert {turn_count} turns ({file_count} files)?")
        } else if file_count == 1 {
            "Revert 1 edited file?".to_owned()
        } else {
            format!("Revert {file_count} edited files?")
        };
        let description = if subsequent > 0 {
            format!(
                "Reverting this checkpoint will also undo {subsequent} subsequent {} across {file_count} {}:",
                if subsequent == 1 { "turn" } else { "turns" },
                if file_count == 1 { "file" } else { "files" },
            )
        } else {
            format!(
                "This will revert changes to {file_count} {}:",
                if file_count == 1 { "file" } else { "files" },
            )
        };
        let action_label = if turn_count > 1 {
            format!("Revert {turn_count} turns")
        } else if file_count == 1 {
            "Revert file".to_owned()
        } else {
            "Revert files".to_owned()
        };
        let run_id = preview.target_run_id;
        let view = cx.weak_entity();
        window.defer(cx, move |window, app| {
            window.open_dialog(app, move |dialog, _, _| {
                let preview = preview.clone();
                let view = view.clone();
                let list = render_undo_file_list("undo-confirm-file-list", &preview.files);
                let conflict_box = render_undo_conflict_box(&preview.conflicts);

                dialog
                    .title(title.clone())
                    .centered()
                    .width(px(480.))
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
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(10.))
                            .child(muted(description.clone()))
                            .when_some(conflict_box, |body, box_el| body.child(box_el))
                            .child(list),
                    )
                    .footer(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(button("cancel-undo-run", "Cancel").small().on_click(
                                |_, window, app| {
                                    window.close_dialog(app);
                                },
                            ))
                            .when(!has_conflicts, |footer| {
                                footer.child(
                                    button("confirm-undo-run", action_label.clone())
                                        .danger()
                                        .small()
                                        .on_click(move |_, window, app| {
                                            let _ = view.update(app, |this, cx| {
                                                this.request_undo_run(run_id, cx);
                                            });
                                            window.close_dialog(app);
                                        }),
                                )
                            }),
                    )
            });
        });
    }

    pub(crate) fn request_undo_run(&mut self, run_id: i64, cx: &mut Context<Self>) {
        if self.mutation_busy() {
            return;
        }
        let Some(key) = self.selected.clone() else {
            return;
        };
        self.undoing_run = Some(run_id);
        self.notice = None;
        self.send(
            Request::UndoRun {
                key: key.clone(),
                run_id,
            },
            Reply::UndoRun(key, run_id),
        );
        cx.notify();
    }

    pub(crate) fn request_revert_preview(&mut self, event_id: i64, cx: &mut Context<Self>) {
        if event_id <= 0 || self.revert_busy() {
            return;
        }
        let Some(key) = self.selected.clone() else {
            return;
        };
        self.notice = self
            .transcript
            .activity
            .active
            .then(|| "Stopping the active run before reverting…".into());
        self.send(
            Request::RevertPreview {
                key: key.clone(),
                event_id,
            },
            Reply::RevertPreview(key, event_id),
        );
        cx.notify();
    }

    pub(crate) fn handle_revert_preview_reply(
        &mut self,
        key: &SessionKey,
        event_id: i64,
        result: Result<Frame, ReplyError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected.as_ref() != Some(key) {
            return;
        }
        let preview = match result {
            Ok(Frame::RevertPreview { preview }) if preview.target_event_id == event_id => {
                if self.notice.as_deref() == Some("Stopping the active run before reverting…") {
                    self.notice = None;
                }
                preview
            }
            Ok(_) => {
                self.notice = Some("Unexpected response while planning revert.".into());
                return;
            }
            Err(error) => {
                self.notice = Some(error.message);
                return;
            }
        };
        if !revert_preview_needs_dialog(&preview) {
            self.request_revert_message(event_id, false, cx);
            return;
        }
        self.show_revert_dialog(preview, window, cx);
    }

    fn show_revert_dialog(
        &self,
        preview: RevertPreview,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.revert_busy() {
            return;
        }
        let turn_count = preview.turns.len();
        let file_count = preview.files.len();
        let has_conflicts = !preview.conflicts.is_empty();
        let title = if turn_count > 1 {
            format!("Revert message & {turn_count} turns?")
        } else {
            "Revert to this message?".to_owned()
        };
        let description = if file_count == 1 {
            "This message or a later turn edited 1 file. Choose whether to rewind only the conversation or also undo the file changes:".to_owned()
        } else if file_count > 1 {
            format!(
                "This message or later turns edited {file_count} files. Choose whether to rewind only the conversation or also undo the file changes:"
            )
        } else {
            "Conflicts were detected while checking workspace changes. You can still rewind the conversation only:".to_owned()
        };
        let event_id = preview.target_event_id;
        let view = cx.weak_entity();
        window.defer(cx, move |window, app| {
            window.open_dialog(app, move |dialog, _, _| {
                let preview = preview.clone();
                let view_convo = view.clone();
                let view_files = view.clone();
                let conflict_box = render_undo_conflict_box(&preview.conflicts);
                let file_list = (!preview.files.is_empty())
                    .then(|| render_undo_file_list("revert-confirm-file-list", &preview.files));

                dialog
                    .title(title.clone())
                    .centered()
                    .width(px(520.))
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
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(10.))
                            .child(muted(description.clone()))
                            .when_some(conflict_box, |body, box_el| body.child(box_el))
                            .when_some(file_list, |body, list| body.child(list)),
                    )
                    .footer(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(button("cancel-revert-message", "Cancel").small().on_click(
                                |_, window, app| {
                                    window.close_dialog(app);
                                },
                            ))
                            .child(
                                button("confirm-revert-conversation", "Revert conversation only")
                                    .small()
                                    .on_click(move |_, window, app| {
                                        let _ = view_convo.update(app, |this, cx| {
                                            this.request_revert_message(event_id, false, cx);
                                        });
                                        window.close_dialog(app);
                                    }),
                            )
                            .when(!has_conflicts, |footer| {
                                footer.child(
                                    button("confirm-revert-and-undo", "Revert & undo files")
                                        .danger()
                                        .small()
                                        .on_click(move |_, window, app| {
                                            let _ = view_files.update(app, |this, cx| {
                                                this.request_revert_message(event_id, true, cx);
                                            });
                                            window.close_dialog(app);
                                        }),
                                )
                            }),
                    )
            });
        });
    }

    pub(crate) fn request_revert_message(
        &mut self,
        event_id: i64,
        undo_files: bool,
        cx: &mut Context<Self>,
    ) {
        if event_id <= 0 || self.revert_busy() {
            return;
        }
        let Some(key) = self.selected.clone() else {
            return;
        };
        self.reverting_message = Some(event_id);
        self.notice = None;
        self.send(
            Request::RevertMessage {
                key: key.clone(),
                event_id,
                undo_files,
            },
            Reply::RevertMessage(key, event_id),
        );
        cx.notify();
    }

    pub(crate) fn apply_message_reverted_reply(
        &mut self,
        key: &SessionKey,
        event_id: i64,
        result: Result<Frame, ReplyError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.reverting_message == Some(event_id) {
            self.reverting_message = None;
        }
        if self.selected.as_ref() != Some(key) {
            return;
        }
        match result {
            Ok(Frame::MessageReverted {
                key: reverted_key,
                event_id: reverted_id,
                prompt_text,
                ..
            }) if &reverted_key == key && reverted_id == event_id => {
                self.clear_suggestion(window, cx);
                self.transcript_wheel.cancel();
                self.transcript_wheel = Default::default();
                self.history.deactivate();
                self.transcript = Default::default();
                self.history = Default::default();
                self.conversation_rows.clear();
                self.list = Self::conversation_list();
                self.transcript_dirty_from = None;
                self.expanded_thinking.clear();
                self.expanded_prompts.clear();
                self.expanded_turns.clear();
                self.expanded_commands.clear();
                self.expanded_run_summaries.clear();
                self.transcript_motion.clear();
                self.copied_prompt = None;
                self.detail = None;
                self.detail_item = None;
                self.detail_requested = None;
                self.detail_loading = false;
                self.inline_diffs = Default::default();
                self.live_tool_shimmers.clear();
                self.artifact = None;
                self.artifact_loading = false;
                self.diff_preview = None;
                self.plan_preview = None;
                self.context_preview = None;
                self.revising_plan = None;
                self.resolving_plan = None;
                self.plan_contents.clear();
                self.question_drafts.clear();
                self.pending_prompt = None;
                self.local_prompts.clear();
                self.submitting = false;
                self.suggestion_dismissed_run = None;
                self.notice = None;
                self.connect_session(window, cx);
                self.set_draft(prompt_text, window, cx);
                self.focus_prompt(window, cx);
                cx.notify();
            }
            Ok(_) => self.notice = Some("Unexpected response when reverting message.".into()),
            Err(error) => self.notice = Some(error.message),
        }
    }

    pub(crate) fn apply_undo_run_reply(
        &mut self,
        key: &SessionKey,
        run_id: i64,
        result: Result<Frame, ReplyError>,
    ) {
        if self.undoing_run == Some(run_id) {
            self.undoing_run = None;
        }
        if self.selected.as_ref() != Some(key) {
            return;
        }
        match result {
            Ok(Frame::RunUndone {
                run_id: undone_id,
                reverted_run_ids,
            }) if undone_id == run_id => {
                let ids: Vec<i64> = if reverted_run_ids.is_empty() {
                    vec![undone_id]
                } else {
                    reverted_run_ids
                };
                for id in &ids {
                    if let Some(summary) = self.transcript.run_summaries.get_mut(id) {
                        summary.undone = true;
                    }
                    if let Some(summary) = &mut self.transcript.latest_run_summary
                        && summary.run_id == *id
                    {
                        summary.undone = true;
                    }
                    if self
                        .diff_preview
                        .as_ref()
                        .is_some_and(|preview| preview.run_id == *id)
                    {
                        self.close_run_diff_preview();
                    }
                }
                if self.right_pane == crate::app::RightPane::Files {
                    self.load_workspace_root();
                }
            }
            Ok(_) => self.notice = Some("Unexpected response when undoing changes.".into()),
            Err(error) => self.notice = Some(error.message),
        }
    }
}
