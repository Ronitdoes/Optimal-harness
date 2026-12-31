use super::{
    Backend, CHANNEL_CAPACITY, Event, Failure, Handoff, LaunchOptions, Loan, RestoreGuard,
    RestorePlan, Result, STEP_TIMEOUT, Step, TabInfo,
    panel::{AgentCursor, Control, CursorAction, Display, RawFrame},
    registry::SavedTab,
    sidecar_protocol::{
        BMP_HEADER_BYTES, MAX_FRAME_LINE_BYTES, MAX_FRAME_SLOTS, MAX_SCREENSHOT_BASE64_BYTES,
        MAX_SCREENSHOTS_PER_RUN, MAX_SLOT_HEIGHT, MAX_SLOT_WIDTH, SIDECAR_PROTOCOL_VERSION,
        SidecarAgentAction, SidecarAgentRequest, SidecarEngineMsg, SidecarFrameFormat,
        SidecarHostMsg, SidecarTab,
    },
};
use optimal_core::{
    browser::{self, Action, Request},
    tools::{ToolFailureCode, ToolOutcome},
};
use std::{
    collections::{BTreeMap, VecDeque},
    io::{BufRead, BufReader, Read, Write},
    path::PathBuf,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc,
        mpsc::{Receiver, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

struct PendingStep {
    request_id: u64,
    step: Step,
    capture: bool,
    deadline: Instant,
}

impl PendingStep {
    fn interrupt(self, reason: Failure) {
        let outcome = match self.step.request {
            Request::Act(Action::WaitFor { .. }) | Request::Observe { .. } => reason.outcome(),
            Request::Act(_) => ToolOutcome::OutcomeUnknown,
        };
        let _ = self.step.reply.send(outcome);
    }
}

struct RestoreTracker {
    remaining: VecDeque<SavedTab>,
    opened_any: bool,
    active_target: u64,
    sent_switch: bool,
    deadline: Instant,
    guard: Option<RestoreGuard>,
    deferred_attach: Option<Handoff>,
}

pub(super) struct SidecarBackend {
    standalone: bool,
    loan: Option<Loan>,
    child: Child,
    input: SyncSender<SidecarHostMsg>,
    events: Receiver<Event>,
    display: Display,
    stop: CancellationToken,
    active_tab: u64,
    manual_origin_allowed: bool,
    origins: Arc<std::sync::Mutex<std::collections::BTreeSet<String>>>,
    next_request_id: u64,
    pending_step: Option<PendingStep>,
    screenshots: usize,
    cursor_seq: u64,
    click_seq: u64,
    scroll_seq: u64,
    frame_slots: Option<tempfile::TempDir>,
    exited: bool,
    restoring: Option<RestoreTracker>,
    engine_to_logical: BTreeMap<u64, u64>,
    logical_to_engine: BTreeMap<u64, u64>,
    next_logical_id: u64,
    restored_titles: BTreeMap<u64, String>,
}

const GRACEFUL_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
const SHUTDOWN_POLL_INTERVAL: Duration = Duration::from_millis(20);

fn initial_control_message(standalone: bool) -> Option<SidecarHostMsg> {
    (!standalone).then_some(SidecarHostMsg::Resume)
}

fn shutdown_child(child: &mut Child, input: &SyncSender<SidecarHostMsg>) {
    let _ = input.try_send(SidecarHostMsg::Shutdown);
    let deadline = Instant::now() + GRACEFUL_SHUTDOWN_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) if Instant::now() < deadline => thread::sleep(SHUTDOWN_POLL_INTERVAL),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
        }
    }
}

fn read_frame_slot(
    dir: &std::path::Path,
    slot: u8,
    width: u32,
    height: u32,
    byte_len: u64,
) -> Option<Arc<[u8]>> {
    if slot >= MAX_FRAME_SLOTS
        || width == 0
        || height == 0
        || width > MAX_SLOT_WIDTH
        || height > MAX_SLOT_HEIGHT
    {
        return None;
    }
    let expected = (width as u64)
        .checked_mul(height as u64)?
        .checked_mul(4)?
        .checked_add(BMP_HEADER_BYTES as u64)?;
    if byte_len != expected {
        return None;
    }
    let path = dir.join(format!("slot-{slot}.bmp"));
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() != expected {
        return None;
    }
    let bytes = std::fs::read(&path).ok()?;
    (bytes.len() as u64 == expected && bytes.starts_with(b"BM")).then(|| Arc::from(bytes))
}

impl SidecarBackend {
    fn automatic(&self) -> bool {
        self.loan
            .as_ref()
            .map_or(self.manual_origin_allowed, |loan| loan.automatic)
    }

