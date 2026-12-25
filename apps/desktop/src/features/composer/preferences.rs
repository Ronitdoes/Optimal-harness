use serde::{Deserialize, Serialize};
use std::path::Path;

const PREFERENCES_FILE: &str = "preferences.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ComposerPreferences {
    pub(crate) next_prompt_suggestions: bool,
}

impl Default for ComposerPreferences {
    fn default() -> Self {
        Self {
            next_prompt_suggestions: true,
        }
    }
}

pub(crate) fn load_preferences(directory: &Path) -> ComposerPreferences {
    let path = directory.join(PREFERENCES_FILE);
    let Ok(bytes) = std::fs::read(path) else {
        return ComposerPreferences::default();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

pub(crate) fn save_preferences(directory: &Path, prefs: &ComposerPreferences) {
    let Ok(bytes) = serde_json::to_vec(prefs) else {
        return;
    };
    let path = directory.join(PREFERENCES_FILE);
    let temp = directory.join(format!("{PREFERENCES_FILE}.tmp"));
    if std::fs::write(&temp, bytes).is_ok() {
        let _ = std::fs::rename(temp, path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferences_default_on_and_roundtrip_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let loaded = load_preferences(dir.path());
        assert!(loaded.next_prompt_suggestions);

        let updated = ComposerPreferences {
            next_prompt_suggestions: false,
        };
        save_preferences(dir.path(), &updated);
        assert_eq!(load_preferences(dir.path()), updated);
        assert!(!dir.path().join("preferences.json.tmp").exists());

        std::fs::write(dir.path().join(PREFERENCES_FILE), "{}").unwrap();
        assert!(load_preferences(dir.path()).next_prompt_suggestions);
    }
}
