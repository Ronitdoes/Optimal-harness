use super::{IMAGE_TOKENS, Prompt, READ_OUTPUT, estimate_tokens, records, replay_reasoning};
use crate::{
    model::{Content, Message, ReasoningSetting, Role},
    tools::ToolDefinition,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextCategory {
    Shell,
    Files,
    Thinking,
    HttpMedia,
    Planning,
    Messages,
    Notices,
}

impl ContextCategory {
    pub const ALL: [Self; 7] = [
        Self::Shell,
        Self::Files,
        Self::Thinking,
        Self::HttpMedia,
        Self::Planning,
        Self::Messages,
        Self::Notices,
    ];

    pub const fn as_id(self) -> &'static str {
        match self {
            Self::Shell => "shell",
            Self::Files => "files",
            Self::Thinking => "thinking",
            Self::HttpMedia => "http_media",
            Self::Planning => "planning",
            Self::Messages => "messages",
            Self::Notices => "notices",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Shell => "Shell",
            Self::Files => "Files",
            Self::Thinking => "Thinking",
            Self::HttpMedia => "HTTP & Media",
            Self::Planning => "Planning & Q&A",
            Self::Messages => "Messages",
            Self::Notices => "Notices",
        }
    }
}

pub fn classify_tool(name: &str) -> ContextCategory {
    match name {
        "execute_command"
        | "read_command_output"
        | "bg_process"
        | "wait_for"
        | crate::planning::PLAN_SCRATCH_RUN => ContextCategory::Shell,
        "read_file"
        | "list_files"
        | "search"
        | "write_file"
        | "propose_edit"
        | "edit_file"
        | "delete_file"
        | "delete_directory"
        | "batch_file_ops"
        | "git_status"
        | "git_diff"
        | crate::planning::PLAN_SCRATCH_WRITE
        | crate::planning::PLAN_SCRATCH_READ
        | crate::planning::PLAN_SCRATCH_LIST => ContextCategory::Files,
        "http_request"
        | "generate_image"
        | "generate_video"
        | crate::browser::OBSERVE
        | crate::browser::ACT => ContextCategory::HttpMedia,
        "manage_tasks" | "submit_plan" | "ask_user" | crate::subagent::TOOL => {
            ContextCategory::Planning
        }
        READ_OUTPUT | records::READ | records::SEARCH => ContextCategory::Notices,
        _ => ContextCategory::Notices,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextSetupItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub name: String,
    pub tokens: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextSetupSnapshot {
    #[serde(default)]
    pub tools: Vec<ContextSetupItem>,
    #[serde(default)]
    pub instructions: Vec<ContextSetupItem>,
    #[serde(default)]
    pub tool_tokens: u64,
    #[serde(default)]
    pub instruction_tokens: u64,
    #[serde(default)]
    pub framing_tokens: u64,
}

impl ContextSetupSnapshot {
    pub fn total_tokens(&self) -> u64 {
        self.tool_tokens
            .saturating_add(self.instruction_tokens)
            .saturating_add(self.framing_tokens)
    }
}

fn instruction_label(index: usize, message: &Message) -> String {
    let text = message
        .content
        .iter()
        .find_map(|part| match part {
            Content::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .unwrap_or_default()
        .trim();
    if message.role == Role::User && text.starts_with(super::PROJECT_SOURCE) {
        text.lines().next().unwrap_or_default().to_owned()
    } else if text == super::PROJECT_POLICY {
        "Project guidance policy".into()
    } else if text.starts_with("For multi-step tasks, use `manage_tasks`")
        || text.starts_with("Create a task list with `manage_tasks`")
        || text.starts_with("Write one short, user-facing sentence")
    {
        "Agent guidance".into()
    } else if text.contains("plan_submission") || text.contains("# Planning") || index == 0 {
        if message.role == Role::System && text.len() > 80 {
            "Agent guidance".into()
        } else {
            format!("Instruction {}", index + 1)
        }
    } else if text.starts_with("Local paths may be workspace-relative")
        || text.starts_with("Use exact local paths, absolute or relative")
    {
        "Path & secret policy".into()
    } else if text.starts_with("Investigate first. Use ask_user") {
        "Clarification rules".into()
    } else if text.starts_with("To inspect or update Optimal's provider/model catalog") {
        "Catalog management".into()
    } else if text.starts_with("Commands run as the Windows user")
        || text.starts_with("Use sh with command for /bin/sh")
    {
        "Shell guidance".into()
    } else if text.starts_with("Shell commands and tests are unavailable") {
        "Shell unavailable notice".into()
    } else if text.starts_with("The user approved the following implementation plan") {
        "Approved plan context".into()
    } else if text.starts_with("Revise the previous plan") {
        "Plan revision context".into()
    } else if text.starts_with("The previous response hit its output limit") {
        "Output limit recovery".into()
    } else if text.starts_with("The last two tool batches only reread") {
        "Repeated reads notice".into()
    } else if text.starts_with("Invalid tool call (")
        || text.starts_with("New tool proposal")
        || text.starts_with("Your last proposed tool batch (omitted from history")
        || text.starts_with("Your previous response contained no visible text")
    {
        "Tool retry feedback".into()
    } else if text.starts_with("The workspace changed.")
        || text.starts_with("Some batch items failed.")
        || text.starts_with("A previous operation may have executed.")
        || text.starts_with("A file revision changed.")
        || text.starts_with("Search coverage is incomplete.")
        || text.starts_with("The operation did not confirm")
    {
        "Evidence guidance".into()
    } else if text.starts_with("No calls were executed.")
        || text.starts_with("The previous turn")
        || text.starts_with("Before giving a final answer")
        || text.starts_with("The task list still has")
    {
        "Turn guidance".into()
    } else {
        format!("Instruction {}", index + 1)
    }
}

pub fn context_preview(text: &str) -> String {
    const MAX_PREVIEW_BYTES: usize = 16 * 1024;
    if text.len() > MAX_PREVIEW_BYTES {
        format!(
            "{}\n\n[Preview truncated]",
            &text[..text.floor_char_boundary(MAX_PREVIEW_BYTES)]
        )
    } else {
        text.to_owned()
    }
}

pub fn estimate_setup(instructions: &[Message], tools: &[ToolDefinition]) -> ContextSetupSnapshot {
    let tool_items: Vec<ContextSetupItem> = tools
        .iter()
        .map(|tool| {
            let tokens = 16
                + estimate_tokens(
                    tool.name.len() + tool.description.len() + tool.shared_schema_len(),
                );
            ContextSetupItem {
                detail: None,
                name: tool.name.clone(),
                tokens,
            }
        })
        .collect();
    let tool_tokens = tool_items.iter().map(|item| item.tokens).sum();

    let instruction_items: Vec<ContextSetupItem> = instructions
        .iter()
        .enumerate()
        .map(|(index, message)| {
            let bytes: usize = message
                .content
                .iter()
                .map(|part| match part {
                    Content::Text { text } => text.len(),
                    Content::Image { .. } => 0,
                    Content::Reasoning { text } => text.len(),
                    Content::ToolCall(call) => {
                        call.id.len() + call.name.len() + call.arguments.len() + 16
                    }
                    Content::ToolResult { call_id, result } => {
                        call_id.len() + result.to_string().len()
                    }
                })
                .sum();
            let images: u64 = message
                .content
                .iter()
                .filter(|part| matches!(part, Content::Image { .. }))
                .count() as u64
                * IMAGE_TOKENS;
            ContextSetupItem {
                detail: message.content.iter().find_map(|part| match part {
                    Content::Text { text } => Some(context_preview(text)),
                    _ => None,
                }),
                name: instruction_label(index, message),
                tokens: 16 + images + estimate_tokens(bytes),
            }
        })
        .collect();
    let instruction_tokens = instruction_items.iter().map(|item| item.tokens).sum();

    ContextSetupSnapshot {
        tools: tool_items,
        instructions: instruction_items,
        tool_tokens,
        instruction_tokens,
        framing_tokens: 16,
    }
}

pub fn compaction_threshold_tokens(
    window_tokens: u64,
    input_limit_tokens: Option<u64>,
    reserve_tokens: u64,
    fixed_tokens: u64,
) -> Option<u64> {
    if window_tokens == 0 {
        return None;
    }
    let room = window_tokens.saturating_sub(window_tokens.div_ceil(100));
    let input_limit = input_limit_tokens
        .filter(|&n| n > 0)
        .unwrap_or(window_tokens)
        .min(room.saturating_sub(1));
    let target = input_limit.min(room.saturating_sub(reserve_tokens));
    if target <= fixed_tokens {
        return Some(target);
    }
    let usable_delta = target.saturating_sub(fixed_tokens);
    Some(fixed_tokens.saturating_add((usable_delta as u128 * 80 / 100) as u64))
}

#[derive(Debug, Clone)]
pub struct MessagePartTokens {
    pub content_index: Option<usize>,
    pub category: ContextCategory,
    pub tokens: u64,
    pub is_input: bool,
    pub call_id: Option<String>,
    pub detail_label: Option<String>,
    pub is_tool_call: bool,
    pub is_tool_result: bool,
}

#[derive(Debug, Clone, Default)]
pub struct MessageTokens {
    pub parts: Vec<MessagePartTokens>,
    pub framing_tokens: u64,
    pub excluded_reasoning_tokens: u64,
}

fn short_tool_detail(name: &str, args_raw: &str) -> String {
    let parsed: Option<Value> = serde_json::from_str(args_raw).ok();
    if let Some(args) = parsed {
        if let Some(path) = args.get("path").and_then(Value::as_str) {
            return format!("{name}: {path}");
        }
        if let Some(cmd) = args.get("command").and_then(Value::as_str) {
            let trimmed = cmd.lines().next().unwrap_or(cmd).trim();
            let clipped = if trimmed.chars().count() > 48 {
                let end = trimmed.floor_char_boundary(48);
                format!("{}…", &trimmed[..end])
            } else {
                trimmed.to_owned()
            };
            return format!("{name}: {clipped}");
        }
        if let Some(pattern) = args.get("pattern").and_then(Value::as_str) {
            return format!("{name}: {pattern}");
        }
        if let Some(url) = args.get("url").and_then(Value::as_str) {
            return format!("{name}: {url}");
        }
        if let Some(action) = args.get("action").and_then(Value::as_str) {
            return format!("{name}: {action}");
        }
    }
    name.to_owned()
}

pub fn estimate_message_parts(
    message: &Message,
    provider: Option<&str>,
    model: Option<&str>,
    tool_names: &std::collections::HashMap<String, String>,
) -> MessageTokens {
    if message.is_incomplete() {
        return MessageTokens::default();
    }
    let dummy_prompt;
    let replay = if let (Some(provider), Some(model)) = (provider, model) {
        dummy_prompt = Prompt {
            provider,
            model,
            instructions: &[],
            tools: &[],
            choice: None,
            retrieval: false,
            task_start: None,
            reasoning: ReasoningSetting::Auto,
        };
        replay_reasoning(message, &dummy_prompt)
    } else {
        true
    };
    let mut out = MessageTokens {
        parts: Vec::new(),
        framing_tokens: 16,
        excluded_reasoning_tokens: 0,
    };
    let mut attached_index = 0usize;
    for (idx, part) in message.content.iter().enumerate() {
        match part {
            Content::Text { text } => {
                let tokens = estimate_tokens(text.len());
                if tokens == 0 {
                    continue;
                }
                let (category, label) = if message.metadata.subagent {
                    (ContextCategory::Planning, Some("Subagent output".into()))
                } else if message.metadata.hidden {
                    (
                        ContextCategory::Notices,
                        Some("Hidden system notice".into()),
                    )
                } else if message.role == Role::System || message.role == Role::Developer {
                    (ContextCategory::Notices, Some("System notice".into()))
                } else if idx > 0
                    && message.role == Role::User
                    && text.trim_start().starts_with("Attached file ")
                {
                    let name = message
                        .metadata
                        .attachments
                        .get(attached_index)
                        .cloned()
                        .unwrap_or_else(|| "attachment".into());
                    attached_index += 1;
                    (ContextCategory::Files, Some(format!("Attached: {name}")))
                } else {
                    let who = match message.role {
                        Role::User => "User prompt",
                        Role::Assistant => "Assistant reply",
                        _ => "Message",
                    };
                    (ContextCategory::Messages, Some(who.into()))
                };
                out.parts.push(MessagePartTokens {
                    content_index: Some(idx),
                    category,
                    tokens,
                    is_input: message.role != Role::Assistant,
                    call_id: None,
                    detail_label: label,
                    is_tool_call: false,
                    is_tool_result: false,
                });
            }
            Content::Image { .. } => {
                let name = message
                    .metadata
                    .attachments
                    .get(attached_index)
                    .cloned()
                    .unwrap_or_else(|| "image".into());
                attached_index += 1;
                out.parts.push(MessagePartTokens {
                    content_index: Some(idx),
                    category: ContextCategory::Files,
                    tokens: IMAGE_TOKENS,
                    is_input: true,
                    call_id: None,
                    detail_label: Some(format!("Image: {name}")),
                    is_tool_call: false,
                    is_tool_result: false,
                });
            }
            Content::Reasoning { text } => {
                let tokens = estimate_tokens(text.len());
                if tokens == 0 {
                    continue;
                }
                if replay && message.metadata.continuation.is_none() {
                    out.parts.push(MessagePartTokens {
                        content_index: Some(idx),
                        category: ContextCategory::Thinking,
                        tokens,
                        is_input: false,
                        call_id: None,
                        detail_label: Some("Reasoning".into()),
                        is_tool_call: false,
                        is_tool_result: false,
                    });
                } else if !replay {
                    out.excluded_reasoning_tokens =
                        out.excluded_reasoning_tokens.saturating_add(tokens);
                }
            }
            Content::ToolCall(call) => {
                let bytes = call.id.len() + call.name.len() + call.arguments.len() + 16;
                let category = classify_tool(&call.name);
                out.parts.push(MessagePartTokens {
                    content_index: Some(idx),
                    category,
                    tokens: estimate_tokens(bytes),
                    is_input: true,
                    call_id: Some(call.id.clone()),
                    detail_label: Some(short_tool_detail(&call.name, &call.arguments)),
                    is_tool_call: true,
                    is_tool_result: false,
                });
            }
            Content::ToolResult { call_id, result } => {
                let bytes = call_id.len() + result.to_string().len();
                let name = tool_names.get(call_id).map(String::as_str).unwrap_or("");
                let category = classify_tool(name);
                let label = if name.is_empty() {
                    "Tool result".into()
                } else {
                    format!("{name} output")
                };
                out.parts.push(MessagePartTokens {
                    content_index: Some(idx),
                    category,
                    tokens: estimate_tokens(bytes),
                    is_input: false,
                    call_id: Some(call_id.clone()),
                    detail_label: Some(label),
                    is_tool_call: false,
                    is_tool_result: true,
                });
            }
        }
    }
    if replay && let Some(details) = &message.metadata.continuation {
        let tokens = estimate_tokens(details.to_string().len());
        if tokens > 0 {
            out.parts.push(MessagePartTokens {
                content_index: None,
                category: ContextCategory::Thinking,
                tokens,
                is_input: false,
                call_id: None,
                detail_label: Some("Reasoning continuation".into()),
                is_tool_call: false,
                is_tool_result: false,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{TokenUsage, ToolCall};
    use crate::tools::{Field, FieldType};

    #[test]
    fn classifies_all_registered_optimal_tools() {
        for tool in [
            "execute_command",
            "read_command_output",
            "bg_process",
            "wait_for",
        ] {
            assert_eq!(classify_tool(tool), ContextCategory::Shell);
        }
        for tool in [
            "read_file",
            "list_files",
            "search",
            "write_file",
            "propose_edit",
            "edit_file",
            "delete_file",
            "delete_directory",
            "batch_file_ops",
            "git_status",
            "git_diff",
        ] {
            assert_eq!(classify_tool(tool), ContextCategory::Files);
        }
        for tool in ["http_request", "generate_image", "generate_video"] {
            assert_eq!(classify_tool(tool), ContextCategory::HttpMedia);
        }
        for tool in ["manage_tasks", "submit_plan", "ask_user"] {
            assert_eq!(classify_tool(tool), ContextCategory::Planning);
        }
        for tool in [READ_OUTPUT, records::READ, records::SEARCH] {
            assert_eq!(classify_tool(tool), ContextCategory::Notices);
        }
    }

    #[test]
    fn estimate_setup_matches_context_fixed_cost() {
        let instructions = vec![
            Message::text(Role::System, "Create a task list with `manage_tasks`."),
            Message::text(
                Role::System,
                "Local paths may be workspace-relative or absolute.",
            ),
        ];
        let tools = vec![ToolDefinition {
            name: "read_file".into(),
            description: "Read a UTF-8 file.".into(),
            fields: [(
                "path".into(),
                Field {
                    kind: FieldType::String,
                    required: true,
                },
            )]
            .into(),
        }];
        let snapshot = estimate_setup(&instructions, &tools);
        let prompt = Prompt {
            provider: "fixture",
            model: "fixture",
            instructions: &instructions,
            tools: &tools,
            choice: None,
            retrieval: false,
            task_start: None,
            reasoning: ReasoningSetting::Auto,
        };
        assert_eq!(snapshot.total_tokens(), super::super::fixed_cost(&prompt));
        assert_eq!(snapshot.instructions[0].name, "Agent guidance");
        assert_eq!(snapshot.instructions[1].name, "Path & secret policy");
    }

    #[test]
    fn token_usage_deserializes_legacy_and_roundtrips_cache_fields() {
        let legacy: TokenUsage = serde_json::from_str(
            r#"{"prompt_tokens":100,"completion_tokens":20,"total_tokens":120}"#,
        )
        .unwrap();
        assert_eq!(legacy.cached_input_tokens, None);
        assert_eq!(legacy.cache_creation_tokens, None);

        let serialized_legacy = serde_json::to_string(&legacy).unwrap();
        assert!(!serialized_legacy.contains("cached_input_tokens"));

        let cached = TokenUsage {
            prompt_tokens: 1000,
            completion_tokens: 50,
            total_tokens: 1050,
            cached_input_tokens: Some(800),
            cache_creation_tokens: Some(100),
            cost: None,
        };
        let encoded = serde_json::to_string(&cached).unwrap();
        let decoded: TokenUsage = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, cached);
    }

    #[test]
    fn compaction_threshold_matches_compactor_due() {
        let window = 100_000;
        let reserve = 25_000;
        let fixed = 4_000;
        let threshold = compaction_threshold_tokens(window, None, reserve, fixed).unwrap();
        let room = window - window.div_ceil(100);
        let target = room - reserve;
        assert!(!super::super::compactor::due(threshold - 1, target, fixed));
        assert!(super::super::compactor::due(threshold + 1, target, fixed));
    }

    #[test]
    fn message_parts_inherit_tool_call_category_and_gate_reasoning() {
        let mut map = std::collections::HashMap::new();
        map.insert("c1".into(), "execute_command".into());
        let call_msg = Message {
            role: Role::Assistant,
            content: vec![
                Content::Reasoning {
                    text: "thinking about it".into(),
                },
                Content::ToolCall(ToolCall {
                    id: "c1".into(),
                    name: "execute_command".into(),
                    arguments: r#"{"command":"dir"}"#.into(),
                }),
            ],
            metadata: crate::model::MessageMetadata {
                provider: Some("anthropic".into()),
                model: Some("claude".into()),
                ..Default::default()
            },
        };
        let same_model = estimate_message_parts(&call_msg, Some("anthropic"), Some("claude"), &map);
        assert_eq!(same_model.excluded_reasoning_tokens, 0);
        assert!(
            same_model
                .parts
                .iter()
                .any(|p| p.category == ContextCategory::Thinking)
        );
        let other_model = estimate_message_parts(&call_msg, Some("openai"), Some("gpt"), &map);
        assert!(other_model.excluded_reasoning_tokens > 0);
        assert!(
            !other_model
                .parts
                .iter()
                .any(|p| p.category == ContextCategory::Thinking)
        );

        let result_msg = Message {
            role: Role::Tool,
            content: vec![Content::ToolResult {
                call_id: "c1".into(),
                result: serde_json::json!({"status": "success", "stdout": "hello"}),
            }],
            metadata: Default::default(),
        };
        let res = estimate_message_parts(&result_msg, Some("anthropic"), Some("claude"), &map);
        assert_eq!(res.parts.len(), 1);
        assert_eq!(res.parts[0].category, ContextCategory::Shell);
        assert!(!res.parts[0].is_input);
    }

    #[test]
    fn instruction_labels_cover_catalog_and_dynamic_guidance() {
        assert_eq!(
            instruction_label(
                3,
                &Message::text(
                    Role::System,
                    "To inspect or update Optimal's provider/model catalog live without restarting: use inspect_catalog."
                )
            ),
            "Catalog management"
        );
        assert_eq!(
            instruction_label(
                5,
                &Message::text(
                    Role::System,
                    "The workspace changed. Earlier checks do not verify the current revision."
                )
            ),
            "Evidence guidance"
        );
    }
}
