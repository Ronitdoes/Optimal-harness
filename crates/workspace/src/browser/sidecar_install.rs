use super::sidecar_protocol::{SidecarManifest, SidecarTarget, locate_sidecar};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::Command,
};

const MAX_MANIFEST_BYTES: usize = 64 * 1024;
const MAX_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;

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

pub fn resolve_archive_url(manifest_url: &str, entry_url: &str) -> Result<String, &'static str> {
    if !manifest_url.starts_with("https://") {
        return Err("manifest URL must use HTTPS");
    }
    if entry_url.starts_with("https://") {
        return Ok(entry_url.to_owned());
    }
    if entry_url.is_empty()
        || entry_url.contains("://")
        || entry_url.starts_with(['/', '\\'])
        || entry_url.contains("..")
        || entry_url.contains('\\')
        || !entry_url.ends_with(".tar.zst")
    {
        return Err("invalid archive URL");
    }
    let Some((base, _)) = manifest_url.rsplit_once('/') else {
        return Err("manifest URL has no parent path");
    };
    Ok(format!("{base}/{entry_url}"))
}

pub fn validate_tar_entries(listing: &str) -> Result<(), &'static str> {
    let mut saw_entry = false;
    for raw in listing.lines() {
        let entry = raw.trim_end_matches('\r');
        if entry.is_empty() {
            continue;
        }
        saw_entry = true;
        if entry.starts_with(['/', '\\'])
            || entry.contains('\\')
            || entry.split('/').any(|part| part == "..")
        {
            return Err("sidecar archive contains unsafe path");
        }
        if entry != "browser-engine"
            && entry != "browser-engine/"
            && !entry.starts_with("browser-engine/")
        {
            return Err("sidecar archive entry outside browser-engine/");
        }
    }
    if !saw_entry {
        return Err("sidecar archive is empty");
    }
    Ok(())
}

pub fn verify_archive(path: &Path, target: &SidecarTarget) -> io::Result<()> {
    if target.size == 0 || target.size > MAX_ARCHIVE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "sidecar archive size outside allowed limit",
        ));
    }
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

fn tar_program() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(root) = std::env::var_os("SystemRoot") {
            let candidate = PathBuf::from(root).join("System32").join("tar.exe");
            if candidate.is_file() {
                return candidate;
            }
        }
        PathBuf::from("tar.exe")
    }
    #[cfg(not(windows))]
    {
        PathBuf::from("tar")
    }
}

pub fn install_from_archive(
    archive_path: &Path,
    target: &SidecarTarget,
    data_dir: &Path,
) -> io::Result<PathBuf> {
    verify_archive(archive_path, target)?;
    let tar = tar_program();
    let listing = Command::new(&tar)
        .args(["--zstd", "-tf"])
        .arg(archive_path)
        .output()?;
    if !listing.status.success() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "could not inspect sidecar archive",
        ));
    }
    let listing_text = String::from_utf8(listing.stdout)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "archive listing not utf-8"))?;
    validate_tar_entries(&listing_text)
        .map_err(|message| io::Error::new(io::ErrorKind::InvalidData, message))?;

    fs::create_dir_all(data_dir)?;
    let staging = data_dir.join(format!(".browser-engine-staging-{}", std::process::id()));
    if staging.exists() {
        fs::remove_dir_all(&staging)?;
    }
    fs::create_dir_all(&staging)?;

    let extract_status = Command::new(&tar)
        .args(["--zstd", "-xf"])
        .arg(archive_path)
        .arg("-C")
        .arg(&staging)
        .status();
    if !extract_status.is_ok_and(|status| status.success()) {
        let _ = fs::remove_dir_all(&staging);
        return Err(io::Error::other("could not extract sidecar archive"));
    }

    let extracted = staging.join("browser-engine");
    if !extracted.is_dir() {
        let _ = fs::remove_dir_all(&staging);
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "sidecar archive missing browser-engine directory",
        ));
    }
    let dest = data_dir.join("browser-engine");
    let backup = data_dir.join(format!(".browser-engine-old-{}", std::process::id()));
    if backup.exists() {
        let _ = fs::remove_dir_all(&backup);
    }
    if dest.exists() {
        fs::rename(&dest, &backup)?;
    }
    if let Err(error) = fs::rename(&extracted, &dest) {
        if backup.exists() {
            let _ = fs::rename(&backup, &dest);
        }
        let _ = fs::remove_dir_all(&staging);
        return Err(error);
    }
    let _ = fs::remove_dir_all(&staging);
    let _ = fs::remove_dir_all(&backup);

    locate_sidecar(data_dir).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "installed sidecar missing expected executable",
        )
    })
}

pub async fn download_and_install(manifest_url: &str, data_dir: &Path) -> io::Result<PathBuf> {
    if !manifest_url.starts_with("https://") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "manifest URL must use HTTPS",
        ));
    }
    let target_key = current_target_key().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "no browser engine sidecar target for this platform",
        )
    })?;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::limited(5))
        .build()
        .map_err(io::Error::other)?;
    let manifest_bytes = client
        .get(manifest_url)
        .send()
        .await
        .map_err(io::Error::other)?
        .error_for_status()
        .map_err(io::Error::other)?
        .bytes()
        .await
        .map_err(io::Error::other)?;
    if manifest_bytes.len() > MAX_MANIFEST_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "sidecar manifest exceeded limit",
        ));
    }
    let manifest: SidecarManifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let target = select_target(&manifest, target_key)
        .map_err(|message| io::Error::new(io::ErrorKind::InvalidData, message))?
        .clone();
    if target.size == 0 || target.size > MAX_ARCHIVE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "sidecar archive size outside allowed limit",
        ));
    }
    let archive_url = resolve_archive_url(manifest_url, &target.url)
        .map_err(|message| io::Error::new(io::ErrorKind::InvalidData, message))?;
    let mut response = client
        .get(&archive_url)
        .send()
        .await
        .map_err(io::Error::other)?
        .error_for_status()
        .map_err(io::Error::other)?;
    let temp = tempfile::NamedTempFile::new()?;
    let mut writer = temp.reopen()?;
    let mut written = 0u64;
    while let Some(chunk) = response.chunk().await.map_err(io::Error::other)? {
        written = written.saturating_add(chunk.len() as u64);
        if written > target.size {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "sidecar archive exceeded declared size",
            ));
        }
        writer.write_all(&chunk)?;
    }
    writer.flush()?;
    drop(writer);
    let archive_path = temp.path().to_path_buf();
    let data_dir = data_dir.to_path_buf();
    tokio::task::spawn_blocking(move || install_from_archive(&archive_path, &target, &data_dir))
        .await
        .map_err(io::Error::other)?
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

    #[test]
    fn validates_archive_urls_and_tar_entries() {
        assert_eq!(
            resolve_archive_url("https://example.com/v1/index.json", "engine.tar.zst").unwrap(),
            "https://example.com/v1/engine.tar.zst"
        );
        assert!(resolve_archive_url("http://example.com/index.json", "engine.tar.zst").is_err());
        assert!(resolve_archive_url("https://example.com/index.json", "../evil.tar.zst").is_err());

        assert!(validate_tar_entries("browser-engine/\nbrowser-engine/a.dll\n").is_ok());
        assert!(validate_tar_entries("browser-engine/../evil\n").is_err());
        assert!(validate_tar_entries("/etc/passwd\n").is_err());
        assert!(validate_tar_entries("other/file\n").is_err());
        assert!(validate_tar_entries("").is_err());
    }
}
