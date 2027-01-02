use super::{
    CatalogModel, ChatPolicy, Provider, Route, authenticate, base_url, checked, client, codec,
    endpoint, local_base, provider, provider_key, sse, transport,
};
use anyhow::{Context, Result, ensure};
use optimal_core::model::{
    BoxFuture, Content, FinishReason, ModelCapabilities, ModelError, ModelEvent, ModelProvider,
    ModelRequest, ModelSink, ReasoningSetting, Role, TokenUsage,
};
use reqwest::{
    Client, Url,
    header::{HeaderMap, HeaderName, HeaderValue},
};
use serde::Deserialize;
use serde_json::{Value, json};

mod bedrock;
mod cloud;
mod compaction;
pub(crate) mod discovery;
mod gemini;
mod requests;
mod sigv4;
mod streaming;

pub(super) use discovery::discover;
use requests::*;
pub(super) use sigv4::aws_environment_configured;
use streaming::*;

#[derive(Clone, Copy)]
enum Format {
    Chat,
    Responses,
    Messages,
    Gemini,
    Converse,
}

impl Format {
    fn from_route(id: &str, route: &Route) -> Option<Self> {
        if id != "azure" && template(id).is_none() {
            resolved_base(id, route)?;
        }
        match route.protocol.as_str() {
            "chat-completions" => Some(Self::Chat),
            "responses" => Some(Self::Responses),
            "messages" => Some(Self::Messages),
            "generate-content" if matches!(id, "google" | "google-vertex" | "neon") => {
                Some(Self::Gemini)
            }
            "converse" if id == "amazon-bedrock" => Some(Self::Converse),
            _ => None,
        }
    }

    fn path(self) -> &'static [&'static str] {
        match self {
            Self::Chat => &["chat", "completions"],
            Self::Responses => &["responses"],
            Self::Messages => &["messages"],
            Self::Gemini => &["models"],
            Self::Converse => &["model"],
        }
    }
}

fn resolved_base<'a>(id: &str, route: &'a Route) -> Option<&'a str> {
    let base = route.base_url.as_deref().or(match id {
        "openai" => Some("https://api.openai.com/v1"),
        "anthropic" => Some("https://api.anthropic.com/v1"),
        _ => None,
    })?;
    (!base.is_empty() && !base.contains(['{', '}']) && base_url(id, base).is_ok()).then_some(base)
}

fn template(id: &str) -> Option<&'static str> {
    match id {
        "cloudflare-workers-ai" => Some("CLOUDFLARE_ACCOUNT_ID"),
        "cloudflare-ai-gateway" => Some("CLOUDFLARE_ACCOUNT_ID"),
        "databricks" => Some("DATABRICKS_HOST"),
        "infomaniak" => Some("INFOMANIAK_PRODUCT_ID"),
        "snowflake-cortex" => Some("SNOWFLAKE_ACCOUNT"),
        "amazon-bedrock" => Some("AWS_REGION"),
        "google-vertex" => Some("GOOGLE_VERTEX_PROJECT"),
        "neon" => Some("NEON_AI_GATEWAY_BASE_URL"),
        "watsonx" => Some("WATSONX_REGION"),
        "sap-ai-core" => Some("AICORE_DEPLOYMENT_URL"),
        _ => None,
    }
}

