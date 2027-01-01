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

fn cached_chat_tools(
    tools: &[ToolDefinition],
) -> serde_json::Result<std::sync::Arc<Box<RawValue>>> {
    static ENCODED: optimal_core::cache::Cache<Vec<ToolDefinition>, Box<RawValue>> =
        optimal_core::cache::Cache::new(5);
    let key = tools.to_vec();
    if let Some(encoded) = ENCODED.get(&key) {
        return Ok(encoded);
    }
    let encoded = serde_json::value::to_raw_value(&chat_tools(tools))?;
    let charge = encoded.get().len() * 6 + 1024;
    Ok(ENCODED.insert(key, encoded, charge))
}

pub(crate) fn chat_bytes(body: &Value, tools: &[ToolDefinition]) -> serde_json::Result<Vec<u8>> {
    #[derive(serde::Serialize)]
    struct Request<'a> {
        #[serde(flatten)]
        body: &'a Value,
        tools: &'a RawValue,
    }
    let encoded = cached_chat_tools(tools)?;
    serde_json::to_vec(&Request {
        body,
        tools: &encoded,
    })
}

pub(crate) fn encode_chat_bytes(
    request: &ModelRequest<'_>,
    provider: &str,
    wire_model: &str,
    policy: ChatPolicy,
    reasoning_field: Option<&str>,
    max_tokens_field: Option<&str>,
    defer_tools: bool,
) -> Result<Vec<u8>, ModelError> {
    use serde::ser::{Serialize, SerializeMap, SerializeSeq, Serializer};

    enum EncodedMessage<'a> {
        Tool {
            call_id: &'a str,
            result: &'a Value,
        },
        General {
            role: &'static str,
            text: String,
            parts: Option<Vec<Value>>,
            calls: Vec<(&'a str, &'a str, &'a str)>,
            reasoning_field: Option<&'a str>,
            reasoning_text: Option<String>,
            reasoning_details: Option<Vec<Value>>,
        },
    }

    impl Serialize for EncodedMessage<'_> {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            match self {
                Self::Tool { call_id, result } => {
                    let mut map = serializer.serialize_map(Some(3))?;
                    map.serialize_entry("role", "tool")?;
                    map.serialize_entry("tool_call_id", call_id)?;
                    struct JsonAsString<'a>(&'a Value);
                    impl Serialize for JsonAsString<'_> {
                        fn serialize<S: Serializer>(
                            &self,
                            serializer: S,
                        ) -> Result<S::Ok, S::Error> {
                            let encoded =
                                serde_json::to_string(self.0).map_err(serde::ser::Error::custom)?;
                            serializer.serialize_str(&encoded)
                        }
                    }
                    map.serialize_entry("content", &JsonAsString(result))?;
                    map.end()
                }
                Self::General {
                    role,
                    text,
                    parts,
                    calls,
                    reasoning_field,
                    reasoning_text,
                    reasoning_details,
                } => {
                    let mut len = 2;
                    if !calls.is_empty() {
                        len += 1;
                    }
                    if reasoning_details.is_some() || reasoning_text.is_some() {
                        len += 1;
                    }
                    let mut map = serializer.serialize_map(Some(len))?;
                    map.serialize_entry("role", role)?;
                    if let Some(parts) = parts {
                        map.serialize_entry("content", parts)?;
                    } else {
                        map.serialize_entry("content", text)?;
                    }
                    if !calls.is_empty() {
                        struct Calls<'a>(&'a [(&'a str, &'a str, &'a str)]);
                        impl Serialize for Calls<'_> {
                            fn serialize<S: Serializer>(
                                &self,
                                serializer: S,
                            ) -> Result<S::Ok, S::Error> {
                                let mut seq = serializer.serialize_seq(Some(self.0.len()))?;
                                for &(id, name, arguments) in self.0 {
                                    #[derive(serde::Serialize)]
                                    struct Func<'a> {
                                        name: &'a str,
                                        arguments: &'a str,
                                    }
                                    #[derive(serde::Serialize)]
                                    struct Call<'a> {
                                        id: &'a str,
                                        #[serde(rename = "type")]
                                        kind: &'static str,
                                        function: Func<'a>,
                                    }
                                    seq.serialize_element(&Call {
                                        id,
                                        kind: "function",
                                        function: Func { name, arguments },
                                    })?;
                                }
                                seq.end()
                            }
                        }
                        map.serialize_entry("tool_calls", &Calls(calls))?;
                    }
                    if let Some(details) = reasoning_details {
                        map.serialize_entry("reasoning_details", details)?;
                    } else if let (Some(field), Some(reasoning)) = (reasoning_field, reasoning_text)
                    {
                        map.serialize_entry(field, reasoning)?;
                    }
                    map.end()
                }
            }
        }
    }

    let mut messages = Vec::with_capacity(request.messages.len());
    for message in request.messages {
        let role = match message.role {
            Role::System => "system",
            Role::Developer => "developer",
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Tool => "tool",
        };
        if message.role == Role::Tool {
            let [Content::ToolResult { call_id, result }] = message.content.as_slice() else {
                return Err(ModelError::Request("tool message must contain one result"));
            };
            messages.push(EncodedMessage::Tool { call_id, result });
            continue;
        }
        let mut text = String::new();
        let mut reasoning = String::new();
        let mut has_image = false;
        let mut calls = Vec::new();
        for content in &message.content {
            match content {
                Content::Text { text: delta } => text.push_str(delta),
                Content::Image { .. } if message.role == Role::User => has_image = true,
                Content::Reasoning { text } if message.role == Role::Assistant => {
                    reasoning.push_str(text);
                }
                Content::ToolCall(call) if message.role == Role::Assistant => {
                    calls.push((
                        call.id.as_str(),
                        call.name.as_str(),
                        call.arguments.as_str(),
                    ));
                }
                _ => {
                    return Err(ModelError::Request(
                        "content block is incompatible with message role",
                    ));
                }
            }
        }
        let parts = if has_image {
            let mut list = Vec::with_capacity(message.content.len());
            for content in &message.content {
                match content {
                    Content::Text { text: delta } => {
                        list.push(json!({ "type": "text", "text": delta }));
                    }
                    Content::Image { url } => {
                        list.push(json!({ "type": "image_url", "image_url": { "url": url } }));
                    }
                    _ => {}
                }
            }
            Some(list)
        } else {
            None
        };
        let mut out_reasoning_field = None;
        let mut out_reasoning_text = None;
        let mut out_reasoning_details = None;
        if message.role == Role::Assistant
            && message.metadata.provider.as_deref() == Some(provider)
            && message.metadata.model.as_deref() == Some(request.model)
        {
            if policy == ChatPolicy::OpenRouter {
                if let Some(details) = &message.metadata.continuation {
                    out_reasoning_details = Some(reassemble_reasoning(details)?);
                } else if !reasoning.is_empty() {
                    out_reasoning_field = Some("reasoning");
                    out_reasoning_text = Some(reasoning);
                }
            } else if let Some(field) = reasoning_field.filter(|_| !reasoning.is_empty()) {
                out_reasoning_field = Some(field);
                out_reasoning_text = Some(reasoning);
            }
        }
        messages.push(EncodedMessage::General {
            role,
            text,
            parts,
            calls,
            reasoning_field: out_reasoning_field,
            reasoning_text: out_reasoning_text,
            reasoning_details: out_reasoning_details,
        });
    }

    let cached_tools = if defer_tools && !request.tools.is_empty() {
        Some(
            cached_chat_tools(request.tools)
                .map_err(|_| ModelError::Request("could not encode the model request"))?,
        )
    } else {
        None
    };

    struct ChatBody<'a> {
        wire_model: &'a str,
        messages: &'a [EncodedMessage<'a>],
        max_tokens_field: Option<&'a str>,
        max_output_tokens: Option<u64>,
        tools: Option<&'a RawValue>,
        provider_openai: bool,
        policy: ChatPolicy,
        has_tools: bool,
        reasoning: ReasoningSetting,
        tool_choice: Option<optimal_core::model::ToolChoice>,
    }

    impl Serialize for ChatBody<'_> {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            let mut map = serializer.serialize_map(None)?;
            map.serialize_entry("model", self.wire_model)?;
            map.serialize_entry("stream", &true)?;
            map.serialize_entry("messages", self.messages)?;
            if let Some(limit) = self.max_output_tokens {
                map.serialize_entry(self.max_tokens_field.unwrap_or("max_tokens"), &limit)?;
            }
            if self.provider_openai {
                map.serialize_entry("stream_options", &json!({"include_usage": true}))?;
            }
            if let Some(tools) = self.tools {
                map.serialize_entry("tools", tools)?;
            }
            if self.policy == ChatPolicy::OpenRouter {
                if self.has_tools || !self.reasoning.is_auto() {
                    map.serialize_entry("provider", &json!({"require_parameters": true}))?;
                }
                match self.reasoning {
                    ReasoningSetting::Auto => (),
                    ReasoningSetting::On => {
                        map.serialize_entry("reasoning", &json!({"enabled": true}))?
                    }
                    ReasoningSetting::Off => {
                        map.serialize_entry("reasoning", &json!({"enabled": false}))?
                    }
                    ReasoningSetting::Effort(effort) => {
                        map.serialize_entry("reasoning", &json!({"effort": effort}))?
                    }
                }
            } else if let ReasoningSetting::Effort(effort) = self.reasoning {
                map.serialize_entry("reasoning_effort", &effort)?;
            }
            if let Some(choice) = self.tool_choice {
                map.serialize_entry("tool_choice", &choice)?;
            }
            map.end()
        }
    }

    serde_json::to_vec(&ChatBody {
        wire_model,
        messages: &messages,
        max_tokens_field,
        max_output_tokens: request.max_output_tokens,
        tools: cached_tools.as_deref().map(AsRef::as_ref),
        provider_openai: provider == "openai" || provider == "llamacpp",
        policy,
        has_tools: !request.tools.is_empty(),
        reasoning: request.reasoning,
        tool_choice: request.tool_choice,
    })
    .map_err(|_| ModelError::Request("could not encode the model request"))
}

