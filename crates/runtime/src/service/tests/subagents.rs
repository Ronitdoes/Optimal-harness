use super::*;
use optimal_core::{
    model::{
        BoxFuture, FinishReason, ModelCapabilities, ModelError, ModelEvent, ModelProvider,
        ModelRequest, ModelSink, ToolCall,
    },
    subagent::{self, TOOL},
    tools::{ToolOutcome, ToolRegistry},
};
use serde_json::Value;
use tokio::sync::mpsc;

#[cfg(all(windows, feature = "workspace"))]
mod brave;
#[cfg(all(windows, feature = "workspace"))]
mod live_brave;

struct Script {
    caps: ModelCapabilities,
    started: mpsc::UnboundedSender<String>,
    release: Semaphore,
}

impl ModelProvider for Script {
    fn name(&self) -> &str {
        "offline"
    }
    fn capabilities(&self, model: &str) -> Option<&ModelCapabilities> {
        (model == backend::DEMO_MODEL).then_some(&self.caps)
    }
    fn stream<'a>(
        &'a self,
        request: ModelRequest<'a>,
        emit: &'a mut ModelSink<'_>,
    ) -> BoxFuture<'a, std::result::Result<FinishReason, ModelError>> {
        Box::pin(async move {
            emit(ModelEvent::Started { request_id: None })?;
            let prompts = request
                .messages
                .iter()
                .filter(|m| m.is_user_prompt())
                .filter_map(|m| match m.content.first()? {
                    Content::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>();
            let task = *prompts.last().unwrap();
            #[cfg(feature = "workspace")]
            if task == "Exercise desktop corrections" {
                return desktop_step(request, emit);
            }
            if task == "Open Notepad and type hello" {
                assert!(
                    request
                        .tools
                        .iter()
                        .any(|tool| tool.name == "skill"
                            && tool.description.contains("computer-use"))
                );
                assert!(
                    !request
                        .tools
                        .iter()
                        .any(|tool| matches!(tool.name.as_str(), "execute_command" | "write_file"))
                );
                let (name, args) = match request.messages.last().unwrap().content.last().unwrap() {
                    Content::Text { .. } => ("skill", json!({"id":"computer-use"})),
                    Content::ToolResult { call_id, result } if call_id == "skill" => {
                        assert_eq!(result["status"], "success");
                        let body = result["result"]["content"].as_str().unwrap();
                        assert!(body.contains("open-computer-use"));
                        assert!(body.contains("open_app") && body.contains("type_text"));
                        ("mcp_list_tools", json!({"server":"open-computer-use"}))
                    }
                    Content::ToolResult { call_id, result } => {
                        assert_eq!(call_id, "mcp_list_tools");
                        assert_eq!(result["status"], "denied");
                        emit(ModelEvent::TextDelta("Stopped.".into()))?;
                        return Ok(FinishReason::Stop);
                    }
                    _ => panic!("Unexpected desktop response"),
                };
                emit(ModelEvent::ToolCallStarted {
                    index: 0,
                    id: name.into(),
                    name: name.into(),
                })?;
                emit(ModelEvent::ToolArgumentsDelta {
                    index: 0,
                    delta: args.to_string(),
                })?;
                return Ok(FinishReason::ToolCalls);
            }
            if task == "exercise extension batch"
                && request.messages.last().unwrap().is_user_prompt()
            {
                assert!(request.tools.iter().any(|d| d.name == "mcp_call"));
                if request.messages.iter().any(|message| {
                    message.content.iter().any(|part| {
                        matches!(part, Content::Text { text } if text.contains("Call mcp_list_tools first"))
                    })
                }) {
                    emit(ModelEvent::TextDelta("Discovery is required.".into()))?;
                    return Ok(FinishReason::Stop);
                }
                for (index, (name, arguments)) in [
                    (
                        "write_file",
                        json!({"path":"never.txt","content":"fixture"}),
                    ),
                    (
                        "mcp_call",
                        json!({"server":"local","tool":"unlisted","arguments":{}}),
                    ),
                ]
                .into_iter()
                .enumerate()
                {
                    emit(ModelEvent::ToolCallStarted {
                        index: index as u32,
                        id: format!("batch-{index}"),
                        name: name.into(),
                    })?;
                    emit(ModelEvent::ToolArgumentsDelta {
                        index: index as u32,
                        delta: arguments.to_string(),
                    })?;
                }
                return Ok(FinishReason::ToolCalls);
            }
            if task == "review edits" && request.messages.last().unwrap().is_user_prompt() {
                for (index, path) in [(0, "first.txt"), (1, "second.txt")] {
                    emit(ModelEvent::ToolCallStarted {
                        index,
                        id: format!("write-{index}"),
                        name: "write_file".into(),
                    })?;
                    emit(ModelEvent::ToolArgumentsDelta {
                        index,
                        delta: json!({"path":path,"content":"fixture"}).to_string(),
                    })?;
                }
                return Ok(FinishReason::ToolCalls);
            }
            if task == "delegate" && request.messages.last().unwrap().is_user_prompt() {
                emit(ModelEvent::ToolCallStarted {
                    index: 0,
                    id: "child".into(),
                    name: TOOL.into(),
                })?;
                emit(ModelEvent::ToolArgumentsDelta {
                    index: 0,
                    delta: json!({"action":"message","agent":"nested","message":"hold"})
                        .to_string(),
                })?;
                return Ok(FinishReason::ToolCalls);
            }
            if task == "hold" {
                self.started.send(task.into()).unwrap();
                self.release.acquire().await.unwrap().forget();
            }
            if task == "browser isolation" {
                assert!(
                    !request
                        .tools
                        .iter()
                        .any(|tool| tool.name.starts_with("mcp_") || tool.name == "skill")
                );
                assert!(
                    !request
                        .tools
                        .iter()
                        .any(|tool| optimal_core::browser::is_browser(&tool.name))
                );
            }
            if task == "inspect" {
                assert!(!request.tools.iter().any(|d| matches!(
                    d.name.as_str(),
                    "ask_user"
                        | "write_file"
                        | "execute_command"
                        | "submit_plan"
                        | "update_catalog"
                )));
                emit(ModelEvent::TextDelta(prompts.join("+")))?;
            } else if task == "tell parent" && request.messages.last().unwrap().role == Role::User {
                emit(ModelEvent::ToolCallStarted {
                    index: 0,
                    id: "up".into(),
                    name: TOOL.into(),
                })?;
                emit(ModelEvent::ToolArgumentsDelta {
                    index: 0,
                    delta: json!({"action":"message","agent":"parent","message":"news"})
                        .to_string(),
                })?;
                return Ok(FinishReason::ToolCalls);
            } else {
                emit(ModelEvent::TextDelta(prompts.join("+")))?;
            }
            Ok(FinishReason::Stop)
        })
    }
}

