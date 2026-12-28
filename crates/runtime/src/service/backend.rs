use crate::protocol::desktop::{Frame, SessionConfig};
use anyhow::{Context, Result, ensure};
use optimal_core::{
    model::{
        BoxFuture, Content, FinishReason, ModelCapabilities, ModelError, ModelEvent, ModelProvider,
        ModelRequest, ModelSink, Role, ToolCall,
    },
    tools::{
        Decision, Field, FieldType, ToolDefinition, ToolOutcome, ToolPolicy, ToolRegistry,
        ValidatedCall,
    },
};
use std::{collections::BTreeMap, path::Path, time::Duration};
use tokio_util::sync::CancellationToken;

pub(super) const DEMO_MODEL: &str = "optimal/demo";
pub const DEMO_ANSWER: &str =
    "The service is connected.\n\nThe transcript can be replayed exactly once.";

pub(super) trait Tools: ToolPolicy + ToolRegistry {}
impl<T: ToolPolicy + ToolRegistry> Tools for T {}

fn validate_grants(config: &SessionConfig) -> Result<()> {
    if config.workspace.is_empty() {
        ensure!(
            !config.allow_write && !config.allow_shell,
            "select a workspace before changing its grants"
        );
    } else {
        ensure!(
            !config.full_control || (config.allow_write && config.allow_shell),
            "project full control requires writes and shell access"
        );
    }
    Ok(())
}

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
        "enter a model ID"
    );
    ensure!(
        !demo || config.model == DEMO_MODEL,
        "the offline service uses optimal/demo"
    );
    if !demo {
        optimal_providers::environment_names(&config.provider)?;
    }
    ensure!(
        config.workspace.len() <= 4096,
        "workspace settings exceed their size limit"
    );
    #[cfg(all(unix, not(feature = "workspace")))]
    ensure!(
        config.workspace.is_empty(),
        "This build has no workspace support."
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
        #[cfg(all(unix, feature = "workspace"))]
        open_project(config, false).await?;
    }
    let _ = database;
    validate_grants(config)
}

#[cfg(all(unix, feature = "workspace"))]
async fn open_project(
    config: &SessionConfig,
    planning: bool,
) -> Result<optimal_workspace::Workspace> {
    ensure!(
        !config.allow_shell || config.allow_write,
        "Host commands require an editable project."
    );
    let full_control = config.full_control && !planning;
    let path = config.workspace.clone();
    let write = config.allow_write && !planning;
    let shell = config.allow_shell && !planning;
    tokio::task::spawn_blocking(move || {
        optimal_workspace::Workspace::open_with_permissions(Path::new(&path), write, shell)?
            .with_full_control(full_control)
    })
    .await?
}

pub(super) async fn tools(config: &SessionConfig, database: &Path) -> Result<Box<dyn Tools>> {
    Ok(tools_with_tracker(config, database, None, false, None)
        .await?
        .0)
}

#[cfg(feature = "workspace")]
pub(super) type Tracker = optimal_workspace::RunEditTracker;
#[cfg(not(feature = "workspace"))]
pub(super) type Tracker = ();

#[cfg(all(windows, feature = "workspace"))]
fn build_grant(
    config: &SessionConfig,
    _database: &Path,
) -> Result<optimal_workspace::WorkspaceGrant> {
    let grant = optimal_workspace::WorkspaceGrant {
        allow_write: config.allow_write,
        allow_shell: config.allow_shell,
        full_control: config.full_control,
        batched_backup_flush: false,
        ..Default::default()
    };
    Ok(grant)
}

#[cfg(all(windows, feature = "workspace"))]
pub(super) type BaselineRecorderOpt =
    Option<std::sync::Arc<dyn optimal_workspace::BaselineRecorder>>;
#[cfg(not(all(windows, feature = "workspace")))]
pub(super) type BaselineRecorderOpt = Option<()>;

#[cfg(feature = "workspace")]
pub(super) type ProcessRegistryOpt = Option<optimal_workspace::ProcessRegistry>;
#[cfg(not(feature = "workspace"))]
pub(super) type ProcessRegistryOpt = Option<()>;

