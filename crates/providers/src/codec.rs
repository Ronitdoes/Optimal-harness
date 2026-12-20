use super::ChatPolicy;
use optimal_core::model::{
    Content, FinishReason, Message, ModelError, ModelEvent, ModelRequest, ModelSink,
    ReasoningSetting, Role, TokenUsage,
};
use optimal_core::tools::ToolDefinition;
use serde::Deserialize;
use serde_json::value::RawValue;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

fn chat_tools(tools: &[ToolDefinition]) -> Value {
    Value::Array(
        tools
            .iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "function": {
                        "name": tool.name,
                        "description": tool.description,
                        "parameters": tool.shared_schema().as_ref(),
                    }
                })
            })
            .collect(),
    )
}

/// Only the immutable, public tool descriptors are reusable. Store no
/// messages, authentication, per-request options or provider overrides.
pub(crate) fn chat_bytes(body: &Value, tools: &[ToolDefinition]) -> serde_json::Result<Vec<u8>> {
    static ENCODED: optimal_core::cache::Cache<Vec<ToolDefinition>, Box<RawValue>> =
        optimal_core::cache::Cache::new(5);
    #[derive(serde::Serialize)]
    struct Request<'a> {
        #[serde(flatten)]
        body: &'a Value,
        tools: &'a RawValue,
    }
    let key = tools.to_vec();
    let encoded = if let Some(encoded) = ENCODED.get(&key) {
        encoded
    } else {
        let encoded = serde_json::value::to_raw_value(&chat_tools(tools))?;
        let charge = encoded.get().len() * 6 + 1024;
        ENCODED.insert(key, encoded, charge)
    };
    serde_json::to_vec(&Request {
        body,
        tools: &encoded,
    })
}

#[test]
fn chat_usage_extracts_all_provider_cache_conventions() {
    let deepseek = parse_chat_usage(&json!({
        "prompt_tokens": 114440,
        "completion_tokens": 571,
        "total_tokens": 115011,
        "prompt_cache_hit_tokens": 89000,
        "prompt_cache_miss_tokens": 25440
    }));
    assert_eq!(deepseek.cached_input_tokens, Some(89000));
    assert_eq!(deepseek.cache_creation_tokens, None);

    let miss_only = parse_chat_usage(&json!({
        "prompt_tokens": 10000,
        "completion_tokens": 100,
        "total_tokens": 10100,
        "prompt_cache_miss_tokens": 2200
    }));
    assert_eq!(miss_only.cached_input_tokens, Some(7800));

    let details = parse_chat_usage(&json!({
        "prompt_tokens": 5000,
        "completion_tokens": 200,
        "prompt_tokens_details": { "cached_tokens": 3500, "cache_write_tokens": 400 }
    }));
    assert_eq!(details.total_tokens, 5200);
    assert_eq!(details.cached_input_tokens, Some(3500));
    assert_eq!(details.cache_creation_tokens, Some(400));

    let gateway_nested = parse_chat_usage(&json!({
        "prompt_tokens": 2000,
        "completion_tokens": 50,
        "cache": { "read": 1500, "write": 250 }
    }));
    assert_eq!(gateway_nested.cached_input_tokens, Some(1500));
    assert_eq!(gateway_nested.cache_creation_tokens, Some(250));

    let none_reported = parse_chat_usage(&json!({
        "prompt_tokens": 1000,
        "completion_tokens": 20,
        "total_tokens": 1020
    }));
    assert_eq!(none_reported.cached_input_tokens, None);
    assert_eq!(none_reported.cache_creation_tokens, None);

    let anthropic_proxy = parse_chat_usage(&json!({
        "input_tokens": 50,
        "output_tokens": 30,
        "cache_read_input_tokens": 10000,
        "cache_creation_input_tokens": 500
    }));
    assert_eq!(anthropic_proxy.prompt_tokens, 10_550);
    assert_eq!(anthropic_proxy.completion_tokens, 30);
    assert_eq!(anthropic_proxy.total_tokens, 10_580);
    assert_eq!(anthropic_proxy.cached_input_tokens, Some(10_000));
    assert_eq!(anthropic_proxy.cache_creation_tokens, Some(500));
}

