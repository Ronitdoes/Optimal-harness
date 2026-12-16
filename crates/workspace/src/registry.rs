use super::*;
use crate::operations::StepOutcome;

fn call_path_key(call: &ValidatedCall) -> Option<String> {
    match call.name() {
        "edit_file" => call
            .arguments()
            .get("path")
            .and_then(Value::as_str)
            .and_then(|raw| Relative::parse(raw).ok())
            .map(|rel| rel.text().to_ascii_lowercase()),
        "write_file" => {
            let args = call.arguments();
            let propose = args
                .get("propose")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let restore = args
                .get("restore_deleted")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if propose || restore {
                None
            } else {
                args.get("path")
                    .and_then(Value::as_str)
                    .and_then(|raw| Relative::parse(raw).ok())
                    .map(|rel| rel.text().to_ascii_lowercase())
            }
        }
        _ => None,
    }
}

impl ToolRegistry for WorkspaceRun {
    fn definitions(&self) -> &[ToolDefinition] {
        &self.workspace.definitions
    }

    fn supports_parallel(&self, call: &ValidatedCall) -> bool {
        match call.name() {
            "read_file" | "list_files" | "search" | "git_status" | "git_diff" | "wait_for" => true,
            "edit_file" | "write_file" => call_path_key(call).is_some(),
            "bg_process" => matches!(
                call.arguments().get("action").and_then(Value::as_str),
                Some("list" | "logs" | "port_owner")
            ),
            _ => false,
        }
    }

    fn exclusive_path_key(&self, call: &ValidatedCall) -> Option<String> {
        call_path_key(call)
    }