#[test]
fn stream_strips_leading_bos_eos_tokens_including_split_chunks_and_preserves_mid_text() {
    let mut codec = StreamCodec::default();
    let mut text = String::new();
    let mut sink = |event: ModelEvent| {
        if let ModelEvent::TextDelta(delta) = event {
            text.push_str(&delta);
        }
        Ok(())
    };
    codec
        .push(
            r#"{"id":"r1","choices":[{"index":0,"delta":{"role":"assistant","content":"<\uFF5Cbegin\u2581"}}]}"#,
            &mut sink,
        )
        .unwrap();
    codec
        .push(
            r#"{"id":"r1","choices":[{"index":0,"delta":{"content":"of\u2581sentence\uFF5C>## Dev server\n"}}]}"#,
            &mut sink,
        )
        .unwrap();
    codec
        .push(
            r#"{"id":"r1","choices":[{"index":0,"delta":{"content":"Token: <\uFF5Cbegin\u2581of\u2581sentence\uFF5C>"},"finish_reason":"stop"}]}"#,
            &mut sink,
        )
        .unwrap();
    assert_eq!(
        text,
        "## Dev server\nToken: <\u{ff5c}begin\u{2581}of\u{2581}sentence\u{ff5c}>"
    );

    let mut codec_eof = StreamCodec::default();
    let mut eof_text = String::new();
    let mut eof_sink = |event: ModelEvent| {
        if let ModelEvent::TextDelta(delta) = event {
            eof_text.push_str(&delta);
        }
        Ok(())
    };
    codec_eof
        .push(
            r#"{"id":"r2","choices":[{"index":0,"delta":{"role":"assistant","content":"<\uFF5Cbegin"},"finish_reason":"stop"}]}"#,
            &mut eof_sink,
        )
        .unwrap();
    assert_eq!(eof_text, "<\u{ff5c}begin");

    let mut codec_only = StreamCodec::default();
    let mut only_text = String::new();
    let mut only_sink = |event: ModelEvent| {
        if let ModelEvent::TextDelta(delta) = event {
            only_text.push_str(&delta);
        }
        Ok(())
    };
    codec_only
        .push(
            r#"{"id":"r3","choices":[{"index":0,"delta":{"role":"assistant","content":"<\uFF5Cend\u2581of\u2581sentence\uFF5C>"},"finish_reason":"stop"}]}"#,
            &mut only_sink,
        )
        .unwrap();
    assert_eq!(only_text, "");
}

