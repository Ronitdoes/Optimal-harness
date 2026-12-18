mod archive;
mod feed;
mod rows;
mod smoke;
#[cfg(test)]
mod tests;

pub(crate) use rows::{diff_result_call_ids, paired_tool_entry};

use crate::app::{ConversationRow, Desktop, Reply, ReplyError, SMOKE_PROMPT, SmokeMode, Update};
use gpui_kit::{App, Context, ListOffset, ListState, Pixels, WeakEntity, Window, px};
use optimal_core::{
    model::{Content, Message, Role},
    planning::{ImplementationPlan, MANAGE_TASKS_TOOL, SUBMIT_PLAN_TOOL, TaskList},
};
use optimal_runtime::protocol::desktop::{
    self as wire, Frame, HistoryCursor, HistoryPage, Request, RunCompletion, SessionKey,
    TranscriptItem,
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    time::{Duration, Instant},
};

pub(super) const EDGE: Pixels = px(300.);
const WINDOW_BYTES: usize = 24 * 1024 * 1024;
const MAX_RESIDENT_ITEMS: usize = 25_000;

#[derive(Default)]
pub(crate) struct WindowState {
    pub(crate) seeded: bool,
    pub(crate) bookmark: Option<Anchor>,
    pages_loaded: usize,
    newest: Option<i64>,
    older: bool,
    bytes: usize,
    loading: Option<HistoryCursor>,
    auto_fill: bool,
    jump: bool,
    retry: Option<Instant>,
    failures: u32,
    direction: i8,
    correction: Option<(usize, Pixels)>,
    internal_calls: HashSet<String>,
    smoke_wheel_step: Option<u8>,
    smoke_anchor: Option<Anchor>,
    smoke_verified: bool,
    smoke_opened_at: Option<Instant>,
    smoke_scrolled_at: Option<Instant>,
}

impl WindowState {
    pub(super) fn observe_commit(&mut self, last_loaded: Option<i64>, sequence: i64) -> bool {
        let contiguous = self.newest <= last_loaded;
        self.newest = self.newest.max(Some(sequence));
        // A history page and the live feed can deliver the same message in either order.
        contiguous && last_loaded < Some(sequence)
    }

    pub(crate) fn smoke_verified(&self) -> bool {
        self.smoke_verified && self.pages_loaded > 0
    }
    pub(crate) fn deactivate(&mut self) {
        self.loading = None;
        self.auto_fill = false;
        self.jump = false;
        self.retry = None;
        self.failures = 0;
        self.direction = 0;
        self.correction = None;
    }
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(crate) enum RowKey {
    Turn(i64),
    Checkpoint(i64),
    Message(i64),
    Group(i64),
    ActivityItem(i64),
    Plan(i64),
    Question(i64),
    TaskList(i64),
    Tail,
}

#[derive(Clone)]
pub(crate) struct RowMeasurement(pub(crate) WeakEntity<Desktop>, pub(crate) i64);

impl RowMeasurement {
    pub(crate) fn invalidate(&self, app: &mut App) {
        let _ = self.0.update(app, |desktop, cx| {
            desktop.remeasure_message(self.1);
            cx.notify();
        });
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Anchor {
    key: RowKey,
    pub(crate) sequence: i64,
    offset: Pixels,
}

#[derive(Clone, Copy)]
pub(super) struct Viewport {
    pub(super) anchor: Option<Anchor>,
    pub(super) visible: Option<(i64, i64)>,
    pub(super) following: bool,
}

pub(crate) fn page_size() -> usize {
    std::env::var("OPTIMAL_HISTORY_PAGE_SIZE")
        .ok()
        .and_then(|limit| limit.parse().ok())
        .filter(|limit| (wire::MIN_HISTORY_LIMIT..=wire::MAX_HISTORY_LIMIT).contains(limit))
        .unwrap_or(wire::DEFAULT_HISTORY_LIMIT)
}
