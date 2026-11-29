use super::{
    ConversationRow, Desktop, Reply, RightPane, SmokeMode,
    motion::{
        COMPACT_WIDTH, Dock, Entrances, Layout, MAX_RIGHT_WIDTH, MAX_SESSIONS_WIDTH,
        MIN_CONVERSATION_WIDTH, MIN_PREVIEW_WIDTH, MIN_RIGHT_WIDTH, MIN_SESSIONS_WIDTH,
        MotionFrame, SESSIONS_WIDTH, SPLIT_WIDTH, reveal,
    },
    theme::*,
};
use gpui_kit::base::{
    InteractiveElementExt, ResizeHandleContext, ResizeHandleState, SelectableText, Tab, Tabs,
};
use gpui_kit::component::{
    Disableable, Selectable, Sizable,
    button::{Button, ButtonVariants},
    input::Input,
    menu::{DropdownMenu, PopupMenuItem},
    resizable::resize_handle,
    text::TextView,
};
use gpui_kit::{
    App, Axis, Bounds, BoxShadow, ClickEvent, Context, Div, DragMoveEvent, Entity, FocusHandle,
    Focusable, FontWeight, IntoElement, KeyDownEvent, Render, SharedString, Window,
    WindowControlArea, canvas, div, fill, list, point, prelude::*, px, rgb, rgba, size,
};
use optimal::{
    agent::RunState,
    model::{Content, Role, ToolCall},
    protocol::desktop::{Request, TranscriptItem},
    tools::Decision,
};
use std::{
    cell::Cell,
    path::Path,
    rc::Rc,
    time::{Duration, Instant},
};

const CONVERSATION_WIDTH: f32 = 744.;
const SESSIONS_INSET: f32 = 5.;
const CAPTION_BUTTON_WIDTH: f32 = 46.;
const LOADER_FRAME_MS: u64 = 33;

pub(super) struct StatusLoader {
    started: Instant,
    tick_scheduled: Rc<Cell<bool>>,
}

impl Default for StatusLoader {
    fn default() -> Self {
        Self {
            started: Instant::now(),
            tick_scheduled: Rc::new(Cell::new(false)),
        }
    }
}

fn status_loader_alphas(phase: f32) -> [u32; 16] {
    let angle = phase * 3.4;
    let cx = 1.5 + angle.cos() * 1.15;
    let cy = 1.5 + angle.sin() * 1.15;
    let mut alphas = [0_u32; 16];
    for row in 0..4 {
        for col in 0..4 {
            let dx = col as f32 - cx;
            let dy = row as f32 - cy;
            let dist = (dx * dx + dy * dy).sqrt();
            let glow = (1.0 - dist / 2.35).clamp(0., 1.);
            let intensity = glow * glow;
            alphas[row * 4 + col] = (0x2a as f32 + intensity * (0xf0 - 0x2a) as f32).round() as u32;
        }
    }
    alphas
}

impl Render for StatusLoader {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let reduced = cx.reduce_motion() || super::motion::reduced_motion();
        let animate = !reduced && window.is_window_active();
        let phase = if reduced {
            0.
        } else {
            self.started.elapsed().as_secs_f32()
        };
        if animate && !self.tick_scheduled.get() {
            self.tick_scheduled.set(true);
            let scheduled = Rc::clone(&self.tick_scheduled);
            let timer = cx
                .background_executor()
                .timer(Duration::from_millis(LOADER_FRAME_MS));
            cx.spawn(async move |this, cx| {
                timer.await;
                scheduled.set(false);
                let _ = this.update(cx, |_, cx| {
                    cx.notify();
                });
            })
            .detach();
        }
        let alphas = status_loader_alphas(phase);
        canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                let origin = bounds.origin;
                let dot_size = size(px(2.), px(2.));
                for row in 0..4 {
                    for col in 0..4 {
                        let alpha = alphas[row * 4 + col];
                        window.paint_quad(fill(
                            Bounds::new(
                                origin + point(px(col as f32 * 4.), px(row as f32 * 4.)),
                                dot_size,
                            ),
                            rgba(0xffffff00 | alpha),
                        ));
                    }
                }
            },
        )
        .size(px(14.))
        .flex_none()
    }
}

#[derive(Clone, Copy)]
enum ResizeTarget {
    Sessions,
    Split,
    Right,
}

struct EmptyDrag;

impl Render for EmptyDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

fn resize_divider(
    id: &'static str,
    target: ResizeTarget,
    on_reset: impl Fn(&mut Desktop, &mut Window, &mut Context<Desktop>) + 'static,
    cx: &mut Context<Desktop>,
) -> Div {
    div()
        .w(px(4.))
        .h_full()
        .flex_none()
        .flex()
        .justify_center()
        .child(
            div().relative().w(px(1.)).h_full().child(
                resize_handle(id, Axis::Horizontal)
                    .with_appearance(std::rc::Rc::new(
                        |handle: &ResizeHandleContext, _, _| {
                            let (height, color, alpha) = match handle.state() {
                                ResizeHandleState::Idle => {
                                    return Some(div().w(px(1.)).h_full().into_any_element());
                                }
                                ResizeHandleState::Hovered => (36., 0x737373, 0.75),
                                ResizeHandleState::Pressed | ResizeHandleState::Dragging => {
                                    (64., ACCENT, 0.95)
                                }
                            };
                            Some(
                                div()
                                    .flex_none()
                                    .w(px(1.))
                                    .h_full()
                                    .flex()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex_none()
                                            .w(px(3.))
                                            .h(px(height))
                                            .ml(px(-1.))
                                            .rounded_full()
                                            .bg(rgb(color))
                                            .opacity(alpha),
                                    )
                                    .into_any_element(),
                            )
                        },
                    ))
                    .on_drag(target, |_, _, _, cx| cx.new(|_| EmptyDrag))
                    .on_double_click(cx.listener(move |this, _, window, cx| {
                        on_reset(this, window, cx);
                    })),
            ),
        )
}

fn pane_gap() -> Div {
    div().w(px(4.)).h_full().flex_none()
}

fn dock_shell(width: f32, left: bool, panel: Option<Div>, focus: &FocusHandle) -> Option<Div> {
    (width > 0.01).then(|| {
        div()
            .w(px(width))
            .h_full()
            .flex_none()
            .flex()
            .when(left, |dock| dock.justify_end())
            .overflow_hidden()
            .when(!left, |dock| {
                dock.rounded(px(SURFACE_RADIUS)).bg(rgb(WORKSPACE))
            })
            .when_some(panel, |dock, panel| dock.track_focus(focus).child(panel))
    })
}

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.flush_transcript_list();
        self.record_smoke_render();
        let layout = self.layout_for(window);
        let previous = self.layout.replace(layout);
        if let Some(previous) = previous {
            if previous.right != layout.right {
                match previous.right {
                    Some(Dock::Files) => self.tree_scroll.wheel.cancel(),
                    Some(Dock::Activity) => self.inspector_scroll.wheel.cancel(),
                    Some(Dock::Models) => self.models_scroll.wheel.cancel(),
                    None => {}
                }
            }
            if !layout.sessions && previous.sessions {
                self.project_scroll.wheel.cancel();
            }
            if !layout.show_conversation() && previous.show_conversation() {
                self.transcript_wheel.cancel();
                self.composer_models_scroll.wheel.cancel();
                self.composer_projects_scroll.wheel.cancel();
            }
        }
        self.restore_focus(layout, previous, window, cx);
        let empty = self.transcript.items.is_empty()
            && self.local_prompts.is_empty()
            && self.transcript.preview.is_none()
            && !self.transcript.activity.active;
        let motion = self.motion.frame(
            layout,
            previous,
            Entrances {
                preview: layout.preview,
                empty: layout.show_conversation() && empty,
                running: !empty && self.visible_run_state().is_some(),
            },
            cx.has_active_drag(),
            cx.reduce_motion() || super::motion::reduced_motion(),
        );
        if motion.animating {
            window.request_animation_frame();
        }
        let sessions = layout.sessions.then(|| {
            let width = layout.sessions_width();
            div()
                .flex()
                .flex_none()
                .w(px(width))
                .px(px(SESSIONS_INSET))
                .child(self.session_sidebar(width - 2. * SESSIONS_INSET, window, cx))
        });
        let pane = layout.right.map(|dock| {
            let panel = match dock {
                Dock::Files => self.file_browser(layout.right_width, cx),
                Dock::Activity => self.inspector(layout.right_width, cx),
                Dock::Models => self.model_picker(layout.right_width, cx),
            };
            reveal(panel, motion.dock_body, 12., 0., 0.72)
        });
        let editor = self.file_preview(cx).map(|editor| {
            reveal(editor, motion.preview, 16., 0., 0.68).track_focus(&self.focus.preview)
        });
        let show_sessions = motion.sessions_width > 0.01;
        let show_conversation = layout.show_conversation();
        let show_editor = editor.is_some();
        let show_right = motion.right_width > 0.01;
        div()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .text_color(rgb(TEXT))
            .font_family(UI_FONT)
            .text_size(px(UI_FONT_SIZE))
            .line_height(px(22.))
            .on_key_down(cx.listener(Self::shortcuts))
            .on_drag_move(cx.listener(Self::resize_pane))
            .child(self.titlebar(window, layout.sessions, motion.sessions_width, cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .pr(px(7.))
                    .pb(px(7.))
                    .when(!show_sessions, |body| body.pl(px(7.)))
                    .overflow_hidden()
                    .children(dock_shell(
                        motion.sessions_width,
                        true,
                        sessions,
                        &self.focus.sessions,
                    ))
                    .when(
                        show_sessions && (show_conversation || show_editor || show_right),
                        |body| {
                            body.child(if layout.sessions {
                                resize_divider(
                                    "resize-sessions",
                                    ResizeTarget::Sessions,
                                    |this, _, cx| {
                                        this.pane_widths.sessions = SESSIONS_WIDTH;
                                        cx.notify();
                                    },
                                    cx,
                                )
                            } else {
                                pane_gap()
                            })
                        },
                    )
                    .when(show_conversation, |shell| {
                        shell.child(self.conversation(layout, empty, &motion, window, cx))
                    })
                    .when(show_conversation && show_editor, |body| {
                        body.child(if layout.split {
                            resize_divider(
                                "resize-split",
                                ResizeTarget::Split,
                                |this, _, cx| {
                                    this.pane_widths.conversation = None;
                                    cx.notify();
                                },
                                cx,
                            )
                        } else {
                            pane_gap()
                        })
                    })
                    .children(editor)
                    .when(show_right && (show_conversation || show_editor), |body| {
                        body.child(if let Some(dock) = layout.right {
                            resize_divider(
                                "resize-right",
                                ResizeTarget::Right,
                                move |this, _, cx| {
                                    this.pane_widths.reset_right(dock);
                                    cx.notify();
                                },
                                cx,
                            )
                        } else {
                            pane_gap()
                        })
                    })
                    .children(dock_shell(
                        motion.right_width,
                        false,
                        pane,
                        &self.focus.right,
                    )),
            )
    }
}

