use super::*;

impl Agent<'_> {
    pub(super) async fn run_turns(
        &self,
        store: &mut dyn SessionStore,
        queue: &mut RunQueue,
        prompt: Option<Message>,
        resumed: Option<ToolBatch>,
        run: &mut Run<'_>,
    ) -> Result<Message, RunError> {
        if prompt.is_none() {
            let history = store.history();
            let start = store.task_start().unwrap_or_else(|| {
                history
                    .iter()
                    .rposition(|m| m.role == Role::User)
                    .unwrap_or(history.len())
            });
            run.evidence.restore(history, start);
        }
        if let Some(message) = prompt {
            run.task_start = Some(store.history().len());
            store.append(vec![message]).await?;
        }
        let capabilities = self
            .provider
            .capabilities(self.model)
            .ok_or(RunError::UnknownModel)?;
        let tools = if capabilities.supports_tools {
            self.tools.definitions()
        } else {
            &[]
        };
        self.limits.tokens.validate().map_err(ModelError::Request)?;
        if tools
            .iter()
            .any(|tool| tool.name == context::READ_OUTPUT || context::records::reserved(&tool.name))
        {
            return Err(
                ModelError::Request("history retrieval tools are reserved by the session").into(),
            );
        }
        let budget = Budget::resolve(
            &self.limits,
            capabilities,
            self.provider.allows_provider_selected_output(self.model),
        );

        let planning = self.limits.expect_plan_submission;
        if planning && !tools.iter().any(|tool| tool.name == SUBMIT_PLAN_TOOL) {
            return Err(ModelError::Request(
                "Plan mode requires a tool-capable model with submit_plan",
            )
            .into());
        }
        let mut gate = StopGateState::default();
        if let Some(batch) = resumed {
            run.transition(RunState::ValidatingTools)?;
            let mut resume_tools = tools.to_vec();
            if capabilities.supports_tools
                && batch
                    .calls
                    .iter()
                    .any(|call| call.bound.call.name() == context::READ_OUTPUT)
            {
                resume_tools.push(context::read_output_definition());
            }
            if capabilities.supports_tools
                && batch
                    .calls
                    .iter()
                    .any(|entry| context::records::reserved(entry.bound.call.name()))
            {
                resume_tools.extend(context::records::definitions());
            }
            let calls = self.bind_calls(store.history(), &batch.assistant, &resume_tools)?;
            if !calls
                .iter()
                .eq(batch.calls.iter().map(|entry| &entry.bound))
            {
                return Err(SessionError(
                    "suspended tool arguments or approval requirements changed".into(),
                )
                .into());
            }
            match run
                .execute_batch(self.tools, self.policy, store, batch, &queue.suspend)
                .await
            {
                Ok(()) => (),
                Err(RunError::Limit(WALL_TIME)) => (),
                Err(error) => return Err(error),
            }
        }

        let mut replay_warned = false;
        let mut verification_warned = false;
        let mut recovering_length = false;
        let mut length_recovery_used = false;
        let mut tool_correction_used = false;
        let mut parse_corrections_used = 0usize;
        let mut empty_stop_retries_used = 0usize;
        let mut tool_correction: Option<String> = None;
        loop {
            let wall_time_reached = match run.fence.check() {
                Ok(()) => false,
                Err(RunError::Limit(WALL_TIME)) => true,
                Err(error) => return Err(error),
            };
            // A deadline reached during context preparation can re-enter this
            // loop to request a final answer with tools disabled.
            if run.state != RunState::PreparingContext {
                run.transition(RunState::PreparingContext)?;
            }
            let steering = queue.take_steering();
            if !steering.is_empty() {
                store.append(steering).await?;
            }
            if !store
                .history()
                .iter()
                .any(|message| message.role == Role::User)
            {
                return Err(RunError::EmptySession);
            }
            if planning && wall_time_reached {
                return Err(RunError::Limit(WALL_TIME));
            }
            if wall_time_reached {
                return self
                    .finish_with_text(store, run, tools, budget, FinalAnswer::Deadline)
                    .await;
            }
            let instruction = if recovering_length {
                Some(concat!(
                    "The previous response hit its output limit. Give a shorter answer using ",
                    "the conversation and completed tool results. State what remains unfinished."
                ))
            } else if run.reads.repeated_batches >= 2 {
                Some(concat!(
                    "The last two tool batches only reread file pages already seen. ",
                    "Reuse those results and only call tools for new evidence."
                ))
            } else {
                run.evidence.guidance()
            };
            let offered_tools = if recovering_length { &[] } else { tools };
            let correction = tool_correction.take();
            let instructions = if let Some(instruction) = correction.as_deref().or(instruction) {
                let mut instructions = self.instructions.to_vec();
                instructions.push(Message::text(Role::System, instruction));
                std::borrow::Cow::Owned(instructions)
            } else {
                std::borrow::Cow::Borrowed(self.instructions)
            };
            let prompt = Prompt {
                provider: self.provider.name(),
                model: self.model,
                instructions: &instructions,
                tools: offered_tools,
                choice: None,
                retrieval: capabilities.supports_tools && !recovering_length,
                task_start: run.task_start,
                reasoning: run.reasoning,
            };
            let (mut assistant, reason, offered_tools) = match run
                .request_turn(self.provider, store, &prompt, budget, run.fence.deadline)
                .await
            {
                Ok(turn) => turn,
                Err(RunError::Limit(WALL_TIME)) => continue,
                Err(RunError::Limit("context tokens")) if run.fence.expired() => {
                    return self
                        .finish_with_text(store, run, tools, budget, FinalAnswer::Deadline)
                        .await;
                }
                Err(error) => return Err(error),
            };
            if run.fence.cancellation.is_cancelled() {
                return Err(RunError::Cancelled);
            }

            let calls: Vec<_> = assistant
                .content
                .iter()
                .filter_map(|block| match block {
                    Content::ToolCall(call) => Some(call),
                    _ => None,
                })
                .collect();
            match reason {
                FinishReason::Stop if calls.is_empty() => {
                    if !queue.steering.is_empty() {
                        store.append(vec![assistant]).await?;
                        if recovering_length {
                            recovering_length = false;
                            run.partial = None;
                        }
                        continue;
                    }
                    if !has_visible_text(&assistant) {
                        if !run.fence.expired() && empty_stop_retries_used < MAX_EMPTY_STOP_RETRIES
                        {
                            empty_stop_retries_used += 1;
                            tool_correction = Some(EMPTY_STOP_INSTRUCTION.into());
                            continue;
                        }
                        return Err(if recovering_length {
                            RunError::Truncated
                        } else {
                            ModelError::Interrupted.into()
                        });
                    }
                    if let Some(issue) = assistant.content.iter().find_map(|part| match part {
                        Content::Text { text } => run.evidence.conflict(text),
                        _ => None,
                    }) {
                        if !verification_warned && !recovering_length {
                            verification_warned = true;
                            tool_correction = Some(format!(
                                "The proposed answer contradicts recorded evidence. {issue} Correct the answer using observed results."
                            ));
                            continue;
                        }
                        if planning {
                            return Err(RunError::IncompletePlan);
                        }
                        run.premature_stop_exhausted = true;
                        return Ok(Message::text(Role::Assistant, issue));
                    }
                    if let Some(instruction) = self
                        .evaluate_stop_gate(
                            store,
                            run,
                            &offered_tools,
                            recovering_length,
                            &mut gate,
                        )
                        .await?
                    {
                        if !planning {
                            store.append(vec![assistant]).await?;
                        }
                        tool_correction = Some(instruction);
                        continue;
                    }
                    return Ok(assistant);
                }
                FinishReason::ToolCalls if run.fence.expired() => continue,
                FinishReason::ToolCalls if calls.is_empty() => {
                    return Err(ModelError::Protocol("tool finish without offered calls").into());
                }
                // Steering received while streaming can supersede a proposed batch before approval.
                FinishReason::ToolCalls if !queue.steering.is_empty() => continue,
                FinishReason::ToolCalls if offered_tools.is_empty() => {
                    return self
                        .finish_with_text(store, run, &[], budget, FinalAnswer::NoToolsOffered)
                        .await;
                }
                FinishReason::ToolCalls => {
                    run.transition(RunState::ValidatingTools)?;
                    let calls = match self.bind_calls(store.history(), &assistant, &offered_tools) {
                        Ok(calls) => calls,
                        Err(
                            error @ RunError::Tool {
                                source: ToolError::InvalidJson { .. },
                                ..
                            },
                        ) if parse_corrections_used < MAX_PARSE_CORRECTIONS
                            && store.claim_tool_correction(CorrectionKind::Parse).await? =>
                        {
                            parse_corrections_used += 1;
                            tool_correction = Some(format!(
                                "The entire previous tool batch was rejected before any approval or execution. \
                                 {error}. Re-emit the complete tool batch as valid JSON objects using only \
                                 currently offered tools and fields, or answer with text explaining what could \
                                 not be verified. Continue from completed tool results and avoid repeating \
                                 earlier completed actions."
                            ));
                            continue;
                        }
                        Err(error @ RunError::Tool { .. })
                            if !matches!(
                                error,
                                RunError::Tool {
                                    source: ToolError::InvalidJson { .. },
                                    ..
                                }
                            ) && !tool_correction_used
                                && store.claim_tool_correction(CorrectionKind::Schema).await? =>
                        {
                            tool_correction_used = true;
                            tool_correction = Some(format!(
                                "The entire previous tool batch was rejected before any approval or execution. \
                                 {error}. Correct the batch using tools currently offered, or answer with text \
                                 and explain any verification you could not perform. \
                                 Continue from completed tool results and avoid repeating completed actions."
                            ));
                            continue;
                        }
                        Err(error) => return Err(error),
                    };
                    if self.limits.expect_task_list
                        && store.current_run_has_task_list().await? == Some(false)
                        && !(calls.len() == 1
                            && (calls[0].call.name() == ASK_USER
                                || (calls[0].call.name() == MANAGE_TASKS_TOOL
                                    && calls[0]
                                        .call
                                        .arguments()
                                        .get("action")
                                        .and_then(serde_json::Value::as_str)
                                        == Some("create"))))
                    {
                        if gate.total_reminders >= MAX_TOTAL_PREMATURE_STOP_REMINDERS {
                            return Err(RunError::Limit("execution task list required"));
                        }
                        gate.total_reminders += 1;
                        tool_correction = Some(format!(
                            "No calls were executed. Issue the task list creation call alone. {}",
                            missing_task_list_instruction()
                        ));
                        continue;
                    }
                    let mut ready_title = None;
                    if planning {
                        let finish = calls.iter().find(|entry| {
                            matches!(
                                entry.call.name(),
                                SUBMIT_PLAN_TOOL | crate::planning::FINISH_DISCUSSION
                            )
                        });
                        if let Some(entry) = finish {
                            let pending = store
                                .current_run_open_tasks()
                                .await?
                                .is_some_and(|tasks| !tasks.from_prior_run && tasks.total() > 0);
                            let discussion =
                                entry.call.name() == crate::planning::FINISH_DISCUSSION;
                            let answer = entry
                                .call
                                .arguments()
                                .get("answer")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or_default()
                                .trim();
                            if calls.len() != 1 || pending || (discussion && answer.is_empty()) {
                                if gate.total_reminders >= MAX_TOTAL_PREMATURE_STOP_REMINDERS {
                                    return Err(RunError::IncompletePlan);
                                }
                                gate.total_reminders += 1;
                                tool_correction=Some("No calls were executed. Close investigation tasks first, then issue one final call alone with a complete plan or informational answer.".into());
                                continue;
                            }
                            if discussion {
                                assistant.content = vec![Content::Text {
                                    text: answer.to_owned(),
                                }];
                                assistant.metadata.finish_reason = Some(FinishReason::Stop);
                                assistant.metadata.continuation = None;
                                assistant.metadata.usage_prefix = None;
                                return Ok(assistant);
                            }
                            if let Ok(cmd) = parse_plan_command(&entry.call)
                                && cmd.status == crate::planning::PlanStatus::AwaitingApproval
                            {
                                ready_title = Some(cmd.title);
                            }
                        }
                    }
                    if let Some(warning) = run.evidence.replay_warning(&calls) {
                        if replay_warned {
                            if planning {
                                return Err(RunError::IncompletePlan);
                            }
                            run.premature_stop_exhausted = true;
                            return Ok(Message::text(Role::Assistant, warning));
                        }
                        replay_warned = true;
                        tool_correction = Some(warning.to_owned());
                        continue;
                    }
                    let batch = store.propose(assistant, calls).await?;
                    match run
                        .execute_batch(self.tools, self.policy, store, batch, &queue.suspend)
                        .await
                    {
                        Ok(()) => {
                            if let Some(title) = ready_title
                                && store.current_run_has_plan().await? == Some(true)
                                && queue.steering.is_empty()
                            {
                                run.transition(RunState::PreparingContext)?;
                                return Ok(Message::text(
                                    Role::Assistant,
                                    format!("The plan for {title} is ready for review."),
                                ));
                            }
                            run.evidence.advance();
                            gate.consecutive_reminders = 0;
                        }
                        Err(RunError::Limit(WALL_TIME)) => (),
                        Err(error) => return Err(error),
                    }
                }
                FinishReason::Stop => {
                    return Err(ModelError::Protocol("stop contained tool calls").into());
                }
                FinishReason::Length => {
                    assistant.content.retain(
                        |part| matches!(part, Content::Text { text } if !text.trim().is_empty()),
                    );
                    assistant.metadata.continuation = None;
                    if !assistant.content.is_empty() {
                        run.partial = Some(assistant);
                    }
                    if length_recovery_used {
                        return Err(RunError::Truncated);
                    }
                    recovering_length = true;
                    length_recovery_used = true;
                }
                FinishReason::ContentFilter => return Err(RunError::Filtered),
                FinishReason::Unknown(_) => return Err(RunError::UnsupportedFinish),
            }
        }
    }
}
impl Run<'_> {
    pub(super) async fn request_turn<'a>(
        &mut self,
        provider: &dyn ModelProvider,
        store: &mut dyn SessionStore,
        prompt: &Prompt<'a>,
        budget: Budget,
        deadline: Option<Instant>,
    ) -> Result<
        (
            Message,
            FinishReason,
            std::borrow::Cow<'a, [ToolDefinition]>,
        ),
        RunError,
    > {
        let mut rejected = None;
        loop {
            self.fence.check_until(deadline)?;
            let prepare_timer = crate::perf::CONTEXT_NS.timer();
            let prepared = match context::prepare_cached(
                store,
                prompt,
                budget,
                rejected,
                &mut self.projection,
                Some(context::Writer {
                    provider,
                    fence: &self.fence,
                    deadline,
                }),
            )
            .await
            {
                Err(RunError::Limit("context tokens")) if rejected.is_some() => {
                    return Err(ModelError::ContextOverflow.into());
                }
                result => result?,
            };
            drop(prepare_timer);
            let request = ModelRequest {
                model: prompt.model,
                messages: &prepared.messages,
                tools: &prepared.tools,
                tool_choice: prompt.choice,
                max_output_tokens: prepared.output,
                reasoning: prompt.reasoning,
            };
            let attempt = ModelAttempt {
                requested_output_tokens: prepared.output,
                output_limit_source: prepared.source,
                estimated_input_tokens: Some(prepared.input),
                context_window_tokens: Some(budget.window()),
                context_limit_fallback: budget.fallback,
                context_overflow: false,
                usage: None,
                finish_reason: None,
                duration_ms: None,
                provider_requests: 0,
                provider_retries: 0,
                outcome: None,
            };
            match self
                .model_turn(provider, request, attempt, store, deadline)
                .await
            {
                Ok((message, reason)) => return Ok((message, reason, prepared.tools)),
                Err(RunError::Model(ModelError::ContextOverflow)) if rejected.is_none() => {
                    rejected = Some(Rejected {
                        input: prepared.input,
                        output: prepared.output,
                        prefix: context::request_prefix(
                            &prepared.messages,
                            &Prompt {
                                tools: &prepared.tools,
                                ..*prompt
                            },
                        ),
                    });
                    self.transition(RunState::PreparingContext)?;
                }
                Err(error) => return Err(error),
            }
        }
    }

    pub(super) async fn model_turn(
        &mut self,
        provider: &dyn ModelProvider,
        request: ModelRequest<'_>,
        mut attempt: ModelAttempt,
        store: &mut dyn SessionStore,
        deadline: Option<Instant>,
    ) -> Result<(Message, FinishReason), RunError> {
        self.fence.check_until(deadline)?;
        let preview = store.begin_preview().await?;
        if let Some(id) = preview {
            (self.emit)(RunEvent::PreviewStarted { id });
        }
        self.transition(RunState::WaitingForModel)?;
        let mut response = Response::new(provider.name(), request.model);
        let mut requests = 0_u32;
        let mut state_error = None;
        // Hold speculative text only when a contradictory final answer is possible.
        let review = self.evidence.needs_review();
        let mut sink = |event| {
            if matches!(event, ModelEvent::RequestAttempted) {
                requests = requests.saturating_add(1);
                return Ok(());
            }
            if matches!(event, ModelEvent::Started { .. })
                && self.state == RunState::WaitingForModel
                && let Err(error) =
                    transition(&mut self.state, self.emit, RunState::StreamingResponse)
            {
                state_error = Some(error);
                return Err(ModelError::Interrupted);
            }
            response.apply(event, |event| {
                if !review || !matches!(event, RunEvent::TextDelta(_)) {
                    (self.emit)(event);
                }
            })
        };
        let started = Instant::now();
        let terminal = self
            .fence
            .wait_until(deadline, async {
                let _timer = crate::perf::MODEL_NS.timer();
                provider.stream(request.clone(), &mut sink).await
            })
            .await
            .and_then(|result| result.map_err(Into::into));
        let terminal = state_error.map_or(terminal, Err);
        attempt.duration_ms = Some(elapsed_ms(started));
        attempt.provider_requests = requests;
        attempt.provider_retries = requests.saturating_sub(1);
        attempt.usage = response.usage();
        attempt.finish_reason = terminal.as_ref().ok().map(|reason| match reason {
            FinishReason::Unknown(_) => FinishReason::Unknown("unsupported".into()),
            reason => reason.clone(),
        });
        attempt.context_overflow =
            matches!(&terminal, Err(RunError::Model(ModelError::ContextOverflow)));
        let completed = terminal.and_then(|reason| {
            let mut message = response.into_message(reason.clone())?;
            message.metadata.stream_id = preview;
            if review {
                for block in &message.content {
                    if let Content::Text { text } = block
                        && self.evidence.conflict(text).is_none()
                    {
                        (self.emit)(RunEvent::TextDelta(text));
                    }
                }
            }
            if matches!(reason, FinishReason::Stop | FinishReason::ToolCalls)
                && message
                    .metadata
                    .usage
                    .as_ref()
                    .is_some_and(|usage| usage.prompt_tokens > 0 && usage.completion_tokens > 0)
            {
                message.metadata.usage_prefix = Some(context::cached_usage_prefix(
                    self.projection.as_ref(),
                    provider.name(),
                    &request,
                    &message,
                ));
            }
            Ok((message, reason))
        });
        let outcome = match &completed {
            Ok((_, reason)) => ModelOutcome::Finished(reason.clone()),
            Err(RunError::Model(error)) => ModelOutcome::Failed(error.clone()),
            Err(RunError::Cancelled) => ModelOutcome::Failed(ModelError::Cancelled),
            Err(_) => ModelOutcome::Failed(ModelError::Interrupted),
        };
        attempt.outcome = Some(attempt_outcome(completed.as_ref().err()));
        (self.emit)(RunEvent::ModelEnded(&outcome));
        self.model_outcome = Some(outcome);
        store.record_model_attempt(attempt).await?;
        completed
    }
}
pub(super) fn attempt_outcome(error: Option<&RunError>) -> ModelAttemptOutcome {
    use ModelAttemptOutcome::*;
    match error {
        None => Finished,
        Some(RunError::Model(ModelError::ContextOverflow)) => ContextOverflow,
        Some(RunError::Model(ModelError::Http { .. })) => HttpError,
        Some(RunError::Model(ModelError::Provider { .. })) => ProviderError,
        Some(RunError::Model(ModelError::Transport)) => TransportError,
        Some(RunError::Model(ModelError::Protocol(_))) => ProtocolError,
        Some(RunError::Model(ModelError::Request(_))) => InvalidRequest,
        Some(RunError::Cancelled | RunError::Model(ModelError::Cancelled)) => Cancelled,
        Some(RunError::Limit(WALL_TIME)) => Deadline,
        _ => Interrupted,
    }
}
