use crate::app::motion::reduced_motion;
use gpui_kit::{
    AnyElement, App, Bounds, CursorStyle, DispatchPhase, Div, Element, ElementId, EntityId,
    GlobalElementId, Hitbox, HitboxBehavior, InspectorElementId, IntoElement, LayoutId, ListState,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, ScrollDelta,
    ScrollEvent, ScrollHandle, Stateful, WeakEntity, Window, point, prelude::*, px,
};
use std::{
    cell::RefCell,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

thread_local! {
    static NESTED_SCROLL_STACK: RefCell<Vec<Vec<NestedScroll>>> = const { RefCell::new(Vec::new()) };
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NestedAxis {
    Vertical,
    Horizontal,
}

#[derive(Clone)]
struct NestedScroll {
    hitbox: Hitbox,
    handle: Option<ScrollHandle>,
    axis: NestedAxis,
}

impl NestedScroll {
    fn should_handle(&self, delta: Point<Pixels>, shift: bool, window: &Window) -> bool {
        if !self.hitbox.should_handle_scroll(window) {
            return false;
        }
        match self.axis {
            NestedAxis::Vertical => self
                .handle
                .as_ref()
                .is_none_or(|handle| handle_can_scroll_y(handle, delta.y)),
            NestedAxis::Horizontal => self.handle.as_ref().is_some_and(|handle| {
                handle.max_offset().x > px(0.5) && horizontal_scroll_delta(delta, shift).is_some()
            }),
        }
    }
}

pub(crate) fn horizontal_scroll_delta(delta: Point<Pixels>, shift: bool) -> Option<Pixels> {
    let dx = if shift && delta.x == px(0.) {
        delta.y
    } else {
        delta.x
    };
    if dx == px(0.) {
        return None;
    }
    if shift || dx.abs() >= delta.y.abs() {
        Some(dx)
    } else {
        None
    }
}

fn clamp_horizontal_offset(offset_x: Pixels, dx: Pixels, max_x: Pixels) -> Pixels {
    if max_x <= px(0.5) {
        return px(0.);
    }
    (offset_x + dx).clamp(-max_x, px(0.))
}

fn handle_can_scroll_y(handle: &ScrollHandle, delta_y: Pixels) -> bool {
    let max_y = handle.max_offset().y;
    if max_y <= px(0.5) {
        return false;
    }
    let offset_y = -handle.offset().y;
    if delta_y > px(0.) {
        offset_y > px(0.5)
    } else if delta_y < px(0.) {
        offset_y < max_y - px(0.5)
    } else {
        false
    }
}

pub(crate) fn isolate(child: impl IntoElement) -> AnyElement {
    IsolateScrollElement {
        child: child.into_any_element(),
        handle: None,
    }
    .into_any_element()
}

pub(crate) fn isolate_scrollable(handle: ScrollHandle, child: impl IntoElement) -> AnyElement {
    IsolateScrollElement {
        child: child.into_any_element(),
        handle: Some(handle),
    }
    .into_any_element()
}

pub(crate) fn isolate_horizontal(
    handle: ScrollHandle,
    overflow_flag: Option<Arc<AtomicBool>>,
    child: impl IntoElement,
) -> AnyElement {
    HorizontalScrollElement {
        child: child.into_any_element(),
        handle,
        overflow_flag,
    }
    .into_any_element()
}

struct HorizontalScrollElement {
    child: AnyElement,
    handle: ScrollHandle,
    overflow_flag: Option<Arc<AtomicBool>>,
}

impl Element for HorizontalScrollElement {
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
        NESTED_SCROLL_STACK.with(|stack| {
            if let Some(frame) = stack.borrow_mut().last_mut() {
                frame.push(NestedScroll {
                    hitbox: hitbox.clone(),
                    handle: Some(self.handle.clone()),
                    axis: NestedAxis::Horizontal,
                });
            }
        });
        self.child.prepaint(window, cx);
        if let Some(flag) = &self.overflow_flag {
            let overflows = self.handle.max_offset().x > px(0.5);
            if flag.swap(overflows, Ordering::Relaxed) != overflows {
                let view = window.current_view();
                window.defer(cx, move |_, app| app.notify(view));
            }
        }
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
        self.child.paint(window, cx);
        let id = hitbox.id;
        let handle = self.handle.clone();
        let line_height = window.line_height();
        let view = window.current_view();
        // Registered after child.paint so Bubble (LIFO) reaches this before
        // div's native scroll listener, preventing double-scrolling and
        // supporting Shift+wheel as well as two-finger horizontal gestures.
        window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble || !id.should_handle_scroll(window) {
                return;
            }
            let max_x = handle.max_offset().x;
            if max_x <= px(0.5) {
                return;
            }
            let delta = event.delta.pixel_delta(line_height);
            let Some(dx) = horizontal_scroll_delta(delta, event.modifiers.shift) else {
                return;
            };
            let offset = handle.offset();
            let next_x = clamp_horizontal_offset(offset.x, dx, max_x);
            if next_x != offset.x {
                handle.set_offset(point(next_x, offset.y));
                cx.notify(view);
            }
            cx.stop_propagation();
        });
    }
}

