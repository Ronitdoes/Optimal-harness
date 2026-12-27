use super::*;

impl Workspace {
    pub fn open_for_extensions(root: &Path) -> anyhow::Result<Self> {
        Self::open(root, Default::default(), Default::default())
    }

    pub fn extension_names(&self, path: &str, limit: usize) -> anyhow::Result<Vec<String>> {
        let rel = self.0.scoped(path)?;
        anyhow::ensure!(
            !rel.external() && self.0.allows(&rel),
            "Invalid extension directory"
        );
        let dir = self.0.root.directory(&rel)?;
        let mut names = Vec::new();
        for entry in std::fs::read_dir(&dir.path)?.take(limit + 1) {
            let name = entry?.file_name();
            if let Some(name) = name.to_str() {
                names.push(name.to_owned());
            }
        }
        anyhow::ensure!(names.len() <= limit, "Too many extension entries");
        names.sort_unstable();
        Ok(names)
    }

    pub fn extension_file(&self, path: &str, limit: usize) -> anyhow::Result<Vec<u8>> {
        let rel = self.0.scoped(path)?;
        anyhow::ensure!(
            !rel.external() && self.0.allows(&rel),
            "Invalid extension file"
        );
        let (parent, target) = self.0.root.read_target(&rel)?;
        let name = target.file_name().ok_or(Error::Denied)?;
        let (file, _) = parent.open_child_file(&self.0.root, name, true)?;
        Ok(paths::read(&file, limit)?)
    }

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
        let tools = crate::definitions::enabled(grant.allow_write, grant.allow_shell);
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
            agents_watch: view::search_index::AgentsWatch::new(),
            agents_cache: Mutex::default(),
        })))
    }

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
