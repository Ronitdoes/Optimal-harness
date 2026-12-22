use optimal_core::model::{
    Content, FinishReason, ModelError, ModelEvent, ModelRequest, ModelSink, ReasoningEffort,
    ReasoningSetting, Role, TokenUsage,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicU64, Ordering},
};

pub(super) fn encode(request: &ModelRequest<'_>) -> Result<Value, ModelError> {
    let mut contents = Vec::<Value>::new();
    let mut system = Vec::new();
    let mut call_names = BTreeMap::new();
    for message in request.messages {
        let role = if message.role == Role::Assistant {
            "model"
        } else {
            "user"
        };
        let signed_calls = message
            .metadata
            .continuation
            .as_ref()
            .and_then(Value::as_array)
            .filter(|_| {
                message.metadata.provider.as_deref() == Some("google")
                    && message.metadata.model.as_deref() == Some(request.model)
            });
        let mut parts = Vec::new();
        for part in &message.content {
            match part {
                Content::Text { text } => parts.push(json!({"text":text})),
                Content::Image { url } => {
                    let (kind, data) = url
                        .strip_prefix("data:")
                        .and_then(|url| url.split_once(";base64,"))
                        .ok_or(ModelError::Request(
                            "Gemini image inputs require an inline data URL",
                        ))?;
                    parts.push(json!({"inlineData":{"mimeType":kind,"data":data}}));
                }
                Content::ToolCall(call) => {
                    call_names.insert(call.id.as_str(), call.name.as_str());
                    let args = super::parse_tool_input(&call.arguments);
                    let mut part = json!({"functionCall":{"name":call.name,"args":args}});
                    if let Some(signature) = signed_calls
                        .into_iter()
                        .flatten()
                        .find(|part| part["id"] == call.id)
                        .and_then(|part| part["thought_signature"].as_str())
                    {
                        part["thoughtSignature"] = json!(signature);
                    }
                    parts.push(part);
                }
                Content::ToolResult { call_id, result } => {
                    let name = call_names
                        .get(call_id.as_str())
                        .ok_or(ModelError::Request("missing call for Gemini tool result"))?;
                    parts.push(
                        json!({"functionResponse":{"name":name,"response":{"result":result}}}),
                    );
                }
                Content::Reasoning { .. } => (),
            }
        }
        if matches!(message.role, Role::System | Role::Developer) {
            system.extend(parts);
        } else if !parts.is_empty() {
            if let Some(last) = contents.last_mut().filter(|item| item["role"] == role) {
                last["parts"].as_array_mut().unwrap().extend(parts);
            } else {
                contents.push(json!({"role":role,"parts":parts}));
            }
        }
    }
    let mut body = json!({"contents":contents});
    if !system.is_empty() {
        body["systemInstruction"] = json!({"parts":system});
    }
    if let Some(limit) = request.max_output_tokens {
        body["generationConfig"]["maxOutputTokens"] = json!(limit);
    }
    let thinking = match request.reasoning {
        ReasoningSetting::Auto => None,
        ReasoningSetting::On => Some(json!({"includeThoughts":true})),
        ReasoningSetting::Off => Some(if request.model.starts_with("gemini-3") {
            json!({"thinkingLevel":"MINIMAL","includeThoughts":false})
        } else {
            json!({"thinkingBudget":0})
        }),
        ReasoningSetting::Effort(effort) => {
            let level = match effort {
                ReasoningEffort::Minimal => "MINIMAL",
                ReasoningEffort::Low => "LOW",
                ReasoningEffort::Medium => "MEDIUM",
                ReasoningEffort::High | ReasoningEffort::Xhigh | ReasoningEffort::Max => "HIGH",
            };
            Some(json!({"thinkingLevel":level,"includeThoughts":true}))
        }
    };
    if let Some(thinking) = thinking {
        body["generationConfig"]["thinkingConfig"] = thinking;
    }
    if !request.tools.is_empty() {
        body["tools"] = json!([{"functionDeclarations":request.tools.iter().map(|tool| {
            json!({"name":tool.name,"description":tool.description,"parametersJsonSchema":tool.shared_schema().as_ref()})
        }).collect::<Vec<_>>()}]);
        if let Some(optimal_core::model::ToolChoice::None) = request.tool_choice {
            body["toolConfig"] = json!({"functionCallingConfig":{"mode":"NONE"}});
        }
    }
    Ok(body)
}

