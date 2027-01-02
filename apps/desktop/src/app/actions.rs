use super::*;
impl Desktop {
    pub(crate) fn send(&self, request: Request, reply: Reply) {
        let connection = self.connection.clone();
        let channel = self.channel.clone();
        self.runtime.spawn(async move {
            let result = match connection.open().await {
                Ok(mut client) => service::exchange(&mut client, request)
                    .await
                    .map_err(|error| {
                        let delete_disconnected = matches!(reply, Reply::DeleteSession(_))
                            && error.downcast_ref::<std::io::Error>()
                                .is_some_and(|error| matches!(
                                    error.kind(),
                                    std::io::ErrorKind::UnexpectedEof
                                        | std::io::ErrorKind::BrokenPipe
                                        | std::io::ErrorKind::ConnectionReset
                                ));
                        ReplyError {
                            message: if delete_disconnected {
                                "The service closed the connection before confirming deletion. Reopen Optimal and check the session list.".into()
                            } else {
                                error.to_string()
                            },
                            unavailable: false,
                        }
                    }),
                Err(error) => Err(ReplyError {
                    message: error.to_string(),
                    unavailable: true,
                }),
            };
            let _ = channel.send(Update::Reply(reply, Box::new(result))).await;
        });
    }

    pub(crate) fn set_draft(&mut self, value: String, window: &mut Window, cx: &mut Context<Self>) {
        let cursor = value.len();
        self.set_draft_with_cursor(value, cursor, window, cx);
    }

    pub(crate) fn set_draft_with_cursor(
        &mut self,
        value: String,
        cursor: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prompt_changed(&value, cx);
        self.fields.prompt.update(cx, |input, cx| {
            let offset = cursor.min(value.len());
            input.set_value(value, window, cx);
            if offset > 0 && input.focus_handle(cx).is_focused(window) {
                let pos = input.text().offset_to_position(offset);
                input.set_cursor_position(pos, window, cx);
            }
        });
    }

