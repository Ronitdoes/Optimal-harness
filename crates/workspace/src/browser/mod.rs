mod handoff;
mod native;
pub use handoff::TabSelection;
use handoff::{Handoff, Loan};
mod page;
mod panel;
mod profile;
mod protocol;
mod sidecar;
pub mod sidecar_install;
pub mod sidecar_protocol;
mod tabs;
pub use panel::{AgentCursor, Control, CursorAction, Panel, PanelState, TabInfo};
use panel::{Command, Display};
pub use profile::clear_profile_data;
use tabs::Tabs;
#[cfg(test)]
mod tests;

use optimal_core::{
    browser::{self, Action, Request},
    tools::{ToolFailureCode as Code, ToolOutcome, ValidatedCall},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, VecDeque},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

const MAX_STEPS: usize = 120;
const CHANNEL_CAPACITY: usize = 64;
const STEP_TIMEOUT: Duration = Duration::from_secs(15);
const CANCEL_POLL: Duration = Duration::from_millis(30);
const MAX_LIFETIME: Duration = Duration::from_secs(30 * 60);

type Result<T> = std::result::Result<T, Failure>;

#[derive(Debug)]
enum Failure {
    Stale,
    Blocked,
    Timeout,
    Closed,
    Cancelled,
    Unavailable,
    Busy,
    Denied,
    Protocol,
    Navigation,
    Limit,
    TabLimit,
}

impl Failure {
    fn outcome(&self) -> ToolOutcome {
        let (code, message) = match self {
            Self::Cancelled => return ToolOutcome::Interrupted { result: None },
            Self::Denied => return ToolOutcome::Denied,
            Self::Stale => (
                Code::PreviewStale,
                "stale_observation. Observe again and choose a current visible, enabled element.",
            ),
            Self::Blocked => (
                Code::PermissionDenied,
                "Browser target blocked. Only approved HTTP(S) pages and ordinary controls are available. Use navigate to request another origin.",
            ),
            Self::Timeout => (
                Code::CommandTimeout,
                "Browser step timed out. Observe the page before taking further action.",
            ),
            Self::Closed => (
                Code::ScopeUnavailable,
                "The managed browser has closed. Ask the user to start a new /browser run.",
            ),
            Self::Unavailable => (
                Code::ProgramUnavailable,
                "Could not launch the managed browser. Install Chrome, Edge, Brave or Chromium in its default location.",
            ),
            Self::Busy => (Code::Busy, "Another run owns the managed browser."),
            Self::TabLimit => (Code::LimitExceeded, "Keep at least one tab open."),
            Self::Protocol => (
                Code::ScopeUnavailable,
                "The page could not be inspected. Observe again before acting.",
            ),
            Self::Navigation => (
                Code::HttpFailed,
                "Navigation failed. Check the address and observe the current page.",
            ),
            Self::Limit => (
                Code::LimitExceeded,
                "Browser run limit reached. Stop and report the current state.",
            ),
        };
        ToolOutcome::Failed {
            message: message.into(),
            code: Some(code),
        }
    }
}

type ObservationImage = Arc<Mutex<Option<(String, String)>>>;

struct Step {
    grant: Option<u64>,
    image: ObservationImage,
    id: String,
    request: Request,
    cancel: CancellationToken,
    reply: oneshot::Sender<ToolOutcome>,
}

enum Event {
    Open,
    Attach(Handoff),
    Release(u64),
    Step(Step),
    Control(Command),
    Packet(Value),
    Closed,
}

struct Worker {
    input: SyncSender<Event>,
    thread: thread::JoinHandle<()>,
}

#[derive(Default)]
pub struct Browser {
    standalone: bool,
    automatic: bool,
    profile_dir: Option<std::path::PathBuf>,
    grant: Option<u64>,
    image: ObservationImage,
    origins: Arc<Mutex<BTreeSet<String>>>,
    worker: Arc<Mutex<Option<Worker>>>,
    display: Display,
    stop: CancellationToken,
}

impl Browser {
    pub fn with_full_control(automatic: bool) -> Self {
        Self::with_full_control_and_profile(automatic, None)
    }

    pub fn with_full_control_and_profile(
        automatic: bool,
        profile_dir: Option<std::path::PathBuf>,
    ) -> Self {
        let mut browser = Self::default();
        browser.automatic = automatic;
        browser.profile_dir = profile_dir;
        browser
    }

