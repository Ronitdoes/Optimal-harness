use crate::{
    model::{
        BoxFuture, Content, FinishReason, ModelCapabilities, ModelError, ModelEvent, ModelProvider,
        ModelRequest, ModelSink, Role, ToolCall,
    },
    protocol::desktop::{Frame, SessionConfig},
    tools::{Decision, ToolDefinition, ToolOutcome, ToolPolicy, ToolRegistry, ValidatedCall},
};
use anyhow::{Context, Result, ensure};
use std::{collections::BTreeMap, path::Path, time::Duration};
use tokio_util::sync::CancellationToken;

pub(super) const DEMO_MODEL: &str = "optimal/demo";
pub const DEMO_ANSWER: &str =
    "The service is connected.\n\nThe transcript can be replayed exactly once.";

pub(super) trait Tools: ToolPolicy + ToolRegistry {}
impl<T: ToolPolicy + ToolRegistry> Tools for T {}

pub(super) async fn validate(
    config: &mut SessionConfig,
    demo: bool,
    database: &Path,
) -> Result<()> {
    config.tokens.validate().map_err(anyhow::Error::msg)?;
    ensure!(
        !config.model.is_empty()
            && config.model.len() <= 256
            && !config.model.chars().any(char::is_control),
        "enter an OpenRouter model ID"
    );
    ensure!(
        !demo || config.model == DEMO_MODEL,
        "the offline service uses optimal/demo"
    );
    ensure!(
        config.workspace.len() <= 4096 && config.protected.len() <= 64,
        "workspace settings exceed their size limit"
    );
    if !config.workspace.is_empty() {
        let path = tokio::fs::canonicalize(&config.workspace)
            .await
            .context("the workspace directory was not found")?;
        ensure!(path.is_dir(), "select a workspace directory");
        config.workspace = path
            .into_os_string()
            .into_string()
            .map_err(|_| anyhow::anyhow!("the workspace directory must have a Unicode path"))?;
    }
    tools(config, database).await?;
    Ok(())
}

pub(super) async fn tools(config: &SessionConfig, database: &Path) -> Result<Box<dyn Tools>> {
    ensure!(
        !config.full_control || (config.allow_write && config.allow_shell),
        "full control requires writes and shell access"
    );
    if config.workspace.is_empty() {
        ensure!(
            !config.allow_write && !config.allow_shell && config.protected.is_empty(),
            "select a workspace before changing its grants"
        );
        return Ok(Box::new(Empty));
    }
    #[cfg(all(windows, feature = "workspace"))]
    {
        use crate::workspace::{Workspace, WorkspaceGrant, WorkspacePrograms};
        let (config, database) = (config.clone(), database.to_owned());
        let run = tokio::task::spawn_blocking(move || {
            let path = Path::new(&config.workspace);
            let mut grant = WorkspaceGrant {
                allow_write: config.allow_write,
                allow_shell: config.allow_shell,
                full_control: config.full_control,
                protected_paths: config.protected,
            };
            grant.protect_database(path, &database)?;
            Ok::<_, anyhow::Error>(
                Workspace::open(path, grant, WorkspacePrograms::discover())?.start_run(),
            )
        })
        .await??;
        Ok(Box::new(run))
    }
    #[cfg(not(all(windows, feature = "workspace")))]
    {
        let _ = database;
        anyhow::bail!("workspace tools require the Windows workspace backend")
    }
}

pub(super) async fn provider(demo: bool) -> Result<Box<dyn ModelProvider>> {
    if demo {
        return Ok(Box::new(Demo::new()));
    }
    Ok(Box::new(
        crate::openrouter::OpenRouter::connect_configured().await?,
    ))
}

pub(super) async fn workspace_view(
    config: &SessionConfig,
    database: &Path,
    path: String,
    start_line: Option<usize>,
) -> Result<Frame> {
    ensure!(
        !config.workspace.is_empty(),
        "This session has no workspace."
    );
    let tools = tools(config, database).await?;
    let (name, arguments) = match start_line {
        Some(line) => (
            "read_file",
            serde_json::json!({ "path": path, "start_line": line, "max_lines": 160 }),
        ),
        None => ("list_files", serde_json::json!({ "path": path })),
    };
    let call = tools
        .definitions()
        .iter()
        .find(|definition| definition.name == name)
        .context("Workspace browsing is unavailable.")?
        .validate(&ToolCall {
            id: "desktop-preview".into(),
            name: name.into(),
            arguments: arguments.to_string(),
        })?;
    match tools.execute(&call, &CancellationToken::new()).await {
        ToolOutcome::Success { mut result } => {
            result["type"] = if start_line.is_some() {
                "workspace_file".into()
            } else {
                "workspace_directory".into()
            };
            Ok(serde_json::from_value(result)?)
        }
        ToolOutcome::Failed { message, .. } => anyhow::bail!("{message}"),
        _ => anyhow::bail!("This path is unavailable in the workspace."),
    }
}

