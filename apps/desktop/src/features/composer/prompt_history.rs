use super::*;
use optimal_core::model::Content;
use optimal_runtime::protocol::desktop::TranscriptItem;

fn prompt_text(item: &TranscriptItem) -> Option<String> {
    if item.message.metadata.hidden || !item.message.is_user_prompt() {
        return None;
    }
    let mut parts = Vec::new();
    for block in &item.message.content {
        if let Content::Text { text } = block
            && !text.is_empty()
        {
            parts.push(text.as_str());
        }
    }
    (!parts.is_empty()).then(|| parts.join("\n"))
}

fn collect_prompt_history(
    items: &[TranscriptItem],
    local_prompts: &[TranscriptItem],
) -> Vec<String> {
    let mut history: Vec<String> = Vec::new();
    for item in items.iter().chain(local_prompts.iter()) {
        let Some(text) = prompt_text(item) else {
            continue;
        };
        if history.last() != Some(&text) {
            history.push(text);
        }
    }
    history
}

fn can_recall_older(text: &str, start: usize, end: usize) -> bool {
    start == end
        && text
            .get(..start)
            .is_some_and(|prefix| !prefix.contains('\n'))
}

fn can_recall_newer(text: &str, start: usize, end: usize, browsing: bool) -> bool {
    browsing && start == end && text.get(end..).is_some_and(|suffix| !suffix.contains('\n'))
}

fn step_history(
    history: &[String],
    index: &mut Option<usize>,
    draft: &mut Option<String>,
    current_text: &str,
    older: bool,
) -> Option<(String, usize)> {
    if history.is_empty() {
        return None;
    }
    if older {
        let next_index = match *index {
            None => {
                *draft = Some(current_text.to_owned());
                0
            }
            Some(current) => (current + 1).min(history.len() - 1),
        };
        if *index == Some(next_index) {
            return None;
        }
        *index = Some(next_index);
        let text = history[history.len() - 1 - next_index].clone();
        let cursor = if text.contains('\n') { 0 } else { text.len() };
        Some((text, cursor))
    } else {
        let current = (*index)?;
        if current == 0 {
            *index = None;
            let text = draft.take().unwrap_or_default();
            let cursor = text.len();
            Some((text, cursor))
        } else {
            let next_index = current - 1;
            *index = Some(next_index);
            let text = history[history.len() - 1 - next_index].clone();
            let cursor = text.len();
            Some((text, cursor))
        }
    }
}

impl Desktop {
    pub(crate) fn navigate_prompt_history(
        &mut self,
        key: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if key.modifiers.number_of_modifiers() != 0 {
            return false;
        }
        let older = match key.key.as_str() {
            "up" => true,
            "down" => false,
            _ => return false,
        };
        if self.prompt_locked()
            || self.has_pending_questions()
            || self.composer_model_popover_open
            || self.extension_picker.is_some()
            || self.slash_selection.is_some()
            || self.attachment_menu_open(window, cx)
        {
            return false;
        }
        let (focused, text, range) = {
            let prompt = self.fields.prompt.read(cx);
            (
                prompt.focus_handle(cx).is_focused(window),
                prompt.value().to_string(),
                prompt.selected_range(),
            )
        };
        if !focused {
            return false;
        }
        let browsing = self.prompt_history_index.is_some();
        let eligible = if older {
            can_recall_older(&text, range.start, range.end)
        } else {
            can_recall_newer(&text, range.start, range.end, browsing)
        };
        if !eligible {
            return false;
        }
        let history = collect_prompt_history(&self.transcript.items, &self.local_prompts);
        let Some((next, cursor)) = step_history(
            &history,
            &mut self.prompt_history_index,
            &mut self.prompt_history_draft,
            &text,
            older,
        ) else {
            return false;
        };
        self.clear_suggestion(window, cx);
        self.prompt_history_applied_text =
            self.prompt_history_index.is_some().then(|| next.clone());
        self.set_draft_with_cursor(next, cursor, window, cx);
        cx.stop_propagation();
        cx.notify();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use optimal_core::model::{Message, Role};

    fn item(id: i64, role: Role, text: &str, hidden: bool, subagent: bool) -> TranscriptItem {
        let mut message = Message::text(role, text);
        message.metadata.hidden = hidden;
        message.metadata.subagent = subagent;
        TranscriptItem {
            id,
            event_id: id,
            sequence: id,
            run_id: None,
            bytes: text.len(),
            message,
        }
    }

    #[test]
    fn collects_visible_prompts_and_deduplicates_consecutive() {
        let items = vec![
            item(1, Role::User, "first", false, false),
            item(2, Role::Assistant, "reply", false, false),
            item(3, Role::User, "first", false, false),
            item(4, Role::User, "internal", true, false),
            item(5, Role::User, "child", false, true),
            item(6, Role::User, "", false, false),
            item(7, Role::User, "second", false, false),
        ];
        let local = vec![
            item(-1, Role::User, "second", false, false),
            item(-2, Role::User, "third", false, false),
        ];
        assert_eq!(
            collect_prompt_history(&items, &local),
            vec!["first", "second", "third"]
        );
    }

    #[test]
    fn steps_history_stashes_draft_and_respects_multiline_caret() {
        let history = vec![
            "one".to_owned(),
            "two\nline2".to_owned(),
            "three".to_owned(),
        ];
        let mut index = None;
        let mut draft = None;

        assert!(can_recall_older("abc\ndef", 2, 2));
        assert!(!can_recall_older("abc\ndef", 5, 5));
        assert!(!can_recall_newer("abc", 3, 3, false));
        assert!(can_recall_newer("abc\ndef", 5, 5, true));
        assert!(!can_recall_newer("abc\ndef", 1, 1, true));

        assert_eq!(
            step_history(&history, &mut index, &mut draft, "wip", false),
            None
        );
        assert_eq!(
            step_history(&history, &mut index, &mut draft, "wip", true),
            Some(("three".to_owned(), 5))
        );
        assert_eq!(draft.as_deref(), Some("wip"));
        assert_eq!(
            step_history(&history, &mut index, &mut draft, "three", true),
            Some(("two\nline2".to_owned(), 0))
        );
        assert_eq!(
            step_history(&history, &mut index, &mut draft, "two\nline2", true),
            Some(("one".to_owned(), 3))
        );
        assert_eq!(
            step_history(&history, &mut index, &mut draft, "one", true),
            None
        );
        assert_eq!(
            step_history(&history, &mut index, &mut draft, "one", false),
            Some(("two\nline2".to_owned(), 9))
        );
        assert_eq!(
            step_history(&history, &mut index, &mut draft, "two\nline2", false),
            Some(("three".to_owned(), 5))
        );
        assert_eq!(
            step_history(&history, &mut index, &mut draft, "three", false),
            Some(("wip".to_owned(), 3))
        );
        assert_eq!(index, None);
        assert_eq!(draft, None);
    }
}
