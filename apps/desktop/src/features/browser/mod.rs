mod cursor;
mod input;
mod render;

use crate::{app::Desktop, theme::*};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use gpui_kit::{
    Bounds, Context, Div, Entity, FocusHandle, Focusable, Image, ImageFormat, IntoElement,
    KeyDownEvent, MouseButton, ObjectFit, Pixels, Point, Render, RenderImage, ScrollEvent, Window,
    canvas,
    component::{
        Sizable,
        button::ButtonVariants,
        input::{Input, InputEvent, InputState},
    },
    div, img,
    prelude::*,
    px, rgb, rgba,
};
use optimal_workspace::browser::{Control, Panel, PanelState};
use std::{sync::Arc, time::Duration};

enum PaneEvent {
    Share,
    Restore,
    ClearData,
    InstallCef,
    Close,
    Hide,
    Stop,
    ControlChanged,
}

impl gpui_kit::EventEmitter<PaneEvent> for BrowserPane {}

pub(crate) struct BrowserPane {
    panel: Panel,
    state: PanelState,
    image: Option<Arc<RenderImage>>,
    focus: FocusHandle,
    address: Entity<InputState>,
    editing: Option<bool>,
    bounds: Option<Bounds<Pixels>>,
    scale: f32,
    pressed: bool,
    input_error: bool,
    visible: bool,
    cursor: cursor::CursorState,
    _updates: gpui_kit::Task<()>,
}

impl Desktop {
    fn browser_owner(&self) -> Option<Arc<optimal_workspace::browser::Browser>> {
        self.manual_browser.clone().or_else(|| {
            self.connection
                .0
                .service
                .conversation_browser(self.selected.as_ref()?)
        })
    }

