use super::*;
use crate::processes::LogStream;
use crate::runner::{ShellInvocation, ShellKind};

pub(super) struct ShellInput<'a> {
    pub(super) kind: ShellKind,
    pub(super) command: Option<&'a str>,
    pub(super) program: Option<&'a str>,
    pub(super) args: Vec<String>,
    pub(super) unicode_output: bool,
}

impl<'a> ShellInput<'a> {
    pub(super) fn diagnostic(&self) -> bool {
        match (self.kind, self.command) {
            (ShellKind::Cmd, Some(command)) => crate::diagnostics::cmd(command),
            (ShellKind::PowerShell, Some(script)) => crate::diagnostics::powershell(script),
            _ => false,
        }
    }

    fn as_invocation(&'a self) -> ShellInvocation<'a> {
        match self.kind {
            ShellKind::Cmd => ShellInvocation::Cmd {
                command: self.command.unwrap_or_default(),
                unicode: self.unicode_output,
            },
            ShellKind::PowerShell | ShellKind::Pwsh => ShellInvocation::PowerShell {
                pwsh: matches!(self.kind, ShellKind::Pwsh),
                script: self.command.unwrap_or_default(),
            },
            ShellKind::Argv => ShellInvocation::Argv {
                program: self.program.unwrap_or_default(),
                args: &self.args,
            },
        }
    }
}

pub(super) enum BatchOp<'a> {
    Create(Relative, &'a str),
    Edit(Relative, &'a str, files::Change<'a>),
    Delete(Relative, &'a str),
}

impl BatchOp<'_> {
    pub(super) fn path(&self) -> &Relative {
        match self {
            Self::Create(p, _) | Self::Edit(p, _, _) | Self::Delete(p, _) => p,
        }
    }
}

pub(super) enum BgOp<'a> {
    Start {
        path: Relative,
        shell: ShellInput<'a>,
        pty: bool,
    },
    List,
    Logs {
        session_id: &'a str,
        stream: LogStream,
        offset: Option<usize>,
        max_bytes: usize,
        pattern: Option<&'a str>,
    },
    Write {
        session_id: &'a str,
        input: &'a str,
        append_newline: bool,
    },
    Stop {
        session_id: &'a str,
    },
    PortOwner {
        port: u16,
    },
}

pub(super) enum StepOutcome {
    Done(Value, bool),
    Http(http::HttpRequest),
    Wait(wait::WaitParams),
}

