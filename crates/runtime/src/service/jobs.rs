use super::*;

pub(super) enum Resume {
    Question(i64),
    Approval(i64),
}

struct RunCleanup {
    service: Service,
    key: SessionKey,
    armed: bool,
}

impl Drop for RunCleanup {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut live = self
            .service
            .live
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        if let Some(branch) = live.branches.get_mut(&self.key) {
            if let Some(controls) = branch.controls.take() {
                controls.cancellation.cancel();
            }
            if let Some(suggestion) = branch.in_flight_suggestion.take() {
                suggestion.cancellation.cancel();
            }
            branch.preview = None;
            branch.activity.active = false;
            branch.activity.compacting = false;
            branch.activity.active_tools.clear();
            branch.activity.subagents.clear();
            branch.child_controls.clear();
            branch.activity.last_finished_run = None;
            branch.activity.state = Some(RunState::Failed);
            branch.activity.status = Some(
                "The run stopped unexpectedly. Inspect any outstanding operations before retrying."
                    .into(),
            );
            self.service.changes.send_replace(());
        }
    }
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
        input: Start,
        expected: Option<Resume>,
        revision: Option<String>,
    ) -> Result<()> {
        self.start_inner(
            key,
            input,
            expected,
            revision,
            #[cfg(feature = "workspace")]
            None,
        )
        .await
    }

    #[cfg(feature = "workspace")]
    pub async fn start_with_tab(
        &self,
        key: SessionKey,
        prompt: wire::AttachedPrompt,
        selection: optimal_workspace::browser::TabSelection,
    ) -> Result<()> {
        self.start_inner(key, Start::Browser { prompt }, None, None, Some(selection))
            .await
    }

    async fn start_inner(
        &self,
        key: SessionKey,
        mut input: Start,
        expected: Option<Resume>,
        mut revision: Option<String>,
        #[cfg(feature = "workspace")] selection: Option<optimal_workspace::browser::TabSelection>,
    ) -> Result<()> {
        match &mut input {
            Start::Browser { prompt } => {
                ensure!(
                    cfg!(feature = "workspace") && !self.demo,
                    "Managed browsing requires a desktop model with tool support."
                );
                ensure!(
                    !wire::parse_prompt_directives(&prompt.text).plan,
                    "Browser control is unavailable in Plan mode."
                );
                check_prompt(&prompt.text)?;
                if !prompt.attachments.is_empty() {
                    prompt.validate()?;
                }
            }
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
            Start::Continue | Start::Retry | Start::Compact => {}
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
        let browser_enabled = cfg!(feature = "workspace")
            && !self.demo
            && !planning
            && matches!(
                input,
                Start::Browser { .. }
                    | Start::Prompt { .. }
                    | Start::Attached { plan: false, .. }
                    | Start::ExecutePlan { .. }
            );
        let automatic_browser = self.interactive && configuration.full_control && !planning;
        #[cfg(feature = "workspace")]
        let mut browser_owner = self
            .live
            .lock()
            .expect("service live state")
            .branches
            .get(&key)
            .and_then(|branch| branch.browser_owner.clone())
            .filter(|owner| !owner.panel().state.borrow().closed);
        #[cfg(feature = "workspace")]
        let browser = if let Some(selection) = selection {
            Some(
                selection
                    .attach_with_full_control(automatic_browser)
                    .await
                    .context(
                        "The selected tab changed or closed. Choose Give tab to agent again.",
                    )?,
            )
        } else if browser_enabled && self.interactive {
            let owner = browser_owner.get_or_insert_with(|| {
                optimal_workspace::browser::Browser::conversation(self.browser_profile_dir())
            });
            Some(owner.conversation_run(automatic_browser))
        } else {
            browser_enabled.then(|| {
                Arc::new(
                    optimal_workspace::browser::Browser::with_full_control_and_profile(
                        automatic_browser,
                        self.browser_profile_dir(),
                    ),
                )
            })
        };
        let cancellation = CancellationToken::new();
        let (controls, queue) = RunQueue::new();
        {
            let mut live = self.live.lock().expect("service live state");
            let branch = live.branches.entry(key.clone()).or_default();
            if let Some(suggestion) = branch.in_flight_suggestion.take() {
                suggestion.cancellation.cancel();
            }
            *branch = LiveBranch {
                #[cfg(feature = "workspace")]
                browser_owner,
                interactive_control: self.interactive && configuration.full_control && !planning,
                child_controls: HashMap::new(),
                activity: Activity {
                    compacting: false,
                    active: true,
                    planning,
                    browser: browser_enabled,
                    state: Some(RunState::Idle),
                    status: None,
                    active_tools: Vec::new(),
                    subagents: Vec::new(),
                    last_finished_run: None,
                },
                preview: None,
                controls: Some(Controls {
                    #[cfg(feature = "workspace")]
                    browser,
                    cancellation: cancellation.clone(),
                    input: controls,
                }),
                suggestion_consumed_run: branch.suggestion_consumed_run,
                in_flight_suggestion: None,
                rewind_epoch: branch.rewind_epoch,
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
            finished_run_id: None,
            suggestion_eligible: false,
            _slot: slot,
        };
        let cleanup = RunCleanup {
            service: service.clone(),
            key: job.key.clone(),
            armed: true,
        };
        self.runs.spawn(async move {
            let mut cleanup = cleanup;
            let result = service.run(&mut job).await;
            let _change = service.session_changes.lock().await;
            let mut live = service.live.lock().expect("service live state");
            let live = live.branches.get_mut(&job.key).expect("active branch");
            live.controls = None;
            live.preview = None;
            live.activity.active = false;
            live.activity.compacting = false;
            live.activity.active_tools.clear();
            live.activity.subagents.clear();
            live.child_controls.clear();
            if let Some(state) = job.terminal_state {
                live.activity.state = Some(state);
            }
            if let Some(run_id) = job.finished_run_id {
                live.activity.last_finished_run = Some(wire::FinishedRun {
                    run_id,
                    eligible: job.suggestion_eligible,
                });
            }
            if let Err(error) = result {
                if job.terminal_state.is_none() {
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
            cleanup.armed = false;
            service.changes.send_replace(());
            drop(job);
        });
        response
            .await
            .context("the service stopped before accepting the run")?
            .map_err(anyhow::Error::msg)
    }
}

#[tokio::test]
async fn dropped_run_releases_controls_and_marks_failure() {
    let dir = tempfile::tempdir().unwrap();
    let service = Service::new(
        Database::open(dir.path().join("cleanup.db")).await.unwrap(),
        true,
    )
    .await
    .unwrap();
    let key = SessionKey {
        session: "cleanup".into(),
        branch: "main".into(),
    };
    let cancellation = CancellationToken::new();
    let (input, _queue) = RunQueue::new();
    {
        let mut live = service.live.lock().unwrap();
        let branch = live.branches.entry(key.clone()).or_default();
        branch.activity.active = true;
        branch.controls = Some(Controls {
            #[cfg(feature = "workspace")]
            browser: None,
            cancellation: cancellation.clone(),
            input,
        });
    }
    let guard = RunCleanup {
        service: service.clone(),
        key: key.clone(),
        armed: true,
    };
    let panic = tokio::spawn(async move {
        let _guard = guard;
        panic!("fixture")
    })
    .await;
    assert!(panic.unwrap_err().is_panic());
    assert!(cancellation.is_cancelled());
    let live = service.live.lock().unwrap();
    let branch = &live.branches[&key];
    assert!(!branch.activity.active);
    assert!(branch.controls.is_none());
    assert_eq!(branch.activity.state, Some(RunState::Failed));
}
