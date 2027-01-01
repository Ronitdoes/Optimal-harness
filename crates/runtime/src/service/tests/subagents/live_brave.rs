use super::brave::Browser;
use super::*;
use crate::service::{execution, subagents::Team};
use optimal_core::tools::{ToolDefinition, ToolError, ValidatedCall};
use std::collections::BTreeMap;
use tokio::time::Instant;

struct Restricted<'a> {
    team: &'a Team,
    app: String,
    definitions: Vec<ToolDefinition>,
    links: std::sync::Mutex<BTreeMap<String, String>>,
}

impl ToolRegistry for Restricted<'_> {
    fn definitions(&self) -> &[ToolDefinition] {
        &self.definitions
    }
    fn validate_input(&self, call: &ValidatedCall, history: &[Message]) -> Result<(), ToolError> {
        self.team.validate_input(call, history)?;
        if call.name() != "mcp_call" {
            return Ok(());
        }
        let a = &call.arguments()["arguments"];
        if a["app"] != self.app {
            return Err(ToolError::PreconditionFailed(
                "Use only the Brave process ID provided in the request as the app string.",
            ));
        }
        let tool = call.arguments()["tool"].as_str().unwrap_or("");
        match tool {
            "get_app_state" | "list_windows" => Ok(()),
            "click"
                if a["element_index"]
                    .as_str()
                    .is_some_and(|id| self.links.lock().unwrap().contains_key(id))
                    && a.get("count").is_none_or(|n| n == 1)
                    && a.get("button").is_none_or(|n| n == "left") =>
            {
                Ok(())
            }
            _ => Err(ToolError::PreconditionFailed(
                "This read-only website test permits only inspecting its window and opening visible page links by element index.",
            )),
        }
    }
    fn execute<'a>(
        &'a self,
        call: &'a ValidatedCall,
        cancel: &'a CancellationToken,
    ) -> BoxFuture<'a, ToolOutcome> {
        self.team.execute(call, cancel)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "uses local Dory, real websites and a disposable Brave profile on an interactive Windows desktop"]
