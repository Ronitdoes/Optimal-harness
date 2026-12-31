use crate::layout::*;
impl Desktop {
    pub(crate) fn subagent_panel(&self, cx: &mut Context<Self>) -> Option<Div> {
        let entries =
            crate::features::subagents::active_subagent_pill_entries(self.subagent_entries());
        if entries.is_empty() {
            return None;
        }
        let key = self.selected.clone()?;
        let running_names: Vec<String> = entries
            .iter()
            .map(|entry| entry.display_name.clone())
            .collect();
        let pill_label = crate::features::subagents::format_running_summary(&running_names);
        let pill_icons: Vec<_> = entries.iter().take(3).map(|entry| entry.identity).collect();
        let popover_open = self.subagent_popover_open;
        let provider = self.provider.clone();
        Some(
            div()
                .relative()
                .flex_none()
                .when(popover_open, |wrap| {
                    wrap.child(
                        div()
                            .id("subagent-popover")
                            .absolute()
                            .bottom(px(42.))
                            .left_0()
                            .w(px(400.))
                            .max_h(px(260.))
                            .overflow_y_scroll()
                            .p_1()
                            .rounded(px(12.))
                            .bg(rgba(PANEL))
                            .border_1()
                            .border_color(rgba(LINE))
                            .shadow_sm()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .children(entries.iter().enumerate().map(|(ix, entry)| {
                                let name = entry.name.clone();
                                let display_name = entry.display_name.clone();
                                let persona = entry.identity;
                                let live_id = entry.live_id;
                                let parent_key = key.clone();
                                let model_label = self.model_display_name(&provider, &entry.model);
                                let status_text = entry
                                    .tool
                                    .clone()
                                    .unwrap_or_else(|| entry.status_label.clone());
                                div()
                                    .id(("subagent-popover-row", ix))
                                    .w_full()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .px(px(8.))
                                    .py(px(6.))
                                    .rounded(px(8.))
                                    .cursor_pointer()
                                    .hover(|style| style.bg(rgba(NAV_HOVER)))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.subagent_popover_open = false;
                                        this.open_subagent_by_name(&name, window, cx);
                                    }))
                                    .child(crate::features::subagents::persona_icon(persona, 14.))
                                    .child(
                                        div()
                                            .flex_none()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(TEXT))
                                            .child(display_name),
                                    )
                                    .child(muted(status_text).flex_none().text_size(px(12.)))
                                    .child(
                                        muted(model_label)
                                            .min_w_0()
                                            .flex_1()
                                            .truncate()
                                            .text_size(px(12.)),
                                    )
                                    .when_some(live_id, |row, id| {
                                        row.child(
                                            button(("stop-subagent", id as usize), "Stop")
                                                .ghost()
                                                .xsmall()
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.send(
                                                        Request::StopSubagent {
                                                            key: parent_key.clone(),
                                                            id,
                                                        },
                                                        Reply::Control(parent_key.clone()),
                                                    );
                                                })),
                                        )
                                    })
                            })),
                    )
                })
                .child(
                    div()
                        .id("subagent-pill")
                        .cursor_pointer()
                        .max_w_full()
                        .flex()
                        .items_center()
                        .gap(px(9.))
                        .h(px(34.))
                        .px(px(12.))
                        .rounded(px(11.))
                        .bg(rgba(if popover_open { HOVER } else { CARD }))
                        .border_1()
                        .border_color(rgba(LINE))
                        .shadow_sm()
                        .hover(|style| style.bg(rgba(HOVER)))
                        .active(|style| style.bg(rgba(PRESSED)))
                        .aria_expanded(popover_open)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.subagent_popover_open = !this.subagent_popover_open;
                            cx.notify();
                        }))
                        .child(
                            div()
                                .flex_none()
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .children(pill_icons.into_iter().map(|persona| {
                                    crate::features::subagents::persona_icon(persona, 14.)
                                })),
                        )
                        .child(
                            div()
                                .text_size(px(13.5))
                                .line_height(px(18.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(TEXT))
                                .child(pill_label),
                        ),
                ),
        )
    }

    pub(crate) fn resumable_approval(&self) -> Option<i64> {
        let (id, _) = self.transcript.latest_decision?;
        (self.transcript.synced()
            && self.transcript.pending.is_empty()
            && !self.transcript.activity.active
            && self.transcript.durable_status.as_deref()
                == Some(optimal_runtime::protocol::desktop::APPROVAL_CONTINUATION_STATUS))
        .then_some(id)
    }

    pub(crate) fn resume_approval(&self, id: i64) {
        if self.resumable_approval() == Some(id)
            && let Some(key) = self.selected.clone()
        {
            self.send(
                Request::ResumeApprovalRun {
                    key: key.clone(),
                    approval_id: id,
                },
                Reply::Control(key),
            );
        }
    }

    pub(crate) fn pending_approval_list(
        &self,
    ) -> Vec<(Option<&str>, &optimal_runtime::protocol::desktop::Approval)> {
        self.transcript
            .pending
            .values()
            .map(|a| (None, a))
            .chain(self.transcript.activity.subagents.iter().flat_map(|child| {
                child
                    .approvals
                    .iter()
                    .map(move |a| (Some(child.name.as_str()), a))
            }))
            .collect()
    }

    pub(crate) fn has_composer_approval(&self) -> bool {
        self.resumable_approval().is_some()
            || !self.transcript.pending.is_empty()
            || self
                .transcript
                .activity
                .subagents
                .iter()
                .any(|child| !child.approvals.is_empty())
    }

    pub(crate) fn is_active_approval_expanded(&self) -> bool {
        let Some(expanded) = self.expanded_approval else {
            return false;
        };
        let items = self.pending_approval_list();
        items
            .get(
                self.active_approval_index
                    .min(items.len().saturating_sub(1)),
            )
            .is_some_and(|(_, approval)| approval.id == expanded)
    }

    pub(crate) fn composer_approval_header(
        &self,
        details_progress: f32,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if let Some(id) = self.resumable_approval() {
            return Some(
                div()
                    .w_full()
                    .min_h(px(34.))
                    .px_2()
                    .py_1()
                    .rounded(px(12.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(icon(INFO, 14.).text_color(rgb(GOLD)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.5))
                            .text_color(rgb(MUTED))
                            .child("Decision saved · Resume the interrupted run to continue"),
                    )
                    .child(
                        button(("resume-approval", id as usize), "Resume run")
                            .primary()
                            .xsmall()
                            .on_click(cx.listener(move |this, _, _, _| this.resume_approval(id))),
                    ),
            );
        }
        let items = self.pending_approval_list();
        if items.is_empty() {
            return None;
        }
        let count = items.len();
        let index = self.active_approval_index.min(count - 1);
        let (agent, approval) = items[index];
        let id = approval.id;
        let operation = &approval.operation;
        let (glyph, target, execution) = approval_summary(operation.name(), operation.arguments());
        let arguments = serde_json::to_string_pretty(operation.arguments()).unwrap_or_default();
        let expanded = self.expanded_approval == Some(id);
        let details_progress = if expanded {
            details_progress.max(0.01)
        } else {
            details_progress
        };
        let show_drawer = expanded || details_progress > 0.001;
        let desktop = cx.entity().downgrade();
        let copy_args = arguments.clone();
        let copy_id = id;
        let agent_label = agent.map(|name| {
            let (persona, display_name) = self.subagent_identity(name);
            (persona, display_name)
        });
        let heights = self.motion.question_heights();
        let measured = self.motion.composer_height(&MotionKey::ApprovalDetails(id));
        let drawer = div()
            .w_full()
            .pt_2()
            .pb_1()
            .px_2()
            .border_t_1()
            .border_color(rgba(LINE))
            .flex()
            .flex_col()
            .gap(px(6.))
            .when_some(execution, |body, label| {
                body.child(
                    div()
                        .text_size(px(12.))
                        .line_height(px(17.))
                        .text_color(rgb(MUTED))
                        .child(label),
                )
            })
            .child(
                div()
                    .relative()
                    .w_full()
                    .rounded(px(10.))
                    .border_1()
                    .border_color(rgba(LINE))
                    .bg(rgba(COMPOSER))
                    .child(
                        div()
                            .id(("approval-arguments", id as usize))
                            .w_full()
                            .max_h(px(140.))
                            .overflow_y_scroll()
                            .p_2()
                            .pr(px(34.))
                            .with_typography_family(FontFamily::Mono)
                            .text_size(px(12.))
                            .line_height(px(17.))
                            .text_color(rgb(TEXT))
                            .child(arguments),
                    )
                    .child(
                        div().absolute().top(px(5.)).right(px(5.)).child(
                            icon_button(
                                ("copy-approval-args", copy_id as usize),
                                COPY,
                                "Copy arguments",
                            )
                            .xsmall()
                            .rounded_full()
                            .on_click(move |_, _, app| {
                                app.write_to_clipboard(gpui_kit::ClipboardItem::new_string(
                                    copy_args.clone(),
                                ));
                            }),
                        ),
                    ),
            );
        Some(
            div()
                .w_full()
                .rounded(px(12.))
                .flex()
                .flex_col()
                .child(
                    div()
                        .w_full()
                        .min_h(px(34.))
                        .px_2()
                        .py_1()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .id(("toggle-approval-row", id as usize))
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .cursor_pointer()
                                .rounded(px(8.))
                                .px_1()
                                .py(px(2.))
                                .hover(|style| style.bg(rgba(NAV_HOVER)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.expanded_approval = if this.expanded_approval == Some(id) {
                                        None
                                    } else {
                                        Some(id)
                                    };
                                    cx.notify();
                                }))
                                .child(if let Some((persona, _)) = &agent_label {
                                    crate::features::subagents::persona_icon(*persona, 13.)
                                } else {
                                    icon(glyph, 13.).text_color(rgb(GOLD))
                                })
                                .when_some(agent_label, |row, (_, display_name)| {
                                    row.child(
                                        div()
                                            .flex_none()
                                            .text_size(px(12.))
                                            .text_color(rgb(DIM))
                                            .child(format!("{display_name} ·")),
                                    )
                                })
                                .child(
                                    div()
                                        .flex_none()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(TEXT))
                                        .child(operation.name().to_owned()),
                                )
                                .when(!target.is_empty(), |row| {
                                    row.child(
                                        div()
                                            .flex_none()
                                            .text_size(px(12.))
                                            .text_color(rgb(DIM))
                                            .child("·"),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .with_typography_family(FontFamily::Mono)
                                            .text_size(px(12.))
                                            .text_color(rgb(MUTED))
                                            .child(target),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex_none()
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .when(count > 1, |controls| {
                                    controls
                                        .child(
                                            button(("approval-prev", id as usize), "‹")
                                                .ghost()
                                                .xsmall()
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    let next = if index == 0 {
                                                        count - 1
                                                    } else {
                                                        index - 1
                                                    };
                                                    this.active_approval_index = next;
                                                    this.expanded_approval = None;
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.5))
                                                .text_color(rgb(DIM))
                                                .px(px(2.))
                                                .child(format!("{}/{count}", index + 1)),
                                        )
                                        .child(
                                            button(("approval-next", id as usize), "›")
                                                .ghost()
                                                .xsmall()
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.active_approval_index =
                                                        (index + 1) % count;
                                                    this.expanded_approval = None;
                                                    cx.notify();
                                                })),
                                        )
                                })
                                .child(
                                    div()
                                        .id(("toggle-approval-details", id as usize))
                                        .size(px(24.))
                                        .flex_none()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .rounded(px(6.))
                                        .cursor_pointer()
                                        .hover(|style| style.bg(rgba(NAV_HOVER)))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.expanded_approval =
                                                if this.expanded_approval == Some(id) {
                                                    None
                                                } else {
                                                    Some(id)
                                                };
                                            cx.notify();
                                        }))
                                        .child(rotating_chevron(13., details_progress, MUTED)),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex_none()
                        .w_full()
                        .px_2()
                        .py_1p5()
                        .border_t_1()
                        .border_color(rgba(LINE))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.))
                                .text_color(rgb(MUTED))
                                .child(if compact {
                                    "Approve?"
                                } else {
                                    "Needs your approval"
                                }),
                        )
                        .child(
                            div()
                                .flex_none()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    button(("deny", id as usize), "Deny")
                                        .secondary()
                                        .min_w(px(86.))
                                        .px_4()
                                        .on_click(resolve_approval(
                                            desktop.clone(),
                                            id,
                                            Decision::Deny,
                                        )),
                                )
                                .child(
                                    button(("allow", id as usize), "Allow")
                                        .primary()
                                        .min_w(px(86.))
                                        .px_4()
                                        .on_click(resolve_approval(
                                            desktop.clone(),
                                            id,
                                            Decision::Allow,
                                        )),
                                ),
                        ),
                )
                .when(show_drawer, |container| {
                    container.child(collapsible(
                        drawer,
                        details_progress,
                        measured,
                        MotionKey::ApprovalDetails(id),
                        heights,
                    ))
                }),
        )
    }

    pub(crate) fn pending_approvals_panel(
        &self,
        details_progress: f32,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let bar = self.composer_approval_header(details_progress, false, cx)?;
        Some(
            div().w_full().pb_2().child(
                div()
                    .w_full()
                    .p_1()
                    .rounded(px(17.))
                    .shadow_sm()
                    .bg(rgba(PANEL))
                    .border_1()
                    .border_color(rgba(APPROVAL_BORDER))
                    .child(bar),
            ),
        )
    }
}

