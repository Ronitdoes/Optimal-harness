use super::*;
use optimal_core::model::ToolCall;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn call(args: Value) -> ValidatedCall {
    let action = args.get("action").is_some();
    let definition = &browser::for_model(true)[usize::from(action)];
    definition
        .validate(&ToolCall {
            id: "test".into(),
            name: definition.name.clone(),
            arguments: args.to_string(),
        })
        .unwrap()
}

static BROWSER_SLOT_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test]
async fn browser_capacity_is_released_when_the_worker_exits() {
    let _slot_guard = BROWSER_SLOT_TEST_LOCK.lock().await;
    let owners = [(); 4].map(|_| Browser::default());
    for owner in &owners {
        *owner.worker.lock().unwrap() = Some(owner.spawn_worker().unwrap());
    }
    let next = Browser::default();
    assert!(matches!(next.spawn_worker(), Err(Failure::BrowserLimit)));
    owners[0].finish().await;
    *next.worker.lock().unwrap() = Some(next.spawn_worker().unwrap());
    next.finish().await;
    for owner in &owners[1..] {
        owner.finish().await;
    }
}

fn stub_worker(owner: &Arc<Browser>, tabs: Vec<TabInfo>, active: u64) -> Worker {
    let permit = registry::acquire_slot(Some(owner), true).unwrap();
    let (input, events) = mpsc::sync_channel(CHANNEL_CAPACITY);
    let worker_stop = owner.stop.child_token();
    let stop_for_thread = worker_stop.clone();
    let suspending = Arc::new(AtomicBool::new(false));
    let suspending_for_thread = suspending.clone();
    let display = owner.display.clone();
    let retained = tabs.iter().map(|tab| (tab.id, tab.url.clone())).collect();
    display.0.send_replace(PanelState {
        standalone: true,
        manual: true,
        active,
        tabs,
        retained: Arc::new(retained),
        ..Default::default()
    });
    let thread = thread::Builder::new()
        .name("optimal-browser-stub".into())
        .spawn(move || {
            let _permit = permit;
            while !stop_for_thread.is_cancelled() {
                match events.recv_timeout(Duration::from_millis(20)) {
                    Ok(Event::Suspend | Event::Closed)
                    | Err(mpsc::RecvTimeoutError::Disconnected) => {
                        break;
                    }
                    _ => {}
                }
            }
            if !suspending_for_thread.load(Ordering::Acquire) {
                display.close();
            }
        })
        .unwrap();
    Worker {
        input,
        thread,
        stop: worker_stop,
        suspending,
    }
}

