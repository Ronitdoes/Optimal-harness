mod backup;
#[cfg(feature = "service")]
mod context;
#[cfg(feature = "service")]
mod feed;
#[cfg(feature = "service")]
mod history;
mod journal;
#[cfg(feature = "service")]
mod subagents;
pub use backup::backup_database;
#[cfg(feature = "service")]
pub(crate) use subagents::ChildRecord;
#[cfg(feature = "service")]
mod restore;
#[cfg(feature = "service")]
pub use feed::{FeedHead, SessionConfig, SessionEntry, SessionKey};
#[cfg(feature = "service")]
pub use restore::restore_profile;
#[cfg(feature = "service")]
mod suggestion;
#[cfg(feature = "service")]
pub(crate) use suggestion::SuggestionUsageRecord;

use optimal_core::{
    model::{BoxFuture, Message, ModelAttempt},
    tools::{Decision, ToolOutcome, ValidatedCall},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use optimal_core::model::Role;
use optimal_core::session::*;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use std::{
    collections::VecDeque,
    fs::{File, OpenOptions},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicI64, Ordering},
    },
    thread,
    time::Duration,
};
use tokio::sync::{Semaphore, mpsc, oneshot};

#[cfg(feature = "service")]
use std::sync::Weak;

#[cfg(all(windows, feature = "service"))]
pub(crate) type RunBaselines = Vec<(String, Option<Vec<u8>>)>;

#[cfg(feature = "service")]
pub(crate) struct CascadeRestoreItem {
    #[cfg(unix)]
    pub unix_root: Option<String>,
    #[cfg(unix)]
    pub unix_mode: Option<u32>,
    pub path: String,
    pub old_path: Option<String>,
    pub action: String,
    pub added: usize,
    pub removed: usize,
    pub expected_current_sha256: Option<String>,
    pub target_baseline: Option<Vec<u8>>,
    pub snapshot_omitted: bool,
}

#[cfg(feature = "service")]
pub(crate) struct RunUndoPlan {
    pub config: SessionConfig,
    pub target_run_id: i64,
    pub reverted_run_ids: Vec<i64>,
    pub turns: Vec<crate::protocol::desktop::UndoTurnInfo>,
    pub items: Vec<CascadeRestoreItem>,
    pub chain_conflicts: Vec<crate::protocol::desktop::UndoConflict>,
}

#[cfg(feature = "service")]
pub(crate) struct RevertMessagePlan {
    pub target_event_id: i64,
    pub prompt_text: String,
    pub undo_plan: Option<RunUndoPlan>,
}

type Job = Box<dyn FnOnce(&mut Connection) + Send>;
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct StorageError(pub String);
type Result<T> = std::result::Result<T, StorageError>;

fn store_future<'a, T: Send + 'a>(
    future: impl Future<Output = Result<T>> + Send + 'a,
) -> BoxFuture<'a, StoreResult<T>> {
    Box::pin(async move { future.await.map_err(|err| SessionError(err.0)) })
}

const APPLICATION_ID: i64 = 0x4f50_544d;
const SCHEMA_VERSION: i64 = 15;
const READ_WORKERS: usize = 4;
const STATEMENT_CACHE_CAPACITY: usize = 128;

fn next_preview_id() -> i64 {
    use std::sync::OnceLock;
    use std::time::{SystemTime, UNIX_EPOCH};
    static COUNTER: OnceLock<AtomicI64> = OnceLock::new();
    let counter = COUNTER.get_or_init(|| {
        let ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64);
        let seed = (1_i64 << 50) + ((ms & 0x0003_FFFF_FFFF) << 10);
        AtomicI64::new(seed)
    });
    counter.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone)]
pub struct Database {
    read_pool: Arc<ReadPool>,
    approval_updates: tokio::sync::watch::Sender<()>,
    worker: Arc<Worker>,
    path: PathBuf,
    question_updates: Arc<tokio::sync::Notify>,
    fresh: bool,
}

