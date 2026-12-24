use super::backend::Tools;
use optimal_core::{
    model::BoxFuture,
    tools::{
        Decision, Field, FieldType, ToolDefinition, ToolOutcome, ToolPolicy, ToolRegistry,
        ValidatedCall,
    },
};
use optimal_providers::{CatalogMutation, ModelPatch};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use tokio_util::sync::CancellationToken;

pub(super) const INSPECT_CATALOG: &str = "inspect_catalog";
pub(super) const FETCH_PROVIDER_MODELS: &str = "fetch_provider_models";
pub(super) const UPDATE_CATALOG: &str = "update_catalog";

const MODEL_PATCH_FIELDS: &[(&str, FieldType, bool)] = &[
    ("id", FieldType::String, true),
    ("wire_id", FieldType::String, false),
    ("name", FieldType::String, false),
    ("context_tokens", FieldType::Integer, false),
    ("max_input_tokens", FieldType::Integer, false),
    ("max_output_tokens", FieldType::Integer, false),
    ("input_modalities", FieldType::StringArray, false),
    ("output_modalities", FieldType::StringArray, false),
    ("tools", FieldType::Boolean, false),
    ("free", FieldType::Boolean, false),
    ("reasoning_supported", FieldType::Boolean, false),
    ("reasoning_required", FieldType::Boolean, false),
    ("reasoning_efforts", FieldType::StringArray, false),
    ("status", FieldType::String, false),
];

const ACTIONS: &[&str] = &[
    "upsert_provider",
    "upsert_models",
    "replace_models",
    "remove_models",
    "reset_provider",
    "remove_provider",
    "reset_all",
];

const PROTOCOLS: &[&str] = &["chat-completions", "responses", "messages"];

fn field(kind: FieldType, required: bool) -> Field {
    Field { kind, required }
}

fn inspect_definition() -> ToolDefinition {
    ToolDefinition {
        name: INSPECT_CATALOG.into(),
        description: "Inspect the live provider and model catalog (bundled plus user overrides). Pass provider to list chat models for one provider (default limit 50, max 200), or query to search providers and models (up to 20 providers, 5 models per provider, 20 total). Without provider or query, returns up to 50 provider summaries without model arrays.".into(),
        fields: BTreeMap::from([
            ("provider".into(), field(FieldType::String, false)),
            ("query".into(), field(FieldType::String, false)),
            ("limit".into(), field(FieldType::Integer, false)),
        ]),
    }
}

fn fetch_definition() -> ToolDefinition {
    ToolDefinition {
        name: FETCH_PROVIDER_MODELS.into(),
        description: "Fetch the live model list from a provider's OpenAI-compatible GET {base_url}/models endpoint (HTTPS or loopback HTTP only). Read-only; use update_catalog afterwards to save desired changes.".into(),
        fields: BTreeMap::from([
            ("provider_id".into(), field(FieldType::String, true)),
            ("base_url".into(), field(FieldType::String, false)),
        ]),
    }
}

fn update_definition() -> ToolDefinition {
    ToolDefinition {
        name: UPDATE_CATALOG.into(),
        description: "Update the user's persistent provider/model catalog overlay with immediate live reload (no restart). Requires explicit user approval. Never include API keys or secrets; users configure credentials via /connect. Prefer upsert_models over replace_models unless explicitly asked to replace the full list.".into(),
        fields: BTreeMap::from([
            ("action".into(), field(FieldType::Enum(ACTIONS), true)),
            ("provider_id".into(), field(FieldType::String, false)),
            ("name".into(), field(FieldType::String, false)),
            ("canonical".into(), field(FieldType::String, false)),
            ("base_url".into(), field(FieldType::String, false)),
            ("protocol".into(), field(FieldType::Enum(PROTOCOLS), false)),
            ("env".into(), field(FieldType::StringArray, false)),
            ("models".into(), field(FieldType::ObjectArray(MODEL_PATCH_FIELDS), false)),
            ("model_ids".into(), field(FieldType::StringArray, false)),
        ]),
    }
}

