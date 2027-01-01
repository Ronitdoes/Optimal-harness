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
const MAX_WAIT_POLLS: usize = 12;
const MAX_LINK_READS: usize = 5;
const LAUNCH_WAIT_LIMIT: Duration = Duration::from_secs(5);
const MAX_LIST: usize = 256;
const MAX_CONTROLS: u32 = 1024;
const GLIDE_MS: u64 = 80;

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

enum NativeResult {
    Complete(Value),
    Reinspect(Option<Value>),
}

struct Observation {
    app: String,
    id: String,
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
        let mut launch_receipt = None;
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
                match self.open_app(app, cancel).await {
                    ToolOutcome::Success { result } => launch_receipt = Some((app, result)),
                    other => return other,
                }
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
        if let Some((app, mut receipt)) = launch_receipt {
            if call.arguments()["arguments"]["observe"] == true {
                let args = json!({"app":app,"include_screenshot":false});
                let deadline = Instant::now() + LAUNCH_WAIT_LIMIT;
                loop {
                    match session
                        .inspect(
                            &source,
                            "get_app_state",
                            &args,
                            call.id(),
                            displayed.as_ref(),
                        )
                        .await
                    {
                        Ok(NativeResult::Complete(page)) => {
                            receipt["pid"] = page["pid"].clone();
                            receipt["window_id"] = page["window_id"].clone();
                            receipt["observation"] = page;
                            receipt["text"] = json!(
                                "Launch requested. Inspect the returned window before input."
                            );
                            break;
                        }
                        Err(ToolOutcome::Failed {
                            code: Some(ToolFailureCode::NotFound),
                            ..
                        }) if Instant::now() < deadline && !cancel.is_cancelled() => {
                            tokio::select! {_=cancel.cancelled()=>break,_=tokio::time::sleep(POLL_INTERVAL)=>{}}
                        }
                        Err(error) => {
                            receipt["inspection"] = json!(error);
                            receipt["verification_required"] = json!(true);
                            break;
                        }
                        Ok(NativeResult::Reinspect(_)) => unreachable!(),
                    }
                }
                if cancel.is_cancelled() {
                    return ToolOutcome::Interrupted {
                        result: Some(receipt),
                    };
                }
                return ToolOutcome::Success { result: receipt };
            }
            if let Ok(response) = session
                .request(&source, "list_windows", json!({}), false)
                .await
                && let Ok(matches) = matching_windows(app, &response["structuredContent"])
                && let [row] = matches.as_slice()
                && let Some(pid) = process_id(row)
                && let Ok(window) = resolve_window(pid, None, &matches)
                && !window.sensitive()
            {
                receipt["pid"] = json!(window.pid);
                receipt["window_id"] = json!(window.id);
                receipt["running_app"] = json!(window.app);
            }
            return ToolOutcome::Success { result: receipt };
        }
        let result = if displayed.as_ref().is_some_and(watch::Sender::is_closed) {
            Err(unavailable())
        } else {
            session.run(&source, call, op, displayed.as_ref()).await
        };
        match result {
            Ok(NativeResult::Complete(result)) => ToolOutcome::Success { result },
            Ok(NativeResult::Reinspect(Some(observation))) => ToolOutcome::NotSent {
                code: ToolFailureCode::RevisionMismatch,
                result: json!({"input_sent":false,"observation":observation,"text":"Nothing was sent. Select the intended target again from this fresh observation. Stop if the site, window or task has changed."}),
            },
            Ok(NativeResult::Reinspect(None)) => {
                session.current = None;
                session.view = None;
                failed(
                    ToolFailureCode::RevisionMismatch,
                    "The observed control changed before input. Nothing was sent. Use get_app_state and select the target again.",
                )
            }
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

    fn bind_observation(&mut self, state: State, app: String, id: &str, full: bool) -> Value {
        let (result, view) = state.render(self.view.as_ref(), full);
        self.view = Some(view);
        self.current = Some(Observation {
            app,
            id: id.to_owned(),
            state,
        });
        result
    }

    fn accepts(&self, obs: &Observation, args: &Value) -> bool {
        self.connection.is_some()
            && obs.state.captured.elapsed() < MAX_AGE
            && args["app"] == obs.app
            && self.view.as_ref().is_some_and(|v| v.includes(args))
            && obs.state.accepts(args)
    }

    fn latest_result(history: &[Message], id: &str) -> bool {
        let mut messages = history.iter().rev();
        while let Some(message) = messages.next() {
            let [Content::ToolResult { call_id, result }] = message.content.as_slice() else {
                return false;
            };
            match result["status"].as_str() {
                Some("skipped") => continue,
                Some("success")
                    if result["result"]["catalog"] == *bundled::IDENTITY
                        && result["result"]["server"] == COMPUTER_USE_SERVER =>
                {
                    let Some(request) = messages.next() else {
                        return false;
                    };
                    if !request.content.iter().any(|c| {
                        matches!(c, Content::ToolCall(call)
                        if call.id == *call_id && call.name == LIST)
                    }) {
                        return false;
                    }
                }
                Some("success" | "not_sent") => return call_id == id,
                _ => return false,
            }
        }
        false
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
            || !Self::latest_result(history, &current.id)
        {
            return Err(ToolError::StaleObservation(STALE));
        }
        current
            .state
            .check_insertion(
                call.arguments()["tool"].as_str().unwrap_or_default(),
                &call.arguments()["arguments"],
            )
            .map_err(ToolError::PreconditionFailed)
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
        if response["isError"] == true
            || body["effect"] == "refused"
            || body["status"] == "refused"
            || body["refusal"].is_object()
            || body["error"].is_object()
        {
            return Err(driver_error(body, action));
        }
        if !body.is_object() || response.get("isError").is_some_and(|v| !v.is_boolean()) {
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
    ) -> Result<NativeResult, ToolOutcome> {
        let args = &call.arguments()["arguments"];
        let name = call.arguments()["tool"].as_str().unwrap_or_default();
        let previous = self.current.take();
        if matches!(op, Operation::Act) {
            let observed = previous
                .filter(|o| self.accepts(o, args))
                .ok_or_else(stale)?;
            return self.act(src, call, observed, cursor).await;
        }
        if name == "list_apps" {
            ready(None, false, src.cancel).await?;
            self.view = None;
            let response = self.request(src, "list_apps", json!({}), false).await?;
            let apps = response["structuredContent"]["apps"]
                .as_array()
                .ok_or_else(unavailable)?;
            let mut listed: Vec<_> = apps
                .iter()
                .filter(|a| a["running"] != false)
                .take(MAX_LIST)
                .map(|a| json!({"pid":a["pid"],"app":a["name"]}))
                .collect();
            let mut truncated = apps.len() > MAX_LIST;
            if cfg!(windows) {
                let windows = self.request(src, "list_windows", json!({}), false).await?;
                for window in windows["structuredContent"]["windows"]
                    .as_array()
                    .ok_or_else(unavailable)?
                {
                    if process_id(window).is_some()
                        && window["app_name"].is_string()
                        && !listed.iter().any(|a| a["pid"] == window["pid"])
                    {
                        if listed.len() == MAX_LIST {
                            truncated = true;
                            break;
                        }
                        listed.push(json!({"pid":window["pid"],"app":window["app_name"]}));
                    }
                }
            }
            return Ok(NativeResult::Complete(
                json!({"apps":listed,"truncated":truncated}),
            ));
        }
        self.inspect(src, name, args, call.id(), cursor).await
    }

    async fn inspect(
        &mut self,
        src: &Source<'_>,
        name: &str,
        args: &Value,
        id: &str,
        cursor: Option<&watch::Sender<Option<CursorTarget>>>,
    ) -> Result<NativeResult, ToolOutcome> {
        ready(None, false, src.cancel).await?;
        if cursor.is_some_and(|c| c.is_closed()) {
            return Err(unavailable());
        }
        let app = args["app"].as_str().ok_or_else(stale)?;
        let requested = args["window_id"].as_u64();
        let mut matches = Vec::new();
        if cfg!(windows) && app.parse::<u32>().is_err() {
            let response = self.request(src, "list_windows", json!({}), false).await?;
            matches = matching_windows(app, &response["structuredContent"])?;
        }
        let title = args["title"].as_str();
        let by_title = |w: &Value| title_matches(w["title"].as_str(), title);
        let pid = if !matches.is_empty() {
            matches.retain(by_title);
            if matches.is_empty() {
                return Err(failed(
                    ToolFailureCode::NotFound,
                    "No window matched this title. Inspect list_windows.",
                ));
            }
            let mut candidates = matches
                .iter()
                .filter(|w| requested.is_none_or(|id| w["window_id"] == id))
                .filter_map(process_id);
            let pid = candidates.next().ok_or_else(stale)?;
            if candidates.any(|other| other != pid) {
                return Err(failed(
                    ToolFailureCode::Conflict,
                    "Multiple processes match. Choose an exact process ID from list_apps.",
                ));
            }
            pid
        } else {
            let pid = if let Ok(id) = app.parse::<u32>() {
                if id == 0 {
                    return Err(stale());
                }
                id
            } else {
                let response = self.request(src, "list_apps", json!({}), false).await?;
                resolve_app(app, &response["structuredContent"])?
            };
            let mut response = self
                .request(src, "list_windows", json!({"pid":pid}), false)
                .await?;
            let Value::Array(windows) = response["structuredContent"]["windows"].take() else {
                return Err(unavailable());
            };
            matches = windows;
            if title.is_some() {
                matches.retain(by_title);
            }
            pid
        };
        let windows = &matches;
        if name == "list_windows" {
            self.view = None;
            let listed:Vec<_>=windows.iter().filter(|w|w["pid"]==pid).take(MAX_LIST).map(|w|json!({"window_id":w["window_id"],"title":w["title"],"minimized":w["minimized"]})).collect();
            return Ok(NativeResult::Complete(
                json!({"pid":pid,"windows":listed,"truncated":windows.len()>MAX_LIST}),
            ));
        }
        let window = resolve_window(pid, requested, windows)?;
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
                json!({"glide_duration_ms":GLIDE_MS,"dwell_after_click_ms":1,"effects":{"ripple":true,"squish":true}}),
                false,
            )
            .await?;
        }
        let mut params = window.target();
        params["tree_format"] = json!("elements");
        let wait = args["wait_for"].as_str().map(|s| [s.trim().to_lowercase()]);
        let delayed_capture = wait.is_some() && args["include_screenshot"] == true;
        params["include_screenshot"] =
            json!(args["include_screenshot"] == true && !delayed_capture);
        params["max_elements"] = json!(MAX_CONTROLS);
        if let Some(query) = args.get("query") {
            params["query"] = query.clone();
        }
        let state = self.read_snapshot(src, &window, &params, false).await?;
        #[cfg(windows)]
        let state = {
            let mut state = state;
            for attempt in 0..2 {
                if state.has_web_content() {
                    break;
                }
                let renderer = window.request_renderer(src.cancel).await;
                if renderer.is_none()
                    && (attempt > 0
                        || !state.body["capture_coverage"]["browser_chrome"].is_object())
                {
                    break;
                }
                if attempt > 0 || !matches!(renderer, Some(desktop_app::RendererState::Ready)) {
                    tokio::select! {
                        _=src.cancel.cancelled()=>return Err(ToolOutcome::Interrupted{result:None}),
                        _=tokio::time::sleep(POLL_INTERVAL)=>{}
                    }
                }
                ready(Some(&window), false, src.cancel).await?;
                state = self.read_snapshot(src, &window, &params, false).await?;
            }
            state
        };
        let mut state = state;
        if let Some(terms) = &wait {
            let deadline = Instant::now() + WAIT_LIMIT;
            for _ in 0..MAX_WAIT_POLLS {
                if state.matches_visible(terms) || Instant::now() >= deadline {
                    break;
                }
                tokio::select! {
                    _ = src.cancel.cancelled() => return Err(ToolOutcome::Interrupted{result:None}),
                    _ = tokio::time::sleep(POLL_INTERVAL) => {}
                }
                ready(Some(&window), false, src.cancel).await?;
                if cursor.is_some_and(|c| c.is_closed()) {
                    return Err(unavailable());
                }
                if Instant::now() >= deadline {
                    break;
                }
                state = self.read_snapshot(src, &window, &params, false).await?;
            }
        }
        if delayed_capture {
            ready(Some(&window), false, src.cancel).await?;
            params["include_screenshot"] = json!(true);
            state = self.read_snapshot(src, &window, &params, false).await?;
        }
        if !title_matches(Some(&state.window.title), title) {
            return Err(stale());
        }
        #[cfg(windows)]
        {
            state.bind_capture(windows);
            state.bind_address(src.cancel).await;
            state.prepare_direct(src.cancel).await;
        }
        let matched = wait.as_ref().map(|terms| state.matches_visible(terms));
        if src.cancel.is_cancelled() {
            return Err(ToolOutcome::Interrupted { result: None });
        }
        if let Some(cursor) = cursor {
            cursor.send(None).map_err(|_| unavailable())?;
        }
        let mut page = self.bind_observation(state, app.to_owned(), id, args["full"] == true);
        if let Some(matched) = matched {
            page["matched"] = json!(matched);
        }
        Ok(NativeResult::Complete(page))
    }

