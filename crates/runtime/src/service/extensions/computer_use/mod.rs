use super::{
    mcp::Server,
    transport::{self, Connection, Exchange},
    *,
};
use crate::protocol::desktop::{MAX_ATTACHED_IMAGE_BYTES, image_type};
use base64::{Engine, engine::general_purpose::STANDARD};
use optimal_workspace::desktop_app::{self, LaunchError};
use std::collections::BTreeSet;
use std::time::Duration;
use tokio::{
    sync::{Mutex, Semaphore, SemaphorePermit, mpsc, oneshot, watch},
    time::Instant,
};

pub(super) mod driver;

static DESKTOP: Semaphore = Semaphore::const_new(1);
const MAX_AGE: Duration = Duration::from_secs(120);
const DISPLAY_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CURSOR_LINES: usize = 4096;
const MAX_ACTION_SUMMARY_BYTES: usize = 120;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CursorTarget {
    pub pid: u32,
    pub window: Option<u64>,
    pub position: Option<(i32, i32)>,
}

pub struct ComputerControl {
    pub native_cursor: bool,
    pub stop: CancellationToken,
    pub ready: oneshot::Sender<()>,
    pub cursor: watch::Receiver<Option<CursorTarget>>,
}

struct ControlLease {
    cursor: watch::Sender<Option<CursorTarget>>,
    _permit: SemaphorePermit<'static>,
}

#[derive(Default)]
struct Geometry {
    target: Option<CursorTarget>,
    centers: BTreeMap<u32, (i32, i32)>,
}