#[derive(Default)]
pub(super) struct Stream {
    response: Option<String>,
    started: bool,
    finish: Option<FinishReason>,
    tools: u32,
    usage: Option<TokenUsage>,
}

impl Stream {
    pub(super) fn push(&mut self, data: &str, emit: &mut ModelSink<'_>) -> Result<(), ModelError> {
        let frame: Value = serde_json::from_str(data)
            .map_err(|_| ModelError::Protocol("malformed Gemini event"))?;
        if !frame["error"].is_null() {
            return Err(crate::codec::parse_error(&frame)
                .map_or(ModelError::Provider { code: None }, |error| {
                    error.into_error()
                }));
        }
        let id = frame["responseId"].as_str().filter(|id| !id.is_empty());
        if self.started && self.response.is_none() {
            self.response = id.map(str::to_owned);
        }
        if let Some(previous) = &self.response
            && id.is_some_and(|id| id != previous)
        {
            return Err(ModelError::Protocol(
                "Gemini response ID changed during streaming",
            ));
        }
        if !self.started {
            self.started = true;
            self.response = id.map(str::to_owned);
            emit(ModelEvent::Started {
                request_id: self.response.clone(),
            })?;
        }
        let mut blocked = false;
        if frame["promptFeedback"]["blockReason"].is_string() {
            self.finish = Some(FinishReason::ContentFilter);
            blocked = true;
        }
        if !blocked && let Some(candidates) = frame["candidates"].as_array() {
            if candidates.len() > 1 {
                return Err(ModelError::Protocol("multiple Gemini candidates"));
            }
            if let Some(candidate) = candidates.first() {
                self.candidate(candidate, emit)?;
            }
        }
        if let Some(usage) = frame["usageMetadata"].as_object() {
            let tokens = |key| usage.get(key).and_then(Value::as_u64).unwrap_or(0);
            let prompt_tokens = tokens("promptTokenCount");
            let completion_tokens =
                tokens("candidatesTokenCount").saturating_add(tokens("thoughtsTokenCount"));
            let (cached, created) =
                crate::codec::extract_cache_tokens(&frame["usageMetadata"], prompt_tokens);
            let prev_cached = self.usage.as_ref().and_then(|u| u.cached_input_tokens);
            let prev_created = self.usage.as_ref().and_then(|u| u.cache_creation_tokens);
            let total_tokens =
                tokens("totalTokenCount").max(prompt_tokens.saturating_add(completion_tokens));
            self.usage = Some(TokenUsage {
                prompt_tokens,
                completion_tokens,
                total_tokens,
                cached_input_tokens: cached.or(prev_cached),
                cache_creation_tokens: created.or(prev_created),
                cost: None,
            });
        }
        Ok(())
    }

    fn candidate(&mut self, candidate: &Value, emit: &mut ModelSink<'_>) -> Result<(), ModelError> {
        if self.finish.is_some() {
            if candidate.as_object().is_some_and(|fields| {
                fields.is_empty() || (fields.len() == 1 && candidate["index"] == 0)
            }) {
                return Ok(());
            }
            return Err(ModelError::Protocol("Gemini candidate after termination"));
        }
        for part in candidate["content"]["parts"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if let Some(text) = part["text"].as_str().filter(|text| !text.is_empty()) {
                emit(if part["thought"] == true {
                    ModelEvent::ReasoningDelta(text.into())
                } else {
                    ModelEvent::TextDelta(text.into())
                })?;
            }
            if let Some(call) = part["functionCall"].as_object() {
                static NEXT_ID: AtomicU64 = AtomicU64::new(0);
                let name = call
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or(ModelError::InvalidToolCall("missing Gemini tool name"))?;
                let id = call
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        format!(
                            "gemini-{}-{}",
                            uuid_prefix(),
                            NEXT_ID.fetch_add(1, Ordering::Relaxed)
                        )
                    });
                let index = self.tools;
                self.tools += 1;
                emit(ModelEvent::ToolCallStarted {
                    index,
                    id: id.clone(),
                    name: name.into(),
                })?;
                let args = call.get("args").cloned().unwrap_or_else(|| json!({}));
                emit(ModelEvent::ToolArgumentsDelta {
                    index,
                    delta: args.to_string(),
                })?;
                if let Some(signature) = part["thoughtSignature"].as_str() {
                    emit(ModelEvent::ContinuationDelta(
                        json!([{"id":id,"thought_signature":signature}]),
                    ))?;
                }
            }
        }
        if let Some(reason) = candidate["finishReason"]
            .as_str()
            .filter(|reason| *reason != "FINISH_REASON_UNSPECIFIED")
        {
            self.finish = Some(match reason {
                "STOP" if self.tools > 0 => FinishReason::ToolCalls,
                "STOP" => FinishReason::Stop,
                "MAX_TOKENS" => FinishReason::Length,
                "SAFETY" | "RECITATION" | "BLOCKLIST" | "PROHIBITED_CONTENT" | "SPII" => {
                    FinishReason::ContentFilter
                }
                "MALFORMED_FUNCTION_CALL" | "UNEXPECTED_TOOL_CALL" => {
                    return Err(ModelError::InvalidToolCall("invalid Gemini tool call"));
                }
                other => FinishReason::Unknown(other.into()),
            });
        }
        Ok(())
    }

    pub(super) fn finish(self, emit: &mut ModelSink<'_>) -> Result<FinishReason, ModelError> {
        let finish = self.finish.ok_or(ModelError::Interrupted)?;
        if let Some(usage) = self.usage {
            emit(ModelEvent::UsageUpdated(usage))?;
        }
        Ok(finish)
    }
}

