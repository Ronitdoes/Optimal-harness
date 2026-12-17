use super::*;

impl Agent<'_> {
    pub(super) fn bind_calls(
        &self,
        history: &[Message],
        assistant: &Message,
        tools: &[ToolDefinition],
    ) -> Result<Vec<BoundCall>, RunError> {
        let calls: Vec<_> = assistant
            .content
            .iter()
            .filter_map(|block| match block {
                Content::ToolCall(call) => Some(call),
                _ => None,
            })
            .collect();
        let validated = Run::validate_calls(&calls, tools, self.policy)?;
        for call in &validated {
            if call
                .dotenv_targets()
                .any(|name| !dotenv_requested(history, name))
            {
                return Err(RunError::Tool {
                    tool: diagnostic_name(call.name()),
                    source: ToolError::DotenvNotRequested,
                });
            }
        }
        Ok(validated
            .into_iter()
            .map(|call| BoundCall {
                manual: call.targets_dotenv()
                    || (!is_harness_tool(call.name()) && self.policy.requires_approval(&call)),
                call,
            })
            .collect())
    }
}
pub(super) fn is_harness_tool(name: &str) -> bool {
    matches!(
        name,
        context::READ_OUTPUT
            | crate::planning::FINISH_DISCUSSION
            | context::records::READ
            | context::records::SEARCH
            | MANAGE_TASKS_TOOL
            | SUBMIT_PLAN_TOOL
            | ASK_USER
    )
}

impl Run<'_> {
    pub(super) fn validate_calls(
        calls: &[&ToolCall],
        tools: &[ToolDefinition],
        policy: &dyn ToolPolicy,
    ) -> Result<Vec<ValidatedCall>, RunError> {
        let mut ids = BTreeSet::new();
        let mut validated = Vec::with_capacity(calls.len());
        for call in calls {
            if !ids.insert(&call.id) {
                return Err(ModelError::Protocol("duplicate tool call id").into());
            }
            let tool = tools
                .iter()
                .find(|tool| tool.name == call.name)
                .ok_or_else(|| RunError::Tool {
                    tool: diagnostic_name(&call.name),
                    source: policy.unoffered_tool(&call.name),
                })?;
            let valid = tool.validate(call).map_err(|source| RunError::Tool {
                tool: diagnostic_name(&tool.name),
                source,
            })?;
            if valid.name() == ASK_USER {
                QuestionForm::from_call(&valid).map_err(|message| RunError::Tool {
                    tool: ASK_USER.into(),
                    source: ToolError::InvalidArguments(message),
                })?;
            }
            validated.push(valid);
        }
        Ok(validated)
    }
}

// Only user text can establish intent. A tool result or a prior turn cannot grant access.
fn dotenv_requested(history: &[Message], name: &str) -> bool {
    let Some(user) = history.iter().rev().find(|m| m.role == Role::User) else {
        return false;
    };
    let name = name.to_ascii_lowercase();
    user.content.iter().any(|part| {
        let Content::Text { text } = part else {
            return false;
        };
        let lower = text.to_ascii_lowercase();
        lower.split(['\n', ';', '!', '?']).any(|line| {
            let words = line
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .collect::<Vec<_>>();
            line.match_indices(&name).any(|(i, _)| {
                let before = line[..i].chars().next_back();
                let after = line[i + name.len()..].chars().next();
                before.is_none_or(|c| !c.is_alphanumeric() && !matches!(c, '_' | '-' | '.'))
                    && after.is_none_or(|c| !c.is_alphanumeric() && !matches!(c, '_' | '-'))
                    && !line[i + name.len()..]
                        .strip_prefix('.')
                        .is_some_and(|rest| rest.starts_with(|c: char| c.is_alphanumeric()))
            }) && !words.iter().any(|w| {
                matches!(
                    *w,
                    "not"
                        | "never"
                        | "avoid"
                        | "without"
                        | "except"
                        | "ignore"
                        | "skip"
                        | "don"
                        | "dont"
                        | "no"
                )
            }) && words.iter().any(|w| {
                matches!(
                    *w,
                    "read"
                        | "open"
                        | "access"
                        | "check"
                        | "inspect"
                        | "view"
                        | "show"
                        | "list"
                        | "search"
                        | "find"
                        | "review"
                        | "use"
                        | "load"
                        | "compare"
                        | "diff"
                        | "edit"
                        | "change"
                        | "update"
                        | "modify"
                        | "write"
                        | "create"
                        | "add"
                        | "set"
                        | "remove"
                        | "delete"
                        | "fix"
                        | "replace"
                        | "copy"
                        | "print"
                        | "display"
                        | "cat"
                        | "type"
                        | "append"
                        | "validate"
                        | "verify"
                )
            })
        })
    })
}

#[test]
fn dotenv_requires_current_explicit_user_intent() {
    for (text, expected) in [
        ("read .ENV", true),
        ("update config/.env.", true),
        ("inspect .env.example", false),
        ("don't read .env", false),
        ("check configuration", false),
        ("error in .env", false),
    ] {
        assert_eq!(
            dotenv_requested(&[Message::text(Role::User, text)], ".env"),
            expected,
            "{text}"
        );
    }
    let request = [Message::text(Role::User, "read .env.local")];
    assert!(dotenv_requested(&request, ".ENV.LOCAL"));
    assert!(!dotenv_requested(&request, ".env"));
    assert!(!dotenv_requested(&request, ".env.production"));
    assert!(!dotenv_requested(
        &[
            Message::text(Role::User, "read .env"),
            Message::text(Role::User, "check configuration"),
            Message::text(Role::Assistant, "read .env")
        ],
        ".env"
    ));
}
