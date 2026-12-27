use super::*;

impl Agent<'_> {
    pub async fn run(
        &self,
        store: &mut dyn SessionStore,
        queue: &mut RunQueue,
        prompt: Option<String>,
        cancellation: &CancellationToken,
        emit: impl FnMut(RunEvent<'_>) + Send,
    ) -> RunReport {
        self.run_message(
            store,
            queue,
            prompt.map(|text| Message::text(Role::User, text)),
            cancellation,
            emit,
        )
        .await
    }

    pub async fn run_message(
        &self,
        store: &mut dyn SessionStore,
        queue: &mut RunQueue,
        prompt: Option<Message>,
        cancellation: &CancellationToken,
        mut emit: impl FnMut(RunEvent<'_>) + Send,
    ) -> RunReport {
        let mut run = Run {
            state: RunState::Idle,
            model_outcome: None,
            emit: &mut emit,
            fence: RunFence::new(cancellation, self.limits.wall_time),
            reads: ReadProgress::default(),
            consecutive_sleeps: 0,
            repeats: RepeatGuard::default(),
            evidence: evidence::Ledger::default(),
            partial: None,
            pending_attempt: None,
            task_start: None,
            reasoning: self.limits.reasoning,
            premature_stop_exhausted: false,
            requests_remaining: crate::model::MAX_PROVIDER_REQUESTS,
            projection: None,
        };
        let _cancel_on_exit = run.fence.cancellation.clone().drop_guard();
        let mut spec = RunSpec {
            provider: self.provider.name().into(),
            model: self.model.into(),
            scope: self.policy.approval_scope(),
            reasoning: self.limits.reasoning,
        };
        let resume = prompt.is_none();
        let mut initial_prompt = prompt;
        let beginning = async {
            if resume
                && let Some(saved) = store.suspended_spec().await?
                && spec.same_binding(&saved)
            {
                spec.reasoning = saved.reasoning;
            }
            if !spec.reasoning.is_auto() {
                self.provider
                    .capabilities(self.model)
                    .ok_or(RunError::UnknownModel)?
                    .validate_reasoning(spec.reasoning)?;
            }
            run.reasoning = spec.reasoning;
            let resumed = if let Some(prompt_msg) = initial_prompt.take() {
                let batch = store.begin_with_prompt(spec, prompt_msg).await?;
                run.task_start = store.task_start();
                batch
            } else {
                store.begin(spec, resume).await?
            };
            Ok::<_, RunError>(resumed)
        }
        .await;
        let result = match beginning {
            Ok(resumed) => {
                let result = self
                    .run_turns(store, queue, initial_prompt, resumed, &mut run)
                    .await
                    .and_then(|message| {
                        check_transition(run.state, RunState::Completed)?;
                        Ok(message)
                    });
                run.fence.cancellation.cancel();
                if let Some(stop) = self.tools.stop_subagents() {
                    stop.await;
                }
                let status = status_for(&result);
                let message = match &result {
                    Ok(message) => Some(message),
                    Err(RunError::Truncated) => run.partial.as_ref(),
                    _ => None,
                };
                let saved = if matches!(&result, Err(RunError::SuspendedForUser)) {
                    if let Some(attempt) = run.pending_attempt.take() {
                        let _ = store.record_model_attempt(attempt).await;
                    }
                    store.park_questions().await
                } else {
                    store
                        .finish_run_with_attempt(
                            status,
                            message.cloned(),
                            !run.premature_stop_exhausted,
                            run.pending_attempt.take(),
                        )
                        .await
                };
                match saved {
                    Ok(()) => {
                        if let Some(message) = message {
                            (run.emit)(RunEvent::FinalMessage(message));
                        }
                        result.map(drop)
                    }
                    Err(error) => Err(error.into()),
                }
            }
            Err(error) => Err(error),
        };
        run.fence.cancellation.cancel();
        let state = match &result {
            Ok(()) => RunState::Completed,
            Err(RunError::Cancelled) => RunState::Cancelled,
            Err(RunError::SuspendedForUser) => RunState::WaitingForUser,
            Err(RunError::Limit(_)) => RunState::LimitReached,
            Err(RunError::Model(ModelError::Interrupted)) => RunState::Interrupted,
            Err(_) => RunState::Failed,
        };
        (run.emit)(RunEvent::State(state));
        self.tools.finish_run().await;
        RunReport {
            evidence: run.evidence.records,
            state,
            model_outcome: run.model_outcome,
            result,
        }
    }
}
pub(super) fn status_for(result: &Result<Message, RunError>) -> RunStatus {
    match result {
        Ok(_) => RunStatus::Completed,
        Err(RunError::Cancelled) => RunStatus::Cancelled,
        Err(RunError::Limit(_)) => RunStatus::LimitReached,
        Err(RunError::Truncated) => RunStatus::Truncated,
        Err(RunError::Model(ModelError::Interrupted)) => RunStatus::Interrupted,
        Err(_) => RunStatus::Failed,
    }
}
