use crate::layout::*;
impl Desktop {
    pub(crate) fn render_tool_row(
        &self,
        entity: &Entity<Self>,
        row: &TranscriptItem,
        call: &ToolCall,
        entry: Option<(&TranscriptItem, &serde_json::Value)>,
    ) -> gpui_kit::AnyElement {
        let paired_item = entry.map(|(item, _)| item);
        let paired = entry.map(|(_, res)| res);
        let args = serde_json::from_str::<serde_json::Value>(&call.arguments).ok();
        let status = paired.and_then(|res| res["status"].as_str());
        let failed = matches!(status, Some("failed" | "denied" | "interrupted"));

        if is_command_tool(&call.name) {
            let call_id = call.id.clone();
            let raw_command = args
                .as_ref()
                .and_then(command_text_from_value)
                .unwrap_or_else(|| call.name.clone());
            let summary_cmd =
                compact_inline_text(&raw_command).unwrap_or_else(|| raw_command.clone());
            let expanded = self.expanded_commands.contains(&call_id);
            let exit_code = paired
                .and_then(|res| res["result"]["exit_code"].as_i64())
                .filter(|code| *code != 0);
            let badge_note = exit_code.map(|code| format!("exit {code}")).or_else(|| {
                failed
                    .then_some(status)
                    .flatten()
                    .map(|s| s.replace('_', " "))
            });
            let handle = entity.clone();
            let toggle_call_id = call_id.clone();
            let row_id = row.id;

            let header = div().w_full().min_w_0().flex().items_center().child(
                div()
                    .id(SharedString::from(format!("cmd-toggle-{call_id}")))
                    .max_w_full()
                    .min_w_0()
                    .min_h(px(26.))
                    .px(px(6.))
                    .py(px(3.))
                    .rounded(px(6.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgba(NAV_HOVER)))
                    .active(|style| style.bg(rgba(PRESSED)))
                    .tooltip({
                        let tip = raw_command.clone();
                        move |window, app| Tooltip::new(tip.clone()).build(window, app)
                    })
                    .on_click(move |_, _, app| {
                        let call_id = toggle_call_id.clone();
                        handle.update(app, |this, cx| {
                            this.toggle_command(call_id, row_id);
                            cx.notify();
                        });
                    })
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(13.))
                            .line_height(px(18.))
                            .text_color(rgb(MUTED))
                            .child("Ran"),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(MONO_FONT)
                            .with_font_fallbacks(typography::mono_fallbacks())
                            .text_size(px(typography::BODY_SM_SIZE))
                            .line_height(px(typography::COMPACT_LINE_HEIGHT))
                            .text_color(rgb(if expanded { TEXT } else { MUTED }))
                            .child(summary_cmd),
                    )
                    .when_some(badge_note, |line, note| {
                        line.child(
                            div()
                                .flex_none()
                                .px(px(6.))
                                .py(px(1.))
                                .rounded(px(99.))
                                .bg(rgba(WARNING_SURFACE))
                                .text_size(px(11.))
                                .line_height(px(14.))
                                .text_color(rgb(if exit_code.is_some() { DANGER } else { GOLD }))
                                .child(note),
                        )
                    })
                    .child(
                        icon(if expanded { DOWN } else { RIGHT }, 13.)
                            .flex_none()
                            .text_color(rgb(MUTED)),
                    ),
            );

