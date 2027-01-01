use super::*;
use serde::Serialize;
use std::time::Duration;

#[derive(Deserialize)]
struct LocalModels {
    data: Vec<LocalModel>,
}

#[derive(Deserialize)]
struct LocalModelMeta {
    n_ctx: Option<u64>,
}

#[derive(Deserialize)]
struct LocalModelArchitecture {
    #[serde(default)]
    input_modalities: Vec<String>,
}

#[derive(Deserialize)]
struct LocalModel {
    id: String,
    max_model_len: Option<u64>,
    meta: Option<LocalModelMeta>,
    architecture: Option<LocalModelArchitecture>,
}

pub async fn probe_local_endpoint(base: &str) -> bool {
    let Ok(url) = base_url("llamacpp", base) else {
        return false;
    };
    let Ok(target) = endpoint(&url, &["models"]) else {
        return false;
    };
    let Ok(http) = client(&url) else {
        return false;
    };
    http.get(target)
        .timeout(Duration::from_millis(800))
        .send()
        .await
        .is_ok_and(|response| response.status().is_success())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DiscoveredModel {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug)]
pub enum FetchModelsError {
    InvalidEndpoint(String),
    Request(String),
}

impl std::fmt::Display for FetchModelsError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidEndpoint(message) | Self::Request(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for FetchModelsError {}

pub async fn fetch_live_models(
    provider_id: &str,
    base_url_override: Option<&str>,
) -> std::result::Result<Vec<DiscoveredModel>, FetchModelsError> {
    let invalid = |error: anyhow::Error| FetchModelsError::InvalidEndpoint(error.to_string());
    let request_error = |error: anyhow::Error| FetchModelsError::Request(error.to_string());
    let resolved_base = match base_url_override {
        Some(url) => url.to_owned(),
        None => {
            if let Some(local) = local_base(provider_id) {
                local.to_owned()
            } else {
                let definition = provider(provider_id).map_err(invalid)?;
                definition
                    .models
                    .values()
                    .find_map(|model| {
                        route(provider_id, definition.chat_policy, model)
                            .and_then(|route| route.base_url.clone())
                    })
                    .with_context(|| {
                        format!("provider {provider_id} has no configured base URL; pass base_url")
                    })
                    .map_err(invalid)?
            }
        }
    };
    let base = base_url(provider_id, &resolved_base).map_err(invalid)?;
    let key = provider_key(provider_id).await.ok().flatten();
    let request = client(&base)
        .map_err(|error| FetchModelsError::Request(error.to_string()))?
        .get(
            endpoint(&base, &["models"])
                .map_err(|error| FetchModelsError::InvalidEndpoint(error.to_string()))?,
        )
        .timeout(Duration::from_secs(15));
    let response = authenticate(request, "authorization", key.as_deref())
        .map_err(|error| FetchModelsError::Request(error.to_string()))?
        .send()
        .await
        .map_err(|_| {
            FetchModelsError::Request(format!("could not reach {provider_id} models endpoint"))
        })?;
    let body: Value = crate::read_json(
        checked(response)
            .await
            .map_err(|error| FetchModelsError::Request(error.to_string()))?,
    )
    .await
    .map_err(|error| FetchModelsError::Request(error.to_string()))?;
    let items = body["data"]
        .as_array()
        .or_else(|| body["models"].as_array())
        .or_else(|| body.as_array())
        .context("unexpected models response shape (expected data array)")
        .map_err(request_error)?;
    Ok(items
        .iter()
        .filter_map(|entry| {
            let id = entry["id"]
                .as_str()
                .or_else(|| entry["name"].as_str())?
                .trim();
            if id.is_empty() {
                return None;
            }
            let name = entry["name"]
                .as_str()
                .or_else(|| entry["display_name"].as_str())
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty() && s != id);
            let context_tokens = entry["context_length"]
                .as_u64()
                .or_else(|| entry["max_model_len"].as_u64())
                .or_else(|| entry["meta"]["n_ctx"].as_u64())
                .or_else(|| entry["inputTokenLimit"].as_u64())
                .or_else(|| entry["top_provider"]["context_length"].as_u64())
                .filter(|&n| n > 0);
            let max_output_tokens = entry["top_provider"]["max_completion_tokens"]
                .as_u64()
                .or_else(|| entry["outputTokenLimit"].as_u64())
                .or_else(|| entry["max_output_tokens"].as_u64())
                .filter(|&n| n > 0);
            let description = entry["description"]
                .as_str()
                .map(|s| s.chars().take(180).collect::<String>())
                .filter(|s| !s.is_empty());
            Some(DiscoveredModel {
                id: id.to_owned(),
                name,
                context_tokens,
                max_output_tokens,
                description,
            })
        })
        .collect())
}

