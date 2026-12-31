use super::{
    Backend, CHANNEL_CAPACITY, Event, Failure, Handoff, LaunchOptions, Loan, Result, STEP_TIMEOUT,
    Step, TabInfo,
    panel::{AgentCursor, Control, CursorAction, Display, RawFrame},
    sidecar_protocol::{
        BMP_HEADER_BYTES, MAX_FRAME_LINE_BYTES, MAX_FRAME_SLOTS, MAX_SCREENSHOT_BASE64_BYTES,
        MAX_SCREENSHOTS_PER_RUN, MAX_SLOT_HEIGHT, MAX_SLOT_WIDTH, SIDECAR_PROTOCOL_VERSION,
        SidecarAgentAction, SidecarAgentRequest, SidecarEngineMsg, SidecarFrameFormat,
        SidecarHostMsg,
    },
};
use optimal_core::{
    browser::{self, Action, Request},
    tools::{ToolFailureCode, ToolOutcome},
};
use std::{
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
        let backend = Self {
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
        Ok(backend)
    }

    fn send(&self, msg: SidecarHostMsg) -> Result<()> {
        self.input.try_send(msg).map_err(|_| Failure::Closed)
    }

    fn handle_engine_msg(&mut self, msg: SidecarEngineMsg) -> bool {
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
                if self.active_tab == 0 || self.active_tab == tab_id {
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
                if (self.active_tab == 0 || self.active_tab == tab_id)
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
                self.active_tab = active_tab;
                let mapped = tabs
                    .into_iter()
                    .map(|tab| TabInfo {
                        id: tab.id,
                        title: tab.title,
                        url: tab.url,
                    })
                    .collect();
                self.display.0.send_modify(|state| {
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
        if self.loan.is_some()
            && matches!(
                control,
                Control::Switch(_) | Control::Close(_) | Control::Navigate { new_tab: true, .. }
            )
        {
            return;
        }
        let tab_id = self.active_tab;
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
            Control::Switch(tab_id) => SidecarHostMsg::SwitchTab { tab_id },
            Control::Close(tab_id) => SidecarHostMsg::CloseTab { tab_id },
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
        let Handoff {
            selection,
            loan,
            reply,
        } = request;
        if !self.standalone
            || self.loan.is_some()
            || !selection.matches(&self.display.0.borrow())
            || loan.stop.is_cancelled()
        {
            let _ = reply.send(false);
            return false;
        }
        let id = loan.id;
        let shared_tab = selection.tab;
        let automatic = loan.automatic;
        self.origins.lock().unwrap().insert(selection.origin);
        self.loan = Some(Loan {
            shared_tab,
            agent_tabs: std::collections::BTreeSet::from([shared_tab]),
            ..loan
        });
        let shared_tabs = vec![shared_tab];
        self.display.0.send_modify(|state| {
            state.grant = Some(id);
            state.shared_tabs = shared_tabs;
            state.manual = false;
            state.cursor = None;
            state.verification_required = None;
            state.generation += 1;
            state.notice = None;
        });
        let allowed_origins = self.origins.lock().unwrap().iter().cloned().collect();
        let _ = self.send(SidecarHostMsg::SetOriginPolicy {
            automatic,
            allowed_origins,
        });
        let _ = self.send(SidecarHostMsg::Resume);
        if reply.send(true).is_err() {
            self.detach(id);
            return false;
        }
        true
    }

    fn detach(&mut self, id: u64) {
        if self.loan.as_ref().is_some_and(|loan| loan.id == id) {
            self.loan = None;
            self.origins.lock().unwrap().clear();
            if let Some(pending) = self.pending_step.take() {
                let _ = pending.step.reply.send(Failure::Cancelled.outcome());
            }
            self.display.0.send_modify(|state| {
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
        let capture = matches!(
            step.request,
            Request::Observe {
                screenshot: true,
                ..
            }
        );
        let request = to_sidecar_request(&step.request);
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

    fn poll_pending_step(&mut self) {
        let outcome = match self.pending_step.as_ref() {
            Some(pending) if pending.step.cancel.is_cancelled() || self.stop.is_cancelled() => {
                Some(Failure::Cancelled.outcome())
            }
            Some(pending) if Instant::now() >= pending.deadline => Some(Failure::Timeout.outcome()),
            _ => None,
        };
        if let Some(outcome) = outcome
            && let Some(pending) = self.pending_step.take()
        {
            let _ = pending.step.reply.send(outcome);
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
                Event::Control(command) => self.handle_control(command.input),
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
        if let Some(pending) = self.pending_step.take() {
            let _ = pending.step.reply.send(Failure::Closed.outcome());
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
                result: serde_json::json!({"observation_id": "cef-1"}),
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
        };

        let (reply, mut attached) = tokio::sync::oneshot::channel();
        assert!(backend.attach(Handoff {
            selection,
            loan: Loan {
                id: 77,
                shared_tab: 2,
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
}
