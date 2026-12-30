use super::*;
use std::sync::{
    Weak,
    atomic::{AtomicU64, Ordering},
};

pub struct TabSelection {
    owner: Weak<Browser>,
    pub(super) tab: u64,
    generation: u64,
    url: String,
    pub(super) origin: String,
}

pub(super) struct Loan {
    pub id: u64,
    pub shared_tab: u64,
    pub agent_tabs: BTreeSet<u64>,
    pub automatic: bool,
    pub stop: CancellationToken,
}

pub(super) struct Handoff {
    pub(super) selection: TabSelection,
    pub(super) loan: Loan,
    pub(super) reply: oneshot::Sender<bool>,
}

impl Browser {
    pub fn open_manual() -> Arc<Self> {
        Self::open_manual_with_profile(None)
    }

    pub fn open_manual_with_profile(profile_dir: Option<std::path::PathBuf>) -> Arc<Self> {
        let mut browser = Self::default();
        browser.standalone = true;
        browser.profile_dir = profile_dir;
        let browser = Arc::new(browser);
        browser.display.0.send_modify(|s| {
            s.standalone = true;
            s.manual = true;
        });
        if let Some(worker) = browser.spawn_worker() {
            let _ = worker.input.try_send(Event::Open);
            *browser.worker.lock().unwrap() = Some(worker);
        } else {
            browser.display.close();
        }
        browser
    }

    pub fn select_tab(self: &Arc<Self>, state: &PanelState) -> Option<TabSelection> {
        if !self.standalone || !state.independent() || !state.manual || state.closed {
            return None;
        }
        let tab = state.tabs.iter().find(|t| t.id == state.active)?;
        Some(TabSelection {
            owner: Arc::downgrade(self),
            tab: tab.id,
            generation: state.generation,
            url: tab.url.clone(),
            origin: browser::origin(&tab.url)?,
        })
    }

    pub fn shared_tab(&self) -> bool {
        self.grant.is_some()
    }

    pub(super) fn release(&self, id: u64) {
        if !self.stop.is_cancelled() {
            self.stop.cancel();
            if let Some(worker) = self.worker.lock().unwrap().as_ref() {
                let _ = worker.input.try_send(Event::Release(id));
            }
        }
    }
}

impl TabSelection {
    pub fn origin(&self) -> &str {
        &self.origin
    }
    pub fn is_current(&self) -> bool {
        self.owner
            .upgrade()
            .is_some_and(|owner| self.matches(&owner.display.0.borrow()))
    }
    pub(super) fn matches(&self, state: &PanelState) -> bool {
        state.independent()
            && state.manual
            && !state.closed
            && state.active == self.tab
            && state.generation == self.generation
            && state
                .tabs
                .iter()
                .any(|tab| tab.id == self.tab && tab.url == self.url)
    }

    pub async fn attach(self) -> Option<Arc<Browser>> {
        self.attach_with_full_control(false).await
    }

    pub async fn attach_with_full_control(self, automatic: bool) -> Option<Arc<Browser>> {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let owner = self.owner.upgrade()?;
        let (reply, rx) = oneshot::channel();
        let handle = Arc::new(Browser {
            grant: Some(id),
            standalone: false,
            automatic,
            profile_dir: owner.profile_dir.clone(),
            worker: owner.worker.clone(),
            display: owner.display.clone(),
            origins: owner.origins.clone(),
            image: Default::default(),
            stop: CancellationToken::new(),
        });
        let handoff = Handoff {
            selection: self,
            loan: Loan {
                id,
                shared_tab: 0,
                agent_tabs: BTreeSet::new(),
                automatic,
                stop: handle.stop.clone(),
            },
            reply,
        };
        owner
            .worker
            .lock()
            .unwrap()
            .as_ref()?
            .input
            .try_send(Event::Attach(handoff))
            .ok()?;
        tokio::time::timeout(STEP_TIMEOUT, rx)
            .await
            .ok()?
            .ok()?
            .then_some(handle)
    }
}

impl Driver {
    pub(super) fn independent(&self) -> bool {
        self.standalone && self.loan.is_none()
    }

    pub(super) fn automatic(&self) -> bool {
        self.loan
            .as_ref()
            .map_or(!self.standalone && self.automatic, |loan| loan.automatic)
    }

    pub(super) fn tab_accessible(&self, id: u64) -> bool {
        self.loan
            .as_ref()
            .is_none_or(|loan| loan.agent_tabs.contains(&id))
    }

    pub(super) fn attach(&mut self, request: Handoff) -> bool {
        let Handoff {
            selection,
            loan,
            reply,
        } = request;
        if !self.independent()
            || !selection.matches(&self.display.0.borrow())
            || loan.stop.is_cancelled()
        {
            let _ = reply.send(false);
            return false;
        }
        let Ok(frame) = self.frame() else {
            return false;
        };
        let url = frame["url"].as_str().unwrap_or_default();
        let fragment = frame["urlFragment"].as_str().unwrap_or_default();
        if format!("{url}{fragment}") != selection.url
            || !selection.matches(&self.display.0.borrow())
            || loan.stop.is_cancelled()
        {
            let _ = reply.send(false);
            return false;
        }
        self.origins.lock().unwrap().insert(selection.origin);
        self.expiry = Instant::now() + MAX_LIFETIME;
        let id = loan.id;
        let shared_tab = selection.tab;
        self.loan = Some(Loan {
            shared_tab,
            agent_tabs: BTreeSet::from([shared_tab]),
            ..loan
        });
        self.change_control(Some(id));
        if reply.send(true).is_err() {
            self.detach(id);
            return false;
        }
        true
    }

    pub(super) fn detach(&mut self, id: u64) {
        if self.loan.as_ref().is_some_and(|loan| loan.id == id) {
            self.loan = None;
            self.origins.lock().unwrap().clear();
            self.change_control(None);
        }
    }

    fn change_control(&mut self, grant: Option<u64>) {
        self.document = None;
        self.must_observe = true;
        self.blocked_origin = None;
        self.notices.clear();
        self.cursor_pos = None;
        let shared_tabs = self
            .loan
            .as_ref()
            .map(|loan| loan.agent_tabs.iter().copied().collect())
            .unwrap_or_default();
        self.display.0.send_modify(|s| {
            s.grant = grant;
            s.shared_tabs = shared_tabs;
            s.manual = grant.is_none();
            s.cursor = None;
            s.verification_required = None;
            s.generation += 1;
            s.notice = None;
        });
    }
}
