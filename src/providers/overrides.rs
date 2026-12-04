use super::{
    CatalogModel, ChatPolicy, Compatibility, Limits, Modalities, Provider, Reasoning, Route, Sdk,
    base_url,
};
use anyhow::{Context, Result, ensure};
use reqwest::header::{HeaderName, HeaderValue};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::{collections::BTreeMap, io::Read};

#[derive(Deserialize)]
struct Document {
    providers: BTreeMap<String, Overlay>,
}

#[derive(Deserialize)]
struct Overlay {
    name: Option<String>,
    canonical: Option<String>,
    env: Option<Vec<String>>,
    package: Option<String>,
    #[serde(default)]
    settings: Settings,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    body: Map<String, Value>,
    #[serde(default)]
    models: BTreeMap<String, ModelOverlay>,
}

#[derive(Default, Deserialize)]
struct Settings {
    #[serde(rename = "baseURL")]
    base: Option<String>,
}

#[derive(Deserialize)]
struct ModelOverlay {
    name: Option<String>,
    #[serde(rename = "modelID")]
    wire_id: Option<String>,
    package: Option<String>,
    #[serde(default)]
    settings: Settings,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    body: Map<String, Value>,
    limit: Option<Limits>,
    modalities: Option<Modalities>,
    #[serde(rename = "toolCall")]
    tools: Option<bool>,
}

pub(super) fn load(providers: &mut BTreeMap<String, Provider>) -> Result<()> {
    let Some(path) = std::env::var_os("OPTIMAL_PROVIDERS_FILE") else {
        return Ok(());
    };
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .context("could not open OPTIMAL_PROVIDERS_FILE")?
        .take(1024 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= 1024 * 1024,
        "the provider configuration exceeds the size limit"
    );
    let document = serde_json::from_slice(&bytes).map_err(|error| {
        anyhow::anyhow!(
            "invalid provider configuration at line {}, column {}",
            error.line(),
            error.column()
        )
    })?;
    apply(providers, document)
}

fn apply(providers: &mut BTreeMap<String, Provider>, document: Document) -> Result<()> {
    let mut configured = BTreeMap::new();
    for (id, overlay) in document.providers {
        ensure!(valid_id(&id), "invalid provider ID in configuration");
        ensure!(
            id != super::OPENROUTER_ID,
            "configure a separate provider ID to override OpenRouter's endpoint"
        );
        let original = match overlay.canonical.as_deref() {
            Some(canonical) => Some(
                providers
                    .get(canonical)
                    .context("unknown canonical provider")?,
            ),
            None => providers.get(&id),
        };
        let mut provider = original.cloned().unwrap_or_default();
        if provider.chat_policy == ChatPolicy::OpenRouter {
            provider.chat_policy = ChatPolicy::Standard;
            if overlay.settings.base.is_some()
                || overlay
                    .models
                    .values()
                    .any(|model| model.settings.base.is_some())
            {
                provider.env.clear();
            }
        }
        if let Some(env) = overlay.env {
            ensure!(
                env.iter().all(|name| !name.is_empty()
                    && name
                        .bytes()
                        .all(|value| value.is_ascii_alphanumeric() || value == b'_')),
                "invalid provider environment variable name"
            );
            provider.env = env;
            provider.custom_auth_env = true;
        }
        provider.name = overlay.name.unwrap_or_else(|| {
            if provider.name.is_empty() {
                id.clone()
            } else {
                std::mem::take(&mut provider.name)
            }
        });
        check_headers(&overlay.headers)?;
        provider.headers.extend(overlay.headers);
        provider.body.extend(overlay.body);
        let package = overlay.package.as_deref();
        let configured_base = overlay.settings.base.as_deref();
        if configured_base.is_some() || package.is_some() {
            for model in provider
                .models
                .values_mut()
                .filter(|model| model.kind == "chat")
            {
                apply_route(&id, model, package, configured_base)?;
            }
        }
        for (key, model) in overlay.models {
            ensure!(
                !key.is_empty() && key.len() <= 256 && !key.chars().any(char::is_control),
                "invalid configured model ID"
            );
            check_headers(&model.headers)?;
            let entry = provider
                .models
                .entry(key.clone())
                .or_insert_with(|| new_model(&key));
            if let Some(id) = model.wire_id {
                entry.id = id;
            }
            if let Some(name) = model.name {
                entry.name = name;
            }
            if let Some(limit) = model.limit {
                entry.limit = limit;
            }
            if let Some(modalities) = model.modalities {
                entry.modalities = modalities;
            }
            if let Some(tools) = model.tools {
                entry.tools = tools;
            }
            entry.headers.extend(model.headers);
            entry.body.extend(model.body);
            apply_route(
                &id,
                entry,
                model.package.as_deref().or(package),
                model.settings.base.as_deref().or(configured_base),
            )?;
        }
        ensure!(
            !provider.models.is_empty(),
            "configured provider {id} needs at least one model"
        );
        configured.insert(id, provider);
    }
    providers.extend(configured);
    Ok(())
}