struct Worker {
    jobs: Option<mpsc::Sender<Job>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        drop(self.jobs.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

type ReadJob = Box<dyn FnOnce(Result<&mut Connection>) + Send>;

#[derive(Default)]
struct ReadQueueState {
    pending: VecDeque<ReadJob>,
    closed: bool,
}

#[derive(Default)]
struct ReadQueue {
    state: Mutex<ReadQueueState>,
    wake: Condvar,
}

struct ReadPool {
    queue: Arc<ReadQueue>,
    permits: Arc<Semaphore>,
    threads: Mutex<Vec<thread::JoinHandle<()>>>,
}

const MAX_READ_JOBS: usize = 32;

impl Default for ReadPool {
    fn default() -> Self {
        Self {
            queue: Arc::default(),
            permits: Arc::new(Semaphore::new(MAX_READ_JOBS)),
            threads: Mutex::default(),
        }
    }
}

impl ReadPool {
    fn ensure_capacity(&self, path: &Path) -> Result<()> {
        let mut threads = self.threads.lock().expect("SQLite reader list");
        let demand = MAX_READ_JOBS - self.permits.available_permits();
        if threads.len() >= demand.min(READ_WORKERS) {
            return Ok(());
        }
        let queue = self.queue.clone();
        let path = path.to_owned();
        let handle = thread::Builder::new()
            .name(format!("optimal-sqlite-reader-{}", threads.len()))
            .spawn(move || {
                let mut connection = None;
                loop {
                    let job = {
                        let mut state = queue.state.lock().expect("SQLite read queue poisoned");
                        while state.pending.is_empty() && !state.closed {
                            state = queue.wake.wait(state).expect("SQLite read queue poisoned");
                        }
                        let Some(job) = state.pending.pop_front() else {
                            break;
                        };
                        job
                    };
                    if connection.is_none() {
                        match connect_read_only(&path) {
                            Ok(db) => connection = Some(db),
                            Err(err) => {
                                job(Err(err));
                                continue;
                            }
                        }
                    }
                    job(Ok(connection.as_mut().expect("open reader")));
                }
            })
            .map_err(|_| error("could not start the SQLite read worker"))?;
        threads.push(handle);
        Ok(())
    }
}

impl Drop for ReadPool {
    fn drop(&mut self) {
        if let Ok(mut state) = self.queue.state.lock() {
            state.closed = true;
        }
        self.queue.wake.notify_all();
        for thread in self
            .threads
            .get_mut()
            .expect("SQLite reader list")
            .drain(..)
        {
            let _ = thread.join();
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event<T = Value> {
    pub id: i64,
    pub sequence: i64,
    pub run_id: Option<i64>,
    pub branch: String,
    pub kind: String,
    pub payload: T,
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

    pub async fn open_and_attach(
        path: impl AsRef<Path>,
        session: &str,
        branch: &str,
    ) -> Result<(Self, SqliteSessionStore)> {
        validate_name(session)?;
        validate_name(branch)?;
        let path = path.as_ref().to_owned();
        if path.as_os_str().is_empty() || path == Path::new(":memory:") {
            return Err(error("a durable SQLite file path is required"));
        }
        let session_owned = session.to_owned();
        let branch_owned = branch.to_owned();
        let (jobs, mut worker) = mpsc::channel::<Job>(32);
        let (ready, response) = oneshot::channel();
        let thread = thread::Builder::new()
            .name("optimal-sqlite".into())
            .spawn(move || {
                let init =
                    (|| -> Result<(Connection, PathBuf, Arc<File>, i64, journal::Projection, bool)> {
                        let (resolved, created_fresh) = database_path_with_freshness(&path, true)?;
                        let (mut db, fresh) =
                            connect_with_freshness_hint(&resolved, true, created_fresh)?;
                        let lease = Arc::new(Self::take_owner_sync(&resolved)?);
                        let worker_lease = Arc::clone(&lease);
                        let _guard = worker_lease;
                        let (branch_id, projection) = attach_session_on_worker(
                            &mut db,
                            &session_owned,
                            &branch_owned,
                            fresh,
                            true,
                        )?;
                        Ok((db, resolved, lease, branch_id, projection, fresh))
                    })();
                match init {
                    Ok((mut db, resolved, lease, branch_id, projection, fresh)) => {
                        if ready
                            .send(Ok((resolved, lease, branch_id, projection, fresh)))
                            .is_ok()
                        {
                            while let Some(job) = worker.blocking_recv() {
                                job(&mut db);
                            }
                            if db.total_changes() > 100 {
                                let _ = db.execute_batch("PRAGMA optimize=0x10002;");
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
        let (resolved, lease, branch_id, projection, fresh) = response
            .await
            .map_err(|_| error("SQLite worker stopped"))??;
        let database = Self {
            read_pool: Arc::default(),
            worker,
            question_updates: Arc::default(),
            path: resolved,
            approval_updates: tokio::sync::watch::channel(()).0,
            fresh,
        };
        let store = SqliteSessionStore {
            database: database.clone(),
            branch: branch_id,
            run: None,
            last_run: None,
            previews: false,
            projection,
            lease,
            approval_input: None,
            run_observer: None,
            plan_id: None,
        };
        Ok((database, store))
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
                let db = database_path_with_freshness(&path, create).and_then(
                    |(path, created_fresh)| {
                        let (conn, fresh) =
                            connect_with_freshness_hint(&path, create, created_fresh)?;
                        Ok((conn, path, fresh))
                    },
                );
                match db {
                    Ok((mut db, path, fresh)) => {
                        if ready.send(Ok((path, fresh))).is_ok() {
                            while let Some(job) = worker.blocking_recv() {
                                job(&mut db);
                            }
                            if db.total_changes() > 100 {
                                let _ = db.execute_batch("PRAGMA optimize=0x10002;");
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
        let (path, fresh) = response
            .await
            .map_err(|_| error("SQLite worker stopped"))??;
        Ok(Self {
            read_pool: Arc::default(),
            worker,
            question_updates: Arc::default(),
            path,
            approval_updates: tokio::sync::watch::channel(()).0,
            fresh,
        })
    }

    pub fn is_fresh(&self) -> bool {
        self.fresh
    }

    async fn work<T: Send + 'static>(
        &self,
        run: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let _timer = optimal_core::perf::SQLITE_NS.timer();
        Self::dispatch(&self.worker, run).await
    }

    async fn read_work<T: Send + 'static>(
        &self,
        run: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let _timer = optimal_core::perf::SQLITE_NS.timer();
        let pool = &self.read_pool;
        let permit = pool
            .permits
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| error("SQLite read worker stopped"))?;
        pool.ensure_capacity(&self.path)?;
        let (reply, response) = oneshot::channel();
        {
            let mut state = pool
                .queue
                .state
                .lock()
                .map_err(|_| error("SQLite read worker stopped"))?;
            if state.closed {
                return Err(error("SQLite read worker stopped"));
            }
            state.pending.push_back(Box::new(move |db| {
                let result = db.and_then(run);
                drop(permit);
                let _ = reply.send(result);
            }));
        }
        pool.queue.wake.notify_one();
        response
            .await
            .map_err(|_| error("SQLite read worker stopped"))?
    }

    async fn dispatch<T: Send + 'static>(
        worker: &Worker,
        run: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (reply, response) = oneshot::channel();
        worker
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

    fn take_owner_sync(db_path: &Path) -> Result<File> {
        let mut lock = db_path.as_os_str().to_owned();
        lock.push(".runner.lock");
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
    }

    async fn take_owner(&self) -> Result<File> {
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || Self::take_owner_sync(&path))
            .await
            .map_err(|_| error("could not acquire the database run lock"))?
    }

    pub async fn attach(&self, session: &str, branch: &str) -> Result<SqliteSessionStore> {
        validate_name(session)?;
        validate_name(branch)?;
        let lease = Arc::new(self.take_owner().await?);
        self.attach_with_lease(session, branch, lease, true, true)
            .await
    }

    #[cfg(feature = "service")]
    pub(crate) async fn share_execution(&self, shared: &mut Weak<File>) -> Result<Arc<File>> {
        if let Some(lease) = shared.upgrade() {
            return Ok(lease);
        }
        let lease = self.recover_with_lease().await?;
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
        self.attach_with_lease(session, branch, lease, false, true)
            .await
    }

    #[cfg(feature = "service")]
    pub(crate) async fn attach_service_lazy(
        &self,
        session: &str,
        branch: &str,
        lease: Arc<File>,
    ) -> Result<SqliteSessionStore> {
        self.attach_with_lease(session, branch, lease, false, false)
            .await
    }

    async fn attach_with_lease(
        &self,
        session: &str,
        branch: &str,
        lease: Arc<File>,
        recover_all: bool,
        load_projection: bool,
    ) -> Result<SqliteSessionStore> {
        let worker_lease = Arc::clone(&lease);
        let (session, name) = (session.to_owned(), branch.to_owned());
        let (branch, projection) = self
            .work(move |db| {
                let _lease = worker_lease;
                attach_session_on_worker(db, &session, &name, !load_projection, recover_all)
            })
            .await?;
        Ok(SqliteSessionStore {
            database: self.clone(),
            branch,
            run: None,
            last_run: None,
            previews: false,
            projection,
            lease,
            approval_input: None,
            run_observer: None,
            plan_id: None,
        })
    }

    pub async fn recover(&self) -> Result<()> {
        self.recover_with_lease().await.map(drop)
    }

    async fn recover_with_lease(&self) -> Result<Arc<File>> {
        let path = self.path.clone();
        self.work(move |db| {
            let lease = Arc::new(Self::take_owner_sync(&path)?);
            journal::recover(db)?;
            Ok(lease)
        })
        .await
    }

    pub async fn replay(&self, session: &str, after: i64) -> Result<Vec<Event>> {
        self.replay_as(session, after).await
    }

    #[cfg(feature = "desktop")]
    pub async fn replay_raw(
        &self,
        session: &str,
        after: i64,
    ) -> Result<Vec<Event<Box<serde_json::value::RawValue>>>> {
        self.replay_as(session, after).await
    }

    async fn replay_as<T: serde::de::DeserializeOwned + Send + 'static>(
        &self,
        session: &str,
        after: i64,
    ) -> Result<Vec<Event<T>>> {
        if after < 0 {
            return Err(error("the replay cursor must be nonnegative"));
        }
        let session = session.to_owned();
        self.read_work(move |db| journal::replay(db, &session, after))
            .await
    }

    pub async fn fork(&self, session: &str, from: &str, branch: &str) -> Result<()> {
        validate_name(from)?;
        validate_name(branch)?;
        let (session, from, branch) = (session.to_owned(), from.to_owned(), branch.to_owned());
        self.work(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let source = branch_id(&tx, &session, &from)?;
            let destination: i64 = tx
                .prepare_cached(
                    "INSERT INTO branches(session_id,name,head,rewound)
                SELECT session_id,?1,head,rewound FROM branches WHERE id=?2 RETURNING id",
                )?
                .query_row(params![branch, source], |row| row.get(0))?;
            tx.prepare_cached(
                "INSERT INTO desktop_history_events
                SELECT ?1,sequence,event_id,kind,origin,summary,retired
                FROM desktop_history_events WHERE branch_id=?2",
            )?
            .execute(params![destination, source])?;
            tx.prepare_cached(
                "INSERT INTO implementation_plans
                SELECT id,session_id,?1,run_id,created_sequence,last_sequence,title,content_artifact,status,feedback,created_at_ms,updated_at_ms
                FROM implementation_plans WHERE branch_id=?2",
            )?
            .execute(params![destination, source])?;
            tx.prepare_cached(
                "INSERT INTO task_lists
                SELECT id,session_id,?1,run_id,created_sequence,last_sequence,phase,created_at_ms,updated_at_ms
                FROM task_lists WHERE branch_id=?2",
            )?
            .execute(params![destination, source])?;
            tx.prepare_cached(
                "INSERT INTO task_items
                SELECT ?1,list_id,id,position,description,status,failure_reason,created_at_ms,updated_at_ms
                FROM task_items WHERE branch_id=?2",
            )?
            .execute(params![destination, source])?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    pub async fn pending(&self) -> Result<Vec<PendingApproval>> {
        self.read_work(journal::pending).await
    }

    pub async fn resolve(&self, id: i64, decision: Decision) -> Result<Decision> {
        let result = self
            .work(move |db| journal::resolve(db, id, decision))
            .await?;
        self.approval_updates.send_replace(());
        Ok(result)
    }

    #[cfg(feature = "service")]
    pub(crate) async fn resolve_automation(&self, id: i64, decision: Decision) -> Result<Decision> {
        let result = self
            .work(move |db| {
                let binding: String =
                    db.query_row("SELECT binding FROM tool_calls WHERE id=?", [id], |row| {
                        row.get(0)
                    })?;
                let bound: BoundCall = serde_json::from_str(&binding)?;
                if bound.call.requires_desktop_approval() {
                    return Err(error(
                        "Approve browser or computer access in the desktop window.",
                    ));
                }
                journal::resolve_bound(db, id, &bound, decision).map(|(decision, _)| decision)
            })
            .await?;
        self.approval_updates.send_replace(());
        Ok(result)
    }

    pub async fn resolve_bound(
        &self,
        id: i64,
        bound: BoundCall,
        decision: Decision,
    ) -> Result<(Decision, CallState)> {
        let result = self
            .work(move |db| journal::resolve_bound(db, id, &bound, decision))
            .await?;
        self.approval_updates.send_replace(());
        Ok(result)
    }

    pub async fn answer_question(
        &self,
        session: &str,
        branch: &str,
        id: i64,
        answers: optimal_core::questions::Answers,
    ) -> Result<(optimal_core::questions::QuestionCard, bool)> {
        let (session, branch) = (session.to_owned(), branch.to_owned());
        let updates = self.question_updates.clone();
        self.work(move |db| {
            let answer = journal::answer_question(db, &session, &branch, id, answers)?;
            updates.notify_waiters();
            Ok(answer)
        })
        .await
    }

    #[cfg(feature = "service")]
    pub(crate) async fn latest_run_spec(&self, key: &SessionKey) -> Result<Option<RunSpec>> {
        let key = key.clone();
        self.read_work(move |db| journal::latest_run_spec(db, &key.session, &key.branch))
            .await
    }

    #[cfg(feature = "service")]
    pub(crate) async fn can_resume_approval(&self, key: &SessionKey, id: i64) -> Result<bool> {
        let key = key.clone();
        self.read_work(move |db| journal::can_resume_approval(db, &key.session, &key.branch, id))
            .await
    }

    #[cfg(feature = "service")]
    pub(crate) async fn waiting_question_run(
        &self,
        key: &SessionKey,
    ) -> Result<Option<(i64, RunSpec)>> {
        let key = key.clone();
        self.read_work(move |db| journal::waiting_question_run(db, &key.session, &key.branch))
            .await
    }

    #[cfg(feature = "service")]
    pub(crate) async fn cancel_waiting_question_run(&self, key: &SessionKey) -> Result<i64> {
        let key = key.clone();
        self.work(move |db| journal::cancel_waiting_question_run(db, &key.session, &key.branch))
            .await
    }

    pub async fn artifact(&self, digest: &str) -> Result<Option<Vec<u8>>> {
        let digest = digest.to_owned();
        self.read_work(move |db| {
            Ok(db
                .prepare_cached("SELECT bytes FROM artifacts WHERE digest=?")?
                .query_row([digest], |row| row.get(0))
                .optional()?)
        })
        .await
    }

    #[cfg(feature = "service")]
    pub(crate) async fn store_artifact(&self, bytes: Vec<u8>) -> Result<String> {
        self.work(move |db| journal::artifact(db, &bytes)).await
    }

    #[cfg(feature = "service")]
    pub(crate) async fn record_provider_job(
        &self,
        job: optimal_providers::ProviderJob,
    ) -> Result<()> {
        self.work(move |db| {
            let changed = db
                .prepare_cached(
                    "INSERT INTO provider_jobs(provider, model, job, status) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(provider, job) DO UPDATE SET status=excluded.status
                     WHERE model=excluded.model",
                )?
                .execute(params![job.provider, job.model, job.id, job.status])?;
            if changed != 1 {
                return Err(error("the provider job belongs to a different model"));
            }
            Ok(())
        })
        .await
    }

    #[cfg(feature = "service")]
    pub(crate) async fn provider_jobs(&self) -> Result<Vec<optimal_providers::ProviderJob>> {
        self.read_work(|db| {
            let mut sql = db.prepare_cached("SELECT provider, model, job, status FROM provider_jobs ORDER BY rowid DESC LIMIT 100")?;
            let rows = sql.query_map([], |row| {
                Ok(optimal_providers::ProviderJob { provider: row.get(0)?, model: row.get(1)?, id: row.get(2)?, status: row.get(3)? })
            })?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        }).await
    }

    #[cfg(feature = "service")]
    pub(crate) async fn provider_job_model(
        &self,
        provider: String,
        job: String,
    ) -> Result<Option<String>> {
        self.read_work(move |db| {
            Ok(db
                .prepare_cached("SELECT model FROM provider_jobs WHERE provider=?1 AND job=?2")?
                .query_row(params![provider, job], |row| row.get(0))
                .optional()?)
        })
        .await
    }
    #[cfg(all(any(windows, test), feature = "service"))]
    pub(crate) async fn record_run_baseline(
        &self,
        run_id: i64,
        path: String,
        bytes: Option<Vec<u8>>,
    ) -> Result<()> {
        self.work(move |db| journal::record_run_baseline(db, run_id, &path, bytes.as_deref()))
            .await
    }

    #[cfg(all(windows, feature = "service"))]
    pub(crate) async fn record_run_baselines_batch(
        &self,
        run_id: i64,
        entries: RunBaselines,
    ) -> Result<()> {
        self.work(move |db| journal::record_run_baselines_batch(db, run_id, &entries))
            .await
    }

    #[cfg(all(windows, feature = "service"))]
    pub(crate) async fn load_run_baselines(&self, run_id: i64) -> Result<RunBaselines> {
        self.read_work(move |db| journal::load_run_baselines(db, run_id))
            .await
    }

    #[cfg(all(unix, feature = "service", feature = "workspace"))]
    pub(crate) async fn unix_edits(
        &self,
        run_id: i64,
        edits: Vec<optimal_workspace::EditRecord>,
        terminal: bool,
    ) -> Result<Vec<optimal_workspace::EditRecord>> {
        self.work(move |db| journal::unix_edits(db, run_id, edits, terminal))
            .await
    }

    #[cfg(feature = "service")]
    pub(crate) async fn record_run_summary(
        &self,
        run_id: i64,
        summary: optimal_core::presentation::diff::RunEditSummary,
        combined_diff: String,
    ) -> Result<()> {
        self.work(move |db| journal::record_run_summary(db, run_id, summary, &combined_diff))
            .await
    }

    #[cfg(feature = "service")]
    pub(crate) async fn load_run_undo_plan(
        &self,
        key: SessionKey,
        run_id: i64,
    ) -> Result<RunUndoPlan> {
        self.read_work(move |db| journal::load_run_undo_plan(db, &key, run_id))
            .await
    }

    #[cfg(feature = "service")]
    pub(crate) async fn load_revert_message_plan(
        &self,
        key: SessionKey,
        event_id: i64,
    ) -> Result<RevertMessagePlan> {
        self.read_work(move |db| journal::load_revert_message_plan(db, &key, event_id))
            .await
    }

    #[cfg(feature = "service")]
    pub(crate) async fn rewind_branch_to_event(
        &self,
        key: SessionKey,
        event_id: i64,
    ) -> Result<(String, i64)> {
        self.work(move |db| journal::rewind_branch_to_event(db, &key, event_id))
            .await
    }

    #[cfg(feature = "service")]
    pub(crate) async fn record_run_undone(&self, key: SessionKey, run_ids: Vec<i64>) -> Result<()> {
        self.work(move |db| journal::record_runs_undone(db, &key, &run_ids))
            .await
    }

    #[cfg(feature = "service")]
    pub(crate) async fn record_suggestion_usage(
        &self,
        key: SessionKey,
        record: SuggestionUsageRecord,
    ) -> Result<()> {
        self.work(move |db| suggestion::record_suggestion_usage(db, &key, &record))
            .await
    }

    #[cfg(all(test, feature = "service"))]
    pub(crate) async fn suggestion_usage_for_session(
        &self,
        session: &str,
    ) -> Result<Vec<SuggestionUsageRecord>> {
        let session = session.to_owned();
        self.read_work(move |db| suggestion::suggestion_usage_for_session(db, &session))
            .await
    }

    #[cfg(all(test, feature = "service"))]
    pub(crate) async fn seed_suggestion_fixture(&self, sql: &'static str) -> Result<()> {
        self.work(move |conn| {
            conn.execute_batch(sql)?;
            Ok(())
        })
        .await
    }

    #[cfg(feature = "service")]
    pub(crate) async fn has_pending_decision(&self, key: SessionKey) -> Result<bool> {
        self.read_work(move |db| suggestion::has_pending_decision(db, &key))
            .await
    }

    #[cfg(feature = "service")]
    pub(crate) async fn load_branch_for_suggestion(
        &self,
        key: SessionKey,
    ) -> Result<Option<(SessionConfig, Vec<Message>, Option<Checkpoint>)>> {
        self.read_work(move |db| {
            Ok(
                suggestion::load_branch_for_suggestion(db, &key)?.map(|(config, projection)| {
                    (
                        config,
                        projection.history,
                        projection.checkpoints.into_iter().last(),
                    )
                }),
            )
        })
        .await
    }

    #[cfg(feature = "service")]
    pub(crate) async fn resolve_plan(
        &self,
        key: SessionKey,
        plan_id: String,
        action: optimal_core::planning::PlanAction,
    ) -> Result<optimal_core::planning::ImplementationPlan> {
        self.work(move |db| journal::resolve_plan(db, &key, &plan_id, &action))
            .await
    }

    #[cfg(feature = "service")]
    pub(crate) async fn plan_objective(&self, run_id: i64) -> Result<String> {
        self.read_work(move |db| {
            let mut current = run_id;
            loop {
                let prior: Option<i64> = db.query_row(
                    "SELECT p.run_id FROM runs r LEFT JOIN implementation_plans p
                     ON p.branch_id = r.branch_id AND p.id = json_extract(r.spec, '$.scope.revision_plan_id')
                     WHERE r.id = ?1",
                    [current],
                    |row| row.get(0),
                )?;
                match prior {
                    Some(id) if id < current => current = id,
                    _ => break,
                }
            }
            let mut stmt = db.prepare_cached(
                "SELECT payload FROM events WHERE run_id = ?1 AND kind = 'message' ORDER BY id"
            )?;
            let mut rows = stmt.query([current])?;
            while let Some(row) = rows.next()? {
                let message: Message = serde_json::from_str(&row.get::<_, String>(0)?)?;
                if message.role == Role::User {
                    return Ok(message.content.into_iter().filter_map(|block| match block {
                        optimal_core::model::Content::Text { text } => Some(text),
                        _ => None,
                    }).collect::<Vec<_>>().join("\n"));
                }
            }
            Ok(String::new())
        }).await
    }

    #[cfg(feature = "service")]
    pub(crate) async fn load_plan(
        &self,
        key: SessionKey,
        plan_id: String,
    ) -> Result<optimal_core::planning::ImplementationPlan> {
        self.read_work(move |db| journal::load_plan(db, &key, &plan_id))
            .await
    }

    #[cfg(feature = "service")]
    pub(crate) async fn suspended_plan_id(&self, key: SessionKey) -> Result<Option<String>> {
        self.read_work(move |db| {
            Ok(db
                .prepare_cached(
                    "SELECT rp.plan_id
                     FROM run_plans rp
                     JOIN runs r ON r.id = rp.run_id
                     JOIN branches b ON b.id = r.branch_id
                     JOIN sessions s ON s.id = b.session_id
                     WHERE s.name = ?1 AND b.name = ?2 AND r.status = 'waiting'
                     ORDER BY r.id DESC LIMIT 1",
                )?
                .query_row(params![key.session, key.branch], |row| row.get(0))
                .optional()?)
        })
        .await
    }
}

pub struct SqliteSessionStore {
    database: Database,
    branch: i64,
    run: Option<i64>,
    last_run: Option<i64>,
    previews: bool,
    projection: journal::Projection,
    lease: Arc<File>,
    approval_input: Option<mpsc::Sender<(i64, oneshot::Sender<Decision>)>>,
    run_observer: Option<Arc<AtomicI64>>,
    plan_id: Option<String>,
}

impl SqliteSessionStore {
    pub fn with_approval_input(
        mut self,
        input: mpsc::Sender<(i64, oneshot::Sender<Decision>)>,
    ) -> Self {
        self.approval_input = Some(input);
        self
    }

    pub fn with_previews(mut self) -> Self {
        self.previews = true;
        self
    }

    #[cfg(feature = "service")]
    pub(crate) fn with_run_observer(mut self, observer: Arc<AtomicI64>) -> Self {
        self.run_observer = Some(observer);
        self
    }

    #[cfg(feature = "service")]
    pub(crate) fn with_plan(mut self, plan_id: Option<String>) -> Self {
        self.plan_id = plan_id;
        self
    }

    #[cfg(feature = "service")]
    pub(crate) fn last_run_id(&self) -> Option<i64> {
        self.run.or(self.last_run)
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
    fn approval_updates(&self) -> Option<tokio::sync::watch::Receiver<()>> {
        Some(self.database.approval_updates.subscribe())
    }
    fn request_decision(&mut self, id: i64) -> BoxFuture<'_, StoreResult<()>> {
        store_future(async move {
            if let Some(input) = self.approval_input.as_ref() {
                let (tx, rx) = oneshot::channel();
                input
                    .send((id, tx))
                    .await
                    .map_err(|_| error("approval input closed"))?;
                let decision = rx
                    .await
                    .map_err(|_| error("invalid, mismatched or closed approval input"))?;
                let recorded = self.database.resolve(id, decision).await?;
                if recorded != decision {
                    return Err(error(
                        "approval was already resolved with a different decision",
                    ));
                }
            }
            Ok(())
        })
    }
    fn resolve_decision_direct(
        &mut self,
        id: i64,
        bound: &BoundCall,
    ) -> BoxFuture<'_, StoreResult<Option<CallState>>> {
        let bound = bound.clone();
        store_future(async move {
            if let Some(input) = self.approval_input.as_ref() {
                let (tx, rx) = oneshot::channel();
                input
                    .send((id, tx))
                    .await
                    .map_err(|_| error("approval input closed"))?;
                let decision = rx
                    .await
                    .map_err(|_| error("invalid, mismatched or closed approval input"))?;
                let (recorded, state) = self.database.resolve_bound(id, bound, decision).await?;
                if recorded != decision {
                    return Err(error(
                        "approval was already resolved with a different decision",
                    ));
                }
                return Ok(Some(state));
            }
            Ok(None)
        })
    }
    fn history(&self) -> &[Message] {
        &self.projection.history
    }
    fn task_start(&self) -> Option<usize> {
        self.projection.task_start
    }
    fn is_durable(&self) -> bool {
        true
    }

    fn suspended_spec(&mut self) -> BoxFuture<'_, StoreResult<Option<RunSpec>>> {
        store_future(async move {
            let branch = self.branch;
            self.work(move |db| {
                let spec = db
                    .prepare_cached("SELECT spec FROM runs WHERE branch_id=? AND status='waiting'")?
                    .query_row([branch], |row| row.get::<_, String>(0))
                    .optional()?;
                Ok(spec.as_deref().map(serde_json::from_str).transpose()?)
            })
            .await
        })
    }

    fn begin_preview(&mut self) -> BoxFuture<'_, StoreResult<Option<i64>>> {
        store_future(async move {
            if !self.previews {
                return Ok(None);
            }
            Ok(Some(next_preview_id()))
        })
    }

    fn append(&mut self, messages: Vec<Message>) -> BoxFuture<'_, StoreResult<()>> {
        store_future(async move {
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

    fn begin(
        &mut self,
        spec: RunSpec,
        resume: bool,
    ) -> BoxFuture<'_, StoreResult<Option<ToolBatch>>> {
        store_future(async move {
            if self.run.is_some() {
                return Err(error("this branch already has an active run"));
            }
            let branch = self.branch;
            let plan_id = self.plan_id.clone();
            let (run, batch, projection) = self
                .work(move |db| journal::begin(db, branch, spec, resume, plan_id.as_deref()))
                .await?;
            self.run = Some(run);
            self.last_run = Some(run);
            if let Some(observer) = &self.run_observer {
                observer.store(run, Ordering::Release);
            }
            self.projection = projection;
            Ok(batch)
        })
    }

    fn begin_with_prompt(
        &mut self,
        spec: RunSpec,
        prompt: Message,
    ) -> BoxFuture<'_, StoreResult<Option<ToolBatch>>> {
        store_future(async move {
            if self.run.is_some() {
                return Err(error("this branch already has an active run"));
            }
            let branch = self.branch;
            let plan_id = self.plan_id.clone();
            let (run, batch, projection) = self
                .work(move |db| {
                    journal::begin_with_prompt(db, branch, spec, plan_id.as_deref(), prompt)
                })
                .await?;
            self.run = Some(run);
            self.last_run = Some(run);
            if let Some(observer) = &self.run_observer {
                observer.store(run, Ordering::Release);
            }
            self.projection = projection;
            Ok(batch)
        })
    }

    fn propose(
        &mut self,
        assistant: Message,
        calls: Vec<BoundCall>,
    ) -> BoxFuture<'_, StoreResult<ToolBatch>> {
        store_future(async move {
            let run = self.run()?;
            self.work(move |db| journal::propose(db, run, assistant, calls))
                .await
        })
    }

    fn propose_and_prepare(
        &mut self,
        assistant: Message,
        calls: Vec<BoundCall>,
        attempt: Option<ModelAttempt>,
        auto_decisions: Option<Vec<Decision>>,
        claim_and_start: bool,
    ) -> BoxFuture<'_, StoreResult<PreparedBatch>> {
        store_future(async move {
            let run = self.run()?;
            self.work(move |db| {
                journal::propose_and_prepare(
                    db,
                    run,
                    assistant,
                    calls,
                    attempt,
                    auto_decisions,
                    claim_and_start,
                )
            })
            .await
        })
    }

    fn call(
        &mut self,
        id: i64,
        bound: BoundCall,
        update: CallUpdate,
    ) -> BoxFuture<'_, StoreResult<CallState>> {
        store_future(async move {
            let run = self.run()?;
            self.work(move |db| journal::update(db, run, id, bound, update))
                .await
        })
    }

    fn claim_and_start(&mut self, id: i64, bound: BoundCall) -> BoxFuture<'_, StoreResult<()>> {
        self.claim_and_start_batch(vec![(id, bound)])
    }

    fn inspect_calls(
        &mut self,
        calls: Vec<(i64, BoundCall)>,
    ) -> BoxFuture<'_, StoreResult<Vec<CallState>>> {
        store_future(async move {
            let run = self.run()?;
            self.work(move |db| journal::inspect_batch(db, run, calls))
                .await
        })
    }

    fn decide_calls(
        &mut self,
        decisions: Vec<(i64, BoundCall, Decision)>,
    ) -> BoxFuture<'_, StoreResult<Vec<CallState>>> {
        store_future(async move {
            let run = self.run()?;
            self.work(move |db| journal::decide_batch(db, run, decisions))
                .await
        })
    }

    fn claim_and_start_batch(
        &mut self,
        calls: Vec<(i64, BoundCall)>,
    ) -> BoxFuture<'_, StoreResult<()>> {
        store_future(async move {
            let run = self.run()?;
            self.work(move |db| journal::claim_and_start_batch(db, run, calls))
                .await
        })
    }

    fn record_batch(&mut self, entries: Vec<ToolRecordEntry>) -> BoxFuture<'_, StoreResult<()>> {
        store_future(async move {
            let run = self.run()?;
            self.work(move |db| journal::record_batch(db, run, entries))
                .await
        })
    }

    fn close_batch(&mut self, _messages: Vec<Message>) -> BoxFuture<'_, StoreResult<()>> {
        store_future(async move {
            let run = self.run()?;
            let stored = self.work(move |db| journal::close(db, run)).await?;
            self.projection.history.extend(stored);
            Ok(())
        })
    }

