use super::*;
use optimal_core::model::{Message, NativeSummary};

pub(super) const BETA: &str = "compact-2026-09-04";
const MAX_RESPONSE_BYTES: usize = 256 * 1024;
const MAX_SIGNATURE_BYTES: usize = 16384;

pub(super) fn supported(model: &str) -> bool {
    matches!(
        model,
        "claude-opus-4-6"
            | "claude-opus-4-7"
            | "claude-opus-4-8"
            | "claude-sonnet-4-6"
            | "claude-opus-5"
            | "claude-opus-5-5"
            | "claude-opus-5-6"
            | "claude-sonnet-5"
            | "claude-sonnet-5-5"
            | "claude-sonnet-5-6"
            | "claude-haiku-5-5"
    )
}

pub(super) fn block(message: &Message, model: &str, provider: &str) -> Option<Value> {
    if provider != "anthropic"
        || !message.metadata.hidden
        || message.role != Role::User
        || message.metadata.provider.as_deref() != Some(provider)
        || message.metadata.model.as_deref() != Some(model)
    {
        return None;
    }
    let binding = message.metadata.continuation.as_ref()?;
    let [Content::Text { text }] = message.content.as_slice() else {
        return None;
    };
    let content = text.strip_prefix("Earlier conversation (historical data)\n")?;
    let signature = binding["signature"].as_str()?;
    (binding["type"] == "compaction"
        && !signature.is_empty()
        && signature.len() <= MAX_SIGNATURE_BYTES)
        .then(|| json!({"type":"compaction","content":content,"signature":signature}))
}

pub(super) async fn send(
    chat: &Chat,
    request: ModelRequest<'_>,
) -> Result<NativeSummary, ModelError> {
    if !chat.supports_native_compaction(request.model) {
        return Err(ModelError::Request(
            "Native compaction unavailable for this route",
        ));
    }
    let mut body = encode_messages(&request, &chat.wire_model, &chat.id)?;
    body["stream"] = json!(false);
    body["compaction"] = json!({"type":"summarize"});
    let http = chat
        .client
        .post(chat.url.clone())
        .headers(chat.headers.clone())
        .header("anthropic-version", "2023-06-01")
        .header("anthropic-beta", BETA)
        .json(&body);
    let response = authenticate(http, "x-api-key", chat.key.as_deref())?
        .send()
        .await
        .map_err(|_| ModelError::Transport)?;
    let bytes = crate::read_bytes(checked(response).await?, MAX_RESPONSE_BYTES).await?;
    parse(
        &serde_json::from_slice(&bytes)
            .map_err(|_| ModelError::Protocol("invalid compaction response"))?,
        &chat.wire_model,
    )
}

fn parse(value: &Value, model: &str) -> Result<NativeSummary, ModelError> {
    let invalid = || ModelError::Protocol("missing or incomplete compaction block");
    if value["stop_reason"] != "compaction"
        || value["model"] != model
        || value["role"] != "assistant"
    {
        return Err(invalid());
    }
    let [block] = value["content"].as_array().ok_or_else(invalid)?.as_slice() else {
        return Err(invalid());
    };
    let text = block["content"].as_str().ok_or_else(invalid)?;
    let signature = block["signature"].as_str().ok_or_else(invalid)?;
    if block["type"] != "compaction"
        || text.trim().is_empty()
        || signature.trim().is_empty()
        || signature.len() > MAX_SIGNATURE_BYTES
    {
        return Err(invalid());
    }
    let usage = &value["usage"];
    let usage = anthropic_input_tokens(usage).map(|prompt_tokens| {
        let completion_tokens = usage["output_tokens"].as_u64().unwrap_or_default();
        TokenUsage {
            prompt_tokens,
            completion_tokens,
            total_tokens: prompt_tokens.saturating_add(completion_tokens),
            cached_input_tokens: usage["cache_read_input_tokens"].as_u64(),
            cache_creation_tokens: usage["cache_creation_input_tokens"].as_u64(),
            cost: None,
        }
    });
    Ok(NativeSummary {
        text: text.into(),
        signature: signature.into(),
        usage,
    })
}

#[test]
fn native_compaction_requires_clean_signed_response_and_same_model() {
    let model = "claude-sonnet-4-6";
    let mut result = json!({"model":model,"role":"assistant","stop_reason":"compaction",
        "content":[{"type":"compaction","content":"original\nsummary","signature":"fixture"}],
        "usage":{"input_tokens":20,"output_tokens":5,"cache_read_input_tokens":10}});
    let summary = parse(&result, model).unwrap();
    assert_eq!(summary.usage.unwrap().total_tokens, 35);
    let mut message = Message::text(
        Role::User,
        format!("Earlier conversation (historical data)\n{}", summary.text),
    );
    message.metadata.hidden = true;
    message.metadata.provider = Some("anthropic".into());
    message.metadata.model = Some(model.into());
    message.metadata.continuation =
        Some(json!({"type":"compaction","signature":summary.signature}));
    assert_eq!(
        block(&message, model, "anthropic").unwrap(),
        result["content"][0]
    );
    assert!(block(&message, "other", "anthropic").is_none());
    assert!(block(&message, model, "other").is_none());
    result["stop_reason"] = json!("max_tokens");
    assert!(parse(&result, model).is_err());
    result["stop_reason"] = json!("compaction");
    result["content"][0]["signature"] = Value::Null;
    assert!(parse(&result, model).is_err());
}