    pub fn is_automatic(&self) -> bool {
        self.automatic
    }

    fn spawn_worker(&self) -> Option<Worker> {
        let (input, events) = mpsc::sync_channel(CHANNEL_CAPACITY);
        let sender = input.clone();
        let stop = self.stop.clone();
        let display = self.display.clone();
        let origins = self.origins.clone();
        let automatic = self.automatic;
        let profile_dir = self.profile_dir.clone();
        let thread = thread::Builder::new()
            .name("optimal-browser".into())
            .spawn(move || {
                serve(
                    events,
                    sender,
                    origins,
                    stop,
                    display.clone(),
                    automatic,
                    profile_dir,
                );
                display.close();
            })
            .ok()?;
        Some(Worker { input, thread })
    }
    pub fn image(&self, call_id: &str) -> Option<String> {
        if self.is_manual() {
            return None;
        }
        self.image
            .lock()
            .unwrap()
            .as_ref()
            .filter(|(id, _)| id == call_id)
            .map(|(_, url)| url.clone())
    }

    pub fn requires_approval(&self, call: &ValidatedCall) -> bool {
        if self.automatic {
            return false;
        }
        call.arguments()
            .get("url")
            .and_then(Value::as_str)
            .and_then(browser::origin)
            .is_some_and(|origin| !self.origins.lock().unwrap().contains(&origin))
    }

    pub async fn execute(&self, call: &ValidatedCall, cancel: &CancellationToken) -> ToolOutcome {
        let Ok(request) = browser::parse(call) else {
            return ToolOutcome::Denied;
        };
        if self.standalone || self.grant != self.display.0.borrow().grant {
            return ToolOutcome::Denied;
        }
        if cancel.is_cancelled() || self.stop.is_cancelled() {
            return Failure::Cancelled.outcome();
        }
        if self.is_manual() {
            return tokio::select! {
                biased;
                _ = cancel.cancelled() => Failure::Cancelled.outcome(),
                _ = self.stop.cancelled() => Failure::Cancelled.outcome(),
                _ = self.wait_for_control() => Failure::Stale.outcome(),
            };
        }
        let (reply, rx) = oneshot::channel();
        {
            let mut slot = self.worker.lock().unwrap();
            if slot.is_none() {
                if !matches!(
                    request,
                    Request::Act(Action::Navigate { .. } | Action::NewTab { .. })
                ) {
                    return ToolOutcome::Failed {
                        message: "Use browser_act with navigate and an HTTP(S) URL first.".into(),
                        code: Some(Code::InvalidArgument),
                    };
                }
                let Some(worker) = self.spawn_worker() else {
                    return Failure::Unavailable.outcome();
                };
                *slot = Some(worker);
            }
            if slot
                .as_ref()
                .unwrap()
                .input
                .try_send(Event::Step(Step {
                    grant: self.grant,
                    image: self.image.clone(),
                    id: call.id().into(),
                    request,
                    cancel: cancel.clone(),
                    reply,
                }))
                .is_err()
            {
                return Failure::Closed.outcome();
            }
        }
        let outcome = rx.await.unwrap_or_else(|_| Failure::Closed.outcome());
        if self.is_manual() {
            tokio::select! {
                _ = cancel.cancelled() => {},
                _ = self.stop.cancelled() => {},
                _ = self.wait_for_control() => {},
            }
        }
        outcome
    }

    pub async fn finish(&self) {
        if let Some(id) = self.grant {
            self.release(id);
            let mut state = self.display.0.subscribe();
            let _ =
                tokio::time::timeout(STEP_TIMEOUT, state.wait_for(|s| s.grant != Some(id))).await;
            self.image.lock().unwrap().take();
            return;
        }
        self.stop.cancel();
        let worker = self.worker.lock().unwrap().take();
        if let Some(worker) = worker {
            let _ = worker.input.try_send(Event::Closed);
            let _ = tokio::task::spawn_blocking(move || worker.thread.join()).await;
        }
        self.image.lock().unwrap().take();
        self.display.close();
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        if let Some(id) = self.grant {
            self.release(id);
            return;
        }
        self.stop.cancel();
        if let Some(worker) = self.worker.lock().unwrap().take() {
            let _ = worker.input.try_send(Event::Closed);
        }
    }
}