impl Desktop {
    fn layout_for(&self, window: &Window) -> Layout {
        let right = if self.model_picker_open {
            Some(Dock::Models)
        } else {
            match self.right_pane {
                RightPane::None => None,
                RightPane::Activity => Some(Dock::Activity),
                RightPane::Files => Some(Dock::Files),
            }
        };
        Layout::with_widths(
            window.viewport_size().width.into(),
            self.sessions_open,
            right,
            self.files.is_preview_open(),
            self.pane_widths,
        )
    }

    fn resize_pane(
        &mut self,
        event: &DragMoveEvent<ResizeTarget>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let viewport = f32::from(window.viewport_size().width);
        let x = f32::from(event.event.position.x);
        let layout = self.layout_for(window);
        match *event.drag(cx) {
            ResizeTarget::Sessions => {
                let min_center = if layout.split { SPLIT_WIDTH } else { 360. };
                let max_w = (viewport - layout.right_width - min_center)
                    .clamp(MIN_SESSIONS_WIDTH, MAX_SESSIONS_WIDTH);
                self.pane_widths.sessions = (x - 2.).clamp(MIN_SESSIONS_WIDTH, max_w);
            }
            ResizeTarget::Split => {
                let left_offset = if layout.sessions {
                    layout.sessions_width + 4.
                } else {
                    7.
                };
                let right_offset = if layout.right.is_some() {
                    layout.right_width + 4.
                } else {
                    0.
                } + 7.;
                let center = (viewport - left_offset - right_offset).max(0.);
                let max_w = (center - MIN_PREVIEW_WIDTH - 4.).max(MIN_CONVERSATION_WIDTH);
                self.pane_widths.conversation =
                    Some((x - left_offset - 2.).clamp(MIN_CONVERSATION_WIDTH, max_w));
            }
            ResizeTarget::Right => {
                let Some(dock) = layout.right else { return };
                let min_center = if layout.split { SPLIT_WIDTH } else { 360. };
                let max_w = (viewport - layout.sessions_width - min_center)
                    .clamp(MIN_RIGHT_WIDTH, MAX_RIGHT_WIDTH);
                self.pane_widths
                    .set_right(dock, (viewport - 9. - x).clamp(MIN_RIGHT_WIDTH, max_w));
            }
        }
        cx.notify();
    }

    fn restore_focus(
        &self,
        layout: Layout,
        previous: Option<Layout>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(previous) = previous else { return };
        let lost_focus = (previous.sessions
            && !layout.sessions
            && self.focus.sessions.contains_focused(window, cx))
            || (previous.right != layout.right && self.focus.right.contains_focused(window, cx))
            || (!layout.preview && self.focus.preview.contains_focused(window, cx))
            || (!layout.show_conversation()
                && self.focus.conversation.contains_focused(window, cx));
        if lost_focus {
            if layout.show_conversation() {
                self.focus_prompt(window, cx);
            } else {
                self.focus.preview.focus(window, cx);
            }
        }
    }

    fn record_smoke_render(&mut self) {
        if self
            .transcript
            .preview
            .as_ref()
            .is_some_and(|preview| !preview.text.is_empty())
        {
            self.preview_renders += 1;
        }
        if let Some(smoke) = &self.smoke {
            match &smoke.mode {
                SmokeMode::Prepare { .. } if !self.transcript.pending.is_empty() => {
                    smoke.done.set(true)
                }
                SmokeMode::Vote { index, race } => {
                    let mut race = race.borrow_mut();
                    if let Some(id) = self.transcript.pending.keys().next() {
                        race.pending[*index] = Some(*id);
                    }
                    if let Some(decision) = self.transcript.latest_decision {
                        race.decisions[*index] = Some(decision);
                    }
                }
                _ => {}
            }
        }
    }