            return div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(header)
                .when(expanded, |col| {
                    let subdir = paired
                        .and_then(|res| res["result"]["working_directory"].as_str())
                        .map(str::to_owned)
                        .or_else(|| args.as_ref().and_then(non_root_path));
                    let cwd_label = command_cwd_label(&self.workspace_name(), subdir.as_deref());
                    let archived = paired.is_some_and(|res| res["details_archived"] == true);
                    let stdout = paired
                        .and_then(|res| res["result"]["stdout"].as_str())
                        .unwrap_or_default()
                        .to_owned();
                    let stderr = paired
                        .and_then(|res| res["result"]["stderr"].as_str())
                        .unwrap_or_default()
                        .to_owned();
                    let note = if archived {
                        Some("Command output archived (too large to keep in memory).".to_owned())
                    } else if let Some(msg) = paired.and_then(|res| res["message"].as_str()) {
                        Some(msg.to_owned())
                    } else if let Some(reason) =
                        paired.and_then(|res| res["result"]["interruption_reason"].as_str())
                    {
                        Some(format!("Interrupted ({})", reason.replace('_', " ")))
                    } else if stdout.is_empty() && stderr.is_empty() {
                        Some(match exit_code {
                            Some(code) => format!("Exited with code {code} (no output)"),
                            None => "(no output)".to_owned(),
                        })
                    } else {
                        None
                    };
                    col.child(code_view::command_card(
                        SharedString::from(format!("cmd-card-{}-{}", row.id, call.id)),
                        cwd_label,
                        raw_command,
                        stdout,
                        stderr,
                        note,
                    ))
                })
                .into_any_element();
        }

        if call.name == "read_file" {
            let full_path = paired
                .and_then(|res| res["result"]["path"].as_str())
                .or_else(|| args.as_ref().and_then(|v| v["path"].as_str()))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("file")
                .to_owned();
            let (_dir, basename) = crate::app::run_summary::split_dir_and_name(&full_path);
            let range = read_line_range_label(args.as_ref(), paired);
            return div()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .child(
                    div()
                        .id(SharedString::from(format!("tool-read-{}", call.id)))
                        .max_w_full()
                        .min_w_0()
                        .min_h(px(26.))
                        .px(px(6.))
                        .py(px(3.))
                        .rounded(px(6.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .cursor_pointer()
                        .hover(|style| style.bg(rgba(NAV_HOVER)))
                        .tooltip({
                            let tip = full_path.clone();
                            move |window, app| Tooltip::new(tip.clone()).build(window, app)
                        })
                        .on_click(open_tool_detail(entity, paired_item.unwrap_or(row)))
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(13.))
                                .line_height(px(18.))
                                .text_color(rgb(if failed { DANGER } else { MUTED }))
                                .child(if failed { "Failed read" } else { "Analyzed" }),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_family(MONO_FONT)
                                .with_font_fallbacks(typography::mono_fallbacks())
                                .text_size(px(typography::BODY_SM_SIZE))
                                .line_height(px(typography::COMPACT_LINE_HEIGHT))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(TEXT))
                                .child(basename.to_owned()),
                        )
                        .when_some(range, |line, range| {
                            line.child(
                                div()
                                    .flex_none()
                                    .text_size(px(13.))
                                    .line_height(px(18.))
                                    .text_color(rgb(DIM))
                                    .child(range),
                            )
                        }),
                )
                .into_any_element();
        }

        if matches!(
            call.name.as_str(),
            "edit_file" | "write_file" | "delete_file" | "delete_directory"
        ) {
            let full_path = paired
                .and_then(|res| res["result"]["path"].as_str())
                .or_else(|| args.as_ref().and_then(|v| v["path"].as_str()))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("file")
                .to_owned();
            let (_dir, basename) = crate::app::run_summary::split_dir_and_name(&full_path);
            let verb = if call.name.starts_with("delete") {
                "Deleted"
            } else {
                "Edited"
            };
            return div()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .child(
                    div()
                        .id(SharedString::from(format!("tool-edit-{}", call.id)))
                        .max_w_full()
                        .min_w_0()
                        .min_h(px(26.))
                        .px(px(6.))
                        .py(px(3.))
                        .rounded(px(6.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .tooltip({
                            let tip = full_path.clone();
                            move |window, app| Tooltip::new(tip.clone()).build(window, app)
                        })
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(13.))
                                .line_height(px(18.))
                                .text_color(rgb(if failed { DANGER } else { MUTED }))
                                .child(verb),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_family(MONO_FONT)
                                .with_font_fallbacks(typography::mono_fallbacks())
                                .text_size(px(typography::BODY_SM_SIZE))
                                .line_height(px(typography::COMPACT_LINE_HEIGHT))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(TEXT))
                                .child(basename.to_owned()),
                        )
                        .when(failed, |row| {
                            row.when_some(status, |row, status| {
                                row.child(muted(status.replace('_', " ")).text_size(px(12.)))
                            })
                        }),
                )
                .into_any_element();
        }

        if let Some((verb, glyph, primary, context)) =
            compact_discovery_summary(call, args.as_ref())
        {
            return div()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .child(
                    div()
                        .id(SharedString::from(format!("tool-disc-{}", call.id)))
                        .max_w_full()
                        .min_w_0()
                        .min_h(px(26.))
                        .px(px(6.))
                        .py(px(3.))
                        .rounded(px(6.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .cursor_pointer()
                        .hover(|style| style.bg(rgba(NAV_HOVER)))
                        .on_click(open_tool_detail(entity, paired_item.unwrap_or(row)))
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(13.))
                                .line_height(px(18.))
                                .text_color(rgb(if failed { DANGER } else { MUTED }))
                                .child(verb),
                        )
                        .child(icon(glyph, 13.).text_color(rgb(MUTED)))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(13.))
                                .line_height(px(18.))
                                .text_color(rgb(TEXT))
                                .child(primary),
                        )
                        .when_some(context, |line, ctx| {
                            line.child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.5))
                                    .text_color(rgb(DIM))
                                    .child(ctx),
                            )
                        }),
                )
                .into_any_element();
        }

        tool_call_row(call).into_any_element()
    }
}
pub(crate) fn is_command_tool(name: &str) -> bool {
    matches!(name, "execute_command")
}