    fn record_and_close_batch(
        &mut self,
        entries: Vec<ToolRecordEntry>,
        _messages: Vec<Message>,
    ) -> BoxFuture<'_, StoreResult<()>> {
        store_future(async move {
            let run = self.run()?;
            let stored = self
                .work(move |db| journal::record_and_close_batch(db, run, entries))
                .await?;
            self.projection.history.extend(stored);
            Ok(())
        })
    }

    fn wait_for_question(&mut self, id: i64) -> BoxFuture<'_, StoreResult<()>> {
        store_future(async move {
            let run = self.run()?;
            let updates = self.database.question_updates.clone();
            loop {
                let changed = updates.notified();
                tokio::pin!(changed);
                changed.as_mut().enable();
                if self
                    .database
                    .read_work(move |db| journal::question_answered(db, run, id))
                    .await?
                {
                    return Ok(());
                }
                changed.await;
            }
        })
    }

    fn park_questions(&mut self) -> BoxFuture<'_, StoreResult<()>> {
        store_future(async move {
            let run = self.run()?;
            self.work(move |db| journal::park_questions(db, run))
                .await?;
            self.run = None;
            Ok(())
        })
    }

    fn finish(
        &mut self,
        status: RunStatus,
        final_message: Option<Message>,
    ) -> BoxFuture<'_, StoreResult<()>> {
        self.finish_run(status, final_message, true)
    }

    fn finish_run(
        &mut self,
        status: RunStatus,
        final_message: Option<Message>,
        reconcile_in_progress: bool,
    ) -> BoxFuture<'_, StoreResult<()>> {
        self.finish_run_with_attempt(status, final_message, reconcile_in_progress, None)
    }

    fn finish_run_with_attempt(
        &mut self,
        status: RunStatus,
        final_message: Option<Message>,
        reconcile_in_progress: bool,
        attempt: Option<ModelAttempt>,
    ) -> BoxFuture<'_, StoreResult<()>> {
        store_future(async move {
            let run = self.run()?;
            let appended = self
                .work(move |db| {
                    journal::finish(
                        db,
                        run,
                        status,
                        final_message,
                        reconcile_in_progress,
                        attempt,
                    )
                })
                .await?;
            self.run = None;
            self.projection.history.extend(appended);
            Ok(())
        })
    }

    fn checkpoints(&self) -> &[Checkpoint] {
        &self.projection.checkpoints
    }

    fn record_model_attempt(&mut self, attempt: ModelAttempt) -> BoxFuture<'_, StoreResult<()>> {
        store_future(async move {
            let run = self.run()?;
            self.work(move |db| journal::model_attempt(db, run, &attempt))
                .await
        })
    }

    fn record_rejected_proposal(
        &mut self,
        proposal: RejectedProposal,
    ) -> BoxFuture<'_, StoreResult<()>> {
        store_future(async move {
            let run = self.run()?;
            self.work(move |db| journal::record_rejected_proposal(db, run, proposal))
                .await
        })
    }

    fn record_tool_correction(
        &mut self,
        correction: ToolCorrection,
    ) -> BoxFuture<'_, StoreResult<()>> {
        store_future(async move {
            let run = self.run()?;
            self.work(move |db| journal::record_tool_correction(db, run, correction))
                .await
        })
    }

    fn record_tool_dispatch(&mut self, dispatch: ToolDispatch) -> BoxFuture<'_, StoreResult<()>> {
        store_future(async move {
            let run = self.run()?;
            self.work(move |db| journal::tool_dispatch(db, run, &dispatch))
                .await
        })
    }

    fn save_checkpoint(&mut self, checkpoint: Checkpoint) -> BoxFuture<'_, StoreResult<()>> {
        store_future(async move {
            let run = self.run()?;
            let saved = self
                .work(move |db| {
                    journal::checkpoint(db, run, &checkpoint)?;
                    Ok(checkpoint)
                })
                .await?;
            self.projection.checkpoints.push(saved);
            Ok(())
        })
    }

    fn apply_task_command(
        &mut self,
        command: optimal_core::planning::TaskCommand,
    ) -> BoxFuture<'_, StoreResult<optimal_core::planning::TaskList>> {
        store_future(async move {
            let run = self.run()?;
            self.work(move |db| journal::apply_task_command(db, run, command))
                .await
        })
    }

    fn apply_plan_command(
        &mut self,
        command: optimal_core::planning::PlanCommand,
    ) -> BoxFuture<'_, StoreResult<optimal_core::planning::ImplementationPlan>> {
        store_future(async move {
            let run = self.run()?;
            self.work(move |db| journal::apply_plan_command(db, run, command))
                .await
        })
    }

    fn current_run_open_tasks(
        &mut self,
    ) -> BoxFuture<'_, StoreResult<Option<optimal_core::planning::OpenTaskSummary>>> {
        store_future(async move {
            let Some(run) = self.run else {
                return Ok(None);
            };
            self.work(move |db| journal::current_run_open_tasks(db, run))
                .await
        })
    }

    fn current_run_has_task_list(&mut self) -> BoxFuture<'_, StoreResult<Option<bool>>> {
        store_future(async move {
            let Some(run) = self.run else {
                return Ok(None);
            };
            self.work(move |db| journal::current_run_has_task_list(db, run))
                .await
        })
    }

    fn current_run_has_plan(&mut self) -> BoxFuture<'_, StoreResult<Option<bool>>> {
        store_future(async move {
            let Some(run) = self.run else {
                return Ok(None);
            };
            self.work(move |db| journal::current_run_has_plan(db, run))
                .await
        })
    }

    fn record_premature_stop_gate(
        &mut self,
        gate_event: PrematureStopGateEvent,
    ) -> BoxFuture<'_, StoreResult<()>> {
        store_future(async move {
            let run = self.run()?;
            self.work(move |db| journal::record_premature_stop_gate(db, run, &gate_event))
                .await
        })
    }
}