pub(super) enum Operation<'a> {
    Read(Relative, usize, usize, usize, usize),
    List(Relative, bool, usize),
    Search(Relative, &'a str, bool, view::SearchOptions),
    Create(Relative, &'a str),
    Restore(Relative),
    Preview(Relative, &'a str, files::Change<'a>),
    Edit(Relative, &'a str, files::Change<'a>),
    Delete(Relative, &'a str, bool),
    DeleteDirectory(Relative),
    Batch(Vec<BatchOp<'a>>),
    Shell(Relative, ShellInput<'a>, view::ShellOptions),
    Git(
        Relative,
        bool,
        Option<Relative>,
        crate::git_changes::GitOptions,
    ),
    CommandOutput(&'a str, output::Stream, usize, usize, Option<&'a str>),
    BgProcess(BgOp<'a>),
    WaitFor(wait::WaitParams),
    HttpRequest(http::HttpRequest, Option<Relative>),
}

fn parse_revision(raw: &str) -> Result<&str> {
    if raw.len() == 64 && raw.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(raw)
    } else {
        Err(Error::InvalidRevision)
    }
}

fn parse_shell_input<'a>(
    args: &'a serde_json::Map<String, Value>,
    allow_unicode: bool,
) -> Result<ShellInput<'a>> {
    let string = |name: &str| args.get(name).and_then(Value::as_str);
    let flag = |name: &str| args.get(name) == Some(&Value::Bool(true));
    let inferred = if string("shell").is_none()
        && string("command").is_none()
        && string("program").is_some()
    {
        "argv"
    } else {
        "cmd"
    };
    let kind = match string("shell").unwrap_or(inferred) {
        "cmd" => ShellKind::Cmd,
        "powershell" => ShellKind::PowerShell,
        "pwsh" => ShellKind::Pwsh,
        "argv" => ShellKind::Argv,
        _ => {
            return Err(Error::InvalidDetail(
                "shell must be cmd, powershell, pwsh, or argv.",
            ));
        }
    };
    let unicode_output = allow_unicode && flag("unicode_output");
    match kind {
        ShellKind::Cmd | ShellKind::PowerShell | ShellKind::Pwsh => {
            let command = string("command").ok_or(Error::InvalidDetail(
                "command is required for cmd, powershell and pwsh shells.",
            ))?;
            if command.is_empty() || command.contains('\0') {
                return Err(Error::InvalidDetail(
                    "command must be non-empty and contain no NUL characters.",
                ));
            }
            if string("program").is_some() || args.get("args").is_some() {
                return Err(Error::InvalidDetail(
                    "program and args are only valid with shell=argv.",
                ));
            }
            Ok(ShellInput {
                kind,
                command: Some(command),
                program: None,
                args: Vec::new(),
                unicode_output,
            })
        }
        ShellKind::Argv => {
            if string("command").is_some() {
                return Err(Error::InvalidDetail(
                    "command is not valid with shell=argv; use program and args.",
                ));
            }
            let program = string("program")
                .ok_or(Error::InvalidDetail("program is required for shell=argv."))?;
            if program.is_empty() || program.contains('\0') {
                return Err(Error::InvalidDetail(
                    "program must be non-empty and contain no NUL characters.",
                ));
            }
            let argv = match args.get("args") {
                None => Vec::new(),
                Some(val) => {
                    let items = val.as_array().ok_or(Error::InvalidDetail(
                        "args must be an array of strings without NUL characters.",
                    ))?;
                    let mut out = Vec::with_capacity(items.len());
                    for item in items {
                        let s = item.as_str().ok_or(Error::InvalidDetail(
                            "args must be an array of strings without NUL characters.",
                        ))?;
                        if s.contains('\0') {
                            return Err(Error::InvalidDetail(
                                "args must be an array of strings without NUL characters.",
                            ));
                        }
                        out.push(s.to_owned());
                    }
                    out
                }
            };
            Ok(ShellInput {
                kind,
                command: None,
                program: Some(program),
                args: argv,
                unicode_output: false,
            })
        }
    }
}

type BaselineOutput = Option<(String, Vec<u8>)>;

impl<'a> Operation<'a> {
    pub(super) fn parse(workspace: &WorkspaceInner, call: &'a ValidatedCall) -> Result<Self> {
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
        let revision = || parse_revision(required("revision")?);
        let flag = |name| call.arguments().get(name) == Some(&Value::Bool(true));
        let bool_default = |name: &str, default: bool| {
            call.arguments()
                .get(name)
                .map_or(Ok(default), |value| value.as_bool().ok_or(Error::Invalid))
        };
        let optional_timeout = |max_seconds: u64| -> Result<Option<Duration>> {
            let Some(value) = call.arguments().get("timeout_seconds") else {
                return Ok(None);
            };
            let secs = value
                .as_u64()
                .ok_or(Error::InvalidTimeout { max_seconds })?;
            if !(1..=max_seconds).contains(&secs) {
                return Err(Error::InvalidTimeout { max_seconds });
            }
            Ok(Some(Duration::from_secs(secs)))
        };

        match call.name() {
            "read_file" => {
                let max_line_chars = number("max_line_chars", files::DEFAULT_MAX_LINE_CHARS)
                    .map_err(|_| {
                        Error::InvalidDetail(
                            "max_line_chars must be an integer between 64 and 65536.",
                        )
                    })?;
                if !(files::MIN_LINE_CHARS..=files::MAX_LINE_CHARS).contains(&max_line_chars) {
                    return Err(Error::InvalidDetail(
                        "max_line_chars must be an integer between 64 and 65536.",
                    ));
                }
                Ok(Self::Read(
                    path()?,
                    number("start_line", 1).map_err(|_| Error::InvalidStartLine)?,
                    number("max_lines", files::READ_MAX_LINES)?,
                    number("byte_offset", 0).map_err(|_| Error::InvalidByteOffset)?,
                    max_line_chars,
                ))
            }
            "list_files" => Ok(Self::List(
                folder()?,
                flag("include_revisions"),
                number("offset", 0)
                    .map_err(|_| Error::InvalidDetail("offset must be a non-negative integer."))?,
            )),
            "search" => {
                let pattern = required("pattern")?;
                if pattern.is_empty() {
                    return Err(Error::EmptySearchPattern);
                }
                if pattern.len() > 2048 || pattern.contains('\0') {
                    return Err(Error::InvalidDetail(
                        "pattern must be at most 2048 bytes and contain no NUL characters.",
                    ));
                }
                let filenames = match string("mode").unwrap_or("content") {
                    "content" => false,
                    "filename" => true,
                    _ => {
                        return Err(Error::InvalidDetail("mode must be content or filename."));
                    }
                };
                let max_matches =
                    number("max_matches", view::DEFAULT_MAX_MATCHES).map_err(|_| {
                        Error::InvalidDetail("max_matches must be an integer between 1 and 1000.")
                    })?;
                if !(1..=view::MAX_SEARCH_MATCHES).contains(&max_matches) {
                    return Err(Error::InvalidDetail(
                        "max_matches must be an integer between 1 and 1000.",
                    ));
                }
                let options = view::SearchOptions {
                    max_matches,
                    include_excluded: flag("include_excluded"),
                    include_lockfiles: flag("include_lockfiles"),
                    case_sensitive: bool_default("case_sensitive", true)?,
                    include_hits: flag("include_hits"),
                };
                Ok(Self::Search(folder()?, pattern, filenames, options))
            }
            "write_file" if workspace.grant.allow_write => {
                let target = path()?;
                if flag("restore_deleted") {
                    if string("content").is_some()
                        || string("revision").is_some()
                        || flag("propose")
                    {
                        return Err(Error::InvalidDetail(
                            "restore_deleted cannot be combined with content, revision, or propose.",
                        ));
                    }
                    return Ok(Self::Restore(target));
                }
                let contents = string("content").ok_or(Error::InvalidDetail(
                    "write_file requires content unless restore_deleted is true.",
                ))?;
                if string("revision").is_some() {
                    let revision = revision()?;
                    let change = files::Change::Replace(contents);
                    if flag("propose") {
                        Ok(Self::Preview(target, revision, change))
                    } else {
                        Ok(Self::Edit(target, revision, change))
                    }
                } else if flag("propose") {
                    Err(Error::InvalidDetail(
                        "propose requires a revision from read_file.",
                    ))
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
                if target.text() == "." || (target.external() && target.text().len() == 3) {
                    return Err(Error::RootDeleteRejected);
                }
                Ok(Self::DeleteDirectory(target))
            }
            "batch_file_ops" if workspace.grant.allow_write => {
                let items = call
                    .arguments()
                    .get("operations")
                    .and_then(Value::as_array)
                    .ok_or(Error::InvalidDetail(
                        "operations must contain between 1 and 64 items.",
                    ))?;
                if items.is_empty() || items.len() > 64 {
                    return Err(Error::InvalidDetail(
                        "operations must contain between 1 and 64 items.",
                    ));
                }
                let mut ops = Vec::with_capacity(items.len());
                let mut seen_paths = BTreeSet::new();
                let mut errors = Vec::new();
                for (position, item) in items.iter().enumerate() {
                    let position = position + 1;
                    let Some(obj) = item.as_object() else {
                        errors.push(format!("batch_file_ops item {position} must be an object."));
                        continue;
                    };
                    let Some(action) = obj.get("action").and_then(Value::as_str) else {
                        errors.push(format!(
                            "batch_file_ops item {position} requires action write, edit, or delete."
                        ));
                        continue;
                    };
                    let Some(item_path) = obj.get("path").and_then(Value::as_str) else {
                        errors.push(format!(
                            "batch_file_ops item {position} ({action}) requires path."
                        ));
                        continue;
                    };
                    let op_path = match workspace.scoped(item_path) {
                        Ok(op_path) => op_path,
                        Err(err) => {
                            errors.push(format!(
                                "batch_file_ops item {position} ({action}) invalid path '{item_path}': {err}"
                            ));
                            continue;
                        }
                    };
                    if !seen_paths.insert(op_path.key(&workspace.root)) {
                        errors.push(format!(
                            "batch_file_ops item {position} duplicates path '{item_path}'; edit each path once and re-read between edits."
                        ));
                        continue;
                    }
                    let op_rev = obj.get("revision").and_then(Value::as_str);
                    match action {
                        "write" => {
                            let Some(content) = obj.get("content").and_then(Value::as_str) else {
                                errors.push(format!(
                                    "batch_file_ops item {position} (write) requires content."
                                ));
                                continue;
                            };
                            if let Some(rev) = op_rev {
                                match parse_revision(rev) {
                                    Ok(rev) => ops.push(BatchOp::Edit(
                                        op_path,
                                        rev,
                                        files::Change::Replace(content),
                                    )),
                                    Err(err) => errors.push(format!(
                                        "batch_file_ops item {position} (write): {err}"
                                    )),
                                }
                            } else {
                                ops.push(BatchOp::Create(op_path, content));
                            }
                        }
                        "edit" => {
                            let Some(rev) = op_rev else {
                                errors.push(format!(
                                    "batch_file_ops item {position} (edit) requires revision."
                                ));
                                continue;
                            };
                            let rev = match parse_revision(rev) {
                                Ok(rev) => rev,
                                Err(err) => {
                                    errors.push(format!(
                                        "batch_file_ops item {position} (edit): {err}"
                                    ));
                                    continue;
                                }
                            };
                            let Some(old) = obj.get("old_text").and_then(Value::as_str) else {
                                errors.push(format!(
                                    "batch_file_ops item {position} (edit) requires old_text."
                                ));
                                continue;
                            };
                            let Some(new) = obj.get("new_text").and_then(Value::as_str) else {
                                errors.push(format!(
                                    "batch_file_ops item {position} (edit) requires new_text."
                                ));
                                continue;
                            };
                            ops.push(BatchOp::Edit(
                                op_path,
                                rev,
                                files::Change::Edit { old, new },
                            ));
                        }
                        "delete" => {
                            let Some(rev) = op_rev else {
                                errors.push(format!(
                                    "batch_file_ops item {position} (delete) requires revision."
                                ));
                                continue;
                            };
                            match parse_revision(rev) {
                                Ok(rev) => ops.push(BatchOp::Delete(op_path, rev)),
                                Err(err) => errors.push(format!(
                                    "batch_file_ops item {position} (delete): {err}"
                                )),
                            }
                        }
                        _ => {
                            errors.push(format!(
                                "batch_file_ops item {position} action must be write, edit, or delete."
                            ));
                        }
                    }
                }
                if !errors.is_empty() {
                    return Err(Error::InvalidDetailOwned(errors.join(" ")));
                }
                Ok(Self::Batch(ops))
            }
            "execute_command" if workspace.grant.allow_shell => {
                let shell = parse_shell_input(call.arguments(), true)?;
                let options = view::ShellOptions {
                    timeout: optional_timeout(600)?,
                    raw_stderr: flag("raw_stderr"),
                };
                Ok(Self::Shell(folder()?, shell, options))
            }
            "git_status" | "git_diff" => {
                let file = string("file")
                    .map(|file| workspace.scoped(file))
                    .transpose()?;
                if file.is_some() && string("path").is_some() {
                    return Err(Error::InvalidDetail(
                        "Specify either path or file, not both.",
                    ));
                }
                let diff = call.name() == "git_diff";
                let options = crate::git_changes::GitOptions {
                    include_changes: flag("include_changes"),
                    stat: diff && flag("stat"),
                    scope: if diff {
                        crate::git_changes::GitDiffScope::parse(string("scope"))
                            .map_err(Error::InvalidDetail)?
                    } else {
                        crate::git_changes::GitDiffScope::All
                    },
                    range: if diff {
                        string("range")
                            .map(|raw| {
                                crate::git_changes::validate_range(raw)
                                    .map_err(Error::InvalidDetail)
                            })
                            .transpose()?
                    } else {
                        None
                    },
                };
                Ok(Self::Git(folder()?, diff, file, options))
            }
            "read_command_output" if workspace.grant.allow_shell => {
                let max_bytes = number("max_bytes", output::MAX_PAGE).map_err(|_| {
                    Error::InvalidDetail("max_bytes must be an integer between 4 and 16384.")
                })?;
                if !(4..=output::MAX_PAGE).contains(&max_bytes) {
                    return Err(Error::InvalidDetail(
                        "max_bytes must be an integer between 4 and 16384.",
                    ));
                }
                Ok(Self::CommandOutput(
                    required("output_ref")?,
                    output::Stream::parse(
                        string("stream")
                            .ok_or(Error::InvalidDetail("stream must be stdout or stderr."))?,
                    )?,
                    number("offset", 0)?,
                    max_bytes,
                    string("pattern"),
                ))
            }
            "bg_process" if workspace.grant.allow_shell => {
                let action = string("action").ok_or(Error::InvalidDetail(
                    "bg_process requires action start, list, logs, write, stop, or port_owner.",
                ))?;
                let op = match action {
                    "start" => BgOp::Start {
                        path: folder()?,
                        shell: parse_shell_input(call.arguments(), true)?,
                        pty: flag("pty"),
                    },
                    "list" => BgOp::List,
                    "logs" => {
                        let session_id = string("session_id").ok_or(Error::InvalidDetail(
                            "bg_process action=logs requires session_id.",
                        ))?;
                        let offset = call
                            .arguments()
                            .get("offset")
                            .map(|v| {
                                v.as_u64().and_then(|n| usize::try_from(n).ok()).ok_or(
                                    Error::InvalidDetail("offset must be a non-negative integer."),
                                )
                            })
                            .transpose()?;
                        BgOp::Logs {
                            session_id,
                            stream: LogStream::parse(string("stream").unwrap_or("stdout"))?,
                            offset,
                            max_bytes: number("max_bytes", processes::DEFAULT_LOG_BYTES)?,
                            pattern: string("pattern"),
                        }
                    }
                    "write" => {
                        let session_id = string("session_id").ok_or(Error::InvalidDetail(
                            "bg_process action=write requires session_id.",
                        ))?;
                        let input = string("input").ok_or(Error::InvalidDetail(
                            "bg_process action=write requires input.",
                        ))?;
                        BgOp::Write {
                            session_id,
                            input,
                            append_newline: bool_default("append_newline", true)?,
                        }
                    }
                    "stop" => {
                        let session_id = string("session_id").ok_or(Error::InvalidDetail(
                            "bg_process action=stop requires session_id.",
                        ))?;
                        BgOp::Stop { session_id }
                    }
                    "port_owner" => {
                        let port = call
                            .arguments()
                            .get("port")
                            .and_then(Value::as_u64)
                            .and_then(|p| u16::try_from(p).ok())
                            .filter(|&p| p > 0)
                            .ok_or(Error::InvalidDetail(
                                "bg_process action=port_owner requires port between 1 and 65535.",
                            ))?;
                        BgOp::PortOwner { port }
                    }
                    _ => {
                        return Err(Error::InvalidDetail(
                            "bg_process action must be start, list, logs, write, stop, or port_owner.",
                        ));
                    }
                };
                Ok(Self::BgProcess(op))
            }
            "wait_for" if workspace.grant.allow_shell => {
                Ok(Self::WaitFor(requests::wait_params(call)?))
            }
            "http_request" if workspace.grant.allow_shell => {
                let (request, path) = requests::http_params(call)?;
                Ok(Self::HttpRequest(
                    request,
                    path.map(|path| workspace.scoped(path)).transpose()?,
                ))
            }
            _ => Err(Error::Denied),
        }
    }

    pub(super) fn mutates(&self) -> bool {
        self.needs_mutation_lease()
            || matches!(
                self,
                Self::Preview(..) | Self::Delete(_, _, true) | Self::HttpRequest(..)
            )
    }

    pub(super) fn needs_mutation_lease(&self) -> bool {
        match self {
            Self::Create(..)
            | Self::Restore(..)
            | Self::Edit(..)
            | Self::Delete(_, _, false)
            | Self::DeleteDirectory(..)
            | Self::Batch(..)
            | Self::Shell(..) => true,
            Self::BgProcess(op) => matches!(
                op,
                BgOp::Start { .. } | BgOp::Write { .. } | BgOp::Stop { .. }
            ),
            _ => false,
        }
    }

    pub(super) fn is_host_shell(&self) -> bool {
        matches!(self, Self::Shell(..)) || matches!(self, Self::BgProcess(BgOp::Start { .. }))
    }

    pub(super) fn run_with_baseline(
        self,
        workspace: &WorkspaceInner,
        mutation: &Mutex<Mutation>,
        capture_edit_baseline: bool,
        on_output: Option<optimal_core::tools::ToolOutputSink<'_>>,
        cancel: &CancellationToken,
    ) -> Result<(StepOutcome, BaselineOutput)> {
        const SHELL_LIMIT: usize = 4096;
        let root = &workspace.root;
        match self {
            Self::Read(path, start, count, offset, max_line_chars) => {
                let mut page = files::read(root, &path, start, count, offset, max_line_chars)
                    .map_err(|err| match err {
                        Error::Io(io) if io.kind() == std::io::ErrorKind::NotFound => {
                            Error::PathNotFound(path.text().to_owned())
                        }
                        other => other,
                    })?;
                if let Some(revision) = page["revision"].as_str() {
                    let previous = mutation
                        .lock()
                        .expect("workspace mutation state")
                        .read_revisions
                        .insert(path.key(root), revision.to_owned());
                    if let Some(previous) = previous {
                        page["revision_changed"] = Value::Bool(previous != revision);
                    }
                }
                Ok((StepOutcome::Done(page, false), None))
            }
            Self::List(path, include_revisions, offset) => Ok((
                StepOutcome::Done(
                    view::list(workspace, &path, include_revisions, offset, cancel)?,
                    false,
                ),
                None,
            )),
            Self::Search(path, pattern, names, options) => Ok((
                StepOutcome::Done(
                    view::search(workspace, &path, pattern, names, options, cancel)?,
                    false,
                ),
                None,
            )),
            Self::Create(path, contents) => Ok((
                StepOutcome::Done(files::create(root, &path, contents, cancel)?, true),
                None,
            )),
            Self::Restore(path) => {
                if root.entry_exists(&path)? {
                    return Err(Error::DestinationExists);
                }
                Ok((
                    StepOutcome::Done(
                        mutation
                            .lock()
                            .expect("workspace mutation state")
                            .last_deleted
                            .as_ref()
                            .ok_or(Error::InvalidDetail(
                                "No file deletion is available to restore in this run.",
                            ))?
                            .restore(root, &path, cancel)?,
                        true,
                    ),
                    None,
                ))
            }
            Self::Delete(path, revision, preview) => {
                let (result, deleted) = files::delete(root, &path, revision, preview, cancel)
                    .map_err(|err| match err {
                        Error::Io(io) if io.kind() == std::io::ErrorKind::NotFound => {
                            Error::PathNotFound(path.text().to_owned())
                        }
                        other => other,
                    })?;
                if let Some(deleted) = deleted {
                    mutation
                        .lock()
                        .expect("workspace mutation state")
                        .last_deleted = Some(deleted);
                }
                Ok((StepOutcome::Done(result, !preview), None))
            }
            Self::DeleteDirectory(path) => {
                let pending = root.delete_empty_directory(&path, cancel)?;
                Ok((
                    StepOutcome::Done(
                        serde_json::json!({
                            "path": path.text(),
                            "deleted": true,
                            "pending_handles": pending,
                        }),
                        true,
                    ),
                    None,
                ))
            }
            Self::Batch(ops) => {
                let batched_backup_flush = workspace.grant.batched_backup_flush;
                let mut outcomes: Vec<Option<(String, Result<Value>)>> =
                    (0..ops.len()).map(|_| None).collect();
                let all_disjoint_edits = batched_backup_flush && ops.len() > 1 && {
                    let mut seen = std::collections::HashSet::new();
                    ops.iter().all(|op| {
                        matches!(op, BatchOp::Edit(..))
                            && seen.insert(op.path().text().to_ascii_lowercase())
                    })
                };
                if all_disjoint_edits {
                    let mut staged_indices = Vec::with_capacity(ops.len());
                    let mut staged_edits = Vec::with_capacity(ops.len());
                    for (idx, op) in ops.into_iter().enumerate() {
                        check_cancel(cancel)?;
                        let BatchOp::Edit(path, revision, change) = op else {
                            unreachable!();
                        };
                        let path_text = path.text().to_owned();
                        match files::StagedEdit::prepare(
                            root, &path, revision, change, false, cancel,
                        ) {
                            Ok(files::PreparedEdit::Unchanged { value, .. }) => {
                                outcomes[idx] = Some((path_text, Ok(value)));
                            }
                            Ok(files::PreparedEdit::Ready(staged)) => {
                                staged_indices.push((idx, path));
                                staged_edits.push(staged);
                            }
                            Err(err) => {
                                outcomes[idx] = Some((path_text, Err(err)));
                            }
                        }
                    }
                    let commit_results = files::apply_batched_writes(root, staged_edits);
                    for ((idx, path), res) in staged_indices.into_iter().zip(commit_results) {
                        let path_text = path.text().to_owned();
                        outcomes[idx] = Some((path_text, res));
                    }
                } else {
                    for (idx, op) in ops.into_iter().enumerate() {
                        check_cancel(cancel)?;
                        let path_text = op.path().text().to_owned();
                        let outcome = match op {
                            BatchOp::Create(path, contents) => {
                                files::create(root, &path, contents, cancel)
                            }
                            BatchOp::Edit(path, revision, change) => {
                                match files::apply_with_options(
                                    root,
                                    &path,
                                    revision,
                                    change,
                                    batched_backup_flush,
                                    None,
                                    cancel,
                                ) {
                                    Ok(res) => Ok(res),
                                    Err(err) => Err(err),
                                }
                            }
                            BatchOp::Delete(path, revision) => {
                                match files::delete(root, &path, revision, false, cancel) {
                                    Ok((res, deleted)) => {
                                        if let Some(deleted) = deleted {
                                            mutation
                                                .lock()
                                                .expect("workspace mutation state")
                                                .last_deleted = Some(deleted);
                                        }
                                        Ok(res)
                                    }
                                    Err(err) => Err(err),
                                }
                            }
                        };
                        outcomes[idx] = Some((path_text, outcome));
                    }
                }
                let mut results = Vec::with_capacity(outcomes.len());
                let mut applied_count = 0usize;
                let mut unchanged_count = 0usize;
                let mut failed_count = 0usize;
                for item in outcomes {
                    let (path_text, outcome) = item.expect("batch outcome");
                    match outcome {
                        Ok(mut val) => {
                            if val.get("edit").and_then(Value::as_str) == Some("unchanged") {
                                unchanged_count += 1;
                                val["status"] = serde_json::json!("unchanged");
                            } else {
                                applied_count += 1;
                                val["status"] = serde_json::json!("applied");
                            }
                            results.push(val);
                        }
                        Err(err) => {
                            failed_count += 1;
                            let mut val = match err.tool_failure() {
                                ToolOutcome::Failed { message, code } => serde_json::json!({
                                    "path": path_text,
                                    "status": "failed",
                                    "message": message,
                                    "code": code,
                                }),
                                _ => serde_json::json!({
                                    "path": path_text,
                                    "status": "failed",
                                }),
                            };
                            if val.get("path").is_none() {
                                val["path"] = serde_json::json!(path_text);
                            }
                            results.push(val);
                        }
                    }
                }
                let status = match (applied_count, unchanged_count, failed_count) {
                    (0, _, f) if f > 0 => "failed",
                    (a, u, f) if (a > 0 || u > 0) && f > 0 => "partial",
                    (0, _, 0) => "unchanged",
                    _ => "applied",
                };
                Ok((
                    StepOutcome::Done(
                        serde_json::json!({
                            "status": status,
                            "applied_count": applied_count,
                            "unchanged_count": unchanged_count,
                            "failed_count": failed_count,
                            "results": results,
                        }),
                        applied_count > 0,
                    ),
                    None,
                ))
            }
            Self::Preview(path, revision, change) => {
                let (result, _) = files::preview(root, &path, revision, change, cancel)?;
                Ok((StepOutcome::Done(result, false), None))
            }
            Self::Edit(path, revision, change) => {
                let mut baseline_bytes = Vec::new();
                let result = files::apply_with_options(
                    root,
                    &path,
                    revision,
                    change,
                    workspace.grant.batched_backup_flush,
                    capture_edit_baseline.then_some(&mut baseline_bytes),
                    cancel,
                )?;
                let applied = result["edit"] == "applied";
                Ok((
                    StepOutcome::Done(result, applied),
                    capture_edit_baseline.then(|| (path.text().to_owned(), baseline_bytes)),
                ))
            }
            Self::Shell(path, shell, options) => {
                let invocation = shell.as_invocation();
                if invocation.summary().len() > SHELL_LIMIT {
                    return Err(Error::ShellCommandLimit { limit: SHELL_LIMIT });
                }
                #[cfg(test)]
                runner::QUERY_ONLY_CLEANUP.set(mutation.lock().unwrap().query_only_cleanup);
                let captured =
                    view::shell(workspace, &path, invocation, options, on_output, cancel);
                #[cfg(test)]
                runner::QUERY_ONLY_CLEANUP.set(false);
                let captured = captured?;
                Ok((
                    StepOutcome::Done(record_command(mutation, captured)?, false),
                    None,
                ))
            }
            Self::Git(path, diff, file, options) => Ok((
                StepOutcome::Done(
                    view::git(workspace, &path, diff, file.as_ref(), &options, cancel).map_err(
                        |err| match err {
                            Error::NotADirectory => Error::InvalidDetail(
                                "path must be a directory; use file to scope git_status or git_diff to a single file.",
                            ),
                            other => other,
                        },
                    )?,
                    false,
                ),
                None,
            )),
            Self::CommandOutput(reference, stream, offset, max_bytes, pattern) => Ok((
                StepOutcome::Done(
                    mutation
                        .lock()
                        .expect("workspace mutation state")
                        .command_output
                        .page(reference, stream, offset, max_bytes, pattern)?,
                    false,
                ),
                None,
            )),
            Self::BgProcess(op) => {
                let val = match op {
                    BgOp::Start { path, shell, pty } => {
                        let invocation = shell.as_invocation();
                        if invocation.summary().len() > SHELL_LIMIT {
                            return Err(Error::ShellCommandLimit { limit: SHELL_LIMIT });
                        }
                        let directory = workspace.root.directory(&path)?;
                        let cwd = directory.command_path();
                        workspace.processes.start(
                            workspace.programs.credential_filter,
                            &cwd,
                            path.text(),
                            invocation,
                            pty,
                        )?
                    }
                    BgOp::List => workspace.processes.list(),
                    BgOp::Logs {
                        session_id,
                        stream,
                        offset,
                        max_bytes,
                        pattern,
                    } => workspace
                        .processes
                        .logs(session_id, stream, offset, max_bytes, pattern)?,
                    BgOp::Write {
                        session_id,
                        input,
                        append_newline,
                    } => workspace
                        .processes
                        .write(session_id, input, append_newline)?,
                    BgOp::Stop { session_id } => workspace.processes.stop(session_id)?,
                    BgOp::PortOwner { port } => workspace.processes.port_owner(port),
                };
                Ok((StepOutcome::Done(val, false), None))
            }
            Self::WaitFor(params) => Ok((StepOutcome::Wait(params), None)),
            Self::HttpRequest(mut req, body_file) => {
                if let Some(path) = body_file {
                    req.body = Some(http::HttpRequest::read_body_file(root, &path)?);
                }
                Ok((StepOutcome::Http(req), None))
            }
        }
    }
}

fn record_command(mutation: &Mutex<Mutation>, captured: output::Command) -> Result<Value> {
    let interrupted = captured.stop.is_some();
    let result = mutation
        .lock()
        .expect("workspace mutation state")
        .command_output
        .result(captured);
    if interrupted {
        Err(Error::CommandInterrupted(result))
    } else {
        Ok(result)
    }
}