    fn shortcuts(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let mods = event.keystroke.modifiers;
        let control = mods.control || mods.platform;
        match (event.keystroke.key.as_str(), control) {
            ("tab", false) if mods.shift => window.focus_prev(cx),
            ("tab", false) => window.focus_next(cx),
            ("escape", _) => {
                if self.sidebar_search_open
                    && self
                        .fields
                        .chat_search
                        .read(cx)
                        .focus_handle(cx)
                        .is_focused(window)
                {
                    self.close_sidebar_search(window, cx);
                } else {
                    self.stop();
                }
            }
            ("f", true) => self.open_sidebar_search(window, cx),
            ("l", true) => self.reveal_prompt(window, cx),
            ("k", true) => self.toggle_model_picker(window, cx),
            ("n", true) => self.new_session(window, cx),
            ("b", true) => self.toggle_sessions(window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    pub(super) fn toggle_sessions(&mut self, window: &Window, cx: &mut Context<Self>) {
        let layout = self.layout_for(window);
        if layout.compact && layout.right.is_some() {
            self.model_picker_open = false;
            self.right_pane = RightPane::None;
            self.sessions_open = true;
        } else {
            self.sessions_open = !self.sessions_open;
        }
        cx.notify();
    }

    pub(super) fn reveal_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.layout_for(window).show_conversation() {
            self.files.close_preview();
            cx.notify();
        }
        self.focus_prompt(window, cx);
    }

    pub(super) fn workspace_name(&self) -> String {
        let workspace = &self.workspace;
        Path::new(workspace)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .or_else(|| (!workspace.is_empty()).then(|| workspace.clone()))
            .unwrap_or_else(|| "No workspace".to_owned())
    }

    fn titlebar(
        &self,
        window: &Window,
        show_sessions: bool,
        sessions_width: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let activity_selected = self.right_pane == RightPane::Activity && !self.model_picker_open;
        let files_selected = self.right_pane == RightPane::Files && !self.model_picker_open;
        let approvals = self.transcript.pending.len();
        div()
            .h(px(44.))
            .flex_none()
            .flex()
            .items_center()
            .child(
                div()
                    .h_full()
                    .flex_none()
                    .flex()
                    .items_center()
                    .pl(px(12.))
                    .gap(px(6.))
                    .when(sessions_width > 0.01, |rail| {
                        rail.min_w(px(sessions_width + 4.))
                    })
                    .when(sessions_width <= 0.01, |rail| rail.pr(px(6.)))
                    .child(
                        div()
                            .id("titlebar-brand")
                            .window_control_area(WindowControlArea::Drag)
                            .h_full()
                            .px(px(2.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(7.))
                            .child(brand_mark(16.).text_color(rgb(TEXT)))
                            .child(title("Optimal")),
                    )
                    .child(
                        icon_button("toggle-sessions", NAV, "Sessions · Ctrl+B")
                            .size(px(30.))
                            .selected(show_sessions)
                            .toggled(show_sessions)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.toggle_sessions(window, cx)),
                            ),
                    )
                    .when(sessions_width > 0.01, |rail| {
                        rail.child(
                            div()
                                .id("titlebar-left-drag")
                                .window_control_area(WindowControlArea::Drag)
                                .h_full()
                                .flex_1(),
                        )
                    }),
            )
            .children(self.session_tabs(window, show_sessions, cx))
            .child(
                div()
                    .id("titlebar-drag")
                    .window_control_area(WindowControlArea::Drag)
                    .h_full()
                    .min_w(px(24.))
                    .flex_1(),
            )
            .child(
                div()
                    .h_full()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1()
                    .pr_2()
                    .when(!show_sessions, |bar| {
                        bar.child(
                            action_icon(button("new-session", "New chat"), PLUS)
                                .w(px(100.))
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.new_session(window, cx)),
                                ),
                        )
                    })
                    .child(
                        icon_button("toggle-activity", ACTIVITY, "Activity and approvals")
                            .size(px(30.))
                            .selected(activity_selected)
                            .toggled(activity_selected)
                            .when(approvals > 0, |button| button.text_color(rgb(GOLD)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.toggle_pane(RightPane::Activity, cx)
                            })),
                    )
                    .child(
                        icon_button("toggle-files", FOLDER, "Workspace files")
                            .size(px(30.))
                            .selected(files_selected)
                            .toggled(files_selected)
                            .on_click(cx.listener(|this, _, window, cx| {
                                if this.files.is_preview_open()
                                    && this.right_pane == RightPane::Files
                                    && !this.model_picker_open
                                    && window.viewport_size().width < px(COMPACT_WIDTH)
                                {
                                    this.files.close_preview();
                                    cx.notify();
                                } else {
                                    this.toggle_pane(RightPane::Files, cx);
                                }
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .h_full()
                    .child(caption_button(
                        "minimize",
                        "icons/window-minimize.svg",
                        WindowControlArea::Min,
                    ))
                    .child(caption_button(
                        "maximize",
                        if window.is_maximized() {
                            "icons/window-restore.svg"
                        } else {
                            "icons/window-maximize.svg"
                        },
                        WindowControlArea::Max,
                    ))
                    .child(caption_button(
                        "close",
                        "icons/window-close.svg",
                        WindowControlArea::Close,
                    )),
            )
    }

    fn session_tabs(
        &self,
        window: &Window,
        show_sidebar: bool,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        const MIN_TAB: f32 = 144.;
        const MAX_TAB: f32 = 256.;
        const GAP: f32 = 4.;
        const OVERFLOW: f32 = 30.;
        // Leave space for the brand, drag area, application actions and caption buttons.
        let chrome = if show_sidebar { 416. } else { 354. } + 3. * CAPTION_BUTTON_WIDTH;
        let available = f32::from(window.viewport_size().width) - chrome;
        let tabs: Vec<_> = self.open_sessions.iter().filter(|tab| tab.shown).collect();
        if tabs.is_empty() {
            return None;
        }
        let fits = |width: f32| (((width + GAP) / (MIN_TAB + GAP)) as usize).max(1);
        let overflow = tabs.len() > fits(available);
        let strip_width = available - if overflow { OVERFLOW + GAP } else { 0. };
        let visible = fits(strip_width).min(tabs.len());
        let tab_width = ((strip_width + GAP) / visible as f32 - GAP).clamp(MIN_TAB, MAX_TAB);
        let active = tabs
            .iter()
            .position(|tab| tab.key == self.selected)
            .unwrap_or(0);
        let is_visible =
            |index: usize| index < visible.saturating_sub(1) || index == active.max(visible - 1);
        let mut strip = Tabs::new("working-sessions")
            .flex()
            .items_center()
            .gap(px(GAP));
        let mut hidden = Vec::new();
        for (index, tab) in tabs.iter().enumerate() {
            let key = tab.key.clone();
            let name = key.as_ref().map_or_else(
                || "New chat".to_owned(),
                |key| {
                    let title = self.session_title(key);
                    if key.branch == "main" {
                        title.to_owned()
                    } else {
                        format!("{title} · {}", key.branch)
                    }
                },
            );
            if !is_visible(index) {
                hidden.push((key, name));
                continue;
            }
            let selected = self.selected == key;
            let hovered = self.hovered_tab.as_ref() == Some(&key);
            let show_close = selected || hovered;
            let id = key.as_ref().map_or_else(
                || "draft-tab".to_owned(),
                |key| format!("session-tab:{}:{}", key.session, key.branch),
            );
            let hover_key = key.clone();
            let switch_key = key.clone();
            let close_key = key.clone();
            strip =
                strip.child(
                    div()
                        .id(SharedString::from(format!("{id}:pill")))
                        .w(px(tab_width))
                        .h(px(34.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .rounded_full()
                        .when(selected, |pill| {
                            pill.bg(rgba(NAV_SELECTED))
                                .border_1()
                                .border_color(rgba(TAB_OUTLINE))
                        })
                        .when(!selected && hovered, |pill| pill.bg(rgba(NAV_HOVER)))
                        .when(show_close, |pill| pill.pr(px(4.)))
                        .on_hover(cx.listener(move |this, &is_hovered, _, cx| {
                            if is_hovered {
                                if this.hovered_tab.as_ref() != Some(&hover_key) {
                                    this.hovered_tab = Some(hover_key.clone());
                                    cx.notify();
                                }
                            } else if this.hovered_tab.as_ref() == Some(&hover_key) {
                                this.hovered_tab = None;
                                cx.notify();
                            }
                        }))
                        .child(
                            Tab::new(SharedString::from(id.clone()))
                                .accessibility_label(name.clone())
                                .set_position(index + 1, tabs.len())
                                .selected(selected)
                                .flex_1()
                                .min_w_0()
                                .h_full()
                                .rounded_full()
                                .px(px(11.))
                                .when(show_close, |tab| tab.pl(px(10.)).pr(px(4.)))
                                .border_1()
                                .border_color(rgba(0))
                                .text_color(rgb(if selected { TEXT } else { MUTED }))
                                .focus_visible(|style| style.border_color(rgba(FOCUS)))
                                .child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .flex()
                                        .items_center()
                                        .child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .line_height(px(20.))
                                                .child(name),
                                        ),
                                )
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.switch_session(switch_key.clone(), window, cx)
                                })),
                        )
                        .when(show_close, |pill| {
                            pill.child(
                                icon_button(
                                    SharedString::from(format!("{id}:close")),
                                    CLOSE,
                                    "Close tab",
                                )
                                .size(px(25.))
                                .rounded_full()
                                .text_color(rgb(MUTED))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.close_session_tab(close_key.clone(), window, cx)
                                })),
                            )
                        }),
                );
        }
        let view = cx.weak_entity();
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(GAP))
                .child(strip)
                .when(!hidden.is_empty(), |bar| {
                    bar.child(
                        icon_button("more-sessions", "icons/ellipsis.svg", "More sessions")
                            .size(px(OVERFLOW))
                            .dropdown_menu(move |menu, _, _| {
                                hidden
                                    .iter()
                                    .fold(menu.scrollable(true), |menu, (key, name)| {
                                        let view = view.clone();
                                        let key = key.clone();
                                        menu.item(PopupMenuItem::new(name.clone()).on_click(
                                            move |_, window, app| {
                                                let _ = view.update(app, |this, cx| {
                                                    this.switch_session(key.clone(), window, cx)
                                                });
                                            },
                                        ))
                                    })
                            }),
                    )
                }),
        )
    }

    fn conversation(
        &self,
        layout: Layout,
        empty: bool,
        motion: &MotionFrame,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let active = self.transcript.activity.active;
        let status = self
            .transcript
            .activity
            .status
            .as_deref()
            .map(|message| match message {
                "Response ended early. Continue from saved results." => {
                    "Response ended early. Send a follow-up to use the saved results."
                }
                other => other,
            });
        let run_notice = status.or_else(|| {
            if active {
                return None;
            }
            match self.transcript.durable_status.as_deref() {
                Some("limit_reached") => {
                    Some("Run limit reached. Send a follow-up to use the saved results.")
                }
                Some("truncated") => {
                    Some("Response ended early. Send a follow-up to use the saved results.")
                }
                _ => None,
            }
        });
        div()
            .track_focus(&self.focus.conversation)
            .when(layout.split, |pane| {
                pane.w(px(layout.conversation_width)).min_w_0()
            })
            .when(!layout.split, |pane| pane.flex_1().min_w_0())
            .min_h_0()
            .overflow_hidden()
            .rounded(px(SURFACE_RADIUS))
            .bg(rgb(WORKSPACE))
            .flex()
            .flex_col()
            .items_center()
            .px(if layout.stacked { px(16.) } else { px(28.) })
            .when_some(
                self.notice
                    .as_deref()
                    .or(self.feed_notice.as_deref())
                    .or_else(|| run_notice.filter(|_| empty))
                    .map(str::to_owned),
                |pane, message| {
                    pane.child(
                        div()
                            .w_full()
                            .max_w(px(CONVERSATION_WIDTH))
                            .mt_3()
                            .mb_2()
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .p_2()
                            .rounded(px(8.))
                            .border_1()
                            .border_color(rgba(0xe7a39a59))
                            .bg(rgba(CARD))
                            .child(muted(message).min_w_0().text_color(rgb(DANGER)))
                            .when(self.service_ready == Some(false), |notice| {
                                notice.child(button("refresh-sessions", "Refresh").on_click(
                                    cx.listener(|this, _, _, _| {
                                        this.send(Request::List, Reply::List)
                                    }),
                                ))
                            }),
                    )
                },
            )
            .when(
                !self.transcript.pending.is_empty()
                    && (self.right_pane != RightPane::Activity || self.model_picker_open),
                |pane| {
                    pane.child(
                        div()
                            .w_full()
                            .max_w(px(CONVERSATION_WIDTH))
                            .mt_3()
                            .flex()
                            .items_center()
                            .gap_2()
                            .p_2()
                            .rounded(px(9.))
                            .bg(rgba(WARNING_SURFACE))
                            .border_1()
                            .border_color(rgba(WARNING_BORDER))
                            .child(dot(GOLD))
                            .child(muted("Approval needed").text_color(rgb(GOLD)))
                            .child(button("review-approvals", "Review").on_click(cx.listener(
                                |this, _, _, cx| this.toggle_pane(RightPane::Activity, cx),
                            ))),
                    )
                },
            )
            .when(empty, |pane| {
                let syncing = self.selected.is_some()
                    && !self.connected
                    && self.prepared_draft.is_none()
                    && self.feed_notice.is_none();
                if syncing {
                    pane.child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .max_w(px(CONVERSATION_WIDTH))
                            .py_6()
                            .flex()
                            .flex_col()
                            .gap_6()
                            .child(
                                div()
                                    .flex()
                                    .justify_end()
                                    .child(skeleton_bar(240., 36.).rounded(px(14.)).secondary()),
                            )
                            .child(skeleton_stack(&[540., 620., 460., 310.], 14., 10.))
                            .child(
                                div()
                                    .flex()
                                    .justify_end()
                                    .child(skeleton_bar(180., 34.).rounded(px(14.)).secondary()),
                            )
                            .child(skeleton_stack(&[490., 380.], 14., 10.)),
                    )
                    .child(
                        div()
                            .w_full()
                            .max_w(px(CONVERSATION_WIDTH))
                            .flex_none()
                            .pb_2()
                            .child(self.composer(layout.stacked, window, cx)),
                    )
                } else {
                    pane.child(
                        div()
                            .flex_1()
                            .w_full()
                            .max_w(px(620.))
                            .flex()
                            .flex_col()
                            .justify_center()
                            .pb_5()
                            .gap_3()
                            .child(reveal(
                                div()
                                    .flex()
                                    .items_center()
                                    .child(brand_mark(36.).text_color(rgb(TEXT))),
                                motion.empty_mark,
                                0.,
                                9.,
                                0.12,
                            ))
                            .child(reveal(
                                div()
                                    .pb_1()
                                    .text_size(px(32.))
                                    .line_height(px(40.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(if self.selected.is_some() {
                                        "Start a conversation"
                                    } else {
                                        "What are you working on?"
                                    }),
                                motion.empty_heading,
                                0.,
                                9.,
                                0.12,
                            ))
                            .child(self.composer(layout.stacked, window, cx)),
                    )
                }
            })
            .when(!empty, |pane| {
                let end_state = self.list.is_scrolled_to_end();
                let scrolled_up = !self.list.is_following_tail()
                    && !matches!(end_state, Some(true))
                    && (end_state == Some(false)
                        || self.list.max_offset_for_scrollbar().y > px(1.));
                pane.child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .max_w(px(CONVERSATION_WIDTH))
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        .child(self.transcript_list(motion, cx))
                        .when(scrolled_up, |pane| {
                            pane.child(
                                div()
                                    .absolute()
                                    .bottom_3()
                                    .left_0()
                                    .right_0()
                                    .flex()
                                    .justify_center()
                                    .child(
                                        div()
                                            .rounded(px(19.))
                                            .bg(rgb(CARD >> 8))
                                            .shadow(vec![BoxShadow {
                                                color: rgba(0x000000c8).into(),
                                                offset: point(px(0.), px(6.)),
                                                blur_radius: px(18.),
                                                spread_radius: px(2.),
                                                inset: false,
                                            }])
                                            .child(
                                                icon_button(
                                                    "scroll-to-bottom",
                                                    DOWN,
                                                    "Scroll to bottom",
                                                )
                                                .secondary()
                                                .with_size(px(26.))
                                                .size(px(38.))
                                                .rounded(px(19.))
                                                .border_1()
                                                .border_color(rgba(LINE))
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.transcript_wheel.to_bottom(
                                                        this.list.clone(),
                                                        cx.entity_id(),
                                                        window,
                                                        cx,
                                                    );
                                                })),
                                            ),
                                    ),
                            )
                        }),
                )
                .child(
                    div()
                        .w_full()
                        .max_w(px(CONVERSATION_WIDTH))
                        .flex_none()
                        .pb_2()
                        .when_some(
                            self.visible_run_state(),
                            |footer, state| footer.child(self.run_status(state, motion.run)),
                        )
                        .when_some(run_notice.map(str::to_owned), |footer, message| {
                            footer.child(
                                div()
                                    .mb_2()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .rounded(px(8.))
                                    .bg(rgba(CARD))
                                    .border_1()
                                    .border_color(rgba(LINE))
                                    .p_2()
                                    .child(dot(GOLD))
                                    .child(muted(message).min_w_0()),
                            )
                        })
                        .child(self.composer(layout.stacked, window, cx)),
                )
            })
    }

    fn visible_run_state(&self) -> Option<RunState> {
        self
            .transcript
            .activity
            .state
            .filter(|state| self.transcript.activity.active && *state != RunState::Idle)
    }

    fn run_status(&self, state: RunState, progress: f32) -> Div {
        let pill = div()
            .flex()
            .items_center()
            .gap(px(9.))
            .h(px(34.))
            .px(px(12.))
            .rounded(px(11.))
            .bg(rgba(CARD))
            .border_1()
            .border_color(rgba(LINE))
            .shadow_sm()
            .child(self.status_loader.clone())
            .child(
                div()
                    .text_size(px(13.5))
                    .line_height(px(18.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(TEXT))
                    .child(state_label(state)),
            );
        div()
            .flex()
            .items_start()
            .pb_2()
            .child(reveal(pill, progress, 0., 4., 0.2))
    }

    fn transcript_list(&self, motion: &MotionFrame, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        let entering_prompt = motion.prompt.filter(|_| !cx.reduce_motion());
        let list_element = list(self.list.clone(), move |index, _, app| {
            let desktop = entity.read(app);
            let committed = desktop.conversation_rows.get(index).copied();
            let message = match committed {
                Some(ConversationRow::Message(item)) => Some((item, &desktop.transcript.items[item])),
                None => desktop
                    .local_prompts
                    .get(index - desktop.conversation_rows.len())
                    .map(|row| (index, row)),
                _ => None,
            };
            match (message, committed) {
                (Some((item, row)), _) => {
                    let thinking = desktop.thinking(
                        &entity,
                        index,
                        row.id,
                        row.message.content.iter().filter_map(|part| match part {
                            Content::Reasoning { text } => Some(text.as_str()),
                            _ => None,
                        }),
                    );
                    let prompt_expanded = desktop.expanded_prompts.contains(&row.id);
                    let prompt_copied = desktop.copied_prompt == Some(row.id);
                    transcript_row(
                        row,
                        item,
                        thinking,
                        prompt_expanded,
                        prompt_copied,
                        entering_prompt
                            .filter(|(id, _)| *id == row.id)
                            .map_or(1., |(_, progress)| progress),
                        toggle_prompt(&entity, index, row.id),
                        copy_prompt_handler(&entity, row.id),
                        open_tool_detail(&entity, item),
                    )
                }
                (_, Some(ConversationRow::Activity {
                    first,
                    end,
                    expanded,
                })) => desktop.activity_group(&entity, index, first, end, expanded),
                _ => {
                    let has_preview = desktop.transcript.preview.as_ref().is_some_and(|preview| {
                        !preview.text.is_empty() || !preview.reasoning.trim().is_empty()
                    });
                    div()
                        .w_full()
                        .when(has_preview, |row| row.py_3())
                        .when_some(desktop.transcript.preview.as_ref(), |row, preview| {
                            row.when_some(
                                desktop.thinking(
                                    &entity,
                                    index,
                                    preview.id,
                                    [preview.reasoning.as_str()],
                                ),
                                |row, thinking| row.child(thinking),
                            )
                            .when(!preview.text.is_empty(), |row| {
                                row.child(
                                    TextView::markdown(
                                        SharedString::from(format!("preview-{}", preview.id)),
                                        preview.text.clone(),
                                    )
                                    .selectable(true)
                                    .text_size(px(15.))
                                    .line_height(px(24.)),
                                )
                            })
                        })
                }
            }
            .when(index == 0, |row| row.mt_4())
            .into_any_element()
        })
        .flex_1()
        .min_h_0()
        .w_full()
        .max_w(px(CONVERSATION_WIDTH))
        .pb_3();
        self.transcript_wheel
            .transcript(list_element, self.list.clone())
    }

    fn thinking<'a>(
        &self,
        entity: &Entity<Self>,
        index: usize,
        id: i64,
        text: impl IntoIterator<Item = &'a str>,
    ) -> Option<Div> {
        let mut text = text
            .into_iter()
            .filter(|part| !part.trim().is_empty())
            .peekable();
        text.peek()?;
        let expanded = self.expanded_thinking.contains(&id);
        let handle = entity.clone();
        Some(
            div()
                .w_full()
                .flex()
                .flex_col()
                .items_start()
                .pb_2()
                .child(
                    action_icon(
                        button(("thinking", index), "Thinking").ghost(),
                        if expanded { DOWN } else { RIGHT },
                    )
                    .aria_expanded(expanded)
                    .on_click(move |_, _, app| {
                        handle.update(app, |this, cx| {
                            if !this.expanded_thinking.remove(&id) {
                                this.expanded_thinking.insert(id);
                            }
                            this.list.splice(index..index + 1, 1);
                            cx.notify();
                        });
                    }),
                )
                .when(expanded, |panel| {
                    panel.child(
                        div()
                            .ml_2()
                            .p_3()
                            .rounded(px(8.))
                            .bg(rgba(CARD))
                            .border_1()
                            .border_color(rgba(LINE))
                            .flex()
                            .flex_col()
                            .gap_2()
                            .text_color(rgb(MUTED))
                            .children(text.enumerate().filter_map(|(part_ix, part)| {
                                let part = part.trim();
                                (!part.is_empty()).then(|| {
                                    SelectableText::new(
                                        SharedString::from(format!("think-{id}-{part_ix}")),
                                        part.to_owned(),
                                    )
                                })
                            })),
                    )
                }),
        )
    }

    fn activity_group(
        &self,
        entity: &Entity<Self>,
        index: usize,
        first: usize,
        end: usize,
        expanded: bool,
    ) -> Div {
        let items = &self.transcript.items[first..end];
        let mut thoughts = 0usize;
        let mut calls = 0usize;
        let mut results = 0usize;
        for row in items {
            let has_text = row
                .message
                .content
                .iter()
                .any(|part| matches!(part, Content::Text { text } if !text.trim().is_empty()));
            if !has_text
                && row
                    .message
                    .content
                    .iter()
                    .any(|part| matches!(part, Content::Reasoning { text } if !text.trim().is_empty()))
            {
                thoughts += 1;
            }
            for part in &row.message.content {
                match part {
                    Content::ToolCall(_) => calls += 1,
                    Content::ToolResult { .. } => results += 1,
                    _ => {}
                }
            }
        }
        let tools = calls.max(results);
        let label = activity_summary(thoughts, tools);
        let handle = entity.clone();
        div()
            .w_full()
            .flex()
            .flex_col()
            .items_start()
            .py_1()
            .child(
                action_icon(
                    button(("activity-group", first), label).ghost(),
                    if expanded { DOWN } else { RIGHT },
                )
                .aria_expanded(expanded)
                .on_click(move |_, _, app| {
                    handle.update(app, |this, cx| {
                        if let Some(ConversationRow::Activity { expanded, .. }) =
                            this.conversation_rows.get_mut(index)
                        {
                            *expanded = !*expanded;
                            this.list.splice(index..index + 1, 1);
                            cx.notify();
                        }
                    });
                }),
            )
            .when(expanded, |group| {
                group.child(
                    div()
                        .w_full()
                        .ml_3()
                        .pl_2()
                        .border_l_1()
                        .border_color(rgba(LINE))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .children(items.iter().enumerate().map(|(offset, row)| {
                            let item = first + offset;
                            if row.message.role == Role::Tool {
                                transcript_row(
                                    row,
                                    item,
                                    None,
                                    false,
                                    false,
                                    1.,
                                    |_, _, _| {},
                                    |_, _, _| {},
                                    open_tool_detail(entity, item),
                                )
                            } else {
                                let has_text = row.message.content.iter().any(|part| {
                                    matches!(part, Content::Text { text } if !text.trim().is_empty())
                                });
                                let reasoning = (!has_text).then(|| {
                                    row.message
                                        .content
                                        .iter()
                                        .enumerate()
                                        .filter_map(|(part_ix, part)| match part {
                                            Content::Reasoning { text }
                                                if !text.trim().is_empty() =>
                                            {
                                                Some(
                                                    div()
                                                        .p_2()
                                                        .rounded(px(7.))
                                                        .bg(rgba(CARD))
                                                        .border_1()
                                                        .border_color(rgba(LINE))
                                                        .text_color(rgb(MUTED))
                                                        .child(SelectableText::new(
                                                            SharedString::from(format!(
                                                                "activity-think-{}-{part_ix}",
                                                                row.id
                                                            )),
                                                            text.trim().to_owned(),
                                                        )),
                                                )
                                            }
                                            _ => None,
                                        })
                                        .collect::<Vec<_>>()
                                });
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .when_some(reasoning, |block, parts| block.children(parts))
                                    .children(row.message.content.iter().filter_map(|part| {
                                        match part {
                                            Content::ToolCall(call) => Some(tool_call_row(call)),
                                            _ => None,
                                        }
                                    }))
                            }
                        })),
                )
            })
    }
}

