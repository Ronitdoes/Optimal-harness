#![cfg(windows)]
//! Workspace tools for the qualified Windows filesystem and command runner.

mod checkpoints;
mod files;
mod http;
mod output;
mod paths;
mod processes;
mod runner;
#[cfg(test)]
mod tests;
mod view;
mod wait;

pub use checkpoints::{
    CascadeRestoreEntry, UndoConflict, execute_cascade_undo, preview_undo_conflicts,
};
pub use processes::ProcessRegistry;

use optimal_core::{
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

#[cfg(feature = "desktop")]
pub fn argv_command_line(program: &Path, args: &[std::ffi::OsString]) -> io::Result<Vec<u16>> {
    runner::command_line(program, runner::Arguments::Argv(args)).map_err(io::Error::other)
}

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("Operation is outside the workspace grant.")]
    Denied,
    #[error("The workspace changed while the operation was in progress.")]
    Conflict,
    #[error(
        "The destination already exists. Read the file first to obtain its revision before overwriting."
    )]
    DestinationExists,
    #[error("The file revision is stale. Read the file again and use the returned revision.")]
    RevisionMismatch,
    #[error("The revision must be the 64-character hexadecimal value returned by read_file.")]
    InvalidRevision,
    #[error("The old_text was not found in the file. Copy it exactly, including indentation.")]
    EditTextNotFound,
    #[error("The workspace path must be a directory.")]
    NotADirectory,
    #[error("The workspace path is a directory. Use list_files to inspect directory contents.")]
    IsADirectory,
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
    #[error("{}", preview_isolation_message(.path.as_deref(), detail))]
    PreviewIsolationUnavailable {
        path: Option<String>,
        detail: String,
    },
    #[error("The file is in use. Close handles to it, re-read the file, and retry the edit.")]
    FileInUse,
    #[error(
        "The edit requires recovery. A record is in the workspace root at '{0}'. Preserve the current file and review the record before editing or deleting it."
    )]
    RecoveryRequired(String),
    #[error("{}", scope_unavailable_message(.path.as_deref(), detail))]
    ScopeUnavailable {
        path: Option<String>,
        detail: String,
    },
    #[error("{}", reparse_snapshot_message(.0.as_deref()))]
    ReparseInSnapshot(Option<String>),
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
    #[error("The workspace operation received an invalid argument.")]
    Invalid,
    #[error("The search pattern must be non-empty.")]
    EmptySearchPattern,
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
    #[error("Timed out waiting for readiness: {0}")]
    WaitTimeout(String),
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

fn preview_isolation_message(path: Option<&str>, detail: &str) -> String {
    match path {
        Some(path) => format!(
            "The preview runner could not prepare an isolated workspace copy at '{path}' ({detail}). Review the proposal diff directly, narrow 'path', or remove reparse points."
        ),
        None => format!(
            "The preview runner could not prepare an isolated workspace copy ({detail}). Review the proposal diff directly, or try execute_command with use_preview: true and a narrower 'path'."
        ),
    }
}

fn scope_unavailable_message(path: Option<&str>, detail: &str) -> String {
    match path {
        Some(path) => format!("Workspace operation could not prepare '{path}': {detail}"),
        None => format!("Required workspace isolation is unavailable: {detail}"),
    }
}

fn reparse_snapshot_message(path: Option<&str>) -> String {
    match path {
        Some(path) => format!("The workspace copy contains a reparse point at '{path}'."),
        None => "The workspace copy contains a reparse point.".to_owned(),
    }
}

impl Error {
    fn scope(path: Option<String>, detail: impl Into<String>) -> Self {
        Self::ScopeUnavailable {
            path,
            detail: detail.into(),
        }
    }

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
            Self::Io(_) => (Some(ScopeUnavailable), self.to_string()),
            Self::Invalid
            | Self::InvalidRevision
            | Self::InvalidStartLine
            | Self::InvalidSearchPattern
            | Self::EmptySearchPattern
            | Self::Text => (Some(InvalidArgument), self.to_string()),
            Self::RevisionMismatch => (Some(RevisionMismatch), self.to_string()),
            Self::EditTextNotFound => (Some(EditTextNotFound), self.to_string()),
            Self::AmbiguousEdit => (Some(AmbiguousEdit), self.to_string()),
            Self::Conflict => (Some(Conflict), self.to_string()),
            Self::DestinationExists => (Some(DestinationExists), self.to_string()),
            Self::NotADirectory => (Some(NotADirectory), self.to_string()),
            Self::IsADirectory => (Some(IsADirectory), self.to_string()),
            Self::DirectoryNotEmpty => (Some(DirectoryNotEmpty), self.to_string()),
            Self::StartLineOutOfRange(_) => (Some(StartLineOutOfRange), self.to_string()),
            Self::InvalidByteOffset => (Some(InvalidByteOffset), self.to_string()),
            Self::PreviewMissing => (Some(PreviewMissing), self.to_string()),
            Self::PreviewStale => (Some(PreviewStale), self.to_string()),
            Self::PreviewPathOutsideCopy => (Some(PreviewPathOutsideCopy), self.to_string()),
            Self::PreviewIsolationUnavailable { .. } => {
                (Some(PreviewIsolationUnavailable), self.to_string())
            }
            Self::FileInUse => (Some(FileInUse), self.to_string()),
            Self::RecoveryRequired(_) => (Some(RecoveryRequired), self.to_string()),
            Self::OutputUnavailable => (Some(NotFound), self.to_string()),
            Self::Busy => (Some(Busy), self.to_string()),
            Self::Timeout | Self::WaitTimeout(_) => (Some(CommandTimeout), self.to_string()),
            Self::SetupTimeout(_) => (Some(CommandTimeout), self.to_string()),
            Self::Git => (Some(GitFailed), self.to_string()),
            Self::ProgramUnavailable => (Some(ProgramUnavailable), self.to_string()),
            Self::ScopeUnavailable { .. }
            | Self::ReparseInSnapshot(_)
            | Self::Runner(_)
            | Self::Cleanup => (Some(ScopeUnavailable), self.to_string()),
            Self::TreeLimit { .. }
            | Self::CopyFileLimit { .. }
            | Self::CopyBytesLimit { .. }
            | Self::ReadFileLimit { .. }
            | Self::ReadLineLimit { .. }
            | Self::EditSizeLimit { .. }
            | Self::PatchLimit { .. }
            | Self::OutputLimit { .. }
            | Self::CommandLineLimit { .. }
            | Self::ShellCommandLimit { .. } => (Some(LimitExceeded), self.to_string()),
            Self::Denied | Self::Cancelled | Self::CommandInterrupted(_) => {
                (None, self.to_string())
            }
        };
        ToolOutcome::Failed { message, code }
    }
}

