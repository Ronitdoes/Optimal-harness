use super::*;

impl Service {
    pub(super) async fn run(&self, job: &mut RunJob) -> Result<()> {
        let RunJob {
            key,
            lease,
            configuration: config,
            input,
            planning,
            queue,
            cancellation,
            accepted,
            terminal_state,
            ..
        } = job;
        let planning = *planning;
        let may_have_prior_baselines = matches!(input, Start::Continue | Start::Retry);
        let provider = tokio::select! {
            () = cancellation.cancelled() => bail!("run cancelled"),
            provider = backend::provider(self.demo, &config.provider, &config.model) => provider?,
        };
        let capabilities = provider
            .capabilities(&config.model)
            .context("the configured model is unavailable")?;
        if let Start::Attached { prompt, .. } = &input {
            ensure!(
                capabilities.accepts_images()
                    || !prompt.attachments.iter().any(|attachment| {
                        matches!(attachment.content, wire::AttachmentContent::Image(_))
                    }),
                "The selected model does not accept images. Choose an image-capable model or remove the images."
            );
        }
        let run_id_slot = Arc::new(AtomicI64::new(0));
        #[cfg(all(windows, feature = "workspace"))]
        let recorder = Some(Arc::new(ServiceBaselineRecorder {
            database: self.database.clone(),
            run_id: Arc::clone(&run_id_slot),
        }) as Arc<dyn optimal_workspace::BaselineRecorder>);
        #[cfg(not(all(windows, feature = "workspace")))]
        let recorder = None;
        let execute_plan = match &input {
            Start::ExecutePlan { plan_id } => {
                let plan = self
                    .database
                    .load_plan(key.clone(), plan_id.clone())
                    .await?;
                ensure!(
                    plan.status == optimal_core::planning::PlanStatus::ProceededWith,
                    "Approve this plan before starting implementation."
                );
                Some(plan)
            }
            Start::Continue => {
                if let Some(plan_id) = self.database.suspended_plan_id(key.clone()).await? {
                    Some(self.database.load_plan(key.clone(), plan_id).await?)
                } else {
                    None
                }
            }
            _ => None,
        };
        #[cfg(all(windows, feature = "workspace"))]
        let processes = Some(self.process_registry(key));
        #[cfg(not(all(windows, feature = "workspace")))]
        let processes = None;
        let (tools, tracker) = backend::tools_with_tracker(
            config,
            self.database.path(),
            recorder,
            planning,
            processes,
        )
        .await?;
        let tools = if planning {
            tools
        } else {
            backend::with_media_tools(tools, config, self.database.clone(), self.demo)?
        };
        let tools = backend::with_harness_tools(tools, planning);
        let mut store = self
            .database
            .attach_service(&key.session, &key.branch, Arc::clone(lease))
            .await?
            .with_previews()
            .with_run_observer(run_id_slot)
            .with_plan(execute_plan.as_ref().map(|plan| plan.id.clone()));
        let prompt = match input {
            Start::Prompt { text } => Some(Message::text(Role::User, std::mem::take(text))),
            Start::Plan { text } => {
                let mut msg = Message::text(Role::User, std::mem::take(text));
                msg.metadata.plan = true;
                Some(msg)
            }
            Start::Attached { prompt, plan } => {
                let mut msg = prompt.message();
                msg.metadata.plan = *plan;
                Some(msg)
            }
            Start::ExecutePlan { .. } => {
                let plan = execute_plan.as_ref().expect("loaded approved plan");
                let mut msg = Message::text(
                    Role::User,
                    format!(
                        "Proceed with the approved implementation plan: {}",
                        plan.title
                    ),
                );
                msg.metadata.hidden = true;
                Some(msg)
            }
            Start::Continue => None,
            Start::Retry
                if store
                    .history()
                    .last()
                    .is_some_and(|message| matches!(message.role, Role::User | Role::Tool)) =>
            {
                None
            }
            Start::Retry => Some(
                store
                    .history()
                    .iter()
                    .rev()
                    .find(|message| message.role == Role::User)
                    .cloned()
                    .context("there is no previous prompt to retry")?,
            ),
        };
        let guidance = if planning {
            concat!(
                "You are in read-only plan mode. Use the available inspection tools to understand ",
                "the task and relevant workspace files. Ask for clarification if needed. ",
                "Use `manage_tasks` to track investigation steps while exploring. ",
                "When ready, call `submit_plan` with a concise `title` and the complete Markdown `content` ",
                "of the implementation plan (including verification steps). ",
                "After `submit_plan` succeeds, write only a brief summary sentence instead of repeating the full plan in Markdown. ",
                "If inspect_command is offered, use it for offline checks in a read-only copy of a narrow directory. ",
                "Commands that need to write build outputs or use the network must be run later. ",
                "Do not implement the plan or claim that changes were made."
            )
        } else {
            concat!(
                "Write one short, user-facing sentence before each tool batch. After reviewing ",
                "the results, share one short sentence about what you found. If another batch ",
                "is needed, you may combine the finding and next step in the same sentence. ",
                "Only share discoveries, blockers, or meaningful next steps. Skip narration of routine reads. ",
                "For multi-step tasks, use `manage_tasks` to create a structured task list and update task statuses (`in_progress`, `completed`, `failed`, `skipped`) as you work. Before writing your final answer, move every remaining task to a terminal status (completed, failed, or skipped) instead of leaving it in_progress (mark obsolete tasks skipped). A text-only response ends the run. If you announce a next action, include the corresponding tool call in the same response; never send an announcement-only message as a substitute for the tool call. ",
                "Group independent tool calls in one batch. Use only tools offered on the current request. ",
                "For workspace surveys, use filename search when available. If it is truncated, narrow its path ",
                "or use the available listing and reading tools. For edits, use revision-checked tools. ",
                "Stop on file_in_use or recovery_required and report the blocker. ",
                "Never delete and recreate a file to apply an edit. Reuse earlier ",
                "results and answer once you have enough evidence."
            )
        };
        let mut instructions = vec![Message::text(Role::System, guidance)];
        instructions.push(Message::text(Role::System, concat!(
            "Investigate first. Use ask_user for material ambiguity, consequential architectural or product decisions, ",
            "or essential information unavailable from the workspace. Batch related questions, offer meaningful ",
            "choices and recommend one when appropriate. Use safe defaults for minor choices. ",
            "Do not ask for information the user already supplied or that inspection can reveal. ",
            "Questions do not replace permission checks or implementation plan approval."
        )));
        if let Some(plan) = &execute_plan {
            instructions.push(Message::text(
                Role::System,
                format!(
                    "The user approved the following implementation plan:\n\n# {}\n\n{}\n\n\
                     Immediately create an execution task list using `manage_tasks` (`action: \"create\"`) \
                     reflecting the plan steps, mark the first task `in_progress`, and execute the plan \
                     step by step while keeping task statuses updated in real time. Before writing your final answer, close every remaining task with a terminal status: completed, failed, or skipped. A text-only response ends the run. If you announce a next action, include the corresponding tool call in the same response; never send an announcement-only message as a substitute for the tool call.",
                    plan.title, plan.content
                ),
            ));
        }
        if !planning {
            let shell = capabilities.supports_tools
                && tools
                    .definitions()
                    .iter()
                    .any(|tool| tool.name == "execute_command");
            let shell_guidance = if shell {
                "Ordinary shell commands run on Windows with access to live files. Use list_files with include_copy_status: true to check copy_status before isolated runs in large workspaces. Use apply_patch to test a proposal in a copy when both tools are offered."
            } else {
                "Shell commands and tests are unavailable. Continue with the available tools and report any checks you could not run."
            };
            instructions.push(Message::text(Role::System, shell_guidance));
        }
        let agent = Agent {
            provider: provider.as_ref(),
            model: &config.model,
            tools: tools.as_ref(),
            policy: tools.as_ref(),
            instructions: &instructions,
            limits: RunLimits {
                tokens: config.tokens.clone(),
                reasoning: config.reasoning,
                expect_plan_submission: planning,
                expect_task_list: execute_plan.is_some(),
                ..RunLimits::default()
            },
        };
        let result = agent
            .run_message(&mut store, queue, prompt, cancellation, |event| {
                let mut live = self.live.lock().expect("service live state");
                self.changes.send_replace(());
                let live = live.branches.get_mut(key).expect("active branch");
                match event {
                    RunEvent::State(state) => {
                        if !is_terminal_run_state(state) {
                            live.activity.state = Some(state);
                        }
                        if state != RunState::ExecutingTools {
                            live.activity.active_tools.clear();
                        }
                        if state == RunState::WaitingForUser {
                            live.preview = None;
                        }
                        // Preparing context follows the durable user message.
                        // A suspended tool batch is already durable at validation.
                        if matches!(
                            state,
                            RunState::PreparingContext | RunState::ValidatingTools
                        ) && let Some(accepted) = accepted.take()
                        {
                            let _ = accepted.send(Ok(()));
                        }
                    }
                    RunEvent::ToolStarted { call } => {
                        let id = call.id().to_owned();
                        if !live.activity.active_tools.iter().any(|tool| tool.id == id) {
                            live.activity.active_tools.push(wire::LiveToolCall {
                                id,
                                name: call.name().to_owned(),
                                arguments: serde_json::to_string(call.arguments())
                                    .unwrap_or_default(),
                            });
                        }
                    }
                    RunEvent::ToolFinished { call_id } => {
                        live.activity.active_tools.retain(|tool| tool.id != call_id);
                    }
                    RunEvent::PreviewStarted { id } => {
                        live.preview = Some(Preview {
                            id,
                            text: String::new(),
                            reasoning: String::new(),
                            plan_draft: None,
                            next_offset: 0,
                        })
                    }
                    RunEvent::PlanDrafting { title } => {
                        if let Some(preview) = &mut live.preview {
                            preview.plan_draft = Some(wire::PlanDraft {
                                title: title.map(str::to_owned),
                            });
                        }
                    }
                    RunEvent::PlanUpdated(_) => {
                        if let Some(preview) = &mut live.preview {
                            preview.plan_draft = None;
                        }
                    }
                    RunEvent::TextDelta(text) => {
                        if let Some(preview) = &mut live.preview {
                            preview.text.push_str(text);
                            preview.next_offset = preview.text.len();
                        }
                    }
                    RunEvent::ReasoningDelta(text) => {
                        if let Some(preview) = &mut live.preview {
                            preview.reasoning.push_str(text);
                        }
                    }
                    RunEvent::ModelEnded(ModelOutcome::Finished(FinishReason::ToolCalls))
                        if live.preview.as_ref().is_some_and(|preview| {
                            preview.text.is_empty()
                                && preview.reasoning.is_empty()
                                && preview.plan_draft.is_none()
                        }) =>
                    {
                        live.preview = None;
                    }
                    RunEvent::ModelEnded(
                        ModelOutcome::Failed(_)
                        | ModelOutcome::Finished(
                            FinishReason::Length
                            | FinishReason::ContentFilter
                            | FinishReason::Unknown(_),
                        ),
                    )
                    | RunEvent::FinalMessage(_) => live.preview = None,
                    _ => (),
                }
            })
            .await;
        #[cfg(all(windows, feature = "workspace"))]
        if !planning && let (Some(tracker), Some(run_id)) = (tracker, store.last_run_id()) {
            let execution_status = match &result.result {
                Ok(()) => "completed",
                Err(RunError::Cancelled) => "cancelled",
                Err(RunError::Model(ModelError::Interrupted)) => "interrupted",
                Err(RunError::Truncated) => "truncated",
                Err(RunError::Limit(_)) => "limit_reached",
                Err(_) => "failed",
            };
            let terminal = (result.state != RunState::WaitingForUser).then_some(execution_status);
            self.finalize_edits(&tracker, config, run_id, terminal, may_have_prior_baselines)
                .await;
        }
        #[cfg(not(all(windows, feature = "workspace")))]
        let _ = (tracker, store.last_run_id(), may_have_prior_baselines);
        *terminal_state = Some(result.state);
        if result.state == RunState::WaitingForUser {
            return Ok(());
        }
        result.result?;
        Ok(())
    }