fn uuid_prefix() -> u128 {
    static PREFIX: std::sync::LazyLock<u128> = std::sync::LazyLock::new(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    });
    *PREFIX
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_metadata_does_not_allow_a_second_payload() {
        let mut stream = Stream::default();
        let mut sink = |_| Ok(());
        stream
            .push(
                r#"{"error":null,"responseId":"","candidates":[{"finishReason":"STOP"}]}"#,
                &mut sink,
            )
            .unwrap();
        stream
            .push(r#"{"responseId":"valid","candidates":[{}]}"#, &mut sink)
            .unwrap();
        assert!(stream.push(r#"{"responseId":"other"}"#, &mut sink).is_err());
        assert!(
            stream
                .push(
                    r#"{"candidates":[{"content":{"parts":[{"text":"late"}]}}]}"#,
                    &mut sink
                )
                .is_err()
        );
        assert_eq!(
            stream.push(
                r#"{"error":{"message":"input token count exceeds the model limit"}}"#,
                &mut sink
            ),
            Err(ModelError::ContextOverflow)
        );
    }

    #[test]
    fn prompt_feedback_block_with_candidates_yields_content_filter() {
        let mut stream = Stream::default();
        let mut sink = |_| Ok(());
        stream
            .push(
                r#"{"responseId":"g1","promptFeedback":{"blockReason":"SAFETY"},"candidates":[{"content":{"parts":[]}}]}"#,
                &mut sink,
            )
            .unwrap();
        assert_eq!(
            stream.finish(&mut sink).unwrap(),
            FinishReason::ContentFilter
        );
    }

    #[test]
    fn gemini_preserves_cached_content_tokens_across_usage_frames() {
        let mut stream = Stream::default();
        let mut usage = None;
        let mut sink = |event| {
            if let ModelEvent::UsageUpdated(u) = event {
                usage = Some(u);
            }
            Ok(())
        };
        stream
            .push(
                r#"{"responseId":"g2","candidates":[{"content":{"parts":[{"text":"hi"}]}}],"usageMetadata":{"promptTokenCount":15000,"candidatesTokenCount":10,"cachedContentTokenCount":12000}}"#,
                &mut sink,
            )
            .unwrap();
        stream
            .push(
                r#"{"responseId":"g2","candidates":[{"finishReason":"STOP","content":{"parts":[{"text":"!"}]}}],"usageMetadata":{"promptTokenCount":15000,"candidatesTokenCount":25,"thoughtsTokenCount":15}}"#,
                &mut sink,
            )
            .unwrap();
        assert_eq!(stream.finish(&mut sink).unwrap(), FinishReason::Stop);
        let u = usage.unwrap();
        assert_eq!(u.prompt_tokens, 15_000);
        assert_eq!(u.completion_tokens, 40);
        assert_eq!(u.total_tokens, 15_040);
        assert_eq!(u.cached_input_tokens, Some(12_000));
    }
}
