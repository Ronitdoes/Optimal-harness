use gpui_ce_motion::{Easing, Motion, MotionState, Target, Transition};
use gpui_kit::{Div, canvas, div, prelude::*, px};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    f32::consts::FRAC_PI_2,
    rc::Rc,
    time::{Duration, Instant},
};
#[cfg(windows)]
use windows_sys::Win32::UI::WindowsAndMessaging::{
    SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW,
};

const DOCK_DURATION: Duration = Duration::from_millis(240);
const ENTER_DURATION: Duration = Duration::from_millis(200);
const COMPOSER_MORPH_DURATION: Duration = Duration::from_millis(240);
const APPROVAL_MORPH_DURATION: Duration = Duration::from_millis(340);
const DISCLOSURE_DURATION: Duration = Duration::from_millis(220);
const ACTIVITY_ENTER_DURATION: Duration = Duration::from_millis(240);
const PREVIEW_ENTER_DURATION: Duration = Duration::from_millis(200);
const STAGGER_STEP_MS: u64 = 24;
const MAX_STAGGER_MS: u64 = 120;
const HEIGHT_EPSILON_PX: f32 = 0.5;
const SETTLED_EXIT_EPSILON: f32 = 0.001;
const SETTLED_OPEN_EPSILON: f32 = 0.999;
const MAX_CACHED_HEIGHTS: usize = 512;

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
    notice: Entrance,
    notice_text: Option<String>,
    question: MotionState,
    approval: MotionState,
    approval_details: MotionState,
    question_heights: HeightCache,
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
            notice: Entrance::default(),
            notice_text: None,
            question: MotionState::default(),
            approval: MotionState::default(),
            approval_details: MotionState::default(),
            question_heights: HeightCache::default(),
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
    pub(crate) notice: f32,
    pub(crate) question: f32,
    pub(crate) approval: f32,
    pub(crate) approval_details: f32,
    pub(crate) prompt: Option<(i64, f32)>,
    pub(crate) animating: bool,
}

