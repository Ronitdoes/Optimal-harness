use super::*;

impl Run<'_> {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn execute_batch(
        &mut self,
        tools: &dyn ToolRegistry,
        policy: &dyn ToolPolicy,
        store: &mut dyn SessionStore,
        proposal: ToolBatch,
        pre_decisions: Option<Vec<Option<ToolOutcome>>>,
        pre_claimed: bool,
        suspend: &CancellationToken,
    ) -> Result<(), RunError> {
        let mut waiting_since = None;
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
        let decisions = if let Some(prepared) = pre_decisions {
            self.transition(RunState::AwaitingApproval)?;
            if let Err(error @ RunError::Limit(WALL_TIME)) = self.fence.check() {
                failure = Some(error);
            }
            prepared
        } else {
            match self.authorize(policy, store, &proposal.calls).await {
                Ok(decisions) => decisions,
                Err(error @ RunError::Limit(WALL_TIME)) => {
                    failure = Some(error);
                    vec![None; proposal.calls.len()]
                }
                Err(error) => return Err(error),
            }
        };
        self.transition(RunState::ExecutingTools)?;
        let mut batch = vec![proposal.assistant];
        let mut only_rereads = !proposal.calls.is_empty();
        let mut only_sleeps = !proposal.calls.is_empty();
        let mut batch_closed = false;
        let mut skip_desktop_tail = false;
        let mut calls = proposal.calls.iter().zip(decisions).enumerate().peekable();
        while let Some((position, (entry, existing))) = calls.next() {
            let mut group = vec![(position, entry, existing)];
            let first = &entry.bound.call;
            let parallel = failure.is_none()
                && group[0].2.is_none()
                && !first.requires_desktop_approval()
                && tools.supports_parallel(first)
                && !is_harness_tool(first.name());
            if parallel {
                let mut used_keys = std::collections::HashSet::new();
                if let Some(key) = tools.exclusive_path_key(first) {
                    used_keys.insert(key);
                }
                let keyed = !used_keys.is_empty();
                while (!entry.bound.manual || keyed)
                    && group.len() < 16
                    && let Some((_, (next, existing))) = calls.peek()
                {
                    let call = &next.bound.call;
                    if existing.is_some()
                        || next.bound.manual != entry.bound.manual
                        || is_harness_tool(call.name())
                        || !tools.supports_parallel(call)
                        || (keyed && call.name() != first.name())
                    {
                        break;
                    }
                    match tools.exclusive_path_key(call) {
                        Some(key) if keyed => {
                            if !used_keys.insert(key) {
                                break;
                            }
                        }
                        None if !keyed => {}
                        _ => break,
                    }
                    let (position, (entry, existing)) = calls.next().expect("peeked call");
                    group.push((position, entry, existing));
                }
            }

            let mut pre_claimed_skips = Vec::new();
            if failure.is_none() {
                failure = self.fence.check().err();
            }
            if failure.is_some() || skip_desktop_tail {
                for (_, entry, existing) in &mut group {
                    if existing.is_none() {
                        if pre_claimed {
                            pre_claimed_skips.push(crate::session::ToolRecordEntry {
                                approval_id: entry.approval_id,
                                bound: entry.bound.clone(),
                                outcome: ToolOutcome::Skipped,
                                context_omitted: false,
                                dispatch: None,
                            });
                            *existing = Some(ToolOutcome::Skipped);
                        } else {
                            *existing = prepare_dispatch(store, entry, true).await?;
                        }
                    }
                }
            } else if !pre_claimed {
                let claims: Vec<_> = group
                    .iter()
                    .filter(|(_, _, existing)| existing.is_none())
                    .filter_map(|(_, entry, _)| {
                        entry.approval_id.map(|id| (id, entry.bound.clone()))
                    })
                    .collect();
                if !claims.is_empty() {
                    store.claim_and_start_batch(claims).await?;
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
                if entry.approval_id.is_some() || duration.is_some() {
                    store
                        .record_batch(vec![crate::session::ToolRecordEntry {
                            approval_id: entry.approval_id,
                            bound: entry.bound.clone(),
                            outcome: outcome.clone(),
                            context_omitted: false,
                            dispatch: duration.map(|duration_ms| ToolDispatch {
                                position,
                                duration_ms,
                                outcome: outcome.category(),
                            }),
                        }])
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
            let checkpoints = store.checkpoints();
            let (out_tx, mut out_rx) =
                tokio::sync::mpsc::unbounded_channel::<(String, String, String)>();
            let run_call = |index: usize| {
                let pending = group.get(index).and_then(|(_, entry, existing)| {
                    existing.is_none().then_some(&entry.bound.call)
                });
                let tx = out_tx.clone();
                async move {
                    match pending {
                        Some(call)
                            if call.name() == context::READ_OUTPUT
                                || context::records::reserved(call.name()) =>
                        {
                            match fence.check() {
                                Ok(()) => {
                                    let started = Instant::now();
                                    let outcome = if call.name() == context::READ_OUTPUT {
                                        context::read_output(history, call)
                                    } else {
                                        context::records::retrieve(history, checkpoints, call)
                                    };
                                    Some((outcome, Some(elapsed_ms(started)), None))
                                }
                                Err(error) => Some((ToolOutcome::Skipped, None, Some(error))),
                            }
                        }
                        Some(call) => {
                            let sink = |stdout: &str, stderr: &str| {
                                let _ = tx.send((
                                    call.id().to_owned(),
                                    stdout.to_owned(),
                                    stderr.to_owned(),
                                ));
                            };
                            Some(dispatch(fence, tools, call, Some(&sink)).await)
                        }
                        None => None,
                    }
                }
            };
            let batch_edit_calls: Option<Vec<ValidatedCall>> = (group.len() >= 2
                && failure.is_none()
                && group.iter().all(|(_, entry, existing)| {
                    existing.is_none() && entry.bound.call.name() == "edit_file"
                }))
            .then(|| {
                group
                    .iter()
                    .map(|(_, entry, _)| entry.bound.call.clone())
                    .collect()
            });
            let outcomes = if let Some(edit_calls) = batch_edit_calls.as_deref() {
                let cancellation = self.fence.cancellation.child_token();
                if let Some(batch_future) = tools.execute_batch_edits(edit_calls, &cancellation) {
                    let started = Instant::now();
                    tokio::pin!(batch_future);
                    let (results, mut batch_stopped) = match self
                        .fence
                        .wait(&mut batch_future)
                        .await
                    {
                        Ok(results) => (results, None),
                        Err(error) => {
                            cancellation.cancel();
                            let results = if tools.awaits_cancellation() {
                                batch_future.await
                            } else {
                                vec![ToolOutcome::Interrupted { result: None }; edit_calls.len()]
                            };
                            (results, Some(error))
                        }
                    };
                    let duration = Some(elapsed_ms(started));
                    for (_, entry, _) in &group {
                        (self.emit)(RunEvent::ToolFinished {
                            call_id: entry.bound.call.id(),
                        });
                    }
                    results
                        .into_iter()
                        .map(|outcome| Some((outcome, duration, batch_stopped.take())))
                        .collect()
                } else {
                    use futures_util::{StreamExt, stream::FuturesUnordered};
                    let mut pending = FuturesUnordered::new();
                    for index in 0..group.len() {
                        let call = run_call(index);
                        pending.push(async move { (index, call.await) });
                    }
                    let mut results: Vec<Option<_>> = (0..group.len()).map(|_| None).collect();
                    loop {
                        tokio::select! {
                            biased;
                            Some((call_id, stdout, stderr)) = out_rx.recv() => {
                                (self.emit)(RunEvent::ToolOutput {
                                    call_id: &call_id,
                                    stdout: &stdout,
                                    stderr: &stderr,
                                });
                            }
                            next = pending.next() => {
                                let Some((index, value)) = next else {
                                    break;
                                };
                                if value.is_some() {
                                    (self.emit)(RunEvent::ToolFinished {
                                        call_id: group[index].1.bound.call.id(),
                                    });
                                }
                                results[index] = Some(value);
                            }
                        }
                    }
                    drop(out_tx);
                    while let Ok((call_id, stdout, stderr)) = out_rx.try_recv() {
                        (self.emit)(RunEvent::ToolOutput {
                            call_id: &call_id,
                            stdout: &stdout,
                            stderr: &stderr,
                        });
                    }
                    results.into_iter().map(Option::unwrap).collect()
                }
            } else if group.len() == 1 {
                let exec = run_call(0);
                tokio::pin!(exec);
                let value = loop {
                    tokio::select! {
                        biased;
                        Some((call_id, stdout, stderr)) = out_rx.recv() => {
                            (self.emit)(RunEvent::ToolOutput {
                                call_id: &call_id,
                                stdout: &stdout,
                                stderr: &stderr,
                            });
                        }
                        value = &mut exec => break value,
                    }
                };
                drop(out_tx);
                while let Ok((call_id, stdout, stderr)) = out_rx.try_recv() {
                    (self.emit)(RunEvent::ToolOutput {
                        call_id: &call_id,
                        stdout: &stdout,
                        stderr: &stderr,
                    });
                }
                if value.is_some() {
                    (self.emit)(RunEvent::ToolFinished {
                        call_id: group[0].1.bound.call.id(),
                    });
                }
                vec![value]
            } else {
                use futures_util::{StreamExt, stream::FuturesUnordered};
                let mut pending = FuturesUnordered::new();
                for index in 0..group.len() {
                    let call = run_call(index);
                    pending.push(async move { (index, call.await) });
                }
                let mut results: Vec<Option<_>> = (0..group.len()).map(|_| None).collect();
                loop {
                    tokio::select! {
                        biased;
                        Some((call_id, stdout, stderr)) = out_rx.recv() => {
                            (self.emit)(RunEvent::ToolOutput {
                                call_id: &call_id,
                                stdout: &stdout,
                                stderr: &stderr,
                            });
                        }
                        next = pending.next() => {
                            let Some((index, value)) = next else {
                                break;
                            };
                            if value.is_some() {
                                (self.emit)(RunEvent::ToolFinished {
                                    call_id: group[index].1.bound.call.id(),
                                });
                            }
                            results[index] = Some(value);
                        }
                    }
                }
                drop(out_tx);
                while let Ok((call_id, stdout, stderr)) = out_rx.try_recv() {
                    (self.emit)(RunEvent::ToolOutput {
                        call_id: &call_id,
                        stdout: &stdout,
                        stderr: &stderr,
                    });
                }
                results.into_iter().map(Option::unwrap).collect()
            };
            let mut pending_records = pre_claimed_skips;
            pending_records.reserve(group.len());
            let is_last_group = calls.peek().is_none();
            for ((position, entry, existing), dispatched) in group.into_iter().zip(outcomes) {
                let outcome = if let Some((outcome, duration, stopped)) = dispatched {
                    failure = failure.or(stopped);
                    if entry.approval_id.is_some() || duration.is_some() {
                        pending_records.push(crate::session::ToolRecordEntry {
                            approval_id: entry.approval_id,
                            bound: entry.bound.clone(),
                            outcome: outcome.clone(),
                            context_omitted: false,
                            dispatch: duration.map(|duration_ms| ToolDispatch {
                                position,
                                duration_ms,
                                outcome: outcome.category(),
                            }),
                        });
                    }
                    outcome
                } else {
                    existing.expect("prepared call outcome")
                };
                let call = &entry.bound.call;
                if call.requires_desktop_approval() {
                    skip_desktop_tail |= !matches!(&outcome, ToolOutcome::Success {result}
                        if !crate::tools::unverified_effect(result) && result["verification_required"].is_null());
                }
                only_rereads &= self.reads.is_reread(call, &outcome);
                only_sleeps &= call.name() == "wait_for"
                    && call
                        .arguments()
                        .get("kind")
                        .and_then(serde_json::Value::as_str)
                        == Some("sleep");
                batch.push(tool_message(call.id(), &outcome));
            }
            if is_last_group {
                self.transition(RunState::RecordingResults)?;
                batch_closed = true;
                let recorded_from = store.history().len();
                store
                    .record_and_close_batch(pending_records, std::mem::take(&mut batch))
                    .await?;
                self.reads.repeated_batches = if only_rereads {
                    self.reads.repeated_batches + 1
                } else {
                    0
                };
                self.consecutive_sleeps = if only_sleeps {
                    self.consecutive_sleeps + 1
                } else {
                    0
                };
                for (index, message) in store.history().iter().enumerate().skip(recorded_from) {
                    if let [Content::ToolResult { call_id, result }] = message.content.as_slice() {
                        let bound = proposal
                            .calls
                            .iter()
                            .find(|entry| entry.bound.call.id() == call_id)
                            .map(|entry| &entry.bound.call);
                        let name = bound.map_or("tool", ValidatedCall::name);
                        if let Some(call) = bound {
                            self.evidence.observe(
                                index,
                                call_id,
                                name,
                                call.arguments(),
                                result,
                                false,
                            );
                        }
                        (self.emit)(RunEvent::ToolResult {
                            call_id,
                            name,
                            result,
                        });
                    }
                }
                break;
            }
            if !pending_records.is_empty() {
                store.record_batch(pending_records).await?;
            }
        }
        if !batch_closed {
            self.transition(RunState::RecordingResults)?;
            let recorded_from = store.history().len();
            store.close_batch(batch).await?;
            self.reads.repeated_batches = if only_rereads {
                self.reads.repeated_batches + 1
            } else {
                0
            };
            for (index, message) in store.history().iter().enumerate().skip(recorded_from) {
                if let [Content::ToolResult { call_id, result }] = message.content.as_slice() {
                    let bound = proposal
                        .calls
                        .iter()
                        .find(|entry| entry.bound.call.id() == call_id)
                        .map(|entry| &entry.bound.call);
                    let name = bound.map_or("tool", ValidatedCall::name);
                    if let Some(call) = bound {
                        self.evidence.observe(
                            index,
                            call_id,
                            name,
                            call.arguments(),
                            result,
                            false,
                        );
                    }
                    (self.emit)(RunEvent::ToolResult {
                        call_id,
                        name,
                        result,
                    });
                }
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
        store.claim_and_start(id, entry.bound.clone()).await?;
    }
    Ok(stopped.then_some(ToolOutcome::Skipped))
}

async fn dispatch(
    fence: &RunFence,
    tools: &dyn ToolRegistry,
    call: &ValidatedCall,
    on_output: Option<crate::tools::ToolOutputSink<'_>>,
) -> (ToolOutcome, Option<u64>, Option<RunError>) {
    if let Err(error) = fence.check() {
        return (ToolOutcome::Skipped, None, Some(error));
    }
    let started = Instant::now();
    let cancellation = fence.cancellation.child_token();
    let execution = tools.execute_with_output(call, &cancellation, on_output);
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
