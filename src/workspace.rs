//! Workspace tools for the qualified Windows filesystem and command runner.

mod files;
mod output;
mod paths;
mod runner;
#[cfg(test)]
mod tests;
mod view;

use crate::{
    model::BoxFuture,
    tools::{
        Decision, Field, FieldType, ToolDefinition, ToolFailureCode, ToolOutcome, ToolPolicy,
        ToolRegistry, ValidatedCall,
    },
};
use paths::{Relative, Root};
use serde_json::Value;
use std::{
    ffi::OsStr,
    io,
    os::windows::io::{FromRawHandle, OwnedHandle},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::{
    Foundation::{ERROR_ALREADY_EXISTS, GetLastError},
    System::Threading::CreateEventW,
};

type Result<T> = std::result::Result<T, Error>;
const AUDIT_STAGE: &str = "auditing workspace permissions";

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("Operation is outside the workspace grant.")]
    Denied,
    #[error("The workspace changed since it was observed, or the destination already exists.")]
    Conflict,
    #[error("Required workspace isolation is unavailable.")]
    ScopeUnavailable,
    #[error("Another run holds the workspace mutation lock.")]
    Busy,
    #[error("The command runner could not start in isolation.")]
    Runner(#[source] io::Error),
    #[error("The command runner could not confirm process cleanup.")]
    Cleanup,
    #[error("Workspace I/O failed.")]
    Io(#[from] io::Error),
    #[error(
        "The workspace copy exceeds {limit} entries at '{path}'. Search a narrower path or remove large directories from the copy."
    )]
    TreeLimit { path: String, limit: usize },
    #[error(
        "The source ACL audit exceeds {limit} entries at '{path}'. Use a smaller workspace for subprocesses."
    )]
    AuditLimit { path: String, limit: usize },
    #[error("Cannot copy '{path}' because it exceeds the {limit}-byte per-file copy limit.")]
    CopyFileLimit { path: String, limit: u64 },
    #[error("Adding '{path}' exceeds the {limit}-byte workspace copy limit.")]
    CopyBytesLimit { path: String, limit: u64 },
    #[error("The file exceeds the {limit}-byte read limit.")]
    ReadFileLimit { limit: usize },
    #[error(
        "max_lines exceeds the {limit}-line page limit. Use at most {limit} lines and continue with next_line."
    )]
    ReadLineLimit { limit: usize },
    #[error("The proposed contents for '{path}' exceed the {limit}-byte file limit.")]
    EditSizeLimit { path: String, limit: usize },
    #[error(
        "The patch for '{path}' exceeds the diff size or complexity limit. Split the edit into smaller changes."
    )]
    PatchLimit { path: String },
    #[error("{operation} exceeded the {limit}-byte output limit.")]
    OutputLimit {
        operation: &'static str,
        limit: usize,
    },
    #[error("The command line exceeds the {limit}-UTF-16-unit limit. Shorten the command.")]
    CommandLineLimit { limit: usize },
    #[error("The shell command exceeds the {limit}-byte input limit. Shorten the command.")]
    ShellCommandLimit { limit: usize },
    #[error("The runner has more than {limit} configured portable runtime files.")]
    RuntimeFileLimit { limit: usize },
    #[error("The workspace operation received an invalid argument.")]
    Invalid,
    #[error("The command output is no longer available in this run.")]
    OutputUnavailable,
    #[error("The file is not UTF-8 text.")]
    Text,
    #[error("The old text occurs more than once.")]
    AmbiguousEdit,
    #[error("The command exceeded its time limit.")]
    Timeout,
    #[error("The workspace subprocess timed out while {0}.")]
    SetupTimeout(&'static str),
    #[error("The requested workspace program is unavailable.")]
    ProgramUnavailable,
    #[error("Git could not inspect the scoped repository view.")]
    Git,
    #[error("The workspace operation was cancelled.")]
    Cancelled,
}

