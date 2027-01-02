use crate::app::{
    ConversationRow, Desktop, Permissions, Reply, ReplyError, RightPane, SessionConfig, SessionKey,
    Transcript, TranscriptItem,
};
use gpui_kit::{Context, Focusable, FollowMode, ListAlignment, ListState, Window, px};
use optimal_core::model::{ReasoningSetting, TokenLimits};
use optimal_runtime::protocol::desktop::{AttachedPrompt, Frame, PromptAttachment, Request};
use std::{
    collections::{BTreeSet, HashSet},
    mem,
    sync::Arc,
};

pub(crate) struct SessionTab {
    pub(crate) key: Option<SessionKey>,
    pub(crate) shown: bool,
    saved: Option<SessionView>,
}

struct SessionView {
    draft: String,
    prompt_history_index: Option<usize>,
    prompt_history_draft: Option<String>,
    queued_messages: std::collections::VecDeque<crate::features::composer::QueuedMessage>,
    queued_expanded: bool,
    attachments: Vec<PromptAttachment>,
    plan_mode: bool,
    transcript: Transcript,
    rows: Vec<ConversationRow>,
    history: crate::app::history::WindowState,
    bookmark: Option<crate::app::history::Anchor>,
    expanded_thinking: BTreeSet<i64>,
    expanded_prompts: BTreeSet<i64>,
    expanded_turns: BTreeSet<i64>,
    expanded_commands: HashSet<String>,
    list: ListState,
    submitting: bool,
    pending_prompt: Option<(i64, AttachedPrompt, bool)>,
    pending_tab: Option<optimal_workspace::browser::TabSelection>,
    local_prompts: Vec<TranscriptItem>,
    prepared: Option<(SessionKey, SessionConfig)>,
    workspace: String,
    model: String,
    permissions: Permissions,
    tokens: TokenLimits,
    reasoning: ReasoningSetting,
    detail: Option<(i64, i64)>,
    artifact: Option<Arc<str>>,
    artifact_loading: bool,
    expanded_run_summaries: BTreeSet<i64>,
    undoing_run: Option<i64>,
    reverting_message: Option<i64>,
    diff_preview: Option<crate::app::run_summary::DiffPreview>,
    plan_preview: Option<crate::app::planning::PlanPreview>,
    context_preview: Option<crate::app::context_view::ContextViewState>,
    subagent_popover_open: bool,
    subagent_view: Option<crate::app::subagents::SubagentView>,
    notice: Option<String>,
}

impl Desktop {
    pub(crate) fn conversation_list() -> ListState {
        let list = ListState::new(0, ListAlignment::Top, px(360.));
        list.set_follow_mode(FollowMode::Tail);
        list
    }

    pub(crate) fn show_session_tab(&mut self, key: Option<SessionKey>) -> &mut SessionTab {
        let tab = self.session_tab(key);
        tab.shown = true;
        tab
    }

    fn session_tab(&mut self, key: Option<SessionKey>) -> &mut SessionTab {
        let index = self.open_sessions.iter().position(|tab| tab.key == key);
        if let Some(index) = index {
            &mut self.open_sessions[index]
        } else {
            self.open_sessions.push(SessionTab {
                key,
                shown: false,
                saved: None,
            });
            self.open_sessions.last_mut().unwrap()
        }
    }

    pub(crate) fn select(&mut self, key: SessionKey, window: &mut Window, cx: &mut Context<Self>) {
        self.switch_session(Some(key), window, cx);
    }

    pub(crate) fn switch_session(
        &mut self,
        key: Option<SessionKey>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_automations();
        self.show_session_tab(key.clone());
        self.activate_session(key, window, cx);
        cx.notify();
    }