    pub(super) fn launch(binary: PathBuf, options: LaunchOptions) -> Result<Self> {
        let mut command = Command::new(&binary);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = command.spawn().map_err(|_| Failure::Unavailable)?;
        let stdin = child.stdin.take().ok_or(Failure::Unavailable)?;
        let stdout = child.stdout.take().ok_or(Failure::Unavailable)?;
        let (input, rx) = std::sync::mpsc::sync_channel::<SidecarHostMsg>(CHANNEL_CAPACITY);
        let sender = options.sender.clone();
        thread::Builder::new()
            .name("browser-sidecar-read".into())
            .spawn(move || read_loop(stdout, sender))
            .map_err(|_| Failure::Unavailable)?;
        thread::Builder::new()
            .name("browser-sidecar-write".into())
            .spawn(move || write_loop(stdin, rx))
            .map_err(|_| Failure::Unavailable)?;
        let standalone = options.display.0.borrow().standalone;
        let frame_slots = tempfile::Builder::new()
            .prefix("optimal-cef-frames-")
            .tempdir()
            .ok();
        let frame_slot_dir = frame_slots
            .as_ref()
            .map(|dir| dir.path().to_string_lossy().into_owned());
        let mut backend = Self {
            standalone,
            loan: None,
            child,
            input,
            events: options.events,
            display: options.display,
            stop: options.stop,
            active_tab: 0,
            manual_origin_allowed: !standalone && options.automatic,
            origins: options.origins,
            next_request_id: 0,
            pending_step: None,
            screenshots: 0,
            cursor_seq: 0,
            click_seq: 0,
            scroll_seq: 0,
            frame_slots,
            exited: false,
            restoring: None,
            engine_to_logical: BTreeMap::new(),
            logical_to_engine: BTreeMap::new(),
            next_logical_id: 1,
            restored_titles: BTreeMap::new(),
        };
        backend.display.0.send_modify(|state| {
            state.manual = standalone;
        });
        let profile_dir = options
            .profile_dir
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned());
        backend.send(SidecarHostMsg::Hello {
            protocol_version: SIDECAR_PROTOCOL_VERSION,
            profile_dir,
            allow_persistent_profile: options.profile_dir.is_some(),
            frame_slot_dir,
        })?;
        backend.send(SidecarHostMsg::SetOriginPolicy {
            automatic: backend.manual_origin_allowed,
            allowed_origins: backend.origins.lock().unwrap().iter().cloned().collect(),
        })?;
        if let Some(msg) = initial_control_message(standalone) {
            backend.send(msg)?;
        }
        if let Some(plan) = options.restore {
            backend.begin_restore(plan, options.restore_guard)?;
        }
        Ok(backend)
    }

    fn begin_restore(&mut self, plan: RestorePlan, guard: Option<RestoreGuard>) -> Result<()> {
        if plan.tabs.is_empty() {
            if let Some(guard) = guard {
                let generation = self.display.0.borrow().generation;
                guard.finish(generation);
            }
            return Ok(());
        }
        self.next_logical_id = plan
            .tabs
            .iter()
            .map(|tab| tab.id)
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        let active_target = if plan.tabs.iter().any(|tab| tab.id == plan.active_tab) {
            plan.active_tab
        } else {
            plan.tabs[0].id
        };
        for tab in &plan.tabs {
            let url = if tab.url.is_empty() {
                "about:blank".into()
            } else {
                tab.url.clone()
            };
            self.send(SidecarHostMsg::OpenTab { url })?;
        }
        self.restoring = Some(RestoreTracker {
            remaining: VecDeque::from(plan.tabs),
            opened_any: false,
            active_target,
            sent_switch: false,
            deadline: Instant::now() + STEP_TIMEOUT,
            guard,
            deferred_attach: None,
        });
        Ok(())
    }

    fn map_logical_tab(&mut self, engine_id: u64) -> u64 {
        if let Some(&logical) = self.engine_to_logical.get(&engine_id) {
            return logical;
        }
        let logical = if let Some(saved) = self
            .restoring
            .as_mut()
            .and_then(|restore| restore.remaining.pop_front())
        {
            if !saved.title.is_empty() {
                self.restored_titles.insert(saved.id, saved.title);
            }
            saved.id
        } else if !self.engine_to_logical.is_empty() {
            let id = self.next_logical_id;
            self.next_logical_id = self.next_logical_id.saturating_add(1);
            id
        } else {
            self.next_logical_id = self.next_logical_id.max(engine_id.saturating_add(1));
            engine_id
        };
        self.engine_to_logical.insert(engine_id, logical);
        self.logical_to_engine.insert(logical, engine_id);
        logical
    }

    fn to_engine_tab(&self, logical_id: u64) -> u64 {
        self.logical_to_engine
            .get(&logical_id)
            .copied()
            .unwrap_or(logical_id)
    }

    fn map_tabs(&mut self, tabs: Vec<SidecarTab>) -> Vec<TabInfo> {
        let mut mapped = Vec::with_capacity(tabs.len());
        for tab in tabs {
            let id = self.map_logical_tab(tab.id);
            let title = if tab.title.is_empty() {
                self.restored_titles.get(&id).cloned().unwrap_or_default()
            } else {
                self.restored_titles.remove(&id);
                tab.title
            };
            let url = if tab.url.eq_ignore_ascii_case("about:blank") {
                String::new()
            } else {
                tab.url
            };
            mapped.push(TabInfo { id, title, url });
        }
        mapped
    }

    fn remap_agent_result(&self, result: &mut serde_json::Value) {
        if self.engine_to_logical.is_empty() {
            return;
        }
        if let Some(active) = result.get("active_tab").and_then(serde_json::Value::as_u64)
            && let Some(&logical) = self.engine_to_logical.get(&active)
        {
            result["active_tab"] = serde_json::json!(logical);
        }
        if let Some(tabs) = result
            .get_mut("tabs")
            .and_then(serde_json::Value::as_array_mut)
        {
            for tab in tabs {
                if let Some(id) = tab.get("tab_id").and_then(serde_json::Value::as_u64)
                    && let Some(&logical) = self.engine_to_logical.get(&id)
                {
                    tab["tab_id"] = serde_json::json!(logical);
                }
            }
        }
    }

    fn finish_restore(&mut self, mapped: Option<Vec<TabInfo>>, active_tab: u64) {
        let Some(mut tracker) = self.restoring.take() else {
            return;
        };
        let mut generation = 0;
        self.display.0.send_modify(|state| {
            if let Some(tabs) = mapped {
                state.tabs = tabs;
            }
            if active_tab != 0 {
                state.active = active_tab;
            }
            state.generation += 1;
            generation = state.generation;
        });
        if let Some(guard) = tracker.guard.take() {
            guard.finish(generation);
        }
        if let Some(handoff) = tracker.deferred_attach.take() {
            self.attach(handoff);
        }
    }

    fn send(&self, msg: SidecarHostMsg) -> Result<()> {
        self.input.try_send(msg).map_err(|_| Failure::Closed)
    }

    fn handle_engine_msg(&mut self, msg: SidecarEngineMsg) -> bool {
        if self.stop.is_cancelled() && !matches!(msg, SidecarEngineMsg::Closed) {
            return true;
        }
        match msg {
            SidecarEngineMsg::Ready {
                protocol_version, ..
            } => {
                if protocol_version != SIDECAR_PROTOCOL_VERSION {
                    self.display.0.send_modify(|state| {
                        state.notice = Some("Browser engine protocol mismatch.".into());
                    });
                    return false;
                }
            }
            SidecarEngineMsg::Frame {
                tab_id,
                format: SidecarFrameFormat::Png,
                data_b64,
                ..
            } => {
                let logical = self
                    .engine_to_logical
                    .get(&tab_id)
                    .copied()
                    .unwrap_or(tab_id);
                if self.active_tab == 0 || self.active_tab == logical {
                    let frame: Arc<str> = Arc::from(data_b64);
                    self.display.0.send_modify(|state| {
                        state.raw_frame = None;
                        state.frame = Some(frame);
                    });
                }
            }
            SidecarEngineMsg::FrameSlot {
                tab_id,
                slot,
                seq,
                width,
                height,
                format: SidecarFrameFormat::Bgra8Premul,
                byte_len,
            } => {
                let logical = self
                    .engine_to_logical
                    .get(&tab_id)
                    .copied()
                    .unwrap_or(tab_id);
                if (self.active_tab == 0 || self.active_tab == logical)
                    && let Some(dir) = self.frame_slots.as_ref().map(|d| d.path())
                    && let Some(bytes) = read_frame_slot(dir, slot, width, height, byte_len)
                {
                    let raw = RawFrame {
                        width,
                        height,
                        seq,
                        bytes,
                    };
                    self.display.0.send_modify(|state| {
                        state.frame = None;
                        state.raw_frame = Some(raw);
                    });
                }
            }
            SidecarEngineMsg::Frame { .. } | SidecarEngineMsg::FrameSlot { .. } => {}
            SidecarEngineMsg::TabsChanged { active_tab, tabs } => {
                let mapped = self.map_tabs(tabs);
                let active_tab = self
                    .engine_to_logical
                    .get(&active_tab)
                    .copied()
                    .unwrap_or(active_tab);
                self.active_tab = active_tab;
                if let Some(tracker) = &mut self.restoring {
                    if !mapped.is_empty() {
                        tracker.opened_any = true;
                    }
                    if !tracker.remaining.is_empty() {
                        return true;
                    }
                    let target = tracker.active_target;
                    let has_target = mapped.iter().any(|tab| tab.id == target);
                    if has_target && active_tab != target && !tracker.sent_switch {
                        tracker.sent_switch = true;
                        let engine_id = self.to_engine_tab(target);
                        let _ = self.send(SidecarHostMsg::SwitchTab { tab_id: engine_id });
                        return true;
                    }
                    self.finish_restore(Some(mapped), active_tab);
                    return true;
                }
                if let Some(loan) = &mut self.loan {
                    loan.agent_tabs
                        .retain(|id| mapped.iter().any(|tab| tab.id == *id));
                    if self.pending_step.as_ref().is_some_and(|pending| {
                        matches!(
                            pending.step.request,
                            Request::Act(Action::NewTab { .. } | Action::Navigate { .. })
                        )
                    }) && !self
                        .display
                        .0
                        .borrow()
                        .tabs
                        .iter()
                        .any(|tab| tab.id == active_tab)
                    {
                        loan.agent_tabs.insert(active_tab);
                    }
                }
                if let Some(loan) = &self.loan
                    && !loan.agent_tabs.contains(&active_tab)
                    && let Some(&tab_id) = loan.agent_tabs.first()
                {
                    let engine_id = self.to_engine_tab(tab_id);
                    let _ = self.send(SidecarHostMsg::SwitchTab { tab_id: engine_id });
                }
                self.display.0.send_modify(|state| {
                    if let Some(loan) = &self.loan {
                        state.shared_tabs = loan.agent_tabs.iter().copied().collect();
                    }
                    state.active = active_tab;
                    state.tabs = mapped;
                });
            }
            SidecarEngineMsg::PopupBlocked { url, .. } => {
                if browser::origin(&url).is_some() {
                    self.display.0.send_modify(|state| {
                        state.popup_blocked = Some(url);
                        state.notice = Some("Pop-up blocked.".into());
                    });
                } else {
                    self.display.0.send_modify(|state| {
                        state.notice = Some("Pop-up blocked.".into());
                    });
                }
            }
            SidecarEngineMsg::Notice { message, .. } => {
                self.display
                    .0
                    .send_modify(|state| state.notice = Some(message));
            }
            SidecarEngineMsg::VerificationRequired { reason, .. } => {
                self.display.0.send_modify(|state| {
                    state.manual = true;
                    state.cursor = None;
                    state.verification_required = Some(reason);
                });
            }
            SidecarEngineMsg::Cursor {
                x,
                y,
                viewport_w,
                viewport_h,
                action,
                ..
            } => {
                if !self.display.manual() && x.is_finite() && y.is_finite() {
                    let action = parse_cursor_action(&action);
                    self.cursor_seq += 1;
                    if action == CursorAction::Click {
                        self.click_seq += 1;
                    } else if action == CursorAction::Scroll {
                        self.scroll_seq += 1;
                    }
                    let cursor = AgentCursor {
                        x,
                        y,
                        viewport_w: viewport_w.max(1.0),
                        viewport_h: viewport_h.max(1.0),
                        seq: self.cursor_seq,
                        click_seq: self.click_seq,
                        scroll_seq: self.scroll_seq,
                        action,
                    };
                    self.display
                        .0
                        .send_modify(|state| state.cursor = Some(cursor));
                }
            }
            SidecarEngineMsg::AgentStepResult {
                request_id,
                ok,
                result,
                error_code,
                error_message,
                screenshot_b64,
            } => {
                if let Some(pending) = self
                    .pending_step
                    .take_if(|entry| entry.request_id == request_id)
                {
                    let outcome = if ok {
                        let mut result = result;
                        self.remap_agent_result(&mut result);
                        if let Some(loan) = &self.loan
                            && let Some(tabs) = result
                                .get_mut("tabs")
                                .and_then(serde_json::Value::as_array_mut)
                        {
                            tabs.retain(|tab| {
                                tab["tab_id"]
                                    .as_u64()
                                    .is_some_and(|id| loan.agent_tabs.contains(&id))
                            });
                        }
                        if matches!(pending.step.request, Request::Observe { .. }) {
                            if let Some(origin) = result["url"].as_str().and_then(browser::origin) {
                                if !self.automatic()
                                    && !self.origins.lock().unwrap().contains(&origin)
                                {
                                    let _ = pending.step.reply.send(Failure::Blocked.outcome());
                                    return true;
                                }
                            } else {
                                let _ = pending.step.reply.send(Failure::Stale.outcome());
                                return true;
                            }
                        }
                        if pending.capture {
                            if self.screenshots >= MAX_SCREENSHOTS_PER_RUN {
                                result["screenshot"] =
                                    serde_json::json!("Run screenshot limit reached");
                            } else if let Some(b64) = screenshot_b64
                                && b64.len() <= MAX_SCREENSHOT_BASE64_BYTES
                            {
                                self.screenshots += 1;
                                *pending.step.image.lock().unwrap() =
                                    Some((pending.step.id, format!("data:image/png;base64,{b64}")));
                                result["screenshot"] =
                                    serde_json::json!("Attached for the next model request only");
                            }
                        }
                        ToolOutcome::Success { result }
                    } else {
                        ToolOutcome::Failed {
                            message: error_message
                                .unwrap_or_else(|| "Browser action failed.".into()),
                            code: Some(parse_failure_code(error_code.as_deref())),
                        }
                    };
                    let _ = pending.step.reply.send(outcome);
                }
            }
            SidecarEngineMsg::Error { message } => {
                self.display
                    .0
                    .send_modify(|state| state.notice = Some(message));
            }
            SidecarEngineMsg::Closed => return false,
        }
        true
    }

    fn handle_control(&mut self, control: Control) {
        if self.standalone
            && self.loan.is_none()
            && matches!(control, Control::Resume | Control::TakeOver)
        {
            return;
        }
        if self.loan.is_some()
            && matches!(
                control,
                Control::Switch(_) | Control::Close(_) | Control::Navigate { new_tab: true, .. }
            )
        {
            return;
        }
        let tab_id = self.to_engine_tab(self.active_tab);
        let msg = match control {
            Control::DismissPopup => {
                self.display
                    .0
                    .send_if_modified(|state| state.popup_blocked.take().is_some());
                return;
            }
            Control::Visible(visible) => SidecarHostMsg::SetVisible { visible },
            Control::Resize(width, height, scale) => SidecarHostMsg::Resize {
                width,
                height,
                scale,
            },
            Control::Navigate { url, new_tab } => {
                if browser::origin(&url).is_none() {
                    self.display.0.send_modify(|state| {
                        state.notice =
                            Some("Enter a valid HTTP or HTTPS address without credentials.".into());
                    });
                    return;
                }
                if new_tab || tab_id == 0 {
                    SidecarHostMsg::OpenTab { url }
                } else {
                    SidecarHostMsg::Navigate { tab_id, url }
                }
            }
            Control::Switch(tab_id) => SidecarHostMsg::SwitchTab {
                tab_id: self.to_engine_tab(tab_id),
            },
            Control::Close(tab_id) => SidecarHostMsg::CloseTab {
                tab_id: self.to_engine_tab(tab_id),
            },
            Control::Back => SidecarHostMsg::Back { tab_id },
            Control::Forward => SidecarHostMsg::Forward { tab_id },
            Control::Reload => SidecarHostMsg::Reload { tab_id },
            Control::Pointer {
                x,
                y,
                pressed,
                held,
                count,
            } => SidecarHostMsg::Pointer {
                tab_id,
                x,
                y,
                pressed,
                held,
                count,
            },
            Control::Scroll { x, y, dx, dy } => SidecarHostMsg::Scroll {
                tab_id,
                x,
                y,
                dx,
                dy,
            },
            Control::Key {
                key,
                text,
                modifiers,
            } => SidecarHostMsg::Key {
                tab_id,
                key,
                text,
                modifiers,
            },
            Control::Paste(text) => SidecarHostMsg::Paste { tab_id, text },
            Control::TakeOver => {
                if let Some(pending) = self.pending_step.take() {
                    pending.interrupt(Failure::Stale);
                }
                self.display.0.send_modify(|state| {
                    state.manual = true;
                    state.cursor = None;
                    state.generation += 1;
                });
                SidecarHostMsg::TakeOver
            }
            Control::Resume => {
                self.display.0.send_modify(|state| {
                    state.manual = false;
                    state.verification_required = None;
                    state.generation += 1;
                });
                SidecarHostMsg::Resume
            }
        };
        let _ = self.send(msg);
    }
    fn attach(&mut self, request: Handoff) -> bool {
        if let Some(tracker) = &mut self.restoring {
            if let Some(old) = tracker.deferred_attach.replace(request) {
                let _ = old.reply.send(false);
            }
            return false;
        }
        let Handoff {
            selection,
            approved_origin,
            mut loan,
            reply,
        } = request;
        if !self.standalone
            || self.loan.is_some()
            || !loan.prepare(
                selection.as_ref(),
                approved_origin.as_deref(),
                &self.display.0.borrow(),
            )
        {
            let _ = reply.send(false);
            return false;
        }
        let id = loan.id;
        let automatic = loan.automatic;
        if let Some(origin) = approved_origin {
            self.origins.lock().unwrap().insert(origin);
        }
        let shared_tabs = loan.agent_tabs.iter().copied().collect();
        self.loan = Some(loan);
        let allowed_origins = self.origins.lock().unwrap().iter().cloned().collect();
        if self
            .send(SidecarHostMsg::SetOriginPolicy {
                automatic,
                allowed_origins,
            })
            .is_err()
            || self.send(SidecarHostMsg::Resume).is_err()
        {
            self.detach(id);
            return false;
        }
        self.display.0.send_modify(|state| {
            state.grant = Some(id);
            state.shared_tabs = shared_tabs;
            state.manual = false;
            state.cursor = None;
            state.verification_required = None;
            state.generation += 1;
            state.notice = None;
        });
        if reply.send(true).is_err() {
            self.detach(id);
            return false;
        }
        true
    }

    fn detach(&mut self, id: u64) {
        if let Some(loan) = self.loan.take_if(|loan| loan.id == id) {
            self.origins.lock().unwrap().clear();
            if let Some(pending) = self.pending_step.take() {
                pending.interrupt(Failure::Cancelled);
            }
            self.display.0.send_modify(|state| {
                loan.retain_tabs(state);
                state.grant = None;
                state.shared_tabs.clear();
                state.manual = true;
                state.cursor = None;
                state.verification_required = None;
                state.generation += 1;
                state.notice = None;
            });
            let _ = self.send(SidecarHostMsg::TakeOver);
            let _ = self.send(SidecarHostMsg::SetOriginPolicy {
                automatic: false,
                allowed_origins: Vec::new(),
            });
        }
    }

    fn start_step(&mut self, step: Step) {
        if (self.standalone && self.loan.is_none())
            || step.grant != self.loan.as_ref().map(|loan| loan.id)
        {
            let _ = step.reply.send(ToolOutcome::Denied);
            return;
        }
        if self.display.manual() {
            let _ = step.reply.send(Failure::Stale.outcome());
            return;
        }
        if step.cancel.is_cancelled() || self.stop.is_cancelled() {
            let _ = step.reply.send(Failure::Cancelled.outcome());
            return;
        }
        if self.pending_step.is_some() {
            let _ = step.reply.send(Failure::Busy.outcome());
            return;
        }
        if let Some(loan) = &self.loan {
            let target = match &step.request {
                Request::Act(Action::CloseTab { tab_id, .. })
                    if Some(*tab_id) == loan.shared_tab || loan.agent_tabs.len() <= 1 =>
                {
                    let _ = step.reply.send(Failure::TabLimit.outcome());
                    return;
                }
                Request::Act(
                    Action::CloseTab { tab_id, .. } | Action::SwitchTab { tab_id, .. },
                ) => *tab_id,
                _ => self.active_tab,
            };
            if target != 0 && !loan.agent_tabs.contains(&target) {
                let _ = step.reply.send(ToolOutcome::Denied);
                return;
            }
        }
        if let Request::Act(Action::Navigate { url } | Action::NewTab { url }) = &step.request {
            let Some(origin) = browser::origin(url) else {
                let _ = step.reply.send(Failure::Blocked.outcome());
                return;
            };
            let automatic = self.automatic();
            let mut origins = self.origins.lock().unwrap();
            if !automatic && !origins.contains(&origin) {
                let allowed_origins = origins.iter().cloned().chain([origin.clone()]).collect();
                if self
                    .send(SidecarHostMsg::SetOriginPolicy {
                        automatic,
                        allowed_origins,
                    })
                    .is_err()
                {
                    let _ = step.reply.send(Failure::Closed.outcome());
                    return;
                }
                origins.insert(origin);
            }
        }
        step.image.lock().unwrap().take();
        let capture = matches!(
            step.request,
            Request::Observe {
                screenshot: true,
                ..
            }
        );
        let request = self.map_sidecar_request(&step.request);
        self.next_request_id += 1;
        let request_id = self.next_request_id;
        if self
            .send(SidecarHostMsg::AgentStep {
                request_id,
                request,
            })
            .is_err()
        {
            let _ = step.reply.send(Failure::Closed.outcome());
            return;
        }
        self.pending_step = Some(PendingStep {
            request_id,
            step,
            capture,
            deadline: Instant::now() + STEP_TIMEOUT,
        });
    }

    fn map_sidecar_request(&self, request: &Request) -> SidecarAgentRequest {
        match to_sidecar_request(request) {
            SidecarAgentRequest::Act {
                action:
                    SidecarAgentAction::SwitchTab {
                        observation_id,
                        tab_id,
                    },
            } => SidecarAgentRequest::Act {
                action: SidecarAgentAction::SwitchTab {
                    observation_id,
                    tab_id: self.to_engine_tab(tab_id),
                },
            },
            SidecarAgentRequest::Act {
                action:
                    SidecarAgentAction::CloseTab {
                        observation_id,
                        tab_id,
                    },
            } => SidecarAgentRequest::Act {
                action: SidecarAgentAction::CloseTab {
                    observation_id,
                    tab_id: self.to_engine_tab(tab_id),
                },
            },
            other => other,
        }
    }

    fn poll_pending_step(&mut self) {
        let reason = match self.pending_step.as_ref() {
            Some(pending) if pending.step.cancel.is_cancelled() || self.stop.is_cancelled() => {
                Some(Failure::Cancelled)
            }
            Some(pending) if Instant::now() >= pending.deadline => Some(Failure::Timeout),
            _ => None,
        };
        if let Some(reason) = reason
            && let Some(pending) = self.pending_step.take()
        {
            pending.interrupt(reason);
            let _ = self.send(SidecarHostMsg::TakeOver);
            if !self.display.manual() {
                let _ = self.send(SidecarHostMsg::Resume);
            }
        }
    }
}

