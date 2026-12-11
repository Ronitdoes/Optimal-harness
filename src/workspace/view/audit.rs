use super::{Error, MAX_AUDIT_ENTRIES, Result, paths};
use crate::workspace::{AUDIT_STAGE, SubprocessDeadline};
use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, SyncSender, TrySendError},
    },
    thread,
    time::{Duration, Instant},
};

const MAX_WORKERS: usize = 8;
const BATCH_SIZE: usize = 32;
const QUEUE_RECHECK: Duration = Duration::from_millis(5);
const MAX_ACTIVE_AUDITS: usize = 4;
static ACTIVE_AUDITS: AtomicUsize = AtomicUsize::new(0);

struct AuditSlot(&'static AtomicUsize);

impl Drop for AuditSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

struct PinnedDirectory {
    _handle: File,
    _parent: Option<Arc<PinnedDirectory>>,
}

struct Leaf {
    path: PathBuf,
    _parent: Option<Arc<PinnedDirectory>>,
}

pub(super) fn source(root: Arc<paths::Root>, deadline: SubprocessDeadline<'_>) -> Result<()> {
    run_bounded(&ACTIVE_AUDITS, deadline, move |deadline| {
        scan_source(&root, deadline, paths::audit_leaf)
    })
}

fn run_bounded(
    active: &'static AtomicUsize,
    deadline: SubprocessDeadline<'_>,
    scan: impl FnOnce(SubprocessDeadline<'_>) -> Result<()> + Send + 'static,
) -> Result<()> {
    loop {
        deadline.check(Error::SetupTimeout(AUDIT_STAGE))?;
        if active
            .try_update(Ordering::Acquire, Ordering::Relaxed, |count| {
                (count < MAX_ACTIVE_AUDITS).then_some(count + 1)
            })
            .is_ok()
        {
            break;
        }
        thread::sleep(recheck_interval(deadline));
    }
    let slot = AuditSlot(active);
    let cancel = deadline.cancel.child_token();
    let _cancel_on_return = cancel.clone().drop_guard();
    let until = deadline.until;
    let (send, receive) = mpsc::sync_channel(1);
    // A stalled native I/O call can keep this read-only audit alive. Its
    // slot and pinned handles stay with the worker until it actually exits.
    thread::Builder::new()
        .name("optimal-acl-audit".into())
        .spawn(move || {
            let _slot = slot;
            let result = scan(SubprocessDeadline {
                cancel: &cancel,
                until,
            });
            let _ = send.send(result);
        })
        .map_err(|_| Error::ScopeUnavailable)?;
    loop {
        deadline.check(Error::SetupTimeout(AUDIT_STAGE))?;
        match receive.recv_timeout(recheck_interval(deadline)) {
            Ok(result) => {
                deadline.check(Error::SetupTimeout(AUDIT_STAGE))?;
                return result;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => (),
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(Error::ScopeUnavailable),
        }
    }
}

fn recheck_interval(deadline: SubprocessDeadline<'_>) -> Duration {
    QUEUE_RECHECK.min(deadline.until.saturating_duration_since(Instant::now()))
}

fn scan_source(
    root: &paths::Root,
    deadline: SubprocessDeadline<'_>,
    audit_leaf: impl Fn(&Path) -> Result<()> + Sync,
) -> Result<()> {
    deadline.check(Error::SetupTimeout(AUDIT_STAGE))?;
    paths::audit_acl(root.root_handle())?;
    let root = root.directory(&paths::Relative::parse(".")?)?;
    let workers = thread::available_parallelism().map_or(1, |count| count.get().min(MAX_WORKERS));
    let (send, receive) = mpsc::sync_channel::<Vec<Leaf>>(workers * 2);
    let receive = Arc::new(Mutex::new(receive));
    let failure = Mutex::new(None);
    let failed = AtomicBool::new(false);
    let producer = thread::current();

    let traversal = thread::scope(|scope| {
        // Own the sender inside the scope. Dropping it also wakes idle workers on failure.
        let mut scan = Scan {
            send,
            batch: Vec::with_capacity(BATCH_SIZE),
            entries: 0,
            reparse_path: None,
            deadline,
            failed: &failed,
        };
        for _ in 0..workers {
            let receive = Arc::clone(&receive);
            let failure = &failure;
            let failed = &failed;
            let audit_leaf = &audit_leaf;
            let producer = &producer;
            scope.spawn(move || {
                loop {
                    let batch = receive.lock().expect("audit queue").recv();
                    let Ok(batch) = batch else { break };
                    producer.unpark();
                    for leaf in batch {
                        if failed.load(Ordering::Acquire) {
                            break;
                        }
                        if let Err(error) = deadline
                            .check(Error::SetupTimeout(AUDIT_STAGE))
                            .and_then(|()| audit_leaf(&leaf.path))
                        {
                            failure.lock().expect("audit failure").get_or_insert(error);
                            failed.store(true, Ordering::Release);
                            producer.unpark();
                            break;
                        }
                    }
                }
            });
        }
        drop(receive);
        let result = scan
            .walk(&root.path, &root.path, None, 0)
            .and_then(|()| scan.flush());
        if result.is_err() {
            failed.store(true, Ordering::Release);
        }
        result.and_then(|()| match scan.reparse_path {
            Some(path) => Err(Error::ReparseInSnapshot(Some(path))),
            None => Ok(()),
        })
    });
    if let Some(error) = failure.into_inner().expect("audit failure") {
        return Err(error);
    }
    traversal?;
    deadline.check(Error::SetupTimeout(AUDIT_STAGE))
}

struct Scan<'a> {
    send: SyncSender<Vec<Leaf>>,
    batch: Vec<Leaf>,
    entries: usize,
    reparse_path: Option<String>,
    deadline: SubprocessDeadline<'a>,
    failed: &'a AtomicBool,
}

impl Scan<'_> {
    fn walk(
        &mut self,
        root: &Path,
        directory: &Path,
        parent: Option<&Arc<PinnedDirectory>>,
        depth: usize,
    ) -> Result<()> {
        if depth > 128 {
            return Err(Error::ScopeUnavailable);
        }
        for entry in fs::read_dir(directory)? {
            self.deadline.check(Error::SetupTimeout(AUDIT_STAGE))?;
            if self.failed.load(Ordering::Acquire) {
                return Ok(());
            }
            let entry = entry?;
            let path = entry.path();
            self.entries += 1;
            if self.entries > MAX_AUDIT_ENTRIES {
                return Err(Error::AuditLimit {
                    path: path
                        .strip_prefix(root)
                        .unwrap_or(Path::new("."))
                        .to_string_lossy()
                        .into_owned(),
                    limit: MAX_AUDIT_ENTRIES,
                });
            }
            if super::is_reparse(&entry)? {
                // Complete the ordinary ACL audit so a reparse point cannot hide
                // an unsafe grant elsewhere. This tree will never be copied.
                if self.reparse_path.is_none() {
                    let rel = path
                        .strip_prefix(root)
                        .unwrap_or(Path::new("."))
                        .to_string_lossy()
                        .replace('\\', "/");
                    self.reparse_path = Some(rel);
                }
                continue;
            }
            if entry.file_type()?.is_dir() {
                let handle = paths::open_directory(&path)?;
                paths::audit_acl(&handle)?;
                let guard = Arc::new(PinnedDirectory {
                    _handle: handle,
                    _parent: parent.cloned(),
                });
                self.walk(root, &path, Some(&guard), depth + 1)?;
            } else {
                self.batch.push(Leaf {
                    path,
                    _parent: parent.cloned(),
                });
                if self.batch.len() == BATCH_SIZE {
                    self.flush()?;
                }
            }
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        if self.batch.is_empty() {
            return Ok(());
        }
        let mut batch = std::mem::replace(&mut self.batch, Vec::with_capacity(BATCH_SIZE));
        loop {
            if self.failed.load(Ordering::Acquire) {
                // The worker's recorded error is returned after joining.
                return Ok(());
            }
            self.deadline.check(Error::SetupTimeout(AUDIT_STAGE))?;
            match self.send.try_send(batch) {
                Ok(()) => return Ok(()),
                Err(TrySendError::Disconnected(_)) => return Err(Error::ScopeUnavailable),
                Err(TrySendError::Full(pending)) => batch = pending,
            }
            thread::park_timeout(recheck_interval(self.deadline));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_util::sync::CancellationToken;

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Stop {
        WorkerFailure,
        Cancellation,
        Deadline,
        Disconnection,
    }

    #[test]
    fn full_queue_observes_each_stop_condition() {
        for stop in [
            Stop::WorkerFailure,
            Stop::Cancellation,
            Stop::Deadline,
            Stop::Disconnection,
        ] {
            let (send, receive) = mpsc::sync_channel(1);
            send.try_send(Vec::new()).unwrap();
            let mut receive = Some(receive);
            let cancel = CancellationToken::new();
            let failed = AtomicBool::new(false);
            let timeout = if stop == Stop::Deadline { 100 } else { 5_000 };
            let deadline = SubprocessDeadline::new(&cancel, Duration::from_millis(timeout));
            let (done, result) = mpsc::channel();
            thread::scope(|scope| {
                let failed = &failed;
                scope.spawn(move || {
                    let mut scan = Scan {
                        send,
                        batch: vec![Leaf {
                            path: PathBuf::from("pending"),
                            _parent: None,
                        }],
                        entries: 1,
                        reparse_path: None,
                        deadline,
                        failed,
                    };
                    done.send(scan.flush()).unwrap();
                });

                if stop != Stop::Deadline {
                    assert!(matches!(
                        result.recv_timeout(Duration::from_millis(20)),
                        Err(mpsc::RecvTimeoutError::Timeout)
                    ));
                }
                match stop {
                    Stop::WorkerFailure => failed.store(true, Ordering::Release),
                    Stop::Cancellation => cancel.cancel(),
                    Stop::Deadline => {}
                    Stop::Disconnection => drop(receive.take()),
                }
                let outcome = result.recv_timeout(Duration::from_secs(2));
                // Also release a regressed blocking sender before joining.
                drop(receive.take());
                let outcome = outcome.expect("full audit queue did not stop");
                assert!(
                    matches!(
                        (stop, outcome),
                        (Stop::WorkerFailure, Ok(()))
                            | (Stop::Cancellation, Err(Error::Cancelled))
                            | (Stop::Deadline, Err(Error::SetupTimeout(AUDIT_STAGE)))
                            | (Stop::Disconnection, Err(Error::ScopeUnavailable))
                    ),
                    "{stop:?}"
                );
            });
        }
    }

    #[test]
    fn stalled_leaf_observes_caller_deadline_and_keeps_its_worker_slot() {
        static TEST_ACTIVE: AtomicUsize = AtomicUsize::new(MAX_ACTIVE_AUDITS - 1);

        for stop in [Stop::Cancellation, Stop::Deadline] {
            let scratch = crate::test_scratch();
            fs::write(scratch.path().join("stalled.txt"), "fixture").unwrap();
            let root = paths::Root::open(scratch.path()).unwrap();
            let (entered, ready) = mpsc::channel();
            let (release, resume) = mpsc::channel::<()>();
            let resume = Mutex::new(resume);
            let (done, result) = mpsc::channel();
            let cancel = CancellationToken::new();
            let timeout = if stop == Stop::Deadline { 1 } else { 10 };
            let deadline = SubprocessDeadline::new(&cancel, Duration::from_secs(timeout));
            thread::scope(|scope| {
                let release = release;
                scope.spawn(move || {
                    let result = run_bounded(&TEST_ACTIVE, deadline, move |deadline| {
                        scan_source(&root, deadline, |_| {
                            entered.send(()).unwrap();
                            let _ = resume.lock().unwrap().recv();
                            Ok(())
                        })
                    });
                    done.send(result).unwrap();
                });
                ready.recv_timeout(Duration::from_secs(3)).unwrap();
                if stop == Stop::Cancellation {
                    cancel.cancel();
                }
                let outcome = result.recv_timeout(Duration::from_secs(3));
                let full = TEST_ACTIVE.load(Ordering::Acquire);
                let saturated = run_bounded(
                    &TEST_ACTIVE,
                    SubprocessDeadline::new(&CancellationToken::new(), Duration::from_millis(50)),
                    |_| panic!("a stalled worker must retain its slot"),
                );
                drop(release);
                let outcome = outcome.expect("caller waited for the blocked native operation");
                assert!(
                    matches!(
                        (stop, outcome),
                        (Stop::Cancellation, Err(Error::Cancelled))
                            | (Stop::Deadline, Err(Error::SetupTimeout(AUDIT_STAGE)))
                    ),
                    "{stop:?}"
                );
                assert_eq!(full, MAX_ACTIVE_AUDITS);
                assert!(matches!(saturated, Err(Error::SetupTimeout(AUDIT_STAGE))));
            });
            // The next audit can acquire the slot once the blocked I/O returns.
            run_bounded(
                &TEST_ACTIVE,
                SubprocessDeadline::new(&CancellationToken::new(), Duration::from_secs(3)),
                |_| Ok(()),
            )
            .unwrap();
        }
    }
}
