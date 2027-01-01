use super::*;
impl Desktop {
    pub(crate) fn new(
        connection: Connection,
        runtime: Handle,
        channel: mpsc::Sender<Update>,
        smoke: Option<Smoke>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut input = |cx: &mut Context<Self>, hint| {
            cx.new(|cx| InputState::new(window, cx).placeholder(hint))
        };
        #[cfg(windows)]
        let executable_directory = std::env::current_exe().ok().and_then(|path| {
            path.parent()
                .map(|parent| parent.canonicalize().unwrap_or_else(|_| parent.to_owned()))
        });
        #[cfg(windows)]
        let current = std::env::current_dir()
            .ok()
            .map(|path| path.canonicalize().unwrap_or(path))
            .filter(|path| executable_directory.as_ref() != Some(path))
            .map_or_else(String::new, |path| path.to_string_lossy().into_owned());
        #[cfg(unix)]
        let current = String::new();
        let fields = Fields {
            key: cx.new(|cx| Input::new("Provider API key", String::new(), false, true, cx)),
            chat_search: input(cx, "Search"),
            model_search: input(cx, "Search models"),
            provider_search: input(cx, "Search providers"),
            workflow_name: input(cx, "Workflow name"),
            workflow_prompt: input(cx, "Prompt for this conversation"),
            workflow_minutes: input(cx, "Repeat every N minutes (blank for manual)"),
            operation: input(cx, "Operation JSON"),
            composer_models: input(cx, "Search models"),
            composer_projects: input(cx, "Search projects"),
            context_limit: input(cx, "Default"),
            input_limit: input(cx, "Default"),
            output_limit: input(cx, "Default or auto"),
            prompt: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .placeholder("Ask a question · / commands · @ attach files")
                    .auto_grow(1, 4)
                    .submit_on_enter(true)
            }),
        };
        cx.subscribe_in(
            &fields.prompt,
            window,
            |this, input, event, window, cx| match event {
                InputEvent::PressEnter { shift: false, .. } => this.submit(window, cx),
                InputEvent::Change => {
                    let value = input.read(cx).value().to_string();
                    this.prompt_changed(&value, cx);
                    this.sync_suggestion_placeholder(window, cx);
                }
                InputEvent::Focus | InputEvent::Blur => cx.notify(),
                InputEvent::PressEnter { shift: true, .. } => {}
            },
        )
        .detach();
        let desktop = cx.weak_entity();
        let slash_keys = cx.intercept_keystrokes(move |event, window, cx| {
            if matches!(
                event.keystroke.key.as_str(),
                "up" | "down" | "tab" | "Tab" | "escape"
            ) {
                if event.keystroke.key.eq_ignore_ascii_case("tab")
                    && event.keystroke.modifiers.control
                    && !event.keystroke.modifiers.alt
                    && !event.keystroke.modifiers.platform
                {
                    let forward = !event.keystroke.modifiers.shift;
                    let _ = desktop.update(cx, |this, cx| {
                        this.cycle_session_tab(forward, window, cx);
                    });
                    cx.stop_propagation();
                    return;
                }
                let _ = desktop.update(cx, |this, cx| {
                    if this.navigate_model_popover(&event.keystroke, window, cx) {
                        return;
                    }
                    if this.navigate_slash_menu(&event.keystroke, window, cx) {
                        return;
                    }
                    if this.navigate_prompt_history(&event.keystroke, window, cx) {
                        return;
                    }
                    if event.keystroke.modifiers.number_of_modifiers() == 0
                        && this
                            .fields
                            .prompt
                            .read(cx)
                            .focus_handle(cx)
                            .is_focused(window)
                    {
                        match event.keystroke.key.as_str() {
                            "tab" if this.accept_suggestion(window, cx) => {
                                cx.stop_propagation();
                            }
                            "escape" if this.dismiss_suggestion(window, cx) => {
                                cx.stop_propagation();
                            }
                            _ => {}
                        }
                    }
                });
            }
        });
        cx.subscribe(&fields.composer_models, |this, _, event, cx| match event {
            InputEvent::Change => {
                this.composer_model_highlight = 0;
                this.composer_models_scroll.wheel.cancel();
                this.composer_models_scroll
                    .handle
                    .set_offset(gpui_kit::point(gpui_kit::px(0.), gpui_kit::px(0.)));
                cx.notify();
            }
            InputEvent::PressEnter { .. } => {
                this.accept_highlighted_model(cx);
            }
            _ => {}
        })
        .detach();
        cx.subscribe(&fields.model_search, |_, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        cx.subscribe(&fields.provider_search, |_, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        cx.subscribe(&fields.chat_search, |this, input, event, cx| match event {
            InputEvent::Change => {
                let value = input.read(cx).value();
                this.projects.set_query(&value);
                if !value.trim().is_empty() {
                    this.sidebar_search_open = true;
                }
                cx.notify();
            }
            InputEvent::Blur if input.read(cx).value().trim().is_empty() => {
                this.sidebar_search_open = false;
                cx.notify();
            }
            _ => {}
        })
        .detach();
        cx.subscribe(&fields.key, |this, _, _: &Submitted, cx| this.store_key(cx))
            .detach();
        cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active() {
                this.clear_suggestion(window, cx);
                cx.notify();
            }
            this.prompt_ripple.update(cx, |_, cx| cx.notify());
        })
        .detach();
        let plan_revision_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Describe requested changes to the plan")
        });
        cx.subscribe(&plan_revision_input, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            } else if matches!(event, InputEvent::PressEnter { .. })
                && let Some(plan_id) = this.revising_plan.clone()
            {
                let feedback = this.plan_revision_input.read(cx).value();
                let trimmed = feedback.trim().to_owned();
                if !trimmed.is_empty() {
                    this.resolve_plan(
                        plan_id,
                        optimal_core::planning::PlanAction::RequestRevision { feedback: trimmed },
                        cx,
                    );
                }
            }
        })
        .detach();
        let recent_models = model_picker::recent::load_recent(&connection.0.directory);
        let composer_preferences = composer::preferences::load_preferences(&connection.0.directory);
        let preference_writer = composer::preferences::writer(
            &runtime,
            connection.0.directory.clone(),
            channel.clone(),
        );
        let this = Self {
            stop_keys: Default::default(),
            question_drafts: BTreeMap::new(),
            connection,
            runtime,
            channel,
            fields,
            draft_has_text: false,
            prompt_history_index: None,
            prompt_history_draft: None,
            prompt_history_applied_text: None,
            queued_messages: std::collections::VecDeque::new(),
            queued_expanded: true,
            next_queued_message: 1,
            attachments: Vec::new(),
            inline_file_tags: std::collections::HashSet::new(),
            attachment_picker_open: false,
            attachment_menu_dismissed: false,
            at_selection: 0,
            workspace_files_owner: String::new(),
            workspace_files: Vec::new(),
            workspace_files_loading: false,
            _slash_keys: slash_keys,
            slash_selection: None,
            extension_picker: None,
            plan_mode: false,
            sessions: Vec::new(),
            sessions_loaded: false,
            session_poll_scheduled: false,
            prepared_draft: None,
            auto_select_session: true,
            deleting_sessions: BTreeSet::new(),
            projects: projects::Projects::new(current.clone()),
            selected: None,
            hovered_tab: None,
            open_sessions: Vec::new(),
            transcript: Transcript::default(),
            conversation_rows: Vec::new(),
            history: Default::default(),
            history_limit: history::page_size(),
            history_requests: HashMap::new(),
            history_cache: Default::default(),
            history_bookmarks: Default::default(),
            expanded_thinking: BTreeSet::new(),
            expanded_prompts: BTreeSet::new(),
            expanded_turns: BTreeSet::new(),
            expanded_commands: HashSet::new(),
            copied_prompt: None,
            hovered_assistant: None,
            list: Self::conversation_list(),
            transcript_dirty_from: None,
            transcript_wheel: Default::default(),
            project_scroll: Default::default(),
            tree_scroll: Default::default(),
            models_scroll: Default::default(),
            composer_models_scroll: Default::default(),
            composer_projects_scroll: Default::default(),
            generation: 0,
            feed: CancellationToken::new(),
            cursor: Arc::default(),
            connected: false,
            feed_notice: None,
            service_ready: None,
            submitting: false,
            pending_prompt: None,
            local_prompts: Vec::new(),
            next_local_prompt: -1,
            model_picker_open: false,
            model_picker_focus: None,
            composer_model_popover_open: false,
            composer_model_highlight: 0,
            token_limits_open: false,
            new_permissions: Permissions::default(),
            new_tokens: TokenLimits::default(),
            new_reasoning: ReasoningSetting::Auto,
            sessions_open: true,
            sidebar_search_open: false,
            right_pane: RightPane::None,
            layout: None,
            pane_widths: motion::PaneWidths::default(),
            motion: motion::DesktopMotion::default(),
            transcript_motion: motion::TranscriptMotion::default(),
            prompt_ripple: cx.new(|_| composer::PromptRipple::default()),
            status_loader: cx.new(|_| view::StatusLoader::default()),
            status_shimmer: cx.new(|_| {
                view::ShimmerText::new(
                    theme::typography::ui_font(FontWeight::MEDIUM),
                    px(13.5),
                    px(18.),
                    theme::MUTED,
                    theme::TEXT,
                    theme::TEXT,
                )
            }),
            drafting_shimmer: cx.new(|_| {
                view::ShimmerText::new(
                    theme::typography::ui_font(FontWeight::NORMAL),
                    px(13.5),
                    px(19.),
                    theme::MUTED,
                    theme::TEXT,
                    theme::MUTED,
                )
            }),
            thinking_shimmer: cx.new(|_| {
                view::ShimmerText::new(
                    theme::typography::role_font(theme::TypographyRole::ThinkingLabel),
                    px(theme::TypographyRole::ThinkingLabel.spec().size),
                    px(theme::TypographyRole::ThinkingLabel.spec().line_height),
                    theme::MUTED,
                    theme::TEXT,
                    theme::MUTED,
                )
            }),
            working_shimmer: cx.new(|_| {
                view::ShimmerText::new(
                    theme::typography::role_font(theme::TypographyRole::ToolLabel),
                    px(theme::TypographyRole::ToolLabel.spec().size),
                    px(theme::TypographyRole::ToolLabel.spec().line_height),
                    theme::MUTED,
                    theme::TEXT,
                    theme::MUTED,
                )
            }),
            task_spinner: cx.new(|_| planning::TaskSpinner::default()),
            focus: FocusScopes {
                sessions: cx.focus_handle(),
                right: cx.focus_handle(),
                conversation: cx.focus_handle(),
                preview: cx.focus_handle(),
            },
            files: files::Files::new(window, cx),
            workspace: current,
            model: "baidu/ernie-5.5-flash-preview:free".into(),
            provider: optimal_providers::default_provider(),
            catalog_provider: optimal_providers::default_provider(),
            providers: optimal_providers::list(),
            copilot_signing_in: false,
            copilot_code: None,
            provider_picker_open: false,
            automation_open: false,
            automation_result: String::new(),
            operation_open: false,
            operation_running: false,
            operation_result: None,
            models: Vec::new(),
            reasoning_models: BTreeMap::new(),
            context_windows: BTreeMap::new(),
            model_info: BTreeMap::new(),
            configured_providers: vec![optimal_providers::default_provider()],
            provider_catalogs: BTreeMap::new(),
            recent_models,
            models_loading: true,
            local_server_status: None,
            local_server_busy: false,
            local_server_loops: 2,
            credential: String::new(),
            key_pending: false,
            has_saved_key: false,
            detail: None,
            detail_item: None,
            inline_diffs: diff_view::InlineDiffs::default(),
            detail_loading: false,
            detail_requested: None,
            artifact: None,
            artifact_loading: false,
            expanded_run_summaries: BTreeSet::new(),
            live_tool_shimmers: HashMap::new(),
            run_summary_scroll: Default::default(),
            undoing_run: None,
            reverting_message: None,
            diff_preview: None,
            plan_preview: None,
            browser: None,
            browser_hidden: false,
            manual_browser: None,
            tab_selection: None,
            pending_tab: None,
            context_preview: None,
            plan_contents: HashMap::new(),
            revising_plan: None,
            plan_revision_input,
            resolving_plan: None,
            terminal_open: false,
            terminal_height: motion::TERMINAL_DEFAULT_HEIGHT,
            terminal: None,
            subagent_popover_open: false,
            subagent_view: None,
            expanded_approval: None,
            active_approval_index: 0,
            notice: None,
            composer_preferences,
            preference_writer,
            suggestion: composer::suggestion::SuggestionState::Idle,
            suggestion_dismissed_run: None,
            next_suggestion_request_id: 0,
            suggestion_placeholder_dirty: false,
            smoke,
            smoke_started: false,
            preview_renders: 0,
            smoke_rendered_rows: RefCell::default(),
        };
        this.send(Request::List, Reply::List);
        this.send(Request::Settings { load_models: true }, Reply::Catalog);
        this.send(Request::ConfiguredProviders, Reply::ConfiguredProviders);
        this
    }
}
impl Drop for Desktop {
    fn drop(&mut self) {
        self.feed.cancel();
        if let Some(browser) = self.manual_browser.take() {
            self.runtime.spawn(async move {
                browser.finish().await;
            });
        }
    }
}

