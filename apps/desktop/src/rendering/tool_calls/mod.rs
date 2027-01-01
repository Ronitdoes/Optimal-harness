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
        let failed = matches!(
            status,
            Some("failed" | "denied" | "interrupted" | "outcome_unknown")
        );

        if is_command_tool(&call.name) {
            let call_id = call.id.clone();
            let raw_command = args
                .as_ref()
                .and_then(command_text_from_value)
                .unwrap_or_else(|| call.name.clone());
            let summary_cmd =
                compact_inline_text(&raw_command).unwrap_or_else(|| raw_command.clone());
            let expanded = self.expanded_commands.contains(&call_id);
            let motion_key = MotionKey::Command(call_id.clone());
            let progress = self.transcript_motion.progress(&motion_key, expanded);
            let visible = self.transcript_motion.is_visible(&motion_key, expanded);
            let measured_height = self.transcript_motion.measured_height(&motion_key);
            let heights = self.transcript_motion.heights();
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
                            let reduced =
                                cx.reduce_motion() || crate::app::motion::reduced_motion();
                            this.toggle_command(call_id, row_id, reduced);
                            cx.notify();
                        });
                    })
                    .child(
                        div()
                            .flex_none()
                            .typography(TypographyRole::ToolLabel)
                            .text_color(rgb(MUTED))
                            .child("Ran"),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .typography(TypographyRole::ToolCommand)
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
                    .child(rotating_chevron(13., progress, MUTED)),
            );

            return div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(header)
                .when(visible, |col| {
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
                    } else if cfg!(unix)
                        && paired.is_some_and(|res| res["result"]["truncated"] == true)
                    {
                        Some("Output truncated after 32 KiB per stream.".to_owned())
                    } else if stdout.is_empty() && stderr.is_empty() {
                        Some(match exit_code {
                            Some(code) => format!("Exited with code {code} (no output)"),
                            None => "(no output)".to_owned(),
                        })
                    } else {
                        None
                    };
                    col.child(collapsible(
                        code_view::command_card(
                            SharedString::from(format!("cmd-card-{}-{}", row.id, call.id)),
                            cwd_label,
                            raw_command,
                            stdout,
                            stderr,
                            note,
                        ),
                        progress,
                        measured_height,
                        motion_key,
                        heights,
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
                                .typography(TypographyRole::ToolLabel)
                                .text_color(rgb(if failed { DANGER } else { MUTED }))
                                .child(if failed { "Failed read" } else { "Analyzed" }),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .typography(TypographyRole::ToolFileName)
                                .text_color(rgb(TEXT))
                                .child(basename.to_owned()),
                        )
                        .when_some(range, |line, range| {
                            line.child(
                                div()
                                    .flex_none()
                                    .typography(TypographyRole::ToolCommand)
                                    .text_color(rgb(DIM))
                                    .child(range),
                            )
                        }),
                )
                .into_any_element();
        }

        if matches!(
            call.name.as_str(),
            "edit_file" | "write_file" | "propose_edit" | "delete_file" | "delete_directory"
        ) {
            let full_path = paired
                .and_then(|res| res["result"]["path"].as_str())
                .or_else(|| args.as_ref().and_then(|v| v["path"].as_str()))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("file")
                .to_owned();
            let (_dir, basename) = crate::app::run_summary::split_dir_and_name(&full_path);
            let restored = call.name == "write_file"
                && args.as_ref().and_then(|v| v["restore_deleted"].as_bool()) == Some(true);
            let verb = if call.name.starts_with("delete") {
                "Deleted"
            } else if call.name == "propose_edit" {
                "Proposed"
            } else if restored {
                "Restored"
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
                                .typography(TypographyRole::ToolLabel)
                                .text_color(rgb(if failed { DANGER } else { MUTED }))
                                .child(verb),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .typography(TypographyRole::ToolFileName)
                                .text_color(rgb(TEXT))
                                .child(basename.to_owned()),
                        )
                        .when(failed, |row| {
                            row.when_some(status, |row, status| {
                                row.child(
                                    div()
                                        .typography(TypographyRole::SecondaryLabel)
                                        .text_color(rgb(MUTED))
                                        .child(status.replace('_', " ")),
                                )
                            })
                        }),
                )
                .into_any_element();
        }

        if let Some((verb, glyph, primary, context)) =
            compact_discovery_summary(call, args.as_ref())
        {
            let primary = if status == Some("outcome_unknown") {
                format!("{primary} · Outcome unknown")
            } else if status == Some("not_sent") {
                format!("{primary} · Target changed, no input sent")
            } else if verb == "Computer use"
                && let Some(counts) = paired.and_then(window_counts)
            {
                format!("{primary} · {counts}")
            } else if verb == "Computer use"
                && let Some(outcome) = paired.and_then(|res| res["result"]["effect"].as_str())
            {
                let note = match outcome {
                    "confirmed" => "Verified",
                    "partial" => "Partly completed",
                    "suspected_noop" => "No change detected",
                    "refused" => "Refused",
                    _ => "Unverified",
                };
                format!("{primary} · {note}")
            } else {
                primary
            };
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
                                .typography(TypographyRole::ToolLabel)
                                .text_color(rgb(if failed { DANGER } else { MUTED }))
                                .child(verb),
                        )
                        .child(icon(glyph, 13.).text_color(rgb(MUTED)))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .typography(if matches!(verb, "Listed" | "Checked") {
                                    TypographyRole::ToolFileName
                                } else {
                                    TypographyRole::ToolCommand
                                })
                                .text_color(rgb(TEXT))
                                .child(primary),
                        )
                        .when_some(context, |line, ctx| {
                            line.child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .typography(TypographyRole::ToolCommand)
                                    .text_color(rgb(DIM))
                                    .child(ctx),
                            )
                        }),
                )
                .into_any_element();
        }

        let summary = if call.name == "subagent" {
            tool_call_summary_with(call, |slug| self.subagent_identity(slug).1)
        } else {
            tool_call_summary(call)
        };
        let summary = action_summary(call, summary, paired);
        tool_call_row_interactive(call, summary, failed, entity, paired_item.unwrap_or(row))
            .into_any_element()
    }
}
fn window_counts(result: &serde_json::Value) -> Option<String> {
    let data = &result["result"];
    let (returned, total) = (data["returned"].as_u64()?, data["total"].as_u64()?);
    let mut summary = format!("{returned} of {total} rows");
    if data["web_content_observed"] == false {
        summary.push_str(" · Page not observed");
    }
    if let Some(hidden) = data["redacted"].as_u64().filter(|n| *n > 0) {
        summary.push_str(&format!(" · {hidden} private"));
    }
    if data["truncated"] == true {
        summary.push_str(" · Truncated");
    }
    Some(summary)
}

