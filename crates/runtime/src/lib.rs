pub mod protocol;
#[cfg(feature = "service")]
pub mod service;
#[cfg(feature = "persistence")]
pub mod storage;
#[cfg(all(test, feature = "persistence"))]
fn test_scratch() -> tempfile::TempDir {
    if let Some(parent) = std::env::var_os("OPTIMAL_TEST_SCRATCH_ROOT") {
        return tempfile::tempdir_in(parent).unwrap();
    }
    let parent = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|dir| dir.parent())
        .expect("runtime crate resides two levels below workspace root")
        .join("target")
        .join("qa-scratch");
    std::fs::create_dir_all(&parent).unwrap();
    tempfile::tempdir_in(parent).unwrap()
}
