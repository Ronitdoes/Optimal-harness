pub mod agent;
#[cfg(all(windows, feature = "keychain"))]
pub mod credentials;
pub mod model;
#[cfg(feature = "openrouter")]
pub mod openrouter;
pub mod protocol;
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