fn database_path_with_freshness(path: &Path, create: bool) -> Result<(PathBuf, bool)> {
    match std::fs::canonicalize(path) {
        Ok(path) => Ok((path, false)),
        Err(reason) if reason.kind() == std::io::ErrorKind::NotFound && create => {
            let name = path
                .file_name()
                .ok_or_else(|| error("a database file name is required"))?;
            let parent = path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            let resolved = std::fs::canonicalize(parent)
                .map_err(|_| error("could not resolve the database directory"))?
                .join(name);
            let created = stage_new_database_checked(&resolved)?;
            let canonical = std::fs::canonicalize(resolved)
                .map_err(|_| error("could not resolve the new database"))?;
            Ok((canonical, created))
        }
        Err(_) => Err(error("could not resolve the database path")),
    }
}

fn create_schema(tx: &rusqlite::Transaction<'_>) -> Result<()> {
    tx.execute_batch(include_str!("sqlite/migrations/schema_v11.sql"))?;
    tx.execute_batch(include_str!("sqlite/migrations/unix_edits.sql"))?;
    tx.execute_batch(include_str!("sqlite/migrations/suggestion_usage.sql"))?;
    tx.execute_batch(include_str!("sqlite/migrations/branch_rewound.sql"))?;
    tx.execute_batch(include_str!("sqlite/migrations/subagents.sql"))?;
    tx.pragma_update(None, "application_id", APPLICATION_ID)?;
    tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    Ok(())
}

