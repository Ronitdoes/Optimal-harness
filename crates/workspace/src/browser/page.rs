use super::*;

const SCRIPT: &str = include_str!("page.js");
const WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const CURSOR_GLIDE_PAUSE: Duration = Duration::from_millis(180);
const CURSOR_CLICK_DWELL: Duration = Duration::from_millis(120);
const CURSOR_MOVE_THRESHOLD: f64 = 4.0;

impl Driver {
    pub(super) fn capture(&mut self, snapshot: &Value) -> Result<String> {
        const MAX_JPEG_BASE64_BYTES: usize = 512 * 1024;
        const LONG_EDGE: f64 = 1280.0;
        let frame = self.frame()?;
        let size = &snapshot["viewport"];
        let width = size[0].as_f64().ok_or(Failure::Protocol)?;
        let height = size[1].as_f64().ok_or(Failure::Protocol)?;
        let scale = (LONG_EDGE / width.max(height)).min(1.0);
        let reply=self.call("Page.captureScreenshot",json!({"format":"jpeg","quality":65,
            "clip":{"x":snapshot["scroll"][0],"y":snapshot["scroll"][1],"width":width,"height":height,"scale":scale}}))?;
        if self.frame()?["loaderId"] != frame["loaderId"] {
            return Err(Failure::Stale);
        }
        let data = reply["data"].as_str().ok_or(Failure::Protocol)?;
        if data.len() > MAX_JPEG_BASE64_BYTES {
            return Err(Failure::Limit);
        }
        Ok(format!("data:image/jpeg;base64,{data}"))
    }

    pub(super) fn frame(&mut self) -> Result<Value> {
        let mut tree = self.call("Page.getFrameTree", json!({}))?;
        let frame = tree["frameTree"]["frame"].take();
        if !self.permitted(frame["url"].as_str().unwrap_or_default())
            || frame.get("unreachableUrl").is_some()
        {
            return Err(Failure::Blocked);
        }
        Ok(frame)
    }

    fn evaluate(&mut self, context: i64, args: Value) -> Result<Value> {
        let expression = format!("({SCRIPT})({args})");
        let mut value = self.call(
            "Runtime.evaluate",
            json!({
                "contextId":context,"expression":expression,"returnByValue":true,"timeout":2000
            }),
        )?;
        if value.get("exceptionDetails").is_some() || value["result"]["value"].is_null() {
            return Err(Failure::Stale);
        }
        Ok(value["result"]["value"].take())
    }

    fn observe(&mut self, offset: usize, text_offset: usize) -> Result<Value> {
        self.document = None;
        let frame = self.frame()?;
        let world = self.call(
            "Page.createIsolatedWorld",
            json!({"frameId":frame["id"],"worldName":"Optimal"}),
        )?;
        let context = world["executionContextId"]
            .as_i64()
            .ok_or(Failure::Protocol)?;
        let mut snapshot = self.evaluate(
            context,
            json!({"offset":offset,"textOffset":text_offset,"limit":browser::MAX_ELEMENTS}),
        )?;
        let url = snapshot["url"]
            .as_str()
            .ok_or(Failure::Protocol)?
            .to_owned();
        if !self.permitted(&url)
            || url.split('#').next() != frame["url"].as_str().and_then(|u| u.split('#').next())
        {
            return Err(Failure::Blocked);
        }
        let id = format!(
            "{}-{}",
            self._profile
                .path()
                .file_name()
                .unwrap_or_default()
                .to_string_lossy(),
            self.serial
        );
        snapshot["observation_id"] = json!(id);
        self.update_target(&json!({"targetId":self.target,"url":url,"title":snapshot["title"]}));
        snapshot["active_tab"] = json!(self.active_id());
        snapshot["tabs"] = Value::Array(
            self.tab_info()
                .into_iter()
                .filter(|tab| self.tab_accessible(tab.id))
                .map(|tab| {
                    json!({
                        "tab_id": tab.id,
                        "title": tab.title,
                        "url": tab.url.chars().take(400).collect::<String>()
                    })
                })
                .collect(),
        );
        if !self.notices.is_empty() {
            snapshot["notices"] = json!(std::mem::take(&mut self.notices));
        }
        if let Some(site) = self.blocked_origin.take() {
            snapshot["blocked_origin"] = json!(site);
        }
        let title = snapshot["title"].as_str().unwrap_or_default();
        let text = snapshot["text"].as_str().unwrap_or_default();
        if let Some(gate) = browser::verification_gate(&url, title, text) {
            self.must_observe = true;
            snapshot["elements"] = json!([]);
            snapshot["verification_required"] = json!(gate);
            snapshot["notice"] = json!(format!(
                "Site requested {gate}. Agent control has been paused for human verification. Do not attempt to solve, bypass, or retry this gate. Observe again after the user returns control."
            ));
            if !self.independent() {
                self.cursor_pos = None;
                self.display.0.send_modify(|state| {
                    state.manual = true;
                    state.cursor = None;
                    state.verification_required = Some(gate.to_owned());
                    state.generation += 1;
                    state.notice = Some(format!(
                        "Verification required ({gate}). Complete it here, then select Return to agent."
                    ));
                });
            }
            return Ok(snapshot);
        }
        self.display
            .0
            .send_if_modified(|state| state.verification_required.take().is_some());
        if !self.display.manual() && self.cursor_seq == 0 {
            let (vw, vh) = self.tabs.viewport;
            self.set_cursor(
                vw.max(1) as f64 * 0.5,
                vh.max(1) as f64 * 0.5,
                CursorAction::Move,
            );
        }
        self.document = Some(Document { id, url, context });
        Ok(snapshot)
    }

