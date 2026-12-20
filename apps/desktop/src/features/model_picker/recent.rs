use optimal_core::model::{ReasoningCapabilities, ReasoningSetting};
use optimal_runtime::protocol::desktop::SessionEntry;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path};

pub(crate) const MAX_RECENT_MODELS: usize = 5;
const RECENT_FILE: &str = "recent_models.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RecentModel {
    pub(crate) provider: String,
    pub(crate) model: String,
    pub(crate) display_name: String,
    #[serde(default)]
    pub(crate) reasoning: ReasoningSetting,
    #[serde(default)]
    pub(crate) free: bool,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ProviderCatalog {
    pub(crate) models: Vec<String>,
    pub(crate) reasoning_models: BTreeMap<String, ReasoningCapabilities>,
    pub(crate) context_windows: BTreeMap<String, u64>,
    pub(crate) model_info: BTreeMap<String, optimal_providers::ModelDisplayInfo>,
    pub(crate) loading: bool,
    pub(crate) loaded: bool,
}

pub(crate) fn clean_display_name(model_id: &str, catalog_name: Option<&str>, free: bool) -> String {
    let raw = catalog_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| model_id.split_once('/').map_or(model_id, |(_, slug)| slug));
    let mut name = if let Some((prefix, rest)) = raw.split_once(": ") {
        let vendor = model_id.split_once('/').map(|(v, _)| v).unwrap_or("");
        let prefix_compact = prefix.to_ascii_lowercase().replace([' ', '-', '_'], "");
        let vendor_compact = vendor.to_ascii_lowercase().replace([' ', '-', '_'], "");
        if !rest.is_empty()
            && (!vendor_compact.is_empty() && prefix_compact == vendor_compact
                || !prefix.contains(' '))
        {
            rest.trim()
        } else {
            raw
        }
    } else {
        raw
    };
    if free {
        for suffix in [" (free)", " (Free)", ":free", ":Free"] {
            if let Some(stripped) = name.strip_suffix(suffix) {
                name = stripped.trim_end();
            }
        }
    }
    if name.is_empty() {
        model_id.to_owned()
    } else {
        name.to_owned()
    }
}

pub(crate) fn record_recent(items: &mut Vec<RecentModel>, entry: RecentModel) {
    items
        .retain(|existing| !(existing.provider == entry.provider && existing.model == entry.model));
    items.insert(0, entry);
    items.truncate(MAX_RECENT_MODELS);
}

pub(crate) fn update_recent_reasoning(
    items: &mut [RecentModel],
    provider: &str,
    model: &str,
    reasoning: ReasoningSetting,
) -> bool {
    if let Some(entry) = items
        .iter_mut()
        .find(|entry| entry.provider == provider && entry.model == model)
    {
        if entry.reasoning != reasoning {
            entry.reasoning = reasoning;
            return true;
        }
    }
    false
}

pub(crate) fn refresh_recent_metadata(
    items: &mut [RecentModel],
    provider: &str,
    model_info: &BTreeMap<String, optimal_providers::ModelDisplayInfo>,
) -> bool {
    let mut changed = false;
    for entry in items.iter_mut().filter(|entry| entry.provider == provider) {
        if let Some(info) = model_info.get(&entry.model) {
            let clean = clean_display_name(&entry.model, Some(&info.name), info.free);
            if entry.display_name != clean || entry.free != info.free {
                entry.display_name = clean;
                entry.free = info.free;
                changed = true;
            }
        }
    }
    changed
}

pub(crate) fn seed_recent_from_sessions(items: &mut Vec<RecentModel>, sessions: &[SessionEntry]) {
    if !items.is_empty() {
        return;
    }
    for entry in sessions {
        let Some(config) = &entry.config else {
            continue;
        };
        if config.model.is_empty() {
            continue;
        }
        if items
            .iter()
            .any(|existing| existing.provider == config.provider && existing.model == config.model)
        {
            continue;
        }
        let free = config.model.ends_with(":free");
        items.push(RecentModel {
            provider: config.provider.clone(),
            model: config.model.clone(),
            display_name: clean_display_name(&config.model, None, free),
            reasoning: config.reasoning,
            free,
        });
        if items.len() >= MAX_RECENT_MODELS {
            break;
        }
    }
}

pub(crate) fn load_recent(directory: &Path) -> Vec<RecentModel> {
    let path = directory.join(RECENT_FILE);
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    let mut items: Vec<RecentModel> = serde_json::from_slice(&bytes).unwrap_or_default();
    items.truncate(MAX_RECENT_MODELS);
    items
}

pub(crate) fn save_recent(directory: &Path, items: &[RecentModel]) {
    let Ok(bytes) = serde_json::to_vec(items) else {
        return;
    };
    let path = directory.join(RECENT_FILE);
    let temp = directory.join(format!("{RECENT_FILE}.tmp"));
    if std::fs::write(&temp, bytes).is_ok() {
        let _ = std::fs::rename(temp, path);
    }
}
