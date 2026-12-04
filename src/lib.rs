pub mod agent;
#[cfg(all(windows, feature = "keychain"))]
pub mod credentials;
pub mod model;
#[cfg(feature = "openrouter")]
pub mod openrouter {
    pub use crate::providers::OpenRouter;

    #[cfg(all(windows, feature = "desktop"))]
    pub async fn public_context_windows()
    -> Result<std::collections::BTreeMap<String, u64>, crate::model::ModelError> {
        crate::providers::public_context_windows("openrouter").await
    }
}
pub mod planning;
pub mod questions;
pub mod presentation;
pub mod protocol;
#[cfg(feature = "openrouter")]
pub mod providers;
#[cfg(feature = "service")]
pub mod service;
pub mod session;
pub mod tools;
#[cfg(all(feature = "workspace", windows))]
pub mod workspace;

#[cfg(all(
    test,
    any(feature = "persistence", all(feature = "workspace", windows))
))]
fn test_scratch() -> tempfile::TempDir {
    if let Some(parent) = std::env::var_os("OPTIMAL_TEST_SCRATCH_ROOT") {
        return tempfile::tempdir_in(parent).unwrap();
    }
    let parent = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("qa-scratch");
    std::fs::create_dir_all(&parent).unwrap();
    tempfile::tempdir_in(parent).unwrap()
}
