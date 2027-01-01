use super::{CatalogModel, ChatPolicy, Provider, credential_name, overrides};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use std::{
    borrow::Cow,
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, OnceLock, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

mod generated {
    include!(concat!(env!("OUT_DIR"), "/catalog_index.rs"));
}

use generated::{CATALOG_BYTES, IndexedModel, IndexedProvider, PROVIDERS, STATIC_CREDENTIALS};

type Providers = BTreeMap<String, Provider>;

#[derive(Clone, Copy)]
struct BundledModels {
    span: (usize, usize),
    entries: &'static [IndexedModel],
}

#[derive(Clone, Default)]
pub(super) struct Models {
    raw: Option<Box<serde_json::value::RawValue>>,
    bundled: Option<BundledModels>,
    parsed: OnceLock<BTreeMap<String, CatalogModel>>,
}

impl<'de> serde::Deserialize<'de> for Models {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = Option::<Box<serde_json::value::RawValue>>::deserialize(deserializer)?;
        Ok(Self {
            raw,
            bundled: None,
            parsed: OnceLock::new(),
        })
    }
}

impl Models {
    pub(super) fn find(&self, key: &str) -> Option<Cow<'_, CatalogModel>> {
        if let Some(map) = self.parsed.get() {
            return map.get(key).map(Cow::Borrowed);
        }
        if let Some(meta) = self.bundled {
            let index = meta
                .entries
                .binary_search_by(|entry| entry.id.cmp(key))
                .ok()?;
            let entry = meta.entries[index];
            let model: CatalogModel =
                serde_json::from_slice(&CATALOG_BYTES[entry.start..entry.end])
                    .expect("valid bundled model definition");
            return Some(Cow::Owned(model));
        }
        self.get(key).map(Cow::Borrowed)
    }
}

impl std::ops::Deref for Models {
    type Target = BTreeMap<String, CatalogModel>;

    fn deref(&self) -> &Self::Target {
        self.parsed.get_or_init(|| {
            if let Some(meta) = self.bundled {
                serde_json::from_slice(&CATALOG_BYTES[meta.span.0..meta.span.1])
                    .expect("valid bundled model definitions")
            } else {
                self.raw.as_ref().map_or_else(BTreeMap::new, |raw| {
                    serde_json::from_str(raw.get()).expect("valid bundled model definitions")
                })
            }
        })
    }
}

impl std::ops::DerefMut for Models {
    fn deref_mut(&mut self) -> &mut Self::Target {
        let _ = std::ops::Deref::deref(self);
        self.parsed.get_mut().expect("initialized above")
    }
}

#[cfg(test)]
#[test]
fn model_definitions_are_lazy_and_every_bundle_decodes() {
    let providers = bundled();
    assert!(providers.values().all(|p| p.models.parsed.get().is_none()));
    assert!(credential_names(&providers).next().is_some());
    assert!(providers.values().all(|p| p.models.parsed.get().is_none()));
    let count: usize = providers.values().map(|p| p.models.len()).sum();
    assert!(count > 0);
}

#[cfg(test)]
#[test]
fn mutate_catalog_at_validates_persists_backs_up_and_protects_new_env_keys() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("providers.json");

    assert!(
        mutate_catalog_at(
            &path,
            overrides::CatalogMutation::UpsertProvider {
                provider_id: "openrouter".into(),
                name: None,
                canonical: None,
                base_url: Some("https://bad.invalid/v1".into()),
                protocol: None,
                env: None,
                models: vec![],
            },
        )
        .is_err()
    );
    assert!(!path.exists());

    let (catalog, summary) = mutate_catalog_at(
        &path,
        overrides::CatalogMutation::UpsertProvider {
            provider_id: "my-custom".into(),
            name: Some("My Custom".into()),
            canonical: None,
            base_url: Some("https://example.invalid/v1".into()),
            protocol: Some("chat-completions".into()),
            env: Some(vec!["MY_CUSTOM_TOKEN".into()]),
            models: vec![overrides::ModelPatch {
                id: "fast-1".into(),
                name: Some("Fast 1".into()),
                context_tokens: Some(64_000),
                free: Some(true),
                reasoning_efforts: Some(vec!["low".into(), "max".into()]),
                ..Default::default()
            }],
        },
    )
    .unwrap();
    assert!(path.exists());
    assert!(catalog.has_user_overrides);
    assert!(catalog.providers.contains_key("my-custom"));
    assert!(catalog.credential_names.contains("MY_CUSTOM_TOKEN"));
    assert_eq!(summary.total_models, 1);

    let (catalog, _) = mutate_catalog_at(
        &path,
        overrides::CatalogMutation::UpsertModels {
            provider_id: "my-custom".into(),
            models: vec![overrides::ModelPatch {
                id: "fast-2".into(),
                name: Some("Fast 2".into()),
                ..Default::default()
            }],
        },
    )
    .unwrap();
    assert!(dir.path().join("providers.json.bak").exists());
    assert_eq!(catalog.providers["my-custom"].models.len(), 2);

    let copy = dir.path().join("copy.json");
    std::fs::copy(&path, &copy).unwrap();
    let remove = || overrides::CatalogMutation::RemoveProvider {
        provider_id: "my-custom".into(),
    };
    let (after, summary) = mutate_catalog_at(&copy, remove()).unwrap();
    assert!(!after.providers.contains_key("my-custom"));
    assert_eq!(summary.models_removed, 2);
    assert_eq!(
        mutate_catalog_at(&copy, remove()).unwrap().1.models_removed,
        0
    );

    let (catalog, _) = mutate_catalog_at(&path, overrides::CatalogMutation::ResetAll).unwrap();
    assert!(!path.exists());
    assert!(!catalog.has_user_overrides);
}