pub(super) async fn tools_with_tracker(
    config: &SessionConfig,
    database: &Path,
    recorder: BaselineRecorderOpt,
    planning: bool,
    processes: ProcessRegistryOpt,
) -> Result<(Box<dyn Tools>, Option<Tracker>)> {
    validate_grants(config)?;
    if config.workspace.is_empty() {
        return Ok((Box::new(Empty), None));
    }
    #[cfg(all(windows, feature = "workspace"))]
    {
        use optimal_workspace::{Workspace, WorkspacePrograms};
        let (config, database) = (config.clone(), database.to_owned());
        let run = tokio::task::spawn_blocking(move || {
            let grant = build_grant(&config, &database)?;
            let root = Path::new(&config.workspace);
            let programs = WorkspacePrograms::discover(optimal_providers::credential_environment);
            let workspace = Workspace::open_with_processes(
                root,
                grant,
                programs,
                planning,
                processes.unwrap_or_default(),
            )?;
            let mut run = workspace.start_run();
            if let Some(recorder) = recorder {
                run = run.with_baseline_recorder(recorder);
            }
            Ok::<_, anyhow::Error>(run)
        })
        .await??;
        let tracker = run.tracker();
        Ok((Box::new(run), Some(tracker)))
    }
    #[cfg(all(unix, feature = "workspace"))]
    {
        let _ = (database, recorder);
        let workspace = open_project(config, planning)
            .await?
            .with_processes(processes.unwrap_or_default());
        let tracker = workspace.tracker();
        Ok((Box::new(workspace), tracker))
    }
    #[cfg(not(all(any(windows, unix), feature = "workspace")))]
    {
        let _ = (database, recorder, planning, processes);
        anyhow::bail!("This build has no workspace support.")
    }
}

#[cfg(all(windows, feature = "workspace"))]
fn to_cascade_entries(
    items: &[crate::storage::sqlite::CascadeRestoreItem],
) -> Vec<optimal_workspace::CascadeRestoreEntry> {
    items
        .iter()
        .map(|item| optimal_workspace::CascadeRestoreEntry {
            path: item.path.clone(),
            expected_current_sha256: item.expected_current_sha256.clone(),
            target_baseline: item.target_baseline.clone(),
            snapshot_omitted: item.snapshot_omitted,
        })
        .collect()
}

#[cfg(all(unix, feature = "workspace"))]
async fn unix_undo(
    config: &SessionConfig,
    items: &[crate::storage::sqlite::CascadeRestoreItem],
    preview: bool,
) -> Result<Vec<crate::protocol::desktop::UndoConflict>> {
    ensure!(
        config.allow_write,
        "Enable Ask before edits to undo changes."
    );
    let workspace = open_project(config, false).await?;
    let entries = items
        .iter()
        .map(|item| optimal_workspace::CascadeRestoreEntry {
            path: item.path.clone(),
            expected_current_sha256: item.expected_current_sha256.clone(),
            target_baseline: item.target_baseline.clone(),
            snapshot_omitted: item.snapshot_omitted,
            root: item.unix_root.clone().unwrap_or_default(),
            mode: item.unix_mode.unwrap_or(0),
        })
        .collect();
    let conflicts = tokio::task::spawn_blocking(move || workspace.undo(entries, preview)).await??;
    Ok(conflicts
        .into_iter()
        .map(|c| crate::protocol::desktop::UndoConflict {
            path: c.path,
            reason: c.reason,
        })
        .collect())
}

