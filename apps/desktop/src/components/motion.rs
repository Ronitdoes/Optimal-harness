use gpui_ce_motion::{Easing, Motion, MotionState, Target, Transition};
use gpui_kit::{Div, prelude::*, px};
use std::{
    cell::Cell,
    time::{Duration, Instant},
};
#[cfg(windows)]
use windows_sys::Win32::UI::WindowsAndMessaging::{
    SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW,
};

const DOCK_DURATION: Duration = Duration::from_millis(240);
const ENTER_DURATION: Duration = Duration::from_millis(200);

pub(crate) const COMPACT_WIDTH: f32 = 970.;
pub(crate) const SESSIONS_WIDTH: f32 = 308.;
pub(crate) const MIN_SESSIONS_WIDTH: f32 = 200.;
pub(crate) const MAX_SESSIONS_WIDTH: f32 = 460.;
pub(crate) const SPLIT_WIDTH: f32 = 720.;
pub(crate) const MIN_CONVERSATION_WIDTH: f32 = 260.;
pub(crate) const MIN_PREVIEW_WIDTH: f32 = 260.;
pub(crate) const MIN_RIGHT_WIDTH: f32 = 180.;
pub(crate) const MAX_RIGHT_WIDTH: f32 = 480.;
pub(crate) const TERMINAL_DEFAULT_HEIGHT: f32 = 240.;
pub(crate) const MIN_TERMINAL_HEIGHT: f32 = 140.;
pub(crate) const MAX_TERMINAL_HEIGHT: f32 = 520.;
const STACKED_COMPOSER_WIDTH: f32 = 620.;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Dock {
    Files,
    Models,
}