#[cfg(test)]
fn stage_new_database(path: &Path) -> Result<()> {
    stage_new_database_checked(path).map(drop)
}

fn stage_new_database_checked(path: &Path) -> Result<bool> {
    let parent = path
        .parent()
        .ok_or_else(|| error("missing database directory"))?;
    let staged = tempfile::NamedTempFile::new_in(parent)
        .map_err(|_| error("could not stage a new database"))?;
    let mut db = Connection::open_with_flags(staged.path(), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    db.execute_batch(
        "PRAGMA synchronous=OFF; PRAGMA journal_mode=MEMORY; PRAGMA foreign_keys=ON;",
    )?;
    let tx = db.transaction()?;
    create_schema(&tx)?;
    tx.commit()?;
    let mode: String = db.query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))?;
    if mode != "wal" {
        return Err(error("SQLite could not enable WAL"));
    }
    db.close().map_err(|(_, err)| err)?;
    staged
        .as_file()
        .sync_all()
        .map_err(|_| error("could not flush the new database"))?;
    match staged.persist_noclobber(path) {
        Ok(_) => Ok(true),
        Err(err) if err.error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(_) => Err(error("could not publish the new database")),
    }
}

fn attach_session_on_worker(
    db: &mut Connection,
    session: &str,
    name: &str,
    was_fresh: bool,
    recover_all: bool,
) -> Result<(i64, journal::Projection)> {
    if !was_fresh && recover_all {
        journal::recover(db)?;
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if recover_all {
        tx.prepare_cached("INSERT OR IGNORE INTO sessions(name) VALUES (?)")?
            .execute([session])?;
        tx.prepare_cached(
            "INSERT OR IGNORE INTO branches(session_id,name)
             SELECT id,'main' FROM sessions WHERE name=?",
        )?
        .execute([session])?;
    }
    let branch = branch_id(&tx, session, name)?;
    if !was_fresh && !recover_all {
        journal::recover_branch(&tx, Some(branch))?;
    }
    let projection = if was_fresh {
        journal::Projection::default()
    } else {
        journal::load_branch(&tx, branch)?
    };
    tx.commit()?;
    Ok((branch, projection))
}

#[cfg(any(test, feature = "service"))]
fn connect(path: &Path, create: bool) -> Result<Connection> {
    connect_with_freshness_hint(path, create, false).map(|(db, _)| db)
}

fn connect_with_freshness_hint(
    path: &Path,
    create: bool,
    created_fresh: bool,
) -> Result<(Connection, bool)> {
    let flags = if create {
        OpenFlags::default()
    } else {
        OpenFlags::default() - OpenFlags::SQLITE_OPEN_CREATE
    };
    let mut db = Connection::open_with_flags(path, flags)?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.set_prepared_statement_cache_capacity(STATEMENT_CACHE_CAPACITY);
    if created_fresh {
        db.execute_batch(
            "PRAGMA foreign_keys=ON;
             PRAGMA synchronous=NORMAL;
             PRAGMA temp_store=MEMORY;
             PRAGMA cache_size=-65536;
             PRAGMA mmap_size=268435456;
             PRAGMA wal_autocheckpoint=2048;",
        )?;
        return Ok((db, true));
    }
    let initial_version =
        db.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))?;
    let initial_app = db.pragma_query_value(None, "application_id", |row| row.get::<_, i64>(0))?;
    if !matches!(
        (initial_app, initial_version),
        (0, 0) | (APPLICATION_ID, 1..=SCHEMA_VERSION)
    ) {
        return Err(error("unsupported SQLite session schema version"));
    }
    let mode = db.query_row("PRAGMA journal_mode=WAL", [], |row| row.get::<_, String>(0))?;
    if mode != "wal" {
        return Err(error("SQLite could not enable WAL"));
    }
    db.execute_batch(
        "PRAGMA foreign_keys=ON;
         PRAGMA synchronous=NORMAL;
         PRAGMA temp_store=MEMORY;
         PRAGMA cache_size=-65536;
         PRAGMA mmap_size=268435456;
         PRAGMA wal_autocheckpoint=2048;",
    )?;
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
            create_schema(&tx)?;
            tx.commit()?;
            return Ok((db, true));
        }
        (APPLICATION_ID, 1..=SCHEMA_VERSION) => (),
        _ => return Err(error("unsupported SQLite session schema version")),
    }
    migrate_from_version(&tx, version)?;
    tx.commit()?;
    Ok((db, false))
}

