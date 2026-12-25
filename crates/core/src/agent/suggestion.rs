use super::{
    RunError, RunLimits, RunState,
    context::{self, Budget, Prompt},
};
use crate::{
    model::{
        FinishReason, Message, ModelCapabilities, ReasoningEffort, ReasoningSetting, Role,
        ToolChoice,
    },
    session::Checkpoint,
    tools::ToolDefinition,
};
use std::time::Duration;

pub const MAX_OUTPUT_TOKENS: u64 = 128;
pub const MANDATORY_REASONING_MAX_OUTPUT_TOKENS: u64 = 512;
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(4);
pub const MAX_SUGGESTION_WORDS: usize = 60;
pub const MAX_SUGGESTION_CHARS: usize = 480;

pub const SUGGESTION_INSTRUCTION: &str = "Based on the conversation above, suggest the single most likely useful next prompt the user would send next. Write in the same language as the conversation. Return plain text on one line, concise (around 50 to 60 words at most), with no surrounding quotes, markdown fences, labels, or explanation. If there is no sensible next step, return an empty response.";

pub fn instruction_message() -> Message {
    Message::text(Role::User, SUGGESTION_INSTRUCTION)
}

fn effort_rank(effort: ReasoningEffort) -> u8 {
    match effort {
        ReasoningEffort::Minimal => 0,
        ReasoningEffort::Low => 1,
        ReasoningEffort::Medium => 2,
        ReasoningEffort::High => 3,
        ReasoningEffort::Xhigh => 4,
        ReasoningEffort::Max => 5,
    }
}

pub fn resolve_generation_settings(capabilities: &ModelCapabilities) -> (ReasoningSetting, u64) {
    let Some(reasoning) = capabilities.reasoning.as_ref() else {
        return (ReasoningSetting::Auto, MAX_OUTPUT_TOKENS);
    };
    if reasoning.mandatory {
        let setting = reasoning
            .efforts
            .iter()
            .copied()
            .min_by_key(|effort| effort_rank(*effort))
            .map_or(ReasoningSetting::Auto, ReasoningSetting::Effort);
        return (setting, MANDATORY_REASONING_MAX_OUTPUT_TOKENS);
    }
    if reasoning.allows(ReasoningSetting::Off) {
        return (ReasoningSetting::Off, MAX_OUTPUT_TOKENS);
    }
    (ReasoningSetting::Auto, MAX_OUTPUT_TOKENS)
}

pub fn is_run_qualifying(state: RunState, error: Option<&RunError>) -> bool {
    match state {
        RunState::Completed | RunState::Cancelled | RunState::LimitReached => true,
        RunState::Failed => matches!(
            error,
            Some(
                RunError::Tool { .. } | RunError::ToolRecoveryStopped(_) | RunError::IncompletePlan
            )
        ),
        RunState::Idle
        | RunState::PreparingContext
        | RunState::WaitingForModel
        | RunState::StreamingResponse
        | RunState::ValidatingTools
        | RunState::AwaitingApproval
        | RunState::WaitingForUser
        | RunState::ExecutingTools
        | RunState::RecordingResults
        | RunState::Interrupted => false,
    }
}

fn strip_code_fence(text: &str) -> &str {
    let trimmed = text.trim();
    if let Some(after_open) = trimmed.strip_prefix("```")
        && let Some(inner) = after_open.strip_suffix("```")
    {
        let inner = if let Some((first_line, rest)) = inner.split_once('\n') {
            if first_line
                .trim()
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+'))
            {
                rest
            } else {
                inner
            }
        } else {
            inner
        };
        if !inner.contains("```") {
            return inner.trim();
        }
    }
    trimmed
}