#[test]
fn stream_rejects_invalid_utf8_handles_fragmented_sse_and_isolates_sequential_streams() {
    let mut decoder = crate::sse::Decoder::default();
    let mut frames = Vec::new();
    let frame = "data: {\"id\":\"s1\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"héllo 🦀\"}}]}\r\n\r\ndata: [DONE]\n\n";
    for byte in frame.as_bytes() {
        decoder
            .push(std::slice::from_ref(byte), |data| {
                frames.push(data.to_owned());
                Ok(())
            })
            .unwrap();
    }
    assert_eq!(frames.len(), 2);

    let mut bad_decoder = crate::sse::Decoder::default();
    assert_eq!(
        bad_decoder.push(&[b'd', b'a', b't', b'a', b':', b' ', 0xff, b'\n'], |_| Ok(
            ()
        )),
        Err(ModelError::Protocol("invalid SSE UTF-8"))
    );

    let mut first = StreamCodec::default();
    let mut text1 = String::new();
    let mut sink1 = |event: ModelEvent| {
        if let ModelEvent::TextDelta(delta) = event {
            text1.push_str(&delta);
        }
        Ok(())
    };
    first
        .push(
            r#"{"id":"a","choices":[{"index":0,"delta":{"role":"assistant","content":"first"},"finish_reason":"stop"}]}"#,
            &mut sink1,
        )
        .unwrap();
    first.push("[DONE]", &mut sink1).unwrap();
    assert_eq!(first.finish_with_eof(false).unwrap(), FinishReason::Stop);
    assert_eq!(text1, "first");

    let mut second = StreamCodec::default();
    let mut text2 = String::new();
    let mut sink2 = |event: ModelEvent| {
        if let ModelEvent::TextDelta(delta) = event {
            text2.push_str(&delta);
        }
        Ok(())
    };
    second
        .push(
            r#"{"id":"b","choices":[{"index":0,"delta":{"role":"assistant","content":"second"},"finish_reason":"stop"}]}"#,
            &mut sink2,
        )
        .unwrap();
    second.push("[DONE]", &mut sink2).unwrap();
    assert_eq!(second.finish_with_eof(false).unwrap(), FinishReason::Stop);
    assert_eq!(text2, "second");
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
    if matches!(provider, "openai" | "llamacpp") {
        body["stream_options"] = json!({"include_usage": true});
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

pub(super) fn parse_error(value: &Value) -> Option<ErrorBody> {
    let body = value
        .get("error")
        .or_else(|| value.get("detail"))
        .unwrap_or(value);
    if let Some(message) = body.as_str() {
        return Some(ErrorBody {
            code: None,
            message: Some(Value::String(message.into())),
            metadata: None,
        });
    }
    if !body.is_object()
        || (body.get("message").is_none()
            && body.get("code").is_none()
            && body.get("type").is_none())
    {
        return None;
    }
    let mut error: ErrorBody = serde_json::from_value(body.clone()).ok()?;
    if error.code.is_none() {
        error.code = body.get("type").cloned();
    }
    Some(error)
}

impl ErrorBody {
    pub(super) fn context_overflow(&self) -> bool {
        fn overflow(code: Option<&str>, message: Option<&str>) -> bool {
            if matches!(
                code,
                Some(
                    "context_length_exceeded"
                        | "context_window_exceeded"
                        | "exceed_context_size_error"
                )
            ) {
                return true;
            }
            let message = message.unwrap_or_default().to_ascii_lowercase();
            message.contains("maximum context length is") && message.contains("tokens")
                || message.contains("maximum context length") && message.contains("exceeds")
                || message.contains("exceeds the available context size")
                || message.contains("prompt is too long") && message.contains("tokens")
                || message.contains("exceeds the context window")
                || message.contains("input length and max_tokens exceed context limit")
                || message.contains("input is too long for requested model")
                || message.contains("reduce the length of the messages")
                || message.contains("token count exceeds") && message.contains("limit")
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

    pub(super) fn into_error(self) -> ModelError {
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
    has_arguments: bool,
}

const LEADING_SPECIAL_TOKENS: &[&str] = &[
    "<\u{ff5c}begin\u{2581}of\u{2581}sentence\u{ff5c}>",
    "<\u{ff5c}end\u{2581}of\u{2581}sentence\u{ff5c}>",
];

#[derive(Default)]
pub(crate) struct StreamCodec {
    started: bool,
    request_id: Option<String>,
    calls: BTreeMap<u32, ToolHeader>,
    finish: Option<FinishReason>,
    done: bool,
    prefix_buf: String,
    prefix_done: bool,
}

impl StreamCodec {
    fn emit_text(&mut self, text: String, emit: &mut ModelSink<'_>) -> Result<(), ModelError> {
        if self.prefix_done {
            return emit(ModelEvent::TextDelta(text));
        }
        if self.prefix_buf.is_empty() && !text.starts_with('<') {
            self.prefix_done = true;
            return emit(ModelEvent::TextDelta(text));
        }
        self.prefix_buf.push_str(&text);
        loop {
            let mut stripped = false;
            for token in LEADING_SPECIAL_TOKENS {
                if let Some(rest) = self.prefix_buf.strip_prefix(token) {
                    self.prefix_buf = rest.to_owned();
                    stripped = true;
                    break;
                }
            }
            if !stripped {
                break;
            }
        }
        if self.prefix_buf.is_empty() {
            return Ok(());
        }
        if LEADING_SPECIAL_TOKENS
            .iter()
            .any(|token| token.starts_with(&self.prefix_buf))
        {
            return Ok(());
        }
        self.prefix_done = true;
        let out = std::mem::take(&mut self.prefix_buf);
        emit(ModelEvent::TextDelta(out))
    }

    fn flush_text(&mut self, emit: &mut ModelSink<'_>) -> Result<(), ModelError> {
        if !self.prefix_done {
            self.prefix_done = true;
            if !self.prefix_buf.is_empty() {
                let out = std::mem::take(&mut self.prefix_buf);
                emit(ModelEvent::TextDelta(out))?;
            }
        }
        Ok(())
    }
    pub(crate) fn push(&mut self, data: &str, emit: &mut ModelSink<'_>) -> Result<(), ModelError> {
        if self.done {
            return Err(ModelError::Protocol("data after the terminal marker"));
        }
        if data.trim() == "[DONE]" {
            self.done = true;
            return Ok(());
        }
        let chunk: Chunk = serde_json::from_str(data).map_err(|_| {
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
        let choices = match chunk.choices {
            Some(choices) => choices,
            None if chunk.usage.as_ref().is_some_and(Value::is_object) => Vec::new(),
            None => return Err(ModelError::Protocol("chat chunk missing choices")),
        };
        let id = chunk.id.filter(|id| !id.is_empty());
        if choices.len() > 1 {
            return Err(ModelError::Protocol("multiple response choices"));
        }
        if !self.started {
            self.started = true;
            self.request_id = id.clone();
            emit(ModelEvent::Started { request_id: id })?;
        } else if let Some(id) = id {
            if self
                .request_id
                .as_ref()
                .is_some_and(|current| current != &id)
            {
                return Err(ModelError::Protocol("request ID changed during streaming"));
            }
            self.request_id = Some(id);
        }

        if let Some(choice) = choices.into_iter().next() {
            self.push_choice(choice, emit)?;
        }
        if let Some(usage) = chunk.usage.filter(|u| !u.is_null()) {
            emit(ModelEvent::UsageUpdated(parse_chat_usage(&usage)))?;
        }
        Ok(())
    }

    fn push_choice(&mut self, choice: Choice, emit: &mut ModelSink<'_>) -> Result<(), ModelError> {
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
            if !choice.delta.has_payload() && (reason.is_none() || reason.as_ref() == Some(finish))
            {
                return Ok(());
            }
            return Err(ModelError::Protocol("unexpected choice after finish"));
        }
        let delta = choice.delta;
        if let Some(text) = delta.content.filter(|value| !value.is_empty()) {
            self.emit_text(text, emit)?;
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
        if reason.is_some() {
            self.flush_text(emit)?;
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
        if header.has_arguments
            && function
                .arguments
                .as_ref()
                .is_some_and(|args| !args.is_empty())
            && [tool.id.as_ref(), function.name.as_ref()]
                .into_iter()
                .flatten()
                .any(|value| !value.is_empty())
        {
            return Err(ModelError::InvalidToolCall(
                "ambiguous tool header replay with arguments",
            ));
        }
        for (slot, value) in [(&mut header.id, tool.id), (&mut header.name, function.name)] {
            if let Some(value) = value.filter(|value| !value.is_empty()) {
                if slot.as_ref().is_some_and(|old| old != &value) || value.len() > MAX_HEADER_BYTES
                {
                    return Err(ModelError::InvalidToolCall(
                        "invalid or conflicting tool header",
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
            header.has_arguments = true;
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
            optimal_core::model::TERMINAL_WITHOUT_FINISH_REASON,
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