    pub(crate) fn activate_session(
        &mut self,
        key: Option<SessionKey>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if key == self.selected {
            return;
        }
        self.clear_suggestion(window, cx);
        self.transcript_wheel.cancel();
        self.tree_scroll.wheel.cancel();
        self.transcript_wheel = Default::default();
        self.flush_transcript_list();
        self.auto_select_session = false;
        self.history.deactivate();
        self.inline_file_tags.clear();
        let bookmark = self.scroll_bookmark();
        let outgoing = SessionView {
            draft: self.fields.prompt.read(cx).value().to_string(),
            prompt_history_index: self.prompt_history_index.take(),
            prompt_history_draft: self.prompt_history_draft.take(),
            queued_messages: mem::take(&mut self.queued_messages),
            queued_expanded: mem::replace(&mut self.queued_expanded, true),
            attachments: mem::take(&mut self.attachments),
            plan_mode: mem::take(&mut self.plan_mode),
            transcript: mem::take(&mut self.transcript),
            rows: mem::take(&mut self.conversation_rows),
            history: mem::take(&mut self.history),
            bookmark,
            expanded_thinking: mem::take(&mut self.expanded_thinking),
            expanded_prompts: mem::take(&mut self.expanded_prompts),
            expanded_turns: mem::take(&mut self.expanded_turns),
            expanded_commands: mem::take(&mut self.expanded_commands),
            list: mem::replace(&mut self.list, Self::conversation_list()),
            submitting: mem::take(&mut self.submitting),
            pending_prompt: self.pending_prompt.take(),
            pending_tab: self.pending_tab.take(),
            local_prompts: mem::take(&mut self.local_prompts),
            prepared: self.prepared_draft.take(),
            workspace: self.workspace.clone(),
            model: self.model.clone(),
            permissions: mem::take(&mut self.new_permissions),
            tokens: mem::take(&mut self.new_tokens),
            reasoning: mem::take(&mut self.new_reasoning),
            detail: self.detail.take(),
            artifact: self.artifact.take(),
            artifact_loading: mem::take(&mut self.artifact_loading),
            expanded_run_summaries: mem::take(&mut self.expanded_run_summaries),
            undoing_run: self.undoing_run.take(),
            reverting_message: self.reverting_message.take(),
            diff_preview: self.diff_preview.take(),
            plan_preview: self.plan_preview.take(),
            context_preview: self.context_preview.take(),
            subagent_popover_open: mem::take(&mut self.subagent_popover_open),
            subagent_view: self.subagent_view.take(),
            notice: self.notice.take(),
        };
        if self.selected.is_none()
            && (!outgoing.draft.is_empty()
                || outgoing.plan_mode
                || !outgoing.attachments.is_empty())
        {
            self.session_tab(None);
        }
        let outgoing_running = outgoing.submitting
            || outgoing.pending_prompt.is_some()
            || outgoing.transcript.activity.active;
        if let Some(outgoing_key) = self.selected.clone() {
            self.sync_session_active(&outgoing_key, outgoing_running);
        }
        if let Some(tab) = self
            .open_sessions
            .iter_mut()
            .find(|tab| tab.key == self.selected)
        {
            if let Some(key) = &tab.key {
                self.history_cache.retain(|cached| cached != key);
                self.history_cache.push_back(key.clone());
            }
            tab.saved = Some(outgoing);
        }
        self.selected = key;
        if outgoing_running || self.any_background_session_active() {
            self.send(Request::List, Reply::List);
            self.ensure_session_poll(cx);
        }
        self.history_cache
            .retain(|cached| Some(cached) != self.selected.as_ref());
        self.detail_item = None;
        self.inline_diffs = Default::default();
        self.live_tool_shimmers.clear();
        self.detail_loading = false;
        self.run_summary_scroll.wheel.cancel();
        self.revising_plan = None;
        self.resolving_plan = None;
        self.copied_prompt = None;
        self.hovered_assistant = None;
        self.motion.cancel_prompt();
        self.transcript_motion.clear();
        self.model_picker_open = false;
        self.composer_model_popover_open = false;
        let mut draft = String::new();
        self.prompt_history_index = None;
        self.prompt_history_draft = None;
        self.prompt_history_applied_text = None;
        self.queued_messages.clear();
        self.queued_expanded = true;
        if let Some(saved) = self
            .open_sessions
            .iter_mut()
            .find(|tab| tab.key == self.selected)
            .and_then(|tab| tab.saved.take())
        {
            draft = saved.draft;
            self.prompt_history_index = saved.prompt_history_index;
            self.prompt_history_draft = saved.prompt_history_draft;
            self.queued_messages = saved.queued_messages;
            self.queued_expanded = saved.queued_expanded;
            self.attachments = saved.attachments;
            self.plan_mode = saved.plan_mode;
            self.transcript = saved.transcript;
            self.conversation_rows = saved.rows;
            self.history = saved.history;
            self.expanded_thinking = saved.expanded_thinking;
            self.expanded_prompts = saved.expanded_prompts;
            self.expanded_turns = saved.expanded_turns;
            self.expanded_commands = saved.expanded_commands;
            self.list = saved.list;
            self.submitting = saved.submitting;
            self.pending_prompt = saved.pending_prompt;
            self.pending_tab = saved.pending_tab;
            self.local_prompts = saved.local_prompts;
            self.prepared_draft = saved.prepared;
            self.workspace = saved.workspace;
            self.model = saved.model;
            self.new_permissions = saved.permissions;
            self.new_tokens = saved.tokens;
            self.new_reasoning = saved.reasoning;
            self.detail = saved.detail;
            self.artifact = saved.artifact;
            self.artifact_loading = saved.artifact_loading;
            self.expanded_run_summaries = saved.expanded_run_summaries;
            self.undoing_run = saved.undoing_run;
            self.reverting_message = saved.reverting_message;
            self.diff_preview = saved.diff_preview;
            self.plan_preview = saved.plan_preview;
            self.context_preview = saved.context_preview;
            self.subagent_popover_open = saved.subagent_popover_open;
            self.subagent_view = saved.subagent_view;
            self.notice = saved.notice;
        }
        if !self.history.seeded
            && let Some(key) = &self.selected
        {
            self.history.bookmark = self
                .history_bookmarks
                .iter()
                .position(|(owner, _)| owner == key)
                .and_then(|index| self.history_bookmarks.remove(index))
                .map(|(_, anchor)| anchor);
        }
        self.evict_inactive_history();
        if self.prompt_history_index.is_some() {
            self.prompt_history_applied_text = Some(draft.clone());
        }
        self.set_draft(draft, window, cx);
        self.connect_session(window, cx);
    }

