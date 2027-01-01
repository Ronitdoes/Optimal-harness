use super::*;
use optimal_runtime::protocol::desktop::{FinishedRun, Frame};

pub(crate) const DEFAULT_PROMPT_PLACEHOLDER: &str = "Ask a question · / commands · @ attach files";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SuggestionTag {
    pub(crate) key: SessionKey,
    pub(crate) run_id: i64,
    pub(crate) request_id: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum SuggestionState {
    #[default]
    Idle,
    Pending(SuggestionTag),
    Visible {
        tag: SuggestionTag,
        text: SharedString,
    },
}

impl SuggestionState {
    pub(crate) fn visible_text(&self) -> Option<&SharedString> {
        match self {
            Self::Visible { text, .. } => Some(text),
            Self::Idle | Self::Pending(_) => None,
        }
    }

    pub(crate) fn tag(&self) -> Option<&SuggestionTag> {
        match self {
            Self::Pending(tag) | Self::Visible { tag, .. } => Some(tag),
            Self::Idle => None,
        }
    }
}

pub(crate) struct LocalEligibility<'a> {
    pub(crate) enabled: bool,
    pub(crate) window_active: bool,
    pub(crate) key: &'a SessionKey,
    pub(crate) run_id: i64,
    pub(crate) activity_active: bool,
    pub(crate) prompt_locked: bool,
    pub(crate) draft_has_text: bool,
    pub(crate) attachments_empty: bool,
    pub(crate) slash_menu_open: bool,
    pub(crate) attachment_menu_open: bool,
    pub(crate) has_pending_approval: bool,
    pub(crate) has_pending_questions: bool,
    pub(crate) has_awaiting_plan: bool,
    pub(crate) has_pending_prompt: bool,
    pub(crate) single_slot_local: bool,
    pub(crate) dismissed_run: Option<&'a (SessionKey, i64)>,
}

pub(crate) fn local_eligibility(input: LocalEligibility<'_>) -> bool {
    input.enabled
        && input.window_active
        && !input.single_slot_local
        && !input.activity_active
        && !input.prompt_locked
        && !input.draft_has_text
        && input.attachments_empty
        && !input.slash_menu_open
        && !input.attachment_menu_open
        && !input.has_pending_approval
        && !input.has_pending_questions
        && !input.has_awaiting_plan
        && !input.has_pending_prompt
        && input.dismissed_run != Some(&(input.key.clone(), input.run_id))
}

impl Desktop {
    pub(crate) fn has_awaiting_plan(&self) -> bool {
        self.transcript
            .plans
            .iter()
            .any(|plan| plan.status == optimal_core::planning::PlanStatus::AwaitingApproval)
    }

    pub(crate) fn suggestion_local_eligible(
        &self,
        key: &SessionKey,
        run_id: i64,
        window: &Window,
        cx: &Context<Self>,
    ) -> bool {
        let draft_non_empty = !self.fields.prompt.read(cx).value().is_empty();
        local_eligibility(LocalEligibility {
            enabled: self.composer_preferences.next_prompt_suggestions,
            window_active: window.is_window_active(),
            key,
            run_id,
            activity_active: self.transcript.activity.active,
            prompt_locked: self.prompt_locked(),
            draft_has_text: self.draft_has_text || draft_non_empty,
            attachments_empty: self.attachments.is_empty(),
            slash_menu_open: self.slash_selection.is_some(),
            attachment_menu_open: self.attachment_menu_open(window, cx),
            has_pending_approval: !self.transcript.pending.is_empty(),
            has_pending_questions: self.has_pending_questions(),
            has_awaiting_plan: self.has_awaiting_plan(),
            has_pending_prompt: self.pending_prompt.is_some(),
            single_slot_local: optimal_providers::is_single_slot_local(&self.provider),
            dismissed_run: self.suggestion_dismissed_run.as_ref(),
        })
    }