impl Geometry {
    fn read(result: &Value, args: &Value) -> Self {
        let mut lines = result["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .lines();
        let Some(pid) = lines
            .next()
            .and_then(|line| line.strip_suffix(')'))
            .and_then(|line| line.rsplit_once(" (pid "))
            .and_then(|(_, value)| value.parse::<u32>().ok())
            .filter(|pid| *pid != 0)
        else {
            return Self::default();
        };
        let window = args["window_id"]
            .as_u64()
            .or_else(|| args["window_id"].as_str()?.parse().ok());
        let centers = lines
            .take(MAX_CURSOR_LINES)
            .filter_map(|line| {
                let index = line.split_whitespace().next()?.parse().ok()?;
                let (_, frame) = line.strip_suffix('}')?.rsplit_once(" Frame: {x: ")?;
                let (x, frame) = frame.split_once(", y: ")?;
                let (y, frame) = frame.split_once(", width: ")?;
                let (w, h) = frame.split_once(", height: ")?;
                let center = |start: &str, length: &str| {
                    let length = length.parse::<i32>().ok().filter(|v| *v > 0)?;
                    start.parse::<i32>().ok()?.checked_add(length / 2)
                };
                Some((index, (center(x, w)?, center(y, h)?)))
            })
            .collect();
        Self {
            target: Some(CursorTarget {
                pid,
                window,
                position: None,
            }),
            centers,
        }
    }

    fn action(&self, args: &Value) -> Option<CursorTarget> {
        let mut target = self.target?;
        let pair = |x: &str, y: &str| Some((args[x].as_f64()? as i32, args[y].as_f64()? as i32));
        target.position = args["element_index"]
            .as_str()
            .and_then(|i| self.centers.get(&i.parse::<u32>().ok()?).copied())
            .or_else(|| pair("x", "y"))
            .or_else(|| pair("to_x", "to_y"));
        Some(target)
    }
}
pub(super) const OPEN_APP: &str = "open_app";
const ALREADY_REQUESTED: &str =
    "Launch already requested. Inspect the app with get_app_state or list_apps before proceeding.";

pub(super) fn open_app_definition(bundled: bool) -> Value {
    let mut definition = json!({
        "name": OPEN_APP,
            "description": "Open one installed desktop app by exact display name. No paths, URLs or arguments. Use observe=true to wait for a unique window and read its controls in the same call. Never repeat a launch.",
        "inputSchema": {
            "type":"object",
            "properties":{"app":{"type":"string","minLength":1,"maxLength":desktop_app::MAX_NAME_CHARS},
                "observe":{"type":"boolean","description":"Also inspect the new window using accessibility."}},
            "required":["app"],
            "additionalProperties":false
        }
    });
    if !bundled {
        definition["inputSchema"]["properties"]
            .as_object_mut()
            .expect("app schema")
            .remove("observe");
        definition["description"] = json!(
            "Open one installed desktop app by exact display name. Inspect the window before input. Never repeat a launch."
        );
    }
    definition
}

#[derive(Default)]
pub(in crate::service) struct Controller {
    pub(in crate::service) vision: bool,
    pub(super) automatic: bool,
    display: Option<(mpsc::Sender<ComputerControl>, CancellationToken)>,
    lease: Mutex<Option<ControlLease>>,
    observation: Mutex<Option<Observation>>,
    native: Mutex<Option<driver::Session>>,
    launched: std::sync::Mutex<BTreeSet<String>>,
}

struct Observation {
    connection: Box<Connection>,
    _permit: Option<SemaphorePermit<'static>>,
    geometry: Geometry,
    app: String,
    window_id: Option<Value>,
    call_id: String,
    captured: Instant,
    image: Option<String>,
    elements: bool,
}

enum Operation<'a> {
    Open(&'a str),
    List,
    Observe,
    Act,
}

fn operation(call: &ValidatedCall, vision: bool) -> Result<Operation<'_>, ToolError> {
    let tool = call.arguments()["tool"].as_str().unwrap_or_default();
    let args = &call.arguments()["arguments"];
    if tool == "list_apps" {
        return Ok(Operation::List);
    }
    if tool == OPEN_APP {
        return args["app"]
            .as_str()
            .filter(|app| {
                args.as_object().is_some_and(|args| {
                    args.len() == 1 || args.len() == 2 && args["observe"].is_boolean()
                }) && desktop_app::valid_name(app)
            })
            .map(Operation::Open)
            .ok_or_else(|| {
                invalid("Give only the installed app display name, without paths or arguments.")
            });
    }
    if args["app"].as_str().is_none_or(|app| app.trim().is_empty()) {
        return Err(invalid("Choose a running app for computer use."));
    }
    match tool {
        "list_windows" => Ok(Operation::List),
        "get_app_state" => {
            if ["title", "wait_for"]
                .iter()
                .any(|key| args[key].as_str().is_some_and(|v| v.trim().is_empty()))
            {
                return Err(invalid("Use a nonempty window title or wait term."));
            }
            let Some(image) = args["include_screenshot"].as_bool() else {
                return Err(invalid(
                    "Specify include_screenshot explicitly. Use false for accessibility only.",
                ));
            };
            if image && !vision {
                return Err(invalid(
                    "Use include_screenshot=false with a text-only model.",
                ));
            }
            if !image && args["include_ax"] == false {
                return Err(invalid("Request accessibility data or a screenshot."));
            }
            Ok(Operation::Observe)
        }
        "query" => Ok(Operation::Observe),
        "click"
        | "perform_secondary_action"
        | "scroll"
        | "drag"
        | "type_text"
        | "press_key"
        | "set_value"
        | "select_text" => {
            if args["click_method"] == "global" || args["key_method"] == "global" {
                return Err(invalid("Use app-targeted computer input."));
            }
            Ok(Operation::Act)
        }
        _ => Err(invalid("Unsupported Open Computer Use operation.")),
    }
}

impl Observation {
    fn accepts(&self, args: &Value) -> bool {
        self.captured.elapsed() < MAX_AGE
            && args["app"] == self.app
            && self
                .window_id
                .as_ref()
                .is_none_or(|id| args.get("window_id").is_none_or(|target| target == id))
            && (args.get("element_index").is_none() || self.elements)
            && (self.image.is_some() || (args.get("x").is_none() && args.get("from_x").is_none()))
    }
}

