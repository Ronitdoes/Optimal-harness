use crate::{
    agent::{
        AgentState, build_observe_script, build_point_script, build_search_script, key_spec,
        next_nonce, wrap_eval_script,
    },
    policy::{OriginPolicy, is_about_blank},
    profile::{CookieKey, Profile},
    protocol::{
        AgentAction, AgentRequest, ENGINE_VERSION, EngineMsg, FrameFormat, HostMsg,
        MAX_FRAME_SLOTS, PROTOCOL_VERSION, Tab, write_top_down_bmp_slot,
    },
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use cef::rc::Rc as _;
use cef::{
    App, Browser, BrowserProcessHandler, BrowserSettings, Callback, CefString, Client, CommandLine,
    DisplayHandler, Frame, ImplApp, ImplBrowser, ImplBrowserHost, ImplBrowserProcessHandler,
    ImplClient, ImplCommandLine, ImplDisplayHandler, ImplFrame, ImplJsdialogCallback,
    ImplJsdialogHandler, ImplLifeSpanHandler, ImplListValue, ImplLoadHandler, ImplProcessMessage,
    ImplRenderHandler, ImplRenderProcessHandler, ImplRequest, ImplRequestHandler,
    ImplResourceRequestHandler, ImplV8Context, ImplV8Value, JsdialogHandler, JsdialogType,
    LifeSpanHandler, LoadHandler, MouseButtonType, MouseEvent, PaintElementType, PopupFeatures,
    ProcessId, ProcessMessage, Rect, RenderHandler, RenderProcessHandler, Request, RequestHandler,
    ResourceRequestHandler, ReturnValue, ScreenInfo, Settings, V8Context, WindowInfo,
    WindowOpenDisposition, WrapApp, WrapBrowserProcessHandler, WrapClient, WrapDisplayHandler,
    WrapJsdialogHandler, WrapLifeSpanHandler, WrapLoadHandler, WrapRenderHandler,
    WrapRenderProcessHandler, WrapRequestHandler, WrapResourceRequestHandler, sys, wrap_app,
    wrap_browser_process_handler, wrap_client, wrap_display_handler, wrap_jsdialog_handler,
    wrap_life_span_handler, wrap_load_handler, wrap_render_handler, wrap_render_process_handler,
    wrap_request_handler, wrap_resource_request_handler,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{Receiver, SyncSender},
    },
};

const MAX_PAINT_DIMENSION: i32 = 4096;
const AGENT_EVAL_MSG: &str = "optimal.agent_eval";
const AGENT_REPLY_MSG: &str = "optimal.agent_reply";

const STRIPPED_SWITCHES: &[&str] = &[
    "remote-debugging-port",
    "remote-debugging-pipe",
    "remote-debugging-io-pipes",
    "load-extension",
    "load-component-extension",
    "disable-extensions-except",
    "disable-web-security",
    "no-sandbox",
    "disable-gpu-sandbox",
    "enable-unsafe-swiftshader",
    "single-process",
    "in-process-gpu",
    "no-zygote",
    "allow-file-access-from-files",
    "user-data-dir",
    "ignore-certificate-errors",
    "enable-automation",
    "headless",
];

const DISABLED_FEATURES: &str = "MediaRouter,DialMediaRouteProvider,CastMediaRouteProvider,\
WebRtcHideLocalIpsWithMdns,AutofillServerCommunication,NetworkTimeServiceQuerying,\
SafeBrowsingHashPrefixRealTimeLookups,PasswordLeakDetection,AutofillEnableAccountWalletStorage,\
BrowsingTopics,Fledge,AdInterestGroupAPI,ConversionMeasurement,SharedStorageAPI,WebPayments,\
ServiceWorkerPaymentApps,TranslationAPI,LanguageDetectionAPI,OptimizationHints,\
OptimizationHintsFetching,Translate,FencedFrames";

#[derive(Clone)]
pub struct Out(Arc<Mutex<Option<std::sync::mpsc::SyncSender<EngineMsg>>>>);

impl Out {
    pub fn new(tx: std::sync::mpsc::SyncSender<EngineMsg>) -> Self {
        Self(Arc::new(Mutex::new(Some(tx))))
    }

    pub fn send(&self, msg: EngineMsg) {
        let tx = self.0.lock().unwrap().clone();
        if let Some(tx) = tx {
            let _ = tx.send(msg);
        }
    }

    pub fn try_send(&self, msg: EngineMsg) {
        let tx = self.0.lock().unwrap().clone();
        if let Some(tx) = tx {
            let _ = tx.try_send(msg);
        }
    }

    pub fn try_send_frame(&self, msg: EngineMsg) {
        self.try_send(msg);
    }

    pub fn close(&self) {
        self.0.lock().unwrap().take();
    }
}

pub struct SharedPolicy {
    pub origin: Mutex<OriginPolicy>,
    pub manual: AtomicBool,
}

pub struct ViewSize {
    pub width: u32,
    pub height: u32,
    pub scale: f32,
}

type LastFrame = Arc<Mutex<Option<(u32, u32, Vec<u8>)>>>;

#[derive(Default)]
struct TabUpdate {
    title: Option<String>,
    url: Option<String>,
}

type TabUpdates = Arc<Mutex<BTreeMap<u64, TabUpdate>>>;

struct ManagedTab {
    id: u64,
    browser: Browser,
    title: String,
    url: String,
    view: Arc<Mutex<ViewSize>>,
    last_bgra: LastFrame,
}

enum PendingKind {
    Observe { screenshot: bool },
    Point { action: AgentAction },
    Search,
}

struct PendingAgent {
    request_id: u64,
    nonce: String,
    tab_id: u64,
    kind: PendingKind,
}

struct AgentReply {
    tab_id: u64,
    request_id: u64,
    nonce: String,
    payload: String,
}

pub struct Runtime {
    profile: Profile,
    policy: Arc<SharedPolicy>,
    out: Out,
    frame_slot_dir: Option<PathBuf>,
    frame_seq: Arc<AtomicU64>,
    tabs: BTreeMap<u64, ManagedTab>,
    tab_updates: TabUpdates,
    active_tab: u64,
    next_tab_id: u64,
    visible: bool,
    view_size: (u32, u32, f32),
    agent: AgentState,
    pending_agent: Option<PendingAgent>,
    agent_reply_tx: SyncSender<AgentReply>,
    agent_reply_rx: Receiver<AgentReply>,
    #[cfg(target_os = "macos")]
    _loader: cef::library_loader::LibraryLoader,
}

pub fn subprocess_app() -> App {
    OptimalCefApp::new(None)
}

