//! The headless agent service. Desktop windows communicate through local IPC.

mod backend;
#[cfg(windows)]
pub mod installation;
#[cfg(all(windows, feature = "desktop"))]
pub mod managed_process;
pub mod startup_log;
#[cfg(test)]
mod tests;
mod transport;

use crate::{
    agent::{Agent, ModelOutcome, RunError, RunEvent, RunInput, RunLimits, RunQueue, RunState},
    model::{FinishReason, Message, ModelError, Role},
    protocol::desktop::{
        self as wire, Activity, Frame, Preview, Request, SessionConfig, SessionKey, Start,
    },
    session::{SessionStore, sqlite::Database},
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::HashMap,
    fs::File,
    io,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicI64, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite},
    sync::{OwnedSemaphorePermit, Semaphore, oneshot},
    task::JoinSet,
    time,
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
pub use transport::{Client, Endpoint};

// Give the desktop and its bundled service a shared endpoint that supports session deletion.
pub const DEFAULT_INSTANCE: &str = "desktop-v2";
const MAX_ACTIVE_RUNS: usize = 4;

#[derive(Clone)]
pub struct Service {
    database: Database,
    demo: bool,
    live: Arc<Mutex<Live>>,
    // The lifecycle lock also lets overlapping branches share the process lease.
    session_changes: Arc<tokio::sync::Mutex<Weak<File>>>,
    runs: TaskTracker,
    run_slots: Arc<Semaphore>,
    stop_requested: CancellationToken,
}

#[derive(Default)]
struct Live {
    branches: HashMap<SessionKey, LiveBranch>,
    stopping: bool,
}

#[derive(Default)]
struct LiveBranch {
    activity: Activity,
    preview: Option<Preview>,
    controls: Option<Controls>,
}

struct Controls {
    cancellation: CancellationToken,
    input: RunInput,
}

struct RunJob {
    key: SessionKey,
    lease: Arc<File>,
    configuration: SessionConfig,
    input: Start,
    planning: bool,
    queue: RunQueue,
    cancellation: CancellationToken,
    accepted: Option<oneshot::Sender<std::result::Result<(), String>>>,
    terminal_state: Option<RunState>,
    _slot: OwnedSemaphorePermit,
}

impl Service {
    pub async fn new(database: Database, demo: bool) -> Result<Self> {
        database.recover().await?;
        Ok(Self {
            database,
            demo,
            live: Arc::default(),
            session_changes: Arc::default(),
            runs: TaskTracker::new(),
            run_slots: Arc::new(Semaphore::new(MAX_ACTIVE_RUNS)),
            stop_requested: CancellationToken::new(),
        })
    }

    pub async fn serve(&self, endpoint: Endpoint, shutdown: CancellationToken) -> Result<()> {
        self.serve_with_ready(endpoint, shutdown, || {}).await
    }

    pub async fn serve_with_ready(
        &self,
        endpoint: Endpoint,
        shutdown: CancellationToken,
        ready: impl FnOnce(),
    ) -> Result<()> {
        let mut listener = endpoint.bind()?;
        ready();
        let limit = Arc::new(Semaphore::new(64));
        let mut peers = JoinSet::new();
        let result = loop {
            tokio::select! {
                () = shutdown.cancelled() => break Ok(()),
                () = self.stop_requested.cancelled() => break Ok(()),
                Some(_) = peers.join_next(), if !peers.is_empty() => (),
                incoming = listener.accept() => {
                    let peer = match incoming {
                        Ok(peer) => peer,
                        Err(error) => break Err(error.into()),
                    };
                    let Ok(permit) = limit.clone().try_acquire_owned() else { continue };
                    let service = self.clone();
                    peers.spawn(async move {
                        let _permit = permit;
                        let _ = service.connection(peer).await;
                    });
                }
            }
        };
        peers.shutdown().await;
        {
            let mut live = self.live.lock().expect("service live state");
            live.stopping = true;
            for branch in live.branches.values() {
                if let Some(controls) = &branch.controls {
                    if branch.activity.state == Some(RunState::WaitingForUser) {
                        controls.input.suspend.cancel();
                    } else {
                        controls.cancellation.cancel();
                    }
                }
            }
        }
        self.runs.close();
        self.runs.wait().await;
        result
    }

