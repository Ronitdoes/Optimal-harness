use super::*;
use desktop_app::{Control, DirectControls};

const MAX_PROBE: Duration = Duration::from_millis(750);
const MIN_CONTROLS: usize = 16;

async fn probe<T: Send + 'static>(
    window: &Window,
    cancel: &CancellationToken,
    read: fn(u32, u64) -> Option<T>,
) -> Option<T> {
    static WORKER: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    if cancel.is_cancelled() {
        return None;
    }
    let permit = WORKER.try_acquire().ok()?;
    let (pid, id) = (window.pid, window.id);
    let worker = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        read(pid, id)
    });
    tokio::select! {
        _ = cancel.cancelled() => None,
        result = tokio::time::timeout(MAX_PROBE,worker) => result.ok()?.ok()?,
    }
}

impl Window {
    pub(in super::super) async fn request_renderer(
        &self,
        cancel: &CancellationToken,
    ) -> Option<desktop_app::RendererState> {
        probe(self, cancel, desktop_app::request_renderer_accessibility).await
    }
}

fn direct_rows(body: &Value) -> impl Iterator<Item = &Value> {
    rows(body).filter(|row| row["depth"] == 1 && row["role"] != "TitleBar")
}

fn actionable(view: &DirectControls) -> impl Iterator<Item = &Control> {
    view.children
        .iter()
        .filter(|c| !matches!(c.role, "TitleBar" | "Text"))
}

fn eligible(name: &str, args: &Value, target: &Value) -> bool {
    if target["depth"] != 1 {
        return false;
    }
    match (name, target["role"].as_str()) {
        ("set_value" | "type_text", Some("Edit")) => target["actions"]
            .as_array()
            .is_some_and(|a| a.iter().any(|v| v == "set_value")),
        ("click", Some("CheckBox")) => {
            args.get("count").is_none_or(|v| v == 1)
                && args.get("button").is_none_or(|v| v == "left")
                && target["actions"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|v| v == "toggle"))
        }
        _ => false,
    }
}

fn matches_control(row: &Value, control: &Control) -> bool {
    let [x, y, w, h] = control.frame;
    row["role"] == control.role
        && row["parent_index"].is_null()
        && row["enabled"] == control.enabled
        && row["label"] == control.label
        && row["automation_id"].as_str().unwrap_or_default() == control.automation_id
        && row["frame"] == json!({"x":x,"y":y,"w":w,"h":h})
        && row["selected"].as_bool() == control.selected
        && editable_value(row) == control.value.as_deref()
        && (control.role != "Edit" || row["is_password"] == false)
}

impl State {
    fn unobstructed_browser(&self) -> bool {
        matches!(
            self.window.app.to_ascii_lowercase().as_str(),
            "brave.exe" | "chrome.exe" | "msedge.exe"
        ) && self.body["elements_complete"] == true
            && self.body["truncated"] != true
            && self.body["degraded"] != true
            && self.private.is_empty()
            && self.body["owned_windows"]
                .as_array()
                .is_none_or(Vec::is_empty)
            && !rows(&self.body)
                .chain(labels(&self.body))
                .any(|r| r["role"] == "Dialog")
    }

    fn offscreen_link(&self, name: &str, args: &Value) -> Option<(&str, &str, [i32; 4])> {
        if !self.page_link(name, args)
            || args.get("button").is_some_and(|v| v != "left")
            || args.get("count").is_some_and(|v| v != 1)
            || args.get("modifiers").is_some()
            || !self.unobstructed_browser()
        {
            return None;
        }
        let row = self.element(args)?;
        if row["role"] != "Hyperlink" || row["enabled"] != true {
            return None;
        }
        let rect = |v: &Value, key: &str| i32::try_from(v[key].as_i64()?).ok();
        let bounds = &self.body["window_bounds"];
        let f = &row["frame"];
        let frame = [rect(f, "x")?, rect(f, "y")?, rect(f, "w")?, rect(f, "h")?];
        let [x, y, w, h] = frame.map(i64::from);
        let left = i64::from(rect(bounds, "x")?);
        let top = i64::from(rect(bounds, "y")?);
        let width = i64::from(rect(bounds, "width")?);
        let height = i64::from(rect(bounds, "height")?);
        if w <= 0
            || h <= 0
            || width <= 0
            || height <= 0
            || ((left..left + width).contains(&(x + w / 2))
                && (top..top + height).contains(&(y + h / 2)))
        {
            return None;
        }
        let label = row["label"].as_str()?;
        let url = row["value"].as_str()?;
        let parsed = reqwest::Url::parse(url).ok()?;
        (!label.trim().is_empty()
            && matches!(parsed.scheme(), "http" | "https")
            && parsed.has_host()
            && parsed.username().is_empty()
            && parsed.password().is_none()
            && !url.contains(char::is_whitespace))
        .then_some((label, url, frame))
    }

