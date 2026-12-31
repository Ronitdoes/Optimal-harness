use super::*;
use std::sync::{
    LazyLock, Weak,
    atomic::{AtomicBool, Ordering},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

pub(super) const MAX_BROWSERS: usize = 4;

static SLOTS: LazyLock<Arc<Semaphore>> =
    LazyLock::new(|| Arc::new(Semaphore::const_new(MAX_BROWSERS)));
static EVICT_LOCK: Mutex<()> = Mutex::new(());
static REGISTRY: Mutex<Registry> = Mutex::new(Registry {
    clock: 0,
    entries: Vec::new(),
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SavedTab {
    pub(super) id: u64,
    pub(super) title: String,
    pub(super) url: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct RestorePlan {
    pub(super) tabs: Vec<SavedTab>,
    pub(super) active_tab: u64,
}

#[derive(Default)]
pub(super) struct BrowserMeta {
    pub(super) suspendable: bool,
    pub(super) active_runs: usize,
    pub(super) saved: Option<RestorePlan>,
    pub(super) restoring: bool,
    pub(super) post_restore_generation: Option<u64>,
}

pub(super) struct RestoreGuard {
    meta: Arc<Mutex<BrowserMeta>>,
    display: Display,
    completed: Arc<AtomicBool>,
}

impl RestoreGuard {
    pub(super) fn new(
        meta: Arc<Mutex<BrowserMeta>>,
        display: Display,
        completed: Arc<AtomicBool>,
    ) -> Self {
        Self {
            meta,
            display,
            completed,
        }
    }

    pub(super) fn finish(self, generation: u64) {
        self.completed.store(true, Ordering::Release);
        {
            let mut meta = self.meta.lock().unwrap();
            meta.saved = None;
            meta.restoring = false;
            meta.post_restore_generation = Some(generation);
        }
        self.display.0.send_modify(|state| {
            if !state.closed {
                state.suspended = false;
                state.restoring = false;
                state.notice = None;
            }
        });
    }
}

impl Drop for RestoreGuard {
    fn drop(&mut self) {
        if !self.completed.load(Ordering::Acquire) {
            self.meta.lock().unwrap().restoring = false;
        }
    }
}

struct Entry {
    owner: Weak<Browser>,
    last_used: u64,
}

struct Registry {
    clock: u64,
    entries: Vec<Entry>,
}

impl Registry {
    fn next_tick(&mut self) -> u64 {
        self.clock = self.clock.wrapping_add(1);
        self.clock
    }

    fn touch(&mut self, owner: &Arc<Browser>) {
        let tick = self.next_tick();
        self.entries.retain(|entry| entry.owner.strong_count() > 0);
        if let Some(entry) = self
            .entries
            .iter_mut()
            .find(|entry| entry.owner.as_ptr() == Arc::as_ptr(owner))
        {
            entry.last_used = tick;
        } else {
            self.entries.push(Entry {
                owner: Arc::downgrade(owner),
                last_used: tick,
            });
        }
    }

    fn remove(&mut self, owner: &Browser) {
        self.entries
            .retain(|entry| entry.owner.strong_count() > 0 && entry.owner.as_ptr() != owner);
    }

    fn lru_candidates(&mut self, exclude: Option<&Arc<Browser>>) -> Vec<Arc<Browser>> {
        self.entries.retain(|entry| entry.owner.strong_count() > 0);
        let mut ranked: Vec<(u64, Arc<Browser>)> = self
            .entries
            .iter()
            .filter_map(|entry| {
                let candidate = entry.owner.upgrade()?;
                if exclude.is_some_and(|other| Arc::ptr_eq(&candidate, other)) {
                    return None;
                }
                Some((entry.last_used, candidate))
            })
            .collect();
        ranked.sort_by_key(|(last_used, _)| *last_used);
        ranked.into_iter().map(|(_, owner)| owner).collect()
    }
}

pub(super) fn touch(owner: &Arc<Browser>) {
    if !owner.meta.lock().unwrap().suspendable || owner.stop.is_cancelled() {
        return;
    }
    REGISTRY.lock().unwrap().touch(owner);
}

pub(super) fn remove(owner: &Browser) {
    REGISTRY.lock().unwrap().remove(owner);
}

pub(super) fn acquire_slot(
    requester: Option<&Arc<Browser>>,
    suspendable: bool,
) -> Result<OwnedSemaphorePermit> {
    if let Ok(permit) = SLOTS.clone().try_acquire_owned() {
        if suspendable && let Some(owner) = requester {
            REGISTRY.lock().unwrap().touch(owner);
        }
        return Ok(permit);
    }
    let _evicting = EVICT_LOCK.lock().unwrap();
    if let Ok(permit) = SLOTS.clone().try_acquire_owned() {
        if suspendable && let Some(owner) = requester {
            REGISTRY.lock().unwrap().touch(owner);
        }
        return Ok(permit);
    }
    let candidates = REGISTRY.lock().unwrap().lru_candidates(requester);
    for candidate in candidates {
        if candidate.try_suspend()
            && let Ok(permit) = SLOTS.clone().try_acquire_owned()
        {
            if suspendable && let Some(owner) = requester {
                REGISTRY.lock().unwrap().touch(owner);
            }
            return Ok(permit);
        }
    }
    Err(Failure::BrowserLimit)
}

pub(super) fn snapshot_tabs(state: &PanelState) -> RestorePlan {
    let tabs: Vec<SavedTab> = state
        .tabs
        .iter()
        .filter(|tab| tab.url.is_empty() || browser::origin(&tab.url).is_some())
        .map(|tab| SavedTab {
            id: tab.id,
            title: tab.title.clone(),
            url: tab.url.clone(),
        })
        .collect();
    let active_tab = if tabs.iter().any(|tab| tab.id == state.active) {
        state.active
    } else {
        tabs.first().map_or(0, |tab| tab.id)
    };
    RestorePlan { tabs, active_tab }
}

impl Browser {
    pub(super) fn try_suspend(&self) -> bool {
        let worker = {
            let mut meta = self.meta.lock().unwrap();
            if !meta.suspendable
                || meta.active_runs > 0
                || meta.restoring
                || self.stop.is_cancelled()
            {
                return false;
            }
            let mut slot = self.worker.lock().unwrap();
            let Some(worker_ref) = slot.as_ref() else {
                drop(slot);
                remove(self);
                return false;
            };
            if worker_ref.thread.is_finished() {
                let dead = slot.take().unwrap();
                drop(slot);
                drop(meta);
                let _ = dead.thread.join();
                remove(self);
                return true;
            }
            let snapshot = self.display.0.borrow().clone();
            if !snapshot.independent() || !snapshot.manual || snapshot.closed || snapshot.suspended
            {
                return false;
            }
            meta.saved = Some(snapshot_tabs(&snapshot));
            meta.post_restore_generation = None;
            let worker = slot.take().unwrap();
            worker.suspending.store(true, Ordering::Release);
            worker.stop.cancel();
            let _ = worker.input.try_send(Event::Suspend);
            self.display.0.send_modify(|state| {
                state.suspended = true;
                state.restoring = false;
                state.frame = None;
                state.raw_frame = None;
                state.cursor = None;
                state.verification_required = None;
                state.popup_blocked = None;
                state.notice = None;
            });
            worker
        };
        let _ = worker.thread.join();
        remove(self);
        true
    }

    pub fn touch(self: &Arc<Self>) {
        touch(self);
    }

    pub fn is_suspended(&self) -> bool {
        self.display.0.borrow().suspended
    }

    pub async fn restore(self: &Arc<Self>) -> bool {
        if self.stop.is_cancelled() {
            return false;
        }
        let owner = self.clone();
        tokio::task::spawn_blocking(move || owner.restore_blocking().is_ok())
            .await
            .unwrap_or(false)
    }

    pub(super) fn restore_blocking(self: &Arc<Self>) -> Result<()> {
        if self.stop.is_cancelled() {
            return Err(Failure::Closed);
        }
        let (plan, guard, completed) = {
            let mut meta = self.meta.lock().unwrap();
            if !meta.suspendable || self.stop.is_cancelled() {
                return Err(Failure::Closed);
            }
            let mut slot = self.worker.lock().unwrap();
            if let Some(existing) = slot.as_ref() {
                if !existing.thread.is_finished() {
                    drop(slot);
                    drop(meta);
                    touch(self);
                    return Ok(());
                }
                let dead = slot.take().unwrap();
                drop(slot);
                drop(meta);
                let _ = dead.thread.join();
                meta = self.meta.lock().unwrap();
                slot = self.worker.lock().unwrap();
            }
            let Some(plan) = meta.saved.clone() else {
                drop(slot);
                drop(meta);
                return Ok(());
            };
            if meta.restoring {
                return Ok(());
            }
            if self.display.0.borrow().closed {
                meta.saved = None;
                return Err(Failure::Closed);
            }
            meta.restoring = true;
            meta.post_restore_generation = None;
            let completed = Arc::new(AtomicBool::new(false));
            let guard =
                RestoreGuard::new(self.meta.clone(), self.display.clone(), completed.clone());
            self.display.0.send_modify(|state| {
                state.suspended = true;
                state.restoring = true;
                state.notice = Some("Restoring tabs…".into());
            });
            drop(slot);
            drop(meta);
            (plan, guard, completed)
        };
        match self.spawn_worker_with_restore(Some(self), Some(plan), Some(guard), Some(completed)) {
            Ok(worker) => {
                let mut slot = self.worker.lock().unwrap();
                if self.stop.is_cancelled() {
                    worker.stop.cancel();
                    let _ = worker.input.try_send(Event::Closed);
                    drop(slot);
                    let _ = worker.thread.join();
                    return Err(Failure::Closed);
                }
                let _ = worker.input.try_send(Event::Open);
                *slot = Some(worker);
                Ok(())
            }
            Err(error) => {
                self.meta.lock().unwrap().restoring = false;
                let notice = match error {
                    Failure::BrowserLimit => {
                        "Browser suspended while four runs are active. Restore when a run finishes."
                    }
                    _ => "Could not restore browser tabs. Select Restore to try again.",
                };
                self.display.0.send_modify(|state| {
                    state.suspended = true;
                    state.restoring = false;
                    state.notice = Some(notice.into());
                });
                Err(error)
            }
        }
    }
}