pub(crate) const APPROVAL_BORDER: u32 = 0x4e3e2dff;

fn compact_inline(text: &str, max_chars: usize) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    let mut chars = joined.chars();
    for ch in chars.by_ref().take(max_chars) {
        out.push(ch);
    }
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

pub(crate) fn approval_summary(
    name: &str,
    args: &serde_json::Map<String, serde_json::Value>,
) -> (&'static str, String, Option<String>) {
    match name {
        optimal_core::browser::OBSERVE => (
            "Browser",
            "Inspect the current tab and continue on its site for this run".into(),
            None,
        ),
        optimal_core::browser::ACT => {
            let action = args
                .get("action")
                .and_then(|v| v.as_str())
                .unwrap_or("action");
            let target = match action {
                "navigate" | "new_tab" => args
                    .get("url")
                    .and_then(|v| v.as_str())
                    .map(|url| compact_inline(url, 84))
                    .unwrap_or_else(|| action.to_owned()),
                "switch_tab" | "close_tab" => args
                    .get("tab_id")
                    .and_then(|v| v.as_u64())
                    .map(|id| format!("{action} · tab {id}"))
                    .unwrap_or_else(|| action.to_owned()),
                "click" | "hover" | "type" => args
                    .get("ref")
                    .and_then(|v| v.as_u64())
                    .map(|r| format!("{action} · ref {r}"))
                    .unwrap_or_else(|| action.to_owned()),
                "press_key" => {
                    let key = args.get("key").and_then(|v| v.as_str()).unwrap_or("");
                    if key.is_empty() {
                        action.to_owned()
                    } else {
                        format!("key {key}")
                    }
                }
                "scroll" => args
                    .get("direction")
                    .and_then(|v| v.as_str())
                    .map(|dir| format!("scroll {dir}"))
                    .unwrap_or_else(|| action.to_owned()),
                "wait_for" => args
                    .get("text")
                    .and_then(|v| v.as_str())
                    .map(|text| format!("wait · {}", compact_inline(text, 48)))
                    .unwrap_or_else(|| action.to_owned()),
                _ => action.to_owned(),
            };
            let explanation = args
                .get("url")
                .and_then(|v| v.as_str())
                .and_then(optimal_core::browser::origin)
                .map(|site| {
                    format!(
                        "Allow the agent to read, click, type and submit forms on {site} for this run? Page text goes to the model and chat history. Vision models can request screenshots. Stop ends agent access."
                    )
                });
            (GLOBE, target, explanation)
        }
        "mcp_list_tools" | "mcp_call" => {
            let server = args
                .get("server")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            if server == optimal_core::tools::COMPUTER_USE_SERVER {
                let tool = args
                    .get("tool")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Discover tools");
                let input = args.get("arguments");
                if tool == "open_app"
                    && let Some(name) = input.and_then(|args| args["app"].as_str())
                {
                    return (GLOBE, format!("Open {name}"), Some(
                        "Open this installed app on your desktop. It may restore previous windows and stays open when the task ends. Typing and clicks require separate approval.".into()
                    ));
                }
                let app = input
                    .and_then(|v| v["app"].as_str())
                    .map(|app| compact_inline(app, 56));
                let mut target = app.map_or_else(
                    || format!("Computer use · {tool}"),
                    |app| format!("{app} · {tool}"),
                );
                if let Some(id) = input.and_then(|args| args["window_id"].as_u64()) {
                    target.push_str(&format!(" · window {id}"));
                }
                let note = if name == "mcp_list_tools" {
                    "List the available Computer Use tools. Each desktop observation and action needs separate approval."
                } else if tool == "type_text" && input.is_some_and(|v| v["position"] == "end") {
                    "Append text by replacing this field with its checked current value plus the new text. The result goes to the model and chat history."
                } else if input.is_some_and(|v| v["include_screenshot"] == true) {
                    "Share window text and a screenshot with the model. Text stays in chat history. The image stays out of the local journal."
                } else {
                    "Allow this operation on your live desktop. It may change app data. Arguments and returned text go to the model and chat history. Review Details before approving."
                };
                return (GLOBE, target, Some(note.into()));
            }
            if let Some(tool) = args.get("tool").and_then(|v| v.as_str()) {
                (GLOBE, format!("{server} · {tool}"), Some("Start or contact this MCP server and send the arguments shown in Details. The tool can change files or external data.".into()))
            } else {
                (GLOBE, format!("Discover tools · {server}"), Some("Start the local program or contact the remote server configured in your profile’s mcp.json. Review its configuration before approving.".into()))
            }
        }
        "execute_command" => {
            let target = args
                .get("command")
                .and_then(|v| v.as_str())
                .map(|cmd| compact_inline(cmd, 84))
                .or_else(|| {
                    let program = args.get("program").and_then(|v| v.as_str())?;
                    let extra = args
                        .get("args")
                        .and_then(|v| v.as_array())
                        .map(|items| {
                            items
                                .iter()
                                .filter_map(|v| v.as_str())
                                .collect::<Vec<_>>()
                                .join(" ")
                        })
                        .unwrap_or_default();
                    let line = if extra.is_empty() {
                        program.to_owned()
                    } else {
                        format!("{program} {extra}")
                    };
                    Some(compact_inline(&line, 84))
                })
                .unwrap_or_default();
            let explanation = if cfg!(unix) {
                let mode = if args.contains_key("program") {
                    "Direct program (argv)"
                } else {
                    "/bin/sh"
                };
                let path = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
                let seconds = args
                    .get("timeout_seconds")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(60);
                Some(format!(
                    "{mode} · Project directory {path:?} · {seconds}s limit. Runs as you, including outside the project. Optimal cannot undo command changes."
                ))
            } else {
                Some("Windows shell · Runs as your user with access to live files.".to_owned())
            };
            (TERMINAL, target, explanation)
        }
        "plan_scratch_run" => {
            let target = args
                .get("command")
                .and_then(|v| v.as_str())
                .map(|cmd| compact_inline(cmd, 84))
                .unwrap_or_default();
            let path = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
            let seconds = args
                .get("timeout_seconds")
                .and_then(|v| v.as_u64())
                .unwrap_or(240);
            let explanation = Some(format!(
                "Plan-mode scratch command · Subdir {path:?} · {seconds}s limit · Starts in this session's plan-scratch folder inside Optimal's data directory (not the project workspace). Runs as you, can access files outside that folder, and cannot be undone."
            ));
            (TERMINAL, target, explanation)
        }
        other => {
            let glyph =
                if other.contains("file") || other.contains("patch") || other.contains("edit") {
                    FILE_DIFF
                } else {
                    SHIELD
                };
            let target = args
                .get("path")
                .or_else(|| args.get("url"))
                .or_else(|| args.get("query"))
                .and_then(|v| v.as_str())
                .map(|value| compact_inline(value, 84))
                .unwrap_or_default();
            (glyph, target, None)
        }
    }
}