pub(super) async fn preview_undo_run(
    config: &SessionConfig,
    database: &Path,
    items: &[crate::storage::sqlite::CascadeRestoreItem],
) -> Result<Vec<crate::protocol::desktop::UndoConflict>> {
    ensure!(
        !config.workspace.is_empty(),
        "This session has no workspace."
    );
    #[cfg(all(windows, feature = "workspace"))]
    {
        let grant = build_grant(config, database)?;
        let entries = to_cascade_entries(items);
        let conflicts = optimal_workspace::preview_undo_conflicts(
            config.workspace.clone().into(),
            grant,
            entries,
        )
        .await?;
        Ok(conflicts
            .into_iter()
            .map(|c| crate::protocol::desktop::UndoConflict {
                path: c.path,
                reason: c.reason,
            })
            .collect())
    }
    #[cfg(all(unix, feature = "workspace"))]
    {
        let _ = database;
        unix_undo(config, items, true).await
    }
    #[cfg(not(feature = "workspace"))]
    {
        let _ = (database, items);
        anyhow::bail!("This build has no workspace undo support.")
    }
}

pub(super) async fn undo_run(
    config: &SessionConfig,
    database: &Path,
    items: &[crate::storage::sqlite::CascadeRestoreItem],
) -> Result<()> {
    ensure!(
        !config.workspace.is_empty(),
        "This session has no workspace."
    );
    #[cfg(all(windows, feature = "workspace"))]
    {
        let grant = build_grant(config, database)?;
        let entries = to_cascade_entries(items);
        optimal_workspace::execute_cascade_undo(config.workspace.clone().into(), grant, entries)
            .await
    }
    #[cfg(all(unix, feature = "workspace"))]
    {
        let _ = database;
        let conflicts = unix_undo(config, items, false).await?;
        if let Some(first) = conflicts.first() {
            anyhow::bail!("Cannot undo '{}': {}", first.path, first.reason);
        }
        Ok(())
    }
    #[cfg(not(feature = "workspace"))]
    {
        let _ = (database, items);
        anyhow::bail!("This build has no workspace undo support.")
    }
}