#[test]
fn serialized_tools_track_name_schema_and_description() {
    let mut tool = ToolDefinition {
        name: "example".into(),
        description: "first".into(),
        fields: Default::default(),
    };
    for change in 0..4 {
        match change {
            1 => tool.name = "changed".into(),
            2 => tool.description = "second".into(),
            3 => {
                tool.fields.insert(
                    "path".into(),
                    optimal_core::tools::Field {
                        kind: optimal_core::tools::FieldType::String,
                        required: true,
                    },
                );
            }
            _ => (),
        }
        let tools = std::slice::from_ref(&tool);
        let mut body = json!({"messages":[{"role":"user","content":"hello"}],"stream":true});
        let bytes = chat_bytes(&body, tools).unwrap();
        assert_eq!(bytes, chat_bytes(&body, tools).unwrap());
        body["tools"] = chat_tools(tools);
        assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), body);
    }
}

pub(crate) fn encode_chat(
    request: &ModelRequest<'_>,
    provider: &str,
    wire_model: &str,
    policy: ChatPolicy,
    reasoning_field: Option<&str>,
    max_tokens_field: Option<&str>,
    defer_tools: bool,
) -> Result<Value, ModelError> {
    let messages = request
        .messages
        .iter()
        .map(|message| encode_message(message, request.model, provider, policy, reasoning_field))
        .collect::<Result<Vec<_>, _>>()?;
    let mut body = json!({
        "model": wire_model,
        "stream": true,
    });
    body["messages"] = Value::Array(messages);
    if let Some(limit) = request.max_output_tokens {
        body[max_tokens_field.unwrap_or("max_tokens")] = json!(limit);
    }
    if !request.tools.is_empty() && !defer_tools {
        body["tools"] = chat_tools(request.tools);
    }
    if policy == ChatPolicy::OpenRouter {
        if !request.tools.is_empty() || !request.reasoning.is_auto() {
            body["provider"] = json!({"require_parameters": true});
        }
        match request.reasoning {
            ReasoningSetting::Auto => (),
            ReasoningSetting::On => body["reasoning"] = json!({"enabled": true}),
            ReasoningSetting::Off => body["reasoning"] = json!({"enabled": false}),
            ReasoningSetting::Effort(effort) => body["reasoning"] = json!({"effort": effort}),
        }
    } else if let ReasoningSetting::Effort(effort) = request.reasoning {
        body["reasoning_effort"] = json!(effort);
    }
    if let Some(choice) = request.tool_choice {
        body["tool_choice"] = json!(choice);
    }
    Ok(body)
}

fn encode_message(
    message: &Message,
    model: &str,
    provider: &str,
    policy: ChatPolicy,
    reasoning_field: Option<&str>,
) -> Result<Value, ModelError> {
    let role = match message.role {
        Role::System => "system",
        Role::Developer => "developer",
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Tool => "tool",
    };
    if let Role::Tool = message.role {
        let [Content::ToolResult { call_id, result }] = message.content.as_slice() else {
            return Err(ModelError::Request("tool message must contain one result"));
        };
        return Ok(json!({ "role": role, "tool_call_id": call_id, "content": result.to_string() }));
    }

    let mut text = String::new();
    let mut reasoning = String::new();
    let mut parts = Vec::new();
    let mut calls = Vec::new();
    for content in &message.content {
        match content {
            Content::Text { text: delta } => {
                text.push_str(delta);
                if message.role == Role::User {
                    parts.push(json!({ "type": "text", "text": delta }));
                }
            }
            Content::Image { url } if message.role == Role::User => {
                parts.push(json!({ "type": "image_url", "image_url": { "url": url } }));
            }
            Content::Reasoning { text } if message.role == Role::Assistant => {
                reasoning.push_str(text)
            }
            Content::ToolCall(call) if message.role == Role::Assistant => calls.push(json!({
                "id": call.id,
                "type": "function",
                "function": { "name": call.name, "arguments": call.arguments },
            })),
            _ => {
                return Err(ModelError::Request(
                    "content block is incompatible with message role",
                ));
            }
        }
    }
    let mut result = json!({ "role": role, "content": text });
    if parts.iter().any(|part| part["type"] == "image_url") {
        result["content"] = json!(parts);
    }
    if !calls.is_empty() {
        result["tool_calls"] = json!(calls);
    }
    if message.role == Role::Assistant
        && message.metadata.provider.as_deref() == Some(provider)
        && message.metadata.model.as_deref() == Some(model)
    {
        if policy == ChatPolicy::OpenRouter {
            if let Some(details) = &message.metadata.continuation {
                result["reasoning_details"] = Value::Array(reassemble_reasoning(details)?);
            } else if !reasoning.is_empty() {
                result["reasoning"] = json!(reasoning);
            }
        } else if let Some(field) = reasoning_field.filter(|_| !reasoning.is_empty()) {
            result[field] = json!(reasoning);
        }
    }
    Ok(result)
}