#[tokio::test]
async fn lru_idle_browser_is_suspended_and_active_runs_are_never_interrupted() {
    let _slot_guard = BROWSER_SLOT_TEST_LOCK.lock().await;
    let a = Browser::conversation(None);
    let b = Browser::conversation(None);
    let c = Browser::conversation(None);
    let d = Browser::conversation(None);
    let e = Browser::conversation(None);
    let f = Browser::conversation(None);
    let g = Browser::default();

    let tabs_c = vec![
        TabInfo {
            id: 2,
            title: "First".into(),
            url: "https://example.com/one".into(),
        },
        TabInfo {
            id: 5,
            title: "Second".into(),
            url: "https://example.com/two".into(),
        },
        TabInfo {
            id: 7,
            title: "Blank".into(),
            url: String::new(),
        },
    ];
    for (owner, tabs, active) in [
        (
            &a,
            vec![TabInfo {
                id: 1,
                title: "A".into(),
                url: "https://a.example/".into(),
            }],
            1,
        ),
        (
            &b,
            vec![TabInfo {
                id: 1,
                title: "B".into(),
                url: "https://b.example/".into(),
            }],
            1,
        ),
        (&c, tabs_c.clone(), 5),
        (
            &d,
            vec![TabInfo {
                id: 1,
                title: "D".into(),
                url: "https://d.example/".into(),
            }],
            1,
        ),
    ] {
        *owner.worker.lock().unwrap() = Some(stub_worker(owner, tabs, active));
    }

    a.touch();
    let active_b = b.conversation_run(false);

    let worker_e = stub_worker(
        &e,
        vec![TabInfo {
            id: 1,
            title: "E".into(),
            url: "https://e.example/".into(),
        }],
        1,
    );
    *e.worker.lock().unwrap() = Some(worker_e);

    assert!(c.is_suspended());
    assert!(!a.is_suspended());
    assert!(!b.is_suspended());
    assert!(!d.is_suspended());
    assert!(!e.is_suspended());
    let state_c = c.panel().state.borrow().clone();
    assert!(!state_c.closed);
    assert!(state_c.independent());
    assert_eq!(state_c.active, 5);
    assert_eq!(state_c.tabs.len(), 3);
    assert_eq!(state_c.tabs[0].id, 2);
    assert_eq!(state_c.tabs[1].id, 5);
    assert_eq!(state_c.tabs[2].url, "");
    assert!(c.select_tab(&state_c).is_none());
    let saved_c = c.meta.lock().unwrap().saved.clone().unwrap();
    assert_eq!(saved_c.active_tab, 5);
    assert_eq!(saved_c.tabs.len(), 3);
    assert_eq!(saved_c.tabs[0].url, "https://example.com/one");
    assert_eq!(saved_c.tabs[1].url, "https://example.com/two");
    assert_eq!(saved_c.tabs[2].url, "");

    let worker_f = stub_worker(
        &f,
        vec![TabInfo {
            id: 1,
            title: "F".into(),
            url: "https://f.example/".into(),
        }],
        1,
    );
    *f.worker.lock().unwrap() = Some(worker_f);
    assert!(d.is_suspended());
    assert!(!b.is_suspended());
    assert!(!a.is_suspended());

    let active_a = a.conversation_run(false);
    let active_e = e.conversation_run(false);
    let active_f = f.conversation_run(false);

    assert!(matches!(g.spawn_worker(), Err(Failure::BrowserLimit)));
    assert!(matches!(c.restore_blocking(), Err(Failure::BrowserLimit)));
    let after_fail = c.panel().state.borrow().clone();
    assert!(after_fail.suspended);
    assert!(!after_fail.restoring);
    assert_eq!(after_fail.tabs.len(), 3);
    assert!(
        after_fail
            .notice
            .as_deref()
            .unwrap_or_default()
            .contains("four runs")
    );
    assert!(!a.is_suspended());
    assert!(!b.is_suspended());
    assert!(!e.is_suspended());
    assert!(!f.is_suspended());

    active_b.finish().await;
    active_a.finish().await;
    active_e.finish().await;
    active_f.finish().await;
    for owner in [&a, &b, &c, &d, &e, &f, &g] {
        owner.finish().await;
    }
}

#[tokio::test]
async fn navigation_grants_are_scoped_and_cancelled_before_launch() {
    let driver = Browser::default();
    let open = call(json!({"action":"navigate","url":"http://localhost:8090/"}));
    assert!(driver.requires_approval(&open));
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(matches!(
        driver.execute(&open, &cancel).await,
        ToolOutcome::Interrupted { .. }
    ));
    assert!(driver.worker.lock().unwrap().is_none());
    driver
        .origins
        .lock()
        .unwrap()
        .insert("http://localhost:8090".into());
    assert!(!driver.requires_approval(&open));
    assert!(driver.requires_approval(&call(
        json!({"action":"navigate","url":"http://localhost:8091/"})
    )));
    assert!(Browser::default().requires_approval(&open));
    driver.finish().await;
    assert!(matches!(
        driver.execute(&open, &CancellationToken::new()).await,
        ToolOutcome::Interrupted { .. }
    ));
}