pub(super) async fn provider(demo: bool, id: &str, model: &str) -> Result<Box<dyn ModelProvider>> {
    if demo {
        return Ok(Box::new(Demo::new()));
    }
    optimal_providers::connect(id, model).await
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
    ensure!(
        !call.targets_dotenv(),
        "Protected files require a separate chat approval."
    );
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

pub(super) async fn settings(demo: bool, load_models: bool, provider: &str) -> Result<Frame> {
    let (saved_key, environment_key, store_unavailable) = if demo {
        (false, false, false)
    } else {
        let status = optimal_providers::provider_credentials(provider).await?;
        (status.saved, status.environment, status.unavailable)
    };
    let mut reasoning_models = BTreeMap::new();
    let mut context_windows = BTreeMap::new();
    let mut model_info = BTreeMap::new();
    let models = if demo {
        if let Some(window) = Demo::new().0.context_tokens {
            context_windows.insert(DEMO_MODEL.into(), window);
        }
        model_info.insert(
            DEMO_MODEL.into(),
            optimal_providers::ModelDisplayInfo {
                name: "Demo".into(),
                free: true,
            },
        );
        vec![DEMO_MODEL.into()]
    } else if load_models {
        if let Ok(meta) = optimal_providers::chat_model_metadata(provider) {
            model_info = meta;
        }
        optimal_providers::models(provider)
            .await?
            .into_iter()
            .map(|model| {
                if let Some(reasoning) = &model.reasoning {
                    reasoning_models.insert(model.id.clone(), reasoning.clone());
                }
                if let Some(window) = model.context_tokens {
                    context_windows.insert(model.id.clone(), window);
                }
                model.id
            })
            .collect()
    } else {
        Vec::new()
    };
    Ok(Frame::Settings {
        saved_key,
        environment_key,
        store_unavailable,
        models,
        reasoning_models,
        context_windows,
        model_info,
    })
}

pub(super) fn with_harness_tools(
    existing: Box<dyn Tools>,
    planning: bool,
    revision: Option<String>,
) -> Box<dyn Tools> {
    let mut definitions = existing.definitions().to_vec();
    if planning {
        definitions.retain(|tool| optimal_core::planning::plan_tool_allowed(&tool.name));
        if revision.is_none() {
            definitions.push(optimal_core::planning::discussion_definition());
        }
    }
    definitions.push(optimal_core::questions::definition());
    if !definitions
        .iter()
        .any(|tool| tool.name == optimal_core::planning::MANAGE_TASKS_TOOL)
    {
        definitions.push(optimal_core::planning::manage_tasks_definition());
    }
    if planning
        && !definitions
            .iter()
            .any(|tool| tool.name == optimal_core::planning::SUBMIT_PLAN_TOOL)
    {
        definitions.push(optimal_core::planning::submit_plan_definition());
    }
    Box::new(HarnessTools {
        existing,
        definitions,
        planning,
        revision,
    })
}

struct HarnessTools {
    existing: Box<dyn Tools>,
    definitions: Vec<ToolDefinition>,
    planning: bool,
    revision: Option<String>,
}

impl ToolPolicy for HarnessTools {
    fn unoffered_tool(&self, name: &str) -> optimal_core::tools::ToolError {
        if self.planning && !optimal_core::planning::plan_tool_allowed(name) {
            optimal_core::tools::ToolError::PlanShellRestricted
        } else {
            self.existing.unoffered_tool(name)
        }
    }
    fn authorize<'a>(&'a self, call: &'a ValidatedCall) -> BoxFuture<'a, Decision> {
        if self.planning && !optimal_core::planning::plan_tool_allowed(call.name()) {
            return Box::pin(async { Decision::Deny });
        }
        if matches!(
            call.name(),
            optimal_core::planning::MANAGE_TASKS_TOOL | optimal_core::planning::SUBMIT_PLAN_TOOL
        ) {
            Box::pin(async { Decision::Allow })
        } else {
            self.existing.authorize(call)
        }
    }

    fn approval_scope(&self) -> serde_json::Value {
        let mut scope = self.existing.approval_scope();
        if self.planning {
            scope["question_plan_mode"] = true.into();
            if let Some(id) = &self.revision {
                scope["revision_plan_id"] = id.clone().into()
            }
        }
        scope
    }

    fn requires_approval(&self, call: &ValidatedCall) -> bool {
        !matches!(
            call.name(),
            optimal_core::planning::MANAGE_TASKS_TOOL | optimal_core::planning::SUBMIT_PLAN_TOOL
        ) && self.existing.requires_approval(call)
    }
}

impl ToolRegistry for HarnessTools {
    fn project_instructions(
        &self,
        task: &[optimal_core::model::Message],
    ) -> optimal_core::model::BoxFuture<'static, Vec<optimal_core::tools::ProjectInstruction>> {
        self.existing.project_instructions(task)
    }

    fn exclusive_path_key(&self, call: &ValidatedCall) -> Option<String> {
        self.existing.exclusive_path_key(call)
    }

    fn mutation_path_keys(&self, call: &ValidatedCall) -> Vec<String> {
        self.existing.mutation_path_keys(call)
    }

    fn definitions(&self) -> &[ToolDefinition] {
        &self.definitions
    }

    fn supports_parallel(&self, call: &ValidatedCall) -> bool {
        !matches!(
            call.name(),
            optimal_core::planning::MANAGE_TASKS_TOOL | optimal_core::planning::SUBMIT_PLAN_TOOL
        ) && self.existing.supports_parallel(call)
    }

    fn execute<'a>(
        &'a self,
        call: &'a ValidatedCall,
        cancellation: &'a CancellationToken,
    ) -> BoxFuture<'a, ToolOutcome> {
        if self.planning && !optimal_core::planning::plan_tool_allowed(call.name()) {
            return Box::pin(async { ToolOutcome::Denied });
        }
        self.existing.execute(call, cancellation)
    }

    fn execute_batch_edits<'a>(
        &'a self,
        calls: &'a [ValidatedCall],
        cancellation: &'a CancellationToken,
    ) -> Option<BoxFuture<'a, Vec<ToolOutcome>>> {
        if self.planning
            && calls
                .iter()
                .any(|call| !optimal_core::planning::plan_tool_allowed(call.name()))
        {
            return None;
        }
        self.existing.execute_batch_edits(calls, cancellation)
    }

    fn finish_run(&self) -> BoxFuture<'_, ()> {
        self.existing.finish_run()
    }

    fn awaits_cancellation(&self) -> bool {
        self.existing.awaits_cancellation()
    }
}