async fn control(team: &super::super::subagents::Team, arguments: Value) -> Value {
    let call = subagent::definition()
        .validate(&ToolCall {
            name: TOOL.into(),
            id: "call".into(),
            arguments: arguments.to_string(),
        })
        .unwrap();
    let result = time::timeout(
        Duration::from_secs(5),
        team.execute(&call, &CancellationToken::new()),
    )
    .await
    .unwrap();
    let ToolOutcome::Success { result } = result else {
        panic!("{result:?}");
    };
    result
}

#[cfg(feature = "workspace")]
#[tokio::test]
async fn browser_access_is_explicit_root_only_and_revocable() {
    use optimal_core::{browser, tools::ToolPolicy};
    let scratch = crate::test_scratch();
    let db = Database::open(scratch.path().join("browser.sqlite"))
        .await
        .unwrap();
    let config = SessionConfig {
        workspace: scratch.path().display().to_string(),
        allow_shell: true,
        allow_write: true,
        full_control: true,
        ..config()
    };
    let (team, _, _, _) = configured_team(db, config).await;
    let call = browser::definitions()[1]
        .validate(&ToolCall {
            id: "test".into(),
            name: browser::ACT.into(),
            arguments: json!({"action":"navigate","url":"http://localhost:3000/"}).to_string(),
        })
        .unwrap();
    assert!(
        !team
            .definitions()
            .iter()
            .any(|tool| browser::is_browser(&tool.name))
    );
    assert_eq!(team.authorize(&call).await, Decision::Deny);
    assert_eq!(
        team.execute(&call, &CancellationToken::new()).await,
        ToolOutcome::Denied
    );
    let team = team.with_browser(Default::default());
    assert_eq!(
        team.definitions()
            .iter()
            .filter(|tool| browser::is_browser(&tool.name))
            .count(),
        2
    );
    assert!(team.requires_approval(&call));
    assert_eq!(team.authorize(&call).await, Decision::Allow);
    assert_eq!(
        control(
            &team,
            json!({"action":"message","agent":"helper","message":"browser isolation"})
        )
        .await["state"],
        "started"
    );
    assert_eq!(
        control(&team, json!({"action":"wait"})).await["event"]["state"],
        "completed"
    );
    team.finish_run().await;
    assert!(matches!(
        team.execute(&call, &CancellationToken::new()).await,
        ToolOutcome::Denied | ToolOutcome::Interrupted { .. }
    ));
}

#[cfg(feature = "workspace")]
fn desktop_step(
    request: ModelRequest<'_>,
    emit: &mut ModelSink<'_>,
) -> std::result::Result<FinishReason, ModelError> {
    let feedback = request
        .messages
        .iter()
        .flat_map(|m| &m.content)
        .find_map(|part| match part {
            Content::Text { text } if text.starts_with("New tool proposal") => Some(text),
            _ => None,
        });
    let last = request
        .messages
        .iter()
        .rev()
        .find_map(|m| match m.content.last()? {
            Content::ToolResult { call_id, result } => Some((call_id.as_str(), result)),
            _ => None,
        });
    let observe = json!({"app":"Fixture","include_screenshot":false});
    let insert = json!({"app":"Fixture","text":"hello"});
    let lost = json!({"app":"Fixture","element_index":"8"});
    let (id, tool, args) = match last {
        None => ("catalog", "", json!({})),
        Some(("catalog", _)) => ("before", "get_app_state", observe),
        Some(("before", _)) => ("tab", "click", json!({"app":"Fixture","element_index":"7"})),
        Some(("tab", result)) => {
            assert_eq!(result["status"], "success");
            assert_eq!(result["result"]["next_required"], "get_app_state");
            if let Some(text) = feedback {
                assert!(
                    text.contains("type_text (stale-input)")
                        && text.contains("Earlier results remain valid")
                );
                ("after", "get_app_state", observe)
            } else {
                ("stale-input", "type_text", insert)
            }
        }
        Some(("after", _)) => ("input", "type_text", insert),
        Some(("input", result)) => {
            assert_eq!(result["status"], "success");
            assert!(!result.to_string().contains("[7] editor"));
            ("check", "get_app_state", observe)
        }
        Some(("check", _)) => ("lost", "click", lost),
        Some(("lost", result)) => {
            assert_eq!(result["status"], "outcome_unknown");
            ("inspect", "get_app_state", observe)
        }
        Some(("inspect", _)) if feedback.is_none() => ("repeat", "click", lost),
        Some(("inspect", _)) => {
            assert!(feedback.unwrap().contains("duplicate batch was withheld"));
            emit(ModelEvent::TextDelta("The last click is uncertain.".into()))?;
            return Ok(FinishReason::Stop);
        }
        other => panic!("unexpected fixture result: {other:?}"),
    };
    let mut arguments = json!({"server":"open-computer-use"});
    let name = if tool.is_empty() {
        "mcp_list_tools"
    } else {
        arguments["tool"] = json!(tool);
        arguments["arguments"] = args;
        "mcp_call"
    };
    emit(ModelEvent::ToolCallStarted {
        index: 0,
        id: id.into(),
        name: name.into(),
    })?;
    emit(ModelEvent::ToolArgumentsDelta {
        index: 0,
        delta: arguments.to_string(),
    })?;
    Ok(FinishReason::ToolCalls)
}

