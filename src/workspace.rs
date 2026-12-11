//! Workspace tools for the qualified Windows filesystem and command runner.

mod checkpoints;
mod files;
mod output;
mod paths;
mod runner;
#[cfg(test)]
mod tests;
mod view;

pub use checkpoints::{
    CascadeRestoreEntry, UndoConflict, execute_cascade_undo, preview_undo_conflicts,
};

use crate::{
    model::BoxFuture,
    presentation::diff::RunEditFile,
    tools::{
        Decision, Field, FieldType, ToolDefinition, ToolFailureCode, ToolOutcome, ToolPolicy,
        ToolRegistry, ValidatedCall,
    },
};
use paths::{Relative, Root};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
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

#[cfg(feature = "desktop")]
pub(crate) fn argv_command_line(
    program: &Path,
    args: &[std::ffi::OsString],
) -> io::Result<Vec<u16>> {
    runner::command_line(program, runner::Arguments::Argv(args)).map_err(io::Error::other)
}

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("Operation is outside the workspace grant.")]
    Denied,
    #[error("The workspace changed since it was observed, or the destination already exists.")]
    Conflict,
    #[error("The file revision is stale. Read the file again and use the returned revision.")]
    RevisionMismatch,
    #[error("The revision must be the 64-character hexadecimal value returned by read_file.")]
    InvalidRevision,
    #[error("The old_text was not found in the file. Copy it exactly, including indentation.")]
    EditTextNotFound,
    #[error("The workspace path must be a directory.")]
    NotADirectory,
    #[error("start_line must be a positive, one-based line number.")]
    InvalidStartLine,
    #[error("start_line {0} is past the end of the file.")]
    StartLineOutOfRange(usize),
    #[error(
        "byte_offset must be a UTF-8 character boundary on start_line, within that line's byte length and excluding its line ending and any BOM."
    )]
    InvalidByteOffset,
    #[error(
        "There is no pending proposal in this run. Use propose_edit or write_file with propose enabled first."
    )]
    PreviewMissing,
    #[error(
        "The source changed after the proposal was created. Read the file and create a fresh proposal before testing it."
    )]
    PreviewStale,
    #[error(
        "The preview copy does not include the proposal or the selected directory. Set path to a directory that can be copied and contains the proposed file."
    )]
    PreviewPathOutsideCopy,
    #[error(
        "The preview runner could not verify isolation from the original workspace. Use a smaller checkout with ordinary NTFS permissions and no reparse points."
    )]
    PreviewIsolationUnavailable,
    #[error("The file is in use. Close handles to it, re-read the file, and retry the edit.")]
    FileInUse,
    #[error(
        "The edit requires recovery. A record is in the workspace root at '{0}'. Preserve the current file and review the record before editing or deleting it."
    )]
    RecoveryRequired(String),
    #[error("Required workspace isolation is unavailable.")]
    ScopeUnavailable,
    #[error("The workspace copy contains a reparse point.")]
    ReparseInSnapshot,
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
    #[error(r"The search pattern must be a valid regular expression. To match Markdown filenames, use \.md$ in filename mode.")]
    InvalidSearchPattern,
    #[error("The directory is not empty. Delete its contents before removing it.")]
    DirectoryNotEmpty,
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
    #[error("The command was interrupted.")]
    CommandInterrupted(Value),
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
            Self::Invalid
            | Self::InvalidRevision
            | Self::InvalidStartLine
            | Self::InvalidSearchPattern => (Some(InvalidArgument), self.to_string()),
            Self::RevisionMismatch => (Some(RevisionMismatch), self.to_string()),
            Self::EditTextNotFound => (Some(EditTextNotFound), self.to_string()),
            Self::NotADirectory => (Some(NotADirectory), self.to_string()),
            Self::StartLineOutOfRange(_) => (Some(StartLineOutOfRange), self.to_string()),
            Self::InvalidByteOffset => (Some(InvalidByteOffset), self.to_string()),
            Self::PreviewMissing => (Some(PreviewMissing), self.to_string()),
            Self::PreviewStale => (Some(PreviewStale), self.to_string()),
            Self::PreviewPathOutsideCopy => (Some(PreviewPathOutsideCopy), self.to_string()),
            Self::PreviewIsolationUnavailable => {
                (Some(PreviewIsolationUnavailable), self.to_string())
            }
            Self::FileInUse => (Some(FileInUse), self.to_string()),
            Self::RecoveryRequired(_) => (Some(RecoveryRequired), self.to_string()),
            Self::OutputUnavailable => (Some(NotFound), self.to_string()),
            Self::SetupTimeout(AUDIT_STAGE) => (
                Some(PermissionAuditTimedOut),
                format!(
                    "{self} The permission audit checks the entire workspace root, including paths outside the copy. Retry with a smaller checkout."
                ),
            ),
            Self::AuditLimit { .. } => (Some(PermissionAuditTooLarge), self.to_string()),
            Self::TreeLimit { .. }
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
    inspection_shell: bool,
}

