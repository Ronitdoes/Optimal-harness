use super::*;
use crate::operations::StepOutcome;

fn call_path_key(workspace: &WorkspaceInner, call: &ValidatedCall) -> Option<String> {
    match call.name() {
        "edit_file" => call
            .arguments()
            .get("path")
            .and_then(Value::as_str)
            .and_then(|raw| workspace.scoped(raw).ok())
            .map(|rel| rel.key(&workspace.root)),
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
                    .and_then(|raw| workspace.scoped(raw).ok())
                    .map(|rel| rel.key(&workspace.root))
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
            "edit_file" | "write_file" => call_path_key(&self.workspace, call).is_some(),
            "bg_process" => matches!(
                call.arguments().get("action").and_then(Value::as_str),
                Some("list" | "logs" | "port_owner")
            ),
            _ => false,
        }
    }

    fn exclusive_path_key(&self, call: &ValidatedCall) -> Option<String> {
        call_path_key(&self.workspace, call)
    }

    fn execute_batch_edits<'a>(
        &'a self,
        calls: &'a [ValidatedCall],
        cancellation: &'a CancellationToken,
    ) -> Option<BoxFuture<'a, Vec<ToolOutcome>>> {
        if calls.len() < 2 || !calls.iter().all(|call| call.name() == "edit_file") {
            return None;
        }
        Some(Box::pin(async move {
            let _timer = optimal_core::perf::TOOL_NS.timer();
            let worker = self
                .worker
                .clone()
                .acquire_many_owned(EXCLUSIVE_UNITS)
                .await
                .expect("workspace semaphore is never closed");
            let workspace = self.workspace.clone();
            let mutation = self.mutation.clone();
            let calls_owned = calls.to_vec();
            let cancel = cancellation.clone();
            let recorder = self.recorder.clone();

            let staged_step = tokio::task::spawn_blocking(move || {
                let mut outcomes: Vec<Option<ToolOutcome>> =
                    (0..calls_owned.len()).map(|_| None).collect();
                let mut parsed_edits = Vec::with_capacity(calls_owned.len());
                let mut lock_err: Option<Error> = None;
                {
                    let mut state = mutation.lock().expect("workspace mutation state");
                    if let Err(err) = state.acquire(&workspace.root) {
                        lock_err = Some(err);
                    } else {
                        for (idx, call) in calls_owned.iter().enumerate() {
                            match Operation::parse(&workspace, call) {
                                Ok(Operation::Edit(path, revision, change)) => {
                                    if let Err(err) = state.acquire_target(&workspace.root, &path) {
                                        outcomes[idx] = Some(err.tool_failure());
                                    } else {
                                        parsed_edits.push((idx, path, revision, change));
                                    }
                                }
                                Ok(_) => outcomes[idx] = Some(Error::Invalid.tool_failure()),
                                Err(err) => outcomes[idx] = Some(err.tool_failure()),
                            }
                        }
                    }
                }
                if let Some(err) = lock_err {
                    let failure = err.tool_failure();
                    for slot in &mut outcomes {
                        if slot.is_none() {
                            *slot = Some(failure.clone());
                        }
                    }
                    return (outcomes, Vec::new(), Vec::new(), Vec::new(), worker);
                }
                let root = &workspace.root;
                let staged_results: Vec<_> = std::thread::scope(|scope| {
                    let handles: Vec<_> = parsed_edits
                        .iter()
                        .map(|(idx, path, revision, change)| {
                            let idx = *idx;
                            let cancel = &cancel;
                            scope.spawn(move || {
                                (
                                    idx,
                                    path.text().to_owned(),
                                    files::StagedEdit::prepare(
                                        root, path, revision, *change, false, cancel,
                                    ),
                                )
                            })
                        })
                        .collect();
                    handles
                        .into_iter()
                        .map(|h| h.join().expect("staged edit worker"))
                        .collect()
                });
                let mut ready = Vec::new();
                let mut baselines_to_record = Vec::new();
                {
                    let mut state = mutation.lock().expect("workspace mutation state");
                    for (idx, path_text, res) in staged_results {
                        match res {
                            Ok(files::PreparedEdit::Unchanged { value, baseline }) => {
                                if !state.has_baseline(&path_text)
                                    && let Some(entry) =
                                        state.record_text_baseline(path_text, baseline)
                                {
                                    baselines_to_record.push(entry);
                                }
                                outcomes[idx] = Some(ToolOutcome::Success { result: value });
                            }
                            Ok(files::PreparedEdit::Ready(staged)) => {
                                if !state.has_baseline(&path_text)
                                    && let Some(entry) = state.record_text_baseline(
                                        path_text,
                                        staged.base_bytes().to_vec(),
                                    )
                                {
                                    baselines_to_record.push(entry);
                                }
                                ready.push((idx, staged));
                            }
                            Err(err) => {
                                outcomes[idx] = Some(err.tool_failure());
                            }
                        }
                    }
                }
                // Sync every recovery record in parallel before any target file write begins.
                let sync_results: Vec<_> = std::thread::scope(|scope| {
                    let handles: Vec<_> = ready
                        .iter()
                        .map(|(_, item)| scope.spawn(move || item.backup_handle().sync_all()))
                        .collect();
                    handles
                        .into_iter()
                        .map(|h| {
                            h.join()
                                .unwrap_or_else(|_| Err(io::Error::other("backup sync failed")))
                        })
                        .collect()
                });
                let mut synced = Vec::with_capacity(ready.len());
                for ((idx, item), sync_res) in ready.into_iter().zip(sync_results) {
                    if let Err(io_err) = sync_res {
                        let fail = match item.abort_unsynced() {
                            Ok(()) => Error::Io(io_err),
                            Err(err) => err,
                        };
                        outcomes[idx] = Some(fail.tool_failure());
                    } else {
                        synced.push((idx, item));
                    }
                }
                let synced_indices: Vec<_> = synced.iter().map(|(idx, _)| *idx).collect();
                let synced_edits: Vec<_> = synced.into_iter().map(|(_, item)| item).collect();
                (
                    outcomes,
                    baselines_to_record,
                    synced_indices,
                    synced_edits,
                    worker,
                )
            })
            .await;

            let (mut outcomes, baselines, synced_indices, synced_edits, worker) = match staged_step
            {
                Ok(tuple) => tuple,
                Err(_) => {
                    return calls
                        .iter()
                        .map(|_| ToolOutcome::Failed {
                            message: "Workspace edit batch stopped unexpectedly.".into(),
                            code: Some(ToolFailureCode::ScopeUnavailable),
                        })
                        .collect();
                }
            };
            // Persist every pre-edit baseline in one SQLite transaction before writing targets.
            if let Some(recorder) = &recorder
                && !baselines.is_empty()
            {
                recorder.record_batch(baselines).await;
            }
            if !synced_edits.is_empty() {
                let workspace = self.workspace.clone();
                let committed = tokio::task::spawn_blocking(move || {
                    let root = &workspace.root;
                    let results: Vec<_> = std::thread::scope(|scope| {
                        let handles: Vec<_> = synced_edits
                            .into_iter()
                            .map(|item| scope.spawn(move || item.commit_default(root)))
                            .collect();
                        handles
                            .into_iter()
                            .map(|h| h.join().unwrap_or(Err(Error::Conflict)))
                            .collect()
                    });
                    (results, worker)
                })
                .await;
                match committed {
                    Ok((results, _worker)) => {
                        for (idx, res) in synced_indices.into_iter().zip(results) {
                            outcomes[idx] = Some(match res {
                                Ok(result) => {
                                    if result["edit"] == "applied" {
                                        ToolOutcome::Applied { result }
                                    } else {
                                        ToolOutcome::Success { result }
                                    }
                                }
                                Err(err) => err.tool_failure(),
                            });
                        }
                    }
                    Err(_) => {
                        for idx in synced_indices {
                            outcomes[idx] = Some(ToolOutcome::Failed {
                                message: "Workspace edit commit stopped unexpectedly.".into(),
                                code: Some(ToolFailureCode::ScopeUnavailable),
                            });
                        }
                    }
                }
            } else {
                drop(worker);
            }
            outcomes
                .into_iter()
                .map(|slot| slot.expect("populated batch edit outcome"))
                .collect()
        }))
    }

    fn execute<'a>(
        &'a self,
        call: &'a ValidatedCall,
        cancellation: &'a CancellationToken,
    ) -> BoxFuture<'a, ToolOutcome> {
        self.execute_inner(call, cancellation, None)
    }

    fn execute_with_output<'a>(
        &'a self,
        call: &'a ValidatedCall,
        cancellation: &'a CancellationToken,
        on_output: Option<optimal_core::tools::ToolOutputSink<'a>>,
    ) -> BoxFuture<'a, ToolOutcome> {
        self.execute_inner(call, cancellation, on_output)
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
            {
                let mut state = self.mutation.lock().expect("workspace mutation state");
                state.last_deleted = None;
                state.command_output = output::History::default();
                state.finish_requested = true;
                if state.check_cleanup() {
                    return;
                }
            }
            // Bound the caller's wait, never the lifetime of the locks.
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(50)).await;
                if !self
                    .mutation
                    .lock()
                    .expect("workspace mutation state")
                    .finish_requested
                {
                    break;
                }
            }
        })
    }
}

