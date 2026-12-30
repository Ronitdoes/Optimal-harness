#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    UserNamespaces,
    SetuidHelper,
    Disabled(&'static str),
}

impl Mode {
    pub const fn is_enabled(self) -> bool {
        matches!(self, Self::UserNamespaces | Self::SetuidHelper)
    }

    pub fn diagnostic_line(self) -> String {
        match self {
            Self::UserNamespaces => "browser engine: sandbox: on (userns)".to_owned(),
            Self::SetuidHelper => "browser engine: sandbox: on (suid)".to_owned(),
            Self::Disabled(reason) => format!("browser engine: sandbox: off ({reason})"),
        }
    }
}

#[cfg(target_os = "linux")]
pub fn probe() -> Mode {
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;

    if unsafe { libc::geteuid() } == 0 {
        return Mode::Disabled("running as root");
    }
    let suid_candidates = [
        std::env::var_os("CHROME_DEVEL_SANDBOX").map(std::path::PathBuf::from),
        std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|p| p.join("chrome-sandbox"))),
    ];
    for candidate in suid_candidates.into_iter().flatten() {
        if Path::new(&candidate).is_file()
            && let Ok(meta) = std::fs::metadata(&candidate)
            && meta.uid() == 0
            && (meta.mode() & 0o4000) != 0
        {
            return Mode::SetuidHelper;
        }
    }
    let apparmor_restricted =
        std::fs::read_to_string("/proc/sys/kernel/apparmor_restrict_unprivileged_userns")
            .ok()
            .is_some_and(|raw| raw.trim() == "1");
    if apparmor_restricted {
        return Mode::Disabled("apparmor restricts unprivileged user namespaces");
    }
    let userns_disabled = std::fs::read_to_string("/proc/sys/kernel/unprivileged_userns_clone")
        .ok()
        .is_some_and(|raw| raw.trim() == "0");
    if userns_disabled {
        return Mode::Disabled("unprivileged user namespaces disabled by sysctl");
    }
    Mode::UserNamespaces
}

#[cfg(not(target_os = "linux"))]
pub fn probe() -> Mode {
    Mode::UserNamespaces
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostic_lines_report_sandbox_mode() {
        assert!(Mode::UserNamespaces.is_enabled());
        assert!(Mode::SetuidHelper.is_enabled());
        assert!(!Mode::Disabled("reason").is_enabled());
        assert!(Mode::Disabled("root").diagnostic_line().contains("root"));
    }
}