    fn dispatch(&mut self, method: &str, params: Value) -> Result<Value> {
        self.check()?;
        self.sent = true;
        let reply = self.call(method, params)?;
        self.applied = true;
        Ok(reply)
    }

    fn point(&mut self, context: i64, index: usize, action: &str) -> Result<Value> {
        let point = self.evaluate(context, json!({"index":index,"action":action}))?;
        if point["error"] == "blocked_target" {
            return Err(Failure::Blocked);
        }
        if !point["x"].is_number() || !point["y"].is_number() {
            return Err(Failure::Stale);
        }
        Ok(point)
    }

    fn cursor_needs_glide(&self, x: f64, y: f64) -> bool {
        if !self.tabs.visible || self.display.manual() {
            return false;
        }
        match self.cursor_pos {
            Some((prev_x, prev_y)) => (x - prev_x).hypot(y - prev_y) > CURSOR_MOVE_THRESHOLD,
            None => true,
        }
    }

    fn key(&mut self, key: &str) -> Result<()> {
        let (name, code, text) = match key {
            "Enter" => ("Enter", 13, "\r"),
            "Tab" => ("Tab", 9, ""),
            "Escape" => ("Escape", 27, ""),
            "Backspace" => ("Backspace", 8, ""),
            "ArrowDown" => ("ArrowDown", 40, ""),
            "ArrowUp" => ("ArrowUp", 38, ""),
            "ArrowLeft" => ("ArrowLeft", 37, ""),
            "ArrowRight" => ("ArrowRight", 39, ""),
            "Space" => (" ", 32, " "),
            _ => return Err(Failure::Blocked),
        };
        for event in ["keyDown", "keyUp"] {
            self.dispatch(
                "Input.dispatchKeyEvent",
                json!({"type":event,"key":name,"code":key,
                "windowsVirtualKeyCode":code,"text":if event=="keyDown"{text}else{""}}),
            )?;
        }
        Ok(())
    }

    pub(super) fn history(&mut self, back: bool) -> Result<()> {
        let history = self.call("Page.getNavigationHistory", json!({}))?;
        let delta = if back { -1 } else { 1 };
        let i = history["currentIndex"].as_i64().ok_or(Failure::Protocol)? + delta;
        let entry = &history["entries"][i as usize];
        if !self.permitted(entry["url"].as_str().unwrap_or_default()) {
            return Err(Failure::Blocked);
        }
        self.dispatch(
            "Page.navigateToHistoryEntry",
            json!({"entryId":entry["id"]}),
        )?;
        Ok(())
    }

