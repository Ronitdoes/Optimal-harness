use anyhow::Result;
mod presentation;
#[cfg(all(windows, feature = "workspace", feature = "service"))]
mod service_client;

#[cfg(all(
    windows,
    feature = "workspace",
    feature = "openrouter",
    feature = "persistence"
))]
fn approval_channel()
-> Result<tokio::sync::mpsc::Sender<(i64, tokio::sync::oneshot::Sender<Decision>)>> {
    use std::io::{BufRead, Read};
    use tokio::sync::{mpsc, oneshot};
    let (tx, mut rx) = mpsc::channel::<(i64, oneshot::Sender<Decision>)>(1);
    // A blocked stdin read must not keep the async runtime alive after Ctrl+C.
    std::thread::Builder::new()
        .name("optimal-approvals".into())
        .spawn(move || {
            let mut input = io::stdin().lock();
            while let Some((id, reply)) = rx.blocking_recv() {
                let mut line = Vec::new();
                if input
                    .by_ref()
                    .take(4097)
                    .read_until(b'\n', &mut line)
                    .is_err()
                {
                    break;
                }
                let Some(decision) = parse_approval(&line, id) else {
                    break;
                };
                if reply.send(decision).is_err() {
                    break;
                }
            }
        })?;
    Ok(tx)
}

#[cfg(any(
    test,
    all(
        windows,
        feature = "workspace",
        feature = "openrouter",
        feature = "persistence"
    )
))]
fn parse_approval(line: &[u8], expected: i64) -> Option<Decision> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Reply {
        approval_id: i64,
        decision: Decision,
    }
    if line.len() > 4096 || !line.ends_with(b"\n") {
        return None;
    }
    let reply: Reply = serde_json::from_slice(line).ok()?;
    (reply.approval_id == expected).then_some(reply.decision)
}

#[test]
fn stdin_decisions_are_bound_to_one_outstanding_approval() {
    let line = b"{\"approval_id\":7,\"decision\":\"allow\"}\n";
    assert_eq!(parse_approval(line, 7), Some(Decision::Allow));
    assert_eq!(parse_approval(line, 8), None);
    assert_eq!(parse_approval(&line[..line.len() - 1], 7), None);
    assert_eq!(
        parse_approval(b"{\"approval_id\":7,\"decision\":\"deny\"}\n", 7),
        Some(Decision::Deny)
    );
    assert_eq!(
        parse_approval(b"{\"approval_id\":7,\"decision\":\"yes\"}\n", 7),
        None
    );
}
use optimal_core::{
    agent::{Agent, RunEvent, RunLimits, RunQueue, RunState},
    model::{
        BoxFuture, Content, FinishReason, ModelCapabilities, ModelError, ModelEvent, ModelProvider,
        ModelRequest, ModelSink,
    },
    session::SessionStore,
    tools::{
        Decision, Field, FieldType, ToolDefinition, ToolOutcome, ToolPolicy, ToolRegistry,
        ValidatedCall,
    },
};
#[cfg(feature = "openrouter")]
use optimal_core::{model::TokenLimits, session::MemorySessionStore};
use presentation::{TerminalText, ToolOutput, color_requested};
use serde_json::json;
use std::{
    io::{self, IsTerminal, Write},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio_util::sync::CancellationToken;

const DEMO_MODEL: &str = "demo/arithmetic";
const DEMO_PROMPT: &str =
    "Each of six packs has four pencils. Add three loose pencils. How many pencils are there?";

pub async fn demo(store: &mut dyn SessionStore) -> Result<()> {
    let provider = DemoProvider(ModelCapabilities {
        id: DEMO_MODEL.into(),
        supports_tools: true,
        supports_reasoning: false,
        reasoning: None,
        input_modalities: vec!["text".into()],
        output_modalities: vec!["text".into()],
        context_tokens: Some(200_000),
        max_input_tokens: None,
        max_output_tokens: None,
    });
    run(
        &provider,
        (DEMO_MODEL, RunLimits::default()),
        Some(DEMO_PROMPT.into()),
        Vec::new(),
        Arithmetic::new,
        ToolOutput::Off,
        store,
    )
    .await
}

#[cfg(feature = "openrouter")]
pub fn providers() -> Result<()> {
    let providers = optimal_providers::list();
    if let Some(error) = optimal_providers::configuration_error() {
        eprintln!("Provider configuration: {error}");
    }
    println!("{}", serde_json::to_string_pretty(&providers)?);
    Ok(())
}

#[cfg(feature = "openrouter")]
pub async fn models(mut args: &[std::ffi::OsString]) -> Result<()> {
    let mut provider = optimal_providers::DEFAULT_PROVIDER;
    let mut all = false;
    while !args.is_empty() {
        match parse_value(&mut args, "a models option")? {
            "--provider" => provider = parse_value(&mut args, "a provider ID")?,
            "--all" => all = true,
            flag => anyhow::bail!("unknown models option {flag}"),
        }
    }
    let json = if all {
        serde_json::to_string_pretty(&optimal_providers::entries(provider)?)?
    } else {
        serde_json::to_string_pretty(&optimal_providers::models(provider).await?)?
    };
    println!("{json}");
    Ok(())
}

#[cfg(any(feature = "openrouter", all(windows, feature = "keychain")))]
fn parse_value<'a>(args: &mut &'a [std::ffi::OsString], what: &str) -> Result<&'a str> {
    use anyhow::Context;
    let (value, rest) = args
        .split_first()
        .with_context(|| format!("expected {what}"))?;
    *args = rest;
    value
        .to_str()
        .with_context(|| format!("{what} must be Unicode"))
}

