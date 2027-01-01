use super::*;

impl Service {
    pub(super) fn clear_child_approval(&self, id: i64) {
        let control = {
            let mut live = self.live.lock().expect("service live state");
            live.branches.values_mut().find_map(|branch| {
                let child = branch
                    .activity
                    .subagents
                    .iter_mut()
                    .find(|child| child.approvals.iter().any(|approval| approval.id == id))?;
                child.approvals.retain(|approval| approval.id != id);
                branch.child_controls.get(&child.id).cloned()
            })
        };
        if let Some(control) = control {
            control.resolved(id);
            self.changes.send_replace(());
        }
    }

    pub(super) async fn request(&self, request: Request) -> Result<Frame> {
        match request {
            Request::List => {
                let mut entries = self.database.navigation().await?;
                let live = self.live.lock().expect("service live state");
                for entry in &mut entries {
                    if live
                        .branches
                        .get(&entry.key)
                        .is_some_and(|branch| branch.activity.active || branch.controls.is_some())
                    {
                        entry.active = true;
                    }
                }
                return Ok(Frame::Sessions { entries });
            }
            Request::History { key, cursor, limit } => {
                return Ok(match self.database.history(key, cursor, limit).await? {
                    Some(page) => Frame::HistoryPage { page },
                    None => Frame::SessionUnavailable,
                });
            }
            Request::ContextSnapshot { key } => {
                return Ok(match self.database.context_snapshot(key).await? {
                    Some(mut snapshot) => {
                        populate_tool_details(&mut snapshot);
                        Frame::ContextSnapshot { snapshot }
                    }
                    None => Frame::SessionUnavailable,
                });
            }
            Request::HistoryDetail {
                key,
                sequence,
                event_id,
            } => {
                return Ok(
                    match self
                        .database
                        .history_detail(key, sequence, event_id)
                        .await?
                    {
                        Some(item) => Frame::HistoryDetail { item },
                        None => Frame::SessionUnavailable,
                    },
                );
            }
            Request::Configure {
                session,
                mut configuration,
            } => {
                backend::validate(&mut configuration, self.demo, self.database.path()).await?;
                self.database.configure(&session, configuration).await?;
            }
            Request::DeleteSession { session } => {
                let mut change = self.session_changes.lock().await;
                {
                    let live = self.live.lock().expect("service live state");
                    ensure!(
                        !live.branches.iter().any(|(key, branch)| {
                            key.session == session && branch.controls.is_some()
                        }),
                        "Stop this chat's run before deleting it."
                    );
                }
                let lease = self.database.share_execution(&mut change).await?;
                self.database
                    .delete_session_with_lease(&session, lease)
                    .await?;
                plan_scratch::remove_session_scratch(self.database.path(), &session);
                #[cfg(feature = "workspace")]
                let removed_registries: Vec<_> = {
                    let mut live = self.live.lock().expect("service live state");
                    for (key, branch) in &mut live.branches {
                        if key.session == session
                            && let Some(suggestion) = branch.in_flight_suggestion.take()
                        {
                            suggestion.cancellation.cancel();
                        }
                    }
                    live.branches.retain(|key, _| key.session != session);
                    let keys: Vec<_> = live
                        .process_registries
                        .keys()
                        .filter(|key| key.session == session)
                        .cloned()
                        .collect();
                    keys.into_iter()
                        .filter_map(|key| live.process_registries.remove(&key))
                        .collect()
                };
                #[cfg(feature = "workspace")]
                for registry in removed_registries {
                    registry.shutdown_all();
                }
                #[cfg(not(feature = "workspace"))]
                {
                    let mut live = self.live.lock().expect("service live state");
                    for (key, branch) in &mut live.branches {
                        if key.session == session
                            && let Some(suggestion) = branch.in_flight_suggestion.take()
                        {
                            suggestion.cancellation.cancel();
                        }
                    }
                    live.branches.retain(|key, _| key.session != session);
                }
            }
            Request::Start { key, input } => self.start(key, input).await?,
            Request::ResumeQuestionRun { key, run_id } => {
                self.start_job(key, Start::Continue, Some(jobs::Resume::Question(run_id)))
                    .await?;
            }
            Request::ResumeApprovalRun { key, approval_id } => {
                self.start_job(
                    key,
                    Start::Continue,
                    Some(jobs::Resume::Approval(approval_id)),
                )
                .await?;
            }
            Request::StopSubagent { key, id } => {
                let live = self.live.lock().expect("service live state");
                let control = live
                    .branches
                    .get(&key)
                    .and_then(|branch| branch.child_controls.get(&id))
                    .context("This subagent has already finished.")?;
                control.cancel.cancel();
            }
            Request::Stop { key } => {
                let cancellation = {
                    let mut live = self.live.lock().expect("service live state");
                    if let Some(branch) = live.branches.get_mut(&key)
                        && let Some(suggestion) = branch.in_flight_suggestion.take()
                    {
                        suggestion.cancellation.cancel();
                    }
                    live.controls(&key)
                        .ok()
                        .map(|control| control.cancellation.clone())
                };
                if let Some(cancellation) = cancellation {
                    cancellation.cancel();
                } else {
                    let mut change = self.session_changes.lock().await;
                    let _lease = self.database.share_execution(&mut change).await?;
                    #[cfg(all(windows, feature = "workspace"))]
                    let planning = self
                        .database
                        .waiting_question_run(&key)
                        .await?
                        .is_some_and(|(_, spec)| spec.scope["question_plan_mode"] == true);
                    #[cfg(all(windows, feature = "workspace"))]
                    let configuration = if planning {
                        None
                    } else {
                        Some(self.database.configuration(&key).await?)
                    };
                    let run_id = self.database.cancel_waiting_question_run(&key).await?;
                    #[cfg(all(windows, feature = "workspace"))]
                    if let Some(configuration) = configuration
                        && let Ok((_, Some(tracker))) = backend::tools_with_tracker(
                            &configuration,
                            self.database.path(),
                            None,
                            true,
                            None,
                        )
                        .await
                    {
                        self.finalize_edits(
                            &tracker,
                            &configuration,
                            run_id,
                            Some("cancelled"),
                            true,
                        )
                        .await;
                    }
                    #[cfg(not(all(windows, feature = "workspace")))]
                    let _ = run_id;
                }
            }
            Request::AnswerQuestions { key, id, answers } => {
                let mut change = self.session_changes.lock().await;
                self.check_interactive_input(&self.live.lock().expect("service live state"), &key)?;
                ensure!(
                    !self.live.lock().expect("service live state").stopping,
                    "The Optimal service is shutting down."
                );
                let lease = self.database.share_execution(&mut change).await?;
                let (card, dormant) = self
                    .database
                    .answer_question(&key.session, &key.branch, id, answers)
                    .await?;
                drop(change);
                let resume_error = if dormant {
                    match self
                        .start_job(
                            key.clone(),
                            Start::Continue,
                            Some(jobs::Resume::Question(card.run_id)),
                        )
                        .await
                    {
                        Ok(()) => None,
                        Err(_)
                            if self
                                .live
                                .lock()
                                .expect("service live state")
                                .controls(&key)
                                .is_ok() =>
                        {
                            None
                        }
                        Err(error) => {
                            Some(format!("Answers saved. Could not resume the run: {error}"))
                        }
                    }
                } else {
                    None
                };
                drop(lease);
                return Ok(Frame::QuestionAnswered { card, resume_error });
            }
            Request::Steer { key, text } => {
                check_prompt(&text)?;
                ensure!(
                    !wire::parse_prompt_directives(&text).plan,
                    "Finish or stop the active run before sending a planning prompt."
                );
                let live = self.live.lock().expect("service live state");
                self.check_interactive_input(&live, &key)?;
                ensure!(
                    !live
                        .branches
                        .get(&key)
                        .is_some_and(|b| b.activity.state == Some(RunState::WaitingForUser)),
                    "Answer the pending questions before sending another message."
                );
                live.controls(&key)?
                    .input
                    .steering
                    .try_send(text)
                    .context("the steering queue is unavailable")?;
            }
            Request::Resolve { id, decision } => {
                let recorded = self.database.resolve(id, decision).await?;
                self.clear_child_approval(id);
                return Ok(Frame::Decision { id, recorded });
            }
            Request::ResolveAutomation { id, decision } => {
                let recorded = self.database.resolve_automation(id, decision).await?;
                self.clear_child_approval(id);
                return Ok(Frame::Decision { id, recorded });
            }
            Request::Fork { key, branch } => {
                self.database
                    .fork(&key.session, &key.branch, &branch)
                    .await?
            }
            Request::Settings { load_models } => {
                return backend::settings(
                    self.demo,
                    load_models,
                    optimal_providers::DEFAULT_PROVIDER,
                )
                .await;
            }
            Request::ProviderSettings { provider } => {
                return backend::settings(self.demo, true, &provider).await;
            }
            Request::ConfiguredProviders => {
                let providers = if self.demo {
                    vec![optimal_providers::DEFAULT_PROVIDER.into()]
                } else {
                    optimal_providers::configured_providers().await?
                };
                return Ok(Frame::ConfiguredProviders { providers });
            }
            Request::Providers => {
                let providers = optimal_providers::list();
                let version = optimal_providers::catalog_version();
                let has_overrides = optimal_providers::has_user_overrides();
                return Ok(Frame::Providers {
                    providers,
                    version,
                    has_overrides,
                });
            }
            Request::ResetCatalog { provider } => {
                ensure!(
                    !self.demo,
                    "catalog updates are unavailable in offline mode"
                );
                let mutation = match provider {
                    Some(provider_id) => {
                        optimal_providers::CatalogMutation::ResetProvider { provider_id }
                    }
                    None => optimal_providers::CatalogMutation::ResetAll,
                };
                let summary = tokio::task::spawn_blocking(move || {
                    optimal_providers::mutate_user_catalog(mutation)
                })
                .await??;
                let _ = self.changes.send(());
                return Ok(Frame::CatalogUpdated {
                    version: summary.version,
                });
            }
            Request::LocalServerStatus => {
                let status = self.local_server_status().await;
                return Ok(Frame::LocalServerStatus { status });
            }
            Request::LocalServerStart { loops } => {
                let status = self.local_server_start(loops).await?;
                return Ok(Frame::LocalServerStatus { status });
            }
            Request::LocalServerStop => {
                let status = self.local_server_stop().await?;
                return Ok(Frame::LocalServerStatus { status });
            }
            Request::RunProviderOperation {
                provider,
                model,
                operation,
                options,
                input,
                output,
            } => {
                ensure!(
                    !self.demo,
                    "provider operations are unavailable in offline mode"
                );
                if operation == optimal_providers::Operation::Video
                    && let Some(job) = options["job_id"].as_str()
                    && let Some(original) = self
                        .database
                        .provider_job_model(provider.clone(), job.into())
                        .await?
                {
                    ensure!(
                        model == original,
                        "the provider job belongs to a different model"
                    );
                }
                let result = optimal_providers::run_operation(
                    &provider,
                    &model,
                    operation,
                    options,
                    input.as_deref(),
                    output.as_deref(),
                )
                .await?;
                if let optimal_providers::OperationResult::Job { job } = &result {
                    self.database.record_provider_job(job.clone()).await?;
                }
                if operation != optimal_providers::Operation::Realtime
                    && let optimal_providers::OperationResult::Data { data } = &result
                {
                    let bytes = serde_json::to_vec(data)?;
                    if bytes.len() > 1024 * 1024 {
                        let length = bytes.len();
                        let digest = self.database.store_artifact(bytes).await?;
                        return Ok(Frame::ProviderOperation {
                            result: optimal_providers::OperationResult::Artifact {
                                digest,
                                bytes: length,
                            },
                        });
                    }
                }
                return Ok(Frame::ProviderOperation { result });
            }
            Request::ProviderJobs => {
                return Ok(Frame::ProviderJobs {
                    jobs: self.database.provider_jobs().await?,
                });
            }
            Request::Artifact { digest } => {
                ensure!(
                    digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()),
                    "invalid artifact digest"
                );
                let bytes = self
                    .database
                    .artifact(&digest)
                    .await?
                    .context("the artifact was not found")?;
                ensure!(
                    bytes.len() <= 512 * 1024,
                    "the artifact exceeds the desktop size limit"
                );
                return Ok(Frame::Artifact {
                    text: String::from_utf8_lossy(&bytes).into(),
                });
            }
            Request::ExportArtifact { digest, output } => {
                ensure!(
                    digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()),
                    "invalid artifact digest"
                );
                let bytes = self
                    .database
                    .artifact(&digest)
                    .await?
                    .context("the artifact was not found")?;
                let result = optimal_providers::write_output(&output, &bytes).await?;
                return Ok(Frame::ProviderOperation { result });
            }
            Request::WorkspaceDirectory { key, path } => {
                let config = self.database.configuration(&key).await?;
                return backend::workspace_view(&config, self.database.path(), path, None).await;
            }
            Request::WorkspaceFile {
                key,
                path,
                start_line,
            } => {
                let config = self.database.configuration(&key).await?;
                return backend::workspace_view(
                    &config,
                    self.database.path(),
                    path,
                    Some(start_line),
                )
                .await;
            }
            Request::UndoPreview { key, run_id } => {
                let busy = {
                    let live = self.live.lock().expect("service live state");
                    live.branches
                        .values()
                        .any(|branch| branch.controls.is_some())
                };
                ensure!(
                    !busy,
                    "Finish or stop active agent runs before previewing an undo."
                );
                let plan = self.database.load_run_undo_plan(key, run_id).await?;
                let mut conflicts = plan.chain_conflicts;
                let disk_conflicts =
                    backend::preview_undo_run(&plan.config, self.database.path(), &plan.items)
                        .await?;
                for conflict in disk_conflicts {
                    if !conflicts
                        .iter()
                        .any(|existing| existing.path == conflict.path)
                    {
                        conflicts.push(conflict);
                    }
                }
                let files = plan
                    .items
                    .into_iter()
                    .map(|item| wire::UndoFileAction {
                        path: item.path,
                        old_path: item.old_path,
                        action: item.action,
                        added: item.added,
                        removed: item.removed,
                        snapshot_omitted: item.snapshot_omitted,
                    })
                    .collect();
                return Ok(Frame::UndoPreview {
                    preview: wire::UndoPreview {
                        target_run_id: plan.target_run_id,
                        turns: plan.turns,
                        files,
                        conflicts,
                    },
                });
            }
            Request::UndoRun { key, run_id } => {
                {
                    let live = self.live.lock().expect("service live state");
                    ensure!(
                        live.branches
                            .values()
                            .all(|branch| branch.controls.is_none()),
                        "Stop the active run before undoing workspace changes."
                    );
                }
                let plan = self
                    .database
                    .load_run_undo_plan(key.clone(), run_id)
                    .await?;
                if let Some(first) = plan.chain_conflicts.first() {
                    anyhow::bail!("Cannot undo '{}': {}", first.path, first.reason);
                }
                backend::undo_run(&plan.config, self.database.path(), &plan.items).await?;
                self.database
                    .record_run_undone(key, plan.reverted_run_ids.clone())
                    .await?;
                return Ok(Frame::RunUndone {
                    run_id,
                    reverted_run_ids: plan.reverted_run_ids,
                });
            }
            Request::RevertPreview { key, event_id } => {
                self.pause_branch_for_revert(&key).await?;
                let plan = self
                    .database
                    .load_revert_message_plan(key, event_id)
                    .await?;
                let (turns, files, conflicts) = if let Some(undo_plan) = plan.undo_plan {
                    let mut conflicts = undo_plan.chain_conflicts;
                    let disk_conflicts = backend::preview_undo_run(
                        &undo_plan.config,
                        self.database.path(),
                        &undo_plan.items,
                    )
                    .await?;
                    for conflict in disk_conflicts {
                        if !conflicts
                            .iter()
                            .any(|existing| existing.path == conflict.path)
                        {
                            conflicts.push(conflict);
                        }
                    }
                    let files = undo_plan
                        .items
                        .into_iter()
                        .map(|item| wire::UndoFileAction {
                            path: item.path,
                            old_path: item.old_path,
                            action: item.action,
                            added: item.added,
                            removed: item.removed,
                            snapshot_omitted: item.snapshot_omitted,
                        })
                        .collect();
                    (undo_plan.turns, files, conflicts)
                } else {
                    (Vec::new(), Vec::new(), Vec::new())
                };
                return Ok(Frame::RevertPreview {
                    preview: wire::RevertPreview {
                        target_event_id: plan.target_event_id,
                        prompt_text: plan.prompt_text,
                        turns,
                        files,
                        conflicts,
                    },
                });
            }
            Request::RevertMessage {
                key,
                event_id,
                undo_files,
            } => {
                self.pause_branch_for_revert(&key).await?;
                if undo_files {
                    let plan = self
                        .database
                        .load_revert_message_plan(key.clone(), event_id)
                        .await?;
                    if let Some(undo_plan) = plan.undo_plan {
                        if let Some(first) = undo_plan.chain_conflicts.first() {
                            anyhow::bail!("Cannot undo '{}': {}", first.path, first.reason);
                        }
                        backend::undo_run(
                            &undo_plan.config,
                            self.database.path(),
                            &undo_plan.items,
                        )
                        .await?;
                    }
                }
                let (prompt_text, through) = self
                    .database
                    .rewind_branch_to_event(key.clone(), event_id)
                    .await?;
                {
                    let mut live = self.live.lock().expect("service live state");
                    let branch = live.branches.entry(key.clone()).or_default();
                    branch.rewind_epoch = branch.rewind_epoch.wrapping_add(1);
                    branch.activity.last_finished_run = None;
                    branch.suggestion_consumed_run = None;
                    branch.preview = None;
                }
                self.changes.send_replace(());
                return Ok(Frame::MessageReverted {
                    key,
                    event_id,
                    prompt_text,
                    through,
                });
            }
            Request::ResolvePlan {
                key,
                plan_id,
                action,
            } => {
                ensure!(
                    self.database.waiting_question_run(&key).await?.is_none(),
                    "Finish or cancel the suspended questions before updating this plan."
                );
                {
                    let live = self.live.lock().expect("service live state");
                    ensure!(!live.stopping, "The Optimal service is shutting down.");
                    ensure!(
                        live.branches
                            .get(&key)
                            .is_none_or(|branch| branch.controls.is_none()),
                        "Finish or stop the active run before updating this plan."
                    );
                }
                if matches!(
                    action,
                    optimal_core::planning::PlanAction::Approve
                        | optimal_core::planning::PlanAction::RequestRevision { .. }
                ) {
                    ensure!(
                        self.run_slots.available_permits() > 0,
                        "The service has four active runs. Retry when a run finishes."
                    );
                }
                let updated = self
                    .database
                    .resolve_plan(key.clone(), plan_id.clone(), action.clone())
                    .await?;
                match action {
                    optimal_core::planning::PlanAction::Approve => {
                        self.start(key, Start::ExecutePlan { plan_id }).await?;
                    }
                    optimal_core::planning::PlanAction::RequestRevision { feedback } => {
                        let revision_prompt = format!(
                            "Revise the implementation plan `{}` based on this feedback:\n\n{}",
                            updated.title,
                            feedback.trim()
                        );
                        self.start_with_revision(
                            key,
                            Start::Plan {
                                text: revision_prompt,
                            },
                            None,
                            Some(plan_id),
                        )
                        .await?;
                    }
                    optimal_core::planning::PlanAction::Reject { .. } => {}
                }
            }
            Request::RequestSuggestion {
                key,
                run_id,
                request_id,
            } => {
                return self.request_suggestion(key, run_id, request_id).await;
            }
            Request::CancelSuggestion {
                key,
                run_id,
                request_id,
            } => {
                self.cancel_suggestion(&key, run_id, request_id);
            }
            Request::Handshake
            | Request::Subscribe { .. }
            | Request::SubscribeWindow { .. }
            | Request::Shutdown => {
                unreachable!("this request is handled by the connection")
            }
        }
        Ok(Frame::Accepted)
    }
}

