use super::motion::reduced_motion;
use gpui_kit::{
    AnyElement, App, Bounds, DispatchPhase, Div, Element, ElementId, EntityId, FollowMode,
    GlobalElementId, Hitbox, HitboxBehavior, InspectorElementId, IntoElement, LayoutId, ListState,
    Pixels, Point, ScrollDelta, ScrollEvent, ScrollHandle, Stateful, Window, point, prelude::*, px,
};
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

const WHEEL_DURATION: Duration = Duration::from_millis(145);
const BOTTOM_DURATION: Duration = Duration::from_millis(220);

#[derive(Clone, Default)]
pub(super) struct Wheel(Rc<RefCell<WheelState>>);

#[derive(Default)]
struct WheelState {
    animation: Option<Animation>,
    scheduled: bool,
}

struct Animation {
    remaining: Point<Pixels>,
    started: Instant,
    duration: Duration,
    progress: f32,
    bottom: bool,
}

impl Animation {
    fn step(&mut self, now: Instant, immediate: bool) -> (Point<Pixels>, bool) {
        let t = if immediate {
            1.
        } else {
            (now.saturating_duration_since(self.started).as_secs_f32()
                / self.duration.as_secs_f32())
            .min(1.)
        };
        let progress = 1. - (1. - t).powi(3);
        let done = t == 1. || progress == 1.;
        let delta = if done {
            self.remaining
        } else {
            self.remaining * ((progress - self.progress) / (1. - self.progress))
        };
        self.remaining -= delta;
        self.progress = progress;
        (delta, done)
    }
}

#[derive(Clone)]
enum Target {
    Pane {
        handle: ScrollHandle,
        horizontal: bool,
    },
    Transcript(ListState),
}

impl Target {
    fn wheel_delta(&self, delta: ScrollDelta, line_height: Pixels) -> Option<Point<Pixels>> {
        if delta.precise() {
            return None;
        }
        let delta = match self {
            Self::Pane { .. } => delta.pixel_delta(line_height),
            Self::Transcript(_) => delta.pixel_delta(px(20.)),
        };
        Some(match self {
            Self::Transcript(_) => point(px(0.), -delta.y),
            Self::Pane {
                horizontal: true, ..
            } => -delta,
            Self::Pane { .. } => point(
                px(0.),
                if delta.y == px(0.) {
                    -delta.x
                } else {
                    -delta.y
                },
            ),
        })
    }

    fn position(&self) -> (Point<Pixels>, Point<Pixels>) {
        match self {
            Self::Pane { handle, .. } => (-handle.offset(), handle.max_offset()),
            Self::Transcript(list) => {
                let end = list.max_offset_for_scrollbar();
                let offset = -list.scroll_px_offset_for_scrollbar();
                (point(px(0.), offset.y.min(end.y)), end)
            }
        }
    }

    fn advance(&self, delta: Point<Pixels>) {
        match self {
            Self::Pane { handle, .. } => {
                let (offset, max) = self.position();
                let next = offset + delta;
                handle.set_offset(-point(
                    next.x.clamp(px(0.), max.x),
                    next.y.clamp(px(0.), max.y),
                ));
            }
            Self::Transcript(list) => {
                // ListState walks measured rows from its current logical anchor.
                // Backward motion can discover more history as it goes.
                list.scroll_by(delta.y);
            }
        }
    }
}

impl Wheel {
    pub(super) fn cancel(&self) {
        self.0.borrow_mut().animation = None;
    }

    pub(super) fn pane(
        &self,
        child: impl IntoElement,
        handle: ScrollHandle,
        horizontal: bool,
    ) -> impl IntoElement {
        self.wrap(child, Target::Pane { handle, horizontal })
    }

    pub(super) fn transcript(&self, child: impl IntoElement, list: ListState) -> impl IntoElement {
        self.wrap(child, Target::Transcript(list))
    }

    fn wrap(&self, child: impl IntoElement, target: Target) -> ScrollElement {
        ScrollElement {
            child: child.into_any_element(),
            wheel: self.clone(),
            target,
        }
    }

    pub(super) fn to_bottom(&self, list: ListState, view: EntityId, window: &Window, cx: &mut App) {
        let target = Target::Transcript(list.clone());
        if cx.reduce_motion() || reduced_motion() {
            self.cancel();
            list.set_follow_mode(FollowMode::Tail);
            cx.notify(view);
            return;
        }
        let (offset, end) = target.position();
        self.0.borrow_mut().animation = Some(Animation {
            remaining: end - offset,
            started: Instant::now(),
            duration: BOTTOM_DURATION,
            progress: 0.,
            bottom: true,
        });
        self.schedule(target, view, window);
    }

    fn queue(&self, input: Point<Pixels>, now: Instant) {
        let mut state = self.0.borrow_mut();
        let pending = state
            .animation
            .take()
            .filter(|motion| !motion.bottom)
            .map_or(Point::default(), |motion| motion.remaining);
        let accumulate = |old: Pixels, new: Pixels| {
            if (old < px(0.) && new > px(0.)) || (old > px(0.) && new < px(0.)) {
                new
            } else {
                old + new
            }
        };
        state.animation = Some(Animation {
            remaining: point(
                accumulate(pending.x, input.x),
                accumulate(pending.y, input.y),
            ),
            started: now,
            duration: WHEEL_DURATION,
            progress: 0.,
            bottom: false,
        });
    }