    async fn connection<S>(&self, mut stream: S) -> io::Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let mut negotiated = false;
        let request = loop {
            let read = time::timeout(Duration::from_secs(6), wire::read::<Request>(&mut stream))
                .await
                .map_err(|_| {
                    io::Error::new(io::ErrorKind::TimedOut, "IPC request did not arrive")
                })?;
            match read.and_then(wire::version) {
                Ok(Request::Handshake) if !negotiated => {
                    wire::write(
                        &mut stream,
                        Frame::Protocol {
                            revision: wire::REVISION,
                        },
                    )
                    .await?;
                    negotiated = true;
                }
                Ok(Request::Handshake) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "duplicate IPC handshake",
                    ));
                }
                Ok(request) => break request,
                Err(error) if error.kind() != io::ErrorKind::InvalidData => return Err(error),
                Err(error) => {
                    return wire::write(
                        &mut stream,
                        Frame::Error {
                            message: error.to_string(),
                        },
                    )
                    .await;
                }
            }
        };
        let request = match request {
            Request::Shutdown => {
                let answer = self.prepare_shutdown().await;
                let stopping = answer.is_ok();
                let reply = wire::write(
                    &mut stream,
                    answer.unwrap_or_else(|error| Frame::Error {
                        message: error.to_string(),
                    }),
                )
                .await;
                if stopping {
                    self.stop_requested.cancel();
                }
                return reply;
            }
            Request::Subscribe { key, after } => {
                return self.feed(&mut stream, key, after, None).await;
            }
            Request::SubscribeWindow {
                key,
                after,
                around,
                limit,
            } => {
                return self
                    .feed(&mut stream, key, after.unwrap_or(-1), Some((around, limit)))
                    .await;
            }
            request => request,
        };
        let answer = self
            .request(request)
            .await
            .unwrap_or_else(|error| Frame::Error {
                message: error.to_string(),
            });
        wire::write(&mut stream, answer).await
    }

    async fn request(&self, request: Request) -> Result<Frame> {
        match request {
            Request::List => {
                let mut entries = self.database.navigation().await?;
                let live = self.live.lock().expect("service live state");
                for entry in &mut entries {
                    if live
                        .branches
                        .get(&entry.key)
                        .is_some_and(|branch| branch.activity.active || branch.controls.is_some())
                    {
                        entry.active = true;
                    }
                }
                return Ok(Frame::Sessions { entries });
            }
            Request::History { key, cursor, limit } => {
                return Ok(match self.database.history(key, cursor, limit).await? {
                    Some(page) => Frame::HistoryPage { page },
                    None => Frame::SessionUnavailable,
                });
            }
            Request::HistoryDetail {
                key,
                sequence,
                event_id,
            } => {
                return Ok(
                    match self
                        .database
                        .history_detail(key, sequence, event_id)
                        .await?
                    {
                        Some(item) => Frame::HistoryDetail { item },
                        None => Frame::SessionUnavailable,
                    },
                );
            }
            Request::Configure {
                session,
                mut configuration,
            } => {
                backend::validate(&mut configuration, self.demo, self.database.path()).await?;
                self.database.configure(&session, configuration).await?;
            }
            Request::DeleteSession { session } => {
                let mut change = self.session_changes.lock().await;
                {
                    let live = self.live.lock().expect("service live state");
                    ensure!(
                        !live.branches.iter().any(|(key, branch)| {
                            key.session == session && branch.controls.is_some()
                        }),
                        "Stop this chat's run before deleting it."
                    );
                }
                let lease = self.database.share_execution(&mut change).await?;
                self.database
                    .delete_session_with_lease(&session, lease)
                    .await?;
                self.live
                    .lock()
                    .expect("service live state")
                    .branches
                    .retain(|key, _| key.session != session);
            }
            Request::Start { key, input } => self.start(key, input).await?,
            Request::ResumeQuestionRun { key, run_id } => {
                self.start_job(key, Start::Continue, Some(run_id)).await?;
            }
            Request::Stop { key } => {
                let cancellation = self
                    .live
                    .lock()
                    .expect("service live state")
                    .controls(&key)
                    .ok()
                    .map(|control| control.cancellation.clone());
                if let Some(cancellation) = cancellation {
                    cancellation.cancel();
                } else {
                    let mut change = self.session_changes.lock().await;
                    let _lease = self.database.share_execution(&mut change).await?;
                    #[cfg(all(windows, feature = "workspace"))]
                    let planning = self
                        .database
                        .waiting_question_run(&key)
                        .await?
                        .is_some_and(|(_, spec)| spec.scope["question_plan_mode"] == true);
                    #[cfg(all(windows, feature = "workspace"))]
                    let configuration = if planning {
                        None
                    } else {
                        Some(self.database.configuration(&key).await?)
                    };
                    let run_id = self.database.cancel_waiting_question_run(&key).await?;
                    #[cfg(all(windows, feature = "workspace"))]
                    if let Some(configuration) = configuration
                        && let Ok((_, Some(tracker))) = backend::tools_with_tracker(
                            &configuration,
                            self.database.path(),
                            None,
                            true,
                        )
                        .await
                    {
                        self.finalize_edits(
                            &tracker,
                            &configuration,
                            run_id,
                            Some("cancelled"),
                            true,
                        )
                            .await;
                    }
                    #[cfg(not(all(windows, feature = "workspace")))]
                    let _ = run_id;
                }
            }
            Request::AnswerQuestions { key, id, answers } => {
                let mut change = self.session_changes.lock().await;
                ensure!(
                    !self.live.lock().expect("service live state").stopping,
                    "The Optimal service is shutting down."
                );
                let lease = self.database.share_execution(&mut change).await?;
                let (card, dormant) = self
                    .database
                    .answer_question(&key.session, &key.branch, id, answers)
                    .await?;
                drop(change);
                let resume_error = if dormant {
                    match self
                        .start_job(key.clone(), Start::Continue, Some(card.run_id))
                        .await
                    {
                        Ok(()) => None,
                        Err(_)
                            if self
                                .live
                                .lock()
                                .expect("service live state")
                                .controls(&key)
                                .is_ok() =>
                        {
                            None
                        }
                        Err(error) => {
                            Some(format!("Answers saved. Could not resume the run: {error}"))
                        }
                    }
                } else {
                    None
                };
                drop(lease);
                return Ok(Frame::QuestionAnswered { card, resume_error });
            }
            Request::Steer { key, text } => {
                check_prompt(&text)?;
                ensure!(
                    !wire::parse_prompt_directives(&text).plan,
                    "Finish or stop the active run before sending a planning prompt."
                );
                let live = self.live.lock().expect("service live state");
                ensure!(
                    !live
                        .branches
                        .get(&key)
                        .is_some_and(|b| b.activity.state == Some(RunState::WaitingForUser)),
                    "Answer the pending questions before sending another message."
                );
                live.controls(&key)?
                    .input
                    .steering
                    .try_send(text)
                    .context("the steering queue is unavailable")?;
            }
            Request::Resolve { id, decision } => {
                return Ok(Frame::Decision {
                    id,
                    recorded: self.database.resolve(id, decision).await?,
                });
            }
            Request::Fork { key, branch } => {
                self.database
                    .fork(&key.session, &key.branch, &branch)
                    .await?
            }
            Request::Settings { load_models } => {
                return backend::settings(
                    self.demo,
                    load_models,
                    crate::providers::DEFAULT_PROVIDER,
                )
                .await;
            }
            Request::ProviderSettings { provider } => {
                return backend::settings(self.demo, true, &provider).await;
            }
            Request::RunProviderOperation {
                provider,
                model,
                operation,
                options,
                input,
                output,
            } => {
                ensure!(
                    !self.demo,
                    "provider operations are unavailable in offline mode"
                );
                if operation == crate::providers::Operation::Video
                    && let Some(job) = options["job_id"].as_str()
                    && let Some(original) = self
                        .database
                        .provider_job_model(provider.clone(), job.into())
                        .await?
                {
                    ensure!(
                        model == original,
                        "the provider job belongs to a different model"
                    );
                }
                let result = crate::providers::run_operation(
                    &provider,
                    &model,
                    operation,
                    options,
                    input.as_deref(),
                    output.as_deref(),
                )
                .await?;
                if let crate::providers::OperationResult::Job { job } = &result {
                    self.database.record_provider_job(job.clone()).await?;
                }
                if operation != crate::providers::Operation::Realtime
                    && let crate::providers::OperationResult::Data { data } = &result
                {
                    let bytes = serde_json::to_vec(data)?;
                    if bytes.len() > 1024 * 1024 {
                        let length = bytes.len();
                        let digest = self.database.store_artifact(bytes).await?;
                        return Ok(Frame::ProviderOperation {
                            result: crate::providers::OperationResult::Artifact {
                                digest,
                                bytes: length,
                            },
                        });
                    }
                }
                return Ok(Frame::ProviderOperation { result });
            }
            Request::ProviderJobs => {
                return Ok(Frame::ProviderJobs {
                    jobs: self.database.provider_jobs().await?,
                });
            }
            Request::Artifact { digest } => {
                ensure!(
                    digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()),
                    "invalid artifact digest"
                );
                let bytes = self
                    .database
                    .artifact(&digest)
                    .await?
                    .context("the artifact was not found")?;
                ensure!(
                    bytes.len() <= 512 * 1024,
                    "the artifact exceeds the desktop size limit"
                );
                return Ok(Frame::Artifact {
                    text: String::from_utf8_lossy(&bytes).into(),
                });
            }
            Request::ExportArtifact { digest, output } => {
                ensure!(
                    digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()),
                    "invalid artifact digest"
                );
                let bytes = self
                    .database
                    .artifact(&digest)
                    .await?
                    .context("the artifact was not found")?;
                let result = crate::providers::write_output(&output, &bytes).await?;
                return Ok(Frame::ProviderOperation { result });
            }
            Request::WorkspaceDirectory { key, path } => {
                let config = self.database.configuration(&key).await?;
                return backend::workspace_view(&config, self.database.path(), path, None).await;
            }
            Request::WorkspaceFile {
                key,
                path,
                start_line,
            } => {
                let config = self.database.configuration(&key).await?;
                return backend::workspace_view(
                    &config,
                    self.database.path(),
                    path,
                    Some(start_line),
                )
                .await;
            }
            Request::UndoPreview { key, run_id } => {
                let busy = {
                    let live = self.live.lock().expect("service live state");
                    live.branches
                        .values()
                        .any(|branch| branch.controls.is_some())
                };
                ensure!(
                    !busy,
                    "Finish or stop active agent runs before previewing an undo."
                );
                let plan = self.database.load_run_undo_plan(key, run_id).await?;
                let mut conflicts = plan.chain_conflicts;
                let disk_conflicts =
                    backend::preview_undo_run(&plan.config, self.database.path(), &plan.items)
                        .await?;
                for conflict in disk_conflicts {
                    if !conflicts
                        .iter()
                        .any(|existing| existing.path == conflict.path)
                    {
                        conflicts.push(conflict);
                    }
                }
                let files = plan
                    .items
                    .into_iter()
                    .map(|item| wire::UndoFileAction {
                        path: item.path,
                        old_path: item.old_path,
                        action: item.action,
                        added: item.added,
                        removed: item.removed,
                        snapshot_omitted: item.snapshot_omitted,
                    })
                    .collect();
                return Ok(Frame::UndoPreview {
                    preview: wire::UndoPreview {
                        target_run_id: plan.target_run_id,
                        turns: plan.turns,
                        files,
                        conflicts,
                    },
                });
            }
            Request::UndoRun { key, run_id } => {
                {
                    let live = self.live.lock().expect("service live state");
                    ensure!(
                        live.branches
                            .values()
                            .all(|branch| branch.controls.is_none()),
                        "Stop the active run before undoing workspace changes."
                    );
                }
                let plan = self
                    .database
                    .load_run_undo_plan(key.clone(), run_id)
                    .await?;
                if let Some(first) = plan.chain_conflicts.first() {
                    anyhow::bail!("Cannot undo '{}': {}", first.path, first.reason);
                }
                backend::undo_run(&plan.config, self.database.path(), &plan.items).await?;
                self.database
                    .record_run_undone(key, plan.reverted_run_ids.clone())
                    .await?;
                return Ok(Frame::RunUndone {
                    run_id,
                    reverted_run_ids: plan.reverted_run_ids,
                });
            }
            Request::ResolvePlan {
                key,
                plan_id,
                action,
            } => {
                ensure!(
                    self.database.waiting_question_run(&key).await?.is_none(),
                    "Finish or cancel the suspended questions before updating this plan."
                );
                {
                    let live = self.live.lock().expect("service live state");
                    ensure!(!live.stopping, "The Optimal service is shutting down.");
                    ensure!(
                        live.branches
                            .get(&key)
                            .is_none_or(|branch| branch.controls.is_none()),
                        "Finish or stop the active run before updating this plan."
                    );
                }
                if matches!(
                    action,
                    crate::planning::PlanAction::Approve
                        | crate::planning::PlanAction::RequestRevision { .. }
                ) {
                    ensure!(
                        self.run_slots.available_permits() > 0,
                        "The service has four active runs. Retry when a run finishes."
                    );
                }
                let updated = self
                    .database
                    .resolve_plan(key.clone(), plan_id.clone(), action.clone())
                    .await?;
                match action {
                    crate::planning::PlanAction::Approve => {
                        self.start(key, Start::ExecutePlan { plan_id }).await?;
                    }
                    crate::planning::PlanAction::RequestRevision { feedback } => {
                        let revision_prompt = format!(
                            "Revise the implementation plan `{}` based on this feedback:\n\n{}",
                            updated.title,
                            feedback.trim()
                        );
                        self.start(
                            key,
                            Start::Plan {
                                text: revision_prompt,
                            },
                        )
                        .await?;
                    }
                    crate::planning::PlanAction::Reject { .. } => {}
                }
            }
            Request::Handshake
            | Request::Subscribe { .. }
            | Request::SubscribeWindow { .. }
            | Request::Shutdown => {
                unreachable!("this request is handled by the connection")
            }
        }
        Ok(Frame::Accepted)
    }

    async fn prepare_shutdown(&self) -> Result<Frame> {
        let _change = self.session_changes.lock().await;
        let mut live = self.live.lock().expect("service live state");
        ensure!(
            live.branches
                .values()
                .all(|branch| branch.controls.is_none()
                    || branch.activity.state == Some(RunState::WaitingForUser)),
            "The service has active runs. Finish or stop them before shutting down."
        );
        live.stopping = true;
        for branch in live.branches.values() {
            if let Some(controls) = &branch.controls {
                controls.input.suspend.cancel();
            }
        }
        Ok(Frame::Accepted)
    }

    async fn start(&self, key: SessionKey, input: Start) -> Result<()> {
        self.start_job(key, input, None).await
    }

    async fn start_job(
        &self,
        key: SessionKey,
        mut input: Start,
        expected_question_run: Option<i64>,
    ) -> Result<()> {
        match &mut input {
            Start::Prompt { text } => {
                let directives = wire::parse_prompt_directives(text);
                if directives.plan {
                    check_prompt(&directives.text)?;
                    input = Start::Plan {
                        text: directives.text,
                    };
                } else {
                    check_prompt(text)?;
                }
            }
            Start::Plan { text } => {
                let directives = wire::parse_prompt_directives(text);
                *text = directives.text;
                check_prompt(text)?;
            }
            Start::Attached { prompt, plan } => {
                let directives = wire::parse_prompt_directives(&prompt.text);
                if directives.plan {
                    prompt.text = directives.text;
                    *plan = true;
                }
                prompt.validate()?;
            }
            Start::ExecutePlan { plan_id } => {
                ensure!(!plan_id.trim().is_empty(), "a plan ID is required");
            }
            Start::Continue | Start::Retry => {}
        }
        let mut change = self.session_changes.lock().await;
        {
            let live = self.live.lock().expect("service live state");
            ensure!(!live.stopping, "The Optimal service is shutting down.");
            ensure!(
                live.branches
                    .get(&key)
                    .is_none_or(|branch| branch.controls.is_none()),
                "this branch already has an active run"
            );
        }
        let slot = self.run_slots.clone().try_acquire_owned().map_err(|_| {
            anyhow::anyhow!("The service has four active runs. Retry when a run finishes.")
        })?;
        let configuration = self.database.configuration(&key).await?;
        let lease = self.database.share_execution(&mut change).await?;
        let waiting = self.database.waiting_question_run(&key).await?;
        if let Some(run_id) = expected_question_run {
            ensure!(
                waiting
                    .as_ref()
                    .is_some_and(|(waiting_id, _)| *waiting_id == run_id),
                "This question run is no longer waiting to resume."
            );
        }
        if waiting.is_some() {
            ensure!(
                matches!(input, Start::Continue),
                "Answer or cancel the suspended questions before starting another run."
            );
        }
        let planning = match &input {
            Start::Plan { .. } | Start::Attached { plan: true, .. } => true,
            Start::Continue | Start::Retry => self
                .database
                .latest_run_spec(&key)
                .await?
                .is_some_and(|spec| spec.scope["question_plan_mode"] == true),
            _ => false,
        };
        let cancellation = CancellationToken::new();
        let (controls, queue) = RunQueue::new();
        {
            let mut live = self.live.lock().expect("service live state");
            let branch = live.branches.entry(key.clone()).or_default();
            *branch = LiveBranch {
                activity: Activity {
                    active: true,
                    planning,
                    state: Some(RunState::Idle),
                    status: None,
                    active_tools: Vec::new(),
                },
                preview: None,
                controls: Some(Controls {
                    cancellation: cancellation.clone(),
                    input: controls,
                }),
            };
        }
        drop(change);
        let (accepted, response) = oneshot::channel();
        let service = self.clone();
        let mut job = RunJob {
            key,
            lease,
            configuration,
            input,
            planning,
            queue,
            cancellation,
            accepted: Some(accepted),
            terminal_state: None,
            _slot: slot,
        };
        self.runs.spawn(async move {
            let result = service.run(&mut job).await;
            let _change = service.session_changes.lock().await;
            let mut live = service.live.lock().expect("service live state");
            let live = live.branches.get_mut(&job.key).expect("active branch");
            live.controls = None;
            live.preview = None;
            live.activity.active = false;
            live.activity.active_tools.clear();
            if let Some(state) = job.terminal_state {
                live.activity.state = Some(state);
            }
            if let Err(error) = result {
                if live.activity.state == Some(RunState::Idle) {
                    live.activity.state = Some(if job.cancellation.is_cancelled() {
                        RunState::Cancelled
                    } else {
                        RunState::Failed
                    });
                }
                if let Some(accepted) = job.accepted.take() {
                    let _ = accepted.send(Err(error.to_string()));
                }
                live.activity.status = Some(error.to_string());
            }
            drop(job);
        });
        response
            .await
            .context("the service stopped before accepting the run")?
            .map_err(anyhow::Error::msg)
    }

    async fn run(&self, job: &mut RunJob) -> Result<()> {
        let RunJob {
            key,
            lease,
            configuration: config,
            input,
            planning,
            queue,
            cancellation,
            accepted,
            terminal_state,
            ..
        } = job;
        let planning = *planning;
        let may_have_prior_baselines = matches!(input, Start::Continue | Start::Retry);
        let provider = tokio::select! {
            () = cancellation.cancelled() => bail!("run cancelled"),
            provider = backend::provider(self.demo, &config.provider, &config.model) => provider?,
        };
        let capabilities = provider
            .capabilities(&config.model)
            .context("the configured model is unavailable")?;
        if let Start::Attached { prompt, .. } = &input {
            ensure!(
                capabilities.accepts_images()
                    || !prompt.attachments.iter().any(|attachment| {
                        matches!(attachment.content, wire::AttachmentContent::Image(_))
                    }),
                "The selected model does not accept images. Choose an image-capable model or remove the images."
            );
        }
        let run_id_slot = Arc::new(AtomicI64::new(0));
        #[cfg(all(windows, feature = "workspace"))]
        let recorder = Some(Arc::new(ServiceBaselineRecorder {
            database: self.database.clone(),
            run_id: Arc::clone(&run_id_slot),
        }) as Arc<dyn crate::workspace::BaselineRecorder>);
        #[cfg(not(all(windows, feature = "workspace")))]
        let recorder = None;
        let execute_plan = match &input {
            Start::ExecutePlan { plan_id } => {
                let plan = self
                    .database
                    .load_plan(key.clone(), plan_id.clone())
                    .await?;
                ensure!(
                    plan.status == crate::planning::PlanStatus::ProceededWith,
                    "Approve this plan before starting implementation."
                );
                Some(plan)
            }
            Start::Continue => {
                if let Some(plan_id) = self.database.suspended_plan_id(key.clone()).await? {
                    Some(self.database.load_plan(key.clone(), plan_id).await?)
                } else {
                    None
                }
            }
            _ => None,
        };
        let (tools, tracker) =
            backend::tools_with_tracker(config, self.database.path(), recorder, planning).await?;
        let tools = if planning {
            tools
        } else {
            backend::with_media_tools(tools, config, self.database.clone(), self.demo)?
        };
        let tools = backend::with_harness_tools(tools, planning);
        let mut store = self
            .database
            .attach_service(&key.session, &key.branch, Arc::clone(lease))
            .await?
            .with_previews()
            .with_run_observer(run_id_slot)
            .with_plan(execute_plan.as_ref().map(|plan| plan.id.clone()));
        let prompt = match input {
            Start::Prompt { text } => Some(Message::text(Role::User, std::mem::take(text))),
            Start::Plan { text } => {
                let mut msg = Message::text(Role::User, std::mem::take(text));
                msg.metadata.plan = true;
                Some(msg)
            }
            Start::Attached { prompt, plan } => {
                let mut msg = prompt.message();
                msg.metadata.plan = *plan;
                Some(msg)
            }
            Start::ExecutePlan { .. } => {
                let plan = execute_plan.as_ref().expect("loaded approved plan");
                let mut msg = Message::text(
                    Role::User,
                    format!(
                        "Proceed with the approved implementation plan: {}",
                        plan.title
                    ),
                );
                msg.metadata.hidden = true;
                Some(msg)
            }
            Start::Continue => None,
            Start::Retry
                if store
                    .history()
                    .last()
                    .is_some_and(|message| matches!(message.role, Role::User | Role::Tool)) =>
            {
                None
            }
            Start::Retry => Some(
                store
                    .history()
                    .iter()
                    .rev()
                    .find(|message| message.role == Role::User)
                    .cloned()
                    .context("there is no previous prompt to retry")?,
            ),
        };
        let guidance = if planning {
            concat!(
                "You are in read-only plan mode. Use the available inspection tools to understand ",
                "the task and relevant workspace files. Ask for clarification if needed. ",
                "Use `manage_tasks` to track investigation steps while exploring. ",
                "When ready, call `submit_plan` with a concise `title` and the complete Markdown `content` ",
                "of the implementation plan (including verification steps). ",
                "After `submit_plan` succeeds, write only a brief summary sentence instead of repeating the full plan in Markdown. ",
                "If inspect_command is offered, use it for offline checks in a read-only copy of a narrow directory. ",
                "Commands that need to write build outputs or use the network must be run later. ",
                "Do not implement the plan or claim that changes were made."
            )
        } else {
            concat!(
                "Write one short, user-facing sentence before each tool batch. After reviewing ",
                "the results, share one short sentence about what you found. If another batch ",
                "is needed, you may combine the finding and next step in the same sentence. ",
                "Only share discoveries, blockers, or meaningful next steps. Skip narration of routine reads. ",
                "For multi-step tasks, use `manage_tasks` to create a structured task list and update task statuses (`in_progress`, `completed`, `failed`, `skipped`) as you work. Before writing your final answer, move every remaining task to a terminal status (completed, failed, or skipped) instead of leaving it in_progress (mark obsolete tasks skipped). A text-only response ends the run. If you announce a next action, include the corresponding tool call in the same response; never send an announcement-only message as a substitute for the tool call. ",
                "Group independent tool calls in one batch. Use only tools offered on the current request. ",
                "For workspace surveys, use filename search when available. If it is truncated, narrow its path ",
                "or use the available listing and reading tools. For edits, use revision-checked tools. ",
                "Stop on file_in_use or recovery_required and report the blocker. ",
                "Never delete and recreate a file to apply an edit. Reuse earlier ",
                "results and answer once you have enough evidence."
            )
        };
        let mut instructions = vec![Message::text(Role::System, guidance)];
        instructions.push(Message::text(Role::System, concat!(
            "Investigate first. Use ask_user for material ambiguity, consequential architectural or product decisions, ",
            "or essential information unavailable from the workspace. Batch related questions, offer meaningful ",
            "choices and recommend one when appropriate. Use safe defaults for minor choices. ",
            "Do not ask for information the user already supplied or that inspection can reveal. ",
            "Questions do not replace permission checks or implementation plan approval."
        )));
        if let Some(plan) = &execute_plan {
            instructions.push(Message::text(
                Role::System,
                format!(
                    "The user approved the following implementation plan:\n\n# {}\n\n{}\n\n\
                     Immediately create an execution task list using `manage_tasks` (`action: \"create\"`) \
                     reflecting the plan steps, mark the first task `in_progress`, and execute the plan \
                     step by step while keeping task statuses updated in real time. Before writing your final answer, close every remaining task with a terminal status: completed, failed, or skipped. A text-only response ends the run. If you announce a next action, include the corresponding tool call in the same response; never send an announcement-only message as a substitute for the tool call.",
                    plan.title, plan.content
                ),
            ));
        }
        if !planning {
            let shell = capabilities.supports_tools
                && tools
                    .definitions()
                    .iter()
                    .any(|tool| tool.name == "execute_command");
            let shell_guidance = if shell {
                "Ordinary shell commands run on Windows with access to live files. Check copy_status before running an isolated subprocess in a large workspace. Use apply_patch to test a proposal in a copy when both tools are offered."
            } else {
                "Shell commands and tests are unavailable. Continue with the available tools and report any checks you could not run."
            };
            instructions.push(Message::text(Role::System, shell_guidance));
        }
        let agent = Agent {
            provider: provider.as_ref(),
            model: &config.model,
            tools: tools.as_ref(),
            policy: tools.as_ref(),
            instructions: &instructions,
            limits: RunLimits {
                tokens: config.tokens.clone(),
                reasoning: config.reasoning,
                expect_plan_submission: planning,
                expect_task_list: execute_plan.is_some(),
                ..RunLimits::default()
            },
        };
        let result = agent
            .run_message(&mut store, queue, prompt, cancellation, |event| {
                let mut live = self.live.lock().expect("service live state");
                let live = live.branches.get_mut(key).expect("active branch");
                match event {
                    RunEvent::State(state) => {
                        if !is_terminal_run_state(state) {
                            live.activity.state = Some(state);
                        }
                        if state != RunState::ExecutingTools {
                            live.activity.active_tools.clear();
                        }
                        if state == RunState::WaitingForUser {
                            live.preview = None;
                        }
                        // Preparing context follows the durable user message.
                        // A suspended tool batch is already durable at validation.
                        if matches!(
                            state,
                            RunState::PreparingContext | RunState::ValidatingTools
                        ) && let Some(accepted) = accepted.take()
                        {
                            let _ = accepted.send(Ok(()));
                        }
                    }
                    RunEvent::ToolStarted { call } => {
                        let id = call.id().to_owned();
                        if !live.activity.active_tools.iter().any(|tool| tool.id == id) {
                            live.activity.active_tools.push(wire::LiveToolCall {
                                id,
                                name: call.name().to_owned(),
                                arguments: serde_json::to_string(call.arguments())
                                    .unwrap_or_default(),
                            });
                        }
                    }
                    RunEvent::ToolFinished { call_id } => {
                        live.activity.active_tools.retain(|tool| tool.id != call_id);
                    }
                    RunEvent::PreviewStarted { id } => {
                        live.preview = Some(Preview {
                            id,
                            text: String::new(),
                            reasoning: String::new(),
                            plan_draft: None,
                            next_offset: 0,
                        })
                    }
                    RunEvent::PlanDrafting { title } => {
                        if let Some(preview) = &mut live.preview {
                            preview.plan_draft = Some(wire::PlanDraft {
                                title: title.map(str::to_owned),
                            });
                        }
                    }
                    RunEvent::PlanUpdated(_) => {
                        if let Some(preview) = &mut live.preview {
                            preview.plan_draft = None;
                        }
                    }
                    RunEvent::TextDelta(text) => {
                        if let Some(preview) = &mut live.preview {
                            preview.text.push_str(text);
                            preview.next_offset = preview.text.len();
                        }
                    }
                    RunEvent::ReasoningDelta(text) => {
                        if let Some(preview) = &mut live.preview {
                            preview.reasoning.push_str(text);
                        }
                    }
                    RunEvent::ModelEnded(ModelOutcome::Finished(FinishReason::ToolCalls))
                        if live.preview.as_ref().is_some_and(|preview| {
                            preview.text.is_empty()
                                && preview.reasoning.is_empty()
                                && preview.plan_draft.is_none()
                        }) =>
                    {
                        live.preview = None;
                    }
                    RunEvent::ModelEnded(
                        ModelOutcome::Failed(_)
                        | ModelOutcome::Finished(
                            FinishReason::Length
                            | FinishReason::ContentFilter
                            | FinishReason::Unknown(_),
                        ),
                    )
                    | RunEvent::FinalMessage(_) => live.preview = None,
                    _ => (),
                }
            })
            .await;
        #[cfg(all(windows, feature = "workspace"))]
        if !planning && let (Some(tracker), Some(run_id)) = (tracker, store.last_run_id()) {
            let execution_status = match &result.result {
                Ok(()) => "completed",
                Err(RunError::Cancelled) => "cancelled",
                Err(RunError::Model(ModelError::Interrupted)) => "interrupted",
                Err(RunError::Truncated) => "truncated",
                Err(RunError::Limit(_)) => "limit_reached",
                Err(_) => "failed",
            };
            let terminal = (result.state != RunState::WaitingForUser).then_some(execution_status);
            self.finalize_edits(&tracker, config, run_id, terminal, may_have_prior_baselines)
                .await;
        }
        #[cfg(not(all(windows, feature = "workspace")))]
        let _ = (tracker, store.last_run_id(), may_have_prior_baselines);
        *terminal_state = Some(result.state);
        if result.state == RunState::WaitingForUser {
            return Ok(());
        }
        result.result?;
        Ok(())
    }

    #[cfg(all(windows, feature = "workspace"))]
    async fn finalize_edits(
        &self,
        tracker: &backend::Tracker,
        config: &SessionConfig,
        run_id: i64,
        terminal: Option<&str>,
        may_have_prior_baselines: bool,
    ) {
        if !may_have_prior_baselines && !tracker.has_pending_work() {
            return;
        }
        let prior = self
            .database
            .load_run_baselines(run_id)
            .await
            .unwrap_or_default();
        let finalize_cancel = CancellationToken::new();
        if let Ok(Some(edits)) = tracker.finalize(prior, &finalize_cancel).await {
            for (path, baseline) in edits.discovered_baselines {
                let _ = self
                    .database
                    .record_run_baseline(run_id, path, baseline)
                    .await;
            }
            let Some(execution_status) = terminal else {
                return;
            };
            let summary = crate::presentation::diff::RunEditSummary {
                run_id,
                files: edits.files,
                total_added: edits.total_added,
                total_removed: edits.total_removed,
                diff_artifact: String::new(),
                undone: false,
                status: Some(execution_status.to_owned()),
                workspace: (!config.workspace.is_empty()).then(|| config.workspace.clone()),
            };
            let _ = self
                .database
                .record_run_summary(run_id, summary, edits.combined_diff)
                .await;
        }
    }

    fn snapshot(&self, key: &SessionKey) -> (Activity, Option<Preview>) {
        let live = self.live.lock().expect("service live state");
        if let Some(live) = live.branches.get(key) {
            (live.activity.clone(), live.preview.clone())
        } else {
            (Activity::default(), None)
        }
    }

    async fn feed<S>(
        &self,
        stream: &mut S,
        key: SessionKey,
        mut after: i64,
        window: Option<(Option<i64>, usize)>,
    ) -> io::Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let (mut reader, mut writer) = tokio::io::split(stream);
        let mut ticks = time::interval(Duration::from_millis(55));
        ticks.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
        let mut prior: Option<(Activity, Option<Preview>)> = None;
        loop {
            tokio::select! {
                _ = reader.read_u8() => return Ok(()),
                _ = ticks.tick() => (),
            }
            // Sample live state before reading the journal. A committed event
            // can retire a stale sample, and a cleared sample follows its commit.
            let (activity, preview) = self.snapshot(&key);
            if prior.is_none()
                && let Some((around, limit)) = window
            {
                let needs_snapshot = if after < 0 {
                    Ok(true)
                } else {
                    self.database
                        .window_needs_snapshot(key.clone(), after, limit)
                        .await
                };
                let seed = match needs_snapshot {
                    Ok(false) => None,
                    Ok(true) => Some(
                        self.database
                            .history_snapshot(key.clone(), around, limit)
                            .await,
                    ),
                    Err(error) => Some(Err(error)),
                };
                match seed {
                    Some(Ok(Some((through, page, state)))) => {
                        wire::write(
                            &mut writer,
                            Frame::WindowStart {
                                through,
                                page,
                                state: Box::new(state),
                            },
                        )
                        .await?;
                        after = through;
                    }
                    Some(Ok(None)) => {
                        return wire::write(&mut writer, Frame::SessionUnavailable).await;
                    }
                    Some(Err(error)) => {
                        return wire::write(
                            &mut writer,
                            Frame::Error {
                                message: error.to_string(),
                            },
                        )
                        .await;
                    }
                    None => (),
                }
            }
            let head = match self.database.find_feed_head(&key).await {
                Ok(Some(head)) if (0..=head.through).contains(&after) => head,
                Ok(None) => return wire::write(&mut writer, Frame::SessionUnavailable).await,
                Ok(Some(_)) => {
                    return wire::write(
                        &mut writer,
                        Frame::Error {
                            message: "this replay cursor is outside the session journal".into(),
                        },
                    )
                    .await;
                }
                Err(error) => {
                    return wire::write(
                        &mut writer,
                        Frame::Error {
                            message: error.to_string(),
                        },
                    )
                    .await;
                }
            };
            let before = after;
            if head.through > after {
                if window.is_some() {
                    loop {
                        let events = self
                            .database
                            .window_events(key.clone(), after, head.through)
                            .await
                            .map_err(io::Error::other)?;
                        if events.is_empty() {
                            break;
                        }
                        for (sequence, frame) in events {
                            after = sequence;
                            if let Some(frame) = frame {
                                wire::write(&mut writer, frame).await?;
                            }
                        }
                    }
                } else {
                    loop {
                        let page = self
                            .database
                            .feed_page(&key.session, head, after)
                            .await
                            .map_err(io::Error::other)?;
                        if page.is_empty() {
                            break;
                        }
                        for event in page {
                            after = event.sequence;
                            if event.branch != key.branch
                                && (event.kind.starts_with("approval_")
                                    || event.kind.starts_with("run_")
                                    || event.kind == "question_updated"
                                    || event.kind == "model_attempt"
                                    || event.kind == "preview_started")
                            {
                                continue;
                            }
                            wire::write(&mut writer, Frame::Durable { event }).await?;
                        }
                    }
                }
                after = head.through;
            }
            match &prior {
                Some((previous_activity, previous_preview))
                    if same_preview(previous_preview, &preview) =>
                {
                    if before != after || *previous_activity != activity {
                        wire::write(
                            &mut writer,
                            Frame::Cursor {
                                through: after,
                                activity: activity.clone(),
                            },
                        )
                        .await?;
                    }
                    if let (Some(old), Some(new)) = (previous_preview, &preview)
                        && (old.next_offset != new.next_offset
                            || old.reasoning.len() != new.reasoning.len())
                    {
                        wire::write(
                            &mut writer,
                            Frame::Delta {
                                id: new.id,
                                offset: old.next_offset,
                                text: new.text[old.next_offset..].to_owned(),
                                reasoning: (old.reasoning.len() != new.reasoning.len()).then(
                                    || wire::ReasoningDelta {
                                        offset: old.reasoning.len(),
                                        text: new.reasoning[old.reasoning.len()..].to_owned(),
                                    },
                                ),
                            },
                        )
                        .await?;
                    }
                }
                _ => {
                    wire::write(
                        &mut writer,
                        Frame::Snapshot {
                            through: after,
                            activity: activity.clone(),
                            preview: preview.clone(),
                        },
                    )
                    .await?;
                }
            }
            prior = Some((activity, preview));
        }
    }
}