impl Workspace {
    pub fn open(
        root: &Path,
        grant: WorkspaceGrant,
        programs: WorkspacePrograms,
    ) -> anyhow::Result<Self> {
        let mut tools = definitions();
        tools.retain(|tool| tool.name != "inspect_command");
        Self::open_with_tools(root, grant, programs, tools, false)
    }

    #[cfg(feature = "service")]
    pub(crate) fn open_granted(
        root: &Path,
        mut grant: WorkspaceGrant,
        programs: WorkspacePrograms,
        planning: bool,
    ) -> anyhow::Result<Self> {
        let inspection_shell = planning && grant.allow_shell;
        if planning {
            grant.allow_write = false;
            grant.allow_shell = false;
            grant.full_control = false;
        }
        let mut tools = definitions();
        tools.retain(|tool| match tool.name.as_str() {
            "read_file" | "list_files" | "search" | "git_status" | "git_diff" => true,
            "write_file" | "propose_edit" | "edit_file" | "delete_file" | "delete_directory" => {
                grant.allow_write
            }
            "execute_command" | "apply_patch" => grant.allow_shell,
            "inspect_command" => inspection_shell,
            "read_command_output" => grant.allow_shell || inspection_shell,
            _ => false,
        });
        Self::open_with_tools(root, grant, programs, tools, inspection_shell)
    }

    fn open_with_tools(
        root: &Path,
        grant: WorkspaceGrant,
        programs: WorkspacePrograms,
        definitions: Vec<ToolDefinition>,
        inspection_shell: bool,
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
            definitions,
            inspection_shell,
        })))
    }

    /// Use one handle for each agent run, including its terminal cleanup.
    pub fn start_run(&self) -> WorkspaceRun {
        WorkspaceRun {
            workspace: self.0.clone(),
            mutation: Arc::new(Mutex::new(Mutation::default())),
            worker: Arc::new(tokio::sync::Semaphore::new(EXCLUSIVE_UNITS as usize)),
            recorder: None,
        }
    }
}

pub trait BaselineRecorder: Send + Sync {
    fn record(&self, path: String, baseline: Option<Vec<u8>>) -> BoxFuture<'_, ()>;
}

pub struct FinalizedRunEdits {
    pub files: Vec<RunEditFile>,
    pub total_added: usize,
    pub total_removed: usize,
    pub combined_diff: String,
    pub discovered_baselines: Vec<(String, Option<Vec<u8>>)>,
}

pub struct UndoFileEntry {
    pub path: String,
    pub baseline: Option<Vec<u8>>,
    pub post_sha256: Option<String>,
}

#[derive(Clone)]
pub struct RunEditTracker {
    workspace: Arc<WorkspaceInner>,
    mutation: Arc<Mutex<Mutation>>,
    worker: Arc<tokio::sync::Semaphore>,
}

