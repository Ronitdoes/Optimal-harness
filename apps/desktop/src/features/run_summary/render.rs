use super::*;

impl Desktop {
    pub(crate) fn toggle_run_diff_preview(
        &mut self,
        summary: RunEditSummary,
        focused_path: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if focused_path.is_none()
            && self
                .diff_preview
                .as_ref()
                .is_some_and(|preview| preview.run_id == summary.run_id)
        {
            self.close_run_diff_preview();
            cx.notify();
            return;
        }
        self.open_run_diff_preview(summary, focused_path, cx);
    }

    pub(crate) fn open_run_diff_preview(
        &mut self,
        summary: RunEditSummary,
        focused_path: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if !self.files.is_preview_open()
            && self.diff_preview.is_none()
            && self.plan_preview.is_none()
            && self.context_preview.is_none()
        {
            self.motion.open_preview();
        }
        self.files.close_preview();
        self.close_plan_preview();
        self.close_context_view();
        let cached = self
            .diff_preview
            .as_ref()
            .filter(|preview| {
                preview.run_id == summary.run_id && preview.digest == summary.diff_artifact
            })
            .and_then(|preview| match &preview.patch {
                Load::Ready(text) => Some(text.clone()),
                _ => None,
            });
        let needs_load = cached.is_none();
        let digest = summary.diff_artifact.clone();
        let run_id = summary.run_id;
        self.diff_preview = Some(DiffPreview::new(summary, focused_path, cached));
        if needs_load && let Some(key) = self.selected.clone() {
            self.send(
                Request::Artifact {
                    digest: digest.clone(),
                },
                Reply::RunDiffArtifact(key, run_id, digest),
            );
        }
        cx.notify();
    }

    pub(crate) fn close_run_diff_preview(&mut self) {
        if let Some(preview) = self.diff_preview.take() {
            preview.scroll.wheel.cancel();
            preview.nav_scroll.wheel.cancel();
        }
    }

    pub(crate) fn apply_run_diff_artifact(
        &mut self,
        key: &SessionKey,
        run_id: i64,
        digest: &str,
        result: Result<Frame, ReplyError>,
    ) {
        if self.selected.as_ref() != Some(key) {
            return;
        }
        let Some(preview) = &mut self.diff_preview else {
            return;
        };
        if preview.run_id != run_id || preview.digest != digest {
            return;
        }
        preview.patch = match result {
            Ok(Frame::Artifact { text }) => Load::Ready(text),
            Ok(_) => Load::Failed("The service returned an unexpected patch response.".into()),
            Err(error) => Load::Failed(error.message),
        };
    }

