use serde::{Deserialize, Serialize};
use std::path::Path;

const PREFERENCES_FILE: &str = "preferences.json";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorkflowRunMode {
    #[default]
    OnCommand,
    ReviewBeforeRun,
}

impl WorkflowRunMode {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::OnCommand => "On command",
            Self::ReviewBeforeRun => "Review before run",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ComposerPreferences {
    pub(crate) next_prompt_suggestions: bool,
    pub(crate) keep_awake: bool,
    pub(crate) workflow_run_mode: WorkflowRunMode,
}

impl Default for ComposerPreferences {
    fn default() -> Self {
        Self {
            next_prompt_suggestions: true,
            keep_awake: false,
            workflow_run_mode: WorkflowRunMode::OnCommand,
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

fn save_preferences(directory: &Path, prefs: &ComposerPreferences) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(prefs)?;
    let path = directory.join(PREFERENCES_FILE);
    let temp = directory.join(format!("{PREFERENCES_FILE}.tmp"));
    std::fs::write(&temp, bytes)?;
    std::fs::rename(temp, path)
}

pub(crate) fn writer(
    runtime: &tokio::runtime::Handle,
    directory: std::path::PathBuf,
    updates: tokio::sync::mpsc::Sender<crate::app::Update>,
) -> tokio::sync::watch::Sender<ComposerPreferences> {
    let (tx, mut rx) = tokio::sync::watch::channel(ComposerPreferences::default());
    runtime.spawn(async move {
        while rx.changed().await.is_ok() {
            let prefs = rx.borrow_and_update().clone();
            let path = directory.clone();
            if !matches!(
                tokio::task::spawn_blocking(move || save_preferences(&path, &prefs)).await,
                Ok(Ok(()))
            ) {
                let _ = updates.send(crate::app::Update::PreferencesFailed).await;
            }
        }
    });
    tx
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
            keep_awake: true,
            workflow_run_mode: WorkflowRunMode::ReviewBeforeRun,
        };
        save_preferences(dir.path(), &updated).unwrap();
        assert_eq!(load_preferences(dir.path()), updated);
        assert!(!dir.path().join("preferences.json.tmp").exists());

        std::fs::write(dir.path().join(PREFERENCES_FILE), "{}").unwrap();
        let defaults = load_preferences(dir.path());
        assert!(defaults.next_prompt_suggestions);
        assert!(!defaults.keep_awake);
        assert_eq!(defaults.workflow_run_mode, WorkflowRunMode::OnCommand);
    }
}
