use super::{
    CatalogModel, ChatPolicy, Provider, Route, authenticate, base_url, checked, client, codec,
    endpoint, local_base, provider, saved_or_environment, sse, transport,
};
use crate::model::{
    BoxFuture, Content, FinishReason, ModelCapabilities, ModelError, ModelEvent, ModelProvider,
    ModelRequest, ModelSink, ReasoningSetting, Role, TokenUsage,
};
use anyhow::{Context, Result, ensure};
use reqwest::{
    Client, Url,
    header::{HeaderMap, HeaderName, HeaderValue},
};
use serde::Deserialize;
use serde_json::{Value, json};

mod bedrock;
mod cloud;
mod gemini;
mod sigv4;

pub(super) use sigv4::aws_environment_configured;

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

pub(super) fn catalog_model_route<'a>(
    id: &str,
    key: &str,
    definition: &'a Provider,
) -> Result<(&'a CatalogModel, &'a Route)> {
    definition
        .models
        .get(key)
        .and_then(|model| route(id, definition.chat_policy, model).map(|route| (model, route)))
        .with_context(|| format!("Model {id}/{key} is unavailable. Select an available model."))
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
        Self::connect_with_credential(id, key, saved_or_environment).await
    }

    async fn connect_with_credential(
        id: &str,
        key: &str,
        credential: impl Fn(&str) -> Result<Option<String>>,
    ) -> Result<Self> {
        let definition = provider(id)?;
        Self::connect_model(id, key, &definition, credential, None).await
    }

    pub(super) async fn connect_model(
        id: &str,
        key: &str,
        definition: &Provider,
        credential: impl Fn(&str) -> Result<Option<String>>,
        gateway: Option<transport::GatewayClient>,
    ) -> Result<Self> {
        let configured_model = definition.models.get(key);
        let mut headers = HeaderMap::new();
        for (name, value) in definition.headers.iter().chain(
            configured_model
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
        if let Some(model) = configured_model {
            body.extend(model.body.clone());
        }
        let (model, wire_model, format, base, reasoning_field, max_tokens_field, free) =
            if let Some(base) = local_base(id) {
                let model = discover(id, base)
                    .await?
                    .into_iter()
                    .find(|model| model.id == key)
                    .with_context(|| format!("model {key} was not found on {id}"))?;
                (
                    model,
                    key.to_owned(),
                    Format::Chat,
                    base.to_owned(),
                    None,
                    None,
                    false,
                )
            } else {
                let (model, selected_route) = catalog_model_route(id, key, definition)?;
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
            credential(id)?.or_else(|| (id == "opencode" && free).then(|| "public".into()))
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

#[derive(Deserialize)]
struct LocalModels {
    data: Vec<LocalModel>,
}

#[derive(Deserialize)]
struct LocalModel {
    id: String,
    max_model_len: Option<u64>,
}

pub(super) async fn discover(id: &str, base: &str) -> Result<Vec<ModelCapabilities>> {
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
        let catalog: Value = super::read_json(checked(response).await?).await?;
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
    let models: LocalModels = super::read_json(checked(response).await?).await?;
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
    let tags: Value = super::read_json(checked(response).await?).await?;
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
        let details: Value = super::read_json(checked(response).await?).await?;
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

fn local_model(id: String, context_tokens: Option<u64>, supports_tools: bool) -> ModelCapabilities {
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

impl ModelProvider for Chat {
    fn name(&self) -> &str {
        &self.id
    }

    fn capabilities(&self, model: &str) -> Option<&ModelCapabilities> {
        (model == self.model.id).then_some(&self.model)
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
        Box::pin(async move {
            let attempts = self
                .gateway
                .as_ref()
                .map_or(transport::CHAT_ATTEMPTS, |gateway| gateway.attempts);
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
                    .stream_once(request.clone(), &mut sink, &mut retry_allowed)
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
    ) -> Result<FinishReason, ModelError> {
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
        let mut body = match self.format {
            Format::Chat => {
                let mut body = codec::encode_chat(
                    &request,
                    &self.id,
                    &self.wire_model,
                    self.policy,
                    self.reasoning_field.as_deref(),
                    self.max_tokens_field.as_deref(),
                )?;
                if self.id == "openai" {
                    body["stream_options"] = json!({"include_usage":true});
                }
                body
            }
            Format::Responses => encode_responses(&request, &self.wire_model)?,
            Format::Messages => encode_messages(&request, &self.wire_model, &self.id)?,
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
        let bytes = serde_json::to_vec(&body)
            .map_err(|_| ModelError::Request("could not encode the model request"))?;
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
        if !content_type
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| {
                value
                    .split(';')
                    .next()
                    .is_some_and(|part| part.trim().eq_ignore_ascii_case("text/event-stream"))
            })
        {
            return Err(ModelError::Protocol("expected an SSE response"));
        }
        let mut decoder = sse::Decoder::default();
        let mut chat = codec::StreamCodec::default();
        let mut native = NativeStream::default();
        let mut gemini = gemini::Stream::default();
        let sap = matches!(self.cloud, Some(cloud::Cloud::Sap { .. }));
        let mut budget = sse::StreamBudget::default();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| ModelError::Interrupted)?
        {
            budget.consume(chunk.len())?;
            decoder.push(&chunk, |data| match self.format {
                Format::Chat if sap => {
                    if let Some(frame) = cloud::sap_frame(data)? {
                        chat.push(&frame, emit)?;
                    }
                    Ok(())
                }
                Format::Chat => chat.push(data, emit),
                Format::Responses | Format::Messages => native.push(self.format, data, emit),
                Format::Gemini => gemini.push(data, emit),
                Format::Converse => unreachable!("Converse uses AWS event frames"),
            })?;
        }
        if decoder.has_partial_frame() {
            return Err(ModelError::Interrupted);
        }
        match self.format {
            Format::Chat => chat.finish_with_eof(sap),
            Format::Gemini => gemini.finish(emit),
            _ => native.finish(),
        }
    }
}

fn parse_tool_input(arguments: &str) -> Value {
    match serde_json::from_str::<Value>(arguments) {
        Ok(Value::Object(map)) => Value::Object(map),
        Ok(other) => json!({ "_raw": other }),
        Err(_) => json!({ "_raw": arguments }),
    }
}

fn encode_responses(request: &ModelRequest<'_>, model: &str) -> Result<Value, ModelError> {
    let mut input = Vec::new();
    for message in request.messages {
        if message.role == Role::Tool {
            for part in &message.content {
                if let Content::ToolResult { call_id, result } = part {
                    input.push(json!({
                        "type": "function_call_output",
                        "call_id": call_id,
                        "output": result.to_string(),
                    }));
                }
            }
            continue;
        }
        let role = match message.role {
            Role::System | Role::Developer => "developer",
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Tool => unreachable!(),
        };
        let mut text = Vec::new();
        for part in &message.content {
            match part {
                Content::Text { text: value } => text.push(json!({
                    "type": if role == "assistant" { "output_text" } else { "input_text" },
                    "text": value,
                })),
                Content::Image { url } if role == "user" => {
                    text.push(json!({"type":"input_image","image_url":url,"detail":"auto"}))
                }
                _ => (),
            }
        }
        if !text.is_empty() {
            input.push(json!({"role":role,"content":text}));
        }
        for part in &message.content {
            if let Content::ToolCall(call) = part {
                input.push(json!({
                    "type": "function_call",
                    "name": call.name,
                    "call_id": call.id,
                    "arguments": call.arguments,
                }));
            }
        }
    }
    let mut body = json!({"model":model,"input":input,"stream":true,"store":false});
    if let Some(limit) = request.max_output_tokens {
        body["max_output_tokens"] = json!(limit);
    }
    if !request.tools.is_empty() {
        body["tools"] = json!(request.tools.iter().map(|tool| {
            json!({"type":"function","name":tool.name,"description":tool.description,"parameters":tool.schema(),"strict":false})
        }).collect::<Vec<_>>());
    }
    if let Some(choice) = request.tool_choice {
        body["tool_choice"] = json!(choice);
    }
    if let ReasoningSetting::Effort(effort) = request.reasoning {
        body["reasoning"] = json!({"effort":effort,"summary":"auto"});
    }
    Ok(body)
}

fn encode_messages(
    request: &ModelRequest<'_>,
    model: &str,
    provider: &str,
) -> Result<Value, ModelError> {
    let mut system = Vec::new();
    let mut messages = Vec::<Value>::new();
    for message in request.messages {
        let mut content = Vec::new();
        if message.role == Role::Assistant
            && message.metadata.provider.as_deref() == Some(provider)
            && message.metadata.model.as_deref() == Some(request.model)
        {
            content.extend(
                message
                    .metadata
                    .continuation
                    .as_ref()
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter(|part| {
                        matches!(
                            part["type"].as_str(),
                            Some("thinking" | "redacted_thinking")
                        )
                    })
                    .cloned(),
            );
        }
        for part in &message.content {
            match part {
                Content::Text { text } => content.push(json!({"type":"text","text":text})),
                Content::Image { url } => {
                    let source = if let Some((mime, data)) = url.strip_prefix("data:").and_then(|value| value.split_once(";base64,")) {
                        json!({"type":"base64","media_type":mime,"data":data})
                    } else {
                        json!({"type":"url","url":url})
                    };
                    content.push(json!({"type":"image","source":source}));
                }
                Content::ToolCall(call) => {
                    let input = parse_tool_input(&call.arguments);
                    content.push(json!({"type":"tool_use","id":call.id,"name":call.name,"input":input}));
                }
                Content::ToolResult { call_id, result } => content.push(json!({"type":"tool_result","tool_use_id":call_id,"content":result.to_string()})),
                Content::Reasoning { .. } => (),
            }
        }
        if matches!(message.role, Role::System | Role::Developer) {
            system.extend(content);
        } else if !content.is_empty() {
            let role = if message.role == Role::Assistant {
                "assistant"
            } else {
                "user"
            };
            if let Some(previous) = messages.last_mut().filter(|item| item["role"] == role) {
                previous["content"].as_array_mut().unwrap().extend(content);
            } else {
                messages.push(json!({"role":role,"content":content}));
            }
        }
    }
    let mut body = json!({"model":model,"messages":messages,"stream":true,"max_tokens":request.max_output_tokens.unwrap_or(4096)});
    if !system.is_empty() {
        body["system"] = json!(system);
    }
    if !request.tools.is_empty() {
        body["tools"] = json!(request.tools.iter().map(|tool| {
            json!({"name":tool.name,"description":tool.description,"input_schema":tool.schema()})
        }).collect::<Vec<_>>());
        if let Some(crate::model::ToolChoice::None) = request.tool_choice {
            body["tool_choice"] = json!({"type":"none"});
        }
    }
    if let ReasoningSetting::Effort(effort) = request.reasoning {
        body["thinking"] = json!({"type":"adaptive"});
        body["output_config"] = json!({"effort":effort});
    }
    Ok(body)
}

struct ThinkingBlock {
    block: Value,
    thinking: String,
    signature: String,
}

#[derive(Default)]
struct NativeStream {
    started: bool,
    terminal: bool,
    reason: Option<FinishReason>,
    tools: bool,
    prompt_tokens: u64,
    thinking: std::collections::BTreeMap<u32, ThinkingBlock>,
}

fn anthropic_input_tokens(usage: &Value) -> Option<u64> {
    let base = usage["input_tokens"].as_u64();
    let cache_creation = usage["cache_creation_input_tokens"].as_u64();
    let cache_read = usage["cache_read_input_tokens"].as_u64();
    if base.is_none() && cache_creation.is_none() && cache_read.is_none() {
        return None;
    }
    Some(
        base.unwrap_or(0)
            .saturating_add(cache_creation.unwrap_or(0))
            .saturating_add(cache_read.unwrap_or(0)),
    )
}

impl NativeStream {
    fn push(
        &mut self,
        format: Format,
        data: &str,
        emit: &mut ModelSink<'_>,
    ) -> Result<(), ModelError> {
        if self.terminal {
            if matches!(format, Format::Responses) && data.trim() == "[DONE]" {
                return Ok(());
            }
            return Err(ModelError::Protocol("data after the terminal event"));
        }
        let event: Value = serde_json::from_str(data)
            .map_err(|_| ModelError::Protocol("malformed stream event"))?;
        let kind = event["type"]
            .as_str()
            .ok_or(ModelError::Protocol("missing stream event type"))?;
        if matches!(kind, "error" | "response.failed") {
            let code = codec::provider_error_code(&event["code"])
                .or_else(|| codec::provider_error_code(&event["error"]["code"]))
                .or_else(|| codec::provider_error_code(&event["error"]["type"]))
                .or_else(|| codec::provider_error_code(&event["response"]["error"]["code"]));
            return Err(ModelError::Provider { code });
        }
        let index = |value: &Value| {
            value
                .as_u64()
                .and_then(|n| n.try_into().ok())
                .ok_or(ModelError::Protocol("invalid content block index"))
        };
        match (format, kind) {
            (Format::Responses, "response.created") => {
                self.start(&event["response"]["id"], emit)?
            }
            (Format::Messages, "message_start") => {
                self.start(&event["message"]["id"], emit)?;
                self.prompt_tokens =
                    anthropic_input_tokens(&event["message"]["usage"]).unwrap_or(0);
            }
            (Format::Responses, "response.output_text.delta") => {
                text_event(&event["delta"], ModelEvent::TextDelta, emit)?
            }
            (Format::Responses, "response.reasoning_summary_text.delta") => {
                text_event(&event["delta"], ModelEvent::ReasoningDelta, emit)?
            }
            (Format::Responses, "response.output_item.added")
                if event["item"]["type"] == "function_call" =>
            {
                let item = &event["item"];
                self.tool(
                    index(&event["output_index"])?,
                    &item["call_id"],
                    &item["name"],
                    emit,
                )?;
            }
            (Format::Responses, "response.function_call_arguments.delta") => {
                let index = index(&event["output_index"])?;
                text_event(
                    &event["delta"],
                    |delta| ModelEvent::ToolArgumentsDelta { index, delta },
                    emit,
                )?;
            }
            (Format::Responses, "response.completed" | "response.incomplete") => {
                self.reason = Some(if kind == "response.incomplete" {
                    match event["response"]["incomplete_details"]["reason"].as_str() {
                        Some("max_output_tokens") => FinishReason::Length,
                        Some("content_filter") => FinishReason::ContentFilter,
                        _ => return Err(ModelError::Interrupted),
                    }
                } else if self.tools {
                    FinishReason::ToolCalls
                } else {
                    FinishReason::Stop
                });
                let usage = &event["response"]["usage"];
                self.prompt_tokens = usage["input_tokens"].as_u64().unwrap_or(0);
                if !usage.is_null() {
                    self.usage(usage, emit)?;
                }
                self.terminal = true;
            }
            (Format::Messages, "content_block_start") => {
                let block = &event["content_block"];
                if block["type"] == "tool_use" {
                    let index = index(&event["index"])?;
                    self.tool(index, &block["id"], &block["name"], emit)?;
                    if block["input"]
                        .as_object()
                        .is_some_and(|input| !input.is_empty())
                    {
                        emit(ModelEvent::ToolArgumentsDelta {
                            index,
                            delta: block["input"].to_string(),
                        })?;
                    }
                } else if block["type"] == "text"
                    && block["text"].as_str().is_some_and(|text| !text.is_empty())
                {
                    text_event(&block["text"], ModelEvent::TextDelta, emit)?;
                } else if matches!(
                    block["type"].as_str(),
                    Some("thinking" | "redacted_thinking")
                ) {
                    let thinking = block["thinking"].as_str().unwrap_or_default().to_owned();
                    let signature = block["signature"].as_str().unwrap_or_default().to_owned();
                    self.thinking.insert(
                        index(&event["index"])?,
                        ThinkingBlock {
                            block: block.clone(),
                            thinking,
                            signature,
                        },
                    );
                }
            }
            (Format::Messages, "content_block_delta") => {
                let delta = &event["delta"];
                match delta["type"].as_str() {
                    Some("text_delta") => text_event(&delta["text"], ModelEvent::TextDelta, emit)?,
                    Some("thinking_delta" | "signature_delta") => {
                        let thinking = delta["type"] == "thinking_delta";
                        let field = if thinking { "thinking" } else { "signature" };
                        let value = delta[field]
                            .as_str()
                            .ok_or(ModelError::Protocol("invalid thinking delta"))?;
                        let block = self
                            .thinking
                            .get_mut(&index(&event["index"])?)
                            .ok_or(ModelError::Protocol("thinking delta without a block"))?;
                        if thinking {
                            block.thinking.push_str(value);
                            emit(ModelEvent::ReasoningDelta(value.into()))?;
                        } else {
                            block.signature.push_str(value);
                        }
                    }
                    Some("input_json_delta") => {
                        let index = index(&event["index"])?;
                        text_event(
                            &delta["partial_json"],
                            |delta| ModelEvent::ToolArgumentsDelta { index, delta },
                            emit,
                        )?;
                    }
                    _ => (),
                }
            }
            (Format::Messages, "content_block_stop") => {
                if let Some(mut entry) = self.thinking.remove(&index(&event["index"])?) {
                    if entry.block["type"] == "thinking" {
                        entry.block["thinking"] = json!(entry.thinking);
                        if !entry.signature.is_empty() || entry.block.get("signature").is_some() {
                            entry.block["signature"] = json!(entry.signature);
                        }
                    }
                    emit(ModelEvent::ContinuationDelta(json!([entry.block])))?;
                }
            }
            (Format::Messages, "message_delta") => {
                if let Some(reason) = event["delta"]["stop_reason"].as_str() {
                    self.reason = Some(match reason {
                        "end_turn" | "stop_sequence" => FinishReason::Stop,
                        "tool_use" => FinishReason::ToolCalls,
                        "max_tokens" => FinishReason::Length,
                        "refusal" => FinishReason::ContentFilter,
                        other => FinishReason::Unknown(other.into()),
                    });
                }
                if let Some(input) = anthropic_input_tokens(&event["usage"]) {
                    self.prompt_tokens = input;
                }
                self.usage(&event["usage"], emit)?;
            }
            (Format::Messages, "message_stop") => self.terminal = true,
            _ => (),
        }
        Ok(())
    }

    fn start(&mut self, id: &Value, emit: &mut ModelSink<'_>) -> Result<(), ModelError> {
        if std::mem::replace(&mut self.started, true) {
            return Err(ModelError::Protocol("duplicate stream start"));
        }
        emit(ModelEvent::Started {
            request_id: id.as_str().map(str::to_owned),
        })
    }

    fn tool(
        &mut self,
        index: u32,
        id: &Value,
        name: &Value,
        emit: &mut ModelSink<'_>,
    ) -> Result<(), ModelError> {
        let id = id
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or(ModelError::Protocol("missing tool call ID"))?;
        let name = name
            .as_str()
            .filter(|name| !name.is_empty())
            .ok_or(ModelError::Protocol("missing tool name"))?;
        self.tools = true;
        emit(ModelEvent::ToolCallStarted {
            index,
            id: id.into(),
            name: name.into(),
        })
    }

    fn usage(&self, usage: &Value, emit: &mut ModelSink<'_>) -> Result<(), ModelError> {
        let completion_tokens = usage["output_tokens"].as_u64().unwrap_or(0);
        emit(ModelEvent::UsageUpdated(TokenUsage {
            prompt_tokens: self.prompt_tokens,
            completion_tokens,
            total_tokens: self.prompt_tokens.saturating_add(completion_tokens),
            cost: None,
        }))
    }

    fn finish(self) -> Result<FinishReason, ModelError> {
        if !self.started || !self.terminal || !self.thinking.is_empty() {
            return Err(ModelError::Interrupted);
        }
        self.reason.ok_or(ModelError::Interrupted)
    }
}

fn text_event(
    value: &Value,
    event: impl FnOnce(String) -> ModelEvent,
    emit: &mut ModelSink<'_>,
) -> Result<(), ModelError> {
    emit(event(
        value
            .as_str()
            .ok_or(ModelError::Protocol("invalid stream delta"))?
            .into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn bundled_native_gateways_stream_tool_calls_with_exact_model_ids() {
        use tokio::{
            io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
            net::TcpListener,
        };

        for (id, model, host) in [
            ("infron", "z-ai/glm-5.3:free", "llm.onerouter.pro"),
            ("openference", "GLM-5.3", "api.openference.com"),
            (
                "crowllm",
                "deepseek-ai/deepseek-v4.1-flash-1017",
                "crowllm.com",
            ),
        ] {
            let mut chat =
                Chat::connect_with_credential(id, model, |_| Ok(Some("fixture-key".into())))
                    .await
                    .unwrap();
            assert_eq!(chat.url.host_str(), Some(host));
            assert_eq!(chat.url.path(), "/v1/chat/completions");
            assert!(chat.model.supports_tools);
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            chat.url = Url::parse(&format!("http://{address}{}", chat.url.path())).unwrap();
            chat.client = client(&chat.url).unwrap();

            let server = tokio::spawn(async move {
                let (socket, _) = listener.accept().await.unwrap();
                let mut socket = BufReader::new(socket);
                let mut line = String::new();
                socket.read_line(&mut line).await.unwrap();
                assert_eq!(line.trim_end(), "POST /v1/chat/completions HTTP/1.1");
                let mut headers = std::collections::BTreeMap::new();
                loop {
                    line.clear();
                    assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    let (name, value) = line.split_once(':').unwrap();
                    headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
                }
                assert_eq!(headers["authorization"], "Bearer fixture-key");
                let mut body = vec![0; headers["content-length"].parse().unwrap()];
                socket.read_exact(&mut body).await.unwrap();
                let body: Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(body["model"], model);
                assert_eq!(body["stream"], true);
                assert_eq!(body["tools"][0]["function"]["name"], "example");

                let body = concat!(
                    "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"example\",\"arguments\":\"{}\"}}]},\"finish_reason\":null}]}\n\n",
                    "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
                    "data: [DONE]\n\n",
                );
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len(),
                );
                socket
                    .get_mut()
                    .write_all(response.as_bytes())
                    .await
                    .unwrap();
            });

            let request = ModelRequest {
                model,
                messages: &[crate::model::Message::text(
                    Role::User,
                    "Run the example tool",
                )],
                tools: &[crate::tools::ToolDefinition {
                    name: "example".into(),
                    description: "Fixture tool".into(),
                    fields: Default::default(),
                }],
                tool_choice: None,
                max_output_tokens: Some(256),
                reasoning: ReasoningSetting::Auto,
            };
            let finish = chat.stream(request, &mut |_| Ok(())).await.unwrap();
            assert_eq!(finish, FinishReason::ToolCalls);
            server.await.unwrap();
        }
    }

    #[test]
    fn responses_dispatch_requires_terminal_event() {
        let mut stream = NativeStream::default();
        let mut sink = |_| Ok(());
        stream
            .push(
                Format::Responses,
                r#"{"type":"response.created","response":{"id":"response_1"}}"#,
                &mut sink,
            )
            .unwrap();
        stream.push(Format::Responses,
            r#"{"type":"response.output_item.added","output_index":1,"item":{"type":"function_call","call_id":"call_1","name":"example"}}"#, &mut sink).unwrap();
        stream.push(Format::Responses,
            r#"{"type":"response.function_call_arguments.delta","output_index":1,"delta":"{}"}"#, &mut sink).unwrap();
        assert!(matches!(stream.finish(), Err(ModelError::Interrupted)));
    }

    #[test]
    fn messages_restore_signed_thinking_for_the_same_provider_and_model() {
        let mut stream = NativeStream::default();
        let mut continuation = None;
        let mut sink = |event| {
            if let ModelEvent::ContinuationDelta(value) = event {
                continuation = Some(value);
            }
            Ok(())
        };
        for frame in [
            r#"{"type":"message_start","message":{"id":"msg_1","usage":{"input_tokens":12}}}"#,
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"reason"}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"signed"}}"#,
            r#"{"type":"content_block_stop","index":0}"#,
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":3}}"#,
            r#"{"type":"message_stop"}"#,
        ] {
            stream.push(Format::Messages, frame, &mut sink).unwrap();
        }
        assert_eq!(stream.finish().unwrap(), FinishReason::Stop);
        let mut message = crate::model::Message::text(Role::Assistant, "answer");
        message.metadata.provider = Some("anthropic".into());
        message.metadata.model = Some("fixture".into());
        message.metadata.continuation = continuation;
        let request = ModelRequest {
            model: "fixture",
            messages: &[message],
            tools: &[],
            tool_choice: None,
            max_output_tokens: None,
            reasoning: ReasoningSetting::Auto,
        };
        let same = encode_messages(&request, "fixture", "anthropic").unwrap();
        assert_eq!(same["messages"][0]["content"][0]["signature"], "signed");
        let other = encode_messages(&request, "fixture", "another").unwrap();
        assert_eq!(other["messages"][0]["content"][0]["type"], "text");
    }

    #[test]
    fn messages_usage_includes_anthropic_prompt_cache_tokens() {
        let mut stream = NativeStream::default();
        let mut latest_usage = None;
        let mut sink = |event| {
            if let ModelEvent::UsageUpdated(usage) = event {
                latest_usage = Some(usage);
            }
            Ok(())
        };
        for frame in [
            r#"{"type":"message_start","message":{"id":"msg_cache","usage":{"input_tokens":5,"cache_creation_input_tokens":1200,"cache_read_input_tokens":45000}}}"#,
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"ok"}}"#,
            r#"{"type":"content_block_stop","index":0}"#,
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":17}}"#,
            r#"{"type":"message_stop"}"#,
        ] {
            stream.push(Format::Messages, frame, &mut sink).unwrap();
        }
        assert_eq!(stream.finish().unwrap(), FinishReason::Stop);
        let usage = latest_usage.unwrap();
        assert_eq!(usage.prompt_tokens, 46_205);
        assert_eq!(usage.completion_tokens, 17);
        assert_eq!(usage.total_tokens, 46_222);
    }

    #[test]
    fn responses_ignores_trailing_done_after_completion() {
        let mut stream = NativeStream::default();
        let mut sink = |_| Ok(());
        for frame in [
            r#"{"type":"response.created","response":{"id":"resp_1"}}"#,
            r#"{"type":"response.output_text.delta","delta":"hello"}"#,
            r#"{"type":"response.completed","response":{"id":"resp_1","usage":{"input_tokens":10,"output_tokens":2}}}"#,
            "[DONE]",
        ] {
            stream.push(Format::Responses, frame, &mut sink).unwrap();
        }
        assert_eq!(stream.finish().unwrap(), FinishReason::Stop);
    }

    #[test]
    fn messages_and_gemini_keep_tools_for_tool_choice_none_and_recover_malformed_args() {
        let call = crate::model::Message {
            role: Role::Assistant,
            content: vec![Content::ToolCall(crate::model::ToolCall {
                id: "call_bad".into(),
                name: "read_file".into(),
                arguments: "{truncated".into(),
            })],
            metadata: Default::default(),
        };
        let result = crate::model::Message {
            role: Role::Tool,
            content: vec![Content::ToolResult {
                call_id: "call_bad".into(),
                result: json!({"status": "error"}),
            }],
            metadata: Default::default(),
        };
        let tools = [crate::tools::ToolDefinition {
            name: "read_file".into(),
            description: "Read a file".into(),
            fields: Default::default(),
        }];
        let messages = [call, result];
        let request = ModelRequest {
            model: "fixture",
            messages: &messages,
            tools: &tools,
            tool_choice: Some(crate::model::ToolChoice::None),
            max_output_tokens: None,
            reasoning: ReasoningSetting::Auto,
        };
        let anthropic = encode_messages(&request, "fixture", "anthropic").unwrap();
        assert_eq!(anthropic["tools"].as_array().unwrap().len(), 1);
        assert_eq!(anthropic["tool_choice"]["type"], "none");
        assert_eq!(
            anthropic["messages"][0]["content"][0]["input"]["_raw"],
            "{truncated"
        );
        let gemini_body = gemini::encode(&request).unwrap();
        assert_eq!(
            gemini_body["tools"][0]["functionDeclarations"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            gemini_body["toolConfig"]["functionCallingConfig"]["mode"],
            "NONE"
        );
        assert_eq!(
            gemini_body["contents"][0]["parts"][0]["functionCall"]["args"]["_raw"],
            "{truncated"
        );
    }

    #[test]
    fn messages_usage_only_delta_preserves_prior_stop_reason() {
        let mut stream = NativeStream::default();
        let mut sink = |_| Ok(());
        for frame in [
            r#"{"type":"message_start","message":{"id":"msg_u","usage":{"input_tokens":10}}}"#,
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"ok"}}"#,
            r#"{"type":"content_block_stop","index":0}"#,
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":2}}"#,
            r#"{"type":"message_delta","delta":{"stop_reason":null},"usage":{"output_tokens":3}}"#,
            r#"{"type":"message_stop"}"#,
        ] {
            stream.push(Format::Messages, frame, &mut sink).unwrap();
        }
        assert_eq!(stream.finish().unwrap(), FinishReason::Stop);
    }
}
