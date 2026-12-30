use crate::theme::SURFACE_RADIUS;
use gpui_kit::{
    Bounds, Div, FontWeight, Pixels,
    component::{Icon, Sizable},
    div,
    prelude::*,
    px, rgb, rgba,
};
use optimal_workspace::browser::{AgentCursor, CursorAction};
use std::time::{Duration, Instant};

const CURSOR_OUTLINE_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 28 28"><path d="M5.5 3.5 L5.5 22.8 L10.2 18.4 L13.4 25.0 L16.3 23.6 L13.2 17.2 L19.4 17.2 Z" fill="black" stroke="black" stroke-width="2.6" stroke-linejoin="round"/></svg>"#;
const CURSOR_FILL_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 28 28"><path d="M5.5 3.5 L5.5 22.8 L10.2 18.4 L13.4 25.0 L16.3 23.6 L13.2 17.2 L19.4 17.2 Z" fill="black"/></svg>"#;

const CURSOR_VIEWBOX: f32 = 28.;
const CURSOR_SIZE: f32 = 24.;
const HOTSPOT_X: f32 = 5.5 * (CURSOR_SIZE / CURSOR_VIEWBOX);
const HOTSPOT_Y: f32 = 3.5 * (CURSOR_SIZE / CURSOR_VIEWBOX);
const CURSOR_FILL: u32 = 0xf0df55;
const CURSOR_OUTLINE: u32 = 0x201c15;
const PILL_BG: u32 = 0x231e19eb;
const PILL_BORDER: u32 = 0x504941ff;
const PILL_TEXT: u32 = 0xfafafa;
const MOVE_DURATION: Duration = Duration::from_millis(220);
const PULSE_DURATION: Duration = Duration::from_millis(480);
const PRESS_DURATION: Duration = Duration::from_millis(160);
const MAX_PULSES: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PulseKind {
    Click,
    Scroll,
    Focus,
}

#[derive(Clone, Copy)]
struct CursorPulse {
    nx: f32,
    ny: f32,
    started: Instant,
    kind: PulseKind,
}

#[derive(Default)]
pub(super) struct CursorState {
    visible: bool,
    last_seq: u64,
    last_click_seq: u64,
    last_scroll_seq: u64,
    action: CursorAction,
    from: (f32, f32),
    to: (f32, f32),
    move_started: Option<Instant>,
    press_started: Option<Instant>,
    pulses: Vec<CursorPulse>,
}

impl CursorState {
    pub(super) fn clear(&mut self) {
        self.visible = false;
        self.last_seq = 0;
        self.last_click_seq = 0;
        self.last_scroll_seq = 0;
        self.action = CursorAction::Move;
        self.move_started = None;
        self.press_started = None;
        self.pulses.clear();
    }

    pub(super) fn update(&mut self, cursor: &AgentCursor, manual: bool, now: Instant) {
        if manual {
            self.clear();
            return;
        }
        let target = normalize(cursor);
        if !self.visible {
            let start = (0.5, 0.5);
            let moved = (target.0 - start.0).hypot(target.1 - start.1) > 0.01;
            self.visible = true;
            self.from = if moved { start } else { target };
            self.to = target;
            self.last_seq = cursor.seq;
            self.last_click_seq = cursor.click_seq;
            self.last_scroll_seq = cursor.scroll_seq;
            self.action = cursor.action;
            self.move_started = moved.then_some(now);
            if cursor.click_seq > 0 && cursor.action == CursorAction::Click {
                self.push_pulse(target, now, PulseKind::Click);
            } else if cursor.scroll_seq > 0 && cursor.action == CursorAction::Scroll {
                self.push_pulse(target, now, PulseKind::Scroll);
            } else if matches!(cursor.action, CursorAction::Type | CursorAction::Key) {
                self.push_pulse(target, now, PulseKind::Focus);
            }
            return;
        }
        let seq_changed = cursor.seq != self.last_seq;
        if seq_changed {
            self.from = self.position(now, false);
            self.to = target;
            self.move_started = Some(now);
            self.last_seq = cursor.seq;
            self.action = cursor.action;
        }
        if cursor.click_seq > self.last_click_seq {
            self.last_click_seq = cursor.click_seq;
            self.push_pulse(target, now, PulseKind::Click);
        } else if cursor.scroll_seq > self.last_scroll_seq {
            self.last_scroll_seq = cursor.scroll_seq;
            self.push_pulse(target, now, PulseKind::Scroll);
        } else if seq_changed && matches!(cursor.action, CursorAction::Type | CursorAction::Key) {
            self.push_pulse(target, now, PulseKind::Focus);
        }
    }

