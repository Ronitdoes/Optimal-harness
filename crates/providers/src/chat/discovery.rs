use super::*;

#[derive(Deserialize)]
struct LocalModels {
    data: Vec<LocalModel>,
}

#[derive(Deserialize)]
struct LocalModel {
    id: String,
    max_model_len: Option<u64>,
}

pub(crate) async fn discover(id: &str, base: &str) -> Result<Vec<ModelCapabilities>> {
    let base = base_url(id, base)?;
    let key = saved_or_environment(id)?;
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
    Ok(models
        .data
        .into_iter()
        .filter(|model| !model.id.is_empty())
        .map(|model| local_model(model.id, model.max_model_len, false))
        .collect())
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