#[cfg(unix)]
fn unix_args() -> (Vec<std::ffi::CString>, Vec<*const std::ffi::c_char>) {
    use std::os::unix::ffi::OsStrExt;
    let c_args: Vec<std::ffi::CString> = std::env::args_os()
        .filter_map(|arg| std::ffi::CString::new(arg.as_bytes()).ok())
        .collect();
    let argv: Vec<*const std::ffi::c_char> = c_args.iter().map(|s| s.as_ptr()).collect();
    (c_args, argv)
}

pub fn run_helper(windows_sandbox_info: *mut std::ffi::c_void) -> i32 {
    #[cfg(target_os = "macos")]
    let _loader = {
        let exe = std::env::current_exe().expect("current_exe");
        let loader = cef::library_loader::LibraryLoader::new(&exe, false);
        if !loader.load() {
            return 1;
        }
        loader
    };
    let _ = cef::api_hash(sys::CEF_API_VERSION_LAST, 0);
    #[cfg(unix)]
    let (_c_args, argv) = unix_args();
    #[cfg(unix)]
    let main_args = cef::MainArgs {
        argc: argv.len() as i32,
        argv: argv.as_ptr() as *mut *mut _,
    };
    #[cfg(windows)]
    let main_args = cef::args::Args::new().as_main_args().clone();
    let mut app = subprocess_app();
    let exit_code = cef::execute_process(
        Some(&main_args),
        Some(&mut app),
        windows_sandbox_info.cast(),
    );
    exit_code.max(0)
}

impl Runtime {
    pub fn initialize(
        profile_dir: Option<&std::path::Path>,
        allow_persistent: bool,
        frame_slot_dir: Option<PathBuf>,
        out_tx: std::sync::mpsc::SyncSender<EngineMsg>,
        windows_sandbox_info: *mut std::ffi::c_void,
        main_args_override: Option<cef::MainArgs>,
    ) -> Self {
        let cookie_key = if cfg!(target_os = "macos") {
            let use_mock = std::env::var_os("OPTIMAL_BROWSER_MOCK_KEYCHAIN")
                .is_some_and(|v| v == "1")
                || !cfg!(feature = "macos-keychain");
            Some(if use_mock {
                CookieKey::Mock
            } else {
                CookieKey::Keychain
            })
        } else {
            None
        };
        let profile = Profile::open(profile_dir, allow_persistent, cookie_key);
        #[cfg(target_os = "linux")]
        let linux_sandbox = crate::linux_sandbox::probe();
        #[cfg(target_os = "linux")]
        eprintln!("{}", linux_sandbox.diagnostic_line());

        #[cfg(target_os = "macos")]
        let loader = {
            let exe = std::env::current_exe().expect("current_exe");
            let loader = cef::library_loader::LibraryLoader::new(&exe, false);
            assert!(loader.load(), "failed to load Chromium Embedded Framework");
            loader
        };

        let _ = cef::api_hash(sys::CEF_API_VERSION_LAST, 0);

        #[cfg(unix)]
        let (_c_args, argv) = unix_args();
        #[cfg(unix)]
        let main_args = {
            let _ = main_args_override;
            cef::MainArgs {
                argc: argv.len() as i32,
                argv: argv.as_ptr() as *mut *mut _,
            }
        };
        #[cfg(windows)]
        let main_args =
            main_args_override.unwrap_or_else(|| cef::args::Args::new().as_main_args().clone());

        #[cfg(target_os = "linux")]
        let helper_path = std::env::current_exe().ok().map(|exe| {
            exe.with_file_name(format!(
                "optimal-browser-engine-helper{}",
                std::env::consts::EXE_SUFFIX
            ))
            .to_string_lossy()
            .into_owned()
        });
        #[cfg(not(target_os = "linux"))]
        let helper_path: Option<String> = None;

        let mut app = OptimalCefApp::new(helper_path.clone());
        let settings = Settings {
            browser_subprocess_path: helper_path
                .as_deref()
                .map(CefString::from)
                .unwrap_or_default(),
            windowless_rendering_enabled: 1,
            external_message_pump: 1,
            #[cfg(target_os = "linux")]
            no_sandbox: i32::from(!linux_sandbox.is_enabled()),
            #[cfg(not(target_os = "linux"))]
            no_sandbox: i32::from(cfg!(windows) && windows_sandbox_info.is_null()),
            root_cache_path: CefString::from(profile.root.to_string_lossy().as_ref()),
            cache_path: CefString::from(profile.cache.to_string_lossy().as_ref()),
            persist_session_cookies: 1,
            log_severity: sys::cef_log_severity_t::LOGSEVERITY_WARNING.into(),
            log_file: CefString::from(profile.root.join("debug.log").to_string_lossy().as_ref()),
            #[cfg(target_os = "macos")]
            keychain_service_name: CefString::from("Optimal Browser Safe Storage"),
            #[cfg(target_os = "macos")]
            keychain_account_name: CefString::from("Optimal Browser"),
            ..Default::default()
        };

        let ok = cef::initialize(
            Some(&main_args),
            Some(&settings),
            Some(&mut app),
            windows_sandbox_info.cast(),
        );
        assert_eq!(ok, 1, "cef::initialize failed");

        let out = Out::new(out_tx);
        out.send(EngineMsg::Ready {
            protocol_version: PROTOCOL_VERSION,
            engine_version: ENGINE_VERSION,
            persistent_profile: profile.persistent,
        });

        let (agent_reply_tx, agent_reply_rx) = std::sync::mpsc::sync_channel(16);

        Self {
            profile,
            policy: Arc::new(SharedPolicy {
                origin: Mutex::new(OriginPolicy::default()),
                manual: AtomicBool::new(true),
            }),
            out,
            frame_slot_dir,
            frame_seq: Arc::new(AtomicU64::new(0)),
            tabs: BTreeMap::new(),
            tab_updates: Default::default(),
            active_tab: 0,
            next_tab_id: 1,
            visible: true,
            view_size: (1100, 800, 1.0),
            agent: AgentState::default(),
            pending_agent: None,
            agent_reply_tx,
            agent_reply_rx,
            #[cfg(target_os = "macos")]
            _loader: loader,
        }
    }

    pub fn pump(&mut self) {
        cef::do_message_loop_work();
        let updates = std::mem::take(&mut *self.tab_updates.lock().unwrap());
        let mut changed = false;
        for (id, update) in updates {
            let Some(tab) = self.tabs.get_mut(&id) else {
                continue;
            };
            if let Some(url) = update.url.filter(|url| *url != tab.url) {
                tab.url = url;
                if id == self.active_tab {
                    self.agent.invalidate();
                }
                changed = true;
            }
            if let Some(title) = update.title.filter(|title| *title != tab.title) {
                tab.title = title;
                changed = true;
            }
        }
        if changed {
            self.emit_tabs();
        }
        while let Ok(reply) = self.agent_reply_rx.try_recv() {
            self.finish_agent_reply(reply);
        }
    }

