mod checkpoints;
pub(crate) mod files;
mod http;
mod output;
pub(crate) mod paths;
pub(crate) mod processes;
mod requests;
pub(crate) mod runner;
#[cfg(test)]
mod tests;
pub(crate) mod view;
mod wait;

pub use checkpoints::{
    CascadeRestoreEntry, UndoConflict, execute_cascade_undo, preview_undo_conflicts,
};
pub use processes::ProcessRegistry;

use optimal_core::{
    model::BoxFuture,
    presentation::diff::RunEditFile,
    tools::{
        Decision, ToolDefinition, ToolFailureCode, ToolOutcome, ToolPolicy, ToolRegistry,
        ValidatedCall,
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
    #[error(
        "The workspace path or operation is not allowed: links, alternate data streams, reserved names and restricted paths are rejected."
    )]
    Denied,
    #[error(
        "The workspace path or operation is not allowed: links, alternate data streams, reserved names and restricted paths are rejected."
    )]
    UnsafePath,
    #[error("The path component '{0}' is a reserved Windows device name.")]
    ReservedDeviceName(String),
    #[error("Alternate data streams (':') are not allowed in workspace paths.")]
    AlternateDataStream,
    #[error("Cannot delete the workspace root or a drive root.")]
    RootDeleteRejected,
    #[error("Path '{0}' was not found.")]
    PathNotFound(String),
    #[error("The file has multiple hard links and cannot be accessed through the workspace tools.")]
    HardLink,
    #[error("The workspace changed while the operation was in progress.")]
    Conflict,
    #[error(
        "The destination already exists. Read the file first to obtain its revision before overwriting."
    )]
    DestinationExists,
    #[error(
        "The file revision is stale. Read the file again and use the returned revision. Do not batch multiple edits to the same path."
    )]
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
    #[error("Another run is still using the requested file or workspace. No change was made.")]
    Busy,
    #[error("The command runner could not start on Windows: {0}")]
    Runner(#[source] io::Error),
    #[error(
        "Process cleanup could not be confirmed. End this run and check for surviving child processes. The workspace stays locked until Windows confirms they have exited."
    )]
    Cleanup(Option<runner::Job>),
    #[error("Workspace I/O failed: {0}")]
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
    #[error("{0}")]
    InvalidDetail(&'static str),
    #[error("{0}")]
    InvalidDetailOwned(String),
    #[error("timeout_seconds must be an integer between 1 and {max_seconds}.")]
    InvalidTimeout { max_seconds: u64 },
    #[error("Background session '{0}' was not found.")]
    SessionNotFound(String),
    #[error("The search pattern must be non-empty.")]
    EmptySearchPattern,
    #[error("The search pattern must be a valid regular expression: {0}")]
    InvalidSearchPattern(String),
    #[error("The directory is not empty. Delete its contents before removing it.")]
    DirectoryNotEmpty,
    #[error(
        "Command output is no longer available. Only the 16 newest truncated captures are retained in this run. Rerun the command or redirect its output to a file if you need the full result."
    )]
    OutputUnavailable,
    #[error("The file is not UTF-8 text.")]
    Text,
    #[error("The file is not UTF-8 text ({0}). Convert it to UTF-8 to read it with read_file.")]
    NotUtf8(&'static str),
    #[error(
        "The old_text occurs {0} times in the file. Include more surrounding context to make it unique."
    )]
    AmbiguousEdit(usize),
    #[error("The command exceeded its time limit.")]
    Timeout,
    #[error("HTTP request failed: {0}")]
    HttpFailed(String),
    #[error("The HTTP request may have taken effect. Check its status before retrying.")]
    HttpOutcomeUnknown,
    #[error(
        "The HTTP request body_file was not found. Relative paths resolve from the workspace root; pass a workspace-relative path or an absolute path."
    )]
    BodyFileNotFound,
    #[error("{0}")]
    WaitTimeout(String),
    #[error("The workspace subprocess timed out while {0}.")]
    SetupTimeout(&'static str),
    #[error("The requested workspace program is unavailable.")]
    ProgramUnavailable,
    #[error("Git could not inspect the scoped repository view.")]
    Git,
    #[error("The scoped path is not inside a Git repository.")]
    NotAGitRepository,
    #[error("The workspace operation was cancelled.")]
    Cancelled,
    #[error("The command was interrupted.")]
    CommandInterrupted(Value),
}

