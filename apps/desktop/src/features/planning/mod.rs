use crate::app::{
    Desktop, Reply, ReplyError, files::Load, history::RowMeasurement, markdown::Markdown, scroll,
    theme::*,
};
use gpui_kit::component::{Disableable, Sizable, button::ButtonVariants, input::Input};
use gpui_kit::{
    App, Bounds, ClipboardItem, Context, Div, Entity, Focusable, FontWeight, IntoElement, Render,
    SharedString, Window, canvas, div, fill, point, prelude::*, px, rgb, rgba, size,
};
use optimal_core::planning::{
    ImplementationPlan, PlanAction, PlanStatus, TaskItem, TaskList, TaskStatus,
};
use optimal_runtime::protocol::desktop::{Frame, PlanDraft, Request, SessionKey};
use std::{
    cell::Cell,
    f32::consts::TAU,
    rc::Rc,
    time::{Duration, Instant},
};

const SPINNER_FRAME_MS: u64 = 45;

pub(crate) struct TaskSpinner {
    started: Instant,
    tick_scheduled: Rc<Cell<bool>>,
}

impl Default for TaskSpinner {
    fn default() -> Self {
        Self {
            started: Instant::now(),
            tick_scheduled: Rc::new(Cell::new(false)),
        }
    }
}

fn spinner_dot_alphas(phase: f32) -> [u32; 4] {
    // Clockwise order: top-left (0), top-right (1), bottom-right (2), bottom-left (3).
    let active = phase * 2.2 * TAU;
    let offsets = [0.0_f32, TAU * 0.25, TAU * 0.5, TAU * 0.75];
    let mut alphas = [0_u32; 4];
    for (idx, offset) in offsets.iter().enumerate() {
        let wave = 0.5 + 0.5 * (active - offset).cos();
        let intensity = wave * wave;
        alphas[idx] = (0x3c as f32 + intensity * (0xf2 - 0x3c) as f32).round() as u32;
    }
    alphas
}

impl Render for TaskSpinner {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let reduced = cx.reduce_motion() || crate::app::motion::reduced_motion();
        let animate = !reduced && window.is_window_active();
        let phase = if reduced {
            0.
        } else {
            self.started.elapsed().as_secs_f32()
        };
        if animate && !self.tick_scheduled.get() {
            self.tick_scheduled.set(true);
            let scheduled = Rc::clone(&self.tick_scheduled);
            let timer = cx
                .background_executor()
                .timer(Duration::from_millis(SPINNER_FRAME_MS));
            cx.spawn(async move |this, cx| {
                timer.await;
                scheduled.set(false);
                let _ = this.update(cx, |_, cx| {
                    cx.notify();
                });
            })
            .detach();
        }
        let alphas = spinner_dot_alphas(phase);
        paint_four_dots(alphas)
    }
}

fn paint_four_dots(alphas: [u32; 4]) -> Div {
    let coords = [(2.5_f32, 2.5_f32), (8.0, 2.5), (8.0, 8.0), (2.5, 8.0)];
    div().size(px(14.)).flex_none().child(
        canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                let origin = bounds.origin;
                let dot_size = size(px(3.2), px(3.2));
                for (idx, (dx, dy)) in coords.iter().enumerate() {
                    window.paint_quad(fill(
                        Bounds::new(origin + point(px(*dx), px(*dy)), dot_size),
                        rgba(0xffffff00 | alphas[idx]),
                    ));
                }
            },
        )
        .size(px(14.)),
    )
}

pub(crate) struct PlanPreview {
    pub(crate) plan_id: String,
    pub(crate) title: String,
    pub(crate) status: PlanStatus,
    pub(crate) feedback: Option<String>,
    pub(crate) digest: Option<String>,
    pub(crate) content: Load<String>,
    pub(crate) scroll: scroll::PaneScroll,
}

