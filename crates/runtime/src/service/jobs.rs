use super::*;

pub(super) enum Resume {
    Question(i64),
    Approval(i64),
}

impl Service {
    pub(super) async fn start(&self, key: SessionKey, input: Start) -> Result<()> {
        self.start_job(key, input, None).await
    }

    pub(super) async fn start_job(
        &self,
        key: SessionKey,
        input: Start,
        expected: Option<Resume>,
    ) -> Result<()> {
        self.start_with_revision(key, input, expected, None).await
    }

    pub(super) async fn start_with_revision(
        &self,
        key: SessionKey,
        mut input: Start,
        expected: Option<Resume>,
        mut revision: Option<String>,
    ) -> Result<()> {
        match &mut input {
            Start::Prompt { text } => {
                let directives = wire::parse_prompt_directives(text);
                if directives.plan {
                    check_prompt(&directives.text)?;
                    input = Start::Plan {
                        text: directives.text,
                    };
                } else {
                    check_prompt(text)?;
                }
            }
            Start::Plan { text } => {
                let directives = wire::parse_prompt_directives(text);
                *text = directives.text;
                check_prompt(text)?;
            }
            Start::Attached { prompt, plan } => {
                let directives = wire::parse_prompt_directives(&prompt.text);
                if directives.plan {
                    prompt.text = directives.text;
                    *plan = true;
                }
                prompt.validate()?;
            }
            Start::ExecutePlan { plan_id } => {
                ensure!(!plan_id.trim().is_empty(), "a plan ID is required");
            }
            Start::Continue | Start::Retry => {}
        }
        let mut change = self.session_changes.lock().await;
        {
            let live = self.live.lock().expect("service live state");
            ensure!(!live.stopping, "The Optimal service is shutting down.");
            ensure!(
                live.branches
                    .get(&key)
                    .is_none_or(|branch| branch.controls.is_none()),
                "this branch already has an active run"
            );
        }
        let slot = self.run_slots.clone().try_acquire_owned().map_err(|_| {
            anyhow::anyhow!("The service has four active runs. Retry when a run finishes.")
        })?;
        let configuration = self.database.configuration(&key).await?;
        let lease = self.database.share_execution(&mut change).await?;
        let waiting = self.database.waiting_question_run(&key).await?;
        // Check the saved request under the same lease and lifecycle lock
        // used to reserve the branch, including when two windows resume it.
        if let Some(Resume::Approval(id)) = expected {
            ensure!(
                waiting.is_none() && self.database.can_resume_approval(&key, id).await?,
                "This approval is no longer waiting to resume."
            );
        }
        if let Some(Resume::Question(run_id)) = expected {
            ensure!(
                waiting
                    .as_ref()
                    .is_some_and(|(waiting_id, _)| *waiting_id == run_id),
                "This question run is no longer waiting to resume."
            );
        }
        if waiting.is_some() {
            ensure!(
                matches!(input, Start::Continue),
                "Answer or cancel the suspended questions before starting another run."
            );
        }
        let planning = match &input {
            Start::Plan { .. } | Start::Attached { plan: true, .. } => true,
            Start::Continue | Start::Retry => {
                let saved = self.database.latest_run_spec(&key).await?;
                revision = saved
                    .as_ref()
                    .and_then(|spec| spec.scope["revision_plan_id"].as_str())
                    .map(str::to_owned);
                saved.is_some_and(|spec| spec.scope["question_plan_mode"] == true)
            }
            _ => false,
        };
        let cancellation = CancellationToken::new();
        let (controls, queue) = RunQueue::new();
        {
            let mut live = self.live.lock().expect("service live state");
            let branch = live.branches.entry(key.clone()).or_default();
            *branch = LiveBranch {
                activity: Activity {
                    active: true,
                    planning,
                    state: Some(RunState::Idle),
                    status: None,
                    active_tools: Vec::new(),
                },
                preview: None,
                controls: Some(Controls {
                    cancellation: cancellation.clone(),
                    input: controls,
                }),
            };
        }
        drop(change);
        let (accepted, response) = oneshot::channel();
        let service = self.clone();
        let mut job = RunJob {
            key,
            lease,
            configuration,
            input,
            revision,
            planning,
            queue,
            cancellation,
            accepted: Some(accepted),
            terminal_state: None,
            _slot: slot,
        };
        self.runs.spawn(async move {
            let result = service.run(&mut job).await;
            let _change = service.session_changes.lock().await;
            let mut live = service.live.lock().expect("service live state");
            let live = live.branches.get_mut(&job.key).expect("active branch");
            live.controls = None;
            live.preview = None;
            live.activity.active = false;
            live.activity.active_tools.clear();
            if let Some(state) = job.terminal_state {
                live.activity.state = Some(state);
            }
            if let Err(error) = result {
                if live.activity.state == Some(RunState::Idle) {
                    live.activity.state = Some(if job.cancellation.is_cancelled() {
                        RunState::Cancelled
                    } else {
                        RunState::Failed
                    });
                }
                if let Some(accepted) = job.accepted.take() {
                    let _ = accepted.send(Err(error.to_string()));
                }
                live.activity.status = Some(error.to_string());
            }
            service.changes.send_replace(());
            drop(job);
        });
        response
            .await
            .context("the service stopped before accepting the run")?
            .map_err(anyhow::Error::msg)
    }
}
