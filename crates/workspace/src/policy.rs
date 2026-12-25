use super::*;

impl ToolPolicy for WorkspaceRun {
    fn authorize<'a>(&'a self, call: &'a ValidatedCall) -> BoxFuture<'a, Decision> {
        Box::pin(async move {
            if matches!(
                Operation::parse(&self.workspace, call),
                Ok(_)
                    | Err(Error::Invalid
                        | Error::UnsafePath
                        | Error::ReservedDeviceName(_)
                        | Error::AlternateDataStream
                        | Error::RootDeleteRejected
                        | Error::InvalidDetail(_)
                        | Error::InvalidDetailOwned(_)
                        | Error::EmptySearchPattern
                        | Error::InvalidRevision
                        | Error::InvalidStartLine
                        | Error::InvalidByteOffset
                        | Error::InvalidTimeout { .. })
            ) {
                Decision::Allow
            } else {
                Decision::Deny
            }
        })
    }

    fn requires_approval(&self, call: &ValidatedCall) -> bool {
        call.targets_dotenv()
            || !self.workspace.grant.full_control
                && Operation::parse(&self.workspace, call)
                    .is_ok_and(|operation| operation.mutates())
    }

    fn approval_scope(&self) -> Value {
        use std::os::windows::ffi::OsStrExt;
        let encoded = |path: &Path| path.as_os_str().encode_wide().collect::<Vec<_>>();
        let workspace = &self.workspace;
        let mut scope = serde_json::json!({
            "workspace": workspace.root.identity.bytes(),
            "workspace_path": workspace.root.display_name(),
            "write": workspace.grant.allow_write,
            "shell": workspace.grant.allow_shell,
            "shell_execution": workspace.grant.allow_shell.then_some("host"),
            "path_scope":"fixed_local_ntfs",
            "ripgrep": workspace.programs.ripgrep.as_deref().map(encoded),
            "git": workspace.programs.git.as_deref().map(encoded),
            "command_files": workspace.programs.command_files.iter().map(|path| encoded(path)).collect::<Vec<_>>(),
        });
        if workspace.grant.full_control {
            scope["full_control"] = true.into();
        }
        scope
    }
}
