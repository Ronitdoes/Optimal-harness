use super::*;

impl Agent<'_> {
    pub(super) async fn finish_with_text(
        &self,
        store: &mut dyn SessionStore,
        run: &mut Run<'_>,
        tools: &[ToolDefinition],
        budget: Budget,
        final_answer: FinalAnswer,
    ) -> Result<Message, RunError> {
        if self.limits.expect_plan_submission {
            return Err(RunError::IncompletePlan);
        }
        if matches!(
            final_answer,
            FinalAnswer::NoToolsOffered | FinalAnswer::Rejections
        ) {
            run.transition(RunState::PreparingContext)?;
        }
        run.premature_stop_exhausted = true;
        run.requests_remaining = crate::model::MAX_PROVIDER_REQUESTS;
        let summary_deadline = Instant::now() + FINAL_ANSWER_GRACE;
        let (deadline, instruction, fallback) = match final_answer {
            FinalAnswer::Deadline => (
                run.fence
                    .deadline
                    .and_then(|deadline| deadline.checked_add(FINAL_ANSWER_GRACE)),
                concat!(
                    "The run has reached its time limit and tools are disabled. ",
                    "Do not call any tools. Answer with text only. Summarize your findings ",
                    "from the conversation and completed tool results, and state what remains unfinished."
                ),
                WALL_TIME_WARNING,
            ),
            FinalAnswer::Rejections => (
                Some(
                    run.fence
                        .deadline
                        .map_or(summary_deadline, |deadline| deadline.min(summary_deadline)),
                ),
                "Five consecutive tool proposals were rejected before execution. Tools are disabled. Explain what remains unfinished using only earlier confirmed results. Do not claim any rejected action ran.",
                recovery::EXHAUSTED,
            ),
            FinalAnswer::NoToolsOffered => (
                run.fence.deadline,
                concat!(
                    "No tools were available for the previous model turn. Answer with text only, ",
                    "using the conversation and completed tool results. State what remains unfinished."
                ),
                "No tools were available for this turn. Send a follow-up to continue from the saved conversation.",
            ),
        };
        let mut instructions = self.instructions.to_vec();
        instructions.push(Message::text(Role::System, instruction));
        let files = match run
            .fence
            .wait_until(deadline, self.project_files(store, run.task_start))
            .await
        {
            Err(RunError::Limit(WALL_TIME)) => Vec::new(),
            result => result?,
        };
        context::add_project_instructions(&mut instructions, files, budget);
        let mut offered_tools = tools;
        loop {
            let prompt = Prompt {
                provider: self.provider.name(),
                model: self.model,
                instructions: &instructions,
                tools: offered_tools,
                choice: (!offered_tools.is_empty()).then_some(ToolChoice::None),
                retrieval: false,
                task_start: run.task_start,
                reasoning: run.reasoning,
            };
            let (mut message, reason, pending_attempt) = match run
                .request_turn(self.provider, store, &prompt, budget, deadline, None)
                .await
            {
                Ok((message, reason, _, attempt)) => (message, reason, attempt),
                Err(RunError::Limit("context tokens")) => break,
                Err(RunError::Model(
                    ModelError::Http {
                        status: 400 | 404 | 422,
                        ..
                    }
                    | ModelError::Provider {
                        code: Some(400 | 404 | 422),
                    },
                )) if !offered_tools.is_empty() => {
                    offered_tools = &[];
                    run.transition(RunState::PreparingContext)?;
                    continue;
                }
                Err(RunError::Limit(WALL_TIME) | RunError::Model(_)) => break,
                Err(error) => return Err(error),
            };
            store.record_model_attempt(pending_attempt).await?;
            if run.fence.cancellation.is_cancelled() {
                return Err(RunError::Cancelled);
            }
            if matches!(reason, FinishReason::Stop | FinishReason::Length)
                || (reason == FinishReason::ToolCalls
                    && matches!(final_answer, FinalAnswer::Deadline))
            {
                message.content.retain(
                    |part| matches!(part, Content::Text { text } if !text.trim().is_empty()),
                );
                message.metadata.continuation = None;
                if !message.content.is_empty() {
                    if reason != FinishReason::Length {
                        message.metadata.finish_reason = Some(FinishReason::Stop);
                    }
                    for part in &message.content {
                        if let Content::Text { text } = part
                            && let Some(issue) = run.evidence.conflict(text)
                        {
                            return Ok(Message::text(Role::Assistant, issue));
                        }
                    }
                    if matches!(final_answer, FinalAnswer::Rejections)
                        && let Content::Text { text } = &mut message.content[0]
                    {
                        text.insert_str(0, &format!("{}\n\n", recovery::EXHAUSTED));
                        message.metadata.usage_prefix = None;
                    }
                    return Ok(message);
                }
            }
            if reason != FinishReason::ToolCalls || offered_tools.is_empty() {
                break;
            }
            offered_tools = &[];
            run.transition(RunState::PreparingContext)?;
        }
        if run.fence.cancellation.is_cancelled() {
            return Err(RunError::Cancelled);
        }
        Ok(Message::text(Role::Assistant, fallback))
    }

    pub(super) async fn evaluate_stop_gate(
        &self,
        store: &mut dyn SessionStore,
        run: &mut Run<'_>,
        offered_tools: &[ToolDefinition],
        gate: &mut StopGateState,
    ) -> Result<Option<String>, RunError> {
        let offers_tasks = offered_tools
            .iter()
            .any(|tool| tool.name == MANAGE_TASKS_TOOL);
        let open_tasks = store
            .current_run_open_tasks()
            .await?
            .filter(|tasks| !tasks.from_prior_run);
        let has_open_tasks = open_tasks.as_ref().is_some_and(|s| s.total() > 0);
        let missing_plan =
            self.limits.expect_plan_submission && store.current_run_has_plan().await? != Some(true);
        let missing_task_list = self.limits.expect_task_list
            && offers_tasks
            && store.current_run_has_task_list().await? == Some(false);

        let (pending, in_progress, from_prior_run) =
            open_tasks.as_ref().map_or((0, 0, false), |summary| {
                (summary.pending, summary.in_progress, summary.from_prior_run)
            });

        let make_event =
            |action: &str, reason: &str, consecutive: usize, total: usize| PrematureStopGateEvent {
                action: action.into(),
                reason: reason.into(),
                open_pending: pending,
                open_in_progress: in_progress,
                from_prior_run,
                consecutive_reminders: consecutive,
                total_reminders: total,
            };

        if !has_open_tasks && !missing_plan && !missing_task_list {
            return Ok(None);
        }

        if run.fence.expired() && self.limits.expect_plan_submission {
            return Err(RunError::Limit(WALL_TIME));
        }
        if run.fence.expired() {
            run.premature_stop_exhausted = true;
            store
                .record_premature_stop_gate(make_event(
                    "accepted",
                    "deadline_expired",
                    gate.consecutive_reminders,
                    gate.total_reminders,
                ))
                .await?;
            return Ok(None);
        }
        if has_open_tasks && !offers_tasks {
            run.premature_stop_exhausted = true;
            if self.limits.expect_plan_submission {
                return Err(RunError::IncompletePlan);
            }
            store
                .record_premature_stop_gate(make_event(
                    "accepted",
                    "tools_unavailable",
                    gate.consecutive_reminders,
                    gate.total_reminders,
                ))
                .await?;
            return Ok(None);
        }

        if gate.consecutive_reminders < MAX_PREMATURE_STOP_REMINDERS
            && gate.total_reminders < MAX_TOTAL_PREMATURE_STOP_REMINDERS
        {
            gate.consecutive_reminders += 1;
            gate.total_reminders += 1;
            let (reason, instruction) = if let Some(summary) = open_tasks.filter(|s| s.total() > 0)
            {
                let reason = if summary.from_prior_run {
                    "open_tasks_prior_run"
                } else {
                    "open_tasks_current_run"
                };
                (reason, premature_stop_instruction(&summary))
            } else if missing_plan {
                ("missing_plan_submission", missing_plan_instruction())
            } else {
                (
                    "missing_execution_task_list",
                    missing_task_list_instruction(true, self.limits.expect_plan_submission),
                )
            };
            store
                .record_premature_stop_gate(make_event(
                    "rescued",
                    reason,
                    gate.consecutive_reminders,
                    gate.total_reminders,
                ))
                .await?;
            return Ok(Some(instruction));
        }

        if self.limits.expect_plan_submission {
            store
                .record_premature_stop_gate(make_event(
                    "incomplete",
                    "budget_exhausted",
                    gate.consecutive_reminders,
                    gate.total_reminders,
                ))
                .await?;
            return Err(RunError::IncompletePlan);
        }
        run.premature_stop_exhausted = true;
        store
            .record_premature_stop_gate(make_event(
                "accepted",
                "budget_exhausted",
                gate.consecutive_reminders,
                gate.total_reminders,
            ))
            .await?;
        Ok(None)
    }
}
pub(super) fn has_visible_text(message: &Message) -> bool {
    message
        .content
        .iter()
        .any(|part| matches!(part, Content::Text { text } if !text.trim().is_empty()))
}

