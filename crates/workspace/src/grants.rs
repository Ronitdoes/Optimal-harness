use super::*;

#[derive(Default, Clone)]
pub struct WorkspaceGrant {
    pub allow_write: bool,
    pub allow_shell: bool,
    pub full_control: bool,
    pub batched_backup_flush: bool,
    pub protected_paths: Vec<String>,
}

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

    pub fn in_process(credential_filter: fn(&OsStr) -> bool) -> Self {
        use std::{env, ffi::OsString, sync::Mutex};
        type CacheKey = (
            Option<OsString>,
            Option<OsString>,
            Option<OsString>,
            Option<OsString>,
        );
        type CacheVal = (Option<PathBuf>, Option<PathBuf>);
        static PROGRAMS_CACHE: Mutex<Option<(CacheKey, CacheVal)>> = Mutex::new(None);
        let key: CacheKey = (
            env::var_os("OPTIMAL_RG"),
            env::var_os("OPTIMAL_GIT"),
            env::var_os("ProgramFiles"),
            env::var_os("PATH"),
        );
        let (ripgrep, git) = {
            let mut slot = PROGRAMS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((cached_key, cached_val)) = slot.as_ref()
                && *cached_key == key
            {
                cached_val.clone()
            } else {
                let find_on_path = |name: &str| {
                    key.3.as_ref().and_then(|value| {
                        env::split_paths(value)
                            .filter(|dir| dir.is_absolute())
                            .map(|dir| dir.join(name))
                            .find(|exe| exe.is_file())
                    })
                };
                let rg = key
                    .0
                    .clone()
                    .map(PathBuf::from)
                    .or_else(|| find_on_path("rg.exe"));
                let git = key
                    .1
                    .clone()
                    .map(PathBuf::from)
                    .or_else(|| {
                        let directory = PathBuf::from(key.2.as_ref()?);
                        let git = directory.join("Git/mingw64/bin/git.exe");
                        if git.is_file() {
                            return Some(git);
                        }
                        let cmd_git = directory.join("Git/cmd/git.exe");
                        cmd_git.is_file().then_some(cmd_git)
                    })
                    .or_else(|| find_on_path("git.exe"));
                let val = (rg, git);
                *slot = Some((key, val.clone()));
                val
            }
        };
        Self {
            credential_filter: Some(credential_filter),
            ripgrep,
            git,
            command_files: env::var_os("OPTIMAL_TOOL_FILES")
                .map_or_else(Vec::new, |value| env::split_paths(&value).collect()),
        }
    }
}