#[cfg(feature = "workspace")]
#[tokio::test]
async fn desktop_rejection_is_separate_from_the_click_across_approval_and_reopen() {
    let scratch = crate::test_scratch();
    let root = scratch.path();
    let path = root.join("desktop.sqlite");
    {
        let db = Database::open(&path).await.unwrap();
        let (team, script, _, service) = configured_team(
            db.clone(),
            SessionConfig {
                workspace: root.display().to_string(),
                allow_write: true,
                allow_shell: true,
                ..config()
            },
        )
        .await;
        let team = team.with_extensions(extensions::tests::desktop_fixture(root));
        let lease = service.session_changes.lock().await.upgrade().unwrap();
        let mut store = db.attach_service("fixture", "main", lease).await.unwrap();
        let agent = Agent {
            provider: script.as_ref(),
            model: backend::DEMO_MODEL,
            tools: &team,
            policy: &team,
            instructions: &[],
            limits: Default::default(),
        };
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut live = LiveBranch::default();
        let run = async {
            let report = agent
                .run(
                    &mut store,
                    &mut RunQueue::new().1,
                    Some("Exercise desktop corrections".into()),
                    &CancellationToken::new(),
                    move |event| {
                        execution::apply_live_event(&mut live, &event);
                        if let RunEvent::ToolBatchRejected { proposal, .. } = event {
                            assert!(live.preview.is_none());
                            let notice = live.activity.status.as_deref().unwrap();
                            assert!(notice.contains(&proposal.calls[0].call_id));
                            assert!(notice.contains("did not run"));
                        }
                        if let RunEvent::ApprovalRequested { id, .. } = event {
                            tx.send(id).unwrap();
                        }
                    },
                )
                .await;
            report.result.unwrap();
            assert_eq!(
                report
                    .evidence
                    .iter()
                    .map(|e| e.call_id.as_str())
                    .collect::<Vec<_>>(),
                [
                    "catalog", "before", "tab", "after", "input", "check", "lost", "inspect"
                ]
            );
        };
        let approve = async {
            while let Some(id) = rx.recv().await {
                assert_eq!(
                    db.resolve(id, Decision::Allow).await.unwrap(),
                    Decision::Allow
                );
            }
        };
        time::timeout(Duration::from_secs(12), async {
            tokio::join!(run, approve);
        })
        .await
        .unwrap();
        team.finish_run().await;
    }
    let reopened = Database::open(path).await.unwrap();
    let events = reopened.replay("fixture", 0).await.unwrap();
    let count = |kind: &str| events.iter().filter(|e| e.kind == kind).count();
    assert_eq!(count("approval_pending"), 8);
    assert_eq!(count("dispatch_claimed"), 8);
    assert_eq!(count("tool_recorded"), 8);
    let ids = |kind: &str, key: &str| {
        events
            .iter()
            .filter(|e| e.kind == kind)
            .map(|e| e.payload[key].as_i64().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        ids("tool_dispatch", "operation_id"),
        ids("tool_recorded", "id")
    );
    let rejected: Vec<_> = events
        .iter()
        .filter(|e| e.kind == "tool_proposal_rejected")
        .map(|e| &e.payload)
        .collect();
    assert_eq!(rejected.len(), 2);
    assert_eq!(rejected[0]["calls"][0]["operation"], "type_text");
    assert_eq!(rejected[0]["calls"][0]["call_id"], "stale-input");
    assert_eq!(rejected[0]["corrections"][0]["kind"], "stale_observation");
    assert_eq!(rejected[1]["corrections"][0]["kind"], "replay");
    assert_ne!(rejected[0]["prior_batch_id"], rejected[1]["prior_batch_id"]);
    let store = reopened.attach("fixture", "main").await.unwrap();
    let saved = serde_json::to_string(store.history()).unwrap();
    assert!(!saved.contains("stale-input") && !saved.contains("New tool proposal"));
}

#[cfg(feature = "workspace")]
#[tokio::test]
async fn plain_desktop_prompt_loads_the_skill_but_cannot_grant_itself_access() {
    use optimal_core::tools::ToolPolicy;
    let profile = crate::test_scratch();
    let db = Database::open(profile.path().join("chat.sqlite"))
        .await
        .unwrap();
    let (team, script, _) = script_team(db).await;
    let team = team.with_extensions(extensions::Extensions::discover(
        profile.path(),
        Path::new(""),
        None,
        false,
    ));
    assert!(team.approval_scope()["computer_use_sha256"].is_string());
    let agent = Agent {
        provider: script.as_ref(),
        model: backend::DEMO_MODEL,
        tools: &team,
        policy: &team,
        instructions: &[],
        limits: Default::default(),
    };
    let mut store = optimal_core::session::MemorySessionStore::default();
    let mut started = Vec::new();
    let report = agent
        .run(
            &mut store,
            &mut RunQueue::new().1,
            Some("Open Notepad and type hello".into()),
            &CancellationToken::new(),
            |event| {
                if let RunEvent::ToolStarted { call } = event {
                    started.push(call.name().to_owned());
                }
            },
        )
        .await;
    report.result.unwrap();
    assert_eq!(started, ["skill"]);
    assert!(!profile.path().join("mcp.json").exists());
}

#[cfg(feature = "workspace")]
#[tokio::test]
async fn only_interactive_full_control_automates_the_browser() {
    use optimal_core::{browser, tools::ToolPolicy};
    let scratch = crate::test_scratch();
    let db = Database::open(scratch.path().join("browser-auto.sqlite"))
        .await
        .unwrap();
    let nav = browser::definitions()[1]
        .validate(&ToolCall {
            id: "nav".into(),
            name: browser::ACT.into(),
            arguments: json!({"action":"navigate","url":"https://example.org/"}).to_string(),
        })
        .unwrap();
    let new_tab = browser::definitions()[1]
        .validate(&ToolCall {
            id: "tab".into(),
            name: browser::ACT.into(),
            arguments: json!({"action":"new_tab","url":"http://localhost:3000/"}).to_string(),
        })
        .unwrap();
    for (interactive, full, automatic) in [
        (true, true, true),
        (true, false, false),
        (false, true, false),
    ] {
        let config = SessionConfig {
            full_control: full,
            ..config()
        };
        let (team, _, _, mut service) = configured_team(db.clone(), config.clone()).await;
        service.interactive = interactive;
        let browser_automatic = service.interactive && config.full_control;
        let grant = Arc::new(optimal_workspace::browser::Browser::with_full_control(
            browser_automatic,
        ));
        let team = team.with_browser(grant);
        assert_eq!(team.approval_scope()["browser_automatic"], automatic);
        assert_eq!(team.requires_approval(&nav), !automatic);
        assert_eq!(team.requires_approval(&new_tab), !automatic);
        team.finish_run().await;
    }
}

#[cfg(feature = "workspace")]
#[tokio::test]
async fn only_interactive_full_control_automates_the_bundled_computer() {
    use optimal_core::tools::ToolPolicy;
    let profile = crate::test_scratch();
    let root = profile.path();
    let db = Database::open(root.join("chat.sqlite")).await.unwrap();
    for (interactive, full, automatic) in [
        (true, true, true),
        (true, false, false),
        (false, true, false),
    ] {
        let config = SessionConfig {
            full_control: full,
            ..config()
        };
        let (team, _, _, mut service) = configured_team(db.clone(), config.clone()).await;
        service.interactive = interactive;
        let (display, _monitor) = mpsc::channel(1);
        assert!(service.control_display.set(display).is_ok());
        let mut index = extensions::Extensions::discover(root, Path::new(""), None, false);
        service.attach_computer(&mut index, &config, &CancellationToken::new());
        let team = team.with_extensions(index);
        assert_eq!(team.approval_scope()["computer_use_automatic"], automatic);
        for (i, arguments) in [
            (1, json!({"server":"open-computer-use"})),
            (
                2,
                json!({"server":"open-computer-use","tool":"open_app","arguments":{"app":"Notepad"}}),
            ),
            (
                2,
                json!({"server":"open-computer-use","tool":"type_text","arguments":{"app":"Notepad","text":"hello"}}),
            ),
            (1, json!({"server":"other"})),
        ] {
            let definition = &extensions::definitions()[i];
            let call = definition
                .validate(&ToolCall {
                    id: "fixture".into(),
                    name: definition.name.clone(),
                    arguments: arguments.to_string(),
                })
                .unwrap();
            assert_eq!(
                team.requires_approval(&call),
                !automatic || !call.is_computer_use()
            );
        }
        team.finish_run().await;
    }
}

#[cfg(feature = "workspace")]
#[tokio::test]
async fn extensions_are_root_only_and_mcp_needs_approval_even_in_full_control() {
    use optimal_core::tools::ToolPolicy;
    let scratch = crate::test_scratch();
    let root = scratch.path();
    let db = Database::open(root.join("extensions.sqlite"))
        .await
        .unwrap();
    std::fs::write(
        root.join("mcp.json"),
        r#"{"mcp":{"local":{"type":"local","command":["unused"]}}}"#,
    )
    .unwrap();
    let config = SessionConfig {
        workspace: root.display().to_string(),
        allow_write: true,
        allow_shell: true,
        full_control: true,
        ..config()
    };
    let (_, tracker) = backend::tools_with_tracker(&config, db.path(), None, false, None)
        .await
        .unwrap();
    let (team, script, _, _) = configured_team(db, config).await;
    let list = extensions::definitions()[1]
        .validate(&ToolCall {
            id: "list".into(),
            name: "mcp_list_tools".into(),
            arguments: json!({"server":"local"}).to_string(),
        })
        .unwrap();
    assert_eq!(team.authorize(&list).await, Decision::Deny);
    assert_eq!(
        team.execute(&list, &CancellationToken::new()).await,
        ToolOutcome::Denied
    );
    let team = team.with_extensions(extensions::Extensions::discover(root, root, tracker, false));
    assert!(team.definitions().iter().any(|d| d.name == list.name()));
    assert!(team.requires_approval(&list));
    assert!(team.approval_scope()["mcp_config_sha256"].is_string());
    assert!(!team.approval_scope().to_string().contains("unused"));
    assert_eq!(team.authorize(&list).await, Decision::Allow);
    assert_eq!(
        control(
            &team,
            json!({"action":"message","agent":"worker","message":"browser isolation"})
        )
        .await["state"],
        "started"
    );
    assert_eq!(
        control(&team, json!({"action":"wait"})).await["event"]["state"],
        "completed"
    );
    let agent = Agent {
        provider: script.as_ref(),
        model: backend::DEMO_MODEL,
        tools: &team,
        policy: &team,
        instructions: &[],
        limits: Default::default(),
    };
    let mut rejected = 0;
    let mut dispatched = false;
    let mut store = optimal_core::session::MemorySessionStore::default();
    let report = agent
        .run(
            &mut store,
            &mut RunQueue::new().1,
            Some("exercise extension batch".into()),
            &CancellationToken::new(),
            |event| match event {
                RunEvent::ToolBatchRejected { .. } => rejected += 1,
                RunEvent::ApprovalRequested { .. } | RunEvent::ToolStarted { .. } => {
                    dispatched = true
                }
                _ => {}
            },
        )
        .await;
    report.result.unwrap();
    assert_eq!(rejected, 1);
    assert!(!dispatched);
    assert!(!root.join("never.txt").exists());
}

async fn script_team(
    db: Database,
) -> (
    super::super::subagents::Team,
    Arc<Script>,
    mpsc::UnboundedReceiver<String>,
) {
    let (team, script, rx, _) = configured_team(db, config()).await;
    (team, script, rx)
}

async fn configured_team(
    db: Database,
    config: SessionConfig,
) -> (
    super::super::subagents::Team,
    Arc<Script>,
    mpsc::UnboundedReceiver<String>,
    Service,
) {
    let service = Service::new(db.clone(), true).await.unwrap();
    service
        .live
        .lock()
        .unwrap()
        .branches
        .entry(key())
        .or_default();
    db.configure(&key().session, config.clone()).await.unwrap();
    let lease = db
        .share_execution(&mut *service.session_changes.lock().await)
        .await
        .unwrap();
    let tools = backend::tools(&config, db.path()).await.unwrap();
    let (started, rx) = mpsc::unbounded_channel();
    let caps = backend::provider(true, "", backend::DEMO_MODEL)
        .await
        .unwrap()
        .capabilities(backend::DEMO_MODEL)
        .unwrap()
        .clone();
    let script = Arc::new(Script {
        caps,
        started,
        release: Semaphore::new(0),
    });
    let team = super::super::subagents::Team::root(
        &service,
        &key(),
        &lease,
        &config,
        script.clone(),
        tools,
        &CancellationToken::new(),
    );
    (team, script, rx, service)
}

#[cfg(feature = "workspace")]
#[tokio::test]
async fn pending_reviews_do_not_block_sibling_reports_or_reuse_desktop_decisions() {
    let dir = crate::test_scratch();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let db = Database::open(dir.path().join("batch.sqlite"))
        .await
        .unwrap();
    let (team, _, _, service) = configured_team(
        db,
        SessionConfig {
            workspace: workspace.display().to_string(),
            allow_write: true,
            allow_shell: true,
            full_control: true,
            ..config()
        },
    )
    .await;
    let mut changes = service.changes.subscribe();
    let edit =
        json!({"action":"message","agent":"writer","message":"review edits","profile":"review"});
    assert_eq!(control(&team, edit).await["state"], "started");
    let approvals = time::timeout(Duration::from_secs(5), async {
        loop {
            changes.changed().await.unwrap();
            let (activity, _) = service.snapshot(&key());
            if let Some(child) = activity.subagents.first()
                && child.approvals.len() == 2
            {
                break child.approvals.clone();
            }
        }
    })
    .await
    .unwrap();
    let wait = json!({"action":"wait"});
    assert_eq!(
        control(&team, wait.clone()).await["event"]["approval_id"],
        approvals[0].id
    );
    let read =
        json!({"action":"message","agent":"reader","message":"inspect","profile":"read_only"});
    assert_eq!(control(&team, read).await["state"], "started");
    assert_eq!(
        control(&team, wait.clone()).await["event"]["agent"],
        "reader"
    );
    service
        .request(Request::Resolve {
            id: approvals[0].id,
            decision: Decision::Deny,
        })
        .await
        .unwrap();
    assert_eq!(
        control(&team, wait.clone()).await["event"]["approval_id"],
        approvals[1].id
    );
    assert_eq!(
        control(&team, json!({"action":"approve","agent":"writer"})).await["ok"],
        true
    );
    assert_eq!(control(&team, wait).await["event"]["state"], "completed");
    assert!(!workspace.join("first.txt").exists());
    assert_eq!(
        std::fs::read_to_string(workspace.join("second.txt")).unwrap(),
        "fixture"
    );
    team.finish_run().await;
}

#[tokio::test]
async fn parallel_children_queue_reports_stop_and_close_without_context_leaks() {
    let dir = crate::test_scratch();
    let path = dir.path().join("workers.sqlite");
    let db = Database::open(&path).await.unwrap();
    let (team, script, mut ready) = script_team(db.clone()).await;
    for agent in ["a", "b", "c", "d"] {
        assert_eq!(
            control(
                &team,
                json!({"action":"message","agent":agent,"message":"hold","report":"every_turn"})
            )
            .await["state"],
            "started"
        );
    }
    for _ in 0..4 {
        time::timeout(Duration::from_secs(5), ready.recv())
            .await
            .unwrap()
            .unwrap();
    }
    assert_eq!(
        control(
            &team,
            json!({"action":"message","agent":"e","message":"hold"})
        )
        .await["state"],
        "started"
    );
    time::timeout(Duration::from_secs(5), ready.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        control(&team, json!({"action":"close","agent":"e"})).await["closed"],
        1
    );
    for n in 1..=subagent::MAX_QUEUED {
        assert_eq!(
            control(
                &team,
                json!({"action":"message","agent":"b","message":"queued"})
            )
            .await["queued"],
            n
        );
    }
    assert_eq!(
        control(
            &team,
            json!({"action":"message","agent":"b","message":"extra"})
        )
        .await["error_code"],
        "queue_full"
    );
    assert_eq!(
        control(&team, json!({"action":"stop","agent":"b"})).await["dropped"],
        64
    );
    assert_eq!(
        control(&team, json!({"action":"wait","agent":"a"})).await["event"]["agent"],
        "b"
    );
    assert_eq!(
        control(&team, json!({"action":"close","agents":["b","c","d"]})).await["closed"],
        3
    );
    assert_eq!(
        control(
            &team,
            json!({"action":"message","agent":"a","message":"inspect"})
        )
        .await["queued"],
        1
    );
    script.release.add_permits(1);
    for expected in ["hold", "hold+inspect"] {
        let report = control(&team, json!({"action":"wait"})).await;
        assert_eq!(report["event"]["text"], expected, "{report}");
    }
    assert_eq!(
        control(&team, json!({"action":"wait"})).await["state"],
        "idle"
    );
    team.finish_run().await;
    drop(team);
    assert_eq!(db.navigation().await.unwrap().len(), 1);
    db.fork("fixture", "main", "fork").await.unwrap();
    assert!(
        db.children(SessionKey {
            session: "fixture".into(),
            branch: "fork".into()
        })
        .await
        .unwrap()
        .is_empty()
    );
    drop(db);
    let db = Database::open_existing(&path).await.unwrap();
    let (team, _, _) = script_team(db.clone()).await;
    assert_eq!(
        control(&team, json!({"action":"status","agent":"a"})).await["agents"][0]["last_report"]["text"],
        "hold+inspect"
    );
    control(
        &team,
        json!({"action":"message","agent":"a","message":"inspect"}),
    )
    .await;
    assert_eq!(
        control(&team, json!({"action":"wait"})).await["event"]["text"],
        "hold+inspect+inspect"
    );
    assert_eq!(
        control(&team, json!({"action":"close","agent":"a"})).await["closed"],
        1
    );
    control(
        &team,
        json!({"action":"message","agent":"a","message":"inspect"}),
    )
    .await;
    assert_eq!(
        control(&team, json!({"action":"wait"})).await["event"]["text"],
        "inspect"
    );
    team.finish_run().await;
    drop(team);
    db.delete_session("fixture").await.unwrap();
    assert!(db.navigation().await.unwrap().is_empty());
}

#[tokio::test]
async fn allows_sixteen_parallel_workers_and_rejects_seventeenth() {
    let dir = crate::test_scratch();
    let path = dir.path().join("sixteen-workers.sqlite");
    let db = Database::open(&path).await.unwrap();
    let (team, script, mut ready) = script_team(db).await;
    let names: Vec<String> = (1..=16).map(|n| format!("w{n}")).collect();
    for agent in &names {
        assert_eq!(
            control(
                &team,
                json!({"action":"message","agent":agent,"message":"hold"})
            )
            .await["state"],
            "started"
        );
    }
    for _ in 0..16 {
        time::timeout(Duration::from_secs(5), ready.recv())
            .await
            .unwrap()
            .unwrap();
    }
    assert_eq!(
        control(
            &team,
            json!({"action":"message","agent":"overflow","message":"hold"})
        )
        .await["error_code"],
        "busy"
    );
    script.release.add_permits(16);
    let batch = control(&team, json!({"action":"wait","wait_mode":"all"})).await;
    assert_eq!(batch["ok"], true);
    assert_eq!(batch["events"].as_array().unwrap().len(), 16);
    team.finish_run().await;
}

#[tokio::test]
async fn parent_stop_joins_nested_workers_and_cancels_suspended_streams() {
    let dir = crate::test_scratch();
    let db = Database::open(dir.path().join("nested.sqlite"))
        .await
        .unwrap();
    let (team, _, mut started) = script_team(db.clone()).await;
    let task = json!({"action":"message","agent":"owner","message":"delegate"});
    assert_eq!(control(&team, task).await["state"], "started");
    time::timeout(Duration::from_secs(5), started.recv())
        .await
        .unwrap()
        .unwrap();
    time::timeout(Duration::from_secs(5), team.finish_run())
        .await
        .unwrap();
    let events = db.replay("fixture", 0).await.unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| e.kind == "run_finished" && e.payload == "cancelled")
            .count(),
        2
    );
    assert!(db.pending().await.unwrap().is_empty());
}