    async fn read_snapshot(
        &mut self,
        src: &Source<'_>,
        window: &Window,
        params: &Value,
        indexed: bool,
    ) -> Result<State, ToolOutcome> {
        let mut params_for_driver = params.clone();
        if let Some(map) = params_for_driver.as_object_mut() {
            map.remove("query");
        }
        if indexed {
            params_for_driver["include_screenshot"] = json!(false);
        }
        let response = self
            .request(src, "get_window_state", params_for_driver, false)
            .await?;
        let window = window.clone();
        let params = params.clone();
        let state = if params["include_screenshot"] == true {
            tokio::task::spawn_blocking(move || State::read(window, params, response))
                .await
                .map_err(|_| unavailable())??
        } else {
            State::read(window, params, response)?
        };
        Ok(state)
    }

    async fn read_driver(
        &mut self,
        src: &Source<'_>,
        window: &Window,
        params: &Value,
        indexed: bool,
    ) -> Result<State, ToolOutcome> {
        let state = self.read_snapshot(src, window, params, indexed).await?;
        #[cfg(windows)]
        let state = {
            let mut state = state;
            state.bind_address(src.cancel).await;
            state
        };
        Ok(state)
    }

    async fn read(
        &mut self,
        src: &Source<'_>,
        window: &Window,
        params: &Value,
    ) -> Result<State, ToolOutcome> {
        let state = self.read_driver(src, window, params, false).await?;
        #[cfg(windows)]
        let state = {
            let mut state = state;
            state.prepare_direct(src.cancel).await;
            state
        };
        Ok(state)
    }

