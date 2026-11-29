//! SQLite storage on a bounded, dedicated blocking worker.

#[cfg(feature = "service")]
mod feed;
mod journal;
#[cfg(feature = "service")]
pub use feed::{FeedHead, SessionConfig, SessionEntry, SessionKey};

use super::*;
use crate::model::Role;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use std::{
    fs::{File, OpenOptions},
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};

#[cfg(feature = "service")]
use std::sync::Weak;

type Job = Box<dyn FnOnce(&mut Connection) + Send>;
type Result<T> = StoreResult<T>;

#[derive(Clone)]
pub struct Database {
    worker: Arc<Worker>,
    path: PathBuf,
}

struct Worker {
    jobs: Option<mpsc::Sender<Job>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        // Closing the channel drains queued jobs and closes the WAL connection
        // before the final client releases the database file.
        drop(self.jobs.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub id: i64,
    pub sequence: i64,
    pub run_id: Option<i64>,
    pub branch: String,
    pub kind: String,
    pub payload: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingApproval {
    pub id: i64,
    pub session: String,
    pub branch: String,
    pub run_id: i64,
    pub scope: Value,
    pub call: ValidatedCall,
}

impl Database {
    pub async fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with(path.as_ref(), true).await
    }

    pub async fn open_existing(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with(path.as_ref(), false).await
    }

    async fn open_with(path: &Path, create: bool) -> Result<Self> {
        let path = path.to_owned();
        if path.as_os_str().is_empty() || path == Path::new(":memory:") {
            return Err(error("a durable SQLite file path is required"));
        }
        let (jobs, mut worker) = mpsc::channel::<Job>(32);
        let (ready, response) = oneshot::channel();
        let thread = thread::Builder::new()
            .name("optimal-sqlite".into())
            .spawn(move || {
                let db = database_path(&path, create)
                    .and_then(|path| Ok((connect(&path, create)?, path)));
                match db {
                    Ok((mut db, path)) => {
                        if ready.send(Ok(path)).is_ok() {
                            while let Some(job) = worker.blocking_recv() {
                                job(&mut db);
                            }
                        }
                    }
                    Err(reason) => {
                        let _ = ready.send(Err(reason));
                    }
                }
            })
            .map_err(|_| error("could not start the SQLite worker"))?;
        let worker = Arc::new(Worker {
            jobs: Some(jobs),
            thread: Some(thread),
        });
        Ok(Self {
            worker,
            path: response
                .await
                .map_err(|_| error("SQLite worker stopped"))??,
        })
    }

    async fn work<T: Send + 'static>(
        &self,
        run: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (reply, response) = oneshot::channel();
        self.worker
            .jobs
            .as_ref()
            .expect("live SQLite worker channel")
            .send(Box::new(move |db| {
                let _ = reply.send(run(db));
            }))
            .await
            .map_err(|_| error("SQLite worker stopped"))?;
        response.await.map_err(|_| error("SQLite worker stopped"))?
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    async fn take_owner(&self) -> Result<File> {
        let mut lock = self.path.clone().into_os_string();
        lock.push(".runner.lock");
        tokio::task::spawn_blocking(move || {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(lock)
                .map_err(|_| error("could not open the database run lock"))?;
            file.try_lock()
                .map_err(|_| error("another client owns run execution for this database"))?;
            Ok(file)
        })
        .await
        .map_err(|_| error("could not acquire the database run lock"))?
    }

    /// This lease serializes live execution and crash reconciliation across processes.
    /// Approval replies and replay use their own connections without the execution lease.
    pub async fn attach(&self, session: &str, branch: &str) -> Result<SqliteSessionStore> {
        validate_name(session)?;
        validate_name(branch)?;
        let lease = Arc::new(self.take_owner().await?);
        self.attach_with_lease(session, branch, lease, true).await
    }

    #[cfg(feature = "service")]
    pub(crate) async fn share_execution(&self, shared: &mut Weak<File>) -> Result<Arc<File>> {
        if let Some(lease) = shared.upgrade() {
            return Ok(lease);
        }
        let lease = Arc::new(self.take_owner().await?);
        let worker_lease = Arc::clone(&lease);
        self.work(move |db| {
            let _lease = worker_lease;
            journal::recover(db)
        })
        .await?;
        *shared = Arc::downgrade(&lease);
        Ok(lease)
    }

    #[cfg(feature = "service")]
    pub(crate) async fn attach_service(
        &self,
        session: &str,
        branch: &str,
        lease: Arc<File>,
    ) -> Result<SqliteSessionStore> {
        self.attach_with_lease(session, branch, lease, false).await
    }

    async fn attach_with_lease(
        &self,
        session: &str,
        branch: &str,
        lease: Arc<File>,
        recover_all: bool,
    ) -> Result<SqliteSessionStore> {
        let worker_lease = Arc::clone(&lease);
        let (session, name) = (session.to_owned(), branch.to_owned());
        let (branch, projection) = self
            .work(move |db| {
                let _lease = worker_lease;
                if recover_all {
                    journal::recover(db)?;
                }
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                tx.execute(
                    "INSERT OR IGNORE INTO sessions(name) VALUES (?)",
                    [&session],
                )?;
                tx.execute(
                    "INSERT OR IGNORE INTO branches(session_id,name)
                SELECT id,'main' FROM sessions WHERE name=?",
                    [&session],
                )?;
                let branch = branch_id(&tx, &session, &name)?;
                if !recover_all {
                    // The service has reserved this branch. Other branches may be running.
                    journal::recover_branch(&tx, Some(branch))?;
                }
                let projection = journal::load_branch(&tx, branch)?;
                tx.commit()?;
                Ok((branch, projection))
            })
            .await?;
        Ok(SqliteSessionStore {
            database: self.clone(),
            branch,
            run: None,
            previews: false,
            projection,
            lease,
        })
    }

    pub async fn recover(&self) -> Result<()> {
        let lease = self.take_owner().await?;
        self.work(move |db| {
            let _lease = lease;
            journal::recover(db)
        })
        .await
    }

    pub async fn replay(&self, session: &str, after: i64) -> Result<Vec<Event>> {
        if after < 0 {
            return Err(error("the replay cursor must be nonnegative"));
        }
        let session = session.to_owned();
        self.work(move |db| journal::replay(db, &session, after))
            .await
    }

    pub async fn fork(&self, session: &str, from: &str, branch: &str) -> Result<()> {
        validate_name(branch)?;
        let (session, from, branch) = (session.to_owned(), from.to_owned(), branch.to_owned());
        self.work(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let source = branch_id(&tx, &session, &from)?;
            tx.execute(
                "INSERT INTO branches(session_id,name,head)
                SELECT session_id,?1,head FROM branches WHERE id=?2",
                params![branch, source],
            )?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    pub async fn pending(&self) -> Result<Vec<PendingApproval>> {
        self.work(journal::pending).await
    }

    pub async fn resolve(&self, id: i64, decision: Decision) -> Result<Decision> {
        self.work(move |db| journal::resolve(db, id, decision))
            .await
    }

    pub async fn artifact(&self, digest: &str) -> Result<Option<Vec<u8>>> {
        let digest = digest.to_owned();
        self.work(move |db| {
            Ok(db
                .query_row(
                    "SELECT bytes FROM artifacts WHERE digest=?",
                    [digest],
                    |row| row.get(0),
                )
                .optional()?)
        })
        .await
    }
}

pub struct SqliteSessionStore {
    database: Database,
    branch: i64,
    run: Option<i64>,
    previews: bool,
    projection: journal::Projection,
    lease: Arc<File>,
}

impl SqliteSessionStore {
    pub fn with_previews(mut self) -> Self {
        self.previews = true;
        self
    }
    fn run(&self) -> Result<i64> {
        self.run
            .ok_or_else(|| error("there is no current SQLite run"))
    }

    async fn work<T: Send + 'static>(
        &self,
        run: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let lease = Arc::clone(&self.lease);
        self.database
            .work(move |db| {
                let _lease = lease;
                run(db)
            })
            .await
    }
}

impl SessionStore for SqliteSessionStore {
    fn history(&self) -> &[Message] {
        &self.projection.history
    }
    fn task_start(&self) -> Option<usize> {
        self.projection.task_start
    }
    fn is_durable(&self) -> bool {
        true
    }

    fn suspended_spec(&mut self) -> BoxFuture<'_, Result<Option<RunSpec>>> {
        Box::pin(async move {
            let branch = self.branch;
            self.work(move |db| {
                let spec = db
                    .query_row(
                        "SELECT spec FROM runs WHERE branch_id=? AND status='waiting'",
                        [branch],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()?;
                Ok(spec.as_deref().map(serde_json::from_str).transpose()?)
            })
            .await
        })
    }

    fn begin_preview(&mut self) -> BoxFuture<'_, Result<Option<i64>>> {
        Box::pin(async move {
            if !self.previews {
                return Ok(None);
            }
            let run = self.run()?;
            self.work(move |db| journal::preview(db, run).map(Some))
                .await
        })
    }

    fn append(&mut self, messages: Vec<Message>) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let run = self.run()?;
            let stored = self
                .work(move |db| {
                    journal::append(db, run, &messages)?;
                    Ok(messages)
                })
                .await?;
            self.projection.history.extend(stored);
            Ok(())
        })
    }

    fn begin(&mut self, spec: RunSpec, resume: bool) -> BoxFuture<'_, Result<Option<ToolBatch>>> {
        Box::pin(async move {
            if self.run.is_some() {
                return Err(error("this branch already has an active run"));
            }
            let branch = self.branch;
            let (run, batch, projection) = self
                .work(move |db| journal::begin(db, branch, spec, resume))
                .await?;
            self.run = Some(run);
            self.projection = projection;
            Ok(batch)
        })
    }

    fn propose(
        &mut self,
        assistant: Message,
        calls: Vec<BoundCall>,
    ) -> BoxFuture<'_, Result<ToolBatch>> {
        Box::pin(async move {
            let run = self.run()?;
            self.work(move |db| journal::propose(db, run, assistant, calls))
                .await
        })
    }

    fn call(
        &mut self,
        id: i64,
        bound: BoundCall,
        update: CallUpdate,
    ) -> BoxFuture<'_, Result<CallState>> {
        Box::pin(async move {
            let run = self.run()?;
            self.work(move |db| journal::update(db, run, id, bound, update))
                .await
        })
    }

    fn close_batch(&mut self, _messages: Vec<Message>) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let run = self.run()?;
            let stored = self.work(move |db| journal::close(db, run)).await?;
            self.projection.history.extend(stored);
            Ok(())
        })
    }

    fn finish(
        &mut self,
        status: RunStatus,
        final_message: Option<Message>,
    ) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let run = self.run()?;
            let projection = self
                .work(move |db| journal::finish(db, run, status, final_message))
                .await?;
            self.run = None;
            self.projection = projection;
            Ok(())
        })
    }

    fn checkpoint(&self) -> Option<&Checkpoint> {
        self.projection.checkpoint.as_ref()
    }

    fn record_model_attempt(&mut self, attempt: ModelAttempt) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let run = self.run()?;
            self.work(move |db| journal::model_attempt(db, run, &attempt))
                .await
        })
    }

    fn record_tool_dispatch(&mut self, dispatch: ToolDispatch) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let run = self.run()?;
            self.work(move |db| journal::tool_dispatch(db, run, &dispatch))
                .await
        })
    }

    fn save_checkpoint(&mut self, checkpoint: Checkpoint) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let run = self.run()?;
            let saved = self
                .work(move |db| {
                    journal::checkpoint(db, run, &checkpoint)?;
                    Ok(checkpoint)
                })
                .await?;
            self.projection.checkpoint = Some(saved);
            Ok(())
        })
    }
}