impl Desktop {
    pub(crate) fn open_plan_preview(&mut self, plan: &ImplementationPlan, cx: &mut Context<Self>) {
        if !self.files.is_preview_open()
            && self.diff_preview.is_none()
            && self.plan_preview.is_none()
            && self.context_preview.is_none()
        {
            self.motion.open_preview();
        }
        self.files.close_preview();
        self.close_run_diff_preview();
        self.close_context_view();

        let inline_or_cached = if !plan.content.is_empty() {
            Some(plan.content.clone())
        } else {
            self.plan_contents.get(&plan.id).cloned().or_else(|| {
                plan.content_artifact
                    .as_ref()
                    .and_then(|digest| self.plan_contents.get(digest).cloned())
            })
        };

        let digest = plan.content_artifact.clone();
        let plan_id = plan.id.clone();
        let content = match inline_or_cached {
            Some(text) => Load::Ready(text),
            None if digest.is_some() => Load::Pending(1),
            None => Load::Failed("Implementation plan content is unavailable.".into()),
        };

        self.plan_preview = Some(PlanPreview {
            plan_id: plan_id.clone(),
            title: plan.title.clone(),
            status: plan.status,
            feedback: plan.feedback.clone(),
            digest: digest.clone(),
            content,
            scroll: scroll::PaneScroll::default(),
        });

        if matches!(
            self.plan_preview.as_ref().map(|p| &p.content),
            Some(Load::Pending(_))
        ) && let (Some(key), Some(digest)) = (self.selected.clone(), digest)
        {
            self.send(
                Request::Artifact {
                    digest: digest.clone(),
                },
                Reply::PlanArtifact(key, plan_id, digest),
            );
        }
        cx.notify();
    }

    pub(crate) fn close_plan_preview(&mut self) {
        if let Some(preview) = self.plan_preview.take() {
            preview.scroll.wheel.cancel();
        }
    }

    pub(crate) fn sync_plan_preview(&mut self, plan: &ImplementationPlan) {
        if !plan.content.is_empty() {
            self.plan_contents
                .insert(plan.id.clone(), plan.content.clone());
            if let Some(digest) = &plan.content_artifact {
                self.plan_contents
                    .insert(digest.clone(), plan.content.clone());
            }
        }
        if let Some(preview) = &mut self.plan_preview
            && preview.plan_id == plan.id
        {
            preview.title.clone_from(&plan.title);
            preview.status = plan.status;
            preview.feedback.clone_from(&plan.feedback);
            if !plan.content.is_empty() {
                preview.content = Load::Ready(plan.content.clone());
            }
        }
    }

    pub(crate) fn apply_plan_artifact(
        &mut self,
        key: &SessionKey,
        plan_id: &str,
        digest: &str,
        result: Result<Frame, ReplyError>,
    ) {
        if self.selected.as_ref() != Some(key) {
            return;
        }
        if let Ok(Frame::Artifact { text }) = &result {
            self.plan_contents.insert(plan_id.to_owned(), text.clone());
            self.plan_contents.insert(digest.to_owned(), text.clone());
            if let Some(plan) = self.transcript.plans.iter_mut().find(|p| p.id == plan_id) {
                plan.content = text.clone();
            }
        }
        let Some(preview) = &mut self.plan_preview else {
            return;
        };
        if preview.plan_id != plan_id || preview.digest.as_deref() != Some(digest) {
            return;
        }
        preview.content = match result {
            Ok(Frame::Artifact { text }) => Load::Ready(text),
            Ok(_) => Load::Failed("The service returned an unexpected plan artifact.".into()),
            Err(error) => Load::Failed(error.message),
        };
    }

