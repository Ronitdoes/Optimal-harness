use super::*;
use crate::app::{SessionKey, TranscriptItem};
use crate::rendering::status::state_label;
use optimal_core::agent::RunState;
use optimal_runtime::protocol::desktop::{AttachedPrompt, PromptAttachment};

#[derive(Clone, Debug)]
pub(crate) struct QueuedMessage {
    pub(crate) id: u64,
    pub(crate) prompt: AttachedPrompt,
    pub(crate) plan_mode: bool,
}

pub(crate) fn queue_can_auto_dispatch(desktop: &Desktop) -> bool {
    should_auto_dispatch_queued(
        desktop.transcript.activity.state,
        desktop.transcript.durable_status.as_deref(),
        !desktop.transcript.pending.is_empty(),
        desktop.has_pending_questions(),
        desktop.has_awaiting_plan(),
        desktop.prompt_locked(),
    )
}

pub(crate) fn can_steer_queued(item: &QueuedMessage) -> bool {
    !item.plan_mode && item.prompt.attachments.is_empty()
}

pub(crate) fn should_auto_dispatch_queued(
    state: Option<RunState>,
    durable_status: Option<&str>,
    has_pending_approvals: bool,
    has_pending_questions: bool,
    has_awaiting_plan: bool,
    prompt_locked: bool,
) -> bool {
    let completed = state == Some(RunState::Completed) || durable_status == Some("completed");
    completed
        && !has_pending_approvals
        && !has_pending_questions
        && !has_awaiting_plan
        && !prompt_locked
}

pub(crate) fn merge_queued_into_draft(
    mut item: QueuedMessage,
    existing_draft: &str,
) -> (String, Vec<PromptAttachment>, bool) {
    if !existing_draft.is_empty() {
        if !item.prompt.text.is_empty() {
            item.prompt.text.push_str("\n\n");
        }
        item.prompt.text.push_str(existing_draft);
    }
    (item.prompt.text, item.prompt.attachments, item.plan_mode)
}

impl Desktop {
    pub(crate) fn queue_prompt(
        &mut self,
        prompt: AttachedPrompt,
        plan_mode: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.next_queued_message;
        self.next_queued_message += 1;
        self.queued_messages.push_back(QueuedMessage {
            id,
            prompt,
            plan_mode,
        });
        self.queued_expanded = true;
        self.plan_mode = false;
        self.prompt_history_index = None;
        self.prompt_history_draft = None;
        self.prompt_history_applied_text = None;
        self.set_draft(String::new(), window, cx);
        self.notice = None;
        cx.notify();
    }

    pub(crate) fn steer_or_send_queued(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.prompt_locked() || self.has_pending_questions() {
            return;
        }
        let Some(index) = self.queued_messages.iter().position(|item| item.id == id) else {
            return;
        };
        let active = self.transcript.activity.active;
        if active && !can_steer_queued(&self.queued_messages[index]) {
            self.notice = Some(
                "Finish or stop the active run before sending attachments or a planning prompt."
                    .into(),
            );
            cx.notify();
            return;
        }
        let Some(key) = self.selected.clone() else {
            return;
        };
        let Some(item) = self.queued_messages.remove(index) else {
            return;
        };
        self.dispatch_queued_item(key, item, active, cx);
    }

    pub(crate) fn dispatch_next_queued(&mut self, cx: &mut Context<Self>) {
        if self.transcript.activity.active
            || self.prompt_locked()
            || self.has_pending_questions()
            || self.has_awaiting_plan()
            || !self.transcript.pending.is_empty()
        {
            return;
        }
        let Some(key) = self.selected.clone() else {
            return;
        };
        let Some(item) = self.queued_messages.pop_front() else {
            return;
        };
        self.dispatch_queued_item(key, item, false, cx);
    }

    fn dispatch_queued_item(
        &mut self,
        key: SessionKey,
        item: QueuedMessage,
        steer: bool,
        cx: &mut Context<Self>,
    ) {
        let local_id = self.next_local_prompt;
        self.next_local_prompt -= 1;
        let mut message = item.prompt.message();
        message.metadata.plan = item.plan_mode;
        self.pending_prompt = Some((local_id, item.prompt.clone(), item.plan_mode));
        self.local_prompts.push(TranscriptItem {
            id: local_id,
            event_id: local_id,
            sequence: self.transcript.cursor,
            run_id: None,
            bytes: 0,
            message,
        });
        self.motion.show_prompt(local_id);
        self.sync_transcript_list(self.conversation_rows.len(), false);
        self.scroll_to_bottom(cx);
        self.notice = None;
        self.dispatch_prompt(key, item.prompt, item.plan_mode, steer, cx);
    }