#[cfg(feature = "workspace")]
#[tokio::test]
async fn plan_waits_for_subagent_and_blocks_delegated_writes_under_full_control() {
    let dir = crate::test_scratch();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let db = Database::open(dir.path().join("plan.sqlite"))
        .await
        .unwrap();
    db.configure(
        "fixture",
        SessionConfig {
            workspace: workspace.display().to_string(),
            allow_write: true,
            allow_shell: true,
            full_control: true,
            ..config()
        },
    )
    .await
    .unwrap();
    let service = Service::new(db.clone(), true).await.unwrap();
    service
        .start(
            key(),
            Start::Plan {
                text: "Delegate the demo file".into(),
            },
        )
        .await
        .unwrap();
    service.runs.close();
    time::timeout(Duration::from_secs(12), service.runs.wait())
        .await
        .unwrap();
    let activity = service.snapshot(&key()).0;
    assert_eq!(activity.state, Some(RunState::Completed));
    assert!(activity.planning && activity.subagents.is_empty());
    assert!(!workspace.join("optimal-demo.txt").exists());
    assert!(db.pending().await.unwrap().is_empty());
    let children = db.children(key()).await.unwrap();
    assert_eq!(children.len(), 1);
    assert_eq!(children[0].state, "completed");
    let events = db.replay("fixture", 0).await.unwrap();
    assert!(
        !events
            .iter()
            .any(|event| event.branch != "main" && event.kind == "dispatch_claimed")
    );
    let parent = db.attach("fixture", "main").await.unwrap();
    assert_eq!(
        parent
            .history()
            .iter()
            .filter(|msg| msg.metadata.subagent)
            .count(),
        1
    );
}