pub(crate) fn compact_command_text(arguments: &str) -> Option<String> {
    let raw = raw_command_text(arguments)?;
    compact_inline_text(&raw)
}

pub(crate) fn command_text_from_value(value: &serde_json::Value) -> Option<String> {
    if let Some(raw) = value["command"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(raw.to_owned());
    }
    let program = value["program"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let mut parts = vec![program.to_owned()];
    if let Some(args) = value["args"].as_array() {
        for arg in args.iter().filter_map(|item| item.as_str()) {
            if arg.is_empty() || arg.chars().any(char::is_whitespace) {
                parts.push(format!("\"{arg}\""));
            } else {
                parts.push(arg.to_owned());
            }
        }
    }
    Some(parts.join(" "))
}

pub(crate) fn raw_command_text(arguments: &str) -> Option<String> {
    let value = serde_json::from_str::<serde_json::Value>(arguments).ok()?;
    command_text_from_value(&value)
}

pub(crate) fn command_subdir(arguments: &str) -> Option<String> {
    let value = serde_json::from_str::<serde_json::Value>(arguments).ok()?;
    non_root_path(&value)
}

pub(crate) fn command_cwd_label(workspace_name: &str, subdir: Option<&str>) -> String {
    let sub = subdir
        .map(str::trim)
        .filter(|dir| !dir.is_empty() && *dir != ".");
    match (workspace_name.trim(), sub) {
        ("", None) => "...".to_owned(),
        ("", Some(dir)) => format!("...\\{}", dir.replace('/', "\\")),
        (ws, None) => format!("...\\{ws}"),
        (ws, Some(dir)) => format!("...\\{ws}\\{}", dir.replace('/', "\\")),
    }
}

pub(crate) fn read_line_range_label(
    args: Option<&serde_json::Value>,
    paired: Option<&serde_json::Value>,
) -> Option<String> {
    if let Some(lines) = paired.and_then(|res| res["result"]["lines"].as_array())
        && let (Some(first), Some(last)) = (
            lines.first().and_then(|line| line["number"].as_u64()),
            lines.last().and_then(|line| line["number"].as_u64()),
        )
    {
        return Some(if first == last {
            format!("#L{first}")
        } else {
            format!("#L{first}-{last}")
        });
    }
    let start = args
        .and_then(|v| v["start_line"].as_u64())
        .filter(|n| *n > 0);
    let count = args
        .and_then(|v| v["line_count"].as_u64())
        .filter(|n| *n > 0);
    match (start, count) {
        (Some(start), Some(count)) if count > 1 => Some(format!("#L{start}-{}", start + count - 1)),
        (Some(start), _) => Some(format!("#L{start}")),
        _ => None,
    }
}

pub(crate) fn compact_discovery_summary(
    call: &ToolCall,
    args: Option<&serde_json::Value>,
) -> Option<(&'static str, &'static str, String, Option<String>)> {
    let args = args?;
    match call.name.as_str() {
        "search" => {
            let query = args["query"].as_str().and_then(compact_inline_text)?;
            let path = non_root_path(args).map(|p| format!("in {p}"));
            Some(("Searched", SEARCH, query, path))
        }
        "list_files" => {
            let path = args["path"]
                .as_str()
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .unwrap_or(".")
                .to_owned();
            Some(("Listed", FOLDER, path, None))
        }
        "git_status" | "git_diff" => {
            let target = args["file"]
                .as_str()
                .or_else(|| args["path"].as_str())
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .unwrap_or("workspace")
                .to_owned();
            Some(("Checked", FILE_DIFF, target, None))
        }
        _ => None,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ToolCallSummary {
    primary: String,
    tooltip: Option<String>,
    context: Option<String>,
    is_command: bool,
}

pub(crate) fn compact_inline_text(raw: &str) -> Option<String> {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    (!collapsed.is_empty()).then_some(collapsed)
}

pub(crate) fn non_root_path(value: &serde_json::Value) -> Option<String> {
    value["path"]
        .as_str()
        .map(str::trim)
        .filter(|path| !path.is_empty() && *path != ".")
        .map(str::to_owned)
}

pub(crate) fn tool_call_summary(call: &ToolCall) -> Option<ToolCallSummary> {
    let value = serde_json::from_str::<serde_json::Value>(&call.arguments).ok()?;
    match call.name.as_str() {
        "execute_command" => {
            let raw = command_text_from_value(&value)?;
            let primary = compact_inline_text(&raw)?;
            let trimmed = raw.trim().to_owned();
            Some(ToolCallSummary {
                primary,
                tooltip: (!trimmed.is_empty()).then_some(trimmed),
                context: non_root_path(&value),
                is_command: true,
            })
        }
        "read_command_output" => {
            let id = value["command_id"].as_str()?.trim();
            (!id.is_empty()).then(|| ToolCallSummary {
                primary: format!("#{id}"),
                tooltip: None,
                context: None,
                is_command: true,
            })
        }
        "search" => {
            let primary = value["query"]
                .as_str()
                .and_then(compact_inline_text)
                .or_else(|| non_root_path(&value))?;
            let context = value["query"]
                .as_str()
                .and_then(compact_inline_text)
                .and(non_root_path(&value));
            Some(ToolCallSummary {
                primary,
                tooltip: None,
                context,
                is_command: false,
            })
        }
        _ => value["path"]
            .as_str()
            .map(str::trim)
            .filter(|path| !path.is_empty())
            .map(|path| ToolCallSummary {
                primary: path.to_owned(),
                tooltip: None,
                context: None,
                is_command: false,
            }),
    }
}

pub(crate) fn tool_call_row(call: &ToolCall) -> Div {
    let summary = tool_call_summary(call);
    let call_id = call.id.clone();
    div()
        .flex()
        .items_center()
        .gap_2()
        .px_2()
        .py_1()
        .text_color(rgb(DIM))
        .child(icon(TERMINAL, 12.))
        .child(muted(call.name.replace('_', " ")))
        .when_some(summary, |line, summary| {
            let pill = div()
                .id(SharedString::from(format!("tool-call-{call_id}")))
                .min_w_0()
                .truncate()
                .px(px(6.))
                .py(px(1.))
                .rounded(px(4.))
                .bg(rgba(CARD))
                .text_color(rgb(if summary.is_command {
                    INLINE_CODE
                } else {
                    MUTED
                }))
                .when_some(summary.tooltip, |el, tip| {
                    el.tooltip(move |window, app| Tooltip::new(tip.clone()).build(window, app))
                })
                .child(summary.primary);
            line.child(pill)
                .when_some(summary.context, |line, context| {
                    line.child(muted(format!("in {context}")).min_w_0().truncate())
                })
        })
}

impl Desktop {
    pub(crate) fn select_tool_detail(&mut self, sequence: i64, event_id: i64) {
        self.detail = Some((sequence, event_id));
        self.detail_requested = None;
        self.detail_loading = false;
        self.artifact = None;
        self.artifact_loading = false;
        self.model_picker_open = false;
    }
}

pub(crate) fn open_tool_detail(
    entity: &Entity<Desktop>,
    item: &TranscriptItem,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let handle = entity.clone();
    let (sequence, id) = (item.sequence, item.event_id);
    move |_, _, app| {
        handle.update(app, |this, cx| {
            this.select_tool_detail(sequence, id);
            cx.notify();
        });
    }
}

#[cfg(test)]
mod tool_call_summary_tests {
    use super::*;

    fn call(name: &str, arguments: &str) -> ToolCall {
        ToolCall {
            id: "call-1".into(),
            name: name.into(),
            arguments: arguments.into(),
        }
    }

    #[test]
    fn command_tools_extract_collapsed_command_and_optional_path() {
        let single = tool_call_summary(&call(
            "execute_command",
            r#"{"command":"cargo test --features desktop"}"#,
        ))
        .unwrap();
        assert_eq!(single.primary, "cargo test --features desktop");
        assert_eq!(
            single.tooltip.as_deref(),
            Some("cargo test --features desktop")
        );
        assert_eq!(single.context, None);
        assert!(single.is_command);

        let multiline = tool_call_summary(&call(
            "execute_command",
            r#"{"command":"git status\n  --short","path":"src"}"#,
        ))
        .unwrap();
        assert_eq!(multiline.primary, "git status --short");
        assert_eq!(multiline.tooltip.as_deref(), Some("git status\n  --short"));
        assert_eq!(multiline.context.as_deref(), Some("src"));
        assert!(multiline.is_command);
    }

    #[test]
    fn file_search_and_streaming_calls_extract_expected_targets() {
        let read = tool_call_summary(&call("read_file", r#"{"path":"src/lib.rs"}"#)).unwrap();
        assert_eq!(read.primary, "src/lib.rs");
        assert!(!read.is_command);

        let search =
            tool_call_summary(&call("search", r#"{"query":"tool_call_row","path":"src"}"#))
                .unwrap();
        assert_eq!(search.primary, "tool_call_row");
        assert_eq!(search.context.as_deref(), Some("src"));
        assert!(!search.is_command);

        let output =
            tool_call_summary(&call("read_command_output", r#"{"command_id":"cmd-4"}"#)).unwrap();
        assert_eq!(output.primary, "#cmd-4");
        assert!(output.is_command);

        assert_eq!(
            tool_call_summary(&call("execute_command", r#"{"command":"#)),
            None
        );
    }

    #[test]
    fn read_range_cwd_label_and_command_detection_format_cleanly() {
        assert!(is_command_tool("execute_command"));
        assert!(!is_command_tool("inspect_command"));
        assert!(!is_command_tool("apply_patch"));
        assert!(!is_command_tool("read_file"));

        let paired = serde_json::json!({
            "status": "success",
            "result": {
                "path": "src/view.rs",
                "lines": [
                    {"number": 2950, "text": "a"},
                    {"number": 3005, "text": "b"},
                ]
            }
        });
        assert_eq!(
            read_line_range_label(None, Some(&paired)).as_deref(),
            Some("#L2950-3005")
        );
        let single_arg = serde_json::json!({"start_line": 42, "line_count": 1});
        assert_eq!(
            read_line_range_label(Some(&single_arg), None).as_deref(),
            Some("#L42")
        );

        assert_eq!(command_cwd_label("OPTIMAL", None), "...\\OPTIMAL");
        assert_eq!(
            command_cwd_label("OPTIMAL", Some("src/bin")),
            "...\\OPTIMAL\\src\\bin"
        );

        let argv_args = r#"{"shell":"argv","program":"dotnet","args":["build","My Overlay.csproj"]}"#;
        assert_eq!(
            raw_command_text(argv_args).as_deref(),
            Some(r#"dotnet build "My Overlay.csproj""#)
        );
        let argv_summary = tool_call_summary(&call("execute_command", argv_args)).unwrap();
        assert_eq!(argv_summary.primary, r#"dotnet build "My Overlay.csproj""#);
        assert!(argv_summary.is_command);
    }
}