    pub(crate) fn edit_queued(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.queued_messages.iter().position(|item| item.id == id) else {
            return;
        };
        let Some(item) = self.queued_messages.remove(index) else {
            return;
        };
        let existing_draft = self.fields.prompt.read(cx).value().to_string();
        let (text, attachments, was_plan) = merge_queued_into_draft(item, &existing_draft);
        if was_plan {
            self.plan_mode = true;
        }
        self.attachments.extend(attachments);
        self.prompt_history_index = None;
        self.prompt_history_draft = None;
        self.prompt_history_applied_text = None;
        self.set_draft(text, window, cx);
        self.focus_prompt(window, cx);
        cx.notify();
    }

    pub(crate) fn delete_queued(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(index) = self.queued_messages.iter().position(|item| item.id == id) {
            self.queued_messages.remove(index);
            cx.notify();
        }
    }

    pub(crate) fn queued_messages_panel(&self, cx: &mut Context<Self>) -> Option<Div> {
        if self.queued_messages.is_empty() {
            return None;
        }
        let count = self.queued_messages.len();
        let expanded = self.queued_expanded;
        let active = self.transcript.activity.active;
        let locked = self.prompt_locked() || self.has_pending_questions();
        let status_summary = if active {
            self.transcript
                .activity
                .status
                .as_deref()
                .filter(|text| !text.trim().is_empty())
                .or_else(|| self.visible_run_state().map(state_label))
                .filter(|text| !text.is_empty())
                .unwrap_or("Waiting for current run")
                .to_owned()
        } else {
            "Paused · Send or edit when ready".to_owned()
        };
        let chevron = if expanded { DOWN } else { RIGHT };
        Some(
            div()
                .w_full()
                .rounded(px(14.))
                .border_1()
                .border_color(rgba(LINE))
                .bg(rgba(TASK_CARD_BG))
                .overflow_hidden()
                .flex()
                .flex_col()
                .child(
                    div()
                        .id("queued-messages-header")
                        .w_full()
                        .min_h(px(34.))
                        .px_3()
                        .py(px(6.))
                        .flex()
                        .items_center()
                        .gap_2()
                        .cursor_pointer()
                        .hover(|style| style.bg(rgba(NAV_HOVER)))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.queued_expanded = !this.queued_expanded;
                            cx.notify();
                        }))
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(12.5))
                                .line_height(px(16.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(TEXT))
                                .child("Queued Messages"),
                        )
                        .child(
                            div()
                                .flex_none()
                                .min_w(px(18.))
                                .h(px(18.))
                                .px(px(5.))
                                .rounded_full()
                                .bg(rgba(SUMMARY_BADGE))
                                .border_1()
                                .border_color(rgba(SUMMARY_BADGE_BORDER))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(11.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(MUTED))
                                .child(count.to_string()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.))
                                .text_color(rgb(DIM))
                                .child(status_summary),
                        )
                        .child(
                            div()
                                .flex_none()
                                .flex()
                                .items_center()
                                .text_color(rgb(MUTED))
                                .child(icon(chevron, 14.)),
                        ),
                )
                .when(expanded, |card| {
                    card.child(
                        div()
                            .id("queued-messages-list")
                            .w_full()
                            .max_h(px(180.))
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .children(self.queued_messages.iter().enumerate().map(|(ix, item)| {
                                let id = item.id;
                                let text = if item.prompt.text.is_empty() {
                                    "Attachment prompt".to_owned()
                                } else {
                                    item.prompt.text.clone()
                                };
                                let attachment_count = item.prompt.attachments.len();
                                let can_send_now = !locked && (!active || can_steer_queued(item));
                                let send_tooltip = if active {
                                    if can_steer_queued(item) {
                                        "Steer now"
                                    } else {
                                        "Wait for the active run to send attachments or /plan"
                                    }
                                } else {
                                    "Send now"
                                };
                                div()
                                    .id(("queued-message-row", id as usize))
                                    .w_full()
                                    .px_3()
                                    .py(px(8.))
                                    .when(ix > 0, |row| row.border_t_1().border_color(rgba(LINE)))
                                    .flex()
                                    .items_start()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .flex()
                                            .flex_col()
                                            .gap(px(4.))
                                            .when(item.plan_mode || attachment_count > 0, |col| {
                                                col.child(
                                                    div()
                                                        .flex()
                                                        .items_center()
                                                        .gap(px(6.))
                                                        .when(item.plan_mode, |badges| {
                                                            badges.child(
                                                                div()
                                                                    .px(px(5.))
                                                                    .py(px(1.))
                                                                    .rounded(px(5.))
                                                                    .bg(rgba(PLAN_BADGE_BG))
                                                                    .border_1()
                                                                    .border_color(rgba(
                                                                        PLAN_BADGE_BORDER,
                                                                    ))
                                                                    .text_size(px(11.))
                                                                    .font_weight(FontWeight::MEDIUM)
                                                                    .text_color(rgb(PLAN_LINK))
                                                                    .child("plan"),
                                                            )
                                                        })
                                                        .when(attachment_count > 0, |badges| {
                                                            let label = if attachment_count == 1 {
                                                                "1 attachment".to_owned()
                                                            } else {
                                                                format!(
                                                                    "{attachment_count} attachments"
                                                                )
                                                            };
                                                            badges.child(
                                                                div()
                                                                    .px(px(5.))
                                                                    .py(px(1.))
                                                                    .rounded(px(5.))
                                                                    .bg(rgba(SUMMARY_BADGE))
                                                                    .border_1()
                                                                    .border_color(rgba(
                                                                        SUMMARY_BADGE_BORDER,
                                                                    ))
                                                                    .text_size(px(11.))
                                                                    .text_color(rgb(MUTED))
                                                                    .child(label),
                                                            )
                                                        }),
                                                )
                                            })
                                            .child(
                                                div()
                                                    .w_full()
                                                    .min_w_0()
                                                    .text_size(px(13.))
                                                    .line_height(px(18.))
                                                    .text_color(rgb(TEXT))
                                                    .child(text),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex_none()
                                            .flex()
                                            .items_center()
                                            .gap(px(2.))
                                            .child(
                                                icon_button(
                                                    ("queued-steer", id as usize),
                                                    ARROW_RIGHT,
                                                    send_tooltip,
                                                )
                                                .small()
                                                .disabled(!can_send_now)
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.steer_or_send_queued(id, cx);
                                                })),
                                            )
                                            .child(
                                                icon_button(
                                                    ("queued-edit", id as usize),
                                                    PENCIL,
                                                    "Edit queued message",
                                                )
                                                .small()
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        cx.stop_propagation();
                                                        this.edit_queued(id, window, cx);
                                                    },
                                                )),
                                            )
                                            .child(
                                                icon_button(
                                                    ("queued-delete", id as usize),
                                                    TRASH,
                                                    "Delete queued message",
                                                )
                                                .small()
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.delete_queued(id, cx);
                                                })),
                                            ),
                                    )
                            })),
                    )
                }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(text: &str, plan_mode: bool) -> QueuedMessage {
        QueuedMessage {
            id: 1,
            prompt: AttachedPrompt {
                text: text.into(),
                attachments: Vec::new(),
            },
            plan_mode,
        }
    }

    #[test]
    fn steering_allows_only_plain_non_plan_queued_messages() {
        assert!(can_steer_queued(&item("check logs", false)));
        assert!(!can_steer_queued(&item("plan refactor", true)));
        let mut with_attachment = item("look at this", false);
        with_attachment.prompt.attachments.push(PromptAttachment {
            name: "a.txt".into(),
            content: optimal_runtime::protocol::desktop::AttachmentContent::Text("hello".into()),
        });
        assert!(!can_steer_queued(&with_attachment));
    }

    #[test]
    fn auto_dispatch_requires_completed_idle_unlocked_session() {
        assert!(should_auto_dispatch_queued(
            Some(RunState::Completed),
            Some("completed"),
            false,
            false,
            false,
            false
        ));
        assert!(should_auto_dispatch_queued(
            None,
            Some("completed"),
            false,
            false,
            false,
            false
        ));
        for blocked_state in [
            RunState::Cancelled,
            RunState::Interrupted,
            RunState::Failed,
            RunState::LimitReached,
            RunState::AwaitingApproval,
        ] {
            assert!(!should_auto_dispatch_queued(
                Some(blocked_state),
                None,
                false,
                false,
                false,
                false
            ));
        }
        assert!(!should_auto_dispatch_queued(
            Some(RunState::Completed),
            Some("completed"),
            true,
            false,
            false,
            false
        ));
        assert!(!should_auto_dispatch_queued(
            Some(RunState::Completed),
            Some("completed"),
            false,
            true,
            false,
            false
        ));
        assert!(!should_auto_dispatch_queued(
            Some(RunState::Completed),
            Some("completed"),
            false,
            false,
            true,
            false
        ));
        assert!(!should_auto_dispatch_queued(
            Some(RunState::Completed),
            Some("completed"),
            false,
            false,
            false,
            true
        ));
    }

    #[test]
    fn editing_queued_message_preserves_existing_draft_and_plan_flag() {
        let (text, attachments, was_plan) = merge_queued_into_draft(item("first", true), "draft");
        assert_eq!(text, "first\n\ndraft");
        assert!(attachments.is_empty());
        assert!(was_plan);
    }
}
