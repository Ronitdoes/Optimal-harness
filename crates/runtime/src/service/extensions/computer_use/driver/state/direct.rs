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