fn scope_unavailable_message(path: Option<&str>, detail: &str) -> String {
    match path {
        Some(path) => format!("Workspace operation could not prepare '{path}': {detail}"),
        None => format!("Local path is unavailable: {detail}"),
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
            Self::PathNotFound(_) => (Some(NotFound), self.to_string()),
            Self::HardLink => (Some(PermissionDenied), self.to_string()),
            Self::Io(error) if error.kind() == io::ErrorKind::PermissionDenied => (
                Some(PermissionDenied),
                "The filesystem denied access to the workspace path.".into(),
            ),
            Self::Io(error)
                if error.raw_os_error().is_some_and(|code| {
                    matches!(
                        code as u32,
                        windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION
                            | windows_sys::Win32::Foundation::ERROR_LOCK_VIOLATION
                    )
                }) =>
            {
                (Some(FileInUse), self.to_string())
            }
            Self::Io(_) => (Some(ScopeUnavailable), self.to_string()),
            Self::Invalid
            | Self::InvalidDetail(_)
            | Self::InvalidDetailOwned(_)
            | Self::InvalidRevision
            | Self::InvalidStartLine
            | Self::InvalidSearchPattern(_)
            | Self::EmptySearchPattern
            | Self::Text
            | Self::NotUtf8(_) => (Some(InvalidArgument), self.to_string()),
            Self::RevisionMismatch => (Some(RevisionMismatch), self.to_string()),
            Self::EditTextNotFound => (Some(EditTextNotFound), self.to_string()),
            Self::AmbiguousEdit(_) => (Some(AmbiguousEdit), self.to_string()),
            Self::Conflict => (Some(Conflict), self.to_string()),
            Self::DestinationExists => (Some(DestinationExists), self.to_string()),
            Self::NotADirectory => (Some(NotADirectory), self.to_string()),
            Self::IsADirectory => (Some(IsADirectory), self.to_string()),
            Self::DirectoryNotEmpty => (Some(DirectoryNotEmpty), self.to_string()),
            Self::StartLineOutOfRange(_) => (Some(StartLineOutOfRange), self.to_string()),
            Self::InvalidByteOffset => (Some(InvalidByteOffset), self.to_string()),
            Self::InvalidTimeout { .. } => (Some(InvalidTimeout), self.to_string()),
            Self::SessionNotFound(_) => (Some(NotFound), self.to_string()),
            Self::FileInUse => (Some(FileInUse), self.to_string()),
            Self::RecoveryRequired(_) => (Some(RecoveryRequired), self.to_string()),
            Self::OutputUnavailable | Self::BodyFileNotFound => (Some(NotFound), self.to_string()),
            Self::Busy => (Some(Busy), self.to_string()),
            Self::Timeout | Self::WaitTimeout(_) => (Some(CommandTimeout), self.to_string()),
            Self::HttpFailed(_) => (Some(HttpFailed), self.to_string()),
            Self::HttpOutcomeUnknown => return ToolOutcome::OutcomeUnknown,
            Self::SetupTimeout(_) => (Some(CommandTimeout), self.to_string()),
            Self::Git | Self::NotAGitRepository => (Some(GitFailed), self.to_string()),
            Self::ProgramUnavailable => (Some(ProgramUnavailable), self.to_string()),
            Self::Cleanup(_) => (Some(CleanupUnconfirmed), self.to_string()),
            Self::ScopeUnavailable { .. } | Self::Runner(_) => {
                (Some(ScopeUnavailable), self.to_string())
            }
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
            Self::Denied
            | Self::UnsafePath
            | Self::ReservedDeviceName(_)
            | Self::AlternateDataStream
            | Self::RootDeleteRejected => (Some(PermissionDenied), self.to_string()),
            Self::Cancelled | Self::CommandInterrupted(_) => (None, self.to_string()),
        };
        ToolOutcome::Failed { message, code }
    }
}