fn populate_tool_details(snapshot: &mut wire::ContextSnapshot) {
    if let Some(row) = snapshot
        .setup_rows
        .iter_mut()
        .find(|row| row.id == "system")
        && row.items.iter().any(|item| item.detail.is_none())
    {
        let mut builtins = execution::base_instructions(false, false);
        builtins.extend(execution::base_instructions(true, false));
        for enabled in [true, false] {
            builtins.push(Message::text(
                Role::System,
                execution::shell_instruction(enabled),
            ));
        }
        let known = optimal_core::agent::estimate_setup(&builtins, &[]);
        for item in &mut row.items {
            if item.detail.is_none()
                && let Some(matched) = known.instructions.iter().find(|candidate| {
                    candidate.name == item.name && candidate.tokens == item.tokens
                })
            {
                item.detail = matched.detail.as_ref().map(|text| {
                    format!("Current built-in guidance matching this saved entry\n\n{text}")
                });
            }
        }
    }
    let Some(catalog_row) = snapshot
        .setup_rows
        .iter()
        .find(|row| row.id == "tool_catalog")
    else {
        return;
    };
    if catalog_row.items.is_empty() {
        return;
    }
    let mut defs = Vec::new();
    #[cfg(feature = "workspace")]
    defs.extend(optimal_workspace::tool_definitions());
    defs.push(optimal_core::planning::manage_tasks_definition());
    defs.push(optimal_core::planning::submit_plan_definition());
    defs.push(optimal_core::planning::discussion_definition());
    defs.push(optimal_core::questions::definition());
    defs.push(optimal_core::subagent::definition());
    defs.extend(optimal_core::agent::context_tool_definitions());
    #[cfg(feature = "workspace")]
    defs.extend(plan_scratch::definitions());
    #[cfg(feature = "workspace")]
    defs.extend(extensions::definitions());
    defs.extend(catalog_tools::definitions());

    let by_name: std::collections::BTreeMap<&str, &optimal_core::tools::ToolDefinition> =
        defs.iter().map(|def| (def.name.as_str(), def)).collect();
    for item in &catalog_row.items {
        if let Some(def) = by_name.get(item.name.as_str()) {
            let payload = serde_json::json!({
                "name": def.name,
                "description": def.description,
                "inputSchema": def.shared_schema().as_ref(),
            });
            if let Ok(pretty) = serde_json::to_string_pretty(&payload) {
                snapshot.tool_details.insert(item.name.clone(), pretty);
            }
        }
    }
}

