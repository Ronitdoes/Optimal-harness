use crate::{
    policy::{OriginPolicy, is_about_blank},
    profile::{CookieKey, Profile},
    protocol::{ENGINE_VERSION, EngineMsg, FrameFormat, HostMsg, PROTOCOL_VERSION, Tab},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use cef::rc::Rc as _;
use cef::{
    App, Browser, BrowserHost, BrowserProcessHandler, BrowserSettings, Callback, CefString, Client,
    CommandLine, DisplayHandler, Frame, ImplApp, ImplBrowser, ImplBrowserHost,
    ImplBrowserProcessHandler, ImplCommandLine, ImplDisplayHandler, ImplFrame, ImplJsdialogHandler,
    ImplLifeSpanHandler, ImplLoadHandler, ImplRenderHandler, ImplRequest, ImplRequestHandler,
    ImplResourceRequestHandler, JsdialogHandler, JsdialogType, LifeSpanHandler, LoadHandler,
    MouseButtonType, MouseEvent, PaintElementType, PopupFeatures, Rect, RenderHandler, Request,
    RequestHandler, ResourceRequestHandler, ReturnValue, ScreenInfo, Settings, WindowInfo,
    WindowOpenDisposition, WrapApp, WrapBrowserProcessHandler, WrapDisplayHandler,
    WrapJsdialogHandler, WrapLifeSpanHandler, WrapLoadHandler, WrapRenderHandler,
    WrapRequestHandler, WrapResourceRequestHandler, sys, wrap_app, wrap_browser_process_handler,
    wrap_display_handler, wrap_jsdialog_handler, wrap_life_span_handler, wrap_load_handler,
    wrap_render_handler, wrap_request_handler, wrap_resource_request_handler,
};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

const MAX_PAINT_DIMENSION: i32 = 4096;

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
pub struct Out(std::sync::mpsc::SyncSender<EngineMsg>);

impl Out {
    pub fn send(&self, msg: EngineMsg) {
        let _ = self.0.send(msg);
    }

    pub fn try_send_frame(&self, msg: EngineMsg) {
        let _ = self.0.try_send(msg);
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

struct ManagedTab {
    id: u64,
    browser: Browser,
    title: String,
    url: String,
    view: Arc<Mutex<ViewSize>>,
}

pub struct Runtime {
    profile: Profile,
    policy: Arc<SharedPolicy>,
    out: Out,
    tabs: BTreeMap<u64, ManagedTab>,
    active_tab: u64,
    next_tab_id: u64,
    visible: bool,
    view_size: (u32, u32, f32),
    #[cfg(target_os = "macos")]
    _loader: cef::library_loader::LibraryLoader,
}

impl Runtime {
    pub fn initialize(
        profile_dir: Option<&std::path::Path>,
        allow_persistent: bool,
        out_tx: std::sync::mpsc::SyncSender<EngineMsg>,
        windows_sandbox_info: *mut std::ffi::c_void,
    ) -> Self {
        let cookie_key = if cfg!(target_os = "macos") {
            Some(CookieKey::Mock)
        } else {
            None
        };
        let profile = Profile::open(profile_dir, allow_persistent, cookie_key);

        #[cfg(target_os = "macos")]
        let loader = {
            let exe = std::env::current_exe().expect("current_exe");
            let loader = cef::library_loader::LibraryLoader::new(&exe, false);
            assert!(loader.load(), "failed to load Chromium Embedded Framework");
            loader
        };

        let _ = cef::api_hash(sys::CEF_API_VERSION_LAST, 0);

        #[cfg(unix)]
        let exe_str = std::env::current_exe()
            .ok()
            .and_then(|p| p.into_os_string().into_string().ok())
            .unwrap_or_else(|| "optimal-browser-engine".into());
        #[cfg(unix)]
        let c_exe = std::ffi::CString::new(exe_str).unwrap();
        #[cfg(unix)]
        let argv = [c_exe.as_ptr()];
        #[cfg(unix)]
        let main_args = cef::MainArgs {
            argc: 1,
            argv: argv.as_ptr() as *mut *mut _,
        };
        #[cfg(windows)]
        let main_args = cef::args::Args::new().as_main_args().clone();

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

        let mut app = OptimalCefApp::new(helper_path);
        let settings = Settings {
            browser_subprocess_path: helper_path
                .as_deref()
                .map(CefString::from)
                .unwrap_or_default(),
            windowless_rendering_enabled: 1,
            external_message_pump: 1,
            no_sandbox: 0,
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

        let out = Out(out_tx);
        out.send(EngineMsg::Ready {
            protocol_version: PROTOCOL_VERSION,
            engine_version: ENGINE_VERSION,
            persistent_profile: profile.persistent,
        });

        Self {
            profile,
            policy: Arc::new(SharedPolicy {
                origin: Mutex::new(OriginPolicy::default()),
                manual: AtomicBool::new(true),
            }),
            out,
            tabs: BTreeMap::new(),
            active_tab: 0,
            next_tab_id: 1,
            visible: true,
            view_size: (1100, 800, 1.0),
            #[cfg(target_os = "macos")]
            _loader: loader,
        }
    }

    pub fn pump(&self) {
        cef::do_message_loop_work();
    }

    pub fn handle(&mut self, msg: HostMsg) -> bool {
        match msg {
            HostMsg::Hello { .. } => {}
            HostMsg::SetOriginPolicy {
                automatic,
                allowed_origins,
            } => {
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
                    host.ime_commit_text(Some(&CefString::from(text.as_str())), None, 0);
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
            HostMsg::TakeOver => self.policy.manual.store(true, Ordering::Release),
            HostMsg::Resume => self.policy.manual.store(false, Ordering::Release),
            HostMsg::Shutdown => {
                self.out.send(EngineMsg::Closed);
                return false;
            }
        }
        true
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
        let mut client =
            TabClient::new(tab_id, view.clone(), self.policy.clone(), self.out.clone());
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

impl Drop for Runtime {
    fn drop(&mut self) {
        for tab in self.tabs.values() {
            if let Some(host) = tab.browser.host() {
                host.close_browser(1);
            }
        }
        self.tabs.clear();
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
            cmd.append_switch(Some(&"use-mock-keychain".into()));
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
    }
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
            self.out.send(EngineMsg::PopupBlocked {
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
            self.out.send(EngineMsg::Notice {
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
                self.out.send(EngineMsg::Notice {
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
            let mut rgba = Vec::with_capacity(len);
            for chunk in bgra.chunks_exact(4) {
                rgba.extend_from_slice(&[chunk[2], chunk[1], chunk[0], chunk[3]]);
            }
            let mut encoded_png = Vec::new();
            let mut encoder = png::Encoder::new(&mut encoded_png, width as u32, height as u32);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            if let Ok(mut writer) = encoder.write_header()
                && writer.write_image_data(&rgba).is_ok()
            {
                self.out.try_send_frame(EngineMsg::Frame {
                    tab_id: self.tab_id,
                    width: width as u32,
                    height: height as u32,
                    format: FrameFormat::Png,
                    data_b64: STANDARD.encode(&encoded_png),
                });
            }
        }
    }
}

wrap_display_handler! {
    struct TabDisplayHandler {}
    impl DisplayHandler {}
}

wrap_load_handler! {
    struct TabLoadHandler {}
    impl LoadHandler {}
}

struct TabClient {
    life_span: LifeSpanHandler,
    jsdialog: JsdialogHandler,
    request: RequestHandler,
    render: RenderHandler,
    display: DisplayHandler,
    load: LoadHandler,
}

impl TabClient {
    fn new(tab_id: u64, view: Arc<Mutex<ViewSize>>, policy: Arc<SharedPolicy>, out: Out) -> Client {
        let state = Self {
            life_span: TabLifeSpanHandler::new(tab_id, out.clone()),
            jsdialog: TabDialogHandler::new(tab_id, out.clone()),
            request: TabRequestHandler::new(tab_id, policy, out.clone()),
            render: TabRenderHandler::new(tab_id, view, out),
            display: TabDisplayHandler::new(),
            load: TabLoadHandler::new(),
        };
        TabCefClient::new(state)
    }
}

cef::wrap_client! {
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
    }
}
