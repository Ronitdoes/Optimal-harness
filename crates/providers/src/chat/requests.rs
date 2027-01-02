use super::*;

pub(super) fn parse_tool_input(arguments: &str) -> Value {
    match serde_json::from_str::<Value>(arguments) {
        Ok(Value::Object(map)) => Value::Object(map),
        Ok(other) => json!({ "_raw": other }),
        Err(_) => json!({ "_raw": arguments }),
    }
}

pub(super) fn encode_responses(
    request: &ModelRequest<'_>,
    model: &str,
) -> Result<Value, ModelError> {
    let mut input = Vec::new();
    for message in request.messages {
        if message.role == Role::Tool {
            for part in &message.content {
                if let Content::ToolResult { call_id, result } = part {
                    input.push(json!({
                        "type": "function_call_output",
                        "call_id": call_id,
                        "output": result.to_string(),
                    }));
                }
            }
            continue;
        }
        let role = match message.role {
            Role::System | Role::Developer => "developer",
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Tool => unreachable!(),
        };
        let mut text = Vec::new();
        for part in &message.content {
            match part {
                Content::Text { text: value } => text.push(json!({
                    "type": if role == "assistant" { "output_text" } else { "input_text" },
                    "text": value,
                })),
                Content::Image { url } if role == "user" => {
                    text.push(json!({"type":"input_image","image_url":url,"detail":"auto"}))
                }
                _ => (),
            }
        }
        if !text.is_empty() {
            input.push(json!({"role":role,"content":text}));
        }
        for part in &message.content {
            if let Content::ToolCall(call) = part {
                input.push(json!({
                    "type": "function_call",
                    "name": call.name,
                    "call_id": call.id,
                    "arguments": call.arguments,
                }));
            }
        }
    }
    let mut body = json!({"model":model,"input":input,"stream":true,"store":false});
    if let Some(limit) = request.max_output_tokens {
        body["max_output_tokens"] = json!(limit);
    }
    if !request.tools.is_empty() {
        body["tools"] = json!(request.tools.iter().map(|tool| {
            json!({"type":"function","name":tool.name,"description":tool.description,"parameters":tool.shared_schema().as_ref(),"strict":false})
        }).collect::<Vec<_>>());
    }
    if let Some(choice) = request.tool_choice {
        body["tool_choice"] = json!(choice);
    }
    match request.reasoning {
        ReasoningSetting::Effort(effort) => {
            body["reasoning"] = json!({"effort":effort,"summary":"auto"});
        }
        ReasoningSetting::Off => {
            body["reasoning"] = json!({"effort":"none"});
        }
        ReasoningSetting::Auto | ReasoningSetting::On => {}
    }
    Ok(body)
}

pub(super) fn encode_messages(
    request: &ModelRequest<'_>,
    model: &str,
    provider: &str,
) -> Result<Value, ModelError> {
    messages_body(request, model, provider, false)
}

pub(super) fn messages_body(
    request: &ModelRequest<'_>,
    model: &str,
    provider: &str,
    signed: bool,
) -> Result<Value, ModelError> {
    let mut system = Vec::new();
    let mut messages = Vec::<Value>::new();
    for message in request.messages {
        if signed && let Some(block) = compaction::block(message, request.model, provider) {
            messages.push(json!({"role":"assistant","content":[block]}));
            continue;
        }
        let mut content = Vec::new();
        if message.role == Role::Assistant
            && message.metadata.provider.as_deref() == Some(provider)
            && message.metadata.model.as_deref() == Some(request.model)
        {
            content.extend(
                message
                    .metadata
                    .continuation
                    .as_ref()
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter(|part| {
                        matches!(
                            part["type"].as_str(),
                            Some("thinking" | "redacted_thinking")
                        )
                    })
                    .cloned(),
            );
        }
        for part in &message.content {
            match part {
                Content::Text { text } => content.push(json!({"type":"text","text":text})),
                Content::Image { url } => {
                    let source = if let Some((mime, data)) = url.strip_prefix("data:").and_then(|value| value.split_once(";base64,")) {
                        json!({"type":"base64","media_type":mime,"data":data})
                    } else {
                        json!({"type":"url","url":url})
                    };
                    content.push(json!({"type":"image","source":source}));
                }
                Content::ToolCall(call) => {
                    let input = parse_tool_input(&call.arguments);
                    content.push(json!({"type":"tool_use","id":call.id,"name":call.name,"input":input}));
                }
                Content::ToolResult { call_id, result } => content.push(json!({"type":"tool_result","tool_use_id":call_id,"content":result.to_string()})),
                Content::Reasoning { .. } => (),
            }
        }
        if matches!(message.role, Role::System | Role::Developer) {
            system.extend(content);
        } else if !content.is_empty() {
            let role = if message.role == Role::Assistant {
                "assistant"
            } else {
                "user"
            };
            if let Some(previous) = messages.last_mut().filter(|item| item["role"] == role) {
                previous["content"].as_array_mut().unwrap().extend(content);
            } else {
                messages.push(json!({"role":role,"content":content}));
            }
        }
    }
    let mut body = json!({"model":model,"messages":messages,"stream":true,"max_tokens":request.max_output_tokens.unwrap_or(4096)});
    if !system.is_empty() {
        if let Some(last) = system.last_mut().and_then(Value::as_object_mut) {
            last.insert("cache_control".into(), json!({"type": "ephemeral"}));
        }
        body["system"] = json!(system);
    }
    if !request.tools.is_empty() {
        let mut tools: Vec<Value> = request
            .tools
            .iter()
            .map(|tool| {
                json!({"name":tool.name,"description":tool.description,"input_schema":tool.shared_schema().as_ref()})
            })
            .collect();
        if let Some(last) = tools.last_mut().and_then(Value::as_object_mut) {
            last.insert("cache_control".into(), json!({"type": "ephemeral"}));
        }
        body["tools"] = Value::Array(tools);
        if let Some(optimal_core::model::ToolChoice::None) = request.tool_choice {
            body["tool_choice"] = json!({"type":"none"});
        }
    }
    if let Some(last_msg) = body["messages"].as_array_mut().and_then(|m| m.last_mut())
        && let Some(last_block) = last_msg["content"]
            .as_array_mut()
            .and_then(|c| c.last_mut())
            .and_then(Value::as_object_mut)
    {
        last_block.insert("cache_control".into(), json!({"type": "ephemeral"}));
    }
    match request.reasoning {
        ReasoningSetting::Effort(effort) => {
            body["thinking"] = json!({"type":"adaptive"});
            body["output_config"] = json!({"effort":effort});
        }
        ReasoningSetting::Off => {
            body["thinking"] = json!({"type":"disabled"});
        }
        ReasoningSetting::Auto | ReasoningSetting::On => {}
    }
    Ok(body)
}