#[cfg(feature = "openrouter")]
pub async fn provider_operation(mut args: &[std::ffi::OsString]) -> Result<()> {
    use anyhow::Context;
    let operation = parse_value(&mut args, "an operation")?.parse()?;
    let mut provider = None;
    let mut model = None;
    let mut options = None;
    let mut input = None;
    let mut output = None;
    while !args.is_empty() {
        let flag = parse_value(&mut args, "an operation option")?;
        let field = match flag {
            "--provider" => &mut provider,
            "--model" => &mut model,
            "--json" => &mut options,
            "--input" => &mut input,
            "--output" => &mut output,
            _ => anyhow::bail!("unknown operation option {flag}"),
        };
        *field = Some(parse_value(&mut args, flag)?);
    }
    let result = optimal_providers::run_operation(
        provider.context("--provider is required")?,
        model.context("--model is required")?,
        operation,
        serde_json::from_str(options.unwrap_or("{}")).context("invalid operation JSON")?,
        input.map(std::path::Path::new),
        output.map(std::path::Path::new),
    )
    .await?;
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}

#[cfg(feature = "openrouter")]
pub async fn chat(args: &[std::ffi::OsString]) -> Result<()> {
    let mut args = args;
    let mut limits = TokenLimits::default();
    let mut show_tools = ToolOutput::default();
    let mut provider_id = optimal_providers::DEFAULT_PROVIDER;
    while let Some(flag) = args
        .first()
        .and_then(|arg| arg.to_str())
        .filter(|arg| arg.starts_with("--"))
    {
        args = &args[1..];
        if flag == "--" {
            break;
        }
        if flag == "--show-tools" {
            show_tools = ToolOutput::parse(&mut args)?;
        } else if flag == "--provider" {
            provider_id = parse_value(&mut args, "a provider ID")?;
        } else {
            parse_token_option(flag, &mut args, &mut limits)?;
        }
    }
    limits.validate().map_err(anyhow::Error::msg)?;
    let (model, prompt, follow_ups) = chat_args(args)?;
    let provider = optimal_providers::connect(provider_id, model).await?;
    run(
        provider.as_ref(),
        (
            model,
            RunLimits {
                tokens: limits,
                ..RunLimits::default()
            },
        ),
        Some(prompt),
        follow_ups,
        Arithmetic::new,
        show_tools,
        &mut MemorySessionStore::default(),
    )
    .await
}

#[cfg(feature = "openrouter")]
fn chat_args(args: &[std::ffi::OsString]) -> Result<(&str, String, Vec<String>)> {
    use anyhow::Context;
    let mut args = args
        .iter()
        .map(|arg| arg.to_str().context("model and prompts must be Unicode"));
    let model = args.next().context("a model is required")??;
    let prompt = args.next().context("a prompt is required")??.to_owned();
    let follow_ups = args
        .map(|arg| arg.map(str::to_owned))
        .collect::<Result<_>>()?;
    Ok((model, prompt, follow_ups))
}