impl Live {
    fn controls(&self, key: &SessionKey) -> Result<&Controls> {
        self.branches
            .get(key)
            .and_then(|branch| branch.controls.as_ref())
            .context("this branch has no active run")
    }
}

#[cfg(all(windows, feature = "workspace"))]
struct ServiceBaselineRecorder {
    database: Database,
    run_id: Arc<AtomicI64>,
}

#[cfg(all(windows, feature = "workspace"))]
impl crate::workspace::BaselineRecorder for ServiceBaselineRecorder {
    fn record(&self, path: String, baseline: Option<Vec<u8>>) -> crate::model::BoxFuture<'_, ()> {
        let database = self.database.clone();
        let run_id = self.run_id.load(Ordering::Acquire);
        Box::pin(async move {
            if run_id > 0 {
                let _ = database.record_run_baseline(run_id, path, baseline).await;
            }
        })
    }
}

fn is_terminal_run_state(state: RunState) -> bool {
    matches!(
        state,
        RunState::Completed
            | RunState::Cancelled
            | RunState::Interrupted
            | RunState::Failed
            | RunState::LimitReached
    )
}

fn check_prompt(text: &str) -> Result<()> {
    ensure!(!text.trim().is_empty(), "enter a prompt");
    Ok(())
}

fn same_preview(old: &Option<Preview>, new: &Option<Preview>) -> bool {
    match (old, new) {
        (Some(old), Some(new)) => {
            old.id == new.id
                && new.text.starts_with(&old.text)
                && new.reasoning.starts_with(&old.reasoning)
                && old.plan_draft == new.plan_draft
        }
        (None, None) => true,
        _ => false,
    }
}