fn provider_base(id: &str, route: &Route, format: Format) -> Result<String> {
    if route.configured_endpoint {
        return Ok(resolved_base(id, route)
            .context("the configured provider endpoint is invalid")?
            .to_owned());
    }
    if id == "sap-ai-core" {
        return std::env::var("AICORE_DEPLOYMENT_URL")
            .context("set AICORE_DEPLOYMENT_URL to your SAP orchestration deployment URL");
    }
    if id == "azure" {
        return azure_base(format);
    }
    if id == "google-vertex" {
        return vertex_base(route, format);
    }
    if id == "cloudflare-ai-gateway" {
        let account = slug_environment("CLOUDFLARE_ACCOUNT_ID")?;
        let gateway = slug_environment("CLOUDFLARE_GATEWAY_ID")?;
        return Ok(match format {
            Format::Chat => {
                format!("https://api.cloudflare.com/client/v4/accounts/{account}/ai/v1")
            }
            Format::Responses => {
                format!("https://gateway.ai.cloudflare.com/v1/{account}/{gateway}/openai")
            }
            Format::Messages => {
                format!("https://gateway.ai.cloudflare.com/v1/{account}/{gateway}/anthropic/v1")
            }
            _ => anyhow::bail!("this route is unavailable on Cloudflare AI Gateway"),
        });
    }
    if let Some(base) = resolved_base(id, route) {
        return Ok(base.to_owned());
    }
    let name = template(id).context("this provider route has no endpoint")?;
    let pattern = format!("${{{name}}}");
    let base = route
        .base_url
        .as_deref()
        .filter(|base| base.contains(&pattern))
        .context("this provider route has no endpoint template")?;
    let value = std::env::var(name)
        .or_else(|error| {
            if id == "amazon-bedrock" {
                std::env::var("AWS_DEFAULT_REGION").or_else(|_| Ok("us-east-1".to_owned()))
            } else {
                Err(error)
            }
        })
        .with_context(|| format!("set {name} to configure the provider endpoint"))?;
    if id == "neon" {
        let gateway = base_url(id, &value)?;
        return Ok(base.replace(&pattern, gateway.as_str().trim_end_matches('/')));
    }
    let value = if id == "databricks" {
        value.trim_start_matches("https://").trim_end_matches('/')
    } else {
        value.as_str()
    };
    ensure!(
        !value.is_empty()
            && value.bytes().all(|byte| byte.is_ascii_alphanumeric()
                || byte == b'-'
                || (id == "databricks" && byte == b'.')),
        "invalid {name}"
    );
    Ok(base.replace(&pattern, value))
}

fn slug_environment(name: &str) -> Result<String> {
    let value =
        std::env::var(name).with_context(|| format!("set {name} to configure the provider"))?;
    ensure!(
        !value.is_empty()
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')),
        "invalid {name}"
    );
    Ok(value)
}

fn vertex_base(route: &Route, format: Format) -> Result<String> {
    let template = route
        .base_url
        .as_deref()
        .context("the Vertex route has no endpoint")?;
    let project = std::env::var("GOOGLE_VERTEX_PROJECT")
        .or_else(|_| std::env::var("GOOGLE_CLOUD_PROJECT"))
        .context("set GOOGLE_VERTEX_PROJECT to your Google Cloud project ID")?;
    let location = std::env::var("GOOGLE_VERTEX_LOCATION").unwrap_or_else(|_| "global".into());
    for (name, value) in [("project", &project), ("location", &location)] {
        ensure!(
            !value.is_empty()
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'),
            "invalid Vertex {name}"
        );
    }
    let host = if location == "global" {
        "aiplatform.googleapis.com".into()
    } else {
        format!("{location}-aiplatform.googleapis.com")
    };
    ensure!(
        !matches!(format, Format::Messages),
        "Vertex Anthropic partner routes require a separate adapter"
    );
    Ok(template
        .replace("${GOOGLE_VERTEX_ENDPOINT}", &host)
        .replace("${GOOGLE_VERTEX_PROJECT}", &project)
        .replace("${GOOGLE_VERTEX_LOCATION}", &location))
}

pub(super) fn route<'a>(
    id: &str,
    policy: ChatPolicy,
    model: &'a CatalogModel,
) -> Option<&'a Route> {
    if model.kind != "chat"
        || model.status.as_deref() == Some("deprecated")
        || !model.modalities.input.iter().any(|item| item == "text")
        || !model.modalities.output.iter().any(|item| item == "text")
    {
        return None;
    }
    let eligible = |route: &&Route| {
        route.native || route.sdk.opencodeai.is_some() || route.sdk.aisdk.is_some()
    };
    let routes = model.routes.iter().filter(eligible);
    let selected = routes.clone().next();
    selected
        .filter(|route| routable(id, policy, route))
        .or_else(|| {
            routes.clone().find(|route| {
                Some(route.protocol.as_str()) == model.recommended_api.as_deref()
                    && routable(id, policy, route)
            })
        })
        .or_else(|| routes.into_iter().find(|route| routable(id, policy, route)))
}

fn routable(id: &str, policy: ChatPolicy, route: &Route) -> bool {
    Format::from_route(id, route).is_some_and(|format| {
        (id != "google-vertex"
            || matches!(format, Format::Gemini | Format::Chat | Format::Responses))
            && (policy != ChatPolicy::OpenRouter || matches!(format, Format::Chat))
    })
}