#[cfg(feature = "openrouter")]
fn parse_token_option(
    flag: &str,
    args: &mut &[std::ffi::OsString],
    limits: &mut TokenLimits,
) -> Result<()> {
    use anyhow::Context;
    let limit = match flag {
        "--max-context-tokens" => &mut limits.max_context_tokens,
        "--max-input-tokens" => &mut limits.max_input_tokens,
        "--max-output-tokens" => &mut limits.max_output_tokens,
        "--provider-selected-output" => {
            limits.provider_selected_output = true;
            return Ok(());
        }
        _ => anyhow::bail!("Unknown option {flag}. See optimal --help."),
    };
    let (value, tail) = args
        .split_first()
        .with_context(|| format!("{flag} needs a positive integer"))?;
    *limit = Some(
        value
            .to_str()
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|&value| value > 0)
            .with_context(|| format!("{flag} needs a positive integer"))?,
    );
    *args = tail;
    Ok(())
}

#[cfg(all(windows, feature = "workspace", feature = "openrouter"))]
pub async fn workspace_chat(mut args: &[std::ffi::OsString]) -> Result<()> {
    use anyhow::{Context, bail};
    use optimal_workspace::{Workspace, WorkspaceGrant, WorkspacePrograms};
    use std::path::Path;

    let mut grant = WorkspaceGrant::default();
    if std::env::var_os("OPTIMAL_BATCHED_BACKUP_FLUSH")
        .is_some_and(|value| value == "1" || value.eq_ignore_ascii_case("true"))
    {
        grant.batched_backup_flush = true;
    }
    let mut limits = RunLimits::default();
    let mut show_tools = ToolOutput::default();
    let mut provider_id = optimal_providers::DEFAULT_PROVIDER;
    #[cfg(feature = "persistence")]
    let mut persistence = WorkspaceSession::default();
    #[cfg(feature = "service")]
    let mut reuse_service = false;
    #[cfg(feature = "service")]
    let mut instance = None;
    while let Some(flag) = args
        .first()
        .and_then(|arg| arg.to_str())
        .filter(|arg| arg.starts_with("--"))
    {
        args = &args[1..];
        match flag {
            #[cfg(feature = "service")]
            "--reuse-service" => reuse_service = true,
            #[cfg(feature = "service")]
            "--service-instance" => instance = Some(parse_value(&mut args, "a service instance")?),
            "--allow-write" => grant.allow_write = true,
            "--allow-shell" => grant.allow_shell = true,
            "--batched-backup-flush" => grant.batched_backup_flush = true,
            "--wall-time-seconds" => {
                let seconds = parse_value(&mut args, "a wall-time limit in seconds")?
                    .parse::<std::num::NonZeroU32>()
                    .context("--wall-time-seconds needs a positive integer")?;
                limits.wall_time = std::time::Duration::from_secs(u64::from(seconds.get()));
            }
            "--show-tools" => show_tools = ToolOutput::parse(&mut args)?,
            "--provider" => provider_id = parse_value(&mut args, "a provider ID")?,
            "--protect" => {
                let path = args
                    .first()
                    .and_then(|arg| arg.to_str())
                    .context("--protect needs a relative path")?;
                grant.protected_paths.push(path.into());
                args = &args[1..];
            }
            #[cfg(feature = "persistence")]
            "--approval-stdin" => persistence.approval_stdin = true,
            #[cfg(feature = "persistence")]
            "--db" => {
                persistence.database =
                    Some(args.first().context("--db needs a database path")?.into());
                args = &args[1..];
            }
            #[cfg(feature = "persistence")]
            "--session" | "--branch" => {
                let name = args
                    .first()
                    .and_then(|value| value.to_str())
                    .context("session and branch names must be Unicode")?;
                if flag == "--session" {
                    persistence.session = Some(name.into());
                } else {
                    persistence.branch = Some(name.into());
                }
                args = &args[1..];
            }
            #[cfg(feature = "persistence")]
            "--resume" => persistence.resume = true,
            "--" => break,
            _ => parse_token_option(flag, &mut args, &mut limits.tokens)?,
        }
    }
    limits.tokens.validate().map_err(anyhow::Error::msg)?;
    let (root, args) = args.split_first().context("a workspace path is required")?;
    #[cfg(feature = "persistence")]
    let resume = persistence.resume;
    #[cfg(not(feature = "persistence"))]
    let resume = false;
    let (model, prompt, follow_ups) = if resume {
        let [model] = args else {
            bail!("--resume takes only a workspace path and a model ID");
        };
        (
            model.to_str().context("model ID must be Unicode")?,
            None,
            Vec::new(),
        )
    } else {
        let (model, prompt, follow_ups) = chat_args(args)?;
        (model, Some(prompt), follow_ups)
    };
    #[cfg(feature = "service")]
    if reuse_service {
        anyhow::ensure!(
            persistence.database.is_none()
                && persistence.session.is_none()
                && persistence.branch.is_none()
                && !resume,
            "--reuse-service creates a fresh service session and cannot take --db, --session, --branch or --resume"
        );
        let workspace = std::fs::canonicalize(root)?
            .into_os_string()
            .into_string()
            .map_err(|_| anyhow::anyhow!("service workspace must be Unicode"))?;
        let configuration = optimal_runtime::protocol::desktop::SessionConfig {
            workspace,
            provider: provider_id.into(),
            model: model.into(),
            tokens: limits.tokens,
            reasoning: limits.reasoning,
            allow_write: grant.allow_write,
            allow_shell: grant.allow_shell,
            full_control: false,
            protected: grant.protected_paths,
        };
        return service_client::run(
            instance.unwrap_or(optimal_runtime::service::DEFAULT_INSTANCE),
            configuration,
            prompt.into_iter().chain(follow_ups).collect(),
            persistence.approval_stdin,
            show_tools,
            limits.wall_time,
        )
        .await;
    }
    #[cfg(feature = "service")]
    anyhow::ensure!(
        instance.is_none(),
        "--service-instance requires --reuse-service"
    );
    #[cfg(feature = "persistence")]
    let durable = persistence.database.is_some();
    #[cfg(not(feature = "persistence"))]
    let durable = false;
    #[cfg(feature = "persistence")]
    let expected_db = persistence
        .database
        .as_deref()
        .map(optimal_workspace::canonical_database_path);
    #[cfg(not(feature = "persistence"))]
    let expected_db: Option<std::path::PathBuf> = None;

    let root_path = Path::new(root).to_owned();
    let opening_grant = grant.clone();
    let opening_db = expected_db.clone();
    let opening = tokio::task::spawn_blocking(move || {
        let _timer = optimal_core::perf::WORKSPACE_NS.timer();
        let programs = if durable {
            WorkspacePrograms::discover(optimal_providers::credential_environment)
        } else {
            WorkspacePrograms::in_process(optimal_providers::credential_environment)
        };
        #[cfg(feature = "persistence")]
        {
            Workspace::open_for_database(&root_path, opening_grant, programs, opening_db.as_deref())
        }
        #[cfg(not(feature = "persistence"))]
        {
            let _ = opening_db;
            Workspace::open(&root_path, opening_grant, programs)
        }
    });
    let provider_fut = async {
        let _timer = optimal_core::perf::PROVIDER_NS.timer();
        optimal_providers::connect(provider_id, model).await
    };
    #[cfg(feature = "persistence")]
    let store_fut = persistence.open_store();
    #[cfg(not(feature = "persistence"))]
    let store_fut = async {
        Ok::<_, anyhow::Error>((
            Box::new(MemorySessionStore::default()) as Box<dyn SessionStore>,
            None::<std::path::PathBuf>,
        ))
    };

    let (store_res, workspace_res, provider_res) = tokio::join!(store_fut, opening, provider_fut);
    let (mut store, actual_db) = store_res?;
    let mut workspace = workspace_res??;
    if actual_db != expected_db
        && let Some(actual_path) = actual_db
    {
        grant.protect_database(Path::new(root), &actual_path)?;
        let root_path = Path::new(root).to_owned();
        workspace = tokio::task::spawn_blocking(move || {
            let programs = if durable {
                WorkspacePrograms::discover(optimal_providers::credential_environment)
            } else {
                WorkspacePrograms::in_process(optimal_providers::credential_environment)
            };
            Workspace::open(&root_path, grant, programs)
        })
        .await??;
    }
    let provider = provider_res?;
    run(
        provider.as_ref(),
        (model, limits),
        prompt,
        follow_ups,
        || workspace.start_run(),
        show_tools,
        store.as_mut(),
    )
    .await
}

