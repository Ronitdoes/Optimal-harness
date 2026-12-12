use super::{
    ConversationRow, Desktop, Reply, RightPane, SmokeMode, attachments, code_view, diff_view,
    history::RowMeasurement,
    markdown::Markdown,
    motion::{
        COMPACT_WIDTH, Dock, Entrances, Layout, MAX_RIGHT_WIDTH, MAX_SESSIONS_WIDTH,
        MAX_TERMINAL_HEIGHT, MIN_CONVERSATION_WIDTH, MIN_PREVIEW_WIDTH, MIN_RIGHT_WIDTH,
        MIN_SESSIONS_WIDTH, MIN_TERMINAL_HEIGHT, MotionFrame, SESSIONS_WIDTH, SPLIT_WIDTH,
        TERMINAL_DEFAULT_HEIGHT, reveal,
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
    tooltip::Tooltip,
};
use gpui_kit::{
    App, Axis, Bounds, BoxShadow, ClickEvent, Context, Div, DragMoveEvent, Entity, FocusHandle,
    Focusable, Font, FontWeight, Hsla, IntoElement, KeyDownEvent, ObjectFit, Pixels, Render, Rgba,
    ShapedLine, SharedString, TextRun, Window, WindowControlArea, canvas, div, fill, img, list,
    point, prelude::*, px, rgb, rgba, size,
};
use optimal::{
    agent::RunState,
    model::{Content, Role, ToolCall},
    presentation::{StatusTone, tool_status},
    protocol::desktop::{Request, TranscriptItem},
    tools::Decision,
};
use std::{
    cell::Cell,
    f32::consts::PI,
    path::Path,
    rc::Rc,
    time::{Duration, Instant},
};

const CONVERSATION_WIDTH: f32 = 744.;
const SESSIONS_INSET: f32 = 5.;
const CAPTION_BUTTON_WIDTH: f32 = 46.;
const LOADER_FRAME_MS: u64 = 33;
const SHIMMER_CYCLE_SECS: f32 = 1.75;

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

struct ShimmerCache {
    text: SharedString,
    font: Font,
    font_size: Pixels,
    shaped: ShapedLine,
}

/// Renders muted grey status text with a seamless left-to-right white glyph shimmer while active.
pub(super) struct ShimmerText {
    text: SharedString,
    active: bool,
    font_weight: FontWeight,
    font_size: Pixels,
    line_height: Pixels,
    base_color: u32,
    peak_color: u32,
    paused_color: u32,
    started: Instant,
    tick_scheduled: Rc<Cell<bool>>,
    cached: Option<ShimmerCache>,
}

impl ShimmerText {
    pub(super) fn new(
        font_weight: FontWeight,
        font_size: Pixels,
        line_height: Pixels,
        base_color: u32,
        peak_color: u32,
        paused_color: u32,
    ) -> Self {
        Self {
            text: SharedString::default(),
            active: false,
            font_weight,
            font_size,
            line_height,
            base_color,
            peak_color,
            paused_color,
            started: Instant::now(),
            tick_scheduled: Rc::new(Cell::new(false)),
            cached: None,
        }
    }

    pub(super) fn sync(&mut self, text: &str, active: bool) {
        if active && !self.active {
            self.started = Instant::now();
        }
        if self.text.as_ref() != text {
            self.text = text.to_owned().into();
            self.cached = None;
        }
        self.active = active;
    }

    fn ensure_shaped(&mut self, window: &Window) -> Option<&ShapedLine> {
        if self.text.is_empty() {
            return None;
        }
        let mut font = window.text_style().font();
        font.weight = self.font_weight;
        let stale = self.cached.as_ref().is_none_or(|cache| {
            cache.text != self.text || cache.font != font || cache.font_size != self.font_size
        });
        if stale {
            let run = TextRun {
                len: self.text.len(),
                font: font.clone(),
                color: rgb(self.base_color).into(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let shaped =
                window
                    .text_system()
                    .shape_line(self.text.clone(), self.font_size, &[run], None);
            self.cached = Some(ShimmerCache {
                text: self.text.clone(),
                font,
                font_size: self.font_size,
                shaped,
            });
        }
        self.cached.as_ref().map(|cache| &cache.shaped)
    }
}

pub(super) fn is_active_execution_state(state: RunState) -> bool {
    matches!(
        state,
        RunState::PreparingContext
            | RunState::WaitingForModel
            | RunState::StreamingResponse
            | RunState::ValidatingTools
            | RunState::ExecutingTools
            | RunState::RecordingResults
    )
}

fn shimmer_intensity(glyph_center_x: f32, line_width: f32, progress: f32) -> f32 {
    if line_width <= 0.0 {
        return 0.0;
    }
    let band_half = (line_width * 0.45).max(48.0);
    let t = progress.rem_euclid(1.0);
    let center_x = -band_half + t * (line_width + 2.0 * band_half);
    let dist = ((glyph_center_x - center_x).abs() / band_half).min(1.0);
    let hann = 0.5 * (1.0 + (PI * dist).cos());
    hann.powf(1.2)
}

fn lerp_rgb_hex(base: u32, peak: u32, intensity: f32) -> Hsla {
    let t = intensity.clamp(0.0, 1.0);
    let channel = |hex: u32, shift: u32| ((hex >> shift) & 0xff) as f32 / 255.0;
    let mix = |a: f32, b: f32| a + (b - a) * t;
    Rgba {
        r: mix(channel(base, 16), channel(peak, 16)),
        g: mix(channel(base, 8), channel(peak, 8)),
        b: mix(channel(base, 0), channel(peak, 0)),
        a: 1.0,
    }
    .into()
}

impl Render for ShimmerText {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let reduced = cx.reduce_motion() || super::motion::reduced_motion();
        let animate = self.active && !reduced && window.is_window_active() && !self.text.is_empty();
        if animate && !self.tick_scheduled.get() {
            self.tick_scheduled.set(true);
            let scheduled = Rc::clone(&self.tick_scheduled);
            let timer = cx
                .background_executor()
                .timer(Duration::from_millis(LOADER_FRAME_MS));
            cx.spawn(async move |this, cx| {
                timer.await;
                scheduled.set(false);
                let _ = this.update(cx, |this, cx| {
                    if this.active {
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        let progress = if animate {
            (self.started.elapsed().as_secs_f32() / SHIMMER_CYCLE_SECS).fract()
        } else {
            0.0
        };
        let line_height = self.line_height;
        let base_color = self.base_color;
        let peak_color = self.peak_color;
        let static_color: Hsla = rgb(if self.active {
            self.base_color
        } else {
            self.paused_color
        })
        .into();

        let Some(shaped) = self.ensure_shaped(window).cloned() else {
            return canvas(|_, _, _| (), |_, (), _, _| {})
                .w(px(0.))
                .h(line_height)
                .flex_none();
        };
        let width = shaped.width;

        canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                let padding_top = (line_height - shaped.ascent - shaped.descent) / 2.0;
                let baseline_y = bounds.origin.y + padding_top + shaped.ascent;
                let total_width = f32::from(shaped.width);
                for run in &shaped.runs {
                    for (glyph_ix, glyph) in run.glyphs.iter().enumerate() {
                        let color = if animate {
                            let next_x = run
                                .glyphs
                                .get(glyph_ix + 1)
                                .map(|next| next.position.x)
                                .unwrap_or(shaped.width)
                                .max(glyph.position.x);
                            let center_x = f32::from(glyph.position.x + next_x) * 0.5;
                            let intensity = shimmer_intensity(center_x, total_width, progress);
                            lerp_rgb_hex(base_color, peak_color, intensity)
                        } else {
                            static_color
                        };
                        let glyph_origin = point(
                            bounds.origin.x + glyph.position.x,
                            baseline_y + glyph.position.y,
                        );
                        if glyph.is_emoji {
                            let _ = window.paint_emoji(
                                glyph_origin,
                                run.font_id,
                                glyph.id,
                                shaped.font_size,
                            );
                        } else {
                            let _ = window.paint_glyph(
                                glyph_origin,
                                run.font_id,
                                glyph.id,
                                shaped.font_size,
                                color,
                            );
                        }
                    }
                }
            },
        )
        .w(width)
        .h(line_height)
        .flex_none()
    }
}

#[derive(Clone, Copy)]
enum ResizeTarget {
    Sessions,
    Split,
    Right,
    Terminal,
}

struct EmptyDrag;

impl Render for EmptyDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

fn terminal_resize_divider(cx: &mut Context<Desktop>) -> Div {
    div()
        .h(px(4.))
        .w_full()
        .flex_none()
        .flex()
        .items_center()
        .child(
            div().relative().h(px(1.)).w_full().child(
                resize_handle("resize-terminal", Axis::Vertical)
                    .with_appearance(std::rc::Rc::new(|handle: &ResizeHandleContext, _, _| {
                        let (width, color, alpha) = match handle.state() {
                            ResizeHandleState::Idle => {
                                return Some(div().h(px(1.)).w_full().into_any_element());
                            }
                            ResizeHandleState::Hovered => (36., 0x737373, 0.75),
                            ResizeHandleState::Pressed | ResizeHandleState::Dragging => {
                                (64., ACCENT, 0.95)
                            }
                        };
                        Some(
                            div()
                                .flex_none()
                                .h(px(1.))
                                .w_full()
                                .flex()
                                .justify_center()
                                .items_center()
                                .child(
                                    div()
                                        .flex_none()
                                        .h(px(3.))
                                        .w(px(width))
                                        .rounded_full()
                                        .bg(rgb(color))
                                        .opacity(alpha),
                                )
                                .into_any_element(),
                        )
                    }))
                    .on_drag(
                        ResizeTarget::Terminal,
                        |_, _, _, cx| cx.new(|_| EmptyDrag),
                    )
                    .on_mouse_down(gpui_kit::MouseButton::Left, |event, _, cx| {
                        if event.click_count >= 2 {
                            cx.stop_propagation();
                        }
                    })
                    .on_click(cx.listener(|this, event: &ClickEvent, _, cx| {
                        if event.click_count() >= 2 {
                            this.terminal_height = TERMINAL_DEFAULT_HEIGHT;
                            cx.notify();
                        }
                    })),
            ),
        )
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
                    .with_appearance(std::rc::Rc::new(|handle: &ResizeHandleContext, _, _| {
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
                    }))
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
        self.sync_question_drafts(window, cx);
        self.smoke_rendered_rows.get_mut().clear();
        self.record_smoke_render();
        let layout = self.layout_for(window);
        let previous = self.layout.replace(layout);
        if let Some(previous) = previous {
            if previous.right != layout.right {
                match previous.right {
                    Some(Dock::Files) => self.tree_scroll.wheel.cancel(),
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
        self.sync_status_shimmers(cx);
        let empty = self.transcript.items.is_empty()
            && self.transcript.plans.is_empty()
            && self.transcript.questions.is_empty()
            && self.transcript.task_lists.is_empty()
            && self.local_prompts.is_empty()
            && self.transcript.preview.is_none()
            && !self.transcript.activity.active
            && (self.selected.is_none() || self.history.seeded);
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
                Dock::Models => self.model_picker(layout.right_width, cx),
            };
            reveal(panel, motion.dock_body, 12., 0., 0.72)
        });
        let editor = self
            .run_diff_preview(cx)
            .or_else(|| self.plan_preview(cx))
            .or_else(|| self.file_preview(cx))
            .map(|editor| {
                reveal(editor, motion.preview, 16., 0., 0.68).track_focus(&self.focus.preview)
            });
        let show_sessions = motion.sessions_width > 0.01;
        let show_conversation = layout.show_conversation();
        let show_editor = editor.is_some();
        let show_right = motion.right_width > 0.01;
        if layout.right != Some(Dock::Models) {
            self.model_picker_focus = None;
        } else if show_right && let Some(focus) = self.model_picker_focus.take() {
            focus.focus(window, cx);
        }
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
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .child(
                                div()
                                    .flex_1()
                                    .min_h_0()
                                    .w_full()
                                    .flex()
                                    .overflow_hidden()
                                    .when(show_conversation, |shell| {
                                        shell.child(
                                            self.conversation(layout, empty, &motion, window, cx),
                                        )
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
                                    .children(editor),
                            )
                            .when_some(
                                self.terminal.as_ref().filter(|_| self.terminal_open),
                                |col, terminal| {
                                    col.child(terminal_resize_divider(cx)).child(
                                        div()
                                            .h(px(self.terminal_height))
                                            .w_full()
                                            .flex_none()
                                            .child(terminal.clone()),
                                    )
                                },
                            ),
                    )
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
                RightPane::Files => Some(Dock::Files),
            }
        };
        Layout::with_widths(
            window.viewport_size().width.into(),
            self.sessions_open,
            right,
            self.files.is_preview_open() || self.diff_preview.is_some() || self.plan_preview.is_some(),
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
            ResizeTarget::Terminal => {
                let vh = f32::from(window.viewport_size().height);
                let y = f32::from(event.event.position.y);
                let max_h = (vh - 180.).clamp(MIN_TERMINAL_HEIGHT, MAX_TERMINAL_HEIGHT);
                self.terminal_height = (vh - 7. - y).clamp(MIN_TERMINAL_HEIGHT, max_h);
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
            ("`" | "quoteleft", true) => self.toggle_terminal(window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    pub(super) fn toggle_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.terminal_open = !self.terminal_open;
        if self.terminal_open {
            let cwd = if self.workspace.is_empty() {
                std::env::current_dir().unwrap_or_default()
            } else {
                std::path::PathBuf::from(&self.workspace)
            };
            let terminal = if let Some(existing) = &self.terminal {
                let entity = existing.clone();
                entity.update(cx, |pane, _| pane.sync_workspace(&cwd));
                entity
            } else {
                let created = cx.new(|cx| super::terminal::TerminalPane::new(cwd, window, cx));
                cx.subscribe(&created, |this, _, _: &super::terminal::CloseTerminal, cx| {
                    this.terminal_open = false;
                    cx.notify();
                })
                .detach();
                self.terminal = Some(created.clone());
                created
            };
            terminal.update(cx, |pane, cx| pane.focus(window, cx));
        } else {
            self.focus_prompt(window, cx);
        }
        cx.notify();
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
            self.close_run_diff_preview();
            self.close_plan_preview();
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
        let files_selected = self.right_pane == RightPane::Files && !self.model_picker_open;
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
                    )
                    .child(
                        icon_button("toggle-terminal", TERMINAL, "Toggle terminal (Ctrl+`)")
                            .size(px(30.))
                            .selected(self.terminal_open)
                            .toggled(self.terminal_open)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_terminal(window, cx);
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
                                .child(div().w_full().min_w_0().flex().items_center().child(
                                    div().min_w_0().truncate().line_height(px(20.)).child(name),
                                ))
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
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.close_session_tab(close_key.clone(), window, cx)
                                    },
                                )),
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
                let scrolled_up = self.history_has_newer()
                    || (!self.list.is_following_tail()
                        && !matches!(end_state, Some(true))
                        && (end_state == Some(false)
                            || self.list.max_offset_for_scrollbar().y > px(1.)));
                pane.child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        .child(self.transcript_list(motion, cx))
                        .when(self.loading_older(), |pane| {
                            pane.child(
                                div()
                                    .absolute()
                                    .top_1()
                                    .left_0()
                                    .right_0()
                                    .flex()
                                    .justify_center()
                                    .child(
                                        div()
                                            .rounded(px(8.))
                                            .px_2()
                                            .py_1()
                                            .bg(rgba(CARD))
                                            .child(muted("Loading earlier messages…")),
                                    ),
                            )
                        })
                        .when(scrolled_up, |pane| {
                            let bottom = if layout.stacked && self.visible_run_state().is_some() {
                                px(46.)
                            } else {
                                px(12.)
                            };
                            pane.child(
                                div()
                                    .absolute()
                                    .bottom(bottom)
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
                                                    if this.history_has_newer() {
                                                        this.scroll_to_bottom(cx);
                                                    } else {
                                                        this.transcript_wheel.to_bottom(
                                                            this.list.clone(),
                                                            cx.entity_id(),
                                                            window,
                                                            cx,
                                                        );
                                                    }
                                                })),
                                            ),
                                    ),
                            )
                        })
                        .when_some(self.visible_run_state(), |pane, state| {
                            pane.child(
                                div()
                                    .absolute()
                                    .bottom_0()
                                    .left_0()
                                    .right_0()
                                    .flex()
                                    .justify_center()
                                    .child(
                                        div()
                                            .w_full()
                                            .max_w(px(CONVERSATION_WIDTH))
                                            .child(self.run_status(state, motion.run)),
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
                        .when_some(self.pending_approvals_panel(cx), |footer, approvals| {
                            footer.child(approvals)
                        })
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

    fn sync_status_shimmers(&mut self, cx: &mut Context<Self>) {
        let visible_state = self.visible_run_state();
        let (status_label, status_active) = match visible_state {
            Some(state) => (
                state_label(state),
                self.transcript.activity.active && is_active_execution_state(state),
            ),
            None => ("", false),
        };
        self.status_shimmer.update(cx, |shimmer, _| {
            shimmer.sync(status_label, status_active);
        });
        self.drafting_shimmer.update(cx, |shimmer, _| {
            shimmer.sync(
                optimal::planning::PlanStatus::Drafting.label(),
                self.transcript.activity.active,
            );
        });
        let thinking_active = self.transcript.activity.active
            && self.transcript.preview.as_ref().is_some_and(|preview| {
                !preview.reasoning.trim().is_empty()
                    && preview.text.is_empty()
                    && preview.plan_draft.is_none()
            });
        self.thinking_shimmer.update(cx, |shimmer, _| {
            shimmer.sync("Thinking", thinking_active);
        });
        let active_tools = &self.transcript.activity.active_tools;
        self.live_tool_shimmers
            .retain(|id, _| active_tools.iter().any(|tool| tool.id == *id && is_command_tool(&tool.name)));
        for tool in active_tools {
            if !is_command_tool(&tool.name) {
                continue;
            }
            let summary = compact_command_text(&tool.arguments)
                .map_or_else(|| "Running command".to_owned(), |cmd| format!("Running {cmd}"));
            let active = self.transcript.activity.active;
            let entity = self
                .live_tool_shimmers
                .entry(tool.id.clone())
                .or_insert_with(|| {
                    cx.new(|_| {
                        ShimmerText::new(
                            FontWeight::MEDIUM,
                            px(13.),
                            px(18.),
                            MUTED,
                            TEXT,
                            MUTED,
                        )
                    })
                });
            entity.update(cx, |shimmer, _| {
                shimmer.sync(&summary, active);
            });
        }
    }

    pub(super) fn visible_run_state(&self) -> Option<RunState> {
        visible_activity_state(
            self.has_pending_questions(),
            self.transcript.activity.active,
            self.transcript.activity.state,
        )
    }

    pub(super) fn status_box(&self, state: RunState) -> Div {
        div()
            .max_w_full()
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
            .when(is_active_execution_state(state), |box_| {
                box_.child(self.status_loader.clone())
            })
            .child(div().min_w_0().overflow_hidden().child(self.status_shimmer.clone()))
    }

    fn run_status(&self, state: RunState, progress: f32) -> Div {
        div().flex().items_start().pb_2().child(reveal(
            self.status_box(state),
            progress,
            0.,
            4.,
            0.2,
        ))
    }

    fn transcript_list(&self, motion: &MotionFrame, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        let desktop_ref = entity.downgrade();
        let compact = self.layout.is_some_and(|layout| layout.stacked);
        let measure_smoke = self
            .smoke
            .as_ref()
            .is_some_and(|smoke| matches!(smoke.mode, SmokeMode::Conversation { long: true }));
        let entering_prompt = motion.prompt.filter(|_| !cx.reduce_motion());
        let list_element = list(self.list.clone(), move |index, _, app| {
            let desktop = entity.read(app);
            if measure_smoke {
                desktop.smoke_rendered_rows.borrow_mut().insert(index);
            }
            let committed = desktop.conversation_rows.get(index).copied();
            let message = match committed {
                Some(ConversationRow::Message(item)) => Some(&desktop.transcript.items[item]),
                None if desktop.visible_local_prompt_count() > 0 => desktop
                    .local_prompts
                    .get(index - desktop.conversation_rows.len()),
                _ => None,
            };
            let row = match (message, committed) {
                (
                    _,
                    Some(ConversationRow::TurnSummary {
                        run_id,
                        duration_ms,
                        expanded,
                        ..
                    }),
                ) => desktop.turn_summary_row(&entity, run_id, duration_ms, expanded),
                (_, Some(ConversationRow::CheckpointSummary { run_id, .. })) => {
                    if let Some(summary) = desktop.transcript.run_summaries.get(&run_id) {
                        div().w_full().py_2().child(desktop.run_edit_summary_card(
                            summary,
                            &entity,
                            compact,
                        ))
                    } else {
                        div()
                    }
                }
                (Some(row), _) if diff_view::has_cards(row) => {
                    desktop.inline_diff_row(&entity, row)
                }
                (Some(row), _) => {
                    let suppress_thinking = row.run_id.is_some_and(|run_id| {
                        desktop.transcript.runs.get(&run_id).is_some_and(|info| {
                            info.has_intermediate
                                && info.final_event_id == Some(row.event_id)
                                && !desktop.expanded_turns.contains(&run_id)
                        })
                    });
                    let thinking = if suppress_thinking {
                        None
                    } else {
                        desktop.thinking(
                            &entity,
                            row.id,
                            row.message.content.iter().filter_map(|part| match part {
                                Content::Reasoning { text } => Some(text.as_str()),
                                _ => None,
                            }),
                        )
                    };
                    let prompt_expanded = desktop.expanded_prompts.contains(&row.id);
                    let prompt_copied = desktop.copied_prompt == Some(row.id);
                    transcript_row(
                        row,
                        RowMeasurement(entity.downgrade(), row.id),
                        thinking,
                        prompt_expanded,
                        prompt_copied,
                        entering_prompt
                            .filter(|(id, _)| *id == row.id)
                            .map_or(1., |(_, progress)| progress),
                        toggle_prompt(&entity, row.id),
                        copy_prompt_handler(&entity, row.id),
                        open_tool_detail(&entity, row),
                    )
                }
                (
                    _,
                    Some(ConversationRow::Activity {
                        first,
                        end,
                        id,
                        expanded,
                    }),
                ) => desktop.activity_group(&entity, id, first, end, expanded),
                (_, Some(ConversationRow::ActivityItem(item))) => {
                    desktop.activity_item(&entity, &desktop.transcript.items[item])
                }
                (_, Some(ConversationRow::PlanCard(idx))) => {
                    desktop.plan_card(&desktop.transcript.plans[idx], &entity, app)
                }
                (_, Some(ConversationRow::QuestionCard { id, .. })) => {
                    desktop.transcript.questions.iter().find(|card| card.id == id)
                        .map_or_else(div, |card| desktop.question_card(card, &entity, app))
                }
                (_, Some(ConversationRow::TaskListCard(idx))) => {
                    let list = &desktop.transcript.task_lists[idx];
                    let latest_run = desktop
                        .transcript
                        .task_lists
                        .iter()
                        .map(|l| l.run_id)
                        .chain(desktop.transcript.items.iter().filter_map(|i| i.run_id))
                        .max();
                    let animate_active = desktop.transcript.activity.active
                        && !desktop.transcript.runs.contains_key(&list.run_id)
                        && Some(list.run_id) == latest_run;
                    desktop.task_list_card(list, animate_active, &entity)
                }
                _ => {
                    let live_commands: Vec<_> = desktop
                        .transcript
                        .activity
                        .active_tools
                        .iter()
                        .filter(|tool| is_command_tool(&tool.name))
                        .collect();
                    let has_preview = desktop.transcript.preview.as_ref().is_some_and(|preview| {
                        !preview.text.is_empty()
                            || !preview.reasoning.trim().is_empty()
                            || preview.plan_draft.is_some()
                    });
                    div()
                        .w_full()
                        .when(has_preview || !live_commands.is_empty(), |row| row.py_2())
                        .flex()
                        .flex_col()
                        .gap_2()
                        .when_some(desktop.transcript.preview.as_ref(), |row, preview| {
                            row.when_some(
                                desktop.thinking(&entity, preview.id, [preview.reasoning.as_str()]),
                                |row, thinking| row.child(thinking),
                            )
                            .when(!preview.text.is_empty(), |row| {
                                row.child(Markdown::new(
                                    &preview.text,
                                    format!("preview-{}", preview.id),
                                    RowMeasurement(entity.downgrade(), preview.id),
                                ))
                            })
                            .when_some(preview.plan_draft.as_ref(), |row, draft| {
                                row.child(desktop.drafting_plan_card(draft))
                            })
                        })
                        .children(live_commands.into_iter().filter_map(|tool| {
                            let shimmer = desktop.live_tool_shimmers.get(&tool.id)?.clone();
                            let raw_command = raw_command_text(&tool.arguments)?;
                            let subdir = command_subdir(&tool.arguments);
                            let cwd_label =
                                command_cwd_label(&desktop.workspace_name(), subdir.as_deref());
                            let expanded = desktop.expanded_commands.contains(&tool.id);
                            let toggle_id = tool.id.clone();
                            let handle = entity.clone();
                            Some(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.))
                                    .child(
                                        div()
                                            .w_full()
                                            .min_w_0()
                                            .flex()
                                            .items_center()
                                            .child(
                                                div()
                                                    .id(SharedString::from(format!(
                                                        "live-cmd-toggle-{}",
                                                        tool.id
                                                    )))
                                                    .max_w_full()
                                                    .min_w_0()
                                                    .min_h(px(26.))
                                                    .px(px(6.))
                                                    .py(px(3.))
                                                    .rounded(px(6.))
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(6.))
                                                    .cursor_pointer()
                                                    .hover(|style| style.bg(rgba(NAV_HOVER)))
                                                    .active(|style| style.bg(rgba(PRESSED)))
                                                    .tooltip({
                                                        let tip = raw_command.clone();
                                                        move |window, app| {
                                                            Tooltip::new(tip.clone())
                                                                .build(window, app)
                                                        }
                                                    })
                                                    .on_click(move |_, _, app| {
                                                        let call_id = toggle_id.clone();
                                                        handle.update(app, |this, cx| {
                                                            this.toggle_live_command(call_id);
                                                            cx.notify();
                                                        });
                                                    })
                                                    .child(
                                                        div()
                                                            .min_w_0()
                                                            .overflow_hidden()
                                                            .child(shimmer),
                                                    )
                                                    .child(
                                                        icon(
                                                            if expanded { DOWN } else { RIGHT },
                                                            13.,
                                                        )
                                                        .flex_none()
                                                        .text_color(rgb(MUTED)),
                                                    ),
                                            ),
                                    )
                                    .when(expanded, |col| {
                                        col.child(code_view::command_card(
                                            SharedString::from(format!("live-cmd-{}", tool.id)),
                                            cwd_label,
                                            raw_command,
                                            String::new(),
                                            String::new(),
                                            None,
                                        ))
                                    }),
                            )
                        }))
                }
            };
            // Keep the list's scroll surface wide while centering its content.
            div()
                .w_full()
                .flex()
                .justify_center()
                .child(div().w_full().min_w_0().max_w(px(CONVERSATION_WIDTH)).child(row))
                .into_any_element()
        })
        .flex_1()
        .min_h_0()
        .w_full()
        .pt_4()
        .pb(if self.visible_run_state().is_some() {
            px(44.)
        } else {
            px(12.)
        });
        self.transcript_wheel.transcript(
            list_element,
            self.list.clone(),
            desktop_ref,
            self.generation,
        )
    }

    fn thinking<'a>(
        &self,
        entity: &Entity<Self>,
        id: i64,
        text: impl IntoIterator<Item = &'a str>,
    ) -> Option<Div> {
        let mut text = text
            .into_iter()
            .filter(|part| !part.trim().is_empty())
            .peekable();
        text.peek()?;
        let expanded = self.expanded_thinking.contains(&id);
        let is_live_thinking = self.transcript.activity.active
            && self.transcript.preview.as_ref().is_some_and(|preview| {
                preview.id == id && preview.text.is_empty() && preview.plan_draft.is_none()
            });
        let handle = entity.clone();
        let chevron = if expanded { DOWN } else { RIGHT };
        let toggle = if is_live_thinking {
            Button::new(("thinking", id as usize))
                .ghost()
                .accessibility_label("Thinking")
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(self.thinking_shimmer.clone())
                        .child(icon(chevron, 14.).text_color(rgb(MUTED))),
                )
        } else {
            action_icon(button(("thinking", id as usize), "Thinking").ghost(), chevron)
        };
        Some(
            div()
                .w_full()
                .flex()
                .flex_col()
                .items_start()
                .pb_2()
                .child(
                    toggle
                        .aria_expanded(expanded)
                        .on_click(move |_, _, app| {
                            handle.update(app, |this, cx| {
                                if !this.expanded_thinking.remove(&id) {
                                    this.expanded_thinking.insert(id);
                                }
                                this.remeasure_message(id);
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

    fn turn_summary_row(
        &self,
        entity: &Entity<Self>,
        run_id: i64,
        duration_ms: u64,
        expanded: bool,
    ) -> Div {
        let label = format!("Worked for {}", format_worked_duration(duration_ms));
        let handle = entity.clone();
        div().w_full().flex().items_center().pt_1().pb_1().child(
            div()
                .id(("turn-summary", run_id as usize))
                .cursor_pointer()
                .flex()
                .items_center()
                .gap(px(6.))
                .py_1()
                .text_size(px(13.5))
                .text_color(rgb(MUTED))
                .hover(|style| style.text_color(rgb(TEXT)))
                .aria_expanded(expanded)
                .child(label)
                .child(icon(if expanded { DOWN } else { RIGHT }, 13.))
                .on_click(move |_, _, app| {
                    handle.update(app, |this, cx| {
                        this.toggle_turn_summary(run_id);
                        cx.notify();
                    });
                }),
        )
    }

    fn activity_group(
        &self,
        entity: &Entity<Self>,
        id: i64,
        first: usize,
        end: usize,
        expanded: bool,
    ) -> Div {
        if expanded {
            return div().w_full().h(px(2.));
        }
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
                && row.message.content.iter().any(
                    |part| matches!(part, Content::Reasoning { text } if !text.trim().is_empty()),
                )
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
        div().w_full().flex().flex_col().items_start().py_1().child(
            action_icon(
                button(("activity-group", id as usize), label).ghost(),
                RIGHT,
            )
            .aria_expanded(false)
            .on_click(move |_, _, app| {
                handle.update(app, |this, cx| {
                    this.toggle_activity_group(id);
                    cx.notify();
                });
            }),
        )
    }

    fn activity_item(&self, entity: &Entity<Self>, row: &TranscriptItem) -> Div {
        let body = if row.message.role == Role::Tool {
            transcript_row(
                row,
                RowMeasurement(entity.downgrade(), row.id),
                None,
                false,
                false,
                1.,
                |_, _, _| {},
                |_, _, _| {},
                open_tool_detail(entity, row),
            )
        } else {
            let diff_calls = super::history::diff_result_call_ids(&self.transcript.items);
            let has_text = row
                .message
                .content
                .iter()
                .any(|part| matches!(part, Content::Text { text } if !text.trim().is_empty()));
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .children(
                    row.message
                        .content
                        .iter()
                        .enumerate()
                        .filter_map(|(part, block)| {
                            if let Content::Reasoning { text } = block
                                && !has_text
                                && !text.trim().is_empty()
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
                                                "activity-think-{}-{part}",
                                                row.id
                                            )),
                                            text.trim().to_owned(),
                                        )),
                                )
                            } else {
                                None
                            }
                        }),
                )
                .children(row.message.content.iter().filter_map(|part| match part {
                    Content::ToolCall(call) if !diff_calls.contains(&call.id) => {
                        let entry =
                            super::history::paired_tool_entry(&self.transcript.items, &call.id);
                        Some(self.render_tool_row(entity, row, call, entry))
                    }
                    _ => None,
                }))
        };
        div().w_full().min_w_0().py(px(1.)).child(body)
    }

    fn render_tool_row(
        &self,
        entity: &Entity<Self>,
        row: &TranscriptItem,
        call: &ToolCall,
        entry: Option<(&TranscriptItem, &serde_json::Value)>,
    ) -> gpui_kit::AnyElement {
        let paired_item = entry.map(|(item, _)| item);
        let paired = entry.map(|(_, res)| res);
        let args = serde_json::from_str::<serde_json::Value>(&call.arguments).ok();
        let status = paired.and_then(|res| res["status"].as_str());
        let failed = matches!(status, Some("failed" | "denied" | "interrupted"));

        if is_command_tool(&call.name) {
            let call_id = call.id.clone();
            let raw_command = args
                .as_ref()
                .and_then(|v| v["command"].as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&call.name)
                .to_owned();
            let summary_cmd = compact_inline_text(&raw_command).unwrap_or_else(|| raw_command.clone());
            let expanded = self.expanded_commands.contains(&call_id);
            let exit_code = paired
                .and_then(|res| res["result"]["exit_code"].as_i64())
                .filter(|code| *code != 0);
            let badge_note = exit_code
                .map(|code| format!("exit {code}"))
                .or_else(|| {
                    failed
                        .then_some(status)
                        .flatten()
                        .map(|s| s.replace('_', " "))
                });
            let handle = entity.clone();
            let toggle_call_id = call_id.clone();
            let row_id = row.id;

            let header = div()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .child(
                    div()
                        .id(SharedString::from(format!("cmd-toggle-{call_id}")))
                        .max_w_full()
                        .min_w_0()
                        .min_h(px(26.))
                        .px(px(6.))
                        .py(px(3.))
                        .rounded(px(6.))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .cursor_pointer()
                        .hover(|style| style.bg(rgba(NAV_HOVER)))
                        .active(|style| style.bg(rgba(PRESSED)))
                        .tooltip({
                            let tip = raw_command.clone();
                            move |window, app| Tooltip::new(tip.clone()).build(window, app)
                        })
                        .on_click(move |_, _, app| {
                            let call_id = toggle_call_id.clone();
                            handle.update(app, |this, cx| {
                                this.toggle_command(call_id, row_id);
                                cx.notify();
                            });
                        })
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(13.))
                                .line_height(px(18.))
                                .text_color(rgb(MUTED))
                                .child("Ran"),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(13.))
                                .line_height(px(18.))
                                .text_color(rgb(if expanded { TEXT } else { MUTED }))
                                .child(summary_cmd),
                        )
                        .when_some(badge_note, |line, note| {
                            line.child(
                                div()
                                    .flex_none()
                                    .px(px(6.))
                                    .py(px(1.))
                                    .rounded(px(99.))
                                    .bg(rgba(WARNING_SURFACE))
                                    .text_size(px(11.))
                                    .line_height(px(14.))
                                    .text_color(rgb(if exit_code.is_some() { DANGER } else { GOLD }))
                                    .child(note),
                            )
                        })
                        .child(
                            icon(if expanded { DOWN } else { RIGHT }, 13.)
                                .flex_none()
                                .text_color(rgb(MUTED)),
                        ),
                );

            return div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(header)
                .when(expanded, |col| {
                    let subdir = paired
                        .and_then(|res| res["result"]["working_directory"].as_str())
                        .map(str::to_owned)
                        .or_else(|| args.as_ref().and_then(non_root_path));
                    let cwd_label =
                        command_cwd_label(&self.workspace_name(), subdir.as_deref());
                    let archived = paired.is_some_and(|res| res["details_archived"] == true);
                    let stdout = paired
                        .and_then(|res| res["result"]["stdout"].as_str())
                        .unwrap_or_default()
                        .to_owned();
                    let stderr = paired
                        .and_then(|res| res["result"]["stderr"].as_str())
                        .unwrap_or_default()
                        .to_owned();
                    let note = if archived {
                        Some("Command output archived (too large to keep in memory).".to_owned())
                    } else if let Some(msg) = paired.and_then(|res| res["message"].as_str()) {
                        Some(msg.to_owned())
                    } else if let Some(reason) =
                        paired.and_then(|res| res["result"]["interruption_reason"].as_str())
                    {
                        Some(format!("Interrupted ({})", reason.replace('_', " ")))
                    } else if stdout.is_empty() && stderr.is_empty() {
                        Some(match exit_code {
                            Some(code) => format!("Exited with code {code} (no output)"),
                            None => "(no output)".to_owned(),
                        })
                    } else {
                        None
                    };
                    col.child(code_view::command_card(
                        SharedString::from(format!("cmd-card-{}-{}", row.id, call.id)),
                        cwd_label,
                        raw_command,
                        stdout,
                        stderr,
                        note,
                    ))
                })
                .into_any_element();
        }

        if call.name == "read_file" {
            let full_path = paired
                .and_then(|res| res["result"]["path"].as_str())
                .or_else(|| args.as_ref().and_then(|v| v["path"].as_str()))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("file")
                .to_owned();
            let (_dir, basename) = super::run_summary::split_dir_and_name(&full_path);
            let range = read_line_range_label(args.as_ref(), paired);
            return div()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .child(
                    div()
                        .id(SharedString::from(format!("tool-read-{}", call.id)))
                        .max_w_full()
                        .min_w_0()
                        .min_h(px(26.))
                        .px(px(6.))
                        .py(px(3.))
                        .rounded(px(6.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .cursor_pointer()
                        .hover(|style| style.bg(rgba(NAV_HOVER)))
                        .tooltip({
                            let tip = full_path.clone();
                            move |window, app| Tooltip::new(tip.clone()).build(window, app)
                        })
                        .on_click(open_tool_detail(entity, paired_item.unwrap_or(row)))
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(13.))
                                .line_height(px(18.))
                                .text_color(rgb(if failed { DANGER } else { MUTED }))
                                .child(if failed { "Failed read" } else { "Analyzed" }),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(13.))
                                .line_height(px(18.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(TEXT))
                                .child(basename.to_owned()),
                        )
                        .when_some(range, |line, range| {
                            line.child(
                                div()
                                    .flex_none()
                                    .text_size(px(13.))
                                    .line_height(px(18.))
                                    .text_color(rgb(DIM))
                                    .child(range),
                            )
                        }),
                )
                .into_any_element();
        }

        if matches!(
            call.name.as_str(),
            "edit_file" | "write_file" | "delete_file" | "delete_directory"
        ) {
            let full_path = paired
                .and_then(|res| res["result"]["path"].as_str())
                .or_else(|| args.as_ref().and_then(|v| v["path"].as_str()))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("file")
                .to_owned();
            let (_dir, basename) = super::run_summary::split_dir_and_name(&full_path);
            let verb = if call.name.starts_with("delete") {
                "Deleted"
            } else {
                "Edited"
            };
            return div()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .child(
                    div()
                        .id(SharedString::from(format!("tool-edit-{}", call.id)))
                        .max_w_full()
                        .min_w_0()
                        .min_h(px(26.))
                        .px(px(6.))
                        .py(px(3.))
                        .rounded(px(6.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .tooltip({
                            let tip = full_path.clone();
                            move |window, app| Tooltip::new(tip.clone()).build(window, app)
                        })
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(13.))
                                .line_height(px(18.))
                                .text_color(rgb(if failed { DANGER } else { MUTED }))
                                .child(verb),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(13.))
                                .line_height(px(18.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(TEXT))
                                .child(basename.to_owned()),
                        )
                        .when(failed, |row| {
                            row.when_some(status, |row, status| {
                                row.child(muted(status.replace('_', " ")).text_size(px(12.)))
                            })
                        }),
                )
                .into_any_element();
        }

        if let Some((verb, glyph, primary, context)) = compact_discovery_summary(call, args.as_ref()) {
            return div()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .child(
                    div()
                        .id(SharedString::from(format!("tool-disc-{}", call.id)))
                        .max_w_full()
                        .min_w_0()
                        .min_h(px(26.))
                        .px(px(6.))
                        .py(px(3.))
                        .rounded(px(6.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .cursor_pointer()
                        .hover(|style| style.bg(rgba(NAV_HOVER)))
                        .on_click(open_tool_detail(entity, paired_item.unwrap_or(row)))
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(13.))
                                .line_height(px(18.))
                                .text_color(rgb(if failed { DANGER } else { MUTED }))
                                .child(verb),
                        )
                        .child(icon(glyph, 13.).text_color(rgb(MUTED)))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(13.))
                                .line_height(px(18.))
                                .text_color(rgb(TEXT))
                                .child(primary),
                        )
                        .when_some(context, |line, ctx| {
                            line.child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.5))
                                    .text_color(rgb(DIM))
                                    .child(ctx),
                            )
                        }),
                )
                .into_any_element();
        }

        tool_call_row(call).into_any_element()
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

