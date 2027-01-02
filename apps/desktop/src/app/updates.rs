use super::*;
impl Desktop {
    pub(crate) fn handle(&mut self, update: Update, window: &mut Window, cx: &mut Context<Self>) {
        match update {
            Update::PreferencesFailed => {
                self.notice = Some("Composer settings could not be saved.".into());
            }
            Update::CredentialChanged { provider, result } => {
                self.key_pending = false;
                self.notice = Some(match result {
                    Ok(saved) => {
                        if self.catalog_provider == provider {
                            self.has_saved_key = saved;
                            self.refresh_provider_catalog();
                        }
                        if saved {
                            let entry = self.provider_catalogs.entry(provider.clone()).or_default();
                            entry.loaded = false;
                            entry.loading = true;
                            self.send(
                                Request::ProviderSettings {
                                    provider: provider.clone(),
                                },
                                Reply::PickerCatalog(provider.clone()),
                            );
                        } else {
                            self.provider_catalogs.remove(&provider);
                        }
                        self.send(Request::ConfiguredProviders, Reply::ConfiguredProviders);
                        let action = if saved { "saved in" } else { "removed from" };
                        format!(
                            "{provider} API key {action} {}.",
                            optimal_providers::credentials::STORE_NAME
                        )
                    }
                    Err(error) => error,
                });
                cx.notify();
            }
            Update::Automation(result) => {
                self.automations.result = result;
                cx.notify();
            }
            Update::WorkflowsScanned { generation, scan } => {
                self.apply_workflows_scan(generation, scan);
                cx.notify();
            }
            Update::BrowserNotice(message) => {
                self.notice = Some(message);
                cx.notify();
            }
            Update::ManualBrowserOpened(result) => {
                match result {
                    Ok(browser) => {
                        self.close_automations();
                        self.manual_browser = Some(browser);
                        self.browser_hidden = false;
                        self.right_pane = crate::app::RightPane::None;
                        self.model_picker_open = false;
                    }
                    Err(message) => {
                        self.notice = Some(message);
                    }
                }
                cx.notify();
            }
            Update::CopilotCode(url, code) => {
                self.copilot_code = Some((url, code));
                cx.notify();
            }
            Update::CopilotConnected(result) => {
                self.copilot_signing_in = false;
                self.copilot_code = None;
                match result {
                    Ok(()) => {
                        self.notice = Some("GitHub Copilot credentials saved.".into());
                        if self.catalog_provider == "github-copilot" {
                            self.refresh_provider_catalog();
                        }
                    }
                    Err(error) => self.notice = Some(error),
                }
                cx.notify();
            }
            Update::HistoryRetry(epoch) if epoch == self.generation => (),
            Update::SessionPoll => {
                self.session_poll_scheduled = false;
                if self.any_background_session_active() {
                    self.send(Request::List, Reply::List);
                    self.ensure_session_poll(cx);
                }
            }
            Update::WorkspaceFiles { workspace, files } => {
                if self.workspace_files_owner == workspace {
                    self.workspace_files = files;
                    self.workspace_files_loading = false;
                    cx.notify();
                }
            }
            Update::Reply(Reply::History(key, epoch, cursor), result) => {
                if self
                    .subagent_view
                    .as_ref()
                    .is_some_and(|view| view.key == key && view.generation == epoch)
                {
                    self.apply_subagent_history_reply(key, epoch, cursor, *result, cx);
                } else {
                    self.apply_history_reply(key, epoch, cursor, *result);
                }
            }
            Update::Reply(Reply::InlineDiff(epoch, event_id), result) => {
                self.apply_inline_diff(epoch, event_id, *result);
            }
            Update::Reply(Reply::RunDiffArtifact(key, run_id, digest), result) => {
                self.apply_run_diff_artifact(&key, run_id, &digest, *result);
            }
            Update::Reply(Reply::UndoPreview(key, run_id), result) => {
                self.open_undo_preview_dialog(&key, run_id, *result, window, cx);
            }
            Update::Reply(Reply::UndoRun(key, run_id), result) => {
                if !self.handle_background_reply(&Reply::UndoRun(key.clone(), run_id), &result) {
                    self.apply_undo_run_reply(&key, run_id, *result);
                }
            }
            Update::Reply(Reply::RevertPreview(key, event_id), result) => {
                self.handle_revert_preview_reply(&key, event_id, *result, window, cx);
            }
            Update::Reply(Reply::RevertMessage(key, event_id), result) => {
                if !self
                    .handle_background_reply(&Reply::RevertMessage(key.clone(), event_id), &result)
                {
                    self.apply_message_reverted_reply(&key, event_id, *result, window, cx);
                }
            }
            Update::Reply(Reply::ResolvePlan(key, plan_id), result) => {
                self.apply_resolve_plan_reply(&key, &plan_id, *result);
            }
            Update::Reply(Reply::AnswerQuestions(key, id), result) => {
                self.finish_question_submission(&key, id, *result);
            }
            Update::Reply(Reply::PlanArtifact(key, plan_id, digest), result) => {
                self.apply_plan_artifact(&key, &plan_id, &digest, *result);
            }
            Update::Reply(Reply::ContextSnapshot(key, seq), result) => {
                self.apply_context_snapshot(&key, seq, *result);
            }
            Update::Reply(Reply::Suggestion(key, run_id, request_id), result) => {
                self.apply_suggestion_reply(key, run_id, request_id, *result, window, cx);
            }
            Update::Reply(Reply::CancelSuggestion, _) => {}
            Update::Disconnected(epoch, message) if epoch == self.generation => {
                if self.smoke.is_some() {
                    eprintln!("{message}");
                }
                let rows_before = self.conversation_rows.len();
                self.transcript.disconnected();
                self.connected = false;
                self.service_ready = Some(false);
                self.feed_notice = Some(message);
                self.sync_transcript_list(rows_before, false);
            }
            Update::SubagentDisconnected(epoch, message) => {
                self.handle_subagent_disconnected(epoch, message);
            }
            Update::SubagentFeed(epoch, frame) => {
                self.handle_subagent_feed(epoch, *frame, cx);
            }
            Update::Feed(epoch, frame) if epoch == self.generation => match *frame {
                Frame::SessionUnavailable => {
                    if let Some(key) = self.selected.clone() {
                        self.forget_session(&key.session, true, window, cx);
                    }
                }
                Frame::Error { message } => {
                    if self.smoke.is_some() {
                        eprintln!("History feed: {message}");
                    }
                    self.feed_notice = Some(if message == "invalid IPC packet" {
                        "Restart Optimal to open conversation history.".into()
                    } else {
                        message
                    });
                    self.connected = false;
                    self.feed.cancel();
                }
                Frame::CatalogUpdated { .. } => {
                    self.apply_catalog_updated(cx);
                }
                frame => {
                    let rows_before = self.conversation_rows.len();
                    let was_connected = self.connected;
                    let was_active = self.transcript.activity.active;
                    let is_window_start = matches!(&frame, Frame::WindowStart { .. });
                    match self.apply_feed_frame(frame) {
                        Ok(()) => {
                            let is_active = self.transcript.activity.active;
                            if is_active
                                || !self.transcript.pending.is_empty()
                                || self.has_pending_questions()
                                || self.has_awaiting_plan()
                            {
                                self.clear_suggestion(window, cx);
                            } else if was_connected && !is_window_start && was_active && !is_active
                            {
                                if !self.queued_messages.is_empty() {
                                    if crate::features::composer::queue_can_auto_dispatch(self) {
                                        self.dispatch_next_queued(cx);
                                    }
                                } else if let Some(finished) =
                                    self.transcript.activity.last_finished_run
                                    && let Some(selected) = self.selected.clone()
                                {
                                    self.maybe_request_suggestion(selected, finished, window, cx);
                                }
                            }
                            if let Some(selected) = self.selected.clone() {
                                let running = self.is_session_running(&selected);
                                self.sync_session_active(&selected, running);
                            }
                            self.sync_live_subagents();
                            if let Some(preview) = &self.diff_preview
                                && run_summary::should_close_diff_preview(
                                    preview.run_id,
                                    &self.transcript.run_summaries,
                                    self.transcript.latest_run_summary.as_ref(),
                                )
                            {
                                self.close_run_diff_preview();
                            }
                            self.cursor.store(self.transcript.cursor, Ordering::Release);
                            if !self.connected && self.transcript.synced() {
                                self.feed_notice = None;
                                self.connected = true;
                                self.service_ready = Some(true);
                            }
                            if self.transcript.synced()
                                && !self.smoke_started
                                && let Some(smoke) = &self.smoke
                                && !matches!(smoke.mode, SmokeMode::Vote { .. })
                            {
                                self.smoke_started = true;
                                let prepare = matches!(smoke.mode, SmokeMode::Prepare { .. });
                                if matches!(smoke.mode, SmokeMode::Conversation { long: true }) {
                                    self.start_history_smoke(cx);
                                } else {
                                    let text = if prepare {
                                        "Write the demo file"
                                    } else {
                                        SMOKE_PROMPT
                                    };
                                    self.submit_smoke_prompt(text, !prepare, window, cx);
                                }
                            }
                            if let Some(smoke) = &self.smoke
                                    && let SmokeMode::Conversation { long } = smoke.mode
                                    && self.transcript.items.iter().any(|row| {
                                        row.message.role == Role::Assistant
                                            && row.message.content.iter().any(|part| matches!(part, Content::Text { text } if text == ANSWER))
                                    }) {
                                    let rows = self.transcript.items.len();
                                    let local_prompts = self.local_prompts.len();
                                    let detail_open = self.detail.is_some();
                                    let draft_retained = self.fields.prompt.read(cx).value().as_str()
                                        == SMOKE_DRAFT;
                                    let passed = self.preview_renders >= 2
                                        && rows >= if long { self.history_limit } else { 2 }
                                        && (!long || self.history.smoke_verified())
                                        && local_prompts == 0
                                        && (!long || detail_open)
                                        && draft_retained;
                                    smoke.done.set(passed);
                                    self.smoke = None;
                                    if !passed {
                                        eprintln!(
                                            "Smoke checks: preview renders={}, rows={rows}, local prompts={local_prompts}, tool output open={detail_open}, draft retained={draft_retained}",
                                            self.preview_renders,
                                        );
                                        cx.quit();
                                    }
                                }
                        }
                        Err(error) => {
                            self.feed_notice = Some(error.to_string());
                            self.feed.cancel();
                            self.feed = CancellationToken::new();
                            self.generation += 1;
                            self.inline_diffs.clear_loading();
                            self.connected = false;
                            self.transcript.disconnected();
                            self.sync_transcript_list(rows_before, false);
                            if let Some(key) = self.selected.clone() {
                                self.spawn_feed(key);
                            }
                        }
                    }
                }
            },
            Update::Reply(Reply::Workspace(pending), result) => {
                self.files
                    .apply(pending, (*result).map_err(|error| error.message), cx);
            }
            Update::Reply(reply, result) => {
                let result = *result;
                if let Reply::PickerCatalog(provider) = &reply {
                    if let Ok(Frame::Settings {
                        models,
                        reasoning_models,
                        context_windows,
                        model_info,
                        ..
                    }) = result
                    {
                        self.context_windows.extend(context_windows.clone());
                        if model_picker::recent::refresh_recent_metadata(
                            &mut self.recent_models,
                            provider,
                            &model_info,
                        ) {
                            self.persist_recent_models();
                        }
                        self.provider_catalogs.insert(
                            provider.clone(),
                            model_picker::recent::ProviderCatalog {
                                models,
                                reasoning_models,
                                context_windows,
                                model_info,
                                loading: false,
                                loaded: true,
                            },
                        );
                    } else {
                        let catalog = self.provider_catalogs.entry(provider.clone()).or_default();
                        catalog.loading = false;
                        catalog.loaded = true;
                    }
                    cx.notify();
                    return;
                }
                if matches!(&reply, Reply::Settings(id) if id != &self.catalog_provider)
                    || matches!(&reply, Reply::Catalog if self.catalog_provider != "openrouter")
                {
                    return;
                }
                if matches!(&reply, Reply::ProviderOperation | Reply::ProviderJobs) {
                    if matches!(&reply, Reply::ProviderOperation) {
                        self.operation_running = false;
                    }
                    self.operation_result = Some(match result {
                        Ok(Frame::ProviderOperation { result }) => {
                            serde_json::to_string_pretty(&result).unwrap_or_default()
                        }
                        Ok(Frame::ProviderJobs { jobs }) => {
                            serde_json::to_string_pretty(&jobs).unwrap_or_default()
                        }
                        Ok(_) => "Unexpected service reply.".into(),
                        Err(error) => error.message,
                    });
                    cx.notify();
                    return;
                }
                if self.handle_background_reply(&reply, &result) {
                    return;
                }
                if self.smoke.is_some()
                    && matches!(reply, Reply::List | Reply::Configure(..))
                    && let Err(error) = &result
                {
                    eprintln!("Desktop smoke setup: {}", error.message);
                }
                match &reply {
                    Reply::DeleteSession(session) => {
                        self.deleting_sessions.remove(session);
                    }
                    Reply::List => self.sessions_loaded = true,
                    Reply::Settings(_) | Reply::Catalog => self.models_loading = false,
                    Reply::LocalServerStart | Reply::LocalServerStop => {
                        self.local_server_busy = false;
                    }
                    _ => {}
                }
                let sends_prompt = matches!(reply, Reply::Prompt(_) | Reply::Configure(_, _, true));
                if matches!(
                    reply,
                    Reply::Prompt(_) | Reply::Configure(..) | Reply::Configuration(_, _)
                ) {
                    let rows_before = self.conversation_rows.len();
                    self.submitting = !sends_prompt && self.pending_prompt.is_some();
                    self.sync_transcript_list(rows_before, false);
                }
                let frame = match result {
                    Ok(frame) => {
                        if self.service_ready == Some(false) {
                            self.notice = None;
                        }
                        self.service_ready = Some(true);
                        frame
                    }
                    Err(error) => {
                        if matches!(reply, Reply::Catalog | Reply::ConfiguredProviders) {
                            return;
                        }
                        if error.unavailable {
                            self.service_ready = Some(false);
                        }
                        if sends_prompt {
                            self.restore_prompt(window, cx);
                        }
                        if matches!(reply, Reply::DeleteSession(_)) {
                            self.send(Request::List, Reply::List);
                        }
                        self.notice = Some(error.message);
                        return;
                    }
                };
                if sends_prompt && !matches!(frame, Frame::Accepted) {
                    self.restore_prompt(window, cx);
                    self.notice = Some("The service did not acknowledge the prompt.".into());
                    return;
                }
                match (reply, frame) {
                    (Reply::DeleteSession(session), Frame::Accepted) => {
                        self.forget_session(&session, false, window, cx);
                    }
                    (Reply::List, Frame::Sessions { mut entries }) => {
                        entries.retain(|entry| {
                            !self.deleting_sessions.contains(&entry.key.session)
                                && (!entry.key.session.starts_with("chat-auto-")
                                    || entry.title.is_some())
                        });
                        self.sync_background_activity(&entries);
                        self.sessions = entries;
                        self.projects.reindex(&self.sessions);
                        if self.recent_models.is_empty() {
                            model_picker::recent::seed_recent_from_sessions(
                                &mut self.recent_models,
                                &self.sessions,
                            );
                            if !self.recent_models.is_empty() {
                                self.persist_recent_models();
                                self.ensure_picker_catalogs();
                            }
                        }
                        if self.any_background_session_active() {
                            self.ensure_session_poll(cx);
                        }
                        if self.prepared_draft.as_ref().is_some_and(|(draft, _)| {
                            self.sessions.iter().any(|entry| &entry.key == draft)
                        }) {
                            self.prepared_draft = None;
                        }
                        if self.selected.is_none()
                            && let Some(smoke) = self.smoke.clone()
                        {
                            match smoke.mode {
                                SmokeMode::Conversation { long: false } => {
                                    self.smoke_started = true;
                                    self.workspace.clear();
                                    self.model = "optimal/demo".into();
                                    self.submit_smoke_prompt(SMOKE_PROMPT, true, window, cx);
                                }
                                SmokeMode::Conversation { long: true } => {
                                    self.configure_smoke("desktop-smoke", String::new())
                                }
                                SmokeMode::Prepare { workspace } => {
                                    self.configure_smoke("desktop-approvals", workspace)
                                }
                                SmokeMode::Vote { .. } => {
                                    self.select(
                                        SessionKey {
                                            session: "desktop-approvals".into(),
                                            branch: "main".into(),
                                        },
                                        window,
                                        cx,
                                    );
                                }
                            }
                        } else if self.selected.is_none() && self.auto_select_session {
                            self.auto_select_session = false;
                            if let Some(entry) = self.sessions.first() {
                                self.select(entry.key.clone(), window, cx);
                            }
                        } else if !self.model_picker_open {
                            self.populate();
                        }
                    }
                    (Reply::Configure(key, configuration, send_draft), Frame::Accepted) => {
                        self.model_picker_open = false;
                        self.composer_model_popover_open = false;
                        self.new_permissions = Permissions::default();
                        self.projects.reveal(&configuration.workspace);
                        self.prepared_draft = Some((key.clone(), configuration));
                        if let Some(tab) =
                            self.open_sessions.iter_mut().find(|tab| tab.key.is_none())
                        {
                            tab.key = Some(key.clone());
                        } else {
                            self.show_session_tab(Some(key.clone()));
                        }
                        self.selected = Some(key.clone());
                        self.connect_session(window, cx);
                        if send_draft
                            && let Some((_, prompt, plan_mode)) = self.pending_prompt.clone()
                        {
                            self.send_prompt_with_plan(key, prompt, plan_mode, cx);
                        }
                    }
                    (Reply::ConfiguredProviders, Frame::ConfiguredProviders { providers }) => {
                        self.configured_providers = providers;
                        self.ensure_picker_catalogs();
                    }
                    (Reply::CatalogReset, Frame::CatalogUpdated { .. }) => {
                        self.apply_catalog_updated(cx);
                        self.notice = Some("Catalog overrides reset.".into());
                    }
                    (
                        reply @ (Reply::LocalServerStatus
                        | Reply::LocalServerStart
                        | Reply::LocalServerStop),
                        Frame::LocalServerStatus { status },
                    ) => {
                        if let Some(loops) = status.loops {
                            self.local_server_loops = loops;
                        }
                        let should_refresh =
                            matches!(reply, Reply::LocalServerStart | Reply::LocalServerStop);
                        self.local_server_status = Some(status);
                        if should_refresh && self.catalog_provider == "llamacpp" {
                            self.models_loading = true;
                            self.send(
                                Request::ProviderSettings {
                                    provider: "llamacpp".into(),
                                },
                                Reply::Settings("llamacpp".into()),
                            );
                            self.send(Request::ConfiguredProviders, Reply::ConfiguredProviders);
                        }
                    }
                    (Reply::Configuration(key, configuration), Frame::Accepted) => {
                        let model_changed = self.model != configuration.model
                            || self.provider != configuration.provider;
                        self.model.clone_from(&configuration.model);
                        self.provider.clone_from(&configuration.provider);
                        self.model_picker_open = false;
                        if model_changed {
                            self.composer_model_popover_open = false;
                        }
                        if let Some((draft, saved)) = &mut self.prepared_draft
                            && draft.session == key.session
                        {
                            *saved = configuration.clone();
                        }
                        for entry in &mut self.sessions {
                            if entry.key.session == key.session {
                                entry.config = Some(configuration.clone());
                            }
                        }
                        self.projects.reindex(&self.sessions);
                        self.populate_token_limits(window, cx);
                    }
                    (Reply::Prompt(key), Frame::Accepted) => {
                        self.pending_prompt = None;
                        if key.session.starts_with("chat-auto-") {
                            self.send(Request::List, Reply::List);
                        }
                    }
                    (Reply::Resolve(_), Frame::Decision { id, recorded }) => {
                        self.transcript.pending.remove(&id);
                        self.transcript.latest_decision = Some((id, recorded));
                    }
                    (
                        Reply::Settings(_) | Reply::Catalog,
                        Frame::Settings {
                            saved_key,
                            environment_key,
                            store_unavailable,
                            models,
                            reasoning_models,
                            context_windows,
                            model_info,
                        },
                    ) => {
                        self.has_saved_key = saved_key;
                        self.credential = if saved_key {
                            optimal_providers::credentials::STORE_NAME.into()
                        } else if environment_key {
                            "Service environment".into()
                        } else if store_unavailable {
                            optimal_providers::credentials::CredentialError::Unavailable.to_string()
                        } else {
                            "API key setup".into()
                        };
                        let provider_id = self.catalog_provider.clone();
                        self.models = models.clone();
                        self.reasoning_models = reasoning_models.clone();
                        self.context_windows.extend(context_windows.clone());
                        self.model_info = model_info.clone();
                        if model_picker::recent::refresh_recent_metadata(
                            &mut self.recent_models,
                            &provider_id,
                            &model_info,
                        ) {
                            self.persist_recent_models();
                        }
                        self.provider_catalogs.insert(
                            provider_id,
                            model_picker::recent::ProviderCatalog {
                                models,
                                reasoning_models,
                                context_windows,
                                model_info,
                                loading: false,
                                loaded: true,
                            },
                        );
                    }
                    _ => (),
                }
            }
            _ => (),
        }
        self.sync_suggestion_placeholder(window, cx);
    }