impl RunEditTracker {
    pub async fn finalize(
        &self,
        prior_baselines: Vec<(String, Option<Vec<u8>>)>,
        cancel: &CancellationToken,
    ) -> anyhow::Result<Option<FinalizedRunEdits>> {
        let _worker = self
            .worker
            .acquire_many(EXCLUSIVE_UNITS)
            .await
            .expect("workspace semaphore is never closed");
        let workspace = self.workspace.clone();
        let mutation = self.mutation.clone();
        let cancel = cancel.clone();
        tokio::task::spawn_blocking(move || {
            let (
                mut all_baselines,
                pre_shell_dirty,
                pre_shell_manifest,
                shell_ran,
                omitted_baselines,
            ) = {
                let state = mutation.lock().expect("workspace mutation state");
                (
                    state.baselines.clone(),
                    state.pre_shell_dirty.clone(),
                    state.pre_shell_manifest.clone(),
                    state.shell_ran,
                    state.omitted_baselines.clone(),
                )
            };
            for (path, baseline) in prior_baselines {
                all_baselines.insert(path, baseline);
            }
            let mut discovered_baselines = Vec::new();
            if shell_ran {
                let mut already_tracked = pre_shell_dirty.unwrap_or_default();
                already_tracked.extend(all_baselines.keys().cloned());
                if view::has_git_repo(&workspace)
                    && let Ok(extra) =
                        view::git_post_shell_snapshot(&workspace, &already_tracked, &cancel)
                {
                    for (path, baseline) in extra {
                        already_tracked.insert(path.clone());
                        if let std::collections::btree_map::Entry::Vacant(slot) =
                            all_baselines.entry(path)
                        {
                            discovered_baselines.push((slot.key().clone(), baseline.clone()));
                            slot.insert(baseline);
                        }
                    }
                }
                if let Some(pre_manifest) = &pre_shell_manifest
                    && let Ok(extra) = checkpoints::collect_manifest_baselines(
                        &workspace,
                        pre_manifest,
                        &already_tracked,
                        &cancel,
                    )
                {
                    for (path, baseline) in extra {
                        if let std::collections::btree_map::Entry::Vacant(slot) =
                            all_baselines.entry(path)
                        {
                            discovered_baselines.push((slot.key().clone(), baseline.clone()));
                            slot.insert(baseline);
                        }
                    }
                }
            }
            for omitted in &omitted_baselines {
                all_baselines.remove(omitted);
            }
            let Some(consolidated) = checkpoints::consolidate_turn(&workspace, all_baselines)?
            else {
                return Ok(None);
            };
            Ok(Some(FinalizedRunEdits {
                files: consolidated.files,
                total_added: consolidated.total_added,
                total_removed: consolidated.total_removed,
                combined_diff: consolidated.combined_diff,
                discovered_baselines,
            }))
        })
        .await?
    }
}

pub async fn undo_run_edits(
    root_path: PathBuf,
    grant: WorkspaceGrant,
    entries: Vec<UndoFileEntry>,
) -> anyhow::Result<()> {
    let cascade = entries
        .into_iter()
        .map(|entry| CascadeRestoreEntry {
            path: entry.path,
            expected_current_sha256: entry.post_sha256,
            target_baseline: entry.baseline,
            snapshot_omitted: false,
        })
        .collect();
    execute_cascade_undo(root_path, grant, cascade).await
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
            && !path.parts().any(checkpoints::is_sensitive_component)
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
    recorder: Option<Arc<dyn BaselineRecorder>>,
}

impl WorkspaceRun {
    pub fn with_baseline_recorder(mut self, recorder: Arc<dyn BaselineRecorder>) -> Self {
        self.recorder = Some(recorder);
        self
    }

    pub fn tracker(&self) -> RunEditTracker {
        RunEditTracker {
            workspace: self.workspace.clone(),
            mutation: self.mutation.clone(),
            worker: self.worker.clone(),
        }
    }
}

const SHARED_UNITS: u32 = 1;
// Exclusive operations and finalization wait for every permit in the run.
const EXCLUSIVE_UNITS: u32 = 4;

