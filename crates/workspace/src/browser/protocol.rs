use super::*;
use std::io::{BufRead, BufReader, Read, Write};

const MAX_PACKET_BYTES: u64 = 2 * 1024 * 1024;

fn pump(input: std::fs::File, sender: SyncSender<Event>) {
    let mut input = BufReader::new(input);
    loop {
        let mut bytes = Vec::new();
        if input
            .by_ref()
            .take(MAX_PACKET_BYTES)
            .read_until(0, &mut bytes)
            .is_err()
            || bytes.pop() != Some(0)
        {
            break;
        }
        let Ok(packet) = serde_json::from_slice(&bytes) else {
            break;
        };
        if sender.send(Event::Packet(packet)).is_err() {
            return;
        }
    }
    let _ = sender.send(Event::Closed);
}

impl Driver {
    pub(super) fn launch(options: LaunchOptions) -> Result<Self> {
        let LaunchOptions {
            events,
            sender,
            origins,
            stop,
            cancel,
            display,
            automatic,
            profile_dir,
            restore,
            restore_guard,
        } = options;
        let program = native::installed().ok_or(Failure::Unavailable)?;
        let profile =
            profile::open_profile(profile_dir.as_deref()).map_err(|_| Failure::Unavailable)?;
        let (process, input, mut write) =
            native::launch(&program, profile.path()).map_err(|_| Failure::Unavailable)?;
        let (output, rx) = mpsc::sync_channel::<Vec<u8>>(CHANNEL_CAPACITY);
        thread::Builder::new()
            .name("browser-read".into())
            .spawn(move || pump(input, sender))
            .map_err(|_| Failure::Unavailable)?;
        thread::Builder::new()
            .name("browser-write".into())
            .spawn(move || {
                while let Ok(packet) = rx.recv() {
                    if write.write_all(&packet).is_err() {
                        break;
                    }
                }
            })
            .map_err(|_| Failure::Unavailable)?;
        let standalone = display.0.borrow().standalone;
        let mut driver = Self {
            standalone,
            automatic: !standalone && automatic,
            loan: None,
            display,
            tabs: Tabs::default(),
            deferred: VecDeque::new(),
            must_observe: false,
            _process: process,
            _profile: profile,
            events,
            output,
            stop,
            cancel,
            origins,
            serial: 0,
            session: String::new(),
            target: String::new(),
            expiry: Instant::now() + MAX_LIFETIME,
            deadline: Instant::now() + STEP_TIMEOUT,
            document: None,
            sent: false,
            applied: false,
            blocked_origin: None,
            notices: Vec::new(),
            cursor_seq: 0,
            click_seq: 0,
            scroll_seq: 0,
            cursor_pos: None,
        };
        driver.call("Browser.setDownloadBehavior", json!({"behavior":"deny"}))?;
        driver.call("Browser.grantPermissions", json!({"permissions":[]}))?;
        let target = loop {
            let targets = driver.call("Target.getTargets", json!({}))?;
            if let Some(id) = targets["targetInfos"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|info| info["type"] == "page" && info["url"] == "about:blank")
                .and_then(|info| info["targetId"].as_str())
            {
                break id.to_owned();
            }
            driver.pump_for(CANCEL_POLL)?;
        };
        driver.target = target;
        let attached = driver.call(
            "Target.attachToTarget",
            json!({"targetId":driver.target,"flatten":true}),
        )?;
        driver.session = attached["sessionId"]
            .as_str()
            .ok_or(Failure::Protocol)?
            .into();
        if let Some(plan) = restore {
            driver.restore_tabs(&plan)?;
            if let Some(guard) = restore_guard {
                let generation = driver.display.0.borrow().generation;
                guard.finish(generation);
            }
        } else {
            driver.add_tab()?;
            driver.call(
                "Target.setDiscoverTargets",
                json!({"discover":true,"filter":[{"type":"page"}]}),
            )?;
            driver.call("Target.setAutoAttach",json!({"autoAttach":true,"waitForDebuggerOnStart":true,"flatten":true,"filter":[{"type":"page"}]}))?;
        }
        Ok(driver)
    }

    pub(super) fn send(&mut self, method: &str, params: Value) -> Result<u64> {
        let session = if method.starts_with("Target.") || method.starts_with("Browser.") {
            Value::Null
        } else {
            json!(self.session)
        };
        self.send_to(method, params, &session)
    }

    pub(super) fn send_to(&mut self, method: &str, params: Value, session: &Value) -> Result<u64> {
        self.serial += 1;
        let mut packet = json!({"id":self.serial,"method":method,"params":params});
        if session.is_string() {
            packet["sessionId"] = session.clone();
        }
        let mut bytes = serde_json::to_vec(&packet).map_err(|_| Failure::Protocol)?;
        bytes.push(0);
        self.output.try_send(bytes).map_err(|_| Failure::Closed)?;
        Ok(self.serial)
    }