fn strip_wrapping_quotes(mut text: &str) -> &str {
    const PAIRS: [(char, char); 4] = [
        ('"', '"'),
        ('\'', '\''),
        ('\u{201c}', '\u{201d}'),
        ('\u{2018}', '\u{2019}'),
    ];
    loop {
        let trimmed = text.trim();
        let mut chars = trimmed.chars();
        let (Some(first), Some(last)) = (chars.next(), chars.next_back()) else {
            return trimmed;
        };
        if PAIRS.contains(&(first, last)) {
            text = &trimmed[first.len_utf8()..trimmed.len() - last.len_utf8()];
        } else {
            return trimmed;
        }
    }
}

pub fn sanitize_and_validate(
    raw: &str,
    had_tool_calls: bool,
    finish_reason: Option<&FinishReason>,
) -> Option<String> {
    if had_tool_calls || finish_reason != Some(&FinishReason::Stop) {
        return None;
    }
    if raw
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return None;
    }
    let unfenced = strip_code_fence(raw);
    let unquoted = strip_wrapping_quotes(unfenced);
    let cleaned = unquoted.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.is_empty() {
        return None;
    }
    if cleaned.split_whitespace().count() > MAX_SUGGESTION_WORDS {
        return None;
    }
    if cleaned.chars().count() > MAX_SUGGESTION_CHARS {
        return None;
    }
    Some(cleaned)
}

pub struct SuggestionRequestContext<'a> {
    pub provider: &'a str,
    pub model: &'a str,
    pub history: &'a [Message],
    pub checkpoint: Option<&'a Checkpoint>,
    pub instructions: &'a [Message],
    pub tools: &'a [ToolDefinition],
    pub capabilities: &'a ModelCapabilities,
    pub limits: &'a RunLimits,
    pub can_omit_output: bool,
    pub reasoning: ReasoningSetting,
    pub max_output_tokens: u64,
    pub task_start: Option<usize>,
}