fn caption_button(
    id: &'static str,
    path: &'static str,
    area: WindowControlArea,
) -> impl IntoElement {
    div()
        .id(id)
        .window_control_area(area)
        .w(px(CAPTION_BUTTON_WIDTH))
        .h_full()
        .flex()
        .items_center()
        .justify_center()
        .text_color(rgb(TEXT))
        .hover(move |style| {
            if area == WindowControlArea::Close {
                style.bg(rgb(0xc42b1c)).text_color(rgb(0xffffff))
            } else {
                style.bg(rgba(HOVER)).text_color(rgb(TEXT))
            }
        })
        .child(icon(path, 18.))
}

#[allow(clippy::too_many_arguments)]
fn transcript_row(
    row: &TranscriptItem,
    index: usize,
    thinking: Option<Div>,
    prompt_expanded: bool,
    prompt_copied: bool,
    prompt_progress: f32,
    toggle_prompt: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    copy_prompt: impl Fn(String, &mut Window, &mut App) + 'static,
    show: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    let user_text = (row.message.role == Role::User).then(|| {
        row.message
            .content
            .iter()
            .filter_map(|part| match part {
                Content::Text { text } if !text.is_empty() => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    });
    let prompt_preview = user_text
        .as_deref()
        .and_then(collapsed_prompt_preview);
    let is_long_prompt = prompt_preview.is_some();

    let body = div()
        .flex()
        .flex_col()
        .gap_1()
        .min_w_0()
        .when_some(thinking, |body, thinking| body.child(thinking))
        .when(row.message.is_incomplete(), |body| {
            body.child(muted("Incomplete response").text_color(rgb(GOLD)))
        })
        .when_some(user_text.as_ref(), |body, full_text| {
            let shown = if !prompt_expanded {
                prompt_preview.as_deref().unwrap_or(full_text)
            } else {
                full_text
            };
            body.when(!shown.is_empty(), |body| {
                body.child(markdown(
                    shown,
                    format!("u-{}-{prompt_expanded}", row.id),
                ))
            })
            .when(is_long_prompt, |body| {
                body.child(
                    div().pt_1().flex().justify_end().child(
                        button(
                            ("toggle-prompt", index),
                            if prompt_expanded {
                                "Show less"
                            } else {
                                "Show more"
                            },
                        )
                        .ghost()
                        .small()
                        .text_color(rgb(MUTED))
                        .aria_expanded(prompt_expanded)
                        .on_click(toggle_prompt),
                    ),
                )
            })
        })
        .when(row.message.role != Role::User, |body| {
            body.children(
                row.message
                    .content
                    .iter()
                    .enumerate()
                    .filter_map(|(part_ix, part)| match part {
                        Content::Text { text } if !text.is_empty() => Some(
                            TextView::markdown(
                                SharedString::from(format!("msg-{}-{part_ix}", row.id)),
                                text.clone(),
                            )
                            .selectable(true)
                            .text_size(px(15.))
                            .line_height(px(24.))
                            .into_any_element(),
                        ),
                        Content::ToolResult { result, .. } => {
                            let status = result["status"]
                                .as_str()
                                .unwrap_or("Tool result")
                                .replace('_', " ");
                            let path = result
                                .pointer("/result/path")
                                .and_then(|path| path.as_str());
                            Some(
                                muted(path.map_or(status.clone(), |path| {
                                    format!("{status} · {path}")
                                }))
                                .into_any_element(),
                            )
                        }
                        _ => None,
                    }),
            )
        });
    match row.message.role {
        Role::User => {
            let copy_text = user_text.unwrap_or_default();
            let prompt = div()
                .flex()
                .flex_col()
                .items_end()
                .w_full()
                .pt_4()
                .pb_5()
                .gap_1()
                .child(
                    body.max_w(gpui_kit::relative(0.84))
                        .px_4()
                        .py_3()
                        .rounded(px(14.))
                        .border_1()
                        .border_color(rgba(LINE))
                        .bg(rgba(BUBBLE)),
                )
                .when(!copy_text.is_empty(), |wrap| {
                    wrap.child(
                        action_icon(
                            Button::new(("copy-prompt", index))
                                .ghost()
                                .xsmall()
                                .label(if prompt_copied { "Copied" } else { "Copy" })
                                .tooltip("Copy prompt"),
                            if prompt_copied { CHECK } else { COPY },
                        )
                        .text_color(rgb(if prompt_copied { SUCCESS } else { MUTED }))
                        .on_click(move |_, window, app| {
                            copy_prompt(copy_text.clone(), window, app);
                        }),
                    )
                });
            reveal(prompt, prompt_progress, -42., 16., 0.35)
        }
        Role::Tool => div().w_full().child(
            row_button(("tool-output", index), "Open tool output")
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(icon(RIGHT, 10.))
                        .child(body),
                )
                .on_click(show),
        ),
        _ => div().w_full().py_3().child(body),
    }
}

fn activity_summary(thoughts: usize, tools: usize) -> String {
    match (thoughts, tools) {
        (0, 0) => "Tool activity".to_owned(),
        (t, 0) => format!("{t} {}", if t == 1 { "thought" } else { "thoughts" }),
        (0, c) => format!("{c} {}", if c == 1 { "tool call" } else { "tool calls" }),
        (t, c) => format!(
            "{t} {}, {c} {}",
            if t == 1 { "thought" } else { "thoughts" },
            if c == 1 { "tool call" } else { "tool calls" }
        ),
    }
}

fn tool_call_row(call: &ToolCall) -> Div {
    let path = serde_json::from_str::<serde_json::Value>(&call.arguments)
        .ok()
        .and_then(|value| value["path"].as_str().map(str::to_owned));
    div()
        .flex()
        .items_center()
        .gap_2()
        .px_2()
        .py_1()
        .text_color(rgb(DIM))
        .child(icon(TERMINAL, 12.))
        .child(muted(call.name.replace('_', " ")))
        .when_some(path, |line, path| {
            line.child(
                muted(path)
                    .min_w_0()
                    .truncate()
                    .px_1()
                    .rounded(px(4.))
                    .bg(rgba(CARD)),
            )
        })
}

fn toggle_prompt(
    entity: &Entity<Desktop>,
    row_index: usize,
    id: i64,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let handle = entity.clone();
    move |_, _, app| {
        handle.update(app, |this, cx| {
            if !this.expanded_prompts.remove(&id) {
                this.expanded_prompts.insert(id);
            }
            this.list.splice(row_index..row_index + 1, 1);
            cx.notify();
        });
    }
}

fn copy_prompt_handler(
    entity: &Entity<Desktop>,
    id: i64,
) -> impl Fn(String, &mut Window, &mut App) + 'static {
    let handle = entity.clone();
    move |text, _, app| {
        handle.update(app, |this, cx| {
            this.copy_prompt(id, text, cx);
        });
    }
}

