use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

#[cfg(any(test, all(unix, not(target_os = "macos"))))]
mod linux;
#[cfg(windows)]
#[path = "windows.rs"]
mod platform;
#[cfg(unix)]
#[path = "unix.rs"]
mod platform;

mod availability;
pub use availability::{Availability, availability};

pub const MAX_NAME_CHARS: usize = 96;
#[cfg(any(test, not(target_os = "macos")))]
const MAX_ENTRIES: usize = 4096;
const TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, PartialEq, Eq)]
pub enum LaunchError {
    InvalidName,
    NotFound,
    Ambiguous,
    Unavailable,
    Cancelled,
    TimedOut,
    Unknown,
}

pub fn valid_name(name: &str) -> bool {
    name.starts_with(char::is_alphanumeric)
        && name.trim_end() == name
        && name.chars().count() <= MAX_NAME_CHARS
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || " .+-_()'&".contains(c))
        && !name.contains(" -")
        && !name.contains("..")
        && ![".exe", ".lnk", ".desktop", ".app", ".bat", ".cmd", ".ps1"]
            .iter()
            .any(|suffix| name.to_ascii_lowercase().ends_with(suffix))
}

fn check(cancel: &CancellationToken, deadline: Instant) -> Result<(), LaunchError> {
    if cancel.is_cancelled() {
        Err(LaunchError::Cancelled)
    } else if Instant::now() >= deadline {
        Err(LaunchError::TimedOut)
    } else {
        Ok(())
    }
}

pub fn open(name: &str, cancel: &CancellationToken) -> Result<(), LaunchError> {
    if !valid_name(name) {
        return Err(LaunchError::InvalidName);
    }
    let deadline = Instant::now() + TIMEOUT;
    check(cancel, deadline)?;
    platform::open(name, cancel, deadline)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_names_cannot_supply_paths_flags_or_a_command() {
        for valid in [
            "Notepad",
            "Notepad++",
            "Visual Studio Code",
            "TextEdit",
            "電卓",
        ] {
            assert!(valid_name(valid));
        }
        for invalid in [
            "",
            " App",
            "App ",
            "-a",
            "/bin/sh",
            r"C:\temp\app.exe",
            "app.exe",
            "app.LNK",
            "app.desktop",
            "app --flag",
            "shell:AppsFolder",
            "../App",
            "name\nApp",
            "App; echo",
            "file://something",
            "$(command)",
            "a\0b",
        ] {
            assert_eq!(
                open(invalid, &CancellationToken::new()),
                Err(LaunchError::InvalidName)
            );
        }
        assert!(valid_name(&"a".repeat(MAX_NAME_CHARS)));
        assert!(!valid_name(&"a".repeat(MAX_NAME_CHARS + 1)));
        let cancel = CancellationToken::new();
        cancel.cancel();
        assert_eq!(open("Notepad", &cancel), Err(LaunchError::Cancelled));
    }
}