#[cfg(all(
    windows,
    feature = "workspace",
    feature = "openrouter",
    feature = "persistence"
))]
#[derive(Default)]
struct WorkspaceSession {
    database: Option<std::path::PathBuf>,
    session: Option<String>,
    branch: Option<String>,
    resume: bool,
    approval_stdin: bool,
}

#[cfg(all(
    windows,
    feature = "workspace",
    feature = "openrouter",
    feature = "persistence"
))]
impl WorkspaceSession {
    async fn open_store(self) -> Result<(Box<dyn SessionStore>, Option<std::path::PathBuf>)> {
        match self.database {
            Some(path) => {
                let (db, store) = optimal_runtime::storage::sqlite::Database::open_and_attach(
                    path,
                    self.session.as_deref().unwrap_or("default"),
                    self.branch.as_deref().unwrap_or("main"),
                )
                .await?;
                let actual_path = db.path().to_owned();
                let boxed: Box<dyn SessionStore> = if self.approval_stdin {
                    Box::new(store.with_approval_input(approval_channel()?))
                } else {
                    Box::new(store)
                };
                Ok((boxed, Some(actual_path)))
            }
            None if self.approval_stdin => anyhow::bail!("--approval-stdin requires --db"),
            None if self.resume || self.session.is_some() || self.branch.is_some() => {
                anyhow::bail!("--resume, --session and --branch require --db")
            }
            None => Ok((Box::new(MemorySessionStore::default()), None)),
        }
    }
}