async fn public_site() {
    let task = std::env::var("OPTIMAL_BRAVE_CASE").unwrap();
    let (url, goal, checks) = match task.as_str() {
        "books" => (
            "https://books.toscrape.com/",
            "Open the Travel category and then the detail page for It's Only the Himalayas. Give the book's exact price, the number available in stock, and its UPC.",
            vec!["45.17", "19 available", "a22124811bfa8350"],
        ),
        "quotes" => (
            "https://quotes.toscrape.com/",
            "Follow the love tag. On the filtered page open the about link for Marilyn Monroe. Report her date of birth and birthplace, and the name she was born with according to her biography.",
            vec!["june", "1926", "united states", "norma jeane mortenson"],
        ),
        "python" => (
            "https://docs.python.org/3/",
            "Navigate to the FAQs, then the General Python FAQ. Using the history section there, identify the earlier programming language, the distributed operating system project and the month and year of the first USENET posting.",
            vec!["abc", "amoeba", "february", "1991"],
        ),
        "iana" => (
            "https://www.iana.org/",
            "Open Domain Names, then Reserved Domains. Record the two RFC numbers cited for example domains. Follow the Special-Use Domain Names link to the registry and give the RFC numbers for home.arpa and local. Match each answer to its domain.",
            vec!["2606", "6761", "8375", "6762"],
        ),
        _ => panic!("unknown task"),
    };
    let profile = crate::test_scratch();
    let original = std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap())
        .join("Optimal/providers.json");
    let input: Value = serde_json::from_slice(&std::fs::read(original).unwrap()).unwrap();
    let local = &input["providers"]["llamacpp"];
    assert_eq!(
        local["settings"]["baseURL"]
            .as_str()
            .unwrap()
            .trim_end_matches('/'),
        "http://127.0.0.1:8080/v1"
    );
    let catalog = profile.path().join("providers.json");
    std::fs::write(
        &catalog,
        serde_json::to_vec(&json!({"providers":{"llamacpp":local}})).unwrap(),
    )
    .unwrap();
    optimal_providers::set_user_catalog_path(catalog).unwrap();
    assert!(optimal_providers::is_local_provider("llamacpp"));
    let provider: Arc<dyn ModelProvider> = optimal_providers::connect("llamacpp", "dory")
        .await
        .unwrap()
        .into();
    let token = CancellationToken::new();
    let db = Database::open(profile.path().join("live.sqlite"))
        .await
        .unwrap();
    let config = SessionConfig {
        model: "dory".into(),
        provider: "llamacpp".into(),
        full_control: true,
        ..config()
    };
    let mut service = Service::new(db.clone(), false).await.unwrap();
    service.interactive = true;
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
    let (tx, mut rx) = mpsc::channel(1);
    assert!(service.control_display.set(tx).is_ok());
    let mut host = extensions::Extensions::discover(profile.path(), Path::new(""), None, false);
    service.attach_computer(&mut host, &config, &token);
    assert!(host.automatic_computer());
    let child = Browser::launch(profile.path(), url, "--window-size=1120,840");
    let app = child.0.id().to_string();
    let prompt = format!(
        "Use the `computer-use` skill to complete a read-only task in the isolated running Brave window (app process ID string \"{app}\"). Its starting page is {url}. {goal} Use only this process and links on this site. Do not sign in, submit forms or use any other app. Verify the answer from the page."
    );
    let user = Message::text(Role::User, prompt.clone());
    let mut instructions = execution::base_instructions(false, false);
    instructions.push(Message::text(
        Role::System,
        host.selected_computer_skill(Some(&user), &token)
            .await
            .unwrap(),
    ));
    instructions.push(Message::text(Role::System,"Full control is active for built-in Computer Use. Perform the requested desktop task directly without asking permission. Stay within the user's request."));
    let tools = backend::tools(&config, db.path()).await.unwrap();
    let team = Team::root(
        &service,
        &key(),
        &lease,
        &config,
        provider.clone(),
        tools,
        &token,
    )
    .with_extensions(host);
    let tools = Restricted {
        team: &team,
        app,
        definitions: team
            .definitions()
            .iter()
            .filter(|d| matches!(d.name.as_str(), "skill" | "mcp_call" | "mcp_list_tools"))
            .cloned()
            .collect(),
        links: Default::default(),
    };
    let mut store = db.attach_service("fixture", "main", lease).await.unwrap();
    let indicator = tokio::spawn(async move {
        if let Some(control) = rx.recv().await {
            let _ = control.ready.send(());
            let mut cursor = control.cursor;
            while cursor.changed().await.is_ok() {}
        }
    });
    let start = Instant::now();
    let mut models = 0;
    let mut refused = 0;
    let mut count = 0;
    let mut clicked = Vec::new();
    let mut payload_bytes = 0;
    let mut facts = String::new();
    let mut answer = String::new();
    let mut limits = RunLimits {
        wall_time: Duration::from_secs(240),
        ..Default::default()
    };
    limits.tokens.max_output_tokens = Some(2048);
    let agent = Agent {
        provider: provider.as_ref(),
        model: "dory",
        tools: &tools,
        policy: &team,
        instructions: &instructions,
        limits,
    };
    println!("START {task} model=dory");
    let observe = |event: RunEvent<'_>| match event {
        RunEvent::ApprovalRequested { .. } | RunEvent::QuestionsRequested { .. } => token.cancel(),
        RunEvent::ModelEnded(end) => {
            models += 1;
            let outcome = match end {
                ModelOutcome::Finished(reason) => format!("{reason:?}"),
                ModelOutcome::Failed(_) => "failed".into(),
            };
            println!("MODEL {models} {outcome} {}ms", start.elapsed().as_millis());
            if models >= 18 {
                token.cancel()
            }
        }
        RunEvent::ToolBatchRejected { proposal, .. } => {
            refused += 1;
            let operations = proposal
                .calls
                .iter()
                .map(|c| c.operation.as_deref().unwrap_or(&c.tool))
                .collect::<Vec<_>>();
            let reasons = proposal
                .corrections
                .iter()
                .map(|c| &c.kind)
                .collect::<Vec<_>>();
            println!("REJECT {operations:?} {reasons:?}");
        }
        RunEvent::ToolStarted { call } => {
            count += 1;
            let tool = call
                .arguments()
                .get("tool")
                .and_then(Value::as_str)
                .unwrap_or(call.name());
            let args = call.arguments().get("arguments").unwrap_or(&Value::Null);
            let target = args["element_index"]
                .as_str()
                .and_then(|key| tools.links.lock().unwrap().get(key).cloned())
                .unwrap_or_default();
            println!(
                "CALL {count} {tool} target={:?} filtered={} wait={}",
                target.chars().take(55).collect::<String>(),
                args["query"].is_string(),
                args["wait_for"].is_string()
            );
            if tool == "click" {
                clicked.push(target.to_lowercase())
            }
            if count >= 20 {
                token.cancel()
            }
        }
        RunEvent::ToolResult { result, .. } => {
            let data = &result["result"];
            let view = data.get("observation").unwrap_or(data);
            let mut links = tools.links.lock().unwrap();
            if view["view"] == "full" {
                links.clear()
            }
            if let Some(ids) = view["removed"].as_array() {
                for id in ids.iter().filter_map(Value::as_str) {
                    links.remove(id);
                }
            }
            if let Some(text) = view["page_text"].as_str() {
                facts.push_str(&text.to_lowercase());
                facts.push(' ');
            }
            if let Some(rows) = view["controls"].as_object() {
                for (id, row) in rows {
                    links.remove(id);
                    if row["in_web_content"] != true {
                        continue;
                    }
                    let label = row["label"].as_str().unwrap_or("");
                    if matches!(
                        row["role"].as_str(),
                        Some("Hyperlink" | "Link" | "HyperLink")
                    ) {
                        links.insert(id.clone(), label.to_owned());
                    }
                    facts.push_str(&label.to_lowercase());
                    facts.push(' ');
                }
            }
            let bytes = data.to_string().len();
            payload_bytes += bytes;
            println!(
                "RESULT {} {} view={} shown={} clipped={} bytes={bytes} links={} verified={}",
                result["status"],
                result["code"],
                view["view"],
                view["returned"],
                view["truncated"],
                links.len(),
                data["verified"]
            );
        }
        RunEvent::FinalMessage(message) => {
            for block in &message.content {
                if let Content::Text { text } = block {
                    answer = text.to_lowercase();
                }
            }
        }
        _ => {}
    };
    let report = agent
        .run(
            &mut store,
            &mut RunQueue::new().1,
            Some(prompt),
            &token,
            observe,
        )
        .await;
    team.finish_run().await;
    indicator.abort();
    let _ = indicator.await;
    drop(child);
    let seen: Vec<_> = checks.iter().map(|c| facts.contains(c)).collect();
    let matched: Vec<_> = checks.iter().map(|c| answer.contains(c)).collect();
    let steps: &[&str] = match task.as_str() {
        "books" => &["travel", "himalayas"],
        "quotes" => &["love", "about"],
        "python" => &["faq", "general python faq"],
        "iana" => &[
            "domain names",
            "reserved domains",
            "special-use domain names",
        ],
        _ => unreachable!(),
    };
    let mut clicks = clicked.iter();
    let route = steps
        .iter()
        .all(|label| clicks.any(|actual| actual.contains(label)));
    println!(
        "SUMMARY task={task} elapsed={}ms models={models} calls={count} clicks={} rejected={refused} bytes={payload_bytes} observed={seen:?} answer={matched:?} route={route} state={:?}",
        start.elapsed().as_millis(),
        clicked.len(),
        report.state
    );
    assert!(
        report.result.is_ok() && route && seen.iter().all(|v| *v) && matched.iter().all(|v| *v)
    );
    if task == "quotes" {
        assert!(
            answer.contains("june 01") || answer.contains("june 1") || answer.contains("1 june")
        );
    }
    if task == "iana" {
        for (domain, reference) in [("home.arpa", "8375"), ("local", "6762")] {
            assert!(
                answer
                    .lines()
                    .any(|line| line.contains(domain) && line.contains(reference))
            );
        }
    }
}