    fn push_pulse(&mut self, target: (f32, f32), now: Instant, kind: PulseKind) {
        if kind == PulseKind::Click {
            self.press_started = Some(now);
        }
        self.pulses.push(CursorPulse {
            nx: target.0,
            ny: target.1,
            started: now,
            kind,
        });
        if self.pulses.len() > MAX_PULSES {
            let overflow = self.pulses.len() - MAX_PULSES;
            self.pulses.drain(0..overflow);
        }
    }

    fn position(&self, now: Instant, reduced: bool) -> (f32, f32) {
        if reduced {
            return self.to;
        }
        let Some(started) = self.move_started else {
            return self.to;
        };
        let t = (now.saturating_duration_since(started).as_secs_f32()
            / MOVE_DURATION.as_secs_f32())
        .clamp(0., 1.);
        if t >= 1. {
            return self.to;
        }
        let ease = 1. - (1. - t).powi(3);
        (
            self.from.0 + (self.to.0 - self.from.0) * ease,
            self.from.1 + (self.to.1 - self.from.1) * ease,
        )
    }

    fn press_amount(&self, now: Instant, reduced: bool) -> f32 {
        if reduced {
            return 0.;
        }
        let Some(started) = self.press_started else {
            return 0.;
        };
        let t = now.saturating_duration_since(started).as_secs_f32() / PRESS_DURATION.as_secs_f32();
        if t >= 1. {
            return 0.;
        }
        (t * std::f32::consts::PI).sin()
    }

    fn prune(&mut self, now: Instant) {
        self.pulses
            .retain(|pulse| now.saturating_duration_since(pulse.started) < PULSE_DURATION);
        if self
            .move_started
            .is_some_and(|started| now.saturating_duration_since(started) >= MOVE_DURATION)
        {
            self.from = self.to;
            self.move_started = None;
        }
        if self
            .press_started
            .is_some_and(|started| now.saturating_duration_since(started) >= PRESS_DURATION)
        {
            self.press_started = None;
        }
    }

    fn animating(&self, now: Instant, reduced: bool) -> bool {
        if reduced {
            return false;
        }
        !self.pulses.is_empty()
            || self
                .move_started
                .is_some_and(|started| now.saturating_duration_since(started) < MOVE_DURATION)
            || self
                .press_started
                .is_some_and(|started| now.saturating_duration_since(started) < PRESS_DURATION)
    }