pub fn open_in_system_browser(url: &str) -> std::io::Result<()> {
    if browser::origin(url).is_none() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "only HTTP and HTTPS addresses can be opened in the system browser",
        ));
    }
    #[cfg(windows)]
    {
        std::process::Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", url])
            .spawn()?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg(url).spawn()?;
        Ok(())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open").arg(url).spawn()?;
        Ok(())
    }
}

trait Backend {
    fn run(&mut self, first: Option<Step>);
}

fn serve(
    events: Receiver<Event>,
    sender: SyncSender<Event>,
    origins: Arc<Mutex<BTreeSet<String>>>,
    stop: CancellationToken,
    display: Display,
    automatic: bool,
    profile_dir: Option<std::path::PathBuf>,
) {
    static CONTROLLER: Mutex<()> = Mutex::new(());
    let first = match events.recv() {
        Ok(Event::Open) => None,
        Ok(Event::Step(step)) => Some(step),
        _ => return,
    };
    let cancel = first
        .as_ref()
        .map(|step| step.cancel.clone())
        .unwrap_or_default();
    let Ok(_lease) = CONTROLLER.try_lock() else {
        display.0.send_modify(|state| {
            state.notice = Some(
                "Browser is busy in another chat or still closing. Try again in a moment.".into(),
            );
        });
        if let Some(step) = first {
            let _ = step.reply.send(Failure::Busy.outcome());
        }
        return;
    };
    if stop.is_cancelled() || cancel.is_cancelled() {
        if let Some(step) = first {
            let _ = step.reply.send(Failure::Cancelled.outcome());
        }
        return;
    }
    let options = LaunchOptions {
        events,
        sender,
        origins,
        stop,
        cancel,
        display,
        automatic,
        profile_dir,
    };
    let mut backend: Box<dyn Backend> = if sidecar_protocol::sidecar_enabled()
        && let Some(binary) = options
            .profile_dir
            .as_deref()
            .and_then(|dir| dir.parent())
            .and_then(sidecar_protocol::locate_sidecar)
    {
        options.display.0.send_modify(|s| s.engine = Some("CEF"));
        match sidecar::SidecarBackend::launch(binary, options) {
            Ok(backend) => Box::new(backend),
            Err(error) => {
                if let Some(step) = first {
                    let _ = step.reply.send(error.outcome());
                }
                return;
            }
        }
    } else {
        options.display.0.send_modify(|s| s.engine = Some("CDP"));
        match Driver::launch(options) {
            Ok(d) => Box::new(d),
            Err(error) => {
                if let Some(step) = first {
                    let _ = step.reply.send(error.outcome());
                }
                return;
            }
        }
    };
    backend.run(first);
}

struct LaunchOptions {
    events: Receiver<Event>,
    sender: SyncSender<Event>,
    origins: Arc<Mutex<BTreeSet<String>>>,
    stop: CancellationToken,
    cancel: CancellationToken,
    display: Display,
    automatic: bool,
    profile_dir: Option<std::path::PathBuf>,
}

struct Driver {
    standalone: bool,
    automatic: bool,
    loan: Option<Loan>,
    display: Display,
    tabs: Tabs,
    deferred: VecDeque<Event>,
    must_observe: bool,
    _process: native::BrowserProcess,
    _profile: profile::ProfileLease,
    events: Receiver<Event>,
    output: SyncSender<Vec<u8>>,
    stop: CancellationToken,
    cancel: CancellationToken,
    origins: Arc<Mutex<BTreeSet<String>>>,
    session: String,
    target: String,
    serial: u64,
    expiry: Instant,
    deadline: Instant,
    document: Option<Document>,
    sent: bool,
    applied: bool,
    blocked_origin: Option<String>,
    notices: Vec<String>,
    cursor_seq: u64,
    click_seq: u64,
    scroll_seq: u64,
    cursor_pos: Option<(f64, f64)>,
}

struct Document {
    id: String,
    url: String,
    context: i64,
}

