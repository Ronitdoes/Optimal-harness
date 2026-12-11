use super::{ConversationRow, Desktop, Reply, ReplyError, SMOKE_PROMPT, SmokeMode, Update};
use gpui_kit::{App, Context, ListOffset, ListState, Pixels, WeakEntity, Window, px};
use optimal::{
    model::{Content, Message, Role},
    planning::{ImplementationPlan, MANAGE_TASKS_TOOL, SUBMIT_PLAN_TOOL, TaskList},
    protocol::desktop::{
        self as wire, Frame, HistoryCursor, HistoryPage, Request, RunCompletion, SessionKey,
        TranscriptItem,
    },
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    time::{Duration, Instant},
};

const EDGE: Pixels = px(300.);
const WINDOW_BYTES: usize = 24 * 1024 * 1024;
const MAX_RESIDENT_ITEMS: usize = 25_000;

#[derive(Default)]
pub(super) struct WindowState {
    pub(super) seeded: bool,
    pub(super) bookmark: Option<Anchor>,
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
    smoke_anchor: Option<Anchor>,
    smoke_verified: bool,
    smoke_opened_at: Option<Instant>,
    smoke_scrolled_at: Option<Instant>,
}

impl WindowState {
    fn observe_commit(&mut self, last_loaded: Option<i64>, sequence: i64) -> bool {
        let contiguous = self.newest <= last_loaded;
        self.newest = self.newest.max(Some(sequence));
        // A history page and the live feed can deliver the same message in either order.
        contiguous && last_loaded < Some(sequence)
    }

