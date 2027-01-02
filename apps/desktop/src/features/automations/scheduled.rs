use super::*;
use serde_json::json;

impl Desktop {
    pub(super) fn scheduled_tab(&self, two_column: bool, cx: &mut Context<Self>) -> Div {
        let jobs = self.connection.0.automation.workflows();
        let keep_awake = self.composer_preferences.keep_awake;
        let api_enabled = self.connection.0.automation.enabled();
        let tasks_card = if jobs.is_empty() {
            div()
                .w_full()
                .min_h(px(196.))
                .rounded(px(CARD_RADIUS))
                .border_1()
                .border_color(rgba(LINE))
                .px_6()
                .py(px(52.))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_4()
                .child(
                    div()
                        .text_size(px(14.))
                        .text_color(rgb(DIM))
                        .child("No scheduled tasks yet."),
                )
                .child(self.create_scheduled_task_button("create-scheduled-task-empty", cx))
        } else {
            div()
                .w_full()
                .rounded(px(CARD_RADIUS))
                .border_1()
                .border_color(rgba(LINE))
                .overflow_hidden()
                .flex()
                .flex_col()
                .child(
                    div()
                        .px_4()
                        .py_3()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .bg(rgba(TASK_CARD_BG))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(px(14.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(TEXT))
                                        .child("Scheduled tasks"),
                                )
                                .child(
                                    div()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_full()
                                        .bg(rgba(SUMMARY_BADGE))
                                        .border_1()
                                        .border_color(rgba(SUMMARY_BADGE_BORDER))
                                        .text_size(px(11.5))
                                        .text_color(rgb(MUTED))
                                        .child(jobs.len().to_string()),
                                ),
                        )
                        .child(self.create_scheduled_task_button("create-scheduled-task", cx)),
                )
                .children(
                    jobs.into_iter()
                        .enumerate()
                        .map(|(index, job)| self.scheduled_task_row(index, job, cx)),
                )
        };