fn to_sidecar_request(request: &Request) -> SidecarAgentRequest {
    match request {
        Request::Observe {
            offset,
            text_offset,
            screenshot,
        } => SidecarAgentRequest::Observe {
            offset: *offset,
            text_offset: *text_offset,
            screenshot: *screenshot,
        },
        Request::Act(action) => SidecarAgentRequest::Act {
            action: match action {
                Action::Navigate { url } => SidecarAgentAction::Navigate { url: url.clone() },
                Action::NewTab { url } => SidecarAgentAction::NewTab { url: url.clone() },
                Action::SwitchTab {
                    observation_id,
                    tab_id,
                } => SidecarAgentAction::SwitchTab {
                    observation_id: observation_id.clone(),
                    tab_id: *tab_id,
                },
                Action::CloseTab {
                    observation_id,
                    tab_id,
                } => SidecarAgentAction::CloseTab {
                    observation_id: observation_id.clone(),
                    tab_id: *tab_id,
                },
                Action::Click {
                    observation_id,
                    r#ref,
                } => SidecarAgentAction::Click {
                    observation_id: observation_id.clone(),
                    r#ref: *r#ref,
                },
                Action::Hover {
                    observation_id,
                    r#ref,
                } => SidecarAgentAction::Hover {
                    observation_id: observation_id.clone(),
                    r#ref: *r#ref,
                },
                Action::Type {
                    observation_id,
                    r#ref,
                    text,
                } => SidecarAgentAction::Type {
                    observation_id: observation_id.clone(),
                    r#ref: *r#ref,
                    text: text.clone(),
                },
                Action::PressKey {
                    observation_id,
                    r#ref,
                    key,
                } => SidecarAgentAction::PressKey {
                    observation_id: observation_id.clone(),
                    r#ref: *r#ref,
                    key: key.clone(),
                },
                Action::Scroll {
                    observation_id,
                    direction,
                } => SidecarAgentAction::Scroll {
                    observation_id: observation_id.clone(),
                    direction: direction.clone(),
                },
                Action::WaitFor {
                    observation_id,
                    text,
                } => SidecarAgentAction::WaitFor {
                    observation_id: observation_id.clone(),
                    text: text.clone(),
                },
                Action::Back { observation_id } => SidecarAgentAction::Back {
                    observation_id: observation_id.clone(),
                },
                Action::Forward { observation_id } => SidecarAgentAction::Forward {
                    observation_id: observation_id.clone(),
                },
            },
        },
    }
}