pub(super) fn definitions() -> Vec<ToolDefinition> {
    vec![
        inspect_definition(),
        fetch_definition(),
        update_definition(),
    ]
}

pub(super) fn is_catalog_tool(name: &str) -> bool {
    matches!(
        name,
        INSPECT_CATALOG | FETCH_PROVIDER_MODELS | UPDATE_CATALOG
    )
}

pub(super) fn with_catalog_tools(
    existing: Box<dyn Tools>,
    planning: bool,
    changes: tokio::sync::watch::Sender<()>,
    demo: bool,
) -> Box<dyn Tools> {
    if demo {
        return existing;
    }
    let mut definitions = existing.definitions().to_vec();
    if !definitions.iter().any(|t| t.name == INSPECT_CATALOG) {
        definitions.push(inspect_definition());
    }
    if !definitions.iter().any(|t| t.name == FETCH_PROVIDER_MODELS) {
        definitions.push(fetch_definition());
    }
    if !planning && !definitions.iter().any(|t| t.name == UPDATE_CATALOG) {
        definitions.push(update_definition());
    }
    Box::new(CatalogTools {
        existing,
        definitions,
        planning,
        changes,
    })
}

struct CatalogTools {
    existing: Box<dyn Tools>,
    definitions: Vec<ToolDefinition>,
    planning: bool,
    changes: tokio::sync::watch::Sender<()>,
}

impl ToolPolicy for CatalogTools {
    fn authorize<'a>(&'a self, call: &'a ValidatedCall) -> BoxFuture<'a, Decision> {
        if self.planning && call.name() == UPDATE_CATALOG {
            return Box::pin(async { Decision::Deny });
        }
        if is_catalog_tool(call.name()) {
            Box::pin(async { Decision::Allow })
        } else {
            self.existing.authorize(call)
        }
    }

    fn approval_scope(&self) -> Value {
        self.existing.approval_scope()
    }

    fn requires_approval(&self, call: &ValidatedCall) -> bool {
        call.name() == UPDATE_CATALOG || self.existing.requires_approval(call)
    }

    fn unoffered_tool(&self, name: &str) -> optimal_core::tools::ToolError {
        self.existing.unoffered_tool(name)
    }
}

impl ToolRegistry for CatalogTools {
    fn mutation_path_keys(&self, call: &ValidatedCall) -> Vec<String> {
        self.existing.mutation_path_keys(call)
    }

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
        call.name() != UPDATE_CATALOG && self.existing.supports_parallel(call)
    }

    fn exclusive_path_key(&self, call: &ValidatedCall) -> Option<String> {
        self.existing.exclusive_path_key(call)
    }

    fn execute_batch_edits<'a>(
        &'a self,
        calls: &'a [ValidatedCall],
        cancellation: &'a CancellationToken,
    ) -> Option<BoxFuture<'a, Vec<ToolOutcome>>> {
        if calls.iter().any(|call| is_catalog_tool(call.name())) {
            return None;
        }
        self.existing.execute_batch_edits(calls, cancellation)
    }

    fn execute<'a>(
        &'a self,
        call: &'a ValidatedCall,
        cancellation: &'a CancellationToken,
    ) -> BoxFuture<'a, ToolOutcome> {
        if !is_catalog_tool(call.name()) {
            return self.existing.execute(call, cancellation);
        }
        let name = call.name().to_owned();
        let args = call.arguments().clone();
        let changes = self.changes.clone();
        let planning = self.planning;
        Box::pin(async move {
            let failure =
                |message: String, code: optimal_core::tools::ToolFailureCode| ToolOutcome::Failed {
                    message,
                    code: Some(code),
                };
            match name.as_str() {
                INSPECT_CATALOG => match run_inspect(&args).await {
                    Ok(value) => ToolOutcome::Success { result: value },
                    Err(error) => failure(
                        error.to_string(),
                        optimal_core::tools::ToolFailureCode::InvalidArgument,
                    ),
                },
                FETCH_PROVIDER_MODELS => match run_fetch(&args).await {
                    Ok(value) => ToolOutcome::Success { result: value },
                    Err(FetchToolError::Invalid(message)) => failure(
                        message,
                        optimal_core::tools::ToolFailureCode::InvalidArgument,
                    ),
                    Err(FetchToolError::Http(message)) => {
                        failure(message, optimal_core::tools::ToolFailureCode::HttpFailed)
                    }
                },
                UPDATE_CATALOG if planning => ToolOutcome::Denied,
                UPDATE_CATALOG => match run_update(&args, &changes).await {
                    Ok(value) => ToolOutcome::Success { result: value },
                    Err(error) => failure(
                        error.to_string(),
                        optimal_core::tools::ToolFailureCode::InvalidArgument,
                    ),
                },
                _ => ToolOutcome::Denied,
            }
        })
    }

    fn finish_run(&self) -> BoxFuture<'_, ()> {
        self.existing.finish_run()
    }
}

