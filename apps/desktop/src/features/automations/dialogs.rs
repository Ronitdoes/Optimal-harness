use super::*;
use crate::services::automation::weekday_short;

impl Desktop {
    pub(super) fn open_new_task_modal(
        &mut self,
        kind: ScheduleKind,
        template: Option<AutomationTemplate>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let initial_name = template.map_or("", |t| t.title);
        let initial_prompt = template.map_or("", |t| t.prompt);
        let (initial_time, initial_weekday) = match template.map(|t| t.schedule) {
            Some(Schedule::Daily { hour, minute } | Schedule::Weekdays { hour, minute }) => {
                (format!("{hour:02}:{minute:02}"), 0)
            }
            Some(Schedule::Weekly {
                weekday,
                hour,
                minute,
            }) => (format!("{hour:02}:{minute:02}"), weekday),
            _ => ("09:00".into(), 0),
        };
        let target_key = self
            .selected
            .clone()
            .filter(|key| self.sessions.iter().any(|entry| &entry.key == key))
            .or_else(|| self.sessions.first().map(|entry| entry.key.clone()));
        self.build_task_modal(
            None,
            target_key,
            kind,
            initial_weekday,
            template.map(|t| t.id.to_owned()),
            initial_name,
            &initial_time,
            "60",
            initial_prompt,
            window,
            cx,
        );
    }

