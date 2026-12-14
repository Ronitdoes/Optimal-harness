use super::{Provider, credential_name, overrides};
use std::{
    collections::{BTreeMap, HashSet},
    sync::{Arc, LazyLock},
};

type Providers = BTreeMap<String, Provider>;

pub(super) struct Catalog {
    pub providers: BTreeMap<String, Arc<Provider>>,
    pub credential_names: HashSet<String>,
    pub configuration_error: Option<String>,
}

pub(super) static CATALOG: LazyLock<Catalog> = LazyLock::new(|| Catalog::new(bundled()));

fn bundled() -> Providers {
    serde_json::from_str(include_str!("../assets/catalog.json")).expect("valid bundled catalog")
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