pub(super) struct Chat {
    id: String,
    model: ModelCapabilities,
    wire_model: String,
    url: Url,
    client: Client,
    key: Option<String>,
    format: Format,
    reasoning_field: Option<String>,
    max_tokens_field: Option<String>,
    headers: HeaderMap,
    body: serde_json::Map<String, Value>,
    cloud: Option<cloud::Cloud>,
    policy: ChatPolicy,
    gateway: Option<transport::GatewayClient>,
}

impl Chat {
    pub(super) async fn connect(id: &str, key: &str) -> Result<Self> {
        #[cfg(all(unix, feature = "keychain"))]
        {
            if local_base(id).is_none() {
                super::validate_bundled_chat_model(id, key)?;
            }
            let secret = provider_key(id).await?;
            Self::connect_with_credential(id, key, |_| Ok(secret)).await
        }
        #[cfg(not(all(unix, feature = "keychain")))]
        Self::connect_with_credential(id, key, super::saved_or_environment).await
    }

    async fn connect_with_credential(
        id: &str,
        key: &str,
        credential: impl FnOnce(&str) -> Result<Option<String>>,
    ) -> Result<Self> {
        let definition = provider(id)?;
        Self::connect_model(id, key, &definition, credential, None).await
    }

    pub(super) async fn connect_model(
        id: &str,
        key: &str,
        definition: &Provider,
        credential: impl FnOnce(&str) -> Result<Option<String>>,
        gateway: Option<transport::GatewayClient>,
    ) -> Result<Self> {
        let configured_model = definition.models.find(key);
        let mut headers = HeaderMap::new();
        for (name, value) in definition.headers.iter().chain(
            configured_model
                .as_deref()
                .into_iter()
                .flat_map(|model| &model.headers),
        ) {
            let mut value = HeaderValue::from_str(value).context("invalid provider header")?;
            value.set_sensitive(true);
            headers.insert(
                HeaderName::from_bytes(name.as_bytes()).context("invalid provider header name")?,
                value,
            );
        }
        let mut body = definition.body.clone();
        if let Some(model) = configured_model.as_deref() {
            body.extend(model.body.clone());
        }
        let (model, wire_model, format, base, reasoning_field, max_tokens_field, free) =
            if let Some(default_base) = local_base(id) {
                let base = configured_model
                    .as_deref()
                    .and_then(|entry| route(id, definition.chat_policy, entry))
                    .filter(|selected| selected.configured_endpoint)
                    .and_then(|selected| selected.base_url.clone())
                    .unwrap_or_else(|| default_base.to_owned());
                let compat = configured_model
                    .as_deref()
                    .and_then(|entry| route(id, definition.chat_policy, entry))
                    .map(|selected| selected.compatibility.clone())
                    .unwrap_or_default();
                let model = discover(id, &base)
                    .await?
                    .into_iter()
                    .find(|model| model.id == key)
                    .with_context(|| format!("model {key} was not found on {id}"))?;
                (
                    model,
                    key.to_owned(),
                    Format::Chat,
                    base,
                    compat.reasoning_field,
                    compat.max_tokens_field,
                    configured_model.as_deref().is_some_and(|entry| entry.free),
                )
            } else {
                let model = configured_model.as_deref().with_context(|| {
                    format!("Model {id}/{key} is unavailable. Select an available model.")
                })?;
                let selected_route =
                    route(id, definition.chat_policy, model).with_context(|| {
                        format!("Model {id}/{key} is unavailable. Select an available model.")
                    })?;
                let format =
                    Format::from_route(id, selected_route).context("invalid provider route")?;
                let base = provider_base(id, selected_route, format)?;
                (
                    model.capabilities(key),
                    model.id.clone(),
                    format,
                    base,
                    selected_route.compatibility.reasoning_field.clone(),
                    selected_route.compatibility.max_tokens_field.clone(),
                    model.free,
                )
            };
        let base = base_url(id, &base)?;
        let wire_model = if id == "cloudflare-ai-gateway" {
            match format {
                Format::Chat => wire_model.trim_start_matches("workers-ai/").to_owned(),
                Format::Responses => wire_model.trim_start_matches("openai/").to_owned(),
                Format::Messages => wire_model
                    .trim_start_matches("anthropic/")
                    .replace('.', "-"),
                _ => wire_model,
            }
        } else {
            wire_model
        };
        let mut key = if gateway.is_some() {
            None
        } else {
            {
                let _timer = optimal_core::perf::CREDENTIAL_NS.timer();
                credential(id)?
            }
            .or_else(|| (id == "opencode" && free).then(|| "public".into()))
        };
        let aws_signed = id == "amazon-bedrock" && key.is_none() && aws_environment_configured();
        if id == "amazon-bedrock" {
            ensure!(
                key.is_some() || aws_signed,
                "connect Bedrock with a Bedrock API key or AWS access key credentials"
            );
        }
        ensure!(
            gateway.is_some() || key.is_some() || aws_signed || definition.env.is_empty(),
            "connect {id} with an API key ({})",
            definition.env.join(", ")
        );
        let gateway = if definition.chat_policy == ChatPolicy::OpenRouter && gateway.is_none() {
            let token = key
                .take()
                .context("set the provider API key in the keychain or environment")?;
            Some(transport::GatewayClient::new(
                &token,
                true,
                transport::CHAT_ATTEMPTS,
            )?)
        } else {
            gateway
        };
        let (cloud, key) = if matches!(id, "watsonx" | "sap-ai-core")
            && configured_model
                .as_deref()
                .and_then(|model| route(id, definition.chat_policy, model))
                .is_some_and(|route| !route.configured_endpoint)
        {
            let (connection, token) = cloud::Cloud::connect(
                id,
                key.as_deref().context("a cloud credential is required")?,
            )
            .await?;
            (Some(connection), Some(token))
        } else {
            (None, key)
        };
        Ok(Self {
            id: id.into(),
            model,
            url: if let Some(cloud) = &cloud {
                cloud.url(&base)?
            } else if matches!(format, Format::Converse) {
                endpoint(&base, &["model", &wire_model, "converse-stream"])?
            } else if matches!(format, Format::Gemini) {
                let mut url = endpoint(
                    &base,
                    &[
                        "models",
                        &format!(
                            "{}:streamGenerateContent",
                            wire_model.trim_start_matches("models/")
                        ),
                    ],
                )?;
                url.query_pairs_mut().append_pair("alt", "sse");
                url
            } else {
                let mut url = endpoint(&base, format.path())?;
                if id == "azure" && !matches!(format, Format::Messages) {
                    url.query_pairs_mut().append_pair("api-version", "v1");
                }
                url
            },
            wire_model,
            client: match &gateway {
                Some(gateway) => gateway.client.clone(),
                None => client(&base)?,
            },
            key,
            format,
            reasoning_field,
            max_tokens_field,
            headers,
            body,
            cloud,
            policy: definition.chat_policy,
            gateway,
        })
    }
}