    async fn act(
        &mut self,
        src: &Source<'_>,
        call: &ValidatedCall,
        observed: Observation,
        cursor: Option<&watch::Sender<Option<CursorTarget>>>,
    ) -> Result<NativeResult, ToolOutcome> {
        let name = call.arguments()["tool"].as_str().ok_or_else(stale)?;
        let args = &call.arguments()["arguments"];
        let previous = observed.state;
        let window = &previous.window;
        ready(Some(window), true, src.cancel).await?;
        #[cfg(windows)]
        let direct = previous.check_direct(name, args, src.cancel).await?;
        #[cfg(not(windows))]
        let direct = false;
        let mut fresh = None;
        let before = if direct {
            &previous
        } else {
            fresh = Some(if previous.scoped {
                self.read(src, window, &previous.read_args).await?
            } else {
                self.read_driver(
                    src,
                    window,
                    &previous.read_args,
                    previous.indexed_bounds.is_some() && args.get("element_index").is_some(),
                )
                .await?
            });
            #[cfg(windows)]
            if previous.prepared_submit(name, args)
                && let Some(old) = previous.element(args)
                && let Some(view) = fresh.as_ref()
                && previous.pending_address_proof(view, args, &old["value"])
            {
                ready(Some(window), true, src.cancel).await?;
                fresh = Some(
                    self.read_driver(
                        src,
                        window,
                        &previous.read_args,
                        previous.indexed_bounds.is_some(),
                    )
                    .await?,
                );
            }
            fresh.as_ref().expect("fresh preflight")
        };
        before
            .check_insertion(name, args)
            .map_err(|reason| failed(ToolFailureCode::InvalidArgument, reason))?;
        let input = match before.action(name, args, &previous) {
            Ok(input) => input,
            Err(ToolOutcome::Failed {
                code: Some(ToolFailureCode::RevisionMismatch),
                ..
            }) if !src.cancel.is_cancelled()
                && self.connection.is_some()
                && cursor.is_none_or(|c| !c.is_closed()) =>
            {
                let page = if !direct
                    && before.window == previous.window
                    && before.image.is_none()
                    && before.read_args["include_screenshot"] == false
                    && !src.cancel.is_cancelled()
                {
                    fresh.map(|s| {
                        #[cfg(windows)]
                        let s = s.reselect_address(&previous, name, args);
                        let mut s = s;
                        s.link_page = previous.link_page && s.has_web_content();
                        self.bind_observation(s, observed.app, call.id(), true)
                    })
                } else {
                    None
                };
                return Ok(NativeResult::Reinspect(page));
            }
            Err(error) => return Err(error),
        };
        #[cfg(windows)]
        match desktop_app::availability(Some((window.pid, window.id)), true) {
            Availability::Ready => {}
            Availability::Busy => return Err(busy()),
            Availability::Changed => return Err(stale()),
            Availability::Locked => return Err(protected()),
        }
        if previous.captured.elapsed() >= MAX_AGE {
            return Err(stale());
        }
        if let Some(cursor) = cursor {
            cursor.send(None).map_err(|_| unavailable())?;
        }
        let operation = if name == "type_text" && args["position"] == "end" {
            "set_value"
        } else {
            name
        };
        #[cfg(windows)]
        let submitted = if previous.prepared_submit(name, args) {
            previous.submit_address(src.cancel, cursor).await?;
            true
        } else {
            false
        };
        #[cfg(not(windows))]
        let submitted = false;
        #[cfg(windows)]
        let invoked = before
            .invoke_offscreen_link(name, args, previous.captured, src.cancel, cursor)
            .await?;
        #[cfg(not(windows))]
        let invoked = false;
        let outcome = if submitted || invoked {
            json!({"structuredContent":{}})
        } else {
            self.request(src, operation, input, true).await?
        };
        let driver = &outcome["structuredContent"];
        let mut params = previous.read_args.clone();
        params["include_screenshot"] = json!(false);
        let mut effect = state::effect(name, args, driver, before, None);
        let mut observed_after = None;
        let link = before.page_link(name, args);
        let attempts = if link { MAX_LINK_READS } else { 2 };
        let mut destination: Option<State> = None;
        let deadline = Instant::now() + WAIT_LIMIT;
        for attempt in 0..attempts {
            if attempt > 0 {
                tokio::select! {
                    _=src.cancel.cancelled()=>break,
                    _=tokio::time::sleep((POLL_INTERVAL * (1 << (attempt-1))).min(deadline.saturating_duration_since(Instant::now())))=>{}
                }
                if Instant::now() >= deadline || cursor.is_some_and(|c| c.is_closed()) {
                    break;
                }
            }
            if ready(Some(window), false, src.cancel).await.is_err() {
                break;
            }
            #[cfg(windows)]
            let scoped = if direct {
                before.direct_after(args, src.cancel).await
            } else {
                None
            };
            #[cfg(not(windows))]
            let scoped: Option<State> = None;
            let result = match scoped {
                Some(state) => Ok(state),
                None => self.read(src, window, &params).await,
            };
            let after = match result {
                Ok(after) => after,
                Err(
                    e @ ToolOutcome::Failed {
                        code: Some(ToolFailureCode::CleanupUnconfirmed),
                        ..
                    },
                ) => return Err(e),
                Err(_) => break,
            };
            effect = state::effect(name, args, driver, before, Some(&after));
            #[cfg(windows)]
            let after = {
                let mut after = after;
                if submitted && after.reached_url(before) {
                    effect = "confirmed";
                }
                if name == "set_value" && effect == "confirmed" {
                    if attempt == 0 && before.pending_address_proof(&after, args, &args["value"]) {
                        observed_after = Some(after);
                        continue;
                    }
                    after.prepared_address = after.prepared_url(before, args);
                }
                after
            };
            let pending = before.pending_web_update(name, args, &after);
            let mut after = after;
            after.link_page = link && !pending;
            if attempt + 1 < attempts {
                if after.link_page
                    && destination
                        .as_ref()
                        .is_none_or(|last| !last.same_view(&after, false))
                {
                    destination = Some(after);
                    continue;
                }
                if pending
                    || !link && (submitted && effect != "confirmed" || effect == "suspected_noop")
                {
                    destination = None;
                    continue;
                }
            }
            observed_after = Some(after);
            break;
        }
        if self.connection.is_none() {
            self.view = None;
            self.label = None;
        }
        let verified = effect == "confirmed";
        let mut receipt = action_receipt(
            json!({"window_id":window.id,"pid":window.pid,"effect":effect,"verified":verified,
            "text":if verified{"Effect verified in the target window."}else{"Effect not confirmed. Inspect the result before continuing. Do not repeat the action."}}),
        );
        if let Some(after) = observed_after
            && !src.cancel.is_cancelled()
            && self.connection.is_some()
        {
            if after.link_page && !verified {
                receipt["text"] = json!(
                    "The page content changed. Check the destination and page_text for your result or next link. The click itself is unverified. Do not repeat it."
                );
            }
            let page = self.bind_observation(after, observed.app, call.id(), false);
            receipt["changed"] = json!(
                (verified && name == "scroll")
                    || page["view"] == "full"
                    || page["controls"].as_object().is_some_and(|c| !c.is_empty())
                    || page["removed"].as_array().is_some_and(|r| !r.is_empty())
            );
            receipt["observation"] = page;
            receipt
                .as_object_mut()
                .expect("receipt")
                .remove("next_required");
        } else {
            self.view = None;
        }
        Ok(NativeResult::Complete(receipt))
    }
}