fn reassemble_reasoning(details: &Value) -> Result<Vec<Value>, ModelError> {
    let fragments = details
        .as_array()
        .ok_or(ModelError::Request("invalid OpenRouter continuation data"))?;
    let mut positions = BTreeMap::new();
    let mut blocks: Vec<Map<String, Value>> = Vec::new();
    for fragment in fragments {
        let fragment = fragment
            .as_object()
            .ok_or(ModelError::Request("invalid OpenRouter reasoning fragment"))?;
        let position = fragment
            .get("index")
            .and_then(Value::as_u64)
            .zip(fragment.get("type").and_then(Value::as_str))
            .map(|key| *positions.entry(key).or_insert(blocks.len()));
        if let Some(index) = position.filter(|index| *index < blocks.len()) {
            for (key, value) in fragment {
                if value.is_null() {
                    continue;
                }
                if matches!(key.as_str(), "text" | "summary" | "signature" | "data")
                    && let Some(delta) = value.as_str()
                    && let Some(Value::String(text)) = blocks[index].get_mut(key)
                {
                    text.push_str(delta);
                } else {
                    blocks[index].insert(key.clone(), value.clone());
                }
            }
        } else {
            blocks.push(fragment.clone());
        }
    }
    Ok(blocks.into_iter().map(Value::Object).collect())
}

fn usage_u64(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
}

fn first_usage_u64(usage: &Value, pointers: &[&str]) -> Option<u64> {
    pointers
        .iter()
        .find_map(|pointer| usage.pointer(pointer).and_then(usage_u64))
}

pub(crate) fn extract_cache_tokens(
    usage: &Value,
    prompt_tokens: u64,
) -> (Option<u64>, Option<u64>) {
    let cached_input_tokens = first_usage_u64(
        usage,
        &[
            "/prompt_tokens_details/cached_tokens",
            "/prompt_tokens_details/cache_read_tokens",
            "/prompt_tokens_details/cache_read_input_tokens",
            "/prompt_tokens_details/cache_read",
            "/input_tokens_details/cached_tokens",
            "/input_tokens_details/cache_read_tokens",
            "/input_tokens_details/cache_read_input_tokens",
            "/input_tokens_details/cache_read",
            "/prompt_cache_hit_tokens",
            "/cached_tokens",
            "/cached_prompt_tokens",
            "/cachedContentTokenCount",
            "/cached_content_token_count",
            "/cache_read_input_tokens",
            "/cacheReadInputTokens",
            "/cache_read_tokens",
            "/cache_read",
            "/cache/read",
            "/cache/read_tokens",
            "/cache/hit",
        ],
    )
    .or_else(|| {
        first_usage_u64(usage, &["/prompt_cache_miss_tokens"])
            .filter(|&miss| prompt_tokens > 0 && miss <= prompt_tokens)
            .map(|miss| prompt_tokens - miss)
    });
    let cache_creation_tokens = first_usage_u64(
        usage,
        &[
            "/prompt_tokens_details/cache_creation_tokens",
            "/prompt_tokens_details/cache_write_tokens",
            "/prompt_tokens_details/cache_creation_input_tokens",
            "/prompt_tokens_details/cache_write",
            "/input_tokens_details/cache_creation_tokens",
            "/input_tokens_details/cache_write_tokens",
            "/input_tokens_details/cache_creation_input_tokens",
            "/input_tokens_details/cache_write",
            "/cache_creation_input_tokens",
            "/cacheWriteInputTokens",
            "/cache_creation_tokens",
            "/cache_write_tokens",
            "/cache_write_input_tokens",
            "/cache_write",
            "/cache/write",
            "/cache/write_tokens",
            "/cache/creation",
        ],
    );
    (cached_input_tokens, cache_creation_tokens)
}