#[derive(Default)]
pub(crate) struct Entrances {
    pub(crate) preview: bool,
    pub(crate) empty: bool,
    pub(crate) running: bool,
    pub(crate) notice: Option<String>,
    pub(crate) question: bool,
    pub(crate) approval: bool,
    pub(crate) approval_expanded: bool,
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
        if entrances.notice != self.notice_text {
            self.notice_text = entrances.notice.clone();
            self.notice = Entrance::default();
        }
        let question_motion =
            Motion::new(Target::default().x(if entrances.question { 1. } else { 0. }))
                .initial(Target::default().x(if entrances.question { 1. } else { 0. }))
                .transition(Transition::Tween(
                    COMPOSER_MORPH_DURATION,
                    Easing::EaseInOut,
                ));
        let question = frame
            .sample(&mut self.question, question_motion, reduced)
            .clamp(0., 1.);
        let approval_motion =
            Motion::new(Target::default().x(if entrances.approval { 1. } else { 0. }))
                .initial(Target::default().x(if entrances.approval { 1. } else { 0. }))
                .transition(Transition::Tween(
                    APPROVAL_MORPH_DURATION,
                    Easing::EaseInOut,
                ));
        let approval = frame
            .sample(&mut self.approval, approval_motion, reduced)
            .clamp(0., 1.);
        let details_target = if entrances.approval && entrances.approval_expanded {
            1.
        } else {
            0.
        };
        let approval_details_motion = Motion::new(Target::default().x(details_target))
            .initial(Target::default().x(details_target))
            .transition(Transition::Tween(DISCLOSURE_DURATION, Easing::EaseInOut));
        let approval_details = frame
            .sample(&mut self.approval_details, approval_details_motion, reduced)
            .clamp(0., 1.);
        MotionFrame {
            sessions_width,
            right_width,
            dock_body: frame.enter(&mut self.dock_body, layout.right.is_some(), 0),
            preview: frame.enter(&mut self.preview, entrances.preview, 0),
            empty_mark: frame.enter(&mut self.empty_mark, entrances.empty, 0),
            empty_heading: frame.enter(&mut self.empty_heading, entrances.empty, 60),
            run: frame.enter(&mut self.run, entrances.running, 0),
            notice: frame.enter(&mut self.notice, entrances.notice.is_some(), 0),
            question,
            approval,
            approval_details,
            prompt,
            animating: frame.animating,
        }
    }

    pub(crate) fn question_heights(&self) -> HeightCache {
        Rc::clone(&self.question_heights)
    }

    pub(crate) fn composer_height(&self, key: &MotionKey) -> Option<f32> {
        self.question_heights.borrow().get(key).copied()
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

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) enum MotionKey {
    Thinking(i64),
    Command(String),
    TurnSummary(i64),
    ActivityGroup(i64),
    ActivityItem(i64),
    SubagentRow(i64, usize),
    InlineDiff(String),
    InlineDiffSnapshot(String),
    RunSummaryMore(i64),
    SubagentGroup(usize),
    SubagentCommand(String),
    SubagentDetail(usize, usize),
    PreviewText(i64),
    PreviewReasoning(i64),
    LiveCommand(String),
    ComposerPrompt,
    ComposerQuestion,
    ComposerDock,
    ComposerWorkspaceHeader,
    ComposerApprovalHeader,
    ApprovalDetails(i64),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RevealKind {
    Disclosure,
    Enter,
    Preview,
}

impl RevealKind {
    fn duration(self) -> Duration {
        match self {
            Self::Disclosure => DISCLOSURE_DURATION,
            Self::Enter => ACTIVITY_ENTER_DURATION,
            Self::Preview => PREVIEW_ENTER_DURATION,
        }
    }

    fn easing(self) -> Easing {
        match self {
            Self::Disclosure => Easing::EaseInOut,
            Self::Enter | Self::Preview => Easing::EaseOut,
        }
    }
}

struct RevealEntry {
    state: MotionState,
    target: f32,
    initial: f32,
    value: f32,
    kind: RevealKind,
    delay: Duration,
    row_id: Option<i64>,
    is_tail: bool,
    remove_when_settled: bool,
}

#[derive(Default)]
pub(crate) struct TranscriptMotionTick {
    pub(crate) animating: bool,
    pub(crate) remeasure_row_ids: Vec<i64>,
    pub(crate) remeasure_tail: bool,
}

pub(crate) type HeightCache = Rc<RefCell<HashMap<MotionKey, f32>>>;

pub(crate) struct TranscriptMotion {
    clock: Instant,
    entries: HashMap<MotionKey, RevealEntry>,
    heights: HeightCache,
    seen_preview_text: Option<i64>,
    seen_preview_reasoning: Option<i64>,
    seen_live_commands: HashSet<String>,
}

impl Default for TranscriptMotion {
    fn default() -> Self {
        Self {
            clock: Instant::now(),
            entries: HashMap::new(),
            heights: Rc::default(),
            seen_preview_text: None,
            seen_preview_reasoning: None,
            seen_live_commands: HashSet::new(),
        }
    }
}

impl TranscriptMotion {
    pub(crate) fn heights(&self) -> HeightCache {
        Rc::clone(&self.heights)
    }

    pub(crate) fn measured_height(&self, key: &MotionKey) -> Option<f32> {
        self.heights.borrow().get(key).copied()
    }

    pub(crate) fn toggle(
        &mut self,
        key: MotionKey,
        opening: bool,
        row_id: Option<i64>,
        is_tail: bool,
        reduced: bool,
    ) {
        if reduced {
            self.entries.remove(&key);
            return;
        }
        let target = if opening { 1. } else { 0. };
        let initial = if opening { 0. } else { 1. };
        match self.entries.get_mut(&key) {
            Some(entry) => {
                entry.target = target;
                entry.kind = RevealKind::Disclosure;
                entry.delay = Duration::ZERO;
                entry.row_id = row_id;
                entry.is_tail = is_tail;
                entry.remove_when_settled = true;
            }
            None => {
                self.entries.insert(
                    key,
                    RevealEntry {
                        state: MotionState::default(),
                        target,
                        initial,
                        value: initial,
                        kind: RevealKind::Disclosure,
                        delay: Duration::ZERO,
                        row_id,
                        is_tail,
                        remove_when_settled: true,
                    },
                );
            }
        }
    }

    pub(crate) fn enter(
        &mut self,
        key: MotionKey,
        kind: RevealKind,
        row_id: Option<i64>,
        is_tail: bool,
        reduced: bool,
    ) {
        self.enter_delayed(key, kind, 0, row_id, is_tail, reduced);
    }

    pub(crate) fn enter_staggered(
        &mut self,
        key: MotionKey,
        index: usize,
        row_id: Option<i64>,
        reduced: bool,
    ) {
        let delay_ms = (index as u64)
            .saturating_mul(STAGGER_STEP_MS)
            .min(MAX_STAGGER_MS);
        self.enter_delayed(key, RevealKind::Enter, delay_ms, row_id, false, reduced);
    }

    fn enter_delayed(
        &mut self,
        key: MotionKey,
        kind: RevealKind,
        delay_ms: u64,
        row_id: Option<i64>,
        is_tail: bool,
        reduced: bool,
    ) {
        if reduced {
            self.entries.remove(&key);
            return;
        }
        self.entries.entry(key).or_insert_with(|| RevealEntry {
            state: MotionState::default(),
            target: 1.,
            initial: 0.,
            value: 0.,
            kind,
            delay: Duration::from_millis(delay_ms),
            row_id,
            is_tail,
            remove_when_settled: true,
        });
    }

    pub(crate) fn sync_live(
        &mut self,
        preview_text_id: Option<i64>,
        preview_reasoning_id: Option<i64>,
        live_command_ids: impl IntoIterator<Item = String>,
        reduced: bool,
    ) {
        if preview_text_id != self.seen_preview_text {
            self.seen_preview_text = preview_text_id;
            if let Some(id) = preview_text_id {
                self.enter(
                    MotionKey::PreviewText(id),
                    RevealKind::Preview,
                    None,
                    true,
                    reduced,
                );
            }
        }
        if preview_reasoning_id != self.seen_preview_reasoning {
            self.seen_preview_reasoning = preview_reasoning_id;
            if let Some(id) = preview_reasoning_id {
                self.enter(
                    MotionKey::PreviewReasoning(id),
                    RevealKind::Preview,
                    None,
                    true,
                    reduced,
                );
            }
        }
        let mut current = HashSet::new();
        for id in live_command_ids {
            if !self.seen_live_commands.contains(&id) {
                self.enter(
                    MotionKey::LiveCommand(id.clone()),
                    RevealKind::Enter,
                    None,
                    true,
                    reduced,
                );
            }
            current.insert(id);
        }
        self.seen_live_commands = current;
    }

    pub(crate) fn progress(&self, key: &MotionKey, steady_open: bool) -> f32 {
        self.entries
            .get(key)
            .map_or(if steady_open { 1. } else { 0. }, |entry| {
                entry.value.clamp(0., 1.)
            })
    }

    pub(crate) fn is_visible(&self, key: &MotionKey, steady_open: bool) -> bool {
        steady_open
            || self
                .entries
                .get(key)
                .is_some_and(|entry| entry.target > 0. || entry.value > SETTLED_EXIT_EPSILON)
    }

    pub(crate) fn tick(&mut self, reduced: bool) -> TranscriptMotionTick {
        self.tick_at(self.clock.elapsed(), reduced)
    }

    fn tick_at(&mut self, now: Duration, reduced: bool) -> TranscriptMotionTick {
        let mut result = TranscriptMotionTick::default();
        if self.entries.is_empty() {
            return result;
        }
        let mut settled = Vec::new();
        for (key, entry) in &mut self.entries {
            let motion = Motion::new(Target::default().x(entry.target))
                .initial(Target::default().x(entry.initial))
                .transition(Transition::Tween(
                    entry.kind.duration(),
                    entry.kind.easing(),
                ))
                .delay(entry.delay);
            let frame = entry.state.sample(motion, now, reduced);
            let next = frame.target().x_px().clamp(0., 1.);
            entry.value = next;
            if entry.kind == RevealKind::Disclosure {
                if entry.is_tail {
                    result.remeasure_tail = true;
                } else if let Some(row_id) = entry.row_id
                    && !result.remeasure_row_ids.contains(&row_id)
                {
                    result.remeasure_row_ids.push(row_id);
                }
            }
            if frame.is_animating() {
                result.animating = true;
            } else if entry.remove_when_settled {
                settled.push(key.clone());
            }
        }
        for key in settled {
            self.entries.remove(&key);
        }
        if self.heights.borrow().len() > MAX_CACHED_HEIGHTS {
            let active: HashSet<_> = self.entries.keys().cloned().collect();
            self.heights
                .borrow_mut()
                .retain(|key, _| active.contains(key));
        }
        result
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.heights.borrow_mut().clear();
        self.seen_preview_text = None;
        self.seen_preview_reasoning = None;
        self.seen_live_commands.clear();
    }

    #[cfg(test)]
    pub(crate) fn is_idle(&self) -> bool {
        self.entries.is_empty()
    }
}

pub(crate) fn record_measured_height_changed(
    heights: &HeightCache,
    key: &MotionKey,
    height: f32,
) -> bool {
    if !height.is_finite() || height <= HEIGHT_EPSILON_PX {
        return false;
    }
    let mut map = heights.borrow_mut();
    let changed = map
        .get(key)
        .is_none_or(|&previous| (previous - height).abs() > HEIGHT_EPSILON_PX);
    if changed {
        map.insert(key.clone(), height);
    }
    changed
}

pub(crate) fn record_measured_height(heights: &HeightCache, key: &MotionKey, height: f32) {
    let _ = record_measured_height_changed(heights, key, height);
}

pub(crate) fn collapsible(
    element: Div,
    progress: f32,
    measured_height: Option<f32>,
    key: MotionKey,
    heights: HeightCache,
) -> Div {
    let observer = {
        let key = key.clone();
        let heights = Rc::clone(&heights);
        canvas(
            move |bounds, _, _| {
                record_measured_height(&heights, &key, f32::from(bounds.size.height));
            },
            |_, (), _, _| {},
        )
        .absolute()
        .inset_0()
    };
    let measured_inner = div()
        .relative()
        .w_full()
        .min_w_0()
        .child(element)
        .child(observer);
    if progress >= SETTLED_OPEN_EPSILON {
        return measured_inner;
    }
    let progress = progress.clamp(0., 1.);
    match measured_height {
        Some(height) => div()
            .relative()
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .h(px((height * progress).max(0.)))
            .opacity(progress)
            .child(
                div()
                    .absolute()
                    .top(px(-4. * (1. - progress)))
                    .left_0()
                    .right_0()
                    .child(measured_inner),
            ),
        None => div()
            .relative()
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .h(px(0.))
            .opacity(0.)
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .child(measured_inner),
            ),
    }
}