#[cfg(feature = "workspace")]
#[tokio::test]
async fn parent_review_cannot_expand_grants_or_repeat_a_decision() {
    for (full_control, approve) in [(false, false), (true, false), (true, true)] {
        let dir = crate::test_scratch();
        let workspace = dir.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        let db = Database::open(dir.path().join("reviews.sqlite"))
            .await
            .unwrap();
        let config = SessionConfig {
            workspace: workspace.display().to_string(),
            allow_write: true,
            allow_shell: full_control,
            full_control,
            ..config()
        };
        db.configure("fixture", config.clone()).await.unwrap();
        let service = Service::new(db.clone(), true).await.unwrap();
        let lease = db.share_execution(&mut Weak::new()).await.unwrap();
        let tools = backend::tools(&config, db.path()).await.unwrap();
        let provider = backend::provider(true, "", backend::DEMO_MODEL)
            .await
            .unwrap();
        let team = super::super::subagents::Team::root(
            &service,
            &key(),
            &lease,
            &config,
            provider.into(),
            tools,
            &CancellationToken::new(),
        );
        let task = json!({"action":"message","agent":"worker","message":"Write the demo file","profile":"review"});
        assert_eq!(control(&team, task.clone()).await["state"], "started");
        assert_eq!(control(&team, task).await["error_code"], "creation_only");
        let wait = json!({"action":"wait"});
        let pending = control(&team, wait.clone()).await;
        assert_eq!(pending["event"]["kind"], "approval");
        assert_eq!(pending["event"]["requires_user"], !full_control);
        let allow = json!({"action":"approve","agent":"worker"});
        if !full_control {
            assert_eq!(
                control(&team, allow.clone()).await["error_code"],
                "user_approval_required"
            );
            assert!(!workspace.join("optimal-demo.txt").exists());
            control(&team, json!({"action":"status","agent":"worker"})).await;
        }
        let decision = if approve {
            allow.clone()
        } else {
            json!({"action":"deny","agent":"worker","message":"skip"})
        };
        assert_eq!(control(&team, decision).await["ok"], true);
        assert_eq!(
            control(&team, allow).await["error_code"],
            "no_pending_approval"
        );
        assert_eq!(control(&team, wait).await["event"]["state"], "completed");
        assert_eq!(workspace.join("optimal-demo.txt").exists(), approve);
        team.finish_run().await;
    }
}

