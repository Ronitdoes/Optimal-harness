use super::{Error, MAX_AUDIT_ENTRIES, Result, paths};
use crate::workspace::SubprocessDeadline;
use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, SyncSender},
    },
    thread,
};

const MAX_WORKERS: usize = 8;
const BATCH_SIZE: usize = 32;

struct PinnedDirectory {
    _handle: File,
    _parent: Option<Arc<PinnedDirectory>>,
}

struct Leaf {
    path: PathBuf,
    _parent: Option<Arc<PinnedDirectory>>,
}

pub(super) fn source(root: &Path, deadline: SubprocessDeadline<'_>) -> Result<()> {
    let workers = thread::available_parallelism().map_or(1, |count| count.get().min(MAX_WORKERS));
    let (send, receive) = mpsc::sync_channel::<Vec<Leaf>>(workers * 2);
    let receive = Mutex::new(receive);
    let failure = Mutex::new(None);
    let failed = AtomicBool::new(false);

    let traversal = thread::scope(|scope| {
        // Own the sender inside the scope. Dropping it also wakes idle workers on failure.
        let mut scan = Scan {
            send,
            batch: Vec::with_capacity(BATCH_SIZE),
            entries: 0,
            deadline,
            failed: &failed,
        };
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let batch = receive.lock().expect("audit queue").recv();
                    let Ok(batch) = batch else { break };
                    for leaf in batch {
                        if failed.load(Ordering::Relaxed) {
                            break;
                        }
                        if let Err(error) = deadline
                            .check(Error::SetupTimeout("auditing workspace permissions"))
                            .and_then(|()| paths::audit_leaf(&leaf.path))
                        {
                            failure.lock().expect("audit failure").get_or_insert(error);
                            failed.store(true, Ordering::Relaxed);
                            break;
                        }
                    }
                }
            });
        }
        let result = scan.walk(root, None, 0).and_then(|()| scan.flush());
        if result.is_err() {
            failed.store(true, Ordering::Relaxed);
        }
        result
    });
    traversal?;
    if let Some(error) = failure.into_inner().expect("audit failure") {
        return Err(error);
    }
    deadline.check(Error::SetupTimeout("auditing workspace permissions"))
}

struct Scan<'a> {
    send: SyncSender<Vec<Leaf>>,
    batch: Vec<Leaf>,
    entries: usize,
    deadline: SubprocessDeadline<'a>,
    failed: &'a AtomicBool,
}

impl Scan<'_> {
    fn walk(
        &mut self,
        directory: &Path,
        parent: Option<&Arc<PinnedDirectory>>,
        depth: usize,
    ) -> Result<()> {
        if depth > 128 {
            return Err(Error::ScopeUnavailable);
        }
        for entry in fs::read_dir(directory)? {
            self.deadline
                .check(Error::SetupTimeout("auditing workspace permissions"))?;
            if self.failed.load(Ordering::Relaxed) {
                return Ok(());
            }
            self.entries += 1;
            if self.entries > MAX_AUDIT_ENTRIES {
                return Err(Error::AuditLimit {
                    path: ".".into(),
                    limit: MAX_AUDIT_ENTRIES,
                });
            }
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                let handle = paths::open_directory(&path)?;
                paths::audit_acl(&handle)?;
                let guard = Arc::new(PinnedDirectory {
                    _handle: handle,
                    _parent: parent.cloned(),
                });
                self.walk(&path, Some(&guard), depth + 1)?;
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
        if !self.batch.is_empty() && !self.failed.load(Ordering::Relaxed) {
            self.send
                .send(std::mem::replace(
                    &mut self.batch,
                    Vec::with_capacity(BATCH_SIZE),
                ))
                .map_err(|_| Error::ScopeUnavailable)?;
        }
        Ok(())
    }
}
