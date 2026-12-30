use super::sidecar_protocol::{SidecarManifest, SidecarTarget};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

pub fn current_target_key() -> Option<&'static str> {
    #[cfg(all(windows, target_arch = "x86_64"))]
    return Some("windows-x64");
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    return Some("linux-x64");
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    return Some("macos-arm64");
    #[cfg(not(any(
        all(windows, target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "macos", target_arch = "aarch64")
    )))]
    return None;
}

pub fn select_target<'a>(
    manifest: &'a SidecarManifest,
    target_key: &str,
) -> Result<&'a SidecarTarget, &'static str> {
    manifest.validate()?;
    manifest
        .targets
        .get(target_key)
        .ok_or("sidecar manifest does not include this platform target")
}

pub fn verify_archive(path: &Path, target: &SidecarTarget) -> io::Result<()> {
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    if size != target.size {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "sidecar archive size mismatch: expected {}, got {size}",
                target.size
            ),
        ));
    }
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    let digest = format!("{:x}", hasher.finalize());
    if !digest.eq_ignore_ascii_case(&target.sha256) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "sidecar archive sha256 mismatch",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser::sidecar_protocol::{
        SIDECAR_ARTIFACT_NAME, SIDECAR_ENGINE_VERSION, SIDECAR_MANIFEST_SCHEMA,
    };
    use std::collections::BTreeMap;

    #[test]
    fn verifies_matching_archive_and_rejects_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("engine.tar.zst");
        let payload = b"optimal-sidecar-fixture";
        std::fs::write(&archive, payload).unwrap();
        let sha = format!("{:x}", Sha256::digest(payload));
        let manifest = SidecarManifest {
            schema: SIDECAR_MANIFEST_SCHEMA,
            artifact: SIDECAR_ARTIFACT_NAME.into(),
            engine_version: SIDECAR_ENGINE_VERSION,
            cef_version: "158.0.7".into(),
            targets: BTreeMap::from([(
                "windows-x64".into(),
                SidecarTarget {
                    url: "engine.tar.zst".into(),
                    size: payload.len() as u64,
                    sha256: sha,
                },
            )]),
        };
        let target = select_target(&manifest, "windows-x64").unwrap();
        verify_archive(&archive, target).unwrap();
        assert!(select_target(&manifest, "missing-os").is_err());

        let mut wrong_size = target.clone();
        wrong_size.size += 1;
        assert!(verify_archive(&archive, &wrong_size).is_err());

        let mut wrong_hash = target.clone();
        wrong_hash.sha256 = "0".repeat(64);
        assert!(verify_archive(&archive, &wrong_hash).is_err());
    }
}