struct IsolateScrollElement {
    child: AnyElement,
    handle: Option<ScrollHandle>,
}

impl Element for IsolateScrollElement {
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
        NESTED_SCROLL_STACK.with(|stack| {
            if let Some(frame) = stack.borrow_mut().last_mut() {
                frame.push(NestedScroll {
                    hitbox: hitbox.clone(),
                    handle: self.handle.clone(),
                    axis: NestedAxis::Vertical,
                });
            }
        });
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
        let handle = self.handle.clone();
        let line_height = window.line_height();
        let should_stop = Rc::new(std::cell::Cell::new(false));
        window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| match phase {
            DispatchPhase::Capture => {
                let active = id.should_handle_scroll(window)
                    && handle.as_ref().is_none_or(|handle| {
                        handle_can_scroll_y(handle, event.delta.pixel_delta(line_height).y)
                    });
                should_stop.set(active);
            }
            DispatchPhase::Bubble => {
                if should_stop.get() && id.should_handle_scroll(window) {
                    cx.stop_propagation();
                }
            }
        });
        self.child.paint(window, cx);
    }
}

const WHEEL_DURATION: Duration = Duration::from_millis(145);

/// Unmeasured rows above the viewport make is_scrolled_to_end inconclusive.
/// Only the distance remaining below the viewport matters for this control.
pub(crate) fn show_jump_button(list: &ListState) -> bool {
    !list.is_following_tail()
        && list.max_offset_for_scrollbar().y + list.scroll_px_offset_for_scrollbar().y > px(1.)
}

#[derive(Clone, Default)]
pub(crate) struct Wheel(Rc<RefCell<WheelState>>);

#[derive(Default)]
struct WheelState {
    animation: Option<Animation>,
    middle: Option<MiddleScroll>,
    scheduled: bool,
    direction: i8,
}

struct MiddleScroll {
    origin: Pixels,
    delta: Pixels,
    dragged: bool,
}

impl MiddleScroll {
    fn update(&mut self, event: &MouseMoveEvent) {
        let distance = (event.position.y - self.origin).as_f32();
        self.delta = px(distance.signum() * ((distance.abs() - 8.).max(0.) / 6.).min(64.));
        self.dragged |= event.pressed_button == Some(MouseButton::Middle) && self.delta != px(0.);
    }
}

struct Animation {
    remaining: Point<Pixels>,
    started: Instant,
    duration: Duration,
    progress: f32,
}