#[tokio::test]
async fn full_control_skips_origin_approvals_while_blocking_non_http() {
    let default_driver = Browser::default();
    assert!(!default_driver.is_automatic());
    let first = call(json!({"action":"navigate","url":"http://localhost:8090/"}));
    let second = call(json!({"action":"new_tab","url":"https://example.org/"}));
    assert!(default_driver.requires_approval(&first));
    assert!(default_driver.requires_approval(&second));

    let full = Browser::with_full_control(true);
    assert!(full.is_automatic());
    assert!(!full.requires_approval(&first));
    assert!(!full.requires_approval(&second));
    assert!(browser::origin("file:///etc/passwd").is_none());
    assert!(browser::origin("javascript:alert(1)").is_none());
    assert!(browser::origin("chrome://settings").is_none());
    assert!(browser::origin("https://user:pass@example.org/").is_none());
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(matches!(
        full.execute(&first, &cancel).await,
        ToolOutcome::Interrupted { .. }
    ));
    assert!(full.worker.lock().unwrap().is_none());
}

async fn success(driver: &Browser, args: Value) -> Value {
    let result = driver
        .execute(&call(args.clone()), &CancellationToken::new())
        .await;
    match result {
        ToolOutcome::Success { result } => result,
        _ => panic!(
            "browser step {} failed: {result:?}",
            args["action"].as_str().unwrap_or("observe")
        ),
    }
}

#[tokio::test]
async fn manual_control_waits_for_return_or_cancellation_without_dispatch() {
    let driver = Browser::default();
    let navigate = call(json!({"action":"new_tab","url":"http://localhost:3000"}));
    for cancel_first in [false, true] {
        let cancel = CancellationToken::new();
        driver.display.0.send_modify(|state| state.manual = true);
        let action = driver.execute(&navigate, &cancel);
        tokio::pin!(action);
        tokio::select! {
            biased;
            _=&mut action=>panic!("agent acted during manual control"),
            _=std::future::ready(())=>{}
        }
        if cancel_first {
            cancel.cancel();
        } else {
            driver.display.0.send_modify(|state| state.manual = false);
        }
        let result = tokio::time::timeout(Duration::from_secs(1), action)
            .await
            .unwrap();
        if cancel_first {
            assert!(matches!(result, ToolOutcome::Interrupted { .. }));
        } else {
            assert!(matches!(
                result,
                ToolOutcome::Failed {
                    code: Some(Code::PreviewStale),
                    ..
                }
            ));
        }
        assert!(driver.worker.lock().unwrap().is_none());
    }
    driver.finish().await;
    assert!(!driver.is_manual());
}