impl Service {
    fn check_interactive_input(&self, live: &Live, key: &SessionKey) -> Result<()> {
        ensure!(
            self.interactive
                || !live
                    .branches
                    .get(key)
                    .is_some_and(|branch| branch.interactive_control && branch.controls.is_some()),
            "Use the desktop to direct this Full control run."
        );
        Ok(())
    }

    async fn pause_branch_for_revert(&self, key: &SessionKey) -> Result<()> {
        const REVERT_STOP_TIMEOUT: Duration = Duration::from_secs(15);
        let deadline = tokio::time::Instant::now() + REVERT_STOP_TIMEOUT;
        loop {
            let mut changes = self.changes.subscribe();
            let cancellation = {
                let mut live = self.live.lock().expect("service live state");
                ensure!(!live.stopping, "The Optimal service is shutting down.");
                ensure!(
                    live.branches
                        .iter()
                        .all(|(other, branch)| other == key || branch.controls.is_none()),
                    "Finish or stop active agent runs on other branches before reverting a message."
                );
                if let Some(branch) = live.branches.get_mut(key) {
                    if let Some(suggestion) = branch.in_flight_suggestion.take() {
                        suggestion.cancellation.cancel();
                    }
                    branch
                        .controls
                        .as_ref()
                        .map(|controls| controls.cancellation.clone())
                } else {
                    None
                }
            };
            let Some(cancellation) = cancellation else {
                return Ok(());
            };
            cancellation.cancel();
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                anyhow::bail!(
                    "Timed out waiting for the active run to stop before reverting. Wait for it to finish and retry."
                );
            }
            tokio::time::timeout(remaining, changes.changed())
                .await
                .map_err(|_| {
                    anyhow::anyhow!(
                        "Timed out waiting for the active run to stop before reverting. Wait for it to finish and retry."
                    )
                })?
                .context("The Optimal service stopped before reverting.")?;
        }
    }
}

