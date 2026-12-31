use super::*;
use std::sync::{
    Weak,
    atomic::{AtomicU64, Ordering},
};

#[derive(Clone)]
pub struct TabSelection {
    owner: Weak<Browser>,
    pub(super) tab: u64,
    generation: u64,
    url: String,
    pub(super) origin: String,
}

pub(super) struct Loan {
    pub id: u64,
    pub shared_tab: Option<u64>,
    pub agent_tabs: BTreeSet<u64>,
    pub automatic: bool,
    pub stop: CancellationToken,
}

pub(super) struct Handoff {
    pub(super) selection: Option<TabSelection>,
    pub(super) approved_origin: Option<String>,
    pub(super) loan: Loan,
    pub(super) reply: oneshot::Sender<bool>,
}

pub(super) struct ConversationRun {
    owner: Arc<Browser>,
    selection: Option<TabSelection>,
    was_suspended: bool,
    attached: tokio::sync::OnceCell<()>,
}

impl ConversationRun {
    pub(super) async fn attach(
        &self,
        handle: &Browser,
        request: &Request,
        cancel: &CancellationToken,
    ) -> Result<()> {
        if handle.stop.is_cancelled() || cancel.is_cancelled() || self.owner.stop.is_cancelled() {
            return Err(Failure::Cancelled);
        }
        self.attached
            .get_or_try_init(|| async {
                let observe = matches!(request, Request::Observe { .. });
                if self.selection.is_none()
                    && self
                        .owner
                        .display
                        .0
                        .borrow()
                        .tabs
                        .iter()
                        .any(|tab| !tab.url.is_empty())
                {
                    return Err(Failure::PrivateTab);
                }
                if observe && self.selection.is_none() {
                    return Err(Failure::NoPage);
                }
                if !matches!(
                    request,
                    Request::Act(Action::Navigate { .. } | Action::NewTab { .. })
                ) && !observe
                {
                    return Err(Failure::Stale);
                }
                let selection = self
                    .owner
                    .ensure_worker_for_attach(self.selection.clone(), self.was_suspended, cancel)
                    .await?;
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => Err(Failure::Cancelled),
                    _ = self.owner.stop.cancelled() => Err(Failure::Closed),
                    attached = handle.request_control(selection, observe) => {
                        if self.owner.display.0.borrow().closed {
                            Err(Failure::Closed)
                        } else {
                            attached.ok_or(Failure::PrivateTab)
                        }
                    },
                }
            })
            .await
            .map(|_| ())
    }
}

impl Loan {
    pub(super) fn prepare(
        &mut self,
        selection: Option<&TabSelection>,
        origin: Option<&str>,
        state: &PanelState,
    ) -> bool {
        if self.stop.is_cancelled() || !state.independent() || state.closed || !state.manual {
            return false;
        }
        let Some(selection) = selection else {
            if !state.tabs.is_empty() && !(state.tabs.len() == 1 && state.tabs[0].url.is_empty()) {
                return false;
            }
            if state.active != 0 {
                self.agent_tabs.insert(state.active);
            }
            return true;
        };
        if !selection.matches(state) {
            return false;
        }
        self.agent_tabs.insert(selection.tab);
        if self.shared_tab.is_none() {
            for tab in &state.tabs {
                if state.retained.get(&tab.id) == Some(&tab.url)
                    && (self.automatic
                        || (origin.is_some() && browser::origin(&tab.url).as_deref() == origin))
                {
                    self.agent_tabs.insert(tab.id);
                }
            }
        }
        true
    }

    pub(super) fn retain_tabs(&self, state: &mut PanelState) {
        if self.shared_tab.is_none() {
            state.retained = Arc::new(
                state
                    .tabs
                    .iter()
                    .filter(|tab| {
                        self.agent_tabs.contains(&tab.id)
                            || state.retained.get(&tab.id) == Some(&tab.url)
                    })
                    .map(|tab| (tab.id, tab.url.clone()))
                    .collect(),
            );
        }
    }
}

impl Browser {
    pub fn conversation(profile_dir: Option<std::path::PathBuf>) -> Arc<Self> {
        let mut owner = Self::default();
        owner.standalone = true;
        owner.profile_dir = profile_dir;
        owner.meta.lock().unwrap().suspendable = true;
        Arc::new(owner)
    }

