mod codec;
mod sse;

use crate::model::{
    AccessError, BoxFuture, FinishReason, ModelCapabilities, ModelError, ModelEvent, ModelProvider,
    ModelRequest, ModelSink, ReasoningCapabilities, ReasoningEffort,
};
use codec::StreamCodec;
use reqwest::{
    Client, Method, Response, Url,
    header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderValue, RETRY_AFTER},
};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const BASE_URL: &str = "https://openrouter.ai/api/v1/";
const MAX_CATALOG_BYTES: usize = 16 * 1024 * 1024;
const MAX_ERROR_BYTES: usize = 16 * 1024;

#[cfg(all(windows, feature = "desktop"))]
pub async fn public_context_windows() -> Result<BTreeMap<String, u64>, ModelError> {
    let client = Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(12))
        .build()
        .map_err(|_| ModelError::Transport)?;
    let response = client
        .get(format!("{BASE_URL}models"))
        .send()
        .await
        .and_then(Response::error_for_status)
        .map_err(|_| ModelError::Transport)?;
    Ok(read_catalog(response)
        .await?
        .data
        .into_iter()
        .filter_map(|entry| entry.context_window().map(|limit| (entry.id, limit)))
        .collect())
}

async fn read_catalog(mut response: Response) -> Result<Catalog, ModelError> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| ModelError::Transport)? {
        if body.len() + chunk.len() > MAX_CATALOG_BYTES {
            return Err(ModelError::Protocol("model catalog exceeds the size limit"));
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| ModelError::Protocol("invalid model catalog"))
}

#[derive(Deserialize)]
struct ErrorResponse {
    error: codec::ErrorBody,
}