    pub(super) fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.check()?;
        let id = self.send(method, params)?;
        loop {
            self.check()?;
            if let Some(mut packet) = self.receive(CANCEL_POLL)? {
                if packet["id"] == id {
                    if packet.get("error").is_some() {
                        return Err(Failure::Protocol);
                    }
                    return Ok(packet["result"].take());
                }
                self.handle(&packet)?;
            }
        }
    }

    fn receive(&mut self, timeout: Duration) -> Result<Option<Value>> {
        match self.events.recv_timeout(timeout) {
            Ok(Event::Packet(p)) => Ok(Some(p)),
            Ok(
                event @ (Event::Control(_) | Event::Step(_) | Event::Attach(_) | Event::Release(_)),
            ) if self.deferred.len() < CHANNEL_CAPACITY => {
                self.deferred.push_back(event);
                Ok(None)
            }
            Ok(Event::Step(step)) => {
                let _ = step.reply.send(Failure::Busy.outcome());
                Ok(None)
            }
            Ok(Event::Control(_)) => {
                self.display.0.send_modify(|s| {
                    s.notice = Some("Input queue full. Check the page before retrying.".into())
                });
                Ok(None)
            }
            Ok(Event::Suspend) => Err(Failure::Cancelled),
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
            _ => Err(Failure::Closed),
        }
    }

    pub(super) fn pump_for(&mut self, duration: Duration) -> Result<()> {
        let until = Instant::now() + duration;
        while Instant::now() < until {
            self.check()?;
            if let Some(p) = self.receive(
                until
                    .saturating_duration_since(Instant::now())
                    .min(CANCEL_POLL),
            )? {
                self.handle(&p)?;
            }
        }
        Ok(())
    }

    pub(super) fn handle(&mut self, p: &Value) -> Result<()> {
        let args = &p["params"];
        match p["method"].as_str().unwrap_or_default() {
            "Target.attachedToTarget" if args["targetInfo"]["type"] == "page" => {
                self.attached(args)?
            }
            "Target.targetInfoChanged" => self.update_target(&args["targetInfo"]),
            "Target.detachedFromTarget" => self.detached(&args["sessionId"])?,
            _ if !self.owns(&p["sessionId"]) => {}
            "Page.frameNavigated"
                if self.independent()
                    && p["sessionId"] == self.session
                    && args["frame"].get("parentId").is_none() =>
            {
                let frame_url = args["frame"]["url"].as_str().unwrap_or_default();
                if !self.consume_restoring_nav(frame_url) {
                    self.display.0.send_modify(|s| s.generation += 1);
                }
            }
            "Page.screencastFrame" => {
                self.send_to(
                    "Page.screencastFrameAck",
                    json!({"sessionId":args["sessionId"]}),
                    &p["sessionId"],
                )?;
                if p["sessionId"] == self.session
                    && let Some(data) = args["data"].as_str()
                {
                    let frame = Arc::from(data);
                    self.display.0.send_modify(|s| s.frame = Some(frame));
                }
            }
            "Fetch.requestPaused" => {
                let url = args["request"]["url"].as_str().unwrap_or_default();
                let id = &args["requestId"];
                if self.permitted(url)
                    || (self.standalone
                        && p["sessionId"] != self.session
                        && browser::origin(url).is_some())
                {
                    self.send_to(
                        "Fetch.continueRequest",
                        json!({"requestId":id}),
                        &p["sessionId"],
                    )?;
                } else {
                    if p["sessionId"] == self.session {
                        self.blocked_origin =
                            Some(browser::origin(url).unwrap_or_else(|| "non-HTTP(S)".into()));
                    }
                    if self.display.manual() {
                        self.display.0.send_modify(|s| {
                            s.notice = Some(
                                "Navigation blocked. Request approval in chat for a new site."
                                    .into(),
                            )
                        });
                    }
                    self.send_to(
                        "Fetch.failRequest",
                        json!({"requestId":id,"errorReason":"BlockedByClient"}),
                        &p["sessionId"],
                    )?;
                }
            }
            "Page.javascriptDialogOpening" => {
                self.send_to(
                    "Page.handleJavaScriptDialog",
                    json!({"accept":false}),
                    &p["sessionId"],
                )?;
                if self.notices.len() < 8 {
                    self.notices.push("Dialog dismissed".into());
                }
            }
            "Page.fileChooserOpened" => {
                if self.notices.len() < 8 {
                    self.notices.push("File picker blocked".into());
                }
            }
            "Inspector.detached" | "Inspector.targetCrashed" if p["sessionId"] == self.session => {
                return Err(Failure::Closed);
            }
            _ => {}
        }
        Ok(())
    }
}
