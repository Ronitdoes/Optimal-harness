use crate::layout::*;
impl Desktop {
    pub(crate) fn thinking<'a>(
        &self,
        entity: &Entity<Self>,
        id: i64,
        thinking_ms: Option<u64>,
        text: impl IntoIterator<Item = &'a str>,
    ) -> Option<Div> {
        let mut text = text
            .into_iter()
            .filter(|part| !part.trim().is_empty())
            .peekable();
        text.peek()?;
        let expanded = self.expanded_thinking.contains(&id);
        let is_live_preview = self
            .transcript
            .preview
            .as_ref()
            .is_some_and(|preview| preview.id == id);
        let is_live_thinking = self.transcript.activity.active
            && self.transcript.preview.as_ref().is_some_and(|preview| {
                preview.id == id && preview.text.is_empty() && preview.plan_draft.is_none()
            });
        let motion_key = MotionKey::Thinking(id);
        let progress = self.transcript_motion.progress(&motion_key, expanded);
        let visible = self.transcript_motion.is_visible(&motion_key, expanded);
        let measured_height = self.transcript_motion.measured_height(&motion_key);
        let heights = self.transcript_motion.heights();
        let handle = entity.clone();
        let title = match (is_live_thinking, thinking_ms) {
            (true, _) => "Thinking".to_string(),
            (false, None) => "Thought".to_string(),
            (false, Some(ms)) if ms < 1000 => "Thought (<1s)".to_string(),
            (false, Some(ms)) if ms < 60000 => format!("Thought ({}s)", ms / 1000),
            (false, Some(ms)) => format!("Thought ({}m {}s)", ms / 60000, ms / 1000 % 60),
        };
        let label = if is_live_thinking {
            self.thinking_shimmer.clone().into_any_element()
        } else {
            div()
                .typography(TypographyRole::ThinkingLabel)
                .child(title.clone())
                .into_any_element()
        };
        let toggle = Button::new(("thinking", id as usize))
            .ghost()
            .accessibility_label(title)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(label)
                    .child(rotating_chevron(14., progress, MUTED)),
            );
        Some(
            div()
                .w_full()
                .flex()
                .flex_col()
                .items_start()
                .pb_2()
                .child(toggle.aria_expanded(expanded).on_click(move |_, _, app| {
                    handle.update(app, |this, cx| {
                        let opening = !this.expanded_thinking.remove(&id);
                        if opening {
                            this.expanded_thinking.insert(id);
                        }
                        let reduced = cx.reduce_motion() || crate::app::motion::reduced_motion();
                        this.transcript_motion.toggle(
                            MotionKey::Thinking(id),
                            opening,
                            (!is_live_preview).then_some(id),
                            is_live_preview,
                            reduced,
                        );
                        if is_live_preview {
                            if this.has_response_tail() {
                                let tail = this.list.item_count().saturating_sub(1);
                                if tail < this.list.item_count() {
                                    this.list.remeasure_items(tail..tail + 1);
                                }
                            }
                        } else {
                            this.remeasure_message(id);
                        }
                        cx.notify();
                    });
                }))
                .when(visible, |panel| {
                    let body = div()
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
                        }));
                    panel.child(collapsible(
                        body,
                        progress,
                        measured_height,
                        motion_key,
                        heights,
                    ))
                }),
        )
    }

    pub(crate) fn turn_summary_row(
        &self,
        entity: &Entity<Self>,
        run_id: i64,
        first: usize,
        end: usize,
        duration_ms: Option<u64>,
        expanded: bool,
    ) -> Div {
        let summary = summarize_activity(&self.transcript.items[first..end]);
        let (is_active, label, suffix) = match duration_ms {
            Some(ms) => {
                let label = if summary.total_calls > 0 || summary.thoughts > 0 {
                    format!(
                        "Worked for {} · {}",
                        format_worked_duration(ms),
                        summary.compact_label()
                    )
                } else {
                    format!("Worked for {}", format_worked_duration(ms))
                };
                (false, label, None)
            }
            None => {
                let latest_run = self
                    .transcript
                    .task_lists
                    .iter()
                    .map(|l| l.run_id)
                    .chain(self.transcript.items.iter().filter_map(|i| i.run_id))
                    .max();
                let is_active = self.transcript.activity.active
                    && !self.transcript.runs.contains_key(&run_id)
                    && Some(run_id) == latest_run;
                if is_active {
                    let suffix = summary
                        .has_items()
                        .then(|| format!(" · {}", summary.compact_label()));
                    (true, "Working".to_owned(), suffix)
                } else if !summary.has_items() {
                    (false, "Activity".to_owned(), None)
                } else {
                    (false, summary.compact_label(), None)
                }
            }
        };
        let failed_label = summary.failed_label();
        let tip = summary.tooltip();
        let progress = self
            .transcript_motion
            .progress(&MotionKey::TurnSummary(run_id), expanded);
        let handle = entity.clone();
        div().w_full().flex().items_center().pt_1().pb_1().child(
            div()
                .id(("turn-summary", run_id as usize))
                .cursor_pointer()
                .flex()
                .items_center()
                .gap(px(6.))
                .py_1()
                .typography(TypographyRole::ToolLabel)
                .text_color(rgb(MUTED))
                .hover(|style| style.text_color(rgb(TEXT)))
                .aria_expanded(expanded)
                .when_some(tip, |el, tip| {
                    el.tooltip(move |window, app| Tooltip::new(tip.clone()).build(window, app))
                })
                .child(if is_active {
                    div()
                        .flex()
                        .items_center()
                        .child(self.working_shimmer.clone())
                        .when_some(suffix, |row, text| row.child(text))
                        .into_any_element()
                } else {
                    label.into_any_element()
                })
                .when_some(failed_label, |row, failed| {
                    row.child(div().text_color(rgb(DANGER)).child(format!("· {failed}")))
                })
                .child(rotating_chevron(13., progress, MUTED))
                .on_click(move |_, _, app| {
                    handle.update(app, |this, cx| {
                        let reduced = cx.reduce_motion() || crate::app::motion::reduced_motion();
                        this.toggle_turn_summary(run_id, reduced);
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
        let summary = summarize_activity(&self.transcript.items[first..end]);
        let label = summary.compact_label();
        let failed_label = summary.failed_label();
        let tip = summary.tooltip();
        let progress = self
            .transcript_motion
            .progress(&MotionKey::ActivityGroup(id), expanded);
        let handle = entity.clone();
        div().w_full().flex().flex_col().items_start().py_1().child(
            Button::new(("activity-group", id as usize))
                .ghost()
                .typography(TypographyRole::ToolLabel)
                .aria_expanded(expanded)
                .when_some(tip, |el, tip| el.tooltip(tip))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(label)
                        .when_some(failed_label, |row, failed| {
                            row.child(div().text_color(rgb(DANGER)).child(format!("· {failed}")))
                        })
                        .child(rotating_chevron(13., progress, MUTED)),
                )
                .on_click(move |_, _, app| {
                    handle.update(app, |this, cx| {
                        let reduced = cx.reduce_motion() || crate::app::motion::reduced_motion();
                        this.toggle_activity_group(id, reduced);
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
                None,
                false,
                false,
                false,
                1.,
                |_, _, _| {},
                |_, _, _| {},
                |_, _, _| {},
                open_tool_detail(entity, row),
                None,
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
                .when(!has_text, |col| {
                    col.when_some(
                        self.thinking(
                            entity,
                            row.id,
                            row.message.metadata.thinking_ms,
                            row.message.content.iter().filter_map(|part| match part {
                                Content::Reasoning { text } => Some(text.as_str()),
                                _ => None,
                            }),
                        ),
                        |col, thinking| col.child(thinking),
                    )
                })
                .children(row.message.content.iter().filter_map(|part| match part {
                    Content::ToolCall(call)
                        if !diff_calls.contains(&call.id)
                            && crate::app::history::is_subagent_launch_call(call).is_none()
                            && !matches!(
                                call.name.as_str(),
                                optimal_core::planning::MANAGE_TASKS_TOOL
                                    | optimal_core::planning::SUBMIT_PLAN_TOOL
                                    | optimal_core::questions::ASK_USER
                            ) =>
                    {
                        let entry = crate::app::history::paired_tool_entry(
                            &self.transcript.items,
                            &call.id,
                        );
                        Some(self.render_tool_row(entity, row, call, entry))
                    }
                    _ => None,
                }))
        };
        let enter = self
            .transcript_motion
            .progress(&MotionKey::ActivityItem(row.id), true);
        reveal(
            div().w_full().min_w_0().py(px(1.)).child(body),
            enter,
            0.,
            6.,
            0.0,
        )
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

#[cfg(test)]
pub(crate) fn count_activity(items: &[TranscriptItem]) -> (usize, usize) {
    let mut internal_calls = std::collections::HashSet::new();
    let mut thoughts = 0usize;
    let mut calls = 0usize;
    let mut results = 0usize;
    for row in items {
        for part in &row.message.content {
            if let Content::ToolCall(call) = part
                && (matches!(
                    call.name.as_str(),
                    optimal_core::planning::MANAGE_TASKS_TOOL
                        | optimal_core::planning::SUBMIT_PLAN_TOOL
                        | optimal_core::questions::ASK_USER
                ) || crate::app::history::is_subagent_launch_call(call).is_some())
            {
                internal_calls.insert(call.id.as_str());
            }
        }
    }
    for row in items {
        if row
            .message
            .content
            .iter()
            .any(|part| matches!(part, Content::Reasoning { text } if !text.trim().is_empty()))
        {
            thoughts += 1;
        }
        for part in &row.message.content {
            match part {
                Content::ToolCall(call) if !internal_calls.contains(call.id.as_str()) => calls += 1,
                Content::ToolResult { call_id, .. }
                    if !internal_calls.contains(call_id.as_str()) =>
                {
                    results += 1
                }
                _ => {}
            }
        }
    }
    (thoughts, calls.max(results))
}

#[cfg(test)]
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

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct ActivitySummary {
    pub(crate) thoughts: usize,
    pub(crate) total_calls: usize,
    pub(crate) reads: usize,
    pub(crate) searches: usize,
    pub(crate) listings: usize,
    pub(crate) edits: usize,
    pub(crate) commands: usize,
    pub(crate) git_ops: usize,
    pub(crate) http_ops: usize,
    pub(crate) other: usize,
    pub(crate) failed: usize,
}

impl ActivitySummary {
    pub(crate) fn has_items(&self) -> bool {
        self.thoughts > 0 || self.total_calls > 0 || self.failed > 0
    }

    fn buckets(&self) -> Vec<String> {
        let plural = |n: usize, one: &'static str, many: &'static str| {
            if n == 1 { one } else { many }
        };
        let mut parts = Vec::new();
        if self.reads > 0 {
            parts.push(format!(
                "Read {} {}",
                self.reads,
                plural(self.reads, "file", "files")
            ));
        }
        if self.searches > 0 {
            parts.push(format!(
                "{} {}",
                self.searches,
                plural(self.searches, "search", "searches")
            ));
        }
        if self.listings > 0 {
            parts.push(format!(
                "Listed {} {}",
                self.listings,
                plural(self.listings, "dir", "dirs")
            ));
        }
        if self.edits > 0 {
            parts.push(format!(
                "Edited {} {}",
                self.edits,
                plural(self.edits, "file", "files")
            ));
        }
        if self.commands > 0 {
            parts.push(format!(
                "Ran {} {}",
                self.commands,
                plural(self.commands, "command", "commands")
            ));
        }
        if self.git_ops > 0 {
            parts.push(format!(
                "{} git {}",
                self.git_ops,
                plural(self.git_ops, "check", "checks")
            ));
        }
        if self.http_ops > 0 {
            parts.push(format!(
                "{} {}",
                self.http_ops,
                plural(self.http_ops, "request", "requests")
            ));
        }
        if self.other > 0 {
            parts.push(format!(
                "{} {}",
                self.other,
                plural(self.other, "tool call", "tool calls")
            ));
        }
        parts
    }

    pub(crate) fn compact_label(&self) -> String {
        let parts = self.buckets();
        if parts.is_empty() {
            if self.thoughts > 0 {
                return format!(
                    "{} {}",
                    self.thoughts,
                    if self.thoughts == 1 {
                        "thought"
                    } else {
                        "thoughts"
                    }
                );
            }
            return "Activity".to_owned();
        }
        if parts.len() > 4 {
            let mut head = parts[..3].join(" · ");
            head.push_str(&format!(" · +{} more", parts.len() - 3));
            return head;
        }
        parts.join(" · ")
    }

    pub(crate) fn failed_label(&self) -> Option<String> {
        (self.failed > 0).then(|| format!("{} failed", self.failed))
    }

    pub(crate) fn tooltip(&self) -> Option<String> {
        if !self.has_items() {
            return None;
        }
        let mut head = Vec::new();
        if self.thoughts > 0 {
            head.push(format!(
                "{} {}",
                self.thoughts,
                if self.thoughts == 1 {
                    "thought"
                } else {
                    "thoughts"
                }
            ));
        }
        if self.total_calls > 0 {
            head.push(format!(
                "{} {}",
                self.total_calls,
                if self.total_calls == 1 {
                    "tool call"
                } else {
                    "tool calls"
                }
            ));
        }
        let mut parts = self.buckets();
        if let Some(failed) = self.failed_label() {
            parts.push(failed);
        }
        match (head.is_empty(), parts.is_empty()) {
            (true, true) => None,
            (false, true) => Some(head.join(" · ")),
            (true, false) => Some(parts.join(" · ")),
            (false, false) => Some(format!("{} — {}", head.join(" · "), parts.join(" · "))),
        }
    }
}

pub(crate) fn summarize_activity(items: &[TranscriptItem]) -> ActivitySummary {
    let mut internal_calls = std::collections::HashSet::new();
    for row in items {
        for part in &row.message.content {
            if let Content::ToolCall(call) = part
                && (matches!(
                    call.name.as_str(),
                    optimal_core::planning::MANAGE_TASKS_TOOL
                        | optimal_core::planning::SUBMIT_PLAN_TOOL
                        | optimal_core::questions::ASK_USER
                ) || crate::app::history::is_subagent_launch_call(call).is_some())
            {
                internal_calls.insert(call.id.as_str());
            }
        }
    }
    let mut summary = ActivitySummary::default();
    let mut read_paths = std::collections::HashSet::new();
    let mut unnamed_reads = 0usize;
    let mut edit_paths = std::collections::HashSet::new();
    let mut unnamed_edits = 0usize;
    let mut failed_ids = std::collections::HashSet::new();
    for row in items {
        if row
            .message
            .content
            .iter()
            .any(|part| matches!(part, Content::Reasoning { text } if !text.trim().is_empty()))
        {
            summary.thoughts += 1;
        }
        for part in &row.message.content {
            match part {
                Content::ToolCall(call) if !internal_calls.contains(call.id.as_str()) => {
                    summary.total_calls += 1;
                    let args = serde_json::from_str::<serde_json::Value>(&call.arguments).ok();
                    let arg_path = args
                        .as_ref()
                        .and_then(|v| v["path"].as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    match call.name.as_str() {
                        "read_file" => {
                            if let Some(path) = arg_path {
                                read_paths.insert(path.to_owned());
                            } else {
                                unnamed_reads += 1;
                            }
                        }
                        "search" => summary.searches += 1,
                        "list_files" => summary.listings += 1,
                        "edit_file" | "write_file" | "propose_edit" | "delete_file"
                        | "delete_directory" => {
                            if let Some(path) = arg_path {
                                edit_paths.insert(path.to_owned());
                            } else {
                                unnamed_edits += 1;
                            }
                        }
                        "batch_file_ops" => {
                            if let Some(ops) =
                                args.as_ref().and_then(|v| v["operations"].as_array())
                            {
                                for op in ops {
                                    if let Some(path) =
                                        op["path"].as_str().map(str::trim).filter(|s| !s.is_empty())
                                    {
                                        edit_paths.insert(path.to_owned());
                                    } else {
                                        unnamed_edits += 1;
                                    }
                                }
                            } else {
                                unnamed_edits += 1;
                            }
                        }
                        "execute_command" => summary.commands += 1,
                        "bg_process" => {
                            if args.as_ref().and_then(|v| v["action"].as_str()) == Some("start") {
                                summary.commands += 1;
                            } else {
                                summary.other += 1;
                            }
                        }
                        "git_status" | "git_diff" => summary.git_ops += 1,
                        "http_request" => summary.http_ops += 1,
                        _ => summary.other += 1,
                    }
                }
                Content::ToolResult { call_id, result }
                    if !internal_calls.contains(call_id.as_str()) =>
                {
                    if matches!(
                        result["status"].as_str(),
                        Some("failed" | "denied" | "interrupted")
                    ) {
                        failed_ids.insert(call_id.as_str());
                    }
                }
                _ => {}
            }
        }
    }
    summary.reads = read_paths.len() + unnamed_reads;
    summary.edits = edit_paths.len() + unnamed_edits;
    summary.failed = failed_ids.len();
    summary
}

#[cfg(test)]
mod activity_summary_tests {
    use super::*;

    fn call_item(id: i64, calls: Vec<ToolCall>) -> TranscriptItem {
        TranscriptItem {
            id,
            event_id: id,
            sequence: id,
            run_id: Some(1),
            bytes: 0,
            message: optimal_core::model::Message {
                role: Role::Assistant,
                content: calls.into_iter().map(Content::ToolCall).collect(),
                metadata: Default::default(),
            },
        }
    }

    fn call(id: &str, name: &str, arguments: &str) -> ToolCall {
        ToolCall {
            id: id.into(),
            name: name.into(),
            arguments: arguments.into(),
        }
    }

    #[test]
    fn summarizes_unique_reads_edits_searches_commands_and_failures() {
        let items = vec![
            call_item(
                1,
                vec![
                    call("r1", "read_file", r#"{"path":"src/a.rs","start_line":1}"#),
                    call("r2", "read_file", r#"{"path":"src/a.rs","start_line":100}"#),
                    call("r3", "read_file", r#"{"path":"src/b.rs"}"#),
                    call("s1", "search", r#"{"pattern":"foo"}"#),
                    call("e1", "edit_file", r#"{"path":"src/a.rs"}"#),
                    call("c1", "execute_command", r#"{"command":"cargo test"}"#),
                ],
            ),
            TranscriptItem {
                id: 2,
                event_id: 2,
                sequence: 2,
                run_id: Some(1),
                bytes: 0,
                message: optimal_core::model::Message {
                    role: Role::Tool,
                    content: vec![Content::ToolResult {
                        call_id: "c1".into(),
                        result: serde_json::json!({"status":"failed"}),
                    }],
                    metadata: Default::default(),
                },
            },
        ];
        let summary = summarize_activity(&items);
        assert_eq!(summary.reads, 2);
        assert_eq!(summary.searches, 1);
        assert_eq!(summary.edits, 1);
        assert_eq!(summary.commands, 1);
        assert_eq!(summary.failed, 1);
        assert_eq!(
            summary.compact_label(),
            "Read 2 files · 1 search · Edited 1 file · Ran 1 command"
        );
        assert_eq!(summary.failed_label().as_deref(), Some("1 failed"));
        assert_eq!(
            summary.tooltip().as_deref(),
            Some(
                "6 tool calls — Read 2 files · 1 search · Edited 1 file · Ran 1 command · 1 failed"
            )
        );
    }

    #[test]
    fn falls_back_to_thoughts_and_caps_long_bucket_lists() {
        let thought_only = vec![TranscriptItem {
            id: 1,
            event_id: 1,
            sequence: 1,
            run_id: Some(1),
            bytes: 0,
            message: optimal_core::model::Message {
                role: Role::Assistant,
                content: vec![Content::Reasoning {
                    text: "Thinking carefully".into(),
                }],
                metadata: Default::default(),
            },
        }];
        assert_eq!(
            summarize_activity(&thought_only).compact_label(),
            "1 thought"
        );

        let many = ActivitySummary {
            reads: 1,
            searches: 2,
            listings: 1,
            edits: 3,
            commands: 4,
            ..Default::default()
        };
        assert_eq!(
            many.compact_label(),
            "Read 1 file · 2 searches · Listed 1 dir · +2 more"
        );
    }
}