    pub(crate) fn maybe_request_suggestion(
        &mut self,
        key: SessionKey,
        finished: FinishedRun,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if !finished.eligible {
            return;
        }
        if !self.suggestion_local_eligible(&key, finished.run_id, window, cx) {
            return;
        }
        if self.suggestion.tag().is_some() {
            return;
        }
        self.next_suggestion_request_id = self.next_suggestion_request_id.wrapping_add(1).max(1);
        let request_id = self.next_suggestion_request_id;
        let tag = SuggestionTag {
            key: key.clone(),
            run_id: finished.run_id,
            request_id,
        };
        self.suggestion = SuggestionState::Pending(tag);
        self.send(
            Request::RequestSuggestion {
                key: key.clone(),
                run_id: finished.run_id,
                request_id,
            },
            Reply::Suggestion(key, finished.run_id, request_id),
        );
    }

    pub(crate) fn apply_suggestion_reply(
        &mut self,
        key: SessionKey,
        run_id: i64,
        request_id: u64,
        result: Result<Frame, crate::app::ReplyError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let expected = SuggestionTag {
            key: key.clone(),
            run_id,
            request_id,
        };
        if !matches!(&self.suggestion, SuggestionState::Pending(tag) if *tag == expected) {
            return;
        }
        if self.selected.as_ref() != Some(&key)
            || !self.suggestion_local_eligible(&key, run_id, window, cx)
        {
            self.suggestion = SuggestionState::Idle;
            return;
        }
        match result {
            Ok(Frame::Suggestion {
                key: reply_key,
                run_id: reply_run,
                request_id: reply_req,
                text: Some(text),
            }) if reply_key == key && reply_run == run_id && reply_req == request_id => {
                if let Some(clean) = optimal_core::agent::suggestion::sanitize_and_validate(
                    &text,
                    false,
                    Some(&optimal_core::model::FinishReason::Stop),
                ) {
                    self.suggestion = SuggestionState::Visible {
                        tag: expected,
                        text: SharedString::from(clean),
                    };
                    self.fields.prompt.update(cx, |input, cx| {
                        input.set_placeholder("", window, cx);
                    });
                    cx.notify();
                } else {
                    self.suggestion = SuggestionState::Idle;
                }
            }
            _ => {
                self.suggestion = SuggestionState::Idle;
            }
        }
    }

    pub(crate) fn clear_suggestion(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let previous = std::mem::take(&mut self.suggestion);
        match previous {
            SuggestionState::Pending(tag) => {
                self.send(
                    Request::CancelSuggestion {
                        key: tag.key,
                        run_id: tag.run_id,
                        request_id: tag.request_id,
                    },
                    Reply::CancelSuggestion,
                );
            }
            SuggestionState::Visible { .. } => {
                self.fields.prompt.update(cx, |input, cx| {
                    input.set_placeholder(DEFAULT_PROMPT_PLACEHOLDER, window, cx);
                });
                cx.notify();
            }
            SuggestionState::Idle => {}
        }
    }

    pub(crate) fn clear_suggestion_without_window(&mut self, cx: &mut Context<Self>) {
        let previous = std::mem::take(&mut self.suggestion);
        match previous {
            SuggestionState::Pending(tag) => {
                self.send(
                    Request::CancelSuggestion {
                        key: tag.key,
                        run_id: tag.run_id,
                        request_id: tag.request_id,
                    },
                    Reply::CancelSuggestion,
                );
            }
            SuggestionState::Visible { .. } => {
                self.suggestion_placeholder_dirty = true;
                cx.notify();
            }
            SuggestionState::Idle => {}
        }
    }

    pub(crate) fn sync_suggestion_placeholder(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.suggestion_placeholder_dirty {
            return;
        }
        self.suggestion_placeholder_dirty = false;
        if self.suggestion.visible_text().is_none() {
            self.fields.prompt.update(cx, |input, cx| {
                input.set_placeholder(DEFAULT_PROMPT_PLACEHOLDER, window, cx);
            });
        }
    }

