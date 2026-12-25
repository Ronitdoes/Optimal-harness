use crate::layout::*;
impl Desktop {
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

    pub(crate) fn pending_approvals_panel(&self, cx: &mut Context<Self>) -> Option<Div> {
        if let Some(id) = self.resumable_approval() {
            return Some(
                div()
                    .w_full()
                    .pb_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(muted(
                        "Decision saved. Resume the interrupted run to continue.",
                    ))
                    .child(
                        button(("resume-approval", id as usize), "Resume run")
                            .on_click(cx.listener(move |this, _, _, _| this.resume_approval(id))),
                    ),
            );
        }
        if self.transcript.pending.is_empty() {
            return None;
        }
        let desktop = cx.entity().downgrade();
        Some(div().w_full().pb_2().flex().flex_col().gap_2().children(
            self.transcript.pending.values().map(|approval| {
                let id = approval.id;
                let operation = &approval.operation;
                let execution = match operation.name() {
                    "execute_command" if cfg!(unix) => {
                        let mode = if operation.arguments().contains_key("program") {
                            "Direct program (argv)"
                        } else {
                            "/bin/sh"
                        };
                        let path = operation.arguments().get("path").and_then(|v| v.as_str()).unwrap_or(".");
                        let seconds = operation.arguments().get("timeout_seconds").and_then(|v| v.as_u64()).unwrap_or(60);
                        Some(format!("{mode} · Project directory {path:?} · {seconds}s limit. Runs as you, including outside the project. Optimal cannot undo command changes."))
                    }
                    "execute_command" => {
                        Some("Windows shell · Runs as your user with access to live files".to_owned())
                    }
                    "plan_scratch_run" => {
                        let path = operation
                            .arguments()
                            .get("path")
                            .and_then(|v| v.as_str())
                            .unwrap_or(".");
                        let seconds = operation
                            .arguments()
                            .get("timeout_seconds")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(240);
                        Some(format!(
                            "Plan-mode scratch command · Subdir {path:?} · {seconds}s limit · Starts in this session's plan-scratch folder inside Optimal's data directory (not the project workspace). Runs as you, can access files outside that folder, and cannot be undone."
                        ))
                    }
                    _ => None,
                };
                let arguments = serde_json::to_string_pretty(approval.operation.arguments())
                    .unwrap_or_default();
                div()
                    .p_1()
                    .rounded(px(17.))
                    .shadow_sm()
                    .bg(rgba(PANEL))
                    .border_1()
                    .border_color(rgba(LINE))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .px_2().pt_1()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(rgb(TEXT))
                            .child(format!("Allow {}?", approval.operation.name())),
                    )
                    .when_some(execution, |card, label| card.child(div().px_2().child(muted(label))))
                    .child(
                        div()
                            .id(("approval-arguments", id as usize))
                            .max_h(px(160.))
                            .overflow_y_scroll()
                            .child(code_view::output(
                                SharedString::from(format!("approval-{id}")),
                                "Arguments",
                                &arguments,
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .px_1().pb_1()
                            .justify_end()
                            .gap_2()
                            .child(
                                button(("allow", id as usize), "Allow").on_click(resolve_approval(
                                    desktop.clone(),
                                    id,
                                    Decision::Allow,
                                )),
                            )
                            .child(
                                button(("deny", id as usize), "Deny").ghost().on_click(resolve_approval(
                                    desktop.clone(),
                                    id,
                                    Decision::Deny,
                                )),
                            ),
                    )
            }),
        ))
    }
}
pub(crate) fn resolve_approval(
    desktop: gpui_kit::WeakEntity<Desktop>,
    id: i64,
    decision: Decision,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) {
    move |_, _, app| {
        let _ = desktop.update(app, |this, _| this.resolve(id, decision));
    }
}
