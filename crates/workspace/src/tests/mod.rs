use super::*;
use optimal_core::{
    agent::{Agent, RunEvent, RunLimits, RunQueue, RunState},
    model::{
        FinishReason, ModelCapabilities, ModelError, ModelEvent, ModelProvider, ModelRequest,
        ModelSink,
    },
    session::{MemorySessionStore, SessionStore},
};
use serde_json::json;
use std::{fs, process::Command, time::Duration};

mod direct_edit;
mod edits;
mod files;
mod git_and_search;
mod host_shell;
mod isolated_shell;
mod processes;
mod security;

#[tokio::test]
async fn ledger_links_partial_reads_and_searches_to_committed_results() {
    let dir = scratch();
    let path = dir.path().join("note.txt");
    fs::write(&path, "head\nneedle").unwrap();
    fs::create_dir(dir.path().join("node_modules")).unwrap();
    let run = workspace(dir.path()).start_run();
    let script = Script::new(vec![
        ("read_file", json!({"path":"note.txt","start_line":2})),
        ("search", json!({"pattern":"needle"})),
    ]);
    let mut store = MemorySessionStore::default();
    let (_, mut queue) = RunQueue::new();
    let report = script
        .agent(&run, &run)
        .run(
            &mut store,
            &mut queue,
            Some("Read and search".into()),
            &CancellationToken::new(),
            |_| {},
        )
        .await;
    assert_eq!(report.state, RunState::Completed);
    assert_eq!(report.evidence.len(), 2);
    for record in &report.evidence {
        assert!(record.partial);
        assert_eq!(record.status, "success");
        assert!(matches!(
            &store.history()[record.message_index].content[..],
            [optimal_core::model::Content::ToolResult { call_id, .. }] if call_id == &record.call_id
        ));
    }
    let read = &report.evidence[0];
    assert_eq!(read.lines, Some((2, 2)));
    assert_eq!(read.path.as_deref(), Some("note.txt"));
    fs::write(&path, "different").unwrap();
    let page = result(tool(&run, "read_file", json!({"path":"note.txt"})).await);
    assert_eq!(page["revision_changed"], true);
    assert_eq!(page["fully_read"], true);
    assert_ne!(page["revision"].as_str(), read.revision.as_deref());
}

#[tokio::test]
async fn independent_reads_report_completion_before_the_batch_and_preserve_result_order() {
    struct Gated<'a>(&'a WorkspaceRun, tokio::sync::Notify);
    impl ToolRegistry for Gated<'_> {
        fn definitions(&self) -> &[ToolDefinition] {
            self.0.definitions()
        }
        fn supports_parallel(&self, call: &ValidatedCall) -> bool {
            self.0.supports_parallel(call)
        }
        fn execute<'a>(
            &'a self,
            call: &'a ValidatedCall,
            token: &'a CancellationToken,
        ) -> BoxFuture<'a, ToolOutcome> {
            Box::pin(async move {
                if call.id() == "fixture-0" {
                    self.1.notified().await;
                }
                self.0.execute(call, token).await
            })
        }
    }
    let dir = scratch();
    fs::write(dir.path().join("a.txt"), "first").unwrap();
    fs::write(dir.path().join("b.txt"), "second").unwrap();
    let run = workspace(dir.path()).start_run();
    let tools = Gated(&run, tokio::sync::Notify::new());
    let script = Script::new(vec![
        ("read_file", json!({"path":"a.txt"})),
        ("read_file", json!({"path":"b.txt"})),
    ]);
    let mut agent = script.agent(&run, &run);
    agent.tools = &tools;
    let mut store = MemorySessionStore::default();
    let (_, mut queue) = RunQueue::new();
    let mut finished = Vec::new();
    let mut results = Vec::new();
    let cancellation = CancellationToken::new();
    let report = tokio::time::timeout(
        Duration::from_secs(10),
        agent.run(
            &mut store,
            &mut queue,
            Some("Read both files.".into()),
            &cancellation,
            |event| match event {
                RunEvent::ToolFinished { call_id } => {
                    finished.push(call_id.to_owned());
                    if call_id == "fixture-1" {
                        tools.1.notify_one();
                    }
                }
                RunEvent::ToolResult {
                    call_id, result, ..
                } => {
                    assert_eq!(result["status"], "success");
                    results.push(call_id.to_owned());
                }
                _ => (),
            },
        ),
    )
    .await
    .expect("the second completion must release the first read");
    assert_eq!(report.state, RunState::Completed, "{report:?}");
    assert_eq!(finished, ["fixture-1", "fixture-0"]);
    assert_eq!(results, ["fixture-0", "fixture-1"]);
}

fn scratch() -> tempfile::TempDir {
    crate::test_scratch()
}

fn workspace(path: &Path) -> Workspace {
    Workspace::open(
        path,
        WorkspaceGrant {
            allow_write: true,
            allow_shell: true,
            full_control: false,
            protected_paths: vec!["protected.txt".into()],
            ..Default::default()
        },
        WorkspacePrograms::discover(|_| false),
    )
    .unwrap()
}

fn call(run: &WorkspaceRun, name: &str, args: Value) -> ValidatedCall {
    let definition = run
        .definitions()
        .iter()
        .find(|definition| definition.name == name)
        .unwrap();
    definition
        .validate(&optimal_core::model::ToolCall {
            id: name.to_owned(),
            name: name.to_owned(),
            arguments: args.to_string(),
        })
        .unwrap()
}

async fn tool(run: &WorkspaceRun, name: &str, args: Value) -> ToolOutcome {
    let call = call(run, name, args);
    if run.authorize(&call).await == Decision::Deny {
        return ToolOutcome::Denied;
    }
    run.execute(&call, &CancellationToken::new()).await
}

