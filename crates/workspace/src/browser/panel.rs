use super::*;
use std::sync::Weak;
use tokio::sync::watch;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CursorAction {
    #[default]
    Move,
    Click,
    Hover,
    Type,
    Key,
    Scroll,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AgentCursor {
    pub x: f32,
    pub y: f32,
    pub viewport_w: f32,
    pub viewport_h: f32,
    pub seq: u64,
    pub click_seq: u64,
    pub scroll_seq: u64,
    pub action: CursorAction,
}

#[derive(Clone)]
pub struct RawFrame {
    pub width: u32,
    pub height: u32,
    pub seq: u64,
    pub bytes: Arc<[u8]>,
}

#[derive(Clone, Default)]
pub struct PanelState {
    pub temporary_profile: bool,
    pub standalone: bool,
    pub(super) grant: Option<u64>,
    pub shared_tabs: Vec<u64>,
    pub(super) retained: Arc<std::collections::BTreeMap<u64, String>>,
    pub tabs: Vec<TabInfo>,
    pub active: u64,
    pub manual: bool,
    pub suspended: bool,
    pub restoring: bool,
    pub closed: bool,
    pub engine: Option<&'static str>,
    pub frame: Option<Arc<str>>,
    pub raw_frame: Option<RawFrame>,
    pub cursor: Option<AgentCursor>,
    pub verification_required: Option<String>,
    pub popup_blocked: Option<String>,
    pub notice: Option<String>,
    pub(super) generation: u64,
}

impl PanelState {
    pub fn shared(&self) -> bool {
        self.grant.is_some()
    }
    pub fn independent(&self) -> bool {
        self.standalone && !self.shared()
    }
    pub fn tab_visible(&self, id: u64) -> bool {
        !self.shared() || self.shared_tabs.contains(&id)
    }
}

#[derive(Clone)]
pub struct TabInfo {
    pub id: u64,
    pub title: String,
    pub url: String,
}

pub enum Control {
    TakeOver,
    Resume,
    Visible(bool),
    Resize(u32, u32, f32),
    Navigate {
        url: String,
        new_tab: bool,
    },
    Switch(u64),
    Close(u64),
    Back,
    Forward,
    Reload,
    DismissPopup,
    Pointer {
        x: f64,
        y: f64,
        pressed: Option<bool>,
        held: bool,
        count: u8,
    },
    Scroll {
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
    },
    Key {
        key: String,
        text: String,
        modifiers: u8,
    },
    Paste(String),
}

pub(super) struct Command {
    pub(super) generation: u64,
    pub(super) input: Control,
}

#[derive(Clone)]
pub struct Panel {
    worker: Weak<Mutex<Option<Worker>>>,
    pub state: watch::Receiver<PanelState>,
}

impl Panel {
    pub fn send(&self, state: &PanelState, input: Control) -> bool {
        let Some(worker) = self.worker.upgrade() else {
            return false;
        };
        let guard = worker.lock().unwrap();
        guard.as_ref().is_some_and(|w| {
            w.input
                .try_send(Event::Control(Command {
                    generation: state.generation,
                    input,
                }))
                .is_ok()
        })
    }
}

#[derive(Clone, Default)]
pub(super) struct Display(pub(super) watch::Sender<PanelState>);

impl Display {
    pub(super) fn close(&self) {
        let standalone = self.0.borrow().standalone;
        self.0.send_replace(PanelState {
            standalone,
            closed: true,
            ..Default::default()
        });
    }
    pub(super) fn manual(&self) -> bool {
        self.0.borrow().manual
    }
}

impl Browser {
    pub fn panel(&self) -> Panel {
        Panel {
            worker: Arc::downgrade(&self.worker),
            state: self.display.0.subscribe(),
        }
    }
    pub fn is_manual(&self) -> bool {
        let state = self.display.0.borrow();
        self.grant == state.grant && state.manual
    }
    pub async fn wait_for_control(&self) {
        let mut state = self.display.0.subscribe();
        let _ = state.wait_for(|s| !s.manual || self.grant != s.grant).await;
    }
}

impl Driver {
    pub(super) fn refresh_panel(&self, reset: bool) {
        if self.stop.is_cancelled() {
            return;
        }
        let tabs = self.tab_info();
        let active = self.active_id();
        let shared_tabs = self
            .loan
            .as_ref()
            .map(|loan| loan.agent_tabs.iter().copied().collect())
            .unwrap_or_default();
        self.display.0.send_modify(|state| {
            state.tabs = tabs;
            state.active = active;
            state.shared_tabs = shared_tabs;
            if reset {
                state.generation += 1;
                state.frame = None;
                if state.manual {
                    state.cursor = None;
                }
                state.verification_required = None;
                state.notice = None;
            }
        });
    }

    pub(super) fn set_cursor(&mut self, x: f64, y: f64, action: CursorAction) {
        if self.display.manual() || !x.is_finite() || !y.is_finite() {
            return;
        }
        let (vw, vh) = self.tabs.viewport;
        let vw = vw.max(1) as f32;
        let vh = vh.max(1) as f32;
        let clamped_x = (x as f32).clamp(0., vw);
        let clamped_y = (y as f32).clamp(0., vh);
        self.cursor_seq += 1;
        if action == CursorAction::Click {
            self.click_seq += 1;
        } else if action == CursorAction::Scroll {
            self.scroll_seq += 1;
        }
        self.cursor_pos = Some((clamped_x as f64, clamped_y as f64));
        let cursor = AgentCursor {
            x: clamped_x,
            y: clamped_y,
            viewport_w: vw,
            viewport_h: vh,
            seq: self.cursor_seq,
            click_seq: self.click_seq,
            scroll_seq: self.scroll_seq,
            action,
        };
        self.display.0.send_modify(|state| {
            state.cursor = Some(cursor);
        });
    }

    pub(super) fn handle_control(&mut self, command: Command) {
        let input = command.input;
        if matches!(input, Control::DismissPopup) {
            self.display
                .0
                .send_if_modified(|state| state.popup_blocked.take().is_some());
            return;
        }
        if let Control::Visible(visible) = input {
            if self.tabs.visible != visible {
                self.tabs.visible = visible;
                if visible {
                    let _ = self.start_frames();
                } else {
                    let _ = self.call("Page.stopScreencast", json!({}));
                    self.display.0.send_modify(|state| state.frame = None);
                }
            }
            return;
        }
        if let Control::Resize(w, h, scale) = input {
            let size = (w.clamp(320, 1920), h.clamp(200, 1200));
            let scale = if scale.is_finite() {
                scale.clamp(1.0, 3.0)
            } else {
                1.0
            };
            if size != self.tabs.viewport || (scale - self.tabs.scale).abs() > 0.01 {
                self.tabs.viewport = size;
                self.tabs.scale = scale;
                let _ = self.resize_page();
                if self.tabs.visible {
                    let _ = self.call("Page.stopScreencast", json!({}));
                    let _ = self.start_frames();
                }
            }
            return;
        }
        if command.generation != self.display.0.borrow().generation
            && !matches!(input, Control::TakeOver)
        {
            return;
        }
        if matches!(input, Control::TakeOver | Control::Resume) {
            if self.independent() {
                return;
            }
            self.document = None;
            self.must_observe = true;
            let manual = matches!(input, Control::TakeOver);
            if manual {
                self.cursor_pos = None;
            }
            self.display.0.send_modify(|s| {
                s.manual = manual;
                if manual {
                    s.cursor = None;
                } else {
                    s.verification_required = None;
                }
                s.generation += 1;
                s.notice = None;
            });
            return;
        }
        if !self.display.manual() {
            return;
        }
        if self.loan.is_some()
            && matches!(
                input,
                Control::Switch(_) | Control::Close(_) | Control::Navigate { new_tab: true, .. }
            )
        {
            return;
        }
        self.display
            .0
            .send_if_modified(|s| s.notice.take().is_some());
        if let Err(error) = self.manual_input(input) {
            let message = match error {
                Failure::Blocked if self.independent() => {
                    "Enter a valid HTTP or HTTPS address without credentials."
                }
                Failure::Blocked => {
                    "Use an approved site. Ask the agent to open new sites for approval."
                }
                Failure::TabLimit => "Keep at least one tab open.",
                _ => "The browser could not complete the action.",
            };
            self.display
                .0
                .send_modify(|s| s.notice = Some(message.into()));
        }
    }

    pub(super) fn resize_page(&mut self) -> Result<()> {
        let (width, height) = self.tabs.viewport;
        self.call(
            "Emulation.setDeviceMetricsOverride",
            json!({
                "width": width,
                "height": height,
                "deviceScaleFactor": self.tabs.scale,
                "mobile": false
            }),
        )?;
        Ok(())
    }

    fn manual_input(&mut self, input: Control) -> Result<()> {
        match input {
            Control::Navigate { url, new_tab } => {
                if !self.permitted(&url) {
                    return Err(Failure::Blocked);
                }
                if new_tab {
                    self.new_tab()?;
                } else {
                    self.clear_restoring_nav();
                }
                let reply = self.call("Page.navigate", json!({"url":url}))?;
                if reply.get("errorText").is_some() {
                    return Err(Failure::Navigation);
                }
            }
            Control::Switch(id) => self.switch_tab(id)?,
            Control::Close(id) => self.close_tab(id)?,
            Control::Reload => {
                self.clear_restoring_nav();
                self.call("Page.reload", json!({}))?;
            }
            Control::Back | Control::Forward => {
                self.clear_restoring_nav();
                self.history(matches!(input, Control::Back))?
            }
            Control::Pointer {
                x,
                y,
                pressed,
                held,
                count,
            } => {
                let event = match pressed {
                    None => "mouseMoved",
                    Some(true) => "mousePressed",
                    Some(false) => "mouseReleased",
                };
                self.send("Input.dispatchMouseEvent",json!({"type":event,"x":x,"y":y,
                    "button":if pressed.is_some() || held {"left"}else{"none"},"buttons":u8::from(held),
                    "clickCount":if pressed.is_some(){count.max(1)}else{0}}))?;
            }
            Control::Scroll { x, y, dx, dy } => {
                self.send(
                    "Input.dispatchMouseEvent",
                    json!({"type":"mouseWheel","x":x,"y":y,"deltaX":dx,"deltaY":dy}),
                )?;
            }
            Control::Paste(text) => {
                if text.len() > 65536 {
                    return Err(Failure::Limit);
                }
                self.send("Input.insertText", json!({"text":text}))?;
            }
            Control::Key {
                key,
                text,
                modifiers,
            } => {
                let (name, code) = match key.as_str() {
                    "enter" => ("Enter", 13),
                    "tab" => ("Tab", 9),
                    "escape" => ("Escape", 27),
                    "backspace" => ("Backspace", 8),
                    "delete" => ("Delete", 46),
                    "space" => (" ", 32),
                    "down" => ("ArrowDown", 40),
                    "up" => ("ArrowUp", 38),
                    "left" => ("ArrowLeft", 37),
                    "right" => ("ArrowRight", 39),
                    "home" => ("Home", 36),
                    "end" => ("End", 35),
                    "pageup" => ("PageUp", 33),
                    "pagedown" => ("PageDown", 34),
                    _ if key.chars().count() == 1 => (
                        key.as_str(),
                        key.chars().next().unwrap().to_ascii_uppercase() as u32,
                    ),
                    _ if !text.is_empty() => (text.as_str(), 0),
                    _ => return Ok(()),
                };
                let text = match name {
                    "Enter" => "\r",
                    " " => " ",
                    _ => &text,
                };
                for kind in ["keyDown", "keyUp"] {
                    self.send("Input.dispatchKeyEvent",json!({"type":kind,"key":name,"windowsVirtualKeyCode":code,
                      "modifiers":modifiers,"text":if kind=="keyDown" && modifiers & 6 == 0 {text}else{""}}))?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}