    fn schedule(&self, target: Target, view: EntityId, window: &Window) {
        if std::mem::replace(&mut self.0.borrow_mut().scheduled, true) {
            return;
        }
        let wheel = self.clone();
        window.on_next_frame(move |window, cx| {
            let (delta, done, bottom) = {
                let mut state = wheel.0.borrow_mut();
                state.scheduled = false;
                let Some(animation) = &mut state.animation else {
                    return;
                };
                let (delta, done) =
                    animation.step(Instant::now(), cx.reduce_motion() || reduced_motion());
                let bottom = animation.bottom;
                if done {
                    state.animation = None;
                }
                (delta, done, bottom)
            };
            target.advance(delta);
            if done
                && bottom
                && let Target::Transcript(list) = &target
            {
                list.set_follow_mode(FollowMode::Tail);
            }
            cx.notify(view);
            if !done {
                wheel.schedule(target, view, window);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_wheel_steps_keep_the_remaining_distance() {
        let wheel = Wheel::default();
        let now = Instant::now();
        wheel.queue(point(px(0.), px(60.)), now);
        let mid = now + WHEEL_DURATION / 2;
        let (first, done) = wheel
            .0
            .borrow_mut()
            .animation
            .as_mut()
            .unwrap()
            .step(mid, false);
        assert!(!done);
        assert!(first.y > px(0.) && first.y < px(60.));
        wheel.queue(point(px(0.), px(60.)), mid);
        let (last, done) = wheel
            .0
            .borrow_mut()
            .animation
            .as_mut()
            .unwrap()
            .step(mid + WHEEL_DURATION, false);
        assert!(done);
        assert_eq!(first.y + last.y, px(120.));
    }

    #[test]
    fn reversing_a_wheel_step_discards_pending_motion_on_that_axis() {
        let wheel = Wheel::default();
        let now = Instant::now();
        wheel.queue(point(px(4.), px(60.)), now);
        wheel.queue(point(px(0.), px(-30.)), now);
        let (delta, done) = wheel
            .0
            .borrow_mut()
            .animation
            .as_mut()
            .unwrap()
            .step(now, true);
        assert!(done);
        assert_eq!(delta, point(px(4.), px(-30.)));
    }

    #[test]
    fn precision_deltas_pass_through_and_mouse_axis_is_preserved() {
        let target = Target::Pane {
            handle: ScrollHandle::new(),
            horizontal: true,
        };
        assert_eq!(
            target.wheel_delta(ScrollDelta::Pixels(point(px(6.), px(1.))), px(22.)),
            None
        );
        assert_eq!(
            target.wheel_delta(ScrollDelta::Lines(point(3., 0.)), px(22.)),
            Some(point(px(-66.), px(0.))),
        );
    }

    #[test]
    fn cancelling_a_tab_motion_also_cancels_its_queued_callback() {
        let wheel = Wheel::default();
        let queued = wheel.clone();
        wheel.queue(point(px(0.), px(-60.)), Instant::now());
        wheel.cancel();
        assert!(queued.0.borrow().animation.is_none());
        assert!(!Rc::ptr_eq(&wheel.0, &Wheel::default().0));
    }
}

struct ScrollElement {
    child: AnyElement,
    wheel: Wheel,
    target: Target,
}

impl Element for ScrollElement {
    type RequestLayoutState = ();
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Hitbox {
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        self.child.prepaint(window, cx);
        hitbox
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        hitbox: &mut Hitbox,
        window: &mut Window,
        cx: &mut App,
    ) {
        let id = hitbox.id;
        // In bubble order this runs after the native listener. Continuous input
        // reaches that listener, then stops at this scroll surface.
        window.on_mouse_event(move |_: &ScrollEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble && id.should_handle_scroll(window) {
                cx.stop_propagation();
            }
        });
        self.child.paint(window, cx);
        let target = self.target.clone();
        let wheel = self.wheel.clone();
        let view = window.current_view();
        let line_height = window.line_height();
        window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble || !id.should_handle_scroll(window) {
                return;
            }
            let Some(delta) = target.wheel_delta(event.delta, line_height) else {
                wheel.cancel();
                return;
            };
            if cx.reduce_motion() || reduced_motion() {
                wheel.cancel();
                return;
            }
            cx.stop_propagation();
            if delta == Point::default() {
                return;
            }
            if let Target::Transcript(list) = &target
                && delta.y < px(0.)
            {
                list.pause_following_tail();
            }
            wheel.queue(delta, Instant::now());
            wheel.schedule(target.clone(), view, window);
        });
    }
}

#[derive(Clone, Default)]
pub(super) struct PaneScroll {
    pub(super) handle: ScrollHandle,
    pub(super) wheel: Wheel,
}

impl PaneScroll {
    pub(super) fn vertical(&self, pane: Stateful<Div>) -> impl IntoElement {
        self.wheel.pane(
            pane.overflow_y_scroll().track_scroll(&self.handle),
            self.handle.clone(),
            false,
        )
    }
}