    pub fn conversation_run(self: &Arc<Self>, automatic: bool) -> Arc<Self> {
        let (selection, was_suspended) = {
            let mut meta = self.meta.lock().unwrap();
            meta.active_runs += 1;
            let state = self.display.0.borrow();
            let selection = self
                .select_conversation_tab(&state)
                .filter(|tab| state.retained.get(&tab.tab) == Some(&tab.url));
            (selection, state.suspended)
        };
        self.run_handle_claimed(
            automatic,
            Some(ConversationRun {
                owner: self.clone(),
                selection,
                was_suspended,
                attached: Default::default(),
            }),
        )
    }

    pub fn resuming_tabs(&self) -> bool {
        self.conversation
            .as_ref()
            .is_some_and(|run| run.selection.is_some())
    }

    pub fn open_manual() -> Arc<Self> {
        Self::open_manual_with_profile(None)
    }

    pub fn open_manual_with_profile(profile_dir: Option<std::path::PathBuf>) -> Arc<Self> {
        let mut owner = Self::default();
        owner.standalone = true;
        owner.profile_dir = profile_dir;
        let browser = Arc::new(owner);
        browser.display.0.send_modify(|s| {
            s.standalone = true;
            s.manual = true;
        });
        if let Ok(worker) = browser.spawn_worker_with_restore(Some(&browser), None, None, None) {
            let _ = worker.input.try_send(Event::Open);
            *browser.worker.lock().unwrap() = Some(worker);
        } else {
            browser.display.close();
        }
        browser
    }

    pub async fn open_manual_async(profile_dir: Option<std::path::PathBuf>) -> Arc<Self> {
        tokio::task::spawn_blocking(move || Self::open_manual_with_profile(profile_dir))
            .await
            .unwrap_or_else(|_| {
                let owner = Self::default();
                owner.display.close();
                Arc::new(owner)
            })
    }

    fn select_conversation_tab(self: &Arc<Self>, state: &PanelState) -> Option<TabSelection> {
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

    pub fn select_tab(self: &Arc<Self>, state: &PanelState) -> Option<TabSelection> {
        if state.suspended || state.restoring {
            return None;
        }
        self.select_conversation_tab(state)
    }

    pub(super) fn release_run(&self) {
        if self.run_active.swap(false, Ordering::AcqRel) {
            let mut meta = self.meta.lock().unwrap();
            meta.active_runs = meta.active_runs.saturating_sub(1);
        }
    }

    async fn ensure_worker_for_attach(
        self: &Arc<Self>,
        mut selection: Option<TabSelection>,
        was_suspended: bool,
        cancel: &CancellationToken,
    ) -> Result<Option<TabSelection>> {
        enum Action {
            Ready,
            WaitRestore,
            Restore,
            SpawnFresh,
        }
        let action = {
            let mut meta = self.meta.lock().unwrap();
            let mut slot = self.worker.lock().unwrap();
            if let Some(existing) = slot.as_ref()
                && existing.thread.is_finished()
            {
                let dead = slot.take().unwrap();
                drop(slot);
                drop(meta);
                let _ = dead.thread.join();
                meta = self.meta.lock().unwrap();
                slot = self.worker.lock().unwrap();
            }
            let state = self.display.0.borrow();
            if state.closed {
                return Err(Failure::Closed);
            }
            if state.restoring || meta.restoring {
                Action::WaitRestore
            } else if slot.is_some() && !state.suspended {
                Action::Ready
            } else if meta.saved.is_some() {
                if let Some(sel) = &selection
                    && !sel.matches_suspended(&state)
                {
                    return Err(Failure::PrivateTab);
                }
                Action::Restore
            } else if slot.is_none() {
                Action::SpawnFresh
            } else {
                Action::Ready
            }
        };
        match action {
            Action::Ready => {
                registry::touch(self);
            }
            Action::SpawnFresh => {
                let owner = self.clone();
                tokio::task::spawn_blocking(move || {
                    let mut slot = owner.worker.lock().unwrap();
                    if slot.is_some() {
                        return Ok(());
                    }
                    if owner.stop.is_cancelled() {
                        return Err(Failure::Closed);
                    }
                    let worker = owner.spawn_worker_with_restore(Some(&owner), None, None, None)?;
                    owner.display.0.send_modify(|s| {
                        s.standalone = true;
                        s.manual = true;
                    });
                    worker
                        .input
                        .try_send(Event::Open)
                        .map_err(|_| Failure::Closed)?;
                    *slot = Some(worker);
                    Ok(())
                })
                .await
                .map_err(|_| Failure::Unavailable)??;
            }
            Action::Restore => {
                let owner = self.clone();
                tokio::task::spawn_blocking(move || owner.restore_blocking())
                    .await
                    .map_err(|_| Failure::Unavailable)??;
                self.wait_for_restore(cancel).await?;
            }
            Action::WaitRestore => {
                self.wait_for_restore(cancel).await?;
            }
        }
        if was_suspended && let Some(sel) = &mut selection {
            let post_gen = self.meta.lock().unwrap().post_restore_generation;
            let state = self.display.0.borrow();
            if state.closed || state.suspended {
                return Err(Failure::Closed);
            }
            if post_gen == Some(state.generation)
                && state.independent()
                && state.manual
                && state.active == sel.tab
                && state
                    .tabs
                    .iter()
                    .any(|tab| tab.id == sel.tab && tab.url == sel.url)
            {
                sel.generation = state.generation;
            } else {
                return Err(Failure::PrivateTab);
            }
        }
        Ok(selection)
    }

    async fn wait_for_restore(&self, cancel: &CancellationToken) -> Result<()> {
        let mut watch = self.display.0.subscribe();
        let waited = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(Failure::Cancelled),
            _ = self.stop.cancelled() => return Err(Failure::Closed),
            res = tokio::time::timeout(STEP_TIMEOUT, watch.wait_for(|s| !s.restoring || s.closed)) => res,
        };
        let state = match waited {
            Ok(Ok(state)) => state.clone(),
            Ok(Err(_)) => return Err(Failure::Closed),
            Err(_) => return Err(Failure::Timeout),
        };
        if state.closed {
            return Err(Failure::Closed);
        }
        if state.suspended {
            return Err(Failure::Unavailable);
        }
        Ok(())
    }