fn parse_chat_usage(usage: &Value) -> TokenUsage {
    let explicit_prompt = first_usage_u64(usage, &["/prompt_tokens"]);
    let raw_input = explicit_prompt
        .or_else(|| first_usage_u64(usage, &["/input_tokens"]))
        .unwrap_or(0);
    let completion_tokens =
        first_usage_u64(usage, &["/completion_tokens", "/output_tokens"]).unwrap_or(0);
    let (cached_input_tokens, cache_creation_tokens) = extract_cache_tokens(usage, raw_input);
    // If a proxy emitted Anthropic-style `input_tokens` (uncached base) without `prompt_tokens`,
    // add cache read + creation so prompt_tokens reflects total input context like Anthropic/Bedrock.
    let prompt_tokens = if explicit_prompt.is_none()
        && let Some(cached_or_write) = cached_input_tokens
            .unwrap_or(0)
            .checked_add(cache_creation_tokens.unwrap_or(0))
        && cached_or_write > 0
        && (usage.get("cache_read_input_tokens").is_some()
            || usage.get("cache_creation_input_tokens").is_some()
            || cached_or_write > raw_input)
    {
        raw_input.saturating_add(cached_or_write)
    } else {
        raw_input
    };
    let total_tokens = first_usage_u64(usage, &["/total_tokens"])
        .unwrap_or(0)
        .max(prompt_tokens.saturating_add(completion_tokens));
    let cost = usage.get("cost").and_then(|v| v.as_number().cloned());
    TokenUsage {
        prompt_tokens,
        completion_tokens,
        total_tokens,
        cached_input_tokens,
        cache_creation_tokens,
        cost,
    }
}

#[derive(Deserialize)]
struct Chunk {
    id: Option<String>,
    choices: Option<Vec<Choice>>,
    usage: Option<Value>,
    error: Option<ErrorBody>,
}

#[derive(Deserialize)]
pub(super) struct ErrorBody {
    code: Option<Value>,
    message: Option<Value>,
    metadata: Option<Value>,
}

impl ErrorBody {
    pub(super) fn context_overflow(&self) -> bool {
        fn overflow(code: Option<&str>, message: Option<&str>) -> bool {
            if matches!(
                code,
                Some("context_length_exceeded" | "context_window_exceeded")
            ) {
                return true;
            }
            let message = message.unwrap_or_default().to_ascii_lowercase();
            message.contains("maximum context length is") && message.contains("tokens")
                || message.contains("maximum context length") && message.contains("exceeds")
                || message.contains("prompt is too long") && message.contains("tokens")
                || message.contains("exceeds the context window")
        }
        overflow(
            self.code.as_ref().and_then(Value::as_str),
            self.message.as_ref().and_then(Value::as_str),
        ) || self
            .metadata
            .as_ref()
            .and_then(|v| v.get("raw"))
            .is_some_and(|raw| {
                let parsed = raw
                    .as_str()
                    .and_then(|s| serde_json::from_str::<Value>(s).ok());
                let value = parsed.as_ref().unwrap_or(raw);
                let error = value.get("error").unwrap_or(value);
                overflow(
                    error["code"].as_str(),
                    error["message"].as_str().or_else(|| value.as_str()),
                )
            })
    }

    fn into_error(self) -> ModelError {
        if self.context_overflow() {
            ModelError::ContextOverflow
        } else {
            ModelError::Provider { code: self.code() }
        }
    }

    fn code(&self) -> Option<u16> {
        provider_error_code(self.code.as_ref()?)
    }
}

pub(super) fn provider_error_code(code: &Value) -> Option<u16> {
    code.as_u64()
        .and_then(|value| value.try_into().ok())
        .or_else(|| match code.as_str()? {
            "rate_limit_error" | "rate_limit_exceeded" => Some(429),
            "api_error" | "server_error" | "internal_server_error" => Some(500),
            "overloaded_error" => Some(503),
            code => code.parse().ok(),
        })
}

#[derive(Deserialize)]
struct Choice {
    index: u32,
    #[serde(default)]
    delta: Delta,
    finish_reason: Option<String>,
    error: Option<ErrorBody>,
}

