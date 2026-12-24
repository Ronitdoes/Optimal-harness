use super::*;
use crate::operations::StepOutcome;

fn edit_pool() -> Option<&'static rayon::ThreadPool> {
    static POOL: std::sync::OnceLock<Option<rayon::ThreadPool>> = std::sync::OnceLock::new();
    POOL.get_or_init(|| {
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(8)
            .clamp(2, 16);
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .ok()
    })
    .as_ref()
}

fn call_path_key(workspace: &WorkspaceInner, call: &ValidatedCall) -> Option<String> {
    let path_key = |value: Option<&Value>| {
        value
            .and_then(Value::as_str)
            .and_then(|raw| workspace.scoped(raw).ok())
            .map(|rel| rel.key(&workspace.root))
    };
    match call.name() {
        "edit_file" | "delete_file" | "delete_directory" => path_key(call.arguments().get("path")),
        "write_file" => {
            let args = call.arguments();
            let propose = args
                .get("propose")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if propose {
                None
            } else {
                path_key(args.get("path"))
            }
        }
        _ => None,
    }
}

fn mutation_path_keys(workspace: &WorkspaceInner, call: &ValidatedCall) -> Vec<String> {
    if call.name() == "batch_file_ops" {
        let mut keys = BTreeSet::new();
        for item in call
            .arguments()
            .get("operations")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(key) = item
                .get("path")
                .and_then(Value::as_str)
                .and_then(|raw| workspace.scoped(raw).ok())
                .map(|rel| rel.key(&workspace.root))
            {
                keys.insert(key);
            }
        }
        return keys.into_iter().collect();
    }
    call_path_key(workspace, call).into_iter().collect()
}

