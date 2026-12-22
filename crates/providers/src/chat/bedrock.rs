use optimal_core::model::{
    Content, FinishReason, ModelError, ModelEvent, ModelRequest, ModelSink, Role, TokenUsage,
};
use reqwest::Response;
use serde_json::{Value, json};

pub(super) fn encode(request: &ModelRequest<'_>) -> Result<Value, ModelError> {
    let mut system = Vec::new();
    let mut messages = Vec::<Value>::new();
    let mut has_tool_history = false;
    for message in request.messages {
        let mut parts = Vec::new();
        for content in &message.content {
            match content {
                Content::Text { text } => parts.push(json!({"text":text})),
                Content::ToolCall(call) => {
                    has_tool_history = true;
                    let input = super::parse_tool_input(&call.arguments);
                    parts.push(
                        json!({"toolUse":{"toolUseId":call.id,"name":call.name,"input":input}}),
                    );
                }
                Content::ToolResult { call_id, result } => {
                    has_tool_history = true;
                    parts.push(json!({
                        "toolResult":{"toolUseId":call_id,"content":[{"json":result}]}
                    }))
                }
                Content::Image { url } => {
                    let (kind, data) = url
                        .strip_prefix("data:image/")
                        .and_then(|url| url.split_once(";base64,"))
                        .ok_or(ModelError::Request(
                            "Bedrock images require an inline data URL",
                        ))?;
                    let format = match kind.to_ascii_lowercase().as_str() {
                        "png" => "png",
                        "jpeg" | "jpg" => "jpeg",
                        "gif" => "gif",
                        "webp" => "webp",
                        _ => {
                            return Err(ModelError::Request(
                                "Bedrock image format must be png, jpeg, gif, or webp",
                            ));
                        }
                    };
                    parts.push(json!({"image":{"format":format,"source":{"bytes":data}}}));
                }
                Content::Reasoning { .. } => (),
            }
        }
        if matches!(message.role, Role::System | Role::Developer) {
            system.extend(parts);
        } else if !parts.is_empty() {
            let role = if message.role == Role::Assistant {
                "assistant"
            } else {
                "user"
            };
            if let Some(previous) = messages.last_mut().filter(|item| item["role"] == role) {
                previous["content"].as_array_mut().unwrap().extend(parts);
            } else {
                messages.push(json!({"role":role,"content":parts}));
            }
        }
    }
    let mut body = json!({"messages":messages});
    if !system.is_empty() {
        body["system"] = json!(system);
    }
    if let Some(limit) = request.max_output_tokens {
        body["inferenceConfig"] = json!({"maxTokens":limit});
    }
    if !request.tools.is_empty() && (request.tool_choice.is_none() || has_tool_history) {
        body["toolConfig"] = json!({"tools":request.tools.iter().map(|tool| {
            json!({"toolSpec":{"name":tool.name,"description":tool.description,"inputSchema":{"json":tool.shared_schema().as_ref()}}})
        }).collect::<Vec<_>>()});
    }
    Ok(body)
}

pub(super) async fn stream(
    mut response: Response,
    emit: &mut ModelSink<'_>,
) -> Result<FinishReason, ModelError> {
    if !response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value.split(';').next().is_some_and(|mime| {
                mime.trim()
                    .eq_ignore_ascii_case("application/vnd.amazon.eventstream")
            })
        })
    {
        return Err(ModelError::Protocol("expected an AWS event stream"));
    }
    let id = response
        .headers()
        .get("x-amzn-requestid")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let mut decoder = Stream::default();
    let mut budget = crate::sse::StreamBudget::default();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| ModelError::Interrupted)?
    {
        budget.consume(chunk.len())?;
        let mut start = 0;
        while start < chunk.len() {
            let used = decoder.push(&chunk[start..], id.as_deref(), emit)?;
            start += used;
        }
    }
    decoder.finish()
}

const MAX_FRAME: usize = 16 * 1024 * 1024;

#[derive(Default)]
struct Stream {
    buffer: Vec<u8>,
    started: bool,
    reason: Option<FinishReason>,
    tools: bool,
}