async fn run<T: ToolRegistry + ToolPolicy>(
    provider: &dyn ModelProvider,
    (model, limits): (&str, RunLimits),
    prompt: Option<String>,
    follow_ups: Vec<String>,
    start_tools: impl Fn() -> T,
    show_tools: ToolOutput,
    store: &mut dyn SessionStore,
) -> Result<()> {
    let durable = store.is_durable();
    let color = color_requested(
        io::stdout().is_terminal(),
        std::env::var_os("NO_COLOR").as_deref(),
    );
    #[cfg(all(
        windows,
        any(feature = "workspace", feature = "keychain", feature = "probes")
    ))]
    let _console = color.then(presentation::ConsoleColor::enable).flatten();
    #[cfg(all(
        windows,
        any(feature = "workspace", feature = "keychain", feature = "probes")
    ))]
    let color = color && _console.is_some();
    let tool_color = color && io::stderr().is_terminal();
    let terminal_approval = TerminalApproval::default();
    let (input, mut queue) = RunQueue::new();
    let mut follow_ups = follow_ups.into_iter();
    let cancellation = CancellationToken::new();
    let signal = cancellation.clone();
    let interrupt = tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            signal.cancel();
        }
    });
    let result = async {
        let mut prompt = prompt;
        loop {
            if let Some(follow_up) = follow_ups.next() {
                input.follow_ups.try_send(follow_up)?;
            }
            let mut report_output = Ok(());
            let mut wrote_text = false;
            let mut separate_text = false;
            let mut terminal = TerminalText::new(color);
            let mut write_text = |text: &str, separate: bool| {
                let mut stdout = io::stdout().lock();
                if separate {
                    terminal.finish(&mut stdout)?;
                    stdout.write_all(b"\n\n")?;
                }
                terminal.write(stdout, text)
            };
            let tools = start_tools();
            let instructions = tools.definitions().iter().any(|tool| tool.name == "edit_file").then(|| {
                [optimal_core::model::Message::text(optimal_core::model::Role::System,
                    "Use edit_file or revision-checked write_file to change existing files. Stop on file_in_use or recovery_required and report the blocker. Never delete and recreate a file to apply an edit.")]
            });
            let policy = CliPolicy {
                inner: &tools,
                terminal_approval: &terminal_approval,
            };
            let agent = Agent {
                provider,
                model,
                tools: &tools,
                policy: &policy,
                instructions: instructions.as_ref().map_or(&[], |messages| messages.as_slice()),
                limits: limits.clone(),
            };
            let report = agent
                .run(store, &mut queue, prompt, &cancellation, |event| {
                    if report_output.is_err() {
                        return;
                    }
                    report_output = match event {
                        RunEvent::TextDelta(text) if !durable => {
                            wrote_text = true;
                            write_text(text, std::mem::take(&mut separate_text))
                        }
                        RunEvent::State(RunState::WaitingForModel) if !durable && wrote_text => {
                            separate_text = true;
                            Ok(())
                        }
                        RunEvent::FinalMessage(message)
                            if durable || message.metadata.provider.is_none() =>
                        {
                            message.content.iter().try_for_each(|block| {
                                if let Content::Text { text } = block {
                                    write_text(text, !durable && wrote_text)?;
                                    wrote_text = true;
                                }
                                Ok(())
                            })
                        }
                        RunEvent::ApprovalRequested { id, call } => write_json(
                            io::stderr().lock(),
                            json!({ "approval_id": id, "operation": call }),
                        ),
                        RunEvent::ToolResult {
                            call_id,
                            name,
                            result,
                        } => {
                            show_tools.write(io::stderr().lock(), call_id, name, result, tool_color)
                        }
                        _ => Ok(()),
                    };
                    if report_output.is_err() {
                        cancellation.cancel();
                    }
                })
                .await;
            report_output?;
            terminal.finish(io::stdout().lock())?;
            if wrote_text {
                writeln!(io::stdout().lock())?;
            }
            report.result?;
            let Some(next) = queue.next_follow_up() else {
                break;
            };
            prompt = Some(next);
        }
        Ok(())
    }
    .await;
    interrupt.abort();
    result
}