fn parse_cursor_action(action: &str) -> CursorAction {
    match action {
        "click" => CursorAction::Click,
        "hover" => CursorAction::Hover,
        "type" => CursorAction::Type,
        "key" => CursorAction::Key,
        "scroll" => CursorAction::Scroll,
        _ => CursorAction::Move,
    }
}

fn parse_failure_code(code: Option<&str>) -> ToolFailureCode {
    match code {
        Some("stale_observation") => ToolFailureCode::PreviewStale,
        Some("blocked_target" | "origin_blocked") => ToolFailureCode::PermissionDenied,
        Some("limit_exceeded") => ToolFailureCode::LimitExceeded,
        Some("timeout") => ToolFailureCode::CommandTimeout,
        _ => ToolFailureCode::ScopeUnavailable,
    }
}

impl Backend for SidecarBackend {
    fn run(&mut self, first: Option<Step>) {
        if let Some(step) = first {
            self.start_step(step);
        }
        let mut got_closed = false;
        while !self.stop.is_cancelled() {
            if let Some(loan) = &self.loan
                && loan.stop.is_cancelled()
            {
                let id = loan.id;
                self.detach(id);
            }
            self.poll_pending_step();
            if let Some(tracker) = &self.restoring
                && Instant::now() >= tracker.deadline
            {
                if tracker.opened_any && tracker.remaining.is_empty() {
                    self.finish_restore(None, self.active_tab);
                } else {
                    self.display.0.send_modify(|state| {
                        state.notice = Some(
                            "Could not restore browser tabs. Select Restore to try again.".into(),
                        );
                    });
                    break;
                }
            }
            let Ok(event) = self.events.recv_timeout(Duration::from_millis(50)) else {
                if let Ok(Some(status)) = self.child.try_wait() {
                    self.exited = true;
                    if !self.stop.is_cancelled() && !got_closed {
                        self.display.0.send_modify(|state| {
                            if state.notice.is_none() {
                                state.notice = Some(format!(
                                    "CEF browser engine exited unexpectedly ({status})."
                                ));
                            }
                        });
                    }
                    break;
                }
                continue;
            };
            match event {
                Event::Control(command) => {
                    let current = {
                        let state = self.display.0.borrow();
                        command.generation == state.generation && state.manual
                    };
                    if current
                        || matches!(
                            command.input,
                            Control::Visible(_)
                                | Control::Resize(..)
                                | Control::TakeOver
                                | Control::DismissPopup
                        )
                    {
                        self.handle_control(command.input);
                    }
                }
                Event::Packet(packet) => {
                    let Ok(msg) = serde_json::from_value::<SidecarEngineMsg>(packet) else {
                        self.display.0.send_modify(|state| {
                            state.notice =
                                Some("CEF browser engine sent an invalid message.".into());
                        });
                        break;
                    };
                    if matches!(msg, SidecarEngineMsg::Closed) {
                        got_closed = true;
                    }
                    if !self.handle_engine_msg(msg) {
                        break;
                    }
                }
                Event::Step(step) => self.start_step(step),
                Event::Attach(request) => {
                    if self.attach(request) {
                        self.screenshots = 0;
                    }
                }
                Event::Release(id) => self.detach(id),
                Event::Open => {}
                Event::Suspend => break,
                Event::Closed => {
                    if !self.stop.is_cancelled() && !got_closed {
                        self.display.0.send_modify(|state| {
                            if state.notice.is_none() {
                                state.notice =
                                    Some("CEF browser engine closed unexpectedly.".into());
                            }
                        });
                    }
                    break;
                }
            }
        }
        if let Some(tracker) = self.restoring.take()
            && let Some(handoff) = tracker.deferred_attach
        {
            let _ = handoff.reply.send(false);
        }
        if let Some(pending) = self.pending_step.take() {
            pending.interrupt(Failure::Closed);
        }
        if !self.exited {
            shutdown_child(&mut self.child, &self.input);
            self.exited = true;
        }
    }
}