struct Empty;

pub(super) fn with_media_tools(
    existing: Box<dyn Tools>,
    config: &SessionConfig,
    database: crate::storage::sqlite::Database,
    demo: bool,
) -> Result<Box<dyn Tools>> {
    if demo {
        return Ok(existing);
    }
    let entries = optimal_providers::entries(&config.provider)?;
    let mut definitions = existing.definitions().to_vec();
    let mut enabled = BTreeMap::new();
    for (name, kind, operation) in [
        (
            "generate_image",
            "image",
            optimal_providers::Operation::Image,
        ),
        (
            "generate_video",
            "video",
            optimal_providers::Operation::Video,
        ),
    ] {
        if entries
            .iter()
            .any(|model| model.operation == kind && model.available)
        {
            definitions.push(ToolDefinition {
                name: name.into(),
                description: format!("Generate a {kind} when the user explicitly requests one. Use an available {kind} model on the current provider."),
                fields: ["model", "prompt"].into_iter().map(|name| {
                    (name.into(), Field { kind: FieldType::String, required: true })
                }).collect(),
            });
            enabled.insert(name, operation);
        }
    }
    if enabled.is_empty() {
        return Ok(existing);
    }
    Ok(Box::new(MediaTools {
        existing,
        provider: config.provider.clone(),
        enabled,
        definitions,
        database,
    }))
}

struct MediaTools {
    existing: Box<dyn Tools>,
    provider: String,
    enabled: BTreeMap<&'static str, optimal_providers::Operation>,
    definitions: Vec<ToolDefinition>,
    database: crate::storage::sqlite::Database,
}

impl ToolPolicy for MediaTools {
    fn authorize<'a>(&'a self, call: &'a ValidatedCall) -> BoxFuture<'a, Decision> {
        if self.enabled.contains_key(call.name()) {
            Box::pin(async { Decision::Allow })
        } else {
            self.existing.authorize(call)
        }
    }

    fn approval_scope(&self) -> serde_json::Value {
        self.existing.approval_scope()
    }

    fn requires_approval(&self, call: &ValidatedCall) -> bool {
        self.enabled.contains_key(call.name()) || self.existing.requires_approval(call)
    }
}

