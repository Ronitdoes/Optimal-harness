use anyhow::Result;
#[cfg(feature = "openrouter")]
use optimal::session::MemorySessionStore;
use optimal::{
    agent::{Agent, RunEvent, RunLimits, RunQueue, RunState},
    model::{
        BoxFuture, Content, FinishReason, ModelCapabilities, ModelError, ModelEvent, ModelProvider,
        ModelRequest, ModelSink, TokenLimits,
    },
    session::SessionStore,
    tools::{
        Decision, Field, FieldType, ToolDefinition, ToolOutcome, ToolPolicy, ToolRegistry,
        ValidatedCall,
    },
};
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
        (DEMO_MODEL, TokenLimits::default()),
        Some(DEMO_PROMPT.into()),
        Vec::new(),
        Arithmetic::new,
        false,
        store,
    )
    .await
}

#[cfg(feature = "openrouter")]
async fn openrouter() -> Result<optimal::openrouter::OpenRouter> {
    optimal::openrouter::OpenRouter::connect_configured().await
}

#[cfg(feature = "openrouter")]
pub async fn models() -> Result<()> {
    let provider = openrouter().await?;
    println!(
        "{}",
        serde_json::to_string_pretty(&provider.models().collect::<Vec<_>>())?
    );
    Ok(())
}

#[cfg(feature = "openrouter")]
pub async fn chat(args: &[std::ffi::OsString]) -> Result<()> {
    let mut args = args;
    let mut limits = TokenLimits::default();
    while let Some(flag) = args
        .first()
        .and_then(|arg| arg.to_str())
        .filter(|arg| arg.starts_with("--"))
    {
        args = &args[1..];
        if flag == "--" {
            break;
        }
        parse_token_option(flag, &mut args, &mut limits)?;
    }
    limits.validate().map_err(anyhow::Error::msg)?;
    let (model, prompt, follow_ups) = chat_args(args)?;
    let provider = openrouter().await?;
    run(
        &provider,
        (model, limits),
        Some(prompt),
        follow_ups,
        Arithmetic::new,
        false,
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
    use optimal::workspace::{Workspace, WorkspaceGrant, WorkspacePrograms};
    use std::path::Path;

    let mut grant = WorkspaceGrant::default();
    let mut limits = TokenLimits::default();
    #[cfg(feature = "persistence")]
    let mut persistence = WorkspaceSession::default();
    while let Some(flag) = args
        .first()
        .and_then(|arg| arg.to_str())
        .filter(|arg| arg.starts_with("--"))
    {
        args = &args[1..];
        match flag {
            "--allow-write" => grant.allow_write = true,
            "--allow-shell" => grant.allow_shell = true,
            "--protect" => {
                let path = args
                    .first()
                    .and_then(|arg| arg.to_str())
                    .context("--protect needs a relative path")?;
                grant.protected_paths.push(path.into());
                args = &args[1..];
            }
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
            _ => parse_token_option(flag, &mut args, &mut limits)?,
        }
    }
    limits.validate().map_err(anyhow::Error::msg)?;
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
    #[cfg(feature = "persistence")]
    let mut store = persistence.open(Path::new(root), &mut grant).await?;
    #[cfg(not(feature = "persistence"))]
    let mut store: Box<dyn SessionStore> = Box::new(MemorySessionStore::default());
    let workspace = Workspace::open(Path::new(root), grant, WorkspacePrograms::discover())?;
    let provider = openrouter().await?;
    run(
        &provider,
        (model, limits),
        prompt,
        follow_ups,
        || workspace.start_run(),
        true,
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
}

#[cfg(all(
    windows,
    feature = "workspace",
    feature = "openrouter",
    feature = "persistence"
))]
impl WorkspaceSession {
    async fn open(
        self,
        root: &std::path::Path,
        grant: &mut optimal::workspace::WorkspaceGrant,
    ) -> Result<Box<dyn SessionStore>> {
        match self.database {
            Some(path) => {
                let db = optimal::session::sqlite::Database::open(path).await?;
                grant.protect_database(root, db.path())?;
                Ok(Box::new(
                    db.attach(
                        self.session.as_deref().unwrap_or("default"),
                        self.branch.as_deref().unwrap_or("main"),
                    )
                    .await?,
                ))
            }
            None if self.resume || self.session.is_some() || self.branch.is_some() => {
                anyhow::bail!("--resume, --session and --branch require --db")
            }
            None => Ok(Box::new(MemorySessionStore::default())),
        }
    }
}

async fn run<T: ToolRegistry + ToolPolicy>(
    provider: &dyn ModelProvider,
    (model, tokens): (&str, TokenLimits),
    prompt: Option<String>,
    follow_ups: Vec<String>,
    start_tools: impl Fn() -> T,
    show_tools: bool,
    store: &mut dyn SessionStore,
) -> Result<()> {
    let durable = store.is_durable();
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
            let tools = start_tools();
            let policy = CliPolicy {
                inner: &tools,
                terminal_approval: &terminal_approval,
            };
            let agent = Agent {
                provider,
                model,
                tools: &tools,
                policy: &policy,
                instructions: &[],
                limits: RunLimits {
                    tokens: tokens.clone(),
                    ..RunLimits::default()
                },
            };
            let report = agent
                .run(store, &mut queue, prompt, &cancellation, |event| {
                    if report_output.is_err() {
                        return;
                    }
                    report_output = match event {
                        RunEvent::TextDelta(text) if !durable => {
                            wrote_text = true;
                            if std::mem::take(&mut separate_text) {
                                write_text("\n\n").and_then(|()| write_text(text))
                            } else {
                                write_text(text)
                            }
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
                                    if !durable && wrote_text {
                                        write_text("\n\n")?;
                                    }
                                    wrote_text = true;
                                    write_text(text)?;
                                }
                                Ok(())
                            })
                        }
                        RunEvent::ApprovalRequested { id, call } => write_json(
                            io::stderr().lock(),
                            json!({ "approval_id": id, "operation": call }),
                        ),
                        RunEvent::ToolResult { call_id, result } if show_tools => write_json(
                            io::stderr().lock(),
                            json!({ "call_id": call_id, "outcome": result }),
                        ),
                        _ => Ok(()),
                    };
                    if report_output.is_err() {
                        cancellation.cancel();
                    }
                })
                .await;
            report_output?;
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
    use optimal::session::sqlite::Database;
    let (path, args) = args
        .split_first()
        .context("session commands require a database path")?;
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
pub fn credential_command(command: Option<&str>) -> Result<()> {
    use anyhow::{Context, bail};
    use optimal::credentials::{clear_openrouter, store_openrouter};
    match command {
        Some("import") => {
            let key = zeroize::Zeroizing::new(
                std::env::var("OPENROUTER_API_KEY")
                    .context("set OPENROUTER_API_KEY in this process before importing")?,
            );
            store_openrouter(&key)?;
        }
        Some("clear") => clear_openrouter()?,
        _ => bail!("Use optimal credentials import or optimal credentials clear."),
    }
    Ok(())
}

fn write_text(text: &str) -> io::Result<()> {
    let text: String = text
        .chars()
        .filter(|character| !character.is_control() || matches!(character, '\n' | '\t'))
        .collect();
    let mut out = io::stdout().lock();
    out.write_all(text.as_bytes())?;
    out.flush()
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
