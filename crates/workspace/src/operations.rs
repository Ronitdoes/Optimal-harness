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
    fn as_invocation(&'a self) -> ShellInvocation<'a> {
        match self.kind {
            ShellKind::Cmd => ShellInvocation::Cmd {
                command: self.command.unwrap_or_default(),
                unicode: self.unicode_output,
            },
            ShellKind::PowerShell => ShellInvocation::PowerShell {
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
    Read(Relative, usize, usize, usize),
    List(Relative, bool, bool),
    Search(Relative, &'a str, bool, view::SearchOptions),
    Create(Relative, &'a str),
    Restore(Relative),
    Preview(Relative, &'a str, files::Change<'a>),
    Edit(Relative, &'a str, files::Change<'a>),
    Delete(Relative, &'a str, bool),
    DeleteDirectory(Relative),
    Batch(Vec<BatchOp<'a>>),
    Shell(Relative, ShellInput<'a>, bool, view::ShellOptions),
    InspectCommand(Relative, ShellInput<'a>, view::ShellOptions),
    Git(Relative, bool, Option<Relative>),
    CommandOutput(&'a str, output::Stream, usize, usize, Option<&'a str>),
    BgProcess(BgOp<'a>),
    WaitFor(wait::WaitParams),
    HttpRequest(http::HttpRequest),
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
    let kind = match string("shell").unwrap_or("cmd") {
        "cmd" => ShellKind::Cmd,
        "powershell" => ShellKind::PowerShell,
        "argv" => ShellKind::Argv,
        _ => return Err(Error::Invalid),
    };
    let unicode_output = allow_unicode && flag("unicode_output");
    match kind {
        ShellKind::Cmd | ShellKind::PowerShell => {
            let command = string("command").ok_or(Error::Invalid)?;
            if command.is_empty() || command.contains('\0') {
                return Err(Error::Invalid);
            }
            if string("program").is_some() || args.get("args").is_some() {
                return Err(Error::Invalid);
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
                return Err(Error::Invalid);
            }
            let program = string("program").ok_or(Error::Invalid)?;
            if program.is_empty() || program.contains('\0') {
                return Err(Error::Invalid);
            }
            let argv = match args.get("args") {
                None => Vec::new(),
                Some(val) => {
                    let items = val.as_array().ok_or(Error::Invalid)?;
                    let mut out = Vec::with_capacity(items.len());
                    for item in items {
                        let s = item.as_str().ok_or(Error::Invalid)?;
                        if s.contains('\0') {
                            return Err(Error::Invalid);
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
            let secs = value.as_u64().ok_or(Error::Invalid)?;
            if !(1..=max_seconds).contains(&secs) {
                return Err(Error::Invalid);
            }
            Ok(Some(Duration::from_secs(secs)))
        };

        match call.name() {
            "read_file" => Ok(Self::Read(
                path()?,
                number("start_line", 1).map_err(|_| Error::InvalidStartLine)?,
                number("max_lines", files::READ_MAX_LINES)?,
                number("byte_offset", 0).map_err(|_| Error::InvalidByteOffset)?,
            )),
            "list_files" => Ok(Self::List(
                folder()?,
                flag("include_revisions"),
                flag("include_copy_status"),
            )),
            "search" => {
                let pattern = required("pattern")?;
                if pattern.is_empty() {
                    return Err(Error::EmptySearchPattern);
                }
                if pattern.len() > 2048 || pattern.contains('\0') {
                    return Err(Error::Invalid);
                }
                let filenames = match string("mode").unwrap_or("content") {
                    "content" => false,
                    "filename" => true,
                    _ => return Err(Error::Invalid),
                };
                let max_matches = number("max_matches", view::DEFAULT_MAX_MATCHES)?;
                if !(1..=view::MAX_SEARCH_MATCHES).contains(&max_matches) {
                    return Err(Error::Invalid);
                }
                let options = view::SearchOptions {
                    max_matches,
                    include_excluded: flag("include_excluded"),
                    include_lockfiles: flag("include_lockfiles"),
                    case_sensitive: bool_default("case_sensitive", true)?,
                };
                Ok(Self::Search(folder()?, pattern, filenames, options))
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
            "batch_file_ops" if workspace.grant.allow_write => {
                let items = call
                    .arguments()
                    .get("operations")
                    .and_then(Value::as_array)
                    .ok_or(Error::Invalid)?;
                if items.is_empty() || items.len() > 64 {
                    return Err(Error::Invalid);
                }
                let mut ops = Vec::with_capacity(items.len());
                for item in items {
                    let obj = item.as_object().ok_or(Error::Invalid)?;
                    let action = obj
                        .get("action")
                        .and_then(Value::as_str)
                        .ok_or(Error::Invalid)?;
                    let op_path = workspace.scoped(
                        obj.get("path")
                            .and_then(Value::as_str)
                            .ok_or(Error::Invalid)?,
                    )?;
                    let op_rev = obj.get("revision").and_then(Value::as_str);
                    match action {
                        "write" => {
                            let content = obj
                                .get("content")
                                .and_then(Value::as_str)
                                .ok_or(Error::Invalid)?;
                            if let Some(rev) = op_rev {
                                ops.push(BatchOp::Edit(
                                    op_path,
                                    parse_revision(rev)?,
                                    files::Change::Replace(content),
                                ));
                            } else {
                                ops.push(BatchOp::Create(op_path, content));
                            }
                        }
                        "edit" => {
                            let rev = parse_revision(op_rev.ok_or(Error::Invalid)?)?;
                            let old = obj
                                .get("old_text")
                                .and_then(Value::as_str)
                                .ok_or(Error::Invalid)?;
                            let new = obj
                                .get("new_text")
                                .and_then(Value::as_str)
                                .ok_or(Error::Invalid)?;
                            ops.push(BatchOp::Edit(
                                op_path,
                                rev,
                                files::Change::Edit { old, new },
                            ));
                        }
                        "delete" => {
                            let rev = parse_revision(op_rev.ok_or(Error::Invalid)?)?;
                            ops.push(BatchOp::Delete(op_path, rev));
                        }
                        _ => return Err(Error::Invalid),
                    }
                }
                Ok(Self::Batch(ops))
            }
            "execute_command" | "apply_patch" if workspace.grant.allow_shell => {
                let shell = parse_shell_input(call.arguments(), true)?;
                let use_preview = call.name() == "apply_patch" || flag("use_preview");
                let max_timeout = if use_preview { 300 } else { 600 };
                let options = view::ShellOptions {
                    timeout: optional_timeout(max_timeout)?,
                };
                Ok(Self::Shell(folder()?, shell, use_preview, options))
            }
            "git_status" => Ok(Self::Git(folder()?, false, None)),
            "git_diff" => {
                let file = string("file")
                    .map(|file| workspace.scoped(file))
                    .transpose()?;
                if file.is_some() && string("path").is_some() {
                    return Err(Error::Invalid);
                }
                Ok(Self::Git(folder()?, true, file))
            }
            "inspect_command" if workspace.inspection_shell => {
                let shell = parse_shell_input(call.arguments(), true)?;
                let options = view::ShellOptions {
                    timeout: optional_timeout(300)?,
                };
                Ok(Self::InspectCommand(path()?, shell, options))
            }
            "read_command_output" if workspace.grant.allow_shell || workspace.inspection_shell => {
                Ok(Self::CommandOutput(
                    required("output_ref")?,
                    output::Stream::parse(required("stream")?)?,
                    number("offset", 0)?,
                    number("max_bytes", output::MAX_PAGE)?,
                    string("pattern"),
                ))
            }
            "bg_process" if workspace.grant.allow_shell => {
                let action = required("action")?;
                let op = match action {
                    "start" => BgOp::Start {
                        path: folder()?,
                        shell: parse_shell_input(call.arguments(), true)?,
                        pty: flag("pty"),
                    },
                    "list" => BgOp::List,
                    "logs" => BgOp::Logs {
                        session_id: required("session_id")?,
                        stream: LogStream::parse(string("stream").unwrap_or("stdout"))?,
                        offset: call
                            .arguments()
                            .get("offset")
                            .map(|v| {
                                v.as_u64()
                                    .and_then(|n| usize::try_from(n).ok())
                                    .ok_or(Error::Invalid)
                            })
                            .transpose()?,
                        max_bytes: number("max_bytes", processes::DEFAULT_LOG_BYTES)?,
                        pattern: string("pattern"),
                    },
                    "write" => BgOp::Write {
                        session_id: required("session_id")?,
                        input: required("input")?,
                        append_newline: bool_default("append_newline", true)?,
                    },
                    "stop" => BgOp::Stop {
                        session_id: required("session_id")?,
                    },
                    "port_owner" => {
                        let port = call
                            .arguments()
                            .get("port")
                            .and_then(Value::as_u64)
                            .and_then(|p| u16::try_from(p).ok())
                            .filter(|&p| p > 0)
                            .ok_or(Error::Invalid)?;
                        BgOp::PortOwner { port }
                    }
                    _ => return Err(Error::Invalid),
                };
                Ok(Self::BgProcess(op))
            }
            "wait_for" if workspace.grant.allow_shell => {
                let kind = required("kind")?;
                let timeout_ms = call
                    .arguments()
                    .get("timeout_ms")
                    .map_or(Ok(30_000u64), |v| v.as_u64().ok_or(Error::Invalid))?;
                if !(100..=120_000).contains(&timeout_ms) {
                    return Err(Error::Invalid);
                }
                let poll_interval_ms = call
                    .arguments()
                    .get("poll_interval_ms")
                    .map_or(Ok(200u64), |v| v.as_u64().ok_or(Error::Invalid))?;
                if !(50..=5_000).contains(&poll_interval_ms) {
                    return Err(Error::Invalid);
                }
                let session_id = string("session_id").map(str::to_owned);
                let target = match kind {
                    "port" => {
                        let port = call
                            .arguments()
                            .get("port")
                            .and_then(Value::as_u64)
                            .and_then(|p| u16::try_from(p).ok())
                            .filter(|&p| p > 0)
                            .ok_or(Error::Invalid)?;
                        let host = string("host").unwrap_or("127.0.0.1").to_owned();
                        wait::WaitTarget::Port { host, port }
                    }
                    "http" => {
                        let url = required("url")?;
                        http::HttpRequest::parse_url(url)?;
                        let expected_status =
                            call.arguments()
                                .get("expected_status")
                                .map_or(Ok(200u16), |v| {
                                    v.as_u64()
                                        .and_then(|n| u16::try_from(n).ok())
                                        .filter(|n| (100..=599).contains(n))
                                        .ok_or(Error::Invalid)
                                })?;
                        wait::WaitTarget::Http {
                            url: url.to_owned(),
                            expected_status,
                        }
                    }
                    "sleep" => {
                        let duration_ms = call
                            .arguments()
                            .get("duration_ms")
                            .and_then(Value::as_u64)
                            .filter(|&ms| (1..=30_000).contains(&ms))
                            .ok_or(Error::Invalid)?;
                        wait::WaitTarget::Sleep { duration_ms }
                    }
                    _ => return Err(Error::Invalid),
                };
                Ok(Self::WaitFor(wait::WaitParams {
                    target,
                    timeout_ms,
                    poll_interval_ms,
                    session_id,
                }))
            }
            "http_request" if workspace.grant.allow_shell => {
                let method = http::HttpRequest::parse_method(string("method").unwrap_or("GET"))?;
                let url = http::HttpRequest::parse_url(required("url")?)?;
                let headers = http::HttpRequest::parse_headers(string("headers"))?;
                let body = match (string("body"), string("body_file")) {
                    (Some(_), Some(_)) => return Err(Error::Invalid),
                    (Some(inline), None) => Some(inline.as_bytes().to_vec()),
                    (None, Some(rel)) => {
                        let rel = workspace.scoped(rel)?;
                        Some(http::HttpRequest::read_body_file(&workspace.root, &rel)?)
                    }
                    (None, None) => None,
                };
                let timeout_secs = call
                    .arguments()
                    .get("timeout_seconds")
                    .map_or(Ok(http::DEFAULT_TIMEOUT_SECONDS), |v| {
                        v.as_u64().ok_or(Error::Invalid)
                    })?;
                if !(1..=http::MAX_TIMEOUT_SECONDS).contains(&timeout_secs) {
                    return Err(Error::Invalid);
                }
                let max_bytes = number("max_bytes", http::DEFAULT_MAX_BYTES)?;
                if !(64..=http::MAX_HTTP_BYTES).contains(&max_bytes) {
                    return Err(Error::Invalid);
                }
                Ok(Self::HttpRequest(http::HttpRequest {
                    method,
                    url,
                    headers,
                    body,
                    timeout: Duration::from_secs(timeout_secs),
                    max_bytes,
                }))
            }
            _ => Err(Error::Denied),
        }
    }

    pub(super) fn mutates(&self) -> bool {
        match self {
            Self::Create(..)
            | Self::Restore(..)
            | Self::Preview(..)
            | Self::Edit(..)
            | Self::Delete(..)
            | Self::DeleteDirectory(..)
            | Self::Batch(..)
            | Self::Shell(..)
            | Self::HttpRequest(..) => true,
            Self::BgProcess(op) => matches!(
                op,
                BgOp::Start { .. } | BgOp::Write { .. } | BgOp::Stop { .. }
            ),
            _ => false,
        }
    }

    pub(super) fn is_host_shell(&self) -> bool {
        matches!(self, Self::Shell(_, _, false, _))
            || matches!(self, Self::BgProcess(BgOp::Start { .. }))
    }

    pub(super) fn run_with_baseline(
        self,
        workspace: &WorkspaceInner,
        mutation: &Mutex<Mutation>,
        capture_edit_baseline: bool,
        cancel: &CancellationToken,
    ) -> Result<(StepOutcome, Option<(String, Vec<u8>)>)> {
        const SHELL_LIMIT: usize = 4096;
        let root = &workspace.root;
        match self {
            Self::Read(path, start, count, offset) => {
                let mut page = files::read(root, &path, start, count, offset)?;
                if let Some(revision) = page["revision"].as_str() {
                    let previous = mutation
                        .lock()
                        .expect("workspace mutation state")
                        .read_revisions
                        .insert(path.text().to_ascii_lowercase(), revision.to_owned());
                    if let Some(previous) = previous {
                        page["revision_changed"] = Value::Bool(previous != revision);
                    }
                }
                Ok((StepOutcome::Done(page, false), None))
            }
            Self::List(path, include_revisions, include_copy_status) => Ok((
                StepOutcome::Done(
                    view::list(
                        workspace,
                        &path,
                        include_revisions,
                        include_copy_status,
                        cancel,
                    )?,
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
            Self::Restore(path) => Ok((
                StepOutcome::Done(
                    mutation
                        .lock()
                        .expect("workspace mutation state")
                        .last_deleted
                        .as_ref()
                        .ok_or(Error::Invalid)?
                        .restore(root, &path, cancel)?,
                    true,
                ),
                None,
            )),
            Self::Delete(path, revision, preview) => {
                let (result, deleted) = files::delete(root, &path, revision, preview, cancel)?;
                if let Some(deleted) = deleted {
                    mutation
                        .lock()
                        .expect("workspace mutation state")
                        .last_deleted = Some(deleted);
                }
                Ok((StepOutcome::Done(result, !preview), None))
            }
            Self::DeleteDirectory(path) => {
                let pending = root
                    .delete_empty_directory(&path, cancel)
                    .map_err(|error| match error {
                        Error::NotADirectory => Error::Denied,
                        error => error,
                    })?;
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
                            root, &path, &revision, change, false, cancel,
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
                        if res.as_ref().is_ok_and(|val| val["edit"] == "applied") {
                            let mut state = mutation.lock().expect("workspace mutation state");
                            if state.proposal.as_ref().is_some_and(|proposal| {
                                paths::is_prefix(&path, &proposal.path)
                                    && paths::is_prefix(&proposal.path, &path)
                            }) {
                                state.proposal = None;
                            }
                        }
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
                                    &revision,
                                    change,
                                    batched_backup_flush,
                                    None,
                                    cancel,
                                ) {
                                    Ok(res) => {
                                        if res["edit"] == "applied" {
                                            let mut state =
                                                mutation.lock().expect("workspace mutation state");
                                            if state.proposal.as_ref().is_some_and(|proposal| {
                                                paths::is_prefix(&path, &proposal.path)
                                                    && paths::is_prefix(&proposal.path, &path)
                                            }) {
                                                state.proposal = None;
                                            }
                                        }
                                        Ok(res)
                                    }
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
                let mut any_applied = false;
                for item in outcomes {
                    let (path_text, outcome) = item.expect("batch outcome");
                    match outcome {
                        Ok(mut val) => {
                            any_applied = true;
                            val["status"] = serde_json::json!("applied");
                            results.push(val);
                        }
                        Err(err) => {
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
                Ok((
                    StepOutcome::Done(serde_json::json!({ "results": results }), any_applied),
                    None,
                ))
            }
            Self::Preview(path, revision, change) => {
                mutation.lock().expect("workspace mutation state").proposal = None;
                let (result, proposal) = files::preview(root, &path, revision, change, cancel)?;
                mutation.lock().expect("workspace mutation state").proposal =
                    proposal.map(Arc::new);
                Ok((StepOutcome::Done(result, false), None))
            }
            Self::Edit(path, revision, change) => {
                let mut baseline_bytes = Vec::new();
                let result = files::apply_with_options(
                    root,
                    &path,
                    &revision,
                    change,
                    workspace.grant.batched_backup_flush,
                    capture_edit_baseline.then_some(&mut baseline_bytes),
                    cancel,
                )?;
                let applied = result["edit"] == "applied";
                if applied {
                    let mut state = mutation.lock().expect("workspace mutation state");
                    if state.proposal.as_ref().is_some_and(|proposal| {
                        paths::is_prefix(&path, &proposal.path)
                            && paths::is_prefix(&proposal.path, &path)
                    }) {
                        state.proposal = None;
                    }
                }
                Ok((
                    StepOutcome::Done(result, applied),
                    capture_edit_baseline.then(|| (path.text().to_owned(), baseline_bytes)),
                ))
            }
            Self::Shell(path, shell, use_preview, options) => {
                let invocation = shell.as_invocation();
                if invocation.summary().len() > SHELL_LIMIT {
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
                    invocation,
                    preview.as_deref(),
                    options,
                    cancel,
                )?;
                Ok((
                    StepOutcome::Done(
                        record_command(mutation, captured, preview.as_deref())?,
                        false,
                    ),
                    None,
                ))
            }
            Self::InspectCommand(path, shell, options) => {
                let invocation = shell.as_invocation();
                if invocation.summary().len() > SHELL_LIMIT {
                    return Err(Error::ShellCommandLimit { limit: SHELL_LIMIT });
                }
                let captured =
                    view::inspect_command(workspace, &path, invocation, options, cancel)?;
                Ok((
                    StepOutcome::Done(record_command(mutation, captured, None)?, false),
                    None,
                ))
            }
            Self::Git(path, diff, file) => Ok((
                StepOutcome::Done(
                    view::git(workspace, &path, diff, file.as_ref(), cancel)?,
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
            Self::HttpRequest(req) => Ok((StepOutcome::Http(req), None)),
        }
    }
}

fn record_command(
    mutation: &Mutex<Mutation>,
    captured: output::Command,
    preview: Option<&files::Proposal>,
) -> Result<Value> {
    let interrupted = captured.stop.is_some();
    let result = mutation
        .lock()
        .expect("workspace mutation state")
        .command_output
        .result(captured, preview);
    if interrupted {
        Err(Error::CommandInterrupted(result))
    } else {
        Ok(result)
    }
}