    pub(crate) fn resolve_plan(
        &mut self,
        plan_id: String,
        action: PlanAction,
        cx: &mut Context<Self>,
    ) {
        if self.resolving_plan.is_some() || self.transcript.activity.active || self.submitting {
            return;
        }
        let Some(key) = self.selected.clone() else {
            return;
        };
        if matches!(action, PlanAction::Approve) {
            self.plan_mode = false;
        }
        if matches!(
            action,
            PlanAction::Approve | PlanAction::RequestRevision { .. }
        ) {
            self.revising_plan = None;
        }
        self.resolving_plan = Some(plan_id.clone());
        self.notice = None;
        self.send(
            Request::ResolvePlan {
                key: key.clone(),
                plan_id: plan_id.clone(),
                action,
            },
            Reply::ResolvePlan(key, plan_id),
        );
        cx.notify();
    }

    pub(crate) fn apply_resolve_plan_reply(
        &mut self,
        key: &SessionKey,
        plan_id: &str,
        result: Result<Frame, ReplyError>,
    ) {
        if self.resolving_plan.as_deref() == Some(plan_id) {
            self.resolving_plan = None;
        }
        if self.selected.as_ref() != Some(key) {
            return;
        }
        match result {
            Ok(Frame::Accepted) => {}
            Ok(_) => {
                self.notice = Some("Unexpected response while updating the plan.".into());
            }
            Err(error) => {
                self.notice = Some(error.message);
            }
        }
    }

    pub(crate) fn task_list_card(
        &self,
        list: &TaskList,
        animate_active: bool,
        entity: &Entity<Self>,
    ) -> Div {
        let _ = entity;
        div().w_full().py(px(4.)).child(
            div()
                .id(SharedString::from(format!("task-list-{}", list.id)))
                .w_full()
                .rounded(px(11.))
                .border_1()
                .border_color(rgba(LINE))
                .bg(rgba(TASK_CARD_BG))
                .px(px(14.))
                .py(px(10.))
                .flex()
                .flex_col()
                .gap(px(7.))
                .children(
                    list.tasks
                        .iter()
                        .map(|task| self.task_row(task, animate_active)),
                ),
        )
    }

    fn task_row(&self, task: &TaskItem, animate_active: bool) -> Div {
        let icon_el: gpui_kit::AnyElement = match task.status {
            TaskStatus::Pending => icon(CIRCLE, 14.).text_color(rgb(DIM)).into_any_element(),
            TaskStatus::InProgress => {
                if animate_active {
                    self.task_spinner.clone().into_any_element()
                } else {
                    paint_four_dots([0xd0, 0x55, 0x80, 0x45]).into_any_element()
                }
            }
            TaskStatus::Completed => icon(CIRCLE_CHECK, 14.)
                .text_color(rgb(DIM))
                .into_any_element(),
            TaskStatus::Failed => icon(CIRCLE_X, 14.)
                .text_color(rgb(DANGER))
                .into_any_element(),
            TaskStatus::Skipped => icon(CIRCLE_MINUS, 14.)
                .text_color(rgb(TASK_SKIPPED_TEXT))
                .into_any_element(),
        };

        let text_color = match task.status {
            TaskStatus::InProgress | TaskStatus::Failed => TEXT,
            TaskStatus::Pending => TASK_PENDING_TEXT,
            TaskStatus::Completed => DIM,
            TaskStatus::Skipped => TASK_SKIPPED_TEXT,
        };

        let mut text_col = div()
            .min_w_0()
            .flex_1()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(
                div()
                    .text_size(px(13.5))
                    .line_height(px(19.))
                    .when(task.status == TaskStatus::InProgress, |label| {
                        label.font_weight(FontWeight::MEDIUM)
                    })
                    .text_color(rgb(text_color))
                    .child(task.description.clone()),
            );
        if task.status == TaskStatus::Failed
            && let Some(reason) = &task.failure_reason
        {
            text_col = text_col.child(
                div()
                    .text_size(px(12.))
                    .line_height(px(16.))
                    .text_color(rgb(DANGER))
                    .child(reason.clone()),
            );
        }

        div()
            .w_full()
            .flex()
            .items_start()
            .gap(px(10.))
            .child(div().pt(px(2.5)).flex_none().child(icon_el))
            .child(text_col)
    }