#[tokio::test]
async fn report_never_still_delivers_explicit_child_message_once() {
    let dir = crate::test_scratch();
    let db = Database::open(dir.path().join("messages.sqlite"))
        .await
        .unwrap();
    let (team, _, _) = script_team(db).await;
    assert_eq!(
        control(
            &team,
            json!({"action":"message","agent":"helper","message":"tell parent","report":"never"})
        )
        .await["state"],
        "started"
    );
    let result = control(&team, json!({"action":"wait"})).await;
    assert_eq!(
        result["event"],
        json!({"agent":"helper","kind":"message","message":"news"})
    );
    assert_eq!(
        control(&team, json!({"action":"wait"})).await["state"],
        "idle"
    );
    team.finish_run().await;
}

#[cfg(feature = "workspace")]
async fn next_window_frame(reader: &mut tokio::io::DuplexStream, view: &mut Transcript) {
    match wire::version(wire::read(reader).await.unwrap()).unwrap() {
        Frame::WindowStart {
            through,
            page,
            state,
        } => {
            view.apply_window_state(through, *state).unwrap();
            view.items
                .extend(page.items.into_iter().map(wire::TranscriptItem::from));
        }
        Frame::WindowCommit { item } => {
            let item = item.into();
            assert!(view.observe_window_commit(&item).unwrap());
            view.items.push(item);
        }
        frame => view.apply(frame).unwrap(),
    }
}