pub fn prepare_messages_without_compaction(
    ctx: SuggestionRequestContext<'_>,
) -> Option<Vec<Message>> {
    if ctx.history.is_empty() {
        return None;
    }
    let budget = Budget::resolve(ctx.limits, ctx.capabilities, ctx.can_omit_output);
    let task_start = ctx.task_start.unwrap_or_else(|| {
        ctx.history
            .iter()
            .rposition(|message| message.role == Role::User)
            .unwrap_or(ctx.history.len())
    });
    let mut messages = context::assemble(ctx.history, ctx.instructions, task_start, ctx.checkpoint);
    messages.push(instruction_message());
    let prompt = Prompt {
        provider: ctx.provider,
        model: ctx.model,
        instructions: ctx.instructions,
        tools: ctx.tools,
        choice: Some(ToolChoice::None),
        retrieval: false,
        task_start: Some(task_start),
        reasoning: ctx.reasoning,
    };
    let input = context::estimate(&messages, &prompt, true);
    if input > budget.input_limit() {
        return None;
    }
    if input.saturating_add(ctx.max_output_tokens) > budget.room() {
        return None;
    }
    Some(messages)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ModelError, ReasoningCapabilities, TokenLimits};
    use crate::tools::ToolError;

    fn caps(reasoning: Option<ReasoningCapabilities>, context_tokens: u64) -> ModelCapabilities {
        ModelCapabilities {
            id: "test-model".into(),
            supports_tools: true,
            supports_reasoning: reasoning.is_some(),
            reasoning,
            input_modalities: vec!["text".into()],
            output_modalities: vec!["text".into()],
            context_tokens: Some(context_tokens),
            max_input_tokens: None,
            max_output_tokens: Some(4096),
        }
    }

    #[test]
    fn sanitizes_whitespace_quotes_and_code_fences() {
        assert_eq!(
            sanitize_and_validate(
                "  \"Run the unit tests\nand check clippy\"  ",
                false,
                Some(&FinishReason::Stop)
            ),
            Some("Run the unit tests and check clippy".into())
        );
        assert_eq!(
            sanitize_and_validate(
                "```text\nAdd regression tests for the edge case\n```",
                false,
                Some(&FinishReason::Stop)
            ),
            Some("Add regression tests for the edge case".into())
        );
        assert_eq!(
            sanitize_and_validate("‘Update the docs’", false, Some(&FinishReason::Stop)),
            Some("Update the docs".into())
        );
        assert_eq!(
            sanitize_and_validate("\"'Nested quotes'\"", false, Some(&FinishReason::Stop)),
            Some("Nested quotes".into())
        );
    }

    #[test]
    fn rejects_invalid_outcomes_control_chars_and_empty_replies() {
        assert_eq!(
            sanitize_and_validate("", false, Some(&FinishReason::Stop)),
            None
        );
        assert_eq!(
            sanitize_and_validate("   \n\t  ", false, Some(&FinishReason::Stop)),
            None
        );
        assert_eq!(
            sanitize_and_validate("\"\"", false, Some(&FinishReason::Stop)),
            None
        );
        assert_eq!(
            sanitize_and_validate("Run tests", true, Some(&FinishReason::Stop)),
            None
        );
        assert_eq!(
            sanitize_and_validate("Run tests", false, Some(&FinishReason::Length)),
            None
        );
        assert_eq!(
            sanitize_and_validate("Run tests", false, Some(&FinishReason::ToolCalls)),
            None
        );
        assert_eq!(
            sanitize_and_validate("Run tests", false, Some(&FinishReason::ContentFilter)),
            None
        );
        assert_eq!(sanitize_and_validate("Run tests", false, None), None);
        assert_eq!(
            sanitize_and_validate("Run\x1b[31m tests", false, Some(&FinishReason::Stop)),
            None
        );
        assert_eq!(
            sanitize_and_validate("Run\0tests", false, Some(&FinishReason::Stop)),
            None
        );
    }

    #[test]
    fn enforces_word_and_char_boundaries_without_truncating() {
        let sixty = vec!["word"; MAX_SUGGESTION_WORDS].join(" ");
        assert_eq!(
            sanitize_and_validate(&sixty, false, Some(&FinishReason::Stop)),
            Some(sixty)
        );
        let sixty_one = vec!["word"; MAX_SUGGESTION_WORDS + 1].join(" ");
        assert_eq!(
            sanitize_and_validate(&sixty_one, false, Some(&FinishReason::Stop)),
            None
        );
        let exact_chars = "é".repeat(MAX_SUGGESTION_CHARS);
        assert_eq!(
            sanitize_and_validate(&exact_chars, false, Some(&FinishReason::Stop)),
            Some(exact_chars)
        );
        let over_chars = "é".repeat(MAX_SUGGESTION_CHARS + 1);
        assert_eq!(
            sanitize_and_validate(&over_chars, false, Some(&FinishReason::Stop)),
            None
        );
    }

    #[test]
    fn resolves_generation_settings_for_optional_and_mandatory_reasoning() {
        assert_eq!(
            resolve_generation_settings(&caps(None, 8192)),
            (ReasoningSetting::Auto, MAX_OUTPUT_TOKENS)
        );
        let optional = caps(
            Some(ReasoningCapabilities {
                mandatory: false,
                efforts: vec![ReasoningEffort::High, ReasoningEffort::Low],
                default_effort: Some(ReasoningEffort::High),
                default_enabled: Some(true),
            }),
            8192,
        );
        assert_eq!(
            resolve_generation_settings(&optional),
            (ReasoningSetting::Off, MAX_OUTPUT_TOKENS)
        );
        let mandatory = caps(
            Some(ReasoningCapabilities {
                mandatory: true,
                efforts: vec![
                    ReasoningEffort::High,
                    ReasoningEffort::Medium,
                    ReasoningEffort::Low,
                ],
                default_effort: Some(ReasoningEffort::High),
                default_enabled: Some(true),
            }),
            8192,
        );
        assert_eq!(
            resolve_generation_settings(&mandatory),
            (
                ReasoningSetting::Effort(ReasoningEffort::Low),
                MANDATORY_REASONING_MAX_OUTPUT_TOKENS
            )
        );
        let mandatory_no_efforts = caps(
            Some(ReasoningCapabilities {
                mandatory: true,
                efforts: vec![],
                default_effort: None,
                default_enabled: Some(true),
            }),
            8192,
        );
        assert_eq!(
            resolve_generation_settings(&mandatory_no_efforts),
            (
                ReasoningSetting::Auto,
                MANDATORY_REASONING_MAX_OUTPUT_TOKENS
            )
        );
    }

    #[test]
    fn run_qualification_matches_design_matrix() {
        assert!(is_run_qualifying(RunState::Completed, None));
        assert!(is_run_qualifying(
            RunState::Cancelled,
            Some(&RunError::Cancelled)
        ));
        assert!(is_run_qualifying(
            RunState::LimitReached,
            Some(&RunError::Limit("wall time"))
        ));
        assert!(is_run_qualifying(
            RunState::Failed,
            Some(&RunError::Tool {
                tool: "read_file".into(),
                source: ToolError::InvalidArguments("bad".into()),
            })
        ));
        assert!(is_run_qualifying(
            RunState::Failed,
            Some(&RunError::ToolRecoveryStopped("exhausted"))
        ));
        assert!(is_run_qualifying(
            RunState::Failed,
            Some(&RunError::IncompletePlan)
        ));
        assert!(!is_run_qualifying(
            RunState::WaitingForUser,
            Some(&RunError::SuspendedForUser)
        ));
        assert!(!is_run_qualifying(
            RunState::Interrupted,
            Some(&RunError::Model(ModelError::Interrupted))
        ));
        assert!(!is_run_qualifying(
            RunState::Failed,
            Some(&RunError::Model(ModelError::Transport))
        ));
        assert!(!is_run_qualifying(
            RunState::Failed,
            Some(&RunError::Filtered)
        ));
        assert!(!is_run_qualifying(
            RunState::Failed,
            Some(&RunError::UnsupportedFinish)
        ));
        assert!(!is_run_qualifying(
            RunState::Failed,
            Some(&RunError::Truncated)
        ));
    }

    #[test]
    fn prepares_messages_only_when_conversation_fits_without_compaction() {
        let model = caps(None, 2048);
        let limits = RunLimits {
            tokens: TokenLimits::default(),
            ..RunLimits::default()
        };
        let history = vec![
            Message::text(Role::User, "Hello"),
            Message::text(Role::Assistant, "Hi!"),
        ];
        let instructions = vec![Message::text(Role::System, "Be helpful.")];
        let prepared = prepare_messages_without_compaction(SuggestionRequestContext {
            provider: "test",
            model: "test-model",
            history: &history,
            checkpoint: None,
            instructions: &instructions,
            tools: &[],
            capabilities: &model,
            limits: &limits,
            can_omit_output: false,
            reasoning: ReasoningSetting::Auto,
            max_output_tokens: MAX_OUTPUT_TOKENS,
            task_start: None,
        })
        .unwrap();
        assert_eq!(prepared.len(), 4);
        assert_eq!(prepared.last().unwrap().role, Role::User);
        assert_eq!(
            prepare_messages_without_compaction(SuggestionRequestContext {
                provider: "test",
                model: "test-model",
                history: &[],
                checkpoint: None,
                instructions: &instructions,
                tools: &[],
                capabilities: &model,
                limits: &limits,
                can_omit_output: false,
                reasoning: ReasoningSetting::Auto,
                max_output_tokens: MAX_OUTPUT_TOKENS,
                task_start: None,
            }),
            None
        );

        let tiny = caps(None, 160);
        let long_history = vec![Message::text(Role::User, "x".repeat(1000))];
        assert_eq!(
            prepare_messages_without_compaction(SuggestionRequestContext {
                provider: "test",
                model: "test-model",
                history: &long_history,
                checkpoint: None,
                instructions: &instructions,
                tools: &[],
                capabilities: &tiny,
                limits: &limits,
                can_omit_output: false,
                reasoning: ReasoningSetting::Auto,
                max_output_tokens: MAX_OUTPUT_TOKENS,
                task_start: None,
            }),
            None
        );
    }
}