pub(super) fn sanitize_task_description(description: &str) -> String {
    let sanitized: String = description
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let trimmed = sanitized.split_whitespace().collect::<Vec<_>>().join(" ");
    if trimmed.len() <= MAX_OPEN_TASK_EXAMPLE_BYTES {
        return trimmed;
    }
    let prefix = &trimmed[..trimmed.floor_char_boundary(MAX_OPEN_TASK_EXAMPLE_BYTES)];
    format!("{prefix}...")
}

pub(super) fn premature_stop_instruction(summary: &OpenTaskSummary) -> String {
    let mut examples: Vec<String> = summary
        .examples
        .iter()
        .map(|task| {
            let id_prefix = if task.id.trim().is_empty() {
                String::new()
            } else {
                format!("{} ", sanitize_task_description(&task.id))
            };
            format!(
                "[{id_prefix}{}] \"{}\"",
                task.status.as_str(),
                sanitize_task_description(&task.description)
            )
        })
        .collect();
    let remaining = summary.total().saturating_sub(summary.examples.len());
    if remaining > 0 {
        examples.push(format!("(+{remaining} more)"));
    }
    let scope_note = match (summary.from_prior_run, &summary.list_id) {
        (true, Some(list_id)) => format!(
            "An earlier turn's task list (`{}`) still has {} open task(s) ({} pending, {} in progress): {}.",
            sanitize_task_description(list_id),
            summary.total(),
            summary.pending,
            summary.in_progress,
            examples.join(", "),
        ),
        (true, None) => format!(
            "An earlier turn still has {} open task(s) ({} pending, {} in progress): {}.",
            summary.total(),
            summary.pending,
            summary.in_progress,
            examples.join(", "),
        ),
        (false, _) => format!(
            "The current run still has {} open task(s) ({} pending, {} in progress): {}.",
            summary.total(),
            summary.pending,
            summary.in_progress,
            examples.join(", "),
        ),
    };
    format!(
        "Your previous response ended with text only and no tool calls, so the run has not finished. \
         {scope_note} \
         Continue now: if your next step is an action, emit it as a tool call in your next response \
         instead of only announcing it. When a task is done, move it to a terminal status \
         (`completed`, `failed`, or `skipped`); if a task is blocked or no longer relevant, mark it \
         `failed`/`skipped` with a reason or use `ask_user`. Do not repeat your full answer; update the tasks with `manage_tasks` or briefly note why they remain open."
    )
}

pub(super) fn missing_plan_instruction() -> String {
    "Plan mode is still active. Submit an actionable request with submit_plan (awaiting_approval), use ask_user for a material blocker, or finish_discussion when offered for a purely informational question.".into()
}

pub(super) fn missing_task_list_instruction(plan_execution: bool, planning: bool) -> String {
    if plan_execution {
        concat!(
            "The approved plan needs an execution task list before work starts. ",
            "Call `manage_tasks` (`action: \"create\"`) now to create the execution task list ",
            "and begin executing the plan with tool calls."
        )
        .into()
    } else if planning {
        concat!(
            "Create an investigation task list before calling inspection tools. ",
            "Include `manage_tasks` (`action: \"create\"`) in your next response."
        )
        .into()
    } else {
        concat!(
            "Create a task list before calling work tools. ",
            "Include `manage_tasks` (`action: \"create\"`) in your next response."
        )
        .into()
    }
}
