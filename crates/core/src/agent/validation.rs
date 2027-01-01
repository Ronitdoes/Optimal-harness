use super::*;

pub(super) struct BindingError {
    pub(super) position: usize,
    pub(super) call_id: String,
    pub(super) error: RunError,
}

pub(super) enum Binding {
    Ready(Vec<BoundCall>),
    Rejected(Vec<BindingError>),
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
                Err(source) => errors.push(BindingError {
                    position: index + 1,
                    call_id: call.id.clone(),
                    error: RunError::Tool {
                        tool: diagnostic_name(&call.name),
                        source,
                    },
                }),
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
        self.tools.validate_input(&valid, history)?;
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

pub(super) fn call_summary(calls: &[BoundCall]) -> String {
    calls
        .iter()
        .map(|entry| format!("{} ({})", entry.call.id(), entry.call.name()))
        .collect::<Vec<_>>()
        .join(", ")
}

pub(super) fn same_path_conflict(tools: &dyn ToolRegistry, calls: &[BoundCall]) -> Option<String> {
    let mut seen = std::collections::BTreeMap::<String, (String, String)>::new();
    for entry in calls {
        let call = &entry.call;
        for key in tools.mutation_path_keys(call) {
            if let Some((first_id, first_name)) = seen.get(&key) {
                let display_path = key.strip_prefix(r"\\?\").unwrap_or(&key);
                return Some(format!(
                    "Your last proposed tool batch (omitted from history; earlier tool results above still stand) was rejected before execution because multiple mutating tool calls ({first_id}: {first_name} and {}: {}) target the same path '{display_path}'. No calls from that proposed batch were executed. Issue one mutation, then re-read the file before the next.",
                    call.id(),
                    call.name()
                ));
            }
            seen.insert(key, (call.id().to_owned(), call.name().to_owned()));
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

const MAX_DESKTOP_BATCH: usize = 8;

fn desktop_sequence_error(calls: &[BoundCall]) -> Option<String> {
    if calls.len() <= 1
        || !calls
            .iter()
            .any(|entry| entry.call.requires_desktop_approval())
    {
        return None;
    }
    if calls.len() > MAX_DESKTOP_BATCH {
        return Some(format!(
            "Send at most {MAX_DESKTOP_BATCH} browser or computer operations together. No calls ran."
        ));
    }
    if calls
        .iter()
        .any(|e| e.call.is_computer_use() && e.call.name() == "mcp_list_tools")
    {
        return Some("No calls ran. Load the computer-use skill alone for the built-in catalog. Only discover missing tools with mcp_list_tools in a separate response.".into());
    }
    let browser = crate::browser::is_browser(calls[0].call.name());
    for (index, entry) in calls.iter().enumerate() {
        let call = &entry.call;
        let args = call.arguments();
        let last = index + 1 == calls.len();
        if browser {
            if !crate::browser::is_browser(call.name())
                || (index > 0 && call.name() == crate::browser::ACT && args["action"] != "new_tab")
                || (!last && args.get("screenshot").is_some_and(|v| v == true))
            {
                return Some("Start with a single browser operation. Only new_tab or browser_observe can follow it. Request an image last. No calls ran.".into());
            }
        } else if !call.is_computer_use()
            || call.name() != "mcp_call"
            || (index > 0
                && !matches!(
                    args.get("tool").and_then(serde_json::Value::as_str),
                    Some("list_apps" | "list_windows" | "get_app_state" | "query")
                ))
            || (!last
                && args
                    .get("arguments")
                    .is_some_and(|v| v["include_screenshot"] == true))
        {
            return Some("Group only Computer Use calls. Put any launch or input first, followed by inspections only. Request an image last. No calls ran.".into());
        }
    }
    None
}

pub(super) fn duplicate_calls_in_batch(calls: &[BoundCall]) -> Option<String> {
    if let Some(error) = desktop_sequence_error(calls) {
        return Some(error);
    }
    let mut seen = std::collections::BTreeMap::new();
    for entry in calls {
        let call = &entry.call;
        let guard = match call.name() {
            crate::subagent::TOOL | "mcp_call" | crate::browser::ACT | crate::browser::OBSERVE => {
                true
            }
            "http_request" => evidence::mutation(call.name(), call.arguments()),
            name => is_harness_tool(name),
        };
        if !guard {
            continue;
        }
        let key = evidence::fingerprint(call.name(), call.arguments(), None);
        if let Some((first_id, first_name)) = seen.get(&key) {
            return Some(format!(
                "Your last proposed tool batch (omitted from history; earlier tool results above still stand) repeated the same {first_name} call ({first_id} and {}). No calls from that proposed batch were executed. Send each distinct call once, or combine related work into one call.",
                call.id()
            ));
        }
        seen.insert(key, (call.id().to_owned(), call.name().to_owned()));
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
    let Some(user) = history.iter().rev().find(|m| m.is_user_prompt()) else {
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
    fn http_retry_settings_do_not_create_a_different_mutation() {
        let def = definition(
            "http_request",
            &[
                ("method", FieldType::String, true),
                ("url", FieldType::String, true),
                ("timeout_seconds", FieldType::Integer, false),
                ("body", FieldType::String, false),
            ],
        );
        let a = bound(
            &def,
            "a",
            json!({"method":"POST","url":"http://localhost/submit","body":"one"}),
        );
        let b = bound(
            &def,
            "b",
            json!({"method":"post","url":"http://localhost/submit#section","body":"one","timeout_seconds":10}),
        );
        let read = bound(
            &def,
            "read",
            json!({"method":"GET","url":"http://localhost/submit"}),
        );
        let other = bound(
            &def,
            "c",
            json!({"method":"POST","url":"http://localhost/submit","body":"two"}),
        );
        let mut ledger = evidence::Ledger::default();
        ledger.observe(
            0,
            "a",
            "http_request",
            a.call.arguments(),
            &json!({"status":"outcome_unknown"}),
            false,
        );
        ledger.advance();
        assert!(ledger.replay_warning(std::slice::from_ref(&b)).is_some());
        assert!(
            ledger
                .replay_warning(std::slice::from_ref(&other))
                .is_none()
        );
        assert!(duplicate_calls_in_batch(&[a.clone(), b]).is_some());
        assert!(duplicate_calls_in_batch(&[a, other]).is_none());
        assert!(duplicate_calls_in_batch(&[read.clone(), read]).is_none());
    }

    #[test]
    fn reordered_mcp_arguments_cannot_repeat_an_uncertain_operation() {
        let mcp = definition(
            "mcp_call",
            &[
                ("tool", FieldType::String, true),
                ("arguments", FieldType::Object, true),
            ],
        );
        let send = bound(
            &mcp,
            "a",
            json!({"tool":"send","arguments":{"recipient":"fixture","body":"one"}}),
        );
        let retry = bound(
            &mcp,
            "b",
            json!({"arguments":{"body":"one","recipient":"fixture"},"tool":"send"}),
        );
        let other = bound(
            &mcp,
            "c",
            json!({"tool":"send","arguments":{"recipient":"fixture","body":"two"}}),
        );
        let mut ledger = evidence::Ledger::default();
        ledger.observe(
            0,
            "a",
            send.call.name(),
            send.call.arguments(),
            &json!({"status":"outcome_unknown"}),
            false,
        );
        assert!(
            ledger
                .replay_warning(std::slice::from_ref(&retry))
                .is_some()
        );
        assert!(
            ledger
                .replay_warning(std::slice::from_ref(&other))
                .is_none()
        );
        assert!(duplicate_calls_in_batch(&[send.clone(), retry]).is_some());
        assert!(duplicate_calls_in_batch(&[send, other]).is_none());
    }

    #[test]
    fn desktop_sequences_require_fresh_targets_and_bounded_distinct_calls() {
        let [observe, act] = crate::browser::for_model(true);
        let tab = |i| {
            bound(
                &act,
                &format!("tab{i}"),
                json!({"action":"new_tab","url":format!("https://example.org/{i}")}),
            )
        };
        let read = bound(&observe, "read", json!({"screenshot":true}));
        let click = bound(
            &act,
            "click",
            json!({"action":"click","observation_id":"old","ref":1}),
        );
        let check = |calls: &[BoundCall]| duplicate_calls_in_batch(calls).is_none();
        assert!(check(&[tab(1), tab(2), read.clone()]));
        assert!(check(&[click.clone(), read.clone()]));
        assert!(!check(&[tab(1), click.clone()]));
        assert!(!check(&[read.clone(), click]));
        assert!(!check(&[tab(1), tab(1)]));
        assert!(check(&(0..8).map(tab).collect::<Vec<_>>()));
        assert!(!check(&(0..9).map(tab).collect::<Vec<_>>()));
        let mcp = definition(
            "mcp_call",
            &[
                ("server", FieldType::String, true),
                ("tool", FieldType::String, true),
            ],
        );
        let desktop = |tool: &str| {
            bound(
                &mcp,
                tool,
                json!({"server":crate::tools::COMPUTER_USE_SERVER,"tool":tool}),
            )
        };
        assert!(check(&[desktop("open_app"), desktop("get_app_state")]));
        assert!(check(&[
            desktop("list_apps"),
            desktop("list_windows"),
            desktop("get_app_state")
        ]));
        assert!(check(&[desktop("click"), desktop("get_app_state")]));
        assert!(!check(&[desktop("get_app_state"), desktop("click")]));
        assert!(!check(&[desktop("click"), desktop("type_text")]));
        assert!(!check(&[desktop("list_apps"), read]));
    }

    #[test]
    fn computer_use_must_be_the_only_operation_in_a_batch() {
        let mcp = definition("mcp_call", &[("server", FieldType::String, true)]);
        let ordinary = bound(&mcp, "a", json!({"server":"notes"}));
        let desktop = bound(
            &mcp,
            "b",
            json!({"server":crate::tools::COMPUTER_USE_SERVER}),
        );
        assert!(duplicate_calls_in_batch(std::slice::from_ref(&desktop)).is_none());
        assert!(duplicate_calls_in_batch(&[ordinary.clone(), desktop]).is_some());
        assert!(
            duplicate_calls_in_batch(&[ordinary, bound(&mcp, "c", json!({"server":"files"}))])
                .is_none()
        );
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
        let conflict = same_path_conflict(&tools, &same).unwrap();
        assert!(conflict.contains("same path"), "{conflict}");
        assert!(conflict.contains("a: edit_file"), "{conflict}");
        assert!(conflict.contains("b: edit_file"), "{conflict}");
        assert!(conflict.contains("one.txt"), "{conflict}");
        assert!(conflict.contains("omitted from history"), "{conflict}");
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
        let dup = duplicate_calls_in_batch(&repeated).unwrap();
        assert!(dup.contains("same manage_tasks call"), "{dup}");
        assert!(dup.contains("a and b"), "{dup}");
        assert!(dup.contains("omitted from history"), "{dup}");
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