    pub fn handle(&mut self, msg: HostMsg) -> bool {
        match msg {
            HostMsg::Hello { .. } => {}
            HostMsg::SetOriginPolicy {
                automatic,
                allowed_origins,
            } => {
                if !automatic
                    && allowed_origins.is_empty()
                    && self.policy.manual.load(Ordering::Acquire)
                {
                    self.agent.end_run();
                }
                self.policy
                    .origin
                    .lock()
                    .unwrap()
                    .set(automatic, allowed_origins);
            }
            HostMsg::OpenTab { url } => self.open_tab(&url),
            HostMsg::SwitchTab { tab_id } => {
                if self.tabs.contains_key(&tab_id) {
                    self.active_tab = tab_id;
                    self.emit_tabs();
                }
            }
            HostMsg::CloseTab { tab_id } => {
                if let Some(tab) = self.tabs.remove(&tab_id) {
                    if let Some(host) = tab.browser.host() {
                        host.close_browser(1);
                    }
                    if self.active_tab == tab_id {
                        self.active_tab = self.tabs.keys().next().copied().unwrap_or(0);
                    }
                    self.emit_tabs();
                }
            }
            HostMsg::Navigate { tab_id, url } => {
                let manual = self.policy.manual.load(Ordering::Acquire);
                if !self
                    .policy
                    .origin
                    .lock()
                    .unwrap()
                    .permits_top_level(&url, manual)
                {
                    self.out.send(EngineMsg::Notice {
                        tab_id,
                        message: "Navigation blocked by origin policy.".into(),
                    });
                    return true;
                }
                if let Some(tab) = self.tabs.get_mut(&tab_id)
                    && let Some(frame) = tab.browser.main_frame()
                {
                    frame.load_url(Some(&CefString::from(url.as_str())));
                    tab.url = url;
                    self.emit_tabs();
                }
            }
            HostMsg::Back { tab_id } => {
                if let Some(tab) = self.tabs.get(&tab_id) {
                    tab.browser.go_back();
                }
            }
            HostMsg::Forward { tab_id } => {
                if let Some(tab) = self.tabs.get(&tab_id) {
                    tab.browser.go_forward();
                }
            }
            HostMsg::Reload { tab_id } => {
                if let Some(tab) = self.tabs.get(&tab_id) {
                    tab.browser.reload();
                }
            }
            HostMsg::Pointer {
                tab_id,
                x,
                y,
                pressed,
                ..
            } => {
                if let Some(tab) = self.tabs.get(&tab_id)
                    && let Some(host) = tab.browser.host()
                {
                    if pressed == Some(true) {
                        host.set_focus(1);
                    }
                    let event = MouseEvent {
                        x: x as i32,
                        y: y as i32,
                        modifiers: 0,
                    };
                    match pressed {
                        None => host.send_mouse_move_event(Some(&event), 0),
                        Some(down) => host.send_mouse_click_event(
                            Some(&event),
                            MouseButtonType::LEFT,
                            i32::from(!down),
                            1,
                        ),
                    }
                }
            }
            HostMsg::Scroll {
                tab_id,
                x,
                y,
                dx,
                dy,
            } => {
                if let Some(tab) = self.tabs.get(&tab_id)
                    && let Some(host) = tab.browser.host()
                {
                    let event = MouseEvent {
                        x: x as i32,
                        y: y as i32,
                        modifiers: 0,
                    };
                    host.send_mouse_wheel_event(Some(&event), dx as i32, dy as i32);
                }
            }
            HostMsg::Key {
                tab_id,
                key,
                text,
                modifiers,
            } => {
                if let Some(tab) = self.tabs.get(&tab_id)
                    && let Some(host) = tab.browser.host()
                {
                    let mut event = cef::KeyEvent {
                        modifiers: modifiers as u32,
                        ..Default::default()
                    };
                    if let Some(ch) = text.chars().next() {
                        event.character = ch as u16;
                        event.unmodified_character = ch as u16;
                        event.type_ = sys::cef_key_event_type_t::KEYEVENT_CHAR.into();
                        host.send_key_event(Some(&event));
                    } else if key == "enter" {
                        event.windows_key_code = 13;
                        event.type_ = sys::cef_key_event_type_t::KEYEVENT_RAWKEYDOWN.into();
                        host.send_key_event(Some(&event));
                        event.type_ = sys::cef_key_event_type_t::KEYEVENT_KEYUP.into();
                        host.send_key_event(Some(&event));
                    }
                }
            }
            HostMsg::Paste { tab_id, text } => {
                if let Some(tab) = self.tabs.get(&tab_id)
                    && let Some(host) = tab.browser.host()
                {
                    commit_text(&host, &text);
                }
            }
            HostMsg::Resize {
                width,
                height,
                scale,
            } => {
                self.view_size = (
                    width.clamp(320, 1920),
                    height.clamp(200, 1200),
                    scale.clamp(1.0, 3.0),
                );
                for tab in self.tabs.values() {
                    let mut view = tab.view.lock().unwrap();
                    view.width = self.view_size.0;
                    view.height = self.view_size.1;
                    view.scale = self.view_size.2;
                    drop(view);
                    if let Some(host) = tab.browser.host() {
                        host.was_resized();
                    }
                }
            }
            HostMsg::SetVisible { visible } => {
                self.visible = visible;
                for tab in self.tabs.values() {
                    if let Some(host) = tab.browser.host() {
                        host.was_hidden(i32::from(!visible));
                    }
                }
            }
            HostMsg::AgentStep {
                request_id,
                request,
            } => self.handle_agent_step(request_id, request),
            HostMsg::TakeOver => {
                self.policy.manual.store(true, Ordering::Release);
                self.agent.invalidate();
                self.pending_agent = None;
            }
            HostMsg::Resume => {
                self.policy.manual.store(false, Ordering::Release);
                self.agent.invalidate();
            }
            HostMsg::Shutdown => {
                self.out.send(EngineMsg::Closed);
                return false;
            }
        }
        true
    }

    fn send_agent_err(&self, request_id: u64, code: &str, message: &str) {
        self.out.send(EngineMsg::AgentStepResult {
            request_id,
            ok: false,
            result: Value::Null,
            error_code: Some(code.into()),
            error_message: Some(message.into()),
            screenshot_b64: None,
        });
    }

    fn emit_cursor(&self, tab_id: u64, x: f32, y: f32, action: &str) {
        let (vw, vh, _) = self.view_size;
        self.out.send(EngineMsg::Cursor {
            tab_id,
            x,
            y,
            viewport_w: vw.max(1) as f32,
            viewport_h: vh.max(1) as f32,
            action: action.into(),
        });
    }