pub(super) struct Catalog {
    pub providers: BTreeMap<String, Arc<Provider>>,
    pub credential_names: HashSet<String>,
    pub configuration_error: Option<String>,
    pub user_provider_ids: HashSet<String>,
    pub bundled_provider_ids: HashSet<String>,
    pub has_user_overrides: bool,
    pub has_any_overrides: bool,
}

struct CatalogState {
    catalog: Arc<Catalog>,
    user_overlay_path: Option<PathBuf>,
    version: u64,
}

static STATE: LazyLock<RwLock<CatalogState>> = LazyLock::new(|| {
    let catalog = Arc::new(Catalog::build(None));
    HAS_OVERRIDES.store(catalog.has_any_overrides, Ordering::Release);
    RwLock::new(CatalogState {
        catalog,
        user_overlay_path: None,
        version: 1,
    })
});
static HAS_OVERRIDES: AtomicBool = AtomicBool::new(false);
static CATALOG_VERSION: AtomicU64 = AtomicU64::new(1);

pub(super) fn has_overrides() -> bool {
    let _ = &*STATE;
    HAS_OVERRIDES.load(Ordering::Acquire)
}

pub(super) fn current() -> Arc<Catalog> {
    STATE.read().expect("catalog state").catalog.clone()
}

pub fn catalog_version() -> u64 {
    let _ = &*STATE;
    CATALOG_VERSION.load(Ordering::Acquire)
}

pub fn has_user_overrides() -> bool {
    current().has_user_overrides
}

pub fn is_provider_overridden(id: &str) -> bool {
    current().user_provider_ids.contains(id)
}

pub fn set_user_catalog_path(path: PathBuf) -> Result<()> {
    let mut state = STATE.write().expect("catalog state");
    let catalog = Arc::new(Catalog::build(Some(&path)));
    HAS_OVERRIDES.store(catalog.has_any_overrides, Ordering::Release);
    let version = state.version + 1;
    CATALOG_VERSION.store(version, Ordering::Release);
    state.user_overlay_path = Some(path);
    state.catalog = catalog;
    state.version = version;
    Ok(())
}

pub fn mutate_user_catalog(
    mutation: overrides::CatalogMutation,
) -> Result<overrides::MutationSummary> {
    let path = STATE
        .read()
        .expect("catalog state")
        .user_overlay_path
        .clone()
        .context("user catalog storage path is not configured")?;
    let mut state = STATE.write().expect("catalog state");
    let (catalog, summary) = build_after_mutation(&path, mutation, state.version + 1)?;
    HAS_OVERRIDES.store(catalog.has_any_overrides, Ordering::Release);
    CATALOG_VERSION.store(summary.version, Ordering::Release);
    state.catalog = Arc::new(catalog);
    state.version = summary.version;
    Ok(summary)
}

#[cfg(test)]
pub(super) fn mutate_catalog_at(
    path: &Path,
    mutation: overrides::CatalogMutation,
) -> Result<(Catalog, overrides::MutationSummary)> {
    build_after_mutation(path, mutation, 2)
}

