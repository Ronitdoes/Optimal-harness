use super::*;
use desktop_app::Availability;
use state::{State, View, Window};

mod catalog;
pub(in crate::service::extensions) use catalog::catalog;
mod state;
#[cfg(test)]
mod tests;

const WAIT_LIMIT: Duration = Duration::from_secs(3);
const POLL_INTERVAL: Duration = Duration::from_millis(120);
const MAX_LIST: usize = 256;
const MAX_CONTROLS: u32 = 1024;
const GLIDE_MS: u64 = 220;
const FEEDBACK_MS: u64 = 100;

fn stale() -> ToolOutcome {
    failed(ToolFailureCode::RevisionMismatch, STALE)
}
fn protected() -> ToolOutcome {
    failed(
        ToolFailureCode::PermissionDenied,
        "Computer Use paused for a locked screen, private field or system prompt. Leave this step to the user.",
    )
}
fn unavailable() -> ToolOutcome {
    failed(
        ToolFailureCode::ScopeUnavailable,
        "Cannot read this window. Check desktop accessibility permissions and window availability.",
    )
}
fn busy() -> ToolOutcome {
    failed(
        ToolFailureCode::Busy,
        "Computer Use paused while the user is active. No input was sent. Wait for the user before continuing.",
    )
}

async fn ready(
    target: Option<&Window>,
    check_input: bool,
    cancel: &CancellationToken,
) -> Result<(), ToolOutcome> {
    let target = target.map(|w| (w.pid, w.id));
    let start = Instant::now();
    loop {
        if cancel.is_cancelled() {
            return Err(ToolOutcome::Interrupted { result: None });
        }
        let status =
            tokio::task::spawn_blocking(move || desktop_app::availability(target, check_input))
                .await
                .map_err(|_| unavailable())?;
        match status {
            Availability::Ready => return Ok(()),
            Availability::Changed => return Err(stale()),
            Availability::Locked => return Err(protected()),
            Availability::Busy if start.elapsed() >= WAIT_LIMIT => return Err(busy()),
            Availability::Busy => tokio::select! {
                _=cancel.cancelled()=>return Err(ToolOutcome::Interrupted{result:None}),
                _=tokio::time::sleep(POLL_INTERVAL)=>{}
            },
        }
    }
}

struct Source<'a> {
    server: &'a Server,
    tracker: Option<&'a RunEditTracker>,
    cancel: &'a CancellationToken,
}

struct Observation {
    app: String,
    id: String,
    captured: Instant,
    state: State,
}

pub(super) struct Session {
    connection: Option<Box<Connection>>,
    sequence: u64,
    current: Option<Observation>,
    view: Option<View>,
    label: Option<String>,
    _permit: Option<SemaphorePermit<'static>>,
}

impl Controller {
    pub(super) async fn execute_native(
        &self,
        server: &Server,
        tracker: Option<&RunEditTracker>,
        call: &ValidatedCall,
        op: Operation<'_>,
        cancel: &CancellationToken,
    ) -> ToolOutcome {
        let mut guard = self.native.lock().await;
        if matches!(op, Operation::Open(_))
            && let Some(session) = guard.take()
            && !session.close().await
        {
            return transport::cleanup_error();
        }
        if guard.is_none() {
            if matches!(op, Operation::Act) {
                return stale();
            }
            let permit = match self.acquire(cancel, true).await {
                Ok(p) => p,
                Err(e) => return e,
            };
            if let Operation::Open(app) = op {
                if let Err(e) = ready(None, true, cancel).await {
                    self.lease.lock().await.take();
                    return e;
                }
                return self.open_app(app, cancel).await;
            }
            *guard = Some(Session {
                connection: None,
                sequence: 1,
                current: None,
                view: None,
                label: None,
                _permit: permit,
            });
        }
        let session = guard.as_mut().expect("desktop session");
        let source = Source {
            server,
            tracker,
            cancel,
        };
        let displayed = self
            .lease
            .lock()
            .await
            .as_ref()
            .map(|lease| lease.cursor.clone());
        let result = if displayed.as_ref().is_some_and(watch::Sender::is_closed) {
            Err(unavailable())
        } else {
            session.run(&source, call, op, displayed.as_ref()).await
        };
        match result {
            Ok(result) => ToolOutcome::Success { result },
            Err(error) => {
                let session = guard.take().expect("desktop session");
                let _lease = self.lease.lock().await.take();
                if !session.close().await {
                    transport::cleanup_error()
                } else {
                    error
                }
            }
        }
    }
}

