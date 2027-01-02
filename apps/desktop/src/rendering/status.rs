use crate::layout::*;
pub(crate) struct StatusLoader {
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

pub(crate) fn status_loader_alphas(phase: f32) -> [u32; 16] {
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
        let reduced = cx.reduce_motion() || crate::app::motion::reduced_motion();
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

pub(crate) struct ShimmerCache {
    text: SharedString,
    font_size: Pixels,
    split: Option<usize>,
    shaped: ShapedLine,
}

pub(crate) struct ShimmerText {
    text: SharedString,
    active: bool,
    fonts: Vec<Font>,
    split: Option<usize>,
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
    pub(crate) fn new(
        font: Font,
        font_size: Pixels,
        line_height: Pixels,
        base_color: u32,
        peak_color: u32,
        paused_color: u32,
    ) -> Self {
        Self::with_fonts(
            vec![font],
            font_size,
            line_height,
            base_color,
            peak_color,
            paused_color,
        )
    }

    pub(crate) fn with_fonts(
        fonts: Vec<Font>,
        font_size: Pixels,
        line_height: Pixels,
        base_color: u32,
        peak_color: u32,
        paused_color: u32,
    ) -> Self {
        debug_assert!(!fonts.is_empty());
        Self {
            text: SharedString::default(),
            active: false,
            fonts,
            split: None,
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

    pub(crate) fn sync(&mut self, text: &str, active: bool) {
        self.sync_split(text, active, None);
    }

    pub(crate) fn sync_two_runs(&mut self, text: &str, active: bool, split: usize) {
        self.sync_split(text, active, Some(split.min(text.len())));
    }

    fn sync_split(&mut self, text: &str, active: bool, split: Option<usize>) {
        if active && !self.active {
            self.started = Instant::now();
        }
        if self.text.as_ref() != text || self.split != split {
            self.text = text.to_owned().into();
            self.split = split;
            self.cached = None;
        }
        self.active = active;
    }

    fn ensure_shaped(&mut self, window: &Window) -> Option<&ShapedLine> {
        if self.text.is_empty() {
            return None;
        }
        let stale = self.cached.as_ref().is_none_or(|cache| {
            cache.text != self.text
                || cache.font_size != self.font_size
                || cache.split != self.split
        });
        if stale {
            let color = rgb(self.base_color).into();
            let runs = match (self.split, self.fonts.as_slice()) {
                (Some(split), [first, second, ..]) if split < self.text.len() => vec![
                    TextRun {
                        len: split,
                        font: first.clone(),
                        color,
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    },
                    TextRun {
                        len: self.text.len() - split,
                        font: second.clone(),
                        color,
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    },
                ],
                _ => vec![TextRun {
                    len: self.text.len(),
                    font: self.fonts[0].clone(),
                    color,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                }],
            };
            let shaped =
                window
                    .text_system()
                    .shape_line(self.text.clone(), self.font_size, &runs, None);
            self.cached = Some(ShimmerCache {
                text: self.text.clone(),
                font_size: self.font_size,
                split: self.split,
                shaped,
            });
        }
        self.cached.as_ref().map(|cache| &cache.shaped)
    }
}

pub(crate) fn is_active_execution_state(state: RunState) -> bool {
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

pub(crate) fn shimmer_intensity(glyph_center_x: f32, line_width: f32, progress: f32) -> f32 {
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

pub(crate) fn lerp_rgb_hex(base: u32, peak: u32, intensity: f32) -> Hsla {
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
        let reduced = cx.reduce_motion() || crate::app::motion::reduced_motion();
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

impl Desktop {
    pub(crate) fn sync_status_shimmers(&mut self, cx: &mut Context<Self>) {
        let visible_state = self.visible_run_state();
        let (status_label, status_active) = match visible_state {
            Some(RunState::PreparingContext) if self.transcript.activity.compacting => {
                ("Compacting context", self.transcript.activity.active)
            }
            Some(RunState::PreparingContext) => (
                self.transcript
                    .activity
                    .status
                    .as_deref()
                    .unwrap_or_else(|| state_label(RunState::PreparingContext)),
                self.transcript.activity.active,
            ),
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
                optimal_core::planning::PlanStatus::Drafting.label(),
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
        self.working_shimmer.update(cx, |shimmer, _| {
            shimmer.sync("Working", self.transcript.activity.active);
        });
        let active_tools = &self.transcript.activity.active_tools;
        self.live_tool_shimmers.retain(|id, _| {
            active_tools
                .iter()
                .any(|tool| tool.id == *id && is_command_tool(&tool.name))
        });
        for tool in active_tools {
            if !is_command_tool(&tool.name) {
                continue;
            }
            let summary = compact_command_text(&tool.arguments).map_or_else(
                || "Running command".to_owned(),
                |cmd| format!("Running {cmd}"),
            );
            let active = self.transcript.activity.active;
            let entity = self
                .live_tool_shimmers
                .entry(tool.id.clone())
                .or_insert_with(|| {
                    cx.new(|_| {
                        ShimmerText::with_fonts(
                            vec![
                                typography::ui_font(FontWeight::NORMAL),
                                typography::role_font(TypographyRole::ToolCommand),
                            ],
                            px(TypographyRole::ToolLabel.spec().size),
                            px(TypographyRole::ToolLabel.spec().line_height),
                            MUTED,
                            TEXT,
                            MUTED,
                        )
                    })
                });
            entity.update(cx, |shimmer, _| {
                shimmer.sync_two_runs(&summary, active, "Running ".len());
            });
        }
    }

    pub(crate) fn visible_run_state(&self) -> Option<RunState> {
        visible_activity_state(
            self.has_pending_questions(),
            self.transcript.activity.active,
            self.transcript.activity.state,
        )
    }

    pub(crate) fn status_box(&self, state: RunState) -> Div {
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
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .child(self.status_shimmer.clone()),
            )
    }

    pub(crate) fn run_status(&self, state: RunState, progress: f32) -> Div {
        div().flex_none().flex().items_center().child(reveal(
            self.status_box(state),
            progress,
            0.,
            4.,
            0.2,
        ))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NoticeTone {
    Warning,
    Error,
    Info,
}

pub(crate) fn notice_tone(message: &str) -> NoticeTone {
    let lower = message.to_ascii_lowercase();
    if lower.contains("failed")
        || lower.contains("error")
        || lower.contains("unavailable")
        || lower.contains("reconnect")
        || lower.contains("denied")
    {
        NoticeTone::Error
    } else if lower.contains("compact") {
        NoticeTone::Info
    } else {
        NoticeTone::Warning
    }
}

pub(crate) fn format_notice_label(message: String) -> String {
    if message == "run cancelled" {
        return "Run cancelled".to_owned();
    }
    message
}

pub(crate) fn notice_pill(
    message: String,
    tone: NoticeTone,
    progress: f32,
    action: Option<gpui_kit::AnyElement>,
) -> Div {
    let dot_color = match tone {
        NoticeTone::Warning => GOLD,
        NoticeTone::Error => DANGER,
        NoticeTone::Info => MUTED,
    };
    let text_color = match tone {
        NoticeTone::Warning => TEXT,
        NoticeTone::Error => DANGER,
        NoticeTone::Info => MUTED,
    };
    let pill = div()
        .max_w_full()
        .flex()
        .items_center()
        .gap(px(9.))
        .min_h(px(34.))
        .px(px(12.))
        .py(px(7.))
        .rounded(px(11.))
        .bg(rgba(CARD))
        .border_1()
        .border_color(rgba(LINE))
        .shadow_sm()
        .child(dot(dot_color))
        .child(
            div()
                .min_w_0()
                .text_size(px(13.5))
                .line_height(px(18.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(text_color))
                .child(message),
        )
        .when_some(action, |pill, action| pill.child(action));
    div()
        .max_w_full()
        .flex_none()
        .flex()
        .items_center()
        .child(reveal(pill, progress, 0., 4., 0.2))
}
pub(crate) fn visible_activity_state(
    has_pending_questions: bool,
    active: bool,
    state: Option<RunState>,
) -> Option<RunState> {
    if has_pending_questions {
        return Some(RunState::WaitingForUser);
    }
    state.filter(|state| active && is_active_execution_state(*state))
}

pub(crate) fn state_label(state: RunState) -> &'static str {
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

pub(crate) fn status_pill(status: &str) -> Div {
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