impl Animation {
    fn transcript_step(
        &mut self,
        now: Instant,
        height: Pixels,
        immediate: bool,
    ) -> (Point<Pixels>, bool) {
        let (mut delta, done) = self.step(now, immediate || self.duration.is_zero());
        // Keep consecutive frames overlapping, even when a slow layout lets
        // several wheel ticks accumulate. Stay inside the measured overdraw.
        let limit = (height * 0.25).clamp(px(1.), px(96.));
        let step = delta.y.clamp(-limit, limit);
        if step != delta.y {
            self.remaining.y += delta.y - step;
            delta.y = step;
            return (delta, false);
        }
        (delta, done)
    }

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
        if delta.precise() && matches!(self, Self::Pane { .. }) {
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
        let (offset, max) = self.position();
        let next = offset + delta;
        let next = point(next.x.clamp(px(0.), max.x), next.y.clamp(px(0.), max.y));
        if next == offset {
            return;
        }
        match self {
            Self::Pane { handle, .. } => handle.set_offset(-next),
            Self::Transcript(list) => {
                // At the tail the logical anchor can point past the last row.
                // Scroll from the visible viewport's clamped offset instead.
                // Scrollbar seeks interpret the estimated end as a request
                // to jump to the last row. Preserve relative movement instead.
                let current = -list.scroll_px_offset_for_scrollbar().y;
                list.scroll_by(next.y - current);
            }
        }
    }

    fn vertical_edge(&self, direction: i8) -> bool {
        let (offset, max) = self.position();
        match direction {
            -1 => offset.y <= px(0.5),
            1 => max.y - offset.y <= px(0.5),
            _ => false,
        }
    }

    fn allows_middle(&self) -> bool {
        !matches!(
            self,
            Self::Pane {
                horizontal: true,
                ..
            }
        ) || self.position().1.y > px(0.)
    }
}

/// Exercise the wheel path against the laid-out, virtualized history fixture.
pub(crate) fn smoke_scroll_step(list: &ListState, distance: Pixels) {
    Target::Transcript(list.clone()).advance(point(px(0.), distance));
}

impl Wheel {
    pub(crate) fn cancel(&self) {
        let mut state = self.0.borrow_mut();
        state.animation = None;
        state.middle = None;
    }

    fn transcript_intent(&self, list: &ListState, vertical: Pixels) -> i8 {
        let direction = if vertical > px(0.) {
            list.pause_following_tail();
            -1
        } else if vertical < px(0.) {
            1
        } else {
            return 0;
        };
        self.0.borrow_mut().direction = direction;
        direction
    }

    pub(crate) fn pane(
        &self,
        child: impl IntoElement,
        handle: ScrollHandle,
        horizontal: bool,
    ) -> impl IntoElement {
        self.wrap(child, Target::Pane { handle, horizontal })
    }

    pub(crate) fn transcript(
        &self,
        child: impl IntoElement,
        list: ListState,
        desktop: WeakEntity<crate::app::Desktop>,
        generation: u64,
    ) -> impl IntoElement {
        let mut element = self.wrap(child, Target::Transcript(list));
        element.history = Some((desktop, generation));
        element
    }

    fn wrap(&self, child: impl IntoElement, target: Target) -> ScrollElement {
        ScrollElement {
            child: child.into_any_element(),
            wheel: self.clone(),
            target,
            history: None,
        }
    }