    pub(in super::super) async fn invoke_offscreen_link(
        &self,
        name: &str,
        args: &Value,
        captured: Instant,
        cancel: &CancellationToken,
        cursor: Option<&watch::Sender<Option<CursorTarget>>>,
    ) -> Result<bool, ToolOutcome> {
        use desktop_app::LinkError;
        let Some((label, url, frame)) = self.offscreen_link(name, args) else {
            return Ok(false);
        };
        let (pid, id) = (self.window.pid, self.window.id);
        let (label, url) = (label.to_owned(), url.to_owned());
        let token = cancel.clone();
        let guard = cursor.cloned();
        let result = tokio::task::spawn_blocking(move || {
            desktop_app::invoke_link(pid, id, &label, &url, frame, || {
                !token.is_cancelled()
                    && guard.as_ref().is_none_or(|c| !c.is_closed())
                    && captured.elapsed() < MAX_AGE
            })
        })
        .await
        .map_err(|_| ToolOutcome::OutcomeUnknown)?;
        match result {
            Ok(()) => Ok(true),
            Err(LinkError::Unknown) => Err(ToolOutcome::OutcomeUnknown),
            Err(LinkError::Cancelled) if cancel.is_cancelled() => {
                Err(ToolOutcome::Interrupted { result: None })
            }
            Err(LinkError::Unavailable(Availability::Busy)) => Err(busy()),
            Err(LinkError::Unavailable(Availability::Locked)) => Err(protected()),
            Err(_) => Err(stale()),
        }
    }

    fn address_row(&self) -> Option<&Value> {
        if !self.unobstructed_browser() {
            return None;
        }
        let mut candidates = rows(&self.body)
            .filter(|r| r["automation_id"] == "view_1012" && r["in_web_content"] != true);
        let row = candidates.next()?;
        (candidates.next().is_none()
            && row["role"] == "Edit"
            && row["enabled"] == true
            && row["is_password"] == false
            && row["frame"].is_object()
            && editable_value(row).is_some())
        .then_some(row)
    }