    pub(crate) fn toggle_browser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.browser.is_some() {
            self.browser_hidden = !self.browser_hidden;
        } else if self.manual_browser.is_none()
            && !(self.transcript.activity.active && self.transcript.activity.browser)
        {
            let profile_dir = self.connection.0.service.browser_profile_dir();
            let channel = self.channel.clone();
            self.runtime.spawn(async move {
                let browser =
                    optimal_workspace::browser::Browser::open_manual_async(profile_dir).await;
                let state = browser.panel().state.borrow().clone();
                let outcome = if state.closed {
                    Err(state.notice.unwrap_or_else(|| {
                        "Could not open the browser. All four browser slots are in use by active runs."
                            .into()
                    }))
                } else {
                    Ok(browser)
                };
                let _ = channel
                    .send(crate::app::Update::ManualBrowserOpened(outcome))
                    .await;
            });
            return;
        } else {
            self.notice =
                Some("The browser is in another chat. Return to that chat to manage it.".into());
        }
        if !self.browser_hidden {
            self.right_pane = crate::app::RightPane::None;
            self.model_picker_open = false;
        } else {
            self.focus_prompt(window, cx);
        }
        cx.notify();
    }

    fn share_current_tab(
        &mut self,
        state: PanelState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.transcript.activity.active
            || self.prompt_locked()
            || self.plan_mode
            || self.has_pending_questions()
        {
            self.notice =
                Some("Give a tab to the agent from an idle chat outside Plan mode.".into());
            self.reveal_prompt(window, cx);
            return;
        }
        self.tab_selection = self
            .browser_owner()
            .and_then(|owner| owner.select_tab(&state));
        self.notice = self
            .tab_selection
            .is_none()
            .then(|| "Open an HTTP or HTTPS page before sharing this tab.".into());
        self.reveal_prompt(window, cx);
    }

    pub(crate) fn sync_browser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panel = self
            .selected
            .as_ref()
            .and_then(|key| self.connection.0.service.browser_panel(key))
            .filter(|panel| self.manual_browser.is_none() || panel.state.borrow().shared())
            .or_else(|| {
                self.manual_browser
                    .as_ref()
                    .map(|owner| owner.panel())
                    .filter(|panel| !panel.state.borrow().shared() || self.submitting)
            });
        let Some(panel) = panel else {
            self.browser = None;
            return;
        };
        if self
            .browser
            .as_ref()
            .is_some_and(|pane| pane.read(cx).panel.state.same_channel(&panel.state))
        {
            let visible = self.browser_open(cx);
            if let Some(pane) = self.browser.as_ref()
                && pane.read(cx).visible != visible
            {
                pane.update(cx, |this, _| {
                    this.visible = visible;
                    this.panel.send(&this.state, Control::Visible(visible));
                });
            }
            return;
        }
        let is_manual_panel = self
            .manual_browser
            .as_ref()
            .is_some_and(|owner| owner.panel().state.same_channel(&panel.state));
        if !is_manual_panel
            && let Some(owner) = self
                .selected
                .as_ref()
                .and_then(|key| self.connection.0.service.conversation_browser(key))
        {
            let (suspended, restoring) = {
                let state = panel.state.borrow();
                (state.suspended, state.restoring)
            };
            if suspended && !restoring {
                self.runtime.spawn(async move {
                    let _ = owner.restore().await;
                });
            } else {
                owner.touch();
            }
        }
        let pane = cx.new(|cx| BrowserPane::new(panel, window, cx));
        cx.subscribe_in(&pane, window, |this, pane, event, window, cx| {
            match event {
                PaneEvent::Share => this.share_current_tab(pane.read(cx).state.clone(), window, cx),
                PaneEvent::Restore => {
                    if let Some(owner) = this.browser_owner() {
                        this.runtime.spawn(async move {
                            let _ = owner.restore().await;
                        });
                    }
                }
                PaneEvent::ClearData => {
                    let profile_dir = this.connection.0.service.browser_profile_dir()
                        .filter(|_| !pane.read(cx).state.temporary_profile);
                    let browser = this.browser_owner();
                    this.manual_browser = None;
                    this.tab_selection = None;
                    this.notice = Some("Clearing browser profile data.".into());
                    if let Some(profile_dir) = profile_dir {
                        this.runtime.spawn(async move {
                            if let Some(browser) = browser {
                                browser.finish().await;
                            }
                            let _ = tokio::task::spawn_blocking(move || {
                                optimal_workspace::browser::clear_profile_data(&profile_dir)
                            })
                            .await;
                        });
                    } else if let Some(browser) = browser {
                        this.runtime.spawn(async move {
                            browser.finish().await;
                        });
                    }
                }
                PaneEvent::InstallCef => {
                    if let Some(data_dir) = this
                        .connection
                        .0
                        .service
                        .browser_profile_dir()
                        .and_then(|dir| dir.parent().map(std::path::Path::to_path_buf))
                    {
                        let manifest_url =
                            optimal_workspace::browser::sidecar_protocol::sidecar_manifest_url();
                        this.notice = Some("Downloading CEF browser engine…".into());
                        let channel = this.channel.clone();
                        this.runtime.spawn(async move {
                            let message = match optimal_workspace::browser::sidecar_install::download_and_install(
                                &manifest_url,
                                &data_dir,
                            )
                            .await
                            {
                                Ok(_) => "CEF browser engine installed. Reopen the browser to use it.".into(),
                                Err(error) => format!("Could not install CEF engine: {error}"),
                            };
                            let _ = channel.send(crate::app::Update::BrowserNotice(message)).await;
                        });
                    }
                }
                PaneEvent::Close => {
                    if let Some(browser) = this.browser_owner() {
                        this.manual_browser = None;
                        this.tab_selection = None;
                        this.runtime.spawn(async move {
                            browser.finish().await;
                        });
                    }
                }
                PaneEvent::Hide => this.browser_hidden = true,
                PaneEvent::Stop => this.stop(),
                PaneEvent::ControlChanged => {}
            }
            cx.notify();
        })
        .detach();
        self.browser = Some(pane);
        self.browser_hidden = false;
    }

    pub(crate) fn browser_independent(&self, cx: &gpui_kit::App) -> bool {
        self.browser
            .as_ref()
            .is_some_and(|pane| pane.read(cx).state.independent())
    }

    pub(crate) fn browser_manual(&self, cx: &gpui_kit::App) -> bool {
        self.browser
            .as_ref()
            .is_some_and(|pane| pane.read(cx).state.manual)
    }

    pub(crate) fn browser_ready(&self, cx: &gpui_kit::App) -> bool {
        self.browser
            .as_ref()
            .is_some_and(|pane| pane.read(cx).ready())
    }

    pub(crate) fn browser_open(&self, cx: &gpui_kit::App) -> bool {
        self.browser_ready(cx) && !self.browser_hidden
    }

    pub(crate) fn browser_preview(&self, cx: &gpui_kit::App) -> Option<Div> {
        self.browser
            .as_ref()
            .filter(|_| self.browser_open(cx))
            .map(|pane| {
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_hidden()
                    .rounded(px(SURFACE_RADIUS))
                    .child(pane.clone())
            })
    }
}

impl BrowserPane {
    fn ready(&self) -> bool {
        !self.state.tabs.is_empty() || self.state.shared() || self.state.independent()
    }