        let keep_awake_banner = div()
            .w_full()
            .rounded(px(10.))
            .border_1()
            .border_color(rgba(LINE))
            .bg(rgba(0x1f1f21ff))
            .px_4()
            .py(px(13.))
            .flex()
            .items_center()
            .justify_between()
            .gap_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .min_w_0()
                    .child(icon(INFO, 16.).text_color(rgb(MUTED)))
                    .child(
                        div()
                            .text_size(px(13.5))
                            .text_color(rgb(0xe5e5e5))
                            .child("Keep your computer awake while Optimal is running a chat."),
                    ),
            )
            .child(
                switch_pill(
                    "keep-awake-toggle",
                    keep_awake,
                    "Keep computer awake while running a chat",
                )
                .on_click(cx.listener(|this, _, _, cx| this.toggle_keep_awake(cx))),
            );

        let templates = div()
            .w_full()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .text_size(px(14.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0xd4d4d8))
                    .child("Scheduled task template"),
            )
            .child(if two_column {
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .gap_3()
                            .child(self.template_card(AUTOMATION_TEMPLATES[0], cx))
                            .child(self.template_card(AUTOMATION_TEMPLATES[1], cx)),
                    )
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .gap_3()
                            .child(self.template_card(AUTOMATION_TEMPLATES[2], cx))
                            .child(self.template_card(AUTOMATION_TEMPLATES[3], cx)),
                    )
            } else {
                div().w_full().flex().flex_col().gap_3().children(
                    AUTOMATION_TEMPLATES
                        .into_iter()
                        .map(|template| self.template_card(template, cx)),
                )
            });

        let tools_card = self.developer_tools_card(api_enabled, cx);

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(22.))
            .child(tasks_card)
            .child(keep_awake_banner)
            .child(div().pt(px(6.)).child(templates))
            .child(tools_card)
    }

    fn create_scheduled_task_button(
        &self,
        id: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let view = cx.weak_entity();
        button(id, "Create scheduled task")
            .primary()
            .h(px(36.))
            .px_4()
            .rounded(px(8.))
            .font_weight(FontWeight::MEDIUM)
            .dropdown_caret(true)
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                let make = |kind: ScheduleKind,
                            view: gpui_kit::WeakEntity<Desktop>,
                            label: &'static str| {
                    PopupMenuItem::new(label).on_click(move |_, window, app| {
                        let _ = view.update(app, |this, cx| {
                            this.open_new_task_modal(kind, None, window, cx);
                        });
                    })
                };
                menu.item(make(
                    ScheduleKind::Daily,
                    view.clone(),
                    "New scheduled task…",
                ))
                .item(make(
                    ScheduleKind::Idle,
                    view.clone(),
                    "Queue idle-time task…",
                ))
                .item(make(ScheduleKind::Manual, view.clone(), "Manual task…"))
            })
    }

    fn scheduled_task_row(&self, index: usize, job: Workflow, cx: &mut Context<Self>) -> Div {
        let view = cx.weak_entity();
        let name_for_run = job.name.clone();
        let name_for_toggle = job.name.clone();
        let name_for_remove = job.name.clone();
        let job_for_edit = job.clone();
        let session_label = self.session_title(&job.key).to_owned();
        let schedule_label = job.schedule_label();
        let glyph = template_icon(job.template_id.as_deref());
        let enabled = job.enabled;
        let next_label = (enabled && job.is_scheduled() && job.next > 0)
            .then(|| format!("Next {}", format_timestamp(job.next)));
        let status_line = match &next_label {
            Some(next) => format!("{session_label} · {next} · {}", job.status),
            None => format!("{session_label} · {}", job.status),
        };
        div()
            .w_full()
            .px_4()
            .py(px(14.))
            .border_t_1()
            .border_color(rgba(LINE))
            .flex()
            .items_start()
            .justify_between()
            .gap_4()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_start()
                    .gap_3()
                    .child(
                        div()
                            .size(px(30.))
                            .mt_0p5()
                            .flex_none()
                            .rounded(px(8.))
                            .bg(rgba(CARD))
                            .border_1()
                            .border_color(rgba(LINE))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(icon(glyph, 15.).text_color(rgb(if enabled {
                                TEXT
                            } else {
                                DIM
                            }))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_size(px(14.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(if enabled { TEXT } else { MUTED }))
                                            .child(job.name.clone()),
                                    )
                                    .child(
                                        div()
                                            .px_2()
                                            .py_0p5()
                                            .rounded_full()
                                            .bg(rgba(SUMMARY_BADGE))
                                            .border_1()
                                            .border_color(rgba(SUMMARY_BADGE_BORDER))
                                            .text_size(px(11.5))
                                            .text_color(rgb(MUTED))
                                            .child(schedule_label),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(rgb(DIM))
                                    .truncate()
                                    .child(status_line),
                            )
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(rgb(MUTED))
                                    .truncate()
                                    .child(job.prompt.clone()),
                            ),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        button(("run-scheduled-task", index), "Run now")
                            .small()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.dispatch_automation(
                                    json!({"type":"run_workflow","name":name_for_run}),
                                    cx,
                                );
                            })),
                    )
                    .child(
                        switch_pill(
                            ("toggle-scheduled-task", index),
                            enabled,
                            "Enable or pause scheduled task",
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let next = !enabled;
                            if let Err(err) = this
                                .connection
                                .0
                                .automation
                                .set_enabled(&name_for_toggle, next)
                            {
                                this.automations.result = err.to_string();
                            }
                            cx.notify();
                        })),
                    )
                    .child(
                        icon_button(
                            ("scheduled-task-menu", index),
                            "icons/ellipsis.svg",
                            "Task options",
                        )
                        .size(px(28.))
                        .rounded(px(7.))
                        .dropdown_menu_with_anchor(
                            Anchor::BottomRight,
                            move |menu, _, _| {
                                let edit_view = view.clone();
                                let edit_job = job_for_edit.clone();
                                let remove_view = view.clone();
                                let remove_name = name_for_remove.clone();
                                menu.item(PopupMenuItem::new("Edit…").on_click(
                                    move |_, window, app| {
                                        let _ = edit_view.update(app, |this, cx| {
                                            this.open_edit_task_modal(edit_job.clone(), window, cx);
                                        });
                                    },
                                ))
                                .item(
                                    PopupMenuItem::new("Remove").on_click(move |_, _, app| {
                                        let _ = remove_view.update(app, |this, cx| {
                                            this.automations.result = this
                                                .connection
                                                .0
                                                .automation
                                                .remove(&remove_name)
                                                .map_or_else(
                                                    |err| err.to_string(),
                                                    |()| "Scheduled task removed.".into(),
                                                );
                                            cx.notify();
                                        });
                                    }),
                                )
                            },
                        ),
                    ),
            )
    }

    fn template_card(
        &self,
        template: AutomationTemplate,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<Div> {
        div()
            .id(SharedString::from(format!("template:{}", template.id)))
            .flex_1()
            .min_w_0()
            .cursor_pointer()
            .rounded(px(10.))
            .border_1()
            .border_color(rgba(LINE))
            .bg(rgba(TASK_CARD_BG))
            .hover(|style| style.border_color(rgba(FOCUS)).bg(rgba(CARD)))
            .p_4()
            .flex()
            .flex_col()
            .gap_2()
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_new_task_modal(
                    ScheduleKind::from_schedule(template.schedule),
                    Some(template),
                    window,
                    cx,
                );
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(icon(template.icon, 16.).text_color(rgb(TEXT)))
                    .child(
                        div()
                            .text_size(px(14.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(TEXT))
                            .child(template.title),
                    ),
            )
            .child(
                div()
                    .text_size(px(13.))
                    .line_height(px(19.))
                    .text_color(rgb(MUTED))
                    .line_clamp(2)
                    .child(template.description),
            )
            .child(
                div()
                    .pt_1()
                    .text_size(px(12.5))
                    .text_color(rgb(DIM))
                    .child(template.schedule.label()),
            )
    }

    fn developer_tools_card(&self, api_enabled: bool, cx: &mut Context<Self>) -> Div {
        let open = self.automations.tools_open;
        div()
            .w_full()
            .rounded(px(10.))
            .border_1()
            .border_color(rgba(LINE))
            .bg(rgba(TASK_CARD_BG))
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                row_button("automation-tools-toggle", "Local API, backups & diagnostics")
                    .h(px(46.))
                    .px_4()
                    .rounded(px(0.))
                    .aria_expanded(open)
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(icon(SLIDERS, 15.).text_color(rgb(MUTED)))
                                    .child(
                                        div()
                                            .text_size(px(13.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(0xd4d4d8))
                                            .child("Local API, backups & diagnostics"),
                                    )
                                    .when(api_enabled, |row| {
                                        row.child(
                                            div()
                                                .px_2()
                                                .py_0p5()
                                                .rounded_full()
                                                .bg(rgba(CTX_SHELL_BG))
                                                .text_size(px(11.5))
                                                .text_color(rgb(SUCCESS))
                                                .child("API active"),
                                        )
                                    }),
                            )
                            .child(icon(if open { DOWN } else { RIGHT }, 14.).text_color(rgb(DIM))),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.automations.tools_open = !this.automations.tools_open;
                        cx.notify();
                    })),
            )
            .when(open, |card| {
                card.child(
                    div()
                        .border_t_1()
                        .border_color(rgba(LINE))
                        .p_4()
                        .flex()
                        .flex_col()
                        .gap_4()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(px(13.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(TEXT))
                                        .child("Local API"),
                                )
                                .child(muted(
                                    "Anyone with this key can access conversations and approve requests, including their own. Keep the key private. Disabling the API revokes it.",
                                ))
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .gap_2()
                                        .child(
                                            button(
                                                "automation-api",
                                                if api_enabled {
                                                    "Disable API and revoke key"
                                                } else {
                                                    "Enable API and copy key"
                                                },
                                            )
                                            .small()
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let host = &this.connection.0;
                                                if host.automation.enabled() {
                                                    host.automation.disable();
                                                    this.automations.result =
                                                        "API disabled. Key revoked.".into();
                                                } else {
                                                    let _runtime = this.runtime.enter();
                                                    this.automations.result = match host.enable() {
                                                        Ok(key) => {
                                                            cx.write_to_clipboard(
                                                                gpui_kit::ClipboardItem::new_string(
                                                                    key,
                                                                ),
                                                            );
                                                            format!(
                                                                "Key copied. Clear clipboard history after saving it. Endpoint: {}",
                                                                optimal_runtime::service::Endpoint::for_user(
                                                                    &format!("api-{}", host.instance)
                                                                )
                                                                .unwrap()
                                                                .pipe_name()
                                                            )
                                                        }
                                                        Err(err) => err.to_string(),
                                                    };
                                                }
                                                cx.notify();
                                            })),
                                        )
                                        .child(
                                            button(
                                                "stop-background",
                                                "Stop background processes",
                                            )
                                            .small()
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let service = this.connection.0.service.clone();
                                                this.runtime.spawn_blocking(move || {
                                                    service.stop_background()
                                                });
                                                this.automations.result =
                                                    "Stopped background processes.".into();
                                                cx.notify();
                                            })),
                                        )
                                        .child(
                                            button("quit-optimal", "Quit Optimal")
                                                .small()
                                                .on_click(cx.listener(|_, _, _, cx| cx.quit())),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(px(13.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(TEXT))
                                        .child("Session tools"),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .gap_2()
                                        .child(
                                            button("backup-db", "Back up conversations")
                                                .small()
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    let path = this.connection.0.directory.join(
                                                        format!(
                                                            "backup-{}.sqlite",
                                                            std::time::SystemTime::now()
                                                                .duration_since(
                                                                    std::time::UNIX_EPOCH
                                                                )
                                                                .unwrap_or_default()
                                                                .as_secs()
                                                        ),
                                                    );
                                                    this.dispatch_automation(
                                                        json!({"type":"backup","destination":path}),
                                                        cx,
                                                    );
                                                })),
                                        )
                                        .child(
                                            button("recover-db", "Recover interrupted sessions")
                                                .small()
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.dispatch_automation(
                                                        json!({"type":"recover"}),
                                                        cx,
                                                    );
                                                })),
                                        )
                                        .child(button("run-demo", "Run offline demo").small().on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.dispatch_automation(
                                                    json!({"type":"demo"}),
                                                    cx,
                                                );
                                            }),
                                        ))
                                        .child(
                                            button("run-diagnostics", "Run diagnostics")
                                                .small()
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.dispatch_automation(
                                                        json!({"type":"diagnostics"}),
                                                        cx,
                                                    );
                                                })),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(px(13.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(TEXT))
                                        .child("Advanced request · JSON"),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .child(
                                                    Input::new(&self.automations.operation_input)
                                                        .small(),
                                                ),
                                        )
                                        .child(
                                            button("execute-advanced", "Run request")
                                                .small()
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    match serde_json::from_str(
                                                        &this
                                                            .automations
                                                            .operation_input
                                                            .read(cx)
                                                            .value(),
                                                    ) {
                                                        Ok(body) => {
                                                            this.dispatch_automation(body, cx)
                                                        }
                                                        Err(err) => {
                                                            this.automations.result =
                                                                err.to_string();
                                                            cx.notify();
                                                        }
                                                    }
                                                })),
                                        ),
                                ),
                        )
                        .when(!self.automations.result.is_empty(), |body| {
                            body.child(
                                div()
                                    .id("automation-output")
                                    .max_h(px(180.))
                                    .overflow_y_scroll()
                                    .p_3()
                                    .rounded(px(8.))
                                    .bg(rgba(INPUT))
                                    .border_1()
                                    .border_color(rgba(LINE))
                                    .font_family(MONO_FONT)
                                    .text_size(px(12.))
                                    .line_height(px(18.))
                                    .text_color(rgb(MUTED))
                                    .child(
                                        self.automations
                                            .result
                                            .chars()
                                            .take(5000)
                                            .collect::<String>(),
                                    ),
                            )
                        }),
                )
            })
    }
}
