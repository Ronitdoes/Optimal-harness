mod catalog;
mod chat;
mod codec;
#[cfg(feature = "keychain")]
pub mod copilot;
#[cfg(feature = "keychain")]
pub mod credentials;
mod diagnostics;
mod operation;
mod overrides;
mod sse;
mod transport;

pub use catalog::{
    CatalogModelSnapshot, CatalogProviderSnapshot, CatalogSnapshot, catalog_version,
    has_user_overrides, inspect_catalog, inspect_catalog_limited, is_provider_overridden,
    mutate_user_catalog, set_user_catalog_path,
};
pub use chat::discovery::{
    DiscoveredModel, FetchModelsError, fetch_live_models, probe_local_endpoint,
};
pub use operation::{Operation, OperationResult, ProviderJob, run_operation};
#[cfg(feature = "service")]
pub use operation::{generate_image, write_output};
pub use overrides::{CatalogMutation, ModelPatch, MutationSummary};

use anyhow::{Context, Result, ensure};
use optimal_core::model::{
    AccessError, BoxFuture, FinishReason, ModelCapabilities, ModelError, ModelProvider,
    ModelRequest, ModelSink, ReasoningCapabilities, ReasoningEffort,
};
use reqwest::{Client, RequestBuilder, Response, Url, header::HeaderValue};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc, time::Duration};

const OPENROUTER_ID: &str = "openrouter";
pub const DEFAULT_PROVIDER: &str = OPENROUTER_ID;

