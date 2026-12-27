use super::*;
use std::process::{Command, Stdio};

#[cfg(target_os = "macos")]
fn launcher(name: &str, _: &CancellationToken, _: Instant) -> Result<Command, LaunchError> {
    let mut command = Command::new("/usr/bin/open");
    command.args(["-a", name]);
    Ok(command)
}

#[cfg(not(target_os = "macos"))]
fn launcher(
    name: &str,
    cancel: &CancellationToken,
    deadline: Instant,
) -> Result<Command, LaunchError> {
    let entry = super::linux::resolve(
        name,
        cancel,
        deadline,
        &[
            "/usr/local/share/applications",
            "/usr/share/applications",
            "/var/lib/flatpak/exports/share/applications",
            "/var/lib/snapd/desktop/applications",
        ],
    )?;
    let mut command = Command::new("/usr/bin/gio");
    command.arg("launch").arg(entry);
    Ok(command)
}

pub(super) fn open(
    name: &str,
    cancel: &CancellationToken,
    deadline: Instant,
) -> Result<(), LaunchError> {
    let mut command = launcher(name, cancel, deadline)?;
    command
        .current_dir("/")
        .env_clear()
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for key in [
        "HOME",
        "USER",
        "LOGNAME",
        "LANG",
        "LC_ALL",
        "TMPDIR",
        "TZ",
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XDG_RUNTIME_DIR",
        "XDG_CURRENT_DESKTOP",
        "XDG_SESSION_TYPE",
        "DBUS_SESSION_BUS_ADDRESS",
        "XAUTHORITY",
        "AT_SPI_BUS_ADDRESS",
    ] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    check(cancel, deadline)?;
    let mut helper = command.spawn().map_err(|_| LaunchError::Unavailable)?;
    loop {
        match helper.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(_)) => return Err(LaunchError::Unknown),
            Ok(None) if check(cancel, deadline).is_ok() => {
                std::thread::sleep(Duration::from_millis(25))
            }
            _ => {
                let _ = helper.kill();
                let _ = helper.wait();
                return Err(LaunchError::Unknown);
            }
        }
    }
}