impl WorkspaceRun {
    fn execute_inner<'a>(
        &'a self,
        call: &'a ValidatedCall,
        cancellation: &'a CancellationToken,
        on_output: Option<optimal_core::tools::ToolOutputSink<'a>>,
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
            let (output_tx, mut output_rx) = if on_output.is_some() {
                let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<(String, String)>();
                (Some(tx), Some(rx))
            } else {
                (None, None)
            };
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
                    if operation.needs_mutation_lease() {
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
                            Operation::Edit(path, ..)
                            | Operation::Create(path, _)
                            | Operation::Restore(path)
                            | Operation::Delete(path, ..)
                            | Operation::DeleteDirectory(path) => {
                                state.acquire_target(&sync_workspace.root, path)?
                            }
                            Operation::Batch(ops) => {
                                for op in ops {
                                    state.acquire_target(&sync_workspace.root, op.path())?
                                }
                            }
                            _ => {}
                        }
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
                    let sink_fn = |stdout: &str, stderr: &str| {
                        if let Some(tx) = &output_tx {
                            let _ = tx.send((stdout.to_owned(), stderr.to_owned()));
                        }
                    };
                    let sink: Option<optimal_core::tools::ToolOutputSink<'_>> =
                        output_tx.as_ref().map(|_| &sink_fn as _);
                    let (outcome, edit_baseline) = operation.run_with_baseline(
                        &sync_workspace,
                        &mutation,
                        capture_edit_baseline,
                        sink,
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
                let outcome = match outcome {
                    Err(Error::Cleanup(Some(job))) => {
                        Mutation::poison(&mutation, job);
                        Err(Error::Cleanup(None))
                    }
                    other => other,
                };
                // Dropping the async caller must not release the permit during cleanup.
                (outcome, own_baselines, worker)
            });

            if let (Some(sink), Some(rx)) = (on_output, output_rx.as_mut()) {
                while let Some((stdout, stderr)) = rx.recv().await {
                    sink(&stdout, &stderr);
                }
            }
            let blocking = blocking.await;

            let (result, pending, worker) = match blocking {
                Ok((outcome, pending, worker)) => (Ok(outcome), pending, Some(worker)),
                Err(join_err) => (Err(join_err), Vec::new(), None),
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
    use optimal_core::tools::SHELL_MODES;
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
            "Read up to 2000 lines of a UTF-8 file on a fixed local NTFS drive with a revision for edits. Serialized line entries have a 65536-byte budget per page, including JSON escaping and line metadata. By default a read returns a full page. start_line is one-based. byte_offset is a zero-based UTF-8 character boundary on that line after any BOM. fully_read covers this response only. If revision_changed is true, discard earlier pages. Continue with next_line and set byte_offset to next_byte_offset when present, or omit byte_offset for a new line.",
            &[
                ("path", Text, true),
                ("start_line", Integer, false),
                ("max_lines", Integer, false),
                ("byte_offset", Integer, false),
            ],
        ),
        (
            "list_files",
            "List a directory on a fixed local NTFS drive. Paths can be absolute or relative to the workspace. Set include_revisions for file revisions.",
            &[("path", Text, false), ("include_revisions", Boolean, false)],
        ),
        (
            "search",
            r"Search with a regular expression in content or filename mode (case-sensitive by default; use (?i) or case_sensitive: false for case-insensitive matching). Filename mode matches local file paths. Use \.md$ for Markdown files. By default search skips target, node_modules, .next, .venv, __pycache__, nested Git checkouts, and lockfiles; set include_excluded: true or include_lockfiles: true to inspect them. When coverage_complete is false, check exclusions and limits before inferring absence. Results default to 100 matches (max 1000 via max_matches).",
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
            "Use a revision from read_file to propose a precise edit. Review the diff, then use edit_file to apply it.",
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
            "Delete one empty local directory. Requires write permission and follows the write approval rules. Non-empty directories are rejected.",
            &[("path", Text, true)],
        ),
        (
            "batch_file_ops",
            "Apply multiple revision-checked file operations (write, edit, delete) in one call under a single approval, returning per-file results and updated revisions.",
            &[("operations", ObjectArray(BATCH_OP_FIELDS), true)],
        ),
        (
            "execute_command",
            "Run a live Windows command with the curated environment. Use command with cmd (default), powershell (Windows PowerShell) or pwsh (PowerShell 7 if installed). For other interpreters use shell=argv with program and args only. The working directory defaults to the workspace and accepts absolute and parent-relative paths. Changes affect real files immediately.",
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
            "git_status",
            "Show staged, unstaged and untracked file changes. Set path to limit the view to a local directory. Use list_files to find empty directories.",
            &[("path", Text, false)],
        ),
        (
            "git_diff",
            "Show staged and unstaged patches and untracked status. Use path for a local directory or file for one exact local file. If a directory result reaches the capture limit, request the relevant file directly.",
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
            "Manage persistent session-scoped background processes and ConPTY terminals that survive across tool calls and turns until stopped or session shutdown. Shell modes are cmd, powershell, pwsh (if installed), or argv. Actions: 'start' (command/shell/program/args, path?, pty?), 'list', 'logs' (session_id, stream?, offset?, max_bytes?, pattern?), 'write' (session_id, input, append_newline?), 'stop' (session_id), 'port_owner' (port).",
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
            "Send an HTTP/HTTPS request directly without shell quoting issues. Supports method, url, headers (JSON object string), inline body or local body_file, timeout_seconds, and max_bytes.",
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
