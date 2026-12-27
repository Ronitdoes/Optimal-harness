mod command;
mod processes;
pub use processes::ProcessRegistry;
#[path = "../http.rs"]
mod http;
#[path = "../output.rs"]
mod output;
#[path = "../requests.rs"]
mod requests;
#[path = "../wait.rs"]
mod wait;
pub use command::{McpProcess, run_command_supervisor};
#[path = "../changes.rs"]
mod changes;
mod edit;
#[cfg(test)]
mod edit_tests;
mod publish;
pub use edit::{CascadeRestoreEntry, EditRecord, RunEditTracker, UndoConflict, summarize};
mod fs;
mod git;
#[path = "../page.rs"]
mod page;
mod scan;
#[cfg(test)]
mod tests;

use fs::{MAX_FILE, Root, revision};
use optimal_core::{
    model::BoxFuture,
    tools::{
        Decision, ToolDefinition, ToolFailureCode, ToolOutcome, ToolPolicy, ToolRegistry,
        ValidatedCall,
    },
};
use serde_json::{Value, json};
use std::{io, path::Path};
use tokio_util::sync::CancellationToken;

type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error(
        "Use a regular local file or directory. Links, special files and reserved paths are unavailable."
    )]
    Denied,
    #[error("The file has multiple hard links and cannot be accessed through the workspace tools.")]
    HardLink,
    #[error("Choose a local APFS project on macOS or an ext filesystem with mount IDs on Linux.")]
    Unsupported,
    #[error("The file or project is busy. Try again after other writes finish.")]
    Busy,
    #[error("The destination already exists. Read its revision before editing.")]
    Exists,
    #[error(
        "The revision is stale. Read the file again and use the returned revision. Do not batch multiple edits to the same path."
    )]
    Stale,
    #[error("old_text was not found.")]
    EditTextNotFound,
    #[error(
        "old_text occurs {0} times in the file. Include more surrounding context to make it unique."
    )]
    AmbiguousEdit(usize),
    #[error(
        "Changes require an owned, writable file without special mode bits or extended attributes."
    )]
    Metadata,
    #[error("Stop editing. Review the recovery record at '{0}' before continuing.")]
    Recovery(String),
    #[error("Cancelled.")]
    Cancelled,
    #[error("The file or project changed during the operation. Read it again.")]
    Changed,
    #[error("The operation reached its size or traversal limit. Narrow the scope.")]
    Limit,
    #[error("HTTP request failed: {0}")]
    HttpFailed(String),
    #[error("The HTTP request may have taken effect. Check its status before retrying.")]
    HttpOutcomeUnknown,
    #[error("Wait timed out: {0}")]
    WaitTimeout(String),
    #[error("{0}")]
    Scope(String),
    #[error("The search pattern must be a valid regular expression: {0}")]
    InvalidSearchPattern(String),
    #[error(
        "Command output is no longer available. Only the 16 newest truncated captures are retained in this run. Rerun the command or redirect its output to a file if you need the full result."
    )]
    OutputUnavailable,
    #[error("Invalid workspace arguments.")]
    Invalid,
    #[error("{0}")]
    InvalidDetail(&'static str),
    #[error("{0}")]
    InvalidDetailOwned(String),
    #[error("timeout_seconds must be an integer between 1 and {max_seconds}.")]
    InvalidTimeout { max_seconds: u64 },
    #[error("Background session '{0}' was not found.")]
    SessionNotFound(String),
    #[error("Expected UTF-8 text without NUL bytes.")]
    Text,
    #[error("The file is not UTF-8 text ({0}). Convert it to UTF-8 to read it with read_file.")]
    NotUtf8(&'static str),
    #[error("start_line must be positive.")]
    InvalidStartLine,
    #[error("start_line {0} is past the end of the file.")]
    StartLineOutOfRange(usize),
    #[error("Use a UTF-8 byte boundary on start_line.")]
    InvalidByteOffset,
    #[error("Read up to {limit} lines at a time.")]
    ReadLineLimit { limit: usize },
    #[error("This Git repository or change cannot be inspected safely.")]
    Git,
    #[error("The scoped path is not inside a Git repository.")]
    NotAGitRepository,
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl From<rustix::io::Errno> for Error {
    fn from(err: rustix::io::Errno) -> Self {
        Self::Io(err.into())
    }
}

impl Error {
    fn scope(_: Option<String>, detail: String) -> Self {
        Self::Scope(detail)
    }
    fn outcome(self) -> ToolOutcome {
        use ToolFailureCode as Code;
        let code = match &self {
            Self::Denied | Self::HardLink | Self::Metadata => Code::PermissionDenied,
            Self::Cancelled => return ToolOutcome::Interrupted { result: None },
            Self::Recovery(_) => Code::RecoveryRequired,
            Self::Busy => Code::FileInUse,
            Self::Exists => Code::DestinationExists,
            Self::Stale => Code::RevisionMismatch,
            Self::EditTextNotFound => Code::EditTextNotFound,
            Self::AmbiguousEdit(_) => Code::AmbiguousEdit,
            Self::Changed => Code::Conflict,
            Self::WaitTimeout(_) => Code::CommandTimeout,
            Self::HttpFailed(_) => Code::HttpFailed,
            Self::HttpOutcomeUnknown => return ToolOutcome::OutcomeUnknown,
            Self::OutputUnavailable | Self::SessionNotFound(_) => Code::NotFound,
            Self::InvalidTimeout { .. } => Code::InvalidTimeout,
            Self::Scope(_) | Self::Unsupported => Code::ScopeUnavailable,
            Self::Limit | Self::ReadLineLimit { .. } => Code::LimitExceeded,
            Self::InvalidByteOffset => Code::InvalidByteOffset,
            Self::StartLineOutOfRange(_) => Code::StartLineOutOfRange,
            Self::Git | Self::NotAGitRepository => Code::GitFailed,
            Self::Io(err) if err.kind() == io::ErrorKind::NotFound => Code::NotFound,
            Self::Io(_) => Code::PermissionDenied,
            _ => Code::InvalidArgument,
        };
        ToolOutcome::Failed {
            message: self.to_string(),
            code: Some(code),
        }
    }
}

pub struct Workspace {
    root: Root,
    definitions: Vec<ToolDefinition>,
    tracker: Option<RunEditTracker>,
    full_control: bool,
    processes: ProcessRegistry,
    history: std::sync::Mutex<output::History>,
}

impl Workspace {
    pub fn open_for_extensions(path: &Path) -> anyhow::Result<Self> {
        Self::open(path)
    }

    pub fn extension_names(&self, path: &str, mut limit: usize) -> anyhow::Result<Vec<String>> {
        anyhow::ensure!(
            fs::visible(path) && !fs::external(path),
            "Invalid extension directory"
        );
        Ok(fs::names(&self.root.open(path, true, false)?, &mut limit)?)
    }

    pub fn extension_file(&self, path: &str, limit: usize) -> anyhow::Result<Vec<u8>> {
        anyhow::ensure!(
            fs::visible(path) && !fs::external(path),
            "Invalid extension file"
        );
        Ok(self.root.read(path, false, limit)?.0)
    }

    pub fn open(path: &Path) -> anyhow::Result<Self> {
        Self::open_with_edits(path, false)
    }

    pub fn with_processes(mut self, processes: ProcessRegistry) -> Self {
        self.processes = processes;
        self
    }

    pub fn with_full_control(mut self, full_control: bool) -> anyhow::Result<Self> {
        anyhow::ensure!(
            !full_control
                || (self.tracker.is_some()
                    && self.definitions.iter().any(|d| d.name == "execute_command")),
            "Full control requires edits and commands."
        );
        self.full_control = full_control;
        Ok(self)
    }

    pub fn tracker(&self) -> Option<RunEditTracker> {
        self.tracker.clone()
    }

    pub fn open_with_edits(path: &Path, write: bool) -> anyhow::Result<Self> {
        Self::open_with_permissions(path, write, false)
    }

    pub fn open_with_permissions(path: &Path, write: bool, shell: bool) -> anyhow::Result<Self> {
        anyhow::ensure!(
            !shell || write,
            "Host commands require an editable project."
        );
        let root = Root::pin(path)?;
        let definitions = crate::definitions::enabled(write, shell);
        let tracker = write.then(|| {
            let mut tracker = RunEditTracker::default();
            tracker.1 = shell.then(|| root.clone());
            tracker
        });
        Ok(Self {
            root,
            definitions,
            full_control: false,
            processes: Default::default(),
            history: Default::default(),
            tracker,
        })
    }

    #[cfg(feature = "desktop")]
    pub fn attachment_paths(&self) -> anyhow::Result<Vec<String>> {
        let mut paths = Vec::new();
        scan::walk(
            &self.root,
            ".",
            false,
            &CancellationToken::new(),
            &mut |path| {
                paths.push(path.to_owned());
                Ok(paths.len() < 2000)
            },
        )?;
        Ok(paths)
    }

    #[cfg(feature = "desktop")]
    pub fn attachment(&self, path: &str, limit: usize) -> anyhow::Result<Vec<u8>> {
        if !fs::visible(path) {
            return Err(Error::Denied.into());
        }
        Ok(self.root.read(path, false, limit.min(MAX_FILE))?.0)
    }
}

impl ToolPolicy for Workspace {
    fn authorize<'a>(&'a self, call: &'a ValidatedCall) -> BoxFuture<'a, Decision> {
        Box::pin(async move {
            if self.definitions.iter().any(|d| d.name == call.name())
                && (!edit::is_edit(call.name())
                    || call
                        .arguments()
                        .get("path")
                        .and_then(Value::as_str)
                        .is_some_and(fs::visible_target))
                && (!call.targets_dotenv() || call.name() == "read_file")
            {
                Decision::Allow
            } else {
                Decision::Deny
            }
        })
    }

    fn requires_approval(&self, call: &ValidatedCall) -> bool {
        call.targets_dotenv()
            || !self.full_control
                && (matches!(
                    call.name(),
                    "execute_command" | "http_request" | "batch_file_ops" | "delete_directory"
                ) || (call.name() == "bg_process"
                    && matches!(
                        call.arguments().get("action").and_then(Value::as_str),
                        Some("start" | "write" | "stop")
                    ))
                    || (edit::is_edit(call.name()) && !edit::preview(call)))
    }

    fn approval_scope(&self) -> Value {
        let shell = self.definitions.iter().any(|d| d.name == "execute_command");
        json!({"full_control": self.full_control, "path_scope":"local","write":self.tracker.is_some(),"shell":shell,"shell_execution":shell.then_some("host"),"read_only":self.tracker.is_none(), "device":self.root.device, "inode":self.root.inode})
    }
}

impl ToolRegistry for Workspace {
    fn mutation_path_keys(&self, call: &ValidatedCall) -> Vec<String> {
        let path_key = |value: Option<&Value>| {
            value.and_then(Value::as_str).map(|path| {
                let normalized = path.replace('\\', "/");
                normalized
                    .strip_prefix("./")
                    .unwrap_or(&normalized)
                    .to_owned()
            })
        };
        if call.name() == "batch_file_ops" {
            let keys: std::collections::BTreeSet<String> = call
                .arguments()
                .get("operations")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|item| path_key(item.get("path")))
                .collect();
            return keys.into_iter().collect();
        }
        match call.name() {
            "edit_file" | "delete_file" | "delete_directory" => {
                path_key(call.arguments().get("path")).into_iter().collect()
            }
            "write_file" => {
                let propose = call
                    .arguments()
                    .get("propose")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if propose {
                    Vec::new()
                } else {
                    path_key(call.arguments().get("path")).into_iter().collect()
                }
            }
            _ => Vec::new(),
        }
    }

    fn project_instructions(
        &self,
        task: &[optimal_core::model::Message],
    ) -> optimal_core::model::BoxFuture<'static, Vec<optimal_core::tools::ProjectInstruction>> {
        let root = self.root.clone();
        crate::instructions::load(task, move |name| {
            if !fs::visible(name) {
                return None;
            }
            root.read(name, false, crate::instructions::MAX_FILE_BYTES)
                .ok()
                .map(|(bytes, _)| bytes)
        })
    }

    fn definitions(&self) -> &[ToolDefinition] {
        &self.definitions
    }

    fn awaits_cancellation(&self) -> bool {
        true
    }

    fn supports_parallel(&self, call: &ValidatedCall) -> bool {
        matches!(call.name(), "read_file" | "list_files")
    }

    fn execute<'a>(
        &'a self,
        call: &'a ValidatedCall,
        cancel: &'a CancellationToken,
    ) -> BoxFuture<'a, ToolOutcome> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return ToolOutcome::Interrupted { result: None };
            }
            if self.authorize(call).await == Decision::Deny {
                return ToolOutcome::Denied;
            }
            if matches!(
                call.name(),
                "http_request" | "wait_for" | "read_command_output" | "bg_process"
            ) {
                return match self.auxiliary(call, cancel).await {
                    Ok(result) => ToolOutcome::Success { result },
                    Err(err) => err.outcome(),
                };
            }
            let (root, call, token) = (self.root.clone(), call.clone(), cancel.clone());
            if call.name() == "execute_command" {
                let args = call.arguments();
                let command = args.get("command").and_then(Value::as_str);
                let program = args.get("program").and_then(Value::as_str);
                let invalid = if let Some(command) = command {
                    if command.is_empty() || command.contains('\0') {
                        Some(Error::InvalidDetail(
                            "command must be non-empty and contain no NUL characters.",
                        ))
                    } else if program.is_some() {
                        Some(Error::InvalidDetail(
                            "Specify either command or program, not both.",
                        ))
                    } else {
                        None
                    }
                } else if let Some(program) = program {
                    if program.is_empty() || program.contains('\0') {
                        Some(Error::InvalidDetail(
                            "program must be non-empty and contain no NUL characters.",
                        ))
                    } else {
                        None
                    }
                } else {
                    Some(Error::InvalidDetail("command or program is required."))
                };
                if let Some(error) = invalid {
                    return error.outcome();
                }
                let start = std::time::Instant::now();
                let args = call.arguments();
                let path = args
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or(".")
                    .to_owned();
                let timeout = args
                    .get("timeout_seconds")
                    .and_then(Value::as_u64)
                    .unwrap_or(60);
                let outcome =
                    tokio::task::spawn_blocking(move || command::execute(&root, &call, &token))
                        .await
                        .unwrap_or(ToolOutcome::OutcomeUnknown);
                if let ToolOutcome::Success { mut result } = outcome {
                    let capture = output::Command::from_unix(
                        &mut result,
                        &path,
                        start.elapsed().as_millis() as u64,
                        timeout,
                    );
                    let mut page = self
                        .history
                        .lock()
                        .expect("command output history")
                        .result(capture);
                    page["signal"] = result["signal"].take();
                    return ToolOutcome::Success { result: page };
                }
                return outcome;
            }
            if edit::is_edit(call.name())
                || matches!(call.name(), "delete_directory" | "batch_file_ops")
            {
                let Some(tracker) = self.tracker.clone() else {
                    return ToolOutcome::Denied;
                };
                return match tokio::task::spawn_blocking(move || {
                    edit::execute(&root, &tracker, &call, &token)
                })
                .await
                {
                    Ok(Ok(result)) if result["edit"] == "applied" => {
                        ToolOutcome::Applied { result }
                    }
                    Ok(Ok(result)) => ToolOutcome::Success { result },
                    Ok(Err(err)) => err.outcome(),
                    Err(_) => ToolOutcome::OutcomeUnknown,
                };
            }
            let result = tokio::task::spawn_blocking(move || inspect(&root, &call, &token)).await;
            if cancel.is_cancelled() {
                return ToolOutcome::Interrupted { result: None };
            }
            match result {
                Ok(Ok(result)) => ToolOutcome::Success { result },
                Ok(Err(err)) => err.outcome(),
                Err(_) => Error::Changed.outcome(),
            }
        })
    }
}