pub(crate) async fn discover(id: &str, base: &str) -> Result<Vec<ModelCapabilities>> {
    let base = base_url(id, base)?;
    let key = provider_key(id).await?;
    if id == "ollama" {
        return discover_ollama(&base, key.as_deref()).await;
    }
    if id == "lmstudio" {
        let mut root = base.clone();
        root.set_path("/");
        let request = client(&base)?.get(endpoint(&root, &["api", "v1", "models"])?);
        let response = authenticate(request, "authorization", key.as_deref())?
            .send()
            .await
            .map_err(|_| anyhow::anyhow!("could not reach {id}"))?;
        let catalog: Value = crate::read_json(checked(response).await?).await?;
        let entries = catalog["models"]
            .as_array()
            .context("invalid LM Studio catalog")?;
        return Ok(entries
            .iter()
            .filter(|model| model["type"] == "llm")
            .filter_map(|model| {
                let id = model["key"].as_str()?.to_owned();
                let context = model["loaded_instances"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|instance| instance["config"]["context_length"].as_u64())
                    .min()
                    .or_else(|| model["max_context_length"].as_u64());
                let mut result = local_model(
                    id,
                    context,
                    model["capabilities"]["trained_for_tool_use"]
                        .as_bool()
                        .unwrap_or(false),
                );
                if model["capabilities"]["vision"]
                    .as_bool()
                    .or_else(|| model["has_vision_adapter"].as_bool())
                    == Some(true)
                {
                    result.input_modalities.push("image".into());
                }
                Some(result)
            })
            .collect());
    }
    let request = client(&base)?.get(endpoint(&base, &["models"])?);
    let response = authenticate(request, "authorization", key.as_deref())?
        .send()
        .await
        .map_err(|_| anyhow::anyhow!("could not reach {id}"))?;
    let models: LocalModels = crate::read_json(checked(response).await?).await?;
    let configured = provider(id).ok();
    Ok(models
        .data
        .into_iter()
        .filter(|model| !model.id.is_empty())
        .map(|model| {
            let discovered_ctx = model
                .max_model_len
                .or_else(|| model.meta.and_then(|meta| meta.n_ctx))
                .filter(|&n| n > 0);
            let mut caps = local_model(model.id.clone(), discovered_ctx, false);
            if let Some(arch) = model.architecture
                && !arch.input_modalities.is_empty()
            {
                caps.input_modalities = arch.input_modalities;
            }
            if let Some(entry) = configured
                .as_ref()
                .and_then(|definition| definition.models.find(&model.id))
            {
                merge_overlay_capabilities(&mut caps, entry.capabilities(&model.id));
            }
            caps
        })
        .collect())
}

pub(super) fn merge_overlay_capabilities(caps: &mut ModelCapabilities, overlay: ModelCapabilities) {
    caps.supports_tools = overlay.supports_tools;
    caps.supports_reasoning = overlay.supports_reasoning;
    caps.reasoning = overlay.reasoning;
    caps.context_tokens = caps.context_tokens.or(overlay.context_tokens);
    caps.max_input_tokens = overlay.max_input_tokens.or(caps.max_input_tokens);
    caps.max_output_tokens = overlay.max_output_tokens.or(caps.max_output_tokens);
    if !overlay.input_modalities.is_empty() {
        caps.input_modalities = overlay.input_modalities;
    }
    if !overlay.output_modalities.is_empty() {
        caps.output_modalities = overlay.output_modalities;
    }
}

async fn discover_ollama(base: &Url, key: Option<&str>) -> Result<Vec<ModelCapabilities>> {
    let client = client(base)?;
    let mut root = base.clone();
    root.set_path("/");
    let request = client.get(endpoint(&root, &["api", "tags"])?);
    let response = authenticate(request, "authorization", key)?
        .send()
        .await
        .map_err(|_| anyhow::anyhow!("could not reach ollama"))?;
    let tags: Value = crate::read_json(checked(response).await?).await?;
    let mut models = Vec::new();
    for name in tags["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|model| model["model"].as_str())
    {
        let request = client
            .post(endpoint(&root, &["api", "show"])?)
            .json(&json!({"model": name}));
        let response = authenticate(request, "authorization", key)?
            .send()
            .await
            .map_err(|_| ModelError::Transport)?;
        let details: Value = crate::read_json(checked(response).await?).await?;
        let supports = |capability| {
            details["capabilities"]
                .as_array()
                .is_some_and(|items| items.iter().any(|item| item == capability))
        };
        if details.get("capabilities").is_some() && !supports("completion") {
            continue;
        }
        let context = details["model_info"].as_object().and_then(|info| {
            let architecture = info.get("general.architecture")?.as_str()?;
            info.get(&format!("{architecture}.context_length"))?
                .as_u64()
        });
        let mut model = local_model(name.into(), context, supports("tools"));
        if supports("vision") {
            model.input_modalities.push("image".into());
        }
        models.push(model);
    }
    Ok(models)
}

pub(super) fn local_model(
    id: String,
    context_tokens: Option<u64>,
    supports_tools: bool,
) -> ModelCapabilities {
    ModelCapabilities {
        id,
        context_tokens,
        supports_tools,
        supports_reasoning: false,
        reasoning: None,
        input_modalities: vec!["text".into()],
        output_modalities: vec!["text".into()],
        max_input_tokens: None,
        max_output_tokens: None,
    }
}