    pub(super) fn smoke_verified(&self) -> bool {
        self.smoke_verified && self.pages_loaded > 0
    }
    pub(super) fn deactivate(&mut self) {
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
pub(super) enum RowKey {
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
pub(super) struct RowMeasurement(pub(super) WeakEntity<Desktop>, pub(super) i64);

impl RowMeasurement {
    pub(super) fn invalidate(&self, app: &mut App) {
        let _ = self.0.update(app, |desktop, cx| {
            desktop.remeasure_message(self.1);
            cx.notify();
        });
    }
}

#[derive(Clone, Copy)]
pub(super) struct Anchor {
    key: RowKey,
    pub(super) sequence: i64,
    offset: Pixels,
}

#[derive(Clone, Copy)]
struct Viewport {
    anchor: Option<Anchor>,
    visible: Option<(i64, i64)>,
    following: bool,
}

pub(super) fn page_size() -> usize {
    std::env::var("OPTIMAL_HISTORY_PAGE_SIZE")
        .ok()
        .and_then(|limit| limit.parse().ok())
        .filter(|limit| (wire::MIN_HISTORY_LIMIT..=wire::MAX_HISTORY_LIMIT).contains(limit))
        .unwrap_or(wire::DEFAULT_HISTORY_LIMIT)
}

impl Desktop {
    pub(super) fn mark_history_smoke_open(&mut self) {
        if !self.smoke_started
            && self
                .smoke
                .as_ref()
                .is_some_and(|smoke| matches!(smoke.mode, SmokeMode::Conversation { long: true }))
        {
            self.history.smoke_opened_at = Some(Instant::now());
        }
    }

    pub(super) fn visible_local_prompt_count(&self) -> usize {
        if self.history_has_newer() {
            0
        } else {
            self.local_prompts.len()
        }
    }

    pub(super) fn history_has_newer(&self) -> bool {
        self.history.newest > self.transcript.items.last().map(|item| item.sequence)
    }

    pub(super) fn loading_older(&self) -> bool {
        matches!(self.history.loading, Some(HistoryCursor::Before { .. }))
    }

    pub(super) fn request_latest(&mut self) {
        self.history.jump = true;
        self.history.retry = None;
        self.request_history(HistoryCursor::Latest);
    }

    fn request_older_for_smoke(&mut self) {
        if let Some(item) = self.transcript.items.first() {
            self.request_history(HistoryCursor::Before {
                sequence: item.sequence,
            });
        }
    }

    pub(super) fn start_history_smoke(&mut self, window: &Window, cx: &mut Context<Self>) {
        let desktop = cx.weak_entity();
        let generation = self.generation;
        window.on_next_frame(move |_, app| {
            let _ = desktop.update(app, |this, cx| {
                if generation != this.generation {
                    return;
                }
                if let Some(opened) = this.history.smoke_opened_at.take() {
                    eprintln!(
                        "History smoke: initial {} messages in {:.2?}",
                        this.transcript.items.len(),
                        opened.elapsed()
                    );
                }
                this.history.smoke_scrolled_at = Some(Instant::now());
                this.flush_transcript_list();
                this.list.scroll_to(ListOffset {
                    item_ix: 0,
                    offset_in_item: px(10.),
                });
                cx.notify();
            });
        });
    }

    pub(super) fn advance_history_smoke(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(before) = self.history.smoke_anchor.take() else {
            return;
        };
        let after = self.scroll_bookmark();
        let drift = after.map(|after| (before.offset - after.offset).abs());
        let row_count = self.smoke_rendered_rows.borrow().len();
        eprintln!(
            "History smoke: loaded {}, constructed {} rows, anchor drift {:?}, scroll to stable page {:.2?}",
            self.transcript.items.len(),
            row_count,
            drift,
            self.history
                .smoke_scrolled_at
                .take()
                .map(|time| time.elapsed())
        );
        self.history.smoke_verified = after.is_some_and(|after| after.key == before.key)
            && drift.is_some_and(|drift| drift <= px(1.))
            && row_count < self.list.item_count();
        if !self.history.smoke_verified {
            cx.quit();
            return;
        }
        let key = self.selected.clone();
        let started = Instant::now();
        self.activate_session(None, window, cx);
        self.activate_session(key, window, cx);
        let desktop = cx.weak_entity();
        window.on_next_frame(move |window, app| {
            let _ = desktop.update(app, |this, cx| {
                let restored = this.scroll_bookmark().is_some_and(|anchor| {
                    anchor.key == before.key && (anchor.offset - before.offset).abs() <= px(1.)
                });
                eprintln!(
                    "History smoke: warm tab switch {:.2?}, anchor restored {restored}",
                    started.elapsed()
                );
                this.history.smoke_verified &= restored;
                this.submit_smoke_prompt(SMOKE_PROMPT, true, window, cx);
                this.request_older_for_smoke();
            });
        });
        cx.notify();
    }

    pub(super) fn probe_history(&mut self, direction: i8, moving: bool) -> bool {
        if direction != 0 {
            self.history.direction = direction;
            if direction < 0 {
                self.history.jump = false;
            }
        }
        let correction = self
            .history
            .correction
            .take()
            .filter(|_| direction == 0 && !moving);
        if let Some((index, offset)) = correction {
            let actual = self.list.logical_scroll_top();
            if actual.item_ix == index
                && (actual.offset_in_item - offset).abs() > px(1.)
                && self
                    .list
                    .bounds_for_item(index)
                    .is_some_and(|bounds| offset < bounds.size.height)
            {
                self.list.scroll_to(ListOffset {
                    item_ix: index,
                    offset_in_item: offset,
                });
                return true;
            }
        }
        if !self.history.seeded {
            return false;
        }
        let offset = -self.list.scroll_px_offset_for_scrollbar().y;
        let end = self.list.max_offset_for_scrollbar().y;
        if self.history.direction > 0
            && !self.history_has_newer()
            && !self.list.is_following_tail()
            && end - offset <= px(40.)
        {
            self.transcript_wheel.cancel();
            self.list.set_follow_mode(gpui_kit::FollowMode::Tail);
            self.history.direction = 0;
            return true;
        }
        if self.history.loading.is_some()
            || self
                .history
                .retry
                .is_some_and(|retry| retry > Instant::now())
        {
            return false;
        }
        if self.history.jump {
            self.history.auto_fill = false;
            return self.request_history(HistoryCursor::Latest);
        }
        if let Some(first) = self.transcript.items.first()
            && self.history.older
        {
            let viewport_height = self.list.viewport_bounds().size.height;
            let underfilled = viewport_height > px(0.) && end <= EDGE;
            let split_run_at_start = first.run_id.is_some_and(|run_id| {
                self.transcript.runs.contains_key(&run_id) && first.message.role != Role::User
            });
            let near_top = offset <= EDGE || {
                let top = self.list.logical_scroll_top();
                top.item_ix == 0 && top.offset_in_item <= EDGE
            };
            let manual_up = self.history.direction < 0
                || (!self.list.is_following_tail() && self.history.direction == 0);
            if underfilled || split_run_at_start {
                self.history.auto_fill =
                    self.list.is_following_tail() && self.history.direction == 0;
                return self.request_history(HistoryCursor::Before {
                    sequence: first.sequence,
                });
            }
            if near_top && manual_up {
                self.history.auto_fill = false;
                return self.request_history(HistoryCursor::Before {
                    sequence: first.sequence,
                });
            }
        }
        if let Some(last) = self.transcript.items.last()
            && self.history_has_newer()
            && end - offset <= EDGE
            && self.history.direction >= 0
            && (self.history.direction > 0 || end > EDGE)
        {
            self.history.auto_fill = false;
            return self.request_history(HistoryCursor::After {
                sequence: last.sequence,
            });
        }
        false
    }

    fn request_history(&mut self, cursor: HistoryCursor) -> bool {
        let Some(key) = self.selected.clone() else {
            return false;
        };
        if self.history_requests.contains_key(&key) {
            return false;
        }
        self.history_requests.insert(key.clone(), self.generation);
        self.history.loading = Some(cursor);
        self.send(
            Request::History {
                key: key.clone(),
                cursor,
                limit: self.history_limit,
            },
            Reply::History(key, self.generation, cursor),
        );
        true
    }

    pub(super) fn apply_history_reply(
        &mut self,
        key: SessionKey,
        epoch: u64,
        cursor: HistoryCursor,
        result: Result<Frame, ReplyError>,
    ) {
        if self.history_requests.get(&key) == Some(&epoch) {
            self.history_requests.remove(&key);
        }
        if self.selected.as_ref() != Some(&key)
            || epoch != self.generation
            || self.history.loading != Some(cursor)
        {
            return;
        }
        self.history.loading = None;
        if cursor == HistoryCursor::Latest && !self.history.jump {
            return;
        }
        if self.history.jump && cursor != HistoryCursor::Latest {
            self.request_latest();
            return;
        }
        match result {
            Ok(Frame::HistoryPage { page }) => {
                self.history.retry = None;
                self.history.failures = 0;
                self.history.pages_loaded += 1;
                self.merge_page(page, cursor);
            }
            Ok(Frame::SessionUnavailable) => {
                self.history.older = false;
                self.history.newest = self.transcript.items.last().map(|item| item.sequence);
                self.history.jump = false;
            }
            _ => self.retry_history(),
        }
    }

    fn retry_history(&mut self) {
        let delay = Duration::from_millis(500 << self.history.failures.min(4));
        self.history.failures = self.history.failures.saturating_add(1);
        self.history.retry = Some(Instant::now() + delay);
        let epoch = self.generation;
        let updates = self.channel.clone();
        self.runtime.spawn(async move {
            tokio::time::sleep(delay).await;
            let _ = updates.send(Update::HistoryRetry(epoch)).await;
        });
    }

    pub(super) fn apply_feed_frame(&mut self, frame: Frame) -> std::io::Result<()> {
        let rows_before = self.conversation_rows.len();
        match frame {
            Frame::WindowStart {
                through,
                page,
                state,
            } => {
                if through < self.transcript.cursor {
                    self.transcript = Default::default();
                    self.history = Default::default();
                    self.conversation_rows.clear();
                    self.expanded_turns.clear();
                    self.list.reset(0);
                }
                self.transcript.apply_window_state(through, *state)?;
                let has_summaries = !page.run_summaries.is_empty();
                let mut had_planning_updates = !page.questions.is_empty() || !self.transcript.questions.is_empty();
                for card in &page.questions {
                    self.transcript.upsert_question(card.clone());
                }
                for list in &page.task_lists {
                    had_planning_updates = true;
                    self.transcript.upsert_task_list(list.clone());
                }
                for plan in &page.plans {
                    had_planning_updates = true;
                    self.transcript.upsert_plan(plan.clone());
                    self.sync_plan_preview(plan);
                }
                self.transcript.run_summaries.extend(
                    page.run_summaries
                        .iter()
                        .map(|(k, v)| (*k, v.clone())),
                );
                if self.history.seeded
                    && (!self.list.is_following_tail() || self.history_has_newer())
                {
                    self.confirm_page_prompts(&page);
                    let runs = page.runs;
                    let run_summaries = page.run_summaries;
                    let task_lists = page.task_lists;
                    let plans = page.plans;
                    let questions = page.questions;
                    let items = page.items;
                    let newest = page.newest;
                    self.transcript.runs.extend(runs);
                    self.transcript.run_summaries.extend(run_summaries);
                    for list in task_lists {
                        self.transcript.upsert_task_list(list);
                    }
                    for plan in plans {
                        self.transcript.upsert_plan(plan.clone());
                        self.sync_plan_preview(&plan);
                    }
                    for card in questions {
                        self.transcript.upsert_question(card);
                    }
                    self.history.newest = self.history.newest.max(newest);
                    let contiguous = !self.history_has_newer()
                        || items.first().is_some_and(|first| {
                            self.transcript
                                .items
                                .last()
                                .is_some_and(|last| first.sequence <= last.sequence + 1)
                        });
                    if contiguous && !items.is_empty() {
                        let incoming: Vec<_> =
                            items.into_iter().map(TranscriptItem::from).collect();
                        self.merge_items(incoming, false, None);
                    } else if has_summaries || had_planning_updates {
                        self.rebuild_conversation_rows();
                    } else {
                        self.sync_transcript_list(rows_before, false);
                    }
                } else {
                    let cursor = self
                        .history
                        .bookmark
                        .map_or(HistoryCursor::Latest, |anchor| HistoryCursor::Around {
                            sequence: anchor.sequence,
                        });
                    self.merge_page(page, cursor);
                }
                self.history.seeded = true;
            }
            Frame::WindowCommit { item } => {
                let item = TranscriptItem::from(item);
                if self.transcript.observe_window_commit(&item)? {
                    self.commit_item(item);
                }
            }
            frame @ Frame::RunTiming { .. } => {
                self.transcript.apply(frame)?;
                self.rebuild_conversation_rows();
            }
            Frame::Durable { ref event }
                if matches!(event.kind.as_str(), "run_summary" | "run_undone") =>
            {
                self.transcript.apply(frame)?;
                self.rebuild_conversation_rows();
            }
            Frame::Durable { ref event } if event.kind == "task_list_updated" => {
                let list_id = event.payload["id"].as_str().map(str::to_owned);
                let existed = list_id
                    .as_deref()
                    .is_some_and(|id| self.transcript.task_lists.iter().any(|l| l.id == id));
                self.transcript.apply(frame)?;
                if existed && let Some(id) = list_id {
                    self.remeasure_task_list(&id);
                } else {
                    self.rebuild_conversation_rows();
                }
            }
            Frame::Durable { ref event } if event.kind == "question_updated" => {
                let id = event.payload["id"].as_i64();
                self.transcript.apply(frame)?;
                self.rebuild_conversation_rows();
                if let Some(id) = id {
                    self.remeasure_question(id);
                }
            }
            Frame::Durable { ref event } if event.kind == "plan_updated" => {
                let plan_id = event.payload["id"].as_str().map(str::to_owned);
                let existed = plan_id
                    .as_deref()
                    .is_some_and(|id| self.transcript.plans.iter().any(|p| p.id == id));
                self.transcript.apply(frame)?;
                if let Some(id) = &plan_id
                    && let Some(plan) = self
                        .transcript
                        .plans
                        .iter()
                        .find(|p| p.id == *id)
                        .cloned()
                {
                    self.sync_plan_preview(&plan);
                }
                if existed && let Some(id) = plan_id {
                    self.remeasure_plan(&id);
                } else {
                    self.rebuild_conversation_rows();
                }
            }
            frame => {
                self.transcript.apply(frame)?;
                self.sync_transcript_list(rows_before, false);
            }
        }
        Ok(())
    }

    fn commit_item(&mut self, item: TranscriptItem) {
        let rows_before = self.conversation_rows.len();
        self.confirm_prompt(item.sequence, item.id, &item.message);
        let last_loaded = self.transcript.items.last().map(|last| last.sequence);
        if !self.history.observe_commit(last_loaded, item.sequence) {
            self.sync_transcript_list(rows_before, false);
            return;
        }
        record_internal_call_ids(&item, &mut self.history.internal_calls);
        if self.history.bytes + item.bytes > WINDOW_BYTES {
            let viewport = self.viewport();
            archive_heavy_details(
                &mut self.transcript.items,
                &mut self.history.bytes,
                viewport,
                WINDOW_BYTES.saturating_sub(item.bytes),
            );
        }
        if self.history.bytes + item.bytes > WINDOW_BYTES
            || self.transcript.items.len() >= MAX_RESIDENT_ITEMS
        {
            self.merge_items(vec![item], false, None);
        } else {
            let is_tool_result = item.message.role == Role::Tool;
            self.history.bytes += item.bytes;
            let index = self.transcript.items.len();
            self.transcript.items.push(item);
            if is_tool_result {
                self.rebuild_conversation_rows();
                return;
            }
            let header = append_row(
                &self.transcript.items,
                index,
                &mut self.conversation_rows,
                &HashMap::new(),
                &self.history.internal_calls,
            );
            self.sync_transcript_list(rows_before, true);
            if let Some(header) = header.filter(|header| *header < self.list.item_count()) {
                self.list.remeasure_items(header..header + 1);
            }
        }
    }

    fn merge_page(&mut self, mut page: HistoryPage, cursor: HistoryCursor) {
        self.confirm_page_prompts(&page);
        let runs = std::mem::take(&mut page.runs);
        self.transcript.runs.extend(runs);
        let run_summaries = std::mem::take(&mut page.run_summaries);
        self.transcript.run_summaries.extend(run_summaries);
        let task_lists = std::mem::take(&mut page.task_lists);
        for list in task_lists {
            self.transcript.upsert_task_list(list);
        }
        let plans = std::mem::take(&mut page.plans);
        for plan in plans {
            self.transcript.upsert_plan(plan.clone());
            self.sync_plan_preview(&plan);
        }
        let previous_newest = self.history.newest;
        for card in std::mem::take(&mut page.questions) {
            self.transcript.upsert_question(card);
        }
        self.history.newest = if self.history.seeded {
            previous_newest.max(page.newest)
        } else {
            page.newest
        };
        let replace = matches!(cursor, HistoryCursor::Latest | HistoryCursor::Around { .. })
            .then_some(cursor);
        let older = matches!(cursor, HistoryCursor::Before { .. });
        if older || replace.is_some() {
            self.history.older = page.has_older;
        }
        let incoming: Vec<_> = page.items.into_iter().map(TranscriptItem::from).collect();
        if cursor == HistoryCursor::Latest {
            self.history.jump = false;
            self.history.bookmark = None;
            self.list.set_follow_mode(gpui_kit::FollowMode::Tail);
            self.history.direction = 0;
        }
        self.merge_items(incoming, older, replace);
        if cursor == HistoryCursor::Latest && self.history_has_newer() {
            self.history.jump = true;
        }
    }

    fn confirm_page_prompts(&mut self, page: &HistoryPage) {
        if self.local_prompts.is_empty() {
            return;
        }
        for item in &page.items {
            self.confirm_prompt(item.sequence, item.event_id, &item.message);
        }
    }

    fn confirm_prompt(&mut self, sequence: i64, id: i64, message: &Message) {
        if message.role == Role::User
            && let Some(index) = self.local_prompts.iter().position(|prompt| {
                sequence > prompt.sequence && prompt.message.content == message.content
            })
        {
            let local = self.local_prompts.remove(index).id;
            for outstanding in &mut self.local_prompts {
                outstanding.sequence = outstanding.sequence.max(sequence);
            }
            self.motion.confirm_prompt(local, id);
            if self.expanded_prompts.remove(&local) {
                self.expanded_prompts.insert(id);
            }
            if self.copied_prompt == Some(local) {
                self.copied_prompt = None;
            }
        }
    }

    fn merge_items(
        &mut self,
        mut incoming: Vec<TranscriptItem>,
        older: bool,
        replace: Option<HistoryCursor>,
    ) {
        let auto_fill = older && std::mem::take(&mut self.history.auto_fill);
        if older && !auto_fill {
            // A collapsed page can fit the viewport and make the list re-engage
            // tail follow while an explicit older-page request is in flight.
            self.list.pause_following_tail();
        }
        let viewport = self.viewport();
        if older
            && !self.history.smoke_verified
            && self
                .smoke
                .as_ref()
                .is_some_and(|smoke| matches!(smoke.mode, SmokeMode::Conversation { long: true }))
        {
            self.history.smoke_anchor = viewport.anchor;
        }
        let keys = self.row_keys();
        let groups = self.group_members();
        let items = &mut self.transcript.items;
        if let Some(cursor) = replace {
            // The subscription may commit a newer suffix while a latest request is in flight.
            let seam = incoming.last().map(|item| item.sequence);
            if cursor == HistoryCursor::Latest
                && items
                    .first()
                    .is_some_and(|item| Some(item.sequence) <= seam)
            {
                let suffix = items.partition_point(|item| Some(item.sequence) <= seam);
                incoming.extend(items.drain(suffix..));
            }
            *items = incoming;
        } else if older {
            if let Some(first) = items.first() {
                incoming.truncate(incoming.partition_point(|item| item.sequence < first.sequence));
            }
            incoming.append(items);
            *items = incoming;
        } else {
            let last = items.last().map(|item| item.sequence);
            items.extend(
                incoming
                    .into_iter()
                    .filter(|item| Some(item.sequence) > last),
            );
        }
        self.history.bytes = items.iter().map(|item| item.bytes).sum();
        if self.history.bytes > WINDOW_BYTES {
            archive_heavy_details(items, &mut self.history.bytes, viewport, WINDOW_BYTES);
        }
        if (items.len() > MAX_RESIDENT_ITEMS || self.history.bytes > WINDOW_BYTES)
            && trim(
                items,
                &mut self.history.bytes,
                MAX_RESIDENT_ITEMS,
                viewport,
                older,
            )
        {
            self.history.older = true;
        }
        self.history.internal_calls.clear();
        for item in items.iter() {
            record_internal_call_ids(item, &mut self.history.internal_calls);
        }
        self.inline_diffs.retain(items);
        self.expanded_turns
            .retain(|run_id| items.iter().any(|item| item.run_id == Some(*run_id)));
        self.expanded_prompts
            .retain(|id| *id < 0 || items.iter().any(|item| item.id == *id));
        self.expanded_thinking.retain(|id| {
            items.iter().any(|item| item.id == *id)
                || self
                    .transcript
                    .preview
                    .as_ref()
                    .is_some_and(|preview| preview.id == *id)
        });
        if let Some(min_seq) = self.transcript.items.first().map(|item| item.sequence) {
            let max_seq = if self.history_has_newer() {
                self.transcript
                    .items
                    .last()
                    .map_or(i64::MAX, |item| item.sequence)
            } else {
                i64::MAX
            };
            self.transcript
                .task_lists
                .retain(|list| list.created_sequence >= min_seq && list.created_sequence <= max_seq);
            self.transcript
                .plans
                .retain(|plan| plan.created_sequence >= min_seq && plan.created_sequence <= max_seq);
            self.transcript.questions.retain(|card| card.status == optimal::questions::QuestionStatus::Pending
                || (card.created_sequence >= min_seq && card.created_sequence <= max_seq));
        }
        self.conversation_rows = build_conversation_rows(
            &self.transcript.items,
            &self.transcript.runs,
            &self.transcript.run_summaries,
            (&self.transcript.plans, &self.transcript.task_lists, &self.transcript.questions),
            &self.expanded_turns,
            &groups,
        );
        let anchor = if auto_fill {
            self.history.bookmark.take();
            None
        } else {
            self.history.bookmark.take().or(viewport.anchor)
        };
        let keep_following = auto_fill || (viewport.following && anchor.is_none());
        self.refresh_window(&keys, anchor, keep_following);
    }

    fn refresh_window(&mut self, old: &[RowKey], anchor: Option<Anchor>, keep_following: bool) {
        self.transcript_dirty_from = None;
        let new = self.row_keys();
        patch_list(&self.list, old, &new);
        for (index, row) in self.conversation_rows.iter().enumerate() {
            if matches!(row, ConversationRow::Activity { .. })
                && (index == 0 || index + 1 == self.conversation_rows.len())
            {
                self.list.remeasure_items(index..index + 1);
            }
        }
        if let Some(anchor) = anchor {
            let index = new
                .iter()
                .position(|key| *key == anchor.key)
                .or_else(|| {
                    self.conversation_rows
                        .iter()
                        .position(|row| self.row_sequence(*row) >= anchor.sequence)
                })
                .unwrap_or_else(|| self.conversation_rows.len().saturating_sub(1));
            self.list.scroll_to(ListOffset {
                item_ix: index,
                offset_in_item: anchor.offset.max(px(0.)),
            });
            self.history.correction = Some((index, anchor.offset.max(px(0.))));
        } else if keep_following {
            self.list.set_follow_mode(gpui_kit::FollowMode::Tail);
        }
    }

    fn row_keys(&self) -> Vec<RowKey> {
        let mut keys: Vec<_> = self
            .conversation_rows
            .iter()
            .map(|row| match *row {
                ConversationRow::TurnSummary { run_id, .. } => RowKey::Turn(run_id),
                ConversationRow::CheckpointSummary { run_id, .. } => RowKey::Checkpoint(run_id),
                ConversationRow::Message(item) => RowKey::Message(self.transcript.items[item].id),
                ConversationRow::Activity { id, .. } => RowKey::Group(id),
                ConversationRow::ActivityItem(item) => {
                    RowKey::ActivityItem(self.transcript.items[item].id)
                }
                ConversationRow::PlanCard(plan) => {
                    RowKey::Plan(self.transcript.plans[plan].created_sequence)
                }
                ConversationRow::TaskListCard(list) => {
                    RowKey::TaskList(self.transcript.task_lists[list].created_sequence)
                }
                ConversationRow::QuestionCard { id, .. } => RowKey::Question(id),
            })
            .collect();
        keys.extend(
            self.local_prompts
                .iter()
                .take(self.visible_local_prompt_count())
                .map(|item| RowKey::Message(item.id)),
        );
        if self.has_response_tail() {
            keys.push(
                self.transcript
                    .preview
                    .as_ref()
                    .map_or(RowKey::Tail, |preview| RowKey::Message(preview.id)),
            );
        }
        keys
    }

    fn row_sequence(&self, row: ConversationRow) -> i64 {
        match row {
            ConversationRow::TurnSummary { first, .. }
            | ConversationRow::CheckpointSummary { first, .. } => {
                self.transcript.items[first].sequence
            }
            ConversationRow::Message(index) | ConversationRow::ActivityItem(index) => {
                self.transcript.items[index].sequence
            }
            ConversationRow::Activity { first, .. } => self.transcript.items[first].sequence,
            ConversationRow::PlanCard(index) => self.transcript.plans[index].created_sequence,
            ConversationRow::QuestionCard { sequence, .. } => sequence,
            ConversationRow::TaskListCard(index) => {
                self.transcript.task_lists[index].created_sequence
            }
        }
    }

    pub(super) fn scroll_bookmark(&self) -> Option<Anchor> {
        self.viewport().anchor.filter(|anchor| anchor.sequence > 0)
    }

    fn viewport(&self) -> Viewport {
        let following = self.list.is_following_tail();
        let position = self.list.logical_scroll_top();
        let row = self.conversation_rows.get(position.item_ix).copied();
        let anchor = (!following && position.item_ix < self.list.item_count()).then(|| Anchor {
            key: self
                .row_keys()
                .get(position.item_ix)
                .copied()
                .unwrap_or(RowKey::Tail),
            sequence: row
                .map(|row| self.row_sequence(row))
                .or(self.history.newest)
                .unwrap_or(0),
            offset: self
                .list
                .bounds_for_item(position.item_ix)
                .map_or(position.offset_in_item, |bounds| {
                    self.list.viewport_bounds().top() - bounds.top()
                }),
        });
        let visible = row.map(|first| {
            let mut last = first;
            let bottom = self.list.viewport_bounds().bottom();
            for (index, row) in self
                .conversation_rows
                .iter()
                .enumerate()
                .skip(position.item_ix + 1)
            {
                if self
                    .list
                    .bounds_for_item(index)
                    .is_none_or(|bounds| bounds.top() >= bottom)
                {
                    break;
                }
                last = *row;
            }
            (self.row_sequence(first), self.row_sequence(last))
        });
        Viewport {
            anchor,
            visible,
            following,
        }
    }

    fn group_members(&self) -> HashMap<i64, (i64, bool)> {
        let mut groups = HashMap::new();
        for row in &self.conversation_rows {
            if let ConversationRow::Activity {
                first,
                end,
                id,
                expanded,
            } = *row
            {
                groups.extend(
                    self.transcript.items[first..end]
                        .iter()
                        .map(|item| (item.event_id, (id, expanded))),
                );
            }
        }
        groups
    }

    pub(super) fn rebuild_conversation_rows(&mut self) {
        self.flush_transcript_list();
        let viewport = self.viewport();
        let old = self.row_keys();
        let groups = self.group_members();
        self.conversation_rows = build_conversation_rows(
            &self.transcript.items,
            &self.transcript.runs,
            &self.transcript.run_summaries,
            (&self.transcript.plans, &self.transcript.task_lists, &self.transcript.questions),
            &self.expanded_turns,
            &groups,
        );
        let anchor = if viewport.following {
            None
        } else {
            viewport.anchor.map(|anchor| {
                let new = self.row_keys();
                if new.contains(&anchor.key) {
                    return anchor;
                }
                if let Some(run_id) = self
                    .transcript
                    .items
                    .iter()
                    .find(|item| item.sequence == anchor.sequence)
                    .and_then(|item| item.run_id)
                    && new.contains(&RowKey::Turn(run_id))
                {
                    return Anchor {
                        key: RowKey::Turn(run_id),
                        sequence: anchor.sequence,
                        offset: px(0.),
                    };
                }
                anchor
            })
        };
        self.refresh_window(&old, anchor, viewport.following);
    }

    pub(super) fn toggle_turn_summary(&mut self, run_id: i64) {
        self.flush_transcript_list();
        if !self.expanded_turns.remove(&run_id) {
            self.expanded_turns.insert(run_id);
        }
        self.rebuild_conversation_rows();
    }

    pub(super) fn toggle_activity_group(&mut self, id: i64) {
        self.flush_transcript_list();
        let Some(index) = self.conversation_rows.iter().position(
            |row| matches!(row, ConversationRow::Activity { id: group, .. } if *group == id),
        ) else {
            return;
        };
        let ConversationRow::Activity {
            first,
            end,
            expanded,
            ..
        } = &mut self.conversation_rows[index]
        else {
            unreachable!()
        };
        let span = *first..*end;
        let count = span.len();
        let children = if *expanded { count } else { 0 };
        *expanded = !*expanded;
        let replacement = if *expanded {
            span.map(ConversationRow::ActivityItem).collect()
        } else {
            Vec::new()
        };
        self.conversation_rows
            .splice(index + 1..index + 1 + children, replacement);
        self.list
            .splice(index + 1..index + 1 + children, count - children);
        self.list.remeasure_items(index..index + 1);
    }

    pub(super) fn remeasure_message(&self, id: i64) {
        if let Some(index) = self.row_keys().iter().position(|key| {
            matches!(*key, RowKey::Message(row_id) | RowKey::ActivityItem(row_id) if row_id == id)
        }) {
            self.list.remeasure_items(index..index + 1);
        }
    }

    fn toggle_command_id(&mut self, call_id: String) {
        self.flush_transcript_list();
        if !self.expanded_commands.remove(&call_id) {
            self.expanded_commands.insert(call_id);
        }
    }

    pub(super) fn toggle_command(&mut self, call_id: String, row_id: i64) {
        self.toggle_command_id(call_id);
        self.remeasure_message(row_id);
    }

    pub(super) fn toggle_live_command(&mut self, call_id: String) {
        self.toggle_command_id(call_id);
        if self.has_response_tail() {
            let tail = self.row_keys().len().saturating_sub(1);
            self.list.remeasure_items(tail..tail + 1);
        }
    }

    pub(super) fn remeasure_task_list(&self, list_id: &str) {
        if let Some(index) = self.conversation_rows.iter().position(|row| {
            matches!(row, ConversationRow::TaskListCard(idx) if self.transcript.task_lists.get(*idx).is_some_and(|l| l.id == list_id))
        }) && index < self.list.item_count()
        {
            self.list.remeasure_items(index..index + 1);
        }
    }

    pub(super) fn remeasure_plan(&self, plan_id: &str) {
        if let Some(index) = self.conversation_rows.iter().position(|row| {
            matches!(row, ConversationRow::PlanCard(idx) if self.transcript.plans.get(*idx).is_some_and(|p| p.id == plan_id))
        }) && index < self.list.item_count()
        {
            self.list.remeasure_items(index..index + 1);
        }
    }

    pub(super) fn remeasure_question(&self, id: i64) {
        if let Some(index) = self.conversation_rows.iter().position(|row| {
            matches!(row, ConversationRow::QuestionCard { id: card_id, .. } if *card_id == id)
        }) && index < self.list.item_count() {
            self.list.remeasure_items(index..index + 1);
        }
    }
}

fn is_internal_planning_tool(name: &str) -> bool {
    matches!(name, MANAGE_TASKS_TOOL | SUBMIT_PLAN_TOOL | optimal::questions::ASK_USER)
}

fn record_internal_call_ids(item: &TranscriptItem, ids: &mut HashSet<String>) {
    for part in &item.message.content {
        if let Content::ToolCall(call) = part
            && is_internal_planning_tool(&call.name)
        {
            ids.insert(call.id.clone());
        }
    }
}

fn collect_internal_call_ids(items: &[TranscriptItem]) -> HashSet<String> {
    let mut ids = HashSet::new();
    for item in items {
        record_internal_call_ids(item, &mut ids);
    }
    ids
}

struct ToolPairing {
    /// Non-internal `ToolCall` IDs whose `ToolResult` does not render as an inline diff card,
    /// so their paired `Role::Tool` row is suppressed in favor of one combined row.
    paired_non_diff_calls: HashSet<String>,
    /// `ToolCall` IDs whose `ToolResult` renders as an inline diff card, so the `ToolCall` side
    /// does not duplicate the edit row.
    diff_card_calls: HashSet<String>,
}

fn collect_tool_pairing(items: &[TranscriptItem]) -> ToolPairing {
    let mut diff_results = HashSet::new();
    let mut non_diff_results = HashSet::new();
    for item in items {
        if item.message.role != Role::Tool {
            continue;
        }
        for part in &item.message.content {
            if let Content::ToolResult { call_id, result } = part {
                if optimal::presentation::diff::has_cards(result) {
                    diff_results.insert(call_id.as_str());
                } else {
                    non_diff_results.insert(call_id.as_str());
                }
            }
        }
    }
    let mut paired_non_diff_calls = HashSet::new();
    let mut diff_card_calls = HashSet::new();
    for item in items {
        for part in &item.message.content {
            if let Content::ToolCall(call) = part
                && !is_internal_planning_tool(&call.name)
            {
                if diff_results.contains(call.id.as_str()) {
                    diff_card_calls.insert(call.id.clone());
                } else if non_diff_results.contains(call.id.as_str()) {
                    paired_non_diff_calls.insert(call.id.clone());
                }
            }
        }
    }
    ToolPairing {
        paired_non_diff_calls,
        diff_card_calls,
    }
}

pub(super) fn paired_tool_entry<'a>(
    items: &'a [TranscriptItem],
    call_id: &str,
) -> Option<(&'a TranscriptItem, &'a serde_json::Value)> {
    items.iter().rev().find_map(|item| {
        if item.message.role != Role::Tool {
            return None;
        }
        item.message.content.iter().find_map(|part| match part {
            Content::ToolResult { call_id: id, result } if id == call_id => Some((item, result)),
            _ => None,
        })
    })
}

pub(super) fn diff_result_call_ids(items: &[TranscriptItem]) -> HashSet<String> {
    collect_tool_pairing(items).diff_card_calls
}

fn build_conversation_rows(
    items: &[TranscriptItem],
    runs: &BTreeMap<i64, RunCompletion>,
    run_summaries: &BTreeMap<i64, optimal::presentation::diff::RunEditSummary>,
    (plans, task_lists, questions): (&[ImplementationPlan], &[TaskList], &[optimal::questions::QuestionCard]),
    expanded_turns: &BTreeSet<i64>,
    groups: &HashMap<i64, (i64, bool)>,
) -> Vec<ConversationRow> {
    #[derive(Clone, Copy)]
    struct CardEntry {
        seq: i64,
        run_id: i64,
        row: ConversationRow,
    }

    let mut cards: Vec<CardEntry> = Vec::with_capacity(plans.len() + task_lists.len() + questions.len());
    for card in questions {
        cards.push(CardEntry {
            seq: card.created_sequence,
            run_id: card.run_id,
            row: ConversationRow::QuestionCard { id: card.id, sequence: card.created_sequence },
        });
    }
    for (idx, plan) in plans.iter().enumerate() {
        cards.push(CardEntry {
            seq: plan.created_sequence,
            run_id: plan.run_id,
            row: ConversationRow::PlanCard(idx),
        });
    }
    for (idx, list) in task_lists.iter().enumerate() {
        cards.push(CardEntry {
            seq: list.created_sequence,
            run_id: list.run_id,
            row: ConversationRow::TaskListCard(idx),
        });
    }
    cards.sort_by_key(|card| card.seq);
    let mut card_ix = 0usize;

    let emit_cards_before = |seq: i64, card_ix: &mut usize, rows: &mut Vec<ConversationRow>| {
        while let Some(card) = cards.get(*card_ix)
            && card.seq < seq
        {
            rows.push(card.row);
            *card_ix += 1;
        }
    };
    let emit_cards_for_run =
        |run_id: i64, card_ix: &mut usize, rows: &mut Vec<ConversationRow>| {
            while let Some(card) = cards.get(*card_ix)
                && card.run_id == run_id
            {
                rows.push(card.row);
                *card_ix += 1;
            }
        };

    let internal_calls = collect_internal_call_ids(items);
    let pairing = collect_tool_pairing(items);
    let mut rows = Vec::with_capacity(items.len() + cards.len());
    let mut index = 0;
    while index < items.len() {
        let Some(run_id) = items[index].run_id else {
            emit_cards_before(items[index].sequence, &mut card_ix, &mut rows);
            append_row_with_pairing(items, index, &mut rows, groups, &internal_calls, &pairing);
            index += 1;
            continue;
        };
        let mut run_end = index + 1;
        while run_end < items.len() && items[run_end].run_id == Some(run_id) {
            run_end += 1;
        }
        let has_checkpoint = run_summaries
            .get(&run_id)
            .is_some_and(|summary| !summary.files.is_empty());
        let Some(info) = runs.get(&run_id).filter(|info| info.has_intermediate) else {
            for i in index..run_end {
                emit_cards_before(items[i].sequence, &mut card_ix, &mut rows);
                append_row_with_pairing(items, i, &mut rows, groups, &internal_calls, &pairing);
            }
            emit_cards_for_run(run_id, &mut card_ix, &mut rows);
            if has_checkpoint {
                rows.push(ConversationRow::CheckpointSummary {
                    run_id,
                    first: run_end - 1,
                });
            }
            index = run_end;
            continue;
        };
        let Some(final_id) = info.final_event_id else {
            for i in index..run_end {
                emit_cards_before(items[i].sequence, &mut card_ix, &mut rows);
                append_row_with_pairing(items, i, &mut rows, groups, &internal_calls, &pairing);
            }
            emit_cards_for_run(run_id, &mut card_ix, &mut rows);
            if has_checkpoint {
                rows.push(ConversationRow::CheckpointSummary {
                    run_id,
                    first: run_end - 1,
                });
            }
            index = run_end;
            continue;
        };
        let Some(final_idx) = (index..run_end).find(|&i| items[i].event_id == final_id) else {
            for i in index..run_end {
                emit_cards_before(items[i].sequence, &mut card_ix, &mut rows);
                append_row_with_pairing(items, i, &mut rows, groups, &internal_calls, &pairing);
            }
            emit_cards_for_run(run_id, &mut card_ix, &mut rows);
            if has_checkpoint {
                rows.push(ConversationRow::CheckpointSummary {
                    run_id,
                    first: run_end - 1,
                });
            }
            index = run_end;
            continue;
        };

        // Never hide Role::User messages (including mid-run Steer messages).
        let first_intermediate = (index..final_idx)
            .rfind(|&i| items[i].message.role == Role::User)
            .map_or(index, |user_ix| user_ix + 1);

        for i in index..first_intermediate {
            emit_cards_before(items[i].sequence, &mut card_ix, &mut rows);
            append_row_with_pairing(items, i, &mut rows, groups, &internal_calls, &pairing);
        }

        let has_reasoning_on_final = items[final_idx].message.content.iter().any(|part| {
            matches!(part, Content::Reasoning { text } if !text.trim().is_empty())
        });

        let has_visible_intermediate = (first_intermediate..final_idx).any(|i| {
            let mut probe = Vec::new();
            append_row_with_pairing(items, i, &mut probe, groups, &internal_calls, &pairing);
            !probe.is_empty()
        });

        if has_visible_intermediate || has_reasoning_on_final {
            let expanded = expanded_turns.contains(&run_id);
            rows.push(ConversationRow::TurnSummary {
                run_id,
                first: first_intermediate,
                end: final_idx,
                duration_ms: info.active_ms,
                final_event_id: Some(final_id),
                expanded,
            });
            for i in first_intermediate..final_idx {
                emit_cards_before(items[i].sequence, &mut card_ix, &mut rows);
                if expanded {
                    append_row_with_pairing(items, i, &mut rows, groups, &internal_calls, &pairing);
                }
            }
        } else {
            for item in &items[first_intermediate..final_idx] {
                emit_cards_before(item.sequence, &mut card_ix, &mut rows);
            }
        }

        for i in final_idx..run_end {
            emit_cards_before(items[i].sequence, &mut card_ix, &mut rows);
            append_row_with_pairing(items, i, &mut rows, groups, &internal_calls, &pairing);
        }
        emit_cards_for_run(run_id, &mut card_ix, &mut rows);
        if has_checkpoint {
            rows.push(ConversationRow::CheckpointSummary {
                run_id,
                first: run_end - 1,
            });
        }
        index = run_end;
    }
    while let Some(card) = cards.get(card_ix) {
        rows.push(card.row);
        card_ix += 1;
    }
    rows
}

fn append_row(
    items: &[TranscriptItem],
    index: usize,
    rows: &mut Vec<ConversationRow>,
    groups: &HashMap<i64, (i64, bool)>,
    internal_calls: &HashSet<String>,
) -> Option<usize> {
    let pairing = collect_tool_pairing(items);
    append_row_with_pairing(items, index, rows, groups, internal_calls, &pairing)
}

fn append_row_with_pairing(
    items: &[TranscriptItem],
    index: usize,
    rows: &mut Vec<ConversationRow>,
    groups: &HashMap<i64, (i64, bool)>,
    internal_calls: &HashSet<String>,
    pairing: &ToolPairing,
) -> Option<usize> {
    let item = &items[index];
    if item.message.role == Role::User && item.message.metadata.hidden {
        return None;
    }
    let content = &item.message.content;
    if super::diff_view::has_cards(item) {
        rows.push(ConversationRow::Message(index));
        return None;
    }
    let calls = content.iter().any(|part| {
        matches!(
            part,
            Content::ToolCall(call)
                if !is_internal_planning_tool(&call.name)
                    && !pairing.diff_card_calls.contains(&call.id)
        )
    });
    let all_calls = content
        .iter()
        .any(|part| matches!(part, Content::ToolCall(_)));
    let result = item.message.role == Role::Tool
        && content.iter().any(|part| {
            matches!(
                part,
                Content::ToolResult { call_id, .. }
                    if !internal_calls.contains(call_id.as_str())
                        && !pairing.paired_non_diff_calls.contains(call_id.as_str())
            )
        });
    if item.message.role != Role::Tool
        && (!all_calls
            || content
                .iter()
                .any(|part| matches!(part, Content::Text { text } if !text.trim().is_empty())))
    {
        rows.push(ConversationRow::Message(index));
    }
    if !calls && !result {
        return None;
    }

    let previous = rows
        .iter()
        .rposition(|row| !matches!(row, ConversationRow::ActivityItem(_)));
    let group =
        previous.filter(|previous| matches!(rows[*previous], ConversationRow::Activity { .. }));
    if let Some(header) = group {
        let ConversationRow::Activity {
            first,
            end,
            id,
            expanded,
        } = &mut rows[header]
        else {
            unreachable!()
        };
        *end = index + 1;
        let mut start = index;
        if let Some(&(saved_id, was_expanded)) = groups.get(&item.event_id) {
            *id = saved_id;
            if was_expanded && !*expanded {
                *expanded = true;
                start = *first;
            }
        }
        if *expanded {
            rows.extend((start..=index).map(ConversationRow::ActivityItem));
        }
        Some(header)
    } else {
        let (id, expanded) = groups
            .get(&item.event_id)
            .copied()
            .unwrap_or((item.event_id, true));
        rows.push(ConversationRow::Activity {
            first: index,
            end: index + 1,
            id,
            expanded,
        });
        if expanded {
            rows.push(ConversationRow::ActivityItem(index));
        }
        None
    }
}

fn archive_item_details(item: &mut TranscriptItem, total_bytes: &mut usize) -> bool {
    let mut archived_any = false;
    for block in &mut item.message.content {
        if let Content::ToolResult { result, .. } = block
            && result["details_archived"] != true
        {
            optimal::presentation::diff::archive(result);
            archived_any = true;
        }
    }
    if archived_any {
        let new_bytes = serde_json::to_vec(&item.message)
            .map_or(item.bytes, |encoded| encoded.len() + 96);
        if new_bytes < item.bytes {
            *total_bytes -= item.bytes - new_bytes;
            item.bytes = new_bytes;
        }
    }
    archived_any
}

fn archive_heavy_details(
    items: &mut [TranscriptItem],
    total_bytes: &mut usize,
    viewport: Viewport,
    budget: usize,
) {
    let (low, high) = viewport.visible.unwrap_or((i64::MAX, i64::MIN));
    for item in items.iter_mut() {
        if *total_bytes <= budget {
            return;
        }
        if item.sequence < low || item.sequence > high {
            archive_item_details(item, total_bytes);
        }
    }
    for item in items.iter_mut() {
        if *total_bytes <= budget {
            return;
        }
        archive_item_details(item, total_bytes);
    }
}

fn trim(
    items: &mut Vec<TranscriptItem>,
    bytes: &mut usize,
    limit: usize,
    viewport: Viewport,
    older: bool,
) -> bool {
    let mut first = 0;
    let mut end = items.len();
    let (low, high) = viewport.visible.unwrap_or_default();
    while end - first > 1 && (end - first > limit || *bytes > WINDOW_BYTES) {
        let can_trim_front =
            viewport.following || items[first].sequence < low || viewport.visible.is_none();
        let can_trim_back =
            !viewport.following && (items[end - 1].sequence > high || viewport.visible.is_none());
        // Never discard the newly fetched prefix to keep a collapsed page at
        // the tail. Otherwise the next upward request repeats the same cursor.
        if older || can_trim_back && !can_trim_front {
            end -= 1;
            *bytes -= items[end].bytes;
        } else if can_trim_front {
            *bytes -= items[first].bytes;
            first += 1;
        } else if items[end - 1].sequence != viewport.anchor.map_or(low, |anchor| anchor.sequence) {
            end -= 1;
            *bytes -= items[end].bytes;
        } else {
            *bytes -= items[first].bytes;
            first += 1;
        }
    }
    items.truncate(end);
    items.drain(..first);
    first > 0
}

// A page changes the ends of the window. Keep the longest shared run measured.
fn patch_list(list: &ListState, old: &[RowKey], new: &[RowKey]) {
    let before = list.item_count();
    let old_positions: HashMap<_, _> = old
        .iter()
        .take(before)
        .copied()
        .enumerate()
        .map(|(index, key)| (key, index))
        .collect();
    let (mut old_start, mut new_start, mut length) = (0, 0, 0);
    let (mut previous, mut run) = (None, 0);
    for (index, key) in new.iter().enumerate() {
        let position = old_positions.get(key).copied();
        run = if position.is_some() && position == previous.map(|before| before + 1) {
            run + 1
        } else {
            usize::from(position.is_some())
        };
        previous = position;
        if run > length {
            length = run;
            old_start = position.unwrap() + 1 - run;
            new_start = index + 1 - run;
        }
    }
    list.splice(old_start + length..before, new.len() - new_start - length);
    if old_start != 0 || new_start != 0 {
        list.splice(0..old_start, new_start);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{FollowMode, ListAlignment};
    use optimal::model::{Message, MessageMetadata, ToolCall};

    #[test]
    fn ask_user_cards_keep_their_position_in_a_collapsed_turn() {
        use optimal::questions::{Answers, QuestionCard, QuestionStatus};
        let items = [
            TranscriptItem {
                run_id: Some(7),
                ..item(1, 10, Message::text(Role::User, "Check it"))
            },
            TranscriptItem {
                run_id: Some(7),
                ..item(3, 10, Message::text(Role::Assistant, "Working"))
            },
            TranscriptItem {
                run_id: Some(7),
                ..item(4, 10, Message::text(Role::Assistant, "Done"))
            },
        ];
        let card = QuestionCard {
            id: 12,
            run_id: 7,
            tool_call_id: "ask-1".into(),
            created_sequence: 2,
            created_at_ms: 10,
            completed_at_ms: Some(20),
            status: QuestionStatus::Answered,
            form: optimal::questions::QuestionForm {
                questions: Vec::new(),
            },
            answers: Answers::new(),
        };
        let runs = BTreeMap::from([(
            7,
            RunCompletion {
                active_ms: 30,
                final_event_id: Some(4),
                has_intermediate: true,
            },
        )]);
        let rows = build_conversation_rows(
            &items,
            &runs,
            &BTreeMap::new(),
            (&[], &[], &[card]),
            &BTreeSet::new(),
            &HashMap::new(),
        );
        assert!(matches!(
            rows.as_slice(),
            [
                ConversationRow::Message(0),
                ConversationRow::TurnSummary {
                    expanded: false,
                    ..
                },
                ConversationRow::QuestionCard {
                    id: 12,
                    sequence: 2
                },
                ConversationRow::Message(2),
            ]
        ));
    }

    fn item(sequence: i64, bytes: usize, message: Message) -> TranscriptItem {
        TranscriptItem {
            id: sequence,
            event_id: sequence,
            sequence,
            run_id: None,
            bytes,
            message,
        }
    }

    #[test]
    fn live_commits_do_not_repeat_paged_messages_or_append_across_a_gap() {
        let mut history = WindowState {
            newest: Some(40),
            ..Default::default()
        };
        assert!(!history.observe_commit(Some(40), 39));
        assert!(!history.observe_commit(Some(40), 40));
        assert!(history.observe_commit(Some(40), 41));
        assert!(!history.observe_commit(Some(38), 42));
        assert_eq!(history.newest, Some(42));
        assert!(history.observe_commit(Some(42), 43));
    }

    #[test]
    fn paged_splice_keeps_the_measured_anchor_during_prepend_and_tail_eviction() {
        let old: Vec<_> = (20..35).map(RowKey::Message).collect();
        let new: Vec<_> = (10..30).map(RowKey::Message).collect();
        let list = ListState::new(old.len(), ListAlignment::Top, EDGE);
        list.set_follow_mode(FollowMode::Tail);
        list.scroll_to(ListOffset {
            item_ix: 3,
            offset_in_item: px(74.5),
        });
        patch_list(&list, &old, &new);
        let top = list.logical_scroll_top();
        assert_eq!(new[top.item_ix], RowKey::Message(23));
        assert_eq!(top.offset_in_item, px(74.5));
        assert!(!list.is_following_tail());
    }

    #[test]
    fn evicts_the_opposite_edge_while_preserving_the_viewport() {
        for older in [false, true] {
            let mut items: Vec<_> = (1..=110)
                .map(|seq| item(seq, 1, Message::text(Role::User, "message")))
                .collect();
            let mut bytes = items.len();
            let viewport = Viewport {
                following: false,
                anchor: None,
                visible: Some((42, 50)),
            };
            let front = trim(&mut items, &mut bytes, 80, viewport, older);
            assert_eq!(items.len(), 80);
            assert_eq!(bytes, 80);
            assert_eq!(front, !older);
            assert_eq!(items.first().unwrap().sequence, if older { 1 } else { 31 });
            assert!(items.iter().any(|item| item.sequence == 42));
            assert!(items.iter().any(|item| item.sequence == 50));
        }
    }

    #[test]
    fn older_page_advances_even_if_a_collapsed_window_reengages_tail_follow() {
        let mut items = vec![item(1, 1, Message::text(Role::User, "Earlier prompt"))];
        items.extend((2..=110).map(|seq| item(seq, 1, Message {
            role: Role::Tool,
            metadata: MessageMetadata::default(),
            content: vec![Content::ToolResult {
                call_id: format!("tool-{seq}"),
                result: serde_json::json!({"status": "success"}),
            }],
        })));
        let mut bytes = items.len();
        let viewport = Viewport {
            following: true,
            anchor: None,
            visible: Some((31, 110)),
        };
        assert!(!trim(&mut items, &mut bytes, 80, viewport, true));
        assert_eq!(items.first().unwrap().sequence, 1);
        assert_eq!(items.last().unwrap().sequence, 80);
        let mut rows = Vec::new();
        for index in 0..items.len() {
            append_row(&items, index, &mut rows, &HashMap::new(), &HashSet::new());
        }
        assert!(matches!(
            rows.as_slice(),
            [
                ConversationRow::Message(0),
                ConversationRow::Activity {
                    first: 1,
                    end: 80,
                    expanded: true,
                    ..
                },
                ConversationRow::ActivityItem(1),
                ..
            ]
        ));
        assert_eq!(rows.len(), 81);
    }

    #[test]
    fn inline_diff_breaks_activity_groups_even_after_archiving() {
        let result = |sequence, result| item(sequence, 20, Message {
            role: Role::Tool,
            metadata: MessageMetadata::default(),
            content: vec![Content::ToolResult { call_id: "result".into(), result }],
        });
        let mut archived = serde_json::json!({"status": "applied", "result": {
            "path": "fixture.rs", "diff": "--- a/fixture.rs\n+++ b/fixture.rs\n@@ -1 +1 @@\n-old\n+new\n",
        }});
        optimal::presentation::diff::archive(&mut archived);
        let items = [
            result(1, serde_json::json!({"result": {"porcelain": "M fixture.rs"}})),
            result(2, archived),
            result(3, serde_json::json!({"result": {"diff": ""}})),
        ];
        let mut rows = Vec::new();
        for index in 0..items.len() {
            append_row(&items, index, &mut rows, &HashMap::new(), &HashSet::new());
        }
        assert!(matches!(
            rows.as_slice(),
            [
                ConversationRow::Activity {
                    first: 0,
                    end: 1,
                    expanded: true,
                    ..
                },
                ConversationRow::ActivityItem(0),
                ConversationRow::Message(1),
                ConversationRow::Activity {
                    first: 2,
                    end: 3,
                    expanded: true,
                    ..
                },
                ConversationRow::ActivityItem(2),
            ]
        ));
    }

    #[test]
    fn group_crossing_a_page_boundary_keeps_its_key_and_virtual_children() {
        let result = |seq| {
            item(
                seq,
                20,
                Message {
                    role: Role::Tool,
                    metadata: MessageMetadata::default(),
                    content: vec![Content::ToolResult {
                        call_id: format!("orphan-{seq}"),
                        result: serde_json::Value::Null,
                    }],
                },
            )
        };
        let call = item(
            10,
            20,
            Message {
                role: Role::Assistant,
                metadata: MessageMetadata::default(),
                content: vec![Content::ToolCall(ToolCall {
                    id: "call".into(),
                    name: "fixture".into(),
                    arguments: "{}".into(),
                })],
            },
        );
        let items = [call, result(11), result(12)];
        let saved = HashMap::from([(11, (11, true)), (12, (11, true))]);
        let mut rows = Vec::new();
        for index in 0..items.len() {
            append_row(&items, index, &mut rows, &saved, &HashSet::new());
        }
        assert!(matches!(
            rows.as_slice(),
            [
                ConversationRow::Activity {
                    first: 0,
                    end: 3,
                    id: 11,
                    expanded: true
                },
                ConversationRow::ActivityItem(0),
                ConversationRow::ActivityItem(1),
                ConversationRow::ActivityItem(2),
            ]
        ));
    }

    #[test]
    fn completed_turn_compacts_intermediate_work_and_expands_in_order() {
        let mut items = vec![
            item(1, 10, Message::text(Role::User, "Implement it")),
            item(2, 10, Message::text(Role::Assistant, "Checking files...")),
            item(
                3,
                10,
                Message {
                    role: Role::Assistant,
                    metadata: MessageMetadata::default(),
                    content: vec![Content::ToolCall(ToolCall {
                        id: "call-1".into(),
                        name: "read_file".into(),
                        arguments: "{}".into(),
                    })],
                },
            ),
            item(4, 10, Message::text(Role::Assistant, "Done.")),
        ];
        for it in &mut items {
            it.run_id = Some(42);
        }
        let runs = BTreeMap::from([(
            42,
            RunCompletion {
                active_ms: 458_000,
                final_event_id: Some(4),
                has_intermediate: true,
            },
        )]);

        let collapsed = build_conversation_rows(
            &items,
            &runs,
            &BTreeMap::new(),
            (&[], &[], &[]),
            &BTreeSet::new(),
            &HashMap::new(),
        );
        assert!(matches!(
            collapsed.as_slice(),
            [
                ConversationRow::Message(0),
                ConversationRow::TurnSummary {
                    run_id: 42,
                    first: 1,
                    end: 3,
                    duration_ms: 458_000,
                    expanded: false,
                    ..
                },
                ConversationRow::Message(3),
            ]
        ));

        let expanded = build_conversation_rows(
            &items,
            &runs,
            &BTreeMap::new(),
            (&[], &[], &[]),
            &BTreeSet::from([42]),
            &HashMap::new(),
        );
        assert!(matches!(
            expanded.as_slice(),
            [
                ConversationRow::Message(0),
                ConversationRow::TurnSummary {
                    run_id: 42,
                    expanded: true,
                    ..
                },
                ConversationRow::Message(1),
                ConversationRow::Activity {
                    first: 2,
                    end: 3,
                    expanded: true,
                    ..
                },
                ConversationRow::ActivityItem(2),
                ConversationRow::Message(3),
            ]
        ));
    }

    #[test]
    fn consecutive_editing_turns_keep_inline_checkpoint_cards_and_skip_readonly_turns() {
        use optimal::presentation::diff::{RunEditFile, RunEditSummary, RunFileStatus};

        let mut items = vec![
            item(1, 1, Message::text(Role::User, "Turn 1 edit")),
            item(2, 1, Message::text(Role::Assistant, "Edited main.rs")),
            item(3, 2, Message::text(Role::User, "Turn 2 read-only")),
            item(4, 2, Message::text(Role::Assistant, "Explained code.")),
            item(5, 3, Message::text(Role::User, "Turn 3 edit")),
            item(6, 3, Message::text(Role::Assistant, "Created memory.rs")),
        ];
        items[0].run_id = Some(1);
        items[1].run_id = Some(1);
        items[2].run_id = Some(2);
        items[3].run_id = Some(2);
        items[4].run_id = Some(3);
        items[5].run_id = Some(3);

        let dummy_file = |path: &str| RunEditFile {
            path: path.into(),
            old_path: None,
            added: 1,
            removed: 0,
            status: RunFileStatus::Modified,
            pre_sha256: None,
            post_sha256: None,
            binary: false,
            snapshot_omitted: false,
        };
        let summaries = BTreeMap::from([
            (
                1,
                RunEditSummary {
                    run_id: 1,
                    files: vec![dummy_file("main.rs")],
                    total_added: 1,
                    total_removed: 0,
                    diff_artifact: "sha256:1".into(),
                    undone: false,
                    status: Some("completed".into()),
                    workspace: None,
                },
            ),
            (
                3,
                RunEditSummary {
                    run_id: 3,
                    files: vec![dummy_file("memory.rs")],
                    total_added: 1,
                    total_removed: 0,
                    diff_artifact: "sha256:3".into(),
                    undone: false,
                    status: Some("completed".into()),
                    workspace: None,
                },
            ),
        ]);

        let rows = build_conversation_rows(
            &items,
            &BTreeMap::new(),
            &summaries,
            (&[], &[], &[]),
            &BTreeSet::new(),
            &HashMap::new(),
        );
        assert!(matches!(
            rows.as_slice(),
            [
                ConversationRow::Message(0),
                ConversationRow::Message(1),
                ConversationRow::CheckpointSummary { run_id: 1, .. },
                ConversationRow::Message(2),
                ConversationRow::Message(3),
                ConversationRow::Message(4),
                ConversationRow::Message(5),
                ConversationRow::CheckpointSummary { run_id: 3, .. },
            ]
        ));
    }

    #[test]
    fn plans_and_task_lists_interleave_chronologically_and_hide_internal_tool_clutter() {
        use optimal::planning::{ImplementationPlan, PlanStatus, TaskItem, TaskList, TaskStatus};

        let internal_call = |seq: i64, run_id: i64, id: &str, name: &str| {
            let mut msg = item(
                seq,
                64,
                Message {
                    role: Role::Assistant,
                    metadata: MessageMetadata::default(),
                    content: vec![Content::ToolCall(ToolCall {
                        id: id.into(),
                        name: name.into(),
                        arguments: "{}".into(),
                    })],
                },
            );
            msg.run_id = Some(run_id);
            msg
        };
        let internal_result = |seq: i64, run_id: i64, id: &str| {
            let mut msg = item(
                seq,
                64,
                Message {
                    role: Role::Tool,
                    metadata: MessageMetadata::default(),
                    content: vec![Content::ToolResult {
                        call_id: id.into(),
                        result: serde_json::json!({"ok": true}),
                    }],
                },
            );
            msg.run_id = Some(run_id);
            msg
        };
        let mut hidden_exec_prompt = item(
            8,
            2,
            Message {
                role: Role::User,
                metadata: MessageMetadata {
                    hidden: true,
                    ..Default::default()
                },
                content: vec![Content::Text {
                    text: "Hidden execute prompt".into(),
                }],
            },
        );
        hidden_exec_prompt.run_id = Some(2);

        let mut items = vec![
            item(1, 16, Message::text(Role::User, "/plan checkpoint")),
            internal_call(2, 1, "r1", "read_file"),
            internal_result(3, 1, "r1"),
            internal_call(4, 1, "c1", "manage_tasks"),
            internal_result(5, 1, "c1"),
            internal_call(6, 1, "c2", "submit_plan"),
            internal_result(7, 1, "c2"),
            item(8, 16, Message::text(Role::Assistant, "Plan submitted.")),
            hidden_exec_prompt,
            internal_call(10, 2, "c3", "manage_tasks"),
            internal_result(11, 2, "c3"),
            item(12, 16, Message::text(Role::Assistant, "All done.")),
        ];
        items[0].run_id = Some(1);
        items[7].run_id = Some(1);
        items[8].sequence = 9;
        items[11].run_id = Some(2);

        let plans = vec![ImplementationPlan {
            id: "plan-1".into(),
            run_id: 1,
            created_sequence: 7,
            last_sequence: 9,
            title: "Per Turn Checkpoints".into(),
            content: "# Plan".into(),
            content_artifact: None,
            status: PlanStatus::ProceededWith,
            feedback: None,
            created_at_ms: 100,
            updated_at_ms: 200,
        }];
        let lists = vec![
            TaskList {
                id: "list-1".into(),
                run_id: 1,
                created_sequence: 5,
                last_sequence: 5,
                phase: Some("Investigation".into()),
                created_at_ms: 100,
                updated_at_ms: 150,
                tasks: vec![TaskItem {
                    id: "task-1".into(),
                    description: "Audit workspace".into(),
                    status: TaskStatus::Completed,
                    failure_reason: None,
                    position: 0,
                    created_at_ms: 100,
                    updated_at_ms: 150,
                }],
            },
            TaskList {
                id: "list-2".into(),
                run_id: 2,
                created_sequence: 11,
                last_sequence: 11,
                phase: Some("Execution".into()),
                created_at_ms: 300,
                updated_at_ms: 350,
                tasks: vec![TaskItem {
                    id: "task-2".into(),
                    description: "Implement rollback".into(),
                    status: TaskStatus::InProgress,
                    failure_reason: None,
                    position: 0,
                    created_at_ms: 300,
                    updated_at_ms: 350,
                }],
            },
        ];

        let rows = build_conversation_rows(
            &items,
            &BTreeMap::new(),
            &BTreeMap::new(),
            (&plans, &lists, &[]),
            &BTreeSet::new(),
            &HashMap::new(),
        );
        assert!(matches!(
            rows.as_slice(),
            [
                ConversationRow::Message(0),
                ConversationRow::Activity {
                    first: 1,
                    end: 2,
                    expanded: true,
                    ..
                },
                ConversationRow::ActivityItem(1),
                ConversationRow::TaskListCard(0),
                ConversationRow::PlanCard(0),
                ConversationRow::Message(7),
                ConversationRow::TaskListCard(1),
                ConversationRow::Message(11),
            ]
        ));

        // Even when Turn 1 is collapsed under TurnSummary, PlanCard and TaskListCard remain visible outside it.
        let runs = BTreeMap::from([(
            1,
            RunCompletion {
                active_ms: 12_000,
                final_event_id: Some(8),
                has_intermediate: true,
            },
        )]);
        let collapsed = build_conversation_rows(
            &items,
            &runs,
            &BTreeMap::new(),
            (&plans, &lists, &[]),
            &BTreeSet::new(),
            &HashMap::new(),
        );
        assert!(collapsed.iter().any(|r| matches!(r, ConversationRow::TurnSummary { run_id: 1, expanded: false, .. })));
        assert!(collapsed.iter().any(|r| matches!(r, ConversationRow::TaskListCard(0))));
        assert!(collapsed.iter().any(|r| matches!(r, ConversationRow::PlanCard(0))));
    }

    #[test]
    fn transcript_deduplicates_duplicate_or_stale_task_and_plan_events() {
        use optimal::planning::{ImplementationPlan, PlanStatus, TaskItem, TaskList, TaskStatus};

        let mut transcript = optimal::protocol::desktop::Transcript::default();
        let list_v2 = TaskList {
            id: "list-1".into(),
            run_id: 1,
            created_sequence: 3,
            last_sequence: 5,
            phase: None,
            created_at_ms: 100,
            updated_at_ms: 200,
            tasks: vec![TaskItem {
                id: "task-1".into(),
                description: "Newer".into(),
                status: TaskStatus::Completed,
                failure_reason: None,
                position: 0,
                created_at_ms: 100,
                updated_at_ms: 200,
            }],
        };
        let list_stale = TaskList {
            last_sequence: 4,
            tasks: vec![TaskItem {
                description: "Stale".into(),
                status: TaskStatus::InProgress,
                ..list_v2.tasks[0].clone()
            }],
            ..list_v2.clone()
        };

        assert!(!transcript.upsert_task_list(list_v2));
        assert!(!transcript.upsert_task_list(list_stale));
        assert_eq!(transcript.task_lists.len(), 1);
        assert_eq!(transcript.task_lists[0].tasks[0].description, "Newer");

        let plan_v2 = ImplementationPlan {
            id: "plan-1".into(),
            run_id: 1,
            created_sequence: 6,
            last_sequence: 8,
            title: "Plan".into(),
            content: "# Body".into(),
            content_artifact: None,
            status: PlanStatus::ProceededWith,
            feedback: None,
            created_at_ms: 100,
            updated_at_ms: 300,
        };
        let plan_stale = ImplementationPlan {
            last_sequence: 6,
            status: PlanStatus::AwaitingApproval,
            content: String::new(),
            ..plan_v2.clone()
        };
        assert!(!transcript.upsert_plan(plan_v2));
        assert!(!transcript.upsert_plan(plan_stale));
        assert_eq!(transcript.plans.len(), 1);
        assert_eq!(transcript.plans[0].status, PlanStatus::ProceededWith);
        assert_eq!(transcript.plans[0].content, "# Body");
    }

    #[test]
    fn archive_heavy_details_shrinks_offscreen_tool_payloads_without_trimming_items() {
        let large = "output-line\n".repeat(4_000);
        let mut items: Vec<_> = (1..=10)
            .map(|seq| {
                let message = Message {
                    role: Role::Tool,
                    metadata: MessageMetadata::default(),
                    content: vec![Content::ToolResult {
                        call_id: format!("call-{seq}"),
                        result: serde_json::json!({
                            "status": "success",
                            "result": { "stdout": large.clone() }
                        }),
                    }],
                };
                let encoded_len = serde_json::to_vec(&message).unwrap().len() + 96;
                item(seq, encoded_len, message)
            })
            .collect();
        let mut bytes: usize = items.iter().map(|i| i.bytes).sum();
        let original_bytes = bytes;
        let viewport = Viewport {
            anchor: None,
            visible: Some((9, 10)),
            following: true,
        };
        archive_heavy_details(&mut items, &mut bytes, viewport, original_bytes / 4);
        assert_eq!(items.len(), 10);
        assert!(bytes <= original_bytes / 4);
        for offscreen in &items[..8] {
            let Content::ToolResult { result, .. } = &offscreen.message.content[0] else {
                panic!("expected tool result")
            };
            assert_eq!(result["details_archived"], true);
        }
        for visible in &items[8..] {
            let Content::ToolResult { result, .. } = &visible.message.content[0] else {
                panic!("expected tool result")
            };
            assert!(result["details_archived"].is_null());
        }
    }

    #[test]
    fn tool_call_and_result_pairing_deduplicates_reads_commands_and_edits() {
        let items = vec![
            item(
                1,
                32,
                Message {
                    role: Role::Assistant,
                    metadata: MessageMetadata::default(),
                    content: vec![Content::ToolCall(ToolCall {
                        id: "r1".into(),
                        name: "read_file".into(),
                        arguments: r#"{"path":"src/view.rs"}"#.into(),
                    })],
                },
            ),
            item(
                2,
                32,
                Message {
                    role: Role::Tool,
                    metadata: MessageMetadata::default(),
                    content: vec![Content::ToolResult {
                        call_id: "r1".into(),
                        result: serde_json::json!({
                            "status": "success",
                            "result": { "path": "src/view.rs", "lines": [{"number": 10, "text": "x"}] }
                        }),
                    }],
                },
            ),
            item(
                3,
                32,
                Message {
                    role: Role::Assistant,
                    metadata: MessageMetadata::default(),
                    content: vec![Content::ToolCall(ToolCall {
                        id: "e1".into(),
                        name: "edit_file".into(),
                        arguments: r#"{"path":"src/view.rs"}"#.into(),
                    })],
                },
            ),
            item(
                4,
                32,
                Message {
                    role: Role::Tool,
                    metadata: MessageMetadata::default(),
                    content: vec![Content::ToolResult {
                        call_id: "e1".into(),
                        result: serde_json::json!({
                            "status": "applied",
                            "result": {
                                "path": "src/view.rs",
                                "diff": "--- a/src/view.rs\n+++ b/src/view.rs\n@@ -1 +1 @@\n-a\n+b\n"
                            }
                        }),
                    }],
                },
            ),
        ];

        let rows = build_conversation_rows(
            &items,
            &BTreeMap::new(),
            &BTreeMap::new(),
            (&[], &[], &[]),
            &BTreeSet::new(),
            &HashMap::new(),
        );
        assert!(matches!(
            rows.as_slice(),
            [
                ConversationRow::Activity {
                    first: 0,
                    end: 1,
                    expanded: true,
                    ..
                },
                ConversationRow::ActivityItem(0),
                ConversationRow::Message(3),
            ]
        ));
        let (paired_item, paired_val) = paired_tool_entry(&items, "r1").unwrap();
        assert_eq!(paired_item.sequence, 2);
        assert_eq!(paired_val["status"], "success");
        assert!(diff_result_call_ids(&items).contains("e1"));
    }
}
