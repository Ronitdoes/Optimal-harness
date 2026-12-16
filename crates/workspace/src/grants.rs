use super::*;

/// The client establishes this grant independently of model-supplied arguments.
#[derive(Default, Clone)]
pub struct WorkspaceGrant {
    pub allow_write: bool,
    pub allow_shell: bool,
    pub full_control: bool,
    pub batched_backup_flush: bool,
    pub protected_paths: Vec<String>,
}

#[cfg(feature = "persistence")]
impl WorkspaceGrant {
    pub fn protect_database(&mut self, root: &Path, database: &Path) -> anyhow::Result<()> {
        let root = Root::open(root)?;
        self.protect_database_with_root(&root, database)
    }

    pub(crate) fn protect_database_with_root(
        &mut self,
        root: &Root,
        database: &Path,
    ) -> anyhow::Result<()> {
        let resolved_database = canonicalize_or_parent(database);
        if let Some(path) = root.relative_name(&resolved_database)? {
            for suffix in ["", "-wal", "-shm", "-journal", ".runner.lock"] {
                let protected = format!("{path}{suffix}");
                Relative::parse(&protected)?;
                self.protected_paths.push(protected);
            }
        }
        Ok(())
    }
}

#[cfg(feature = "persistence")]
pub fn canonical_database_path(path: &Path) -> PathBuf {
    canonicalize_or_parent(path)
}

#[cfg(feature = "persistence")]
fn canonicalize_or_parent(path: &Path) -> PathBuf {
    match std::fs::canonicalize(path) {
        Ok(canonical) => canonical,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
                std::fs::canonicalize(parent)
                    .map(|dir| dir.join(name))
                    .unwrap_or_else(|_| path.to_path_buf())
            } else {
                path.to_path_buf()
            }
        }
        Err(_) => path.to_path_buf(),
    }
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

    /// Ephemeral workspaces never launch rg. Durable approval bindings still
    /// include the discovered path for compatibility with existing sessions.
    pub fn in_process(credential_filter: fn(&OsStr) -> bool) -> Self {
        use std::env;
        Self {
            credential_filter: Some(credential_filter),
            ripgrep: env::var_os("OPTIMAL_RG").map(PathBuf::from),
            git: env::var_os("OPTIMAL_GIT").map(PathBuf::from).or_else(|| {
                let directory = PathBuf::from(env::var_os("ProgramFiles")?);
                let git = directory.join("Git/mingw64/bin/git.exe");
                git.is_file().then_some(git)
            }),
            command_files: env::var_os("OPTIMAL_TOOL_FILES")
                .map_or_else(Vec::new, |value| env::split_paths(&value).collect()),
        }
    }
}
