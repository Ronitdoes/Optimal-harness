use super::*;

struct ThinkingBlock {
    block: Value,
    thinking: String,
    signature: String,
}

#[derive(Default)]
pub(super) struct NativeStream {
    started: bool,
    terminal: bool,
    reason: Option<FinishReason>,
    tools: bool,
    prompt_tokens: u64,
    cached_input_tokens: Option<u64>,
    cache_creation_tokens: Option<u64>,
    thinking: std::collections::BTreeMap<u32, ThinkingBlock>,
}

pub(super) fn anthropic_input_tokens(usage: &Value) -> Option<u64> {
    let base = usage["input_tokens"].as_u64();
    let cache_creation = usage["cache_creation_input_tokens"].as_u64();
    let cache_read = usage["cache_read_input_tokens"].as_u64();
    if base.is_none() && cache_creation.is_none() && cache_read.is_none() {
        return None;
    }
    Some(
        base.unwrap_or(0)
            .saturating_add(cache_creation.unwrap_or(0))
            .saturating_add(cache_read.unwrap_or(0)),
    )
}

fn anthropic_cache_tokens(usage: &Value) -> (Option<u64>, Option<u64>) {
    (
        usage["cache_read_input_tokens"].as_u64(),
        usage["cache_creation_input_tokens"].as_u64(),
    )
}