fn driver_error(body: &Value, action: bool) -> ToolOutcome {
    let code = [
        &body["code"],
        &body["refusal"]["code"],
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
        Some("background_occluded" | "target_occluded") => failed(
            ToolFailureCode::ScopeUnavailable,
            "The target is covered (background_occluded). Use an accessible control if available or have the window uncovered. Optimal will not switch focus.",
        ),
        Some("background_unavailable") => failed(
            ToolFailureCode::ScopeUnavailable,
            "This control does not support background input. Leave it to the user. Optimal will not switch focus.",
        ),
        _ if body["effect"] == "refused"
            || body["status"] == "refused"
            || body["refusal"].is_object() =>
        {
            failed(
                ToolFailureCode::PermissionDenied,
                "The desktop driver refused this action. Stop and let the user handle it.",
            )
        }
        _ if action => ToolOutcome::OutcomeUnknown,
        _ => unavailable(),
    }
}

fn title_matches(actual: Option<&str>, requested: Option<&str>) -> bool {
    requested.is_none_or(|title| {
        let title = title.trim().to_lowercase();
        !title.is_empty() && actual.is_some_and(|s| s.to_lowercase().contains(&title))
    })
}

fn normalized_name(name: &str) -> String {
    let lower = name.trim().to_lowercase();
    match lower.trim_end_matches(".exe") {
        "windows notepad" => "notepad".into(),
        other => desktop_app::app_key(other),
    }
}