    pub fn shared_tab(&self) -> bool {
        self.grant.is_some() && self.conversation.is_none()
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
    pub(super) fn matches_suspended(&self, state: &PanelState) -> bool {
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
    pub(super) fn matches(&self, state: &PanelState) -> bool {
        !state.suspended && !state.restoring && self.matches_suspended(state)
    }

    pub async fn attach(self) -> Option<Arc<Browser>> {
        self.attach_with_full_control(false).await
    }

    pub async fn attach_with_full_control(self, automatic: bool) -> Option<Arc<Browser>> {
        let owner = self.owner.upgrade()?;
        owner.meta.lock().unwrap().active_runs += 1;
        let handle = owner.run_handle_claimed(automatic, None);
        handle.request_control(Some(self), true).await?;
        Some(handle)
    }
}

impl Browser {
    fn run_handle_claimed(
        &self,
        automatic: bool,
        conversation: Option<ConversationRun>,
    ) -> Arc<Browser> {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        Arc::new(Browser {
            conversation,
            grant: Some(id),
            run_active: AtomicBool::new(true),
            standalone: false,
            automatic,
            profile_dir: self.profile_dir.clone(),
            worker: self.worker.clone(),
            meta: self.meta.clone(),
            display: self.display.clone(),
            origins: self.origins.clone(),
            image: Default::default(),
            stop: CancellationToken::new(),
        })
    }

    async fn request_control(
        &self,
        selection: Option<TabSelection>,
        allow_current: bool,
    ) -> Option<()> {
        let (reply, rx) = oneshot::channel();
        let handoff = Handoff {
            loan: Loan {
                id: self.grant?,
                shared_tab: selection
                    .as_ref()
                    .filter(|_| self.shared_tab())
                    .map(|tab| tab.tab),
                agent_tabs: BTreeSet::new(),
                automatic: self.automatic,
                stop: self.stop.clone(),
            },
            approved_origin: selection
                .as_ref()
                .filter(|_| allow_current)
                .map(|tab| tab.origin.clone()),
            selection,
            reply,
        };
        self.worker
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
            .then_some(())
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
            approved_origin,
            mut loan,
            reply,
        } = request;
        if !self.independent()
            || !loan.prepare(
                selection.as_ref(),
                approved_origin.as_deref(),
                &self.display.0.borrow(),
            )
        {
            let _ = reply.send(false);
            return false;
        }
        if let Some(selection) = selection {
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
        }
        let first_navigation = approved_origin.is_none();
        if let Some(origin) = approved_origin {
            self.origins.lock().unwrap().insert(origin);
        }
        self.expiry = Instant::now() + MAX_LIFETIME;
        let id = loan.id;
        self.loan = Some(loan);
        self.change_control(Some(id));
        self.must_observe = !first_navigation;
        if reply.send(true).is_err() {
            self.detach(id);
            return false;
        }
        true
    }

    pub(super) fn detach(&mut self, id: u64) {
        if let Some(loan) = self.loan.take_if(|loan| loan.id == id) {
            self.display.0.send_modify(|s| loan.retain_tabs(s));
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