const STALE: &str = "Observe this app again with get_app_state before acting. Use only the latest elements or screenshot.";

impl Controller {
    pub(in crate::service) fn attach(
        &mut self,
        display: mpsc::Sender<ComputerControl>,
        stop: CancellationToken,
        automatic: bool,
    ) {
        self.automatic = automatic;
        self.display = Some((display, stop));
    }

    async fn acquire(
        &self,
        cancel: &CancellationToken,
        native_cursor: bool,
    ) -> Result<Option<SemaphorePermit<'static>>, ToolOutcome> {
        let mut lease = self.lease.lock().await;
        let unavailable = || {
            failed(
                ToolFailureCode::ScopeUnavailable,
                "Unable to show the control indicator and stop shortcut. Computer Use stopped.",
            )
        };
        if let Some(active) = lease.as_ref() {
            if active.cursor.is_closed() {
                return Err(unavailable());
            }
            return Ok(None);
        }
        let permit = DESKTOP.try_acquire().map_err(|_| {
            failed(
                ToolFailureCode::Busy,
                "Another Optimal run is using the desktop.",
            )
        })?;
        let Some((display, stop)) = &self.display else {
            return Ok(Some(permit));
        };
        let (ready, shown) = oneshot::channel();
        let (tx, cursor) = watch::channel(None);
        display
            .try_send(ComputerControl {
                native_cursor,
                stop: stop.clone(),
                ready,
                cursor,
            })
            .map_err(|_| unavailable())?;
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(ToolOutcome::Interrupted {result:None}),
            _ = stop.cancelled() => return Err(ToolOutcome::Interrupted {result:None}),
            result = tokio::time::timeout(DISPLAY_TIMEOUT, shown) => {
                if !matches!(result, Ok(Ok(()))) || tx.is_closed() { return Err(unavailable()); }
            }
        }
        *lease = Some(ControlLease {
            cursor: tx,
            _permit: permit,
        });
        Ok(None)
    }

    pub(in crate::service) fn active(&self) -> bool {
        self.lease.try_lock().map_or(true, |guard| guard.is_some())
            || self.native.try_lock().map_or(true, |guard| guard.is_some())
            || self
                .observation
                .try_lock()
                .map_or(true, |guard| guard.is_some())
    }

    pub(super) fn validate(
        &self,
        call: &ValidatedCall,
        history: &[Message],
        bundled: bool,
    ) -> Result<(), ToolError> {
        let op = operation(call, self.vision)?;
        if let Operation::Open(app) = op
            && self.launch_requested(app)
        {
            return Err(ToolError::PreconditionFailed(ALREADY_REQUESTED));
        }
        if matches!(op, Operation::Act) {
            if bundled {
                let guard = self
                    .native
                    .try_lock()
                    .map_err(|_| ToolError::StaleObservation(STALE))?;
                return guard
                    .as_ref()
                    .ok_or(ToolError::StaleObservation(STALE))?
                    .validate(call, history);
            }
            let guard = self
                .observation
                .try_lock()
                .map_err(|_| ToolError::StaleObservation(STALE))?;
            let current = guard.as_ref().ok_or(ToolError::StaleObservation(STALE))?;
            if !current.accepts(&call.arguments()["arguments"])
                || !matches!(history.last().and_then(|m| m.content.last()),
                    Some(Content::ToolResult {call_id,result}) if call_id == &current.call_id && result["status"] == "success")
            {
                return Err(ToolError::StaleObservation(STALE));
            }
        }
        Ok(())
    }

    fn launch_requested(&self, app: &str) -> bool {
        self.launched
            .lock()
            .expect("desktop launches")
            .contains(&desktop_app::app_key(app))
    }

    async fn open_app(&self, app: &str, cancel: &CancellationToken) -> ToolOutcome {
        if self.launch_requested(app) {
            return failed(ToolFailureCode::Conflict, ALREADY_REQUESTED);
        }
        let name = app.to_owned();
        let token = cancel.clone();
        let result = tokio::task::spawn_blocking(move || desktop_app::open(&name, &token))
            .await
            .unwrap_or(Err(LaunchError::Unknown));
        if matches!(result, Ok(()) | Err(LaunchError::Unknown)) {
            self.launched
                .lock()
                .expect("desktop launches")
                .insert(desktop_app::app_key(app));
        }
        match result {
            Ok(()) => ToolOutcome::Success {
                result: json!({
                    "app":app, "launch_requested":true,
                    "text":"Launch requested. Inspect the app with get_app_state. If the window is still starting, observe again without relaunching."
                }),
            },
            Err(LaunchError::Cancelled) => ToolOutcome::Interrupted { result: None },
            Err(LaunchError::Unknown) => ToolOutcome::OutcomeUnknown,
            Err(LaunchError::TimedOut) => failed(
                ToolFailureCode::CommandTimeout,
                "App lookup timed out before launch.",
            ),
            Err(LaunchError::NotFound) => failed(
                ToolFailureCode::NotFound,
                "No installed app matched that display name. Check the app name.",
            ),
            Err(LaunchError::Ambiguous) => failed(
                ToolFailureCode::Conflict,
                "Multiple installed apps have this name. No app was opened.",
            ),
            Err(LaunchError::Unavailable) => failed(
                ToolFailureCode::ProgramUnavailable,
                "The system app launcher is unavailable.",
            ),
            Err(LaunchError::InvalidName) => ToolOutcome::Denied,
        }
    }

    pub(in crate::service) fn image(&self, id: &str) -> Option<String> {
        if let Some(session) = self.native.try_lock().ok()?.as_ref() {
            return session.image(id);
        }
        let guard = self.observation.try_lock().ok()?;
        let current = guard.as_ref()?;
        current
            .image
            .as_ref()
            .filter(|_| current.call_id == id)
            .cloned()
    }

    pub(in crate::service) async fn close(&self) -> bool {
        let mut native = self.native.lock().await;
        let mut guard = self.observation.lock().await;
        let _lease = self.lease.lock().await.take();
        if let Some(session) = native.take() {
            return session.close().await;
        }
        if let Some(previous) = guard.take() {
            return previous.connection.close().await;
        }
        true
    }

    pub(super) async fn execute(
        &self,
        server: &Server,
        tracker: Option<&RunEditTracker>,
        call: &ValidatedCall,
        params: Value,
        cancel: &CancellationToken,
    ) -> ToolOutcome {
        let Ok(op) = operation(call, self.vision) else {
            return ToolOutcome::Denied;
        };
        if matches!(server.endpoint, mcp::Endpoint::Bundled { .. }) {
            return self.execute_native(server, tracker, call, op, cancel).await;
        }
        let args = &call.arguments()["arguments"];
        let mut guard = self.observation.lock().await;
        if matches!(op, Operation::Act) {
            let Some(current) = guard.take() else {
                return failed(ToolFailureCode::RevisionMismatch, STALE);
            };
            let displayed = if !current.accepts(args) {
                false
            } else if let Some(lease) = self.lease.lock().await.as_ref() {
                lease.cursor.send(current.geometry.action(args)).is_ok()
            } else {
                self.display.is_none()
            };
            if !displayed {
                return if current.connection.close().await {
                    failed(ToolFailureCode::RevisionMismatch, STALE)
                } else {
                    transport::cleanup_error()
                };
            }
            return match transport::request(
                server,
                tracker,
                "tools/call",
                params,
                cancel,
                Exchange::Act(current.connection),
            )
            .await
            {
                Ok(result) => match mcp::dispatched_result(result) {
                    ToolOutcome::Success { result } => {
                        let text = result["text"].as_str()
                            .filter(|s| !s.is_empty() && s.len() <= MAX_ACTION_SUMMARY_BYTES && !s.contains(['\n','\r']))
                            .unwrap_or("Driver acknowledged the action. Inspect the window to verify its effect.");
                        let mut receipt = action_receipt(json!({"text":text}));
                        if result["verified"] == false {
                            receipt["verified"] = json!(false);
                            receipt["effect"] = json!("unverified");
                        }
                        ToolOutcome::Success { result: receipt }
                    }
                    outcome => outcome,
                },
                Err(outcome) => outcome,
            };
        }
        if let Some(previous) = guard.take()
            && !previous.connection.close().await
        {
            return transport::cleanup_error();
        }
        let permit = match self.acquire(cancel, false).await {
            Ok(permit) => permit,
            Err(outcome) => return outcome,
        };
        if let Operation::Open(app) = op {
            return self.open_app(app, cancel).await;
        }
        let mut retained = None;
        let exchange = if matches!(op, Operation::Observe) {
            Exchange::Observe(&mut retained)
        } else {
            Exchange::List
        };
        let result =
            match transport::request(server, tracker, "tools/call", params, cancel, exchange).await
            {
                Ok(result) => result,
                Err(outcome) => return outcome,
            };
        let requested = args["include_screenshot"] == true && self.vision;
        let geometry = if let Some(lease) = self.lease.lock().await.as_ref() {
            let geometry = Geometry::read(&result, args);
            lease.cursor.send_replace(geometry.target);
            geometry
        } else {
            Geometry::default()
        };
        let image = if requested { screenshot(&result) } else { None };
        let mut outcome = mcp::call_result(result);
        if let Some(connection) = retained {
            if let ToolOutcome::Success { result } = &mut outcome {
                if requested {
                    if image.is_some() {
                        result["screenshot"] = json!("Temporary window image attached");
                        result["omitted_blocks"] = json!(
                            result["omitted_blocks"]
                                .as_u64()
                                .unwrap_or_default()
                                .saturating_sub(1)
                        );
                    } else {
                        result["screenshot"] = json!(
                            "No valid PNG or JPEG available within 2 MiB. Use accessibility data."
                        );
                    }
                }
                *guard = Some(Observation {
                    connection,
                    _permit: permit,
                    geometry,
                    app: args["app"].as_str().unwrap_or_default().to_owned(),
                    window_id: args.get("window_id").cloned(),
                    call_id: call.id().to_owned(),
                    captured: Instant::now(),
                    image,
                    elements: args["include_ax"] != false,
                });
            } else if !connection.close().await {
                return transport::cleanup_error();
            }
        }
        outcome
    }
}