pub(super) async fn settings(demo: bool, load_models: bool) -> Result<Frame> {
    #[cfg(windows)]
    let saved_key = crate::credentials::load_openrouter()?.is_some();
    #[cfg(not(windows))]
    let saved_key = false;
    let environment_key = std::env::var_os("OPENROUTER_API_KEY").is_some();
    let mut reasoning_models = BTreeMap::new();
    let mut context_windows = BTreeMap::new();
    let models = if demo {
        if let Some(window) = Demo::new().0.context_tokens {
            context_windows.insert(DEMO_MODEL.into(), window);
        }
        vec![DEMO_MODEL.into()]
    } else if load_models && (saved_key || environment_key) {
        crate::openrouter::OpenRouter::connect_configured()
            .await?
            .models()
            .take(2048)
            .map(|model| {
                if let Some(reasoning) = &model.reasoning {
                    reasoning_models.insert(model.id.clone(), reasoning.clone());
                }
                if let Some(window) = model.context_tokens {
                    context_windows.insert(model.id.clone(), window);
                }
                model.id.clone()
            })
            .collect()
    } else {
        Vec::new()
    };
    Ok(Frame::Settings {
        saved_key,
        environment_key,
        models,
        reasoning_models,
        context_windows,
    })
}

struct Empty;
impl ToolRegistry for Empty {
    fn definitions(&self) -> &[ToolDefinition] {
        &[]
    }
    fn execute<'a>(
        &'a self,
        _: &'a ValidatedCall,
        _: &'a CancellationToken,
    ) -> BoxFuture<'a, ToolOutcome> {
        Box::pin(async { ToolOutcome::Denied })
    }
}
impl ToolPolicy for Empty {
    fn authorize<'a>(&'a self, _: &'a ValidatedCall) -> BoxFuture<'a, Decision> {
        Box::pin(async { Decision::Deny })
    }
}

struct Demo(ModelCapabilities);
impl Demo {
    fn new() -> Self {
        Self(ModelCapabilities {
            id: DEMO_MODEL.into(),
            supports_tools: true,
            supports_reasoning: false,
            reasoning: None,
            input_modalities: vec!["text".into()],
            output_modalities: vec!["text".into()],
            context_tokens: Some(200_000),
            max_input_tokens: None,
            max_output_tokens: None,
        })
    }
}

impl ModelProvider for Demo {
    fn name(&self) -> &str {
        "offline"
    }
    fn capabilities(&self, model: &str) -> Option<&ModelCapabilities> {
        (model == DEMO_MODEL).then_some(&self.0)
    }
    fn stream<'a>(
        &'a self,
        request: ModelRequest<'a>,
        emit: &'a mut ModelSink<'_>,
    ) -> BoxFuture<'a, std::result::Result<FinishReason, ModelError>> {
        Box::pin(async move {
            emit(ModelEvent::Started { request_id: None })?;
            if request.tool_choice.is_none() && request.tools.iter().any(|tool| tool.name == "write_file")
                && request.messages.last().is_some_and(|msg| msg.role == Role::User
                    && matches!(msg.content.as_slice(), [Content::Text { text }] if text == "Write the demo file")) {
                emit(ModelEvent::ToolCallStarted { index: 0, id: "demo-write".into(), name: "write_file".into() })?;
                emit(ModelEvent::ToolArgumentsDelta { index: 0, delta:
                    serde_json::json!({"path":"optimal-demo.txt","content":"Written by the Optimal offline fixture.\n"}).to_string() })?;
                return Ok(FinishReason::ToolCalls);
            }
            for word in DEMO_ANSWER.split_inclusive(' ') {
                tokio::time::sleep(Duration::from_millis(95)).await;
                emit(ModelEvent::TextDelta(word.into()))?;
            }
            Ok(FinishReason::Stop)
        })
    }
}