impl Stream {
    fn push(
        &mut self,
        bytes: &[u8],
        request_id: Option<&str>,
        emit: &mut ModelSink<'_>,
    ) -> Result<usize, ModelError> {
        let mut consumed = 0;
        if self.buffer.len() < 12 {
            let needed = (12 - self.buffer.len()).min(bytes.len());
            self.buffer.extend_from_slice(&bytes[..needed]);
            consumed = needed;
            if self.buffer.len() < 12 {
                return Ok(consumed);
            }
        }
        let length = u32_at(&self.buffer, 0) as usize;
        let headers = u32_at(&self.buffer, 4) as usize;
        if !(16..=MAX_FRAME).contains(&length)
            || headers > length - 16
            || crc32fast::hash(&self.buffer[..8]) != u32_at(&self.buffer, 8)
        {
            return Err(ModelError::Protocol("invalid AWS event prelude"));
        }
        let more = (length - self.buffer.len()).min(bytes.len() - consumed);
        self.buffer
            .extend_from_slice(&bytes[consumed..consumed + more]);
        consumed += more;
        if self.buffer.len() == length {
            let frame = std::mem::take(&mut self.buffer);
            if crc32fast::hash(&frame[..length - 4]) != u32_at(&frame, length - 4) {
                return Err(ModelError::Protocol("invalid AWS event checksum"));
            }
            let kind = event_type(&frame[12..12 + headers]);
            let body = serde_json::from_slice(&frame[12 + headers..length - 4])
                .map_err(|_| ModelError::Protocol("malformed Bedrock stream event"))?;
            if matches!(kind, Err(ModelError::Provider { .. }))
                && crate::codec::parse_error(&body).is_some_and(|error| error.context_overflow())
            {
                return Err(ModelError::ContextOverflow);
            }
            self.event(kind?, body, request_id, emit)?;
        }
        Ok(consumed)
    }

    fn event(
        &mut self,
        kind: &str,
        body: Value,
        request_id: Option<&str>,
        emit: &mut ModelSink<'_>,
    ) -> Result<(), ModelError> {
        if self.reason.is_some() && kind != "metadata" {
            return Err(ModelError::Protocol("Bedrock event after finish"));
        }
        let index = || {
            body["contentBlockIndex"]
                .as_u64()
                .and_then(|n| n.try_into().ok())
                .ok_or(ModelError::InvalidToolCall("invalid Bedrock tool index"))
        };
        match kind {
            "messageStart" if !self.started => {
                self.started = true;
                emit(ModelEvent::Started {
                    request_id: request_id.map(str::to_owned),
                })?;
            }
            _ if !self.started => {
                return Err(ModelError::Protocol("missing Bedrock message start"));
            }
            "contentBlockStart" => {
                if let Some(tool) = body["start"]["toolUse"].as_object() {
                    let id = tool["toolUseId"]
                        .as_str()
                        .ok_or(ModelError::InvalidToolCall("missing Bedrock tool ID"))?;
                    let name = tool["name"]
                        .as_str()
                        .ok_or(ModelError::InvalidToolCall("missing Bedrock tool name"))?;
                    self.tools = true;
                    emit(ModelEvent::ToolCallStarted {
                        index: index()?,
                        id: id.into(),
                        name: name.into(),
                    })?;
                }
            }
            "contentBlockDelta" => {
                let delta = &body["delta"];
                if let Some(text) = delta["text"].as_str() {
                    emit(ModelEvent::TextDelta(text.into()))?;
                }
                if let Some(text) = delta["reasoningContent"]["text"].as_str() {
                    emit(ModelEvent::ReasoningDelta(text.into()))?;
                }
                if let Some(tool) = delta.get("toolUse") {
                    let args = tool["input"].as_str().ok_or(ModelError::InvalidToolCall(
                        "invalid Bedrock tool arguments",
                    ))?;
                    emit(ModelEvent::ToolArgumentsDelta {
                        index: index()?,
                        delta: args.into(),
                    })?;
                }
            }
            "messageStop" => {
                self.reason = Some(match body["stopReason"].as_str().unwrap_or_default() {
                    "end_turn" | "stop_sequence" if self.tools => FinishReason::ToolCalls,
                    "end_turn" | "stop_sequence" => FinishReason::Stop,
                    "tool_use" => FinishReason::ToolCalls,
                    "max_tokens" | "model_context_window_exceeded" => FinishReason::Length,
                    "guardrail_intervened" | "content_filtered" => FinishReason::ContentFilter,
                    "malformed_tool_use" => {
                        return Err(ModelError::InvalidToolCall("malformed Bedrock tool call"));
                    }
                    "malformed_model_output" => {
                        return Err(ModelError::Protocol("invalid Bedrock model output"));
                    }
                    reason => FinishReason::Unknown(reason.into()),
                });
            }
            "metadata" => {
                if let Some(usage) = body["usage"].as_object() {
                    let value = |key| usage.get(key).and_then(Value::as_u64).unwrap_or(0);
                    let (cached_input_tokens, cache_creation_tokens) =
                        crate::codec::extract_cache_tokens(&body["usage"], value("inputTokens"));
                    let prompt_tokens = value("inputTokens")
                        .saturating_add(cached_input_tokens.unwrap_or(0))
                        .saturating_add(cache_creation_tokens.unwrap_or(0));
                    let completion_tokens = value("outputTokens");
                    let total_tokens =
                        value("totalTokens").max(prompt_tokens.saturating_add(completion_tokens));
                    emit(ModelEvent::UsageUpdated(TokenUsage {
                        prompt_tokens,
                        completion_tokens,
                        total_tokens,
                        cached_input_tokens,
                        cache_creation_tokens,
                        cost: None,
                    }))?;
                }
            }
            "contentBlockStop" => (),
            _ => return Err(ModelError::Protocol("unsupported Bedrock stream event")),
        }
        Ok(())
    }