fn migrate_from_version(tx: &rusqlite::Transaction<'_>, version: i64) -> Result<()> {
    if version < 2 {
        tx.execute_batch(include_str!("sqlite/migrations/desktop.sql"))?;
        tx.pragma_update(None, "user_version", 2)?;
    }
    if version < 3 {
        tx.execute_batch(include_str!("sqlite/migrations/history.sql"))?;
        tx.pragma_update(None, "user_version", 3)?;
    }
    if version < 4 {
        tx.execute_batch(
            "CREATE TABLE provider_jobs (
            provider TEXT NOT NULL,
            model TEXT NOT NULL,
            job TEXT NOT NULL,
            status TEXT NOT NULL,
            PRIMARY KEY (provider, job)
        );",
        )?;
        tx.pragma_update(None, "user_version", 4)?;
    }
    if version < 5 {
        tx.execute_batch(include_str!("sqlite/migrations/run_edits.sql"))?;
        tx.pragma_update(None, "user_version", 5)?;
    }
    if version < 6 {
        tx.execute_batch(include_str!("sqlite/migrations/run_timings.sql"))?;
        tx.pragma_update(None, "user_version", 6)?;
    }
    if version < 7 {
        tx.execute_batch(include_str!("sqlite/migrations/run_checkpoints.sql"))?;
        tx.pragma_update(None, "user_version", 7)?;
    }
    if version < 8 {
        tx.execute_batch(include_str!("sqlite/migrations/planning.sql"))?;
        tx.pragma_update(None, "user_version", 8)?;
    }
    if version < 9 {
        tx.execute_batch(include_str!("sqlite/migrations/questions.sql"))?;
        tx.pragma_update(None, "user_version", 9)?;
    }
    if version < 10 {
        tx.execute_batch(include_str!("sqlite/migrations/delete_indexes.sql"))?;
        tx.pragma_update(None, "user_version", 10)?;
    }
    if version < 11 {
        tx.execute_batch(include_str!("sqlite/migrations/opt_v11.sql"))?;
        tx.pragma_update(None, "user_version", 11)?;
    }
    if version < 12 {
        let has_unix_root: bool = tx
            .prepare("SELECT 1 FROM pragma_table_info('run_baselines') WHERE name = 'unix_root'")?
            .exists([])?;
        if !has_unix_root {
            tx.execute_batch(include_str!("sqlite/migrations/unix_edits.sql"))?;
        }
        tx.pragma_update(None, "user_version", 12)?;
    }
    if version < 13 {
        let has_table: bool = tx
            .prepare("SELECT 1 FROM sqlite_schema WHERE type='table' AND name='suggestion_usage'")?
            .exists([])?;
        if !has_table {
            tx.execute_batch(include_str!("sqlite/migrations/suggestion_usage.sql"))?;
        }
        tx.pragma_update(None, "user_version", 13)?;
    }
    if version < 14 {
        let has_rewound: bool = tx
            .prepare("SELECT 1 FROM pragma_table_info('branches') WHERE name = 'rewound'")?
            .exists([])?;
        if !has_rewound {
            tx.execute_batch(include_str!("sqlite/migrations/branch_rewound.sql"))?;
        }
        tx.pragma_update(None, "user_version", 14)?;
    }
    if version < 15 {
        tx.execute_batch(include_str!("sqlite/migrations/subagents.sql"))?;
        tx.pragma_update(None, "user_version", 15)?;
    }
    Ok(())
}