mod grants;
mod initialization;
pub(crate) mod operations;
mod policy;
mod registry;
use crate::definitions::definitions;
pub use grants::{WorkspaceGrant, WorkspacePrograms};
use operations::Operation;
#[derive(Clone)]
pub struct Workspace(Arc<WorkspaceInner>);

struct WorkspaceInner {
    root: Arc<Root>,
    grant: WorkspaceGrant,
    programs: WorkspacePrograms,
    definitions: Vec<ToolDefinition>,
    processes: ProcessRegistry,
    agents_watch: view::search_index::AgentsWatch,
    agents_cache: Mutex<Option<(Vec<String>, Vec<optimal_core::tools::ProjectInstruction>)>>,
}

pub trait BaselineRecorder: Send + Sync {
    fn record(&self, path: String, baseline: Option<Vec<u8>>) -> BoxFuture<'_, ()>;

    fn record_batch(&self, entries: Vec<(String, Option<Vec<u8>>)>) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            for (path, baseline) in entries {
                self.record(path, baseline).await;
            }
        })
    }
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
    pub fn launch_mcp(
        &self,
        command: &[String],
        environment: &BTreeMap<String, String>,
        driver_directory: Option<&Path>,
        cancel: &CancellationToken,
    ) -> anyhow::Result<(McpProcess, std::fs::File, std::fs::File)> {
        let ws = &self.workspace;
        anyhow::ensure!(
            ws.grant.allow_shell && ws.grant.allow_write,
            "Shell access required"
        );
        crate::contention::wait(
            cancel,
            Error::Cancelled,
            |err| matches!(err, Error::Busy),
            || {
                self.mutation
                    .lock()
                    .expect("workspace mutation state")
                    .acquire(&ws.root)
            },
        )?;
        check_cancel(cancel)?;
        if !self
            .mutation
            .lock()
            .expect("workspace mutation state")
            .shell_ran
        {
            let manifest = checkpoints::capture_workspace_manifest(ws, cancel).ok();
            let mut state = self.mutation.lock().expect("workspace mutation state");
            state.shell_ran = true;
            state.pre_shell_manifest = manifest;
        }
        check_cancel(cancel)?;
        let (job, output, input) = runner::launch_mcp(
            driver_directory.unwrap_or_else(|| ws.root.path()),
            command,
            environment,
            ws.programs.credential_filter,
        )?;
        Ok((
            McpProcess {
                job: Some(job),
                tracker: self.clone(),
            },
            output,
            input,
        ))
    }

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
                all_baselines.retain(|current, _| !paths::same_name(current, &path));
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
                        if all_baselines
                            .keys()
                            .any(|known| paths::same_name(known, &path))
                        {
                            continue;
                        }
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
                all_baselines.retain(|known, _| !paths::same_name(known, omitted));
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
        !path.parts().any(|part| {
            checkpoints::is_internal_component(part) || optimal_core::tools::protected_dotenv(part)
        })
    }

    fn scoped(&self, value: &str) -> Result<Relative> {
        let path = self.root.resolve(value)?;
        if !path.parts().any(checkpoints::is_internal_component) {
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

pub struct McpProcess {
    job: Option<runner::Job>,
    tracker: RunEditTracker,
}

impl McpProcess {
    pub fn stop(&mut self) -> bool {
        let Some(job) = self.job.take() else {
            return true;
        };
        match job.finish() {
            Ok(()) => true,
            Err(Error::Cleanup(Some(job))) => {
                Mutation::poison(&self.tracker.mutation, job);
                false
            }
            Err(_) => false,
        }
    }
}

impl Drop for McpProcess {
    fn drop(&mut self) {
        self.stop();
    }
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
const EXCLUSIVE_UNITS: u32 = 16;

#[derive(Default)]
struct Mutation {
    read_revisions: BTreeMap<String, String>,
    lease: Option<OwnedHandle>,
    file_lease: Option<OwnedHandle>,
    poisoned: bool,
    pending_jobs: Vec<runner::Job>,
    finish_requested: bool,
    #[cfg(test)]
    query_only_cleanup: bool,
    targets: BTreeMap<String, OwnedHandle>,
    last_deleted: Option<files::DeletedFile>,
    command_output: output::History,
    baselines: BTreeMap<String, Option<Vec<u8>>>,
    omitted_baselines: BTreeSet<String>,
    pre_shell_manifest: Option<BTreeMap<String, checkpoints::PreShellEntry>>,
    shell_ran: bool,
}

impl Mutation {
    fn has_baseline(&self, key: &str) -> bool {
        self.baselines
            .keys()
            .chain(self.omitted_baselines.iter())
            .any(|path| paths::same_name(path, key))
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
        self.reserve_workspace(root, true)
    }

    fn reserve_workspace(&mut self, root: &Root, exclusive: bool) -> Result<()> {
        if self.poisoned {
            return Err(Error::Cleanup(None));
        }
        if self.lease.is_some() || (!exclusive && self.file_lease.is_some()) {
            return Ok(());
        }
        let id = root.identity.bytes();
        let key = format!("Local\\Optimal.Workspace.{id:02x?}");
        let (gate, held) = Self::event(&key)?;
        if held {
            return Err(Error::Busy);
        }
        if exclusive {
            self.file_lease = None;
        }
        let (files, occupied) = match Self::event(&format!("{key}.Files")) {
            Ok(event) => event,
            Err(error) => {
                if !self.targets.is_empty() {
                    self.lease = Some(gate);
                    self.poisoned = true;
                }
                return Err(error);
            }
        };
        if !exclusive {
            self.file_lease = Some(files);
        } else if occupied {
            if !self.targets.is_empty() {
                self.file_lease = Some(files);
            }
            return Err(Error::Busy);
        } else {
            self.lease = Some(gate);
        }
        Ok(())
    }

    fn event(key: &str) -> Result<(OwnedHandle, bool)> {
        let name = paths::wide(OsStr::new(key));
        let handle = unsafe { CreateEventW(std::ptr::null(), 1, 0, name.as_ptr()) };
        let error = unsafe { GetLastError() };
        if handle.is_null() {
            return Err(Error::scope(None, io::Error::last_os_error().to_string()));
        }
        let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
        Ok((handle, error == ERROR_ALREADY_EXISTS))
    }

    fn reserve_files<'a>(
        &mut self,
        root: &Root,
        paths: impl IntoIterator<Item = &'a Relative>,
    ) -> Result<()> {
        use sha2::{Digest, Sha256};
        let mut pending = BTreeMap::new();
        for path in paths {
            let key = path.key(root);
            if self.targets.contains_key(&key) || pending.contains_key(&key) {
                continue;
            }
            let (handle, held) = Self::event(&format!(
                "Local\\Optimal.Target.{}",
                optimal_core::hex_lower(Sha256::digest(key.as_bytes()).as_slice())
            ))?;
            if held {
                return Err(Error::Busy);
            }
            pending.insert(key, handle);
        }
        self.reserve_workspace(root, false)?;
        self.targets.extend(pending);
        Ok(())
    }

    fn poison(mutation: &Arc<Mutex<Self>>, job: runner::Job) {
        let mut state = mutation.lock().expect("workspace mutation state");
        state.poisoned = true;
        state.pending_jobs.push(job);
        if state.pending_jobs.len() > 1 {
            return;
        }
        drop(state);
        let owner = Arc::clone(mutation);
        if std::thread::Builder::new()
            .name("workspace-cleanup".into())
            .spawn(move || Self::await_exit(&owner))
            .is_err()
        {
            Self::await_exit(mutation);
        }
    }

    fn await_exit(mutation: &Mutex<Self>) {
        let mut delay = Duration::from_millis(50);
        loop {
            std::thread::sleep(delay);
            let mut state = mutation.lock().expect("workspace mutation state");
            for job in &state.pending_jobs {
                let _ = job.terminate();
            }
            if state.check_cleanup() {
                break;
            }
            delay = (delay * 2).min(Duration::from_secs(1));
        }
    }

    fn check_cleanup(&mut self) -> bool {
        self.pending_jobs
            .retain(|job| !matches!(job.is_empty(), Ok(true)));
        if !self.pending_jobs.is_empty() {
            return false;
        }
        if self.finish_requested {
            self.targets.clear();
            self.file_lease = None;
            self.lease = None;
            self.poisoned = false;
            self.finish_requested = false;
        }
        true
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
pub(crate) fn test_scratch() -> tempfile::TempDir {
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