impl Session {
    pub(super) async fn close(self) -> bool {
        match self.connection {
            Some(c) => c.close().await,
            None => true,
        }
    }

    pub(super) fn image(&self, id: &str) -> Option<String> {
        self.current
            .as_ref()
            .filter(|c| c.id == id)?
            .state
            .image
            .clone()
    }

    fn accepts(&self, obs: &Observation, args: &Value) -> bool {
        self.connection.is_some()
            && obs.captured.elapsed() < MAX_AGE
            && args["app"] == obs.app
            && self.view.as_ref().is_some_and(|v| v.includes(args))
            && obs.state.accepts(args)
    }

    pub(super) fn validate(
        &self,
        call: &ValidatedCall,
        history: &[Message],
    ) -> Result<(), ToolError> {
        let current = self
            .current
            .as_ref()
            .ok_or(ToolError::StaleObservation(STALE))?;
        if !self.accepts(current, &call.arguments()["arguments"])
            || !matches!(history.last().and_then(|m|m.content.last()),Some(Content::ToolResult{call_id,result}) if call_id==&current.id && result["status"]=="success")
        {
            return Err(ToolError::StaleObservation(STALE));
        }
        Ok(())
    }

    async fn request(
        &mut self,
        src: &Source<'_>,
        name: &str,
        mut args: Value,
        action: bool,
    ) -> Result<Value, ToolOutcome> {
        self.sequence += 1;
        if let Some(label) = &self.label {
            args["session"] = json!(label);
        }
        let response = transport::request(
            src.server,
            src.tracker,
            "tools/call",
            json!({"name":name,"arguments":args}),
            src.cancel,
            Exchange::Native(&mut self.connection, self.sequence, action),
        )
        .await?;
        let body = &response["structuredContent"];
        if response["isError"] == true || body["effect"] == "refused" || body["error"].is_object() {
            return Err(driver_error(body, action));
        }
        if !body.is_object() {
            return Err(if action {
                ToolOutcome::OutcomeUnknown
            } else {
                unavailable()
            });
        }
        Ok(response)
    }