fn isolated_command(run: &WorkspaceRun, path: &str, command: &str) -> Result<Value> {
    let cancel = CancellationToken::new();
    let output = view::isolated_shell_until(
        &run.workspace,
        &Relative::parse(path)?,
        command,
        None,
        view::ShellOptions::default(),
        SubprocessDeadline::new(&cancel, Duration::from_secs(45)),
    )?;
    Ok(output::History::default().result(output, None))
}

fn result(outcome: ToolOutcome) -> Value {
    match outcome {
        ToolOutcome::Success { result } | ToolOutcome::Applied { result } => result,
        other => panic!("expected success: {other:?}"),
    }
}

fn git(path: &Path, args: &[&str]) -> String {
    let executable = WorkspacePrograms::discover(|_| false)
        .git
        .expect("Git for Windows is required");
    let out = Command::new(executable)
        .current_dir(path)
        .args([
            "-c",
            "core.autocrlf=false",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=Phase 2 fixture",
            "-c",
            "user.email=fixture@example.invalid",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn junction(alias: &Path, target: &Path) {
    let status = Command::new(runner::system32().unwrap().join("cmd.exe"))
        .args(["/d", "/c", "mklink", "/J"])
        .arg(alias)
        .arg(target)
        .output()
        .unwrap();
    assert!(
        status.status.success(),
        "mklink failed: {:?}",
        String::from_utf8_lossy(&status.stderr)
    );
}

struct Script {
    calls: Vec<(&'static str, Value)>,
    model: ModelCapabilities,
    contexts: Mutex<Vec<String>>,
}

impl Script {
    fn new(calls: Vec<(&'static str, Value)>) -> Self {
        Self {
            calls,
            model: ModelCapabilities {
                id: "phase2-fixture".into(),
                supports_tools: true,
                supports_reasoning: false,
                reasoning: None,
                input_modalities: vec!["text".into()],
                output_modalities: vec!["text".into()],
                context_tokens: None,
                max_input_tokens: None,
                max_output_tokens: None,
            },
            contexts: Mutex::new(Vec::new()),
        }
    }

    fn agent<'a>(&'a self, run: &'a WorkspaceRun, policy: &'a dyn ToolPolicy) -> Agent<'a> {
        Agent {
            provider: self,
            model: &self.model.id,
            tools: run,
            policy,
            instructions: &[],
            limits: RunLimits::default(),
        }
    }
}

struct ApproveFixture<'a>(&'a WorkspaceRun);

impl ToolPolicy for ApproveFixture<'_> {
    fn authorize<'a>(&'a self, call: &'a ValidatedCall) -> BoxFuture<'a, Decision> {
        self.0.authorize(call)
    }

    fn requires_approval(&self, call: &ValidatedCall) -> bool {
        self.0.requires_approval(call)
    }

    fn approve_ephemeral<'a>(&'a self, _: &'a ValidatedCall) -> BoxFuture<'a, Decision> {
        Box::pin(async { Decision::Allow })
    }
}

impl ModelProvider for Script {
    fn name(&self) -> &str {
        "phase2-fixture"
    }

    fn capabilities(&self, _: &str) -> Option<&ModelCapabilities> {
        Some(&self.model)
    }

    fn stream<'a>(
        &'a self,
        request: ModelRequest<'a>,
        emit: &'a mut ModelSink<'_>,
    ) -> BoxFuture<'a, std::result::Result<FinishReason, ModelError>> {
        Box::pin(async move {
            let mut contexts = self.contexts.lock().unwrap();
            contexts.push(serde_json::to_string(request.messages).unwrap());
            emit(ModelEvent::Started { request_id: None })?;
            if contexts.len() > 1 {
                emit(ModelEvent::TextDelta("Workspace checked.".into()))?;
                return Ok(FinishReason::Stop);
            }
            for (index, (name, arguments)) in self.calls.iter().enumerate() {
                let index = u32::try_from(index).unwrap();
                emit(ModelEvent::ToolCallStarted {
                    index,
                    id: format!("fixture-{index}"),
                    name: (*name).into(),
                })?;
                emit(ModelEvent::ToolArgumentsDelta {
                    index,
                    delta: arguments.to_string(),
                })?;
            }
            Ok(FinishReason::ToolCalls)
        })
    }
}

#[tokio::test]
#[ignore = "measures a caller-selected Windows workspace"]
async fn measure_shell_startup_on_windows_workspace() {
    let root = PathBuf::from(
        std::env::var_os("OPTIMAL_SHELL_BENCHMARK_ROOT").expect("set OPTIMAL_SHELL_BENCHMARK_ROOT"),
    );
    let workspace = workspace(&root);
    let scope = std::env::var("OPTIMAL_SHELL_BENCHMARK_PATH").unwrap_or_else(|_| ".".into());
    let path = workspace
        .0
        .scoped(&scope)
        .expect("valid workspace directory");
    let run = workspace.start_run();
    for _ in 0..2 {
        let [audit, sandbox, snapshot] =
            view::measure_shell_setup(&workspace.0, &path, &CancellationToken::new()).unwrap();
        println!(
            "setup path={} source_audit={:.3}ms sandbox_creation={:.3}ms snapshot_copy={:.3}ms",
            path.text(),
            audit.as_secs_f64() * 1000.0,
            sandbox.as_secs_f64() * 1000.0,
            snapshot.as_secs_f64() * 1000.0,
        );
        let start = Instant::now();
        let output = isolated_command(&run, path.text(), "echo RETEST_ALIVE").unwrap();
        println!(
            "execute_command elapsed {:.2}s",
            start.elapsed().as_secs_f64()
        );
        assert_eq!(output["exit_code"], 0);
        assert_eq!(output["stdout"].as_str().unwrap().trim(), "RETEST_ALIVE");
    }
}
