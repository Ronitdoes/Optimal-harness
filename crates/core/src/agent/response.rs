use super::RunEvent;
use crate::model::{
    Content, FinishReason, Message, MessageMetadata, ModelError, ModelEvent, Role, TokenUsage,
    ToolCall,
};
use serde_json::Value;
use std::{collections::BTreeMap, mem};

pub(super) struct Response {
    started: bool,
    metadata: MessageMetadata,
    text: String,
    reasoning: String,
    thinking_since: Option<tokio::time::Instant>,
    calls: BTreeMap<u32, ToolCall>,
    plan_call_index: Option<u32>,
    plan_title_emitted: Option<String>,
}

impl Response {
    pub(super) fn new(provider: &str, model: &str) -> Self {
        Self {
            started: false,
            metadata: MessageMetadata {
                provider: Some(provider.into()),
                model: Some(model.into()),
                ..Default::default()
            },
            text: String::new(),
            reasoning: String::new(),
            thinking_since: None,
            calls: BTreeMap::new(),
            plan_call_index: None,
            plan_title_emitted: None,
        }
    }

    pub(super) fn apply(
        &mut self,
        event: ModelEvent,
        mut preview: impl FnMut(RunEvent<'_>),
    ) -> Result<(), ModelError> {
        if let ModelEvent::Started { request_id } = event {
            if mem::replace(&mut self.started, true) {
                return Err(ModelError::Protocol("duplicate message start"));
            }
            self.metadata.request_id = request_id;
            return Ok(());
        }
        if !self.started {
            if matches!(
                event,
                ModelEvent::ToolCallStarted { .. } | ModelEvent::ToolArgumentsDelta { .. }
            ) {
                return Err(ModelError::InvalidToolCall(
                    "tool event before message start",
                ));
            }
            return Err(ModelError::Protocol("event before message start"));
        }
        if matches!(
            event,
            ModelEvent::TextDelta(_) | ModelEvent::ToolCallStarted { .. }
        ) {
            self.finish_thinking();
        }
        match event {
            ModelEvent::Started { .. } | ModelEvent::RequestAttempted => unreachable!(),
            ModelEvent::TextDelta(text) => {
                self.text.push_str(&text);
                preview(RunEvent::TextDelta(&text));
            }
            ModelEvent::ReasoningDelta(text) => {
                self.thinking_since
                    .get_or_insert_with(tokio::time::Instant::now);
                self.reasoning.push_str(&text);
                preview(RunEvent::ReasoningDelta(&text));
            }
            ModelEvent::ToolCallStarted { index, id, name } => {
                if id.trim().is_empty() || name.trim().is_empty() || self.calls.contains_key(&index)
                {
                    return Err(ModelError::InvalidToolCall(
                        "invalid or duplicate tool start",
                    ));
                }
                let is_plan = name == crate::planning::SUBMIT_PLAN_TOOL;
                self.calls.insert(
                    index,
                    ToolCall {
                        id,
                        name,
                        arguments: String::new(),
                    },
                );
                if is_plan {
                    self.plan_call_index = Some(index);
                    self.plan_title_emitted = None;
                    preview(RunEvent::PlanDrafting { title: None });
                }
            }
            ModelEvent::ToolArgumentsDelta { index, delta } => {
                let call = self
                    .calls
                    .get_mut(&index)
                    .ok_or(ModelError::InvalidToolCall("arguments before tool start"))?;
                call.arguments.push_str(&delta);
                if self.plan_call_index == Some(index)
                    && let Some(title) =
                        crate::planning::extract_streaming_plan_title(&call.arguments)
                    && self.plan_title_emitted.as_ref() != Some(&title)
                {
                    self.plan_title_emitted = Some(title.clone());
                    preview(RunEvent::PlanDrafting {
                        title: Some(&title),
                    });
                }
            }
            ModelEvent::ContinuationDelta(data) => {
                let Value::Array(mut details) = data else {
                    return Err(ModelError::Protocol("invalid continuation delta"));
                };
                let accumulated = self
                    .metadata
                    .continuation
                    .get_or_insert_with(|| Value::Array(vec![]))
                    .as_array_mut()
                    .expect("continuation is accumulated as an array");
                accumulated.append(&mut details);
            }
            ModelEvent::UsageUpdated(usage) => self.metadata.usage = Some(usage),
        }
        Ok(())
    }

    fn finish_thinking(&mut self) {
        if let Some(start) = self.thinking_since.take() {
            self.metadata.thinking_ms = Some(
                self.metadata
                    .thinking_ms
                    .unwrap_or_default()
                    .saturating_add(start.elapsed().as_millis() as u64),
            );
        }
    }

    pub(super) fn into_message(mut self, reason: FinishReason) -> Result<Message, ModelError> {
        self.finish_thinking();
        if !self.started {
            return Err(ModelError::Protocol(
                "response completed before message start",
            ));
        }
        match reason {
            FinishReason::ToolCalls if self.calls.is_empty() => {
                return Err(ModelError::InvalidToolCall(
                    "response indicated tool calls but contained none",
                ));
            }
            FinishReason::Stop if !self.calls.is_empty() => {
                return Err(ModelError::InvalidToolCall(
                    "text finish contained tool calls. Use a tool-call finish or answer with text alone",
                ));
            }
            FinishReason::Length if !self.calls.is_empty() => {
                return Err(ModelError::InvalidToolCall(
                    "output limit cut off the tool batch. Split the work into smaller calls",
                ));
            }
            _ => {}
        }
        let mut content = Vec::new();
        if !self.text.is_empty() {
            content.push(Content::Text { text: self.text });
        }
        if !self.reasoning.is_empty() {
            content.push(Content::Reasoning {
                text: self.reasoning,
            });
        }
        content.extend(self.calls.into_values().map(Content::ToolCall));
        self.metadata.finish_reason = Some(reason);
        Ok(Message {
            role: Role::Assistant,
            content,
            metadata: self.metadata,
        })
    }

    pub(super) fn usage(&self) -> Option<TokenUsage> {
        self.metadata.usage.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test(start_paused = true)]
    async fn thinking_time_excludes_answer_streaming() {
        let mut response = Response::new("fixture", "model");
        response
            .apply(ModelEvent::Started { request_id: None }, |_| {})
            .unwrap();
        response
            .apply(ModelEvent::ReasoningDelta("checking".into()), |_| {})
            .unwrap();
        tokio::time::advance(std::time::Duration::from_millis(1234)).await;
        response
            .apply(ModelEvent::TextDelta("answer".into()), |_| {})
            .unwrap();
        tokio::time::advance(std::time::Duration::from_secs(5)).await;
        let message = response.into_message(FinishReason::Stop).unwrap();
        assert_eq!(message.metadata.thinking_ms, Some(1234));
    }
}