    fn queue(&self, input: Point<Pixels>, now: Instant) {
        let mut state = self.0.borrow_mut();
        let pending = state
            .animation
            .take()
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
        });
    }

    fn schedule(&self, target: Target, view: EntityId, window: &Window) {
        if std::mem::replace(&mut self.0.borrow_mut().scheduled, true) {
            return;
        }
        let wheel = self.clone();
        window.on_next_frame(move |window, cx| {
            let (delta, done) = {
                let mut state = wheel.0.borrow_mut();
                state.scheduled = false;
                if let Some(middle) = &state.middle {
                    if !window.is_window_active() {
                        state.middle = None;
                        cx.notify(view);
                        return;
                    }
                    let delta = middle.delta;
                    if delta == px(0.) {
                        return;
                    }
                    state.direction = if delta < px(0.) { -1 } else { 1 };
                    (point(px(0.), delta), false)
                } else {
                    let Some(animation) = &mut state.animation else {
                        return;
                    };
                    let now = Instant::now();
                    let immediate = cx.reduce_motion() || reduced_motion();
                    let (delta, done) = match &target {
                        Target::Transcript(list) => animation.transcript_step(
                            now,
                            list.viewport_bounds().size.height,
                            immediate,
                        ),
                        _ => animation.step(now, immediate),
                    };
                    if done {
                        state.animation = None;
                    }
                    (delta, done)
                }
            };
            target.advance(delta);
            // Discard residual momentum at a boundary. It must not carry
            // into newly appended messages or a freshly loaded page.
            if let Target::Transcript(_) = &target
                && delta.y != px(0.)
                && target.vertical_edge(if delta.y < px(0.) { -1 } else { 1 })
                && wheel.0.borrow().middle.is_none()
            {
                wheel.cancel();
                cx.notify(view);
                return;
            }
            cx.notify(view);
            if !done {
                wheel.schedule(target, view, window);
            }
        });
    }

    fn middle_events(&self, hitbox: &Hitbox, target: &Target, window: &mut Window) {
        let id = hitbox.id;
        let view = window.current_view();
        let wheel = self.clone();
        let middle_target = target.clone();
        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
            if event.button != MouseButton::Middle {
                if phase == DispatchPhase::Capture && wheel.0.borrow_mut().middle.take().is_some() {
                    cx.notify(view);
                }
                return;
            }
            if phase != DispatchPhase::Bubble {
                return;
            }
            let mut state = wheel.0.borrow_mut();
            if state.middle.take().is_some() {
                cx.stop_propagation();
                cx.notify(view);
            } else if id.is_hovered(window) && middle_target.allows_middle() {
                state.animation = None;
                state.middle = Some(MiddleScroll {
                    origin: event.position.y,
                    delta: px(0.),
                    dragged: false,
                });
                cx.stop_propagation();
                cx.notify(view);
            }
        });
        let wheel = self.clone();
        let middle_target = target.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase != DispatchPhase::Capture {
                return;
            }
            if let Some(middle) = &mut wheel.0.borrow_mut().middle {
                middle.update(event);
            } else {
                return;
            }
            wheel.schedule(middle_target.clone(), view, window);
            cx.notify(view);
        });
        let wheel = self.clone();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
            if phase == DispatchPhase::Capture && event.button == MouseButton::Middle {
                let mut state = wheel.0.borrow_mut();
                if state.middle.as_ref().is_some_and(|middle| middle.dragged) {
                    state.middle = None;
                    cx.notify(view);
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delayed_transcript_frames_preserve_distance_without_skipping_a_viewport() {
        for distance in [-960., 960.] {
            let wheel = Wheel::default();
            let now = Instant::now();
            wheel.queue(point(px(0.), px(distance)), now);
            let mut state = wheel.0.borrow_mut();
            let animation = state.animation.as_mut().unwrap();
            let mut total = px(0.);
            for frame in 1..=10 {
                let (step, done) =
                    animation.transcript_step(now + WHEEL_DURATION * frame, px(400.), false);
                assert!(step.y.abs() <= px(96.));
                total += step.y;
                assert_eq!(done, frame == 10);
            }
            assert_eq!(total, px(distance));
        }
    }

    #[test]
    fn precision_and_reduced_motion_bursts_stay_inside_measured_rows() {
        let target = Target::Transcript(ListState::new(0, gpui_kit::ListAlignment::Top, px(360.)));
        for precise in [true, false] {
            let wheel = Wheel::default();
            let now = Instant::now();
            for _ in 0..4 {
                let event = if precise {
                    ScrollDelta::Pixels(point(px(0.), px(-240.)))
                } else {
                    ScrollDelta::Lines(point(0., -12.))
                };
                wheel.queue(target.wheel_delta(event, px(22.)).unwrap(), now);
            }
            let mut state = wheel.0.borrow_mut();
            let animation = state.animation.as_mut().unwrap();
            if precise {
                animation.duration = Duration::ZERO;
            }
            for frame in 1..=10 {
                let (delta, done) = animation.transcript_step(now, px(800.), !precise);
                assert_eq!(delta.y, px(96.));
                assert_eq!(done, frame == 10);
            }
        }
    }

    #[test]
    fn wheel_at_a_transcript_boundary_still_signals_history_paging() {
        let list = ListState::new(0, gpui_kit::ListAlignment::Top, px(0.));
        list.set_follow_mode(gpui_kit::FollowMode::Tail);
        let target = Target::Transcript(list.clone());
        let wheel = Wheel::default();

        let earlier = wheel.transcript_intent(&list, px(20.));
        assert_eq!(earlier, -1);
        assert!(!list.is_following_tail());
        assert!(target.vertical_edge(earlier));
        wheel.cancel();
        assert_eq!(wheel.0.borrow().direction, earlier);

        let newer = wheel.transcript_intent(&list, px(-20.));
        assert_eq!(newer, 1);
        assert!(target.vertical_edge(newer));
        wheel.cancel();
        assert_eq!(wheel.0.borrow().direction, newer);
    }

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

    #[test]
    fn middle_scroll_moves_in_both_directions_and_stops_near_the_origin() {
        let mut middle = MiddleScroll {
            origin: px(100.),
            delta: px(0.),
            dragged: false,
        };
        let moved = |y, pressed_button| MouseMoveEvent {
            position: point(px(0.), px(y)),
            pressed_button,
            modifiers: Default::default(),
        };
        middle.update(&moved(70., Some(MouseButton::Middle)));
        assert!(middle.delta < px(0.) && middle.dragged);
        middle.update(&moved(130., None));
        assert!(middle.delta > px(0.));
        middle.update(&moved(104., None));
        assert_eq!(middle.delta, px(0.));
    }

    #[test]
    fn nested_scroll_isolation_yields_when_empty_or_at_vertical_edges() {
        let handle = ScrollHandle::new();
        assert!(!handle_can_scroll_y(&handle, px(-20.)));
        assert!(!handle_can_scroll_y(&handle, px(20.)));
        assert!(!handle_can_scroll_y(&handle, px(0.)));
    }

    #[test]
    fn horizontal_scroll_delta_routes_gestures_and_shift_wheel() {
        assert_eq!(
            horizontal_scroll_delta(point(px(-24.), px(0.)), false),
            Some(px(-24.))
        );
        assert_eq!(
            horizontal_scroll_delta(point(px(-24.), px(8.)), false),
            Some(px(-24.))
        );
        assert_eq!(
            horizontal_scroll_delta(point(px(4.), px(-24.)), false),
            None
        );
        assert_eq!(
            horizontal_scroll_delta(point(px(0.), px(-24.)), false),
            None
        );
        assert_eq!(
            horizontal_scroll_delta(point(px(0.), px(-24.)), true),
            Some(px(-24.))
        );
        assert_eq!(
            horizontal_scroll_delta(point(px(18.), px(-24.)), true),
            Some(px(18.))
        );
        assert_eq!(
            clamp_horizontal_offset(px(0.), px(-40.), px(200.)),
            px(-40.)
        );
        assert_eq!(
            clamp_horizontal_offset(px(-190.), px(-40.), px(200.)),
            px(-200.)
        );
        assert_eq!(clamp_horizontal_offset(px(-10.), px(40.), px(200.)), px(0.));
        assert_eq!(clamp_horizontal_offset(px(0.), px(-40.), px(0.)), px(0.));
    }
}

struct ScrollElement {
    child: AnyElement,
    wheel: Wheel,
    target: Target,
    history: Option<(WeakEntity<crate::app::Desktop>, u64)>,
}

struct ScrollPrepaint {
    hitbox: Hitbox,
    nested_hitboxes: Vec<NestedScroll>,
}

impl Element for ScrollElement {
    type RequestLayoutState = ();
    type PrepaintState = ScrollPrepaint;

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
    ) -> ScrollPrepaint {
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        NESTED_SCROLL_STACK.with(|stack| stack.borrow_mut().push(Vec::new()));
        let jump_visible =
            matches!(&self.target, Target::Transcript(list) if show_jump_button(list));
        self.child.prepaint(window, cx);
        let nested_hitboxes = NESTED_SCROLL_STACK
            .with(|stack| stack.borrow_mut().pop())
            .unwrap_or_default();
        if let Some((desktop, generation)) = self.history.clone() {
            let (direction, moving) = {
                let mut wheel = self.wheel.0.borrow_mut();
                (
                    std::mem::take(&mut wheel.direction),
                    wheel.animation.is_some() || wheel.middle.is_some(),
                )
            };
            window.defer(cx, move |window, app| {
                let _ = desktop.update(app, |this, cx| {
                    if this.generation == generation {
                        // Layout may re-engage follow mode on the last frame
                        // of a gesture, after the overlay has already rendered.
                        if this.probe_history(direction, moving)
                            || show_jump_button(&this.list) != jump_visible
                        {
                            cx.notify();
                        }
                        this.advance_history_smoke(window, cx);
                    }
                });
            });
        }
        ScrollPrepaint {
            hitbox,
            nested_hitboxes,
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        prepaint: &mut ScrollPrepaint,
        window: &mut Window,
        cx: &mut App,
    ) {
        let id = prepaint.hitbox.id;
        let nested_hitboxes = prepaint.nested_hitboxes.clone();
        self.wheel
            .middle_events(&prepaint.hitbox, &self.target, window);
        // In bubble order this runs after the native listener. Continuous input
        // reaches that listener, then stops at this scroll surface.
        window.on_mouse_event(move |_: &ScrollEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble && id.should_handle_scroll(window) {
                cx.stop_propagation();
            }
        });
        self.child.paint(window, cx);
        if self.wheel.0.borrow().middle.is_some() && window.is_window_active() {
            // Autoscroll keeps control when the pointer moves over another part of the window.
            window.set_window_cursor_style(CursorStyle::ResizeUpDown);
        }
        let target = self.target.clone();
        let wheel = self.wheel.clone();
        let history = self.history.clone();
        let view = window.current_view();
        let line_height = window.line_height();
        window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
            let nested_delta = event.delta.pixel_delta(line_height);
            if phase != DispatchPhase::Bubble
                || !id.should_handle_scroll(window)
                || nested_hitboxes
                    .iter()
                    .any(|nested| nested.should_handle(nested_delta, event.modifiers.shift, window))
            {
                return;
            }
            if wheel.0.borrow_mut().middle.take().is_some() {
                cx.notify(view);
            }
            let leaving_tail =
                matches!(&target, Target::Transcript(list) if list.is_following_tail());
            if let Target::Transcript(list) = &target {
                let direction = wheel.transcript_intent(list, event.delta.pixel_delta(px(20.)).y);
                if direction != 0 {
                    cx.notify(view);
                    // A clamped viewport can still have history beyond this page.
                    // Let the prepaint probe see the input before swallowing it.
                    if target.vertical_edge(direction) {
                        wheel.cancel();
                        if let Some((desktop, generation)) = &history {
                            let _ = desktop.update(cx, |this, cx| {
                                if this.generation == *generation
                                    && this.probe_history(direction, true)
                                {
                                    cx.notify();
                                }
                            });
                        }
                        cx.stop_propagation();
                        return;
                    }
                }
            }
            let Some(mut delta) = target.wheel_delta(event.delta, line_height) else {
                wheel.cancel();
                return;
            };
            if matches!(target, Target::Pane { .. }) && (cx.reduce_motion() || reduced_motion()) {
                wheel.cancel();
                return;
            }
            cx.stop_propagation();
            if delta == Point::default() {
                return;
            }
            if leaving_tail && delta.y < px(0.) {
                // Move off the tail before another layout can re-engage tail follow.
                let step = point(px(0.), delta.y.max(px(-12.)));
                target.advance(step);
                delta -= step;
            }
            if delta == Point::default() {
                wheel.cancel();
                return;
            }
            wheel.queue(delta, Instant::now());
            // Trackpad events already carry momentum. Coalesce them per layout
            // without easing, keeping the same measured-row limit as the wheel.
            if event.delta.precise()
                && let Some(animation) = &mut wheel.0.borrow_mut().animation
            {
                animation.duration = Duration::ZERO;
            }
            wheel.schedule(target.clone(), view, window);
            cx.notify(view);
        });
    }
}

#[derive(Clone, Default)]
pub(crate) struct PaneScroll {
    pub(crate) handle: ScrollHandle,
    pub(crate) wheel: Wheel,
}

impl PaneScroll {
    pub(crate) fn vertical(&self, pane: Stateful<Div>) -> impl IntoElement {
        self.wheel.pane(
            pane.overflow_y_scroll().track_scroll(&self.handle),
            self.handle.clone(),
            false,
        )
    }
}