    fn act(&mut self, action: Action) -> Result<()> {
        use Action::*;
        let (id, index, kind) = match &action {
            Navigate { url } | NewTab { url } => {
                let origin = browser::origin(url).ok_or(Failure::Blocked)?;
                if matches!(action, NewTab { .. })
                    && (!self.origins.lock().unwrap().is_empty()
                        || self
                            .display
                            .0
                            .borrow()
                            .tabs
                            .iter()
                            .any(|tab| !tab.url.is_empty()))
                {
                    self.new_tab()?;
                }
                self.origins.lock().unwrap().insert(origin);
                self.document = None;
                self.blocked_origin = None;
                let reply = self.dispatch("Page.navigate", json!({"url":url}))?;
                if reply.get("errorText").is_some() {
                    if self.blocked_origin.is_some() {
                        return Err(Failure::Blocked);
                    }
                    return Err(Failure::Navigation);
                }
                return Ok(());
            }
            Click {
                observation_id,
                r#ref,
            } => (observation_id, *r#ref, "click"),
            Hover {
                observation_id,
                r#ref,
            } => (observation_id, *r#ref, "hover"),
            Type {
                observation_id,
                r#ref,
                ..
            } => (observation_id, *r#ref, "type"),
            PressKey {
                observation_id,
                r#ref,
                ..
            } => (observation_id, *r#ref, "press_key"),
            SwitchTab { observation_id, .. }
            | CloseTab { observation_id, .. }
            | Scroll { observation_id, .. }
            | WaitFor { observation_id, .. }
            | Back { observation_id }
            | Forward { observation_id } => (observation_id, 0, ""),
        };
        let doc = self
            .document
            .take()
            .filter(|d| d.id == *id)
            .ok_or(Failure::Stale)?;
        let frame = self.frame()?;
        if doc.url.split('#').next() != frame["url"].as_str().and_then(|s| s.split('#').next()) {
            return Err(Failure::Stale);
        }
        if index > 0 {
            let point = self.point(doc.context, index, kind)?;
            let cursor_xy = point["x"].as_f64().zip(point["y"].as_f64());
            match action {
                Type { text, .. } => {
                    if let Some((x, y)) = cursor_xy {
                        self.set_cursor(x, y, CursorAction::Type);
                    }
                    self.dispatch("Input.insertText", json!({"text":text}))?;
                }
                PressKey { key, .. } => {
                    if let Some((x, y)) = cursor_xy {
                        self.set_cursor(x, y, CursorAction::Key);
                    }
                    self.key(&key)?;
                }
                Click { .. } | Hover { .. } => {
                    if let Some((x, y)) = cursor_xy {
                        let glide = self.cursor_needs_glide(x, y);
                        self.set_cursor(
                            x,
                            y,
                            if kind == "click" {
                                CursorAction::Move
                            } else {
                                CursorAction::Hover
                            },
                        );
                        if glide {
                            self.pump_for(CURSOR_GLIDE_PAUSE)?;
                        }
                    }
                    self.dispatch(
                        "Input.dispatchMouseEvent",
                        json!({"type":"mouseMoved","x":point["x"],"y":point["y"]}),
                    )?;
                    if kind == "click" {
                        let verified = self.point(doc.context, index, kind)?;
                        if verified != point {
                            return Err(Failure::Stale);
                        }
                        if let Some((x, y)) = cursor_xy {
                            self.set_cursor(x, y, CursorAction::Click);
                        }
                        for event in ["mousePressed", "mouseReleased"] {
                            self.dispatch("Input.dispatchMouseEvent",json!({
                                "type":event,"x":point["x"],"y":point["y"],
                                "button":"left","buttons":if event=="mousePressed"{1}else{0},"clickCount":1
                            }))?;
                        }
                        if self.tabs.visible && !self.display.manual() {
                            self.pump_for(CURSOR_CLICK_DWELL)?;
                        }
                    }
                }
                _ => return Err(Failure::Protocol),
            }
        } else {
            let location = self.call(
                "Runtime.evaluate",
                json!({"contextId":doc.context,"expression":"location.href","returnByValue":true}),
            )?;
            if location["result"]["value"] != doc.url {
                return Err(Failure::Stale);
            }
            match action {
                Scroll { direction, .. } => {
                    let (vw, vh) = self.tabs.viewport;
                    let x = vw.max(1) as f64 * 0.5;
                    let y = vh.max(1) as f64 * 0.5;
                    self.set_cursor(x, y, CursorAction::Scroll);
                    self.dispatch("Input.dispatchMouseEvent",json!({"type":"mouseWheel","x":x,"y":y,"deltaX":0,"deltaY":if direction=="down"{520}else{-520}}))?;
                }
                WaitFor { text, .. } => {
                    self.deadline = self.deadline.min(Instant::now() + WAIT_TIMEOUT);
                    while self.evaluate(doc.context, json!({"search":text}))? != true {
                        self.pump_for(Duration::from_millis(100))?;
                    }
                }
                Back { .. } | Forward { .. } => self.history(matches!(action, Back { .. }))?,
                SwitchTab { tab_id, .. } => {
                    self.switch_tab(tab_id)?;
                    self.applied = true;
                }
                CloseTab { tab_id, .. } => {
                    self.close_tab(tab_id)?;
                    self.applied = true;
                }
                _ => return Err(Failure::Protocol),
            }
        }
        Ok(())
    }

    pub(super) fn perform(&mut self, request: Request) -> Result<Value> {
        match request {
            Request::Observe {
                offset,
                text_offset,
                ..
            } => self.observe(offset, text_offset),
            Request::Act(action) => {
                self.act(action)?;
                self.pump_for(Duration::from_millis(80))?;
                let until = Instant::now() + Duration::from_secs(3);
                loop {
                    let page = self.observe(0, 0);
                    match page {
                        Ok(snapshot)
                            if snapshot["ready"] != "loading" || Instant::now() >= until =>
                        {
                            return Ok(snapshot);
                        }
                        Err(Failure::Protocol | Failure::Stale) if Instant::now() < until => {}
                        Err(error) => return Err(error),
                        _ => {}
                    }
                    self.pump_for(CANCEL_POLL)?;
                }
            }
        }
    }
}