async fn open_window(
    app: &AsyncApp,
    connection: Connection,
    runtime: Handle,
    smoke: Option<Smoke>,
    started: std::time::Instant,
    trace: bool,
) -> Result<(gpui_kit::AnyWindowHandle, Entity<Desktop>)> {
    let mut bounds = app.update(|app| Bounds::centered(None, size(px(1210.), px(790.)), app));
    if smoke
        .as_ref()
        .is_some_and(|smoke| matches!(smoke.mode, SmokeMode::Vote { index: 1, .. }))
    {
        bounds.origin.x += px(84.);
        bounds.origin.y += px(35.);
    }
    let (updates, mut incoming) = mpsc::channel(48);
    let options = WindowOptions {
        #[cfg(target_os = "linux")]
        app_id: Some("io.github.ronitdoes.Optimal".into()),
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(gpui_kit::TitlebarOptions {
            title: Some("Optimal".into()),
            appears_transparent: cfg!(windows),
            ..Default::default()
        }),
        window_min_size: Some(size(px(700.), px(500.))),
        window_background: if cfg!(windows) {
            WindowBackgroundAppearance::MicaBackdrop
        } else {
            WindowBackgroundAppearance::Opaque
        },
        inactive_frame_interval: Some(Duration::from_millis(16)),
        low_power_frame_interval: None,
        ..Default::default()
    };
    let (window, entity) = app
        .update(|app| {
            gpui_kit::open_window(options, app, move |window, cx| {
                #[cfg(windows)]
                if smoke.is_none() {
                    crate::services::tray::install(window, connection.clone(), runtime.clone());
                }
                #[cfg(unix)]
                if smoke.is_none() {
                    let host = connection.0.clone();
                    window.on_window_should_close(cx, move |window, _| {
                        if host.automation.busy() || host.service.desktop_activity().0 {
                            window.minimize_window();
                            false
                        } else {
                            true
                        }
                    });
                }
                let desktop =
                    cx.new(|cx| Desktop::new(connection, runtime, updates, smoke, window, cx));
                desktop.update(cx, |desktop, cx| desktop.focus_prompt(window, cx));
                if trace {
                    window.on_next_frame(move |_, _| {
                        eprintln!(
                            "OPTIMAL_BENCH first_frame_ms={:.3}",
                            started.elapsed().as_secs_f64() * 1_000.0
                        );
                    });
                }
                desktop
            })
        })
        .await?;
    let view = entity.downgrade();
    let executor = app.background_executor().clone();
    app.spawn(async move |cx| {
        let mut next_frame = None;
        while let Some(update) = incoming.recv().await {
            let mut batch = Vec::with_capacity(128);
            batch.push(update);
            while batch.len() < 128 {
                match incoming.try_recv() {
                    Ok(update) => batch.push(update),
                    Err(_) => break,
                }
            }
            let result = window.update(cx, |_, window, app| {
                view.update(app, |this, cx| {
                    for update in batch {
                        this.handle(update, window, cx);
                    }
                    cx.notify();
                })?;
                if next_frame.is_none() {
                    let (ready, frame) = tokio::sync::oneshot::channel();
                    window.on_next_frame(move |_, _| {
                        let _ = ready.send(());
                    });
                    next_frame = Some(frame);
                }
                Ok::<_, anyhow::Error>(())
            });
            if !matches!(result, Ok(Ok(()))) {
                break;
            }
            if let Some(frame) = &mut next_frame {
                tokio::select! {
                    ready = frame => {
                        next_frame = None;
                        if ready.is_err() { break; }
                    }
                    _ = executor.timer(Duration::from_millis(32)) => {}
                }
            }
        }
    })
    .detach();
    Ok((window, entity))
}