    fn evict_inactive_history(&mut self) {
        const MAX_CACHED_TABS: usize = 8;
        const MAX_CACHED_BYTES: usize = 64 * 1024 * 1024;

        let total_bytes = |open_sessions: &[SessionTab],
                           cache: &std::collections::VecDeque<SessionKey>|
         -> usize {
            cache
                .iter()
                .filter_map(|key| {
                    open_sessions
                        .iter()
                        .find(|tab| tab.key.as_ref() == Some(key))
                        .and_then(|tab| tab.saved.as_ref())
                })
                .map(|saved| {
                    saved
                        .transcript
                        .items
                        .iter()
                        .map(|item| item.bytes)
                        .sum::<usize>()
                })
                .sum()
        };

        while self.history_cache.len() > MAX_CACHED_TABS
            || (self.history_cache.len() > 2
                && total_bytes(&self.open_sessions, &self.history_cache) > MAX_CACHED_BYTES)
        {
            let key = self
                .history_cache
                .pop_front()
                .expect("cache has entries to evict");
            let Some(saved) = self
                .open_sessions
                .iter_mut()
                .find(|tab| tab.key.as_ref() == Some(&key))
                .and_then(|tab| tab.saved.as_mut())
            else {
                continue;
            };
            if let Some(anchor) = saved.bookmark.take() {
                self.history_bookmarks.retain(|(owner, _)| owner != &key);
                self.history_bookmarks.push_back((key, anchor));
                if self.history_bookmarks.len() > 64 {
                    self.history_bookmarks.pop_front();
                }
            }
            saved.transcript = Transcript::default();
            saved.rows = Vec::new();
            saved.history = Default::default();
            saved.expanded_thinking.clear();
            saved.expanded_prompts.retain(|id| *id < 0);
            saved.expanded_turns.clear();
            saved.expanded_commands.clear();
            saved.list = Self::conversation_list();
            saved.artifact = None;
            saved.artifact_loading = false;
            saved.expanded_run_summaries.clear();
            saved.diff_preview = None;
            saved.plan_preview = None;
            saved.context_preview = None;
            saved.subagent_popover_open = false;
            saved.subagent_view = None;
            if !saved.local_prompts.is_empty() {
                saved.list.splice(0..0, saved.local_prompts.len());
            }
        }
    }