#[derive(Default, Deserialize)]
struct Delta {
    role: Option<String>,
    content: Option<String>,
    reasoning: Option<String>,
    reasoning_content: Option<String>,
    reasoning_details: Option<Vec<Value>>,
    tool_calls: Option<Vec<ToolDelta>>,
}

impl Delta {
    fn has_payload(&self) -> bool {
        self.content.as_ref().is_some_and(|value| !value.is_empty())
            || self
                .reasoning
                .as_ref()
                .is_some_and(|value| !value.is_empty())
            || self
                .reasoning_content
                .as_ref()
                .is_some_and(|value| !value.is_empty())
            || self
                .reasoning_details
                .as_ref()
                .is_some_and(|value| !value.is_empty())
            || self
                .tool_calls
                .as_ref()
                .is_some_and(|value| !value.is_empty())
    }
}

#[derive(Deserialize)]
struct ToolDelta {
    index: u32,
    id: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    function: Option<FunctionDelta>,
}

#[derive(Default, Deserialize)]
struct FunctionDelta {
    name: Option<String>,
    arguments: Option<String>,
}

#[derive(Default)]
struct ToolHeader {
    id: Option<String>,
    name: Option<String>,
    announced: bool,
}

#[derive(Default)]
pub(crate) struct StreamCodec {
    started: bool,
    request_id: Option<String>,
    calls: BTreeMap<u32, ToolHeader>,
    finish: Option<FinishReason>,
    usage_received: bool,
    done: bool,
}

impl StreamCodec {
    pub(crate) fn push(&mut self, data: &str, emit: &mut ModelSink<'_>) -> Result<(), ModelError> {
        if self.done {
            return Err(ModelError::Protocol("data after the terminal marker"));
        }
        if data.trim() == "[DONE]" {
            self.done = true;
            return Ok(());
        }
        let chunk: Chunk = serde_json::from_str(data).map_err(|_| {
            // Only a valid envelope with a malformed tool payload is correctable.
            if let Ok(value) = serde_json::from_str::<Value>(data)
                && let Some(calls) = value.pointer("/choices/0/delta/tool_calls")
                && !calls.is_null()
                && serde_json::from_value::<Vec<ToolDelta>>(calls.clone()).is_err()
            {
                return ModelError::InvalidToolCall(
                    "malformed tool list, index or function arguments",
                );
            }
            ModelError::Protocol("malformed chat chunk")
        })?;
        if let Some(error) = chunk.error {
            return Err(error.into_error());
        }
        let choices = chunk
            .choices
            .ok_or(ModelError::Protocol("chat chunk missing choices"))?;
        if choices.len() > 1 {
            return Err(ModelError::Protocol("multiple response choices"));
        }
        if !self.started {
            self.started = true;
            self.request_id = chunk.id.clone();
            emit(ModelEvent::Started {
                request_id: chunk.id,
            })?;
        } else if let Some(id) = chunk.id {
            if self
                .request_id
                .as_ref()
                .is_some_and(|current| current != &id)
            {
                return Err(ModelError::Protocol("request ID changed during streaming"));
            }
            self.request_id = Some(id);
        }

        let has_usage = chunk.usage.as_ref().is_some_and(|u| !u.is_null());
        if let Some(choice) = choices.into_iter().next() {
            self.push_choice(choice, has_usage, emit)?;
        }
        if let Some(usage) = chunk.usage.filter(|u| !u.is_null()) {
            if std::mem::replace(&mut self.usage_received, true) {
                return Err(ModelError::Protocol("duplicate usage frame"));
            }
            emit(ModelEvent::UsageUpdated(parse_chat_usage(&usage)))?;
        }
        Ok(())
    }

