use super::sidecar_protocol::{SidecarManifest, SidecarTarget, sidecar_binary_in};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::Command,
};

const MAX_MANIFEST_BYTES: usize = 64 * 1024;
const MAX_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;
const DISK_HEADROOM_BYTES: u64 = 256 * 1024 * 1024;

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

pub fn select_split_targets<'a>(
    manifest: &'a SidecarManifest,
    target_key: &str,
) -> Result<Option<(&'a SidecarTarget, &'a SidecarTarget)>, &'static str> {
    manifest.validate()?;
    match (
        manifest.cef_targets.get(target_key),
        manifest.wrapper_targets.get(target_key),
    ) {
        (Some(cef), Some(wrapper)) => Ok(Some((cef, wrapper))),
        (None, None) => Ok(None),
        _ => Err("sidecar manifest split target is incomplete for this platform"),
    }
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

pub fn content_range_start(header: &str) -> Option<u64> {
    let rest = header.trim().strip_prefix("bytes ")?;
    let (start, _) = rest.split_once('-')?;
    start.parse::<u64>().ok()
}

pub fn versioned_install_dir(data_dir: &Path, engine_version: u32) -> PathBuf {
    data_dir
        .join("browser-engine")
        .join(engine_version.to_string())
}

pub fn cef_cache_dir(data_dir: &Path, cef_version: &str) -> PathBuf {
    data_dir
        .join("browser-engine")
        .join("cef")
        .join(cef_version)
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
    let digest = optimal_core::hex_lower(hasher.finalize().as_slice());
    if !digest.eq_ignore_ascii_case(&target.sha256) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "sidecar archive sha256 mismatch",
        ));
    }
    Ok(())
}

fn available_disk_bytes(dir: &Path) -> Option<u64> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let wide: Vec<u16> = dir
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut free_bytes = 0u64;
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                wide.as_ptr(),
                &mut free_bytes,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        (ok != 0).then_some(free_bytes)
    }
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let c_path = CString::new(dir.as_os_str().as_bytes()).ok()?;
        let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        let rc = unsafe { libc::statvfs(c_path.as_ptr(), stat.as_mut_ptr()) };
        if rc != 0 {
            return None;
        }
        let stat = unsafe { stat.assume_init() };
        Some(stat.f_bavail as u64 * stat.f_frsize as u64)
    }
}

pub fn check_disk_space(dir: &Path, archive_bytes: u64) -> io::Result<()> {
    let required = archive_bytes
        .saturating_mul(3)
        .saturating_add(DISK_HEADROOM_BYTES);
    if let Some(available) = available_disk_bytes(dir)
        && available < required
    {
        return Err(io::Error::new(
            io::ErrorKind::StorageFull,
            format!("insufficient disk space: need {required} bytes, have {available}"),
        ));
    }
    Ok(())
}

#[cfg(windows)]
pub fn grant_sandbox_rx(dir: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(dir)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing to set sandbox ACL on non-directory or link",
        ));
    }
    let icacls = std::env::var_os("SystemRoot")
        .map(|root| PathBuf::from(root).join("System32").join("icacls.exe"))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from("icacls.exe"));
    let status = Command::new(icacls)
        .arg(dir)
        .args([
            "/grant",
            "*S-1-15-2-2:(OI)(CI)RX",
            "/grant",
            "*S-1-15-2-1:(OI)(CI)RX",
            "/Q",
        ])
        .status()?;
    if !status.success() {
        return Err(io::Error::other(
            "could not grant Windows sandbox RX permissions",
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

fn verify_and_inspect_archive(archive_path: &Path, target: &SidecarTarget) -> io::Result<PathBuf> {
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
    Ok(tar)
}

fn copy_or_hardlink_dir(src: &Path, dst: &Path) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "refusing to copy symlink from CEF cache",
            ));
        }
        let target_path = dst.join(entry.file_name());
        if file_type.is_dir() {
            copy_or_hardlink_dir(&entry.path(), &target_path)?;
        } else if file_type.is_file() && fs::hard_link(entry.path(), &target_path).is_err() {
            fs::copy(entry.path(), &target_path)?;
        }
    }
    Ok(())
}

fn swap_staged_dir(
    extracted: &Path,
    dest: &Path,
    data_dir: &Path,
    staging: &Path,
) -> io::Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let backup = data_dir.join(format!(".browser-engine-old-{}", std::process::id()));
    if backup.exists() {
        let _ = fs::remove_dir_all(&backup);
    }
    if dest.exists() {
        fs::rename(dest, &backup)?;
    }
    if let Err(error) = fs::rename(extracted, dest) {
        if backup.exists() {
            let _ = fs::rename(&backup, dest);
        }
        let _ = fs::remove_dir_all(staging);
        return Err(error);
    }
    let _ = fs::remove_dir_all(staging);
    let _ = fs::remove_dir_all(&backup);
    Ok(())
}