    async fn run(
        &mut self,
        src: &Source<'_>,
        call: &ValidatedCall,
        op: Operation<'_>,
        cursor: Option<&watch::Sender<Option<CursorTarget>>>,
    ) -> Result<Value, ToolOutcome> {
        let args = &call.arguments()["arguments"];
        let name = call.arguments()["tool"].as_str().unwrap_or_default();
        let previous = self.current.take();
        if matches!(op, Operation::Act) {
            let observed = previous
                .filter(|o| self.accepts(o, args))
                .ok_or_else(stale)?;
            return self.act(src, name, args, observed, cursor).await;
        }
        ready(None, false, src.cancel).await?;
        if name == "list_apps" {
            self.view = None;
            let response = self.request(src, "list_apps", json!({}), false).await?;
            let apps = response["structuredContent"]["apps"]
                .as_array()
                .ok_or_else(unavailable)?;
            let listed: Vec<_> = apps
                .iter()
                .filter(|a| a["running"] != false)
                .take(MAX_LIST)
                .map(|a| json!({"pid":a["pid"],"app":a["name"]}))
                .collect();
            return Ok(json!({"apps":listed,"truncated":apps.len()>MAX_LIST}));
        }
        let app = args["app"].as_str().ok_or_else(stale)?;
        let pid = if let Ok(id) = app.parse::<u32>() {
            if id == 0 {
                return Err(stale());
            }
            id
        } else {
            let response = self.request(src, "list_apps", json!({}), false).await?;
            resolve_app(app, &response["structuredContent"])?
        };
        let response = self
            .request(src, "list_windows", json!({"pid":pid}), false)
            .await?;
        let windows = response["structuredContent"]["windows"]
            .as_array()
            .ok_or_else(unavailable)?;
        if name == "list_windows" {
            self.view = None;
            let listed:Vec<_>=windows.iter().filter(|w|w["pid"]==pid).take(MAX_LIST).map(|w|json!({"window_id":w["window_id"],"title":w["title"],"minimized":w["minimized"]})).collect();
            return Ok(json!({"pid":pid,"windows":listed,"truncated":windows.len()>MAX_LIST}));
        }
        let window = resolve_window(pid, args["window_id"].as_u64(), windows)?;
        if window.sensitive() {
            return Err(protected());
        }
        ready(Some(&window), false, src.cancel).await?;
        let label = window.label();
        if self.label.as_ref() != Some(&label) {
            self.label = Some(label);
            self.request(
                src,
                "set_agent_cursor_motion",
                json!({"glide_duration_ms":GLIDE_MS,"effects":{"ripple":true,"squish":true}}),
                false,
            )
            .await?;
        }
        let mut params = window.target();
        params["tree_format"] = json!("elements");
        params["include_screenshot"] = args["include_screenshot"].clone();
        params["max_elements"] = json!(MAX_CONTROLS);
        if let Some(query) = args.get("query") {
            params["query"] = query.clone();
        }
        let state = self.read(src, &window, &params).await?;
        if let Some(cursor) = cursor {
            cursor.send(None).map_err(|_| unavailable())?;
        }
        let (result, view) = state.render(self.view.as_ref(), args["full"] == true);
        self.view = Some(view);
        self.current = Some(Observation {
            app: app.to_owned(),
            id: call.id().to_owned(),
            captured: Instant::now(),
            state,
        });
        Ok(result)
    }

    async fn read(
        &mut self,
        src: &Source<'_>,
        window: &Window,
        params: &Value,
    ) -> Result<State, ToolOutcome> {
        if params["include_screenshot"] == true && params.get("query").is_some() {
            let mut safety = params.clone();
            safety
                .as_object_mut()
                .expect("window state")
                .remove("query");
            safety["include_screenshot"] = json!(false);
            let response = self.request(src, "get_window_state", safety, false).await?;
            State::read(window.clone(), params.clone(), response)?;
        }
        let response = self
            .request(src, "get_window_state", params.clone(), false)
            .await?;
        State::read(window.clone(), params.clone(), response)
    }

    async fn act(
        &mut self,
        src: &Source<'_>,
        name: &str,
        args: &Value,
        observed: Observation,
        cursor: Option<&watch::Sender<Option<CursorTarget>>>,
    ) -> Result<Value, ToolOutcome> {
        let previous = observed.state;
        let window = &previous.window;
        ready(Some(window), true, src.cancel).await?;
        let before = self.read(src, window, &previous.read_args).await?;
        let input = before.action(name, args, &previous)?;
        #[cfg(windows)]
        match desktop_app::availability(Some((window.pid, window.id)), true) {
            Availability::Ready => {}
            Availability::Busy => return Err(busy()),
            Availability::Changed => return Err(stale()),
            Availability::Locked => return Err(protected()),
        }
        if observed.captured.elapsed() >= MAX_AGE {
            return Err(stale());
        }
        if let Some(cursor) = cursor {
            cursor.send(None).map_err(|_| unavailable())?;
        }
        let outcome = self.request(src, name, input, true).await?;
        let driver = &outcome["structuredContent"];
        if cursor.is_some() {
            tokio::select! {
                _ = src.cancel.cancelled()=>{},
                _ = tokio::time::sleep(Duration::from_millis(GLIDE_MS+FEEDBACK_MS))=>{}
            }
        }
        let mut params = window.target();
        params["tree_format"] = json!("elements");
        params["include_screenshot"] = json!(false);
        params["max_elements"] = json!(MAX_CONTROLS);
        let mut effect = state::effect(name, args, driver, &before, None);
        for attempt in 0..2 {
            if attempt > 0 {
                tokio::select! {
                    _=src.cancel.cancelled()=>break,
                    _=tokio::time::sleep(POLL_INTERVAL)=>{}
                }
            }
            if ready(Some(window), false, src.cancel).await.is_err() {
                break;
            }
            let after = match self.read(src, window, &params).await {
                Ok(after) => after,
                Err(
                    e @ ToolOutcome::Failed {
                        code: Some(ToolFailureCode::CleanupUnconfirmed),
                        ..
                    },
                ) => return Err(e),
                Err(_) => break,
            };
            effect = state::effect(name, args, driver, &before, Some(&after));
            if effect != "suspected_noop" && effect != "unverified" {
                break;
            }
        }
        if self.connection.is_none() {
            self.view = None;
            self.label = None;
        }
        let verified = effect == "confirmed";
        Ok(action_receipt(
            json!({"window_id":window.id,"pid":window.pid,"effect":effect,"verified":verified,
            "text":if verified{"Effect verified in the target window."}else{"Effect not confirmed. Inspect the target before proceeding. Do not repeat the action."}}),
        ))
    }
}