    fn label(&self) -> &'static str {
        let clicking = self.press_started.is_some()
            || self
                .pulses
                .iter()
                .any(|pulse| pulse.kind == PulseKind::Click);
        let scrolling = self
            .pulses
            .iter()
            .any(|pulse| pulse.kind == PulseKind::Scroll);
        match self.action {
            CursorAction::Click if clicking => "Clicking",
            CursorAction::Scroll if scrolling => "Scrolling",
            CursorAction::Hover => "Hovering",
            CursorAction::Type => "Typing",
            CursorAction::Key => "Key",
            _ => "Optimal",
        }
    }

    pub(super) fn render(
        &mut self,
        bounds: Bounds<Pixels>,
        reduced: bool,
        now: Instant,
    ) -> Option<(Div, bool)> {
        if !self.visible {
            return None;
        }
        self.prune(now);
        let width = f32::from(bounds.size.width).max(1.);
        let height = f32::from(bounds.size.height).max(1.);
        let (nx, ny) = self.position(now, reduced);
        let cx = nx * width;
        let cy = ny * height;
        let press = self.press_amount(now, reduced);
        let size = CURSOR_SIZE - press * 2.2;
        let scale = size / CURSOR_SIZE;
        let hotspot_x = HOTSPOT_X * scale;
        let hotspot_y = HOTSPOT_Y * scale;
        let mut layer = div()
            .absolute()
            .inset_0()
            .rounded_b(px(SURFACE_RADIUS))
            .overflow_hidden();
        for pulse in &self.pulses {
            let t = (now.saturating_duration_since(pulse.started).as_secs_f32()
                / PULSE_DURATION.as_secs_f32())
            .clamp(0., 1.);
            let ease = if reduced { 0.5 } else { 1. - (1. - t).powi(3) };
            let fade = if reduced { 0.75 } else { (1. - t).powf(1.4) };
            let px_x = pulse.nx * width;
            let px_y = pulse.ny * height;
            let (outer_base, outer_span, inner_base, inner_span) = match pulse.kind {
                PulseKind::Click => (12., 34., 6., 18.),
                PulseKind::Scroll => (18., 38., 10., 20.),
                PulseKind::Focus => (10., 20., 5., 10.),
            };
            let outer = outer_base + outer_span * ease;
            let inner = inner_base + inner_span * ease;
            let outer_alpha = (230. * fade).round().clamp(0., 255.) as u32;
            let inner_alpha = (175. * fade).round().clamp(0., 255.) as u32;
            layer = layer
                .child(
                    div()
                        .absolute()
                        .left(px(px_x - outer * 0.5))
                        .top(px(px_y - outer * 0.5))
                        .size(px(outer))
                        .rounded_full()
                        .border_2()
                        .border_color(rgba((CURSOR_FILL << 8) | outer_alpha)),
                )
                .child(
                    div()
                        .absolute()
                        .left(px(px_x - inner * 0.5))
                        .top(px(px_y - inner * 0.5))
                        .size(px(inner))
                        .rounded_full()
                        .border_1()
                        .border_color(rgba((CURSOR_OUTLINE << 8) | inner_alpha)),
                );
            if pulse.kind == PulseKind::Click && t < 0.35 {
                let dot_fade = (1. - t / 0.35).clamp(0., 1.);
                let dot_alpha = (205. * dot_fade).round().clamp(0., 255.) as u32;
                let dot_size = 7. - 2. * (t / 0.35);
                layer = layer.child(
                    div()
                        .absolute()
                        .left(px(px_x - dot_size * 0.5))
                        .top(px(px_y - dot_size * 0.5))
                        .size(px(dot_size))
                        .rounded_full()
                        .bg(rgba((CURSOR_OUTLINE << 8) | dot_alpha))
                        .border_1()
                        .border_color(rgba((CURSOR_FILL << 8) | dot_alpha)),
                );
            }
        }
        let pointer = div()
            .absolute()
            .left(px(cx - hotspot_x))
            .top(px(cy - hotspot_y + press * 1.4))
            .size(px(size))
            .child(
                div()
                    .absolute()
                    .left(px(0.8))
                    .top(px(1.6))
                    .size(px(size))
                    .child(
                        Icon::default()
                            .data(CURSOR_OUTLINE_SVG)
                            .with_size(px(size))
                            .text_color(rgba(0x00000066)),
                    ),
            )
            .child(
                div()
                    .absolute()
                    .left(px(0.))
                    .top(px(0.))
                    .size(px(size))
                    .child(
                        Icon::default()
                            .data(CURSOR_OUTLINE_SVG)
                            .with_size(px(size))
                            .text_color(rgb(CURSOR_OUTLINE)),
                    ),
            )
            .child(
                div()
                    .absolute()
                    .left(px(0.))
                    .top(px(0.))
                    .size(px(size))
                    .child(
                        Icon::default()
                            .data(CURSOR_FILL_SVG)
                            .with_size(px(size))
                            .text_color(rgb(CURSOR_FILL)),
                    ),
            );
        let (flip_left, flip_up) = pill_flip(nx, ny);
        let mut pill = div()
            .absolute()
            .flex()
            .items_center()
            .gap(px(5.))
            .px(px(7.))
            .py(px(2.))
            .rounded_full()
            .bg(rgba(PILL_BG))
            .border_1()
            .border_color(rgba(PILL_BORDER))
            .text_size(px(10.5))
            .line_height(px(13.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(PILL_TEXT))
            .child(div().size(px(5.)).rounded_full().bg(rgb(CURSOR_FILL)))
            .child(self.label());
        pill = if flip_left {
            pill.right(px((width - cx + 6.).max(4.)))
        } else {
            pill.left(px((cx + 12.).min((width - 4.).max(0.))))
        };
        pill = if flip_up {
            pill.bottom(px((height - cy + 4.).max(4.)))
        } else {
            pill.top(px((cy + 16.).min((height - 4.).max(0.))))
        };
        Some((
            layer.child(pointer).child(pill),
            self.animating(now, reduced),
        ))
    }
}

