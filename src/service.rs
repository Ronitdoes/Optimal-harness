//! The headless agent service. Desktop windows communicate through local IPC.

mod backend;
#[cfg(test)]
mod tests;
mod transport;

use crate::{
    agent::{Agent, ModelOutcome, RunEvent, RunInput, RunLimits, RunQueue, RunState},
    model::{Content, FinishReason, Message, Role},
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
    sync::{Arc, Mutex, Weak},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite},
    sync::{Semaphore, oneshot},
    task::JoinSet,
    time,
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
pub use transport::{Client, Endpoint};

// Give the desktop and its bundled service a shared endpoint that supports session deletion.
pub const DEFAULT_INSTANCE: &str = "desktop-v2";

#[derive(Clone)]
pub struct Service {
    database: Database,
    demo: bool,
    live: Arc<Mutex<Live>>,
    // The lifecycle lock also lets overlapping branches share the process lease.
    session_changes: Arc<tokio::sync::Mutex<Weak<File>>>,
    runs: TaskTracker,
}

#[derive(Default)]
struct Live {
    branches: HashMap<SessionKey, LiveBranch>,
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
    queue: RunQueue,
    cancellation: CancellationToken,
    accepted: Option<oneshot::Sender<std::result::Result<(), String>>>,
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
        })
    }

    pub async fn serve(&self, endpoint: Endpoint, shutdown: CancellationToken) -> Result<()> {
        let mut listener = endpoint.bind()?;
        let limit = Arc::new(Semaphore::new(64));
        let mut peers = JoinSet::new();
        let result = loop {
            tokio::select! {
                () = shutdown.cancelled() => break Ok(()),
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
            let live = self.live.lock().expect("service live state");
            for branch in live.branches.values() {
                if let Some(controls) = &branch.controls {
                    controls.cancellation.cancel();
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
        let read = time::timeout(Duration::from_secs(6), wire::read::<Request>(&mut stream))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "IPC request did not arrive"))?;
        let request = match read.and_then(wire::version) {
            Ok(request) => request,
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
        };
        if let Request::Subscribe { key, after } = request {
            return self.feed(&mut stream, key, after).await;
        }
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
                return Ok(Frame::Sessions {
                    entries: self.database.navigation().await?,
                });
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
            Request::Stop { key } => {
                let live = self.live.lock().expect("service live state");
                live.controls(&key)?.cancellation.cancel();
            }
            Request::Steer { key, text } => {
                check_prompt(&text)?;
                let live = self.live.lock().expect("service live state");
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
                return backend::settings(self.demo, load_models).await;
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
            Request::Subscribe { .. } => unreachable!("the feed has its own connection"),
        }
        Ok(Frame::Accepted)
    }

    async fn start(&self, key: SessionKey, input: Start) -> Result<()> {
        if let Start::Prompt { text } = &input {
            check_prompt(text)?;
        }
        let mut change = self.session_changes.lock().await;
        let configuration = self.database.configuration(&key).await?;
        let lease = self.database.share_execution(&mut change).await?;
        let cancellation = CancellationToken::new();
        let (controls, queue) = RunQueue::new();
        {
            let mut live = self.live.lock().expect("service live state");
            let branch = live.branches.entry(key.clone()).or_default();
            ensure!(
                branch.controls.is_none(),
                "this branch already has an active run"
            );
            *branch = LiveBranch {
                activity: Activity {
                    active: true,
                    state: Some(RunState::Idle),
                    status: None,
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
            queue,
            cancellation,
            accepted: Some(accepted),
        };
        self.runs.spawn(async move {
            let result = service.run(&mut job).await;
            let _change = service.session_changes.lock().await;
            let mut live = service.live.lock().expect("service live state");
            let live = live.branches.get_mut(&job.key).expect("active branch");
            live.controls = None;
            live.preview = None;
            live.activity.active = false;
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
            queue,
            cancellation,
            accepted,
        } = job;
        let provider = tokio::select! {
            () = cancellation.cancelled() => bail!("run cancelled"),
            provider = backend::provider(self.demo) => provider?,
        };
        ensure!(
            provider.capabilities(&config.model).is_some(),
            "the configured model is unavailable"
        );
        let tools = backend::tools(config, self.database.path()).await?;
        let mut store = self
            .database
            .attach_service(&key.session, &key.branch, Arc::clone(lease))
            .await?
            .with_previews();
        let prompt = match input {
            Start::Prompt { text } => Some(std::mem::take(text)),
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
                    .filter(|message| message.role == Role::User)
                    .flat_map(|message| &message.content)
                    .find_map(|content| match content {
                        Content::Text { text } => Some(text.clone()),
                        _ => None,
                    })
                    .context("there is no previous prompt to retry")?,
            ),
        };
        let instructions = [Message::text(
            Role::System,
            concat!(
                "Write one short, user-facing sentence before each tool batch. After reviewing ",
                "the results, share one short sentence about what you found. If another batch ",
                "is needed, you may combine the finding and next step in the same sentence. ",
                "Only share discoveries, blockers, or meaningful next steps. Skip narration of routine reads. ",
                "Group independent tool calls in one batch. For broad workspace surveys, use search ",
                "with mode 'filename'. If search is unavailable or truncated, narrow its path or ",
                "use list_files and read_file to survey the relevant directories. Check copy_status ",
                "before running a subprocess in a large workspace. Reuse earlier ",
                "results and answer once you have enough evidence."
            ),
        )];
        let agent = Agent {
            provider: provider.as_ref(),
            model: &config.model,
            tools: tools.as_ref(),
            policy: tools.as_ref(),
            instructions: &instructions,
            limits: RunLimits {
                tokens: config.tokens.clone(),
                reasoning: config.reasoning,
                ..RunLimits::default()
            },
        };
        let result = agent
            .run(&mut store, queue, prompt, cancellation, |event| {
                let mut live = self.live.lock().expect("service live state");
                let live = live.branches.get_mut(key).expect("active branch");
                match event {
                    RunEvent::State(state) => {
                        live.activity.state = Some(state);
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
                    RunEvent::PreviewStarted { id } => {
                        live.preview = Some(Preview {
                            id,
                            text: String::new(),
                            reasoning: String::new(),
                            next_offset: 0,
                        })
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
                            preview.text.is_empty() && preview.reasoning.is_empty()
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
        result.result?;
        Ok(())
    }

    fn snapshot(&self, key: &SessionKey) -> (Activity, Option<Preview>) {
        let live = self.live.lock().expect("service live state");
        if let Some(live) = live.branches.get(key) {
            (live.activity.clone(), live.preview.clone())
        } else {
            (Activity::default(), None)
        }
    }

    async fn feed<S>(&self, stream: &mut S, key: SessionKey, mut after: i64) -> io::Result<()>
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
                                || event.kind == "model_attempt"
                                || event.kind == "preview_started")
                        {
                            continue;
                        }
                        wire::write(&mut writer, Frame::Durable { event }).await?;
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
        }
        (None, None) => true,
        _ => false,
    }
}

pub async fn command(endpoint: &Endpoint, request: Request) -> Result<Frame> {
    exchange(&mut connect(endpoint).await?, request).await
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