    fn eval_agent_script(
        &mut self,
        tab_id: u64,
        request_id: u64,
        expression: &str,
        kind: PendingKind,
    ) {
        let Some(tab) = self.tabs.get(&tab_id) else {
            self.send_agent_err(request_id, "stale_observation", "No active tab.");
            return;
        };
        let Some(frame) = tab.browser.main_frame() else {
            self.send_agent_err(request_id, "stale_observation", "No main frame.");
            return;
        };
        let nonce = next_nonce(request_id);
        let script = wrap_eval_script(expression);
        let Some(mut msg) = cef::process_message_create(Some(&CefString::from(AGENT_EVAL_MSG)))
        else {
            self.send_agent_err(request_id, "stale_observation", "Could not dispatch step.");
            return;
        };
        let Some(list) = msg.argument_list() else {
            self.send_agent_err(request_id, "stale_observation", "Could not dispatch step.");
            return;
        };
        list.set_string(0, Some(&CefString::from(request_id.to_string().as_str())));
        list.set_string(1, Some(&CefString::from(nonce.as_str())));
        list.set_string(2, Some(&CefString::from(script.as_str())));
        self.pending_agent = Some(PendingAgent {
            request_id,
            nonce,
            tab_id,
            kind,
        });
        frame.send_process_message(sys::cef_process_id_t::PID_RENDERER.into(), Some(&mut msg));
    }

