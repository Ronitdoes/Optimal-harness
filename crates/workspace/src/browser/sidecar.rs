use super::{
    Backend, CHANNEL_CAPACITY, Event, Failure, LaunchOptions, Result, TabInfo,
    panel::{Control, Display},
    sidecar_protocol::{
        MAX_FRAME_LINE_BYTES, SIDECAR_PROTOCOL_VERSION, SidecarEngineMsg, SidecarFrameFormat,
        SidecarHostMsg,
    },
};
use optimal_core::browser;
use std::{
    io::{BufRead, BufReader, Read, Write},
    path::PathBuf,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc,
        mpsc::{Receiver, SyncSender},
    },
    thread,
    time::Duration,
};
use tokio_util::sync::CancellationToken;

pub(super) struct SidecarBackend {
    child: Child,
    input: SyncSender<SidecarHostMsg>,
    events: Receiver<Event>,
    display: Display,
    stop: CancellationToken,
    active_tab: u64,
    manual_origin_allowed: bool,
    origins: Arc<std::sync::Mutex<std::collections::BTreeSet<String>>>,
}

impl SidecarBackend {
    pub(super) fn launch(binary: PathBuf, options: LaunchOptions) -> Result<Self> {
        let mut command = Command::new(&binary);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = command.spawn().map_err(|_| Failure::Unavailable)?;
        let stdin = child.stdin.take().ok_or(Failure::Unavailable)?;
        let stdout = child.stdout.take().ok_or(Failure::Unavailable)?;
        let (input, rx) = std::sync::mpsc::sync_channel::<SidecarHostMsg>(CHANNEL_CAPACITY);
        let sender = options.sender.clone();
        thread::Builder::new()
            .name("browser-sidecar-read".into())
            .spawn(move || read_loop(stdout, sender))
            .map_err(|_| Failure::Unavailable)?;
        thread::Builder::new()
            .name("browser-sidecar-write".into())
            .spawn(move || write_loop(stdin, rx))
            .map_err(|_| Failure::Unavailable)?;
        let backend = Self {
            child,
            input,
            events: options.events,
            display: options.display,
            stop: options.stop,
            active_tab: 0,
            manual_origin_allowed: options.automatic,
            origins: options.origins,
        };
        let profile_dir = options
            .profile_dir
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned());
        backend.send(SidecarHostMsg::Hello {
            protocol_version: SIDECAR_PROTOCOL_VERSION,
            profile_dir,
            allow_persistent_profile: options.profile_dir.is_some(),
        })?;
        backend.send(SidecarHostMsg::SetOriginPolicy {
            automatic: backend.manual_origin_allowed,
            allowed_origins: backend.origins.lock().unwrap().iter().cloned().collect(),
        })?;
        Ok(backend)
    }

    fn send(&self, msg: SidecarHostMsg) -> Result<()> {
        self.input.try_send(msg).map_err(|_| Failure::Closed)
    }

    fn handle_engine_msg(&mut self, msg: SidecarEngineMsg) -> bool {
        match msg {
            SidecarEngineMsg::Ready {
                protocol_version, ..
            } => {
                if protocol_version != SIDECAR_PROTOCOL_VERSION {
                    self.display.0.send_modify(|state| {
                        state.notice = Some("Browser engine protocol mismatch.".into());
                    });
                    return false;
                }
            }
            SidecarEngineMsg::Frame {
                tab_id,
                format: SidecarFrameFormat::Png,
                data_b64,
                ..
            } => {
                if self.active_tab == 0 || self.active_tab == tab_id {
                    let frame: Arc<str> = Arc::from(data_b64);
                    self.display
                        .0
                        .send_modify(|state| state.frame = Some(frame));
                }
            }
            SidecarEngineMsg::Frame { .. } => {}
            SidecarEngineMsg::TabsChanged { active_tab, tabs } => {
                self.active_tab = active_tab;
                let mapped = tabs
                    .into_iter()
                    .map(|tab| TabInfo {
                        id: tab.id,
                        title: tab.title,
                        url: tab.url,
                    })
                    .collect();
                self.display.0.send_modify(|state| {
                    state.active = active_tab;
                    state.tabs = mapped;
                });
            }
            SidecarEngineMsg::PopupBlocked { url, .. } => {
                if browser::origin(&url).is_some() {
                    self.display.0.send_modify(|state| {
                        state.popup_blocked = Some(url);
                        state.notice = Some("Pop-up blocked.".into());
                    });
                } else {
                    self.display.0.send_modify(|state| {
                        state.notice = Some("Pop-up blocked.".into());
                    });
                }
            }
            SidecarEngineMsg::Notice { message, .. } => {
                self.display
                    .0
                    .send_modify(|state| state.notice = Some(message));
            }
            SidecarEngineMsg::VerificationRequired { reason, .. } => {
                self.display.0.send_modify(|state| {
                    state.manual = true;
                    state.cursor = None;
                    state.verification_required = Some(reason);
                });
            }
            SidecarEngineMsg::Error { message } => {
                self.display
                    .0
                    .send_modify(|state| state.notice = Some(message));
            }
            SidecarEngineMsg::Closed => return false,
        }
        true
    }

    fn handle_control(&mut self, control: Control) {
        let tab_id = self.active_tab;
        let msg = match control {
            Control::DismissPopup => {
                self.display
                    .0
                    .send_if_modified(|state| state.popup_blocked.take().is_some());
                return;
            }
            Control::Visible(visible) => SidecarHostMsg::SetVisible { visible },
            Control::Resize(width, height, scale) => SidecarHostMsg::Resize {
                width,
                height,
                scale,
            },
            Control::Navigate { url, new_tab } => {
                if browser::origin(&url).is_none() {
                    self.display.0.send_modify(|state| {
                        state.notice =
                            Some("Enter a valid HTTP or HTTPS address without credentials.".into());
                    });
                    return;
                }
                if new_tab || tab_id == 0 {
                    SidecarHostMsg::OpenTab { url }
                } else {
                    SidecarHostMsg::Navigate { tab_id, url }
                }
            }
            Control::Switch(tab_id) => SidecarHostMsg::SwitchTab { tab_id },
            Control::Close(tab_id) => SidecarHostMsg::CloseTab { tab_id },
            Control::Back => SidecarHostMsg::Back { tab_id },
            Control::Forward => SidecarHostMsg::Forward { tab_id },
            Control::Reload => SidecarHostMsg::Reload { tab_id },
            Control::Pointer {
                x,
                y,
                pressed,
                held,
                count,
            } => SidecarHostMsg::Pointer {
                tab_id,
                x,
                y,
                pressed,
                held,
                count,
            },
            Control::Scroll { x, y, dx, dy } => SidecarHostMsg::Scroll {
                tab_id,
                x,
                y,
                dx,
                dy,
            },
            Control::Key {
                key,
                text,
                modifiers,
            } => SidecarHostMsg::Key {
                tab_id,
                key,
                text,
                modifiers,
            },
            Control::Paste(text) => SidecarHostMsg::Paste { tab_id, text },
            Control::TakeOver => {
                self.display.0.send_modify(|state| {
                    state.manual = true;
                    state.cursor = None;
                    state.generation += 1;
                });
                SidecarHostMsg::TakeOver
            }
            Control::Resume => {
                self.display.0.send_modify(|state| {
                    state.manual = false;
                    state.verification_required = None;
                    state.generation += 1;
                });
                SidecarHostMsg::Resume
            }
        };
        let _ = self.send(msg);
    }
}