    fn execute<'a>(
        &'a self,
        call: &'a ValidatedCall,
        cancellation: &'a CancellationToken,
    ) -> BoxFuture<'a, ToolOutcome> {
        Box::pin(async move {
            let _timer = optimal_core::perf::TOOL_NS.timer();
            let parallel = self.supports_parallel(call);
            let permits = if parallel {
                SHARED_UNITS
            } else {
                EXCLUSIVE_UNITS
            };
            let path_key = parallel.then(|| self.exclusive_path_key(call)).flatten();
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
            let path_locks = self.path_locks.clone();
            let call = call.clone();
            let sync_workspace = workspace.clone();
            let sync_cancel = cancel.clone();
            let blocking = tokio::task::spawn_blocking(move || {
                let path_mutex = path_key.map(|key| {
                    let mut locks = path_locks.lock().expect("workspace path locks");
                    locks.entry(key).or_default().clone()
                });
                let _path_guard = path_mutex
                    .as_ref()
                    .map(|mutex| mutex.lock().expect("workspace path lock"));
                let mut own_baselines = Vec::new();
                let outcome = (|| -> Result<StepOutcome> {
                    let operation = Operation::parse(&sync_workspace, &call)?;
                    check_cancel(&sync_cancel)?;
                    let mut capture_edit_baseline = false;
                    if operation.mutates() {
                        let mut pre_shell_manifest = None;
                        let needs_pre_shell = operation.is_host_shell()
                            && !mutation.lock().expect("workspace mutation state").shell_ran;
                        if needs_pre_shell {
                            pre_shell_manifest = checkpoints::capture_workspace_manifest(
                                &sync_workspace,
                                &sync_cancel,
                            )
                            .ok();
                        }
                        let mut state = mutation.lock().expect("workspace mutation state");
                        state.acquire(&sync_workspace.root)?;
                        match &operation {
                            Operation::Edit(path, ..) => {
                                if !state.has_baseline(path.text()) {
                                    capture_edit_baseline = true;
                                }
                            }
                            Operation::Create(path, _)
                            | Operation::Restore(path)
                            | Operation::Delete(path, _, false) => {
                                if let Some(entry) =
                                    state.capture_baseline(&sync_workspace.root, path)
                                {
                                    own_baselines.push(entry);
                                }
                            }
                            Operation::Batch(ops) => {
                                for op in ops {
                                    if let Some(entry) =
                                        state.capture_baseline(&sync_workspace.root, op.path())
                                    {
                                        own_baselines.push(entry);
                                    }
                                }
                            }
                            op if op.is_host_shell() => {
                                state.shell_ran = true;
                                if pre_shell_manifest.is_some() {
                                    state.pre_shell_manifest = pre_shell_manifest;
                                }
                            }
                            _ => {}
                        }
                    }
                    let (outcome, edit_baseline) = operation.run_with_baseline(
                        &sync_workspace,
                        &mutation,
                        capture_edit_baseline,
                        &sync_cancel,
                    )?;
                    if let Some((path_text, bytes)) = edit_baseline
                        && let Some(entry) = mutation
                            .lock()
                            .expect("workspace mutation state")
                            .record_text_baseline(path_text, bytes)
                    {
                        own_baselines.push(entry);
                    }
                    Ok(outcome)
                })();
                if matches!(outcome, Err(Error::Cleanup)) {
                    mutation.lock().expect("workspace mutation state").poison();
                }
                (outcome, own_baselines)
            })
            .await;

            let (result, pending) = match blocking {
                Ok((outcome, pending)) => (Ok(outcome), pending),
                Err(join_err) => (Err(join_err), Vec::new()),
            };
            if let Some(recorder) = &self.recorder {
                for (path, baseline) in pending {
                    recorder.record(path, baseline).await;
                }
            }

            match result {
                Ok(Ok(StepOutcome::Done(result, applied))) => {
                    drop(worker);
                    if applied {
                        ToolOutcome::Applied { result }
                    } else {
                        ToolOutcome::Success { result }
                    }
                }
                Ok(Ok(StepOutcome::Http(req))) => {
                    let _worker = worker;
                    match http::execute(req, &cancel).await {
                        Ok(result) => ToolOutcome::Success { result },
                        Err(Error::Cancelled) => ToolOutcome::Interrupted { result: None },
                        Err(err) => err.tool_failure(),
                    }
                }
                Ok(Ok(StepOutcome::Wait(params))) => {
                    let _worker = worker;
                    match wait::execute(&workspace.processes, params, &cancel).await {
                        Ok(result) => ToolOutcome::Success { result },
                        Err(Error::Cancelled) => ToolOutcome::Interrupted { result: None },
                        Err(err) => err.tool_failure(),
                    }
                }
                Ok(Err(Error::Denied)) => ToolOutcome::Denied,
                Ok(Err(Error::Cancelled)) => ToolOutcome::Interrupted { result: None },
                Ok(Err(Error::CommandInterrupted(result))) => ToolOutcome::Interrupted {
                    result: Some(result),
                },
                Ok(Err(error)) => error.tool_failure(),
                Err(_) => ToolOutcome::Failed {
                    message: "The workspace worker stopped.".into(),
                    code: Some(ToolFailureCode::ScopeUnavailable),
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

pub(super) fn definitions() -> Vec<ToolDefinition> {
    static DEFINITIONS: optimal_core::cache::Cache<(), Vec<ToolDefinition>> =
        optimal_core::cache::Cache::new(10);
    DEFINITIONS
        .get(&())
        .unwrap_or_else(|| DEFINITIONS.insert((), build_definitions(), 512 * 1024))
        .as_ref()
        .clone()
}

fn build_definitions() -> Vec<ToolDefinition> {
    use FieldType::{Boolean, Enum, Integer, ObjectArray, String as Text, StringArray};
    type Fields = &'static [(&'static str, FieldType, bool)];
    const EDIT_FIELDS: Fields = &[
        ("path", Text, true),
        ("revision", Text, true),
        ("old_text", Text, true),
        ("new_text", Text, true),
    ];
    const SHELL_MODES: &[&str] = &["cmd", "powershell", "argv"];
    const BATCH_OP_FIELDS: &[(&str, FieldType, bool)] = &[
        ("action", Enum(&["write", "edit", "delete"]), true),
        ("path", Text, true),
        ("revision", Text, false),
        ("content", Text, false),
        ("old_text", Text, false),
        ("new_text", Text, false),
    ];
    const BG_ACTIONS: &[&str] = &["start", "list", "logs", "write", "stop", "port_owner"];
    const WAIT_KINDS: &[&str] = &["port", "http", "sleep"];
    const HTTP_METHODS: &[&str] = &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD"];

    let definitions: Vec<(&str, &str, Fields)> = vec![
        (
            "read_file",
            "Read up to 2000 lines of a UTF-8 workspace file with a revision for edits. Serialized line entries have a 65536-byte budget per page, including JSON escaping and line metadata. By default a read returns a full page. start_line is one-based. byte_offset is a zero-based UTF-8 character boundary on that line after any BOM. fully_read covers this response only. If revision_changed is true, discard earlier pages. Continue with next_line and set byte_offset to next_byte_offset when present, or omit byte_offset for a new line.",
            &[
                ("path", Text, true),
                ("start_line", Integer, false),
                ("max_lines", Integer, false),
                ("byte_offset", Integer, false),
            ],
        ),
        (
            "list_files",
            "List allowed entries in one workspace directory (default '.'). Excluded directories have copy_status excluded. Set include_copy_status to scan subtrees for over_limit or unavailable copies. Set include_revisions for UTF-8 file SHA-256 revisions.",
            &[
                ("path", Text, false),
                ("include_revisions", Boolean, false),
                ("include_copy_status", Boolean, false),
            ],
        ),
        (
            "search",
            r"Search with a regular expression in content or filename mode (case-sensitive by default; use (?i) or case_sensitive: false for case-insensitive matching). Filename mode matches workspace-relative file paths. Use \.md$ for Markdown files. By default search skips target, node_modules, .next, .venv, __pycache__, nested Git checkouts, and lockfiles; set include_excluded: true or include_lockfiles: true to inspect them. When coverage_complete is false, check exclusions and limits before inferring absence. Results default to 100 matches (max 1000 via max_matches).",
            &[
                ("path", Text, false),
                ("pattern", Text, true),
                ("mode", Text, false),
                ("max_matches", Integer, false),
                ("include_excluded", Boolean, false),
                ("include_lockfiles", Boolean, false),
                ("case_sensitive", Boolean, false),
            ],
        ),
        (
            "write_file",
            "Create a new UTF-8 file or rewrite an existing file directly with a revision from read_file (returns the updated revision). With a revision, set propose to true to return an unapplied replacement patch. To restore the last deletion in this run, supply the same path and restore_deleted: true instead of content or revision (returns the recreated file's new revision).",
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
            "Apply a precise edit directly to an existing UTF-8 file using a revision from read_file (returns the updated revision). If the file is in use or needs recovery, stop instead of deleting and recreating it.",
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
            "batch_file_ops",
            "Apply multiple revision-checked file operations (write, edit, delete) in one call under a single approval, returning per-file results and updated revisions.",
            &[("operations", ObjectArray(BATCH_OP_FIELDS), true)],
        ),
        (
            "apply_patch",
            "Run a command with the latest edit proposal overlaid in a temporary workspace copy. Set path to the smallest directory containing the proposed file and test inputs. Supports shell: 'cmd' (default), 'powershell' (UTF-8 EncodedCommand), or 'argv' (program + args without shell quoting).",
            &[
                ("command", Text, false),
                ("path", Text, false),
                ("shell", Enum(SHELL_MODES), false),
                ("program", Text, false),
                ("args", StringArray, false),
                ("unicode_output", Boolean, false),
                ("timeout_seconds", Integer, false),
            ],
        ),
        (
            "execute_command",
            "Run an approved command on Windows using installed tools and a curated host environment (OS/toolchain essentials with provider credentials and secret patterns stripped). Supports shell: 'cmd' (default), 'powershell' (native UTF-8 EncodedCommand with UTF-8 Out-File defaults), or 'argv' (direct program + args without shell quoting). Group a FOR loop in parentheses before appending a separate command with &. Note that & runs subsequent commands even after an earlier failure (use && to stop on failure). Set timeout_seconds (default 240, max 600), unicode_output for UTF-16LE cmd built-ins, or use_preview to test an unapplied edit in a temporary copy. Continue with read_command_output if command_output_ref is present.",
            &[
                ("command", Text, false),
                ("path", Text, false),
                ("shell", Enum(SHELL_MODES), false),
                ("program", Text, false),
                ("args", StringArray, false),
                ("use_preview", Boolean, false),
                ("unicode_output", Boolean, false),
                ("timeout_seconds", Integer, false),
            ],
        ),
        (
            "inspect_command",
            "Run a command in a read-only temporary workspace copy. Supply the smallest relevant workspace directory in path. Copied workspace files are marked read-only. Supports shell: 'cmd', 'powershell', or 'argv'.",
            &[
                ("command", Text, false),
                ("path", Text, true),
                ("shell", Enum(SHELL_MODES), false),
                ("program", Text, false),
                ("args", StringArray, false),
                ("unicode_output", Boolean, false),
                ("timeout_seconds", Integer, false),
            ],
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
            "Read or regex-search stdout or stderr from one of the 16 most recent commands in the current run. Use command_output_ref as output_ref. Page up to 16384 bytes per call or pass pattern to filter matching lines.",
            &[
                ("output_ref", Text, true),
                ("stream", Text, true),
                ("offset", Integer, false),
                ("max_bytes", Integer, false),
                ("pattern", Text, false),
            ],
        ),
        (
            "bg_process",
            "Manage persistent session-scoped background processes and ConPTY terminals that survive across tool calls and turns until stopped or session shutdown. Actions: 'start' (command/shell/program/args, path?, pty?), 'list', 'logs' (session_id, stream?, offset?, max_bytes?, pattern?), 'write' (session_id, input, append_newline?), 'stop' (session_id), 'port_owner' (port).",
            &[
                ("action", Enum(BG_ACTIONS), true),
                ("session_id", Text, false),
                ("command", Text, false),
                ("path", Text, false),
                ("shell", Enum(SHELL_MODES), false),
                ("program", Text, false),
                ("args", StringArray, false),
                ("pty", Boolean, false),
                ("unicode_output", Boolean, false),
                ("stream", Text, false),
                ("offset", Integer, false),
                ("max_bytes", Integer, false),
                ("pattern", Text, false),
                ("input", Text, false),
                ("append_newline", Boolean, false),
                ("port", Integer, false),
            ],
        ),
        (
            "wait_for",
            "Wait cleanly without shell polling loops. kind='port' waits for a TCP port (host?, port), kind='http' waits for an HTTP status (url, expected_status?), kind='sleep' waits duration_ms (<=30000). Optional session_id exits early with logs if that background process dies.",
            &[
                ("kind", Enum(WAIT_KINDS), true),
                ("host", Text, false),
                ("port", Integer, false),
                ("url", Text, false),
                ("expected_status", Integer, false),
                ("duration_ms", Integer, false),
                ("timeout_ms", Integer, false),
                ("poll_interval_ms", Integer, false),
                ("session_id", Text, false),
            ],
        ),
        (
            "http_request",
            "Send an HTTP/HTTPS request directly without shell quoting issues. Supports method, url, headers (JSON object string), inline body or workspace-relative body_file, timeout_seconds, and max_bytes.",
            &[
                ("method", Enum(HTTP_METHODS), false),
                ("url", Text, true),
                ("headers", Text, false),
                ("body", Text, false),
                ("body_file", Text, false),
                ("timeout_seconds", Integer, false),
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
