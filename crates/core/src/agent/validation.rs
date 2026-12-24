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

pub(super) fn same_path_conflict(tools: &dyn ToolRegistry, calls: &[BoundCall]) -> Option<String> {
    let mut seen = std::collections::BTreeMap::<String, String>::new();
    for entry in calls {
        let call = &entry.call;
        for key in tools.mutation_path_keys(call) {
            if let Some(first) = seen.get(&key) {
                return Some(format!(
                    "Multiple mutating tool calls ({first} and {}) target the same path in one batch. No calls were executed. Issue one mutation, then re-read the file before the next.",
                    call.name()
                ));
            }
            seen.insert(key, call.name().to_owned());
        }
    }
    None
}

fn identical_call_key(call: &ValidatedCall) -> String {
    format!(
        "{}:{}",
        call.name(),
        serde_json::to_string(call.arguments()).unwrap_or_default()
    )
}

pub(super) fn duplicate_calls_in_batch(calls: &[BoundCall]) -> Option<String> {
    let mut seen = std::collections::BTreeMap::<String, String>::new();
    for entry in calls {
        let call = &entry.call;
        if !is_harness_tool(call.name()) {
            continue;
        }
        let key = identical_call_key(call);
        if let Some(first) = seen.get(&key) {
            return Some(format!(
                "The batch repeated the same {first} call more than once. No calls were executed. Send each distinct call once, or combine related work into one call."
            ));
        }
        seen.insert(key, call.name().to_owned());
    }
    None
}

fn repeat_exempt(call: &ValidatedCall) -> bool {
    matches!(
        call.name(),
        "list_files"
            | "search"
            | "git_status"
            | "git_diff"
            | "wait_for"
            | "inspect_catalog"
            | "fetch_provider_models"
    ) || call.name().starts_with("read_")
        || (call.name() == "bg_process"
            && matches!(
                call.arguments()
                    .get("action")
                    .and_then(serde_json::Value::as_str),
                Some("list" | "logs" | "port_owner")
            ))
}

pub(super) fn repeat_signature(calls: &[BoundCall]) -> Option<Vec<String>> {
    if calls.is_empty()
        || calls
            .iter()
            .any(|entry| !is_harness_tool(entry.call.name()) || repeat_exempt(&entry.call))
    {
        return None;
    }
    Some(
        calls
            .iter()
            .map(|entry| identical_call_key(&entry.call))
            .collect(),
    )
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

#[cfg(test)]
mod batch_guard_tests {
    use super::*;
    use crate::model::{BoxFuture, ToolCall};
    use crate::tools::{Field, FieldType};
    use serde_json::{Value, json};
    use std::collections::BTreeMap;

    struct GuardTools {
        definitions: Vec<ToolDefinition>,
    }

    impl ToolRegistry for GuardTools {
        fn definitions(&self) -> &[ToolDefinition] {
            &self.definitions
        }

        fn mutation_path_keys(&self, call: &ValidatedCall) -> Vec<String> {
            if matches!(call.name(), "edit_file" | "write_file" | "delete_file") {
                call.arguments()
                    .get("path")
                    .and_then(Value::as_str)
                    .map(|path| vec![path.to_owned()])
                    .unwrap_or_default()
            } else {
                Vec::new()
            }
        }

        fn execute<'a>(
            &'a self,
            _call: &'a ValidatedCall,
            _cancel: &'a CancellationToken,
        ) -> BoxFuture<'a, ToolOutcome> {
            Box::pin(async { ToolOutcome::Success { result: json!({}) } })
        }
    }

    fn definition(name: &str, fields: &[(&str, FieldType, bool)]) -> ToolDefinition {
        ToolDefinition {
            name: name.into(),
            description: String::new(),
            fields: fields
                .iter()
                .map(|&(name, kind, required)| (name.to_owned(), Field { kind, required }))
                .collect::<BTreeMap<_, _>>(),
        }
    }

    fn bound(def: &ToolDefinition, id: &str, args: Value) -> BoundCall {
        BoundCall {
            manual: false,
            call: def
                .validate(&ToolCall {
                    id: id.into(),
                    name: def.name.clone(),
                    arguments: args.to_string(),
                })
                .unwrap(),
        }
    }

    #[test]
    fn same_path_conflicts_block_two_mutations_but_allow_distinct_paths() {
        let edit = definition("edit_file", &[("path", FieldType::String, true)]);
        let tools = GuardTools {
            definitions: vec![edit.clone()],
        };
        let same = vec![
            bound(&edit, "a", json!({"path": "one.txt"})),
            bound(&edit, "b", json!({"path": "one.txt"})),
        ];
        assert!(
            same_path_conflict(&tools, &same)
                .unwrap()
                .contains("same path")
        );
        let distinct = vec![
            bound(&edit, "a", json!({"path": "one.txt"})),
            bound(&edit, "b", json!({"path": "two.txt"})),
        ];
        assert_eq!(same_path_conflict(&tools, &distinct), None);
        assert_eq!(duplicate_calls_in_batch(&distinct), None);
        let harness = definition("manage_tasks", &[("value", FieldType::Integer, true)]);
        let repeated = vec![
            bound(&harness, "a", json!({"value": 1})),
            bound(&harness, "b", json!({"value": 1})),
        ];
        assert!(
            duplicate_calls_in_batch(&repeated)
                .unwrap()
                .contains("same manage_tasks call")
        );
        assert_eq!(duplicate_calls_in_batch(&same), None);
    }

    #[test]
    fn repeat_signature_tracks_non_read_batches_and_resets_on_difference() {
        let probe = definition("manage_tasks", &[("value", FieldType::Integer, true)]);
        let read = definition("read_file", &[("path", FieldType::String, true)]);
        let same = vec![
            bound(&probe, "a", json!({"value": 1})),
            bound(&probe, "b", json!({"value": 1})),
        ];
        let different = vec![bound(&probe, "a", json!({"value": 2}))];
        let mut guard = RepeatGuard::default();
        assert_eq!(guard.observe(repeat_signature(&same)), 1);
        assert_eq!(guard.observe(repeat_signature(&same)), 2);
        assert_eq!(guard.observe(repeat_signature(&different)), 1);
        guard.reset();
        assert_eq!(guard.observe(repeat_signature(&same)), 1);
        let only_read = vec![bound(&read, "a", json!({"path": "one.txt"}))];
        assert_eq!(repeat_signature(&only_read), None);
        assert_eq!(guard.observe(repeat_signature(&only_read)), 0);
    }
}