fn apply_route(
    id: &str,
    model: &mut CatalogModel,
    package: Option<&str>,
    base: Option<&str>,
) -> Result<()> {
    let base = base
        .map(|base| base_url(id, base).map(|url| url.to_string()))
        .transpose()?;
    if package.is_none() && !model.routes.is_empty() {
        if let Some(base) = base {
            for route in &mut model.routes {
                route.base_url = Some(base.clone());
                route.configured_endpoint = true;
            }
        }
        return Ok(());
    }
    let package = package.unwrap_or("@opencode/ai/providers/openai-compatible");
    let protocol = match package {
        "@opencode/ai/providers/openai-compatible" | "@opencode/ai/providers/openai/chat" => {
            "chat-completions"
        }
        "@opencode/ai/providers/openai"
        | "@opencode/ai/providers/openai/responses"
        | "@opencode/ai/providers/openai-compatible/responses" => "responses",
        "@opencode/ai/providers/anthropic" | "@opencode/ai/providers/anthropic-compatible" => {
            "messages"
        }
        _ => anyhow::bail!("configured provider {id} uses an unsupported native package"),
    };
    let configured_endpoint = base.is_some();
    let base_url = base.or_else(|| {
        model
            .routes
            .iter()
            .find(|route| route.protocol == protocol)?
            .base_url
            .clone()
    });
    ensure!(
        base_url.is_some(),
        "configured provider {id} needs a settings.baseURL for {protocol}"
    );
    model.routes = vec![Route {
        protocol: protocol.into(),
        base_url,
        native: true,
        sdk: Sdk {
            opencodeai: Some(package.into()),
            ..Sdk::default()
        },
        compatibility: Compatibility::default(),
        configured_endpoint,
    }];
    Ok(())
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id.bytes().all(|value| {
            value.is_ascii_lowercase() || value.is_ascii_digit() || matches!(value, b'_' | b'-')
        })
}

fn check_headers(headers: &BTreeMap<String, String>) -> Result<()> {
    ensure!(
        headers.iter().all(
            |(name, value)| HeaderName::from_bytes(name.as_bytes()).is_ok()
                && HeaderValue::from_str(value).is_ok()
        ),
        "invalid configured provider header"
    );
    Ok(())
}

fn new_model(id: &str) -> CatalogModel {
    CatalogModel {
        id: id.into(),
        name: id.into(),
        kind: "chat".into(),
        status: None,
        modalities: Modalities {
            input: vec!["text".into()],
            output: vec!["text".into()],
        },
        limit: Limits {
            context: None,
            input: None,
            output: None,
        },
        tools: false,
        free: false,
        reasoning: Reasoning::default(),
        recommended_api: None,
        routes: Vec::new(),
        headers: BTreeMap::new(),
        body: Map::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_openrouter_endpoint_does_not_inherit_the_builtin_key() {
        let definition: Provider = serde_json::from_str(
            r#"{
            "name":"OpenRouter", "env":["OPENROUTER_API_KEY"], "chat_policy":"openrouter",
            "models":{}
        }"#,
        )
        .unwrap();
        let mut providers = BTreeMap::from([("openrouter".into(), definition)]);
        let document = serde_json::from_str(
            r#"{"providers":{"custom":{
            "canonical":"openrouter", "package":"@opencode/ai/providers/openai-compatible",
            "settings":{"baseURL":"https://custom.invalid/v1"}, "models":{"alias":{}}
        }}}"#,
        )
        .unwrap();
        apply(&mut providers, document).unwrap();
        assert!(providers["custom"].env.is_empty());
        assert!(providers["custom"].chat_policy == ChatPolicy::Standard);
        assert_eq!(providers["openrouter"].env, ["OPENROUTER_API_KEY"]);
    }

    #[test]
    fn custom_provider_preserves_alias_and_resolves_native_route() {
        let mut providers = BTreeMap::new();
        let document = serde_json::from_str(
            r#"{"providers":{"custom":{
            "env":["CUSTOM_AUTH"], "package":"@opencode/ai/providers/openai-compatible/responses",
            "settings":{"baseURL":"https://example.invalid/v1"},
            "models":{"alias":{"modelID":"organization/model","toolCall":true}}
        }}}"#,
        )
        .unwrap();
        apply(&mut providers, document).unwrap();
        let provider = &providers["custom"];
        let model = &provider.models["alias"];
        assert!(provider.custom_auth_env && model.tools);
        assert_eq!(model.id, "organization/model");
        assert_eq!(
            super::super::chat::route("custom", provider.chat_policy, model)
                .unwrap()
                .protocol,
            "responses"
        );
    }
}
