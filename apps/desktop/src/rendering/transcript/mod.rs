use crate::layout::*;
mod activity;
#[cfg(test)]
pub(crate) use activity::{activity_summary, count_activity};
pub(crate) use activity::{format_worked_duration, summarize_activity};

pub(crate) fn should_hide_live_preview_text(
    collapse_live: bool,
    has_text: bool,
    has_open_tasks: bool,
    has_turn_summary_row: bool,
    has_reasoning: bool,
    has_live_commands: bool,
) -> bool {
    collapse_live
        && has_text
        && (has_open_tasks || has_turn_summary_row || has_reasoning || has_live_commands)
}

pub(crate) fn should_show_live_toggle(
    activity_active: bool,
    has_turn_summary_row: bool,
    has_reasoning: bool,
    has_live_commands: bool,
    has_open_tasks: bool,
    has_text: bool,
) -> bool {
    activity_active
        && !has_turn_summary_row
        && (has_reasoning || has_live_commands || (has_open_tasks && has_text))
}
impl Desktop {
    pub(crate) fn transcript_list(
        &self,
        motion: &MotionFrame,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let entity = cx.entity();
        let desktop_ref = entity.downgrade();
        let compact = self.layout.is_some_and(|layout| layout.stacked);
        let measure_smoke = self
            .smoke
            .as_ref()
            .is_some_and(|smoke| matches!(smoke.mode, SmokeMode::Conversation { long: true }));
        let entering_prompt = motion.prompt.filter(|_| !cx.reduce_motion());
        let count = self.list.item_count();
        let bottom = px(12.);
        let list_element = list(self.list.clone(), move |index, _, app| {
            let desktop = entity.read(app);
            if measure_smoke {
                desktop.smoke_rendered_rows.borrow_mut().insert(index);
            }
            let committed = desktop.conversation_rows.get(index).copied();
            let message = match committed {
                Some(ConversationRow::Message(item)) => Some(&desktop.transcript.items[item]),
                None if desktop.visible_local_prompt_count() > 0 => desktop
                    .local_prompts
                    .get(index - desktop.conversation_rows.len()),
                _ => None,
            };
            let row = match (message, committed) {
                (
                    _,
                    Some(ConversationRow::TurnSummary {
                        run_id,
                        first,
                        end,
                        duration_ms,
                        expanded,
                        ..
                    }),
                ) => desktop.turn_summary_row(&entity, run_id, first, end, duration_ms, expanded),
                (_, Some(ConversationRow::CheckpointSummary { run_id, .. })) => {
                    if let Some(summary) = desktop.transcript.run_summaries.get(&run_id) {
                        div()
                            .w_full()
                            .py_2()
                            .child(desktop.run_edit_summary_card(summary, &entity, compact))
                    } else {
                        div()
                    }
                }
                (Some(row), _) if diff_view::has_cards(row) => {
                    desktop.inline_diff_row(&entity, row)
                }
                (Some(row), _) => {
                    let suppress_thinking = row.run_id.is_some_and(|run_id| {
                        desktop.conversation_rows.iter().any(|candidate| {
                            matches!(
                                candidate,
                                ConversationRow::TurnSummary {
                                    run_id: summary_run,
                                    final_event_id: Some(final_id),
                                    expanded: false,
                                    ..
                                } if *summary_run == run_id && *final_id == row.event_id
                            )
                        }) || desktop.transcript.runs.get(&run_id).is_some_and(|info| {
                            info.has_intermediate
                                && info.final_event_id == Some(row.event_id)
                                && !desktop.expanded_turns.contains(&run_id)
                        })
                    });
                    let thinking = if suppress_thinking {
                        None
                    } else {
                        desktop.thinking(
                            &entity,
                            row.id,
                            row.message.metadata.thinking_ms,
                            row.message.content.iter().filter_map(|part| match part {
                                Content::Reasoning { text } => Some(text.as_str()),
                                _ => None,
                            }),
                        )
                    };
                    let prompt_expanded = desktop.expanded_prompts.contains(&row.id);
                    let prompt_copied = desktop.copied_prompt == Some(row.id);
                    let assistant_footer = (row.message.role == Role::Assistant
                        && !row
                            .message
                            .content
                            .iter()
                            .any(|part| matches!(part, Content::ToolCall(_)))
                        && row.message.content.iter().any(|part| {
                            matches!(part, Content::Text { text } if !text.trim().is_empty())
                        }))
                    .then(|| {
                        let model_label = row.message.metadata.model.as_deref().map(|model| {
                            let provider = row.message.metadata.provider.as_deref().unwrap_or("");
                            desktop.model_display_name(provider, model)
                        });
                        let response_ms = row.message.metadata.response_ms;
                        let completion_tokens = row
                            .message
                            .metadata
                            .usage
                            .as_ref()
                            .map(|usage| usage.completion_tokens);
                        AssistantFooter {
                            meta: format_response_meta(
                                model_label.as_deref(),
                                response_ms,
                                completion_tokens,
                            ),
                            hovered: desktop.hovered_assistant == Some(row.id),
                            on_hover: hover_assistant_handler(&entity, row.id),
                        }
                    });
                    let revert_enabled = row.event_id > 0
                        && !desktop.submitting
                        && desktop.undoing_run.is_none()
                        && desktop.reverting_message.is_none();
                    let open_subagent_report = row
                        .message
                        .metadata
                        .subagent
                        .then(|| match row.message.content.as_slice() {
                            [Content::Text { text }] => text
                                .split_once('\n')
                                .and_then(|(_, payload)| {
                                    serde_json::from_str::<serde_json::Value>(payload).ok()
                                })
                                .and_then(|data| data["agent"].as_str().map(str::to_owned)),
                            _ => None,
                        })
                        .flatten()
                        .map(|name| {
                            let (identity, display_name) = desktop.subagent_identity(&name);
                            let role = crate::features::subagents::humanize_subagent_name(&name);
                            let handle = entity.clone();
                            SubagentReportInfo {
                                on_click: Box::new(
                                    move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                                        let name = name.clone();
                                        handle.update(app, |this, cx| {
                                            this.open_subagent_by_name(&name, window, cx);
                                        });
                                    },
                                ),
                                identity,
                                display_name,
                                role,
                            }
                        });
                    transcript_row(
                        row,
                        RowMeasurement(entity.downgrade(), row.id),
                        thinking,
                        assistant_footer,
                        prompt_expanded,
                        prompt_copied,
                        revert_enabled,
                        entering_prompt
                            .filter(|(id, _)| *id == row.id)
                            .map_or(1., |(_, progress)| progress),
                        toggle_prompt(&entity, row.id),
                        copy_prompt_handler(&entity, row.id),
                        revert_prompt_handler(&entity, row.event_id),
                        open_tool_detail(&entity, row),
                        open_subagent_report,
                    )
                }
                (
                    _,
                    Some(ConversationRow::Activity {
                        first,
                        end,
                        id,
                        expanded,
                    }),
                ) => desktop.activity_group(&entity, id, first, end, expanded),
                (_, Some(ConversationRow::ActivityItem(item))) => {
                    desktop.activity_item(&entity, &desktop.transcript.items[item])
                }
                (_, Some(ConversationRow::PlanCard(idx))) => {
                    desktop.plan_card(&desktop.transcript.plans[idx], &entity, app)
                }
                (_, Some(ConversationRow::QuestionCard { id, .. })) => desktop
                    .transcript
                    .questions
                    .iter()
                    .find(|card| {
                        card.id == id
                            && card.status != optimal_core::questions::QuestionStatus::Pending
                    })
                    .map_or_else(div, |card| desktop.question_card(card, &entity, app)),
                (_, Some(ConversationRow::TaskListCard(idx))) => {
                    let list = &desktop.transcript.task_lists[idx];
                    let latest_run = desktop
                        .transcript
                        .task_lists
                        .iter()
                        .map(|l| l.run_id)
                        .chain(desktop.transcript.items.iter().filter_map(|i| i.run_id))
                        .max();
                    let animate_active = desktop.transcript.activity.active
                        && !desktop.transcript.runs.contains_key(&list.run_id)
                        && Some(list.run_id) == latest_run;
                    desktop.task_list_card(list, animate_active, &entity)
                }
                (_, Some(ConversationRow::Subagent { item, call })) => {
                    desktop.inline_subagent_row(&entity, item, call)
                }
                _ => {
                    let active_run_id = desktop
                        .transcript
                        .task_lists
                        .iter()
                        .map(|l| l.run_id)
                        .chain(desktop.transcript.items.iter().filter_map(|i| i.run_id))
                        .max();
                    let active_turn_expanded = active_run_id
                        .is_some_and(|id| desktop.expanded_turns.contains(&id));
                    let has_turn_summary_row = active_run_id.is_some_and(|id| {
                        desktop.conversation_rows.iter().any(|row| {
                            matches!(row, ConversationRow::TurnSummary { run_id, .. } if *run_id == id)
                        })
                    });
                    let has_open_tasks = active_run_id.is_some_and(|id| {
                        desktop
                            .transcript
                            .task_lists
                            .iter()
                            .rev()
                            .find(|list| list.run_id == id)
                            .is_some_and(|list| {
                                list.tasks.iter().any(|task| {
                                    matches!(
                                        task.status,
                                        optimal_core::planning::TaskStatus::Pending
                                            | optimal_core::planning::TaskStatus::InProgress
                                    )
                                })
                            })
                    });
                    let collapse_live = desktop.transcript.activity.active && !active_turn_expanded;
                    let live_commands: Vec<_> = desktop
                        .transcript
                        .activity
                        .active_tools
                        .iter()
                        .filter(|tool| is_command_tool(&tool.name))
                        .collect();
                    let has_reasoning = desktop
                        .transcript
                        .preview
                        .as_ref()
                        .is_some_and(|preview| !preview.reasoning.trim().is_empty());
                    let has_text = desktop
                        .transcript
                        .preview
                        .as_ref()
                        .is_some_and(|preview| !preview.text.is_empty());
                    let has_plan_draft = desktop
                        .transcript
                        .preview
                        .as_ref()
                        .is_some_and(|preview| preview.plan_draft.is_some());
                    let hide_text = should_hide_live_preview_text(
                        collapse_live,
                        has_text,
                        has_open_tasks,
                        has_turn_summary_row,
                        has_reasoning,
                        !live_commands.is_empty(),
                    );
                    let show_live_commands = !collapse_live && !live_commands.is_empty();
                    let show_reasoning = !collapse_live && has_reasoning;
                    let show_live_toggle = should_show_live_toggle(
                        desktop.transcript.activity.active,
                        has_turn_summary_row,
                        has_reasoning,
                        !live_commands.is_empty(),
                        has_open_tasks,
                        has_text,
                    );
                    let has_visible_preview =
                        has_plan_draft || (has_text && !hide_text) || show_reasoning;
                    let live_command_count = live_commands.len();
                    div()
                        .w_full()
                        .when(
                            has_visible_preview || show_live_commands || show_live_toggle,
                            |row| row.py_2(),
                        )
                        .flex()
                        .flex_col()
                        .gap_2()
                        .when(show_live_toggle, |row| {
                            let suffix = if live_command_count == 0 {
                                None
                            } else if live_command_count == 1 {
                                Some(" · 1 command".to_owned())
                            } else {
                                Some(format!(" · {live_command_count} commands"))
                            };
                            let toggle_run_id = active_run_id;
                            let chevron_progress = active_run_id.map_or(
                                if active_turn_expanded { 1. } else { 0. },
                                |id| {
                                    desktop
                                        .transcript_motion
                                        .progress(&MotionKey::TurnSummary(id), active_turn_expanded)
                                },
                            );
                            let handle = entity.clone();
                            row.child(
                                div()
                                    .id("live-turn-summary")
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .py_1()
                                    .typography(TypographyRole::ToolLabel)
                                    .text_color(rgb(MUTED))
                                    .hover(|style| style.text_color(rgb(TEXT)))
                                    .aria_expanded(active_turn_expanded)
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .child(desktop.working_shimmer.clone())
                                            .when_some(suffix, |label_row, text| {
                                                label_row.child(text)
                                            }),
                                    )
                                    .child(rotating_chevron(13., chevron_progress, MUTED))
                                    .when_some(toggle_run_id, |el, run_id| {
                                        el.on_click(move |_, _, app| {
                                            handle.update(app, |this, cx| {
                                                let reduced = cx.reduce_motion()
                                                    || crate::app::motion::reduced_motion();
                                                this.toggle_turn_summary(run_id, reduced);
                                                cx.notify();
                                            });
                                        })
                                    }),
                            )
                        })
                        .when_some(desktop.transcript.preview.as_ref(), |row, preview| {
                            let reasoning_enter = desktop
                                .transcript_motion
                                .progress(&MotionKey::PreviewReasoning(preview.id), true);
                            let text_enter = desktop
                                .transcript_motion
                                .progress(&MotionKey::PreviewText(preview.id), true);
                            row.when(show_reasoning, |row| {
                                row.when_some(
                                    desktop.thinking(
                                        &entity,
                                        preview.id,
                                        None,
                                        [preview.reasoning.as_str()],
                                    ),
                                    |row, thinking| {
                                        row.child(reveal(thinking, reasoning_enter, 0., 6., 0.0))
                                    },
                                )
                            })
                            .when(!preview.text.is_empty() && !hide_text, |row| {
                                row.child(reveal(
                                    div().w_full().min_w_0().child(Markdown::new(
                                        &preview.text,
                                        format!("preview-{}", preview.id),
                                        RowMeasurement(entity.downgrade(), preview.id),
                                    )),
                                    text_enter,
                                    0.,
                                    6.,
                                    0.0,
                                ))
                            })
                            .when_some(preview.plan_draft.as_ref(), |row, draft| {
                                row.child(desktop.drafting_plan_card(draft))
                            })
                        })
                        .when(show_live_commands, |row| {
                            row.children(live_commands.into_iter().filter_map(|tool| {
                                let shimmer = desktop.live_tool_shimmers.get(&tool.id)?.clone();
                                let raw_command = raw_command_text(&tool.arguments)
                                    .unwrap_or_else(|| tool.name.clone());
                                let subdir = command_subdir(&tool.arguments);
                                let cwd_label =
                                    command_cwd_label(&desktop.workspace_name(), subdir.as_deref());
                                let expanded = desktop.expanded_commands.contains(&tool.id);
                                let motion_key = MotionKey::Command(tool.id.clone());
                                let progress = desktop
                                    .transcript_motion
                                    .progress(&motion_key, expanded);
                                let visible = desktop
                                    .transcript_motion
                                    .is_visible(&motion_key, expanded);
                                let measured_height = desktop
                                    .transcript_motion
                                    .measured_height(&motion_key);
                                let heights = desktop.transcript_motion.heights();
                                let enter = desktop
                                    .transcript_motion
                                    .progress(&MotionKey::LiveCommand(tool.id.clone()), true);
                                let toggle_id = tool.id.clone();
                                let handle = entity.clone();
                                Some(reveal(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .gap(px(4.))
                                        .child(
                                            div().w_full().min_w_0().flex().items_center().child(
                                                div()
                                                    .id(SharedString::from(format!(
                                                        "live-cmd-toggle-{}",
                                                        tool.id
                                                    )))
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
                                                        move |window, app| {
                                                            Tooltip::new(tip.clone())
                                                                .build(window, app)
                                                        }
                                                    })
                                                    .on_click(move |_, _, app| {
                                                        let call_id = toggle_id.clone();
                                                        handle.update(app, |this, cx| {
                                                            let reduced = cx.reduce_motion()
                                                                || crate::app::motion::reduced_motion();
                                                            this.toggle_live_command(
                                                                call_id, reduced,
                                                            );
                                                            cx.notify();
                                                        });
                                                    })
                                                    .child(
                                                        div()
                                                            .min_w_0()
                                                            .overflow_hidden()
                                                            .child(shimmer),
                                                    )
                                                    .child(rotating_chevron(13., progress, MUTED)),
                                            ),
                                        )
                                        .when(visible, |col| {
                                            col.child(collapsible(
                                                code_view::command_card(
                                                    SharedString::from(format!(
                                                        "live-cmd-{}",
                                                        tool.id
                                                    )),
                                                    cwd_label,
                                                    raw_command,
                                                    tool.stdout.clone(),
                                                    tool.stderr.clone(),
                                                    None,
                                                ),
                                                progress,
                                                measured_height,
                                                motion_key,
                                                heights,
                                            ))
                                        }),
                                    enter,
                                    0.,
                                    6.,
                                    0.0,
                                ))
                            }))
                        })
                }
            };
            div()
                .w_full()
                .flex()
                .justify_center()
                .when(index == 0 && desktop.at_history_start(), |row| row.pt_4())
                .when(index + 1 == count, |row| row.pb(bottom))
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .max_w(px(CONVERSATION_WIDTH))
                        .child(row),
                )
                .into_any_element()
        })
        .flex_1()
        .min_h_0()
        .w_full();
        self.transcript_wheel.transcript(
            list_element,
            self.list.clone(),
            desktop_ref,
            self.generation,
        )
    }
}
pub(crate) fn compact_user_file_chip(name: String) -> gpui_kit::AnyElement {
    div()
        .flex()
        .items_center()
        .gap_1()
        .px_2()
        .py(px(2.))
        .rounded_md()
        .bg(rgba(PANEL))
        .child(icon(FILE, 13.))
        .child(div().max_w(px(205.)).truncate().child(name))
        .into_any_element()
}