fn open_tool_detail(
    entity: &Entity<Desktop>,
    item: usize,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let handle = entity.clone();
    move |_, _, app| {
        handle.update(app, |this, cx| {
            this.detail = Some(item);
            this.artifact = None;
            this.artifact_loading = false;
            this.model_picker_open = false;
            this.right_pane = RightPane::Activity;
            cx.notify();
        });
    }
}

fn label(title: &'static str) -> Div {
    div()
        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
        .text_color(rgb(MUTED))
        .child(title)
}

fn token_field(name: &'static str, state: &Entity<gpui_kit::component::input::InputState>) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .child(muted(name))
        .child(
            div().w(px(124.)).child(
                Input::new(state)
                    .aria_label(name)
                    .small()
                    .text_size(px(UI_FONT_SIZE)),
            ),
        )
}

impl Desktop {
    fn model_picker(&self, width: f32, cx: &mut Context<Self>) -> Div {
        let filter = self
            .fields
            .model_search
            .read(cx)
            .value()
            .trim()
            .to_lowercase();
        let mut models = self
            .models
            .iter()
            .filter(|model| model.to_lowercase().contains(&filter))
            .peekable();
        let no_matches = models.peek().is_none() && !filter.is_empty();
        let locked = self.submitting || self.transcript.activity.active;
        panel(width)
            .child(panel_header("OpenRouter models").child(
                icon_button("close-models", CLOSE, "Close model picker").on_click(
                    cx.listener(|this, _, window, cx| this.toggle_model_picker(window, cx)),
                ),
            ))
            .child(
                div()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(title("OpenRouter API key"))
                            .when(!self.credential.is_empty(), |section| {
                                section.child(muted(self.credential.clone()))
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().flex_1().min_w_0().child(self.fields.key.clone()))
                            .child(
                                button("save-key", "Save key")
                                    .on_click(cx.listener(|this, _, _, cx| this.store_key(cx))),
                            ),
                    )
                    .child(
                        Input::new(&self.fields.model_search)
                            .aria_label("Search models")
                            .prefix(icon(SEARCH, 14.))
                            .small()
                            .text_size(px(UI_FONT_SIZE)),
                    ),
            )
            .child(
                self.models_scroll.vertical(
                    div()
                        .id("model-list")
                        .min_h_0()
                        .flex_1()
                        .px_3()
                        .pb_3()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .when(no_matches, |list| {
                            list.child(muted("No models match this search.").p_2())
                        })
                        .when(
                            self.models_loading && self.models.is_empty() && filter.is_empty(),
                            |list| {
                                list.children(skeleton_list_rows(
                                    &[220., 185., 245., 170., 210., 235., 165., 195.],
                                    14.,
                                    8.,
                                    7.,
                                ))
                            },
                        )
                        .when(
                            !self.models_loading && self.models.is_empty() && filter.is_empty(),
                            |list| list.child(muted("The model catalog is currently empty.").p_2()),
                        )
                        .children(models.map(|model| {
                            let selected = *model == self.model;
                            let model = model.clone();
                            let id = gpui_kit::SharedString::from(format!("model:{model}"));
                            row_button(id, model.clone())
                                .selected(selected)
                                .disabled(locked)
                                .child(div().w_full().min_w_0().truncate().child(model.clone()))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.choose_model(model.clone(), cx)
                                }))
                        })),
                ),
            )
            .child(
                div()
                    .flex_none()
                    .border_t_1()
                    .border_color(rgba(LINE))
                    .p_3()
                    .child(
                        row_button("token-limits", "Session token limits")
                            .aria_expanded(self.token_limits_open)
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .justify_between()
                                    .items_center()
                                    .child(title("Session token limits"))
                                    .child(icon(
                                        if self.token_limits_open { DOWN } else { RIGHT },
                                        14.,
                                    )),
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.token_limits_open = !this.token_limits_open;
                                cx.notify();
                            })),
                    )
                    .when(self.token_limits_open, |section| {
                        section.child(
                            div()
                                .p_2()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(muted(
                                    "Blank uses model limits and a 32,768-token reply cap.",
                                ))
                                .child(token_field("Model context", &self.fields.context_limit))
                                .child(token_field("Maximum input", &self.fields.input_limit))
                                .child(token_field("Maximum output", &self.fields.output_limit))
                                .child(
                                    button("save-token-limits", "Save limits")
                                        .disabled(locked)
                                        .on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.save_token_limits(cx)
                                            }),
                                        ),
                                ),
                        )
                    }),
            )
    }

    fn inspector(&self, width: f32, cx: &mut Context<Self>) -> Div {
        let detail = self
            .detail
            .and_then(|index| self.transcript.items.get(index))
            .or_else(|| {
                self.transcript
                    .latest_diff
                    .and_then(|id| self.transcript.items.iter().rev().find(|row| row.id == id))
            });
        let current = &self.inspector_body.read(cx).key;
        let detail_key = detail.map(|row| {
            (row.id, row.message.content.iter().any(|part| {
            matches!(part, Content::ToolResult { result, .. } if result["details_archived"] == true)
        }))
        });
        let digest = self.transcript.artifacts.get("diff");
        let artifact_matches = match (&self.artifact, &current.artifact) {
            (Some(a), Some(b)) => std::sync::Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if current.generation != self.generation
            || current.detail != detail_key
            || current.explicit_detail != self.detail.is_some()
            || current.decision != self.transcript.latest_decision
            || !current
                .approvals
                .iter()
                .copied()
                .eq(self.transcript.pending.keys().copied())
            || !artifact_matches
            || current.artifact_loading != self.artifact_loading
            || current.digest.as_ref() != digest
        {
            self.inspector_body.update(cx, |body, cx| {
                if body.key.generation != self.generation || body.key.detail != detail_key {
                    body.detail = detail.cloned();
                }
                if body.key.generation != self.generation
                    || !body.key.approvals.iter().copied().eq(self
                        .transcript
                        .pending
                        .keys()
                        .copied())
                {
                    body.approvals = self.transcript.pending.values().cloned().collect();
                }
                body.key = InspectorKey {
                    generation: self.generation,
                    detail: detail_key,
                    explicit_detail: self.detail.is_some(),
                    decision: self.transcript.latest_decision,
                    approvals: self.transcript.pending.keys().copied().collect(),
                    artifact: self.artifact.clone(),
                    artifact_loading: self.artifact_loading,
                    digest: digest.cloned(),
                };
                cx.notify();
            });
        }
        panel(width)
            .child(panel_header("Activity").child(
                icon_button("close-activity", CLOSE, "Close activity").on_click(
                    cx.listener(|this, _, _, cx| this.toggle_pane(RightPane::Activity, cx)),
                ),
            ))
            .child(
                self.inspector_body
                    .clone()
                    .cached(div().flex_1().min_h_0().w_full().style().clone()),
            )
    }
}