fn build_after_mutation(
    path: &Path,
    mutation: overrides::CatalogMutation,
    next_version: u64,
) -> Result<(Catalog, overrides::MutationSummary)> {
    let mut document = if path.exists() {
        overrides::load_document(path)?
    } else {
        overrides::Document::default()
    };
    let bundled = bundled();
    let (action, provider_id, models_added, models_updated, models_removed) =
        overrides::apply_mutation(&mut document, mutation, &bundled)?;
    let bundled_ids = bundled.into_keys().collect();

    let mut providers = base_providers();
    let mut protected = base_protected(&providers);
    let user_provider_ids: HashSet<String> = document.providers.keys().cloned().collect();
    let has_user_overrides = !document.providers.is_empty();
    overrides::apply_inner(&mut providers, document.clone(), true)?;
    let has_env_override = std::env::var_os("OPTIMAL_PROVIDERS_FILE").is_some();
    overrides::load(&mut providers)?;
    protected.extend(credential_names(&providers));

    let total_models = provider_id
        .as_deref()
        .and_then(|id| providers.get(id))
        .map_or(0, |provider| provider.models.len());

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if document.providers.is_empty() {
        if path.exists() {
            let backup = path.with_extension("json.bak");
            let _ = std::fs::copy(path, backup);
            std::fs::remove_file(path)?;
        }
    } else {
        let json = serde_json::to_vec_pretty(&document)?;
        ensure!(
            json.len() <= 1024 * 1024,
            "the provider configuration exceeds the size limit"
        );
        let temp = path.with_extension("json.tmp");
        std::fs::write(&temp, json)?;
        if path.exists() {
            let backup = path.with_extension("json.bak");
            let _ = std::fs::copy(path, backup);
        }
        std::fs::rename(&temp, path)?;
    }

    let catalog = Catalog {
        providers: providers
            .into_iter()
            .map(|(id, provider)| (id, Arc::new(provider)))
            .collect(),
        credential_names: protected,
        configuration_error: None,
        user_provider_ids,
        bundled_provider_ids: bundled_ids,
        has_user_overrides,
        has_any_overrides: has_user_overrides || has_env_override,
    };
    let summary = overrides::MutationSummary {
        action,
        provider: provider_id,
        models_added,
        models_updated,
        models_removed,
        total_models,
        version: next_version,
    };
    Ok((catalog, summary))
}

