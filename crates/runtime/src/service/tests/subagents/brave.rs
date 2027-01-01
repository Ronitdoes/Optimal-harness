use super::*;
use std::process::Command;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    sync::{Mutex, watch},
    time::{Instant, timeout},
};

const PAGE: &str = r#"<!doctype html><title>Optimal churn fixture</title>
<h1>Start</h1><button onclick="fetch('/unexpected')">Fixture action</button>
<script>
async function update() {
  for (let i=1; ; ++i) {
    await fetch('/tick/'+i);
    document.querySelector('h1').textContent='Changed '+i;
    if (i>1) document.querySelector('button').innerText='Different action';
    document.body.appendChild(document.createElement('button')).innerText='Extra '+i;
    await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
    await fetch('/ready/'+i);
  }
}
update();
</script>"#;

pub(super) struct Browser(pub(super) std::process::Child);

impl Browser {
    pub(super) fn launch(profile: &Path, url: &str, size: &str) -> Self {
        Self(
            Command::new(r"C:\Program Files\BraveSoftware\Brave-Browser\Application\brave.exe")
                .arg(format!(
                    "--user-data-dir={}",
                    profile.join("browser").display()
                ))
                .args([
                    "--no-first-run",
                    "--no-default-browser-check",
                    "--disable-sync",
                    "--disable-background-mode",
                    "--disable-background-networking",
                    "--disable-component-update",
                    size,
                    "--disable-backgrounding-occluded-windows",
                    "--disable-renderer-backgrounding",
                    "--disable-background-timer-throttling",
                    "--disable-features=CalculateNativeWinOcclusion",
                    url,
                ])
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap(),
        )
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn page_update_visible(window: u64, generation: u32) -> windows::core::Result<bool> {
    use windows::{
        Win32::{Foundation::HWND, System::Com::*, UI::Accessibility::*},
        core::BSTR,
    };
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let _guard = Apartment;
        let automation: IUIAutomation2 =
            CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
        automation.SetConnectionTimeout(500)?;
        automation.SetTransactionTimeout(500)?;
        let root = automation.ElementFromHandle(HWND(window as _))?;
        let condition = automation.CreatePropertyCondition(
            UIA_NamePropertyId,
            &BSTR::from(format!("Extra {generation}").as_str()).into(),
        )?;
        Ok(root.FindFirst(TreeScope_Descendants, &condition).is_ok())
    }
}

async fn wait_for_page_update(window: u64, generation: u32) {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if tokio::task::spawn_blocking(move || page_update_visible(window, generation))
            .await
            .unwrap()
            .unwrap()
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "Windows did not publish the changed button"
        );
        time::sleep(Duration::from_millis(25)).await;
    }
}

struct Search {
    caps: ModelCapabilities,
    app: String,
    changed_button: bool,
    link: bool,
    destination: String,
    advance: watch::Sender<u32>,
    received: Mutex<mpsc::Receiver<String>>,
}

impl Search {
    async fn change_page(&self) {
        let generation = *self.advance.borrow() + 1;
        self.advance.send_replace(generation);
        assert_eq!(
            timeout(Duration::from_secs(12), self.received.lock().await.recv())
                .await
                .unwrap()
                .unwrap(),
            format!("/ready/{generation}")
        );
    }
}

