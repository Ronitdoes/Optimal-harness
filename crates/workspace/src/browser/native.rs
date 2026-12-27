use std::{
    ffi::OsString,
    fs::File,
    io,
    path::{Path, PathBuf},
};

pub(super) fn installed() -> Option<PathBuf> {
    #[cfg(windows)]
    let candidates = ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .flat_map(|base| {
            [
                "Google/Chrome/Application/chrome.exe",
                "Microsoft/Edge/Application/msedge.exe",
                "BraveSoftware/Brave-Browser/Application/brave.exe",
                "Chromium/Application/chrome.exe",
            ]
            .map(move |name| base.join(name))
        });
    #[cfg(target_os = "macos")]
    let candidates = [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
    ]
    .into_iter()
    .map(PathBuf::from);
    #[cfg(all(unix, not(target_os = "macos")))]
    let candidates = [
        "/opt/google/chrome/chrome",
        "/usr/lib/chromium/chromium",
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
        "/usr/bin/google-chrome",
        "/usr/bin/microsoft-edge",
        "/usr/bin/brave-browser",
    ]
    .into_iter()
    .map(PathBuf::from);
    candidates.into_iter().find(|path| path.is_file())
}

fn arguments(profile: &Path) -> Vec<OsString> {
    let mut data = OsString::from("--user-data-dir=");
    data.push(profile);
    let mut args = vec![data];
    args.extend(
        [
            "--remote-debugging-pipe",
            "--headless=new",
            "--window-size=1100,800",
            "--enable-automation",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-background-networking",
            "--disable-component-update",
            "--disable-sync",
            "--disable-extensions",
            "--disable-default-apps",
            "--disable-notifications",
            "--disable-breakpad",
            "--disable-features=Translate,OptimizationHints,MediaRouter",
            "--disable-save-password-bubble",
        ]
        .map(OsString::from),
    );
    args
}

#[cfg(windows)]
pub(super) use crate::windows::runner::BrowserProcess;
#[cfg(windows)]
pub(super) fn launch(program: &Path, profile: &Path) -> io::Result<(BrowserProcess, File, File)> {
    BrowserProcess::launch(program, profile, arguments(profile))
}

#[cfg(unix)]
pub(super) struct BrowserProcess(std::process::Child);

#[cfg(unix)]
impl Drop for BrowserProcess {
    fn drop(&mut self) {
        unsafe {
            libc::kill(-(self.0.id() as i32), libc::SIGKILL);
        }
        let _ = self.0.wait();
    }
}

#[cfg(unix)]
pub(super) fn launch(program: &Path, profile: &Path) -> io::Result<(BrowserProcess, File, File)> {
    use std::{
        os::{
            fd::{AsRawFd, FromRawFd, OwnedFd},
            unix::process::CommandExt,
        },
        process::{Command, Stdio},
    };
    fn high_fd(fd: impl AsRawFd) -> io::Result<OwnedFd> {
        let high = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 5) };
        if high < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { OwnedFd::from_raw_fd(high) })
    }
    let (read, send) = io::pipe()?;
    let (receive, write) = io::pipe()?;
    let read = high_fd(read)?;
    let write = high_fd(write)?;
    let mut command = Command::new(program);
    command
        .args(arguments(profile))
        .arg("about:blank")
        .env_clear()
        .current_dir(profile)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for key in [
        "HOME",
        "LANG",
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XAUTHORITY",
        "XDG_RUNTIME_DIR",
        "DBUS_SESSION_BUS_ADDRESS",
        "TMPDIR",
    ] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    command.env("PATH", "/usr/bin:/bin");
    unsafe {
        command.pre_exec(move || {
            if libc::dup2(read.as_raw_fd(), 3) < 0 || libc::dup2(write.as_raw_fd(), 4) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = BrowserProcess(command.spawn()?);
    Ok((
        child,
        File::from(OwnedFd::from(receive)),
        File::from(OwnedFd::from(send)),
    ))
}