async fn is_context_overflow(mut response: Response) -> bool {
    let mut body = Vec::new();
    while let Ok(Some(chunk)) = response.chunk().await {
        if body.len() + chunk.len() > MAX_ERROR_BYTES {
            return false;
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice::<ErrorResponse>(&body).is_ok_and(|error| error.error.context_overflow())
}

pub struct OpenRouter {
    client: Client,
    base: Url,
    authorization: HeaderValue,
    catalog: BTreeMap<String, ModelCapabilities>,
    attempts: u32,
}

impl OpenRouter {
    pub async fn connect_configured() -> anyhow::Result<Self> {
        use anyhow::Context;
        #[cfg(all(windows, feature = "keychain"))]
        if let Some(key) = crate::credentials::load_openrouter()? {
            return Ok(Self::connect(&key).await?);
        }
        let key = std::env::var("OPENROUTER_API_KEY")
            .context("set an OpenRouter API key in the keychain or environment")?;
        Ok(Self::connect(&key).await?)
    }

    pub async fn connect(api_key: &str) -> Result<Self, ModelError> {
        Self::load(
            api_key,
            Url::parse(BASE_URL).expect("valid OpenRouter URL"),
            true,
            3,
        )
        .await
    }

    pub fn models(&self) -> impl Iterator<Item = &ModelCapabilities> {
        self.catalog.values()
    }

    async fn load(
        api_key: &str,
        base: Url,
        https_only: bool,
        attempts: u32,
    ) -> Result<Self, ModelError> {
        if api_key.trim().is_empty() || api_key.trim() != api_key {
            return Err(ModelError::Request("invalid OpenRouter API key"));
        }
        let mut authorization = HeaderValue::from_str(&format!("Bearer {api_key}"))
            .map_err(|_| ModelError::Request("invalid OpenRouter API key"))?;
        authorization.set_sensitive(true);
        let mut builder = Client::builder()
            .https_only(https_only)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(45));
        if !https_only {
            builder = builder.no_proxy();
        }
        let client = builder.build().map_err(|_| ModelError::Transport)?;
        let mut provider = Self {
            client,
            base,
            authorization,
            catalog: BTreeMap::new(),
            attempts,
        };
        let response = provider
            .send(Method::GET, "models", None, || Ok(()))
            .await?;
        let catalog = read_catalog(response).await?;
        for entry in catalog.data {
            if entry.endpoints.as_ref().is_some_and(|endpoints| {
                !endpoints
                    .iter()
                    .any(|path| path == "/api/v1/chat/completions")
            }) {
                continue;
            }
            let model = entry.into_capabilities();
            if model.id.trim().is_empty()
                || provider.catalog.insert(model.id.clone(), model).is_some()
            {
                return Err(ModelError::Protocol(
                    "invalid or duplicate catalog model ID",
                ));
            }
        }
        Ok(provider)
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        mut attempted: impl FnMut() -> Result<(), ModelError> + Send,
    ) -> Result<Response, ModelError> {
        let url = self.base.join(path).expect("valid OpenRouter request path");
        for attempt in 1..=self.attempts {
            let mut request = self
                .client
                .request(method.clone(), url.clone())
                .header(AUTHORIZATION, self.authorization.clone());
            if let Some(body) = body {
                request = request.header(ACCEPT, "text/event-stream").json(body);
            }
            attempted()?;
            let response = match request.send().await {
                Ok(response) => response,
                Err(error) if error.is_connect() && attempt < self.attempts => {
                    tokio::time::sleep(backoff(attempt)).await;
                    continue;
                }
                Err(_) => return Err(ModelError::Transport),
            };
            if response.status().is_success() {
                return Ok(response);
            }
            let status = response.status().as_u16();
            let all_hints = response.headers().get_all(RETRY_AFTER);
            let mut hints = all_hints.iter();
            let hint = hints.next();
            let mut retry_after = hint
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.trim().parse::<f64>().ok())
                .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok());
            let valid_hint = hints.next().is_none() && (hint.is_none() || retry_after.is_some());
            if !valid_hint {
                retry_after = None;
            }
            if status == 429
                && let Some(reset) = response
                    .headers()
                    .get("x-ratelimit-reset")
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.trim().parse::<u64>().ok())
                    .and_then(|millis| UNIX_EPOCH.checked_add(Duration::from_millis(millis)))
                    .and_then(|reset| reset.duration_since(SystemTime::now()).ok())
            {
                retry_after = Some(retry_after.map_or(reset, |hint| hint.max(reset)));
            }
            let kind = match status {
                401 => AccessError::Unauthorized,
                402 => AccessError::InsufficientCredits,
                403 => AccessError::Forbidden,
                429 => AccessError::RateLimited,
                500 | 502..=504 => AccessError::Unavailable,
                _ => AccessError::Other,
            };
            let error = ModelError::Http {
                status,
                kind,
                retry_after,
            };
            let can_retry =
                attempt < self.attempts && matches!(status, 429 | 500 | 502..=504) && valid_hint;
            let delay = retry_after.unwrap_or_else(|| {
                if status == 429 {
                    backoff(attempt) * 10
                } else {
                    backoff(attempt)
                }
            });
            if !can_retry || delay > Duration::from_secs(8) {
                if body.is_some()
                    && matches!(status, 400 | 413 | 422)
                    && is_context_overflow(response).await
                {
                    return Err(ModelError::ContextOverflow);
                }
                return Err(error);
            }
            drop(response);
            tokio::time::sleep(delay).await;
        }
        unreachable!("provider config always allows at least one attempt")
    }
}

fn backoff(attempt: u32) -> Duration {
    let jitter = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .subsec_nanos()
        % 100;
    Duration::from_millis(150 * (1 << (attempt - 1)) + u64::from(jitter))
}

impl ModelProvider for OpenRouter {
    fn name(&self) -> &str {
        "openrouter"
    }

    fn capabilities(&self, model: &str) -> Option<&ModelCapabilities> {
        self.catalog.get(model)
    }

    fn allows_provider_selected_output(&self, model: &str) -> bool {
        // Kimi endpoints use an explicit output cap for their token-rate budget.
        self.catalog.contains_key(model)
            && !model.trim_start_matches('~').starts_with("moonshotai/kimi")
    }

    fn stream<'a>(
        &'a self,
        request: ModelRequest<'a>,
        emit: &'a mut ModelSink<'_>,
    ) -> BoxFuture<'a, Result<FinishReason, ModelError>> {
        Box::pin(async move {
            let model = self
                .capabilities(request.model)
                .ok_or(ModelError::Request("unknown model"))?;
            model.validate_reasoning(request.reasoning)?;
            if !request.tools.is_empty() && !model.supports_tools {
                return Err(ModelError::Request("model does not support tools"));
            }
            let body = codec::encode(&request)?;
            let mut response = self
                .send(Method::POST, "chat/completions", Some(&body), || {
                    emit(ModelEvent::RequestAttempted)
                })
                .await?;
            let content_types = response.headers().get_all(CONTENT_TYPE);
            let mut content_types = content_types.iter();
            let media_type = content_types
                .next()
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.split(';').next())
                .unwrap_or_default()
                .trim();
            if content_types.next().is_some() {
                return Err(ModelError::Protocol("duplicate stream Content-Type"));
            }
            if !media_type.eq_ignore_ascii_case("text/event-stream") {
                return Err(ModelError::Protocol("expected an SSE response"));
            }
            let mut decoder = sse::Decoder::default();
            let mut codec = StreamCodec::default();
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|_| ModelError::Interrupted)?
            {
                decoder.push(&chunk, |frame| codec.push(frame, emit))?;
            }
            if decoder.has_partial_frame() {
                return Err(ModelError::Interrupted);
            }
            codec.finish()
        })
    }
}