pub(crate) fn rotating_chevron(size: f32, progress: f32, color: u32) -> Div {
    crate::theme::icon_rotated(
        crate::theme::RIGHT,
        size,
        progress.clamp(0., 1.) * FRAC_PI_2,
    )
    .text_color(gpui_kit::rgb(color))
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
    false
}

#[cfg(windows)]
fn read_reduced_motion() -> bool {
    let mut enabled = 0;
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

    #[test]
    fn disclosure_reverses_mid_flight_and_prunes_on_settle() {
        let mut motion = TranscriptMotion::default();
        let key = MotionKey::Command("cmd-1".into());
        assert!(!motion.is_visible(&key, false));
        assert_eq!(motion.progress(&key, false), 0.);

        motion.toggle(key.clone(), true, Some(42), false, false);
        assert!(motion.is_visible(&key, true));
        let start = motion.tick_at(Duration::ZERO, false);
        assert!(start.animating);
        assert_eq!(start.remeasure_row_ids, vec![42]);

        let mid = motion.tick_at(Duration::from_millis(110), false);
        assert!(mid.animating);
        let mid_progress = motion.progress(&key, true);
        assert!(mid_progress > 0. && mid_progress < 1.);

        motion.toggle(key.clone(), false, Some(42), false, false);
        let reversed = motion.tick_at(Duration::from_millis(110), false);
        assert!(reversed.animating);
        assert_eq!(motion.progress(&key, false), mid_progress);
        assert!(motion.is_visible(&key, false));

        let settled = motion.tick_at(Duration::from_millis(400), false);
        assert!(!settled.animating);
        assert!(!motion.is_visible(&key, false));
        assert_eq!(motion.progress(&key, false), 0.);
        assert!(motion.is_idle());
    }

    #[test]
    fn entrance_plays_once_and_stagger_respects_delay_and_reduced_motion() {
        let mut motion = TranscriptMotion::default();
        let first = MotionKey::ActivityItem(1);
        let second = MotionKey::ActivityItem(2);
        motion.enter_staggered(first.clone(), 0, Some(1), false);
        motion.enter_staggered(second.clone(), 2, Some(2), false);

        motion.tick_at(Duration::ZERO, false);
        let early = motion.tick_at(Duration::from_millis(20), false);
        assert!(early.animating);
        assert!(motion.progress(&first, true) > 0.);
        assert_eq!(motion.progress(&second, true), 0.);

        let settled = motion.tick_at(Duration::from_millis(400), false);
        assert!(!settled.animating);
        assert_eq!(motion.progress(&first, true), 1.);
        assert_eq!(motion.progress(&second, true), 1.);
        assert!(motion.is_idle());

        motion.toggle(MotionKey::Thinking(9), true, Some(9), false, false);
        let reduced = motion.tick_at(Duration::from_millis(401), true);
        assert!(!reduced.animating);
        assert!(motion.is_idle());
    }

    #[test]
    fn sync_live_animates_only_new_previews_and_commands() {
        let mut motion = TranscriptMotion::default();
        motion.sync_live(Some(10), Some(10), ["c1".to_owned()], false);
        assert!(!motion.is_idle());
        assert_eq!(motion.progress(&MotionKey::PreviewText(10), true), 0.);
        assert_eq!(motion.progress(&MotionKey::PreviewReasoning(10), true), 0.);
        assert_eq!(
            motion.progress(&MotionKey::LiveCommand("c1".into()), true),
            0.
        );

        motion.tick_at(Duration::ZERO, false);
        let settled = motion.tick_at(Duration::from_millis(400), false);
        assert!(!settled.animating);
        assert!(motion.is_idle());

        motion.sync_live(Some(10), Some(10), ["c1".to_owned()], false);
        assert!(motion.is_idle());

        motion.sync_live(
            Some(10),
            Some(10),
            ["c1".to_owned(), "c2".to_owned()],
            false,
        );
        assert!(!motion.is_idle());
        assert_eq!(
            motion.progress(&MotionKey::LiveCommand("c2".into()), true),
            0.
        );
    }

    #[test]
    fn height_cache_ignores_subpixel_jitter() {
        let heights = HeightCache::default();
        let key = MotionKey::Thinking(5);
        record_measured_height(&heights, &key, 120.0);
        assert_eq!(heights.borrow().get(&key).copied(), Some(120.0));
        record_measured_height(&heights, &key, 120.3);
        assert_eq!(heights.borrow().get(&key).copied(), Some(120.0));
        record_measured_height(&heights, &key, 145.0);
        assert_eq!(heights.borrow().get(&key).copied(), Some(145.0));
        record_measured_height(&heights, &key, f32::NAN);
        assert_eq!(heights.borrow().get(&key).copied(), Some(145.0));
    }

    #[test]
    fn composer_question_morph_reverses_and_honors_reduced_motion() {
        let mut motion = DesktopMotion::default();
        let layout = Layout::new(1210., false, None, false);
        let sample = |motion: &mut DesktopMotion, ms, question, reduced| {
            motion.sample(
                layout,
                Some(layout),
                Entrances {
                    question,
                    ..Entrances::default()
                },
                Duration::from_millis(ms),
                reduced,
                false,
            )
        };
        let initial = sample(&mut motion, 0, false, false);
        assert_eq!(initial.question, 0.);
        assert!(!initial.animating);

        let opening = sample(&mut motion, 120, true, false);
        assert!(opening.animating);
        assert_eq!(opening.question, 0.);

        let mid = sample(&mut motion, 240, true, false);
        assert!(mid.animating);
        assert!(mid.question > 0. && mid.question < 1.);

        let reversed = sample(&mut motion, 240, false, false);
        assert!(reversed.animating);
        assert_eq!(reversed.question, mid.question);

        let settled = sample(&mut motion, 600, false, false);
        assert!(!settled.animating);
        assert_eq!(settled.question, 0.);

        let snapped = sample(&mut motion, 601, true, true);
        assert!(!snapped.animating);
        assert_eq!(snapped.question, 1.);
    }

    #[test]
    fn composer_approval_morph_and_details_animate_and_respect_reduced_motion() {
        let mut motion = DesktopMotion::default();
        let layout = Layout::new(1210., false, None, false);
        let sample = |motion: &mut DesktopMotion, ms, approval, approval_expanded, reduced| {
            motion.sample(
                layout,
                Some(layout),
                Entrances {
                    approval,
                    approval_expanded,
                    ..Entrances::default()
                },
                Duration::from_millis(ms),
                reduced,
                false,
            )
        };
        let initial = sample(&mut motion, 0, false, false, false);
        assert_eq!(initial.approval, 0.);
        assert_eq!(initial.approval_details, 0.);
        assert!(!initial.animating);

        let start_open = sample(&mut motion, 100, true, false, false);
        assert!(start_open.animating);
        let mid_open = sample(&mut motion, 230, true, false, false);
        assert!(mid_open.animating);
        assert!(mid_open.approval > 0. && mid_open.approval < 1.);
        assert_eq!(mid_open.approval_details, 0.);

        let expand_start = sample(&mut motion, 480, true, true, false);
        assert_eq!(expand_start.approval, 1.);
        let expand_mid = sample(&mut motion, 590, true, true, false);
        assert!(expand_mid.animating);
        assert!(expand_mid.approval_details > 0. && expand_mid.approval_details < 1.);

        let snapped = sample(&mut motion, 600, false, false, true);
        assert!(!snapped.animating);
        assert_eq!(snapped.approval, 0.);
        assert_eq!(snapped.approval_details, 0.);
    }
}