struct CliPolicy<'a> {
    inner: &'a dyn ToolPolicy,
    terminal_approval: &'a TerminalApproval,
}

impl ToolPolicy for CliPolicy<'_> {
    fn authorize<'a>(&'a self, call: &'a ValidatedCall) -> BoxFuture<'a, Decision> {
        self.inner.authorize(call)
    }

    fn requires_approval(&self, call: &ValidatedCall) -> bool {
        self.inner.requires_approval(call)
    }

    fn approval_scope(&self) -> serde_json::Value {
        self.inner.approval_scope()
    }

    fn approve_ephemeral<'a>(&'a self, call: &'a ValidatedCall) -> BoxFuture<'a, Decision> {
        Box::pin(self.terminal_approval.ask(
            call,
            io::stdin().is_terminal() && io::stderr().is_terminal(),
        ))
    }
}

#[derive(Default)]
struct TerminalApproval {
    reading: Arc<AtomicBool>,
}

impl TerminalApproval {
    async fn ask(&self, call: &ValidatedCall, interactive: bool) -> Decision {
        if !interactive {
            let _ = writeln!(
                io::stderr().lock(),
                "Manual approval requires an interactive terminal or --db."
            );
            return Decision::Deny;
        }
        if self.reading.swap(true, Ordering::AcqRel) {
            return Decision::Deny;
        }
        let (reply, answer) = tokio::sync::oneshot::channel();
        let reading = Arc::clone(&self.reading);
        let operation = json!({ "operation": call });
        // A cancelled console read can stay blocked in Windows. A dedicated
        // thread lets the runtime shut down and binds the reply to this call.
        let worker = std::thread::Builder::new().spawn(move || {
            let decision = (|| {
                {
                    let mut stderr = io::stderr().lock();
                    write_json(&mut stderr, operation)?;
                    writeln!(stderr, "Type yes to approve this operation.")?;
                    stderr.flush()?;
                }
                let mut line = String::new();
                let count = io::stdin().read_line(&mut line)?;
                Ok::<_, io::Error>(terminal_decision(count, &line))
            })()
            .unwrap_or(Decision::Deny);
            reading.store(false, Ordering::Release);
            let _ = reply.send(decision);
        });
        if worker.is_err() {
            self.reading.store(false, Ordering::Release);
            return Decision::Deny;
        }
        answer.await.unwrap_or(Decision::Deny)
    }
}

fn terminal_decision(count: usize, line: &str) -> Decision {
    if count > 0 && line.trim().eq_ignore_ascii_case("yes") {
        Decision::Allow
    } else {
        Decision::Deny
    }
}

fn write_json(mut output: impl Write, value: impl serde::Serialize) -> io::Result<()> {
    use std::fmt::Write as _;
    let raw = serde_json::to_string(&value)?;
    let mut clean = String::with_capacity(raw.len());
    for character in raw.chars() {
        if character.is_control() {
            write!(clean, "\\u{:04x}", character as u32).expect("write string");
        } else {
            clean.push(character);
        }
    }
    writeln!(output, "{clean}")
}