fn number(call: &ValidatedCall, key: &str, default: usize) -> Result<usize> {
    match call.arguments().get(key) {
        None => Ok(default),
        Some(value) => value
            .as_u64()
            .and_then(|n| n.try_into().ok())
            .ok_or(Error::Invalid),
    }
}

fn inspect(root: &Root, call: &ValidatedCall, cancel: &CancellationToken) -> Result<Value> {
    let args = call.arguments();
    let path = args.get("path").and_then(Value::as_str).unwrap_or(".");
    match call.name() {
        "read_file" => {
            let start = number(call, "start_line", 1)?;
            let count = number(call, "max_lines", page::READ_MAX_LINES)?;
            let offset = number(call, "byte_offset", 0)?;
            let max_line_chars = number(call, "max_line_chars", page::DEFAULT_MAX_LINE_CHARS)?;
            if start == 0 {
                return Err(Error::InvalidStartLine);
            }
            if count == 0 {
                return Err(Error::InvalidDetail("max_lines must be at least 1."));
            }
            if count > page::READ_MAX_LINES {
                return Err(Error::ReadLineLimit {
                    limit: page::READ_MAX_LINES,
                });
            }
            if !(page::MIN_LINE_CHARS..=page::MAX_LINE_CHARS).contains(&max_line_chars) {
                return Err(Error::InvalidDetail(
                    "max_line_chars must be an integer between 64 and 65536.",
                ));
            }
            let file = root.open(path, false, false)?;
            let meta = file.metadata()?;
            use std::os::unix::fs::MetadataExt;
            if meta.len() > MAX_FILE as u64 {
                use sha2::{Digest, Sha256};
                let mut hasher = Sha256::new();
                hasher.update(meta.dev().to_be_bytes());
                hasher.update(meta.ino().to_be_bytes());
                hasher.update(meta.ctime().to_be_bytes());
                hasher.update(meta.ctime_nsec().to_be_bytes());
                let value = page::read_stream(
                    path,
                    &mut &file,
                    meta.len(),
                    page::ReadRequest {
                        start,
                        count,
                        offset,
                        max_line_chars,
                    },
                    &mut hasher,
                )?;
                let after = file.metadata()?;
                if after.nlink() != 1
                    || after.ctime() != meta.ctime()
                    || after.ctime_nsec() != meta.ctime_nsec()
                    || after.len() != meta.len()
                {
                    return Err(Error::Changed);
                }
                Ok(value)
            } else {
                drop(file);
                page::read(
                    path,
                    || {
                        let (bytes, meta) = root.read(path, false, MAX_FILE)?;
                        let revision = revision(&meta, &bytes);
                        Ok((page::text(bytes)?, revision))
                    },
                    start,
                    count,
                    offset,
                    max_line_chars,
                )
            }
        }
        "list_files" => scan::list(
            root,
            path,
            args.get("include_revisions") == Some(&Value::Bool(true)),
            number(call, "offset", 0)?,
            cancel,
        ),
        "search" => scan::search(root, path, call, cancel),
        "git_status" | "git_diff" => {
            if args.get("path").is_some() && args.get("file").is_some() {
                return Err(Error::InvalidDetail(
                    "Specify either path or file, not both.",
                ));
            }
            let diff = call.name() == "git_diff";
            let options = crate::git_changes::GitOptions {
                include_changes: args.get("include_changes") == Some(&Value::Bool(true)),
                stat: diff && args.get("stat") == Some(&Value::Bool(true)),
                scope: if diff {
                    crate::git_changes::GitDiffScope::parse(
                        args.get("scope").and_then(Value::as_str),
                    )
                    .map_err(Error::InvalidDetail)?
                } else {
                    crate::git_changes::GitDiffScope::All
                },
                range: if diff {
                    args.get("range")
                        .and_then(Value::as_str)
                        .map(|raw| {
                            crate::git_changes::validate_range(raw).map_err(Error::InvalidDetail)
                        })
                        .transpose()?
                } else {
                    None
                },
            };
            git::inspect(
                root,
                path,
                args.get("file").and_then(Value::as_str),
                diff,
                &options,
                cancel,
            )
        }
        _ => Err(Error::Denied),
    }
}

