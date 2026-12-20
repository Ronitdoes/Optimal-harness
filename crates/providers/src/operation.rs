use super::{
    CatalogModel, Route, authenticate, base_url, checked, client, endpoint, local_base, provider,
    provider_key, read_bytes, read_json,
};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::multipart::{Form, Part};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{path::Path, str::FromStr};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

mod realtime;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Image,
    Video,
    Speech,
    Transcription,
    Embedding,
    Decision,
    Extraction,
    Realtime,
}

impl FromStr for Operation {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        match value {
            "image" => Ok(Self::Image),
            "video" => Ok(Self::Video),
            "speech" => Ok(Self::Speech),
            "transcription" => Ok(Self::Transcription),
            "embedding" => Ok(Self::Embedding),
            "decision" => Ok(Self::Decision),
            "extraction" => Ok(Self::Extraction),
            "realtime" => Ok(Self::Realtime),
            _ => anyhow::bail!(
                "unknown operation {value}; choose image, video, speech, transcription, embedding, decision, extraction, or realtime"
            ),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum OperationResult {
    Data { data: Value },
    File { bytes: usize },
    Job { job: ProviderJob },
    Artifact { digest: String, bytes: usize },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderJob {
    pub provider: String,
    pub model: String,
    pub id: String,
    pub status: String,
}

pub(super) fn supported_operations(id: &str, provider: &super::Provider) -> Vec<String> {
    let mut operations = std::collections::BTreeSet::new();
    for model in provider.models.values() {
        if !operations.contains(model.kind.as_str()) && catalog_route(id, model).is_some() {
            operations.insert(model.kind.as_str());
        }
    }
    match id {
        "openai" => operations.extend(["embedding", "speech", "transcription", "realtime"]),
        "xai" => operations.extend(["realtime"]),
        "google" => operations.extend(["realtime"]),
        "cloudflare-workers-ai" => operations.extend(["extraction"]),
        "openrouter" | "lmstudio" | "ollama" | "vllm" => operations.extend(["embedding"]),
        _ => (),
    }
    operations.into_iter().map(str::to_owned).collect()
}

pub(super) fn catalog_route<'a>(id: &str, model: &'a CatalogModel) -> Option<&'a Route> {
    if model.status.as_deref() == Some("deprecated") {
        return None;
    }
    if model.kind == "realtime"
        && (!model.tools
            || !model
                .modalities
                .output
                .iter()
                .any(|value| value.starts_with("audio")))
    {
        return None;
    }
    model.routes.iter().find(|route| {
        let supported = match (
            model.kind.as_str(),
            route.protocol.as_str(),
            route.sdk.opencodeai.as_deref(),
        ) {
            (
                "image",
                "images",
                Some(
                    "@opencode/ai/providers/openai/images"
                    | "@opencode/ai/providers/openai-compatible/images"
                    | "@opencode/ai/providers/openrouter/images",
                ),
            ) => true,
            ("realtime", "realtime", _) => matches!(id, "openai" | "xai"),
            ("realtime", "live", _) => id == "openai",
            ("realtime", "bidi-generate-content", _) => id == "google",
            ("video", "videos", Some("@opencode/ai/providers/openrouter/videos")) => {
                id == "openrouter"
            }
            (
                "decision",
                "systemone",
                Some(
                    "@opencode/ai/providers/openrouter/decisions"
                    | "@opencode/ai/providers/opencode/decisions"
                    | "@opencode/ai/providers/typesafe-ai/decisions"
                    | "@opencode/ai/providers/openai-compatible/decisions",
                ),
            ) => true,
            _ => false,
        };
        supported
            && route
                .base_url
                .as_deref()
                .is_some_and(|url| !url.contains(['{', '}']) && base_url(id, url).is_ok())
    })
}

pub async fn write_output(path: &Path, bytes: &[u8]) -> Result<OperationResult> {
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .await
        .context("could not create the output file")?;
    file.write_all(bytes)
        .await
        .context("could not write the output file")?;
    file.flush().await?;
    Ok(OperationResult::File { bytes: bytes.len() })
}

fn media_base(id: &str, model: &str, operation: Operation) -> Result<(String, String)> {
    let provider = provider(id)?;
    if matches!(
        operation,
        Operation::Image | Operation::Video | Operation::Decision
    ) {
        let kind = match operation {
            Operation::Image => "image",
            Operation::Video => "video",
            _ => "decision",
        };
        let model = provider
            .models
            .get(model)
            .filter(|model| model.kind == kind)
            .with_context(|| format!("unknown {kind} model"))?;
        let route = catalog_route(id, model).with_context(|| {
            format!("this {kind} model requires a route unavailable in OPTIMAL")
        })?;
        return Ok((route.base_url.clone().unwrap(), model.id.clone()));
    }
    let base = match (id, operation) {
        ("openai", _) => "https://api.openai.com/v1",
        ("openrouter", Operation::Embedding) => "https://openrouter.ai/api/v1",
        (id, Operation::Embedding) if local_base(id).is_some() => local_base(id).unwrap(),
        _ => anyhow::bail!("{operation:?} is unavailable for provider {id}"),
    };
    Ok((base.into(), model.into()))
}

pub async fn run_operation(
    id: &str,
    model: &str,
    operation: Operation,
    options: Value,
    input: Option<&Path>,
    output: Option<&Path>,
) -> Result<OperationResult> {
    ensure!(
        !model.is_empty() && !model.chars().any(char::is_control),
        "a model ID is required"
    );
    let mut body = options
        .as_object()
        .context("operation options must be a JSON object")?
        .clone();
    if operation == Operation::Extraction {
        ensure!(
            input.is_none(),
            "supply extraction input in the JSON options"
        );
        return extract(id, model, body, output).await;
    }
    if operation == Operation::Realtime {
        ensure!(
            input.is_none() && output.is_none(),
            "realtime accepts connection options and returns a short-lived connection"
        );
        return realtime::connect(id, model, body).await;
    }
    let (base, wire_model) = media_base(id, model, operation)?;
    let path: &[&str] = match operation {
        Operation::Image => &["images", "generations"],
        Operation::Video => &["videos"],
        Operation::Speech => &["audio", "speech"],
        Operation::Transcription => &["audio", "transcriptions"],
        Operation::Embedding => &["embeddings"],
        Operation::Decision => &["systemone"],
        Operation::Extraction => unreachable!("extraction uses a provider-specific route"),
        Operation::Realtime => unreachable!("realtime uses a provider-specific route"),
    };
    let base = base_url(id, &base)?;
    let key = provider_key(id).await?;
    ensure!(
        key.is_some() || local_base(id).is_some() || provider(id)?.env.is_empty(),
        "connect {id} with an API key"
    );
    if operation == Operation::Video {
        ensure!(
            input.is_none(),
            "supply video inputs through the JSON options"
        );
        return video(&base, key.as_deref(), &wire_model, model, body, output).await;
    }
    let request = authenticate(
        client(&base)?.post(endpoint(&base, path)?),
        "authorization",
        key.as_deref(),
    )?;
    body.insert("model".into(), json!(wire_model));
    let response = if operation == Operation::Transcription {
        let path = input.context("transcription requires an input audio file")?;
        let input = tokio::fs::File::open(path).await?;
        let mut bytes = Vec::new();
        const MAX_AUDIO: u64 = 25 * 1024 * 1024;
        input.take(MAX_AUDIO + 1).read_to_end(&mut bytes).await?;
        ensure!(
            !bytes.is_empty() && bytes.len() as u64 <= MAX_AUDIO,
            "audio input must be 1 byte to 25 MiB"
        );
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .context("invalid audio filename")?;
        let mut form = Form::new().part("file", Part::bytes(bytes).file_name(name.to_owned()));
        for (key, value) in body {
            ensure!(key != "file", "supply the audio through the input file");
            let value = match value {
                Value::String(value) => value,
                Value::Array(values) if key == "timestamp_granularities" => {
                    for value in values {
                        form = form.text(
                            "timestamp_granularities[]",
                            value
                                .as_str()
                                .context("invalid timestamp granularity")?
                                .to_owned(),
                        );
                    }
                    continue;
                }
                Value::Bool(_) | Value::Number(_) => value.to_string(),
                _ => anyhow::bail!("invalid transcription field {key}"),
            };
            form = form.text(key, value);
        }
        request.multipart(form).send().await
    } else {
        ensure!(
            input.is_none(),
            "this operation accepts input in the JSON options"
        );
        if matches!(operation, Operation::Image | Operation::Speech) {
            let path = output.context("this operation requires an output file")?;
            ensure!(
                !tokio::fs::try_exists(path).await?,
                "the output file already exists"
            );
        }
        if operation == Operation::Image
            && !wire_model.contains("gpt-image")
            && !wire_model.contains("chatgpt-image")
        {
            body.entry("response_format").or_insert(json!("b64_json"));
        }
        request.json(&body).send().await
    }
    .map_err(|_| optimal_core::model::ModelError::Transport)?;
    let response = checked(response).await?;
    match operation {
        Operation::Speech => {
            write_output(
                output.unwrap(),
                &read_bytes(response, 32 * 1024 * 1024).await?,
            )
            .await
        }
        Operation::Image => write_output(output.unwrap(), &decode_image(response).await?).await,
        _ => {
            let data: Value = read_json(response).await?;
            if let Some(path) = output {
                return write_output(path, &serde_json::to_vec_pretty(&data)?).await;
            }
            Ok(OperationResult::Data { data })
        }
    }
}

async fn extract(
    id: &str,
    model: &str,
    mut body: serde_json::Map<String, Value>,
    output: Option<&Path>,
) -> Result<OperationResult> {
    ensure!(
        id == "cloudflare-workers-ai" && model == "@cf/cloudflare/clairic",
        "extraction requires the Cloudflare Workers AI Clairic model"
    );
    ensure!(
        body.get("state").is_some_and(|state| !state.is_null()),
        "extraction requires a state"
    );
    ensure!(
        body.get("fields")
            .and_then(Value::as_object)
            .is_some_and(|fields| !fields.is_empty()),
        "extraction requires at least one field"
    );
    let account = std::env::var("CLOUDFLARE_ACCOUNT_ID")
        .context("set CLOUDFLARE_ACCOUNT_ID to your Cloudflare account ID")?;
    ensure!(
        !account.is_empty()
            && account
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'),
        "invalid Cloudflare account ID"
    );
    let key = provider_key(id)
        .await?
        .context("connect Cloudflare Workers AI with an API key")?;
    let base = base_url(id, "https://api.cloudflare.com/client/v4")?;
    let url = endpoint(
        &base,
        &[
            "accounts",
            &account,
            "ai",
            "run",
            "@cf",
            "cloudflare",
            "clairic",
        ],
    )?;
    body.insert("model".into(), json!(model));
    let response = authenticate(
        client(&base)?.post(url).json(&body),
        "authorization",
        Some(&key),
    )?
    .send()
    .await
    .map_err(|_| optimal_core::model::ModelError::Transport)?;
    let response: Value = read_json(checked(response).await?).await?;
    let data = response
        .get("result")
        .filter(|result| result["answers"].is_object())
        .context("invalid Cloudflare extraction response")?;
    if let Some(output) = output {
        return write_output(output, &serde_json::to_vec_pretty(data)?).await;
    }
    Ok(OperationResult::Data { data: data.clone() })
}

async fn decode_image(response: reqwest::Response) -> Result<Vec<u8>> {
    let result: Value = read_json(response).await?;
    let image = result["data"][0]["b64_json"]
        .as_str()
        .context("provider did not return an embedded image")?;
    let bytes = STANDARD.decode(image).context("invalid image encoding")?;
    ensure!(!bytes.is_empty(), "provider returned an empty image");
    Ok(bytes)
}

#[cfg(feature = "service")]
pub async fn generate_image(id: &str, model: &str, prompt: &str) -> Result<Vec<u8>> {
    let (base, model) = media_base(id, model, Operation::Image)?;
    let base = base_url(id, &base)?;
    let key = provider_key(id).await?;
    ensure!(
        key.is_some() || provider(id)?.env.is_empty(),
        "connect {id} with an API key"
    );
    let mut body = json!({"model":model,"prompt":prompt});
    if !model.contains("gpt-image") && !model.contains("chatgpt-image") {
        body["response_format"] = json!("b64_json");
    }
    let request = client(&base)?
        .post(endpoint(&base, &["images", "generations"])?)
        .json(&body);
    let response = authenticate(request, "authorization", key.as_deref())?
        .send()
        .await
        .map_err(|_| optimal_core::model::ModelError::Transport)?;
    decode_image(checked(response).await?).await
}

async fn video(
    base: &reqwest::Url,
    key: Option<&str>,
    wire_model: &str,
    model: &str,
    mut body: serde_json::Map<String, Value>,
    output: Option<&Path>,
) -> Result<OperationResult> {
    let client = client(base)?;
    let token = body.remove("job_id");
    if let Some(token) = token {
        ensure!(
            body.is_empty(),
            "send only job_id when checking a video job"
        );
        let token = token
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 256 && *id != "." && *id != "..")
            .context("invalid video job ID")?;
        let request = client.get(endpoint(base, &["videos", token])?);
        let response = authenticate(request, "authorization", key)?
            .send()
            .await
            .map_err(|_| optimal_core::model::ModelError::Transport)?;
        let job: Value = read_json(checked(response).await?).await?;
        let status = job["status"]
            .as_str()
            .context("video job response has no status")?;
        if status == "completed"
            && let Some(output) = output
        {
            ensure!(
                !tokio::fs::try_exists(output).await?,
                "the output file already exists"
            );
            let url = job["unsigned_urls"][0]
                .as_str()
                .context("video job returned no download URL")?
                .parse::<reqwest::Url>()?;
            ensure!(
                url.origin() == base.origin()
                    && url.username().is_empty()
                    && url.password().is_none(),
                "video download URL did not match the provider"
            );
            let download = authenticate(client.get(url), "authorization", key)?
                .send()
                .await
                .map_err(|_| optimal_core::model::ModelError::Transport)?;
            let bytes = read_bytes(checked(download).await?, 128 * 1024 * 1024).await?;
            return write_output(output, &bytes).await;
        }
        return Ok(video_job(model, token, status));
    }
    ensure!(
        output.is_none(),
        "provide an output path when checking the submitted job"
    );
    ensure!(
        body.get("prompt")
            .and_then(Value::as_str)
            .is_some_and(|prompt| !prompt.trim().is_empty()),
        "video generation requires a prompt"
    );
    body.insert("model".into(), json!(wire_model));
    let request = client.post(endpoint(base, &["videos"])?).json(&body);
    let response = authenticate(request, "authorization", key)?
        .send()
        .await
        .map_err(|_| optimal_core::model::ModelError::Transport)?;
    let job: Value = read_json(checked(response).await?).await?;
    Ok(video_job(
        model,
        job["id"].as_str().context("video job response has no ID")?,
        job["status"].as_str().unwrap_or("pending"),
    ))
}

fn video_job(model: &str, id: &str, status: &str) -> OperationResult {
    OperationResult::Job {
        job: ProviderJob {
            provider: "openrouter".into(),
            model: model.into(),
            id: id.into(),
            status: status.into(),
        },
    }
}