    pub(in super::super) async fn bind_address(&mut self, cancel: &CancellationToken) {
        let Some(row) = self.address_row() else {
            return;
        };
        if !matches_query(row, &self.query_terms()) {
            return;
        }
        for attempt in 0..2 {
            if let Some(bar) = probe(&self.window, cancel, desktop_app::address_bar).await {
                if bar.automation_id != "view_1012"
                    || bar.role != "Edit"
                    || !bar.enabled
                    || row["label"] != bar.label
                    || editable_value(row) != bar.value.as_deref()
                {
                    return;
                }
                if row["frame"]["w"] == bar.frame[2] && row["frame"]["h"] == bar.frame[3] {
                    self.address = Some(bar);
                    return;
                }
            }
            if attempt == 0 {
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = tokio::time::sleep(POLL_INTERVAL) => {}
                }
            }
        }
    }

    pub(in super::super) fn same_address(&self, other: &Self, name: &str, args: &Value) -> bool {
        if !matches!(name, "press_key" | "set_value")
            || name == "press_key"
                && (args["key"] != "Enter"
                    || args["modifiers"].as_array().is_some_and(|m| !m.is_empty()))
        {
            return false;
        }
        let Some((old, new)) = self.address_row().zip(other.address_row()) else {
            return false;
        };
        self.address.is_some()
            && self.address == other.address
            && index(args).is_some_and(|i| old["element_index"] == i)
            && same_control(old, new)
            && old["frame"] == new["frame"]
            && old["value"] == new["value"]
            && old["focused"] == new["focused"]
    }

    pub(in super::super) fn prepared_submit(&self, name: &str, args: &Value) -> bool {
        self.prepared_address
            && name == "press_key"
            && args["key"] == "Enter"
            && args["modifiers"].as_array().is_none_or(Vec::is_empty)
            && self
                .address_row()
                .is_some_and(|row| index(args).is_some_and(|id| row["element_index"] == id))
    }

    pub(in super::super) fn pending_address_proof(
        &self,
        next: &Self,
        args: &Value,
        value: &Value,
    ) -> bool {
        self.address.is_some()
            && next.address.is_none()
            && self.same_window(next, false)
            && self
                .address_row()
                .zip(next.address_row())
                .is_some_and(|(old, new)| {
                    index(args).is_some_and(|id| old["element_index"] == id)
                        && same_control(old, new)
                        && value.is_string()
                        && new["value"] == *value
                })
    }

    pub(in super::super) fn reselect_address(
        mut self,
        previous: &Self,
        name: &str,
        args: &Value,
    ) -> Self {
        if previous.prepared_submit(name, args)
            && previous.same_window(&self, false)
            && let Some(value) = previous
                .address
                .as_ref()
                .and_then(|bar| bar.value.as_deref())
            && self.prepared_url(
                previous,
                &json!({"element_index":args["element_index"],"value":value}),
            )
        {
            self.prepared_address = true;
            self.captured = previous.captured;
        }
        self
    }

    pub(in super::super) async fn submit_address(
        &self,
        cancel: &CancellationToken,
        cursor: Option<&watch::Sender<Option<CursorTarget>>>,
    ) -> Result<(), ToolOutcome> {
        use desktop_app::AddressError;
        let bar = self.address.as_ref().ok_or_else(stale)?;
        let (pid, id) = (self.window.pid, self.window.id);
        let mut focus_bounds = None;
        let deadline = Instant::now() + WAIT_LIMIT;
        loop {
            let need_focus = !bar.focused && focus_bounds.is_none();
            ready((!need_focus).then_some(&self.window), true, cancel).await?;
            if self.captured.elapsed() >= MAX_AGE || cursor.is_some_and(|c| c.is_closed()) {
                return Err(stale());
            }
            let expected = bar.clone();
            let token = cancel.clone();
            let result = tokio::task::spawn_blocking(move || {
                if need_focus {
                    desktop_app::focus_address(pid, id, &expected, &token).map(Some)
                } else {
                    desktop_app::submit_address(pid, id, &expected, focus_bounds, &token)
                        .map(|()| None)
                }
            })
            .await
            .map_err(|_| ToolOutcome::OutcomeUnknown)?;
            match result {
                Ok(None) => return Ok(()),
                Ok(Some(bounds)) => focus_bounds = Some(bounds),
                Err(AddressError::FocusPending | AddressError::Inactive)
                    if (!need_focus || matches!(result, Err(AddressError::FocusPending)))
                        && !bar.focused
                        && Instant::now() < deadline =>
                {
                    tokio::select! {
                        _=cancel.cancelled()=>return Err(ToolOutcome::Interrupted{result:None}),
                        _=tokio::time::sleep(POLL_INTERVAL)=>{}
                    }
                }
                Err(AddressError::Unknown) => return Err(ToolOutcome::OutcomeUnknown),
                Err(AddressError::Cancelled) => {
                    return Err(ToolOutcome::Interrupted { result: None });
                }
                Err(AddressError::Inactive | AddressError::FocusPending) => {
                    return Err(failed(
                        ToolFailureCode::ScopeUnavailable,
                        "The address bar did not retain focus. Enter was not sent. Inspect the window before continuing.",
                    ));
                }
                Err(AddressError::Unavailable(Availability::Busy)) => return Err(busy()),
                Err(AddressError::Unavailable(Availability::Locked)) => return Err(protected()),
                Err(AddressError::Unavailable(_)) => {
                    return Err(failed(
                        ToolFailureCode::RevisionMismatch,
                        "The address bar changed during focus verification. Enter was not sent. Inspect the browser again.",
                    ));
                }
            }
        }
    }

    pub(in super::super) fn prepared_url(&self, before: &Self, args: &Value) -> bool {
        let Some((old, new)) = before.address.as_ref().zip(self.address.as_ref()) else {
            return false;
        };
        let Some(value) = args["value"].as_str() else {
            return false;
        };
        before.window == self.window
            && before
                .address_row()
                .is_some_and(|r| index(args).is_some_and(|i| r["element_index"] == i))
            && old.runtime_id == new.runtime_id
            && new.value.as_deref() == Some(value)
            && (value.starts_with("https://") || value.starts_with("http://"))
            && !value.contains(char::is_whitespace)
            && reqwest::Url::parse(value).is_ok_and(|url| {
                url.has_host() && url.username().is_empty() && url.password().is_none()
            })
    }

    pub(in super::super) fn reached_url(&self, before: &Self) -> bool {
        let Some((old, new)) = before.address.as_ref().zip(self.address.as_ref()) else {
            return false;
        };
        let Some((expected, actual)) = old.value.as_deref().zip(new.value.as_deref()) else {
            return false;
        };
        self.window.id == before.window.id
            && self.window.pid == before.window.pid
            && self.window.title != before.window.title
            && !self.window.title.is_empty()
            && self.has_web_content()
            && !new.focused
            && old.runtime_id == new.runtime_id
            && (actual == expected || expected.strip_prefix("http://") == Some(actual))
    }

    pub(in super::super) async fn prepare_direct(&mut self, cancel: &CancellationToken) {
        if self.read_args["include_screenshot"] != false
            || self.body["elements_complete"] != true
            || self.body["capture_coverage"].is_object()
            || self.body["degraded"] == true
            || self.has_web_content()
            || self.body["truncated"] == true
            || !self.private.is_empty()
            || self.body["owned_windows"]
                .as_array()
                .is_some_and(|v| !v.is_empty())
            || rows(&self.body).chain(labels(&self.body)).any(|r| {
                (r["focused"] == true && r["depth"] != 1) || sensitive(r) || r["role"] == "Dialog"
            })
            || rows(&self.body).count() < MIN_CONTROLS
            || !direct_rows(&self.body)
                .any(|row| matches!(row["role"].as_str(), Some("Edit" | "CheckBox")))
        {
            return;
        }
        if let Some(view) = probe(&self.window, cancel, desktop_app::direct_controls).await
            && view.title == self.window.title
            && self.body["window_bounds"]
                == json!({"x":view.bounds[0],"y":view.bounds[1],"width":view.bounds[2],"height":view.bounds[3]})
            && self.body["window_title"] == view.title
            && actionable(&view).count() == direct_rows(&self.body).count()
            && direct_rows(&self.body)
                .zip(actionable(&view))
                .all(|(row, control)| matches_control(row, control))
        {
            self.direct = Some(view);
        }
    }

    pub(in super::super) async fn check_direct(
        &self,
        name: &str,
        args: &Value,
        cancel: &CancellationToken,
    ) -> Result<bool, ToolOutcome> {
        let Some(view) = &self.direct else {
            return Ok(false);
        };
        let Some(target) = self.element(args) else {
            return Ok(false);
        };
        if !eligible(name, args, target) {
            return Ok(false);
        }
        let now = probe(&self.window, cancel, desktop_app::direct_controls).await;
        if cancel.is_cancelled() {
            return Err(ToolOutcome::Interrupted { result: None });
        }
        let Some(now) = now else { return Ok(false) };
        if &now != view {
            return Err(stale());
        }
        Ok(true)
    }

    pub(in super::super) async fn direct_after(
        &self,
        args: &Value,
        cancel: &CancellationToken,
    ) -> Option<State> {
        self.readback(
            index(args)?,
            probe(&self.window, cancel, desktop_app::direct_controls).await?,
        )
    }

    fn readback(&self, index: u64, view: DirectControls) -> Option<State> {
        let mut expected = self.direct.clone()?;
        let mut controls = Vec::new();
        let mut found = false;
        for (row, current) in direct_rows(&self.body).zip(actionable(&view)) {
            let mut row = row.clone();
            if row["element_index"] == index {
                let old = expected
                    .children
                    .iter_mut()
                    .find(|c| c.runtime_id == current.runtime_id)?;
                if let Some(value) = &current.value {
                    old.value = Some(value.clone());
                    row["value"] = json!(value);
                } else {
                    let selected = current.selected?;
                    old.selected = Some(selected);
                    row["selected"] = json!(selected);
                }
                found = true;
            }
            if !matches_control(&row, current) {
                return None;
            }
            controls.push(row);
        }
        if !found || view != expected {
            return None;
        }
        let mut body = json!({"elements":controls,"elements_complete":false,"truncated":true});
        for key in [
            "pid",
            "window_id",
            "window_title",
            "app_name",
            "window_bounds",
            "snapshot_id",
            "ui_tree_revision",
        ] {
            body[key] = self.body[key].clone();
        }
        let mut after = State::read(
            self.window.clone(),
            self.read_args.clone(),
            json!({"structuredContent":body}),
        )
        .ok()?;
        after.direct = Some(view);
        after.captured = self.captured;
        after.scoped = true;
        Some(after)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_probes_never_start_native_work() {
        use std::sync::atomic::{AtomicBool, Ordering};
        static RAN: AtomicBool = AtomicBool::new(false);
        let cancel = CancellationToken::new();
        cancel.cancel();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let result = runtime.block_on(probe(&fixture().0.window, &cancel, |_, _| {
            RAN.store(true, Ordering::Relaxed);
            Some(())
        }));
        drop(runtime);
        assert!(result.is_none());
        assert!(!RAN.load(Ordering::Relaxed));
    }

    fn fixture() -> (State, DirectControls) {
        let window = Window {
            pid: 31,
            id: 82,
            app: "Editor.exe".into(),
            title: "Example".into(),
        };
        let mut state=State::read(window,json!({"include_screenshot":false}),json!({"structuredContent":{
            "pid":31,"window_id":82,"snapshot_id":"s1","ui_tree_revision":42,"window_title":"Example",
            "elements":[
                {"element_index":5,"element_token":"s1:5","role":"Edit","depth":1,"enabled":true,"is_password":false,"label":"Editor","value":"a","frame":{"x":1,"y":2,"w":200,"h":20}},
                {"element_index":6,"element_token":"s1:6","role":"Button","depth":1,"enabled":true,"label":"Apply","frame":{"x":1,"y":40,"w":50,"h":20}},
                {"element_index":7,"element_token":"s1:7","role":"Button","depth":2,"label":"Hidden"}
            ]
        }})).unwrap();
        let mut view = DirectControls {
            title: "Example".into(),
            bounds: [0, 0, 300, 300],
            children: vec![
                Control {
                    runtime_id: vec![1],
                    role: "Edit",
                    label: "Editor".into(),
                    automation_id: String::new(),
                    frame: [1, 2, 200, 20],
                    enabled: true,
                    focused: false,
                    value: Some("a".into()),
                    selected: None,
                },
                Control {
                    runtime_id: vec![2],
                    role: "Button",
                    label: "Apply".into(),
                    automation_id: String::new(),
                    frame: [1, 40, 50, 20],
                    enabled: true,
                    focused: false,
                    value: None,
                    selected: None,
                },
            ],
        };
        state.direct = Some(view.clone());
        view.children[0].value = Some("b".into());
        (state, view)
    }

    #[test]
    fn native_link_dispatch_requires_a_plain_offscreen_web_link_in_a_complete_browser() {
        let (mut state, _) = fixture();
        state.window.app = "brave.exe".into();
        state.body["elements_complete"] = json!(true);
        state.body["window_bounds"] = json!({"x":-300,"y":0,"width":300,"height":300});
        state.body["elements"][0] = json!({
            "role":"Hyperlink","label":"Footer","value":"https://example.org/",
            "element_index":5,"element_token":"s1:5","enabled":true,"in_web_content":true,
            "frame":{"x":-220,"y":290,"w":80,"h":20}
        });
        let args = json!({"element_index":"5"});
        assert_eq!(
            state.offscreen_link("click", &args),
            Some(("Footer", "https://example.org/", [-220, 290, 80, 20]))
        );
        assert!(state.offscreen_link("press_key", &args).is_none());
        for (k, v) in [
            ("count", json!(2)),
            ("button", json!("right")),
            ("modifiers", json!(["ctrl"])),
        ] {
            let mut other = args.clone();
            other[k] = v;
            assert!(state.offscreen_link("click", &other).is_none());
        }
        for (k, v) in [
            ("frame", json!({"x":-220,"y":289,"w":80,"h":20})),
            ("value", json!("https://name@example.org/")),
            ("value", json!("javascript:void(0)")),
            ("in_web_content", json!(false)),
            ("enabled", json!(false)),
        ] {
            let field = &mut state.body["elements"][0][k];
            let old = std::mem::replace(field, v);
            assert!(state.offscreen_link("click", &args).is_none());
            state.body["elements"][0][k] = old;
        }
        state.body["elements_complete"] = json!(false);
        assert!(state.offscreen_link("click", &args).is_none());
        state.body["elements_complete"] = json!(true);
        state.private.insert(5);
        assert!(state.offscreen_link("click", &args).is_none());
        state.private.clear();
        state.body["owned_windows"] = json!([{"window_id":83}]);
        assert!(state.offscreen_link("click", &args).is_none());
    }

    #[test]
    fn address_rebinding_rejects_page_impostors_and_changed_identity() {
        let address = || {
            let (mut state, _) = fixture();
            state.window.app = "brave.exe".into();
            state.body["elements_complete"] = json!(true);
            state.body["elements"][0]["automation_id"] = json!("view_1012");
            let mut bar = state.direct.take().unwrap().children.remove(0);
            bar.automation_id = "view_1012".into();
            state.address = Some(bar);
            state
        };
        let before = address();
        let mut fresh = address();
        fresh.body["ui_tree_revision"] = json!(43);
        let args = json!({"element_index":"5","window_id":82,"key":"Enter"});
        assert!(fresh.action("press_key", &args, &before).is_ok());
        assert!(fresh.action("click", &args, &before).is_err());
        for (k, v) in [
            ("in_web_content", json!(true)),
            ("value", json!("user edit")),
            ("focused", json!(true)),
            ("is_password", json!(true)),
            ("parent_index", json!(9)),
            ("frame", json!({})),
        ] {
            let old = std::mem::replace(&mut fresh.body["elements"][0][k], v);
            assert!(fresh.action("press_key", &args, &before).is_err(), "{k}");
            fresh.body["elements"][0][k] = old;
        }
        let modified =
            json!({"element_index":"5","window_id":82,"key":"Enter","modifiers":["ctrl"]});
        assert!(fresh.action("press_key", &modified, &before).is_err());
        fresh.address.as_mut().unwrap().runtime_id = vec![88];
        assert!(fresh.action("press_key", &args, &before).is_err());
    }

    #[test]
    fn browser_enter_needs_the_exact_url_and_evidence_of_navigation() {
        let address = |value: &str| {
            let (mut state, _) = fixture();
            state.window.app = "brave.exe".into();
            state.body["elements_complete"] = json!(true);
            state.body["elements"][0]["automation_id"] = json!("view_1012");
            state.body["elements"][0]["value"] = json!(value);
            let mut bar = state.direct.take().unwrap().children.remove(0);
            bar.automation_id = "view_1012".into();
            bar.value = Some(value.into());
            state.address = Some(bar);
            state
        };
        let original = address("http://localhost/");
        let url = "http://localhost/search?q=fixture";
        let mut edited = address(url);
        let args = |value: &str| json!({"element_index":"5","value":value});
        assert!(edited.prepared_url(&original, &args(url)));
        edited.prepared_address = true;
        let enter = json!({"element_index":"5","key":"Enter"});
        let mut unbound = address(url);
        unbound.address = None;
        let submit = json!({"element_index":"5","window_id":82,"key":"Enter"});
        assert!(unbound.action("press_key", &submit, &edited).is_err());
        assert!(original.pending_address_proof(&unbound, &args(url), &json!(url)));
        assert!(!original.pending_address_proof(&edited, &args(url), &json!(url)));
        assert!(!original.pending_address_proof(
            &unbound,
            &args(url),
            &json!("http://localhost/other")
        ));
        let fresh = address(url).reselect_address(&edited, "press_key", &enter);
        assert!(fresh.prepared_address);
        assert_eq!(edited.captured, fresh.captured);
        assert!(
            !address("http://localhost/other")
                .reselect_address(&edited, "press_key", &enter)
                .prepared_address
        );
        assert!(!edited.prepared_url(&original, &args("http://localhost/other")));
        for invalid in [
            "javascript:void(0)",
            "https://guest@example.org/",
            "http://a b/",
            "file:///example",
        ] {
            assert!(!address(invalid).prepared_url(&original, &args(invalid)));
        }
        let mut after = address(url);
        assert!(!after.reached_url(&edited));
        after.window.title = "Result".to_string();
        assert!(!after.reached_url(&edited));
        after.body["elements"][1]["in_web_content"] = json!(true);
        assert!(after.reached_url(&edited));
        after.address.as_mut().unwrap().focused = true;
        assert!(!after.reached_url(&edited));
        after.address.as_mut().unwrap().focused = false;
        after.address.as_mut().unwrap().value = Some("http://localhost/other".to_string());
        assert!(!after.reached_url(&edited));
        let cancel = CancellationToken::new();
        cancel.cancel();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        assert!(matches!(
            rt.block_on(edited.submit_address(&cancel, None)),
            Err(ToolOutcome::Interrupted { .. })
        ));
    }

    #[test]
    fn only_plain_edits_and_single_checkbox_clicks_are_eligible() {
        let args = json!({});
        let mut row = json!({"depth":1,"role":"CheckBox","actions":["toggle"]});
        assert!(eligible("click", &args, &row));
        assert!(!eligible("click", &json!({"count":2}), &row));
        assert!(!eligible("click", &json!({"button":"right"}), &row));
        assert!(!eligible("type_text", &args, &row));
        row["role"] = json!("Button");
        assert!(!eligible("click", &args, &row));
        row["role"] = json!("Edit");
        assert!(!eligible("set_value", &args, &row));
        row["actions"] = json!(["set_value"]);
        assert!(eligible("set_value", &args, &row));
        assert!(eligible("type_text", &args, &row));
        row["depth"] = json!(2);
        assert!(!eligible("set_value", &args, &row));
    }

    #[test]
    fn direct_readback_requires_unchanged_identity_focus_and_siblings() {
        let (before, view) = fixture();
        let after = before.readback(5, view.clone()).unwrap();
        assert_eq!(after.captured, before.captured);
        let (page, visible) = after.render(None, false);
        assert_eq!(page["controls"]["5"]["value"], "b");
        assert_eq!(page["scope"], "direct_controls");
        assert_eq!(page["truncated"], true);
        assert!(!visible.includes(&json!({"element_index":"7"})));
        for change in 0..6 {
            let mut bad = view.clone();
            match change {
                0 => bad.children[0].runtime_id = vec![10],
                1 => bad.children[0].focused = true,
                2 => bad.children[0].value = None,
                3 => bad.children[1].enabled = false,
                4 => bad.bounds[0] += 1,
                _ => bad.children[1].label = "Authorize".into(),
            }
            assert!(before.readback(5, bad).is_none());
        }
    }

    #[test]
    fn full_refresh_after_scoped_read_requires_the_same_live_controls_and_fresh_token() {
        let (mut fresh, view) = fixture();
        let scoped = fresh.readback(5, view.clone()).unwrap();
        fresh.direct = Some(view);
        fresh.body["ui_tree_revision"] = json!(43);
        fresh.body["elements"][0]["value"] = json!("b");
        fresh.body["snapshot_id"] = json!("s2");
        fresh.body["elements"][1]["element_token"] = json!("s2:6");
        let args = json!({"window_id":82,"element_index":"6"});
        let input = fresh.action("click", &args, &scoped).unwrap();
        assert_eq!(input["element_token"], "s2:6");
        assert_eq!(input["ui_tree_revision"], 43);
        fresh.direct.as_mut().unwrap().children[1].runtime_id = vec![4];
        assert!(fresh.action("click", &args, &scoped).is_err());
        fresh.direct = None;
        assert!(fresh.action("click", &args, &scoped).is_err());
    }
}