async fn run_inspect(args: &serde_json::Map<String, Value>) -> anyhow::Result<Value> {
    let provider = opt_string(args, "provider");
    let query = opt_string(args, "query");
    let limit = args
        .get("limit")
        .map(|value| {
            value
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .filter(|&n| (1..=200).contains(&n))
                .ok_or_else(|| anyhow::anyhow!("limit must be an integer between 1 and 200"))
        })
        .transpose()?;
    let snapshot = tokio::task::spawn_blocking(move || {
        optimal_providers::inspect_catalog_limited(provider.as_deref(), query.as_deref(), limit)
    })
    .await?;
    Ok(serde_json::to_value(snapshot)?)
}

enum FetchToolError {
    Invalid(String),
    Http(String),
}

async fn run_fetch(
    args: &serde_json::Map<String, Value>,
) -> std::result::Result<Value, FetchToolError> {
    let provider_id = opt_string(args, "provider_id")
        .ok_or_else(|| FetchToolError::Invalid("provider_id is required".into()))?;
    let base_url = opt_string(args, "base_url");
    let models = optimal_providers::fetch_live_models(&provider_id, base_url.as_deref())
        .await
        .map_err(|error| match error {
            optimal_providers::FetchModelsError::InvalidEndpoint(message) => {
                FetchToolError::Invalid(message)
            }
            optimal_providers::FetchModelsError::Request(message) => FetchToolError::Http(message),
        })?;
    Ok(json!({
        "provider_id": provider_id,
        "count": models.len(),
        "models": models,
    }))
}