impl ToolRegistry for MediaTools {
    fn project_instructions(
        &self,
        task: &[optimal_core::model::Message],
    ) -> optimal_core::model::BoxFuture<'static, Vec<optimal_core::tools::ProjectInstruction>> {
        self.existing.project_instructions(task)
    }

    fn awaits_cancellation(&self) -> bool {
        self.existing.awaits_cancellation()
    }

    fn definitions(&self) -> &[ToolDefinition] {
        &self.definitions
    }

    fn supports_parallel(&self, call: &ValidatedCall) -> bool {
        !self.enabled.contains_key(call.name()) && self.existing.supports_parallel(call)
    }

    fn exclusive_path_key(&self, call: &ValidatedCall) -> Option<String> {
        self.existing.exclusive_path_key(call)
    }

    fn mutation_path_keys(&self, call: &ValidatedCall) -> Vec<String> {
        self.existing.mutation_path_keys(call)
    }

    fn execute_batch_edits<'a>(
        &'a self,
        calls: &'a [ValidatedCall],
        cancellation: &'a CancellationToken,
    ) -> Option<BoxFuture<'a, Vec<ToolOutcome>>> {
        if calls
            .iter()
            .any(|call| self.enabled.contains_key(call.name()))
        {
            return None;
        }
        self.existing.execute_batch_edits(calls, cancellation)
    }

    fn execute<'a>(
        &'a self,
        call: &'a ValidatedCall,
        cancellation: &'a CancellationToken,
    ) -> BoxFuture<'a, ToolOutcome> {
        let Some(operation) = self.enabled.get(call.name()).copied() else {
            return self.existing.execute(call, cancellation);
        };
        Box::pin(async move {
            let model = call.arguments()["model"].as_str().expect("validated model");
            let prompt = call.arguments()["prompt"]
                .as_str()
                .expect("validated prompt");
            let result = tokio::select! {
                biased;
                () = cancellation.cancelled() => return ToolOutcome::OutcomeUnknown,
                result = async {
                    if operation == optimal_providers::Operation::Image {
                        let bytes = optimal_providers::generate_image(&self.provider, model, prompt).await?;
                        let digest = self.database.store_artifact(bytes).await?;
                        Ok(serde_json::json!({"type":"generated_image","artifact":digest}))
                    } else {
                        let result = optimal_providers::run_operation(
                            &self.provider, model, operation, serde_json::json!({"prompt":prompt}), None, None,
                        ).await?;
                        if let optimal_providers::OperationResult::Job { job } = &result {
                            self.database.record_provider_job(job.clone()).await?;
                        }
                        Ok::<_, anyhow::Error>(serde_json::to_value(result)?)
                    }
                } => result,
            };
            match result {
                Ok(result) => ToolOutcome::Success { result },
                Err(error) => ToolOutcome::Failed {
                    message: error.to_string(),
                    code: Some(optimal_core::tools::ToolFailureCode::ScopeUnavailable),
                },
            }
        })
    }

    fn finish_run(&self) -> BoxFuture<'_, ()> {
        self.existing.finish_run()
    }
}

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
            if request.tools.iter().any(|tool|tool.name==optimal_core::subagent::TOOL)
                && request.messages.last().is_some_and(|msg|msg.role==Role::User
                    && matches!(msg.content.as_slice(),[Content::Text {text}] if text=="Delegate the demo file")) {
                emit(ModelEvent::ToolCallStarted {index:0,id:"demo-delegate".into(),name:"subagent".into()})?;
                emit(ModelEvent::ToolArgumentsDelta {index:0,delta:serde_json::json!({
                    "action":"message","agent":"writer","message":"Write the demo file"
                }).to_string()})?;
                return Ok(FinishReason::ToolCalls);
            }
            #[cfg(test)]
            if request.messages.last().is_some_and(|message| {
                message.role == Role::User
                    && matches!(message.content.as_slice(),
                    [Content::Text { text }] if text == "Exercise native clarification")
            }) {
                emit(ModelEvent::ToolCallStarted {
                    index: 0,
                    id: "task-sibling".into(),
                    name: "manage_tasks".into(),
                })?;
                emit(ModelEvent::ToolArgumentsDelta { index: 0, delta:
                    r#"{"action":"create","tasks":[{"description":"Gather clarification","status":"completed"}]}"#.into() })?;
                emit(ModelEvent::ToolCallStarted {
                    index: 1,
                    id: "clarification-fixture".into(),
                    name: "ask_user".into(),
                })?;
                emit(ModelEvent::ToolArgumentsDelta { index: 1, delta: r#"{
                    "questions":[{"id":"goal","title":"What is the goal?","kind":"free_text","required":true},
                    {"id":"notes","title":"Any notes?","kind":"free_text","required":false}]
                }"#.into() })?;
                return Ok(FinishReason::ToolCalls);
            }
            #[cfg(all(test, feature = "workspace"))]
            if request.messages.iter().any(|m| {
                matches!(m.content.as_slice(),
                [Content::ToolResult { call_id, result }] if call_id == "clarification-fixture"
                    && result["result"]["answers"]["goal"]["text"] == "Write .env.synthetic")
            }) {
                emit(ModelEvent::ReasoningDelta("Synthetic reasoning".into()))?;
                emit(ModelEvent::TextDelta("Pending draft".into()))?;
                for (index, path) in [(0, "sibling.txt"), (1, ".env.synthetic")] {
                    emit(ModelEvent::ToolCallStarted {
                        index,
                        id: format!("fixture-{index}"),
                        name: "write_file".into(),
                    })?;
                    emit(ModelEvent::ToolArgumentsDelta {
                        index,
                        delta: serde_json::json!({"path":path, "content":"PRIVATE_TEST_VALUE"})
                            .to_string(),
                    })?;
                }
                return Ok(FinishReason::ToolCalls);
            }
            #[cfg(all(test, feature = "workspace"))]
            if request
                .tools
                .iter()
                .any(|tool| tool.name == "execute_command")
                && request.messages.last().is_some_and(|message| {
                    message.role == Role::User
                        && matches!(message.content.as_slice(),
                        [Content::Text { text }] if text == "Exercise shell alias persistence")
                })
            {
                emit(ModelEvent::ToolCallStarted {
                    index: 0,
                    id: "alias-test".into(),
                    name: "execute_command".into(),
                })?;
                emit(ModelEvent::ToolArgumentsDelta {
                    index: 0,
                    #[cfg(windows)]
                    delta: r#"{"shell":" CMD.exe ","command":"echo once>>alias-test.txt"}"#.into(),
                    #[cfg(unix)]
                    delta: r#"{"shell":" SH ","command":"echo once >> alias-test.txt"}"#.into(),
                })?;
                return Ok(FinishReason::ToolCalls);
            }
            #[cfg(all(test, feature = "workspace"))]
            if request.tools.iter().any(|tool| tool.name == "write_file")
                && request.messages.last().is_some_and(|message| {
                    message.role == Role::User
                        && matches!(message.content.as_slice(),
                        [Content::Text { text }] if text == "Exercise tool validation recovery")
                })
            {
                let received_error = |field: &str| {
                    request.messages.iter().any(|message| {
                        message.role == Role::System && message.content.iter().any(|part| {
                        matches!(part, Content::Text { text } if text.contains(field))
                    })
                    })
                };
                if received_error("unknown field `retry_field`") {
                    emit(ModelEvent::TextDelta(
                        "Recovered after two rejected writes.".into(),
                    ))?;
                    return Ok(FinishReason::Stop);
                }
                let (draft, arguments) = if received_error("unknown field `initial_field`") {
                    (
                        "Correction draft",
                        r#"{"path":"fixture.txt","content":"fixture","retry_field":false}"#,
                    )
                } else {
                    (
                        "Rejected draft",
                        r#"{"path":"fixture.txt","content":"fixture","initial_field":false}"#,
                    )
                };
                emit(ModelEvent::TextDelta(draft.into()))?;
                tokio::time::sleep(Duration::from_millis(400)).await;
                emit(ModelEvent::ToolCallStarted {
                    index: 0,
                    id: "invalid-demo-write".into(),
                    name: "write_file".into(),
                })?;
                emit(ModelEvent::ToolArgumentsDelta {
                    index: 0,
                    delta: arguments.into(),
                })?;
                return Ok(FinishReason::ToolCalls);
            }
            if request.tool_choice.is_none() && request.tools.iter().any(|tool| tool.name == "write_file")
                && request.messages.last().is_some_and(|msg| msg.role == Role::User
                    && matches!(msg.content.as_slice(), [Content::Text { text }] if text == "Write the demo file")) {
                emit(ModelEvent::ToolCallStarted { index: 0, id: "demo-write".into(), name: "write_file".into() })?;
                emit(ModelEvent::ToolArgumentsDelta { index: 0, delta:
                    serde_json::json!({"path":"optimal-demo.txt","content":"Written by the Optimal offline fixture.\n"}).to_string() })?;
                return Ok(FinishReason::ToolCalls);
            }
            if request
                .tools
                .iter()
                .any(|t| t.name == optimal_core::planning::SUBMIT_PLAN_TOOL)
            {
                emit(ModelEvent::ToolCallStarted {
                    index: 0,
                    id: "demo-plan".into(),
                    name: "submit_plan".into(),
                })?;
                emit(ModelEvent::ToolArgumentsDelta{index:0,delta:serde_json::json!({"title":"Demo file","content":"## Changes\nCreate the requested demo file.\n\n## Verification\nRead the file and check its contents."}).to_string()})?;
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