pub(crate) fn inline_user_file_chip(name: String) -> gpui_kit::AnyElement {
    div()
        .flex_none()
        .h(px(22.))
        .flex()
        .items_center()
        .gap_1()
        .px(px(6.))
        .rounded_md()
        .bg(rgba(PANEL))
        .border_1()
        .border_color(rgba(LINE))
        .text_size(px(UI_FONT_SIZE - 1.))
        .line_height(px(16.))
        .text_color(rgb(TEXT))
        .child(icon(FILE, 12.).text_color(rgb(MUTED)))
        .child(div().max_w(px(205.)).truncate().child(name))
        .into_any_element()
}

pub(crate) fn compact_user_image_chip(
    id: (&'static str, usize),
    name: String,
    url: String,
    decoded: std::sync::Arc<gpui_kit::Image>,
) -> gpui_kit::AnyElement {
    let preview_name = name.clone();
    let tip_name = name.clone();
    div()
        .id(id)
        .flex()
        .items_center()
        .gap(px(6.))
        .px_2()
        .py(px(2.))
        .rounded_md()
        .bg(rgba(PANEL))
        .border_1()
        .border_color(rgba(LINE))
        .cursor_pointer()
        .hover(|s| s.bg(rgba(HOVER)))
        .tooltip(move |window, app| Tooltip::new(tip_name.clone()).build(window, app))
        .on_click(move |_, window, app| {
            attachments::open_image_preview(preview_name.clone(), url.clone(), window, app);
        })
        .child(
            div()
                .size(px(18.))
                .flex_none()
                .rounded(px(4.))
                .overflow_hidden()
                .bg(rgba(CARD))
                .child(img(decoded).size_full().object_fit(ObjectFit::Cover)),
        )
        .child(div().max_w(px(205.)).truncate().child(name))
        .into_any_element()
}

type HoverHandler = Box<dyn Fn(&bool, &mut Window, &mut App) + 'static>;
type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

pub(crate) struct SubagentReportInfo {
    on_click: ClickHandler,
    identity: crate::features::subagents::SubagentIdentity,
    display_name: String,
    role: String,
}

pub(crate) struct AssistantFooter {
    meta: Option<String>,
    hovered: bool,
    on_hover: HoverHandler,
}

pub(crate) fn format_response_meta(
    model_label: Option<&str>,
    response_ms: Option<u64>,
    completion_tokens: Option<u64>,
) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(model) = model_label.map(str::trim).filter(|m| !m.is_empty()) {
        parts.push(model.to_owned());
    }
    if let Some(ms) = response_ms {
        parts.push(activity::format_worked_duration(ms));
    }
    if let (Some(tokens), Some(ms)) = (completion_tokens, response_ms)
        && tokens > 0
        && ms > 0
    {
        let tok_per_sec = tokens as f64 / (ms as f64 / 1000.0);
        parts.push(format!("{tok_per_sec:.1} tok/s"));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

pub(crate) fn hover_assistant_handler(entity: &Entity<Desktop>, id: i64) -> HoverHandler {
    let handle = entity.clone();
    Box::new(move |&entering, _, app| {
        handle.update(app, |this, cx| {
            let next = if entering {
                Some(id)
            } else if this.hovered_assistant == Some(id) {
                None
            } else {
                return;
            };
            if this.hovered_assistant != next {
                this.hovered_assistant = next;
                cx.notify();
            }
        });
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn transcript_row(
    row: &TranscriptItem,
    measurement: RowMeasurement,
    thinking: Option<Div>,
    assistant_footer: Option<AssistantFooter>,
    prompt_expanded: bool,
    prompt_copied: bool,
    revert_enabled: bool,
    prompt_progress: f32,
    toggle_prompt: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    copy_prompt: impl Fn(String, &mut Window, &mut App) + 'static,
    revert_prompt: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    show: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    open_subagent: Option<SubagentReportInfo>,
) -> Div {
    let index = row.id as usize;
    if row.message.metadata.subagent
        && let [Content::Text { text }] = row.message.content.as_slice()
        && let Some((_, payload)) = text.split_once('\n')
        && let Ok(data) = serde_json::from_str::<serde_json::Value>(payload)
    {
        let name = data["agent"].as_str().unwrap_or("Subagent");
        let fallback_label = crate::features::subagents::humanize_subagent_name(name);
        let state = data["state"]
            .as_str()
            .or_else(|| data["kind"].as_str())
            .unwrap_or("report");
        let detail = ["text", "message", "tool"]
            .into_iter()
            .find_map(|key| data[key].as_str())
            .unwrap_or_default();
        let preview = collapsed_prompt_preview(detail);
        let (header_icon, header_text, on_open) = match open_subagent {
            Some(info) => (
                crate::features::subagents::persona_icon(info.identity, 13.).into_any_element(),
                format!("{} · {} · {state}", info.display_name, info.role),
                Some(info.on_click),
            ),
            None => (
                icon(SPARKLES, 12.).into_any_element(),
                format!("{fallback_label} · {state}"),
                None,
            ),
        };
        return div().w_full().child(
            div()
                .id(("subagent-report", index))
                .w_full()
                .my_2()
                .px_3()
                .py_2()
                .rounded(px(9.))
                .bg(rgba(CARD))
                .when_some(on_open, |card, on_open| {
                    card.cursor_pointer()
                        .hover(|style| style.bg(rgba(HOVER)))
                        .on_click(move |event, window, app| on_open(event, window, app))
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(header_icon)
                        .child(muted(header_text)),
                )
                .child(div().text_color(rgb(TEXT)).child(if prompt_expanded {
                    detail.to_owned()
                } else {
                    preview.clone().unwrap_or_else(|| detail.to_owned())
                }))
                .when(preview.is_some(), |row| {
                    row.child(
                        button(
                            ("expand-report", index),
                            if prompt_expanded {
                                "Show less"
                            } else {
                                "Show more"
                            },
                        )
                        .ghost()
                        .xsmall()
                        .on_click(toggle_prompt),
                    )
                }),
        );
    }
    let user_text = (row.message.role == Role::User).then(|| {
        row.message
            .content
            .iter()
            .take(if row.message.metadata.attachments.is_empty() {
                row.message.content.len()
            } else {
                1
            })
            .filter_map(|part| match part {
                Content::Text { text } if !text.is_empty() => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    });
    let prompt_preview = user_text.as_deref().and_then(collapsed_prompt_preview);
    let is_long_prompt = prompt_preview.is_some();
    let inline_rendered =
        if row.message.role == Role::User && !row.message.metadata.attachments.is_empty() {
            user_text.as_deref().map(|full_text| {
                let shown = if !prompt_expanded {
                    prompt_preview.as_deref().unwrap_or(full_text)
                } else {
                    full_text
                };
                attachments::split_inline_attachments(shown, &row.message.metadata.attachments)
            })
        } else {
            None
        };
    let inline_indices = inline_rendered
        .as_ref()
        .map(|(_, indices)| indices.clone())
        .unwrap_or_default();

    let body =
        div()
            .flex()
            .flex_col()
            .gap_1()
            .min_w_0()
            .when(
                row.message.role == Role::User && row.message.metadata.plan,
                |body| {
                    body.child(
                        div().flex().items_center().pb(px(2.)).child(
                            plan_pill(PLAN_ICON, 11., 11.5, "Plan")
                                .h(px(22.))
                                .px(px(7.)),
                        ),
                    )
                },
            )
            .when_some(thinking, |body, thinking| body.child(thinking))
            .when(row.message.is_incomplete(), |body| {
                body.child(
                    div()
                        .typography(TypographyRole::SecondaryLabel)
                        .text_color(rgb(GOLD))
                        .child("Incomplete response"),
                )
            })
            .when_some(user_text.as_ref(), |body, full_text| {
                let shown = if !prompt_expanded {
                    prompt_preview.as_deref().unwrap_or(full_text)
                } else {
                    full_text
                };
                let has_inline = inline_rendered
                    .as_ref()
                    .is_some_and(|(_, indices)| !indices.is_empty());
                body.when(!shown.is_empty(), |body| {
                    if has_inline {
                        let (segments, _) = inline_rendered.as_ref().expect("inline segments");
                        let mut lines: Vec<Vec<gpui_kit::AnyElement>> = vec![Vec::new()];
                        for segment in segments {
                            match segment {
                                attachments::PromptSegment::FileChip(name) => {
                                    lines
                                        .last_mut()
                                        .expect("line")
                                        .push(inline_user_file_chip((*name).to_owned()));
                                }
                                attachments::PromptSegment::Text(text) => {
                                    for (line_ix, chunk) in text.split('\n').enumerate() {
                                        if line_ix > 0 {
                                            lines.push(Vec::new());
                                        }
                                        let trimmed = chunk.trim_matches(' ');
                                        if !trimmed.is_empty() {
                                            lines.last_mut().expect("line").push(
                                                div()
                                                    .typography(TypographyRole::UserMessage)
                                                    .text_color(rgb(TEXT))
                                                    .child(trimmed.to_owned())
                                                    .into_any_element(),
                                            );
                                        }
                                    }
                                }
                            }
                        }
                        body.child(div().flex().flex_col().gap(px(2.)).min_w_0().children(
                            lines.into_iter().map(|items| {
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(6.))
                                    .min_w_0()
                                    .children(items)
                            }),
                        ))
                    } else {
                        body.child(
                            Markdown::new(
                                shown,
                                format!("u-{}-{prompt_expanded}", row.id),
                                measurement.clone(),
                            )
                            .role(MarkdownRole::User),
                        )
                    }
                })
                .when(is_long_prompt, |body| {
                    body.child(
                        div().pt_1().flex().justify_end().child(
                            button(
                                ("toggle-prompt", index),
                                if prompt_expanded {
                                    "Show less"
                                } else {
                                    "Show more"
                                },
                            )
                            .ghost()
                            .small()
                            .text_color(rgb(MUTED))
                            .aria_expanded(prompt_expanded)
                            .on_click(toggle_prompt),
                        ),
                    )
                })
            })
            .when(row.message.role == Role::User, |body| {
                let mut chips: Vec<gpui_kit::AnyElement> = Vec::new();
                for (attach_ix, name) in row.message.metadata.attachments.iter().enumerate() {
                    if inline_indices.contains(&attach_ix) {
                        continue;
                    }
                    if let Some(Content::Image { url }) = row.message.content.get(1 + attach_ix)
                        && let Some(decoded) = attachments::cached_data_url_image(url)
                    {
                        chips.push(compact_user_image_chip(
                            ("user-image", index * 16 + attach_ix),
                            name.clone(),
                            url.clone(),
                            decoded,
                        ));
                    } else {
                        chips.push(compact_user_file_chip(name.clone()));
                    }
                }
                if chips.is_empty() && row.message.metadata.attachments.is_empty() {
                    for (part_ix, part) in row.message.content.iter().enumerate() {
                        if let Content::Image { url } = part
                            && let Some(decoded) = attachments::cached_data_url_image(url)
                        {
                            chips.push(compact_user_image_chip(
                                ("user-content-image", index * 16 + part_ix),
                                "Image".into(),
                                url.clone(),
                                decoded,
                            ));
                        }
                    }
                }
                body.when(!chips.is_empty(), |body| {
                    body.child(div().flex().flex_wrap().gap_2().children(chips))
                })
            })
            .when(row.message.role != Role::User, |body| {
                body.children(row.message.content.iter().enumerate().filter_map(
                    |(part_ix, part)| {
                        match part {
                            Content::Text { text } if !text.is_empty() => Some(
                                Markdown::new(
                                    text,
                                    format!("msg-{}-{part_ix}", row.id),
                                    measurement.clone(),
                                )
                                .into_any_element(),
                            ),
                            Content::ToolResult { result, .. } => {
                                let status = result["status"].as_str().unwrap_or("Tool result");
                                let path = result
                                    .pointer("/result/path")
                                    .and_then(|path| path.as_str());
                                let exit_code = result
                                    .pointer("/result/exit_code")
                                    .and_then(serde_json::Value::as_i64)
                                    .filter(|code| *code != 0);
                                let working_dir = result
                                    .pointer("/result/working_directory")
                                    .and_then(|dir| dir.as_str())
                                    .filter(|dir| !dir.is_empty() && *dir != ".");
                                Some(
                                    div()
                                        .flex()
                                        .gap_2()
                                        .items_center()
                                        .child(status_pill(status))
                                        .when_some(path, |row, path| {
                                            row.child(
                                                div()
                                                    .typography(TypographyRole::ToolCommand)
                                                    .text_color(rgb(MUTED))
                                                    .child(path.to_owned()),
                                            )
                                        })
                                        .when_some(exit_code, |row, code| {
                                            row.child(
                                                div()
                                                    .typography(TypographyRole::ToolCommand)
                                                    .text_color(rgb(MUTED))
                                                    .child(format!("exit {code}")),
                                            )
                                        })
                                        .when(path.is_none(), |row| {
                                            row.when_some(working_dir, |row, dir| {
                                                row.child(
                                                    div()
                                                        .typography(TypographyRole::ToolCommand)
                                                        .text_color(rgb(MUTED))
                                                        .child(format!("in {dir}")),
                                                )
                                            })
                                        })
                                        .into_any_element(),
                                )
                            }
                            _ => None,
                        }
                    },
                ))
            });
    match row.message.role {
        Role::User => {
            let copy_text = user_text.unwrap_or_default();
            let prompt = div()
                .flex()
                .flex_col()
                .items_end()
                .w_full()
                .pt_4()
                .pb_5()
                .gap_1()
                .child(
                    body.max_w(gpui_kit::relative(0.84))
                        .px_4()
                        .py_3()
                        .rounded(px(14.))
                        .border_1()
                        .border_color(rgba(LINE))
                        .bg(rgba(BUBBLE)),
                )
                .when(!copy_text.is_empty() || row.event_id > 0, |wrap| {
                    wrap.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .when(row.event_id > 0, |actions| {
                                actions.child(
                                    icon_button(
                                        ("revert-prompt", index),
                                        UNDO,
                                        "Revert to this message",
                                    )
                                    .xsmall()
                                    .disabled(!revert_enabled)
                                    .text_color(rgb(MUTED))
                                    .on_click(revert_prompt),
                                )
                            })
                            .when(!copy_text.is_empty(), |actions| {
                                actions.child(
                                    icon_button(
                                        ("copy-prompt", index),
                                        if prompt_copied { CHECK } else { COPY },
                                        if prompt_copied {
                                            "Copied"
                                        } else {
                                            "Copy prompt"
                                        },
                                    )
                                    .xsmall()
                                    .text_color(rgb(if prompt_copied { SUCCESS } else { MUTED }))
                                    .on_click(
                                        move |_, window, app| {
                                            copy_prompt(copy_text.clone(), window, app);
                                        },
                                    ),
                                )
                            }),
                    )
                });
            reveal(prompt, prompt_progress, -42., 16., 0.35)
        }
        Role::Tool => div().w_full().child(
            row_button(("tool-output", index), "Open tool output")
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(icon(RIGHT, 10.))
                        .child(body),
                )
                .on_click(show),
        ),
        _ => {
            if let Some(footer) = assistant_footer {
                let copy_text = row
                    .message
                    .content
                    .iter()
                    .filter_map(|part| match part {
                        Content::Text { text } if !text.is_empty() => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n\n");
                let show_meta = footer.hovered;
                let meta = footer.meta;
                let on_hover = footer.on_hover;
                div().w_full().py_3().child(
                    div()
                        .id(("assistant-response", index))
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .on_hover(on_hover)
                        .child(body)
                        .child(
                            div()
                                .h(px(24.))
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(
                                    icon_button(
                                        ("copy-assistant", index),
                                        if prompt_copied { CHECK } else { COPY },
                                        if prompt_copied {
                                            "Copied"
                                        } else {
                                            "Copy response"
                                        },
                                    )
                                    .xsmall()
                                    .text_color(rgb(if prompt_copied { SUCCESS } else { MUTED }))
                                    .on_click(
                                        move |_, window, app| {
                                            copy_prompt(copy_text.clone(), window, app);
                                        },
                                    ),
                                )
                                .when(show_meta, |bar| {
                                    bar.when_some(meta, |bar, text| {
                                        bar.child(
                                            div()
                                                .typography(TypographyRole::SecondaryLabel)
                                                .text_color(rgb(MUTED))
                                                .whitespace_nowrap()
                                                .truncate()
                                                .child(text),
                                        )
                                    })
                                }),
                        ),
                )
            } else {
                div().w_full().py_3().child(body)
            }
        }
    }
}

pub(crate) fn toggle_prompt(
    entity: &Entity<Desktop>,
    id: i64,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let handle = entity.clone();
    move |_, _, app| {
        handle.update(app, |this, cx| {
            if !this.expanded_prompts.remove(&id) {
                this.expanded_prompts.insert(id);
            }
            this.remeasure_message(id);
            cx.notify();
        });
    }
}

pub(crate) fn copy_prompt_handler(
    entity: &Entity<Desktop>,
    id: i64,
) -> impl Fn(String, &mut Window, &mut App) + 'static {
    let handle = entity.clone();
    move |text, _, app| {
        handle.update(app, |this, cx| {
            this.copy_prompt(id, text, cx);
        });
    }
}

pub(crate) fn revert_prompt_handler(
    entity: &Entity<Desktop>,
    event_id: i64,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let handle = entity.clone();
    move |_, _, app| {
        handle.update(app, |this, cx| {
            this.request_revert_preview(event_id, cx);
        });
    }
}

pub(crate) const PROMPT_MAX_LINES: usize = 6;
pub(crate) const PROMPT_MAX_CHARS: usize = 420;
pub(crate) const PROMPT_WRAP_CHARS: usize = 74;

pub(crate) fn collapsed_prompt_preview(text: &str) -> Option<String> {
    let mut visual_lines = 0usize;
    let mut total_chars = 0usize;
    let mut cut_byte = None;
    let mut offset = 0usize;

    for raw_line in text.split_inclusive('\n') {
        let content = raw_line.trim_end_matches(['\r', '\n']);
        let content_chars = content.chars().count();
        let line_visual = content_chars.max(1).div_ceil(PROMPT_WRAP_CHARS);
        let raw_chars = raw_line.chars().count();

        if cut_byte.is_none()
            && (visual_lines + line_visual > PROMPT_MAX_LINES
                || total_chars + raw_chars > PROMPT_MAX_CHARS)
        {
            let rem_lines = PROMPT_MAX_LINES.saturating_sub(visual_lines);
            let rem_chars = PROMPT_MAX_CHARS.saturating_sub(total_chars);
            let budget = (rem_lines * PROMPT_WRAP_CHARS).min(rem_chars);
            if budget == 0 {
                cut_byte = Some(offset);
            } else {
                let mut byte_in_line = content
                    .char_indices()
                    .nth(budget)
                    .map_or(content.len(), |(idx, _)| idx);
                if let Some(space) = content[..byte_in_line].rfind(char::is_whitespace)
                    && space >= byte_in_line / 2
                {
                    byte_in_line = space;
                }
                cut_byte = Some(offset + byte_in_line);
            }
        }

        visual_lines += line_visual;
        total_chars += raw_chars;
        offset += raw_line.len();
    }

    let cut = cut_byte?;
    let trimmed = text[..cut].trim_end();
    if trimmed.is_empty() {
        return None;
    }
    Some(format!("{trimmed}…"))
}