fn connect_read_only(path: &Path) -> Result<Connection> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.set_prepared_statement_cache_capacity(STATEMENT_CACHE_CAPACITY);
    db.execute_batch(
        "PRAGMA query_only=ON;
         PRAGMA temp_store=MEMORY;
         PRAGMA cache_size=-32768;
         PRAGMA mmap_size=268435456;",
    )?;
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
    db.prepare_cached(
        "SELECT branches.id FROM branches JOIN sessions ON sessions.id=branches.session_id
        WHERE sessions.name=?1 AND branches.name=?2",
    )?
    .query_row(params![session, branch], |row| row.get(0))
    .optional()?
    .ok_or_else(|| error("session branch was not found"))
}

fn error(message: &str) -> StorageError {
    StorageError(message.into())
}

impl From<rusqlite::Error> for StorageError {
    fn from(value: rusqlite::Error) -> Self {
        let code = value.sqlite_error_code();
        Self(format!("SQLite operation failed ({code:?})"))
    }
}

impl From<serde_json::Error> for StorageError {
    fn from(_: serde_json::Error) -> Self {
        error("invalid session journal payload")
    }
}

#[cfg(test)]
mod schema_tests {
    use super::*;

    #[test]
    fn staged_database_is_standalone_and_never_replaces_an_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.sqlite");
        stage_new_database(&path).unwrap();
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        let db = connect(&path, false).unwrap();
        let mode: String = db
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .unwrap();
        let sync: i64 = db
            .query_row("PRAGMA synchronous", [], |row| row.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
        assert_eq!(sync, 1);
        db.execute("INSERT INTO sessions(name) VALUES ('keep')", [])
            .unwrap();
        drop(db);
        stage_new_database(&path).unwrap();
        let reopened = connect(&path, false).unwrap();
        let name: String = reopened
            .query_row("SELECT name FROM sessions", [], |row| row.get(0))
            .unwrap();
        assert_eq!(name, "keep");
        let integrity: String = reopened
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))
            .unwrap();
        assert_eq!(integrity, "ok");
    }

    #[tokio::test]
    async fn concurrent_first_open_uses_one_session_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.sqlite");
        assert!(Database::open_existing(&path).await.is_err());
        assert!(!path.exists());
        let (left, right) = tokio::try_join!(Database::open(&path), Database::open(&path)).unwrap();
        drop(left.attach("shared", "main").await.unwrap());
        assert!(right.replay("shared", 0).await.unwrap().is_empty());
    }

    #[cfg(feature = "service")]
    #[tokio::test]
    async fn service_lease_is_shared_without_creating_an_unconfigured_branch() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path().join("sessions.sqlite"))
            .await
            .unwrap();
        let mut shared = Weak::new();
        let lease = db.share_execution(&mut shared).await.unwrap();
        let second = db.share_execution(&mut shared).await.unwrap();
        assert!(Arc::ptr_eq(&lease, &second));
        assert!(db.attach_service("missing", "main", second).await.is_err());
        assert!(db.recover().await.is_err());
        drop(lease);
        db.recover().await.unwrap();
        assert!(db.attach("standalone", "main").await.is_ok());
    }

    #[tokio::test]
    async fn readers_grow_only_on_overlapping_jobs() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path().join("sessions.sqlite"))
            .await
            .unwrap();
        let readers = || db.read_pool.threads.lock().unwrap().len();
        assert_eq!(readers(), 0);
        for _ in 0..3 {
            db.read_work(|db| {
                assert!(db.is_readonly(rusqlite::DatabaseName::Main)?);
                Ok(())
            })
            .await
            .unwrap();
        }
        assert_eq!(readers(), 1);
        let other = db.clone();
        let (ready, started) = oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let blocked = tokio::spawn(async move {
            other
                .read_work(move |_| {
                    ready.send(()).unwrap();
                    wait.recv_timeout(Duration::from_secs(10)).unwrap();
                    Ok(())
                })
                .await
        });
        started.await.unwrap();
        db.read_work(|_| Ok(())).await.unwrap();
        assert_eq!(readers(), 2);
        release.send(()).unwrap();
        blocked.await.unwrap().unwrap();
    }

    #[test]
    fn consolidated_schema_matches_sequential_migrations() {
        let dir = tempfile::tempdir().unwrap();
        let seq_path = dir.path().join("seq.sqlite");
        let seq = Connection::open(&seq_path).unwrap();
        seq.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")
            .unwrap();
        {
            let tx = seq.unchecked_transaction().unwrap();
            tx.execute_batch(include_str!("sqlite/migrations/schema.sql"))
                .unwrap();
            tx.pragma_update(None, "application_id", APPLICATION_ID)
                .unwrap();
            tx.pragma_update(None, "user_version", 1).unwrap();
            migrate_from_version(&tx, 1).unwrap();
            tx.commit().unwrap();
        }
        let fast_path = dir.path().join("fast.sqlite");
        let fast = connect(&fast_path, true).unwrap();

        let dump = |conn: &Connection| -> Vec<(String, String, String)> {
            let mut stmt = conn
                .prepare(
                    "SELECT type, name, COALESCE(sql, '') FROM sqlite_schema
                     WHERE name NOT LIKE 'sqlite_autoindex%' AND name NOT IN ('sqlite_sequence', 'sqlite_stat1', 'sqlite_stat4')
                     ORDER BY type, name",
                )
                .unwrap();
            stmt.query_map([], |r| {
                let sql: String = r.get(2)?;
                Ok((r.get(0)?, r.get(1)?, sql.replace("\r\n", "\n")))
            })
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
        };
        assert_eq!(dump(&fast), dump(&seq));
        let v_fast: i64 = fast
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        let v_seq: i64 = seq
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(v_fast, SCHEMA_VERSION);
        assert_eq!(v_fast, v_seq);
    }
}