#[derive(Default)]
struct InspectorKey {
    generation: u64,
    detail: Option<(i64, bool)>,
    explicit_detail: bool,
    decision: Option<(i64, Decision)>,
    approvals: Vec<i64>,
    artifact: Option<std::sync::Arc<str>>,
    artifact_loading: bool,
    digest: Option<String>,
}

pub(super) struct InspectorBody {
    desktop: gpui_kit::WeakEntity<Desktop>,
    scroll: super::scroll::PaneScroll,
    key: InspectorKey,
    approvals: Vec<optimal::protocol::desktop::Approval>,
    detail: Option<TranscriptItem>,
}

impl InspectorBody {
    pub(super) fn new(
        desktop: gpui_kit::WeakEntity<Desktop>,
        scroll: super::scroll::PaneScroll,
    ) -> Self {
        Self {
            desktop,
            scroll,
            key: InspectorKey::default(),
            approvals: Vec::new(),
            detail: None,
        }
    }
}

impl Render for InspectorBody {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.scroll.vertical(
            div()
                .id("inspector")
                .size_full()
                .p_4()
                .flex()
                .flex_col()
                .gap_3()
                .when_some(self.key.decision, |pane, (id, decision)| {
                    pane.child(
                        div()
                            .text_color(rgb(if decision == Decision::Allow {
                                ACCENT
                            } else {
                                DANGER
                            }))
                            .child(format!(
                                "Approval {id} · {}",
                                if decision == Decision::Allow {
                                    "Allowed"
                                } else {
                                    "Denied"
                                }
                            )),
                    )
                })
                .children(self.approvals.iter().map(|approval| {
                    let id = approval.id;
                    let arguments = serde_json::to_string_pretty(approval.operation.arguments())
                        .unwrap_or_default();
                    div()
                        .p_3()
                        .rounded(px(9.))
                        .bg(rgba(WARNING_SURFACE))
                        .border_1()
                        .border_color(rgba(WARNING_BORDER))
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(rgb(GOLD))
                                .child(format!("Approve {}", approval.operation.name())),
                        )
                        .child(code(
                            &arguments,
                            SharedString::from(format!("approval-{id}")),
                        ))
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(button(("allow", id as usize), "Allow").on_click(
                                    resolve_approval(self.desktop.clone(), id, Decision::Allow),
                                ))
                                .child(button(("deny", id as usize), "Deny").on_click(
                                    resolve_approval(self.desktop.clone(), id, Decision::Deny),
                                )),
                        )
                }))
                .child(title(if self.key.explicit_detail {
                    "Tool output"
                } else {
                    "Changes"
                }))
                .when_some(self.key.artifact.as_ref(), |pane, text| {
                    pane.child(diff_text(text, "artifact-diff"))
                })
                .when(
                    self.key.artifact.is_none() && self.key.artifact_loading,
                    |pane| {
                        pane.child(skeleton_stack(&[260., 210., 290., 180., 240.], 12., 8.).py_2())
                    },
                )
                .when(
                    self.key.artifact.is_none() && !self.key.artifact_loading,
                    |pane| match &self.detail {
                        Some(row) => pane.child(detail_view(row)),
                        None => pane.child(
                            div()
                                .text_color(rgb(MUTED))
                                .child("Open a tool result to inspect its output."),
                        ),
                    },
                )
                .when_some(self.key.digest.clone(), |pane, digest| {
                    let desktop = self.desktop.clone();
                    pane.child(button("artifact", "Open latest saved patch").on_click(
                        move |_, _, app| {
                            let _ = desktop.update(app, |this, cx| {
                                if let Some(key) = this.selected.clone() {
                                    this.artifact = None;
                                    this.artifact_loading = true;
                                    this.send(
                                        Request::Artifact {
                                            digest: digest.clone(),
                                        },
                                        Reply::Artifact(key),
                                    );
                                    cx.notify();
                                }
                            });
                        },
                    ))
                }),
        )
    }
}