fn cache_marker_matches(cache_dir: &Path, sha256: &str) -> bool {
    cache_dir.is_dir()
        && fs::read_to_string(cache_dir.join(".verified-sha256"))
            .ok()
            .is_some_and(|raw| raw.trim().eq_ignore_ascii_case(sha256))
}

pub fn install_cef_cache(
    cef_archive: &Path,
    cef_target: &SidecarTarget,
    data_dir: &Path,
    cef_version: &str,
) -> io::Result<PathBuf> {
    let tar = verify_and_inspect_archive(cef_archive, cef_target)?;
    fs::create_dir_all(data_dir)?;
    check_disk_space(data_dir, cef_target.size)?;
    let staging = data_dir.join(format!(".cef-staging-{}", std::process::id()));
    if staging.exists() {
        fs::remove_dir_all(&staging)?;
    }
    fs::create_dir_all(&staging)?;
    let extract_status = Command::new(&tar)
        .args(["--zstd", "-xf"])
        .arg(cef_archive)
        .arg("-C")
        .arg(&staging)
        .status();
    if !extract_status.is_ok_and(|status| status.success()) {
        let _ = fs::remove_dir_all(&staging);
        return Err(io::Error::other("could not extract CEF runtime archive"));
    }
    let extracted = staging.join("browser-engine");
    if !extracted.is_dir() {
        let _ = fs::remove_dir_all(&staging);
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "CEF runtime archive missing browser-engine directory",
        ));
    }
    fs::write(extracted.join(".verified-sha256"), &cef_target.sha256)?;
    let dest = cef_cache_dir(data_dir, cef_version);
    swap_staged_dir(&extracted, &dest, data_dir, &staging)?;
    Ok(dest)
}

pub fn install_wrapper_with_cef(
    wrapper_archive: &Path,
    wrapper_target: &SidecarTarget,
    cef_dir: &Path,
    data_dir: &Path,
    engine_version: u32,
) -> io::Result<PathBuf> {
    let tar = verify_and_inspect_archive(wrapper_archive, wrapper_target)?;
    fs::create_dir_all(data_dir)?;
    check_disk_space(data_dir, wrapper_target.size)?;
    let staging = data_dir.join(format!(".browser-engine-staging-{}", std::process::id()));
    if staging.exists() {
        fs::remove_dir_all(&staging)?;
    }
    let extracted = staging.join("browser-engine");
    if let Err(error) = copy_or_hardlink_dir(cef_dir, &extracted) {
        let _ = fs::remove_dir_all(&staging);
        return Err(error);
    }
    let _ = fs::remove_file(extracted.join(".verified-sha256"));
    let extract_status = Command::new(&tar)
        .args(["--zstd", "-xf"])
        .arg(wrapper_archive)
        .arg("-C")
        .arg(&staging)
        .status();
    if !extract_status.is_ok_and(|status| status.success()) {
        let _ = fs::remove_dir_all(&staging);
        return Err(io::Error::other(
            "could not extract browser wrapper archive",
        ));
    }
    #[cfg(target_os = "macos")]
    {
        let app = extracted.join("Optimal Browser Engine.app");
        if app.is_dir() {
            let status = Command::new("codesign")
                .args(["--force", "--deep", "--sign", "-"])
                .arg(&app)
                .status()?;
            if !status.success() {
                let _ = fs::remove_dir_all(&staging);
                return Err(io::Error::other(
                    "could not ad-hoc sign assembled app bundle",
                ));
            }
        }
    }
    #[cfg(windows)]
    if let Err(error) = grant_sandbox_rx(&extracted) {
        let _ = fs::remove_dir_all(&staging);
        return Err(error);
    }
    let dest = versioned_install_dir(data_dir, engine_version);
    swap_staged_dir(&extracted, &dest, data_dir, &staging)?;
    let binary = sidecar_binary_in(&dest);
    binary.is_file().then_some(binary).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "installed sidecar missing expected executable",
        )
    })
}

pub fn install_from_archive(
    archive_path: &Path,
    target: &SidecarTarget,
    data_dir: &Path,
) -> io::Result<PathBuf> {
    install_from_archive_versioned(archive_path, target, data_dir, None)
}