    pub(crate) fn cycle_session_tab(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let flags: Vec<bool> = self.open_sessions.iter().map(|tab| tab.shown).collect();
        let active = self
            .open_sessions
            .iter()
            .position(|tab| tab.key == self.selected);
        let Some(target) = next_shown_tab_index(&flags, active, forward) else {
            return;
        };
        let prompt_focused = self
            .fields
            .prompt
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        let key = self.open_sessions[target].key.clone();
        self.switch_session(key, window, cx);
        if prompt_focused {
            self.focus_prompt(window, cx);
        }
    }

    pub(crate) fn close_session_tab(
        &mut self,
        key: Option<SessionKey>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.open_sessions.iter().position(|tab| tab.key == key) else {
            return;
        };
        self.open_sessions[index].shown = false;
        if self.hovered_tab.as_ref() == Some(&key) {
            self.hovered_tab = None;
        }
        if key == self.selected {
            let next = self.open_sessions[..index]
                .iter()
                .rev()
                .chain(&self.open_sessions[index + 1..])
                .find(|tab| tab.shown)
                .map(|tab| tab.key.clone());
            if let Some(next) = next {
                self.activate_session(next, window, cx);
            } else if self.selected.is_some() {
                if self.right_pane == RightPane::Files {
                    self.right_pane = RightPane::None;
                }
                self.activate_session(None, window, cx);
            }
            self.reveal_prompt(window, cx);
        }
        cx.notify();
    }