#[derive(Deserialize)]
struct Catalog {
    data: Vec<CatalogEntry>,
}

#[derive(Deserialize)]
struct CatalogEntry {
    id: String,
    endpoints: Option<Vec<String>>,
    supported_parameters: Option<Vec<String>>,
    architecture: Option<Modalities>,
    context_length: Option<u64>,
    max_input_tokens: Option<u64>,
    top_provider: Option<TopProvider>,
    reasoning: Option<Value>,
}

#[derive(Deserialize)]
struct CatalogReasoning {
    mandatory: bool,
    default_enabled: Option<bool>,
    default_effort: Option<String>,
    #[serde(flatten)]
    additional: serde_json::Map<String, Value>,
}

impl CatalogReasoning {
    fn into_capabilities(self) -> ReasoningCapabilities {
        let efforts = match self.additional.get("supported_efforts") {
            Some(Value::Null) => ReasoningEffort::ALL.to_vec(),
            Some(Value::Array(advertised)) => {
                let mut efforts = Vec::new();
                for value in advertised {
                    if let Ok(effort) = serde_json::from_value::<ReasoningEffort>(value.clone())
                        && !efforts.contains(&effort)
                    {
                        efforts.push(effort);
                    }
                }
                efforts
            }
            _ => Vec::new(),
        };
        let default_enabled = self
            .default_enabled
            .or_else(|| (self.default_effort.as_deref() == Some("none")).then_some(false));
        ReasoningCapabilities {
            mandatory: self.mandatory,
            efforts,
            default_effort: self
                .default_effort
                .and_then(|effort| serde_json::from_value(Value::String(effort)).ok()),
            default_enabled,
        }
    }
}

#[derive(Default, Deserialize)]
struct Modalities {
    input_modalities: Option<Vec<String>>,
    output_modalities: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct TopProvider {
    context_length: Option<u64>,
    max_input_tokens: Option<u64>,
    max_completion_tokens: Option<u64>,
}

impl CatalogEntry {
    fn context_window(&self) -> Option<u64> {
        let top_context = self
            .top_provider
            .as_ref()
            .and_then(|provider| provider.context_length);
        self.context_length
            .into_iter()
            .chain(top_context)
            .filter(|limit| *limit > 0)
            .min()
    }

    fn into_capabilities(self) -> ModelCapabilities {
        let context_tokens = self.context_window();
        let modalities = self.architecture.unwrap_or_default();
        let parameters = self.supported_parameters.unwrap_or_default();
        let reasoning = self
            .reasoning
            .and_then(|value| serde_json::from_value::<CatalogReasoning>(value).ok())
            .map(CatalogReasoning::into_capabilities);
        ModelCapabilities {
            id: self.id,
            supports_tools: parameters.iter().any(|param| param == "tools"),
            supports_reasoning: reasoning.is_some()
                || parameters
                    .iter()
                    .any(|param| matches!(param.as_str(), "reasoning" | "include_reasoning")),
            reasoning,
            input_modalities: modalities.input_modalities.unwrap_or_default(),
            output_modalities: modalities.output_modalities.unwrap_or_default(),
            context_tokens,
            max_input_tokens: self
                .max_input_tokens
                .into_iter()
                .chain(
                    self.top_provider
                        .as_ref()
                        .and_then(|provider| provider.max_input_tokens),
                )
                .filter(|limit| *limit > 0)
                .min(),
            max_output_tokens: self
                .top_provider
                .and_then(|provider| provider.max_completion_tokens)
                .filter(|limit| *limit > 0),
        }
    }
}

#[cfg(test)]
mod tests;