#[cfg(feature = "workspace")]
#[tokio::test]
async fn delegated_write_reconnects_for_exact_user_approval_and_reports_once() {
    for decision in [Some(Decision::Allow), Some(Decision::Deny), None] {
        let dir = crate::test_scratch();
        let workspace = dir.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        let db = Database::open(dir.path().join("desktop.sqlite"))
            .await
            .unwrap();
        db.configure(
            "fixture",
            SessionConfig {
                workspace: workspace.display().to_string(),
                allow_write: true,
                ..config()
            },
        )
        .await
        .unwrap();
        let service = Service::new(db.clone(), true).await.unwrap();
        let mut changes = service.changes.subscribe();
        service
            .start(
                key(),
                Start::Prompt {
                    text: "Delegate the demo file".into(),
                },
            )
            .await
            .unwrap();
        let (id, approval) = time::timeout(Duration::from_secs(8), async {
            loop {
                changes.changed().await.unwrap();
                let (activity, _) = service.snapshot(&key());
                if let Some(child) = activity.subagents.first()
                    && let Some(approval) = child.approvals.first()
                {
                    assert_eq!(child.name, "writer");
                    break (child.id, approval.clone());
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(approval.operation.name(), "write_file");
        assert_eq!(approval.operation.arguments()["path"], "optimal-demo.txt");
        assert!(!workspace.join("optimal-demo.txt").exists());
        let (mut reader, mut writer) = tokio::io::duplex(65536);
        let feed = service.clone();
        let task = tokio::spawn(async move {
            feed.feed(
                &mut writer,
                key(),
                -1,
                Some((None, wire::DEFAULT_HISTORY_LIMIT)),
            )
            .await
        });
        let mut view = Transcript::default();
        let child_key = time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(child) = view
                    .activity
                    .subagents
                    .iter()
                    .find(|c| c.approvals.contains(&approval))
                {
                    assert!(child.started_at_ms.is_some());
                    break child.key.clone().expect("live subagent key");
                }
                next_window_frame(&mut reader, &mut view).await;
            }
        })
        .await
        .unwrap();
        let (mut child_reader, mut child_writer) = tokio::io::duplex(65536);
        let child_feed = service.clone();
        let child_feed_key = child_key.clone();
        let child_task = tokio::spawn(async move {
            child_feed
                .feed(
                    &mut child_writer,
                    child_feed_key,
                    -1,
                    Some((None, wire::DEFAULT_HISTORY_LIMIT)),
                )
                .await
        });
        let mut child_view = Transcript::default();
        time::timeout(Duration::from_secs(5), async {
            while !child_view.activity.active || child_view.items.is_empty() {
                next_window_frame(&mut child_reader, &mut child_view).await;
            }
        })
        .await
        .unwrap();
        assert!(
            child_view
                .items
                .iter()
                .any(|item| item.message.role == Role::User)
        );
        #[cfg(feature = "desktop")]
        {
            let status =
                serde_json::to_value(service.wait_run(&key(), Duration::ZERO).await.unwrap())
                    .unwrap();
            assert_eq!(status["pending"][0]["id"], approval.id);
            assert_eq!(status["pending"][0]["branch"], "main");
        }
        let request = match decision {
            Some(decision) => Request::Resolve {
                id: approval.id,
                decision,
            },
            None => Request::StopSubagent { key: key(), id },
        };
        service.request(request).await.unwrap();
        time::timeout(Duration::from_secs(12), async {
            while !committed(&view) || view.activity.active {
                next_window_frame(&mut reader, &mut view).await;
            }
        })
        .await
        .unwrap();
        assert!(view.activity.subagents.is_empty());
        let journal = db.replay("fixture", 0).await.unwrap();
        let receipts = journal
            .iter()
            .filter(|e| e.branch != "main" && e.kind == "message")
            .filter_map(|e| e.payload["content"][0].get("result"))
            .map(|r| (&r["status"], &r["code"], &r["message"]))
            .collect::<Vec<_>>();
        assert_eq!(
            workspace.join("optimal-demo.txt").exists(),
            decision == Some(Decision::Allow),
            "Child tool outcomes {receipts:?}"
        );
        assert_eq!(
            journal
                .iter()
                .filter(|e| e.branch != "main" && e.kind == "dispatch_claimed")
                .count(),
            usize::from(decision == Some(Decision::Allow))
        );
        assert!(
            service
                .request(Request::StopSubagent { key: key(), id })
                .await
                .is_err()
        );
        assert!(db.pending().await.unwrap().is_empty());
        let reports=view.items.iter().filter(|item|item.message.metadata.subagent && matches!(&item.message.content[0],Content::Text{text} if text.contains("\"kind\":\"report\""))).count();
        assert_eq!(reports, 1);
        assert_eq!(
            view.items
                .iter()
                .filter(|i| i.message.is_user_prompt())
                .count(),
            1
        );
        let (_, _, state) = db
            .history_snapshot(key(), None, wire::DEFAULT_HISTORY_LIMIT)
            .await
            .unwrap()
            .unwrap();
        let saved_child = state
            .subagents
            .iter()
            .find(|c| c.name == "writer")
            .expect("persisted subagent summary");
        assert_eq!(saved_child.key, child_key);
        assert!(saved_child.duration_ms.is_some());
        let Frame::Sessions { entries } = service.request(Request::List).await.unwrap() else {
            panic!("expected session list");
        };
        assert!(entries.iter().all(|entry| entry.key != child_key));
        use tokio::io::AsyncWriteExt;
        child_reader.write_u8(0).await.unwrap();
        time::timeout(Duration::from_secs(5), child_task)
            .await
            .expect("the child desktop feed stops")
            .unwrap()
            .unwrap();
        drop(child_reader);
        reader.write_u8(0).await.unwrap();
        time::timeout(Duration::from_secs(5), task)
            .await
            .expect("the desktop feed stops")
            .unwrap()
            .unwrap();
        drop(reader);
    }
}