impl ToolPolicy for WorkspaceRun {
    fn authorize<'a>(&'a self, call: &'a ValidatedCall) -> BoxFuture<'a, Decision> {
        Box::pin(async move {
            if matches!(
                Operation::parse(&self.workspace, call),
                Ok(_)
                    | Err(Error::Invalid
                        | Error::InvalidRevision
                        | Error::InvalidStartLine
                        | Error::InvalidByteOffset)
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
            "shell_execution": if workspace.inspection_shell { Some("isolated_read_only") }
                else { workspace.grant.allow_shell.then_some("host") },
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
                SHARED_UNITS
            } else {
                EXCLUSIVE_UNITS
            };
            let worker = tokio::select! {
                biased;
                () = cancellation.cancelled() => return ToolOutcome::Interrupted { result: None },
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
                    let mut pre_shell_paths = None;
                    let mut pre_shell_manifest = None;
                    let needs_pre_shell = matches!(operation, Operation::Shell(_, _, false, _))
                        && !mutation
                            .lock()
                            .expect("workspace mutation state")
                            .shell_ran;
                    if needs_pre_shell {
                        if view::has_git_repo(&workspace) {
                            pre_shell_paths = view::git_dirty_paths(&workspace, &cancel).ok();
                        } else {
                            pre_shell_manifest =
                                checkpoints::capture_workspace_manifest(&workspace, &cancel).ok();
                        }
                    }
                    let mut state = mutation.lock().expect("workspace mutation state");
                    state.acquire(&workspace.root)?;
                    match &operation {
                        Operation::Create(path, _)
                        | Operation::Restore(path)
                        | Operation::Edit(path, ..)
                        | Operation::Delete(path, _, false) => {
                            state.capture_baseline(&workspace.root, path);
                        }
                        Operation::Shell(_, _, false, _) => {
                            state.shell_ran = true;
                            if let Some(dirty) = pre_shell_paths {
                                for path in &dirty {
                                    if let Ok(rel) = workspace.scoped(path) {
                                        state.capture_baseline(&workspace.root, &rel);
                                    }
                                }
                                state.pre_shell_dirty = Some(dirty);
                            }
                            if pre_shell_manifest.is_some() {
                                state.pre_shell_manifest = pre_shell_manifest;
                            }
                        }
                        _ => {}
                    }
                }
                let commits = matches!(
                    operation,
                    Operation::Create(..)
                        | Operation::Restore(..)
                        | Operation::Delete(_, _, false)
                        | Operation::DeleteDirectory(..)
                );
                let direct_edit = matches!(operation, Operation::Edit(..));
                let result = operation.run(&workspace, &mutation, &cancel);
                if matches!(result, Err(Error::Cleanup)) {
                    mutation.lock().expect("workspace mutation state").poison();
                }
                result.map(|result| {
                    if commits || direct_edit && result["edit"] == "applied" {
                        ToolOutcome::Applied { result }
                    } else {
                        ToolOutcome::Success { result }
                    }
                })
            })
            .await;
            let pending = std::mem::take(
                &mut self
                    .mutation
                    .lock()
                    .expect("workspace mutation state")
                    .pending_baselines,
            );
            if let Some(recorder) = &self.recorder {
                for (path, baseline) in pending {
                    recorder.record(path, baseline).await;
                }
            }
            match result {
                Ok(Ok(outcome)) => outcome,
                Ok(Err(Error::Denied | Error::ScopeUnavailable | Error::ReparseInSnapshot)) => ToolOutcome::Denied,
                Ok(Err(Error::Cancelled)) => ToolOutcome::Interrupted { result: None },
                Ok(Err(Error::CommandInterrupted(result))) => ToolOutcome::Interrupted {
                    result: Some(result),
                },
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
                .acquire_many(EXCLUSIVE_UNITS)
                .await
                .expect("workspace semaphore is never closed");
            let mut state = self.mutation.lock().expect("workspace mutation state");
            state.lease = None;
            state.proposal = None;
            state.last_deleted = None;
            state.command_output = output::History::default();
        })
    }
}

#[derive(Default)]
struct Mutation {
    lease: Option<OwnedHandle>,
    proposal: Option<Arc<files::Proposal>>,
    last_deleted: Option<files::DeletedFile>,
    command_output: output::History,
    baselines: BTreeMap<String, Option<Vec<u8>>>,
    omitted_baselines: BTreeSet<String>,
    pending_baselines: Vec<(String, Option<Vec<u8>>)>,
    pre_shell_dirty: Option<BTreeSet<String>>,
    pre_shell_manifest: Option<BTreeMap<String, checkpoints::PreShellEntry>>,
    shell_ran: bool,
}