impl NativeStream {
    pub(super) fn push(
        &mut self,
        format: Format,
        data: &str,
        emit: &mut ModelSink<'_>,
    ) -> Result<(), ModelError> {
        if self.terminal {
            if matches!(format, Format::Responses) && data.trim() == "[DONE]" {
                return Ok(());
            }
            return Err(ModelError::Protocol("data after the terminal event"));
        }
        let event: Value = serde_json::from_str(data)
            .map_err(|_| ModelError::Protocol("malformed stream event"))?;
        let kind = event["type"]
            .as_str()
            .ok_or(ModelError::Protocol("missing stream event type"))?;
        if matches!(kind, "error" | "response.failed") {
            if codec::parse_error(event.get("response").unwrap_or(&event))
                .is_some_and(|error| error.context_overflow())
            {
                return Err(ModelError::ContextOverflow);
            }
            let code = codec::provider_error_code(&event["code"])
                .or_else(|| codec::provider_error_code(&event["error"]["code"]))
                .or_else(|| codec::provider_error_code(&event["error"]["type"]))
                .or_else(|| codec::provider_error_code(&event["response"]["error"]["code"]));
            return Err(ModelError::Provider { code });
        }
        let index = |value: &Value| {
            value
                .as_u64()
                .and_then(|n| n.try_into().ok())
                .ok_or(ModelError::Protocol("invalid content block index"))
        };
        let tool_index = |value: &Value| {
            index(value).map_err(|_| ModelError::InvalidToolCall("invalid tool index"))
        };
        match (format, kind) {
            (Format::Responses, "response.created") => {
                self.start(&event["response"]["id"], emit)?
            }
            (Format::Messages, "message_start") => {
                self.start(&event["message"]["id"], emit)?;
                let usage = &event["message"]["usage"];
                self.prompt_tokens = anthropic_input_tokens(usage).unwrap_or(0);
                let (cached, created) = anthropic_cache_tokens(usage);
                let (cached, created) = (
                    cached.or_else(|| codec::extract_cache_tokens(usage, self.prompt_tokens).0),
                    created.or_else(|| codec::extract_cache_tokens(usage, self.prompt_tokens).1),
                );
                if cached.is_some() {
                    self.cached_input_tokens = cached;
                }
                if created.is_some() {
                    self.cache_creation_tokens = created;
                }
            }
            (Format::Responses, "response.output_text.delta") => {
                text_event(&event["delta"], ModelEvent::TextDelta, emit)?
            }
            (Format::Responses, "response.reasoning_summary_text.delta") => {
                text_event(&event["delta"], ModelEvent::ReasoningDelta, emit)?
            }
            (Format::Responses, "response.output_item.added")
                if event["item"]["type"] == "function_call" =>
            {
                let item = &event["item"];
                self.tool(
                    tool_index(&event["output_index"])?,
                    &item["call_id"],
                    &item["name"],
                    emit,
                )?;
            }
            (Format::Responses, "response.function_call_arguments.delta") => {
                let index = tool_index(&event["output_index"])?;
                let delta = event["delta"]
                    .as_str()
                    .ok_or(ModelError::InvalidToolCall("invalid tool argument delta"))?;
                emit(ModelEvent::ToolArgumentsDelta {
                    index,
                    delta: delta.into(),
                })?;
            }
            (Format::Responses, "response.completed" | "response.incomplete") => {
                self.reason = Some(if kind == "response.incomplete" {
                    match event["response"]["incomplete_details"]["reason"].as_str() {
                        Some("max_output_tokens") => FinishReason::Length,
                        Some("content_filter") => FinishReason::ContentFilter,
                        _ => return Err(ModelError::Interrupted),
                    }
                } else if self.tools {
                    FinishReason::ToolCalls
                } else {
                    FinishReason::Stop
                });
                let usage = &event["response"]["usage"];
                self.prompt_tokens = usage["input_tokens"]
                    .as_u64()
                    .or_else(|| usage["prompt_tokens"].as_u64())
                    .unwrap_or(0);
                let (cached, created) = codec::extract_cache_tokens(usage, self.prompt_tokens);
                if cached.is_some() {
                    self.cached_input_tokens = cached;
                }
                if created.is_some() {
                    self.cache_creation_tokens = created;
                }
                if !usage.is_null() {
                    self.usage(usage, emit)?;
                }
                self.terminal = true;
            }
            (Format::Messages, "content_block_start") => {
                let block = &event["content_block"];
                if block["type"] == "tool_use" {
                    let index = tool_index(&event["index"])?;
                    self.tool(index, &block["id"], &block["name"], emit)?;
                    if block["input"]
                        .as_object()
                        .is_some_and(|input| !input.is_empty())
                    {
                        emit(ModelEvent::ToolArgumentsDelta {
                            index,
                            delta: block["input"].to_string(),
                        })?;
                    }
                } else if block["type"] == "text"
                    && block["text"].as_str().is_some_and(|text| !text.is_empty())
                {
                    text_event(&block["text"], ModelEvent::TextDelta, emit)?;
                } else if matches!(
                    block["type"].as_str(),
                    Some("thinking" | "redacted_thinking")
                ) {
                    let thinking = block["thinking"].as_str().unwrap_or_default().to_owned();
                    let signature = block["signature"].as_str().unwrap_or_default().to_owned();
                    self.thinking.insert(
                        index(&event["index"])?,
                        ThinkingBlock {
                            block: block.clone(),
                            thinking,
                            signature,
                        },
                    );
                }
            }
            (Format::Messages, "content_block_delta") => {
                let delta = &event["delta"];
                match delta["type"].as_str() {
                    Some("text_delta") => text_event(&delta["text"], ModelEvent::TextDelta, emit)?,
                    Some("thinking_delta" | "signature_delta") => {
                        let thinking = delta["type"] == "thinking_delta";
                        let field = if thinking { "thinking" } else { "signature" };
                        let value = delta[field]
                            .as_str()
                            .ok_or(ModelError::Protocol("invalid thinking delta"))?;
                        let block = self
                            .thinking
                            .get_mut(&index(&event["index"])?)
                            .ok_or(ModelError::Protocol("thinking delta without a block"))?;
                        if thinking {
                            block.thinking.push_str(value);
                            emit(ModelEvent::ReasoningDelta(value.into()))?;
                        } else {
                            block.signature.push_str(value);
                        }
                    }
                    Some("input_json_delta") => {
                        let index = tool_index(&event["index"])?;
                        let delta = delta["partial_json"]
                            .as_str()
                            .ok_or(ModelError::InvalidToolCall("invalid tool argument delta"))?;
                        emit(ModelEvent::ToolArgumentsDelta {
                            index,
                            delta: delta.into(),
                        })?;
                    }
                    _ => (),
                }
            }
            (Format::Messages, "content_block_stop") => {
                if let Some(mut entry) = self.thinking.remove(&index(&event["index"])?) {
                    if entry.block["type"] == "thinking" {
                        entry.block["thinking"] = json!(entry.thinking);
                        if !entry.signature.is_empty() || entry.block.get("signature").is_some() {
                            entry.block["signature"] = json!(entry.signature);
                        }
                    }
                    emit(ModelEvent::ContinuationDelta(json!([entry.block])))?;
                }
            }
            (Format::Messages, "message_delta") => {
                if let Some(reason) = event["delta"]["stop_reason"].as_str() {
                    self.reason = Some(match reason {
                        "end_turn" | "stop_sequence" => FinishReason::Stop,
                        "tool_use" => FinishReason::ToolCalls,
                        "max_tokens" | "model_context_window_exceeded" => FinishReason::Length,
                        "refusal" => FinishReason::ContentFilter,
                        other => FinishReason::Unknown(other.into()),
                    });
                }
                if let Some(input) = anthropic_input_tokens(&event["usage"]) {
                    self.prompt_tokens = input;
                }
                let (cached, created) = anthropic_cache_tokens(&event["usage"]);
                let (fallback_cached, fallback_created) =
                    codec::extract_cache_tokens(&event["usage"], self.prompt_tokens);
                if cached.or(fallback_cached).is_some() {
                    self.cached_input_tokens = cached.or(fallback_cached);
                }
                if created.or(fallback_created).is_some() {
                    self.cache_creation_tokens = created.or(fallback_created);
                }
                if !event["usage"].is_null() {
                    self.usage(&event["usage"], emit)?;
                }
            }
            (Format::Messages, "message_stop") => self.terminal = true,
            _ => (),
        }
        Ok(())
    }

