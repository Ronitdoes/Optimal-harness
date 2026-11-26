use gpui_ce_motion::{Easing, Motion, MotionState, Target, Transition};
use gpui_kit::{Div, prelude::*, px};
use std::time::{Duration, Instant};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW,
};

const DOCK_DURATION: Duration = Duration::from_millis(240);
const ENTER_DURATION: Duration = Duration::from_millis(200);

pub(super) const COMPACT_WIDTH: f32 = 970.;
const SESSIONS_WIDTH: f32 = 244.;
const SPLIT_WIDTH: f32 = 720.;
const STACKED_COMPOSER_WIDTH: f32 = 520.;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Dock {
    Files,
    Activity,
    Models,
}

impl Dock {
    pub(super) fn width(self) -> f32 {
        match self {
            Self::Files => 232.,
            Self::Activity => 300.,
            Self::Models => 310.,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Layout {
    pub(super) compact: bool,
    pub(super) preview: bool,
    pub(super) split: bool,
    pub(super) sessions: bool,
    pub(super) right: Option<Dock>,
    pub(super) stacked: bool,
    pub(super) conversation_width: f32,
}

impl Layout {
    pub(super) fn new(
        viewport: f32,
        sessions_open: bool,
        right: Option<Dock>,
        preview: bool,
    ) -> Self {
        let compact = viewport < COMPACT_WIDTH;
        let right = right.filter(|dock| !(compact && preview && *dock == Dock::Files));
        let sessions = sessions_open && (!compact || right.is_none());
        let center =
            viewport - if sessions { SESSIONS_WIDTH } else { 0. } - right.map_or(0., Dock::width);
        let split = preview && !compact && center >= SPLIT_WIDTH;
        let conversation_width = if split {
            (center * 0.46).clamp(330., 500.)
        } else {
            center
        };
        Self {
            compact,
            preview,
            split,
            sessions,
            right,
            stacked: conversation_width < STACKED_COMPOSER_WIDTH,
            conversation_width,
        }
    }

    pub(super) fn show_conversation(self) -> bool {
        !self.preview || self.split
    }

    pub(super) fn sessions_width(self) -> f32 {
        if self.sessions { SESSIONS_WIDTH } else { 0. }
    }
}

pub(super) struct DesktopMotion {
    clock: Instant,
    sessions: MotionState,
    right: MotionState,
    dock_body: Entrance,
    preview: Entrance,
    permissions: Entrance,
    empty_mark: Entrance,
    empty_heading: Entrance,
    run: Entrance,
    send: Option<Entrance>,
}

impl Default for DesktopMotion {
    fn default() -> Self {
        Self {
            clock: Instant::now(),
            sessions: MotionState::default(),
            right: MotionState::default(),
            dock_body: Entrance::default(),
            preview: Entrance::default(),
            permissions: Entrance::default(),
            empty_mark: Entrance::default(),
            empty_heading: Entrance::default(),
            run: Entrance::default(),
            send: None,
        }
    }
}

pub(super) struct MotionFrame {
    pub(super) sessions_width: f32,
    pub(super) right_width: f32,
    pub(super) dock_body: f32,
    pub(super) preview: f32,
    pub(super) permissions: f32,
    pub(super) empty_mark: f32,
    pub(super) empty_heading: f32,
    pub(super) run: f32,
    pub(super) send: f32,
    pub(super) animating: bool,
}

#[derive(Default)]
pub(super) struct Entrances {
    pub(super) preview: bool,
    pub(super) permissions: bool,
    pub(super) empty: bool,
    pub(super) running: bool,
}

impl DesktopMotion {
    pub(super) fn frame(
        &mut self,
        layout: Layout,
        previous: Option<Layout>,
        entrances: Entrances,
    ) -> MotionFrame {
        self.sample(
            layout,
            previous,
            entrances,
            self.clock.elapsed(),
            reduced_motion(),
        )
    }

    fn sample(
        &mut self,
        layout: Layout,
        previous: Option<Layout>,
        entrances: Entrances,
        now: Duration,
        reduced: bool,
    ) -> MotionFrame {
        let snap_docks = reduced || previous.is_some_and(|old| old.compact != layout.compact);
        let mut frame = Sampler {
            now,
            reduced,
            animating: false,
        };
        let sessions_width = frame.dock(&mut self.sessions, layout.sessions_width(), snap_docks);
        let right_width = frame.dock(
            &mut self.right,
            layout.right.map_or(0., Dock::width),
            snap_docks,
        );
        if previous.and_then(|old| old.right) != layout.right {
            self.dock_body = Entrance::default();
        }
        let send = self
            .send
            .as_mut()
            .map_or(1., |entrance| frame.enter(entrance, true, 0));
        if send >= 1. {
            self.send = None;
        }
        MotionFrame {
            sessions_width,
            right_width,
            dock_body: frame.enter(&mut self.dock_body, layout.right.is_some(), 0),
            preview: frame.enter(&mut self.preview, entrances.preview, 0),
            permissions: frame.enter(&mut self.permissions, entrances.permissions, 0),
            empty_mark: frame.enter(&mut self.empty_mark, entrances.empty, 0),
            empty_heading: frame.enter(&mut self.empty_heading, entrances.empty, 60),
            run: frame.enter(&mut self.run, entrances.running, 0),
            send,
            animating: frame.animating,
        }
    }

    pub(super) fn open_preview(&mut self) {
        self.preview = Entrance::default();
    }

    pub(super) fn send_prompt(&mut self) {
        self.send = Some(Entrance::default());
    }

    pub(super) fn cancel_send(&mut self) {
        self.send = None;
    }
}

struct Sampler {
    now: Duration,
    reduced: bool,
    animating: bool,
}

impl Sampler {
    fn dock(&mut self, state: &mut MotionState, width: f32, snap: bool) -> f32 {
        let motion = Motion::new(Target::default().x(width))
            .initial(Target::default().x(0.))
            .transition(Transition::Tween(DOCK_DURATION, Easing::EaseInOut));
        self.sample(state, motion, snap).max(0.)
    }

    fn enter(&mut self, entrance: &mut Entrance, visible: bool, delay_ms: u64) -> f32 {
        if !visible {
            if entrance.visible {
                *entrance = Entrance::default();
            }
            return 1.;
        }
        entrance.visible = true;
        let motion = Motion::new(Target::default().x(1.))
            .initial(Target::default().x(0.))
            .transition(Transition::Tween(ENTER_DURATION, Easing::EaseOut))
            .delay(Duration::from_millis(delay_ms));
        self.sample(&mut entrance.motion, motion, self.reduced)
            .clamp(0., 1.)
    }

    fn sample(&mut self, state: &mut MotionState, motion: Motion, reduced: bool) -> f32 {
        let frame = state.sample(motion, self.now, reduced);
        self.animating |= frame.is_animating();
        frame.target().x_px()
    }
}

#[derive(Default)]
struct Entrance {
    visible: bool,
    motion: MotionState,
}

pub(super) fn reveal(element: Div, progress: f32, x: f32, y: f32, initial_opacity: f32) -> Div {
    if progress >= 1. {
        return element;
    }
    let remaining = 1. - progress;
    element
        .relative()
        .left(px(x * remaining))
        .top(px(y * remaining))
        .opacity(initial_opacity + (1. - initial_opacity) * progress)
}

fn reduced_motion() -> bool {
    let mut enabled = 0;
    // SPI_GETCLIENTAREAANIMATION writes one Win32 BOOL to the supplied pointer.
    let success = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            std::ptr::from_mut(&mut enabled).cast(),
            0,
        )
    };
    success == 0 || enabled == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dock_reverses_from_displayed_width_and_stops_requesting_frames() {
        let mut motion = DesktopMotion::default();
        let open = Layout::new(1210., true, None, false);
        let closed = Layout::new(1210., false, None, false);
        let sample = |motion: &mut DesktopMotion, layout, previous, ms| {
            motion.sample(
                layout,
                previous,
                Entrances::default(),
                Duration::from_millis(ms),
                false,
            )
        };
        assert!(sample(&mut motion, open, None, 0).animating);
        let midpoint = sample(&mut motion, open, Some(open), 120).sessions_width;
        let reversed = sample(&mut motion, closed, Some(open), 120).sessions_width;
        assert!(midpoint > 0. && midpoint < open.sessions_width());
        assert_eq!(reversed, midpoint);
        let settled = sample(&mut motion, closed, Some(closed), 361);
        assert_eq!(settled.sessions_width, 0.);
        assert!(!settled.animating);
    }

    #[test]
    fn reduced_motion_completes_docks_and_delayed_entrances() {
        let layout = Layout::new(1210., true, Some(Dock::Models), false);
        let frame = DesktopMotion::default().sample(
            layout,
            None,
            Entrances {
                empty: true,
                ..Entrances::default()
            },
            Duration::ZERO,
            true,
        );
        assert_eq!(frame.sessions_width, layout.sessions_width());
        assert_eq!(frame.right_width, Dock::Models.width());
        assert_eq!(frame.empty_heading, 1.);
        assert!(!frame.animating);
    }

    #[test]
    fn entrances_hold_the_stagger_and_stay_settled_until_reopened() {
        let mut motion = DesktopMotion::default();
        let layout = Layout::new(1210., false, None, false);
        let sample = |motion: &mut DesktopMotion, ms, running| {
            motion.sample(
                layout,
                Some(layout),
                Entrances {
                    empty: true,
                    running,
                    ..Entrances::default()
                },
                Duration::from_millis(ms),
                false,
            )
        };
        sample(&mut motion, 0, true);
        let lead = sample(&mut motion, 30, true);
        assert!(lead.empty_mark > 0.);
        assert_eq!(lead.empty_heading, 0.);
        let settled = sample(&mut motion, 300, true);
        assert_eq!(settled.run, 1.);
        assert!(!settled.animating);
        assert!(!sample(&mut motion, 900, true).animating);
        sample(&mut motion, 901, false);
        let restarted = sample(&mut motion, 902, true);
        assert_eq!(restarted.run, 0.);
        assert!(restarted.animating);
    }

    #[test]
    fn sending_a_prompt_replays_the_entrance_and_honors_reduced_motion() {
        let mut motion = DesktopMotion::default();
        let layout = Layout::new(1210., false, None, false);
        let sample = |motion: &mut DesktopMotion, ms, reduced| {
            motion.sample(
                layout,
                Some(layout),
                Entrances::default(),
                Duration::from_millis(ms),
                reduced,
            )
        };
        assert_eq!(sample(&mut motion, 0, false).send, 1.);
        motion.send_prompt();
        assert_eq!(sample(&mut motion, 1, false).send, 0.);
        let entering = sample(&mut motion, 70, false);
        assert!(entering.animating && (0. ..1.).contains(&entering.send));
        let settled = sample(&mut motion, 201, false);
        assert_eq!(settled.send, 1.);
        assert!(!settled.animating);
        motion.send_prompt();
        assert_eq!(sample(&mut motion, 202, false).send, 0.);
        motion.cancel_send();
        assert!(!sample(&mut motion, 203, false).animating);
        motion.send_prompt();
        let reduced = sample(&mut motion, 204, true);
        assert_eq!(reduced.send, 1.);
        assert!(!reduced.animating);
    }

    #[test]
    fn layout_reserves_one_narrow_dock_and_checks_actual_split_space() {
        let narrow = Layout::new(969., true, Some(Dock::Models), false);
        assert!(!narrow.sessions);
        assert_eq!(narrow.right, Some(Dock::Models));
        let wide = Layout::new(970., true, Some(Dock::Models), true);
        assert!(wide.sessions && !wide.show_conversation());
        let edge = SESSIONS_WIDTH + Dock::Files.width() + SPLIT_WIDTH;
        assert!(!Layout::new(edge - 1., true, Some(Dock::Files), true).split);
        assert!(Layout::new(edge, true, Some(Dock::Files), true).split);
        assert!(Layout::new(700., false, Some(Dock::Models), false).stacked);
        assert!(!Layout::new(830., false, Some(Dock::Models), false).stacked);
        assert!(
            Layout::new(700., true, Some(Dock::Files), true)
                .right
                .is_none()
        );
    }
}