impl Backend for SidecarBackend {
    fn run(&mut self, first: Option<super::Step>) {
        if let Some(step) = first {
            let _ = step.reply.send(Failure::Unavailable.outcome());
        }
        while !self.stop.is_cancelled() {
            let Ok(event) = self.events.recv_timeout(Duration::from_millis(50)) else {
                if self.child.try_wait().ok().flatten().is_some() {
                    break;
                }
                continue;
            };
            match event {
                Event::Control(command) => self.handle_control(command.input),
                Event::Packet(packet) => {
                    let Ok(msg) = serde_json::from_value::<SidecarEngineMsg>(packet) else {
                        break;
                    };
                    if !self.handle_engine_msg(msg) {
                        break;
                    }
                }
                Event::Step(step) => {
                    let _ = step.reply.send(Failure::Unavailable.outcome());
                }
                Event::Attach(request) => {
                    let _ = request.reply.send(false);
                }
                Event::Release(_) | Event::Open => {}
                Event::Closed => break,
            }
        }
        let _ = self.send(SidecarHostMsg::Shutdown);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn read_loop(stdout: std::process::ChildStdout, sender: SyncSender<Event>) {
    let mut reader = BufReader::new(stdout);
    loop {
        let mut line = Vec::new();
        let read = reader
            .by_ref()
            .take(MAX_FRAME_LINE_BYTES as u64)
            .read_until(b'\n', &mut line);
        if read.is_err() || line.is_empty() {
            break;
        }
        if !line.ends_with(b"\n") && line.len() >= MAX_FRAME_LINE_BYTES {
            break;
        }
        let Ok(packet) = serde_json::from_slice(&line) else {
            break;
        };
        if sender.send(Event::Packet(packet)).is_err() {
            return;
        }
    }
    let _ = sender.send(Event::Closed);
}

fn write_loop(mut stdin: ChildStdin, rx: Receiver<SidecarHostMsg>) {
    while let Ok(msg) = rx.recv() {
        let Ok(mut bytes) = serde_json::to_vec(&msg) else {
            continue;
        };
        bytes.push(b'\n');
        if stdin.write_all(&bytes).is_err() || stdin.flush().is_err() {
            break;
        }
    }
}

impl Drop for SidecarBackend {
    fn drop(&mut self) {
        let _ = self.input.try_send(SidecarHostMsg::Shutdown);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser::sidecar_protocol::SidecarTab;

    #[test]
    fn engine_messages_update_panel_state_and_popup_banner() {
        let (tx, rx) = tokio::sync::watch::channel(Default::default());
        let display = Display(tx);
        let (event_tx, event_rx) = std::sync::mpsc::sync_channel(4);
        let (msg_tx, _msg_rx) = std::sync::mpsc::sync_channel(4);
        let mut child = if cfg!(windows) {
            Command::new("cmd").args(["/C", "exit 0"]).spawn().unwrap()
        } else {
            Command::new("true").spawn().unwrap()
        };
        let _ = child.wait();
        let mut backend = SidecarBackend {
            child,
            input: msg_tx,
            events: event_rx,
            display,
            stop: CancellationToken::new(),
            active_tab: 0,
            manual_origin_allowed: false,
            origins: Default::default(),
        };
        drop(event_tx);

        assert!(backend.handle_engine_msg(SidecarEngineMsg::Ready {
            protocol_version: SIDECAR_PROTOCOL_VERSION,
            engine_version: 1,
            persistent_profile: true,
        }));
        assert!(backend.handle_engine_msg(SidecarEngineMsg::TabsChanged {
            active_tab: 3,
            tabs: vec![SidecarTab {
                id: 3,
                title: "Example".into(),
                url: "https://example.com".into(),
            }],
        }));
        assert!(backend.handle_engine_msg(SidecarEngineMsg::PopupBlocked {
            tab_id: 3,
            url: "https://auth.example.com/login".into(),
            user_gesture: true,
        }));
        assert!(backend.handle_engine_msg(SidecarEngineMsg::Frame {
            tab_id: 3,
            width: 100,
            height: 80,
            format: SidecarFrameFormat::Png,
            data_b64: "AQID".into(),
        }));

        let state = rx.borrow();
        assert_eq!(state.active, 3);
        assert_eq!(state.tabs.len(), 1);
        assert_eq!(
            state.popup_blocked.as_deref(),
            Some("https://auth.example.com/login")
        );
        assert_eq!(state.frame.as_deref(), Some("AQID"));
        drop(state);

        backend.handle_control(Control::DismissPopup);
        assert!(rx.borrow().popup_blocked.is_none());
        assert!(!backend.handle_engine_msg(SidecarEngineMsg::Ready {
            protocol_version: SIDECAR_PROTOCOL_VERSION + 1,
            engine_version: 1,
            persistent_profile: true,
        }));
    }
}