fn database_path(path: &Path, create: bool) -> Result<PathBuf> {
    match std::fs::canonicalize(path) {
        Ok(path) => Ok(path),
        Err(reason) if reason.kind() == std::io::ErrorKind::NotFound && create => {
            let name = path
                .file_name()
                .ok_or_else(|| error("a database file name is required"))?;
            let parent = path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            Ok(std::fs::canonicalize(parent)
                .map_err(|_| error("could not resolve the database directory"))?
                .join(name))
        }
        Err(_) => Err(error("could not resolve the database path")),
    }
}

fn connect(path: &Path, create: bool) -> Result<Connection> {
    const APPLICATION_ID: i64 = 0x4f50_544d;
    let flags = if create {
        OpenFlags::default()
    } else {
        OpenFlags::default() - OpenFlags::SQLITE_OPEN_CREATE
    };
    let mut db = Connection::open_with_flags(path, flags)?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA synchronous=FULL;")?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version = tx.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))?;
    let application = tx.pragma_query_value(None, "application_id", |row| row.get::<_, i64>(0))?;
    match (application, version) {
        (0, 0)
            if create
                && !tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%')",
                    [],
                    |row| row.get::<_, bool>(0),
                )? =>
        {
            tx.execute_batch(include_str!("sqlite/schema.sql"))?;
            tx.pragma_update(None, "application_id", APPLICATION_ID)?;
            tx.pragma_update(None, "user_version", 1)?;
        }
        (APPLICATION_ID, 1) => (),
        (APPLICATION_ID, 2) => (),
        _ => return Err(error("unsupported SQLite session schema version")),
    }
    if version < 2 {
        tx.execute_batch(include_str!("sqlite/desktop.sql"))?;
        tx.pragma_update(None, "user_version", 2)?;
    }
    tx.commit()?;
    let mode = db.query_row("PRAGMA journal_mode=WAL", [], |row| row.get::<_, String>(0))?;
    if mode != "wal" {
        return Err(error("SQLite could not enable WAL"));
    }
    Ok(db)
}

fn validate_name(value: &str) -> Result<()> {
    if value.is_empty() || value.len() > 128 || value.chars().any(char::is_control) {
        return Err(error(
            "session and branch names must be 1 to 128 bytes without control characters",
        ));
    }
    Ok(())
}

fn branch_id(db: &Connection, session: &str, branch: &str) -> Result<i64> {
    db.query_row(
        "SELECT branches.id FROM branches JOIN sessions ON sessions.id=branches.session_id
        WHERE sessions.name=?1 AND branches.name=?2",
        params![session, branch],
        |row| row.get(0),
    )
    .optional()?
    .ok_or_else(|| error("session branch was not found"))
}

fn error(message: &str) -> SessionError {
    SessionError(message.into())
}

impl From<rusqlite::Error> for SessionError {
    fn from(value: rusqlite::Error) -> Self {
        // Diagnostic details can contain SQL parameters or local paths.
        let code = value.sqlite_error_code();
        Self(format!("SQLite operation failed ({code:?})"))
    }
}

impl From<serde_json::Error> for SessionError {
    fn from(_: serde_json::Error) -> Self {
        error("invalid session journal payload")
    }
}
