mod codec;
mod sse;

use crate::model::{
    AccessError, BoxFuture, FinishReason, ModelCapabilities, ModelError, ModelProvider,
    ModelRequest, ModelSink,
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
        let mut response = provider.send(Method::GET, "models", None).await?;
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| ModelError::Transport)? {
            if body.len() + chunk.len() > MAX_CATALOG_BYTES {
                return Err(ModelError::Protocol("model catalog exceeds the size limit"));
            }
            body.extend_from_slice(&chunk);
        }
        let catalog: Catalog = serde_json::from_slice(&body)
            .map_err(|_| ModelError::Protocol("invalid model catalog"))?;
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
            let header = response.headers().get(RETRY_AFTER);
            let mut retry_after = header
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.trim().parse::<f64>().ok())
                .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok());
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
                502..=504 => AccessError::Unavailable,
                _ => AccessError::Other,
            };
            let error = ModelError::Http {
                status,
                kind,
                retry_after,
            };
            let can_retry = attempt < self.attempts
                && matches!(status, 429 | 503)
                && (header.is_none() || retry_after.is_some());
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
            if !request.tools.is_empty() && !model.supports_tools {
                return Err(ModelError::Request("model does not support tools"));
            }
            let body = codec::encode(&request)?;
            let mut response = self
                .send(Method::POST, "chat/completions", Some(&body))
                .await?;
            let media_type = response
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.split(';').next())
                .unwrap_or_default()
                .trim();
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
    fn into_capabilities(self) -> ModelCapabilities {
        let modalities = self.architecture.unwrap_or_default();
        let parameters = self.supported_parameters.unwrap_or_default();
        let top_context = self
            .top_provider
            .as_ref()
            .and_then(|provider| provider.context_length);
        ModelCapabilities {
            id: self.id,
            supports_tools: parameters.iter().any(|param| param == "tools"),
            supports_reasoning: parameters
                .iter()
                .any(|param| matches!(param.as_str(), "reasoning" | "include_reasoning")),
            input_modalities: modalities.input_modalities.unwrap_or_default(),
            output_modalities: modalities.output_modalities.unwrap_or_default(),
            context_tokens: self
                .context_length
                .into_iter()
                .chain(top_context)
                .filter(|limit| *limit > 0)
                .min(),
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