impl ToolRegistry for WorkspaceRun {
    fn project_instructions(
        &self,
        task: &[optimal_core::model::Message],
    ) -> optimal_core::model::BoxFuture<'static, Vec<optimal_core::tools::ProjectInstruction>> {
        let workspace = self.workspace.clone();
        let mut sorted: Vec<String> = crate::instructions::candidates(task).into_iter().collect();
        sorted.sort_by_key(|path| path.matches('/').count());
        let was_clean = workspace.agents_watch.poll_clean(workspace.root.identity);
        if was_clean
            && let Ok(cache) = workspace.agents_cache.lock()
            && let Some((cached_paths, cached_items)) = cache.as_ref()
            && *cached_paths == sorted
        {
            return Box::pin(std::future::ready(cached_items.clone()));
        }
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                if !was_clean {
                    workspace
                        .agents_watch
                        .start(workspace.root.identity, workspace.root.path());
                }
                let mut seen = BTreeSet::new();
                let mut items = Vec::new();
                for path in &sorted {
                    if !seen.insert(path.to_uppercase()) {
                        continue;
                    }
                    let Ok(rel) = workspace.scoped(path) else {
                        continue;
                    };
                    if rel.external()
                        || !workspace.allows(&rel)
                        || workspace.grant.protected_paths.iter().any(|protected| {
                            workspace.root.resolve(protected).is_ok_and(|rule| {
                                std::path::Path::new(path).ancestors().any(|parent| {
                                    parent
                                        .to_str()
                                        .is_some_and(|prefix| paths::same_name(prefix, rule.text()))
                                })
                            })
                        })
                    {
                        continue;
                    }
                    let Ok((parent, target)) = workspace.root.read_target(&rel) else {
                        continue;
                    };
                    let Some(name) = target.file_name() else {
                        continue;
                    };
                    let Ok((file, _)) = parent.open_child_file(&workspace.root, name, true) else {
                        continue;
                    };
                    let Ok(bytes) = paths::read(&file, crate::instructions::MAX_FILE_BYTES) else {
                        continue;
                    };
                    let Ok(text) = std::str::from_utf8(&bytes) else {
                        continue;
                    };
                    let text = text.trim_start_matches('\u{feff}').trim();
                    if text.is_empty() || text.contains('\0') {
                        continue;
                    }
                    items.push(optimal_core::tools::ProjectInstruction {
                        path: path.clone(),
                        text: text.to_owned(),
                    });
                }
                if workspace.agents_watch.poll_clean(workspace.root.identity)
                    && let Ok(mut cache) = workspace.agents_cache.lock()
                {
                    *cache = Some((sorted, items.clone()));
                }
                items
            })
            .await
            .unwrap_or_default()
        })
    }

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

    fn mutation_path_keys(&self, call: &ValidatedCall) -> Vec<String> {
        mutation_path_keys(&self.workspace, call)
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
                for (idx, call) in calls_owned.iter().enumerate() {
                    match Operation::parse(&workspace, call) {
                        Ok(Operation::Edit(path, revision, change)) => {
                            parsed_edits.push((idx, path, revision, change));
                        }
                        Ok(_) => outcomes[idx] = Some(Error::Invalid.tool_failure()),
                        Err(err) => outcomes[idx] = Some(err.tool_failure()),
                    }
                }
                let lock = crate::contention::wait(
                    &cancel,
                    Error::Cancelled,
                    |err| matches!(err, Error::Busy),
                    || {
                        mutation
                            .lock()
                            .expect("workspace mutation state")
                            .reserve_files(
                                &workspace.root,
                                parsed_edits.iter().map(|(_, path, _, _)| path),
                            )
                    },
                );
                if let Err(err) = lock {
                    let failure = match err {
                        Error::Cancelled => ToolOutcome::Interrupted { result: None },
                        error => error.tool_failure(),
                    };
                    for slot in &mut outcomes {
                        if slot.is_none() {
                            *slot = Some(failure.clone());
                        }
                    }
                    return (outcomes, Vec::new(), Vec::new(), Vec::new(), worker);
                }
                let root = &workspace.root;
                let edit_pool = edit_pool();
                let stage_one =
                    |(idx, path, revision, change): &(usize, Relative, &str, files::Change<'_>)| {
                        (
                            *idx,
                            path.text().to_owned(),
                            files::StagedEdit::prepare(
                                root, path, revision, *change, false, &cancel,
                            ),
                        )
                    };
                let staged_results: Vec<_> = match edit_pool {
                    Some(pool) if parsed_edits.len() > 1 => {
                        use rayon::prelude::*;
                        pool.install(|| parsed_edits.par_iter().map(stage_one).collect())
                    }
                    _ => parsed_edits.iter().map(stage_one).collect(),
                };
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
                let sync_results: Vec<_> = match edit_pool {
                    Some(pool) if ready.len() > 1 => {
                        use rayon::prelude::*;
                        pool.install(|| {
                            ready
                                .par_iter()
                                .map(|(_, item)| item.backup_handle().sync_all())
                                .collect()
                        })
                    }
                    _ => ready
                        .iter()
                        .map(|(_, item)| item.backup_handle().sync_all())
                        .collect(),
                };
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
            if let Some(recorder) = &recorder
                && !baselines.is_empty()
            {
                recorder.record_batch(baselines).await;
            }
            if !synced_edits.is_empty() {
                let workspace = self.workspace.clone();
                let committed = tokio::task::spawn_blocking(move || {
                    let root = &workspace.root;
                    let results: Vec<_> = match edit_pool() {
                        Some(pool) if synced_edits.len() > 1 => {
                            use rayon::prelude::*;
                            pool.install(|| {
                                synced_edits
                                    .into_par_iter()
                                    .map(|item| item.commit_default(root))
                                    .collect()
                            })
                        }
                        _ => synced_edits
                            .into_iter()
                            .map(|item| item.commit_default(root))
                            .collect(),
                    };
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
                let mut diagnostic = false;
                let outcome = (|| -> Result<StepOutcome> {
                    let operation = Operation::parse(&sync_workspace, &call)?;
                    check_cancel(&sync_cancel)?;
                    let mut capture_edit_baseline = false;
                    if operation.needs_mutation_lease() {
                        diagnostic = matches!(&operation, Operation::Shell(_, input, _) if input.diagnostic());
                        let mut state = crate::contention::wait(
                            &sync_cancel,
                            Error::Cancelled,
                            |err| matches!(err, Error::Busy),
                            || {
                                let mut state = mutation.lock().expect("workspace mutation state");
                                match &operation {
                                    Operation::Edit(path, ..)
                                    | Operation::Create(path, _)
                                    | Operation::Restore(path)
                                    | Operation::Delete(path, ..) => {
                                        state.reserve_files(&sync_workspace.root, [path])?;
                                    }
                                    Operation::Batch(ops) => {
                                        state.reserve_files(
                                            &sync_workspace.root,
                                            ops.iter().map(|op| op.path()),
                                        )?;
                                    }
                                    _ if diagnostic => {
                                        state.reserve_workspace(&sync_workspace.root, false)?
                                    }
                                    _ => state.acquire(&sync_workspace.root)?,
                                }
                                Ok(state)
                            },
                        )?;
                        check_cancel(&sync_cancel)?;
                        let mut pre_shell_manifest = None;
                        if !diagnostic && operation.is_host_shell() && !state.shell_ran {
                            drop(state);
                            pre_shell_manifest = checkpoints::capture_workspace_manifest(
                                &sync_workspace,
                                &sync_cancel,
                            )
                            .ok();
                            state = mutation.lock().expect("workspace mutation state");
                            check_cancel(&sync_cancel)?;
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
                            op if !diagnostic && op.is_host_shell() => {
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
                    let invalidates_instructions = matches!(
                        &operation,
                        Operation::Create(..)
                            | Operation::Restore(..)
                            | Operation::Edit(..)
                            | Operation::Delete(..)
                            | Operation::DeleteDirectory(..)
                            | Operation::Batch(..)
                            | Operation::Shell(..)
                    );
                    let result = operation.run_with_baseline(
                        &sync_workspace,
                        &mutation,
                        capture_edit_baseline,
                        sink,
                        &sync_cancel,
                    );
                    if invalidates_instructions
                        && let Ok(mut cache) = sync_workspace.agents_cache.lock()
                    {
                        *cache = None;
                    }
                    let (outcome, edit_baseline) = result?;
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
                if diagnostic {
                    let mut state = mutation.lock().expect("workspace mutation state");
                    if !state.poisoned && state.targets.is_empty() {
                        state.file_lease = None;
                    }
                }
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