fn resolve_approval(
    desktop: gpui_kit::WeakEntity<Desktop>,
    id: i64,
    decision: Decision,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) {
    move |_, _, app| {
        let _ = desktop.update(app, |this, _| this.resolve(id, decision));
    }
}

fn state_label(state: RunState) -> &'static str {
    match state {
        RunState::Idle => "",
        RunState::PreparingContext => "Preparing context",
        RunState::WaitingForModel => "Waiting for model",
        RunState::StreamingResponse => "Responding",
        RunState::ValidatingTools => "Validating tools",
        RunState::AwaitingApproval => "Awaiting approval",
        RunState::ExecutingTools => "Executing tools",
        RunState::RecordingResults => "Recording results",
        RunState::Completed => "Completed",
        RunState::Cancelled => "Stopped",
        RunState::Interrupted => "Interrupted",
        RunState::Failed => "Failed",
        RunState::LimitReached => "Run limit reached",
    }
}

fn markdown(text: &str, scope: impl std::fmt::Display) -> Div {
    let mut out = div()
        .flex()
        .flex_col()
        .gap_2()
        .text_size(px(15.))
        .line_height(px(24.));
    let mut lines = text.split_inclusive('\n').peekable();
    let mut blocks = 0;
    while let Some(line) = lines.next() {
        blocks += 1;
        if blocks == 256 {
            return out.child(SelectableText::new(
                SharedString::from(format!("{scope}-rest")),
                format!("{line}{}", lines.collect::<String>()),
            ));
        }
        if line.trim_start().starts_with("```") {
            let mut block = String::new();
            for line in lines.by_ref() {
                if line.trim_start().starts_with("```") {
                    break;
                }
                block.push_str(line);
            }
            out = out.child(code(&block, SharedString::from(format!("{scope}-c-{blocks}"))));
            continue;
        }
        let text = line.trim();
        if let Some(heading) = text
            .strip_prefix("### ")
            .or_else(|| text.strip_prefix("## "))
            .or_else(|| text.strip_prefix("# "))
        {
            out = out.child(
                div()
                    .text_size(px(17.))
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .child(SelectableText::new(
                        SharedString::from(format!("{scope}-h-{blocks}")),
                        heading.to_owned(),
                    )),
            );
        } else if let Some(item) = text.strip_prefix("- ").or_else(|| text.strip_prefix("* ")) {
            out = out.child(div().pl_3().child(inline(
                SharedString::from(format!("{scope}-b-{blocks}")),
                &format!("• {item}"),
            )));
        } else {
            let mut paragraph = line.to_owned();
            while lines.peek().is_some_and(|line| {
                !["```", "# ", "## ", "### ", "- ", "* "]
                    .iter()
                    .any(|prefix| line.trim_start().starts_with(prefix))
            }) {
                paragraph.push_str(lines.next().expect("next paragraph line"));
            }
            out = out.child(inline(
                SharedString::from(format!("{scope}-p-{blocks}")),
                &paragraph,
            ));
        }
    }
    out
}