impl Error {
    fn tool_failure(self) -> ToolOutcome {
        use ToolFailureCode::*;
        let (code, message) = match &self {
            Self::Io(error) if error.kind() == io::ErrorKind::NotFound => {
                (Some(NotFound), "Workspace path was not found.".into())
            }
            Self::Io(error) if error.kind() == io::ErrorKind::PermissionDenied => (
                Some(PermissionDenied),
                "The filesystem denied access to the workspace path.".into(),
            ),
            Self::Invalid => (Some(InvalidArgument), self.to_string()),
            Self::OutputUnavailable => (Some(NotFound), self.to_string()),
            Self::SetupTimeout(AUDIT_STAGE) => (
                None,
                format!(
                    "{self} The permission audit checks the entire workspace root, including paths outside the copy."
                ),
            ),
            Self::TreeLimit { .. }
            | Self::AuditLimit { .. }
            | Self::CopyFileLimit { .. }
            | Self::CopyBytesLimit { .. }
            | Self::ReadFileLimit { .. }
            | Self::ReadLineLimit { .. }
            | Self::EditSizeLimit { .. }
            | Self::PatchLimit { .. }
            | Self::OutputLimit { .. }
            | Self::CommandLineLimit { .. }
            | Self::ShellCommandLimit { .. }
            | Self::RuntimeFileLimit { .. } => (Some(LimitExceeded), self.to_string()),
            _ => (None, self.to_string()),
        };
        ToolOutcome::Failed { message, code }
    }
}

/// The client establishes this grant independently of model-supplied arguments.
#[derive(Default, Clone)]
pub struct WorkspaceGrant {
    pub allow_write: bool,
    pub allow_shell: bool,
    pub full_control: bool,
    pub protected_paths: Vec<String>,
}

#[cfg(feature = "persistence")]
impl WorkspaceGrant {
    pub fn protect_database(&mut self, root: &Path, database: &Path) -> anyhow::Result<()> {
        let root = Root::open(root)?;
        if let Some(path) = root.relative_name(database)? {
            for suffix in ["", "-wal", "-shm", "-journal", ".runner.lock"] {
                let protected = format!("{path}{suffix}");
                Relative::parse(&protected)?;
                self.protected_paths.push(protected);
            }
        }
        Ok(())
    }
}

/// Host-selected installed programs and portable shell runtime files.
#[derive(Default, Clone)]
pub struct WorkspacePrograms {
    pub ripgrep: Option<PathBuf>,
    pub git: Option<PathBuf>,
    pub command_files: Vec<PathBuf>,
}

impl WorkspacePrograms {
    pub fn discover() -> Self {
        use std::env;
        Self {
            ripgrep: env::var_os("OPTIMAL_RG").map(PathBuf::from).or_else(|| {
                env::split_paths(&env::var_os("PATH")?)
                    .filter(|directory| directory.is_absolute())
                    .map(|directory| directory.join("rg.exe"))
                    .find(|candidate| candidate.is_file())
            }),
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

#[derive(Clone)]
pub struct Workspace(Arc<WorkspaceInner>);

struct WorkspaceInner {
    root: Arc<Root>,
    grant: WorkspaceGrant,
    protected: Vec<Relative>,
    programs: WorkspacePrograms,
    definitions: Vec<ToolDefinition>,
}

impl Workspace {
    pub fn open(
        root: &Path,
        grant: WorkspaceGrant,
        programs: WorkspacePrograms,
    ) -> anyhow::Result<Self> {
        let root = Root::open(root)?;
        let protected = grant
            .protected_paths
            .iter()
            .map(|value| Relative::parse(value))
            .collect::<Result<_>>()?;
        let programs = WorkspacePrograms {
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
            protected,
            programs,
            definitions: definitions(),
        })))
    }

