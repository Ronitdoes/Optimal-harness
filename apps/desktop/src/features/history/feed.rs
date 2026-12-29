use super::{archive::*, rows::*, *};

impl WindowState {
    pub(super) fn prepare_page_scroll(&mut self, list: &ListState, cursor: HistoryCursor) {
        match cursor {
            HistoryCursor::After { .. } => {
                list.pause_following_tail();
            }
            HistoryCursor::Before { .. } => {
                self.auto_fill &= self.direction == 0 && list.is_following_tail();
                if !self.auto_fill {
                    list.pause_following_tail();
                }
            }
            HistoryCursor::Latest | HistoryCursor::Around { .. } => {}
        }
    }
}

impl Desktop {
    pub(super) fn request_history(&mut self, cursor: HistoryCursor) -> bool {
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

    pub(crate) fn apply_history_reply(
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

    pub(crate) fn apply_feed_frame(&mut self, frame: Frame) -> std::io::Result<()> {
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
                    self.transcript_motion.clear();
                    self.list.reset(0);
                }
                self.transcript.apply_window_state(through, *state)?;
                let has_summaries = !page.run_summaries.is_empty();
                let mut had_planning_updates =
                    !page.questions.is_empty() || !self.transcript.questions.is_empty();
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
                self.transcript
                    .run_summaries
                    .extend(page.run_summaries.iter().map(|(k, v)| (*k, v.clone())));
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
                    self.sync_subagent_report_metadata(&item);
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
                    && let Some(plan) = self.transcript.plans.iter().find(|p| p.id == *id).cloned()
                {
                    self.sync_plan_preview(&plan);
                }
                if existed && let Some(id) = plan_id {
                    self.remeasure_plan(&id);
                } else {
                    self.rebuild_conversation_rows();
                }
            }
            Frame::Durable { ref event }
                if matches!(
                    event.kind.as_str(),
                    "model_attempt" | "compaction" | "run_finished"
                ) =>
            {
                self.transcript.apply(frame)?;
                if self.context_preview.is_some() {
                    let next_seq = self
                        .context_preview
                        .as_mut()
                        .map(|state| {
                            state.request_seq += 1;
                            state.request_seq
                        })
                        .unwrap_or(1);
                    if let Some(key) = self.selected.clone() {
                        self.send(
                            Request::ContextSnapshot { key: key.clone() },
                            Reply::ContextSnapshot(key, next_seq),
                        );
                    }
                }
                self.sync_transcript_list(rows_before, false);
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
            let needs_rebuild = item.message.role == Role::Tool || item.run_id.is_some();
            let animate_enter =
                item.message.role == Role::Tool
                    || item.message.content.iter().any(|part| {
                        matches!(part, Content::ToolCall(_) | Content::Reasoning { .. })
                    });
            let committed_id = item.id;
            self.history.bytes += item.bytes;
            let index = self.transcript.items.len();
            self.transcript.items.push(item);
            if animate_enter {
                self.transcript_motion.enter(
                    crate::app::motion::MotionKey::ActivityItem(committed_id),
                    crate::app::motion::RevealKind::Enter,
                    Some(committed_id),
                    false,
                    crate::app::motion::reduced_motion(),
                );
            }
            if needs_rebuild {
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
        self.history.prepare_page_scroll(&self.list, cursor);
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
        if message.is_user_prompt()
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
            self.transcript.task_lists.retain(|list| {
                list.created_sequence >= min_seq && list.created_sequence <= max_seq
            });
            self.transcript.plans.retain(|plan| {
                plan.created_sequence >= min_seq && plan.created_sequence <= max_seq
            });
            self.transcript.questions.retain(|card| {
                card.status == optimal_core::questions::QuestionStatus::Pending
                    || (card.created_sequence >= min_seq && card.created_sequence <= max_seq)
            });
        }
        self.conversation_rows = build_conversation_rows(
            &self.transcript.items,
            &self.transcript.runs,
            &self.transcript.run_summaries,
            (
                &self.transcript.plans,
                &self.transcript.task_lists,
                &self.transcript.questions,
            ),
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

    pub(super) fn refresh_window(
        &mut self,
        old: &[RowKey],
        anchor: Option<Anchor>,
        keep_following: bool,
    ) {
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
}