fn process_id(row: &Value) -> Option<u32> {
    u32::try_from(row["pid"].as_u64()?)
        .ok()
        .filter(|id| *id != 0)
}

fn matching_windows(app: &str, body: &Value) -> Result<Vec<Value>, ToolOutcome> {
    let wanted = normalized_name(app);
    let windows = body["windows"].as_array().ok_or_else(unavailable)?;
    Ok(windows
        .iter()
        .filter(|row| {
            let Some(name) = row["app_name"].as_str() else {
                return false;
            };
            let actual = normalized_name(name);
            process_id(row).is_some()
                && row["window_id"].as_u64().is_some_and(|id| id != 0)
                && (actual == wanted
                    || actual == "applicationframehost"
                        && row["title"]
                            .as_str()
                            .is_some_and(|s| s.trim().eq_ignore_ascii_case(app)))
        })
        .cloned()
        .collect())
}

fn resolve_app(app: &str, body: &Value) -> Result<u32, ToolOutcome> {
    let wanted = normalized_name(app);
    let mut ids = body["apps"]
        .as_array()
        .ok_or_else(unavailable)?
        .iter()
        .filter(|a| {
            a["running"] != false
                && (a["name"]
                    .as_str()
                    .is_some_and(|n| normalized_name(n) == wanted)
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