#[cfg(test)]
mod tool_detail_tests {
    use super::*;
    use crate::protocol::desktop::ContextSetupRow;
    use optimal_core::agent::ContextSetupItem;

    #[test]
    fn populate_tool_details_fills_core_catalog_and_workspace_schemas() {
        let mut names = vec![
            "manage_tasks",
            "ask_user",
            "inspect_catalog",
            "read_tool_output",
        ];
        if cfg!(feature = "workspace") {
            names.push("read_file");
        }
        let mut snapshot = wire::ContextSnapshot {
            setup_rows: vec![ContextSetupRow {
                id: "tool_catalog".into(),
                label: "Tool catalog".into(),
                tokens: 1000,
                share_pct: 5.0,
                estimated: true,
                items: names
                    .iter()
                    .map(|name| ContextSetupItem {
                        detail: None,
                        name: (*name).into(),
                        tokens: 100,
                    })
                    .collect(),
            }],
            ..Default::default()
        };
        populate_tool_details(&mut snapshot);
        for name in names {
            let raw = snapshot
                .tool_details
                .get(name)
                .unwrap_or_else(|| panic!("missing tool detail for {name}"));
            let parsed: serde_json::Value = serde_json::from_str(raw).unwrap();
            assert_eq!(parsed["name"], name);
            assert!(
                parsed["description"]
                    .as_str()
                    .is_some_and(|s| !s.is_empty())
            );
            assert!(parsed["inputSchema"].is_object());
        }
    }
}