fn read_loop(stdout: std::process::ChildStdout, sender: SyncSender<Event>) {
    let mut reader = BufReader::new(stdout);
    loop {
        let mut line = Vec::new();
        let read = reader
            .by_ref()
            .take(MAX_FRAME_LINE_BYTES as u64)
            .read_until(b'\n', &mut line);
        if read.is_err() || line.is_empty() {
            break;
        }
        if !line.ends_with(b"\n") && line.len() >= MAX_FRAME_LINE_BYTES {
            break;
        }
        let Ok(packet) = serde_json::from_slice(&line) else {
            break;
        };
        if sender.send(Event::Packet(packet)).is_err() {
            return;
        }
    }
    let _ = sender.send(Event::Closed);
}

fn write_loop(mut stdin: ChildStdin, rx: Receiver<SidecarHostMsg>) {
    while let Ok(msg) = rx.recv() {
        let Ok(mut bytes) = serde_json::to_vec(&msg) else {
            continue;
        };
        bytes.push(b'\n');
        if stdin.write_all(&bytes).is_err() || stdin.flush().is_err() {
            break;
        }
    }
}

impl Drop for SidecarBackend {
    fn drop(&mut self) {
        if !self.exited {
            shutdown_child(&mut self.child, &self.input);
            self.exited = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser::sidecar_protocol::SidecarTab;

    #[test]
    fn engine_messages_update_panel_state_and_popup_banner() {
        let (tx, rx) = tokio::sync::watch::channel(Default::default());
        let display = Display(tx);
        let (event_tx, event_rx) = std::sync::mpsc::sync_channel(4);
        let (msg_tx, _msg_rx) = std::sync::mpsc::sync_channel(4);
        let mut child = if cfg!(windows) {
            Command::new("cmd").args(["/C", "exit 0"]).spawn().unwrap()
        } else {
            Command::new("true").spawn().unwrap()
        };
        let _ = child.wait();
        let mut backend = SidecarBackend {
            standalone: false,
            loan: None,
            child,
            input: msg_tx,
            events: event_rx,
            display,
            stop: CancellationToken::new(),
            active_tab: 0,
            manual_origin_allowed: false,
            origins: Default::default(),
            next_request_id: 0,
            pending_step: None,
            screenshots: 0,
            cursor_seq: 0,
            click_seq: 0,
            scroll_seq: 0,
            frame_slots: None,
            exited: true,
            restoring: None,
            engine_to_logical: BTreeMap::new(),
            logical_to_engine: BTreeMap::new(),
            next_logical_id: 1,
            restored_titles: BTreeMap::new(),
        };
        drop(event_tx);

        assert!(backend.handle_engine_msg(SidecarEngineMsg::Ready {
            protocol_version: SIDECAR_PROTOCOL_VERSION,
            engine_version: 1,
            persistent_profile: true,
        }));
        assert!(backend.handle_engine_msg(SidecarEngineMsg::TabsChanged {
            active_tab: 3,
            tabs: vec![SidecarTab {
                id: 3,
                title: "Example".into(),
                url: "https://example.com".into(),
            }],
        }));
        assert!(backend.handle_engine_msg(SidecarEngineMsg::PopupBlocked {
            tab_id: 3,
            url: "https://auth.example.com/login".into(),
            user_gesture: true,
        }));
        assert!(backend.handle_engine_msg(SidecarEngineMsg::Frame {
            tab_id: 3,
            width: 100,
            height: 80,
            format: SidecarFrameFormat::Png,
            data_b64: "AQID".into(),
        }));

        let state = rx.borrow();
        assert_eq!(state.active, 3);
        assert_eq!(state.tabs.len(), 1);
        assert_eq!(
            state.popup_blocked.as_deref(),
            Some("https://auth.example.com/login")
        );
        assert_eq!(state.frame.as_deref(), Some("AQID"));
        drop(state);

        backend.handle_control(Control::DismissPopup);
        assert!(rx.borrow().popup_blocked.is_none());
        assert!(!backend.handle_engine_msg(SidecarEngineMsg::Ready {
            protocol_version: SIDECAR_PROTOCOL_VERSION + 1,
            engine_version: 1,
            persistent_profile: true,
        }));
    }

    #[test]
    fn cursor_and_agent_step_results_update_state_and_images() {
        let (tx, rx) = tokio::sync::watch::channel(Default::default());
        let display = Display(tx);
        let (_event_tx, event_rx) = std::sync::mpsc::sync_channel(4);
        let (msg_tx, msg_rx) = std::sync::mpsc::sync_channel(4);
        let mut child = if cfg!(windows) {
            Command::new("cmd").args(["/C", "exit 0"]).spawn().unwrap()
        } else {
            Command::new("true").spawn().unwrap()
        };
        let _ = child.wait();
        let mut backend = SidecarBackend {
            standalone: false,
            loan: None,
            child,
            input: msg_tx,
            events: event_rx,
            display,
            stop: CancellationToken::new(),
            active_tab: 1,
            manual_origin_allowed: false,
            origins: Default::default(),
            next_request_id: 0,
            pending_step: None,
            screenshots: 0,
            cursor_seq: 0,
            click_seq: 0,
            scroll_seq: 0,
            frame_slots: None,
            exited: true,
            restoring: None,
            engine_to_logical: BTreeMap::new(),
            logical_to_engine: BTreeMap::new(),
            next_logical_id: 1,
            restored_titles: BTreeMap::new(),
        };

        assert!(backend.handle_engine_msg(SidecarEngineMsg::Cursor {
            tab_id: 1,
            x: 120.0,
            y: 240.0,
            viewport_w: 1000.0,
            viewport_h: 800.0,
            action: "click".into(),
        }));
        let cursor = rx.borrow().cursor.clone().unwrap();
        assert_eq!(cursor.action, CursorAction::Click);
        assert_eq!(cursor.click_seq, 1);

        let image = Arc::new(std::sync::Mutex::new(None));
        backend
            .origins
            .lock()
            .unwrap()
            .insert("https://example.com".into());
        let (reply, mut reply_rx) = tokio::sync::oneshot::channel();
        backend.start_step(Step {
            grant: None,
            image: image.clone(),
            id: "call-1".into(),
            request: Request::Observe {
                offset: 0,
                text_offset: 0,
                screenshot: true,
            },
            cancel: CancellationToken::new(),
            reply,
        });
        assert!(matches!(
            msg_rx.try_recv().unwrap(),
            SidecarHostMsg::AgentStep { request_id: 1, .. }
        ));
        assert!(
            backend.handle_engine_msg(SidecarEngineMsg::AgentStepResult {
                request_id: 1,
                ok: true,
                result: serde_json::json!({"observation_id": "cef-1", "url":"https://example.com/"}),
                error_code: None,
                error_message: None,
                screenshot_b64: Some("AQID".into()),
            })
        );
        let outcome = reply_rx.try_recv().unwrap();
        assert!(matches!(outcome, ToolOutcome::Success { .. }));
        assert_eq!(
            image
                .lock()
                .unwrap()
                .as_ref()
                .map(|(id, url)| (id.as_str(), url.as_str())),
            Some(("call-1", "data:image/png;base64,AQID"))
        );
        let (reply, _result) = tokio::sync::oneshot::channel();
        backend.start_step(Step {
            grant: None,
            image: Default::default(),
            id: "approved".into(),
            request: Request::Act(Action::Navigate {
                url: "https://example.org/path".into(),
            }),
            cancel: CancellationToken::new(),
            reply,
        });
        assert!(
            matches!(msg_rx.try_recv().unwrap(), SidecarHostMsg::SetOriginPolicy {automatic:false, allowed_origins} if allowed_origins == ["https://example.com", "https://example.org"])
        );
        assert!(matches!(
            msg_rx.try_recv().unwrap(),
            SidecarHostMsg::AgentStep { request_id: 2, .. }
        ));
    }

    #[test]
    fn shared_tab_attach_step_and_release_enforce_grant() {
        let mut owner = crate::browser::Browser::default();
        owner.standalone = true;
        let owner = Arc::new(owner);
        let initial = crate::browser::PanelState {
            standalone: true,
            manual: true,
            active: 2,
            tabs: vec![TabInfo {
                id: 2,
                title: "Shared".into(),
                url: "https://example.com/form".into(),
            }],
            ..Default::default()
        };
        owner.display.0.send_replace(initial.clone());
        let selection = owner.select_tab(&initial).unwrap();
        let (msg_tx, msg_rx) = std::sync::mpsc::sync_channel(8);
        let (_event_tx, event_rx) = std::sync::mpsc::sync_channel(4);
        let mut child = if cfg!(windows) {
            Command::new("cmd").args(["/C", "exit 0"]).spawn().unwrap()
        } else {
            Command::new("true").spawn().unwrap()
        };
        let _ = child.wait();
        let mut backend = SidecarBackend {
            standalone: true,
            loan: None,
            child,
            input: msg_tx,
            events: event_rx,
            display: owner.display.clone(),
            stop: CancellationToken::new(),
            active_tab: 2,
            manual_origin_allowed: false,
            origins: owner.origins.clone(),
            next_request_id: 0,
            pending_step: None,
            screenshots: 0,
            cursor_seq: 0,
            click_seq: 0,
            scroll_seq: 0,
            frame_slots: None,
            exited: true,
            restoring: None,
            engine_to_logical: BTreeMap::new(),
            logical_to_engine: BTreeMap::new(),
            next_logical_id: 1,
            restored_titles: BTreeMap::new(),
        };

        let (reply, mut attached) = tokio::sync::oneshot::channel();
        assert!(backend.attach(Handoff {
            approved_origin: Some(selection.origin.clone()),
            selection: Some(selection),
            loan: Loan {
                id: 77,
                shared_tab: Some(2),
                agent_tabs: std::collections::BTreeSet::new(),
                automatic: true,
                stop: CancellationToken::new(),
            },
            reply,
        }));
        assert!(attached.try_recv().unwrap());
        assert!(!owner.display.0.borrow().manual);
        assert!(
            owner
                .origins
                .lock()
                .unwrap()
                .contains("https://example.com")
        );
        assert!(matches!(
            msg_rx.try_recv().unwrap(),
            SidecarHostMsg::SetOriginPolicy {
                automatic: true,
                ..
            }
        ));
        assert!(matches!(msg_rx.try_recv().unwrap(), SidecarHostMsg::Resume));

        let (wrong_reply, mut wrong_rx) = tokio::sync::oneshot::channel();
        backend.start_step(Step {
            grant: Some(99),
            image: Default::default(),
            id: "wrong".into(),
            request: Request::Observe {
                offset: 0,
                text_offset: 0,
                screenshot: false,
            },
            cancel: CancellationToken::new(),
            reply: wrong_reply,
        });
        assert!(matches!(wrong_rx.try_recv().unwrap(), ToolOutcome::Denied));

        backend.detach(77);
        assert!(owner.display.0.borrow().manual);
        assert!(owner.origins.lock().unwrap().is_empty());
        assert!(matches!(
            msg_rx.try_recv().unwrap(),
            SidecarHostMsg::TakeOver
        ));
        assert!(matches!(
            msg_rx.try_recv().unwrap(),
            SidecarHostMsg::SetOriginPolicy {
                automatic: false,
                ..
            }
        ));
    }

    #[test]
    fn frame_slot_reader_validates_bounds_and_bmp_header() {
        let dir = tempfile::tempdir().unwrap();
        let mut bytes = Vec::with_capacity(BMP_HEADER_BYTES + 8);
        bytes.extend_from_slice(b"BM");
        bytes.resize(BMP_HEADER_BYTES + 8, 7);
        std::fs::write(dir.path().join("slot-0.bmp"), &bytes).unwrap();
        assert!(read_frame_slot(dir.path(), 0, 2, 1, bytes.len() as u64).is_some());
        assert!(read_frame_slot(dir.path(), MAX_FRAME_SLOTS, 2, 1, bytes.len() as u64).is_none());
        assert!(read_frame_slot(dir.path(), 0, 2, 2, bytes.len() as u64).is_none());
        assert!(read_frame_slot(dir.path(), 0, MAX_SLOT_WIDTH + 1, 1, 0).is_none());
    }

    #[test]
    fn initial_control_resumes_only_agent_owned_sessions() {
        assert_eq!(initial_control_message(false), Some(SidecarHostMsg::Resume));
        assert_eq!(initial_control_message(true), None);
    }

    #[test]
    fn sidecar_restore_maps_saved_tab_ids_and_defers_attach() {
        let mut owner = crate::browser::Browser::default();
        owner.standalone = true;
        let owner = Arc::new(owner);
        let saved_tabs = vec![
            SavedTab {
                id: 2,
                title: "Blank".into(),
                url: String::new(),
            },
            SavedTab {
                id: 5,
                title: "Saved".into(),
                url: "https://example.com/page".into(),
            },
        ];
        owner.display.0.send_replace(crate::browser::PanelState {
            standalone: true,
            manual: true,
            suspended: true,
            restoring: true,
            active: 2,
            tabs: saved_tabs
                .iter()
                .map(|tab| TabInfo {
                    id: tab.id,
                    title: tab.title.clone(),
                    url: tab.url.clone(),
                })
                .collect(),
            ..Default::default()
        });
        let (msg_tx, msg_rx) = std::sync::mpsc::sync_channel(8);
        let (_event_tx, event_rx) = std::sync::mpsc::sync_channel(4);
        let mut child = if cfg!(windows) {
            Command::new("cmd").args(["/C", "exit 0"]).spawn().unwrap()
        } else {
            Command::new("true").spawn().unwrap()
        };
        let _ = child.wait();
        let mut backend = SidecarBackend {
            standalone: true,
            loan: None,
            child,
            input: msg_tx,
            events: event_rx,
            display: owner.display.clone(),
            stop: CancellationToken::new(),
            active_tab: 0,
            manual_origin_allowed: false,
            origins: owner.origins.clone(),
            next_request_id: 0,
            pending_step: None,
            screenshots: 0,
            cursor_seq: 0,
            click_seq: 0,
            scroll_seq: 0,
            frame_slots: None,
            exited: true,
            restoring: None,
            engine_to_logical: BTreeMap::new(),
            logical_to_engine: BTreeMap::new(),
            next_logical_id: 1,
            restored_titles: BTreeMap::new(),
        };
        let completed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let guard = RestoreGuard::new(owner.meta.clone(), owner.display.clone(), completed.clone());
        backend
            .begin_restore(
                RestorePlan {
                    tabs: saved_tabs,
                    active_tab: 2,
                },
                Some(guard),
            )
            .unwrap();
        assert_eq!(
            msg_rx.try_recv().unwrap(),
            SidecarHostMsg::OpenTab {
                url: "about:blank".into()
            }
        );
        assert_eq!(
            msg_rx.try_recv().unwrap(),
            SidecarHostMsg::OpenTab {
                url: "https://example.com/page".into()
            }
        );
        assert!(backend.handle_engine_msg(SidecarEngineMsg::TabsChanged {
            active_tab: 1,
            tabs: vec![SidecarTab {
                id: 1,
                title: String::new(),
                url: "about:blank".into(),
            }],
        }));
        assert!(backend.restoring.is_some());
        assert!(owner.display.0.borrow().suspended);
        assert!(backend.handle_engine_msg(SidecarEngineMsg::TabsChanged {
            active_tab: 2,
            tabs: vec![
                SidecarTab {
                    id: 1,
                    title: String::new(),
                    url: "about:blank".into(),
                },
                SidecarTab {
                    id: 2,
                    title: String::new(),
                    url: "https://example.com/page".into(),
                },
            ],
        }));
        assert_eq!(
            msg_rx.try_recv().unwrap(),
            SidecarHostMsg::SwitchTab { tab_id: 1 }
        );
        let (reply, mut attached) = tokio::sync::oneshot::channel();
        assert!(!backend.attach(Handoff {
            selection: None,
            approved_origin: None,
            loan: Loan {
                id: 1,
                shared_tab: None,
                agent_tabs: std::collections::BTreeSet::new(),
                automatic: false,
                stop: CancellationToken::new(),
            },
            reply,
        }));
        assert!(attached.try_recv().is_err());
        assert!(backend.handle_engine_msg(SidecarEngineMsg::TabsChanged {
            active_tab: 1,
            tabs: vec![
                SidecarTab {
                    id: 1,
                    title: String::new(),
                    url: "about:blank".into(),
                },
                SidecarTab {
                    id: 2,
                    title: "Loaded".into(),
                    url: "https://example.com/page".into(),
                },
            ],
        }));
        assert!(backend.restoring.is_none());
        assert!(completed.load(std::sync::atomic::Ordering::Acquire));
        assert!(!attached.try_recv().unwrap());
        let state = owner.display.0.borrow();
        assert!(!state.suspended);
        assert!(!state.restoring);
        assert_eq!(state.active, 2);
        assert_eq!(state.tabs.len(), 2);
        assert_eq!(state.tabs[0].id, 2);
        assert_eq!(state.tabs[0].url, "");
        assert_eq!(state.tabs[0].title, "Blank");
        assert_eq!(state.tabs[1].id, 5);
        assert_eq!(state.tabs[1].title, "Loaded");
        drop(state);

        let mut step_result = serde_json::json!({
            "active_tab": 2,
            "tabs": [{"tab_id": 1}, {"tab_id": 2}]
        });
        backend.remap_agent_result(&mut step_result);
        assert_eq!(step_result["active_tab"], 5);
        assert_eq!(step_result["tabs"][0]["tab_id"], 2);
        assert_eq!(step_result["tabs"][1]["tab_id"], 5);
        assert_eq!(backend.to_engine_tab(5), 2);
        assert_eq!(backend.map_logical_tab(3), 6);
    }
}