mod grants;
mod initialization;
mod operations;
mod policy;
mod registry;
#[cfg(feature = "persistence")]
pub use grants::canonical_database_path;
pub use grants::{WorkspaceGrant, WorkspacePrograms};
use operations::Operation;
use registry::definitions;
#[derive(Clone)]
pub struct Workspace(Arc<WorkspaceInner>);

struct WorkspaceInner {
    root: Arc<Root>,
    grant: WorkspaceGrant,
    protected: Vec<Relative>,
    programs: WorkspacePrograms,
    definitions: Vec<ToolDefinition>,
    inspection_shell: bool,
    processes: ProcessRegistry,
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
    pub fn has_pending_work(&self) -> bool {
        let state = self.mutation.lock().expect("workspace mutation state");
        state.shell_ran || !state.baselines.is_empty()
    }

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
            let (mut all_baselines, pre_shell_manifest, shell_ran, omitted_baselines) = {
                let state = mutation.lock().expect("workspace mutation state");
                (
                    state.baselines.clone(),
                    state.pre_shell_manifest.clone(),
                    state.shell_ran,
                    state.omitted_baselines.clone(),
                )
            };
            for (path, baseline) in prior_baselines {
                all_baselines.insert(path, baseline);
            }
            let mut discovered_baselines = Vec::new();
            if shell_ran && let Some(pre_manifest) = &pre_shell_manifest {
                let already_tracked: BTreeSet<String> = all_baselines.keys().cloned().collect();
                if let Ok(extra) = checkpoints::collect_manifest_baselines(
                    &workspace,
                    pre_manifest,
                    &already_tracked,
                    &cancel,
                ) {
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
    path_locks: Arc<Mutex<BTreeMap<String, Arc<Mutex<()>>>>>,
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
const EXCLUSIVE_UNITS: u32 = 16;

#[derive(Default)]
struct Mutation {
    // Observations only. Never authorize a write from this cache.
    read_revisions: BTreeMap<String, String>,
    lease: Option<OwnedHandle>,
    proposal: Option<Arc<files::Proposal>>,
    last_deleted: Option<files::DeletedFile>,
    command_output: output::History,
    baselines: BTreeMap<String, Option<Vec<u8>>>,
    omitted_baselines: BTreeSet<String>,
    pre_shell_manifest: Option<BTreeMap<String, checkpoints::PreShellEntry>>,
    shell_ran: bool,
}

impl Mutation {
    fn has_baseline(&self, key: &str) -> bool {
        self.baselines.contains_key(key) || self.omitted_baselines.contains(key)
    }

    fn record_text_baseline(
        &mut self,
        key: String,
        bytes: Vec<u8>,
    ) -> Option<(String, Option<Vec<u8>>)> {
        if self.has_baseline(&key) {
            return None;
        }
        self.baselines.insert(key.clone(), Some(bytes.clone()));
        Some((key, Some(bytes)))
    }

    fn capture_baseline(
        &mut self,
        root: &Root,
        path: &Relative,
    ) -> Option<(String, Option<Vec<u8>>)> {
        let key = path.text().to_owned();
        if self.has_baseline(&key) {
            return None;
        }
        match checkpoints::read_snapshot(root, path).ok() {
            Some(checkpoints::SnapshotData::Captured(bytes)) => {
                self.baselines.insert(key.clone(), Some(bytes.clone()));
                Some((key, Some(bytes)))
            }
            Some(checkpoints::SnapshotData::Missing) => {
                self.baselines.insert(key.clone(), None);
                Some((key, None))
            }
            Some(checkpoints::SnapshotData::Omitted { .. }) | None => {
                self.omitted_baselines.insert(key);
                None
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
            return Err(Error::scope(None, io::Error::last_os_error().to_string()));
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
    timeout: Duration,
}

impl<'a> SubprocessDeadline<'a> {
    fn new(cancel: &'a CancellationToken, timeout: Duration) -> Self {
        Self {
            cancel,
            until: Instant::now() + timeout,
            timeout,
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

#[cfg(test)]
fn test_scratch() -> tempfile::TempDir {
    if let Some(parent) = std::env::var_os("OPTIMAL_TEST_SCRATCH_ROOT") {
        return tempfile::tempdir_in(parent).unwrap();
    }
    let parent = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|dir| dir.parent())
        .expect("workspace crate resides two levels below workspace root")
        .join("target")
        .join("qa-scratch");
    std::fs::create_dir_all(&parent).unwrap();
    tempfile::tempdir_in(parent).unwrap()
}
