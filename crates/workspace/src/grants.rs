use super::*;

/// The client establishes this grant independently of model-supplied arguments.
#[derive(Default, Clone)]
pub struct WorkspaceGrant {
    pub allow_write: bool,
    pub allow_shell: bool,
    pub full_control: bool,
    pub batched_backup_flush: bool,
    /// Legacy configuration only. File tools no longer enforce exclusions.
    pub protected_paths: Vec<String>,
}

/// Host-selected installed programs and portable shell runtime files.
#[derive(Default, Clone)]
pub struct WorkspacePrograms {
    pub credential_filter: Option<fn(&OsStr) -> bool>,
    pub ripgrep: Option<PathBuf>,
    pub git: Option<PathBuf>,
    pub command_files: Vec<PathBuf>,
}

impl WorkspacePrograms {
    pub fn discover(credential_filter: fn(&OsStr) -> bool) -> Self {
        Self::in_process(credential_filter)
    }

    /// Content search may use an audited, post-validated `rg.exe` fast path
    /// (falling back to in-process search when unavailable or unsupported).
    /// Durable approval bindings include the discovered path.
    pub fn in_process(credential_filter: fn(&OsStr) -> bool) -> Self {
        use std::env;
        let find_on_path = |name: &str| {
            env::var_os("PATH").and_then(|value| {
                env::split_paths(&value)
                    .filter(|dir| dir.is_absolute())
                    .map(|dir| dir.join(name))
                    .find(|exe| exe.is_file())
            })
        };
        Self {
            credential_filter: Some(credential_filter),
            ripgrep: env::var_os("OPTIMAL_RG")
                .map(PathBuf::from)
                .or_else(|| find_on_path("rg.exe")),
            git: env::var_os("OPTIMAL_GIT")
                .map(PathBuf::from)
                .or_else(|| {
                    let directory = PathBuf::from(env::var_os("ProgramFiles")?);
                    let git = directory.join("Git/mingw64/bin/git.exe");
                    if git.is_file() {
                        return Some(git);
                    }
                    let cmd_git = directory.join("Git/cmd/git.exe");
                    cmd_git.is_file().then_some(cmd_git)
                })
                .or_else(|| find_on_path("git.exe")),
            command_files: env::var_os("OPTIMAL_TOOL_FILES")
                .map_or_else(Vec::new, |value| env::split_paths(&value).collect()),
        }
    }
}