fn action_summary(
    call: &ToolCall,
    mut summary: Option<ToolCallSummary>,
    paired: Option<&serde_json::Value>,
) -> Option<ToolCallSummary> {
    if let (Some(summary), Some(result)) = (&mut summary, paired) {
        if result["status"] == "outcome_unknown" {
            summary.primary.push_str(" · Outcome unknown");
        } else if call.name == optimal_core::browser::ACT && result["result"]["verified"] == false {
            summary.primary.push_str(" · Unverified");
        }
    }
    summary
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
    let program = value["program"].as_str().filter(|s| !s.trim().is_empty())?;
    #[cfg(unix)]
    {
        let args = value["args"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| item.as_str());
        Some(
            std::iter::once(program)
                .chain(args)
                .map(|arg| {
                    if !arg.is_empty()
                        && arg
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"_+-=./:@%,".contains(&b))
                    {
                        arg.to_owned()
                    } else {
                        format!("'{}'", arg.replace('\'', "'\\''"))
                    }
                })
                .collect::<Vec<_>>()
                .join(" "),
        )
    }
    #[cfg(not(unix))]
    {
        let program = program.trim();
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
    let mut label = "...".to_owned();
    for component in [Some(workspace_name.trim()), sub]
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
    {
        label.push(std::path::MAIN_SEPARATOR);
        label.push_str(&component.replace('/', std::path::MAIN_SEPARATOR_STR));
    }
    label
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
        .and_then(|v| v["max_lines"].as_u64().or_else(|| v["line_count"].as_u64()))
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
        "skill" => Some(("Skill", FILE, args["id"].as_str()?.to_owned(), None)),
        "mcp_list_tools" if args["server"] == optimal_core::tools::COMPUTER_USE_SERVER => {
            Some(("Computer use", GLOBE, "Discover tools".into(), None))
        }
        "mcp_list_tools" => Some((
            "MCP tools",
            GLOBE,
            args["server"].as_str()?.to_owned(),
            None,
        )),
        "mcp_call" if args["server"] == optimal_core::tools::COMPUTER_USE_SERVER => Some((
            "Computer use",
            GLOBE,
            match args["tool"].as_str()? {
                "open_app" => "Open app".into(),
                "get_app_state" => "Read window".into(),
                "type_text" if args["arguments"]["position"] == "end" => "Append text".into(),
                "type_text" => "Type text".into(),
                "set_value" => "Set value".into(),
                "press_key" => "Press key".into(),
                "list_windows" => "List windows".into(),
                "list_apps" => "List apps".into(),
                "click" => "Click".into(),
                "scroll" => "Scroll".into(),
                "drag" => "Drag".into(),
                name => name.to_owned(),
            },
            args["arguments"]["app"]
                .as_str()
                .and_then(compact_inline_text),
        )),
        "mcp_call" => Some((
            "MCP",
            GLOBE,
            args["tool"].as_str()?.to_owned(),
            Some(args["server"].as_str()?.to_owned()),
        )),
        "search" => {
            let pattern = args["pattern"]
                .as_str()
                .or_else(|| args["query"].as_str())
                .and_then(compact_inline_text)?;
            let path = non_root_path(args).map(|p| format!("in {p}"));
            Some(("Searched", SEARCH, pattern, path))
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
        "git_status" => {
            let target = args["file"]
                .as_str()
                .or_else(|| args["path"].as_str())
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .unwrap_or("workspace")
                .to_owned();
            Some(("Git status", FILE_DIFF, target, None))
        }
        "git_diff" => {
            let target = args["file"]
                .as_str()
                .or_else(|| args["path"].as_str())
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .unwrap_or("workspace")
                .to_owned();
            Some(("Git diff", FILE_DIFF, target, None))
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
    tool_call_summary_with(call, str::to_owned)
}

fn tool_call_summary_with(
    call: &ToolCall,
    mut format_agent: impl FnMut(&str) -> String,
) -> Option<ToolCallSummary> {
    let value = serde_json::from_str::<serde_json::Value>(&call.arguments).ok()?;
    let trimmed = |key: &str| {
        value[key]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let short_ref = |raw: &str| -> String {
        if raw.len() > 12 {
            let end = raw.floor_char_boundary(12);
            format!("{}…", &raw[..end])
        } else {
            raw.to_owned()
        }
    };
    match call.name.as_str() {
        "execute_command" => {
            let raw = command_text_from_value(&value)?;
            let primary = compact_inline_text(&raw)?;
            let tip = raw.trim().to_owned();
            Some(ToolCallSummary {
                primary,
                tooltip: (!tip.is_empty()).then_some(tip),
                context: non_root_path(&value),
                is_command: true,
            })
        }
        "bg_process" => {
            let action = trimmed("action")?;
            let (primary, tooltip, context) = match action.as_str() {
                "start" => {
                    let cmd = command_text_from_value(&value);
                    let inline = cmd.as_deref().and_then(compact_inline_text);
                    let primary = match inline {
                        Some(c) => format!("start {c}"),
                        None => "start".into(),
                    };
                    (primary, cmd, non_root_path(&value))
                }
                "logs" => {
                    let id = trimmed("session_id").unwrap_or_else(|| "?".into());
                    let stream = trimmed("stream");
                    let pattern = trimmed("pattern");
                    let primary = match stream {
                        Some(s) => format!("logs {id} ({s})"),
                        None => format!("logs {id}"),
                    };
                    let ctx = pattern.map(|p| format!("matching {p}"));
                    (primary, trimmed("session_id"), ctx)
                }
                "write" => {
                    let id = trimmed("session_id").unwrap_or_else(|| "?".into());
                    let input = value["input"].as_str().and_then(compact_inline_text);
                    let primary = match input {
                        Some(text) => format!("write {id}: {text}"),
                        None => format!("write {id}"),
                    };
                    (primary, trimmed("input"), None)
                }
                "stop" => {
                    let id = trimmed("session_id").unwrap_or_else(|| "?".into());
                    (format!("stop {id}"), None, None)
                }
                "port_owner" => {
                    let port = value["port"].as_u64();
                    let primary = match port {
                        Some(p) => format!("port :{p}"),
                        None => "port_owner".into(),
                    };
                    (primary, None, None)
                }
                "list" => ("list".into(), None, None),
                other => (other.to_owned(), None, trimmed("session_id")),
            };
            Some(ToolCallSummary {
                primary,
                tooltip,
                context,
                is_command: true,
            })
        }
        "wait_for" => {
            let kind = trimmed("kind")?;
            let (primary, context) = match kind.as_str() {
                "port" => {
                    let host = trimmed("host");
                    let port = value["port"].as_u64();
                    let target = match (host, port) {
                        (Some(h), Some(p)) => format!("port {h}:{p}"),
                        (None, Some(p)) => format!("port :{p}"),
                        _ => "port".into(),
                    };
                    (target, trimmed("session_id").map(|s| format!("bg {s}")))
                }
                "http" => {
                    let url = trimmed("url").unwrap_or_default();
                    let status = value["expected_status"]
                        .as_u64()
                        .map(|s| format!("expect {s}"));
                    let primary = if url.is_empty() {
                        "http".into()
                    } else {
                        format!("http {url}")
                    };
                    (primary, status)
                }
                "sleep" => {
                    let target = value["duration_ms"]
                        .as_u64()
                        .map(|ms| format!("sleep {ms}ms"))
                        .unwrap_or_else(|| "sleep".into());
                    (target, None)
                }
                other => (other.to_owned(), None),
            };
            Some(ToolCallSummary {
                primary,
                tooltip: trimmed("url"),
                context,
                is_command: true,
            })
        }
        optimal_core::browser::OBSERVE | optimal_core::browser::ACT => {
            let action = trimmed("action")
                .unwrap_or_else(|| "observe".into())
                .replace('_', " ");
            let site = trimmed("url").and_then(|url| optimal_core::browser::origin(&url));
            Some(ToolCallSummary {
                primary: action,
                tooltip: site.clone(),
                context: site.or_else(|| {
                    value["ref"]
                        .as_u64()
                        .map(|index| format!("element {index}"))
                }),
                is_command: false,
            })
        }
        "http_request" => {
            let method = trimmed("method")
                .map(|m| m.to_ascii_uppercase())
                .unwrap_or_else(|| "GET".into());
            let url = trimmed("url")?;
            Some(ToolCallSummary {
                primary: format!("{method} {url}"),
                tooltip: Some(url),
                context: trimmed("body_file").map(|f| format!("body {f}")),
                is_command: true,
            })
        }
        "batch_file_ops" => {
            let ops = value["operations"].as_array()?;
            let count = ops.len();
            let paths: Vec<String> = ops
                .iter()
                .filter_map(|op| op["path"].as_str().map(str::trim).filter(|s| !s.is_empty()))
                .map(|p| crate::app::run_summary::split_dir_and_name(p).1.to_owned())
                .collect();
            let first = paths.first().cloned();
            let primary = match (count, first) {
                (0, _) => "0 ops".into(),
                (1, Some(name)) => format!("1 file ({name})"),
                (n, Some(name)) => format!("{n} files ({name}, +{})", n - 1),
                (n, None) => format!("{n} ops"),
            };
            let tooltip = (!paths.is_empty()).then(|| paths.join("\n"));
            Some(ToolCallSummary {
                primary,
                tooltip,
                context: None,
                is_command: false,
            })
        }
        "read_command_output" => {
            let id = trimmed("output_ref").or_else(|| trimmed("command_id"))?;
            let stream = trimmed("stream");
            let pattern = trimmed("pattern");
            let primary = match stream {
                Some(s) => format!("{s} #{}", short_ref(&id)),
                None => format!("#{}", short_ref(&id)),
            };
            Some(ToolCallSummary {
                primary,
                tooltip: Some(id),
                context: pattern.map(|p| format!("matching {p}")),
                is_command: true,
            })
        }
        "read_tool_output" => {
            let reference = trimmed("output_ref")?;
            let offset = value["offset"]
                .as_u64()
                .filter(|&n| n > 0)
                .map(|n| format!("@{n}"));
            Some(ToolCallSummary {
                primary: format!("#{}", short_ref(&reference)),
                tooltip: Some(reference),
                context: offset,
                is_command: true,
            })
        }
        "read_compacted_record" => {
            let id = trimmed("id")?;
            Some(ToolCallSummary {
                primary: id,
                tooltip: None,
                context: value["offset"]
                    .as_u64()
                    .filter(|&n| n > 0)
                    .map(|n| format!("@{n}")),
                is_command: true,
            })
        }
        "search_compacted_history" => {
            let query = trimmed("query").and_then(|q| compact_inline_text(&q))?;
            Some(ToolCallSummary {
                primary: query,
                tooltip: None,
                context: None,
                is_command: false,
            })
        }
        "generate_image" | "generate_video" => {
            let prompt = trimmed("prompt").and_then(|p| compact_inline_text(&p))?;
            Some(ToolCallSummary {
                primary: prompt,
                tooltip: trimmed("prompt"),
                context: trimmed("model"),
                is_command: false,
            })
        }
        "subagent" => {
            let names = trimmed("agent")
                .map(|name| format_agent(&name))
                .or_else(|| {
                    value["agents"].as_array().map(|names| {
                        names
                            .iter()
                            .filter_map(|n| n.as_str())
                            .map(&mut format_agent)
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                });
            let message = trimmed("message");
            Some(ToolCallSummary {
                primary: [Some(trimmed("action")?), names]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" · "),
                context: message.as_deref().and_then(compact_inline_text),
                tooltip: message,
                is_command: false,
            })
        }
        "manage_tasks" => {
            let action = trimmed("action")?;
            Some(ToolCallSummary {
                primary: action,
                tooltip: None,
                context: None,
                is_command: false,
            })
        }
        "submit_plan" => {
            let title = trimmed("title")?;
            Some(ToolCallSummary {
                primary: title,
                tooltip: None,
                context: None,
                is_command: false,
            })
        }
        "search" => {
            let pattern = value["pattern"]
                .as_str()
                .or_else(|| value["query"].as_str())
                .and_then(compact_inline_text);
            let primary = pattern.clone().or_else(|| non_root_path(&value))?;
            let context = pattern.and(non_root_path(&value));
            Some(ToolCallSummary {
                primary,
                tooltip: None,
                context,
                is_command: false,
            })
        }
        _ => non_root_path(&value).map(|path| ToolCallSummary {
            primary: path,
            tooltip: None,
            context: None,
            is_command: false,
        }),
    }
}

pub(crate) fn tool_call_row_interactive(
    call: &ToolCall,
    summary: Option<ToolCallSummary>,
    failed: bool,
    entity: &Entity<Desktop>,
    item: &TranscriptItem,
) -> impl IntoElement {
    div().w_full().min_w_0().flex().items_center().child(
        tool_call_row_inner(call, summary, failed)
            .id(SharedString::from(format!("tool-row-{}", call.id)))
            .cursor_pointer()
            .rounded(px(6.))
            .hover(|style| style.bg(rgba(NAV_HOVER)))
            .on_click(open_tool_detail(entity, item)),
    )
}

#[allow(dead_code)]
pub(crate) fn tool_call_row(call: &ToolCall) -> Div {
    tool_call_row_inner(call, tool_call_summary(call), false)
}

fn tool_call_row_inner(call: &ToolCall, summary: Option<ToolCallSummary>, failed: bool) -> Div {
    let call_id = call.id.clone();
    let label = match call.name.as_str() {
        "bg_process" => "bg".to_owned(),
        "wait_for" => "wait".to_owned(),
        "http_request" => "http".to_owned(),
        optimal_core::browser::OBSERVE | optimal_core::browser::ACT => "browser".to_owned(),
        "batch_file_ops" => "batch edit".to_owned(),
        "read_command_output" => "read output".to_owned(),
        other => other.replace('_', " "),
    };
    let icon_path = match call.name.as_str() {
        "http_request" | optimal_core::browser::OBSERVE | optimal_core::browser::ACT => GLOBE,
        "batch_file_ops" => FILE,
        "generate_image" | "generate_video" | "subagent" => SPARKLES,
        "manage_tasks" | "submit_plan" => PLAN_ICON,
        "read_compacted_record" | "search_compacted_history" | "read_tool_output" => INFO,
        _ => TERMINAL,
    };
    div()
        .flex()
        .items_center()
        .gap_2()
        .min_h(px(26.))
        .px(px(6.))
        .py(px(3.))
        .min_w_0()
        .max_w_full()
        .text_color(rgb(if failed { DANGER } else { DIM }))
        .child(icon(icon_path, 12.).flex_none())
        .child(
            div()
                .flex_none()
                .typography(TypographyRole::ToolLabel)
                .text_color(rgb(if failed { DANGER } else { MUTED }))
                .child(label),
        )
        .when_some(summary, |line, summary| {
            let pill = div()
                .id(SharedString::from(format!("tool-call-{call_id}")))
                .min_w_0()
                .truncate()
                .px(px(6.))
                .py(px(1.))
                .rounded(px(4.))
                .bg(rgba(CARD))
                .typography(if summary.is_command {
                    TypographyRole::ToolCommand
                } else {
                    TypographyRole::ToolFileName
                })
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
                    line.child(muted(context).min_w_0().truncate())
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
        self.composer_model_popover_open = false;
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
    fn desktop_read_summary_omits_values_and_shows_privacy_and_limits() {
        let result = serde_json::json!({"result":{"total":78,"returned":2,"redacted":1,"truncated":true,"controls":{"5":{"label":"fixture"}}}});
        assert_eq!(
            window_counts(&result).as_deref(),
            Some("2 of 78 rows · 1 private · Truncated")
        );
        assert!(window_counts(&serde_json::json!({"result":{"effect":"confirmed"}})).is_none());
        let args = serde_json::json!({"server":"open-computer-use","tool":"type_text","arguments":{"position":"end"}});
        assert_eq!(
            compact_discovery_summary(&call("mcp_call", &args.to_string()), Some(&args))
                .unwrap()
                .2,
            "Append text"
        );
    }

    #[test]
    fn a_window_with_only_browser_chrome_reports_the_missing_page() {
        let result =
            serde_json::json!({"result":{"total":25,"returned":1,"web_content_observed":false}});
        assert_eq!(
            window_counts(&result).as_deref(),
            Some("1 of 25 rows · Page not observed")
        );
    }

    #[test]
    fn browser_rows_distinguish_unverified_input_and_lost_receipts() {
        let click = call(optimal_core::browser::ACT, r#"{"action":"click","ref":1}"#);
        for (result, label) in [
            (serde_json::json!({"status":"success","result":{}}), "click"),
            (
                serde_json::json!({"status":"applied","result":{"verified":false}}),
                "click · Unverified",
            ),
            (
                serde_json::json!({"status":"outcome_unknown"}),
                "click · Outcome unknown",
            ),
        ] {
            assert_eq!(
                action_summary(&click, tool_call_summary(&click), Some(&result))
                    .unwrap()
                    .primary,
                label
            );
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

        let output_ref = tool_call_summary(&call(
            "read_command_output",
            r#"{"output_ref":"abc123def4567890","stream":"stdout","pattern":"ERROR"}"#,
        ))
        .unwrap();
        assert_eq!(output_ref.primary, "stdout #abc123def456…");
        assert_eq!(output_ref.context.as_deref(), Some("matching ERROR"));
        assert!(output_ref.is_command);

        let search_pattern =
            tool_call_summary(&call("search", r#"{"pattern":"fn main","path":"src"}"#)).unwrap();
        assert_eq!(search_pattern.primary, "fn main");
        assert_eq!(search_pattern.context.as_deref(), Some("src"));

        let bg_start = tool_call_summary(&call(
            "bg_process",
            r#"{"action":"start","command":"npm run dev","path":"web"}"#,
        ))
        .unwrap();
        assert_eq!(bg_start.primary, "start npm run dev");
        assert_eq!(bg_start.context.as_deref(), Some("web"));

        let bg_logs = tool_call_summary(&call(
            "bg_process",
            r#"{"action":"logs","session_id":"srv-1","stream":"stderr"}"#,
        ))
        .unwrap();
        assert_eq!(bg_logs.primary, "logs srv-1 (stderr)");

        let bg_stop = tool_call_summary(&call(
            "bg_process",
            r#"{"action":"stop","session_id":"srv-1"}"#,
        ))
        .unwrap();
        assert_eq!(bg_stop.primary, "stop srv-1");

        let bg_port = tool_call_summary(&call(
            "bg_process",
            r#"{"action":"port_owner","port":3000}"#,
        ))
        .unwrap();
        assert_eq!(bg_port.primary, "port :3000");

        let wait_port = tool_call_summary(&call(
            "wait_for",
            r#"{"kind":"port","host":"127.0.0.1","port":8080,"session_id":"api"}"#,
        ))
        .unwrap();
        assert_eq!(wait_port.primary, "port 127.0.0.1:8080");
        assert_eq!(wait_port.context.as_deref(), Some("bg api"));

        let wait_http = tool_call_summary(&call(
            "wait_for",
            r#"{"kind":"http","url":"http://localhost:3000/health","expected_status":200}"#,
        ))
        .unwrap();
        assert_eq!(wait_http.primary, "http http://localhost:3000/health");
        assert_eq!(wait_http.context.as_deref(), Some("expect 200"));

        let http = tool_call_summary(&call(
            "http_request",
            r#"{"method":"post","url":"https://example.com/api","body_file":"payload.json"}"#,
        ))
        .unwrap();
        assert_eq!(http.primary, "POST https://example.com/api");
        assert_eq!(http.context.as_deref(), Some("body payload.json"));

        let batch = tool_call_summary(&call(
            "batch_file_ops",
            r#"{"operations":[{"action":"edit","path":"src/a.rs"},{"action":"write","path":"src/b.rs"}]}"#,
        ))
        .unwrap();
        assert_eq!(batch.primary, "2 files (a.rs, +1)");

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

        assert_eq!(
            command_cwd_label("OPTIMAL", None),
            if cfg!(unix) {
                ".../OPTIMAL"
            } else {
                "...\\OPTIMAL"
            }
        );
        assert_eq!(
            command_cwd_label("OPTIMAL", Some("src/bin")),
            if cfg!(unix) {
                ".../OPTIMAL/src/bin"
            } else {
                "...\\OPTIMAL\\src\\bin"
            }
        );

        let argv_args =
            r#"{"shell":"argv","program":"dotnet","args":["build","My Overlay.csproj"]}"#;
        let expected = if cfg!(unix) {
            "dotnet build 'My Overlay.csproj'"
        } else {
            r#"dotnet build "My Overlay.csproj""#
        };
        assert_eq!(raw_command_text(argv_args).as_deref(), Some(expected));
        #[cfg(unix)]
        assert_eq!(
            raw_command_text(r#"{"program":"a b","args":["","$HOME","isn't"]}"#).as_deref(),
            Some(r#"'a b' '' '$HOME' 'isn'\''t'"#)
        );
        let argv_summary = tool_call_summary(&call("execute_command", argv_args)).unwrap();
        assert_eq!(argv_summary.primary, expected);
        assert!(argv_summary.is_command);

        let single_agent = tool_call_summary_with(
            &call("subagent", r#"{"action":"status","agent":"cmdprobe"}"#),
            |slug| match slug {
                "cmdprobe" => "Mira".into(),
                "bgprobe" => "Echo".into(),
                other => other.into(),
            },
        )
        .unwrap();
        assert_eq!(single_agent.primary, "status · Mira");

        let multi_agent = tool_call_summary_with(
            &call(
                "subagent",
                r#"{"action":"wait","agents":["cmdprobe","bgprobe"]}"#,
            ),
            |slug| match slug {
                "cmdprobe" => "Mira".into(),
                "bgprobe" => "Echo".into(),
                other => other.into(),
            },
        )
        .unwrap();
        assert_eq!(multi_agent.primary, "wait · Mira, Echo");
    }
}