pub fn default_provider() -> String {
    DEFAULT_PROVIDER.into()
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ProviderInfo {
    pub id: String,
    pub name: String,
    pub env: Vec<String>,
    pub local: bool,
    pub chat: bool,
    pub operations: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelDisplayInfo {
    pub name: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub free: bool,
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ChatPolicy {
    #[default]
    Standard,
    #[serde(rename = "openrouter")]
    OpenRouter,
}

impl ChatPolicy {
    fn allows_provider_selected_output(self, model: &str) -> bool {
        self != Self::OpenRouter || !model.trim_start_matches('~').starts_with("moonshotai/kimi")
    }
}

#[derive(Clone, Deserialize, Default)]
struct Provider {
    name: String,
    env: Vec<String>,
    models: catalog::Models,
    #[serde(default)]
    chat_policy: ChatPolicy,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(skip)]
    body: serde_json::Map<String, serde_json::Value>,
    #[serde(skip)]
    custom_auth_env: bool,
}

#[derive(Clone, Deserialize)]
struct CatalogModel {
    id: String,
    name: String,
    #[serde(rename = "type")]
    kind: String,
    status: Option<String>,
    modalities: Modalities,
    limit: Limits,
    #[serde(default)]
    tools: bool,
    #[serde(default)]
    free: bool,
    #[serde(default)]
    reasoning: Reasoning,
    recommended_api: Option<String>,
    #[serde(default)]
    routes: Vec<Route>,
    #[serde(skip)]
    headers: BTreeMap<String, String>,
    #[serde(skip)]
    body: serde_json::Map<String, serde_json::Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Modalities {
    input: Vec<String>,
    output: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Limits {
    context: Option<u64>,
    input: Option<u64>,
    output: Option<u64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Reasoning {
    #[serde(default)]
    supported: bool,
    #[serde(default)]
    required: bool,
    #[serde(default)]
    effort: Vec<String>,
}

#[derive(Clone, Deserialize)]
struct Route {
    protocol: String,
    base_url: Option<String>,
    #[serde(default)]
    native: bool,
    #[serde(default)]
    sdk: Sdk,
    #[serde(default)]
    compatibility: Compatibility,
    #[serde(skip)]
    configured_endpoint: bool,
}

pub fn configuration_error() -> Option<String> {
    catalog::current().configuration_error.clone()
}

#[derive(Clone, Default, Deserialize)]
struct Sdk {
    opencodeai: Option<String>,
    aisdk: Option<String>,
}

#[derive(Clone, Default, Deserialize)]
struct Compatibility {
    reasoning_field: Option<String>,
    max_tokens_field: Option<String>,
}

#[derive(Serialize)]
pub struct CatalogEntry {
    pub id: String,
    pub name: String,
    pub operation: String,
    pub available: bool,
}

pub fn list() -> Vec<ProviderInfo> {
    let catalog = catalog::current();
    catalog
        .providers
        .iter()
        .filter(|(id, _)| !matches!(id.as_str(), "openai-codex" | "openai-chatgpt"))
        .map(|(id, provider)| ProviderInfo {
            id: id.clone(),
            name: provider.name.clone(),
            env: provider.env.clone(),
            local: local_base(id).is_some(),
            chat: local_base(id).is_some()
                || provider
                    .models
                    .values()
                    .any(|model| chat::route(id, provider.chat_policy, model).is_some()),
            operations: operation::supported_operations(id, provider),
        })
        .collect()
}

fn provider(id: &str) -> Result<Arc<Provider>> {
    if !catalog::has_overrides() {
        return catalog::fast_provider(id)
            .map(Arc::new)
            .with_context(|| format!("unknown provider {id}"));
    }
    catalog::current()
        .providers
        .get(id)
        .filter(|_| !matches!(id, "openai-codex" | "openai-chatgpt"))
        .cloned()
        .with_context(|| format!("unknown provider {id}"))
}

pub fn environment_names(id: &str) -> Result<Vec<String>> {
    Ok(provider(id)?.env.clone())
}

pub fn credential_environment(name: &std::ffi::OsStr) -> bool {
    let upper = name.to_string_lossy().to_ascii_uppercase();
    if !catalog::has_overrides() {
        return catalog::is_static_credential(&upper);
    }
    catalog::current().credential_names.contains(&upper)
}

fn credential_name(name: &str) -> bool {
    ["KEY", "TOKEN", "SECRET", "PASSWORD", "CREDENTIAL", "_PAT"]
        .iter()
        .any(|part| name.contains(part))
}

pub fn credential_status(id: &str) -> Result<(bool, bool)> {
    let provider = provider(id)?;
    #[cfg(feature = "keychain")]
    let saved = crate::credentials::load_provider(id)?.is_some();
    #[cfg(not(feature = "keychain"))]
    let saved = false;
    Ok((
        saved,
        environment_key(id, &provider).is_some()
            || id == "amazon-bedrock" && chat::aws_environment_configured(),
    ))
}

pub struct CredentialStatus {
    pub saved: bool,
    pub environment: bool,
    pub unavailable: bool,
}

pub async fn provider_credentials(id: &str) -> Result<CredentialStatus> {
    #[cfg(all(unix, feature = "keychain"))]
    let status = {
        let name = id.to_owned();
        tokio::task::spawn_blocking(move || credential_status(&name)).await?
    };
    #[cfg(not(all(unix, feature = "keychain")))]
    let status = credential_status(id);
    match status {
        Ok((saved, environment)) => Ok(CredentialStatus {
            saved,
            environment,
            unavailable: false,
        }),
        #[cfg(all(unix, feature = "keychain"))]
        Err(error)
            if matches!(
                error.downcast_ref::<credentials::CredentialError>(),
                Some(credentials::CredentialError::Unavailable)
            ) =>
        {
            Ok(CredentialStatus {
                saved: false,
                environment: import_environment_key(id)?.is_some()
                    || id == "amazon-bedrock" && chat::aws_environment_configured(),
                unavailable: true,
            })
        }
        Err(error) => Err(error),
    }
}

pub fn import_environment_key(id: &str) -> Result<Option<String>> {
    let provider = provider(id)?;
    Ok(environment_key(id, &provider))
}

pub fn entries(id: &str) -> Result<Vec<CatalogEntry>> {
    let definition = provider(id)?;
    Ok(definition
        .models
        .iter()
        .map(|(key, model)| CatalogEntry {
            id: key.clone(),
            name: model.name.clone(),
            operation: model.kind.clone(),
            available: chat::route(id, definition.chat_policy, model).is_some()
                || operation::catalog_route(id, model).is_some(),
        })
        .collect())
}

pub fn chat_models(id: &str) -> Result<Vec<ModelCapabilities>> {
    Ok(chat_models_in(id, provider(id)?.as_ref()))
}

pub fn chat_model_metadata(id: &str) -> Result<BTreeMap<String, ModelDisplayInfo>> {
    let definition = provider(id)?;
    Ok(definition
        .models
        .iter()
        .filter_map(|(key, model)| {
            chat::route(id, definition.chat_policy, model).map(|_| {
                (
                    key.clone(),
                    ModelDisplayInfo {
                        name: model.name.clone(),
                        free: model.free,
                    },
                )
            })
        })
        .collect())
}

pub async fn configured_providers() -> Result<Vec<String>> {
    tokio::task::spawn_blocking(|| {
        let catalog = catalog::current();
        let mut ids = std::collections::BTreeSet::new();
        ids.insert(DEFAULT_PROVIDER.to_owned());
        #[cfg(feature = "keychain")]
        for id in crate::credentials::list_saved_providers() {
            if !matches!(id.as_str(), "openai-codex" | "openai-chatgpt")
                && catalog.providers.contains_key(&id)
            {
                ids.insert(id);
            }
        }
        for (id, provider) in &catalog.providers {
            if matches!(id.as_str(), "openai-codex" | "openai-chatgpt") {
                continue;
            }
            if environment_key(id, provider).is_some()
                || (id == "amazon-bedrock" && chat::aws_environment_configured())
                || (catalog.user_provider_ids.contains(id)
                    && is_loopback_no_auth_provider(provider))
            {
                ids.insert(id.clone());
            }
        }
        ids.into_iter().collect()
    })
    .await
    .context("provider discovery interrupted")
}

fn chat_models_in(id: &str, definition: &Provider) -> Vec<ModelCapabilities> {
    definition
        .models
        .iter()
        .filter_map(|(key, model)| {
            chat::route(id, definition.chat_policy, model).map(|_| model.capabilities(key))
        })
        .collect()
}

pub fn validate_bundled_chat_model(id: &str, model: &str) -> Result<()> {
    let definition = provider(id)?;
    let selected = definition
        .models
        .find(model)
        .filter(|entry| chat::route(id, definition.chat_policy, entry).is_some())
        .with_context(|| {
            format!("Model {id}/{model} is unavailable. Select an available model.")
        })?;
    let _ = selected;
    Ok(())
}

impl CatalogModel {
    fn capabilities(&self, key: &str) -> ModelCapabilities {
        let reasoning = self.reasoning.supported.then(|| ReasoningCapabilities {
            mandatory: self.reasoning.required,
            efforts: self
                .reasoning
                .effort
                .iter()
                .filter_map(|effort| {
                    serde_json::from_value::<ReasoningEffort>(serde_json::Value::String(
                        effort.clone(),
                    ))
                    .ok()
                })
                .collect(),
            default_effort: None,
            default_enabled: None,
        });
        ModelCapabilities {
            id: key.into(),
            supports_tools: self.tools,
            supports_reasoning: self.reasoning.supported,
            reasoning,
            input_modalities: self
                .modalities
                .input
                .iter()
                .map(|value| {
                    if value.starts_with("image/") {
                        "image".into()
                    } else {
                        value.clone()
                    }
                })
                .collect(),
            output_modalities: self.modalities.output.clone(),
            context_tokens: self.limit.context.filter(|value| *value > 0),
            max_input_tokens: self.limit.input.filter(|value| *value > 0),
            max_output_tokens: self.limit.output.filter(|value| *value > 0),
        }
    }
}

fn local_base(id: &str) -> Option<&'static str> {
    match id {
        "ollama" => Some("http://127.0.0.1:11434/v1"),
        "lmstudio" => Some("http://127.0.0.1:1234/v1"),
        "vllm" => Some("http://127.0.0.1:8000/v1"),
        "llamacpp" => Some("http://127.0.0.1:8080/v1"),
        _ => None,
    }
}

fn is_loopback_url(raw: &str) -> bool {
    Url::parse(raw.trim_end_matches('/'))
        .ok()
        .is_some_and(|url| {
            matches!(url.scheme(), "http" | "https")
                && url
                    .host_str()
                    .is_some_and(|host| matches!(host, "127.0.0.1" | "localhost" | "[::1]"))
        })
}

fn configured_local_base(provider: &Provider) -> Option<String> {
    provider
        .models
        .values()
        .flat_map(|model| model.routes.iter())
        .filter(|route| route.configured_endpoint)
        .find_map(|route| route.base_url.as_deref().filter(|url| is_loopback_url(url)))
        .map(str::to_owned)
}

fn is_loopback_no_auth_provider(provider: &Provider) -> bool {
    provider.env.is_empty() && configured_local_base(provider).is_some()
}

pub fn local_provider_endpoint(id: &str) -> Option<String> {
    let default = local_base(id).map(str::to_owned);
    if !catalog::has_overrides() {
        return default;
    }
    provider(id)
        .ok()
        .and_then(|definition| configured_local_base(&definition))
        .or(default)
}

pub fn is_local_provider(id: &str) -> bool {
    if local_base(id).is_some() {
        return true;
    }
    if !catalog::has_overrides() {
        return false;
    }
    provider(id)
        .ok()
        .is_some_and(|definition| is_loopback_no_auth_provider(&definition))
}

pub fn is_single_slot_local(id: &str) -> bool {
    if id == "llamacpp" {
        return true;
    }
    if !catalog::has_overrides() {
        return false;
    }
    provider(id).ok().is_some_and(|definition| {
        is_loopback_no_auth_provider(&definition)
            && configured_local_base(&definition)
                .and_then(|raw| Url::parse(&raw).ok())
                .is_some_and(|url| url.port_or_known_default() == Some(8080))
    })
}

fn environment_key(id: &str, provider: &Provider) -> Option<String> {
    if provider.custom_auth_env {
        return provider.env.iter().find_map(|name| read_key(name));
    }
    let names = match id {
        "azure" => &["AZURE_API_KEY", "AZURE_OPENAI_API_KEY"][..],
        "amazon-bedrock" => &["AWS_BEARER_TOKEN_BEDROCK"][..],
        "google-vertex" => &["GOOGLE_OAUTH_ACCESS_TOKEN"][..],
        "cloudflare-workers-ai" => &[
            "CLOUDFLARE_API_KEY",
            "CLOUDFLARE_WORKERS_AI_TOKEN",
            "CLOUDFLARE_API_TOKEN",
        ][..],
        "cloudflare-ai-gateway" => &["CLOUDFLARE_API_TOKEN", "CF_AIG_TOKEN"][..],
        _ => &[],
    };
    if !names.is_empty() {
        return names.iter().find_map(|name| read_key(name));
    }
    provider
        .env
        .iter()
        .filter(|name| credential_name(name))
        .find_map(|name| read_key(name))
}

fn read_key(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
}

async fn provider_key(id: &str) -> Result<Option<String>> {
    #[cfg(all(unix, feature = "keychain"))]
    {
        let id = id.to_owned();
        tokio::task::spawn_blocking(move || saved_or_environment(&id)).await?
    }
    #[cfg(not(all(unix, feature = "keychain")))]
    saved_or_environment(id)
}

fn saved_or_environment(id: &str) -> Result<Option<String>> {
    let provider = provider(id)?;
    #[cfg(feature = "keychain")]
    match crate::credentials::load_provider(id) {
        Ok(Some(key)) => return Ok(Some(key.to_string())),
        Ok(None) => (),
        #[cfg(unix)]
        Err(credentials::CredentialError::Unavailable) => {
            let key = environment_key(id, &provider);
            if key.is_none()
                && !provider.env.is_empty()
                && local_base(id).is_none()
                && id != "opencode"
                && !(id == "amazon-bedrock" && chat::aws_environment_configured())
            {
                return Err(credentials::CredentialError::Unavailable.into());
            }
            return Ok(key);
        }
        Err(error) => return Err(error.into()),
    }
    Ok(environment_key(id, &provider))
}

fn base_url(id: &str, configured: &str) -> Result<Url> {
    let url = Url::parse(configured.trim_end_matches('/')).context("invalid provider endpoint")?;
    let local = url
        .host_str()
        .is_some_and(|host| matches!(host, "127.0.0.1" | "localhost" | "[::1]"));
    ensure!(
        url.scheme() == "https" || url.scheme() == "http" && local,
        "provider endpoints require HTTPS or a loopback address"
    );
    ensure!(
        url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "invalid provider endpoint"
    );
    ensure!(!id.is_empty(), "a provider ID is required");
    Ok(url)
}

fn endpoint(base: &Url, segments: &[&str]) -> Result<Url, ModelError> {
    let mut url = base.clone();
    url.path_segments_mut()
        .map_err(|_| ModelError::Request("invalid provider endpoint"))?
        .pop_if_empty()
        .extend(segments);
    Ok(url)
}

fn client(base: &Url) -> Result<Client, ModelError> {
    static HTTPS_CLIENT: std::sync::LazyLock<std::result::Result<Client, ()>> =
        std::sync::LazyLock::new(|| {
            Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .connect_timeout(Duration::from_secs(10))
                .read_timeout(Duration::from_secs(90))
                .pool_max_idle_per_host(8)
                .tcp_nodelay(true)
                .build()
                .map_err(|_| ())
        });
    static LOCAL_HTTP_CLIENT: std::sync::LazyLock<std::result::Result<Client, ()>> =
        std::sync::LazyLock::new(|| {
            Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .connect_timeout(Duration::from_secs(10))
                .read_timeout(Duration::from_secs(90))
                .pool_max_idle_per_host(8)
                .tcp_nodelay(true)
                .no_proxy()
                .build()
                .map_err(|_| ())
        });
    let pool = if base.scheme() == "http" {
        &*LOCAL_HTTP_CLIENT
    } else {
        &*HTTPS_CLIENT
    };
    pool.as_ref().cloned().map_err(|()| ModelError::Transport)
}

fn authenticate(
    request: RequestBuilder,
    header: &'static str,
    key: Option<&str>,
) -> Result<RequestBuilder, ModelError> {
    let Some(key) = key else { return Ok(request) };
    let mut value = if header == "authorization" {
        HeaderValue::from_str(&format!("Bearer {key}"))
    } else {
        HeaderValue::from_str(key)
    }
    .map_err(|_| ModelError::Request("invalid provider API key"))?;
    value.set_sensitive(true);
    Ok(request.header(header, value))
}

async fn checked(response: Response) -> Result<Response, ModelError> {
    if response.status().is_success() {
        return Ok(response);
    }
    let status = response.status().as_u16();
    let kind = match status {
        401 => AccessError::Unauthorized,
        402 => AccessError::InsufficientCredits,
        403 => AccessError::Forbidden,
        429 => AccessError::RateLimited,
        500..=599 => AccessError::Unavailable,
        _ => AccessError::Other,
    };
    let retry_after = response
        .headers()
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
        .and_then(|seconds| seconds.parse::<u64>().ok())
        .map(Duration::from_secs);
    Err(ModelError::Http {
        status,
        kind,
        retry_after,
    })
}

async fn read_bytes(mut response: Response, limit: usize) -> Result<Vec<u8>, ModelError> {
    let mut data = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| ModelError::Interrupted)?
    {
        if data.len() + chunk.len() > limit {
            return Err(ModelError::Protocol("response exceeds the size limit"));
        }
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}

async fn read_json<T: serde::de::DeserializeOwned>(response: Response) -> Result<T, ModelError> {
    let bytes = read_bytes(response, 32 * 1024 * 1024).await?;
    serde_json::from_slice(&bytes).map_err(|_| ModelError::Protocol("invalid provider JSON"))
}

pub async fn connect(id: &str, model: &str) -> Result<Box<dyn ModelProvider>> {
    Ok(Box::new(chat::Chat::connect(id, model).await?))
}

pub async fn models(id: &str) -> Result<Vec<ModelCapabilities>> {
    if let Some(base) = local_provider_endpoint(id).filter(|_| local_base(id).is_some()) {
        return chat::discover(id, &base).await;
    }
    chat_models(id)
}

#[cfg(all(windows, feature = "desktop"))]
pub async fn public_context_windows(id: &str) -> Result<BTreeMap<String, u64>, ModelError> {
    if id != OPENROUTER_ID {
        return Err(ModelError::Request("public context catalog is unavailable"));
    }
    Ok(chat_models(id)
        .map_err(|_| ModelError::Protocol("missing bundled OpenRouter models"))?
        .into_iter()
        .filter_map(|model| model.context_tokens.map(|limit| (model.id, limit)))
        .collect())
}

pub struct OpenRouter {
    gateway: transport::GatewayClient,
    definition: Arc<Provider>,
    catalog: BTreeMap<String, ModelCapabilities>,
}

impl OpenRouter {
    pub async fn connect_configured() -> anyhow::Result<Self> {
        let key = provider_key(OPENROUTER_ID)
            .await?
            .context("set an OpenRouter API key in the keychain or environment")?;
        Ok(Self::connect(&key).await?)
    }

    pub async fn connect(api_key: &str) -> Result<Self, ModelError> {
        let definition = provider(OPENROUTER_ID)
            .map_err(|_| ModelError::Protocol("missing bundled OpenRouter provider"))?;
        Self::with_definition(api_key, definition, true, transport::CHAT_ATTEMPTS)
    }

    pub fn models(&self) -> impl Iterator<Item = &ModelCapabilities> {
        self.catalog.values()
    }

    fn with_definition(
        api_key: &str,
        definition: Arc<Provider>,
        https_only: bool,
        attempts: u32,
    ) -> Result<Self, ModelError> {
        let gateway = transport::GatewayClient::new(api_key, https_only, attempts)?;
        let catalog = chat_models_in(OPENROUTER_ID, &definition)
            .into_iter()
            .map(|model| (model.id.clone(), model))
            .collect();
        Ok(Self {
            gateway,
            definition,
            catalog,
        })
    }

    async fn chat(&self, model: &str) -> Result<chat::Chat, ModelError> {
        if !self.catalog.contains_key(model) {
            return Err(ModelError::Request(
                "OpenRouter model is unavailable. Select an available model.",
            ));
        }
        chat::Chat::connect_model(
            OPENROUTER_ID,
            model,
            &self.definition,
            |_| Ok(None),
            Some(self.gateway.clone()),
        )
        .await
        .map_err(|error| {
            error
                .downcast::<ModelError>()
                .unwrap_or(ModelError::Request("invalid OpenRouter model route"))
        })
    }
}

impl ModelProvider for OpenRouter {
    fn name(&self) -> &str {
        OPENROUTER_ID
    }

    fn capabilities(&self, model: &str) -> Option<&ModelCapabilities> {
        self.catalog.get(model)
    }

    fn supports_trailing_feedback(&self) -> bool {
        true
    }

    fn allows_provider_selected_output(&self, model: &str) -> bool {
        self.catalog.contains_key(model)
            && self
                .definition
                .chat_policy
                .allows_provider_selected_output(model)
    }

    fn stream<'a>(
        &'a self,
        request: ModelRequest<'a>,
        emit: &'a mut ModelSink<'_>,
    ) -> BoxFuture<'a, Result<FinishReason, ModelError>> {
        self.stream_with_limit(request, emit, transport::CHAT_ATTEMPTS)
    }

    fn stream_with_limit<'a>(
        &'a self,
        request: ModelRequest<'a>,
        emit: &'a mut ModelSink<'_>,
        max_requests: u32,
    ) -> BoxFuture<'a, Result<FinishReason, ModelError>> {
        Box::pin(async move {
            self.chat(request.model)
                .await?
                .stream_with_limit(request, emit, max_requests)
                .await
        })
    }
}