    pub(super) fn open_edit_task_modal(
        &mut self,
        job: Workflow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let schedule = job.effective_schedule();
        let kind = ScheduleKind::from_schedule(schedule);
        let (time, weekday, minutes) = match schedule {
            Schedule::Daily { hour, minute } | Schedule::Weekdays { hour, minute } => {
                (format!("{hour:02}:{minute:02}"), 0, "60".to_owned())
            }
            Schedule::Weekly {
                weekday,
                hour,
                minute,
            } => (format!("{hour:02}:{minute:02}"), weekday, "60".to_owned()),
            Schedule::Interval { minutes } => ("09:00".into(), 0, minutes.to_string()),
            Schedule::Idle | Schedule::Manual => ("09:00".into(), 0, "60".to_owned()),
        };
        self.build_task_modal(
            Some(job.name.clone()),
            Some(job.key),
            kind,
            weekday,
            job.template_id,
            &job.name,
            &time,
            &minutes,
            &job.prompt,
            window,
            cx,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn build_task_modal(
        &mut self,
        original_name: Option<String>,
        target_key: Option<SessionKey>,
        kind: ScheduleKind,
        weekday: u8,
        template_id: Option<String>,
        name: &str,
        time: &str,
        minutes: &str,
        prompt: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name_val = name.to_owned();
        let time_val = time.to_owned();
        let minutes_val = minutes.to_owned();
        let prompt_val = prompt.to_owned();
        let name_input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("Morning dev brief");
            if !name_val.is_empty() {
                input.set_value(name_val, window, cx);
            }
            input
        });
        let time_input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("09:00");
            input.set_value(time_val, window, cx);
            input
        });
        let minutes_input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("60");
            input.set_value(minutes_val, window, cx);
            input
        });
        let prompt_input = cx.new(|cx| {
            let mut area = TextareaState::new(window, cx)
                .placeholder("Describe the task Optimal should run…")
                .rows(5);
            if !prompt_val.is_empty() {
                area.set_value(prompt_val, window, cx);
            }
            area
        });
        let mut subscriptions = Vec::new();
        for entity in [&name_input, &time_input, &minutes_input] {
            subscriptions.push(cx.subscribe(entity, |this, _, event, cx| {
                if matches!(event, InputEvent::Change)
                    && let Some(modal) = &mut this.automations.task_modal
                {
                    modal.error = None;
                    cx.notify();
                }
            }));
        }
        subscriptions.push(cx.subscribe(&prompt_input, |this, _, event, cx| {
            if matches!(event, InputEvent::Change)
                && let Some(modal) = &mut this.automations.task_modal
            {
                modal.error = None;
                cx.notify();
            }
        }));
        name_input.read(cx).focus_handle(cx).focus(window, cx);
        self.automations.task_modal = Some(ScheduledTaskModal {
            original_name,
            target_key,
            kind,
            weekday,
            template_id,
            error: None,
            name_input,
            time_input,
            minutes_input,
            prompt_input,
            _subscriptions: subscriptions,
        });
        cx.notify();
    }

    fn save_task_modal(&mut self, cx: &mut Context<Self>) {
        let result = (|| -> anyhow::Result<(Option<String>, Workflow)> {
            let modal = self
                .automations
                .task_modal
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("No scheduled task dialog is open."))?;
            let key = modal.target_key.clone().ok_or_else(|| {
                anyhow::anyhow!("Start or open a saved chat first so this task has permissions.")
            })?;
            let name = modal.name_input.read(cx).value().trim().to_owned();
            let prompt = modal.prompt_input.read(cx).value().trim().to_owned();
            let schedule = match modal.kind {
                ScheduleKind::Daily => {
                    let (hour, minute) = parse_time_hhmm(&modal.time_input.read(cx).value())?;
                    Schedule::Daily { hour, minute }
                }
                ScheduleKind::Weekdays => {
                    let (hour, minute) = parse_time_hhmm(&modal.time_input.read(cx).value())?;
                    Schedule::Weekdays { hour, minute }
                }
                ScheduleKind::Weekly => {
                    let (hour, minute) = parse_time_hhmm(&modal.time_input.read(cx).value())?;
                    Schedule::Weekly {
                        weekday: modal.weekday,
                        hour,
                        minute,
                    }
                }
                ScheduleKind::Interval => {
                    let minutes: u32 = modal
                        .minutes_input
                        .read(cx)
                        .value()
                        .trim()
                        .parse()
                        .map_err(|_| anyhow::anyhow!("Enter a whole number of minutes."))?;
                    Schedule::Interval { minutes }
                }
                ScheduleKind::Idle => Schedule::Idle,
                ScheduleKind::Manual => Schedule::Manual,
            };
            let job =
                Workflow::with_schedule(name, key, prompt, schedule, modal.template_id.clone())?;
            Ok((modal.original_name.clone(), job))
        })();
        match result {
            Ok((original_name, job)) => {
                if let Some(old) = original_name
                    && old != job.name
                {
                    let _ = self.connection.0.automation.remove(&old);
                }
                if let Err(err) = self.connection.0.automation.save(job) {
                    if let Some(modal) = &mut self.automations.task_modal {
                        modal.error = Some(err.to_string());
                    }
                } else {
                    self.automations.task_modal = None;
                }
            }
            Err(err) => {
                if let Some(modal) = &mut self.automations.task_modal {
                    modal.error = Some(err.to_string());
                }
            }
        }
        cx.notify();
    }

    pub(super) fn render_task_modal(
        &self,
        modal: &ScheduledTaskModal,
        cx: &mut Context<Self>,
    ) -> Div {
        let title_text = if modal.original_name.is_some() {
            "Edit scheduled task"
        } else {
            "Create scheduled task"
        };
        let target_label = modal
            .target_key
            .as_ref()
            .map(|key| {
                let title = self.session_title(key);
                if key.branch == "main" {
                    title.to_owned()
                } else {
                    format!("{title} · {}", key.branch)
                }
            })
            .unwrap_or_else(|| "No saved conversation yet".into());
        let sessions: Vec<(SessionKey, String)> = self
            .sessions
            .iter()
            .map(|entry| {
                let title = self.session_title(&entry.key);
                let label = if entry.key.branch == "main" {
                    title.to_owned()
                } else {
                    format!("{title} · {}", entry.key.branch)
                };
                (entry.key.clone(), label)
            })
            .collect();
        let selected_target = modal.target_key.clone();
        let view = cx.weak_entity();
        let has_sessions = !sessions.is_empty();
        modal_backdrop()
            .child(
                div()
                    .w(px(520.))
                    .max_w(px(520.))
                    .rounded(px(14.))
                    .bg(rgb(0x1a1a1c))
                    .border_1()
                    .border_color(rgba(LINE))
                    .shadow(modal_shadow())
                    .occlude()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .px_5()
                            .py_4()
                            .border_b_1()
                            .border_color(rgba(LINE))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(15.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(TEXT))
                                    .child(title_text),
                            )
                            .child(
                                icon_button("close-task-modal", CLOSE, "Close").on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.automations.task_modal = None;
                                        cx.notify();
                                    }),
                                ),
                            ),
                    )
                    .child(
                        div()
                            .id("task-modal-body")
                            .max_h(px(440.))
                            .overflow_y_scroll()
                            .p_5()
                            .flex()
                            .flex_col()
                            .gap_4()
                            .child(field_group(
                                "Task name",
                                Input::new(&modal.name_input).small().into_any_element(),
                            ))
                            .child(field_group(
                                "Conversation & workspace permissions",
                                button("task-target-session", target_label)
                                    .w_full()
                                    .justify_between()
                                    .dropdown_caret(true)
                                    .disabled(!has_sessions)
                                    .dropdown_menu_with_anchor(
                                        Anchor::BottomLeft,
                                        move |menu, _, _| {
                                            if sessions.is_empty() {
                                                return menu.label("No saved conversations");
                                            }
                                            sessions.iter().fold(
                                                menu.scrollable(true),
                                                |menu, (key, label)| {
                                                    let view = view.clone();
                                                    let target = key.clone();
                                                    menu.item(
                                                        PopupMenuItem::new(label.clone())
                                                            .checked(
                                                                selected_target.as_ref()
                                                                    == Some(key),
                                                            )
                                                            .on_click(move |_, _, app| {
                                                                let _ =
                                                                    view.update(app, |this, cx| {
                                                                        if let Some(modal) = &mut this
                                                                            .automations
                                                                            .task_modal
                                                                        {
                                                                            modal.target_key =
                                                                                Some(target.clone());
                                                                            modal.error = None;
                                                                            cx.notify();
                                                                        }
                                                                    });
                                                            }),
                                                    )
                                                },
                                            )
                                        },
                                    )
                                    .into_any_element(),
                            ))
                            .when(!has_sessions, |body| {
                                body.child(
                                    div()
                                        .text_size(px(12.5))
                                        .text_color(rgb(GOLD))
                                        .child("Start a chat first so this scheduled task has a conversation and workspace permissions to run with."),
                                )
                            })
                            .child(field_group(
                                "Schedule",
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap_1p5()
                                    .children(ScheduleKind::ALL.into_iter().map(|kind| {
                                        button(
                                            SharedString::from(format!(
                                                "task-kind-{}",
                                                kind.label()
                                            )),
                                            kind.label(),
                                        )
                                        .small()
                                        .selected(modal.kind == kind)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if let Some(modal) = &mut this.automations.task_modal {
                                                modal.kind = kind;
                                                modal.error = None;
                                                cx.notify();
                                            }
                                        }))
                                    }))
                                    .into_any_element(),
                            ))
                            .when(
                                matches!(
                                    modal.kind,
                                    ScheduleKind::Daily
                                        | ScheduleKind::Weekdays
                                        | ScheduleKind::Weekly
                                ),
                                |body| {
                                    body.child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_2()
                                            .when(modal.kind == ScheduleKind::Weekly, |section| {
                                                section.child(
                                                    div()
                                                        .flex()
                                                        .flex_wrap()
                                                        .gap_1()
                                                        .children((0u8..7).map(|day| {
                                                            button(
                                                                SharedString::from(format!(
                                                                    "task-weekday-{day}"
                                                                )),
                                                                weekday_short(day),
                                                            )
                                                            .small()
                                                            .selected(modal.weekday == day)
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    if let Some(modal) = &mut this
                                                                        .automations
                                                                        .task_modal
                                                                    {
                                                                        modal.weekday = day;
                                                                        cx.notify();
                                                                    }
                                                                },
                                                            ))
                                                        })),
                                                )
                                            })
                                            .child(field_group(
                                                "Time (24-hour local)",
                                                Input::new(&modal.time_input)
                                                    .small()
                                                    .into_any_element(),
                                            )),
                                    )
                                },
                            )
                            .when(modal.kind == ScheduleKind::Interval, |body| {
                                body.child(field_group(
                                    "Repeat every (minutes)",
                                    Input::new(&modal.minutes_input).small().into_any_element(),
                                ))
                            })
                            .when(modal.kind == ScheduleKind::Idle, |body| {
                                body.child(muted(
                                    "Runs once when no chat is active, then turns itself off.",
                                ))
                            })
                            .when(modal.kind == ScheduleKind::Manual, |body| {
                                body.child(muted(
                                    "Runs only when you click Run now or invoke it from the local API.",
                                ))
                            })
                            .child(field_group(
                                "Prompt",
                                Textarea::new(&modal.prompt_input).into_any_element(),
                            ))
                            .when_some(modal.error.as_ref(), |body, err| {
                                body.child(
                                    div()
                                        .text_size(px(12.5))
                                        .text_color(rgb(DANGER))
                                        .child(err.clone()),
                                )
                            }),
                    )
                    .child(
                        div()
                            .px_5()
                            .py_3p5()
                            .border_t_1()
                            .border_color(rgba(LINE))
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(button("cancel-task-modal", "Cancel").small().on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.automations.task_modal = None;
                                    cx.notify();
                                }),
                            ))
                            .child(
                                button("save-task-modal", "Save task")
                                    .primary()
                                    .small()
                                    .disabled(!has_sessions)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.save_task_modal(cx);
                                    })),
                            ),
                    ),
            )
    }

    pub(super) fn open_workflow_run_modal(
        &mut self,
        workflow: SavedWorkflow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut values = Vec::with_capacity(workflow.arguments.len());
        let mut subscriptions = Vec::new();
        for arg in &workflow.arguments {
            let initial = arg.default.clone().unwrap_or_default();
            let placeholder = arg
                .description
                .clone()
                .unwrap_or_else(|| format!("Enter {}", arg.label));
            let entity = cx.new(|cx| {
                let mut input = InputState::new(window, cx).placeholder(placeholder);
                if !initial.is_empty() {
                    input.set_value(initial, window, cx);
                }
                input
            });
            subscriptions.push(cx.subscribe(&entity, |this, _, event, cx| {
                if matches!(event, InputEvent::Change)
                    && let Some(modal) = &mut this.automations.run_modal
                {
                    modal.error = None;
                    cx.notify();
                }
            }));
            values.push((arg.name.clone(), entity));
        }
        if let Some((_, first)) = values.first() {
            first.read(cx).focus_handle(cx).focus(window, cx);
        }
        self.automations.run_modal = Some(WorkflowRunModal {
            workflow,
            values,
            error: None,
            _subscriptions: subscriptions,
        });
        cx.notify();
    }

    pub(super) fn render_workflow_run_modal(
        &self,
        modal: &WorkflowRunModal,
        _window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let current_values: BTreeMap<String, String> = modal
            .values
            .iter()
            .map(|(name, entity)| (name.clone(), entity.read(cx).value().to_string()))
            .collect();
        let preview = render_workflow_prompt(&modal.workflow, &current_values)
            .unwrap_or_else(|_| modal.workflow.prompt.clone());
        let scope_label = modal
            .workflow
            .workspace
            .as_deref()
            .and_then(|path| Path::new(path).file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Global".into());
        modal_backdrop().child(
            div()
                .w(px(520.))
                .max_w(px(520.))
                .rounded(px(14.))
                .bg(rgb(0x1a1a1c))
                .border_1()
                .border_color(rgba(LINE))
                .shadow(modal_shadow())
                .occlude()
                .flex()
                .flex_col()
                .child(
                    div()
                        .px_5()
                        .py_4()
                        .border_b_1()
                        .border_color(rgba(LINE))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_size(px(15.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(TEXT))
                                        .child(modal.workflow.name.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .text_color(rgb(DIM))
                                        .child(scope_label),
                                ),
                        )
                        .child(
                            icon_button("close-workflow-run-modal", CLOSE, "Close").on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.automations.run_modal = None;
                                    cx.notify();
                                }),
                            ),
                        ),
                )
                .child(
                    div()
                        .id("workflow-run-modal-body")
                        .max_h(px(440.))
                        .overflow_y_scroll()
                        .p_5()
                        .flex()
                        .flex_col()
                        .gap_3p5()
                        .child(
                            div()
                                .text_size(px(13.))
                                .text_color(rgb(MUTED))
                                .child(modal.workflow.description.clone()),
                        )
                        .children(
                            modal
                                .workflow
                                .arguments
                                .iter()
                                .zip(modal.values.iter())
                                .map(|(arg, (_, input))| {
                                    let label = if arg.required {
                                        format!("{} *", arg.label)
                                    } else {
                                        arg.label.clone()
                                    };
                                    field_group(label, Input::new(input).small().into_any_element())
                                }),
                        )
                        .child(field_group(
                            "Prompt preview",
                            div()
                                .id("workflow-prompt-preview")
                                .max_h(px(150.))
                                .overflow_y_scroll()
                                .p_3()
                                .rounded(px(8.))
                                .bg(rgba(INPUT))
                                .border_1()
                                .border_color(rgba(LINE))
                                .text_size(px(12.5))
                                .line_height(px(18.))
                                .text_color(rgb(0xd4d4d8))
                                .child(preview)
                                .into_any_element(),
                        ))
                        .when_some(modal.error.as_ref(), |body, err| {
                            body.child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(rgb(DANGER))
                                    .child(err.clone()),
                            )
                        }),
                )
                .child(
                    div()
                        .px_5()
                        .py_3p5()
                        .border_t_1()
                        .border_color(rgba(LINE))
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(button("cancel-workflow-run", "Cancel").small().on_click(
                            cx.listener(|this, _, _, cx| {
                                this.automations.run_modal = None;
                                cx.notify();
                            }),
                        ))
                        .child(
                            button("confirm-workflow-run", "Open in chat")
                                .primary()
                                .small()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    let Some(modal) = this.automations.run_modal.as_ref() else {
                                        return;
                                    };
                                    let workflow = modal.workflow.clone();
                                    let values: BTreeMap<String, String> = modal
                                        .values
                                        .iter()
                                        .map(|(name, input)| {
                                            (name.clone(), input.read(cx).value().to_string())
                                        })
                                        .collect();
                                    if let Err(err) =
                                        this.launch_workflow_prompt(&workflow, &values, window, cx)
                                    {
                                        if let Some(modal) = &mut this.automations.run_modal {
                                            modal.error = Some(err.to_string());
                                        }
                                        cx.notify();
                                    }
                                })),
                        ),
                ),
        )
    }
}

fn field_group(label: impl Into<SharedString>, control: gpui_kit::AnyElement) -> Div {
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap_1p5()
        .child(
            div()
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(MUTED))
                .child(label.into()),
        )
        .child(control)
}

fn modal_backdrop() -> Div {
    div()
        .absolute()
        .inset_0()
        .bg(rgba(0x0000009e))
        .flex()
        .items_center()
        .justify_center()
        .p_6()
        .occlude()
}

fn modal_shadow() -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: rgba(0x000000cc).into(),
        offset: point(px(0.), px(16.)),
        blur_radius: px(40.),
        spread_radius: px(4.),
        inset: false,
    }]
}