    pub(crate) fn handle_background_reply(
        &mut self,
        reply: &Reply,
        result: &Result<Frame, ReplyError>,
    ) -> bool {
        let owner = match reply {
            Reply::Configure(..) => None,
            Reply::Prompt(key)
            | Reply::Configuration(key, _)
            | Reply::Resolve(key)
            | Reply::Control(key)
            | Reply::UndoRun(key, _) => Some(key),
            _ => return false,
        };
        if self.selected.as_ref() == owner {
            return false;
        }
        let Some(tab) = self
            .open_sessions
            .iter_mut()
            .find(|tab| tab.key.as_ref() == owner)
        else {
            return true;
        };
        let Some(saved) = &mut tab.saved else {
            return true;
        };
        if matches!(
            reply,
            Reply::Configure(..) | Reply::Prompt(_) | Reply::Configuration(..)
        ) {
            saved.submitting = false;
        }
        match (reply, result) {
            (Reply::Configure(key, config, send_draft), Ok(Frame::Accepted)) => {
                tab.key = Some(key.clone());
                saved.prepared = Some((key.clone(), config.clone()));
                saved.permissions = Permissions::default();
                self.projects.reveal(&config.workspace);
                if *send_draft && let Some((_, prompt, plan_mode)) = saved.pending_prompt.clone() {
                    saved.submitting = true;
                    if let Some(selection) = saved.pending_tab.take() {
                        self.send_tab_prompt(key.clone(), prompt, selection);
                        return true;
                    }
                    let input = Self::start_prompt(prompt, plan_mode);
                    self.send(
                        Request::Start {
                            key: key.clone(),
                            input,
                        },
                        Reply::Prompt(key.clone()),
                    );
                }
            }
            (Reply::Configuration(key, config), Ok(Frame::Accepted)) => {
                if let Some((_, prepared)) = &mut saved.prepared {
                    *prepared = config.clone();
                }
                for entry in &mut self.sessions {
                    if entry.key.session == key.session {
                        entry.config = Some(config.clone());
                    }
                }
                self.projects.reindex(&self.sessions);
            }
            (Reply::Prompt(key), Ok(Frame::Accepted)) => {
                saved.pending_prompt = None;
                if key.session.starts_with("chat-auto-") {
                    self.send(Request::List, Reply::List);
                }
            }
            (Reply::Resolve(_), Ok(Frame::Decision { id, recorded })) => {
                saved.transcript.pending.remove(id);
                saved.transcript.latest_decision = Some((*id, *recorded));
            }
            (
                Reply::UndoRun(_, run_id),
                Ok(Frame::RunUndone {
                    run_id: undone_id,
                    reverted_run_ids,
                }),
            ) => {
                if saved.undoing_run == Some(*run_id) {
                    saved.undoing_run = None;
                }
                let ids: Vec<i64> = if reverted_run_ids.is_empty() {
                    vec![*undone_id]
                } else {
                    reverted_run_ids.clone()
                };
                for id in &ids {
                    if let Some(summary) = saved.transcript.run_summaries.get_mut(id) {
                        summary.undone = true;
                    }
                    if let Some(summary) = &mut saved.transcript.latest_run_summary
                        && summary.run_id == *id
                    {
                        summary.undone = true;
                    }
                    if saved
                        .diff_preview
                        .as_ref()
                        .is_some_and(|preview| preview.run_id == *id)
                    {
                        saved.diff_preview = None;
                    }
                }
            }
            (Reply::UndoRun(_, run_id), Err(error)) => {
                if saved.undoing_run == Some(*run_id) {
                    saved.undoing_run = None;
                }
                saved.notice = Some(error.message.clone());
            }
            (
                Reply::RevertMessage(key, event_id),
                Ok(Frame::MessageReverted {
                    key: reverted_key,
                    event_id: reverted_id,
                    prompt_text,
                    ..
                }),
            ) if reverted_key == key && reverted_id == event_id => {
                if saved.reverting_message == Some(*event_id) {
                    saved.reverting_message = None;
                }
                saved.transcript = Default::default();
                saved.rows.clear();
                saved.history.deactivate();
                saved.history = Default::default();
                saved.bookmark = None;
                saved.expanded_thinking.clear();
                saved.expanded_prompts.clear();
                saved.expanded_turns.clear();
                saved.expanded_commands.clear();
                saved.expanded_run_summaries.clear();
                saved.list = Self::conversation_list();
                saved.submitting = false;
                saved.pending_prompt = None;
                saved.local_prompts.clear();
                saved.pending_tab = None;
                saved.detail = None;
                saved.artifact = None;
                saved.artifact_loading = false;
                saved.diff_preview = None;
                saved.plan_preview = None;
                saved.context_preview = None;
                saved.subagent_popover_open = false;
                saved.subagent_view = None;
                saved.draft.clone_from(prompt_text);
                saved.prompt_history_index = None;
                saved.prompt_history_draft = None;
                saved.notice = None;
            }
            (Reply::RevertMessage(_, event_id), Err(error)) => {
                if saved.reverting_message == Some(*event_id) {
                    saved.reverting_message = None;
                }
                saved.notice = Some(error.message.clone());
            }
            (Reply::Prompt(_) | Reply::Configure(_, _, true), Err(error)) => {
                saved.notice = Some(error.message.clone());
                saved.restore_prompt();
            }
            (_, Err(error)) => saved.notice = Some(error.message.clone()),
            (Reply::Prompt(_) | Reply::Configure(_, _, true), _) => {
                saved.notice = Some("The service did not acknowledge the prompt.".into());
                saved.restore_prompt();
            }
            _ => {}
        }
        true
    }

    pub(crate) fn sync_background_activity(&mut self, entries: &[crate::app::SessionEntry]) {
        for tab in &mut self.open_sessions {
            if self.selected.as_ref() != tab.key.as_ref()
                && let Some(key) = &tab.key
                && let Some(saved) = &mut tab.saved
            {
                let live = entries
                    .iter()
                    .any(|entry| &entry.key == key && entry.active);
                if !live && !saved.submitting && saved.pending_prompt.is_none() {
                    saved.transcript.activity.active = false;
                    saved.transcript.activity.state = None;
                    saved.transcript.activity.status = None;
                }
            }
        }
    }