fn inline(id: SharedString, text: &str) -> SelectableText {
    let mut display = String::new();
    let mut highlights = Vec::new();
    let mut remaining = text;
    while let Some(index) = remaining.find(['*', '`']) {
        display.push_str(&remaining[..index]);
        remaining = &remaining[index..];
        let marker = if remaining.starts_with("**") {
            "**"
        } else {
            &remaining[..1]
        };
        let content = &remaining[marker.len()..];
        if let Some(end) = content.find(marker).filter(|end| *end > 0) {
            let start = display.len();
            display.push_str(&content[..end]);
            let style = if marker == "`" {
                gpui_kit::HighlightStyle {
                    color: Some(rgb(ACCENT).into()),
                    ..Default::default()
                }
            } else {
                gpui_kit::HighlightStyle {
                    font_weight: Some(gpui_kit::FontWeight::SEMIBOLD),
                    ..Default::default()
                }
            };
            highlights.push((start..display.len(), style));
            remaining = &content[end + marker.len()..];
        } else {
            display.push_str(marker);
            remaining = content;
        }
    }
    display.push_str(remaining);
    SelectableText::new(id, display).highlights(highlights)
}

fn code(text: &str, id: SharedString) -> Div {
    let content = text.trim_end_matches(['\r', '\n']);
    div()
        .font_family("Consolas")
        .text_size(px(UI_FONT_SIZE))
        .line_height(px(21.))
        .p_3()
        .rounded(px(8.))
        .border_1()
        .border_color(rgba(LINE))
        .bg(rgba(CODE_BG))
        .when(!content.is_empty(), |box_| {
            box_.child(SelectableText::new(id, content.to_owned()))
        })
}

fn diff_text(text: &str, scope: impl std::fmt::Display) -> Div {
    let mut lines = text.lines();
    let visible = lines
        .by_ref()
        .take(640)
        .enumerate()
        .map(|(line_ix, line)| {
            let color = if line.starts_with('+') {
                SUCCESS
            } else if line.starts_with('-') {
                DANGER
            } else {
                MUTED
            };
            let row = div().text_color(rgb(color));
            if line.is_empty() {
                row.h(px(20.))
            } else {
                row.child(SelectableText::new(
                    SharedString::from(format!("{scope}-d-{line_ix}")),
                    line.to_owned(),
                ))
            }
        })
        .collect::<Vec<_>>();
    let rest = lines.count();
    div()
        .font_family("Consolas")
        .flex()
        .flex_col()
        .bg(rgba(CODE_BG))
        .p_2()
        .rounded_md()
        .children(visible)
        .when(rest > 0, |pane| {
            let patch = text.to_owned();
            pane.child(
                button(
                    "copy-patch",
                    format!("Copy complete patch · {rest} more lines"),
                )
                .on_click(move |_, _, app| {
                    app.write_to_clipboard(gpui_kit::ClipboardItem::new_string(patch.clone()))
                }),
            )
        })
}

fn detail_view(row: &TranscriptItem) -> Div {
    let mut out = div().flex().flex_col().gap_2();
    for (part_ix, part) in row.message.content.iter().enumerate() {
        let Content::ToolResult { result, .. } = part else {
            continue;
        };
        if result["details_archived"] == true {
            out = out.child("Older output is available in session replay.");
            continue;
        }
        if let Some(status) = result["status"].as_str() {
            out = out.child(label("Outcome")).child(status.replace('_', " "));
        }
        for (title, name) in [
            ("Diff", "diff"),
            ("Staged", "staged"),
            ("Unstaged", "unstaged"),
            ("Git status", "porcelain"),
            ("Standard output", "stdout"),
            ("Standard error", "stderr"),
        ] {
            if let Some(text) = result["result"][name]
                .as_str()
                .filter(|text| !text.is_empty())
            {
                let id = SharedString::from(format!("detail-{}-{part_ix}-{name}", row.id));
                out = out.child(label(title)).child(
                    if matches!(name, "diff" | "staged" | "unstaged") {
                        diff_text(text, id)
                    } else {
                        code(text, id)
                    },
                );
            }
        }
        if let Some(exit) = result["result"]["exit_code"].as_i64() {
            out = out.child(format!("Exit code {exit}"));
        }
        if let Some(message) = result["message"].as_str() {
            out = out.child(message.to_owned());
        }
    }
    out
}

const PROMPT_MAX_LINES: usize = 6;
const PROMPT_MAX_CHARS: usize = 420;
const PROMPT_WRAP_CHARS: usize = 74;

fn collapsed_prompt_preview(text: &str) -> Option<String> {
    let mut visual_lines = 0usize;
    let mut total_chars = 0usize;
    let mut cut_byte = None;
    let mut offset = 0usize;

    for raw_line in text.split_inclusive('\n') {
        let content = raw_line.trim_end_matches(['\r', '\n']);
        let content_chars = content.chars().count();
        let line_visual = content_chars.max(1).div_ceil(PROMPT_WRAP_CHARS);
        let raw_chars = raw_line.chars().count();

        if cut_byte.is_none()
            && (visual_lines + line_visual > PROMPT_MAX_LINES
                || total_chars + raw_chars > PROMPT_MAX_CHARS)
        {
            let rem_lines = PROMPT_MAX_LINES.saturating_sub(visual_lines);
            let rem_chars = PROMPT_MAX_CHARS.saturating_sub(total_chars);
            let budget = (rem_lines * PROMPT_WRAP_CHARS).min(rem_chars);
            if budget == 0 {
                cut_byte = Some(offset);
            } else {
                let mut byte_in_line = content
                    .char_indices()
                    .nth(budget)
                    .map_or(content.len(), |(idx, _)| idx);
                if let Some(space) = content[..byte_in_line].rfind(char::is_whitespace)
                    && space >= byte_in_line / 2
                {
                    byte_in_line = space;
                }
                cut_byte = Some(offset + byte_in_line);
            }
        }

        visual_lines += line_visual;
        total_chars += raw_chars;
        offset += raw_line.len();
    }

    let cut = cut_byte?;
    let trimmed = text[..cut].trim_end();
    if trimmed.is_empty() {
        return None;
    }
    Some(format!("{trimmed}…"))
}

#[cfg(test)]
mod prompt_preview_tests {
    use super::*;

    #[test]
    fn short_prompts_are_not_capped() {
        assert_eq!(collapsed_prompt_preview("Fix the build error."), None);
        assert_eq!(
            collapsed_prompt_preview("Line 1\nLine 2\nLine 3\nLine 4\nLine 5"),
            None
        );
    }

    #[test]
    fn multiline_prompts_are_capped_with_ellipsis() {
        let long = (1..=12)
            .map(|i| format!("- Rule number {i} for testing"))
            .collect::<Vec<_>>()
            .join("\n");
        let preview = collapsed_prompt_preview(&long).expect("expected capped preview");
        assert!(preview.ends_with('…'));
        assert!(preview.lines().count() <= PROMPT_MAX_LINES);
        assert!(preview.contains("Rule number 1"));
        assert!(!preview.contains("Rule number 12"));
    }

    #[test]
    fn single_long_paragraph_breaks_cleanly_on_utf8_word_boundary() {
        let long = "Inspect the workspace carefully and verify every detail — ".repeat(15);
        let preview = collapsed_prompt_preview(&long).expect("expected capped preview");
        assert!(preview.ends_with('…'));
        assert!(preview.chars().count() <= PROMPT_MAX_CHARS + 1);
    }

    #[test]
    fn status_loader_keeps_all_sixteen_dots_within_visible_alpha_bounds() {
        for step in 0..8 {
            let alphas = status_loader_alphas(step as f32 * 0.25);
            assert!(alphas.iter().all(|&alpha| (0x2a..=0xf0).contains(&alpha)));
            assert!(alphas.iter().max() > alphas.iter().min());
        }
    }
}