    /// Use one handle for each agent run, including its terminal cleanup.
    pub fn start_run(&self) -> WorkspaceRun {
        WorkspaceRun {
            workspace: self.0.clone(),
            mutation: Arc::new(Mutex::new(Mutation::default())),
            worker: Arc::new(tokio::sync::Semaphore::new(PARALLEL_READS as usize)),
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

impl WorkspaceInner {
    fn allows(&self, path: &Relative) -> bool {
        !self
            .protected
            .iter()
            .any(|prefix| paths::is_prefix(prefix, path))
            && !path.parts().any(|part| {
                let name = part.to_ascii_lowercase();
                matches!(
                    name.as_str(),
                    ".git"
                        | ".agents"
                        | ".codex"
                        | ".aws"
                        | ".ssh"
                        | ".gnupg"
                        | ".npmrc"
                        | ".pypirc"
                        | ".netrc"
                        | "_netrc"
                        | ".git-credentials"
                        | ".env"
                        | "id_ed25519"
                        | "id_rsa"
                ) || name.starts_with(".env.")
                    || name.starts_with(".optimal-stage-")
            })
    }

    fn scoped(&self, value: &str) -> Result<Relative> {
        let path = Relative::parse(value)?;
        if self.allows(&path) {
            Ok(path)
        } else {
            Err(Error::Denied)
        }
    }
}

pub struct WorkspaceRun {
    workspace: Arc<WorkspaceInner>,
    mutation: Arc<Mutex<Mutation>>,
    worker: Arc<tokio::sync::Semaphore>,
}

const PARALLEL_READS: u32 = 4;

impl ToolPolicy for WorkspaceRun {
    fn authorize<'a>(&'a self, call: &'a ValidatedCall) -> BoxFuture<'a, Decision> {
        Box::pin(async move {
            if matches!(
                Operation::parse(&self.workspace, call),
                Ok(_) | Err(Error::Invalid)
            ) {
                Decision::Allow
            } else {
                Decision::Deny
            }
        })
    }

    fn requires_approval(&self, call: &ValidatedCall) -> bool {
        !self.workspace.grant.full_control
            && Operation::parse(&self.workspace, call).is_ok_and(|operation| operation.mutates())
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
            "protected": workspace.grant.protected_paths,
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

impl ToolRegistry for WorkspaceRun {
    fn definitions(&self) -> &[ToolDefinition] {
        &self.workspace.definitions
    }

    fn supports_parallel(&self, call: &ValidatedCall) -> bool {
        matches!(
            call.name(),
            "read_file" | "list_files" | "search" | "git_status" | "git_diff"
        )
    }

    fn execute<'a>(
        &'a self,
        call: &'a ValidatedCall,
        cancellation: &'a CancellationToken,
    ) -> BoxFuture<'a, ToolOutcome> {
        Box::pin(async move {
            let permits = if self.supports_parallel(call) {
                1
            } else {
                PARALLEL_READS
            };
            let worker = tokio::select! {
                biased;
                () = cancellation.cancelled() => return ToolOutcome::Interrupted,
                worker = self.worker.clone().acquire_many_owned(permits) => {
                    worker.expect("workspace semaphore is never closed")
                }
            };
            let cancel = cancellation.child_token();
            let _cancel_on_drop = cancel.clone().drop_guard();
            let workspace = self.workspace.clone();
            let mutation = self.mutation.clone();
            let call = call.clone();
            let result = tokio::task::spawn_blocking(move || {
                let _worker = worker;
                let operation = Operation::parse(&workspace, &call)?;
                check_cancel(&cancel)?;
                if operation.mutates() {
                    mutation
                        .lock()
                        .expect("workspace mutation state")
                        .acquire(&workspace.root)?;
                }
                let commits = matches!(operation, Operation::Create(..));
                let result = operation.run(&workspace, &mutation, &cancel);
                if matches!(result, Err(Error::Cleanup)) {
                    mutation.lock().expect("workspace mutation state").poison();
                }
                result.map(|result| {
                    if commits {
                        ToolOutcome::Applied { result }
                    } else {
                        ToolOutcome::Success { result }
                    }
                })
            })
            .await;
            match result {
                Ok(Ok(outcome)) => outcome,
                Ok(Err(Error::Denied | Error::ScopeUnavailable)) => ToolOutcome::Denied,
                Ok(Err(Error::Cancelled)) => ToolOutcome::Interrupted,
                Ok(Err(error)) => error.tool_failure(),
                Err(_) => ToolOutcome::Failed {
                    message: "The workspace worker stopped.".into(),
                    code: None,
                },
            }
        })
    }

    fn awaits_cancellation(&self) -> bool {
        true
    }

    fn finish_run(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {
            let _worker = self
                .worker
                .acquire_many(PARALLEL_READS)
                .await
                .expect("workspace semaphore is never closed");
            *self.mutation.lock().expect("workspace mutation state") = Mutation::default();
        })
    }
}

#[derive(Default)]
struct Mutation {
    lease: Option<OwnedHandle>,
    proposal: Option<Arc<files::Proposal>>,
    command_output: output::History,
}

impl Mutation {
    fn acquire(&mut self, root: &Root) -> Result<()> {
        if self.lease.is_some() {
            return Ok(());
        }
        let id = root.identity.bytes();
        let key = format!("Local\\Optimal.Workspace.{id:02x?}");
        let name = paths::wide(OsStr::new(&key));
        let handle = unsafe { CreateEventW(std::ptr::null(), 1, 0, name.as_ptr()) };
        let error = unsafe { GetLastError() };
        if handle.is_null() {
            return Err(Error::ScopeUnavailable);
        }
        // The named object and thus ownership last until the final handle closes.
        let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
        if error == ERROR_ALREADY_EXISTS {
            return Err(Error::Busy);
        }
        self.lease = Some(handle);
        Ok(())
    }

    fn poison(&mut self) {
        if let Some(lease) = self.lease.take() {
            // Continue denying writes if Windows could not confirm that the job is empty.
            std::mem::forget(lease);
        }
    }
}

fn check_cancel(cancellation: &CancellationToken) -> Result<()> {
    if cancellation.is_cancelled() {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct SubprocessDeadline<'a> {
    cancel: &'a CancellationToken,
    until: Instant,
}

impl<'a> SubprocessDeadline<'a> {
    fn new(cancel: &'a CancellationToken, timeout: Duration) -> Self {
        Self {
            cancel,
            until: Instant::now() + timeout,
        }
    }

    fn check(self, timeout: Error) -> Result<()> {
        check_cancel(self.cancel)?;
        if Instant::now() >= self.until {
            return Err(timeout);
        }
        Ok(())
    }
}

enum Operation<'a> {
    Read(Relative, usize, usize, usize),
    List(Relative),
    Search(Relative, &'a str, bool),
    Create(Relative, &'a str),
    Preview(Relative, &'a str, files::Change<'a>),
    Shell(Relative, &'a str, bool, bool),
    Git(Relative, bool),
    CommandOutput(&'a str, output::Stream, usize, usize),
}

impl<'a> Operation<'a> {
    fn parse(workspace: &WorkspaceInner, call: &'a ValidatedCall) -> Result<Self> {
        let string = |name: &str| call.arguments().get(name).and_then(Value::as_str);
        let required = |name: &str| string(name).ok_or(Error::Invalid);
        let path = || workspace.scoped(required("path")?);
        let folder = || workspace.scoped(string("path").unwrap_or("."));
        let number = |name: &str, default: usize| {
            call.arguments().get(name).map_or(Ok(default), |value| {
                value
                    .as_u64()
                    .and_then(|value| usize::try_from(value).ok())
                    .ok_or(Error::Invalid)
            })
        };
        let revision = || {
            let value = required("revision")?;
            if value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                Ok(value)
            } else {
                Err(Error::Invalid)
            }
        };
        match call.name() {
            "read_file" => Ok(Self::Read(
                path()?,
                number("start_line", 1)?,
                number("max_lines", 200)?,
                number("byte_offset", 0)?,
            )),
            "list_files" => Ok(Self::List(folder()?)),
            "search" => {
                let pattern = required("pattern")?;
                if pattern.is_empty() || pattern.len() > 2048 || pattern.contains('\0') {
                    return Err(Error::Invalid);
                }
                let filenames = match string("mode").unwrap_or("content") {
                    "content" => false,
                    "filename" => true,
                    _ => return Err(Error::Invalid),
                };
                Ok(Self::Search(folder()?, pattern, filenames))
            }
            "write_file" if workspace.grant.allow_write => {
                let target = path()?;
                let contents = required("content")?;
                if string("revision").is_some() {
                    Ok(Self::Preview(
                        target,
                        revision()?,
                        files::Change::Replace(contents),
                    ))
                } else {
                    Ok(Self::Create(target, contents))
                }
            }
            "edit_file" if workspace.grant.allow_write => Ok(Self::Preview(
                path()?,
                revision()?,
                files::Change::Edit {
                    old: required("old_text")?,
                    new: required("new_text")?,
                },
            )),
            "execute_command" if workspace.grant.allow_shell => {
                let command = required("command")?;
                if command.is_empty() || command.contains('\0') {
                    return Err(Error::Invalid);
                }
                let use_preview = call
                    .arguments()
                    .get("use_preview")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let unicode_output =
                    call.arguments().get("unicode_output") == Some(&Value::Bool(true));
                Ok(Self::Shell(folder()?, command, use_preview, unicode_output))
            }
            "git_status" => Ok(Self::Git(folder()?, false)),
            "git_diff" => Ok(Self::Git(folder()?, true)),
            "read_command_output" if workspace.grant.allow_shell => Ok(Self::CommandOutput(
                required("output_ref")?,
                output::Stream::parse(required("stream")?)?,
                number("offset", 0)?,
                number("max_bytes", output::MAX_PAGE)?,
            )),
            _ => Err(Error::Denied),
        }
    }

    fn mutates(&self) -> bool {
        matches!(self, Self::Create(..) | Self::Preview(..) | Self::Shell(..))
    }

    fn run(
        self,
        workspace: &WorkspaceInner,
        mutation: &Mutex<Mutation>,
        cancel: &CancellationToken,
    ) -> Result<Value> {
        let root = &workspace.root;
        match self {
            Self::Read(path, start, count, offset) => {
                files::read(root, &path, start, count, offset)
            }
            Self::List(path) => view::list(workspace, &path, cancel),
            Self::Search(path, pattern, names) => {
                view::search(workspace, &path, pattern, names, cancel)
            }
            Self::Create(path, contents) => files::create(root, &path, contents, cancel),
            Self::Preview(path, revision, change) => {
                mutation.lock().expect("workspace mutation state").proposal = None;
                let (result, proposal) = files::preview(root, &path, revision, change, cancel)?;
                mutation.lock().expect("workspace mutation state").proposal =
                    proposal.map(Arc::new);
                Ok(result)
            }
            Self::Shell(path, command, use_preview, unicode_output) => {
                const SHELL_LIMIT: usize = 4096;
                if command.len() > SHELL_LIMIT {
                    return Err(Error::ShellCommandLimit { limit: SHELL_LIMIT });
                }
                let preview = if use_preview {
                    Some(
                        mutation
                            .lock()
                            .expect("workspace mutation state")
                            .proposal
                            .clone()
                            .ok_or(Error::Invalid)?,
                    )
                } else {
                    None
                };
                if preview
                    .as_ref()
                    .is_some_and(|preview| !paths::is_prefix(&path, &preview.path))
                {
                    return Err(Error::Denied);
                }
                let captured = view::shell(
                    workspace,
                    &path,
                    command,
                    preview.as_deref(),
                    unicode_output,
                    cancel,
                )?;
                Ok(mutation
                    .lock()
                    .expect("workspace mutation state")
                    .command_output
                    .result(captured, preview.as_deref()))
            }
            Self::Git(path, diff) => view::git(workspace, &path, diff, cancel),
            Self::CommandOutput(reference, stream, offset, max_bytes) => mutation
                .lock()
                .expect("workspace mutation state")
                .command_output
                .page(reference, stream, offset, max_bytes),
        }
    }
}

fn definitions() -> Vec<ToolDefinition> {
    use FieldType::{Boolean, Integer, String as Text};
    type Fields = &'static [(&'static str, FieldType, bool)];
    let definitions: [(&str, &str, Fields); 9] = [
        (
            "read_file",
            "Read up to 400 lines of a UTF-8 workspace file with a revision for edits. byte_offset is a zero-based UTF-8 byte index on start_line after any BOM. Continue with next_line and, when present, next_byte_offset as byte_offset.",
            &[
                ("path", Text, true),
                ("start_line", Integer, false),
                ("max_lines", Integer, false),
                ("byte_offset", Integer, false),
            ],
        ),
        (
            "list_files",
            "List allowed entries in one workspace directory. The default path is '.'. Check directory copy_status for excluded, over_limit, or unavailable views. A subprocess copy can contain up to 8192 entries.",
            &[("path", Text, false)],
        ),
        (
            "search",
            "Search a workspace path with a regular expression. Set mode to 'filename' to match paths. Narrow the path if results are truncated, or use list_files and read_file for a small manual survey.",
            &[
                ("path", Text, false),
                ("pattern", Text, true),
                ("mode", Text, false),
            ],
        ),
        (
            "write_file",
            "Create a new UTF-8 file atomically and create missing parent directories. With a revision from read_file, return an unapplied replacement patch for the user to review and apply.",
            &[
                ("path", Text, true),
                ("content", Text, true),
                ("revision", Text, false),
            ],
        ),
        (
            "edit_file",
            "Use a revision from read_file to propose a precise edit. Return an unapplied patch for the user to review and apply.",
            &[
                ("path", Text, true),
                ("revision", Text, true),
                ("old_text", Text, true),
                ("new_text", Text, true),
            ],
        ),
        (
            "execute_command",
            "Run an approved cmd.exe command in an isolated workspace copy. Use path to copy and run from a subdirectory. Group a FOR loop in parentheses before appending a separate command with &. Set unicode_output for UTF-16LE cmd built-in output or use_preview to test an unapplied edit within the copy. Continue with read_command_output if command_output_ref is present.",
            &[
                ("command", Text, true),
                ("path", Text, false),
                ("use_preview", Boolean, false),
                ("unicode_output", Boolean, false),
            ],
        ),
        (
            "git_status",
            "Show staged, unstaged and untracked changes. Set path to limit the view to a workspace directory.",
            &[("path", Text, false)],
        ),
        (
            "git_diff",
            "Show staged and unstaged patches and untracked status. Set path to limit the view to a workspace directory.",
            &[("path", Text, false)],
        ),
        (
            "read_command_output",
            "Read stdout or stderr from a command in the current run. Use command_output_ref as output_ref and continue at the stream's next UTF-8 byte offset. A page is at most 2048 bytes.",
            &[
                ("output_ref", Text, true),
                ("stream", Text, true),
                ("offset", Integer, false),
                ("max_bytes", Integer, false),
            ],
        ),
    ];
    definitions
        .into_iter()
        .map(|(name, description, fields)| ToolDefinition {
            name: name.into(),
            description: description.into(),
            fields: fields
                .iter()
                .map(|&(name, kind, required)| (name.into(), Field { kind, required }))
                .collect(),
        })
        .collect()
}