    pub(crate) fn apply_catalog_updated(&mut self, cx: &mut Context<Self>) {
        self.providers = optimal_providers::list();
        let valid_ids: std::collections::HashSet<&str> =
            self.providers.iter().map(|p| p.id.as_str()).collect();
        if !valid_ids.contains(self.catalog_provider.as_str()) {
            self.catalog_provider = optimal_providers::default_provider();
        }
        self.provider_catalogs
            .retain(|id, _| valid_ids.contains(id.as_str()));
        for catalog in self.provider_catalogs.values_mut() {
            catalog.loaded = false;
        }
        self.send(Request::ConfiguredProviders, Reply::ConfiguredProviders);
        self.refresh_provider_catalog();
        cx.notify();
    }

    pub(crate) fn sync_session_active(&mut self, key: &SessionKey, active: bool) {
        set_session_entry_active(&mut self.sessions, key, active);
    }

    pub(crate) fn is_session_running(&self, key: &SessionKey) -> bool {
        if self.selected.as_ref() == Some(key) {
            return self.visible_run_state().is_some()
                || self.submitting
                || self.pending_prompt.is_some();
        }
        if self
            .sessions
            .iter()
            .any(|entry| &entry.key == key && entry.active)
        {
            return true;
        }
        self.is_saved_session_running(key)
    }