fn pill_flip(nx: f32, ny: f32) -> (bool, bool) {
    (nx > 0.78, ny > 0.84)
}

fn normalize(cursor: &AgentCursor) -> (f32, f32) {
    (
        (cursor.x / cursor.viewport_w.max(1.)).clamp(0., 1.),
        (cursor.y / cursor.viewport_h.max(1.)).clamp(0., 1.),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cursor(
        x: f32,
        y: f32,
        seq: u64,
        click_seq: u64,
        scroll_seq: u64,
        action: CursorAction,
    ) -> AgentCursor {
        AgentCursor {
            x,
            y,
            viewport_w: 1000.,
            viewport_h: 500.,
            seq,
            click_seq,
            scroll_seq,
            action,
        }
    }

    #[test]
    fn cursor_maps_normalized_coordinates_and_animates_move() {
        let start = Instant::now();
        let mut state = CursorState::default();
        state.update(
            &cursor(100., 100., 1, 0, 0, CursorAction::Move),
            false,
            start,
        );
        assert_eq!(state.position(start, false), (0.5, 0.5));
        assert_eq!(state.position(start + MOVE_DURATION, false), (0.1, 0.2));
        state.update(
            &cursor(600., 300., 2, 0, 0, CursorAction::Move),
            false,
            start + MOVE_DURATION,
        );
        let mid = state.position(start + MOVE_DURATION + Duration::from_millis(110), false);
        assert!(mid.0 > 0.1 && mid.0 < 0.6);
        assert!(mid.1 > 0.2 && mid.1 < 0.6);
        assert_eq!(
            state.position(start + MOVE_DURATION + MOVE_DURATION, false),
            (0.6, 0.6)
        );
        assert_eq!(state.position(start, true), (0.6, 0.6));
    }

    #[test]
    fn click_and_scroll_pulses_expire_and_cap_queue() {
        let start = Instant::now();
        let mut state = CursorState::default();
        for n in 1..=6 {
            state.update(
                &cursor(n as f32 * 50., 100., n, n, 0, CursorAction::Click),
                false,
                start + Duration::from_millis(n * 10),
            );
        }
        assert_eq!(state.pulses.len(), MAX_PULSES);
        assert_eq!(state.label(), "Clicking");
        assert!(state.animating(start + Duration::from_millis(100), false));
        state.prune(start + PULSE_DURATION + Duration::from_secs(1));
        assert!(state.pulses.is_empty());
        assert!(!state.animating(start + PULSE_DURATION + Duration::from_secs(1), false));
        assert_eq!(state.label(), "Optimal");

        let scroll_time = start + Duration::from_secs(2);
        state.update(
            &cursor(500., 250., 7, 6, 1, CursorAction::Scroll),
            false,
            scroll_time,
        );
        assert_eq!(state.pulses.len(), 1);
        assert_eq!(state.pulses[0].kind, PulseKind::Scroll);
        assert_eq!(state.label(), "Scrolling");
        state.update(
            &cursor(500., 250., 7, 6, 1, CursorAction::Scroll),
            false,
            scroll_time + Duration::from_millis(50),
        );
        assert_eq!(state.pulses.len(), 1);
        state.prune(scroll_time + PULSE_DURATION);
        assert!(state.pulses.is_empty());
        assert_eq!(state.label(), "Optimal");
    }

    #[test]
    fn pill_flips_near_right_and_bottom_edges() {
        assert_eq!(pill_flip(0.2, 0.2), (false, false));
        assert_eq!(pill_flip(0.9, 0.2), (true, false));
        assert_eq!(pill_flip(0.2, 0.9), (false, true));
        assert_eq!(pill_flip(0.95, 0.95), (true, true));
    }

    #[test]
    fn manual_mode_clears_overlay_and_pulses() {
        let start = Instant::now();
        let mut state = CursorState::default();
        state.update(
            &cursor(200., 200., 1, 1, 0, CursorAction::Click),
            false,
            start,
        );
        assert!(state.visible);
        assert_eq!(state.pulses.len(), 1);
        state.update(
            &cursor(200., 200., 1, 1, 0, CursorAction::Click),
            true,
            start,
        );
        assert!(!state.visible);
        assert!(state.pulses.is_empty());
    }
}
