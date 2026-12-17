use super::*;

impl Workspace {
    pub fn open(
        root: &Path,
        grant: WorkspaceGrant,
        programs: WorkspacePrograms,
    ) -> anyhow::Result<Self> {
        let tools = definitions();
        Self::open_with_tools(root, grant, programs, tools, ProcessRegistry::new())
    }

    #[cfg(feature = "service")]
    pub fn open_granted(
        root: &Path,
        grant: WorkspaceGrant,
        programs: WorkspacePrograms,
        planning: bool,
    ) -> anyhow::Result<Self> {
        Self::open_with_processes(root, grant, programs, planning, ProcessRegistry::new())
    }

    #[cfg(feature = "service")]
    pub fn open_with_processes(
        root: &Path,
        mut grant: WorkspaceGrant,
        programs: WorkspacePrograms,
        planning: bool,
        processes: ProcessRegistry,
    ) -> anyhow::Result<Self> {
        if planning {
            grant.allow_write = false;
            grant.allow_shell = false;
            grant.full_control = false;
        }
        let mut tools = definitions();
        tools.retain(|tool| match tool.name.as_str() {
            "read_file" | "list_files" | "search" | "git_status" | "git_diff" => true,
            "write_file" | "propose_edit" | "edit_file" | "delete_file" | "delete_directory"
            | "batch_file_ops" => grant.allow_write,
            "execute_command" | "bg_process" | "wait_for" | "http_request" => grant.allow_shell,
            "read_command_output" => grant.allow_shell,
            _ => false,
        });
        Self::open_with_tools(root, grant, programs, tools, processes)
    }

    fn open_with_tools(
        root: &Path,
        grant: WorkspaceGrant,
        programs: WorkspacePrograms,
        definitions: Vec<ToolDefinition>,
        processes: ProcessRegistry,
    ) -> anyhow::Result<Self> {
        let root = Root::open(root)?;
        Self::open_with_opened_root(root, grant, programs, definitions, processes)
    }

    fn open_with_opened_root(
        root: Root,
        grant: WorkspaceGrant,
        programs: WorkspacePrograms,
        definitions: Vec<ToolDefinition>,
        processes: ProcessRegistry,
    ) -> anyhow::Result<Self> {
        let programs = WorkspacePrograms {
            credential_filter: programs.credential_filter,
            ripgrep: match programs.ripgrep {
                Some(file) => match trusted_file(&root, &file) {
                    Ok(file) => Some(file),
                    Err(Error::Io(error)) if error.kind() == io::ErrorKind::NotFound => None,
                    Err(error) => return Err(error.into()),
                },
                None => None,
            },
            git: programs
                .git
                .map(|file| trusted_file(&root, &file))
                .transpose()?,
            command_files: programs
                .command_files
                .iter()
                .map(|file| trusted_file(&root, file))
                .collect::<Result<_>>()?,
        };
        Ok(Self(Arc::new(WorkspaceInner {
            root: Arc::new(root),
            grant,
            programs,
            definitions,
            processes,
        })))
    }

    /// Use one handle for each agent run, including its terminal cleanup.
    pub fn start_run(&self) -> WorkspaceRun {
        WorkspaceRun {
            workspace: self.0.clone(),
            mutation: Arc::new(Mutex::new(Mutation::default())),
            worker: Arc::new(tokio::sync::Semaphore::new(EXCLUSIVE_UNITS as usize)),
            path_locks: Arc::new(Mutex::new(BTreeMap::new())),
            recorder: None,
        }
    }
}

fn trusted_file(root: &Root, path: &Path) -> Result<PathBuf> {
    if !path.is_absolute() {
        return Err(Error::ProgramUnavailable);
    }
    let resolved = std::fs::canonicalize(path)?;
    if root.contains(&resolved) || !resolved.is_file() {
        return Err(Error::ProgramUnavailable);
    }
    Ok(resolved)
}