pub(crate) fn resolve_approval(
    desktop: gpui_kit::WeakEntity<Desktop>,
    id: i64,
    decision: Decision,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) {
    move |_, _, app| {
        let _ = desktop.update(app, |this, _| {
            if this.expanded_approval == Some(id) {
                this.expanded_approval = None;
            }
            this.resolve(id, decision);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn app_launch_approval_names_the_app_and_its_lifetime() {
        let args =
            json!({"server":"open-computer-use","tool":"open_app","arguments":{"app":"Notepad"}});
        let (_, target, note) = approval_summary("mcp_call", args.as_object().unwrap());
        assert_eq!(target, "Open Notepad");
        assert!(note.unwrap().contains("stays open"));
    }

    #[test]
    fn computer_use_approval_names_the_target_and_discloses_image_sharing() {
        let args = json!({"server":"open-computer-use","tool":"type_text","arguments":{"app":"Fixture","window_id":357}});
        let (_, target, _) = approval_summary("mcp_call", args.as_object().unwrap());
        assert_eq!(target, "Fixture · type_text · window 357");
        let append = json!({"server":"open-computer-use","tool":"type_text","arguments":{"app":"Fixture","window_id":357,"position":"end"}});
        let (_, _, note) = approval_summary("mcp_call", append.as_object().unwrap());
        assert!(note.unwrap().contains("Append text by replacing"));
        let args = json!({"server":"open-computer-use","tool":"get_app_state","arguments":{"app":"Fixture","include_screenshot":true}});
        let (_, target, note) = approval_summary("mcp_call", args.as_object().unwrap());
        assert_eq!(target, "Fixture · get_app_state");
        assert!(note.unwrap().contains("screenshot"));
    }

    #[test]
    fn approval_summary_formats_browser_command_and_file_targets() {
        let nav = json!({"action":"navigate","url":"https://github.com/trending"});
        let (glyph, target, note) =
            approval_summary(optimal_core::browser::ACT, nav.as_object().unwrap());
        assert_eq!(glyph, GLOBE);
        assert_eq!(target, "https://github.com/trending");
        assert!(note.unwrap().contains("https://github.com"));

        let tab = json!({"action":"switch_tab","tab_id":3});
        let (_, tab_target, tab_note) =
            approval_summary(optimal_core::browser::ACT, tab.as_object().unwrap());
        assert_eq!(tab_target, "switch_tab · tab 3");
        assert!(tab_note.is_none());

        let cmd = json!({"command":"cargo   test   --locked"});
        let (cmd_glyph, cmd_target, cmd_note) =
            approval_summary("execute_command", cmd.as_object().unwrap());
        assert_eq!(cmd_glyph, TERMINAL);
        assert_eq!(cmd_target, "cargo test --locked");
        assert!(cmd_note.is_some());

        let edit = json!({"path":"src/main.rs"});
        let (file_glyph, file_target, file_note) =
            approval_summary("edit_file", edit.as_object().unwrap());
        assert_eq!(file_glyph, FILE_DIFF);
        assert_eq!(file_target, "src/main.rs");
        assert!(file_note.is_none());
    }
}