impl Mutation {
    fn capture_baseline(&mut self, root: &Root, path: &Relative) {
        let key = path.text().to_owned();
        if self.baselines.contains_key(&key) || self.omitted_baselines.contains(&key) {
            return;
        }
        match checkpoints::read_snapshot(root, path).ok() {
            Some(checkpoints::SnapshotData::Captured(bytes)) => {
                self.baselines.insert(key.clone(), Some(bytes.clone()));
                self.pending_baselines.push((key, Some(bytes)));
            }
            Some(checkpoints::SnapshotData::Missing) => {
                self.baselines.insert(key.clone(), None);
                self.pending_baselines.push((key, None));
            }
            Some(checkpoints::SnapshotData::Omitted { .. }) | None => {
                self.omitted_baselines.insert(key);
            }
        }
    }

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
    Restore(Relative),
    Preview(Relative, &'a str, files::Change<'a>),
    Edit(Relative, &'a str, files::Change<'a>),
    Delete(Relative, &'a str, bool),
    DeleteDirectory(Relative),
    Shell(Relative, &'a str, bool, view::ShellOptions),
    InspectCommand(Relative, &'a str, view::ShellOptions),
    Git(Relative, bool, Option<Relative>),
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
                Err(Error::InvalidRevision)
            }
        };
        let flag = |name| call.arguments().get(name) == Some(&Value::Bool(true));
        match call.name() {
            "read_file" => Ok(Self::Read(
                path()?,
                number("start_line", 1).map_err(|_| Error::InvalidStartLine)?,
                number("max_lines", 200)?,
                number("byte_offset", 0).map_err(|_| Error::InvalidByteOffset)?,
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
                if flag("restore_deleted") {
                    if string("content").is_some()
                        || string("revision").is_some()
                        || call.arguments().contains_key("propose")
                    {
                        return Err(Error::Invalid);
                    }
                    return Ok(Self::Restore(target));
                }
                let contents = required("content")?;
                if string("revision").is_some() {
                    let revision = revision()?;
                    let change = files::Change::Replace(contents);
                    if flag("propose") {
                        Ok(Self::Preview(target, revision, change))
                    } else {
                        Ok(Self::Edit(target, revision, change))
                    }
                } else if call.arguments().contains_key("propose") {
                    Err(Error::Invalid)
                } else {
                    Ok(Self::Create(target, contents))
                }
            }
            "propose_edit" | "edit_file" if workspace.grant.allow_write => {
                let path = path()?;
                let revision = revision()?;
                let change = files::Change::Edit {
                    old: required("old_text")?,
                    new: required("new_text")?,
                };
                if call.name() == "propose_edit" {
                    Ok(Self::Preview(path, revision, change))
                } else {
                    Ok(Self::Edit(path, revision, change))
                }
            }
            "delete_file" if workspace.grant.allow_write => {
                Ok(Self::Delete(path()?, revision()?, flag("preview")))
            }
            "delete_directory" if workspace.grant.allow_write => {
                let target = path()?;
                if target.text() == "."
                    || workspace
                        .protected
                        .iter()
                        .any(|path| paths::is_prefix(&target, path))
                {
                    return Err(Error::Denied);
                }
                Ok(Self::DeleteDirectory(target))
            }
            "execute_command" | "apply_patch" if workspace.grant.allow_shell => {
                let command = required("command")?;
                if command.is_empty() || command.contains('\0') {
                    return Err(Error::Invalid);
                }
                let use_preview = call.name() == "apply_patch" || flag("use_preview");
                let options = view::ShellOptions {
                    unicode_output: flag("unicode_output"),
                };
                Ok(Self::Shell(folder()?, command, use_preview, options))
            }
            "git_status" => Ok(Self::Git(folder()?, false, None)),
            "git_diff" => {
                let file = string("file").map(|file| workspace.scoped(file)).transpose()?;
                if file.is_some() && string("path").is_some() {
                    return Err(Error::Invalid);
                }
                Ok(Self::Git(folder()?, true, file))
            }
            "inspect_command" if workspace.inspection_shell => {
                let command = required("command")?;
                if command.is_empty() || command.contains('\0') {
                    return Err(Error::Invalid);
                }
                Ok(Self::InspectCommand(path()?, command, view::ShellOptions {
                    unicode_output: flag("unicode_output"),
                }))
            }
            "read_command_output" if workspace.grant.allow_shell || workspace.inspection_shell => Ok(Self::CommandOutput(
                required("output_ref")?,
                output::Stream::parse(required("stream")?)?,
                number("offset", 0)?,
                number("max_bytes", output::MAX_PAGE)?,
            )),
            _ => Err(Error::Denied),
        }
    }

    fn mutates(&self) -> bool {
        matches!(
            self,
            Self::Create(..)
                | Self::Restore(..)
                | Self::Preview(..)
                | Self::Edit(..)
                | Self::Delete(..)
                | Self::DeleteDirectory(..)
                | Self::Shell(..)
        )
    }

    fn run(
        self,
        workspace: &WorkspaceInner,
        mutation: &Mutex<Mutation>,
        cancel: &CancellationToken,
    ) -> Result<Value> {
        const SHELL_LIMIT: usize = 4096;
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
            Self::Restore(path) => mutation
                .lock()
                .expect("workspace mutation state")
                .last_deleted
                .as_ref()
                .ok_or(Error::Invalid)?
                .restore(root, &path, cancel),
            Self::Delete(path, revision, preview) => {
                let (result, deleted) = files::delete(root, &path, revision, preview, cancel)?;
                if let Some(deleted) = deleted {
                    mutation
                        .lock()
                        .expect("workspace mutation state")
                        .last_deleted = Some(deleted);
                }
                Ok(result)
            }
            Self::DeleteDirectory(path) => {
                let pending = root
                    .delete_empty_directory(&path, cancel)
                    .map_err(|error| match error {
                        Error::NotADirectory => Error::Denied,
                        error => error,
                    })?;
                Ok(serde_json::json!({
                    "path": path.text(),
                    "deleted": true,
                    "pending_handles": pending,
                }))
            }
            Self::Preview(path, revision, change) => {
                mutation.lock().expect("workspace mutation state").proposal = None;
                let (result, proposal) = files::preview(root, &path, revision, change, cancel)?;
                mutation.lock().expect("workspace mutation state").proposal =
                    proposal.map(Arc::new);
                Ok(result)
            }
            Self::Edit(path, revision, change) => {
                let result = files::apply(root, &path, revision, change, cancel)?;
                if result["edit"] == "applied" {
                    let mut state = mutation.lock().expect("workspace mutation state");
                    if state.proposal.as_ref().is_some_and(|proposal| {
                        paths::is_prefix(&path, &proposal.path)
                            && paths::is_prefix(&proposal.path, &path)
                    }) {
                        state.proposal = None;
                    }
                }
                Ok(result)
            }
            Self::Shell(path, command, use_preview, options) => {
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
                            .ok_or(Error::PreviewMissing)?,
                    )
                } else {
                    None
                };
                if preview
                    .as_ref()
                    .is_some_and(|preview| !paths::is_prefix(&path, &preview.path))
                {
                    return Err(Error::PreviewPathOutsideCopy);
                }
                let captured = view::shell(
                    workspace,
                    &path,
                    command,
                    preview.as_deref(),
                    options,
                    cancel,
                )?;
                record_command(mutation, captured, preview.as_deref())
            }
            Self::InspectCommand(path, command, options) => {
                if command.len() > SHELL_LIMIT {
                    return Err(Error::ShellCommandLimit { limit: SHELL_LIMIT });
                }
                let captured = view::inspect_command(workspace, &path, command, options, cancel)?;
                record_command(mutation, captured, None)
            }
            Self::Git(path, diff, file) => view::git(workspace, &path, diff, file.as_ref(), cancel),
            Self::CommandOutput(reference, stream, offset, max_bytes) => mutation
                .lock()
                .expect("workspace mutation state")
                .command_output
                .page(reference, stream, offset, max_bytes),
        }
    }
}

