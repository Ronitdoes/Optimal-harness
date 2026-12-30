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
    manual_tab_handoff(&url, &blocked).await;
    fixture.abort();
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