    fn start(&mut self, id: &Value, emit: &mut ModelSink<'_>) -> Result<(), ModelError> {
        if std::mem::replace(&mut self.started, true) {
            return Err(ModelError::Protocol("duplicate stream start"));
        }
        emit(ModelEvent::Started {
            request_id: id.as_str().map(str::to_owned),
        })
    }

    fn tool(
        &mut self,
        index: u32,
        id: &Value,
        name: &Value,
        emit: &mut ModelSink<'_>,
    ) -> Result<(), ModelError> {
        let id = id
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or(ModelError::InvalidToolCall("missing tool call ID"))?;
        let name = name
            .as_str()
            .filter(|name| !name.is_empty())
            .ok_or(ModelError::InvalidToolCall("missing tool name"))?;
        self.tools = true;
        emit(ModelEvent::ToolCallStarted {
            index,
            id: id.into(),
            name: name.into(),
        })
    }

    fn usage(&self, usage: &Value, emit: &mut ModelSink<'_>) -> Result<(), ModelError> {
        let completion_tokens = usage["output_tokens"]
            .as_u64()
            .or_else(|| usage["completion_tokens"].as_u64())
            .unwrap_or(0);
        emit(ModelEvent::UsageUpdated(TokenUsage {
            prompt_tokens: self.prompt_tokens,
            completion_tokens,
            total_tokens: self.prompt_tokens.saturating_add(completion_tokens),
            cached_input_tokens: self.cached_input_tokens,
            cache_creation_tokens: self.cache_creation_tokens,
            cost: None,
        }))
    }

    pub(super) fn finish(self) -> Result<FinishReason, ModelError> {
        if !self.started || !self.terminal || !self.thinking.is_empty() {
            return Err(ModelError::Interrupted);
        }
        self.reason.ok_or(ModelError::Interrupted)
    }
}

pub(super) fn text_event(
    value: &Value,
    event: impl FnOnce(String) -> ModelEvent,
    emit: &mut ModelSink<'_>,
) -> Result<(), ModelError> {
    emit(event(
        value
            .as_str()
            .ok_or(ModelError::Protocol("invalid stream delta"))?
            .into(),
    ))
}

#[test]
fn messages_preserve_usage_at_context_cutoff_and_classify_overflow() {
    let mut stream = NativeStream::default();
    let mut usage = Vec::new();
    for event in [
        r#"{"type":"message_start","message":{"id":"fixture"}}"#,
        r#"{"type":"message_delta","usage":{"output_tokens":8}}"#,
        r#"{"type":"message_delta","delta":{"stop_reason":"model_context_window_exceeded"},"usage":null}"#,
        r#"{"type":"message_stop"}"#,
    ] {
        stream
            .push(Format::Messages, event, &mut |event| {
                if let ModelEvent::UsageUpdated(value) = event {
                    usage.push(value.completion_tokens);
                }
                Ok(())
            })
            .unwrap();
    }
    assert_eq!(usage, [8]);
    assert_eq!(stream.finish().unwrap(), FinishReason::Length);
    let mut failed = NativeStream::default();
    assert_eq!(failed.push(Format::Messages,r#"{"type":"error","error":{"message":"input length and max_tokens exceed context limit"}}"#,&mut |_|Ok(())),Err(ModelError::ContextOverflow));
}
