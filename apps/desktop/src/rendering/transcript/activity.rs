use crate::layout::*;
impl Desktop {
    pub(crate) fn thinking<'a>(
        &self,
        entity: &Entity<Self>,
        id: i64,
        text: impl IntoIterator<Item = &'a str>,
    ) -> Option<Div> {
        let mut text = text
            .into_iter()
            .filter(|part| !part.trim().is_empty())
            .peekable();
        text.peek()?;
        let expanded = self.expanded_thinking.contains(&id);
        let is_live_thinking = self.transcript.activity.active
            && self.transcript.preview.as_ref().is_some_and(|preview| {
                preview.id == id && preview.text.is_empty() && preview.plan_draft.is_none()
            });
        let handle = entity.clone();
        let chevron = if expanded { DOWN } else { RIGHT };
        let toggle = if is_live_thinking {
            Button::new(("thinking", id as usize))
                .ghost()
                .accessibility_label("Thinking")
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(self.thinking_shimmer.clone())
                        .child(icon(chevron, 14.).text_color(rgb(MUTED))),
                )
        } else {
            action_icon(
                button(("thinking", id as usize), "Thinking").ghost(),
                chevron,
            )
        };
        Some(
            div()
                .w_full()
                .flex()
                .flex_col()
                .items_start()
                .pb_2()
                .child(toggle.aria_expanded(expanded).on_click(move |_, _, app| {
                    handle.update(app, |this, cx| {
                        if !this.expanded_thinking.remove(&id) {
                            this.expanded_thinking.insert(id);
                        }
                        this.remeasure_message(id);
                        cx.notify();
                    });
                }))
                .when(expanded, |panel| {
                    panel.child(
                        div()
                            .ml_2()
                            .p_3()
                            .rounded(px(8.))
                            .bg(rgba(CARD))
                            .border_1()
                            .border_color(rgba(LINE))
                            .flex()
                            .flex_col()
                            .gap_2()
                            .text_color(rgb(MUTED))
                            .children(text.enumerate().filter_map(|(part_ix, part)| {
                                let part = part.trim();
                                (!part.is_empty()).then(|| {
                                    SelectableText::new(
                                        SharedString::from(format!("think-{id}-{part_ix}")),
                                        part.to_owned(),
                                    )
                                })
                            })),
                    )
                }),
        )
    }

    pub(crate) fn turn_summary_row(
        &self,
        entity: &Entity<Self>,
        run_id: i64,
        duration_ms: u64,
        expanded: bool,
    ) -> Div {
        let label = format!("Worked for {}", format_worked_duration(duration_ms));
        let handle = entity.clone();
        div().w_full().flex().items_center().pt_1().pb_1().child(
            div()
                .id(("turn-summary", run_id as usize))
                .cursor_pointer()
                .flex()
                .items_center()
                .gap(px(6.))
                .py_1()
                .text_size(px(13.5))
                .text_color(rgb(MUTED))
                .hover(|style| style.text_color(rgb(TEXT)))
                .aria_expanded(expanded)
                .child(label)
                .child(icon(if expanded { DOWN } else { RIGHT }, 13.))
                .on_click(move |_, _, app| {
                    handle.update(app, |this, cx| {
                        this.toggle_turn_summary(run_id);
                        cx.notify();
                    });
                }),
        )
    }

    pub(crate) fn activity_group(
        &self,
        entity: &Entity<Self>,
        id: i64,
        first: usize,
        end: usize,
        expanded: bool,
    ) -> Div {
        if expanded {
            return div().w_full().h(px(2.));
        }
        let items = &self.transcript.items[first..end];
        let mut thoughts = 0usize;
        let mut calls = 0usize;
        let mut results = 0usize;
        for row in items {
            let has_text = row
                .message
                .content
                .iter()
                .any(|part| matches!(part, Content::Text { text } if !text.trim().is_empty()));
            if !has_text
                && row.message.content.iter().any(
                    |part| matches!(part, Content::Reasoning { text } if !text.trim().is_empty()),
                )
            {
                thoughts += 1;
            }
            for part in &row.message.content {
                match part {
                    Content::ToolCall(_) => calls += 1,
                    Content::ToolResult { .. } => results += 1,
                    _ => {}
                }
            }
        }
        let tools = calls.max(results);
        let label = activity_summary(thoughts, tools);
        let handle = entity.clone();
        div().w_full().flex().flex_col().items_start().py_1().child(
            action_icon(
                button(("activity-group", id as usize), label).ghost(),
                RIGHT,
            )
            .aria_expanded(false)
            .on_click(move |_, _, app| {
                handle.update(app, |this, cx| {
                    this.toggle_activity_group(id);
                    cx.notify();
                });
            }),
        )
    }

    pub(crate) fn activity_item(&self, entity: &Entity<Self>, row: &TranscriptItem) -> Div {
        let body = if row.message.role == Role::Tool {
            transcript_row(
                row,
                RowMeasurement(entity.downgrade(), row.id),
                None,
                false,
                false,
                1.,
                |_, _, _| {},
                |_, _, _| {},
                open_tool_detail(entity, row),
            )
        } else {
            let diff_calls = crate::app::history::diff_result_call_ids(&self.transcript.items);
            let has_text = row
                .message
                .content
                .iter()
                .any(|part| matches!(part, Content::Text { text } if !text.trim().is_empty()));
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .children(
                    row.message
                        .content
                        .iter()
                        .enumerate()
                        .filter_map(|(part, block)| {
                            if let Content::Reasoning { text } = block
                                && !has_text
                                && !text.trim().is_empty()
                            {
                                Some(
                                    div()
                                        .p_2()
                                        .rounded(px(7.))
                                        .bg(rgba(CARD))
                                        .border_1()
                                        .border_color(rgba(LINE))
                                        .text_color(rgb(MUTED))
                                        .child(SelectableText::new(
                                            SharedString::from(format!(
                                                "activity-think-{}-{part}",
                                                row.id
                                            )),
                                            text.trim().to_owned(),
                                        )),
                                )
                            } else {
                                None
                            }
                        }),
                )
                .children(row.message.content.iter().filter_map(|part| match part {
                    Content::ToolCall(call) if !diff_calls.contains(&call.id) => {
                        let entry = crate::app::history::paired_tool_entry(
                            &self.transcript.items,
                            &call.id,
                        );
                        Some(self.render_tool_row(entity, row, call, entry))
                    }
                    _ => None,
                }))
        };
        div().w_full().min_w_0().py(px(1.)).child(body)
    }
}
pub(crate) fn format_worked_duration(ms: u64) -> String {
    if ms < 1_000 {
        return "<1s".to_owned();
    }
    let total_seconds = ms / 1_000;
    let hours = total_seconds / 3_600;
    let minutes = (total_seconds % 3_600) / 60;
    let seconds = total_seconds % 60;
    if hours > 0 {
        if minutes > 0 {
            format!("{hours}h {minutes}m")
        } else {
            format!("{hours}h")
        }
    } else if minutes > 0 {
        format!("{minutes}m {seconds}s")
    } else {
        format!("{seconds}s")
    }
}

pub(crate) fn activity_summary(thoughts: usize, tools: usize) -> String {
    match (thoughts, tools) {
        (0, 0) => "Tool activity".to_owned(),
        (t, 0) => format!("{t} {}", if t == 1 { "thought" } else { "thoughts" }),
        (0, c) => format!("{c} {}", if c == 1 { "tool call" } else { "tool calls" }),
        (t, c) => format!(
            "{t} {}, {c} {}",
            if t == 1 { "thought" } else { "thoughts" },
            if c == 1 { "tool call" } else { "tool calls" }
        ),
    }
}