    pub(crate) fn accept_suggestion(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let SuggestionState::Visible { tag, text } = &self.suggestion else {
            return false;
        };
        if self.selected.as_ref() != Some(&tag.key)
            || !self.suggestion_local_eligible(&tag.key, tag.run_id, window, cx)
        {
            self.clear_suggestion(window, cx);
            return false;
        }
        let accepted = text.clone();
        self.suggestion = SuggestionState::Idle;
        self.suggestion_placeholder_dirty = false;
        self.fields.prompt.update(cx, |input, cx| {
            input.set_placeholder(DEFAULT_PROMPT_PLACEHOLDER, window, cx);
            input.insert(accepted.clone(), window, cx);
        });
        self.prompt_changed(accepted.as_ref(), cx);
        cx.notify();
        true
    }

    pub(crate) fn dismiss_suggestion(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(tag) = self.suggestion.tag().cloned() else {
            return false;
        };
        self.suggestion_dismissed_run = Some((tag.key, tag.run_id));
        self.clear_suggestion(window, cx);
        true
    }

    pub(crate) fn toggle_next_prompt_suggestions(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.composer_preferences.next_prompt_suggestions =
            !self.composer_preferences.next_prompt_suggestions;
        self.preference_writer
            .send_replace(self.composer_preferences.clone());
        if !self.composer_preferences.next_prompt_suggestions {
            self.clear_suggestion(window, cx);
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> SessionKey {
        SessionKey {
            session: "s1".into(),
            branch: "main".into(),
        }
    }

    fn base_eligibility<'a>(key: &'a SessionKey) -> LocalEligibility<'a> {
        LocalEligibility {
            enabled: true,
            window_active: true,
            key,
            run_id: 7,
            activity_active: false,
            prompt_locked: false,
            draft_has_text: false,
            attachments_empty: true,
            slash_menu_open: false,
            attachment_menu_open: false,
            has_pending_approval: false,
            has_pending_questions: false,
            has_awaiting_plan: false,
            has_pending_prompt: false,
            single_slot_local: false,
            dismissed_run: None,
        }
    }

    #[test]
    fn eligibility_requires_every_local_condition() {
        let k = key();
        assert!(local_eligibility(base_eligibility(&k)));

        let dismissed = (k.clone(), 7);
        let other_run = (k.clone(), 6);
        assert!(local_eligibility(LocalEligibility {
            dismissed_run: Some(&other_run),
            ..base_eligibility(&k)
        }));
        assert!(!local_eligibility(LocalEligibility {
            dismissed_run: Some(&dismissed),
            ..base_eligibility(&k)
        }));
        assert!(!local_eligibility(LocalEligibility {
            enabled: false,
            ..base_eligibility(&k)
        }));
        assert!(!local_eligibility(LocalEligibility {
            window_active: false,
            ..base_eligibility(&k)
        }));
        assert!(!local_eligibility(LocalEligibility {
            activity_active: true,
            ..base_eligibility(&k)
        }));
        assert!(!local_eligibility(LocalEligibility {
            prompt_locked: true,
            ..base_eligibility(&k)
        }));
        assert!(!local_eligibility(LocalEligibility {
            draft_has_text: true,
            ..base_eligibility(&k)
        }));
        assert!(!local_eligibility(LocalEligibility {
            attachments_empty: false,
            ..base_eligibility(&k)
        }));
        assert!(!local_eligibility(LocalEligibility {
            slash_menu_open: true,
            ..base_eligibility(&k)
        }));
        assert!(!local_eligibility(LocalEligibility {
            attachment_menu_open: true,
            ..base_eligibility(&k)
        }));
        assert!(!local_eligibility(LocalEligibility {
            has_pending_approval: true,
            ..base_eligibility(&k)
        }));
        assert!(!local_eligibility(LocalEligibility {
            has_pending_questions: true,
            ..base_eligibility(&k)
        }));
        assert!(!local_eligibility(LocalEligibility {
            has_awaiting_plan: true,
            ..base_eligibility(&k)
        }));
        assert!(!local_eligibility(LocalEligibility {
            has_pending_prompt: true,
            ..base_eligibility(&k)
        }));
        assert!(!local_eligibility(LocalEligibility {
            single_slot_local: true,
            ..base_eligibility(&k)
        }));
    }
}