fn driver_error(body: &Value, action: bool) -> ToolOutcome {
    let code = [
        &body["code"],
        &body["error"]["code"],
        &body["error_code"],
        &body["reason"],
    ]
    .into_iter()
    .find_map(Value::as_str);
    match code {
        Some("user_active" | "user_busy") => busy(),
        Some("screen_locked" | "security_prompt" | "permission_denied" | "secure_input") => {
            protected()
        }
        Some("stale_revision" | "stale_element" | "stale_capture" | "window_not_found") => stale(),
        Some("background_unavailable" | "target_occluded") => failed(
            ToolFailureCode::ScopeUnavailable,
            "This control does not support background input. Leave it to the user. Optimal will not switch focus.",
        ),
        _ if body["effect"] == "refused" => failed(
            ToolFailureCode::PermissionDenied,
            "The desktop driver refused this action. Stop and let the user handle it.",
        ),
        _ if action => ToolOutcome::OutcomeUnknown,
        _ => unavailable(),
    }
}

fn resolve_app(app: &str, body: &Value) -> Result<u32, ToolOutcome> {
    let normalize = |s: &str| s.to_lowercase().trim_end_matches(".exe").to_owned();
    let wanted = normalize(app);
    let mut ids = body["apps"]
        .as_array()
        .ok_or_else(unavailable)?
        .iter()
        .filter(|a| {
            a["running"] != false
                && (a["name"].as_str().is_some_and(|n| normalize(n) == wanted)
                    || a["bundle_id"] == app)
        })
        .filter_map(|a| {
            u32::try_from(a["pid"].as_u64()?)
                .ok()
                .filter(|pid| *pid != 0)
        });
    let id = ids.next().ok_or_else(|| {
        failed(
            ToolFailureCode::NotFound,
            "No running app matched. Check list_apps for the exact name or process ID.",
        )
    })?;
    if ids.any(|other| other != id) {
        return Err(failed(
            ToolFailureCode::Conflict,
            "Multiple processes match. Use list_apps and choose the intended process ID.",
        ));
    }
    Ok(id)
}

fn resolve_window(pid: u32, id: Option<u64>, windows: &[Value]) -> Result<Window, ToolOutcome> {
    let mut candidates = windows
        .iter()
        .filter(|w| w["pid"] == pid && id.is_none_or(|n| w["window_id"] == n));
    let row = candidates.next().ok_or_else(|| {
        failed(
            ToolFailureCode::NotFound,
            "No matching window is available. Check list_windows.",
        )
    })?;
    if candidates.next().is_some() {
        return Err(failed(
            ToolFailureCode::Conflict,
            "More than one window matches. Use list_windows and specify window_id.",
        ));
    }
    Ok(Window {
        pid,
        id: row["window_id"]
            .as_u64()
            .filter(|v| *v > 0)
            .ok_or_else(stale)?,
        app: row["app_name"].as_str().unwrap_or("Optimal").to_owned(),
        title: row["title"].as_str().unwrap_or_default().to_owned(),
    })
}