fn action_receipt(mut result: Value) -> Value {
    result["observation_consumed"] = json!(true);
    result["next_required"] = json!("get_app_state");
    result
}

const MAX_CAPTURE_BYTES: usize = 6 * 1024 * 1024;
const MAX_CAPTURE_PIXELS: u64 = 12_000_000;

fn compact_image(bytes: &[u8], width: u32, height: u32) -> Option<String> {
    if u64::from(width) * u64::from(height) > MAX_CAPTURE_PIXELS || width == 0 || height == 0 {
        return None;
    }
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(width);
    limits.max_image_height = Some(height);
    limits.max_alloc = Some(96 * 1024 * 1024);
    reader.limits(limits);
    let decoded = reader.decode().ok()?;
    if (decoded.width(), decoded.height()) != (width, height) {
        return None;
    }
    let rgb = decoded.into_rgb8();
    for quality in [80, 45, 20] {
        let mut compressed = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut compressed, quality)
            .encode_image(&rgb)
            .ok()?;
        if compressed.len() <= MAX_ATTACHED_IMAGE_BYTES {
            return Some(format!(
                "data:image/jpeg;base64,{}",
                STANDARD.encode(compressed)
            ));
        }
    }
    None
}

fn screenshot(result: &Value) -> Option<String> {
    let block = result["content"]
        .as_array()?
        .iter()
        .find(|b| b["type"] == "image")?;
    let mime = block["mimeType"].as_str()?;
    let encoded = block["data"].as_str()?;
    if !matches!(mime, "image/png" | "image/jpeg")
        || encoded.len() > 4 * MAX_CAPTURE_BYTES.div_ceil(3)
    {
        return None;
    }
    let bytes = STANDARD.decode(encoded).ok()?;
    if image_type(&bytes) != Some(mime) {
        return None;
    }
    if bytes.len() <= MAX_ATTACHED_IMAGE_BYTES {
        return Some(format!("data:{mime};base64,{encoded}"));
    }
    let body = &result["structuredContent"];
    compact_image(
        &bytes,
        u32::try_from(body["screenshot_width"].as_u64()?).ok()?,
        u32::try_from(body["screenshot_height"].as_u64()?).ok()?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(windows)]
    fn alternate_display_names_cannot_repeat_a_launch() {
        let controller = Controller::default();
        controller
            .launched
            .lock()
            .unwrap()
            .insert(desktop_app::app_key("Google Chrome"));
        assert!(controller.launch_requested("Chrome"));
        assert!(controller.launch_requested("GOOGLE CHROME"));
        assert!(!controller.launch_requested("Chrome Beta"));
        assert!(!controller.launch_requested("Brave"));
    }

    #[test]
    fn cursor_uses_only_the_observed_window_and_valid_coordinates() {
        let observed = json!({"content":[{"text":"App=Fixture (pid 43)\nWindow: Untitled.\n\t7 button Add Frame: {x: 12, y: 10, width: 24, height: 12}\n8 skip Frame: {x: 2147483647, y: 0, width: 12, height: 12}"}]});
        let map = Geometry::read(&observed, &json!({"window_id":"12"}));
        let click = map.action(&json!({"element_index":"7"})).unwrap();
        assert_eq!(
            click,
            CursorTarget {
                pid: 43,
                window: Some(12),
                position: Some((24, 16))
            }
        );
        assert_eq!(
            map.action(&json!({"x":9,"y":5})).unwrap().position,
            Some((9, 5))
        );
        assert!(
            map.action(&json!({"element_index":"8"}))
                .unwrap()
                .position
                .is_none()
        );
        assert!(Geometry::read(&Value::Null, &Value::Null).target.is_none());
    }

    #[test]
    fn oversized_capture_is_reencoded_without_changing_pixel_coordinates() {
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(64, 32)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        let mut bytes = bytes.into_inner();
        bytes.resize(MAX_ATTACHED_IMAGE_BYTES + 1, 0);
        let mut capture = json!({"structuredContent":{"screenshot_width":64,"screenshot_height":32},"content":[{"type":"image","mimeType":"image/png","data":STANDARD.encode(bytes)}]});
        let data = screenshot(&capture).unwrap();
        let jpeg = STANDARD
            .decode(data.strip_prefix("data:image/jpeg;base64,").unwrap())
            .unwrap();
        let decoded = image::load_from_memory(&jpeg).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (64, 32));
        capture["structuredContent"]["screenshot_height"] = json!(33);
        assert!(screenshot(&capture).is_none());
        assert!(compact_image(&jpeg, 4001, 3000).is_none());
    }

    #[test]
    fn computer_use_screenshot_limit_and_media_type() {
        for (size, mime, accepted) in [
            (MAX_ATTACHED_IMAGE_BYTES, "image/jpeg", true),
            (MAX_ATTACHED_IMAGE_BYTES + 1, "image/jpeg", false),
            (24, "image/png", false),
        ] {
            let mut bytes = vec![0; size];
            bytes[..3].copy_from_slice(&[255, 216, 255]);
            let block = json!({"type":"image","mimeType":mime,"data":STANDARD.encode(bytes)});
            assert_eq!(screenshot(&json!({"content":[block]})).is_some(), accepted);
        }
    }
}
