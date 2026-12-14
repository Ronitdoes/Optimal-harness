use crate::layout::*;
impl Desktop {
    pub(crate) fn pending_approvals_panel(&self, cx: &mut Context<Self>) -> Option<Div> {
        if self.transcript.pending.is_empty() {
            return None;
        }
        let desktop = cx.entity().downgrade();
        Some(div().w_full().pb_2().flex().flex_col().gap_2().children(
            self.transcript.pending.values().map(|approval| {
                let id = approval.id;
                let operation = &approval.operation;
                let execution = match operation.name() {
                    "apply_patch" => {
                        Some("Isolated proposal test · Changes stay in a private copy")
                    }
                    "execute_command"
                        if operation
                            .arguments()
                            .get("use_preview")
                            .and_then(serde_json::Value::as_bool)
                            == Some(true) =>
                    {
                        Some("Isolated proposal test · Changes stay in a private copy")
                    }
                    "execute_command" => {
                        Some("Windows shell · Runs as your user with access to live files")
                    }
                    _ => None,
                };
                let arguments = serde_json::to_string_pretty(approval.operation.arguments())
                    .unwrap_or_default();
                div()
                    .p_3()
                    .rounded(px(9.))
                    .bg(rgba(WARNING_SURFACE))
                    .border_1()
                    .border_color(rgba(WARNING_BORDER))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(rgb(GOLD))
                            .child(format!("Approve {}", approval.operation.name())),
                    )
                    .when_some(execution, |card, label| card.child(muted(label)))
                    .child(
                        div()
                            .max_h(px(160.))
                            .overflow_hidden()
                            .child(code_view::output(
                                SharedString::from(format!("approval-{id}")),
                                "Arguments",
                                &arguments,
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                button(("allow", id as usize), "Allow").on_click(resolve_approval(
                                    desktop.clone(),
                                    id,
                                    Decision::Allow,
                                )),
                            )
                            .child(
                                button(("deny", id as usize), "Deny").on_click(resolve_approval(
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