pub fn run() -> Result<()> {
    let started = std::time::Instant::now();
    let trace = std::env::var_os("OPTIMAL_BENCH_TRACE").is_some();
    let mut args = std::env::args().skip(1);
    let mut smoke = None;
    let mut instance = None;
    let mut state = None;
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--instance" => instance = Some(args.next().context("--instance needs a name")?),
            "--data-dir" => {
                state = Some(args.next().context("--data-dir needs a directory")?.into())
            }
            "--service-smoke" => smoke = Some(SmokeMode::Conversation { long: false }),
            "--stress-smoke" => smoke = Some(SmokeMode::Conversation { long: true }),
            #[cfg(windows)]
            "--prepare-approval-smoke" => {
                smoke = Some(SmokeMode::Prepare {
                    workspace: args
                        .next()
                        .context("--prepare-approval-smoke needs a scratch workspace")?,
                })
            }
            #[cfg(unix)]
            "--prepare-approval-smoke" => {
                smoke = Some(SmokeMode::Prepare {
                    workspace: String::new(),
                })
            }
            "--approval-smoke" => {
                smoke = Some(SmokeMode::Vote {
                    index: 0,
                    race: Rc::default(),
                })
            }
            _ => bail!("unknown desktop option"),
        }
    }
    #[cfg(unix)]
    if let Some(SmokeMode::Prepare { workspace }) = &mut smoke {
        let directory = state
            .as_deref()
            .context("Provide a fresh --data-dir for the approval test")?;
        *workspace = smoke::create_test_project(directory)?;
    }
    let runtime = crate::desktop_runtime()?;
    let connection = runtime.block_on(Connection::new(
        instance.unwrap_or_else(|| service::DEFAULT_INSTANCE.into()),
        state,
        smoke.is_some(),
    ))?;
    let handle = runtime.handle().clone();
    let verified = Rc::new(Cell::new(false));
    let printed = Rc::new(Cell::new(false));
    let opened = Rc::new(Cell::new(false));
    let result = verified.clone();
    let pass_printed = printed.clone();
    let window_opened = opened.clone();
    let verify = smoke.is_some();
    let check_message = match &smoke {
        Some(SmokeMode::Conversation { long: true }) => {
            "GPUI paged a long conversation, preserved its scroll anchor, and rendered the streamed answer."
        }
        Some(SmokeMode::Conversation { long: false }) => {
            "GPUI rendered live previews and the committed service transcript."
        }
        Some(SmokeMode::Prepare { .. }) => {
            "GPUI rendered a pending approval and closed its connection."
        }
        Some(SmokeMode::Vote { .. }) => {
            "Two GPUI windows restored the approval and rendered the same recorded decision."
        }
        None => "",
    };
    gpui_kit::application()
        .with_assets(DesktopAssets)
        .run(move |app: &mut App| {
            gpui_kit::init(app);
            theme::init(app);
            crate::services::computer_control::listen(
                app,
                &handle,
                connection.0.service.monitor_computer(),
            );
            app.on_window_closed(|app, _| {
                if app.windows().is_empty() {
                    app.quit();
                }
            })
            .detach();
            app.spawn(async move |cx| {
                let mut modes = vec![smoke.clone()];
                if let Some(SmokeMode::Vote { race, .. }) = &smoke {
                    modes.push(Some(SmokeMode::Vote {
                        index: 1,
                        race: race.clone(),
                    }));
                }
                let mut windows = Vec::with_capacity(modes.len());
                for mode in modes {
                    let check = mode.map(|mode| Smoke {
                        mode,
                        done: result.clone(),
                    });
                    match open_window(
                        cx,
                        connection.clone(),
                        handle.clone(),
                        check,
                        started,
                        trace,
                    )
                    .await
                    {
                        Ok(window) => windows.push(window),
                        Err(error) => {
                            eprintln!("Opening the desktop failed: {error:#}");
                            cx.update(|app| app.quit());
                            return;
                        }
                    }
                }
                window_opened.set(true);
                cx.update(|app| app.activate(true));
                if let Some(mode) = smoke {
                    let executor = cx.background_executor().clone();
                    let deadline = std::time::Instant::now() + Duration::from_secs(30);
                    let mut last_activation = None;
                    #[cfg(unix)]
                    let mut resumed = false;
                    while std::time::Instant::now() < deadline && !result.get() {
                        executor.timer(Duration::from_millis(40)).await;
                        if let SmokeMode::Vote { race, .. } = &mode {
                            let mut race = race.borrow_mut();
                            #[cfg(unix)]
                            if race.submitted
                                && !resumed
                                && let Some(id) = race.pending[0]
                            {
                                resumed = windows[0].1.update(cx, |view, _| {
                                    if view.resumable_approval() != Some(id) {
                                        return false;
                                    }
                                    view.resume_approval(id);
                                    true
                                });
                            }
                            if let [Some(first), Some(second)] = race.pending
                                && first == second
                                && !race.submitted
                            {
                                race.submitted = true;
                                let other = if cfg!(unix) {
                                    Decision::Allow
                                } else {
                                    Decision::Deny
                                };
                                for ((_, view), decision) in
                                    windows.iter().zip([Decision::Allow, other])
                                {
                                    view.update(cx, |view, _| view.resolve(first, decision));
                                }
                            }
                            if let [Some(left), Some(right)] = race.decisions {
                                result.set(
                                    race.submitted
                                        && left == right
                                        && Some(left.0) == race.pending[0],
                                );
                                break;
                            }
                            let missing = if race.submitted {
                                race.decisions.iter().position(Option::is_none)
                            } else {
                                race.pending.iter().position(Option::is_none)
                            };
                            let submitted = race.submitted;
                            drop(race);
                            if let Some(index) = missing
                                && last_activation != Some((submitted, index))
                            {
                                last_activation = Some((submitted, index));
                                let (handle, _) = &windows[index];
                                let _ = handle.update(cx, |_, window, _| {
                                    window.activate_window();
                                    window.refresh();
                                });
                            }
                        }
                    }
                    if let SmokeMode::Vote { race, .. } = &mode
                        && !result.get()
                    {
                        let race = race.borrow();
                        eprintln!(
                            "Approval smoke: pending {:?}, submitted {}, decisions {:?}",
                            race.pending, race.submitted, race.decisions
                        );
                    }
                    if result.get() {
                        println!("PASS: {check_message}");
                        let _ = std::io::Write::flush(&mut std::io::stdout());
                        pass_printed.set(true);
                    }
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
        });
    ensure!(opened.get(), "the GPUI desktop window did not open");
    if verify {
        ensure!(
            verified.get(),
            "the GPUI service smoke did not reach its expected state"
        );
        if !printed.get() {
            println!("PASS: {check_message}");
        }
    }
    Ok(())
}