    fn push_choice(
        &mut self,
        choice: Choice,
        has_usage: bool,
        emit: &mut ModelSink<'_>,
    ) -> Result<(), ModelError> {
        if let Some(error) = choice.error {
            return Err(error.into_error());
        }
        if choice.index != 0
            || choice
                .delta
                .role
                .as_deref()
                .is_some_and(|role| role != "assistant")
        {
            return Err(ModelError::Protocol("unexpected chat choice"));
        }
        let reason = match choice.finish_reason.as_deref() {
            Some("stop") => Some(FinishReason::Stop),
            Some("tool_calls") => Some(FinishReason::ToolCalls),
            Some("function_call") => {
                return Err(ModelError::InvalidToolCall(
                    "legacy function call. Use the offered tools instead",
                ));
            }
            Some("length") => Some(FinishReason::Length),
            Some("content_filter") => Some(FinishReason::ContentFilter),
            Some("error") => return Err(ModelError::Provider { code: None }),
            Some(other) => Some(FinishReason::Unknown(other.into())),
            None => None,
        };
        if let Some(finish) = &self.finish {
            // OpenRouter and compatible gateways may send a content-free trailing usage chunk
            // with either a repeated finish reason or a null finish reason.
            if has_usage
                && !choice.delta.has_payload()
                && (reason.is_none() || reason.as_ref() == Some(finish))
            {
                return Ok(());
            }
            return Err(ModelError::Protocol("unexpected choice after finish"));
        }
        let delta = choice.delta;
        if let Some(text) = delta.content.filter(|value| !value.is_empty()) {
            emit(ModelEvent::TextDelta(text))?;
        }
        let reasoning = delta
            .reasoning
            .filter(|value| !value.is_empty())
            .or(delta.reasoning_content.filter(|value| !value.is_empty()));
        if let Some(text) = reasoning {
            emit(ModelEvent::ReasoningDelta(text))?;
        } else if let Some(details) = &delta.reasoning_details {
            for detail in details {
                let text = match detail["type"].as_str() {
                    Some("reasoning.text") => detail["text"].as_str(),
                    Some("reasoning.summary") => detail["summary"].as_str(),
                    _ => None,
                };
                if let Some(text) = text.filter(|text| !text.is_empty()) {
                    emit(ModelEvent::ReasoningDelta(text.to_owned()))?;
                }
            }
        }
        if let Some(details) = delta.reasoning_details.filter(|value| !value.is_empty()) {
            emit(ModelEvent::ContinuationDelta(Value::Array(details)))?;
        }
        for tool in delta.tool_calls.into_iter().flatten() {
            self.push_tool(tool, emit)?;
        }
        self.finish = reason;
        Ok(())
    }

    fn push_tool(&mut self, tool: ToolDelta, emit: &mut ModelSink<'_>) -> Result<(), ModelError> {
        const MAX_HEADER_BYTES: usize = 1024;

        if tool.kind.as_deref().is_some_and(|kind| kind != "function") {
            return Err(ModelError::InvalidToolCall("unsupported tool call type"));
        }
        let header = self.calls.entry(tool.index).or_default();
        let function = tool.function.unwrap_or_default();
        for (slot, value) in [(&mut header.id, tool.id), (&mut header.name, function.name)] {
            if let Some(value) = value.filter(|value| !value.is_empty()) {
                if slot.is_some() || value.len() > MAX_HEADER_BYTES {
                    return Err(ModelError::InvalidToolCall(
                        "invalid or repeated tool header",
                    ));
                }
                *slot = Some(value);
            }
        }
        if let (false, Some(id), Some(name)) = (header.announced, &header.id, &header.name) {
            header.announced = true;
            emit(ModelEvent::ToolCallStarted {
                index: tool.index,
                id: id.clone(),
                name: name.clone(),
            })?;
        }
        if let Some(delta) = function.arguments.filter(|value| !value.is_empty()) {
            if !header.announced {
                return Err(ModelError::InvalidToolCall(
                    "tool arguments arrived before a complete header",
                ));
            }
            emit(ModelEvent::ToolArgumentsDelta {
                index: tool.index,
                delta,
            })?;
        }
        Ok(())
    }

    pub(crate) fn finish_with_eof(
        self,
        terminal_reason_at_eof: bool,
    ) -> Result<FinishReason, ModelError> {
        if !self.done && !terminal_reason_at_eof {
            return Err(ModelError::Interrupted);
        }
        let reason = self.finish.ok_or(ModelError::Protocol(
            "terminal marker without a finish reason",
        ))?;
        if matches!(reason, FinishReason::ToolCalls | FinishReason::Stop)
            && self.calls.values().any(|call| !call.announced)
        {
            return Err(ModelError::InvalidToolCall(
                "finish with an incomplete tool header",
            ));
        }
        Ok(reason)
    }
}