pub async fn command(endpoint: &Endpoint, request: Request) -> Result<Frame> {
    exchange(&mut connect(endpoint).await?, request).await
}

#[cfg(windows)]
pub async fn stop(endpoint: &Endpoint) -> Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::{
        Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::Threading::WaitForSingleObject,
    };

    let mut client = match connect(endpoint).await {
        Ok(client) => client,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).context("Could not connect to the Optimal service"),
    };
    let process = transport::server_exit_handle(&client)?;
    let reply = time::timeout(
        Duration::from_secs(10),
        exchange(&mut client, Request::Shutdown),
    )
    .await??;
    ensure!(
        matches!(reply, Frame::Accepted),
        "The service did not acknowledge shutdown."
    );
    drop(client);
    tokio::task::spawn_blocking(move || {
        match unsafe { WaitForSingleObject(process.as_raw_handle(), 15_000) } {
            WAIT_OBJECT_0 => Ok(()),
            WAIT_TIMEOUT => bail!("The Optimal service is still shutting down."),
            _ => Err(io::Error::last_os_error()).context("Could not wait for the service to exit"),
        }
    })
    .await?
}

pub async fn exchange(connection: &mut Client, request: Request) -> Result<Frame> {
    wire::write(connection, request).await?;
    let answer = time::timeout(Duration::from_secs(150), wire::read(connection)).await??;
    match wire::version(answer)? {
        Frame::Error { message } => bail!("{message}"),
        answer => Ok(answer),
    }
}

pub async fn subscribe(endpoint: &Endpoint, key: SessionKey, after: i64) -> io::Result<Client> {
    let mut connection = connect(endpoint).await?;
    wire::write(&mut connection, Request::Subscribe { key, after }).await?;
    Ok(connection)
}

pub async fn connect(endpoint: &Endpoint) -> io::Result<Client> {
    for attempt in 0..5 {
        match endpoint.connect().await {
            Ok(client) => return Ok(client),
            Err(error)
                if attempt < 4
                    && (error.kind() == io::ErrorKind::WouldBlock
                        || error.raw_os_error() == Some(231)) =>
            {
                time::sleep(Duration::from_millis(20)).await
            }
            Err(error) => return Err(error),
        }
    }
    unreachable!("bounded connection retry")
}