impl Workspace {
    async fn auxiliary(&self, call: &ValidatedCall, cancel: &CancellationToken) -> Result<Value> {
        let text = |key: &str| call.arguments().get(key).and_then(Value::as_str);
        match call.name() {
            "wait_for" => {
                wait::execute(&self.processes, requests::wait_params(call)?, cancel).await
            }
            "http_request" => {
                let (mut request, file) = requests::http_params(call)?;
                if let Some(path) = file {
                    if !fs::visible_target(path) {
                        return Err(Error::Denied);
                    }
                    let root = self.root.clone();
                    let path = path.to_owned();
                    request.body = Some(
                        tokio::task::spawn_blocking(move || root.read(&path, false, MAX_FILE))
                            .await
                            .map_err(|_| Error::Busy)??
                            .0,
                    );
                }
                http::execute(request, cancel).await
            }
            "read_command_output" => {
                let max_bytes = number(call, "max_bytes", output::MAX_PAGE).map_err(|_| {
                    Error::InvalidDetail("max_bytes must be an integer between 4 and 16384.")
                })?;
                if !(4..=output::MAX_PAGE).contains(&max_bytes) {
                    return Err(Error::InvalidDetail(
                        "max_bytes must be an integer between 4 and 16384.",
                    ));
                }
                let stream = output::Stream::parse(
                    text("stream")
                        .ok_or(Error::InvalidDetail("stream must be stdout or stderr."))?,
                )?;
                self.history.lock().map_err(|_| Error::Busy)?.page(
                    text("output_ref").ok_or(Error::InvalidDetail("output_ref is required."))?,
                    stream,
                    number(call, "offset", 0)?,
                    max_bytes,
                    text("pattern"),
                )
            }
            "bg_process" => {
                let (registry, root, call, cancel) = (
                    self.processes.clone(),
                    self.root.clone(),
                    call.clone(),
                    cancel.clone(),
                );
                tokio::task::spawn_blocking(move || registry.handle(&root, &call, &cancel))
                    .await
                    .map_err(|_| Error::Busy)?
            }
            _ => Err(Error::Denied),
        }
    }
}