impl Dock {
    pub(crate) fn width(self) -> f32 {
        match self {
            Self::Files => 232.,
            Self::Models => 310.,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PaneWidths {
    pub(crate) sessions: f32,
    pub(crate) conversation: Option<f32>,
    pub(crate) files: f32,
    pub(crate) models: f32,
}

impl Default for PaneWidths {
    fn default() -> Self {
        Self {
            sessions: SESSIONS_WIDTH,
            conversation: None,
            files: Dock::Files.width(),
            models: Dock::Models.width(),
        }
    }
}

impl PaneWidths {
    pub(crate) fn right(self, dock: Dock) -> f32 {
        match dock {
            Dock::Files => self.files,
            Dock::Models => self.models,
        }
    }

    pub(crate) fn set_right(&mut self, dock: Dock, width: f32) {
        match dock {
            Dock::Files => self.files = width,
            Dock::Models => self.models = width,
        }
    }

    pub(crate) fn reset_right(&mut self, dock: Dock) {
        self.set_right(dock, dock.width());
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Layout {
    pub(crate) compact: bool,
    pub(crate) preview: bool,
    pub(crate) split: bool,
    pub(crate) sessions: bool,
    pub(crate) right: Option<Dock>,
    pub(crate) stacked: bool,
    pub(crate) sessions_width: f32,
    pub(crate) right_width: f32,
    pub(crate) conversation_width: f32,
}

impl Layout {
    #[cfg(test)]
    pub(crate) fn new(
        viewport: f32,
        sessions_open: bool,
        right: Option<Dock>,
        preview: bool,
    ) -> Self {
        Self::with_widths(
            viewport,
            sessions_open,
            right,
            preview,
            PaneWidths::default(),
        )
    }

    pub(crate) fn with_widths(
        viewport: f32,
        sessions_open: bool,
        right: Option<Dock>,
        preview: bool,
        widths: PaneWidths,
    ) -> Self {
        let compact = viewport < COMPACT_WIDTH;
        let right = right.filter(|dock| !(compact && preview && *dock == Dock::Files));
        let sessions = sessions_open && (!compact || right.is_none());
        let sessions_width = if sessions {
            widths
                .sessions
                .clamp(MIN_SESSIONS_WIDTH, MAX_SESSIONS_WIDTH)
        } else {
            0.
        };
        let right_width = right.map_or(0., |dock| {
            widths.right(dock).clamp(MIN_RIGHT_WIDTH, MAX_RIGHT_WIDTH)
        });
        let center = (viewport - sessions_width - right_width).max(0.);
        let split = preview && !compact && center >= SPLIT_WIDTH;
        let conversation_width = if split {
            let max_conv = (center - MIN_PREVIEW_WIDTH - 4.).max(MIN_CONVERSATION_WIDTH);
            widths
                .conversation
                .unwrap_or_else(|| (center * 0.46).clamp(330., 500.))
                .clamp(MIN_CONVERSATION_WIDTH, max_conv)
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
            sessions_width,
            right_width,
            conversation_width,
        }
    }

    pub(crate) fn show_conversation(self) -> bool {
        !self.preview || self.split
    }

    pub(crate) fn sessions_width(self) -> f32 {
        self.sessions_width
    }
}

pub(crate) struct DesktopMotion {
    clock: Instant,
    sessions: MotionState,
    right: MotionState,
    dock_body: Entrance,
    preview: Entrance,
    empty_mark: Entrance,
    empty_heading: Entrance,
    run: Entrance,
    prompt: Option<(i64, Entrance)>,
}

impl Default for DesktopMotion {
    fn default() -> Self {
        Self {
            clock: Instant::now(),
            sessions: MotionState::default(),
            right: MotionState::default(),
            dock_body: Entrance::default(),
            preview: Entrance::default(),
            empty_mark: Entrance::default(),
            empty_heading: Entrance::default(),
            run: Entrance::default(),
            prompt: None,
        }
    }
}

pub(crate) struct MotionFrame {
    pub(crate) sessions_width: f32,
    pub(crate) right_width: f32,
    pub(crate) dock_body: f32,
    pub(crate) preview: f32,
    pub(crate) empty_mark: f32,
    pub(crate) empty_heading: f32,
    pub(crate) run: f32,
    pub(crate) prompt: Option<(i64, f32)>,
    pub(crate) animating: bool,
}

#[derive(Default)]
pub(crate) struct Entrances {
    pub(crate) preview: bool,
    pub(crate) empty: bool,
    pub(crate) running: bool,
}

impl DesktopMotion {
    pub(crate) fn frame(
        &mut self,
        layout: Layout,
        previous: Option<Layout>,
        entrances: Entrances,
        resizing: bool,
        reduced: bool,
    ) -> MotionFrame {
        self.sample(
            layout,
            previous,
            entrances,
            self.clock.elapsed(),
            reduced,
            resizing,
        )
    }

    fn sample(
        &mut self,
        layout: Layout,
        previous: Option<Layout>,
        entrances: Entrances,
        now: Duration,
        reduced: bool,
        resizing: bool,
    ) -> MotionFrame {
        let snap_docks =
            reduced || resizing || previous.is_some_and(|old| old.compact != layout.compact);
        let mut frame = Sampler {
            now,
            reduced,
            animating: false,
        };
        let sessions_width = frame.dock(&mut self.sessions, layout.sessions_width, snap_docks);
        let right_width = frame.dock(&mut self.right, layout.right_width, snap_docks);
        if previous.and_then(|old| old.right) != layout.right {
            self.dock_body = Entrance::default();
        }
        let prompt = self
            .prompt
            .as_mut()
            .map(|(id, entrance)| (*id, frame.enter(entrance, true, 0)))
            .filter(|(_, progress)| *progress < 1.);
        if prompt.is_none() {
            self.prompt = None;
        }
        MotionFrame {
            sessions_width,
            right_width,
            dock_body: frame.enter(&mut self.dock_body, layout.right.is_some(), 0),
            preview: frame.enter(&mut self.preview, entrances.preview, 0),
            empty_mark: frame.enter(&mut self.empty_mark, entrances.empty, 0),
            empty_heading: frame.enter(&mut self.empty_heading, entrances.empty, 60),
            run: frame.enter(&mut self.run, entrances.running, 0),
            prompt,
            animating: frame.animating,
        }
    }

    pub(crate) fn open_preview(&mut self) {
        self.preview = Entrance::default();
    }

    pub(crate) fn cancel_prompt(&mut self) {
        self.prompt = None;
    }

    pub(crate) fn show_prompt(&mut self, id: i64) {
        self.prompt = Some((id, Entrance::default()));
    }

    pub(crate) fn confirm_prompt(&mut self, local_id: i64, id: i64) {
        if let Some((current, _)) = &mut self.prompt
            && *current == local_id
        {
            *current = id;
        }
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

pub(crate) fn reveal(element: Div, progress: f32, x: f32, y: f32, initial_opacity: f32) -> Div {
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

pub(crate) fn reduced_motion() -> bool {
    thread_local! {
        static PREFERENCE: Cell<Option<(Instant, bool)>> = const { Cell::new(None) };
    }
    PREFERENCE.with(|preference| {
        let now = Instant::now();
        if let Some((checked, reduced)) = preference.get()
            && now.duration_since(checked) < Duration::from_millis(500)
        {
            return reduced;
        }
        let reduced = read_reduced_motion();
        preference.set(Some((now, reduced)));
        reduced
    })
}

#[cfg(not(windows))]
fn read_reduced_motion() -> bool {
    // gpui_kit::init already supplies the App preference from AppKit or the
    // desktop portal. Do not unconditionally override it on Unix.
    false
}

#[cfg(windows)]
fn read_reduced_motion() -> bool {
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
            false,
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
                false,
            )
        };
        assert!(sample(&mut motion, 0, false).prompt.is_none());
        motion.show_prompt(-1);
        assert_eq!(sample(&mut motion, 1, false).prompt, Some((-1, 0.)));
        motion.confirm_prompt(-1, 7);
        let entering = sample(&mut motion, 70, false);
        assert!(entering.animating);
        assert!(matches!(entering.prompt, Some((7, progress)) if (0. ..1.).contains(&progress)));
        let settled = sample(&mut motion, 201, false);
        assert!(settled.prompt.is_none());
        assert!(!settled.animating);
        motion.show_prompt(-2);
        assert_eq!(sample(&mut motion, 202, false).prompt, Some((-2, 0.)));
        motion.cancel_prompt();
        assert!(!sample(&mut motion, 203, false).animating);
        motion.show_prompt(8);
        let reduced = sample(&mut motion, 204, true);
        assert!(reduced.prompt.is_none());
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
        let composer_edge = Dock::Models.width() + STACKED_COMPOSER_WIDTH;
        assert!(Layout::new(composer_edge - 1., false, Some(Dock::Models), false).stacked);
        assert!(!Layout::new(composer_edge, false, Some(Dock::Models), false).stacked);
        assert!(
            Layout::new(700., true, Some(Dock::Files), true)
                .right
                .is_none()
        );
    }

    #[test]
    fn custom_pane_widths_resize_all_four_panels_and_snap_during_drag() {
        let widths = PaneWidths {
            sessions: 240.,
            conversation: Some(540.),
            files: 320.,
            ..PaneWidths::default()
        };
        let layout = Layout::with_widths(1500., true, Some(Dock::Files), true, widths);
        assert!(layout.split);
        assert_eq!(layout.sessions_width, 240.);
        assert_eq!(layout.right_width, 320.);
        assert_eq!(layout.conversation_width, 540.);

        let mut motion = DesktopMotion::default();
        let default_layout = Layout::new(1500., true, Some(Dock::Files), true);
        motion.sample(
            default_layout,
            None,
            Entrances::default(),
            Duration::ZERO,
            false,
            false,
        );
        let settled = motion.sample(
            default_layout,
            Some(default_layout),
            Entrances::default(),
            Duration::from_millis(300),
            false,
            false,
        );
        assert_eq!(settled.sessions_width, SESSIONS_WIDTH);

        let dragged = motion.sample(
            layout,
            Some(default_layout),
            Entrances::default(),
            Duration::from_millis(305),
            false,
            true,
        );
        assert_eq!(dragged.sessions_width, 240.);
        assert_eq!(dragged.right_width, 320.);
        assert!(!dragged.animating);
    }
}