fn compact_user_file_chip(name: String) -> gpui_kit::AnyElement {
    div()
        .flex()
        .items_center()
        .gap_1()
        .px_2()
        .py(px(2.))
        .rounded_md()
        .bg(rgba(PANEL))
        .child(icon(FILE, 13.))
        .child(div().max_w(px(205.)).truncate().child(name))
        .into_any_element()
}

fn compact_user_image_chip(
    id: (&'static str, usize),
    name: String,
    url: String,
    decoded: std::sync::Arc<gpui_kit::Image>,
) -> gpui_kit::AnyElement {
    let preview_name = name.clone();
    let tip_name = name.clone();
    div()
        .id(id)
        .flex()
        .items_center()
        .gap(px(6.))
        .px_2()
        .py(px(2.))
        .rounded_md()
        .bg(rgba(PANEL))
        .border_1()
        .border_color(rgba(LINE))
        .cursor_pointer()
        .hover(|s| s.bg(rgba(HOVER)))
        .tooltip(move |window, app| Tooltip::new(tip_name.clone()).build(window, app))
        .on_click(move |_, window, app| {
            attachments::open_image_preview(preview_name.clone(), url.clone(), window, app);
        })
        .child(
            div()
                .size(px(18.))
                .flex_none()
                .rounded(px(4.))
                .overflow_hidden()
                .bg(rgba(CARD))
                .child(img(decoded).size_full().object_fit(ObjectFit::Cover)),
        )
        .child(div().max_w(px(205.)).truncate().child(name))
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn transcript_row(
    row: &TranscriptItem,
    measurement: RowMeasurement,
    thinking: Option<Div>,
    prompt_expanded: bool,
    prompt_copied: bool,
    prompt_progress: f32,
    toggle_prompt: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    copy_prompt: impl Fn(String, &mut Window, &mut App) + 'static,
    show: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    let index = row.id as usize;
    let user_text = (row.message.role == Role::User).then(|| {
        row.message
            .content
            .iter()
            .take(if row.message.metadata.attachments.is_empty() {
                row.message.content.len()
            } else {
                1
            })
            .filter_map(|part| match part {
                Content::Text { text } if !text.is_empty() => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    });
    let prompt_preview = user_text.as_deref().and_then(collapsed_prompt_preview);
    let is_long_prompt = prompt_preview.is_some();

    let body = div()
        .flex()
        .flex_col()
        .gap_1()
        .min_w_0()
        .when(row.message.role == Role::User && row.message.metadata.plan, |body| {
            body.child(
                div()
                    .flex()
                    .items_center()
                    .pb(px(2.))
                    .child(plan_pill(PLAN_ICON, 11., 11.5, "Plan").h(px(22.)).px(px(7.))),
            )
        })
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
                body.child(Markdown::new(
                    shown,
                    format!("u-{}-{prompt_expanded}", row.id),
                    measurement.clone(),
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
        .when(row.message.role == Role::User, |body| {
            let mut chips: Vec<gpui_kit::AnyElement> = Vec::new();
            for (attach_ix, name) in row.message.metadata.attachments.iter().enumerate() {
                if let Some(Content::Image { url }) = row.message.content.get(1 + attach_ix)
                    && let Some(decoded) = attachments::cached_data_url_image(url)
                {
                    chips.push(compact_user_image_chip(
                        ("user-image", index * 16 + attach_ix),
                        name.clone(),
                        url.clone(),
                        decoded,
                    ));
                } else {
                    chips.push(compact_user_file_chip(name.clone()));
                }
            }
            if chips.is_empty() && row.message.metadata.attachments.is_empty() {
                for (part_ix, part) in row.message.content.iter().enumerate() {
                    if let Content::Image { url } = part
                        && let Some(decoded) = attachments::cached_data_url_image(url)
                    {
                        chips.push(compact_user_image_chip(
                            ("user-content-image", index * 16 + part_ix),
                            "Image".into(),
                            url.clone(),
                            decoded,
                        ));
                    }
                }
            }
            body.when(!chips.is_empty(), |body| {
                body.child(div().flex().flex_wrap().gap_2().children(chips))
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
                            Markdown::new(
                                text,
                                format!("msg-{}-{part_ix}", row.id),
                                measurement.clone(),
                            )
                            .into_any_element(),
                        ),
                        Content::ToolResult { result, .. } => {
                            let status = result["status"].as_str().unwrap_or("Tool result");
                            let path = result
                                .pointer("/result/path")
                                .and_then(|path| path.as_str());
                            let exit_code = result
                                .pointer("/result/exit_code")
                                .and_then(serde_json::Value::as_i64)
                                .filter(|code| *code != 0);
                            let working_dir = result
                                .pointer("/result/working_directory")
                                .and_then(|dir| dir.as_str())
                                .filter(|dir| !dir.is_empty() && *dir != ".");
                            Some(
                                div()
                                    .flex()
                                    .gap_2()
                                    .items_center()
                                    .child(status_pill(status))
                                    .when_some(path, |row, path| row.child(muted(path.to_owned())))
                                    .when_some(exit_code, |row, code| {
                                        row.child(muted(format!("exit {code}")))
                                    })
                                    .when(path.is_none(), |row| {
                                        row.when_some(working_dir, |row, dir| {
                                            row.child(muted(format!("in {dir}")))
                                        })
                                    })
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

fn format_worked_duration(ms: u64) -> String {
    if ms < 1_000 {
        return "<1s".to_owned();
    }
    let total_seconds = ms / 1_000;
    let hours = total_seconds / 3_600;
    let minutes = (total_seconds % 3_600) / 60;
    let seconds = total_seconds % 60;
    if hours > 0 {
        if minutes > 0 {
            format!("{hours}h {minutes}m")
        } else {
            format!("{hours}h")
        }
    } else if minutes > 0 {
        format!("{minutes}m {seconds}s")
    } else {
        format!("{seconds}s")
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

fn is_command_tool(name: &str) -> bool {
    matches!(name, "execute_command" | "inspect_command" | "apply_patch")
}

fn compact_command_text(arguments: &str) -> Option<String> {
    let raw = raw_command_text(arguments)?;
    compact_inline_text(&raw)
}

fn raw_command_text(arguments: &str) -> Option<String> {
    let value = serde_json::from_str::<serde_json::Value>(arguments).ok()?;
    let raw = value["command"].as_str()?.trim();
    (!raw.is_empty()).then(|| raw.to_owned())
}

fn command_subdir(arguments: &str) -> Option<String> {
    let value = serde_json::from_str::<serde_json::Value>(arguments).ok()?;
    non_root_path(&value)
}

fn command_cwd_label(workspace_name: &str, subdir: Option<&str>) -> String {
    let sub = subdir
        .map(str::trim)
        .filter(|dir| !dir.is_empty() && *dir != ".");
    match (workspace_name.trim(), sub) {
        ("", None) => "...".to_owned(),
        ("", Some(dir)) => format!("...\\{}", dir.replace('/', "\\")),
        (ws, None) => format!("...\\{ws}"),
        (ws, Some(dir)) => format!("...\\{ws}\\{}", dir.replace('/', "\\")),
    }
}

fn read_line_range_label(
    args: Option<&serde_json::Value>,
    paired: Option<&serde_json::Value>,
) -> Option<String> {
    if let Some(lines) = paired.and_then(|res| res["result"]["lines"].as_array())
        && let (Some(first), Some(last)) = (
            lines.first().and_then(|line| line["number"].as_u64()),
            lines.last().and_then(|line| line["number"].as_u64()),
        )
    {
        return Some(if first == last {
            format!("#L{first}")
        } else {
            format!("#L{first}-{last}")
        });
    }
    let start = args.and_then(|v| v["start_line"].as_u64()).filter(|n| *n > 0);
    let count = args.and_then(|v| v["line_count"].as_u64()).filter(|n| *n > 0);
    match (start, count) {
        (Some(start), Some(count)) if count > 1 => {
            Some(format!("#L{start}-{}", start + count - 1))
        }
        (Some(start), _) => Some(format!("#L{start}")),
        _ => None,
    }
}

fn compact_discovery_summary(
    call: &ToolCall,
    args: Option<&serde_json::Value>,
) -> Option<(&'static str, &'static str, String, Option<String>)> {
    let args = args?;
    match call.name.as_str() {
        "search" => {
            let query = args["query"].as_str().and_then(compact_inline_text)?;
            let path = non_root_path(args).map(|p| format!("in {p}"));
            Some(("Searched", SEARCH, query, path))
        }
        "list_files" => {
            let path = args["path"]
                .as_str()
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .unwrap_or(".")
                .to_owned();
            Some(("Listed", FOLDER, path, None))
        }
        "git_status" | "git_diff" => {
            let target = args["file"]
                .as_str()
                .or_else(|| args["path"].as_str())
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .unwrap_or("workspace")
                .to_owned();
            Some(("Checked", FILE_DIFF, target, None))
        }
        _ => None,
    }
}

#[derive(Debug, PartialEq, Eq)]
struct ToolCallSummary {
    primary: String,
    tooltip: Option<String>,
    context: Option<String>,
    is_command: bool,
}

fn compact_inline_text(raw: &str) -> Option<String> {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    (!collapsed.is_empty()).then_some(collapsed)
}

fn non_root_path(value: &serde_json::Value) -> Option<String> {
    value["path"]
        .as_str()
        .map(str::trim)
        .filter(|path| !path.is_empty() && *path != ".")
        .map(str::to_owned)
}

fn tool_call_summary(call: &ToolCall) -> Option<ToolCallSummary> {
    let value = serde_json::from_str::<serde_json::Value>(&call.arguments).ok()?;
    match call.name.as_str() {
        "execute_command" | "inspect_command" => {
            let raw = value["command"].as_str()?;
            let primary = compact_inline_text(raw)?;
            let trimmed = raw.trim();
            let tooltip = (!trimmed.is_empty()).then(|| trimmed.to_owned());
            Some(ToolCallSummary {
                primary,
                tooltip,
                context: non_root_path(&value),
                is_command: true,
            })
        }
        "read_command_output" => {
            let id = value["command_id"].as_str()?.trim();
            (!id.is_empty()).then(|| ToolCallSummary {
                primary: format!("#{id}"),
                tooltip: None,
                context: None,
                is_command: true,
            })
        }
        "search" => {
            let primary = value["query"]
                .as_str()
                .and_then(compact_inline_text)
                .or_else(|| non_root_path(&value))?;
            let context = value["query"]
                .as_str()
                .and_then(compact_inline_text)
                .and(non_root_path(&value));
            Some(ToolCallSummary {
                primary,
                tooltip: None,
                context,
                is_command: false,
            })
        }
        _ => value["path"]
            .as_str()
            .map(str::trim)
            .filter(|path| !path.is_empty())
            .map(|path| ToolCallSummary {
                primary: path.to_owned(),
                tooltip: None,
                context: None,
                is_command: false,
            }),
    }
}

fn tool_call_row(call: &ToolCall) -> Div {
    let summary = tool_call_summary(call);
    let call_id = call.id.clone();
    div()
        .flex()
        .items_center()
        .gap_2()
        .px_2()
        .py_1()
        .text_color(rgb(DIM))
        .child(icon(TERMINAL, 12.))
        .child(muted(call.name.replace('_', " ")))
        .when_some(summary, |line, summary| {
            let pill = div()
                .id(SharedString::from(format!("tool-call-{call_id}")))
                .min_w_0()
                .truncate()
                .px(px(6.))
                .py(px(1.))
                .rounded(px(4.))
                .bg(rgba(CARD))
                .text_color(rgb(if summary.is_command {
                    INLINE_CODE
                } else {
                    MUTED
                }))
                .when_some(summary.tooltip, |el, tip| {
                    el.tooltip(move |window, app| Tooltip::new(tip.clone()).build(window, app))
                })
                .child(summary.primary);
            line.child(pill).when_some(summary.context, |line, context| {
                line.child(muted(format!("in {context}")).min_w_0().truncate())
            })
        })
}

fn toggle_prompt(
    entity: &Entity<Desktop>,
    id: i64,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let handle = entity.clone();
    move |_, _, app| {
        handle.update(app, |this, cx| {
            if !this.expanded_prompts.remove(&id) {
                this.expanded_prompts.insert(id);
            }
            this.remeasure_message(id);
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
    item: &TranscriptItem,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let handle = entity.clone();
    let (sequence, id) = (item.sequence, item.event_id);
    move |_, _, app| {
        handle.update(app, |this, cx| {
            this.detail = Some((sequence, id));
            this.detail_requested = None;
            this.detail_loading = false;
            this.artifact = None;
            this.artifact_loading = false;
            this.model_picker_open = false;
            cx.notify();
        });
    }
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
        let provider_query = self
            .fields
            .provider_search
            .read(cx)
            .value()
            .trim()
            .to_lowercase();
        let matching_providers = self.providers.iter().filter(|provider| {
            provider.id.contains(&provider_query)
                || provider.name.to_lowercase().contains(&provider_query)
        });
        let current_provider = self
            .providers
            .iter()
            .find(|provider| provider.id == self.catalog_provider);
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
            .child(panel_header("Models and providers").child(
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
                            .child(button("provider-picker", current_provider.map_or("Choose provider", |provider| provider.name.as_str()).to_owned())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.provider_picker_open = !this.provider_picker_open;
                                    cx.notify();
                                })))
                            .when_some(current_provider.filter(|provider| !provider.chat), |section, provider| {
                                if provider.operations.is_empty() {
                                    section.child(muted("Connection support is unavailable."))
                                } else {
                                    section.child(muted("This provider offers model operations here."))
                                }
                            })
                            .when(!self.credential.is_empty(), |section| {
                                section.child(muted(self.credential.clone()))
                            }),
                    )
                    .when(self.provider_picker_open, |section| {
                        section.child(Input::new(&self.fields.provider_search).aria_label("Search providers").small())
                            .child(div().id("provider-results").max_h(px(200.)).overflow_y_scroll()
                                .children(matching_providers.map(|provider| {
                                    let id = provider.id.clone();
                                    row_button(gpui_kit::SharedString::from(format!("provider:{id}")), provider.name.clone())
                                        .selected(id == self.catalog_provider)
                                        .child(div().truncate().child(provider.name.clone()))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.fields.key.update(cx, |field, cx| field.set(String::new(), cx));
                                            this.use_catalog(id.clone());
                                            cx.notify();
                                        }))
                                })))
                    })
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
                    .when(self.catalog_provider == "github-copilot", |section| {
                        section.child(button("copilot-connect", if self.copilot_signing_in { "Waiting for GitHub…" } else { "Sign in with GitHub" })
                            .on_click(cx.listener(|this, _, _, cx| this.connect_copilot(cx))))
                            .when_some(self.copilot_code.as_ref(), |section, (url, code)| {
                                section.child(muted(format!("Open {url} and enter {code}.")))
                            })
                    })
                    .child(
                        Input::new(&self.fields.model_search)
                            .aria_label("Search models")
                            .prefix(icon(SEARCH, 14.))
                            .small()
                            .text_size(px(UI_FONT_SIZE)),
                    ),
            )
            .child(div().px_3().pb_2()
                .child(button("provider-operation-toggle", "Model operations").on_click(cx.listener(|this, _, _, cx| {
                    this.operation_open = !this.operation_open;
                    cx.notify();
                })))
                .when(self.operation_open, |panel| {
                    panel.child(muted("Enter an operation, a model, options, and any input or output path."))
                        .child(Input::new(&self.fields.operation).aria_label("Operation JSON").small())
                        .child(button("provider-operation-run", if self.operation_running { "Running…" } else { "Run" })
                            .on_click(cx.listener(|this, _, _, cx| this.run_provider_operation(cx))))
                        .child(button("provider-jobs", "Video jobs")
                            .on_click(cx.listener(|this, _, _, _| this.send(Request::ProviderJobs, Reply::ProviderJobs))))
                        .when_some(self.operation_result.as_ref(), |panel, result| {
                            panel.child(div().id("operation-result").max_h(px(160.)).overflow_y_scroll().child(muted(result.clone())))
                        })
                }))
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
                            let selected = *model == self.model && self.provider == self.catalog_provider;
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

    fn pending_approvals_panel(&self, cx: &mut Context<Self>) -> Option<Div> {
        if self.transcript.pending.is_empty() {
            return None;
        }
        let desktop = cx.entity().downgrade();
        Some(
            div()
                .w_full()
                .pb_2()
                .flex()
                .flex_col()
                .gap_2()
                .children(self.transcript.pending.values().map(|approval| {
                    let id = approval.id;
                    let operation = &approval.operation;
                    let execution = match operation.name() {
                        "apply_patch" => {
                            Some("Isolated proposal test · Changes stay in a private copy")
                        }
                        "execute_command"
                            if operation
                                .arguments()
                                .get("use_preview")
                                .and_then(serde_json::Value::as_bool)
                                == Some(true) =>
                        {
                            Some("Isolated proposal test · Changes stay in a private copy")
                        }
                        "execute_command" => {
                            Some("Windows shell · Runs as your user with access to live files")
                        }
                        _ => None,
                    };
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
                        .when_some(execution, |card, label| card.child(muted(label)))
                        .child(
                            div().max_h(px(160.)).overflow_hidden().child(code_view::output(
                                SharedString::from(format!("approval-{id}")),
                                "Arguments",
                                &arguments,
                            )),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(button(("allow", id as usize), "Allow").on_click(
                                    resolve_approval(desktop.clone(), id, Decision::Allow),
                                ))
                                .child(button(("deny", id as usize), "Deny").on_click(
                                    resolve_approval(desktop.clone(), id, Decision::Deny),
                                )),
                        )
                })),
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

fn visible_activity_state(
    has_pending_questions: bool,
    active: bool,
    state: Option<RunState>,
) -> Option<RunState> {
    if has_pending_questions {
        return Some(RunState::WaitingForUser);
    }
    state.filter(|state| active && is_active_execution_state(*state))
}

fn state_label(state: RunState) -> &'static str {
    match state {
        RunState::Idle => "",
        RunState::PreparingContext => "Preparing context",
        RunState::WaitingForModel => "Waiting for model",
        RunState::StreamingResponse => "Responding",
        RunState::ValidatingTools => "Validating tools",
        RunState::AwaitingApproval => "Awaiting approval",
        RunState::WaitingForUser => "Waiting for your answers",
        RunState::ExecutingTools => "Executing tools",
        RunState::RecordingResults => "Recording results",
        RunState::Completed => "Completed",
        RunState::Cancelled => "Stopped",
        RunState::Interrupted => "Interrupted",
        RunState::Failed => "Failed",
        RunState::LimitReached => "Run limit reached",
    }
}

fn status_pill(status: &str) -> Div {
    let (tone, marker) = tool_status(status);
    let (ink, background) = match tone {
        StatusTone::Positive => (SUCCESS, CARD),
        StatusTone::Error => (DANGER, CARD),
        StatusTone::Denied => (GOLD, CARD),
        StatusTone::Quiet => (DIM, CARD),
        StatusTone::Warning => (GOLD, WARNING_SURFACE),
    };
    div()
        .flex()
        .items_center()
        .gap_1()
        .px_2()
        .py(px(2.))
        .rounded_full()
        .text_size(px(12.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(ink))
        .bg(rgba(background))
        .when(tone == StatusTone::Warning, |pill| {
            pill.border_1().border_color(rgba(WARNING_BORDER))
        })
        .child(marker)
        .child(status.replace('_', " "))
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

    #[test]
    fn formats_worked_duration_labels() {
        assert_eq!(format_worked_duration(450), "<1s");
        assert_eq!(format_worked_duration(42_000), "42s");
        assert_eq!(format_worked_duration(458_000), "7m 38s");
        assert_eq!(format_worked_duration(3_900_000), "1h 5m");
    }

    #[test]
    fn shimmer_loops_seamlessly_with_soft_bell_falloff() {
        let width = 120.0;
        // Both start (t = 0) and end (t -> 1) are outside the sweep band across the entire text
        // so looping produces zero jump.
        for x in [0.0, 30.0, 60.0, 90.0, 120.0] {
            assert_eq!(shimmer_intensity(x, width, 0.0), 0.0);
            assert!(shimmer_intensity(x, width, 0.9999) < 1e-4);
        }
        // At t = 0.5, the sweep center is at width / 2 and peaks cleanly at 1.0 with symmetric wings.
        let center = shimmer_intensity(60.0, width, 0.5);
        assert!((center - 1.0).abs() < 1e-5);
        let left = shimmer_intensity(40.0, width, 0.5);
        let right = shimmer_intensity(80.0, width, 0.5);
        assert!((left - right).abs() < 1e-5);
        assert!(left > 0.0 && left < center);
    }

    #[test]
    fn shimmer_animates_only_actively_running_states() {
        for active_state in [
            RunState::PreparingContext,
            RunState::WaitingForModel,
            RunState::StreamingResponse,
            RunState::ValidatingTools,
            RunState::ExecutingTools,
            RunState::RecordingResults,
        ] {
            assert!(is_active_execution_state(active_state));
        }
        for inactive_or_paused in [
            RunState::Idle,
            RunState::AwaitingApproval,
            RunState::WaitingForUser,
            RunState::Completed,
            RunState::Cancelled,
            RunState::Interrupted,
            RunState::Failed,
            RunState::LimitReached,
        ] {
            assert!(!is_active_execution_state(inactive_or_paused));
            assert_eq!(visible_activity_state(false, true, Some(inactive_or_paused)), None);
        }
        assert_eq!(
            visible_activity_state(true, true, Some(RunState::Completed)),
            Some(RunState::WaitingForUser)
        );
        assert_eq!(
            visible_activity_state(false, true, Some(RunState::StreamingResponse)),
            Some(RunState::StreamingResponse)
        );
        assert_eq!(
            visible_activity_state(false, false, Some(RunState::StreamingResponse)),
            None
        );
    }

    #[test]
    fn lerp_color_stays_between_muted_and_peak_white() {
        let base_hsla: Hsla = rgb(MUTED).into();
        let peak_hsla: Hsla = rgb(TEXT).into();
        let at_zero = lerp_rgb_hex(MUTED, TEXT, 0.0);
        let at_one = lerp_rgb_hex(MUTED, TEXT, 1.0);
        assert!((at_zero.l - base_hsla.l).abs() < 1e-3);
        assert!((at_one.l - peak_hsla.l).abs() < 1e-3);
    }
}

#[cfg(test)]
mod tool_call_summary_tests {
    use super::*;

    fn call(name: &str, arguments: &str) -> ToolCall {
        ToolCall {
            id: "call-1".into(),
            name: name.into(),
            arguments: arguments.into(),
        }
    }

    #[test]
    fn command_tools_extract_collapsed_command_and_optional_path() {
        let single = tool_call_summary(&call(
            "execute_command",
            r#"{"command":"cargo test --features desktop"}"#,
        ))
        .unwrap();
        assert_eq!(single.primary, "cargo test --features desktop");
        assert_eq!(single.tooltip.as_deref(), Some("cargo test --features desktop"));
        assert_eq!(single.context, None);
        assert!(single.is_command);

        let multiline = tool_call_summary(&call(
            "inspect_command",
            r#"{"command":"git status\n  --short","path":"src"}"#,
        ))
        .unwrap();
        assert_eq!(multiline.primary, "git status --short");
        assert_eq!(multiline.tooltip.as_deref(), Some("git status\n  --short"));
        assert_eq!(multiline.context.as_deref(), Some("src"));
        assert!(multiline.is_command);
    }

    #[test]
    fn file_search_and_streaming_calls_extract_expected_targets() {
        let read = tool_call_summary(&call("read_file", r#"{"path":"src/lib.rs"}"#)).unwrap();
        assert_eq!(read.primary, "src/lib.rs");
        assert!(!read.is_command);

        let search = tool_call_summary(&call("search", r#"{"query":"tool_call_row","path":"src"}"#)).unwrap();
        assert_eq!(search.primary, "tool_call_row");
        assert_eq!(search.context.as_deref(), Some("src"));
        assert!(!search.is_command);

        let output = tool_call_summary(&call("read_command_output", r#"{"command_id":"cmd-4"}"#)).unwrap();
        assert_eq!(output.primary, "#cmd-4");
        assert!(output.is_command);

        assert_eq!(tool_call_summary(&call("execute_command", r#"{"command":"#)), None);
    }

    #[test]
    fn read_range_cwd_label_and_command_detection_format_cleanly() {
        assert!(is_command_tool("execute_command"));
        assert!(is_command_tool("inspect_command"));
        assert!(is_command_tool("apply_patch"));
        assert!(!is_command_tool("read_file"));

        let paired = serde_json::json!({
            "status": "success",
            "result": {
                "path": "src/view.rs",
                "lines": [
                    {"number": 2950, "text": "a"},
                    {"number": 3005, "text": "b"},
                ]
            }
        });
        assert_eq!(
            read_line_range_label(None, Some(&paired)).as_deref(),
            Some("#L2950-3005")
        );
        let single_arg = serde_json::json!({"start_line": 42, "line_count": 1});
        assert_eq!(
            read_line_range_label(Some(&single_arg), None).as_deref(),
            Some("#L42")
        );

        assert_eq!(command_cwd_label("OPTIMAL", None), "...\\OPTIMAL");
        assert_eq!(
            command_cwd_label("OPTIMAL", Some("src/bin")),
            "...\\OPTIMAL\\src\\bin"
        );
    }
}