pub fn install_from_archive_versioned(
    archive_path: &Path,
    target: &SidecarTarget,
    data_dir: &Path,
    engine_version: Option<u32>,
) -> io::Result<PathBuf> {
    let tar = verify_and_inspect_archive(archive_path, target)?;
    fs::create_dir_all(data_dir)?;
    check_disk_space(data_dir, target.size)?;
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
    #[cfg(windows)]
    if let Err(error) = grant_sandbox_rx(&extracted) {
        let _ = fs::remove_dir_all(&staging);
        return Err(error);
    }

    let dest = match engine_version {
        Some(version) => versioned_install_dir(data_dir, version),
        None => data_dir.join("browser-engine"),
    };
    swap_staged_dir(&extracted, &dest, data_dir, &staging)?;

    let binary = sidecar_binary_in(&dest);
    binary.is_file().then_some(binary).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "installed sidecar missing expected executable",
        )
    })
}

async fn download_resumable(
    client: &reqwest::Client,
    url: &str,
    part_path: &Path,
    expected_size: u64,
) -> io::Result<()> {
    let existing = fs::metadata(part_path).map(|m| m.len()).unwrap_or(0);
    let resume_from = if existing > 0 && existing < expected_size {
        existing
    } else {
        0
    };
    let mut request = client.get(url);
    if resume_from > 0 {
        request = request.header(reqwest::header::RANGE, format!("bytes={resume_from}-"));
    }
    let mut response = request
        .send()
        .await
        .map_err(io::Error::other)?
        .error_for_status()
        .map_err(io::Error::other)?;
    let (mut writer, mut written) = if resume_from > 0
        && response.status() == reqwest::StatusCode::PARTIAL_CONTENT
        && response
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|value| value.to_str().ok())
            .and_then(content_range_start)
            == Some(resume_from)
    {
        let file = fs::OpenOptions::new().append(true).open(part_path)?;
        (file, resume_from)
    } else {
        let file = File::create(part_path)?;
        (file, 0u64)
    };
    while let Some(chunk) = response.chunk().await.map_err(io::Error::other)? {
        written = written.saturating_add(chunk.len() as u64);
        if written > expected_size {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "sidecar archive exceeded declared size",
            ));
        }
        writer.write_all(&chunk)?;
    }
    writer.flush()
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
    fs::create_dir_all(data_dir)?;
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
    if let Some((cef_target, wrapper_target)) = select_split_targets(&manifest, target_key)
        .map_err(|message| io::Error::new(io::ErrorKind::InvalidData, message))?
    {
        let cef_target = cef_target.clone();
        let wrapper_target = wrapper_target.clone();
        if cef_target.size == 0
            || cef_target.size > MAX_ARCHIVE_BYTES
            || wrapper_target.size == 0
            || wrapper_target.size > MAX_ARCHIVE_BYTES
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "sidecar archive size outside allowed limit",
            ));
        }
        let cache_dir = cef_cache_dir(data_dir, &manifest.cef_version);
        let cache_ready = cache_marker_matches(&cache_dir, &cef_target.sha256);
        let needed = if cache_ready {
            wrapper_target.size
        } else {
            cef_target.size.saturating_add(wrapper_target.size)
        };
        check_disk_space(data_dir, needed)?;
        let cef_dir = if cache_ready {
            cache_dir
        } else {
            let cef_url = resolve_archive_url(manifest_url, &cef_target.url)
                .map_err(|message| io::Error::new(io::ErrorKind::InvalidData, message))?;
            let cef_part = data_dir.join(format!(
                ".cef-runtime-{}.part",
                &cef_target.sha256[..cef_target.sha256.len().min(16)]
            ));
            download_resumable(&client, &cef_url, &cef_part, cef_target.size).await?;
            let data_clone = data_dir.to_path_buf();
            let cef_version = manifest.cef_version.clone();
            let part_clone = cef_part.clone();
            let installed = tokio::task::spawn_blocking(move || {
                install_cef_cache(&part_clone, &cef_target, &data_clone, &cef_version)
            })
            .await
            .map_err(io::Error::other)?;
            if installed.is_ok() {
                let _ = fs::remove_file(&cef_part);
            }
            installed?
        };
        let wrapper_url = resolve_archive_url(manifest_url, &wrapper_target.url)
            .map_err(|message| io::Error::new(io::ErrorKind::InvalidData, message))?;
        let wrapper_part = data_dir.join(format!(
            ".browser-wrapper-{}.part",
            &wrapper_target.sha256[..wrapper_target.sha256.len().min(16)]
        ));
        download_resumable(&client, &wrapper_url, &wrapper_part, wrapper_target.size).await?;
        let data_clone = data_dir.to_path_buf();
        let version = manifest.engine_version;
        let part_clone = wrapper_part.clone();
        let result = tokio::task::spawn_blocking(move || {
            install_wrapper_with_cef(&part_clone, &wrapper_target, &cef_dir, &data_clone, version)
        })
        .await
        .map_err(io::Error::other)?;
        if result.is_ok() {
            let _ = fs::remove_file(&wrapper_part);
        }
        return result;
    }
    let target = select_target(&manifest, target_key)
        .map_err(|message| io::Error::new(io::ErrorKind::InvalidData, message))?
        .clone();
    if target.size == 0 || target.size > MAX_ARCHIVE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "sidecar archive size outside allowed limit",
        ));
    }
    check_disk_space(data_dir, target.size)?;
    let archive_url = resolve_archive_url(manifest_url, &target.url)
        .map_err(|message| io::Error::new(io::ErrorKind::InvalidData, message))?;
    let part_path = data_dir.join(format!(
        ".browser-engine-{}.part",
        &target.sha256[..target.sha256.len().min(16)]
    ));
    download_resumable(&client, &archive_url, &part_path, target.size).await?;
    let data_dir = data_dir.to_path_buf();
    let version = manifest.engine_version;
    let part_clone = part_path.clone();
    let result = tokio::task::spawn_blocking(move || {
        install_from_archive_versioned(&part_clone, &target, &data_dir, Some(version))
    })
    .await
    .map_err(io::Error::other)?;
    if result.is_ok() {
        let _ = fs::remove_file(&part_path);
    }
    result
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
        let sha = optimal_core::hex_lower(Sha256::digest(payload).as_slice());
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
            cef_targets: BTreeMap::new(),
            wrapper_targets: BTreeMap::new(),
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
    fn validates_archive_urls_ranges_and_tar_entries() {
        assert_eq!(
            resolve_archive_url("https://example.com/v1/index.json", "engine.tar.zst").unwrap(),
            "https://example.com/v1/engine.tar.zst"
        );
        assert!(resolve_archive_url("http://example.com/index.json", "engine.tar.zst").is_err());
        assert!(resolve_archive_url("https://example.com/index.json", "../evil.tar.zst").is_err());

        assert_eq!(content_range_start("bytes 128-255/512"), Some(128));
        assert_eq!(content_range_start("bytes 0-10/11"), Some(0));
        assert_eq!(content_range_start("items 0-10/11"), None);

        assert!(validate_tar_entries("browser-engine/\nbrowser-engine/a.dll\n").is_ok());
        assert!(validate_tar_entries("browser-engine/../evil\n").is_err());
        assert!(validate_tar_entries("/etc/passwd\n").is_err());
        assert!(validate_tar_entries("other/file\n").is_err());
        assert!(validate_tar_entries("").is_err());
    }

    #[test]
    fn selects_split_targets_and_detects_cache_marker() {
        let sha = "b".repeat(64);
        let target = SidecarTarget {
            url: "part.tar.zst".into(),
            size: 128,
            sha256: sha.clone(),
        };
        let split = SidecarManifest {
            schema: SIDECAR_MANIFEST_SCHEMA,
            artifact: SIDECAR_ARTIFACT_NAME.into(),
            engine_version: SIDECAR_ENGINE_VERSION,
            cef_version: "158.0.7".into(),
            targets: BTreeMap::new(),
            cef_targets: BTreeMap::from([("windows-x64".into(), target.clone())]),
            wrapper_targets: BTreeMap::from([("windows-x64".into(), target.clone())]),
        };
        assert_eq!(
            select_split_targets(&split, "windows-x64").unwrap(),
            Some((&target, &target))
        );
        assert_eq!(select_split_targets(&split, "linux-x64").unwrap(), None);

        let mut incomplete = split.clone();
        incomplete.wrapper_targets.remove("windows-x64");
        incomplete
            .wrapper_targets
            .insert("linux-x64".into(), target);
        assert!(select_split_targets(&incomplete, "windows-x64").is_err());

        let dir = tempfile::tempdir().unwrap();
        assert!(!cache_marker_matches(dir.path(), &sha));
        std::fs::write(dir.path().join(".verified-sha256"), &sha).unwrap();
        assert!(cache_marker_matches(dir.path(), &sha));
        assert!(!cache_marker_matches(dir.path(), &"c".repeat(64)));
    }
}