#[derive(Clone, Debug, Serialize)]
pub struct CatalogSnapshot {
    pub version: u64,
    pub has_user_overrides: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub configuration_error: Option<String>,
    pub total_providers: usize,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    pub providers: Vec<CatalogProviderSnapshot>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CatalogProviderSnapshot {
    pub id: String,
    pub name: String,
    pub origin: &'static str,
    pub env: Vec<String>,
    pub local: bool,
    pub chat: bool,
    pub model_count: usize,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub models_truncated: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<CatalogModelSnapshot>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CatalogModelSnapshot {
    pub id: String,
    pub wire_id: String,
    pub name: String,
    pub free: bool,
    pub tools: bool,
    pub context_tokens: Option<u64>,
    pub max_input_tokens: Option<u64>,
    pub max_output_tokens: Option<u64>,
    pub input_modalities: Vec<String>,
    pub output_modalities: Vec<String>,
    pub reasoning_supported: bool,
    pub reasoning_required: bool,
    pub reasoning_efforts: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
}

const MAX_CATALOG_PROVIDERS: usize = 50;
const MAX_CATALOG_QUERY_PROVIDERS: usize = 20;
const MAX_CATALOG_QUERY_MODELS_PER_PROVIDER: usize = 5;
const MAX_CATALOG_QUERY_MODELS_TOTAL: usize = 20;
const DEFAULT_CATALOG_PROVIDER_MODELS: usize = 50;
const MAX_CATALOG_PROVIDER_MODELS: usize = 200;

pub fn inspect_catalog(provider_id: Option<&str>, query: Option<&str>) -> CatalogSnapshot {
    inspect_catalog_limited(provider_id, query, None)
}

pub fn inspect_catalog_limited(
    provider_id: Option<&str>,
    query: Option<&str>,
    limit: Option<usize>,
) -> CatalogSnapshot {
    let state = STATE.read().expect("catalog state");
    let catalog = state.catalog.clone();
    let version = state.version;
    drop(state);

    let filter = query
        .map(|q| q.trim().to_ascii_lowercase())
        .filter(|q| !q.is_empty());
    let per_provider_limit = if provider_id.is_some() {
        limit
            .unwrap_or(DEFAULT_CATALOG_PROVIDER_MODELS)
            .clamp(1, MAX_CATALOG_PROVIDER_MODELS)
    } else {
        limit
            .unwrap_or(MAX_CATALOG_QUERY_MODELS_PER_PROVIDER)
            .clamp(1, MAX_CATALOG_QUERY_MODELS_PER_PROVIDER)
    };
    let mut providers = Vec::new();
    let mut total_providers = 0usize;
    let mut truncated = false;
    let mut total_models_returned = 0usize;
    for (id, provider) in &catalog.providers {
        if matches!(id.as_str(), "openai-codex" | "openai-chatgpt") {
            continue;
        }
        if let Some(target) = provider_id
            && id != target
        {
            continue;
        }
        let origin = if catalog.user_provider_ids.contains(id) {
            if catalog.bundled_provider_ids.contains(id) {
                "user_overridden"
            } else {
                "user_added"
            }
        } else {
            "bundled"
        };
        let provider_matches = filter.as_ref().is_none_or(|q| {
            id.to_ascii_lowercase().contains(q) || provider.name.to_ascii_lowercase().contains(q)
        });
        let include_models = provider_id.is_some() || filter.is_some();
        let mut models = Vec::new();
        let mut models_truncated = false;
        if include_models {
            let matching_remaining = if provider_id.is_some() {
                per_provider_limit
            } else {
                per_provider_limit
                    .min(MAX_CATALOG_QUERY_MODELS_TOTAL.saturating_sub(total_models_returned))
            };
            for (key, model) in provider.models.iter() {
                if model.kind != "chat" {
                    continue;
                }
                if !provider_matches
                    && let Some(q) = &filter
                    && !key.to_ascii_lowercase().contains(q)
                    && !model.name.to_ascii_lowercase().contains(q)
                {
                    continue;
                }
                if models.len() >= matching_remaining {
                    models_truncated = true;
                    truncated = true;
                    break;
                }
                let route = super::chat::route(id, provider.chat_policy, model);
                let (base_url, protocol) = route.map_or((None, None), |route| {
                    (route.base_url.clone(), Some(route.protocol.clone()))
                });
                models.push(CatalogModelSnapshot {
                    id: key.clone(),
                    wire_id: model.id.clone(),
                    name: model.name.clone(),
                    free: model.free,
                    tools: model.tools,
                    context_tokens: model.limit.context,
                    max_input_tokens: model.limit.input,
                    max_output_tokens: model.limit.output,
                    input_modalities: model.modalities.input.clone(),
                    output_modalities: model.modalities.output.clone(),
                    reasoning_supported: model.reasoning.supported,
                    reasoning_required: model.reasoning.required,
                    reasoning_efforts: model.reasoning.effort.clone(),
                    base_url,
                    protocol,
                });
            }
            if provider_id.is_none() && !provider_matches && models.is_empty() && !models_truncated
            {
                continue;
            }
            total_models_returned += models.len();
        } else if !provider_matches {
            continue;
        }
        total_providers += 1;
        let provider_limit = if provider_id.is_none() && filter.is_some() {
            MAX_CATALOG_QUERY_PROVIDERS
        } else {
            MAX_CATALOG_PROVIDERS
        };
        if providers.len() >= provider_limit {
            truncated = true;
            continue;
        }
        let chat = super::local_base(id).is_some()
            || provider
                .models
                .values()
                .any(|model| super::chat::route(id, provider.chat_policy, model).is_some());
        providers.push(CatalogProviderSnapshot {
            id: id.clone(),
            name: provider.name.clone(),
            origin,
            env: provider.env.clone(),
            local: super::local_base(id).is_some() || super::is_loopback_no_auth_provider(provider),
            chat,
            model_count: provider.models.len(),
            models_truncated,
            models,
        });
    }
    CatalogSnapshot {
        version,
        has_user_overrides: catalog.has_user_overrides,
        configuration_error: catalog.configuration_error.clone(),
        total_providers,
        truncated,
        providers,
    }
}

fn provider_from_index(entry: IndexedProvider) -> Provider {
    Provider {
        name: entry.name.to_owned(),
        env: entry.env.iter().map(|&name| name.to_owned()).collect(),
        models: Models {
            raw: None,
            bundled: Some(BundledModels {
                span: entry.models_span,
                entries: entry.models,
            }),
            parsed: OnceLock::new(),
        },
        chat_policy: if entry.openrouter_policy {
            ChatPolicy::OpenRouter
        } else {
            ChatPolicy::Standard
        },
        headers: entry
            .headers
            .iter()
            .map(|&(name, value)| (name.to_owned(), value.to_owned()))
            .collect(),
        body: Default::default(),
        custom_auth_env: false,
    }
}

pub(super) fn fast_provider(id: &str) -> Option<Provider> {
    if matches!(id, "openai-codex" | "openai-chatgpt") {
        return None;
    }
    if let Ok(index) = PROVIDERS.binary_search_by(|entry| entry.id.cmp(id)) {
        return Some(provider_from_index(PROVIDERS[index]));
    }
    match id {
        "ollama" => Some("Ollama"),
        "lmstudio" => Some("LM Studio"),
        "vllm" => Some("vLLM"),
        "llamacpp" => Some("llama.cpp"),
        "claude-agent" => Some("Claude Agent"),
        _ => None,
    }
    .map(|name| Provider {
        name: name.into(),
        ..Provider::default()
    })
}

pub(super) fn is_static_credential(upper: &str) -> bool {
    STATIC_CREDENTIALS.binary_search(&upper).is_ok()
}

fn bundled() -> Providers {
    PROVIDERS
        .iter()
        .map(|&entry| (entry.id.to_owned(), provider_from_index(entry)))
        .collect()
}

fn credential_names(providers: &Providers) -> impl Iterator<Item = String> + '_ {
    providers.values().flat_map(|provider| {
        provider
            .env
            .iter()
            .filter(|name| provider.custom_auth_env || credential_name(name))
            .map(|name| name.to_ascii_uppercase())
    })
}

fn base_providers() -> Providers {
    let mut providers = bundled();
    for (id, name) in [
        ("ollama", "Ollama"),
        ("lmstudio", "LM Studio"),
        ("vllm", "vLLM"),
        ("llamacpp", "llama.cpp"),
        ("claude-agent", "Claude Agent"),
    ] {
        providers.entry(id.into()).or_insert_with(|| Provider {
            name: name.into(),
            ..Provider::default()
        });
    }
    providers
}

fn base_protected(providers: &Providers) -> HashSet<String> {
    credential_names(providers)
        .chain(
            [
                "AZURE_OPENAI_API_KEY",
                "AWS_SESSION_TOKEN",
                "GOOGLE_OAUTH_ACCESS_TOKEN",
                "CLOUDFLARE_WORKERS_AI_TOKEN",
                "CF_AIG_TOKEN",
            ]
            .map(str::to_owned),
        )
        .collect()
}

impl Catalog {
    fn build(user_overlay_path: Option<&Path>) -> Self {
        let mut providers = base_providers();
        let bundled_provider_ids: HashSet<String> = providers.keys().cloned().collect();
        let mut protected = base_protected(&providers);
        let mut user_provider_ids = HashSet::new();
        let mut has_user_overrides = false;
        let mut errors = Vec::new();
        if let Some(path) = user_overlay_path
            && path.exists()
        {
            match overrides::load_document(path) {
                Ok(doc) => {
                    user_provider_ids = doc.providers.keys().cloned().collect();
                    has_user_overrides = !doc.providers.is_empty();
                    if let Err(error) = overrides::apply_inner(&mut providers, doc, true) {
                        errors.push(error.to_string());
                    }
                }
                Err(error) => errors.push(error.to_string()),
            }
        }
        let has_env_override = std::env::var_os("OPTIMAL_PROVIDERS_FILE").is_some();
        if let Err(error) = overrides::load(&mut providers) {
            errors.push(error.to_string());
        }
        protected.extend(credential_names(&providers));
        let configuration_error = (!errors.is_empty()).then(|| errors.join("; "));
        Self {
            providers: providers
                .into_iter()
                .map(|(id, provider)| (id, Arc::new(provider)))
                .collect(),
            credential_names: protected,
            configuration_error,
            user_provider_ids,
            bundled_provider_ids,
            has_user_overrides,
            has_any_overrides: has_user_overrides || has_env_override,
        }
    }
}

#[cfg(test)]
mod inspect_tests {
    use super::*;

    #[test]
    fn inspect_catalog_bounds_providers_and_models() {
        let all = inspect_catalog_limited(None, None, None);
        assert!(all.total_providers >= all.providers.len());
        assert!(all.providers.len() <= MAX_CATALOG_PROVIDERS);
        assert!(all.providers.iter().all(|p| p.models.is_empty()));
        if all.total_providers > MAX_CATALOG_PROVIDERS {
            assert!(all.truncated);
        }

        let queried = inspect_catalog_limited(None, Some("openai"), None);
        let total_models: usize = queried.providers.iter().map(|p| p.models.len()).sum();
        assert!(total_models <= MAX_CATALOG_QUERY_MODELS_TOTAL);
        assert!(queried.providers.len() <= MAX_CATALOG_QUERY_PROVIDERS);
        assert!(
            queried
                .providers
                .iter()
                .all(|p| p.models.len() <= MAX_CATALOG_QUERY_MODELS_PER_PROVIDER)
        );

        let limited = inspect_catalog_limited(Some("openai"), None, Some(3));
        assert!(limited.providers.len() <= 1);
        assert!(limited.providers.iter().all(|p| p.models.len() <= 3));
    }
}