    pub(crate) fn connect_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_keys = Default::default();
        self.tab_selection = None;
        self.feed.cancel();
        self.feed = CancellationToken::new();
        self.cursor = Arc::new(AtomicI64::new(if self.history.seeded {
            self.transcript.cursor
        } else {
            -1
        }));
        self.generation += 1;
        self.transcript.disconnected();
        self.sync_transcript_list(self.conversation_rows.len(), false);
        self.files.reset(window, cx);
        self.feed_notice = None;
        self.connected = false;
        self.artifact_loading = false;
        self.detail_loading = false;
        self.detail_requested = None;
        self.populate();
        self.populate_token_limits(window, cx);
        if self.right_pane == RightPane::Files {
            self.load_workspace_root();
        }
        if let Some(key) = self.selected.clone() {
            self.mark_history_smoke_open();
            self.spawn_feed(key);
        }
    }

    pub(crate) fn forget_session(
        &mut self,
        session: &str,
        refresh_list: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.history_cache.retain(|key| key.session != session);
        self.history_bookmarks
            .retain(|(key, _)| key.session != session);
        self.sessions.retain(|entry| entry.key.session != session);
        self.projects.reindex(&self.sessions);
        self.open_sessions
            .retain(|tab| tab.key.as_ref().is_none_or(|key| key.session != session));
        if self
            .hovered_tab
            .as_ref()
            .and_then(|key| key.as_ref())
            .is_some_and(|key| key.session == session)
        {
            self.hovered_tab = None;
        }
        if self
            .selected
            .as_ref()
            .is_some_and(|key| key.session == session)
        {
            let next = self
                .open_sessions
                .iter()
                .rfind(|tab| tab.shown)
                .map(|tab| tab.key.clone())
                .unwrap_or_else(|| {
                    self.sessions
                        .iter()
                        .find(|entry| {
                            entry
                                .config
                                .as_ref()
                                .is_some_and(|config| config.workspace == self.workspace)
                        })
                        .or_else(|| self.sessions.first())
                        .map(|entry| entry.key.clone())
                });
            if let Some(next) = next {
                self.select(next, window, cx);
            } else {
                self.activate_session(None, window, cx);
            }
            self.reveal_prompt(window, cx);
        }
        if refresh_list {
            self.send(Request::List, Reply::List);
        }
    }

    pub(crate) fn populate(&mut self) {
        if let Some(config) = self.selected_config() {
            let workspace = config.workspace.clone();
            let model = config.model.clone();
            let provider = config.provider.clone();
            self.workspace = workspace;
            self.model = model;
            if self.provider != provider {
                self.provider = provider;
                self.use_catalog(self.provider.clone());
            }
        } else if self
            .sessions
            .iter()
            .any(|entry| Some(&entry.key) == self.selected.as_ref())
        {
            self.workspace.clear();
        }
    }

    pub(crate) fn spawn_feed(&self, key: SessionKey) {
        let connection = self.connection.clone();
        let generation = self.generation;
        let channel = self.channel.clone();
        let cursor = self.cursor.clone();
        let cancellation = self.feed.clone();
        let around = self.history.bookmark.map(|anchor| anchor.sequence);
        let limit = self.history_limit;
        self.runtime.spawn(async move {
            tokio::select! {
                () = cancellation.cancelled() => (),
                () = listen(connection, key, generation, channel, cursor, around, limit) => (),
            }
        });
    }

    pub(crate) fn prompt_locked(&self) -> bool {
        self.submitting
            || self.pending_prompt.is_some()
            || self
                .selected
                .as_ref()
                .is_some_and(|key| self.deleting_sessions.contains(&key.session))
    }

    pub(crate) fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_suggestion(window, cx);
        if self.has_pending_questions() {
            return;
        }
        let text = self.fields.prompt.read(cx).value().to_string();
        if self.submit_slash_command(&text, window, cx) {
            return;
        }
        if self.attachment_menu_open(window, cx) {
            self.accept_selected_at_item(window, cx);
            return;
        }
        let directives = optimal_runtime::protocol::desktop::parse_prompt_directives(&text);
        let plan_turn = self.plan_mode || directives.plan;
        if let Some(selection) = &self.tab_selection {
            if !selection.is_current() {
                self.tab_selection = None;
                self.notice = Some(
                    "The page changed. Choose Give tab to agent again to share the current tab."
                        .into(),
                );
                cx.notify();
                return;
            }
            if plan_turn || self.transcript.activity.active {
                self.notice = Some("Tab sharing needs a new prompt outside Plan mode.".into());
                cx.notify();
                return;
            }
        } else if self.manual_browser.is_some()
            && directives.text.split_whitespace().next() == Some("/browser")
        {
            self.notice = Some(
                "Choose Give tab to agent in the browser, or close it to start a fresh /browser run."
                    .into(),
            );
            cx.notify();
            return;
        }
        if directives.text.split_whitespace().next() == Some("/browser")
            && (plan_turn || self.transcript.activity.active || directives.text == "/browser")
        {
            self.notice =
                Some("Use /browser followed by a task in a new prompt outside Plan mode.".into());
            cx.notify();
            return;
        }
        if self.prompt_locked()
            || self.attachment_picker_open
            || (directives.text.is_empty() && self.attachments.is_empty())
        {
            return;
        }
        if self.transcript.activity.active {
            let prompt = AttachedPrompt {
                text: directives.text,
                attachments: std::mem::take(&mut self.attachments),
            };
            self.queue_prompt(prompt, plan_turn, window, cx);
            return;
        }
        if !self.transcript.activity.active
            && self.smoke.is_none()
            && self.provider == optimal_providers::DEFAULT_PROVIDER
            && self.model != "optimal/demo"
            && let Err(error) =
                optimal_providers::validate_bundled_chat_model(&self.provider, &self.model)
        {
            self.notice = Some(error.to_string());
            self.model_picker_open = false;
            self.composer_model_popover_open = true;
            self.composer_model_highlight = 0;
            self.send(Request::ConfiguredProviders, Reply::ConfiguredProviders);
            self.ensure_picker_catalogs();
            cx.notify();
            return;
        }
        let id = self.next_local_prompt;
        self.next_local_prompt -= 1;
        let prompt = AttachedPrompt {
            text: directives.text,
            attachments: std::mem::take(&mut self.attachments),
        };
        self.pending_prompt = Some((id, prompt.clone(), plan_turn));
        self.pending_tab = self.tab_selection.take();
        self.plan_mode = false;
        let mut message = prompt.message();
        message.metadata.plan = plan_turn;
        self.local_prompts.push(TranscriptItem {
            id,
            event_id: id,
            sequence: self.transcript.cursor,
            run_id: None,
            bytes: 0,
            message,
        });
        self.motion.show_prompt(id);
        self.sync_transcript_list(self.conversation_rows.len(), false);
        self.prompt_history_index = None;
        self.prompt_history_draft = None;
        self.prompt_history_applied_text = None;
        self.set_draft(String::new(), window, cx);
        self.scroll_to_bottom(cx);
        self.notice = None;
        let Some(key) = self.selected.clone() else {
            self.auto_select_session = false;
            self.create_session(self.workspace.clone(), true, cx);
            return;
        };
        self.send_prompt_with_plan(key, prompt, plan_turn, cx);
    }

    pub(crate) fn send_prompt_with_plan(
        &mut self,
        key: SessionKey,
        prompt: AttachedPrompt,
        plan_mode: bool,
        cx: &mut Context<Self>,
    ) {
        self.dispatch_prompt(key, prompt, plan_mode, false, cx);
    }

    pub(crate) fn dispatch_prompt(
        &mut self,
        key: SessionKey,
        prompt: AttachedPrompt,
        plan_mode: bool,
        steer: bool,
        cx: &mut Context<Self>,
    ) {
        self.submitting = true;
        if let Some(selection) = self.pending_tab.take() {
            self.browser_hidden = false;
            self.send_tab_prompt(key, prompt, selection);
            cx.notify();
            return;
        }
        let request = if steer && !plan_mode && prompt.attachments.is_empty() {
            Request::Steer {
                key: key.clone(),
                text: prompt.text,
            }
        } else {
            Request::Start {
                key: key.clone(),
                input: Self::start_prompt(prompt, plan_mode),
            }
        };
        self.send(request, Reply::Prompt(key));
        cx.notify();
    }

    pub(crate) fn send_tab_prompt(
        &self,
        key: SessionKey,
        prompt: AttachedPrompt,
        selection: optimal_workspace::browser::TabSelection,
    ) {
        let service = self.connection.0.service.interactive();
        let channel = self.channel.clone();
        self.runtime.spawn(async move {
            let result = service
                .start_with_tab(key.clone(), prompt, selection)
                .await
                .map(|()| Frame::Accepted)
                .map_err(|error| ReplyError {
                    message: error.to_string(),
                    unavailable: false,
                });
            let _ = channel
                .send(Update::Reply(Reply::Prompt(key), Box::new(result)))
                .await;
        });
    }

    pub(crate) fn start_prompt(prompt: AttachedPrompt, plan_mode: bool) -> Start {
        if !plan_mode && prompt.text.split_whitespace().next() == Some("/browser") {
            Start::Browser { prompt }
        } else if !prompt.attachments.is_empty() {
            Start::Attached {
                prompt,
                plan: plan_mode,
            }
        } else if plan_mode {
            Start::Plan { text: prompt.text }
        } else {
            Start::Prompt { text: prompt.text }
        }
    }

    pub(crate) fn restore_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pending_tab = None;
        if let Some((id, mut prompt, was_plan)) = self.pending_prompt.take()
            && let Some(index) = self.local_prompts.iter().position(|prompt| prompt.id == id)
        {
            self.local_prompts.remove(index);
            self.sync_transcript_list(self.conversation_rows.len(), false);
            self.motion.cancel_prompt();
            self.expanded_prompts.remove(&id);
            let draft = self.fields.prompt.read(cx).value();
            if !draft.is_empty() {
                if !prompt.text.is_empty() {
                    prompt.text.push_str("\n\n");
                }
                prompt.text.push_str(&draft);
            }
            if was_plan {
                self.plan_mode = true;
            }
            self.attachments = prompt.attachments;
            self.set_draft(prompt.text, window, cx);
        }
    }

    pub(crate) fn stop(&self) {
        if let Some(key) = self.selected.clone()
            && self.transcript.activity.active
        {
            self.send(Request::Stop { key: key.clone() }, Reply::Control(key));
        }
    }

    pub(crate) fn new_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.new_session_in(self.workspace.clone(), window, cx);
    }

    pub(crate) fn new_session_in(
        &mut self,
        workspace: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.submitting {
            return;
        }
        self.auto_select_session = false;
        self.close_automations();
        self.model_picker_open = false;
        self.composer_model_popover_open = false;
        if self.right_pane == RightPane::Files {
            self.right_pane = RightPane::None;
        }
        self.switch_session(None, window, cx);
        if !self.submitting {
            self.set_draft_workspace(workspace);
            self.notice = None;
        }
        self.focus_prompt(window, cx);
        cx.notify();
    }

    pub(crate) fn set_draft_workspace(&mut self, workspace: String) {
        if self.workspace != workspace && self.new_permissions == Permissions::FullControl {
            self.new_permissions = Permissions::default();
        }
        self.workspace = workspace;
    }

    pub(crate) fn create_session(
        &mut self,
        workspace: String,
        send_draft: bool,
        cx: &mut Context<Self>,
    ) {
        self.show_session_tab(None);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let session = format!("chat-auto-{}-{now}", std::process::id());
        let key = SessionKey {
            session: session.clone(),
            branch: "main".into(),
        };
        self.submitting = true;
        self.model_picker_open = false;
        self.composer_model_popover_open = false;
        let protected = self
            .selected_config()
            .filter(|config| config.workspace == workspace)
            .or_else(|| {
                self.sessions
                    .iter()
                    .filter_map(|entry| entry.config.as_ref())
                    .find(|config| config.workspace == workspace)
            })
            .map_or_else(Vec::new, |config| config.protected.clone());
        let mut configuration = SessionConfig {
            tokens: self.new_tokens.clone(),
            reasoning: self.new_reasoning,
            workspace,
            model: self.model.clone(),
            provider: self.provider.clone(),
            protected,
            allow_write: false,
            allow_shell: false,
            full_control: false,
        };
        self.new_permissions.apply(&mut configuration);
        self.send(
            Request::Configure {
                session,
                configuration: configuration.clone(),
            },
            Reply::Configure(key, configuration, send_draft),
        );
        cx.notify();
    }
}
