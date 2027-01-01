use super::*;
use anyhow::{Context, Result, ensure};
use flate2::read::GzDecoder;
use serde::Deserialize;
use std::{
    fs,
    io::{Read, Write},
    path::Component,
    sync::LazyLock,
};
use tempfile::TempDir;

macro_rules! driver {
    ($platform:literal, $executable:literal) => {
        const MANIFEST: &[u8] =
            include_bytes!(concat!("../../../assets/cua-driver/", $platform, ".json"));
        const PAYLOAD: &[u8] =
            include_bytes!(concat!("../../../assets/cua-driver/", $platform, ".gz"));
        const PROGRAM: &str = $executable;
    };
}

#[cfg(all(windows, target_arch = "x86_64"))]
driver!("windows-amd64", "cua-driver.exe");
#[cfg(all(windows, target_arch = "aarch64"))]
driver!("windows-arm64", "cua-driver.exe");
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
driver!("linux-amd64", "cua-driver");
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
driver!("linux-arm64", "cua-driver");
#[cfg(target_os = "macos")]
driver!("macos", "cua-driver");

#[cfg(not(any(
    target_os = "macos",
    all(
        any(windows, target_os = "linux"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    )
)))]
mod unsupported {
    pub(super) const MANIFEST: &[u8] = &[];
    pub(super) const PAYLOAD: &[u8] = &[];
    pub(super) const PROGRAM: &str = "";
}
#[cfg(not(any(
    target_os = "macos",
    all(
        any(windows, target_os = "linux"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    )
)))]
use unsupported::*;

pub(super) const AVAILABLE: bool = !PROGRAM.is_empty();
pub(super) static IDENTITY: LazyLock<String> = LazyLock::new(|| {
    let mut bytes = MANIFEST.to_vec();
    let catalog = (
        super::computer_use::open_app_definition(true),
        super::computer_use::driver::catalog(),
    );
    serde_json::to_writer(&mut bytes, &catalog).expect("built-in catalog");
    digest(&bytes)
});
const MAX_DRIVER_BYTES: usize = 64 * 1024 * 1024;
const LICENSE: &str = include_str!("../../../assets/cua-driver/LICENSE");
const NOTICES: &str = include_str!("../../../assets/cua-driver/THIRD_PARTY_NOTICES.md");

#[derive(Deserialize)]
struct Asset {
    path: String,
    bytes: usize,
    executable: bool,
    sha256: String,
}

fn unpack(root: &Path, cancel: &CancellationToken) -> Result<()> {
    let mut contents = GzDecoder::new(PAYLOAD);
    let mut remaining = MAX_DRIVER_BYTES;
    for asset in serde_json::from_slice::<Vec<Asset>>(MANIFEST)? {
        ensure!(!cancel.is_cancelled());
        let relative = Path::new(&asset.path);
        ensure!(
            relative
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
        );
        remaining = remaining
            .checked_sub(asset.bytes)
            .context("Oversized computer use driver")?;
        let mut bytes = vec![0; asset.bytes];
        contents.read_exact(&mut bytes)?;
        ensure!(digest(&bytes) == asset.sha256);
        let path = root.join(relative);
        fs::create_dir_all(path.parent().context("Missing driver directory")?)?;
        let mut file = fs::File::create_new(path)?;
        file.write_all(&bytes)?;
        ensure!(asset.executable || asset.path != PROGRAM);
        #[cfg(unix)]
        if asset.executable {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o700))?;
        }
    }
    ensure!(contents.read(&mut [0])? == 0);
    fs::write(root.join("LICENSE"), LICENSE)?;
    fs::write(root.join("THIRD_PARTY_NOTICES.md"), NOTICES)?;
    Ok(())
}

fn isolated_tracker(root: &Path) -> Result<RunEditTracker> {
    #[cfg(windows)]
    return Ok(Workspace::open(
        root,
        optimal_workspace::WorkspaceGrant {
            allow_shell: true,
            allow_write: true,
            ..Default::default()
        },
        optimal_workspace::WorkspacePrograms {
            credential_filter: Some(optimal_providers::credential_environment),
            ..Default::default()
        },
    )?
    .start_run()
    .tracker());
    #[cfg(unix)]
    Workspace::open_with_permissions(root, true, true)?
        .tracker()
        .context("Missing driver tracker")
}

pub(super) fn cleanup(directory: TempDir) -> bool {
    #[cfg(windows)]
    {
        let executable = directory.path().join(PROGRAM);
        for delay_ms in [10, 20, 40, 80, 160, 320] {
            match fs::remove_file(&executable) {
                Err(error) if matches!(error.raw_os_error(), Some(5 | 32)) => {
                    std::thread::sleep(std::time::Duration::from_millis(delay_ms));
                }
                _ => break,
            }
        }
    }
    directory.close().is_ok()
}

pub(super) struct Driver {
    pub directory: TempDir,
    pub command: Vec<String>,
    pub environment: BTreeMap<String, String>,
    pub tracker: RunEditTracker,
}

pub(super) fn prepare(
    profile: &Path,
    tracker: Option<RunEditTracker>,
    cancel: &CancellationToken,
) -> Result<Driver> {
    ensure!(AVAILABLE && !cancel.is_cancelled());
    let directory = tempfile::Builder::new()
        .prefix("computer-use-")
        .tempdir_in(profile)?;
    let root = directory.path().canonicalize()?;
    unpack(&root, cancel)?;
    let command = vec![
        root.join(PROGRAM)
            .to_str()
            .context("Invalid driver path")?
            .to_owned(),
        "mcp".into(),
        "--direct".into(),
        "--legacy-mcp".into(),
    ];
    let mut environment = BTreeMap::new();
    mcp::computer_environment(&mut environment);
    environment.insert("DO_NOT_TRACK".into(), "1".into());
    environment.insert("CUA_TELEMETRY".into(), "0".into());
    environment.insert("CUA_DRIVER_RS_UPDATE_CHECK".into(), "false".into());
    for key in ["CUA_DRIVER_RS_HOME", "CUA_HOME"] {
        environment.insert(key.into(), display_path(&root));
    }
    let tracker = match tracker {
        Some(tracker) => tracker,
        None => isolated_tracker(&root)?,
    };
    Ok(Driver {
        directory,
        command,
        environment,
        tracker,
    })
}
