use super::*;

impl Desktop {
    fn row_key_count(&self) -> usize {
        self.conversation_rows.len()
            + self.visible_local_prompt_count()
            + usize::from(self.has_response_tail())
    }

    fn row_key_at(&self, index: usize) -> Option<RowKey> {
        if let Some(row) = self.conversation_rows.get(index) {
            return Some(match *row {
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
                ConversationRow::Subagent { item, call } => {
                    RowKey::Subagent(self.transcript.items[item].event_id, call)
                }
                ConversationRow::QuestionCard { id, .. } => RowKey::Question(id),
            });
        }
        let local_index = index - self.conversation_rows.len();
        let visible_local = self.visible_local_prompt_count();
        if local_index < visible_local {
            return self
                .local_prompts
                .get(local_index)
                .map(|item| RowKey::Message(item.id));
        }
        if local_index == visible_local && self.has_response_tail() {
            return Some(
                self.transcript
                    .preview
                    .as_ref()
                    .map_or(RowKey::Tail, |preview| RowKey::Message(preview.id)),
            );
        }
        None
    }

    pub(super) fn row_keys(&self) -> Vec<RowKey> {
        (0..self.row_key_count())
            .filter_map(|index| self.row_key_at(index))
            .collect()
    }

    pub(super) fn row_sequence(&self, row: ConversationRow) -> i64 {
        match row {
            ConversationRow::TurnSummary { first, .. }
            | ConversationRow::CheckpointSummary { first, .. } => {
                self.transcript.items[first].sequence
            }
            ConversationRow::Message(index)
            | ConversationRow::ActivityItem(index)
            | ConversationRow::Subagent { item: index, .. } => {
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

    pub(crate) fn scroll_bookmark(&self) -> Option<Anchor> {
        self.viewport().anchor.filter(|anchor| anchor.sequence > 0)
    }

    pub(super) fn viewport(&self) -> Viewport {
        let following = self.list.is_following_tail();
        let position = self.list.logical_scroll_top();
        let row = self.conversation_rows.get(position.item_ix).copied();
        let anchor = (!following && position.item_ix < self.list.item_count()).then(|| Anchor {
            key: self.row_key_at(position.item_ix).unwrap_or(RowKey::Tail),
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

    pub(super) fn group_members(&self) -> HashMap<i64, (i64, bool)> {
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

    pub(crate) fn rebuild_conversation_rows(&mut self) {
        self.flush_transcript_list();
        let viewport = self.viewport();
        let old = self.row_keys();
        let groups = self.group_members();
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

    pub(crate) fn toggle_turn_summary(&mut self, run_id: i64, reduced: bool) {
        self.flush_transcript_list();
        let expanding = !self.expanded_turns.remove(&run_id);
        if expanding {
            self.expanded_turns.insert(run_id);
        }
        self.transcript_motion.toggle(
            crate::app::motion::MotionKey::TurnSummary(run_id),
            expanding,
            None,
            false,
            reduced,
        );
        self.rebuild_conversation_rows();
        if expanding && !reduced {
            let mut stagger_ix = 0usize;
            for row in &self.conversation_rows {
                match *row {
                    ConversationRow::ActivityItem(idx) => {
                        let item = &self.transcript.items[idx];
                        if item.run_id == Some(run_id) {
                            self.transcript_motion.enter_staggered(
                                crate::app::motion::MotionKey::ActivityItem(item.id),
                                stagger_ix,
                                Some(item.id),
                                false,
                            );
                            stagger_ix += 1;
                        }
                    }
                    ConversationRow::Subagent { item: idx, call } => {
                        let item = &self.transcript.items[idx];
                        if item.run_id == Some(run_id) {
                            self.transcript_motion.enter_staggered(
                                crate::app::motion::MotionKey::SubagentRow(item.event_id, call),
                                stagger_ix,
                                None,
                                false,
                            );
                            stagger_ix += 1;
                        }
                    }
                    _ => {}
                }
            }
        }
        if self.has_response_tail() {
            let tail = self.row_key_count().saturating_sub(1);
            if tail < self.list.item_count() {
                self.list.remeasure_items(tail..tail + 1);
            }
        }
    }

    pub(crate) fn toggle_activity_group(&mut self, id: i64, reduced: bool) {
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
        let now_expanded = *expanded;
        let replacement = if now_expanded {
            span.clone().map(ConversationRow::ActivityItem).collect()
        } else {
            Vec::new()
        };
        self.conversation_rows
            .splice(index + 1..index + 1 + children, replacement);
        self.list
            .splice(index + 1..index + 1 + children, count - children);
        self.list.remeasure_items(index..index + 1);
        self.transcript_motion.toggle(
            crate::app::motion::MotionKey::ActivityGroup(id),
            now_expanded,
            None,
            false,
            reduced,
        );
        if now_expanded && !reduced {
            for (stagger_ix, item_ix) in span.enumerate() {
                let row_id = self.transcript.items[item_ix].id;
                self.transcript_motion.enter_staggered(
                    crate::app::motion::MotionKey::ActivityItem(row_id),
                    stagger_ix,
                    Some(row_id),
                    false,
                );
            }
        }
    }

    pub(crate) fn remeasure_message(&self, id: i64) {
        let count = self.row_key_count();
        if let Some(index) = (0..count).position(|index| {
            matches!(
                self.row_key_at(index),
                Some(RowKey::Message(row_id) | RowKey::ActivityItem(row_id)) if row_id == id
            )
        }) {
            self.list.remeasure_items(index..index + 1);
        }
    }

    pub(crate) fn remeasure_active_motion(&self, tick: &crate::app::motion::TranscriptMotionTick) {
        for &row_id in &tick.remeasure_row_ids {
            self.remeasure_message(row_id);
        }
        if tick.remeasure_tail && self.has_response_tail() {
            let tail = self.row_key_count().saturating_sub(1);
            if tail < self.list.item_count() {
                self.list.remeasure_items(tail..tail + 1);
            }
        }
    }

    fn toggle_command_id(&mut self, call_id: &str) -> bool {
        self.flush_transcript_list();
        if self.expanded_commands.remove(call_id) {
            false
        } else {
            self.expanded_commands.insert(call_id.to_owned());
            true
        }
    }

    pub(crate) fn toggle_command(&mut self, call_id: String, row_id: i64, reduced: bool) {
        let expanding = self.toggle_command_id(&call_id);
        self.transcript_motion.toggle(
            crate::app::motion::MotionKey::Command(call_id),
            expanding,
            Some(row_id),
            false,
            reduced,
        );
        self.remeasure_message(row_id);
    }

    pub(crate) fn toggle_live_command(&mut self, call_id: String, reduced: bool) {
        let expanding = self.toggle_command_id(&call_id);
        self.transcript_motion.toggle(
            crate::app::motion::MotionKey::Command(call_id),
            expanding,
            None,
            true,
            reduced,
        );
        if self.has_response_tail() {
            let tail = self.row_key_count().saturating_sub(1);
            self.list.remeasure_items(tail..tail + 1);
        }
    }

    pub(crate) fn remeasure_task_list(&self, list_id: &str) {
        if let Some(index) = self.conversation_rows.iter().position(|row| {
            matches!(row, ConversationRow::TaskListCard(idx) if self.transcript.task_lists.get(*idx).is_some_and(|l| l.id == list_id))
        }) && index < self.list.item_count()
        {
            self.list.remeasure_items(index..index + 1);
        }
    }

    pub(crate) fn remeasure_plan(&self, plan_id: &str) {
        if let Some(index) = self.conversation_rows.iter().position(|row| {
            matches!(row, ConversationRow::PlanCard(idx) if self.transcript.plans.get(*idx).is_some_and(|p| p.id == plan_id))
        }) && index < self.list.item_count()
        {
            self.list.remeasure_items(index..index + 1);
        }
    }

    pub(crate) fn remeasure_question(&self, id: i64) {
        if let Some(index) = self.conversation_rows.iter().position(|row| {
            matches!(row, ConversationRow::QuestionCard { id: card_id, .. } if *card_id == id)
        }) && index < self.list.item_count() {
            self.list.remeasure_items(index..index + 1);
        }
    }
}

fn is_internal_planning_tool(name: &str) -> bool {
    matches!(
        name,
        MANAGE_TASKS_TOOL | SUBMIT_PLAN_TOOL | optimal_core::questions::ASK_USER
    )
}

pub(crate) fn is_subagent_launch_call(call: &optimal_core::model::ToolCall) -> Option<String> {
    if call.name != optimal_core::subagent::TOOL {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(&call.arguments).ok()?;
    if value["action"].as_str() != Some("message") {
        return None;
    }
    let agent = value["agent"].as_str()?.trim();
    if agent.is_empty() || agent == "parent" {
        return None;
    }
    Some(agent.to_owned())
}

pub(crate) fn subagent_launch_calls(item: &TranscriptItem) -> Vec<(usize, String)> {
    item.message
        .content
        .iter()
        .enumerate()
        .filter_map(|(ix, part)| match part {
            Content::ToolCall(call) => is_subagent_launch_call(call).map(|agent| (ix, agent)),
            _ => None,
        })
        .collect()
}

fn emit_promoted_subagents(
    items: &[TranscriptItem],
    index: usize,
    rows: &mut Vec<ConversationRow>,
) {
    for (call, _) in subagent_launch_calls(&items[index]) {
        rows.push(ConversationRow::Subagent { item: index, call });
    }
}

fn final_stop_index(
    items: &[TranscriptItem],
    first_intermediate: usize,
    run_end: usize,
    internal_calls: &HashSet<String>,
) -> Option<usize> {
    let candidate = (first_intermediate..run_end).rev().find(|&i| {
        let msg = &items[i].message;
        msg.role == Role::Assistant
            && msg.metadata.finish_reason == Some(optimal_core::model::FinishReason::Stop)
            && !msg
                .content
                .iter()
                .any(|part| matches!(part, Content::ToolCall(_)))
            && msg
                .content
                .iter()
                .any(|part| matches!(part, Content::Text { text } if !text.trim().is_empty()))
    })?;
    let only_internal_after = (candidate + 1..run_end).all(|i| {
        let item = &items[i];
        !crate::app::diff_view::has_cards(item)
            && item.message.content.iter().all(|part| match part {
                Content::ToolCall(call) => is_internal_planning_tool(&call.name),
                Content::ToolResult { call_id, .. } => internal_calls.contains(call_id.as_str()),
                _ => true,
            })
    });
    only_internal_after.then_some(candidate)
}

pub(super) fn record_internal_call_ids(item: &TranscriptItem, ids: &mut HashSet<String>) {
    for part in &item.message.content {
        if let Content::ToolCall(call) = part
            && (is_internal_planning_tool(&call.name) || is_subagent_launch_call(call).is_some())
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
    paired_non_diff_calls: HashSet<String>,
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
                if optimal_core::presentation::diff::has_cards(result) {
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
                && is_subagent_launch_call(call).is_none()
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

pub(crate) fn paired_tool_entry<'a>(
    items: &'a [TranscriptItem],
    call_id: &str,
) -> Option<(&'a TranscriptItem, &'a serde_json::Value)> {
    items.iter().rev().find_map(|item| {
        if item.message.role != Role::Tool {
            return None;
        }
        item.message.content.iter().find_map(|part| match part {
            Content::ToolResult {
                call_id: id,
                result,
            } if id == call_id => Some((item, result)),
            _ => None,
        })
    })
}

pub(crate) fn diff_result_call_ids(items: &[TranscriptItem]) -> HashSet<String> {
    collect_tool_pairing(items).diff_card_calls
}

pub(super) fn build_conversation_rows(
    items: &[TranscriptItem],
    runs: &BTreeMap<i64, RunCompletion>,
    run_summaries: &BTreeMap<i64, optimal_core::presentation::diff::RunEditSummary>,
    (plans, task_lists, questions): (
        &[ImplementationPlan],
        &[TaskList],
        &[optimal_core::questions::QuestionCard],
    ),
    expanded_turns: &BTreeSet<i64>,
    groups: &HashMap<i64, (i64, bool)>,
) -> Vec<ConversationRow> {
    #[derive(Clone, Copy)]
    struct CardEntry {
        seq: i64,
        run_id: i64,
        row: ConversationRow,
    }

    let mut cards: Vec<CardEntry> =
        Vec::with_capacity(plans.len() + task_lists.len() + questions.len());
    for card in questions {
        cards.push(CardEntry {
            seq: card.created_sequence,
            run_id: card.run_id,
            row: ConversationRow::QuestionCard {
                id: card.id,
                sequence: card.created_sequence,
            },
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
    let emit_cards_for_run = |run_id: i64, card_ix: &mut usize, rows: &mut Vec<ConversationRow>| {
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
    let deduplicate_run_subagents = |rows: &mut Vec<ConversationRow>, start: usize| {
        let mut seen = HashSet::new();
        let mut write = start;
        for read in start..rows.len() {
            let keep = match rows[read] {
                ConversationRow::Subagent { item, call } => items
                    .get(item)
                    .and_then(|entry| match entry.message.content.get(call) {
                        Some(Content::ToolCall(tc)) => is_subagent_launch_call(tc),
                        _ => None,
                    })
                    .is_none_or(|agent| seen.insert(agent)),
                _ => true,
            };
            if keep {
                rows[write] = rows[read];
                write += 1;
            }
        }
        rows.truncate(write);
    };
    while index < items.len() {
        let run_row_start = rows.len();
        let Some(run_id) = items[index].run_id else {
            emit_cards_before(items[index].sequence, &mut card_ix, &mut rows);
            append_row_with_pairing(
                items,
                index,
                &mut rows,
                groups,
                &internal_calls,
                &pairing,
                false,
            );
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
        let Some(info) = runs.get(&run_id) else {
            let first_intermediate = (index..run_end)
                .rfind(|&i| items[i].message.is_user_prompt())
                .map_or(index, |user_ix| user_ix + 1);
            if let Some(final_idx) =
                final_stop_index(items, first_intermediate, run_end, &internal_calls)
            {
                let final_id = items[final_idx].event_id;
                for i in index..first_intermediate {
                    emit_cards_before(items[i].sequence, &mut card_ix, &mut rows);
                    append_row_with_pairing(
                        items,
                        i,
                        &mut rows,
                        groups,
                        &internal_calls,
                        &pairing,
                        false,
                    );
                }
                let has_reasoning_on_final = items[final_idx].message.content.iter().any(
                    |part| matches!(part, Content::Reasoning { text } if !text.trim().is_empty()),
                );
                let has_visible_intermediate = (first_intermediate..final_idx).any(|i| {
                    let mut probe = Vec::new();
                    append_row_with_pairing(
                        items,
                        i,
                        &mut probe,
                        groups,
                        &internal_calls,
                        &pairing,
                        false,
                    );
                    probe
                        .iter()
                        .any(|row| !matches!(row, ConversationRow::Subagent { .. }))
                });
                if has_visible_intermediate || has_reasoning_on_final {
                    let expanded = expanded_turns.contains(&run_id);
                    if !expanded {
                        for i in first_intermediate..final_idx {
                            emit_promoted_subagents(items, i, &mut rows);
                        }
                    }
                    rows.push(ConversationRow::TurnSummary {
                        run_id,
                        first: first_intermediate,
                        end: final_idx,
                        duration_ms: None,
                        final_event_id: Some(final_id),
                        expanded,
                    });
                    for i in first_intermediate..final_idx {
                        emit_cards_before(items[i].sequence, &mut card_ix, &mut rows);
                        if expanded {
                            append_row_with_pairing(
                                items,
                                i,
                                &mut rows,
                                groups,
                                &internal_calls,
                                &pairing,
                                true,
                            );
                        }
                    }
                } else {
                    for i in first_intermediate..final_idx {
                        emit_cards_before(items[i].sequence, &mut card_ix, &mut rows);
                        emit_promoted_subagents(items, i, &mut rows);
                    }
                }
                for i in final_idx..run_end {
                    emit_cards_before(items[i].sequence, &mut card_ix, &mut rows);
                    append_row_with_pairing(
                        items,
                        i,
                        &mut rows,
                        groups,
                        &internal_calls,
                        &pairing,
                        false,
                    );
                }
                emit_cards_for_run(run_id, &mut card_ix, &mut rows);
                if has_checkpoint {
                    rows.push(ConversationRow::CheckpointSummary {
                        run_id,
                        first: run_end - 1,
                    });
                }
                deduplicate_run_subagents(&mut rows, run_row_start);
                index = run_end;
                continue;
            }
            let has_tool_or_reasoning = (first_intermediate..run_end).any(|i| {
                let item = &items[i];
                crate::app::diff_view::has_cards(item)
                    || item.message.content.iter().any(|part| match part {
                        Content::ToolCall(call) => {
                            !is_internal_planning_tool(&call.name)
                                && is_subagent_launch_call(call).is_none()
                        }
                        Content::ToolResult { call_id, .. } => {
                            !internal_calls.contains(call_id.as_str())
                        }
                        Content::Reasoning { text } => !text.trim().is_empty(),
                        _ => false,
                    })
            });
            let visible_non_user_count = (first_intermediate..run_end)
                .filter(|&i| {
                    let mut probe = Vec::new();
                    append_row_with_pairing(
                        items,
                        i,
                        &mut probe,
                        groups,
                        &internal_calls,
                        &pairing,
                        false,
                    );
                    probe
                        .iter()
                        .any(|row| !matches!(row, ConversationRow::Subagent { .. }))
                })
                .count();
            if has_tool_or_reasoning || visible_non_user_count > 1 {
                for i in index..first_intermediate {
                    emit_cards_before(items[i].sequence, &mut card_ix, &mut rows);
                    append_row_with_pairing(
                        items,
                        i,
                        &mut rows,
                        groups,
                        &internal_calls,
                        &pairing,
                        false,
                    );
                }
                let expanded = expanded_turns.contains(&run_id);
                if !expanded {
                    for i in first_intermediate..run_end {
                        emit_promoted_subagents(items, i, &mut rows);
                    }
                }
                rows.push(ConversationRow::TurnSummary {
                    run_id,
                    first: first_intermediate,
                    end: run_end,
                    duration_ms: None,
                    final_event_id: None,
                    expanded,
                });
                for i in first_intermediate..run_end {
                    emit_cards_before(items[i].sequence, &mut card_ix, &mut rows);
                    if expanded {
                        append_row_with_pairing(
                            items,
                            i,
                            &mut rows,
                            groups,
                            &internal_calls,
                            &pairing,
                            true,
                        );
                    }
                }
                emit_cards_for_run(run_id, &mut card_ix, &mut rows);
                if has_checkpoint {
                    rows.push(ConversationRow::CheckpointSummary {
                        run_id,
                        first: run_end - 1,
                    });
                }
                deduplicate_run_subagents(&mut rows, run_row_start);
                index = run_end;
                continue;
            }
            for i in index..run_end {
                emit_cards_before(items[i].sequence, &mut card_ix, &mut rows);
                append_row_with_pairing(
                    items,
                    i,
                    &mut rows,
                    groups,
                    &internal_calls,
                    &pairing,
                    false,
                );
            }
            emit_cards_for_run(run_id, &mut card_ix, &mut rows);
            if has_checkpoint {
                rows.push(ConversationRow::CheckpointSummary {
                    run_id,
                    first: run_end - 1,
                });
            }
            deduplicate_run_subagents(&mut rows, run_row_start);
            index = run_end;
            continue;
        };
        if !info.has_intermediate {
            for i in index..run_end {
                emit_cards_before(items[i].sequence, &mut card_ix, &mut rows);
                append_row_with_pairing(
                    items,
                    i,
                    &mut rows,
                    groups,
                    &internal_calls,
                    &pairing,
                    false,
                );
            }
            emit_cards_for_run(run_id, &mut card_ix, &mut rows);
            if has_checkpoint {
                rows.push(ConversationRow::CheckpointSummary {
                    run_id,
                    first: run_end - 1,
                });
            }
            deduplicate_run_subagents(&mut rows, run_row_start);
            index = run_end;
            continue;
        }
        let Some(final_id) = info.final_event_id else {
            let first_intermediate = (index..run_end)
                .rfind(|&i| items[i].message.is_user_prompt())
                .map_or(index, |user_ix| user_ix + 1);
            let has_visible_intermediate = (first_intermediate..run_end).any(|i| {
                let mut probe = Vec::new();
                append_row_with_pairing(
                    items,
                    i,
                    &mut probe,
                    groups,
                    &internal_calls,
                    &pairing,
                    false,
                );
                probe
                    .iter()
                    .any(|row| !matches!(row, ConversationRow::Subagent { .. }))
            });
            for i in index..first_intermediate {
                emit_cards_before(items[i].sequence, &mut card_ix, &mut rows);
                append_row_with_pairing(
                    items,
                    i,
                    &mut rows,
                    groups,
                    &internal_calls,
                    &pairing,
                    false,
                );
            }
            if has_visible_intermediate {
                let expanded = expanded_turns.contains(&run_id);
                if !expanded {
                    for i in first_intermediate..run_end {
                        emit_promoted_subagents(items, i, &mut rows);
                    }
                }
                rows.push(ConversationRow::TurnSummary {
                    run_id,
                    first: first_intermediate,
                    end: run_end,
                    duration_ms: Some(info.active_ms),
                    final_event_id: None,
                    expanded,
                });
                for i in first_intermediate..run_end {
                    emit_cards_before(items[i].sequence, &mut card_ix, &mut rows);
                    if expanded {
                        append_row_with_pairing(
                            items,
                            i,
                            &mut rows,
                            groups,
                            &internal_calls,
                            &pairing,
                            true,
                        );
                    }
                }
            } else {
                for i in first_intermediate..run_end {
                    emit_cards_before(items[i].sequence, &mut card_ix, &mut rows);
                    emit_promoted_subagents(items, i, &mut rows);
                }
            }
            emit_cards_for_run(run_id, &mut card_ix, &mut rows);
            if has_checkpoint {
                rows.push(ConversationRow::CheckpointSummary {
                    run_id,
                    first: run_end - 1,
                });
            }
            deduplicate_run_subagents(&mut rows, run_row_start);
            index = run_end;
            continue;
        };
        let Some(final_idx) = (index..run_end).find(|&i| items[i].event_id == final_id) else {
            for i in index..run_end {
                emit_cards_before(items[i].sequence, &mut card_ix, &mut rows);
                append_row_with_pairing(
                    items,
                    i,
                    &mut rows,
                    groups,
                    &internal_calls,
                    &pairing,
                    false,
                );
            }
            emit_cards_for_run(run_id, &mut card_ix, &mut rows);
            if has_checkpoint {
                rows.push(ConversationRow::CheckpointSummary {
                    run_id,
                    first: run_end - 1,
                });
            }
            deduplicate_run_subagents(&mut rows, run_row_start);
            index = run_end;
            continue;
        };

        let first_intermediate = (index..final_idx)
            .rfind(|&i| items[i].message.is_user_prompt())
            .map_or(index, |user_ix| user_ix + 1);

        for i in index..first_intermediate {
            emit_cards_before(items[i].sequence, &mut card_ix, &mut rows);
            append_row_with_pairing(
                items,
                i,
                &mut rows,
                groups,
                &internal_calls,
                &pairing,
                false,
            );
        }

        let has_reasoning_on_final = items[final_idx]
            .message
            .content
            .iter()
            .any(|part| matches!(part, Content::Reasoning { text } if !text.trim().is_empty()));

        let has_visible_intermediate = (first_intermediate..final_idx).any(|i| {
            let mut probe = Vec::new();
            append_row_with_pairing(
                items,
                i,
                &mut probe,
                groups,
                &internal_calls,
                &pairing,
                false,
            );
            probe
                .iter()
                .any(|row| !matches!(row, ConversationRow::Subagent { .. }))
        });

        if has_visible_intermediate || has_reasoning_on_final {
            let expanded = expanded_turns.contains(&run_id);
            if !expanded {
                for i in first_intermediate..final_idx {
                    emit_promoted_subagents(items, i, &mut rows);
                }
            }
            rows.push(ConversationRow::TurnSummary {
                run_id,
                first: first_intermediate,
                end: final_idx,
                duration_ms: Some(info.active_ms),
                final_event_id: Some(final_id),
                expanded,
            });
            for i in first_intermediate..final_idx {
                emit_cards_before(items[i].sequence, &mut card_ix, &mut rows);
                if expanded {
                    append_row_with_pairing(
                        items,
                        i,
                        &mut rows,
                        groups,
                        &internal_calls,
                        &pairing,
                        true,
                    );
                }
            }
        } else {
            for i in first_intermediate..final_idx {
                emit_cards_before(items[i].sequence, &mut card_ix, &mut rows);
                emit_promoted_subagents(items, i, &mut rows);
            }
        }

        for i in final_idx..run_end {
            emit_cards_before(items[i].sequence, &mut card_ix, &mut rows);
            append_row_with_pairing(
                items,
                i,
                &mut rows,
                groups,
                &internal_calls,
                &pairing,
                false,
            );
        }
        emit_cards_for_run(run_id, &mut card_ix, &mut rows);
        if has_checkpoint {
            rows.push(ConversationRow::CheckpointSummary {
                run_id,
                first: run_end - 1,
            });
        }
        deduplicate_run_subagents(&mut rows, run_row_start);
        index = run_end;
    }
    while let Some(card) = cards.get(card_ix) {
        rows.push(card.row);
        card_ix += 1;
    }
    rows
}

pub(super) fn append_row(
    items: &[TranscriptItem],
    index: usize,
    rows: &mut Vec<ConversationRow>,
    groups: &HashMap<i64, (i64, bool)>,
    internal_calls: &HashSet<String>,
) -> Option<usize> {
    let pairing = collect_tool_pairing(items);
    append_row_with_pairing(items, index, rows, groups, internal_calls, &pairing, false)
}

fn append_row_with_pairing(
    items: &[TranscriptItem],
    index: usize,
    rows: &mut Vec<ConversationRow>,
    groups: &HashMap<i64, (i64, bool)>,
    internal_calls: &HashSet<String>,
    pairing: &ToolPairing,
    flat: bool,
) -> Option<usize> {
    let item = &items[index];
    if item.message.role == Role::User && item.message.metadata.hidden {
        return None;
    }
    let content = &item.message.content;
    if crate::app::diff_view::has_cards(item) {
        rows.push(ConversationRow::Message(index));
        return None;
    }
    let calls = content.iter().any(|part| {
        matches!(
            part,
            Content::ToolCall(call)
                if !is_internal_planning_tool(&call.name)
                    && is_subagent_launch_call(call).is_none()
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
    emit_promoted_subagents(items, index, rows);
    if !calls && !result {
        return None;
    }
    if flat {
        rows.push(ConversationRow::ActivityItem(index));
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
            .unwrap_or((item.event_id, false));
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