#[cfg(test)]
mod revert_pause_tests {
    use super::*;

    #[tokio::test]
    async fn pause_branch_for_revert_stops_target_run_and_waits_for_release() {
        let dir = tempfile::tempdir().unwrap();
        let service = Service::new(
            Database::open(dir.path().join("revert-pause.db"))
                .await
                .unwrap(),
            true,
        )
        .await
        .unwrap();
        let key = SessionKey {
            session: "revert-session".into(),
            branch: "main".into(),
        };
        let other = SessionKey {
            session: "other-session".into(),
            branch: "main".into(),
        };
        let other_cancel = CancellationToken::new();
        let (other_input, _other_rx) = RunQueue::new();
        {
            let mut live = service.live.lock().unwrap();
            let branch = live.branches.entry(other.clone()).or_default();
            branch.activity.active = true;
            branch.controls = Some(Controls {
                #[cfg(feature = "workspace")]
                browser: None,
                cancellation: other_cancel.clone(),
                input: other_input,
            });
        }
        assert!(service.pause_branch_for_revert(&key).await.is_err());
        assert!(!other_cancel.is_cancelled());
        {
            let mut live = service.live.lock().unwrap();
            live.branches.get_mut(&other).unwrap().controls = None;
        }

        let target_cancel = CancellationToken::new();
        let (target_input, _target_rx) = RunQueue::new();
        {
            let mut live = service.live.lock().unwrap();
            let branch = live.branches.entry(key.clone()).or_default();
            branch.activity.active = true;
            branch.controls = Some(Controls {
                #[cfg(feature = "workspace")]
                browser: None,
                cancellation: target_cancel.clone(),
                input: target_input,
            });
        }
        let service_bg = service.clone();
        let key_bg = key.clone();
        let cancel_bg = target_cancel.clone();
        let releaser = tokio::spawn(async move {
            cancel_bg.cancelled().await;
            let mut live = service_bg.live.lock().unwrap();
            live.branches.get_mut(&key_bg).unwrap().controls = None;
            service_bg.changes.send_replace(());
        });
        service.pause_branch_for_revert(&key).await.unwrap();
        releaser.await.unwrap();
        assert!(target_cancel.is_cancelled());
        assert!(
            service
                .live
                .lock()
                .unwrap()
                .branches
                .get(&key)
                .unwrap()
                .controls
                .is_none()
        );
    }
}