#[cfg(feature = "persistence")]
pub async fn session_command(args: &[std::ffi::OsString]) -> Result<()> {
    use anyhow::{Context, bail};
    use optimal_runtime::storage::sqlite::Database;
    let (path, args) = args
        .split_first()
        .context("session commands require a database path")?;
    if let [verb, destination] = args
        && verb == "backup"
    {
        optimal_runtime::storage::sqlite::backup_database(path, destination).await?;
        println!("Database backup saved.");
        return Ok(());
    }
    let args = args
        .iter()
        .map(|arg| arg.to_str().context("session arguments must be Unicode"))
        .collect::<Result<Vec<_>>>()?;
    let db = Database::open_existing(path).await?;
    match args.as_slice() {
        ["pending"] => {
            for approval in db.pending().await? {
                write_json(io::stdout().lock(), approval)?;
            }
        }
        [verb @ ("approve" | "deny"), id] => {
            let decision = if *verb == "approve" {
                Decision::Allow
            } else {
                Decision::Deny
            };
            let id = id.parse()?;
            write_json(
                io::stdout().lock(),
                json!({ "id": id, "decision": db.resolve(id, decision).await? }),
            )?;
        }
        ["recover"] => db.recover().await?,
        ["fork", session, source, branch] => db.fork(session, source, branch).await?,
        ["replay", session] | ["replay", session, _] => {
            let after = args.get(2).map_or(Ok(0), |value| value.parse())?;
            for event in db.replay(session, after).await? {
                write_json(io::stdout().lock(), event)?;
            }
        }
        _ => bail!("Unknown session operation. See optimal --help."),
    }
    Ok(())
}

#[cfg(all(windows, feature = "keychain"))]
pub async fn credential_command(mut args: &[std::ffi::OsString]) -> Result<()> {
    use anyhow::{Context, bail};
    let command = parse_value(&mut args, "import, clear, or login")?;
    let mut provider = "openrouter";
    if !args.is_empty() {
        #[cfg(feature = "openrouter")]
        {
            anyhow::ensure!(
                parse_value(&mut args, "--provider")? == "--provider",
                "expected --provider"
            );
            provider = parse_value(&mut args, "a provider ID")?;
            anyhow::ensure!(args.is_empty(), "unexpected credentials option");
            optimal_providers::environment_names(provider)?;
        }
        #[cfg(not(feature = "openrouter"))]
        bail!("provider selection requires provider support");
    }
    match command {
        "import" => {
            #[cfg(feature = "openrouter")]
            let key = optimal_providers::import_environment_key(provider)?;
            #[cfg(not(feature = "openrouter"))]
            let key = std::env::var("OPENROUTER_API_KEY").ok();
            let key = zeroize::Zeroizing::new(
                key.context("set the provider API key environment variable before importing")?,
            );
            optimal_providers::credentials::store_provider(provider, &key)?;
        }
        "clear" => optimal_providers::credentials::clear_provider(provider)?,
        #[cfg(feature = "openrouter")]
        "login" if provider == "github-copilot" => {
            let flow = optimal_providers::copilot::start().await?;
            println!(
                "Open {} and enter {}.",
                flow.verification_url, flow.user_code
            );
            flow.finish().await?;
            println!("GitHub Copilot credentials saved.");
        }
        _ => bail!("Use credentials import, clear, or login --provider github-copilot."),
    }
    Ok(())
}

struct Arithmetic {
    definitions: Vec<ToolDefinition>,
}

impl Arithmetic {
    fn new() -> Self {
        Self {
            definitions: [
                ("multiply", "Multiply two signed integers"),
                ("add", "Add two signed integers"),
            ]
            .into_iter()
            .map(|(name, description)| ToolDefinition {
                name: name.into(),
                description: description.into(),
                fields: ["left", "right"]
                    .into_iter()
                    .map(|key| {
                        (
                            key.into(),
                            Field {
                                kind: FieldType::Integer,
                                required: true,
                            },
                        )
                    })
                    .collect(),
            })
            .collect(),
        }
    }
}

impl ToolRegistry for Arithmetic {
    fn definitions(&self) -> &[ToolDefinition] {
        &self.definitions
    }