fn opt_string(obj: &serde_json::Map<String, Value>, key: &str) -> Option<String> {
    obj.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn opt_string_vec(obj: &serde_json::Map<String, Value>, key: &str) -> Option<Vec<String>> {
    obj.get(key).and_then(Value::as_array).map(|arr| {
        arr.iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    })
}

fn parse_models(obj: &serde_json::Map<String, Value>) -> anyhow::Result<Vec<ModelPatch>> {
    let Some(items) = obj.get("models").and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut patches = Vec::with_capacity(items.len());
    for item in items {
        let map = item
            .as_object()
            .ok_or_else(|| anyhow::anyhow!("each model entry must be an object"))?;
        let id = opt_string(map, "id")
            .ok_or_else(|| anyhow::anyhow!("each model entry requires an id"))?;
        patches.push(ModelPatch {
            id,
            wire_id: opt_string(map, "wire_id"),
            name: opt_string(map, "name"),
            context_tokens: map
                .get("context_tokens")
                .and_then(Value::as_i64)
                .map(|n| {
                    u64::try_from(n).map_err(|_| anyhow::anyhow!("context_tokens must be positive"))
                })
                .transpose()?,
            max_input_tokens: map
                .get("max_input_tokens")
                .and_then(Value::as_i64)
                .map(|n| {
                    u64::try_from(n)
                        .map_err(|_| anyhow::anyhow!("max_input_tokens must be positive"))
                })
                .transpose()?,
            max_output_tokens: map
                .get("max_output_tokens")
                .and_then(Value::as_i64)
                .map(|n| {
                    u64::try_from(n)
                        .map_err(|_| anyhow::anyhow!("max_output_tokens must be positive"))
                })
                .transpose()?,
            input_modalities: opt_string_vec(map, "input_modalities"),
            output_modalities: opt_string_vec(map, "output_modalities"),
            tools: map.get("tools").and_then(Value::as_bool),
            free: map.get("free").and_then(Value::as_bool),
            reasoning_supported: map.get("reasoning_supported").and_then(Value::as_bool),
            reasoning_required: map.get("reasoning_required").and_then(Value::as_bool),
            reasoning_efforts: opt_string_vec(map, "reasoning_efforts"),
            status: opt_string(map, "status"),
        });
    }
    Ok(patches)
}

fn parse_mutation(obj: &serde_json::Map<String, Value>) -> anyhow::Result<CatalogMutation> {
    let action = opt_string(obj, "action").ok_or_else(|| anyhow::anyhow!("action is required"))?;
    let require_provider = || {
        opt_string(obj, "provider_id")
            .ok_or_else(|| anyhow::anyhow!("provider_id is required for {action}"))
    };
    Ok(match action.as_str() {
        "upsert_provider" => CatalogMutation::UpsertProvider {
            provider_id: require_provider()?,
            name: opt_string(obj, "name"),
            canonical: opt_string(obj, "canonical"),
            base_url: opt_string(obj, "base_url"),
            protocol: opt_string(obj, "protocol"),
            env: opt_string_vec(obj, "env"),
            models: parse_models(obj)?,
        },
        "upsert_models" => CatalogMutation::UpsertModels {
            provider_id: require_provider()?,
            models: parse_models(obj)?,
        },
        "replace_models" => CatalogMutation::ReplaceModels {
            provider_id: require_provider()?,
            models: parse_models(obj)?,
        },
        "remove_models" => CatalogMutation::RemoveModels {
            provider_id: require_provider()?,
            model_ids: opt_string_vec(obj, "model_ids").unwrap_or_default(),
        },
        "reset_provider" => CatalogMutation::ResetProvider {
            provider_id: require_provider()?,
        },
        "remove_provider" => CatalogMutation::RemoveProvider {
            provider_id: require_provider()?,
        },
        "reset_all" => CatalogMutation::ResetAll,
        other => anyhow::bail!("unsupported catalog action {other:?}"),
    })
}

async fn run_update(
    args: &serde_json::Map<String, Value>,
    changes: &tokio::sync::watch::Sender<()>,
) -> anyhow::Result<Value> {
    let mutation = parse_mutation(args)?;
    let summary =
        tokio::task::spawn_blocking(move || optimal_providers::mutate_user_catalog(mutation))
            .await??;
    let _ = changes.send(());
    Ok(json!({
        "applied": true,
        "action": summary.action,
        "provider": summary.provider,
        "models_added": summary.models_added,
        "models_updated": summary.models_updated,
        "models_removed": summary.models_removed,
        "total_models": summary.total_models,
        "version": summary.version,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct EmptyTools;
    impl ToolPolicy for EmptyTools {
        fn authorize<'a>(&'a self, _: &'a ValidatedCall) -> BoxFuture<'a, Decision> {
            Box::pin(async { Decision::Allow })
        }
        fn approval_scope(&self) -> Value {
            json!({})
        }
        fn requires_approval(&self, _: &ValidatedCall) -> bool {
            false
        }
    }
    impl ToolRegistry for EmptyTools {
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

    #[test]
    fn plan_mode_exposes_only_read_only_catalog_tools_and_updates_require_approval() {
        let (tx, _rx) = tokio::sync::watch::channel(());
        let plan_tools = with_catalog_tools(Box::new(EmptyTools), true, tx.clone(), false);
        assert!(
            plan_tools
                .definitions()
                .iter()
                .any(|d| d.name == INSPECT_CATALOG)
        );
        assert!(
            plan_tools
                .definitions()
                .iter()
                .any(|d| d.name == FETCH_PROVIDER_MODELS)
        );
        assert!(
            !plan_tools
                .definitions()
                .iter()
                .any(|d| d.name == UPDATE_CATALOG)
        );
        assert!(optimal_core::planning::plan_tool_allowed(INSPECT_CATALOG));
        assert!(optimal_core::planning::plan_tool_allowed(
            FETCH_PROVIDER_MODELS
        ));
        assert!(!optimal_core::planning::plan_tool_allowed(UPDATE_CATALOG));

        let normal_tools = with_catalog_tools(Box::new(EmptyTools), false, tx, false);
        let update_def = normal_tools
            .definitions()
            .iter()
            .find(|d| d.name == UPDATE_CATALOG)
            .expect("update_catalog offered outside plan mode");
        let call = update_def
            .validate(&optimal_core::model::ToolCall {
                id: "call-1".into(),
                name: UPDATE_CATALOG.into(),
                arguments: json!({"action": "reset_all"}).to_string(),
            })
            .unwrap();
        assert!(normal_tools.requires_approval(&call));
        assert!(!normal_tools.supports_parallel(&call));

        let inspect_def = normal_tools
            .definitions()
            .iter()
            .find(|d| d.name == INSPECT_CATALOG)
            .unwrap();
        let inspect_call = inspect_def
            .validate(&optimal_core::model::ToolCall {
                id: "call-2".into(),
                name: INSPECT_CATALOG.into(),
                arguments: json!({}).to_string(),
            })
            .unwrap();
        assert!(!normal_tools.requires_approval(&inspect_call));
    }

    #[test]
    fn parse_mutation_rejects_missing_provider_and_negative_limits() {
        assert!(parse_mutation(json!({"action": "upsert_models"}).as_object().unwrap()).is_err());
        assert!(
            parse_mutation(
                json!({
                    "action": "upsert_models",
                    "provider_id": "demo",
                    "models": [{"id": "m", "context_tokens": -1}]
                })
                .as_object()
                .unwrap()
            )
            .is_err()
        );
        assert!(parse_mutation(json!({"action": "reset_all"}).as_object().unwrap()).is_ok());
    }

    #[tokio::test]
    async fn fetch_reports_typed_request_and_endpoint_failures() {
        let (tx, _rx) = tokio::sync::watch::channel(());
        let tools = with_catalog_tools(Box::new(EmptyTools), false, tx, false);
        let definition = tools
            .definitions()
            .iter()
            .find(|definition| definition.name == FETCH_PROVIDER_MODELS)
            .unwrap();
        let call = definition
            .validate(&optimal_core::model::ToolCall {
                id: "fetch-1".into(),
                name: FETCH_PROVIDER_MODELS.into(),
                arguments: json!({
                    "provider_id": "qa-refused",
                    "base_url": "http://127.0.0.1:1"
                })
                .to_string(),
            })
            .unwrap();
        match tools.execute(&call, &CancellationToken::new()).await {
            ToolOutcome::Failed {
                code: Some(optimal_core::tools::ToolFailureCode::HttpFailed),
                message,
            } => assert!(message.contains("could not reach"), "{message}"),
            other => panic!("expected HttpFailed, got {other:?}"),
        }
        let call = definition
            .validate(&optimal_core::model::ToolCall {
                id: "fetch-2".into(),
                name: FETCH_PROVIDER_MODELS.into(),
                arguments: json!({
                    "provider_id": "qa-invalid",
                    "base_url": "not a url"
                })
                .to_string(),
            })
            .unwrap();
        match tools.execute(&call, &CancellationToken::new()).await {
            ToolOutcome::Failed {
                code: Some(optimal_core::tools::ToolFailureCode::InvalidArgument),
                message,
            } => assert!(message.contains("invalid provider endpoint"), "{message}"),
            other => panic!("expected InvalidArgument, got {other:?}"),
        }
    }
}
