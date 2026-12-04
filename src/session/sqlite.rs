//! SQLite storage on a bounded, dedicated blocking worker.

mod backup;
#[cfg(feature = "service")]
mod feed;
#[cfg(feature = "service")]
mod history;
mod journal;
pub use backup::backup_database;
#[cfg(feature = "service")]
pub use feed::{FeedHead, SessionConfig, SessionEntry, SessionKey};

use super::*;
use crate::model::Role;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use std::{
    fs::{File, OpenOptions},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    },
    thread,
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};

#[cfg(feature = "service")]
use std::sync::Weak;

#[cfg(feature = "service")]
pub(crate) type RunBaselines = Vec<(String, Option<Vec<u8>>)>;

#[cfg(feature = "service")]
pub(crate) struct CascadeRestoreItem {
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

type Job = Box<dyn FnOnce(&mut Connection) + Send>;
type Result<T> = StoreResult<T>;
const APPLICATION_ID: i64 = 0x4f50_544d;
const SCHEMA_VERSION: i64 = 9;

#[derive(Clone)]
pub struct Database {
    worker: Arc<Worker>,
    path: PathBuf,
    question_updates: Arc<tokio::sync::Notify>,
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
            question_updates: Arc::default(),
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
            last_run: None,
            previews: false,
            projection,
            lease,
            run_observer: None,
            plan_id: None,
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
            let destination: i64 = tx.query_row(
                "INSERT INTO branches(session_id,name,head)
                SELECT session_id,?1,head FROM branches WHERE id=?2 RETURNING id",
                params![branch, source],
                |row| row.get(0),
            )?;
            tx.execute(
                "INSERT INTO desktop_history_events
                SELECT ?1,sequence,event_id,kind,origin,summary,retired
                FROM desktop_history_events WHERE branch_id=?2",
                params![destination, source],
            )?;
            tx.execute(
                "INSERT INTO implementation_plans
                SELECT id,session_id,?1,run_id,created_sequence,last_sequence,title,content_artifact,status,feedback,created_at_ms,updated_at_ms
                FROM implementation_plans WHERE branch_id=?2",
                params![destination, source],
            )?;
            tx.execute(
                "INSERT INTO task_lists
                SELECT id,session_id,?1,run_id,created_sequence,last_sequence,phase,created_at_ms,updated_at_ms
                FROM task_lists WHERE branch_id=?2",
                params![destination, source],
            )?;
            tx.execute(
                "INSERT INTO task_items
                SELECT ?1,list_id,id,position,description,status,failure_reason,created_at_ms,updated_at_ms
                FROM task_items WHERE branch_id=?2",
                params![destination, source],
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

    pub async fn answer_question(
        &self,
        session: &str,
        branch: &str,
        id: i64,
        answers: crate::questions::Answers,
    ) -> Result<(crate::questions::QuestionCard, bool)> {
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
    pub(crate) async fn waiting_question_run(
        &self,
        key: &SessionKey,
    ) -> Result<Option<(i64, RunSpec)>> {
        let key = key.clone();
        self.work(move |db| journal::waiting_question_run(db, &key.session, &key.branch))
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

    #[cfg(feature = "service")]
    pub(crate) async fn store_artifact(&self, bytes: Vec<u8>) -> Result<String> {
        self.work(move |db| journal::artifact(db, &bytes)).await
    }

    #[cfg(feature = "service")]
    pub(crate) async fn record_provider_job(
        &self,
        job: crate::providers::ProviderJob,
    ) -> Result<()> {
        self.work(move |db| {
            let changed = db.execute(
                "INSERT INTO provider_jobs(provider, model, job, status) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(provider, job) DO UPDATE SET status=excluded.status
                 WHERE model=excluded.model",
                params![job.provider, job.model, job.id, job.status],
            )?;
            if changed != 1 {
                return Err(error("the provider job belongs to a different model"));
            }
            Ok(())
        })
        .await
    }

    #[cfg(feature = "service")]
    pub(crate) async fn provider_jobs(&self) -> Result<Vec<crate::providers::ProviderJob>> {
        self.work(|db| {
            let mut sql = db.prepare("SELECT provider, model, job, status FROM provider_jobs ORDER BY rowid DESC LIMIT 100")?;
            let rows = sql.query_map([], |row| {
                Ok(crate::providers::ProviderJob { provider: row.get(0)?, model: row.get(1)?, id: row.get(2)?, status: row.get(3)? })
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
        self.work(move |db| {
            Ok(db
                .query_row(
                    "SELECT model FROM provider_jobs WHERE provider=?1 AND job=?2",
                    params![provider, job],
                    |row| row.get(0),
                )
                .optional()?)
        })
        .await
    }
    #[cfg(feature = "service")]
    pub(crate) async fn record_run_baseline(
        &self,
        run_id: i64,
        path: String,
        bytes: Option<Vec<u8>>,
    ) -> Result<()> {
        self.work(move |db| journal::record_run_baseline(db, run_id, &path, bytes.as_deref()))
            .await
    }

    #[cfg(feature = "service")]
    pub(crate) async fn load_run_baselines(&self, run_id: i64) -> Result<RunBaselines> {
        self.work(move |db| journal::load_run_baselines(db, run_id))
            .await
    }

    #[cfg(feature = "service")]
    pub(crate) async fn record_run_summary(
        &self,
        run_id: i64,
        summary: crate::presentation::diff::RunEditSummary,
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
        self.work(move |db| journal::load_run_undo_plan(db, &key, run_id))
            .await
    }

    #[cfg(feature = "service")]
    pub(crate) async fn record_run_undone(
        &self,
        key: SessionKey,
        run_ids: Vec<i64>,
    ) -> Result<()> {
        self.work(move |db| journal::record_runs_undone(db, &key, &run_ids))
            .await
    }

    #[cfg(feature = "service")]
    pub(crate) async fn resolve_plan(
        &self,
        key: SessionKey,
        plan_id: String,
        action: crate::planning::PlanAction,
    ) -> Result<crate::planning::ImplementationPlan> {
        self.work(move |db| journal::resolve_plan(db, &key, &plan_id, &action))
            .await
    }

    #[cfg(feature = "service")]
    pub(crate) async fn load_plan(
        &self,
        key: SessionKey,
        plan_id: String,
    ) -> Result<crate::planning::ImplementationPlan> {
        self.work(move |db| journal::load_plan(db, &key, &plan_id))
            .await
    }

    #[cfg(feature = "service")]
    pub(crate) async fn suspended_plan_id(&self, key: SessionKey) -> Result<Option<String>> {
        self.work(move |db| {
            Ok(db
                .query_row(
                    "SELECT rp.plan_id
                     FROM run_plans rp
                     JOIN runs r ON r.id = rp.run_id
                     JOIN branches b ON b.id = r.branch_id
                     JOIN sessions s ON s.id = b.session_id
                     WHERE s.name = ?1 AND b.name = ?2 AND r.status = 'waiting'
                     ORDER BY r.id DESC LIMIT 1",
                    params![key.session, key.branch],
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
    last_run: Option<i64>,
    previews: bool,
    projection: journal::Projection,
    lease: Arc<File>,
    run_observer: Option<Arc<AtomicI64>>,
    plan_id: Option<String>,
}

impl SqliteSessionStore {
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

    fn wait_for_question(&mut self, id: i64) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let run = self.run()?;
            let updates = self.database.question_updates.clone();
            loop {
                let changed = updates.notified();
                tokio::pin!(changed);
                changed.as_mut().enable();
                if self
                    .work(move |db| journal::question_answered(db, run, id))
                    .await?
                {
                    return Ok(());
                }
                changed.await;
            }
        })
    }

    fn park_questions(&mut self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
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

    fn claim_tool_correction(&mut self) -> BoxFuture<'_, Result<bool>> {
        Box::pin(async move {
            let run = self.run()?;
            self.work(move |db| journal::claim_tool_correction(db, run))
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

    fn apply_task_command(
        &mut self,
        command: crate::planning::TaskCommand,
    ) -> BoxFuture<'_, Result<crate::planning::TaskList>> {
        Box::pin(async move {
            let run = self.run()?;
            self.work(move |db| journal::apply_task_command(db, run, command))
                .await
        })
    }

    fn apply_plan_command(
        &mut self,
        command: crate::planning::PlanCommand,
    ) -> BoxFuture<'_, Result<crate::planning::ImplementationPlan>> {
        Box::pin(async move {
            let run = self.run()?;
            self.work(move |db| journal::apply_plan_command(db, run, command))
                .await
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
        (APPLICATION_ID, 1..=SCHEMA_VERSION) => (),
        _ => return Err(error("unsupported SQLite session schema version")),
    }
    if version < 2 {
        tx.execute_batch(include_str!("sqlite/desktop.sql"))?;
        tx.pragma_update(None, "user_version", 2)?;
    }
    if version < 3 {
        tx.execute_batch(include_str!("sqlite/history.sql"))?;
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
        tx.execute_batch(include_str!("sqlite/run_edits.sql"))?;
        tx.pragma_update(None, "user_version", 5)?;
    }
    if version < 6 {
        tx.execute_batch(include_str!("sqlite/run_timings.sql"))?;
        tx.pragma_update(None, "user_version", 6)?;
    }
    if version < 7 {
        tx.execute_batch(include_str!("sqlite/run_checkpoints.sql"))?;
        tx.pragma_update(None, "user_version", 7)?;
    }
    if version < 8 {
        tx.execute_batch(include_str!("sqlite/planning.sql"))?;
        tx.pragma_update(None, "user_version", 8)?;
    }
    if version < 9 {
        tx.execute_batch(include_str!("sqlite/questions.sql"))?;
        tx.pragma_update(None, "user_version", 9)?;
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