#[tokio::test]
#[ignore = "requires an installed Chromium-family browser"]
async fn managed_browser_loopback() {
    use tokio::net::TcpListener;
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let other = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", server.local_addr().unwrap());
    let blocked = format!("http://{}/", other.local_addr().unwrap());
    let destination = blocked.clone();
    let fixture = tokio::spawn(async move {
        while let Ok((mut stream, _)) = server.accept().await {
            let destination = destination.clone();
            tokio::spawn(async move {
                let mut request = [0; 2048];
                let _ = stream.read(&mut request).await;
                let response = if request.starts_with(b"GET /redirect ") {
                    format!(
                        "HTTP/1.1 302 Found\r\nLocation: {destination}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
                    )
                } else if request.starts_with(b"GET /challenge ") {
                    let body = r#"<!doctype html><title>Verify</title>
                        <p>Our systems have detected unusual traffic from your computer network.</p>
                        <button>Verify</button>"#;
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                } else {
                    let body = r#"<!doctype html><title>Optimal fixture</title>
                        <h1>Local site</h1><input aria-label="Search">
                        <button onclick="document.querySelector('h1').innerText='Done'">Go</button>
                        <input type="password" value="never-return"><div id="host"></div>
                        <script>host.attachShadow({mode:"open"}).innerHTML="<button>Shadow</button>"</script>
                        <iframe srcdoc="<button>Child</button>"></iframe>"#;
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                };
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    });
    let driver = Browser::default();
    let first = success(&driver, json!({"action":"navigate","url":url})).await;
    assert_eq!(first["title"], "Optimal fixture");
    assert!(!first.to_string().contains("never-return"));
    assert!(first.to_string().contains("Shadow"));
    assert!(first.to_string().contains("Child"));
    let typed = success(
        &driver,
        json!({"action":"type","observation_id":first["observation_id"],"ref":1,"text":"hello"}),
    )
    .await;
    assert_eq!(typed["elements"][0]["value"], "hello");
    let stale = call(json!({"action":"click","observation_id":first["observation_id"],"ref":2}));
    assert!(matches!(
        driver.execute(&stale, &CancellationToken::new()).await,
        ToolOutcome::Failed {
            code: Some(Code::PreviewStale),
            ..
        }
    ));
    let page = success(&driver, json!({"screenshot":true})).await;
    assert!(
        driver
            .image("test")
            .is_some_and(|image| image.starts_with("data:image/jpeg;base64,/9j/"))
    );
    assert!(driver.image("other").is_none());
    let clicked = success(
        &driver,
        json!({"action":"click","observation_id":page["observation_id"],"ref":2}),
    )
    .await;
    assert!(driver.image("test").is_none());
    assert!(clicked["text"].as_str().unwrap().contains("Done"));
    assert!(
        driver
            .panel()
            .state
            .borrow()
            .cursor
            .as_ref()
            .is_some_and(|cursor| {
                cursor.click_seq >= 1 && cursor.action == CursorAction::Click
            })
    );
    let scrolled = success(
        &driver,
        json!({"action":"scroll","observation_id":clicked["observation_id"],"direction":"down"}),
    )
    .await;
    assert!(
        driver
            .panel()
            .state
            .borrow()
            .cursor
            .as_ref()
            .is_some_and(|cursor| {
                cursor.scroll_seq >= 1 && cursor.action == CursorAction::Scroll
            })
    );
    let clicked = scrolled;
    let password = call(
        json!({"action":"type","observation_id":clicked["observation_id"],"ref":3,"text":"test"}),
    );
    assert!(matches!(
        driver.execute(&password, &CancellationToken::new()).await,
        ToolOutcome::Failed { .. }
    ));
    let page = success(&driver, json!({})).await;
    let waited = success(
        &driver,
        json!({"action":"wait_for","observation_id":page["observation_id"],"text":"Done"}),
    )
    .await;
    assert_eq!(waited["elements"][0]["value"], "hello");
    let mut panel = driver.panel();
    let second = success(
        &driver,
        json!({"action":"new_tab","url":format!("{url}second")}),
    )
    .await;
    assert_eq!(second["active_tab"], 2);
    assert_eq!(second["tabs"].as_array().unwrap().len(), 2);
    assert_eq!(second["elements"][0]["value"], "");
    let first_again = success(
        &driver,
        json!({"action":"switch_tab","tab_id":1,"observation_id":second["observation_id"]}),
    )
    .await;
    assert_eq!(first_again["elements"][0]["value"], "hello");
    let frame = panel_wait(&mut panel, |s| s.active == 1 && s.frame.is_some()).await;
    assert!(frame.frame.as_ref().unwrap().starts_with("iVBOR"));
    assert!(panel.send(&frame, Control::Visible(false)));
    panel_wait(&mut panel, |s| s.frame.is_none()).await;
    assert!(panel.send(&frame, Control::Visible(true)));
    panel_wait(&mut panel, |s| s.frame.is_some()).await;
    assert!(panel.send(&frame, Control::TakeOver));
    let manual = panel_wait(&mut panel, |s| s.manual).await;
    assert!(driver.is_manual());
    assert!(panel.send(&manual, Control::Switch(2)));
    let switched = panel_wait(&mut panel, |s| s.active == 2 && s.frame.is_some()).await;
    assert!(panel.send(
        &switched,
        Control::Navigate {
            url: blocked.clone(),
            new_tab: false
        }
    ));
    panel_wait(&mut panel, |s| s.notice.is_some()).await;
    for pressed in [true, false] {
        assert!(panel.send(
            &switched,
            Control::Pointer {
                x: 32.,
                y: 90.,
                pressed: Some(pressed),
                held: pressed,
                count: 1
            }
        ));
    }
    assert!(panel.send(
        &switched,
        Control::Key {
            key: "q".into(),
            text: "q".into(),
            modifiers: 0
        }
    ));
    assert!(panel.send(&switched, Control::Paste("werty".into())));
    assert!(panel.send(&manual, Control::Paste("stale".into())));
    assert!(panel.send(&switched, Control::Resume));
    panel_wait(&mut panel, |s| !s.manual).await;
    let stale = call(json!({"action":"navigate","url":url}));
    assert!(matches!(
        driver.execute(&stale, &CancellationToken::new()).await,
        ToolOutcome::Failed {
            code: Some(Code::PreviewStale),
            ..
        }
    ));
    let observed = success(&driver, json!({})).await;
    assert_eq!(observed["elements"][0]["value"], "qwerty");
    let closed = success(
        &driver,
        json!({"action":"close_tab","tab_id":2,"observation_id":observed["observation_id"]}),
    )
    .await;
    assert_eq!(closed["active_tab"], 1);
    assert_eq!(closed["elements"][0]["value"], "hello");
    assert_eq!(closed["tabs"].as_array().unwrap().len(), 1);
    let last =
        call(json!({"action":"close_tab","tab_id":1,"observation_id":closed["observation_id"]}));
    assert!(matches!(
        driver.execute(&last, &CancellationToken::new()).await,
        ToolOutcome::Failed {
            code: Some(Code::LimitExceeded),
            ..
        }
    ));
    for count in 2..=10 {
        let page = success(&driver, json!({"action":"new_tab","url":url})).await;
        assert_eq!(page["tabs"].as_array().unwrap().len(), count);
        assert_eq!(page["active_tab"], count + 1);
    }
    let redirect = call(json!({"action":"navigate","url":format!("{url}redirect")}));
    let result = driver.execute(&redirect, &CancellationToken::new()).await;
    assert!(
        matches!(result,ToolOutcome::Applied{ref result} if result["blocked_origin"]==blocked.trim_end_matches('/')),
        "{result:?}"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(150), other.accept())
            .await
            .is_err()
    );
    let challenge_url = format!("{url}challenge");
    let challenge_call = call(json!({"action":"navigate","url":challenge_url}));
    let challenge_cancel = CancellationToken::new();
    let (_, challenge_outcome) = tokio::join!(
        async {
            let gated = panel_wait(&mut panel, |s| {
                s.manual && s.verification_required.as_deref() == Some("Google reCAPTCHA")
            })
            .await;
            assert!(driver.is_manual());
            assert!(panel.send(&gated, Control::Resume));
            panel_wait(&mut panel, |s| {
                !s.manual && s.verification_required.is_none()
            })
            .await;
        },
        driver.execute(&challenge_call, &challenge_cancel),
    );
    let ToolOutcome::Success {
        result: challenge_result,
    } = challenge_outcome
    else {
        panic!("expected paused challenge observation, got {challenge_outcome:?}");
    };
    assert_eq!(
        challenge_result["verification_required"],
        "Google reCAPTCHA"
    );
    assert_eq!(challenge_result["elements"].as_array().unwrap().len(), 0);
    let current = panel.state.borrow().clone();
    assert!(panel.send(&current, Control::TakeOver));
    panel_wait(&mut panel, |s| s.manual).await;
    tokio::time::timeout(Duration::from_secs(5), driver.finish())
        .await
        .unwrap();
    assert!(panel.state.borrow().closed);
    assert!(!panel.send(&current, Control::Resume));
    conversation_handoff(&url, None).await;
    manual_tab_handoff(&url, &blocked).await;
    fixture.abort();
}

#[tokio::test]
#[ignore = "requires an isolated OPTIMAL_TEST_CEF_DIR with a browser-engine installation"]
async fn cef_conversation_loopback() {
    let dir = std::path::PathBuf::from(std::env::var_os("OPTIMAL_TEST_CEF_DIR").unwrap());
    assert!(sidecar_protocol::locate_sidecar(&dir).is_some());
    assert!(sidecar_protocol::sidecar_enabled());
    let profile = tempfile::tempdir_in(&dir).unwrap();
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", server.local_addr().unwrap());
    let fixture = tokio::spawn(async move {
        while let Ok((mut stream, _)) = server.accept().await {
            tokio::spawn(async move {
                let _ = stream.read(&mut [0; 2048]).await;
                let body = r#"<!doctype html><title>Fixture</title><input aria-label="Search" oninput="document.title='Saved';history.replaceState(null,'','#edited')">"#;
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    });
    conversation_handoff(&url, Some(profile.path().to_path_buf())).await;
    fixture.abort();
}

async fn conversation_handoff(url: &str, profile: Option<std::path::PathBuf>) {
    let engine = if profile.is_some() { "CEF" } else { "CDP" };
    let other = Browser::conversation(profile.clone());
    let extra = [(); 2].map(|_| Browser::conversation(profile.clone()));
    let overflow = Browser::conversation(profile.clone());
    let owner = Browser::conversation(profile);
    let mut panel = owner.panel();
    let first = owner.conversation_run(false);
    assert!(owner.worker.lock().unwrap().is_none());
    success(&first, json!({"action":"navigate","url":url})).await;
    assert_eq!(panel.state.borrow().engine, Some(engine));
    let page = success(&first, json!({"action":"new_tab","url":url})).await;
    assert!(page["observation_id"].is_string(), "{page}");
    let typed = success(
        &first,
        json!({"action":"type","ref":1,"text":"saved","observation_id":page["observation_id"]}),
    )
    .await;
    assert_eq!(typed["elements"][0]["value"], "saved", "{typed}");
    first.finish().await;
    let idle = panel_wait(&mut panel, |s| s.independent() && s.manual).await;
    assert_eq!(idle.tabs.len(), 2);
    let separate = other.conversation_run(true);
    assert_eq!(success(&separate, json!({})).await["tabs"], json!([]));
    let opened = success(&separate, json!({"action":"navigate","url":url})).await;
    assert_eq!(other.panel().state.borrow().engine, Some(engine));
    assert!(other.panel().state.borrow().temporary_profile);
    assert_eq!(opened["tabs"].as_array().unwrap().len(), 1);
    assert_ne!(opened["elements"][0]["value"], "saved");
    success(&separate, json!({"action":"new_tab","url":url})).await;
    for chat in &extra {
        let run = chat.conversation_run(true);
        success(&run, json!({"action":"navigate","url":url})).await;
        run.finish().await;
    }
    assert_eq!(
        success(&separate, json!({})).await["tabs"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    if engine == "CEF" {
        assert_eq!(typed["url"], format!("{url}#edited"));
        assert_eq!(idle.tabs[1].url, format!("{url}#edited"));
        assert_eq!(idle.tabs[1].title, "Saved");
    }
    let unused = owner.conversation_run(true);
    assert!(!unused.is_manual());
    unused.finish().await;
    assert!(panel.state.borrow().independent());
    let next = owner.conversation_run(false);
    assert!(next.requires_approval(&call(json!({}))));
    let fresh = success(&next, json!({})).await;
    assert_eq!(fresh["elements"][0]["value"], "saved");
    assert_ne!(typed["observation_id"], fresh["observation_id"]);
    assert_eq!(fresh["tabs"].as_array().unwrap().len(), 2);
    assert!(!next.requires_approval(&call(json!({}))));
    let switched = success(
        &next,
        json!({"action":"switch_tab","observation_id":fresh["observation_id"],"tab_id":1}),
    )
    .await;
    assert_eq!(switched["active_tab"], 1);
    assert!(matches!(
        first
            .execute(&call(json!({})), &CancellationToken::new())
            .await,
        ToolOutcome::Denied | ToolOutcome::Interrupted { .. }
    ));
    let state = panel.state.borrow().clone();
    assert!(panel.send(&state, Control::TakeOver));
    panel_wait(&mut panel, |state| state.shared() && state.manual).await;
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert!(matches!(
        next.execute(&call(json!({})), &cancelled).await,
        ToolOutcome::Interrupted { .. }
    ));
    next.finish().await;
    let idle = panel_wait(&mut panel, |state| state.independent() && state.manual).await;
    assert_eq!(idle.active, 1);
    extra[0].touch();
    extra[1].touch();
    let overflow_run = overflow.conversation_run(true);
    success(&overflow_run, json!({"action":"navigate","url":url})).await;
    assert!(owner.is_suspended());
    assert_eq!(
        success(&separate, json!({})).await["tabs"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    overflow_run.finish().await;
    assert!(owner.restore().await);
    let restored = panel_wait(&mut panel, |state| !state.suspended && !state.restoring).await;
    assert_eq!(restored.tabs.len(), 2);
    assert_eq!(restored.active, 1);
    let resumed = owner.conversation_run(false);
    let resumed_obs = success(&resumed, json!({})).await;
    assert_eq!(resumed_obs["tabs"].as_array().unwrap().len(), 2);
    assert_eq!(resumed_obs["active_tab"], 1);
    resumed.finish().await;
    let idle = panel_wait(&mut panel, |state| state.independent() && state.manual).await;
    for chat in extra {
        chat.finish().await;
    }
    overflow.finish().await;
    separate.finish().await;
    other.finish().await;
    let stale = owner.conversation_run(true);
    assert!(panel.send(
        &idle,
        Control::Navigate {
            url: format!("{url}private"),
            new_tab: true
        }
    ));
    panel_wait(&mut panel, |state| state.active == 3).await;
    for grant in [stale, owner.conversation_run(true)] {
        assert!(matches!(
            grant
                .execute(&call(json!({})), &CancellationToken::new())
                .await,
            ToolOutcome::Failed {
                code: Some(Code::PermissionDenied),
                ..
            }
        ));
    }
    assert!(panel.state.borrow().independent());
    owner.finish().await;
    assert!(panel.state.borrow().closed);
}

async fn manual_tab_handoff(url: &str, other: &str) {
    let owner = Browser::open_manual();
    let mut panel = owner.panel();
    let initial = panel_wait(&mut panel, |s| s.independent() && s.active == 1).await;
    assert!(owner.select_tab(&initial).is_none());
    let private = format!("{url}private-tab");
    assert!(panel.send(
        &initial,
        Control::Navigate {
            url: private.clone(),
            new_tab: false
        }
    ));
    let first = panel_wait(&mut panel, |s| {
        s.tabs.first().is_some_and(|t| t.url == private)
    })
    .await;
    let stale = owner.select_tab(&first).unwrap();
    assert!(panel.send(
        &first,
        Control::Navigate {
            url: url.into(),
            new_tab: true
        }
    ));
    let second = panel_wait(&mut panel, |s| {
        s.active == 2 && s.tabs.last().is_some_and(|t| t.url == url) && s.frame.is_some()
    })
    .await;
    assert!(!stale.is_current());
    assert!(stale.attach().await.is_none());
    assert!(owner.is_manual());
    let before_reload = owner.select_tab(&second).unwrap();
    assert!(panel.send(&second, Control::Reload));
    let reloaded = panel_wait(&mut panel, |s| {
        s.generation != second.generation && s.tabs.last().is_some_and(|t| t.url == url)
    })
    .await;
    assert!(!before_reload.is_current());
    assert!(before_reload.attach().await.is_none());
    let selected = owner.select_tab(&reloaded).unwrap();
    assert_eq!(selected.origin(), url.trim_end_matches('/'));
    let grant = selected.attach().await.unwrap();
    let active = panel_wait(&mut panel, |s| s.shared() && !s.manual).await;
    assert!(!grant.requires_approval(&call(json!({"action":"navigate","url":url}))));
    assert!(grant.requires_approval(&call(json!({"action":"navigate","url":other}))));
    let page = success(&grant, json!({})).await;
    assert_eq!(page["active_tab"], 2);
    assert_eq!(page["tabs"].as_array().unwrap().len(), 1);
    assert!(!page.to_string().contains("private-tab"));
    let switch =
        call(json!({"action":"switch_tab","observation_id":page["observation_id"],"tab_id":1}));
    assert_eq!(
        grant.execute(&switch, &CancellationToken::new()).await,
        ToolOutcome::Denied
    );
    let opened = success(&grant, json!({"action":"new_tab","url":url})).await;
    assert_eq!(opened["active_tab"], 3);
    assert_eq!(opened["tabs"].as_array().unwrap().len(), 2);
    assert!(!opened.to_string().contains("private-tab"));
    let private_close =
        call(json!({"action":"close_tab","observation_id":opened["observation_id"],"tab_id":1}));
    assert_eq!(
        grant
            .execute(&private_close, &CancellationToken::new())
            .await,
        ToolOutcome::Denied
    );
    let fresh = success(&grant, json!({})).await;
    let shared_close =
        call(json!({"action":"close_tab","observation_id":fresh["observation_id"],"tab_id":2}));
    assert!(matches!(
        grant
            .execute(&shared_close, &CancellationToken::new())
            .await,
        ToolOutcome::Failed {
            code: Some(Code::LimitExceeded),
            ..
        }
    ));
    let fresh = success(&grant, json!({})).await;
    let back_to_shared = success(
        &grant,
        json!({"action":"switch_tab","observation_id":fresh["observation_id"],"tab_id":2}),
    )
    .await;
    assert_eq!(back_to_shared["active_tab"], 2);
    let closed_agent_tab = success(
        &grant,
        json!({"action":"close_tab","observation_id":back_to_shared["observation_id"],"tab_id":3}),
    )
    .await;
    assert_eq!(closed_agent_tab["active_tab"], 2);
    assert_eq!(closed_agent_tab["tabs"].as_array().unwrap().len(), 1);
    let edit = success(
        &grant,
        json!({"action":"type","ref":1,"text":"saved","observation_id":closed_agent_tab["observation_id"]}),
    )
    .await;
    assert_eq!(edit["elements"][0]["value"], "saved");
    assert!(panel.send(&active, Control::TakeOver));
    panel_wait(&mut panel, |s| s.shared() && s.manual).await;
    grant.finish().await;
    let returned = panel_wait(&mut panel, |s| s.independent() && s.manual).await;
    assert_eq!(returned.active, 2);
    assert_eq!(returned.tabs.len(), 2);
    assert!(owner.requires_approval(&call(json!({"action":"navigate","url":url}))));
    let next = owner
        .select_tab(&returned)
        .unwrap()
        .attach_with_full_control(true)
        .await
        .unwrap();
    assert!(next.is_automatic());
    assert!(!next.requires_approval(&call(json!({"action":"navigate","url":other}))));
    assert_eq!(
        grant
            .execute(&call(json!({})), &CancellationToken::new())
            .await,
        ToolOutcome::Denied
    );
    assert_eq!(
        success(&next, json!({})).await["elements"][0]["value"],
        "saved"
    );
    drop(next);
    panel_wait(&mut panel, |s| s.independent() && s.manual).await;
    assert!(!owner.is_automatic());
    assert!(owner.requires_approval(&call(json!({"action":"navigate","url":url}))));
    owner.finish().await;
    assert!(panel.state.borrow().closed);
}

async fn panel_wait(panel: &mut Panel, predicate: impl Fn(&PanelState) -> bool) -> PanelState {
    tokio::time::timeout(Duration::from_secs(5), panel.state.wait_for(predicate))
        .await
        .unwrap()
        .unwrap()
        .clone()
}
