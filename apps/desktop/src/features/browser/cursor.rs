use crate::theme::SURFACE_RADIUS;
use gpui_kit::{
    Bounds, Div, Pixels,
    component::{Icon, Sizable},
    div,
    prelude::*,
    px, rgb, rgba,
};
use optimal_workspace::browser::AgentCursor;
use std::time::{Duration, Instant};

const CURSOR_OUTLINE_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 28 28"><path d="M5.5 3.5 L5.5 22.8 L10.2 18.4 L13.4 25.0 L16.3 23.6 L13.2 17.2 L19.4 17.2 Z" fill="black" stroke="black" stroke-width="2.6" stroke-linejoin="round"/></svg>"#;
const CURSOR_FILL_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 28 28"><path d="M5.5 3.5 L5.5 22.8 L10.2 18.4 L13.4 25.0 L16.3 23.6 L13.2 17.2 L19.4 17.2 Z" fill="black"/></svg>"#;

const CURSOR_VIEWBOX: f32 = 28.;
const CURSOR_SIZE: f32 = 24.;
const HOTSPOT_X: f32 = 5.5 * (CURSOR_SIZE / CURSOR_VIEWBOX);
const HOTSPOT_Y: f32 = 3.5 * (CURSOR_SIZE / CURSOR_VIEWBOX);
const MOVE_DURATION: Duration = Duration::from_millis(220);
const CLICK_DURATION: Duration = Duration::from_millis(480);
const PRESS_DURATION: Duration = Duration::from_millis(160);
const MAX_PULSES: usize = 4;

#[derive(Clone, Copy)]
struct ClickPulse {
    nx: f32,
    ny: f32,
    started: Instant,
}

#[derive(Default)]
pub(super) struct CursorState {
    visible: bool,
    last_seq: u64,
    last_click_seq: u64,
    from: (f32, f32),
    to: (f32, f32),
    move_started: Option<Instant>,
    press_started: Option<Instant>,
    pulses: Vec<ClickPulse>,
}

impl CursorState {
    pub(super) fn clear(&mut self) {
        self.visible = false;
        self.last_seq = 0;
        self.last_click_seq = 0;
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
            self.visible = true;
            self.from = target;
            self.to = target;
            self.last_seq = cursor.seq;
            self.last_click_seq = cursor.click_seq;
            self.move_started = None;
            if cursor.click_seq > 0 {
                self.push_click(target, now);
            }
            return;
        }
        if cursor.seq != self.last_seq {
            self.from = self.position(now, false);
            self.to = target;
            self.move_started = Some(now);
            self.last_seq = cursor.seq;
        }
        if cursor.click_seq > self.last_click_seq {
            self.last_click_seq = cursor.click_seq;
            self.push_click(target, now);
        }
    }

    fn push_click(&mut self, target: (f32, f32), now: Instant) {
        self.press_started = Some(now);
        self.pulses.push(ClickPulse {
            nx: target.0,
            ny: target.1,
            started: now,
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
            .retain(|pulse| now.saturating_duration_since(pulse.started) < CLICK_DURATION);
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
                / CLICK_DURATION.as_secs_f32())
            .clamp(0., 1.);
            let ease = if reduced { 0.5 } else { 1. - (1. - t).powi(3) };
            let fade = if reduced { 0.75 } else { (1. - t).powf(1.4) };
            let px_x = pulse.nx * width;
            let px_y = pulse.ny * height;
            let outer = 12. + 32. * ease;
            let inner = 6. + 18. * ease;
            let outer_alpha = (215. * fade).round().clamp(0., 255.) as u32;
            let inner_alpha = (155. * fade).round().clamp(0., 255.) as u32;
            layer = layer
                .child(
                    div()
                        .absolute()
                        .left(px(px_x - outer * 0.5))
                        .top(px(px_y - outer * 0.5))
                        .size(px(outer))
                        .rounded_full()
                        .border_2()
                        .border_color(rgba(0xffffff00 | outer_alpha)),
                )
                .child(
                    div()
                        .absolute()
                        .left(px(px_x - inner * 0.5))
                        .top(px(px_y - inner * 0.5))
                        .size(px(inner))
                        .rounded_full()
                        .border_1()
                        .border_color(rgba(0x0a0a0a00 | inner_alpha)),
                );
            if t < 0.35 {
                let dot_fade = (1. - t / 0.35).clamp(0., 1.);
                let dot_alpha = (190. * dot_fade).round().clamp(0., 255.) as u32;
                let dot_size = 7. - 2. * (t / 0.35);
                layer = layer.child(
                    div()
                        .absolute()
                        .left(px(px_x - dot_size * 0.5))
                        .top(px(px_y - dot_size * 0.5))
                        .size(px(dot_size))
                        .rounded_full()
                        .bg(rgba(0x0a0a0a00 | dot_alpha))
                        .border_1()
                        .border_color(rgba(0xffffff00 | dot_alpha)),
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
                    .left(px(0.6))
                    .top(px(1.5))
                    .size(px(size))
                    .child(
                        Icon::default()
                            .data(CURSOR_OUTLINE_SVG)
                            .with_size(px(size))
                            .text_color(rgba(0x00000058)),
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
                            .text_color(rgb(0xffffff)),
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
                            .text_color(rgb(0x0a0a0a)),
                    ),
            );
        Some((layer.child(pointer), self.animating(now, reduced)))
    }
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

    fn cursor(x: f32, y: f32, seq: u64, click_seq: u64) -> AgentCursor {
        AgentCursor {
            x,
            y,
            viewport_w: 1000.,
            viewport_h: 500.,
            seq,
            click_seq,
        }
    }

    #[test]
    fn cursor_maps_normalized_coordinates_and_animates_move() {
        let start = Instant::now();
        let mut state = CursorState::default();
        state.update(&cursor(100., 100., 1, 0), false, start);
        assert_eq!(state.position(start, false), (0.1, 0.2));
        state.update(&cursor(600., 300., 2, 0), false, start);
        let mid = state.position(start + Duration::from_millis(110), false);
        assert!(mid.0 > 0.1 && mid.0 < 0.6);
        assert!(mid.1 > 0.2 && mid.1 < 0.6);
        assert_eq!(state.position(start + MOVE_DURATION, false), (0.6, 0.6));
        assert_eq!(state.position(start, true), (0.6, 0.6));
    }

    #[test]
    fn click_pulse_expires_and_caps_queue() {
        let start = Instant::now();
        let mut state = CursorState::default();
        for n in 1..=6 {
            state.update(
                &cursor(n as f32 * 50., 100., n, n),
                false,
                start + Duration::from_millis(n * 10),
            );
        }
        assert_eq!(state.pulses.len(), MAX_PULSES);
        assert!(state.animating(start + Duration::from_millis(100), false));
        state.prune(start + CLICK_DURATION + Duration::from_secs(1));
        assert!(state.pulses.is_empty());
        assert!(!state.animating(start + CLICK_DURATION + Duration::from_secs(1), false));
    }

    #[test]
    fn manual_mode_clears_overlay_and_pulses() {
        let start = Instant::now();
        let mut state = CursorState::default();
        state.update(&cursor(200., 200., 1, 1), false, start);
        assert!(state.visible);
        assert_eq!(state.pulses.len(), 1);
        state.update(&cursor(200., 200., 1, 1), true, start);
        assert!(!state.visible);
        assert!(state.pulses.is_empty());
    }
}
