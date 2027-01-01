use super::{
    CatalogModel, ChatPolicy, Compatibility, Limits, Modalities, Provider, Reasoning, Route, Sdk,
    base_url,
};
use anyhow::{Context, Result, ensure};
use reqwest::header::{HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{collections::BTreeMap, io::Read, path::Path};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Document {
    #[serde(default)]
    pub(crate) providers: BTreeMap<String, Overlay>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Overlay {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) canonical: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) env: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) package: Option<String>,
    #[serde(default, skip_serializing_if = "Settings::is_empty")]
    pub(crate) settings: Settings,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub(crate) body: Map<String, Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) models: BTreeMap<String, ModelOverlay>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) removed_models: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) replace_models: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) disabled: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Settings {
    #[serde(rename = "baseURL", default, skip_serializing_if = "Option::is_none")]
    pub(crate) base: Option<String>,
}

impl Settings {
    fn is_empty(&self) -> bool {
        self.base.is_none()
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct ModelOverlay {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) name: Option<String>,
    #[serde(rename = "modelID", default, skip_serializing_if = "Option::is_none")]
    pub(crate) wire_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) package: Option<String>,
    #[serde(default, skip_serializing_if = "Settings::is_empty")]
    pub(crate) settings: Settings,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub(crate) body: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) limit: Option<Limits>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) modalities: Option<Modalities>,
    #[serde(rename = "toolCall", default, skip_serializing_if = "Option::is_none")]
    pub(crate) tools: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) free: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) reasoning: Option<Reasoning>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) reasoning_field: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) status: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ModelPatch {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wire_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_modalities: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_modalities: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_supported: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_required: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_efforts: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum CatalogMutation {
    UpsertProvider {
        provider_id: String,
        name: Option<String>,
        canonical: Option<String>,
        base_url: Option<String>,
        protocol: Option<String>,
        env: Option<Vec<String>>,
        #[serde(default)]
        models: Vec<ModelPatch>,
    },
    UpsertModels {
        provider_id: String,
        #[serde(default)]
        models: Vec<ModelPatch>,
    },
    ReplaceModels {
        provider_id: String,
        #[serde(default)]
        models: Vec<ModelPatch>,
    },
    RemoveModels {
        provider_id: String,
        #[serde(default)]
        model_ids: Vec<String>,
    },
    ResetProvider {
        provider_id: String,
    },
    RemoveProvider {
        provider_id: String,
    },
    ResetAll,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MutationSummary {
    pub action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    pub models_added: usize,
    pub models_updated: usize,
    pub models_removed: usize,
    pub total_models: usize,
    pub version: u64,
}

fn protocol_to_package(protocol: &str) -> Result<&'static str> {
    match protocol {
        "chat-completions" | "openai-compatible" => Ok("@opencode/ai/providers/openai-compatible"),
        "responses" => Ok("@opencode/ai/providers/openai-compatible/responses"),
        "messages" => Ok("@opencode/ai/providers/anthropic-compatible"),
        _ => anyhow::bail!(
            "unsupported protocol {protocol:?}; use chat-completions, responses, or messages"
        ),
    }
}

fn patch_to_overlay(
    patch: ModelPatch,
    existing: Option<&ModelOverlay>,
) -> Result<(String, ModelOverlay)> {
    ensure!(
        !patch.id.is_empty() && patch.id.len() <= 256 && !patch.id.chars().any(char::is_control),
        "invalid configured model ID"
    );
    let mut overlay = existing.cloned().unwrap_or_default();
    if let Some(wire_id) = patch.wire_id {
        overlay.wire_id = Some(wire_id);
    }
    if let Some(name) = patch.name {
        overlay.name = Some(name);
    }
    if patch.context_tokens.is_some()
        || patch.max_input_tokens.is_some()
        || patch.max_output_tokens.is_some()
    {
        let mut limit = overlay.limit.unwrap_or(Limits {
            context: None,
            input: None,
            output: None,
        });
        if let Some(context) = patch.context_tokens {
            ensure!(context > 0, "context_tokens must be positive");
            limit.context = Some(context);
        }
        if let Some(input) = patch.max_input_tokens {
            ensure!(input > 0, "max_input_tokens must be positive");
            limit.input = Some(input);
        }
        if let Some(output) = patch.max_output_tokens {
            ensure!(output > 0, "max_output_tokens must be positive");
            limit.output = Some(output);
        }
        overlay.limit = Some(limit);
    }
    if patch.input_modalities.is_some() || patch.output_modalities.is_some() {
        let mut modalities = overlay.modalities.unwrap_or(Modalities {
            input: vec!["text".into()],
            output: vec!["text".into()],
        });
        if let Some(input) = patch.input_modalities {
            modalities.input = input;
        }
        if let Some(output) = patch.output_modalities {
            modalities.output = output;
        }
        overlay.modalities = Some(modalities);
    }
    if let Some(tools) = patch.tools {
        overlay.tools = Some(tools);
    }
    if let Some(free) = patch.free {
        overlay.free = Some(free);
    }
    if patch.reasoning_supported.is_some()
        || patch.reasoning_required.is_some()
        || patch.reasoning_efforts.is_some()
    {
        let mut reasoning = overlay.reasoning.unwrap_or_default();
        if let Some(supported) = patch.reasoning_supported {
            reasoning.supported = supported;
        }
        if let Some(required) = patch.reasoning_required {
            reasoning.required = required;
        }
        if let Some(efforts) = patch.reasoning_efforts {
            for effort in &efforts {
                ensure!(
                    matches!(
                        effort.as_str(),
                        "none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max"
                    ),
                    "invalid reasoning effort {effort:?}"
                );
            }
            if !efforts.is_empty() && patch.reasoning_supported.is_none() {
                reasoning.supported = true;
            }
            reasoning.effort = efforts;
        }
        overlay.reasoning = Some(reasoning);
    }
    if let Some(status) = patch.status {
        overlay.status = Some(status);
    }
    Ok((patch.id, overlay))
}

pub(super) fn apply_mutation(
    document: &mut Document,
    mutation: CatalogMutation,
    bundled: &BTreeMap<String, Provider>,
) -> Result<(String, Option<String>, usize, usize, usize)> {
    match mutation {
        CatalogMutation::UpsertProvider {
            provider_id,
            name,
            canonical,
            base_url: base,
            protocol,
            env,
            models,
        } => {
            ensure!(valid_id(&provider_id), "invalid provider ID");
            ensure!(
                provider_id != super::OPENROUTER_ID,
                "configure a separate provider ID to override OpenRouter's endpoint"
            );
            let overlay = document.providers.entry(provider_id.clone()).or_default();
            overlay.disabled = false;
            if let Some(name) = name {
                overlay.name = Some(name);
            }
            if let Some(canonical) = canonical {
                overlay.canonical = Some(canonical);
            }
            if let Some(base) = base {
                overlay.settings.base = Some(base);
            }
            if let Some(protocol) = protocol {
                overlay.package = Some(protocol_to_package(&protocol)?.to_owned());
            }
            if let Some(env) = env {
                overlay.env = Some(env);
            }
            let mut added = 0;
            let mut updated = 0;
            for patch in models {
                let existing = overlay.models.get(&patch.id);
                let existed = existing.is_some();
                let (id, model) = patch_to_overlay(patch, existing)?;
                overlay.removed_models.retain(|removed| removed != &id);
                overlay.models.insert(id, model);
                if existed {
                    updated += 1;
                } else {
                    added += 1;
                }
            }
            Ok((
                "upsert_provider".into(),
                Some(provider_id),
                added,
                updated,
                0,
            ))
        }
        CatalogMutation::UpsertModels {
            provider_id,
            models,
        } => {
            ensure!(valid_id(&provider_id), "invalid provider ID");
            ensure!(!models.is_empty(), "provide at least one model to upsert");
            let overlay = document.providers.entry(provider_id.clone()).or_default();
            overlay.disabled = false;
            let mut added = 0;
            let mut updated = 0;
            for patch in models {
                let existing = overlay.models.get(&patch.id);
                let existed = existing.is_some();
                let (id, model) = patch_to_overlay(patch, existing)?;
                overlay.removed_models.retain(|removed| removed != &id);
                overlay.models.insert(id, model);
                if existed {
                    updated += 1;
                } else {
                    added += 1;
                }
            }
            Ok(("upsert_models".into(), Some(provider_id), added, updated, 0))
        }
        CatalogMutation::ReplaceModels {
            provider_id,
            models,
        } => {
            ensure!(valid_id(&provider_id), "invalid provider ID");
            ensure!(
                !models.is_empty(),
                "replace_models requires at least one model"
            );
            let overlay = document.providers.entry(provider_id.clone()).or_default();
            overlay.disabled = false;
            let removed = overlay.models.len();
            overlay.models.clear();
            overlay.removed_models.clear();
            overlay.replace_models = true;
            let mut added = 0;
            for patch in models {
                let (id, model) = patch_to_overlay(patch, None)?;
                overlay.models.insert(id, model);
                added += 1;
            }
            Ok((
                "replace_models".into(),
                Some(provider_id),
                added,
                0,
                removed,
            ))
        }
        CatalogMutation::RemoveModels {
            provider_id,
            model_ids,
        } => {
            ensure!(valid_id(&provider_id), "invalid provider ID");
            ensure!(
                !model_ids.is_empty(),
                "provide at least one model ID to remove"
            );
            let overlay = document.providers.entry(provider_id.clone()).or_default();
            let mut removed = 0;
            for id in model_ids {
                if overlay.models.remove(&id).is_some() {
                    removed += 1;
                }
                if !overlay.removed_models.contains(&id) {
                    overlay.removed_models.push(id);
                }
            }
            Ok(("remove_models".into(), Some(provider_id), 0, 0, removed))
        }
        CatalogMutation::ResetProvider { provider_id } => {
            ensure!(valid_id(&provider_id), "invalid provider ID");
            let removed = document.providers.remove(&provider_id).is_some() as usize;
            Ok(("reset_provider".into(), Some(provider_id), 0, 0, removed))
        }
        CatalogMutation::RemoveProvider { provider_id } => {
            ensure!(valid_id(&provider_id), "invalid provider ID");
            ensure!(
                provider_id != super::OPENROUTER_ID,
                "OpenRouter cannot be removed"
            );
            let mut current = bundled.clone();
            apply_inner(&mut current, document.clone(), true)?;
            let removed = current.get(&provider_id).map_or(0, |p| p.models.len());
            if bundled.contains_key(&provider_id) {
                let overlay = document.providers.entry(provider_id.clone()).or_default();
                overlay.disabled = true;
                overlay.models.clear();
                overlay.removed_models.clear();
                overlay.replace_models = false;
            } else {
                document.providers.remove(&provider_id);
            }
            Ok(("remove_provider".into(), Some(provider_id), 0, 0, removed))
        }
        CatalogMutation::ResetAll => {
            let removed = document.providers.len();
            document.providers.clear();
            Ok(("reset_all".into(), None, 0, 0, removed))
        }
    }
}

pub(super) fn load_document(path: &Path) -> Result<Document> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .with_context(|| format!("could not open {}", path.display()))?
        .take(1024 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= 1024 * 1024,
        "the provider configuration exceeds the size limit"
    );
    serde_json::from_slice(&bytes).map_err(|error| {
        anyhow::anyhow!(
            "invalid provider configuration at line {}, column {}",
            error.line(),
            error.column()
        )
    })
}