impl Backend for Driver {
    fn run(&mut self, first: Option<Step>) {
        if let Some(step) = first {
            self.deferred.push_front(Event::Step(step));
        }
        let mut screenshots = 0;
        let mut steps = 0;
        let mut image: Option<ObservationImage> = None;
        while !self.stop.is_cancelled() {
            if let Some(loan) = &self.loan
                && (loan.stop.is_cancelled() || Instant::now() >= self.expiry)
            {
                self.detach(loan.id);
            }
            let event = self.deferred.pop_front().or_else(|| {
                if self.independent() {
                    self.events.recv().ok()
                } else {
                    self.events
                        .recv_timeout(self.expiry.saturating_duration_since(Instant::now()))
                        .ok()
                }
            });
            self.deadline = Instant::now() + STEP_TIMEOUT;
            let step = match event {
                Some(Event::Packet(packet)) => {
                    if self.handle(&packet).is_err() {
                        return;
                    }
                    continue;
                }
                Some(Event::Control(command)) => {
                    self.handle_control(command);
                    if self.display.manual()
                        && let Some(image) = &image
                    {
                        image.lock().unwrap().take();
                    }
                    continue;
                }
                Some(Event::Attach(request)) => {
                    if self.attach(request) {
                        steps = 0;
                        screenshots = 0;
                    }
                    continue;
                }
                Some(Event::Release(id)) => {
                    self.detach(id);
                    continue;
                }
                Some(Event::Step(step)) => step,
                None if self.loan.is_some() => continue,
                _ => return,
            };
            if self.independent() || step.grant != self.loan.as_ref().map(|loan| loan.id) {
                let _ = step.reply.send(ToolOutcome::Denied);
                continue;
            }
            if steps >= MAX_STEPS || Instant::now() >= self.expiry {
                let _ = step.reply.send(Failure::Limit.outcome());
                if self.standalone {
                    continue;
                }
                return;
            }
            steps += 1;
            image = Some(step.image.clone());
            self.deadline = (Instant::now() + STEP_TIMEOUT).min(self.expiry);
            self.cancel = step.cancel;
            self.sent = false;
            self.applied = false;
            step.image.lock().unwrap().take();
            let capture = matches!(
                step.request,
                Request::Observe {
                    screenshot: true,
                    ..
                }
            );
            let result = self.check().and_then(|_| {
                if self.display.manual()
                    || (self.must_observe && !matches!(step.request, Request::Observe { .. }))
                {
                    return Err(Failure::Stale);
                }
                self.must_observe = false;
                self.perform(step.request)
            });
            let closed = matches!(result, Err(Failure::Closed))
                || !self.standalone
                    && (matches!(result, Err(Failure::Cancelled))
                        || self.sent && !self.applied && result.is_err());
            let outcome = match result {
                Ok(mut result) => {
                    if capture {
                        const MAX_SCREENSHOTS: usize = 12;
                        if screenshots >= MAX_SCREENSHOTS {
                            result["screenshot"] = json!("Run screenshot limit reached");
                        } else {
                            screenshots += 1;
                            match self.capture(&result) {
                                Ok(image) => {
                                    *step.image.lock().unwrap() = Some((step.id, image));
                                    result["screenshot"] =
                                        json!("Attached for the next model request only");
                                }
                                Err(_) => {
                                    result["screenshot"] =
                                        json!("Unavailable, use the text observation")
                                }
                            }
                        }
                    }
                    ToolOutcome::Success { result }
                }
                Err(error) if self.applied => ToolOutcome::Applied {
                    result: json!({
                        "verified":false,"reason":error.outcome(),"blocked_origin":self.blocked_origin.take(),
                        "message":"Action sent. Observe again before acting. Do not repeat it blindly."
                    }),
                },
                Err(_) if self.sent => ToolOutcome::OutcomeUnknown,
                Err(error) => error.outcome(),
            };
            let _ = step.reply.send(outcome);
            if closed {
                return;
            }
            self.cancel = CancellationToken::new();
        }
    }
}

impl Driver {
    fn check(&self) -> Result<()> {
        if self.stop.is_cancelled() || self.cancel.is_cancelled() {
            return Err(Failure::Cancelled);
        }
        if Instant::now() >= self.deadline {
            return Err(Failure::Timeout);
        }
        Ok(())
    }

    fn permitted(&self, url: &str) -> bool {
        browser::origin(url).is_some_and(|origin| {
            self.independent() || self.automatic() || self.origins.lock().unwrap().contains(&origin)
        })
    }
}
