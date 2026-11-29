use super::{
    ConversationRow, Desktop, Permissions, Reply, ReplyError, RightPane, SessionConfig, SessionKey,
    Transcript, TranscriptItem,
};
use gpui_kit::{Context, FollowMode, ListAlignment, ListState, Window, px};
use optimal::{
    model::{ReasoningSetting, TokenLimits},
    protocol::desktop::{Frame, Request, Start},
};
use std::{collections::BTreeSet, mem, sync::Arc};

pub(super) struct SessionTab {
    pub(super) key: Option<SessionKey>,
    pub(super) shown: bool,
    saved: Option<SessionView>,
}

struct SessionView {
    draft: String,
    transcript: Transcript,
    rows: Vec<ConversationRow>,
    expanded_thinking: BTreeSet<i64>,
    expanded_prompts: BTreeSet<i64>,
    list: ListState,
    submitting: bool,
    pending_prompt: Option<(i64, String)>,
    local_prompts: Vec<TranscriptItem>,
    prepared: Option<(SessionKey, SessionConfig)>,
    workspace: String,
    model: String,
    permissions: Permissions,
    tokens: TokenLimits,
    reasoning: ReasoningSetting,
    detail: Option<usize>,
    artifact: Option<Arc<str>>,
    artifact_loading: bool,
    notice: Option<String>,
}

impl Desktop {
    pub(super) fn conversation_list() -> ListState {
        let list = ListState::new(0, ListAlignment::Top, px(300.));
        list.set_follow_mode(FollowMode::Tail);
        list
    }

    pub(super) fn show_session_tab(&mut self, key: Option<SessionKey>) -> &mut SessionTab {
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

    pub(super) fn select(&mut self, key: SessionKey, window: &mut Window, cx: &mut Context<Self>) {
        self.switch_session(Some(key), window, cx);
    }

    pub(super) fn switch_session(
        &mut self,
        key: Option<SessionKey>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_session_tab(key.clone());
        self.activate_session(key, window, cx);
        cx.notify();
    }

    pub(super) fn activate_session(
        &mut self,
        key: Option<SessionKey>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if key == self.selected {
            return;
        }
        self.transcript_wheel.cancel();
        self.tree_scroll.wheel.cancel();
        self.inspector_scroll.wheel.cancel();
        self.transcript_wheel = Default::default();
        self.flush_transcript_list();
        self.auto_select_session = false;
        let outgoing = SessionView {
            draft: self.fields.prompt.read(cx).value().to_string(),
            transcript: mem::take(&mut self.transcript),
            rows: mem::take(&mut self.conversation_rows),
            expanded_thinking: mem::take(&mut self.expanded_thinking),
            expanded_prompts: mem::take(&mut self.expanded_prompts),
            list: mem::replace(&mut self.list, Self::conversation_list()),
            submitting: mem::take(&mut self.submitting),
            pending_prompt: self.pending_prompt.take(),
            local_prompts: mem::take(&mut self.local_prompts),
            prepared: self.prepared_draft.take(),
            workspace: self.workspace.clone(),
            model: self.model.clone(),
            permissions: mem::replace(&mut self.new_permissions, Permissions::ShellOff),
            tokens: mem::take(&mut self.new_tokens),
            reasoning: mem::take(&mut self.new_reasoning),
            detail: self.detail.take(),
            artifact: self.artifact.take(),
            artifact_loading: mem::take(&mut self.artifact_loading),
            notice: self.notice.take(),
        };
        if self.selected.is_none() && !outgoing.draft.is_empty() {
            self.session_tab(None);
        }
        if let Some(tab) = self
            .open_sessions
            .iter_mut()
            .find(|tab| tab.key == self.selected)
        {
            tab.saved = Some(outgoing);
        }
        self.selected = key;
        self.copied_prompt = None;
        self.motion.cancel_prompt();
        self.model_picker_open = false;
        let mut draft = String::new();
        if let Some(saved) = self
            .open_sessions
            .iter_mut()
            .find(|tab| tab.key == self.selected)
            .and_then(|tab| tab.saved.take())
        {
            draft = saved.draft;
            self.transcript = saved.transcript;
            self.conversation_rows = saved.rows;
            self.expanded_thinking = saved.expanded_thinking;
            self.expanded_prompts = saved.expanded_prompts;
            self.list = saved.list;
            self.submitting = saved.submitting;
            self.pending_prompt = saved.pending_prompt;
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
            self.notice = saved.notice;
        }
        self.set_draft(draft, window, cx);
        self.connect_session(window, cx);
    }

    pub(super) fn close_session_tab(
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

    pub(super) fn handle_background_reply(
        &mut self,
        reply: &Reply,
        result: &Result<Frame, ReplyError>,
    ) -> bool {
        let owner = match reply {
            Reply::Configure(..) => None,
            Reply::Prompt(key)
            | Reply::Configuration(key, _)
            | Reply::Resolve(key)
            | Reply::Artifact(key)
            | Reply::Control(key) => Some(key),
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
                saved.permissions = Permissions::ShellOff;
                self.projects.reveal(&config.workspace);
                if *send_draft && let Some((_, text)) = saved.pending_prompt.clone() {
                    saved.submitting = true;
                    self.send(
                        Request::Start {
                            key: key.clone(),
                            input: Start::Prompt { text },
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
            (Reply::Artifact(_), Ok(Frame::Artifact { text })) => {
                saved.artifact_loading = false;
                saved.artifact = Some(text.as_str().into());
            }
            (Reply::Prompt(_) | Reply::Configure(_, _, true), Err(error)) => {
                saved.notice = Some(error.message.clone());
                saved.restore_prompt();
            }
            (Reply::Artifact(_), Err(error)) => {
                saved.artifact_loading = false;
                saved.notice = Some(error.message.clone());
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
}

impl SessionView {
    fn restore_prompt(&mut self) {
        if let Some((id, mut text)) = self.pending_prompt.take()
            && let Some(index) = self.local_prompts.iter().position(|prompt| prompt.id == id)
        {
            self.local_prompts.remove(index);
            self.expanded_prompts.remove(&id);
            let row = self.rows.len() + index;
            self.list.splice(row..row + 1, 0);
            if !self.draft.is_empty() {
                text.push_str("\n\n");
                text.push_str(&self.draft);
            }
            self.draft = text;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::ListOffset;

    #[test]
    fn streaming_remeasurement_preserves_a_reader_inside_the_tail_row() {
        let list = Desktop::conversation_list();
        super::super::refresh_transcript_rows(&list, 0, 5);
        list.pause_following_tail();
        list.scroll_to(ListOffset {
            item_ix: 4,
            offset_in_item: px(37.),
        });
        super::super::refresh_transcript_rows(&list, 4, 5);
        assert_eq!(list.logical_scroll_top().item_ix, 4);
        assert_eq!(list.logical_scroll_top().offset_in_item, px(37.));
        assert!(!list.is_following_tail());
        super::super::refresh_transcript_rows(&list, 4, 7);
        assert_eq!(list.item_count(), 7);
        assert_eq!(list.logical_scroll_top().offset_in_item, px(37.));
        assert!(!list.is_following_tail());
    }
}