pub(super) fn load(providers: &mut BTreeMap<String, Provider>) -> Result<()> {
    let Some(path) = std::env::var_os("OPTIMAL_PROVIDERS_FILE") else {
        return Ok(());
    };
    let document = load_document(Path::new(&path))?;
    apply_inner(providers, document, false)
}

#[cfg(test)]
fn apply(providers: &mut BTreeMap<String, Provider>, document: Document) -> Result<()> {
    apply_inner(providers, document, false)
}

pub(super) fn apply_inner(
    providers: &mut BTreeMap<String, Provider>,
    document: Document,
    reject_secret_headers: bool,
) -> Result<()> {
    let mut configured = BTreeMap::new();
    let mut disabled = Vec::new();
    for (id, overlay) in document.providers {
        ensure!(valid_id(&id), "invalid provider ID in configuration");
        if overlay.disabled {
            ensure!(id != super::OPENROUTER_ID, "OpenRouter cannot be disabled");
            disabled.push(id);
            continue;
        }
        ensure!(
            id != super::OPENROUTER_ID
                || (overlay.settings.base.is_none() && overlay.package.is_none()),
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
        if overlay.replace_models {
            provider.models.clear();
        }
        if provider.chat_policy == ChatPolicy::OpenRouter && id != super::OPENROUTER_ID {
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
        check_headers(&overlay.headers, reject_secret_headers)?;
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
            if id == super::OPENROUTER_ID {
                ensure!(
                    model.settings.base.is_none() && model.package.is_none(),
                    "configure a separate provider ID to override OpenRouter's endpoint"
                );
            }
            check_headers(&model.headers, reject_secret_headers)?;
            let entry = provider
                .models
                .entry(key.clone())
                .or_insert_with(|| new_model(&key));
            if let Some(wire_id) = model.wire_id {
                entry.id = wire_id;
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
            if let Some(free) = model.free {
                entry.free = free;
            }
            if let Some(reasoning) = model.reasoning {
                entry.reasoning = reasoning;
            }
            if let Some(status) = model.status {
                entry.status = Some(status);
            }
            entry.headers.extend(model.headers);
            entry.body.extend(model.body);
            if id != super::OPENROUTER_ID {
                apply_route(
                    &id,
                    entry,
                    model.package.as_deref().or(package),
                    model.settings.base.as_deref().or(configured_base),
                )?;
                if let Some(field) = model.reasoning_field.filter(|value| !value.is_empty()) {
                    for route in &mut entry.routes {
                        route.compatibility.reasoning_field = Some(field.clone());
                    }
                }
            }
        }
        for removed_id in overlay.removed_models {
            provider.models.remove(&removed_id);
        }
        ensure!(
            !provider.models.is_empty(),
            "configured provider {id} needs at least one model"
        );
        configured.insert(id, provider);
    }
    for id in disabled {
        providers.remove(&id);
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

fn check_headers(headers: &BTreeMap<String, String>, reject_secret_headers: bool) -> Result<()> {
    for (name, value) in headers {
        ensure!(
            HeaderName::from_bytes(name.as_bytes()).is_ok() && HeaderValue::from_str(value).is_ok(),
            "invalid configured provider header"
        );
        if reject_secret_headers {
            let lower = name.to_ascii_lowercase();
            ensure!(
                !matches!(
                    lower.as_str(),
                    "authorization" | "proxy-authorization" | "cookie" | "x-api-key" | "api-key"
                ),
                "do not store credentials in catalog headers; use /connect instead"
            );
        }
    }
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

    #[test]
    fn mutations_support_free_reasoning_removal_replace_and_secret_header_rejection() {
        let mut providers = BTreeMap::from([(
            "demo".into(),
            serde_json::from_str::<Provider>(
                r#"{
                "name":"Demo", "env":["DEMO_KEY"],
                "models":{
                    "m1":{"id":"m1","name":"M1","type":"chat","modalities":{"input":["text"],"output":["text"]},"limit":{"context":1000},"routes":[{"protocol":"chat-completions","base_url":"https://demo.invalid/v1"}]},
                    "m2":{"id":"m2","name":"M2","type":"chat","modalities":{"input":["text"],"output":["text"]},"limit":{"context":2000},"routes":[{"protocol":"chat-completions","base_url":"https://demo.invalid/v1"}]}
                }
            }"#,
            )
            .unwrap(),
        )]);

        let mut doc = Document::default();
        let (_, _, added, updated, _) = apply_mutation(
            &mut doc,
            CatalogMutation::UpsertModels {
                provider_id: "demo".into(),
                models: vec![ModelPatch {
                    id: "m1".into(),
                    name: Some("M1 Fast".into()),
                    free: Some(true),
                    reasoning_efforts: Some(vec!["low".into(), "high".into(), "max".into()]),
                    ..Default::default()
                }],
            },
            &providers,
        )
        .unwrap();
        assert_eq!((added, updated), (1, 0));
        let (_, _, _, _, _) = apply_mutation(
            &mut doc,
            CatalogMutation::RemoveModels {
                provider_id: "demo".into(),
                model_ids: vec!["m2".into()],
            },
            &providers,
        )
        .unwrap();
        let mut merged = providers.clone();
        apply_inner(&mut merged, doc.clone(), true).unwrap();
        assert_eq!(merged["demo"].models.len(), 1);
        assert!(merged["demo"].models["m1"].free);
        assert_eq!(merged["demo"].models["m1"].name, "M1 Fast");
        assert_eq!(
            merged["demo"].models["m1"].reasoning.effort,
            vec!["low", "high", "max"]
        );
        assert!(merged["demo"].models["m1"].reasoning.supported);

        apply_mutation(
            &mut doc,
            CatalogMutation::RemoveProvider {
                provider_id: "demo".into(),
            },
            &providers,
        )
        .unwrap();
        let mut hidden = providers.clone();
        apply_inner(&mut hidden, doc.clone(), true).unwrap();
        assert!(!hidden.contains_key("demo"));
        apply_mutation(
            &mut doc,
            CatalogMutation::ResetProvider {
                provider_id: "demo".into(),
            },
            &providers,
        )
        .unwrap();
        apply_inner(&mut providers, doc, true).unwrap();
        assert_eq!(providers["demo"].models.len(), 2);

        let bad_doc: Document = serde_json::from_str(
            r#"{"providers":{"bad":{
                "package":"@opencode/ai/providers/openai-compatible",
                "settings":{"baseURL":"https://example.invalid/v1"},
                "headers":{"Authorization":"Bearer secret"},
                "models":{"x":{}}
            }}}"#,
        )
        .unwrap();
        let mut target = BTreeMap::new();
        assert!(apply_inner(&mut target, bad_doc, true).is_err());

        let reasoning_doc: Document = serde_json::from_str(
            r#"{"providers":{"llamacpp":{
                "package":"@opencode/ai/providers/openai-compatible",
                "settings":{"baseURL":"http://127.0.0.1:8080/v1"},
                "models":{"dory":{"toolCall":true,"reasoning_field":"reasoning_content","reasoning":{"supported":true}}}
            }}}"#,
        )
        .unwrap();
        let mut target = BTreeMap::new();
        apply_inner(&mut target, reasoning_doc, true).unwrap();
        let route = super::super::chat::route(
            "llamacpp",
            target["llamacpp"].chat_policy,
            &target["llamacpp"].models["dory"],
        )
        .unwrap();
        assert_eq!(
            route.compatibility.reasoning_field.as_deref(),
            Some("reasoning_content")
        );
    }
}