    fn handle_agent_step(&mut self, request_id: u64, request: AgentRequest) {
        if self.policy.manual.load(Ordering::Acquire) {
            self.send_agent_err(request_id, "stale_observation", "Manual control is active.");
            return;
        }
        if self.pending_agent.is_some() {
            self.send_agent_err(request_id, "busy", "Another browser step is pending.");
            return;
        }
        if let Err(msg) = self.agent.take_step() {
            self.send_agent_err(request_id, "limit_exceeded", msg);
            return;
        }
        match request {
            AgentRequest::Observe {
                offset,
                text_offset,
                screenshot,
            } => {
                let expr = build_observe_script(offset, text_offset);
                self.eval_agent_script(
                    self.active_tab,
                    request_id,
                    &expr,
                    PendingKind::Observe { screenshot },
                );
            }
            AgentRequest::Act { action } => {
                let origin_policy = self.policy.origin.lock().unwrap().clone();
                if let Err(code) = self.agent.validate_action(&action, &origin_policy, false) {
                    self.send_agent_err(request_id, code, code);
                    return;
                }
                match action {
                    AgentAction::Navigate { url } => {
                        if self.active_tab == 0 {
                            self.open_tab(&url);
                        } else if let Some(tab) = self.tabs.get_mut(&self.active_tab)
                            && let Some(frame) = tab.browser.main_frame()
                        {
                            frame.load_url(Some(&CefString::from(url.as_str())));
                            tab.url = url.clone();
                            self.emit_tabs();
                        }
                        self.agent.invalidate();
                        self.out.send(EngineMsg::AgentStepResult {
                            request_id,
                            ok: true,
                            result: json!({"navigated": url, "active_tab": self.active_tab}),
                            error_code: None,
                            error_message: None,
                            screenshot_b64: None,
                        });
                    }
                    AgentAction::NewTab { url } => {
                        self.open_tab(&url);
                        self.agent.invalidate();
                        self.out.send(EngineMsg::AgentStepResult {
                            request_id,
                            ok: true,
                            result: json!({"opened": url, "active_tab": self.active_tab}),
                            error_code: None,
                            error_message: None,
                            screenshot_b64: None,
                        });
                    }
                    AgentAction::SwitchTab { tab_id, .. } => {
                        if self.tabs.contains_key(&tab_id) {
                            self.active_tab = tab_id;
                            self.agent.invalidate();
                            self.emit_tabs();
                            self.out.send(EngineMsg::AgentStepResult {
                                request_id,
                                ok: true,
                                result: json!({"active_tab": self.active_tab}),
                                error_code: None,
                                error_message: None,
                                screenshot_b64: None,
                            });
                        } else {
                            self.send_agent_err(request_id, "stale_observation", "Tab not found.");
                        }
                    }
                    AgentAction::CloseTab { tab_id, .. } => {
                        if self.tabs.len() <= 1 {
                            self.send_agent_err(
                                request_id,
                                "limit_exceeded",
                                "Keep at least one tab open.",
                            );
                            return;
                        }
                        if let Some(tab) = self.tabs.remove(&tab_id) {
                            if let Some(host) = tab.browser.host() {
                                host.close_browser(1);
                            }
                            if self.active_tab == tab_id {
                                self.active_tab = self.tabs.keys().next().copied().unwrap_or(0);
                            }
                            self.agent.invalidate();
                            self.emit_tabs();
                            self.out.send(EngineMsg::AgentStepResult {
                                request_id,
                                ok: true,
                                result: json!({"closed": tab_id, "active_tab": self.active_tab}),
                                error_code: None,
                                error_message: None,
                                screenshot_b64: None,
                            });
                        } else {
                            self.send_agent_err(request_id, "stale_observation", "Tab not found.");
                        }
                    }
                    AgentAction::Back { .. } | AgentAction::Forward { .. } => {
                        if let Some(tab) = self.tabs.get(&self.active_tab) {
                            if matches!(action, AgentAction::Back { .. }) {
                                tab.browser.go_back();
                            } else {
                                tab.browser.go_forward();
                            }
                            self.agent.invalidate();
                            self.out.send(EngineMsg::AgentStepResult {
                                request_id,
                                ok: true,
                                result: json!({"active_tab": self.active_tab}),
                                error_code: None,
                                error_message: None,
                                screenshot_b64: None,
                            });
                        } else {
                            self.send_agent_err(request_id, "stale_observation", "No active tab.");
                        }
                    }
                    AgentAction::Scroll { direction, .. } => {
                        let tab_id = self.active_tab;
                        let (vw, vh, _) = self.view_size;
                        let x = (vw.max(1) as i32) / 2;
                        let y = (vh.max(1) as i32) / 2;
                        let dy = if direction == "down" { -520 } else { 520 };
                        self.emit_cursor(tab_id, x as f32, y as f32, "scroll");
                        if let Some(tab) = self.tabs.get(&tab_id)
                            && let Some(host) = tab.browser.host()
                        {
                            let event = MouseEvent { x, y, modifiers: 0 };
                            host.send_mouse_wheel_event(Some(&event), 0, dy);
                            self.out.send(EngineMsg::AgentStepResult {
                                request_id,
                                ok: true,
                                result: json!({"scrolled": direction}),
                                error_code: None,
                                error_message: None,
                                screenshot_b64: None,
                            });
                        } else {
                            self.send_agent_err(request_id, "stale_observation", "No active tab.");
                        }
                    }
                    AgentAction::WaitFor { text, .. } => {
                        let expr = build_search_script(&text);
                        self.eval_agent_script(
                            self.active_tab,
                            request_id,
                            &expr,
                            PendingKind::Search,
                        );
                    }
                    action @ (AgentAction::Click { .. }
                    | AgentAction::Hover { .. }
                    | AgentAction::Type { .. }
                    | AgentAction::PressKey { .. }) => {
                        let (index, kind) = match &action {
                            AgentAction::Click { r#ref, .. } => (*r#ref, "click"),
                            AgentAction::Hover { r#ref, .. } => (*r#ref, "hover"),
                            AgentAction::Type { r#ref, .. } => (*r#ref, "type"),
                            AgentAction::PressKey { r#ref, .. } => (*r#ref, "press_key"),
                            _ => unreachable!(),
                        };
                        let expr = build_point_script(index, kind);
                        self.eval_agent_script(
                            self.active_tab,
                            request_id,
                            &expr,
                            PendingKind::Point { action },
                        );
                    }
                }
            }
        }
    }

    fn finish_agent_reply(&mut self, reply: AgentReply) {
        let Some(pending) = self.pending_agent.take_if(|p| {
            p.request_id == reply.request_id && p.tab_id == reply.tab_id && p.nonce == reply.nonce
        }) else {
            return;
        };
        let Ok(value) = serde_json::from_str::<Value>(&reply.payload) else {
            self.send_agent_err(
                pending.request_id,
                "stale_observation",
                "Invalid page reply.",
            );
            return;
        };
        match pending.kind {
            PendingKind::Observe { screenshot } => {
                if !value.is_object() {
                    self.send_agent_err(
                        pending.request_id,
                        "stale_observation",
                        "Page observation unavailable.",
                    );
                    return;
                }
                let tabs_json = Value::Array(
                    self.tabs
                        .values()
                        .map(|tab| {
                            json!({
                                "tab_id": tab.id,
                                "title": tab.title,
                                "url": tab.url.chars().take(400).collect::<String>(),
                            })
                        })
                        .collect(),
                );
                let (snapshot, gate) =
                    self.agent
                        .finalize_observation(value, self.active_tab, tabs_json);
                if let Some(reason) = gate {
                    self.policy.manual.store(true, Ordering::Release);
                    self.out.send(EngineMsg::VerificationRequired {
                        tab_id: pending.tab_id,
                        reason: reason.into(),
                    });
                }
                let screenshot_b64 = if screenshot {
                    self.tabs
                        .get(&pending.tab_id)
                        .and_then(|tab| tab.last_bgra.lock().unwrap().clone())
                        .and_then(|(w, h, bgra)| encode_png_b64(w, h, &bgra))
                        .filter(|b64| self.agent.can_attach_screenshot(b64.len()))
                } else {
                    None
                };
                self.out.send(EngineMsg::AgentStepResult {
                    request_id: pending.request_id,
                    ok: true,
                    result: snapshot,
                    error_code: None,
                    error_message: None,
                    screenshot_b64,
                });
            }
            PendingKind::Search => {
                let found = value == Value::Bool(true);
                self.out.send(EngineMsg::AgentStepResult {
                    request_id: pending.request_id,
                    ok: found,
                    result: json!({"found": found}),
                    error_code: (!found).then(|| "timeout".into()),
                    error_message: (!found).then(|| "Text not found.".into()),
                    screenshot_b64: None,
                });
            }
            PendingKind::Point { action } => {
                if value["error"] == "blocked_target" {
                    self.send_agent_err(pending.request_id, "blocked_target", "Target blocked.");
                    return;
                }
                let (Some(x), Some(y)) = (value["x"].as_f64(), value["y"].as_f64()) else {
                    self.send_agent_err(
                        pending.request_id,
                        "stale_observation",
                        "Target moved or disappeared.",
                    );
                    return;
                };
                let Some(tab) = self.tabs.get(&pending.tab_id) else {
                    self.send_agent_err(pending.request_id, "stale_observation", "Tab closed.");
                    return;
                };
                let Some(host) = tab.browser.host() else {
                    self.send_agent_err(
                        pending.request_id,
                        "stale_observation",
                        "No browser host.",
                    );
                    return;
                };
                host.set_focus(1);
                match action {
                    AgentAction::Click { .. } => {
                        self.emit_cursor(pending.tab_id, x as f32, y as f32, "click");
                        let event = MouseEvent {
                            x: x as i32,
                            y: y as i32,
                            modifiers: 0,
                        };
                        host.send_mouse_move_event(Some(&event), 0);
                        host.send_mouse_click_event(Some(&event), MouseButtonType::LEFT, 0, 1);
                        host.send_mouse_click_event(Some(&event), MouseButtonType::LEFT, 1, 1);
                    }
                    AgentAction::Hover { .. } => {
                        self.emit_cursor(pending.tab_id, x as f32, y as f32, "hover");
                        let event = MouseEvent {
                            x: x as i32,
                            y: y as i32,
                            modifiers: 0,
                        };
                        host.send_mouse_move_event(Some(&event), 0);
                    }
                    AgentAction::Type { text, .. } => {
                        self.emit_cursor(pending.tab_id, x as f32, y as f32, "type");
                        commit_text(&host, &text);
                    }
                    AgentAction::PressKey { key, .. } => {
                        let Some(spec) = key_spec(&key) else {
                            self.send_agent_err(
                                pending.request_id,
                                "blocked_target",
                                "Unsupported key.",
                            );
                            return;
                        };
                        self.emit_cursor(pending.tab_id, x as f32, y as f32, "key");
                        let mut event = cef::KeyEvent {
                            windows_key_code: spec.vk,
                            type_: sys::cef_key_event_type_t::KEYEVENT_RAWKEYDOWN.into(),
                            ..Default::default()
                        };
                        host.send_key_event(Some(&event));
                        if let Some(ch) = spec.ch {
                            event.character = ch as u16;
                            event.unmodified_character = ch as u16;
                            event.type_ = sys::cef_key_event_type_t::KEYEVENT_CHAR.into();
                            host.send_key_event(Some(&event));
                        }
                        event.type_ = sys::cef_key_event_type_t::KEYEVENT_KEYUP.into();
                        host.send_key_event(Some(&event));
                    }
                    _ => {}
                }
                self.agent.invalidate();
                self.out.send(EngineMsg::AgentStepResult {
                    request_id: pending.request_id,
                    ok: true,
                    result: json!({"acted": true}),
                    error_code: None,
                    error_message: None,
                    screenshot_b64: None,
                });
            }
        }
    }

    fn open_tab(&mut self, url: &str) {
        let manual = self.policy.manual.load(Ordering::Acquire);
        if !self
            .policy
            .origin
            .lock()
            .unwrap()
            .permits_top_level(url, manual)
        {
            self.out.send(EngineMsg::Notice {
                tab_id: self.active_tab,
                message: "Navigation blocked by origin policy.".into(),
            });
            return;
        }
        let tab_id = self.next_tab_id;
        self.next_tab_id += 1;
        let view = Arc::new(Mutex::new(ViewSize {
            width: self.view_size.0,
            height: self.view_size.1,
            scale: self.view_size.2,
        }));
        let last_bgra = Arc::new(Mutex::new(None));
        let mut client = TabClient::new(
            tab_id,
            self.tab_updates.clone(),
            view.clone(),
            last_bgra.clone(),
            self.frame_slot_dir.clone(),
            self.frame_seq.clone(),
            self.policy.clone(),
            self.out.clone(),
            self.agent_reply_tx.clone(),
        );
        let window_info = WindowInfo {
            windowless_rendering_enabled: 1,
            ..Default::default()
        };
        let settings = BrowserSettings::default();
        let target = CefString::from(url);
        if let Some(browser) = cef::browser_host_create_browser_sync(
            Some(&window_info),
            Some(&mut client),
            Some(&target),
            Some(&settings),
            None,
            None,
        ) {
            if let Some(host) = browser.host() {
                host.was_hidden(i32::from(!self.visible));
            }
            self.tabs.insert(
                tab_id,
                ManagedTab {
                    id: tab_id,
                    browser,
                    title: String::new(),
                    url: url.to_owned(),
                    view,
                    last_bgra,
                },
            );
            self.active_tab = tab_id;
            self.emit_tabs();
        }
    }

    fn emit_tabs(&self) {
        let tabs = self
            .tabs
            .values()
            .map(|tab| Tab {
                id: tab.id,
                title: tab.title.clone(),
                url: tab.url.clone(),
            })
            .collect();
        self.out.send(EngineMsg::TabsChanged {
            active_tab: self.active_tab,
            tabs,
        });
    }
}

fn commit_text(host: &impl ImplBrowserHost, text: &str) {
    let selection = cef::Range {
        from: u32::MAX,
        to: u32::MAX,
    };
    host.ime_commit_text(Some(&CefString::from(text)), Some(&selection), 0);
}

impl Drop for Runtime {
    fn drop(&mut self) {
        for tab in self.tabs.values() {
            if let Some(host) = tab.browser.host() {
                host.close_browser(1);
            }
        }
        self.tabs.clear();
        for _ in 0..20 {
            cef::do_message_loop_work();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        self.out.close();
        cef::shutdown();
        let _ = self.profile.persistent;
    }
}

wrap_app! {
    struct OptimalCefApp {
        browser_subprocess_path: Option<String>,
    }
    impl App {
        fn on_before_command_line_processing(
            &self,
            process_type: Option<&cef::CefStringUtf16>,
            command_line: Option<&mut CommandLine>,
        ) {
            let Some(cmd) = command_line else { return };
            let is_browser = process_type.is_none_or(|p| p.to_string().is_empty());
            if is_browser {
                for switch in STRIPPED_SWITCHES {
                    cmd.remove_switch(Some(&(*switch).into()));
                }
                if let Some(helper) = &self.browser_subprocess_path {
                    cmd.append_switch_with_value(
                        Some(&"browser-subprocess-path".into()),
                        Some(&helper.as_str().into()),
                    );
                }
            }
            cmd.append_switch(Some(&"disable-extensions".into()));
            cmd.append_switch(Some(&"disable-component-extensions-with-background-pages".into()));
            cmd.append_switch(Some(&"disable-component-update".into()));
            cmd.append_switch(Some(&"disable-background-networking".into()));
            cmd.append_switch(Some(&"disable-sync".into()));
            cmd.append_switch(Some(&"disable-popup-blocking".into()));
            cmd.append_switch(Some(&"no-startup-window".into()));
            cmd.append_switch(Some(&"noerrdialogs".into()));
            cmd.append_switch(Some(&"hide-crash-restore-bubble".into()));
            #[cfg(target_os = "macos")]
            if std::env::var_os("OPTIMAL_BROWSER_MOCK_KEYCHAIN").is_some_and(|v| v == "1")
                || !cfg!(feature = "macos-keychain")
            {
                cmd.append_switch(Some(&"use-mock-keychain".into()));
            }
            #[cfg(target_os = "linux")]
            if !crate::linux_sandbox::probe().is_enabled() {
                cmd.append_switch(Some(&"no-sandbox".into()));
            }
            #[cfg(target_os = "linux")]
            cmd.append_switch_with_value(Some(&"password-store".into()), Some(&"basic".into()));
            cmd.append_switch_with_value(
                Some(&"disable-features".into()),
                Some(&DISABLED_FEATURES.into()),
            );
            cmd.append_switch_with_value(
                Some(&"force-webrtc-ip-handling-policy".into()),
                Some(&"disable_non_proxied_udp".into()),
            );
        }

        fn browser_process_handler(&self) -> Option<BrowserProcessHandler> {
            Some(OptimalProcessHandler::new())
        }

        fn render_process_handler(&self) -> Option<RenderProcessHandler> {
            Some(OptimalRenderProcessHandler::new())
        }
    }
}

wrap_render_process_handler! {
    struct OptimalRenderProcessHandler {}
    impl RenderProcessHandler {
        fn on_process_message_received(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            source_process: ProcessId,
            message: Option<&mut ProcessMessage>,
        ) -> ::std::os::raw::c_int {
            if source_process != ProcessId::from(sys::cef_process_id_t::PID_BROWSER) {
                return 0;
            }
            let (Some(frame), Some(msg)) = (frame, message) else {
                return 0;
            };
            if frame.is_main() == 0 {
                return 0;
            }
            let name = CefString::from(&msg.name()).to_string();
            if name != AGENT_EVAL_MSG {
                return 0;
            }
            let Some(args) = msg.argument_list() else {
                return 1;
            };
            if args.size() < 3 {
                return 1;
            }
            let request_id = CefString::from(&args.string(0)).to_string();
            let nonce = CefString::from(&args.string(1)).to_string();
            let script = CefString::from(&args.string(2)).to_string();
            let payload = eval_in_frame(frame, &script);
            if let Some(mut reply) =
                cef::process_message_create(Some(&CefString::from(AGENT_REPLY_MSG)))
                && let Some(list) = reply.argument_list()
            {
                list.set_string(0, Some(&CefString::from(request_id.as_str())));
                list.set_string(1, Some(&CefString::from(nonce.as_str())));
                list.set_string(2, Some(&CefString::from(payload.as_str())));
                frame.send_process_message(
                    sys::cef_process_id_t::PID_BROWSER.into(),
                    Some(&mut reply),
                );
            }
            1
        }
    }
}

fn eval_in_frame(frame: &mut Frame, script: &str) -> String {
    let Some(ctx): Option<V8Context> = frame.v8_context() else {
        return "{\"error\":\"no_context\"}".to_owned();
    };
    if ctx.enter() == 0 {
        return "{\"error\":\"context_enter_failed\"}".to_owned();
    }
    let code = CefString::from(script);
    let url = CefString::from("optimal-agent-eval.js");
    let mut retval = None;
    let mut exception = None;
    let ok = ctx.eval(
        Some(&code),
        Some(&url),
        1,
        Some(&mut retval),
        Some(&mut exception),
    );
    let payload = if ok != 0
        && exception.is_none()
        && let Some(val) = retval
        && val.is_string() != 0
    {
        CefString::from(&val.string_value()).to_string()
    } else {
        "{\"error\":\"script_error\"}".to_owned()
    };
    let _ = ctx.exit();
    payload
}

fn encode_png_b64(width: u32, height: u32, bgra: &[u8]) -> Option<String> {
    let mut rgba = Vec::with_capacity(bgra.len());
    for chunk in bgra.chunks_exact(4) {
        rgba.extend_from_slice(&[chunk[2], chunk[1], chunk[0], chunk[3]]);
    }
    let mut encoded_png = Vec::new();
    let encoded = {
        let mut encoder = png::Encoder::new(&mut encoded_png, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder
            .write_header()
            .and_then(|mut writer| writer.write_image_data(&rgba))
            .is_ok()
    };
    encoded.then(|| STANDARD.encode(&encoded_png))
}

wrap_browser_process_handler! {
    struct OptimalProcessHandler {}
    impl BrowserProcessHandler {}
}

wrap_life_span_handler! {
    struct TabLifeSpanHandler {
        tab_id: u64,
        out: Out,
    }
    impl LifeSpanHandler {
        fn on_before_popup(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _popup_id: ::std::os::raw::c_int,
            target_url: Option<&cef::CefStringUtf16>,
            _target_frame_name: Option<&cef::CefStringUtf16>,
            _target_disposition: WindowOpenDisposition,
            user_gesture: ::std::os::raw::c_int,
            _popup_features: Option<&PopupFeatures>,
            _window_info: Option<&mut WindowInfo>,
            _client: Option<&mut Option<Client>>,
            _settings: Option<&mut BrowserSettings>,
            _extra_info: Option<&mut Option<cef::DictionaryValue>>,
            _no_javascript_access: Option<&mut ::std::os::raw::c_int>,
        ) -> ::std::os::raw::c_int {
            let url = target_url
                .map(|raw| raw.to_string())
                .unwrap_or_default();
            self.out.try_send(EngineMsg::PopupBlocked {
                tab_id: self.tab_id,
                url,
                user_gesture: user_gesture != 0,
            });
            1
        }
    }
}

wrap_jsdialog_handler! {
    struct TabDialogHandler {
        tab_id: u64,
        out: Out,
    }
    impl JsdialogHandler {
        fn on_jsdialog(
            &self,
            _browser: Option<&mut Browser>,
            _origin_url: Option<&cef::CefStringUtf16>,
            _dialog_type: JsdialogType,
            _message_text: Option<&cef::CefStringUtf16>,
            _default_prompt_text: Option<&cef::CefStringUtf16>,
            callback: Option<&mut cef::JsdialogCallback>,
            suppress_message: Option<&mut ::std::os::raw::c_int>,
        ) -> ::std::os::raw::c_int {
            if let Some(suppress) = suppress_message {
                *suppress = 1;
            }
            if let Some(cb) = callback {
                cb.cont(0, None);
            }
            self.out.try_send(EngineMsg::Notice {
                tab_id: self.tab_id,
                message: "Dialog dismissed".into(),
            });
            1
        }
    }
}

wrap_resource_request_handler! {
    struct TabResourceHandler {
        policy: Arc<SharedPolicy>,
    }
    impl ResourceRequestHandler {
        fn on_before_resource_load(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            _callback: Option<&mut Callback>,
        ) -> ReturnValue {
            let url = request
                .map(|req| CefString::from(&req.url()).to_string())
                .unwrap_or_default();
            if self.policy.origin.lock().unwrap().permits_subresource(&url) {
                ReturnValue::CONTINUE
            } else {
                ReturnValue::CANCEL
            }
        }
    }
}

wrap_request_handler! {
    struct TabRequestHandler {
        tab_id: u64,
        policy: Arc<SharedPolicy>,
        out: Out,
    }
    impl RequestHandler {
        fn on_before_browse(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            _user_gesture: ::std::os::raw::c_int,
            _is_redirect: ::std::os::raw::c_int,
        ) -> ::std::os::raw::c_int {
            let url = request
                .map(|req| CefString::from(&req.url()).to_string())
                .unwrap_or_default();
            let is_main = frame.as_deref().is_none_or(|f| f.is_main() == 1);
            let manual = self.policy.manual.load(Ordering::Acquire);
            let allowed = if is_main {
                is_about_blank(&url)
                    || self
                        .policy
                        .origin
                        .lock()
                        .unwrap()
                        .permits_top_level(&url, manual)
            } else {
                self.policy.origin.lock().unwrap().permits_subframe(&url)
            };
            if !allowed {
                self.out.try_send(EngineMsg::Notice {
                    tab_id: self.tab_id,
                    message: "Navigation blocked by origin policy.".into(),
                });
            }
            i32::from(!allowed)
        }

        fn resource_request_handler(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _request: Option<&mut Request>,
            _is_navigation: ::std::os::raw::c_int,
            _is_download: ::std::os::raw::c_int,
            _request_initiator: Option<&cef::CefStringUtf16>,
            _disable_default_handling: Option<&mut ::std::os::raw::c_int>,
        ) -> Option<ResourceRequestHandler> {
            Some(TabResourceHandler::new(self.policy.clone()))
        }
    }
}

wrap_render_handler! {
    struct TabRenderHandler {
        tab_id: u64,
        view: Arc<Mutex<ViewSize>>,
        last_bgra: LastFrame,
        frame_slot_dir: Option<PathBuf>,
        frame_seq: Arc<AtomicU64>,
        out: Out,
    }
    impl RenderHandler {
        fn view_rect(&self, _browser: Option<&mut Browser>, rect: Option<&mut Rect>) {
            let Some(rect) = rect else { return };
            let view = self.view.lock().unwrap();
            rect.x = 0;
            rect.y = 0;
            rect.width = view.width as i32;
            rect.height = view.height as i32;
        }

        fn screen_info(&self, _browser: Option<&mut Browser>, info: Option<&mut ScreenInfo>) -> i32 {
            let Some(info) = info else { return 0 };
            let view = self.view.lock().unwrap();
            info.device_scale_factor = view.scale;
            info.depth = 32;
            info.depth_per_component = 8;
            info.is_monochrome = 0;
            1
        }

        fn on_paint(
            &self,
            _browser: Option<&mut Browser>,
            kind: PaintElementType,
            _dirty_rects: Option<&[Rect]>,
            buffer: *const u8,
            width: ::std::os::raw::c_int,
            height: ::std::os::raw::c_int,
        ) {
            if kind != PaintElementType::VIEW
                || buffer.is_null()
                || width <= 0
                || height <= 0
                || width > MAX_PAINT_DIMENSION
                || height > MAX_PAINT_DIMENSION
            {
                return;
            }
            let (w, h) = (width as usize, height as usize);
            let Some(len) = w.checked_mul(h).and_then(|px| px.checked_mul(4)) else {
                return;
            };
            let bgra = unsafe { std::slice::from_raw_parts(buffer, len) };
            *self.last_bgra.lock().unwrap() = Some((width as u32, height as u32, bgra.to_vec()));
            if let Some(dir) = &self.frame_slot_dir {
                let seq = self.frame_seq.fetch_add(1, Ordering::Relaxed) + 1;
                let slot = (seq % u64::from(MAX_FRAME_SLOTS)) as u8;
                if let Ok(byte_len) =
                    write_top_down_bmp_slot(dir, slot, width as u32, height as u32, bgra)
                {
                    self.out.try_send_frame(EngineMsg::FrameSlot {
                        tab_id: self.tab_id,
                        slot,
                        seq,
                        width: width as u32,
                        height: height as u32,
                        format: FrameFormat::Bgra8Premul,
                        byte_len,
                    });
                    return;
                }
            }
            if let Some(data_b64) = encode_png_b64(width as u32, height as u32, bgra) {
                self.out.try_send_frame(EngineMsg::Frame {
                    tab_id: self.tab_id,
                    width: width as u32,
                    height: height as u32,
                    format: FrameFormat::Png,
                    data_b64,
                });
            }
        }
    }
}

wrap_display_handler! {
    struct TabDisplayHandler {
        tab_id: u64,
        updates: TabUpdates,
    }
    impl DisplayHandler {
        fn on_address_change(&self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>, url: Option<&CefString>) {
            if frame.is_some_and(|frame| frame.is_main() == 1)
                && let Some(url) = url
            {
                self.updates.lock().unwrap().entry(self.tab_id).or_default().url = Some(url.to_string());
            }
        }

        fn on_title_change(&self, _browser: Option<&mut Browser>, title: Option<&CefString>) {
            let title = title.map(|s| s.to_string().chars().take(400).collect()).unwrap_or_default();
            self.updates.lock().unwrap().entry(self.tab_id).or_default().title = Some(title);
        }
    }
}

wrap_load_handler! {
    struct TabLoadHandler {}
    impl LoadHandler {}
}

#[derive(Clone)]
struct TabClient {
    tab_id: u64,
    agent_reply_tx: SyncSender<AgentReply>,
    life_span: LifeSpanHandler,
    jsdialog: JsdialogHandler,
    request: RequestHandler,
    render: RenderHandler,
    display: DisplayHandler,
    load: LoadHandler,
}

impl TabClient {
    #[allow(clippy::too_many_arguments)]
    fn new(
        tab_id: u64,
        updates: TabUpdates,
        view: Arc<Mutex<ViewSize>>,
        last_bgra: LastFrame,
        frame_slot_dir: Option<PathBuf>,
        frame_seq: Arc<AtomicU64>,
        policy: Arc<SharedPolicy>,
        out: Out,
        agent_reply_tx: SyncSender<AgentReply>,
    ) -> Client {
        let state = Self {
            tab_id,
            agent_reply_tx,
            life_span: TabLifeSpanHandler::new(tab_id, out.clone()),
            jsdialog: TabDialogHandler::new(tab_id, out.clone()),
            request: TabRequestHandler::new(tab_id, policy, out.clone()),
            render: TabRenderHandler::new(tab_id, view, last_bgra, frame_slot_dir, frame_seq, out),
            display: TabDisplayHandler::new(tab_id, updates),
            load: TabLoadHandler::new(),
        };
        TabCefClient::new(state)
    }
}

wrap_client! {
    struct TabCefClient {
        inner: TabClient,
    }
    impl Client {
        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(self.inner.life_span.clone())
        }
        fn jsdialog_handler(&self) -> Option<JsdialogHandler> {
            Some(self.inner.jsdialog.clone())
        }
        fn request_handler(&self) -> Option<RequestHandler> {
            Some(self.inner.request.clone())
        }
        fn render_handler(&self) -> Option<RenderHandler> {
            Some(self.inner.render.clone())
        }
        fn display_handler(&self) -> Option<DisplayHandler> {
            Some(self.inner.display.clone())
        }
        fn load_handler(&self) -> Option<LoadHandler> {
            Some(self.inner.load.clone())
        }
        fn on_process_message_received(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            source_process: ProcessId,
            message: Option<&mut ProcessMessage>,
        ) -> ::std::os::raw::c_int {
            if source_process != ProcessId::from(sys::cef_process_id_t::PID_RENDERER) {
                return 0;
            }
            let (Some(frame), Some(msg)) = (frame, message) else {
                return 0;
            };
            if frame.is_main() == 0 {
                return 0;
            }
            let name = CefString::from(&msg.name()).to_string();
            if name != AGENT_REPLY_MSG {
                return 0;
            }
            if let Some(args) = msg.argument_list()
                && args.size() >= 3
            {
                let request_id = CefString::from(&args.string(0))
                    .to_string()
                    .parse::<u64>()
                    .unwrap_or(0);
                let nonce = CefString::from(&args.string(1)).to_string();
                let payload = CefString::from(&args.string(2)).to_string();
                if request_id > 0 && nonce.len() == 32 && payload.len() <= 512 * 1024 {
                    let _ = self.inner.agent_reply_tx.try_send(AgentReply {
                        tab_id: self.inner.tab_id,
                        request_id,
                        nonce,
                        payload,
                    });
                }
            }
            1
        }
    }
}