    pub(crate) fn run_edit_summary_card(
        &self,
        summary: &RunEditSummary,
        entity: &Entity<Self>,
        compact: bool,
    ) -> Div {
        let run_id = summary.run_id;
        let total_files = summary.files.len();
        let expanded = self.expanded_run_summaries.contains(&run_id);
        let visible_count = if expanded {
            total_files
        } else {
            total_files.min(COLLAPSED_FILES)
        };
        let remaining = total_files.saturating_sub(COLLAPSED_FILES);
        let undoing = self.undoing_run == Some(run_id);
        let locked =
            undoing || summary.undone || self.submitting || self.transcript.activity.active;
        let viewing = self
            .diff_preview
            .as_ref()
            .is_some_and(|preview| preview.run_id == run_id);
        let summary_for_view = summary.clone();

        let rows: Vec<Stateful<Div>> = summary
            .files
            .iter()
            .take(visible_count)
            .enumerate()
            .map(|(index, file)| self.summary_file_row(index, file, summary, entity))
            .collect();

        let file_list = if expanded && visible_count > 6 {
            let scrollable = self.run_summary_scroll.vertical(
                div()
                    .id(SharedString::from(format!(
                        "run-summary-files-scroll-{run_id}"
                    )))
                    .max_h(px(238.))
                    .w_full()
                    .flex()
                    .flex_col()
                    .children(rows),
            );
            scroll::isolate(
                div().relative().w_full().child(scrollable).child(
                    Scrollbar::new(&self.run_summary_scroll.handle)
                        .id(SharedString::from(format!(
                            "run-summary-scrollbar-{run_id}"
                        )))
                        .mode(ScrollbarMode::Always),
                ),
            )
        } else {
            div()
                .w_full()
                .flex()
                .flex_col()
                .children(rows)
                .into_any_element()
        };

        let status_pill = if summary.undone {
            Some(("Undone", SUMMARY_BADGE, SUMMARY_BADGE_BORDER, MUTED))
        } else {
            match summary.status.as_deref() {
                Some("cancelled") => Some(("Cancelled", WARNING_SURFACE, WARNING_BORDER, GOLD)),
                Some("interrupted") => Some(("Interrupted", WARNING_SURFACE, WARNING_BORDER, GOLD)),
                Some("failed") => Some(("Failed", 0x361e22ff, 0x5c2c34ff, DIFF_DEL)),
                Some("limit_reached" | "truncated") => {
                    Some(("Partial", WARNING_SURFACE, WARNING_BORDER, GOLD))
                }
                _ => None,
            }
        };

        div()
            .w_full()
            .rounded(px(12.))
            .border_1()
            .border_color(rgba(LINE))
            .bg(rgba(SUMMARY_SURFACE))
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                div()
                    .w_full()
                    .px(px(14.))
                    .py(px(11.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(12.))
                            .min_w_0()
                            .child(
                                div()
                                    .size(px(34.))
                                    .flex_none()
                                    .rounded(px(9.))
                                    .bg(rgba(SUMMARY_BADGE))
                                    .border_1()
                                    .border_color(rgba(SUMMARY_BADGE_BORDER))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(icon(FILE_DIFF, 17.).text_color(rgb(TEXT))),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.))
                                    .min_w_0()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(8.))
                                            .min_w_0()
                                            .child(
                                                div()
                                                    .text_size(px(13.5))
                                                    .line_height(px(18.))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(TEXT))
                                                    .truncate()
                                                    .child(edited_title(total_files)),
                                            )
                                            .when_some(
                                                status_pill,
                                                |row, (text, bg, border, fg)| {
                                                    row.child(
                                                        div()
                                                            .px(px(7.))
                                                            .py(px(1.))
                                                            .rounded(px(99.))
                                                            .bg(rgba(bg))
                                                            .border_1()
                                                            .border_color(rgba(border))
                                                            .text_size(px(11.))
                                                            .line_height(px(14.))
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(rgb(fg))
                                                            .child(text),
                                                    )
                                                },
                                            ),
                                    )
                                    .child(diff_counts(summary.total_added, summary.total_removed)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(if compact { 6. } else { 8. }))
                            .flex_none()
                            .child({
                                let handle = entity.clone();
                                div()
                                    .id(SharedString::from(format!("run-summary-undo-{run_id}")))
                                    .h(px(30.))
                                    .px(px(10.))
                                    .rounded(px(8.))
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .text_size(px(13.))
                                    .line_height(px(18.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(TEXT))
                                    .when(locked, |btn| btn.opacity(0.45))
                                    .when(!locked, |btn| {
                                        btn.cursor_pointer()
                                            .hover(|style| style.bg(rgba(HOVER)))
                                            .active(|style| style.bg(rgba(PRESSED)))
                                            .on_click(move |_, _, app| {
                                                handle.update(app, |this, cx| {
                                                    this.request_undo_preview(run_id, cx);
                                                });
                                            })
                                    })
                                    .child(if undoing {
                                        "Undoing…"
                                    } else if summary.undone {
                                        "Undone"
                                    } else {
                                        "Undo"
                                    })
                                    .child(icon(UNDO, 14.).text_color(rgb(TEXT)))
                            })
                            .child({
                                let handle = entity.clone();
                                div()
                                    .id(SharedString::from(format!(
                                        "run-summary-view-changes-{run_id}"
                                    )))
                                    .h(px(30.))
                                    .px(px(12.))
                                    .rounded(px(10.))
                                    .bg(rgba(SUMMARY_BADGE))
                                    .border_1()
                                    .border_color(rgba(if viewing {
                                        FOCUS
                                    } else {
                                        SUMMARY_BADGE_BORDER
                                    }))
                                    .flex()
                                    .items_center()
                                    .text_size(px(13.))
                                    .line_height(px(18.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(TEXT))
                                    .cursor_pointer()
                                    .hover(|style| style.bg(rgba(HOVER)))
                                    .active(|style| style.bg(rgba(PRESSED)))
                                    .on_click(move |_, _, app| {
                                        let summary = summary_for_view.clone();
                                        handle.update(app, |this, cx| {
                                            this.toggle_run_diff_preview(summary, None, cx);
                                        });
                                    })
                                    .child("View changes")
                            }),
                    ),
            )
            .child(div().h(px(1.)).w_full().bg(rgba(LINE)))
            .child(file_list)
            .when(remaining > 0, |card| {
                let handle = entity.clone();
                let more_progress = self.transcript_motion.progress(
                    &crate::app::motion::MotionKey::RunSummaryMore(run_id),
                    expanded,
                );
                card.child(div().h(px(1.)).w_full().bg(rgba(LINE))).child(
                    div()
                        .id(SharedString::from(format!(
                            "run-summary-toggle-more-{run_id}"
                        )))
                        .h(px(36.))
                        .w_full()
                        .px(px(14.))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .cursor_pointer()
                        .hover(|style| style.bg(rgba(NAV_HOVER)))
                        .text_size(px(13.))
                        .line_height(px(18.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(TEXT))
                        .on_click(move |_, _, app| {
                            handle.update(app, |this, cx| {
                                let opening = !this.expanded_run_summaries.remove(&run_id);
                                if opening {
                                    this.expanded_run_summaries.insert(run_id);
                                }
                                let reduced =
                                    cx.reduce_motion() || crate::app::motion::reduced_motion();
                                this.transcript_motion.toggle(
                                    crate::app::motion::MotionKey::RunSummaryMore(run_id),
                                    opening,
                                    None,
                                    false,
                                    reduced,
                                );
                                cx.notify();
                            });
                        })
                        .child(if expanded {
                            "Show fewer files".to_owned()
                        } else {
                            format!(
                                "Show {remaining} more {}",
                                if remaining == 1 { "file" } else { "files" }
                            )
                        })
                        .child(crate::app::motion::rotating_chevron(
                            14.,
                            more_progress,
                            MUTED,
                        )),
                )
            })
    }

    fn summary_file_row(
        &self,
        index: usize,
        file: &RunEditFile,
        summary: &RunEditSummary,
        entity: &Entity<Self>,
    ) -> Stateful<Div> {
        let summary_clone = summary.clone();
        let file_path = file.path.clone();
        let handle = entity.clone();
        let run_id = summary.run_id;
        let (_, short_badge, badge_bg, badge_border, badge_fg) = file_status_badge(file.status);
        let display = if let Some(old_path) = &file.old_path {
            format!("{old_path} -> {}", file.path)
        } else {
            file.path.clone()
        };
        div()
            .id(SharedString::from(format!(
                "run-summary-file-{run_id}-{index}"
            )))
            .h(px(34.))
            .flex_none()
            .w_full()
            .px(px(14.))
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .cursor_pointer()
            .hover(|style| style.bg(rgba(NAV_HOVER)))
            .on_click(move |_, _, app| {
                let summary = summary_clone.clone();
                let path = file_path.clone();
                handle.update(app, |this, cx| {
                    this.open_run_diff_preview(summary, Some(path), cx);
                });
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .min_w_0()
                    .flex_1()
                    .child(
                        div()
                            .w(px(18.))
                            .h(px(18.))
                            .flex_none()
                            .rounded(px(4.))
                            .bg(rgba(badge_bg))
                            .border_1()
                            .border_color(rgba(badge_border))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(badge_fg))
                            .child(short_badge),
                    )
                    .child(path_label(&display, 13.)),
            )
            .child(diff_counts(file.added, file.removed))
    }

    pub(crate) fn run_diff_preview(&self, cx: &mut Context<Self>) -> Option<Div> {
        let preview = self.diff_preview.as_ref()?;
        let summary = &preview.summary;
        let run_id = preview.run_id;
        let mode = preview.mode;
        let undoing = self.undoing_run == Some(run_id);
        let locked =
            undoing || summary.undone || self.submitting || self.transcript.activity.active;

        let body = match &preview.patch {
            Load::Pending(_) => {
                div()
                    .p_4()
                    .child(skeleton_stack(&[280., 220., 340., 190., 260.], 12., 10.))
            }
            Load::Failed(message) => div()
                .p_4()
                .child(muted(message.clone()).text_color(rgb(DANGER))),
            Load::Ready(patch) => {
                let mut by_path: HashMap<String, &str> = HashMap::new();
                for section in diff::file_patches(patch) {
                    if let Some(file_summary) =
                        diff::summarize(&serde_json::json!({ "result": { "staged": section } }), 1)
                            .files
                            .into_iter()
                            .next()
                    {
                        by_path.insert(file_summary.path, section);
                    }
                }
                let multi_file = summary.files.len() > 1;
                let active_path = preview
                    .focused_path
                    .as_deref()
                    .or_else(|| summary.files.first().map(|f| f.path.as_str()));
                div().p_4().flex().flex_col().gap_3().children(
                    summary
                        .files
                        .iter()
                        .enumerate()
                        .filter(|(_, file)| !multi_file || active_path == Some(file.path.as_str()))
                        .map(|(index, file)| {
                            let open = multi_file || preview.open_files.contains(&file.path);
                            let is_focused = preview.focused_path.as_deref() == Some(&file.path);
                            let path_for_toggle = file.path.clone();
                            let section = by_path.get(&file.path).copied();
                            let card_id = format!("split-diff-{run_id}-{index}");
                            let (status_label, _, badge_bg, badge_border, badge_fg) =
                                file_status_badge(file.status);
                            let display = if let Some(old_path) = &file.old_path {
                                format!("{old_path} -> {}", file.path)
                            } else {
                                file.path.clone()
                            };
                            div()
                                .w_full()
                                .min_w_0()
                                .overflow_hidden()
                                .rounded(px(8.))
                                .border_1()
                                .border_color(rgba(if is_focused { FOCUS } else { LINE }))
                                .bg(rgba(PANEL))
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .bg(rgba(CARD))
                                        .px_2()
                                        .py_1()
                                        .child(
                                            div()
                                                .id(SharedString::from(format!("{card_id}-toggle")))
                                                .flex_1()
                                                .min_w_0()
                                                .flex()
                                                .items_center()
                                                .gap_2()
                                                .when(!multi_file, |header| {
                                                    header.cursor_pointer().on_click(cx.listener(
                                                        move |this, _, _, cx| {
                                                            if let Some(preview) =
                                                                &mut this.diff_preview
                                                            {
                                                                if !preview
                                                                    .open_files
                                                                    .remove(&path_for_toggle)
                                                                {
                                                                    preview.open_files.insert(
                                                                        path_for_toggle.clone(),
                                                                    );
                                                                }
                                                                preview.focused_path =
                                                                    Some(path_for_toggle.clone());
                                                                cx.notify();
                                                            }
                                                        },
                                                    ))
                                                })
                                                .when(!multi_file, |header| {
                                                    header.child(
                                                        icon(if open { DOWN } else { RIGHT }, 12.)
                                                            .text_color(rgb(MUTED)),
                                                    )
                                                })
                                                .child(
                                                    div()
                                                        .flex_none()
                                                        .px(px(6.))
                                                        .py(px(1.))
                                                        .rounded(px(99.))
                                                        .bg(rgba(badge_bg))
                                                        .border_1()
                                                        .border_color(rgba(badge_border))
                                                        .text_size(px(10.5))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(rgb(badge_fg))
                                                        .child(status_label),
                                                )
                                                .child(path_label(&display, 13.)),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap_2()
                                                .flex_none()
                                                .child(diff_counts(file.added, file.removed))
                                                .when_some(section, |header, patch_text| {
                                                    let copy_text = patch_text.to_owned();
                                                    header.child(
                                                        icon_button(
                                                            SharedString::from(format!(
                                                                "{card_id}-copy"
                                                            )),
                                                            COPY,
                                                            "Copy file patch",
                                                        )
                                                        .small()
                                                        .on_click(move |_, _, app| {
                                                            app.write_to_clipboard(
                                                                ClipboardItem::new_string(
                                                                    copy_text.clone(),
                                                                ),
                                                            );
                                                        }),
                                                    )
                                                }),
                                        ),
                                )
                                .when(open, |card| {
                                    if let Some(patch_text) = section {
                                        if mode == DiffViewMode::SideBySide {
                                            card.child(diff_view::side_by_side_body(
                                                card_id.into(),
                                                file.path.clone().into(),
                                                patch_text.to_owned().into(),
                                                SPLIT_PATCH_MAX_ROWS,
                                            ))
                                        } else {
                                            card.child(diff_view::patch_body(
                                                card_id.into(),
                                                file.path.clone().into(),
                                                patch_text.to_owned().into(),
                                                SPLIT_PATCH_MAX_ROWS,
                                            ))
                                        }
                                    } else {
                                        card.child(
                                            muted("Diff preview unavailable for this file.")
                                                .px_3()
                                                .py_2(),
                                        )
                                    }
                                })
                        }),
                )
            }
        };

        let file_nav = (summary.files.len() > 1).then(|| {
            let nav_rows = div()
                .id("run-diff-nav-scroll")
                .w_full()
                .flex_1()
                .min_h_0()
                .p_2()
                .pr(px(12.))
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(muted("Changed files").flex_none().px_2().pb_1())
                .children(summary.files.iter().enumerate().map(|(ix, file)| {
                    let selected = preview.focused_path.as_deref() == Some(&file.path);
                    let target_path = file.path.clone();
                    let (_, short_badge, badge_bg, badge_border, badge_fg) =
                        file_status_badge(file.status);
                    let (_, filename) = split_dir_and_name(&file.path);
                    div()
                        .id(("run-diff-nav-file", ix))
                        .flex_none()
                        .w_full()
                        .px(px(8.))
                        .py(px(6.))
                        .rounded(px(6.))
                        .bg(rgba(if selected { NAV_SELECTED } else { 0x00000000 }))
                        .hover(|s| s.bg(rgba(NAV_HOVER)))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(preview) = &mut this.diff_preview {
                                preview.select_file(target_path.clone());
                                cx.notify();
                            }
                        }))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .min_w_0()
                                .flex_1()
                                .child(
                                    div()
                                        .w(px(16.))
                                        .h(px(16.))
                                        .flex_none()
                                        .rounded(px(4.))
                                        .bg(rgba(badge_bg))
                                        .border_1()
                                        .border_color(rgba(badge_border))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_size(px(10.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(badge_fg))
                                        .child(short_badge),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(rgb(TEXT))
                                        .truncate()
                                        .child(filename.to_owned()),
                                ),
                        )
                        .child(diff_counts(file.added, file.removed))
                }));
            div()
                .relative()
                .w(px(210.))
                .flex_none()
                .h_full()
                .min_h_0()
                .flex()
                .flex_col()
                .border_r_1()
                .border_color(rgba(LINE))
                .bg(rgba(PANEL))
                .child(preview.nav_scroll.vertical(nav_rows))
                .child(
                    Scrollbar::new(&preview.nav_scroll.handle)
                        .id("run-diff-nav-scrollbar")
                        .mode(ScrollbarMode::Always),
                )
        });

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
                        .px_3()
                        .border_b_1()
                        .border_color(rgba(LINE))
                        .child(
                            div()
                                .flex()
                                .min_w_0()
                                .items_center()
                                .gap_2()
                                .child(icon(FILE_DIFF, 15.).text_color(rgb(ACCENT)))
                                .child(
                                    title(edited_title(summary.files.len()))
                                        .min_w_0()
                                        .truncate(),
                                )
                                .child(diff_counts(summary.total_added, summary.total_removed)),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .flex_none()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .rounded(px(7.))
                                        .border_1()
                                        .border_color(rgba(LINE))
                                        .bg(rgba(PANEL))
                                        .p(px(2.))
                                        .child(
                                            div()
                                                .id("diff-mode-unified")
                                                .px(px(8.))
                                                .py(px(3.))
                                                .rounded(px(5.))
                                                .cursor_pointer()
                                                .text_size(px(12.))
                                                .font_weight(FontWeight::MEDIUM)
                                                .bg(rgba(if mode == DiffViewMode::Unified {
                                                    SELECTED
                                                } else {
                                                    0x00000000
                                                }))
                                                .text_color(rgb(if mode == DiffViewMode::Unified {
                                                    TEXT
                                                } else {
                                                    MUTED
                                                }))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    if let Some(preview) = &mut this.diff_preview {
                                                        preview.mode = DiffViewMode::Unified;
                                                        cx.notify();
                                                    }
                                                }))
                                                .child("Unified"),
                                        )
                                        .child(
                                            div()
                                                .id("diff-mode-sbs")
                                                .px(px(8.))
                                                .py(px(3.))
                                                .rounded(px(5.))
                                                .cursor_pointer()
                                                .text_size(px(12.))
                                                .font_weight(FontWeight::MEDIUM)
                                                .bg(rgba(if mode == DiffViewMode::SideBySide {
                                                    SELECTED
                                                } else {
                                                    0x00000000
                                                }))
                                                .text_color(rgb(
                                                    if mode == DiffViewMode::SideBySide {
                                                        TEXT
                                                    } else {
                                                        MUTED
                                                    },
                                                ))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    if let Some(preview) = &mut this.diff_preview {
                                                        preview.mode = DiffViewMode::SideBySide;
                                                        cx.notify();
                                                    }
                                                }))
                                                .child("Side by side"),
                                        ),
                                )
                                .when(!summary.undone, |bar| {
                                    bar.child(
                                        div()
                                            .id("split-diff-undo")
                                            .h(px(28.))
                                            .px(px(9.))
                                            .rounded(px(7.))
                                            .flex()
                                            .items_center()
                                            .gap(px(5.))
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(TEXT))
                                            .when(locked, |btn| btn.opacity(0.5))
                                            .when(!locked, |btn| {
                                                btn.cursor_pointer()
                                                    .hover(|s| s.bg(rgba(HOVER)))
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.request_undo_preview(run_id, cx);
                                                    }))
                                            })
                                            .child(if undoing { "Undoing…" } else { "Undo" })
                                            .child(icon(UNDO, 13.).text_color(rgb(TEXT))),
                                    )
                                })
                                .child(
                                    icon_button("close-run-diff", CLOSE, "Close changes preview")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.close_run_diff_preview();
                                            cx.notify();
                                        })),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .min_w_0()
                        .flex()
                        .when_some(file_nav, |row, nav| row.child(nav))
                        .child(
                            preview.scroll.vertical(
                                div()
                                    .id("run-diff-preview-scroll")
                                    .flex_1()
                                    .min_h_0()
                                    .w_full()
                                    .min_w_0()
                                    .child(body),
                            ),
                        ),
                ),
        )
    }
}