    pub(crate) fn any_background_session_active(&self) -> bool {
        self.sessions
            .iter()
            .any(|entry| Some(&entry.key) != self.selected.as_ref() && entry.active)
            || self.any_saved_session_active()
    }

    pub(crate) fn ensure_session_poll(&mut self, cx: &mut Context<Self>) {
        if self.session_poll_scheduled || !self.any_background_session_active() {
            return;
        }
        self.session_poll_scheduled = true;
        let channel = self.channel.clone();
        self.runtime.spawn(async move {
            time::sleep(Duration::from_secs(1)).await;
            let _ = channel.send(Update::SessionPoll).await;
        });
        cx.notify();
    }

    pub(crate) fn has_response_tail(&self) -> bool {
        !self.history_has_newer()
            && (self.transcript.preview.is_some()
                || !self.transcript.activity.active_tools.is_empty()
                || (!self.conversation_rows.is_empty()
                    && self.transcript.activity.active
                    && self
                        .transcript
                        .activity
                        .state
                        .is_some_and(|state| state != RunState::Idle)))
    }

    pub(crate) fn sync_transcript_list(&mut self, rows_before: usize, committed: bool) {
        let previous_count = self.list.item_count();
        let tail_count = self.visible_local_prompt_count() + usize::from(self.has_response_tail());
        if committed || previous_count > rows_before || tail_count > 0 {
            let tail = if committed {
                rows_before.saturating_sub(1)
            } else {
                rows_before
            };
            self.transcript_dirty_from = Some(
                self.transcript_dirty_from
                    .map_or(tail, |start| start.min(tail)),
            );
        }
    }

    pub(crate) fn flush_transcript_list(&mut self) {
        if let Some(start) = self.transcript_dirty_from.take() {
            let after = self.conversation_rows.len()
                + self.visible_local_prompt_count()
                + usize::from(self.has_response_tail());
            refresh_transcript_rows(&self.list, start, after);
        }
    }
}