fn azure_base(format: Format) -> Result<String> {
    let resource = std::env::var("AZURE_RESOURCE_NAME")
        .context("set AZURE_RESOURCE_NAME to the Azure resource name")?;
    ensure!(
        !resource.is_empty()
            && resource
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'),
        "invalid AZURE_RESOURCE_NAME"
    );
    if matches!(format, Format::Messages) {
        Ok(format!(
            "https://{resource}.services.ai.azure.com/anthropic/v1"
        ))
    } else {
        Ok(format!("https://{resource}.openai.azure.com/openai/v1"))
    }
}

impl ModelProvider for Chat {
    fn supports_native_compaction(&self, model: &str) -> bool {
        self.id == "anthropic"
            && matches!(self.format, Format::Messages)
            && self.model.id == model
            && self.url.as_str() == "https://api.anthropic.com/v1/messages"
            && self.gateway.is_none()
            && self.cloud.is_none()
            && self.body.is_empty()
            && compaction::supported(&self.wire_model)
    }

    fn compact<'a>(
        &'a self,
        request: ModelRequest<'a>,
    ) -> BoxFuture<'a, Result<optimal_core::model::NativeSummary, ModelError>> {
        Box::pin(compaction::send(self, request))
    }

    fn name(&self) -> &str {
        &self.id
    }

    fn capabilities(&self, model: &str) -> Option<&ModelCapabilities> {
        (model == self.model.id).then_some(&self.model)
    }

    fn prefers_compaction_prefix(&self) -> bool {
        matches!(self.format, Format::Chat)
            && local_base(&self.id).is_some()
            && super::is_loopback_url(self.url.as_str())
    }

    fn supports_trailing_feedback(&self) -> bool {
        matches!(self.format, Format::Responses)
            || (matches!(self.format, Format::Chat)
                && matches!(self.id.as_str(), "tokenrouter" | "openrouter" | "deepseek"))
    }

    fn allows_provider_selected_output(&self, model: &str) -> bool {
        model == self.model.id
            && !matches!(self.format, Format::Messages)
            && self.policy.allows_provider_selected_output(model)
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
            let attempts = self
                .gateway
                .as_ref()
                .map_or(transport::CHAT_ATTEMPTS, |gateway| gateway.attempts)
                .min(max_requests);
            for attempt in 1..=attempts {
                let mut pending = Vec::new();
                let mut started_reply = false;
                let mut retry_allowed = true;
                let mut event_sink_failed = false;
                let mut sink = |event| {
                    let result = match event {
                        ModelEvent::RequestAttempted => emit(event),
                        ModelEvent::Started { .. } if !started_reply => {
                            if pending
                                .iter()
                                .any(|event| matches!(event, ModelEvent::Started { .. }))
                            {
                                return Err(ModelError::Protocol("duplicate message start"));
                            }
                            pending.push(event);
                            Ok(())
                        }
                        ModelEvent::UsageUpdated(_) if !started_reply => {
                            if let Some(previous @ ModelEvent::UsageUpdated(_)) = pending.last_mut()
                            {
                                *previous = event;
                            } else {
                                pending.push(event);
                            }
                            Ok(())
                        }
                        ModelEvent::TextDelta(ref text) | ModelEvent::ReasoningDelta(ref text)
                            if !started_reply && text.is_empty() =>
                        {
                            Ok(())
                        }
                        _ => {
                            started_reply = true;
                            pending
                                .drain(..)
                                .try_for_each(&mut *emit)
                                .and_then(|()| emit(event))
                        }
                    };
                    event_sink_failed |= result.is_err();
                    result
                };
                match self
                    .stream_once(request.clone(), &mut sink, &mut retry_allowed, attempt)
                    .await
                {
                    Ok(reason) => {
                        pending.into_iter().try_for_each(&mut *emit)?;
                        return Ok(reason);
                    }
                    Err(error) => {
                        let Some(delay) = transport::retry_delay(&error, attempt, attempts)
                            .filter(|_| retry_allowed && !started_reply && !event_sink_failed)
                        else {
                            return Err(error);
                        };
                        tokio::time::sleep(delay).await;
                    }
                }
            }
            Err(ModelError::Transport)
        })
    }
}

