use super::*;

impl Run<'_> {
    pub(super) async fn execute_batch(
        &mut self,
        tools: &dyn ToolRegistry,
        policy: &dyn ToolPolicy,
        store: &mut dyn SessionStore,
        proposal: ToolBatch,
        suspend: &CancellationToken,
    ) -> Result<(), RunError> {
        let mut waiting_since = None;
        // Questions are a barrier for the entire batch, including calls listed before them.
        for entry in proposal
            .calls
            .iter()
            .filter(|entry| entry.bound.call.name() == ASK_USER)
        {
            let id = entry
                .approval_id
                .ok_or_else(|| SessionError("User questions require a durable session.".into()))?;
            if matches!(
                store
                    .call(id, entry.bound.clone(), CallUpdate::Inspect)
                    .await?,
                CallState::Recorded(_)
            ) {
                continue;
            }
            if waiting_since.is_none() {
                self.fence.check()?;
                self.transition(RunState::WaitingForUser)?;
                waiting_since = Some(Instant::now());
            }
            let form = QuestionForm::from_call(&entry.bound.call).map_err(SessionError)?;
            (self.emit)(RunEvent::QuestionsRequested { id, form: &form });
            tokio::select! {
                biased;
                () = self.fence.cancellation.cancelled() => return Err(RunError::Cancelled),
                () = suspend.cancelled() => return Err(RunError::SuspendedForUser),
                result = store.wait_for_question(id) => result?,
            }
        }
        if let (Some(deadline), Some(started)) = (self.fence.deadline, waiting_since) {
            self.fence.deadline = deadline.checked_add(started.elapsed());
        }
        let mut failure = None;
        let decisions = match self.authorize(policy, store, &proposal.calls).await {
            Ok(decisions) => decisions,
            Err(error @ RunError::Limit(WALL_TIME)) => {
                failure = Some(error);
                vec![None; proposal.calls.len()]
            }
            Err(error) => return Err(error),
        };
        self.transition(RunState::ExecutingTools)?;
        let mut batch = vec![proposal.assistant];
        let mut only_rereads = !proposal.calls.is_empty();
        let mut calls = proposal.calls.iter().zip(decisions).enumerate().peekable();
        while let Some((position, (entry, existing))) = calls.next() {
            let mut group = vec![(position, entry, existing)];
            let parallel = failure.is_none()
                && group[0].2.is_none()
                && !entry.bound.manual
                && tools.supports_parallel(&entry.bound.call)
                && !is_harness_tool(entry.bound.call.name());
            if parallel {
                while group.len() < 16
                    && calls.peek().is_some_and(|(_, (entry, existing))| {
                        existing.is_none()
                            && !entry.bound.manual
                            && !is_harness_tool(entry.bound.call.name())
                            && tools.supports_parallel(&entry.bound.call)
                    })
                {
                    let (position, (entry, existing)) = calls.next().expect("peeked call");
                    group.push((position, entry, existing));
                }
            }

            for (_, entry, existing) in &mut group {
                if existing.is_none() {
                    if failure.is_none() {
                        failure = self.fence.check().err();
                    }
                    *existing = prepare_dispatch(store, entry, failure.is_some()).await?;
                }
            }

            if group.len() == 1
                && group[0].2.is_none()
                && matches!(
                    group[0].1.bound.call.name(),
                    MANAGE_TASKS_TOOL | SUBMIT_PLAN_TOOL
                )
            {
                let (position, entry, _) = group.pop().expect("single harness call");
                let call = &entry.bound.call;
                let (outcome, duration, stopped) = match self.fence.check() {
                    Ok(()) => {
                        let started = Instant::now();
                        let outcome = match call.name() {
                            MANAGE_TASKS_TOOL => match parse_task_command(call) {
                                Ok(cmd) => {
                                    let is_reorder =
                                        matches!(cmd, crate::planning::TaskCommand::Reorder { .. });
                                    match store.apply_task_command(cmd).await {
                                        Ok(list) => {
                                            (self.emit)(RunEvent::TaskListUpdated(&list));
                                            let mut result = compact_task_list_result(&list);
                                            if is_reorder {
                                                result["reordered"] = serde_json::json!(true);
                                            }
                                            ToolOutcome::Success { result }
                                        }
                                        Err(err) => ToolOutcome::Failed {
                                            message: err.0,
                                            code: Some(ToolFailureCode::InvalidArgument),
                                        },
                                    }
                                }
                                Err(message) => ToolOutcome::Failed {
                                    message,
                                    code: Some(ToolFailureCode::InvalidArgument),
                                },
                            },
                            SUBMIT_PLAN_TOOL => match parse_plan_command(call) {
                                Ok(cmd) => match store.apply_plan_command(cmd).await {
                                    Ok(plan) => {
                                        (self.emit)(RunEvent::PlanUpdated(&plan));
                                        ToolOutcome::Success {
                                            result: compact_plan_result(&plan),
                                        }
                                    }
                                    Err(err) => ToolOutcome::Failed {
                                        message: err.0,
                                        code: Some(ToolFailureCode::InvalidArgument),
                                    },
                                },
                                Err(message) => ToolOutcome::Failed {
                                    message,
                                    code: Some(ToolFailureCode::InvalidArgument),
                                },
                            },
                            _ => unreachable!(),
                        };
                        (outcome, Some(elapsed_ms(started)), None)
                    }
                    Err(error) => (ToolOutcome::Skipped, None, Some(error)),
                };
                failure = failure.or(stopped);
                if let Some(id) = entry.approval_id {
                    store
                        .call(
                            id,
                            entry.bound.clone(),
                            CallUpdate::Record {
                                outcome: outcome.clone(),
                                context_omitted: false,
                            },
                        )
                        .await?;
                }
                if let Some(duration_ms) = duration {
                    store
                        .record_tool_dispatch(ToolDispatch {
                            position,
                            duration_ms,
                            outcome: outcome.category(),
                        })
                        .await?;
                }
                batch.push(tool_message(call.id(), &outcome));
                continue;
            }

            for (_, entry, existing) in &group {
                if existing.is_none() {
                    (self.emit)(RunEvent::ToolStarted {
                        call: &entry.bound.call,
                    });
                }
            }
            let fence = &self.fence;
            let history = store.history();
            let run_call = |index: usize| {
                let pending = group.get(index).and_then(|(_, entry, existing)| {
                    existing.is_none().then_some(&entry.bound.call)
                });
                async move {
                    match pending {
                        Some(call) if call.name() == context::READ_OUTPUT => match fence.check() {
                            Ok(()) => {
                                let started = Instant::now();
                                let outcome = context::read_output(history, call);
                                Some((outcome, Some(elapsed_ms(started)), None))
                            }
                            Err(error) => Some((ToolOutcome::Skipped, None, Some(error))),
                        },
                        Some(call) => Some(dispatch(fence, tools, call).await),
                        None => None,
                    }
                }
            };
            let outcomes = if group.len() == 1 {
                vec![run_call(0).await]
            } else {
                let mut futs: Vec<_> = (0..group.len()).map(|i| Box::pin(run_call(i))).collect();
                let mut results: Vec<Option<_>> = (0..group.len()).map(|_| None).collect();
                let mut remaining = futs.len();
                std::future::poll_fn(|cx| {
                    for (idx, fut) in futs.iter_mut().enumerate() {
                        if results[idx].is_none()
                            && let std::task::Poll::Ready(val) = fut.as_mut().poll(cx)
                        {
                            results[idx] = Some(val);
                            remaining -= 1;
                        }
                    }
                    if remaining == 0 {
                        std::task::Poll::Ready(())
                    } else {
                        std::task::Poll::Pending
                    }
                })
                .await;
                results.into_iter().map(Option::unwrap).collect()
            };
            for (_, entry, existing) in &group {
                if existing.is_none() {
                    (self.emit)(RunEvent::ToolFinished {
                        call_id: entry.bound.call.id(),
                    });
                }
            }
            for ((position, entry, existing), dispatched) in group.into_iter().zip(outcomes) {
                let outcome = if let Some((outcome, duration, stopped)) = dispatched {
                    failure = failure.or(stopped);
                    if let Some(id) = entry.approval_id {
                        store
                            .call(
                                id,
                                entry.bound.clone(),
                                CallUpdate::Record {
                                    outcome: outcome.clone(),
                                    context_omitted: false,
                                },
                            )
                            .await?;
                    }
                    if let Some(duration_ms) = duration {
                        store
                            .record_tool_dispatch(ToolDispatch {
                                position,
                                duration_ms,
                                outcome: outcome.category(),
                            })
                            .await?;
                    }
                    outcome
                } else {
                    existing.expect("prepared call outcome")
                };
                let call = &entry.bound.call;
                only_rereads &= self.reads.is_reread(call, &outcome);
                batch.push(tool_message(call.id(), &outcome));
            }
        }
        self.transition(RunState::RecordingResults)?;
        let recorded_from = store.history().len();
        store.close_batch(batch).await?;
        self.reads.repeated_batches = if only_rereads {
            self.reads.repeated_batches + 1
        } else {
            0
        };
        for message in &store.history()[recorded_from..] {
            if let [Content::ToolResult { call_id, result }] = message.content.as_slice() {
                let name = proposal
                    .calls
                    .iter()
                    .find(|entry| entry.bound.call.id() == call_id)
                    .map_or("tool", |entry| entry.bound.call.name());
                (self.emit)(RunEvent::ToolResult {
                    call_id,
                    name,
                    result,
                });
            }
        }
        failure.map_or_else(|| self.fence.check(), Err)
    }
}
async fn prepare_dispatch(
    store: &mut dyn SessionStore,
    entry: &BatchCall,
    stopped: bool,
) -> Result<Option<ToolOutcome>, RunError> {
    if let Some(id) = entry.approval_id {
        if stopped {
            let state = store
                .call(id, entry.bound.clone(), CallUpdate::Invalidate)
                .await?;
            return Ok(Some(match state {
                CallState::Denied => ToolOutcome::Denied,
                CallState::Recorded(outcome) => outcome,
                _ => ToolOutcome::Skipped,
            }));
        }
        store
            .call(id, entry.bound.clone(), CallUpdate::Claim)
            .await?;
        store
            .call(id, entry.bound.clone(), CallUpdate::Start)
            .await?;
    }
    Ok(stopped.then_some(ToolOutcome::Skipped))
}

async fn dispatch(
    fence: &RunFence,
    tools: &dyn ToolRegistry,
    call: &ValidatedCall,
) -> (ToolOutcome, Option<u64>, Option<RunError>) {
    if let Err(error) = fence.check() {
        return (ToolOutcome::Skipped, None, Some(error));
    }
    let started = Instant::now();
    let cancellation = fence.cancellation.child_token();
    let execution = tools.execute(call, &cancellation);
    tokio::pin!(execution);
    let (outcome, stopped) = match fence.wait(&mut execution).await {
        Ok(outcome) => (outcome, None),
        Err(error) => {
            cancellation.cancel();
            let mut outcome = if tools.awaits_cancellation() {
                execution.await
            } else {
                ToolOutcome::Interrupted { result: None }
            };
            if matches!(error, RunError::Limit(WALL_TIME))
                && let ToolOutcome::Interrupted {
                    result: Some(result),
                } = &mut outcome
                && result["interruption_reason"] == "cancelled"
            {
                result["interruption_reason"] = "run_deadline".into();
            }
            (outcome, Some(error))
        }
    };
    (outcome, Some(elapsed_ms(started)), stopped)
}