fn record_command(
    mutation: &Mutex<Mutation>,
    captured: output::Command,
    preview: Option<&files::Proposal>,
) -> Result<Value> {
    let interrupted = captured.stop.is_some();
    let result = mutation.lock().expect("workspace mutation state").command_output.result(captured, preview);
    if interrupted { Err(Error::CommandInterrupted(result)) } else { Ok(result) }
}

fn definitions() -> Vec<ToolDefinition> {
    use FieldType::{Boolean, Integer, String as Text};
    type Fields = &'static [(&'static str, FieldType, bool)];
    const EDIT_FIELDS: Fields = &[
        ("path", Text, true),
        ("revision", Text, true),
        ("old_text", Text, true),
        ("new_text", Text, true),
    ];
    let definitions: [(&str, &str, Fields); 14] = [
        (
            "read_file",
            "Read up to 400 lines of a UTF-8 workspace file with a revision for edits. Serialized line entries have an 8192-byte budget per page, including JSON escaping and line metadata. start_line is one-based. byte_offset is a zero-based UTF-8 character boundary on that line after any BOM. Continue with next_line and set byte_offset to next_byte_offset when present, or omit byte_offset for a new line.",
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
            r"Search with a regular expression in content or filename mode. Filename mode matches workspace-relative file paths. Use \.md$ for Markdown files. Search skips target, node_modules, .next, .venv, __pycache__, and nested Git checkouts under the selected root. Specify a nested checkout directly to search it. A root inside an excluded build directory reports path_excluded.",
            &[
                ("path", Text, false),
                ("pattern", Text, true),
                ("mode", Text, false),
            ],
        ),
        (
            "write_file",
            "Create a new UTF-8 file or rewrite an existing file directly with a revision from read_file. With a revision, set propose to true to return an unapplied replacement patch. To restore the last deletion in this run, supply the same path and restore_deleted: true instead of content or revision.",
            &[
                ("path", Text, true),
                ("content", Text, false),
                ("revision", Text, false),
                ("restore_deleted", Boolean, false),
                ("propose", Boolean, false),
            ],
        ),
        (
            "propose_edit",
            "Use a revision from read_file to propose a precise edit. Use apply_patch to test the proposal in an isolated copy, then edit_file to apply it to the existing file.",
            EDIT_FIELDS,
        ),
        (
            "edit_file",
            "Apply a precise edit directly to an existing UTF-8 file using a revision from read_file. If the file is in use or needs recovery, stop instead of deleting and recreating it.",
            EDIT_FIELDS,
        ),
        (
            "delete_file",
            "Delete one UTF-8 file with the revision from read_file. Set preview to true to inspect size and SHA-256 before deletion. The result includes the deleted text and may report pending_handles when a compatible reader is still open.",
            &[
                ("path", Text, true),
                ("revision", Text, true),
                ("preview", Boolean, false),
            ],
        ),
        (
            "delete_directory",
            "Delete one empty workspace directory. Requires write permission and follows the write approval rules. Non-empty directories are rejected.",
            &[("path", Text, true)],
        ),
        (
            "apply_patch",
            "Run a command with the latest edit proposal overlaid in an isolated workspace copy. Set path to the smallest directory containing the proposed file and the test inputs. Setup requires a source permission audit and is subject to workspace copy limits.",
            &[
                ("command", Text, true),
                ("path", Text, false),
                ("unicode_output", Boolean, false),
            ],
        ),
        (
            "execute_command",
            "Run an approved cmd.exe command on Windows using installed tools and a filtered host environment. The child inherits variables except provider credentials and names matching common credential patterns. Other variables may contain sensitive data. Start in the workspace or use path to specify a subdirectory. Commands can access files outside the workspace and writes persist. Group a FOR loop in parentheses before appending a separate command with &. Set unicode_output for UTF-16LE cmd built-in output or use_preview to test an unapplied edit in an isolated copy. Continue with read_command_output if command_output_ref is present.",
            &[
                ("command", Text, true),
                ("path", Text, false),
                ("use_preview", Boolean, false),
                ("unicode_output", Boolean, false),
            ],
        ),
        (
            "inspect_command",
            "Run cmd.exe offline in a read-only, audited copy. Supply the smallest relevant workspace directory in path. Only configured command runtimes are available. Commands that write files or need network access cannot complete here. Use read_command_output to page long output.",
            &[("command", Text, true), ("path", Text, true), ("unicode_output", Boolean, false)],
        ),
        (
            "git_status",
            "Show staged, unstaged and untracked file changes. Set path to limit the view to a workspace directory. Use list_files to find empty directories.",
            &[("path", Text, false)],
        ),
        (
            "git_diff",
            "Show staged and unstaged patches and untracked status. Use path for a workspace directory or file for one exact workspace-relative file. If a directory result reaches the capture limit, request the relevant file directly.",
            &[("path", Text, false), ("file", Text, false)],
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