    pub(crate) fn drafting_plan_card(&self, draft: &PlanDraft) -> Div {
        let title = draft
            .title
            .as_deref()
            .filter(|t| !t.is_empty())
            .unwrap_or("Drafting implementation plan…");
        div().w_full().py(px(4.)).child(
            div()
                .w_full()
                .rounded(px(11.))
                .border_1()
                .border_color(rgba(LINE))
                .bg(rgba(TASK_CARD_BG))
                .px(px(14.))
                .py(px(10.))
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(self.task_spinner.clone())
                        .child(self.drafting_shimmer.clone()),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .min_w_0()
                        .child(icon(FILE, 14.).text_color(rgb(PLAN_LINK)))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(14.))
                                .line_height(px(20.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(PLAN_LINK))
                                .child(title.to_owned()),
                        ),
                ),
        )
    }

    pub(crate) fn plan_card(
        &self,
        plan: &ImplementationPlan,
        entity: &Entity<Self>,
        app: &App,
    ) -> Div {
        let status_row = match plan.status {
            PlanStatus::ProceededWith => div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(icon(CIRCLE_CHECK, 14.).text_color(rgb(MUTED)))
                .child(
                    div()
                        .text_size(px(13.5))
                        .line_height(px(19.))
                        .text_color(rgb(MUTED))
                        .child(plan.status.label()),
                ),
            PlanStatus::AwaitingApproval => div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .size(px(14.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(dot(GOLD)),
                )
                .child(
                    div()
                        .text_size(px(13.5))
                        .line_height(px(19.))
                        .text_color(rgb(GOLD))
                        .child(plan.status.label()),
                ),
            PlanStatus::Drafting => div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(if self.transcript.activity.active {
                    self.task_spinner.clone().into_any_element()
                } else {
                    paint_four_dots([0xd0, 0x55, 0x80, 0x45]).into_any_element()
                })
                .child(self.drafting_shimmer.clone()),
            PlanStatus::Rejected => div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(icon(CIRCLE_X, 14.).text_color(rgb(DANGER)))
                .child(
                    div()
                        .text_size(px(13.5))
                        .line_height(px(19.))
                        .text_color(rgb(DANGER))
                        .child(plan.status.label()),
                ),
            PlanStatus::Revised => div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(icon(CIRCLE_MINUS, 14.).text_color(rgb(DIM)))
                .child(
                    div()
                        .text_size(px(13.5))
                        .line_height(px(19.))
                        .text_color(rgb(DIM))
                        .child(plan.status.label()),
                ),
        };

        let plan_for_open = plan.clone();
        let handle_open = entity.clone();
        let title_row = div()
            .id(SharedString::from(format!("plan-title-{}", plan.id)))
            .flex()
            .items_center()
            .gap(px(8.))
            .min_w_0()
            .cursor_pointer()
            .on_click(move |_, _, app| {
                let plan = plan_for_open.clone();
                handle_open.update(app, |this, cx| {
                    this.open_plan_preview(&plan, cx);
                });
            })
            .child(icon(FILE, 14.).text_color(rgb(PLAN_LINK)))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(14.))
                    .line_height(px(20.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(PLAN_LINK))
                    .hover(|s| s.text_color(rgb(PLAN_LINK_HOVER)).underline())
                    .child(plan.title.clone()),
            );

        let locked =
            self.resolving_plan.is_some() || self.transcript.activity.active || self.submitting;
        let is_revising = self.revising_plan.as_deref() == Some(plan.id.as_str());
        let plan_id = plan.id.clone();

        let mut card = div()
            .id(SharedString::from(format!("plan-card-{}", plan.id)))
            .w_full()
            .rounded(px(11.))
            .border_1()
            .border_color(rgba(LINE))
            .bg(rgba(TASK_CARD_BG))
            .px(px(14.))
            .py(px(10.))
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(status_row)
            .child(title_row);

        if let Some(feedback) = &plan.feedback
            && matches!(plan.status, PlanStatus::Rejected | PlanStatus::Revised)
        {
            card = card.child(
                div()
                    .text_size(px(12.5))
                    .line_height(px(17.))
                    .text_color(rgb(MUTED))
                    .child(feedback.clone()),
            );
        }

        if plan.status == PlanStatus::AwaitingApproval {
            let approve_id = plan_id.clone();
            let revise_id = plan_id.clone();
            let reject_id = plan_id.clone();
            let approve_handle = entity.clone();
            let revise_handle = entity.clone();
            let reject_handle = entity.clone();

            card = card.child(
                div()
                    .pt(px(2.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        button(
                            SharedString::from(format!("approve-plan-{plan_id}")),
                            "Approve",
                        )
                        .primary()
                        .small()
                        .disabled(locked)
                        .on_click(move |_, _, app| {
                            let id = approve_id.clone();
                            approve_handle.update(app, |this, cx| {
                                this.resolve_plan(id, PlanAction::Approve, cx);
                            });
                        }),
                    )
                    .child(
                        button(
                            SharedString::from(format!("revise-plan-{plan_id}")),
                            "Request revisions",
                        )
                        .outline()
                        .small()
                        .disabled(locked)
                        .on_click(move |_, window, app| {
                            let id = revise_id.clone();
                            revise_handle.update(app, |this, cx| {
                                if this.revising_plan.as_deref() == Some(id.as_str()) {
                                    this.revising_plan = None;
                                } else {
                                    this.revising_plan = Some(id.clone());
                                    this.plan_revision_input
                                        .update(cx, |input, cx| input.set_value("", window, cx));
                                    this.plan_revision_input
                                        .read(cx)
                                        .focus_handle(cx)
                                        .focus(window, cx);
                                }
                                this.remeasure_plan(&id);
                                cx.notify();
                            });
                        }),
                    )
                    .child(
                        button(
                            SharedString::from(format!("reject-plan-{plan_id}")),
                            "Reject",
                        )
                        .ghost()
                        .small()
                        .disabled(locked)
                        .on_click(move |_, _, app| {
                            let id = reject_id.clone();
                            reject_handle.update(app, |this, cx| {
                                this.resolve_plan(id, PlanAction::Reject { reason: None }, cx);
                            });
                        }),
                    ),
            );

            if is_revising {
                let send_id = plan_id.clone();
                let cancel_id = plan_id.clone();
                let send_handle = entity.clone();
                let cancel_handle = entity.clone();
                let has_feedback = !self.plan_revision_input.read(app).value().trim().is_empty();
                card = card.child(
                    div()
                        .pt(px(2.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div().flex_1().min_w_0().child(
                                Input::new(&self.plan_revision_input)
                                    .aria_label("Revision feedback")
                                    .small()
                                    .text_size(px(13.)),
                            ),
                        )
                        .child(
                            button(
                                SharedString::from(format!("send-revision-{plan_id}")),
                                "Send",
                            )
                            .primary()
                            .small()
                            .disabled(locked || !has_feedback)
                            .on_click(move |_, _, app| {
                                let id = send_id.clone();
                                send_handle.update(app, |this, cx| {
                                    let feedback = this.plan_revision_input.read(cx).value();
                                    let trimmed = feedback.trim().to_owned();
                                    if !trimmed.is_empty() {
                                        this.resolve_plan(
                                            id,
                                            PlanAction::RequestRevision { feedback: trimmed },
                                            cx,
                                        );
                                    }
                                });
                            }),
                        )
                        .child(
                            button(
                                SharedString::from(format!("cancel-revision-{plan_id}")),
                                "Cancel",
                            )
                            .ghost()
                            .small()
                            .on_click(move |_, _, app| {
                                let id = cancel_id.clone();
                                cancel_handle.update(app, |this, cx| {
                                    this.revising_plan = None;
                                    this.remeasure_plan(&id);
                                    cx.notify();
                                });
                            }),
                        ),
                );
            }
        }

        div().w_full().py(px(4.)).child(card)
    }

    pub(crate) fn plan_preview(&self, cx: &mut Context<Self>) -> Option<Div> {
        let preview = self.plan_preview.as_ref()?;
        let plan_id = preview.plan_id.clone();
        let locked =
            self.resolving_plan.is_some() || self.transcript.activity.active || self.submitting;
        let status_color = match preview.status {
            PlanStatus::ProceededWith => SUCCESS,
            PlanStatus::AwaitingApproval => GOLD,
            PlanStatus::Rejected => DANGER,
            PlanStatus::Drafting | PlanStatus::Revised => MUTED,
        };
        let body = match &preview.content {
            Load::Pending(_) => {
                div()
                    .p_5()
                    .child(skeleton_stack(&[280., 340., 220., 300., 190.], 12., 10.))
            }
            Load::Failed(message) => div()
                .p_5()
                .child(muted(message.clone()).text_color(rgb(DANGER))),
            Load::Ready(markdown_text) => div().p_5().child(Markdown::new(
                markdown_text,
                format!("plan-doc-{}", preview.plan_id),
                RowMeasurement(cx.weak_entity(), i64::MIN),
            )),
        };

        let ready_text = match &preview.content {
            Load::Ready(text) => Some(text.clone()),
            _ => None,
        };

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
                        .gap_2()
                        .px_3()
                        .border_b_1()
                        .border_color(rgba(LINE))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .min_w_0()
                                .flex_1()
                                .child(icon(FILE, 15.).text_color(rgb(PLAN_LINK)))
                                .child(title(preview.title.clone()).min_w_0().truncate())
                                .child(
                                    div()
                                        .flex_none()
                                        .px(px(8.))
                                        .py(px(2.))
                                        .rounded_full()
                                        .bg(rgba(CARD))
                                        .border_1()
                                        .border_color(rgba(LINE))
                                        .text_size(px(11.5))
                                        .line_height(px(15.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(status_color))
                                        .child(preview.status.label()),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .flex_none()
                                .when_some(ready_text, |bar, text| {
                                    bar.child(
                                        icon_button("copy-plan-doc", COPY, "Copy plan Markdown")
                                            .on_click(move |_, _, app| {
                                                app.write_to_clipboard(ClipboardItem::new_string(
                                                    text.clone(),
                                                ));
                                            }),
                                    )
                                })
                                .child(
                                    icon_button("close-plan-doc", CLOSE, "Close plan viewer")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.close_plan_preview();
                                            cx.notify();
                                        })),
                                ),
                        ),
                )
                .when(preview.status == PlanStatus::AwaitingApproval, |pane| {
                    let approve_id = plan_id.clone();
                    let reject_id = plan_id.clone();
                    pane.child(
                        div()
                            .flex_none()
                            .px_4()
                            .py_2()
                            .border_b_1()
                            .border_color(rgba(LINE))
                            .bg(rgba(TASK_CARD_BG))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(muted("Review this plan before starting implementation."))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        button("preview-approve-plan", "Approve & Proceed")
                                            .primary()
                                            .small()
                                            .disabled(locked)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.resolve_plan(
                                                    approve_id.clone(),
                                                    PlanAction::Approve,
                                                    cx,
                                                );
                                            })),
                                    )
                                    .child(
                                        button("preview-reject-plan", "Reject")
                                            .ghost()
                                            .small()
                                            .disabled(locked)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.resolve_plan(
                                                    reject_id.clone(),
                                                    PlanAction::Reject { reason: None },
                                                    cx,
                                                );
                                            })),
                                    ),
                            ),
                    )
                })
                .child(
                    preview.scroll.vertical(
                        div()
                            .id("plan-doc-scroll")
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .child(body),
                    ),
                ),
        )
    }
}
