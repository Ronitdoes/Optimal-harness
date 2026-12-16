use super::{CatalogModel, ChatPolicy, Provider, credential_name, overrides};
use std::{
    borrow::Cow,
    collections::{BTreeMap, HashSet},
    sync::{Arc, LazyLock, OnceLock},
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

// Only bundled definitions and test fixtures deserialize Provider. User overrides
// are validated separately and mutate the selected provider's private copy.
// Keep provider credential names eager even when no model has been requested.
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

pub(super) struct Catalog {
    pub providers: BTreeMap<String, Arc<Provider>>,
    pub credential_names: HashSet<String>,
    pub configuration_error: Option<String>,
}

pub(super) static CATALOG: LazyLock<Catalog> = LazyLock::new(|| Catalog::new(bundled()));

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

impl Catalog {
    fn new(mut providers: Providers) -> Self {
        for (id, name) in [
            ("ollama", "Ollama"),
            ("lmstudio", "LM Studio"),
            ("vllm", "vLLM"),
            ("claude-agent", "Claude Agent"),
        ] {
            providers.entry(id.into()).or_insert_with(|| Provider {
                name: name.into(),
                ..Provider::default()
            });
        }
        // Continue protecting built-in credentials when a local override changes the env list.
        let mut protected: HashSet<_> = credential_names(&providers)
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
            .collect();
        let configuration_error = overrides::load(&mut providers)
            .err()
            .map(|error| error.to_string());
        protected.extend(credential_names(&providers));
        Self {
            providers: providers
                .into_iter()
                .map(|(id, provider)| (id, Arc::new(provider)))
                .collect(),
            credential_names: protected,
            configuration_error,
        }
    }
}