    fn new(panel: Panel, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = panel.state.borrow().clone();
        let initial_visible = !state.tabs.is_empty() || state.shared() || state.independent();
        let initial =
            state.independent() && !state.closed && state.tabs.iter().all(|t| t.url.is_empty());
        let address = cx.new(|cx| InputState::new(window, cx).placeholder("Enter a web address"));
        if initial {
            address.read(cx).focus_handle(cx).focus(window, cx);
        }
        cx.subscribe(&address, |this, input, event, cx| {
            if let InputEvent::PressEnter { .. } = event
                && let Some(new_tab) = this.editing.take()
            {
                let mut url = input.read(cx).value().trim().to_owned();
                if !url.is_empty() && !url.contains("://") {
                    let scheme = if matches!(
                        url.split([':', '/']).next(),
                        Some("localhost" | "127.0.0.1")
                    ) {
                        "http"
                    } else {
                        "https"
                    };
                    url = format!("{scheme}://{url}");
                }
                this.send(Control::Navigate { url, new_tab }, cx);
                cx.notify();
            }
            if matches!(event, InputEvent::Blur) && this.editing.take().is_some() {
                cx.notify();
            }
        })
        .detach();
        let mut updates = panel.state.clone();
        panel.send(&PanelState::default(), Control::Visible(initial_visible));
        updates.mark_changed();
        let renderer = cx.svg_renderer().clone();
        let task = cx.spawn(async move |this, cx| {
            let mut last: Option<Arc<str>> = None;
            let mut last_seq: Option<u64> = None;
            while updates.changed().await.is_ok() {
                let state = updates.borrow_and_update().clone();
                let (same, image) = if let Some(raw) = state.raw_frame.clone() {
                    let same = last_seq == Some(raw.seq);
                    last_seq = Some(raw.seq);
                    last = None;
                    let image = if !same {
                        let renderer = renderer.clone();
                        cx.background_executor()
                            .spawn(async move {
                                Image::from_bytes(ImageFormat::Bmp, raw.bytes.to_vec())
                                    .to_image_data(renderer)
                                    .ok()
                            })
                            .await
                    } else {
                        None
                    };
                    (same, image)
                } else {
                    last_seq = None;
                    let same = match (&state.frame, &last) {
                        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                        (None, None) => true,
                        _ => false,
                    };
                    last = state.frame.clone();
                    let image = if !same && let Some(frame) = state.frame.clone() {
                        let renderer = renderer.clone();
                        cx.background_executor()
                            .spawn(async move {
                                let bytes = STANDARD.decode(frame.as_bytes()).ok()?;
                                let format = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
                                    ImageFormat::Png
                                } else {
                                    ImageFormat::Jpeg
                                };
                                Image::from_bytes(format, bytes)
                                    .to_image_data(renderer)
                                    .ok()
                            })
                            .await
                    } else {
                        None
                    };
                    (same, image)
                };
                let closed = state.closed;
                if this
                    .update(cx, |this, cx| {
                        if !same {
                            if let Some(old) = this.image.take() {
                                cx.drop_image(old, None);
                            }
                            this.image = image;
                        }
                        if (this.state.active != 0 && state.active != this.state.active)
                            || !state.manual
                        {
                            this.editing = None;
                            this.pressed = false;
                        }
                        if let Some(cursor) = state.cursor.as_ref() {
                            this.cursor
                                .update(cursor, state.manual, std::time::Instant::now());
                        } else {
                            this.cursor.clear();
                        }
                        let was_ready = this.ready();
                        if this.state.closed != state.closed
                            || this.state.manual != state.manual
                            || this.state.shared() != state.shared()
                            || (!was_ready
                                && (!state.tabs.is_empty()
                                    || state.shared()
                                    || state.independent()))
                        {
                            cx.emit(PaneEvent::ControlChanged);
                        }
                        this.state = state;
                        cx.notify();
                    })
                    .is_err()
                    || closed
                {
                    break;
                }
                if !same {
                    cx.background_executor()
                        .timer(Duration::from_millis(24))
                        .await;
                }
            }
        });
        cx.on_release(|this, cx| {
            this.panel.send(&this.state, Control::Visible(false));
            if let Some(image) = this.image.take() {
                cx.drop_image(image, None);
            }
        })
        .detach();
        Self {
            panel,
            state,
            image: None,
            focus: cx.focus_handle(),
            address,
            editing: initial.then_some(false),
            bounds: None,
            scale: window.scale_factor(),
            pressed: false,
            input_error: false,
            visible: initial_visible,
            cursor: cursor::CursorState::default(),
            _updates: task,
        }
    }

    fn send(&mut self, command: Control, cx: &mut Context<Self>) {
        let failed = !self.panel.send(&self.state, command);
        if self.input_error != failed {
            self.input_error = failed;
            cx.notify();
        }
    }

    fn edit_address(&mut self, new_tab: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.editing = Some(new_tab);
        let value = if new_tab {
            String::new()
        } else {
            self.current_url().to_owned()
        };
        self.address
            .update(cx, |input, cx| input.set_value(value, window, cx));
        self.address.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    fn current_url(&self) -> &str {
        self.state
            .tabs
            .iter()
            .find(|t| t.id == self.state.active)
            .map(|t| t.url.as_str())
            .unwrap_or_default()
    }
}