#[cfg(any(test, feature = "test-support"))]
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub mod transport_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_catalog_resolves_providers_previously_found_only_in_the_cache() {
        for id in [
            "amd-tokenlab",
            "concentrate",
            "kimchi",
            "primalabs",
            "tencent-token-plan-intl",
            "tokenharbor",
        ] {
            assert!(
                entries(id).unwrap().iter().any(|model| model.available),
                "{id}"
            );
        }
        assert!(
            entries("tokenharbor")
                .unwrap()
                .iter()
                .any(|model| { model.id == "deepseek-v4.1-flash:free" && model.available })
        );
    }

    #[test]
    fn bundled_catalog_preserves_reference_models_and_distinguishes_supported_routes() {
        let providers = list();
        assert!(providers.len() >= 329);
        assert!(
            providers
                .iter()
                .any(|item| item.id == "ollama" && item.local)
        );
        assert!(
            providers
                .iter()
                .any(|item| item.id == "llamacpp" && item.local && item.chat)
        );
        assert!(is_local_provider("llamacpp"));
        assert!(is_single_slot_local("llamacpp"));
        assert!(!is_single_slot_local("ollama"));
        assert!(!providers.iter().any(|item| item.id == "openai-codex"));

        let openai = chat_models("openai").unwrap();
        assert!(
            openai
                .iter()
                .any(|model| model.id == "gpt-5.1" && model.supports_tools)
        );
        assert!(
            entries("openrouter")
                .unwrap()
                .iter()
                .any(|model| model.operation == "video" && model.available)
        );
        assert!(
            entries("amazon-bedrock")
                .unwrap()
                .iter()
                .any(|model| model.available && model.operation == "chat")
        );
        assert!(
            entries("perplexity")
                .unwrap()
                .iter()
                .any(|model| model.id == "sonar" && model.available)
        );
        assert!(credential_environment("openrouter_api_key".as_ref()));
        assert!(credential_environment("ANTHROPIC_API_KEY".as_ref()));
        assert!(credential_environment("AWS_SESSION_TOKEN".as_ref()));
        assert!(!credential_environment("AZURE_RESOURCE_NAME".as_ref()));
    }

    #[test]
    fn bundled_gateways_expose_supported_models_and_protect_their_keys() {
        for (id, key, model) in [
            ("infron", "INFRON_API_KEY", "z-ai/glm-5.3:free"),
            ("openference", "OPENFERENCE_API_KEY", "GLM-5.3"),
            (
                "crowllm",
                "CROWLLM_API_KEY",
                "deepseek-ai/deepseek-v4.1-flash-1017",
            ),
        ] {
            assert!(
                list()
                    .iter()
                    .any(|provider| provider.id == id && provider.chat)
            );
            assert!(credential_environment(key.as_ref()));
            assert!(
                chat_models(id)
                    .unwrap()
                    .iter()
                    .any(|entry| entry.id == model)
            );
        }
        assert!(entries("openference").unwrap().iter().any(|model| {
            model.id == "Gemini 3 Pro Image" && model.operation == "image" && !model.available
        }));
        assert!(
            entries("google")
                .unwrap()
                .iter()
                .any(|model| { model.id == "gemini-2.5-flash" && !model.available })
        );
    }

    #[test]
    fn bundled_infron_catalog_includes_marketplace_models_and_legacy_sessions() {
        let catalog = entries("infron").unwrap();
        assert_eq!(catalog.len(), 579);
        assert_eq!(chat_models("infron").unwrap().len(), 265);
        for id in [
            "moonshotai/kimi-k3.1-pro:free",
            "z-ai/glm-5.3:free",
            "qwen/qwen3.8-27b:free",
            "subq/savant-1.4",
            "z-ai/glm-5.4",
        ] {
            assert!(
                catalog
                    .iter()
                    .any(|entry| entry.id == id && entry.available)
            );
        }
        assert!(
            catalog
                .iter()
                .any(|entry| entry.id == "qwen/qwen-image-3.0/pro/text-to-image"
                    && entry.operation == "image"
                    && !entry.available)
        );
        assert!(
            catalog
                .iter()
                .any(|entry| entry.id == "deepseek/deepseek-v4.1-flash:free" && !entry.available)
        );
    }
}