    pub(crate) fn is_saved_session_running(&self, key: &SessionKey) -> bool {
        self.open_sessions.iter().any(|tab| {
            tab.key.as_ref() == Some(key)
                && tab.saved.as_ref().is_some_and(|saved| {
                    saved.submitting
                        || saved.pending_prompt.is_some()
                        || saved.transcript.activity.active
                })
        })
    }

    pub(crate) fn any_saved_session_active(&self) -> bool {
        self.open_sessions.iter().any(|tab| {
            tab.key.as_ref() != self.selected.as_ref()
                && tab.saved.as_ref().is_some_and(|saved| {
                    saved.submitting
                        || saved.pending_prompt.is_some()
                        || saved.transcript.activity.active
                })
        })
    }
}

impl SessionView {
    fn restore_prompt(&mut self) {
        self.pending_tab = None;
        if let Some((id, mut prompt, was_plan)) = self.pending_prompt.take()
            && let Some(index) = self.local_prompts.iter().position(|prompt| prompt.id == id)
        {
            self.local_prompts.remove(index);
            self.expanded_prompts.remove(&id);
            let row = self.rows.len() + index;
            if row < self.list.item_count() {
                self.list.splice(row..row + 1, 0);
            }
            if !self.draft.is_empty() {
                if !prompt.text.is_empty() {
                    prompt.text.push_str("\n\n");
                }
                prompt.text.push_str(&self.draft);
            }
            if was_plan {
                self.plan_mode = true;
            }
            self.draft = prompt.text;
            self.attachments = prompt.attachments;
        }
    }
}

fn next_shown_tab_index(tabs: &[bool], active: Option<usize>, forward: bool) -> Option<usize> {
    let shown: Vec<usize> = tabs
        .iter()
        .enumerate()
        .filter_map(|(index, &visible)| visible.then_some(index))
        .collect();
    if shown.len() < 2 {
        return None;
    }
    let pos = active
        .and_then(|current| shown.iter().position(|&index| index == current))
        .unwrap_or(0);
    let next_pos = if forward {
        (pos + 1) % shown.len()
    } else {
        (pos + shown.len() - 1) % shown.len()
    };
    Some(shown[next_pos])
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::ListOffset;

    #[test]
    fn ctrl_tab_cycles_only_shown_tabs_and_wraps_around() {
        assert_eq!(next_shown_tab_index(&[], None, true), None);
        assert_eq!(next_shown_tab_index(&[true], Some(0), true), None);
        assert_eq!(next_shown_tab_index(&[true, false], Some(0), true), None);

        let tabs = [true, false, true, true, false];
        assert_eq!(next_shown_tab_index(&tabs, Some(0), true), Some(2));
        assert_eq!(next_shown_tab_index(&tabs, Some(2), true), Some(3));
        assert_eq!(next_shown_tab_index(&tabs, Some(3), true), Some(0));
        assert_eq!(next_shown_tab_index(&tabs, Some(3), false), Some(2));
        assert_eq!(next_shown_tab_index(&tabs, Some(2), false), Some(0));
        assert_eq!(next_shown_tab_index(&tabs, Some(0), false), Some(3));
    }

    #[test]
    fn streaming_remeasurement_preserves_a_reader_inside_the_tail_row() {
        let list = Desktop::conversation_list();
        crate::app::refresh_transcript_rows(&list, 0, 5);
        list.pause_following_tail();
        list.scroll_to(ListOffset {
            item_ix: 4,
            offset_in_item: px(37.),
        });
        crate::app::refresh_transcript_rows(&list, 4, 5);
        assert_eq!(list.logical_scroll_top().item_ix, 4);
        assert_eq!(list.logical_scroll_top().offset_in_item, px(37.));
        assert!(!list.is_following_tail());
        crate::app::refresh_transcript_rows(&list, 4, 7);
        assert_eq!(list.item_count(), 7);
        assert_eq!(list.logical_scroll_top().offset_in_item, px(37.));
        assert!(!list.is_following_tail());
    }
}