impl Chat {
    async fn stream_once(
        &self,
        request: ModelRequest<'_>,
        emit: &mut ModelSink<'_>,
        retry_allowed: &mut bool,
        attempt: u32,
    ) -> Result<FinishReason, ModelError> {
        let mut trace = crate::diagnostics::StreamTrace::begin(&self.id, &request, attempt);
        let model = self
            .capabilities(request.model)
            .ok_or(ModelError::Request("unknown model"))?;
        model.validate_reasoning(request.reasoning)?;
        if !request.tools.is_empty() && !model.supports_tools {
            return Err(ModelError::Request("model does not support tools"));
        }
        let mut request = request;
        let text_history;
        if !model.accepts_images()
            && request.messages.iter().any(|message| {
                !message.metadata.attachments.is_empty()
                    && message
                        .content
                        .iter()
                        .any(|part| matches!(part, Content::Image { .. }))
            })
        {
            text_history = request
                .messages
                .iter()
                .cloned()
                .map(|mut message| {
                    if message.metadata.attachments.is_empty() {
                        return message;
                    }
                    for (index, part) in message.content.iter_mut().enumerate() {
                        if matches!(part, Content::Image { .. }) {
                            let name = index
                                .checked_sub(1)
                                .and_then(|index| message.metadata.attachments.get(index));
                            *part = Content::Text {
                                text: name.map_or_else(
                                    || "[Image attachment]".into(),
                                    |name| format!("[Image attachment: {name}]"),
                                ),
                            };
                        }
                    }
                    message
                })
                .collect::<Vec<_>>();
            request.messages = &text_history;
        }
        let defer_tools = matches!(self.format, Format::Chat)
            && !request.tools.is_empty()
            && self.cloud.is_none()
            && !self.body.contains_key("tools");
        let bytes = if matches!(self.format, Format::Chat)
            && self.body.is_empty()
            && self.cloud.is_none()
            && (defer_tools || request.tools.is_empty())
        {
            codec::encode_chat_bytes(
                &request,
                &self.id,
                &self.wire_model,
                self.policy,
                self.reasoning_field.as_deref(),
                self.max_tokens_field.as_deref(),
                defer_tools,
            )?
        } else {
            let mut body = match self.format {
                Format::Chat => {
                    let mut body = codec::encode_chat(
                        &request,
                        &self.id,
                        &self.wire_model,
                        self.policy,
                        self.reasoning_field.as_deref(),
                        self.max_tokens_field.as_deref(),
                        defer_tools,
                    )?;
                    if self.id == "openai" {
                        body["stream_options"] = json!({"include_usage":true});
                    }
                    body
                }
                Format::Responses => encode_responses(&request, &self.wire_model)?,
                Format::Messages => messages_body(
                    &request,
                    &self.wire_model,
                    &self.id,
                    self.supports_native_compaction(request.model),
                )?,
                Format::Gemini => gemini::encode(&request)?,
                Format::Converse => bedrock::encode(&request)?,
            };
            if !self.body.is_empty() {
                body.as_object_mut()
                    .expect("chat requests are JSON objects")
                    .extend(self.body.clone());
            }
            if let Some(cloud) = &self.cloud {
                body = cloud.encode(body);
            }
            if defer_tools {
                codec::chat_bytes(&body, request.tools)
            } else {
                serde_json::to_vec(&body)
            }
            .map_err(|_| ModelError::Request("could not encode the model request"))?
        };
        optimal_core::perf::REQUEST_BYTES.add(bytes.len() as u64);
        let aws_body_hash =
            (self.id == "amazon-bedrock" && self.key.is_none()).then(|| sigv4::body_hash(&bytes));
        let http = self
            .client
            .post(self.url.clone())
            .header(
                "accept",
                if matches!(self.format, Format::Converse) {
                    "application/vnd.amazon.eventstream"
                } else {
                    "text/event-stream"
                },
            )
            .header("content-type", "application/json")
            .body(bytes);
        let http = if self.id == "github-copilot" {
            let initiator = if request
                .messages
                .last()
                .is_some_and(|message| message.role == Role::User)
            {
                "user"
            } else {
                "agent"
            };
            let mut http = http
                .header("user-agent", concat!("OPTIMAL/", env!("CARGO_PKG_VERSION")))
                .header("openai-intent", "conversation-edits")
                .header("x-github-api-version", "2026-08-01")
                .header("x-initiator", initiator)
                .header("x-interaction-type", "conversation-agent");
            if request.messages.iter().any(|message| {
                message
                    .content
                    .iter()
                    .any(|content| matches!(content, Content::Image { .. }))
            }) {
                http = http.header("copilot-vision-request", "true");
            }
            http
        } else {
            http
        };
        let http = match self.format {
            _ if aws_body_hash.is_some() => {
                let http = if matches!(self.format, Format::Messages) {
                    http.header("anthropic-version", "2023-06-01")
                } else {
                    http
                };
                sigv4::authenticate(http, &self.url, aws_body_hash.as_deref().unwrap())?
            }
            _ if self.id == "cloudflare-ai-gateway" => {
                if matches!(self.format, Format::Chat) {
                    authenticate(
                        http.header(
                            "cf-aig-gateway-id",
                            slug_environment("CLOUDFLARE_GATEWAY_ID").map_err(|_| {
                                ModelError::Request(
                                    "set CLOUDFLARE_GATEWAY_ID to configure the provider",
                                )
                            })?,
                        ),
                        "authorization",
                        self.key.as_deref(),
                    )?
                } else {
                    let mut value = reqwest::header::HeaderValue::from_str(&format!(
                        "Bearer {}",
                        self.key.as_deref().unwrap_or_default()
                    ))
                    .map_err(|_| ModelError::Request("invalid Cloudflare API key"))?;
                    value.set_sensitive(true);
                    let request = http.header("cf-aig-authorization", value);
                    if matches!(self.format, Format::Messages) {
                        request.header("anthropic-version", "2023-06-01")
                    } else {
                        request
                    }
                }
            }
            Format::Messages
                if matches!(
                    self.id.as_str(),
                    "amazon-bedrock" | "github-copilot" | "neon"
                ) =>
            {
                authenticate(
                    http.header("anthropic-version", "2023-06-01"),
                    "authorization",
                    self.key.as_deref(),
                )?
            }
            Format::Messages => authenticate(
                http.header("anthropic-version", "2023-06-01"),
                "x-api-key",
                self.key.as_deref(),
            )?,
            Format::Gemini if self.id == "google" => {
                authenticate(http, "x-goog-api-key", self.key.as_deref())?
            }
            _ if self.id == "azure" => authenticate(http, "api-key", self.key.as_deref())?,
            _ if self.id == "snowflake-cortex" => authenticate(
                http.header(
                    "x-snowflake-authorization-token-type",
                    "PROGRAMMATIC_ACCESS_TOKEN",
                ),
                "authorization",
                self.key.as_deref(),
            )?,
            _ => authenticate(http, "authorization", self.key.as_deref())?,
        };
        let http = if let Some(cloud) = &self.cloud {
            cloud.headers(http)
        } else {
            http
        };
        let http = http.headers(self.headers.clone());
        let http = if self.supports_native_compaction(request.model)
            && request
                .messages
                .iter()
                .any(|message| compaction::block(message, request.model, &self.id).is_some())
        {
            http.header("anthropic-beta", compaction::BETA)
        } else {
            http
        };
        let http = if let Some(gateway) = &self.gateway {
            gateway.authorize(http)
        } else {
            http
        };
        emit(ModelEvent::RequestAttempted)?;
        let response = http.send().await.map_err(|error| {
            if error.is_builder() {
                ModelError::Request("could not build provider request")
            } else {
                ModelError::Transport
            }
        })?;
        trace.set_http_status(response.status().as_u16());
        let mut response =
            transport::chat_response(response, self.gateway.is_some(), retry_allowed).await?;
        if matches!(self.format, Format::Converse) {
            return bedrock::stream(response, emit).await;
        }
        let mut content_types = response.headers().get_all("content-type").iter();
        let content_type = content_types.next();
        if self.gateway.is_some() && content_types.next().is_some() {
            return Err(ModelError::Protocol("duplicate stream Content-Type"));
        }
        let mime = content_type
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .unwrap_or_default()
            .trim();
        if mime.eq_ignore_ascii_case("application/json") {
            return Err(transport::json_stream_error(
                response,
                self.gateway.is_some(),
                retry_allowed,
            )
            .await);
        }
        if !mime.eq_ignore_ascii_case("text/event-stream") {
            return Err(ModelError::Protocol("expected an SSE response"));
        }
        let mut decoder = sse::Decoder::default();
        let mut chat = codec::StreamCodec::default();
        let mut native = NativeStream::default();
        let mut gemini = gemini::Stream::default();
        let sap = matches!(self.cloud, Some(cloud::Cloud::Sap { .. }));
        let mut budget = sse::StreamBudget::default();
        let stream_result = async {
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|_| ModelError::Interrupted)?
            {
                budget.consume(chunk.len())?;
                decoder.push(&chunk, |data| {
                    trace.record_sse(data);
                    let mut traced = |event: ModelEvent| {
                        trace.record_event(&event);
                        emit(event)
                    };
                    match self.format {
                        Format::Chat if sap => {
                            if let Some(frame) = cloud::sap_frame(data)? {
                                chat.push(&frame, &mut traced)?;
                            }
                            Ok(())
                        }
                        Format::Chat => chat.push(data, &mut traced),
                        Format::Responses | Format::Messages => {
                            native.push(self.format, data, &mut traced)
                        }
                        Format::Gemini => gemini.push(data, &mut traced),
                        Format::Converse => unreachable!("Converse uses AWS event frames"),
                    }
                })?;
            }
            if decoder.has_partial_frame() {
                return Err(ModelError::Interrupted);
            }
            match self.format {
                Format::Chat => chat.finish_with_eof(sap),
                Format::Gemini => {
                    let mut traced = |event: ModelEvent| {
                        trace.record_event(&event);
                        emit(event)
                    };
                    gemini.finish(&mut traced)
                }
                _ => native.finish(),
            }
        }
        .await;
        trace.finish(&stream_result);
        stream_result
    }
}

#[cfg(test)]
mod tests;