    #[cfg(all(windows, feature = "workspace"))]
    pub(super) async fn finalize_edits(
        &self,
        tracker: &backend::Tracker,
        config: &SessionConfig,
        run_id: i64,
        terminal: Option<&str>,
        may_have_prior_baselines: bool,
    ) {
        if !may_have_prior_baselines && !tracker.has_pending_work() {
            return;
        }
        let prior = self
            .database
            .load_run_baselines(run_id)
            .await
            .unwrap_or_default();
        let finalize_cancel = CancellationToken::new();
        if let Ok(Some(edits)) = tracker.finalize(prior, &finalize_cancel).await {
            for (path, baseline) in edits.discovered_baselines {
                let _ = self
                    .database
                    .record_run_baseline(run_id, path, baseline)
                    .await;
            }
            let Some(execution_status) = terminal else {
                return;
            };
            let summary = optimal_core::presentation::diff::RunEditSummary {
                run_id,
                files: edits.files,
                total_added: edits.total_added,
                total_removed: edits.total_removed,
                diff_artifact: String::new(),
                undone: false,
                status: Some(execution_status.to_owned()),
                workspace: (!config.workspace.is_empty()).then(|| config.workspace.clone()),
            };
            let _ = self
                .database
                .record_run_summary(run_id, summary, edits.combined_diff)
                .await;
        }
    }
}