    fn execute<'a>(
        &'a self,
        call: &'a ValidatedCall,
        _: &'a CancellationToken,
    ) -> BoxFuture<'a, ToolOutcome> {
        Box::pin(async move {
            let left = call.arguments()["left"].as_i64();
            let right = call.arguments()["right"].as_i64();
            let result = left.zip(right).and_then(|(left, right)| match call.name() {
                "multiply" => left.checked_mul(right),
                "add" => left.checked_add(right),
                _ => None,
            });
            match result {
                Some(value) => ToolOutcome::Success {
                    result: json!(value),
                },
                None => ToolOutcome::Failed {
                    message: "Result or operand exceeds the signed 64-bit integer range.".into(),
                    code: None,
                },
            }
        })
    }
}

impl ToolPolicy for Arithmetic {
    fn authorize<'a>(&'a self, call: &'a ValidatedCall) -> BoxFuture<'a, Decision> {
        Box::pin(async move {
            if matches!(call.name(), "multiply" | "add") {
                Decision::Allow
            } else {
                Decision::Deny
            }
        })
    }
}

struct DemoProvider(ModelCapabilities);

impl ModelProvider for DemoProvider {
    fn name(&self) -> &str {
        "demo"
    }

    fn capabilities(&self, model: &str) -> Option<&ModelCapabilities> {
        (model == self.0.id).then_some(&self.0)
    }

    fn stream<'a>(
        &'a self,
        request: ModelRequest<'a>,
        emit: &'a mut ModelSink<'_>,
    ) -> BoxFuture<'a, Result<FinishReason, ModelError>> {
        Box::pin(async move {
            let message = request
                .messages
                .last()
                .ok_or(ModelError::Request("empty demo context"))?;
            emit(ModelEvent::Started { request_id: None })?;
            if request.tools.is_empty() || request.tool_choice.is_some() {
                emit(ModelEvent::TextDelta(
                    "Six packs of four pencils plus three loose pencils makes 27 pencils.".into(),
                ))?;
                return Ok(FinishReason::Stop);
            }
            match message.content.as_slice() {
                [Content::Text { text }] if text == DEMO_PROMPT => {
                    demo_call(emit, "multiply-packs", "multiply", 6, 4)
                }
                [Content::ToolResult { call_id, result }] if call_id == "multiply-packs" => {
                    demo_call(emit, "add-loose", "add", demo_value(result)?, 3)
                }
                [Content::ToolResult { call_id, result }] if call_id == "add-loose" => {
                    emit(ModelEvent::TextDelta(format!(
                        "There are {} pencils.",
                        demo_value(result)?
                    )))?;
                    Ok(FinishReason::Stop)
                }
                _ => Err(ModelError::Request("unexpected demo context")),
            }
        })
    }
}

fn demo_value(result: &serde_json::Value) -> Result<i64, ModelError> {
    result["result"]
        .as_i64()
        .ok_or(ModelError::Protocol("demo tool failed"))
}

fn demo_call(
    emit: &mut ModelSink<'_>,
    id: &str,
    name: &str,
    left: i64,
    right: i64,
) -> Result<FinishReason, ModelError> {
    emit(ModelEvent::ToolCallStarted {
        index: 0,
        id: id.into(),
        name: name.into(),
    })?;
    emit(ModelEvent::ToolArgumentsDelta {
        index: 0,
        delta: format!("{{\"left\":{left},"),
    })?;
    emit(ModelEvent::ToolArgumentsDelta {
        index: 0,
        delta: format!("\"right\":{right}}}"),
    })?;
    Ok(FinishReason::ToolCalls)
}

#[cfg(test)]
mod approval_tests {
    use super::*;

    #[tokio::test]
    async fn approval_requires_a_terminal_and_an_explicit_answer() {
        let call: ValidatedCall =
            serde_json::from_value(json!({"id":"fixture","name":"write_file","arguments":{}}))
                .unwrap();
        assert_eq!(
            TerminalApproval::default().ask(&call, false).await,
            Decision::Deny
        );
        assert_eq!(terminal_decision(0, ""), Decision::Deny);
        assert_eq!(terminal_decision(3, "no\n"), Decision::Deny);
        assert_eq!(terminal_decision(2, "y\n"), Decision::Deny);
        assert_eq!(terminal_decision(5, "YES\r\n"), Decision::Allow);
    }
}
