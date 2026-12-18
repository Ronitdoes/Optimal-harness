use super::*;

pub(super) enum Binding {
    Ready(Vec<BoundCall>),
    Rejected(Vec<(usize, RunError)>),
}

impl Agent<'_> {
    pub(super) fn bind_calls(
        &self,
        history: &[Message],
        assistant: &Message,
        tools: &[ToolDefinition],
    ) -> Binding {
        let mut ids = BTreeSet::new();
        let mut validated = Vec::new();
        let mut errors = Vec::new();
        for (index, call) in assistant
            .content
            .iter()
            .filter_map(|block| match block {
                Content::ToolCall(call) => Some(call),
                _ => None,
            })
            .enumerate()
        {
            let checked = if ids.insert(&call.id) {
                self.validate_call(history, call, tools)
            } else {
                Err(ToolError::InvalidArguments(
                    "duplicate tool call id. Give each call a unique ID.".into(),
                ))
            };
            match checked {
                Ok(call) => validated.push(call),
                Err(source) => errors.push((
                    index + 1,
                    RunError::Tool {
                        tool: diagnostic_name(&call.name),
                        source,
                    },
                )),
            }
        }
        if !errors.is_empty() {
            return Binding::Rejected(errors);
        }
        Binding::Ready(
            validated
                .into_iter()
                .map(|call| BoundCall {
                    manual: call.targets_dotenv()
                        || (!is_harness_tool(call.name()) && self.policy.requires_approval(&call)),
                    call,
                })
                .collect(),
        )
    }

    fn validate_call(
        &self,
        history: &[Message],
        call: &ToolCall,
        tools: &[ToolDefinition],
    ) -> Result<ValidatedCall, ToolError> {
        let tool = tools
            .iter()
            .find(|tool| tool.name == call.name)
            .ok_or_else(|| self.policy.unoffered_tool(&call.name))?;
        let valid = tool.validate(call)?;
        if valid.name() == ASK_USER {
            QuestionForm::from_call(&valid).map_err(ToolError::InvalidArguments)?;
        }
        if valid
            .dotenv_targets()
            .any(|name| !dotenv_requested(history, name))
        {
            return Err(ToolError::DotenvNotRequested);
        }
        Ok(valid)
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