    fn finish(self) -> Result<FinishReason, ModelError> {
        if !self.buffer.is_empty() {
            return Err(ModelError::Interrupted);
        }
        self.reason.ok_or(ModelError::Interrupted)
    }
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn event_type(mut headers: &[u8]) -> Result<&str, ModelError> {
    let mut event = None;
    let mut is_exception = false;
    let mut exception_code = None;
    let invalid = || ModelError::Protocol("malformed AWS event header");
    while let Some((&len, rest)) = headers.split_first() {
        let (name, rest) = rest
            .split_at_checked(usize::from(len))
            .ok_or_else(invalid)?;
        let (&kind, rest) = rest.split_first().ok_or_else(invalid)?;
        if kind != 7 {
            return Err(invalid());
        }
        let (len, rest) = rest.split_at_checked(2).ok_or_else(invalid)?;
        let (value, rest) = rest
            .split_at_checked(u16::from_be_bytes(len.try_into().unwrap()).into())
            .ok_or_else(invalid)?;
        if name == b":message-type" && value != b"event" {
            is_exception = true;
        }
        if name == b":exception-type" {
            exception_code = match value {
                b"throttlingException" => Some(429),
                b"internalServerException" => Some(500),
                b"serviceUnavailableException" => Some(503),
                _ => None,
            };
        }
        if name == b":event-type" {
            event = Some(std::str::from_utf8(value).map_err(|_| invalid())?);
        }
        headers = rest;
    }
    if is_exception {
        return Err(ModelError::Provider {
            code: exception_code,
        });
    }
    event.ok_or_else(invalid)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(kind: &str, body: &[u8]) -> Vec<u8> {
        let name = b":event-type";
        let mut headers = vec![name.len() as u8];
        headers.extend(name);
        headers.push(7);
        headers.extend((kind.len() as u16).to_be_bytes());
        headers.extend(kind.as_bytes());
        let mut frame = Vec::new();
        frame.extend(((16 + headers.len() + body.len()) as u32).to_be_bytes());
        frame.extend((headers.len() as u32).to_be_bytes());
        frame.extend(crc32fast::hash(&frame).to_be_bytes());
        frame.extend(headers);
        frame.extend(body);
        frame.extend(crc32fast::hash(&frame).to_be_bytes());
        frame
    }

    #[test]
    fn fragmented_aws_frames_require_a_valid_checksum_and_message_stop() {
        let mut stream = Stream::default();
        let mut sink = |_| Ok(());
        let start = frame("messageStart", br#"{"role":"assistant"}"#);
        let stop = frame("messageStop", br#"{"stopReason":"end_turn"}"#);
        for chunk in [&start[..3], &start[3..], &stop] {
            assert_eq!(stream.push(chunk, None, &mut sink).unwrap(), chunk.len());
        }
        assert_eq!(stream.finish().unwrap(), FinishReason::Stop);

        let mut truncated = Stream::default();
        truncated.push(&start, None, &mut sink).unwrap();
        truncated
            .push(&stop[..stop.len() - 1], None, &mut sink)
            .unwrap();
        assert!(matches!(truncated.finish(), Err(ModelError::Interrupted)));
        let mut invalid = start;
        let last = invalid.len() - 1;
        invalid[last] ^= 1;
        assert!(matches!(
            Stream::default().push(&invalid, None, &mut sink),
            Err(ModelError::Protocol(_))
        ));
    }

    #[test]
    fn bedrock_metadata_sums_cache_read_and_write_into_prompt_tokens() {
        let mut stream = Stream::default();
        let mut usage = None;
        let mut sink = |event| {
            if let ModelEvent::UsageUpdated(u) = event {
                usage = Some(u);
            }
            Ok(())
        };
        let start = frame("messageStart", br#"{"role":"assistant"}"#);
        let stop = frame("messageStop", br#"{"stopReason":"end_turn"}"#);
        let meta = frame(
            "metadata",
            br#"{"usage":{"inputTokens":100,"outputTokens":200,"totalTokens":300,"cacheReadInputTokens":45000,"cacheWriteInputTokens":2000}}"#,
        );
        stream.push(&start, None, &mut sink).unwrap();
        stream.push(&stop, None, &mut sink).unwrap();
        stream.push(&meta, None, &mut sink).unwrap();
        assert_eq!(stream.finish().unwrap(), FinishReason::Stop);
        let u = usage.unwrap();
        assert_eq!(u.prompt_tokens, 47_100);
        assert_eq!(u.completion_tokens, 200);
        assert_eq!(u.total_tokens, 47_300);
        assert_eq!(u.cached_input_tokens, Some(45_000));
        assert_eq!(u.cache_creation_tokens, Some(2_000));
    }
}