impl ModelProvider for Search {
    fn name(&self) -> &str {
        "brave-fixture"
    }
    fn capabilities(&self, _: &str) -> Option<&ModelCapabilities> {
        Some(&self.caps)
    }
    fn stream<'a>(
        &'a self,
        request: ModelRequest<'a>,
        emit: &'a mut ModelSink<'_>,
    ) -> BoxFuture<'a, std::result::Result<FinishReason, ModelError>> {
        Box::pin(async move {
            emit(ModelEvent::Started { request_id: None })?;
            let last = request
                .messages
                .iter()
                .rev()
                .find_map(|m| match m.content.last()? {
                    Content::ToolResult { call_id, result } => Some((call_id.as_str(), result)),
                    _ => None,
                });
            let preloaded = request.messages.iter().any(|m| m.role==Role::System && m.content.iter().any(|c| {
                matches!(c, Content::Text{text} if text.contains("computer-use skill is already loaded") && text.contains("get_app_state"))
            }));
            let (id, args) = match last {
                None if !preloaded => ("skill", json!({"id":"computer-use"})),
                Some(("skill", _)) | None => {
                    if let Some((_, result)) = last {
                        assert_eq!(result["status"], "success");
                        assert!(result["result"]["tools"].is_array());
                    }
                    self.change_page().await;
                    let mut read = json!({"app":self.app,"include_screenshot":false,"query":"view_1012|Fixture action|Search completed","full":true});
                    if self.changed_button {
                        read["title"] = json!("optimal churn fixture");
                        read["wait_for"] = json!("Fixture action");
                    }
                    if self.link {
                        read["wait_for"] = json!("Footer details");
                        read["query"] = json!("Footer details");
                    }
                    ("get_app_state", read)
                }
                Some(("get_app_state", result)) if self.link => {
                    let page = &result["result"];
                    let (id, link) = page["controls"]
                        .as_object()
                        .unwrap()
                        .iter()
                        .find(|(_, r)| {
                            r["role"] == "Hyperlink"
                                && r["label"] == "Footer details"
                                && r["in_web_content"] == true
                        })
                        .unwrap();
                    assert_eq!(link["value"], self.destination);
                    (
                        "click",
                        json!({"app":self.app,"window_id":page["window_id"],"element_index":id}),
                    )
                }
                Some(("click", result)) if self.link => {
                    assert_eq!(result["status"], "success");
                    let page = &result["result"]["observation"];
                    assert_eq!(page["scope"], "web_content");
                    assert!(
                        page["page_text"]
                            .as_str()
                            .unwrap()
                            .contains("Search completed")
                    );
                    emit(ModelEvent::TextDelta("Search completed.".into()))?;
                    return Ok(FinishReason::Stop);
                }
                Some(("get_app_state", result)) if self.changed_button => {
                    let page = &result["result"];
                    assert_eq!(page["matched"], true);
                    let (id, _) = page["controls"]
                        .as_object()
                        .unwrap()
                        .iter()
                        .find(|(_, r)| {
                            r["role"] == "Button"
                                && r["in_web_content"] == true
                                && r["label"] == "Fixture action"
                        })
                        .expect("page action");
                    self.change_page().await;
                    let generation = *self.advance.borrow();
                    wait_for_page_update(page["window_id"].as_u64().unwrap(), generation).await;
                    (
                        "click",
                        json!({"app":self.app,"window_id":page["window_id"],"element_index":id}),
                    )
                }
                Some((step @ ("get_app_state" | "click" | "set_value"), result)) => {
                    if step == "click" {
                        assert_eq!(result["status"], "not_sent");
                        assert_eq!(result["result"]["input_sent"], false);
                    } else {
                        assert_eq!(
                            result["status"], "success",
                            "failed at {step} with {}",
                            result["code"]
                        );
                    }
                    let view = if step == "click" {
                        &result["result"]["observation"]
                    } else if step == "set_value" {
                        assert_eq!(result["result"]["verified"], true);
                        &result["result"]["observation"]
                    } else {
                        &result["result"]
                    };
                    assert!(
                        view["title"]
                            .as_str()
                            .is_some_and(|s| s.starts_with("Optimal churn fixture"))
                    );
                    assert_eq!(view["pid"].as_u64().unwrap().to_string(), self.app);
                    let mut bars = view["controls"]
                        .as_object()
                        .unwrap()
                        .iter()
                        .filter(|(_, r)| {
                            r["role"] == "Edit"
                                && r["automation_id"] == "view_1012"
                                && r["in_web_content"] != true
                        });
                    let (id, bar) = bars.next().expect("native toolbar");
                    assert!(bars.next().is_none());
                    let mut args =
                        json!({"app":self.app,"window_id":view["window_id"],"element_index":id});
                    self.change_page().await;
                    let generation = *self.advance.borrow();
                    wait_for_page_update(view["window_id"].as_u64().unwrap(), generation).await;
                    if step != "set_value" {
                        args["value"] = json!(self.destination);
                        ("set_value", args)
                    } else {
                        assert_eq!(bar["value"], self.destination);
                        args["key"] = json!("Enter");
                        ("press_key", args)
                    }
                }
                Some(("press_key", result)) => {
                    assert_eq!(
                        result["status"], "success",
                        "failed submit with {} {}",
                        result["code"], result["message"]
                    );
                    let view = &result["result"]["observation"];
                    assert!(
                        view["title"]
                            .as_str()
                            .is_some_and(|s| s.starts_with("Search completed"))
                    );
                    assert!(
                        view["controls"]
                            .as_object()
                            .unwrap()
                            .values()
                            .any(
                                |r| r["in_web_content"] == true && r["label"] == "Search completed"
                            )
                    );
                    assert_eq!(result["result"]["verified"], true);
                    emit(ModelEvent::TextDelta("Search completed.".into()))?;
                    return Ok(FinishReason::Stop);
                }
                _ => panic!("unexpected tool"),
            };
            let (name, input) = if id == "skill" {
                ("skill", args)
            } else {
                (
                    "mcp_call",
                    json!({"server":"open-computer-use","tool":id,"arguments":args}),
                )
            };
            emit(ModelEvent::ToolCallStarted {
                index: 0,
                id: id.into(),
                name: name.into(),
            })?;
            emit(ModelEvent::ToolArgumentsDelta {
                index: 0,
                delta: input.to_string(),
            })?;
            Ok(FinishReason::ToolCalls)
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "launches a disposable Brave profile on an interactive Windows desktop"]
async fn brave_dynamic_search() {
    run_search(false, false, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "launches a disposable Brave profile on an interactive Windows desktop"]
async fn brave_selected_skill_search() {
    run_search(true, false, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "launches a disposable Brave profile on an interactive Windows desktop"]
async fn brave_changed_control_recovers() {
    run_search(true, true, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "launches a disposable Brave profile on an interactive Windows desktop"]
async fn brave_footer_link() {
    run_search(true, false, true).await;
}

async fn run_search(selected: bool, changed_button: bool, link: bool) {
    let profile = crate::test_scratch();
    let http = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", http.local_addr().unwrap());
    let (advance, tick) = watch::channel(0_u32);
    let (signal, received) = mpsc::channel(32);
    let server = tokio::spawn(async move {
        loop {
            let (mut client, _) = http.accept().await.unwrap();
            let mut tick = tick.clone();
            let signal = signal.clone();
            tokio::spawn(async move {
                let mut line = String::new();
                let mut reader = BufReader::new(&mut client);
                if reader.read_line(&mut line).await.is_err() {
                    return;
                }
                let path = line.split_whitespace().nth(1).unwrap_or("").to_owned();
                let body = match path.as_str() {
                    "/" if link => {
                        r#"<!doctype html><title>Footer test</title><h1>Home</h1><div style="height:2600px"></div><a href="/search?q=optimal">Footer details</a><script>fetch('/ready/1')</script>"#
                    }
                    "/" => PAGE,
                    "/unexpected" | "/search?q=optimal" => {
                        let _ = signal.send(path).await;
                        "<title>Search completed</title><h1>Search completed</h1>"
                    }
                    value if value.starts_with("/tick/") => {
                        let Ok(n) = value[6..].parse::<u32>() else {
                            return;
                        };
                        if tick.wait_for(|t| *t >= n).await.is_err() {
                            return;
                        }
                        ""
                    }
                    value if value.starts_with("/ready/") => {
                        let _ = signal.send(path).await;
                        ""
                    }
                    _ => "",
                };
                let _ = client.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",body.len()).as_bytes()).await;
            });
        }
    });
    let child = Browser::launch(profile.path(), &base, "--window-size=1050,760");
    let app = child.0.id().to_string();
    let token = CancellationToken::new();
    let db = Database::open(profile.path().join("desktop.sqlite"))
        .await
        .unwrap();
    let config = SessionConfig {
        full_control: true,
        ..config()
    };
    let (team, script, _, mut service) = configured_team(db.clone(), config.clone()).await;
    service.interactive = true;
    let (tx, mut rx) = mpsc::channel(1);
    assert!(service.control_display.set(tx).is_ok());
    let mut host = extensions::Extensions::discover(profile.path(), Path::new(""), None, false);
    service.attach_computer(&mut host, &config, &token);
    assert!(host.automatic_computer());
    let mut prompt = "Search for optimal using the fixture in Brave.".to_string();
    let mut instructions = Vec::new();
    let mut expected = vec!["get_app_state", "set_value", "press_key"];
    if link {
        expected = vec!["get_app_state", "click"];
    }
    if changed_button {
        expected.insert(1, "click");
    }
    if selected {
        prompt = format!("Use the `computer-use` skill to {prompt}");
        let user = Message::text(Role::User, prompt.clone());
        let skill = host
            .selected_computer_skill(Some(&user), &token)
            .await
            .unwrap();
        instructions.push(Message::text(Role::System, skill));
    } else {
        expected.insert(0, "skill");
    }
    let team = team.with_extensions(host);
    let provider = Search {
        caps: script.caps.clone(),
        changed_button,
        link,
        app,
        destination: format!("{base}/search?q=optimal"),
        advance,
        received: Mutex::new(received),
    };
    let agent = Agent {
        provider: &provider,
        model: backend::DEMO_MODEL,
        tools: &team,
        policy: &team,
        instructions: &instructions,
        limits: Default::default(),
    };
    let lease = service.session_changes.lock().await.upgrade().unwrap();
    let mut store = db.attach_service("fixture", "main", lease).await.unwrap();
    let indicator = tokio::spawn(async move {
        let control = rx.recv().await.unwrap();
        control.ready.send(()).unwrap();
        let mut cursor = control.cursor;
        while cursor.changed().await.is_ok() {}
    });
    let start = Instant::now();
    let report = timeout(
        Duration::from_secs(60),
        agent.run(
            &mut store,
            &mut RunQueue::new().1,
            Some(prompt),
            &token,
            |event| match event {
                RunEvent::ApprovalRequested { .. } => panic!("unexpected manual approval"),
                RunEvent::ToolBatchRejected { .. } => panic!("unexpected agent correction"),
                RunEvent::ToolStarted { call } => {
                    println!("STEP {} at {}ms", call.id(), start.elapsed().as_millis())
                }
                _ => {}
            },
        ),
    )
    .await
    .unwrap();
    report.result.unwrap();
    assert_eq!(
        report
            .evidence
            .iter()
            .map(|e| e.call_id.as_str())
            .collect::<Vec<_>>(),
        expected
    );
    team.finish_run().await;
    timeout(Duration::from_secs(5), indicator)
        .await
        .unwrap()
        .unwrap();
    let mut received = provider.received.lock().await;
    assert_eq!(
        timeout(Duration::from_secs(5), received.recv())
            .await
            .unwrap()
            .as_deref(),
        Some("/search?q=optimal")
    );
    drop(child);
    server.abort();
    assert!(received.try_recv().is_err());
    let events = db.replay("fixture", 0).await.unwrap();
    let count = |kind: &str| events.iter().filter(|e| e.kind == kind).count();
    for kind in ["approval_pending", "dispatch_claimed", "tool_recorded"] {
        assert_eq!(count(kind), expected.len());
    }
    assert!(
        events
            .iter()
            .filter(|e| e.kind == "approval_pending")
            .all(|e| e.payload["operation"]["manual"] == false)
    );
    assert!(db.pending().await.unwrap().is_empty());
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
    println!("RESULT calls={} completed=true", report.evidence.len());
}
