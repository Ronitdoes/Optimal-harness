use crate::model::{BoxFuture, ToolCall};
use serde::{
    Deserialize, Serialize,
    de::{self, DeserializeSeed},
};
use serde_json::{Map, Value, json};
use std::{collections::BTreeMap, fmt};
use tokio_util::sync::CancellationToken;

pub const COMPUTER_USE_SERVER: &str = "open-computer-use";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldType {
    String,
    Integer,
    Number,
    Boolean,
    Object,
    StringOrObject,
    Enum(&'static [&'static str]),
    StringArray,
    ObjectArray(&'static [(&'static str, FieldType, bool)]),
}

impl FieldType {
    fn json_type(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Integer => "integer",
            Self::Number => "number",
            Self::Boolean => "boolean",
            Self::Object => "object",
            Self::StringOrObject => "string or object",
            Self::Enum(_) => "string",
            Self::StringArray | Self::ObjectArray(_) => "array",
        }
    }

    fn json_schema(self) -> Value {
        match self {
            Self::String | Self::Integer | Self::Number | Self::Boolean | Self::Object => {
                json!({ "type": self.json_type() })
            }
            Self::StringOrObject => json!({ "type": ["string", "object"] }),
            Self::Enum(values) => json!({
                "type": "string",
                "enum": values,
            }),
            Self::StringArray => json!({
                "type": "array",
                "items": { "type": "string" },
            }),
            Self::ObjectArray(fields) => {
                let mut properties = Map::new();
                let mut required = Vec::new();
                for &(name, kind, is_required) in fields {
                    properties.insert(name.to_owned(), kind.json_schema());
                    if is_required {
                        required.push(Value::String(name.to_owned()));
                    }
                }
                json!({
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": properties,
                        "required": required,
                        "additionalProperties": false,
                    }
                })
            }
        }
    }

    fn validate_value(self, name: &str, value: &Value) -> Result<(), ToolError> {
        match self {
            Self::String => {
                if value.is_string() {
                    Ok(())
                } else {
                    Err(ToolError::WrongType {
                        name: diagnostic_name(name),
                        expected: self.json_type(),
                    })
                }
            }
            Self::Integer => {
                if value.is_i64() || value.is_u64() {
                    Ok(())
                } else {
                    Err(ToolError::WrongType {
                        name: diagnostic_name(name),
                        expected: self.json_type(),
                    })
                }
            }
            Self::Number => {
                if value.is_number() {
                    Ok(())
                } else {
                    Err(ToolError::WrongType {
                        name: diagnostic_name(name),
                        expected: self.json_type(),
                    })
                }
            }
            Self::Boolean => {
                if value.is_boolean() {
                    Ok(())
                } else {
                    Err(ToolError::WrongType {
                        name: diagnostic_name(name),
                        expected: self.json_type(),
                    })
                }
            }
            Self::Object | Self::StringOrObject => {
                if value.is_object() || (self == Self::StringOrObject && value.is_string()) {
                    Ok(())
                } else {
                    Err(ToolError::WrongType {
                        name: diagnostic_name(name),
                        expected: self.json_type(),
                    })
                }
            }
            Self::Enum(allowed) => {
                let Some(text) = value.as_str() else {
                    return Err(ToolError::WrongType {
                        name: diagnostic_name(name),
                        expected: "string",
                    });
                };
                if allowed.contains(&text) {
                    Ok(())
                } else {
                    Err(ToolError::InvalidValue {
                        name: diagnostic_name(name),
                        allowed: allowed.join(", "),
                    })
                }
            }
            Self::StringArray => {
                let Some(items) = value.as_array() else {
                    return Err(ToolError::WrongType {
                        name: diagnostic_name(name),
                        expected: "array",
                    });
                };
                for item in items {
                    if !item.is_string() {
                        return Err(ToolError::WrongType {
                            name: diagnostic_name(name),
                            expected: "array of strings",
                        });
                    }
                }
                Ok(())
            }
            Self::ObjectArray(fields) => {
                let Some(items) = value.as_array() else {
                    return Err(ToolError::WrongType {
                        name: diagnostic_name(name),
                        expected: "array",
                    });
                };
                for item in items {
                    let Some(object) = item.as_object() else {
                        return Err(ToolError::WrongType {
                            name: diagnostic_name(name),
                            expected: "array of objects",
                        });
                    };
                    for (key, val) in object {
                        let Some((_, kind, _)) = fields.iter().find(|&&(f, _, _)| f == key) else {
                            return Err(ToolError::UnknownField(diagnostic_name(key)));
                        };
                        kind.validate_value(key, val)?;
                    }
                    for &(field_name, _, required) in fields {
                        if required && !object.contains_key(field_name) {
                            return Err(ToolError::MissingField(diagnostic_name(field_name)));
                        }
                    }
                }
                Ok(())
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub kind: FieldType,
    pub required: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub fields: BTreeMap<String, Field>,
}

#[derive(Clone)]
struct CachedSchema {
    value: std::sync::Arc<Value>,
    len: usize,
}

impl ToolDefinition {
    pub fn schema(&self) -> Value {
        self.shared_schema().as_ref().clone()
    }

    fn cached_schema(&self) -> std::sync::Arc<CachedSchema> {
        static SCHEMAS: crate::cache::Cache<BTreeMap<String, Field>, CachedSchema> =
            crate::cache::Cache::new(10);
        if let Some(entry) = SCHEMAS.get(&self.fields) {
            return entry;
        }
        let properties: Map<_, _> = self
            .fields
            .iter()
            .map(|(name, field)| (name.clone(), field.kind.json_schema()))
            .collect();
        let required: Vec<_> = self
            .fields
            .iter()
            .filter_map(|(name, field)| field.required.then_some(name))
            .collect();
        let schema = json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false
        });
        let len = schema.to_string().len();
        let weight = 1024 + len * 12;
        SCHEMAS.insert(
            self.fields.clone(),
            CachedSchema {
                value: std::sync::Arc::new(schema),
                len,
            },
            weight,
        )
    }

    pub fn shared_schema(&self) -> std::sync::Arc<Value> {
        std::sync::Arc::clone(&self.cached_schema().value)
    }

    pub fn shared_schema_len(&self) -> usize {
        self.cached_schema().len
    }

    pub fn validate(&self, call: &ToolCall) -> Result<ValidatedCall, ToolError> {
        let shell_modes = match self.fields.get("shell").map(|field| field.kind) {
            Some(FieldType::Enum(modes)) => Some(modes),
            _ => None,
        };
        let arguments = parse_arguments(call, shell_modes)?;
        for (name, value) in &arguments {
            let field = self
                .fields
                .get(name)
                .ok_or_else(|| ToolError::UnknownField(diagnostic_name(name)))?;
            field.kind.validate_value(name, value)?;
        }
        for (name, field) in &self.fields {
            if field.required && !arguments.contains_key(name) {
                return Err(ToolError::MissingField(diagnostic_name(name)));
            }
        }
        if (call.name == "execute_command"
            || (call.name == "bg_process" && arguments.get("action").is_some_and(|a| a == "start")))
            && shell_modes.is_some_and(|m| m.contains(&"sh"))
        {
            validate_unix_command(&arguments)?;
        }
        let validated = ValidatedCall {
            id: call.id.clone(),
            name: call.name.clone(),
            arguments,
        };
        if validated.name() == crate::subagent::TOOL {
            crate::subagent::parse(&validated)?;
        }
        if crate::browser::is_browser(validated.name()) {
            crate::browser::parse(&validated)?;
        }
        Ok(validated)
    }
}

#[cfg(not(unix))]
pub const SHELL_MODES: &[&str] = &["cmd", "powershell", "pwsh", "argv"];
#[cfg(unix)]
pub const SHELL_MODES: &[&str] = &["sh", "argv"];

fn validate_unix_command(args: &Map<String, Value>) -> Result<(), ToolError> {
    let invalid = |message: &str| ToolError::InvalidArguments(message.into());
    let direct = args
        .get("shell")
        .map_or_else(|| args.contains_key("program"), |m| m == "argv");
    let required = if direct { "program" } else { "command" };
    if args
        .get(required)
        .and_then(Value::as_str)
        .is_none_or(|s| s.trim().is_empty())
        || (direct && args.contains_key("command"))
        || (!direct && (args.contains_key("program") || args.contains_key("args")))
    {
        return Err(invalid(
            "Use sh with command, or argv with program and optional literal args.",
        ));
    }
    if args.values().any(|v| {
        v.as_str().is_some_and(|s| s.contains('\0'))
            || v.as_array().is_some_and(|a| {
                a.iter()
                    .any(|v| v.as_str().is_some_and(|s| s.contains('\0')))
            })
    }) {
        return Err(invalid("Command fields cannot contain NUL bytes."));
    }
    if args
        .get("timeout_seconds")
        .is_some_and(|v| !matches!(v.as_u64(), Some(1..=600)))
    {
        return Err(invalid("Use timeout_seconds between 1 and 600."));
    }
    Ok(())
}

pub(crate) fn parse_arguments(
    call: &ToolCall,
    shell_modes: Option<&[&str]>,
) -> Result<Map<String, Value>, ToolError> {
    let mut duplicate_key = None;
    let mut de = serde_json::Deserializer::from_str(&call.arguments);
    let Arguments(mut arguments) = ArgumentsSeed(&mut duplicate_key)
        .deserialize(&mut de)
        .and_then(|parsed| de.end().map(|()| parsed))
        .map_err(|error| ToolError::InvalidJson {
            detail: match duplicate_key.take() {
                Some(key) => format!("duplicate key `{key}`"),
                None => format!("line {} column {}", error.line(), error.column()),
            },
        })?;
    if matches!(call.name.as_str(), "execute_command" | "bg_process")
        && let Some(modes) = shell_modes
        && let Some(Value::String(shell)) = arguments.get_mut("shell")
    {
        let supplied = shell.trim().to_ascii_lowercase();
        let canonical = modes.iter().find(|mode| {
            supplied == **mode
                || (matches!(**mode, "cmd" | "powershell" | "pwsh")
                    && supplied.strip_suffix(".exe") == Some(*mode))
        });
        match canonical {
            Some(mode) => *shell = (*mode).to_owned(),
            None if !modes.contains(&"cmd") => {
                return Err(ToolError::InvalidArguments(format!(
                    "Unsupported shell. Use {}.",
                    modes.join(", ")
                )));
            }
            None => {
                return Err(ToolError::InvalidArguments(format!(
                    "Unsupported Windows shell. Use {}. For Windows PowerShell set `shell` to `powershell` with `command`. For another installed interpreter use `argv` with `program` and `args` and omit `command`.",
                    modes.join(", ")
                )));
            }
        }
    }
    Ok(arguments)
}

pub(crate) fn diagnostic_name(name: &str) -> String {
    if (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
    {
        name.to_owned()
    } else {
        "<invalid name>".into()
    }
}

struct Arguments(Map<String, Value>);

struct ArgumentsSeed<'a>(&'a mut Option<String>);

impl<'de> DeserializeSeed<'de> for ArgumentsSeed<'_> {
    type Value = Arguments;

    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct ArgumentVisitor<'a>(&'a mut Option<String>);
        impl<'de> de::Visitor<'de> for ArgumentVisitor<'_> {
            type Value = Arguments;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an object with unique keys")
            }

            fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<Arguments, A::Error> {
                let mut arguments = Map::new();
                while let Some((key, value)) = map.next_entry::<String, Value>()? {
                    if arguments.contains_key(&key) {
                        *self.0 = Some(diagnostic_name(&key));
                        return Err(de::Error::custom("duplicate argument"));
                    }
                    arguments.insert(key, value);
                }
                Ok(Arguments(arguments))
            }
        }
        deserializer.deserialize_map(ArgumentVisitor(self.0))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    #[error("tool was not offered to the model")]
    UnknownTool,
    #[error(
        "Protected .env access requires the user to request each exact filename directly in chat, plus separate approval per access. An ask_user answer cannot grant access. Omit this operation and continue independent work, or explain what the user must request."
    )]
    DotenvNotRequested,
    #[error(
        "Plan mode is read-only. Use the available inspection tools and leave implementation for approval."
    )]
    PlanShellRestricted,
    #[error("tool arguments in this turn were not a valid JSON object with unique keys ({detail})")]
    InvalidJson { detail: String },
    #[error("unknown field `{0}`")]
    UnknownField(String),
    #[error("field `{name}` must be a JSON {expected}")]
    WrongType {
        name: String,
        expected: &'static str,
    },
    #[error("field `{name}` must be one of: {allowed}")]
    InvalidValue { name: String, allowed: String },
    #[error("required field `{0}` is missing")]
    MissingField(String),
    #[error("{0}")]
    InvalidArguments(String),
    #[error("{0}")]
    StaleObservation(&'static str),
    #[error("{0}")]
    PreconditionFailed(&'static str),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidatedCall {
    id: String,
    name: String,
    arguments: Map<String, Value>,
}

pub fn protected_dotenv(name: &str) -> bool {
    name.eq_ignore_ascii_case(".env")
        || (name
            .get(..5)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(".env."))
            && !name.eq_ignore_ascii_case(".env.example"))
}

impl ValidatedCall {
    pub fn is_computer_use(&self) -> bool {
        matches!(self.name(), "mcp_list_tools" | "mcp_call")
            && self.arguments.get("server").and_then(Value::as_str) == Some(COMPUTER_USE_SERVER)
    }

    pub fn requires_desktop_approval(&self) -> bool {
        crate::browser::is_browser(self.name()) || self.is_computer_use()
    }

    pub fn matches_issued(&self, issued: &ToolCall) -> bool {
        if self.id != issued.id || self.name != issued.name {
            return false;
        }
        let shell = self.arguments.get("shell").and_then(Value::as_str);
        parse_arguments(issued, shell.as_ref().map(std::slice::from_ref))
            .is_ok_and(|arguments| arguments == self.arguments)
    }

    pub fn targets_dotenv(&self) -> bool {
        self.dotenv_targets().next().is_some()
    }

    pub(crate) fn dotenv_targets(&self) -> impl Iterator<Item = &str> {
        fn path(value: &Value) -> impl Iterator<Item = &str> {
            value
                .as_str()
                .into_iter()
                .flat_map(|s| s.split(['/', '\\']))
                .filter(|name| protected_dotenv(name))
        }
        fn command<'a>(value: &'a Value, names: &mut Vec<&'a str>) {
            match value {
                Value::String(s) => names.extend(
                    s.split(|c: char| c.is_whitespace() || "/\\\"'|&;()<>=$".contains(c))
                        .filter(|name| protected_dotenv(name)),
                ),
                Value::Array(args) => {
                    for arg in args {
                        command(arg, names)
                    }
                }
                Value::Object(obj) => {
                    for arg in obj.values() {
                        command(arg, names)
                    }
                }
                _ => {}
            }
        }
        let mut names = Vec::new();
        for (key, value) in &self.arguments {
            match key.as_str() {
                "path" | "file" | "body_file" | "cwd" => names.extend(path(value)),
                "operations" => {
                    if let Some(ops) = value.as_array() {
                        for op in ops {
                            names.extend(path(&op["path"]));
                        }
                    }
                }
                _ if matches!(self.name(), "execute_command" | "bg_process" | "mcp_call") => {
                    command(value, &mut names)
                }
                _ => {}
            }
        }
        names.into_iter()
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn arguments(&self) -> &Map<String, Value> {
        &self.arguments
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ToolOutcome {
    NotSent {
        code: ToolFailureCode,
        result: Value,
    },
    Success {
        result: Value,
    },
    Applied {
        result: Value,
    },
    Failed {
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<ToolFailureCode>,
    },
    Denied,
    Interrupted {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<Value>,
    },
    Skipped,
    OutputOmitted,
    OutcomeUnknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolFailureCode {
    NotFound,
    PermissionDenied,
    LimitExceeded,
    InvalidArgument,
    RevisionMismatch,
    FileInUse,
    RecoveryRequired,
    EditTextNotFound,
    AmbiguousEdit,
    Conflict,
    DestinationExists,
    NotADirectory,
    IsADirectory,
    DirectoryNotEmpty,
    StartLineOutOfRange,
    InvalidByteOffset,
    InvalidTimeout,
    PreviewMissing,
    PreviewStale,
    PreviewPathOutsideCopy,
    PreviewIsolationUnavailable,
    PermissionAuditTooLarge,
    PermissionAuditTimedOut,
    Busy,
    CleanupUnconfirmed,
    CommandTimeout,
    HttpFailed,
    GitFailed,
    ProgramUnavailable,
    ScopeUnavailable,
}

pub fn unverified_effect(receipt: &Value) -> bool {
    [receipt, &receipt["structuredContent"]]
        .into_iter()
        .any(|data| {
            data["verified"] == false
                || matches!(
                    data["effect"].as_str(),
                    Some(
                        "unverified"
                            | "unverifiable"
                            | "partial"
                            | "suspected_noop"
                            | "outcome_unknown"
                    )
                )
        })
}

impl ToolOutcome {
    pub(crate) fn category(&self) -> &'static str {
        match self {
            Self::NotSent { .. } => "not_sent",
            Self::Success { .. } => "success",
            Self::Applied { .. } => "applied",
            Self::Failed { .. } => "failed",
            Self::Denied => "denied",
            Self::Interrupted { .. } => "interrupted",
            Self::Skipped => "skipped",
            Self::OutputOmitted => "output_omitted",
            Self::OutcomeUnknown => "outcome_unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Allow,
    Deny,
}

pub type ToolOutputSink<'a> = &'a (dyn Fn(&str, &str) + Send + Sync);

pub trait ToolPolicy: Send + Sync {
    fn unoffered_tool(&self, _name: &str) -> ToolError {
        ToolError::UnknownTool
    }
    fn authorize<'a>(&'a self, call: &'a ValidatedCall) -> BoxFuture<'a, Decision>;

    fn approve_ephemeral<'a>(&'a self, _call: &'a ValidatedCall) -> BoxFuture<'a, Decision> {
        Box::pin(async { Decision::Deny })
    }

    fn approval_scope(&self) -> Value {
        Value::Null
    }

    fn requires_approval(&self, _call: &ValidatedCall) -> bool {
        false
    }
}

#[derive(Clone)]
pub struct ProjectInstruction {
    pub path: String,
    pub text: String,
}

pub trait ToolRegistry: Send + Sync {
    fn definitions(&self) -> &[ToolDefinition];

    fn validate_input(
        &self,
        _call: &ValidatedCall,
        _history: &[crate::model::Message],
    ) -> Result<(), ToolError> {
        Ok(())
    }

    fn observation_image(&self, _call_id: &str) -> Option<String> {
        None
    }

    fn subagent_reports(&self, _wait: bool) -> Option<BoxFuture<'_, Vec<crate::model::Message>>> {
        None
    }

    fn stop_subagents(&self) -> Option<BoxFuture<'_, ()>> {
        None
    }

    fn project_instructions(
        &self,
        _task: &[crate::model::Message],
    ) -> BoxFuture<'static, Vec<ProjectInstruction>> {
        Box::pin(std::future::ready(Vec::new()))
    }

    fn supports_parallel(&self, _call: &ValidatedCall) -> bool {
        false
    }

    fn exclusive_path_key(&self, _call: &ValidatedCall) -> Option<String> {
        None
    }

    fn mutation_path_keys(&self, _call: &ValidatedCall) -> Vec<String> {
        Vec::new()
    }

    fn execute<'a>(
        &'a self,
        call: &'a ValidatedCall,
        cancellation: &'a CancellationToken,
    ) -> BoxFuture<'a, ToolOutcome>;

    fn execute_with_output<'a>(
        &'a self,
        call: &'a ValidatedCall,
        cancellation: &'a CancellationToken,
        _on_output: Option<ToolOutputSink<'a>>,
    ) -> BoxFuture<'a, ToolOutcome> {
        self.execute(call, cancellation)
    }

    fn execute_batch_edits<'a>(
        &'a self,
        _calls: &'a [ValidatedCall],
        _cancellation: &'a CancellationToken,
    ) -> Option<BoxFuture<'a, Vec<ToolOutcome>>> {
        None
    }

    fn wait_for_control(&self) -> Option<BoxFuture<'_, ()>> {
        None
    }

    fn finish_run(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }

    fn awaits_cancellation(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_definition() -> ToolDefinition {
        ToolDefinition {
            name: "read_file".into(),
            description: "Read a file".into(),
            fields: [(
                "path".into(),
                Field {
                    kind: FieldType::String,
                    required: true,
                },
            )]
            .into(),
        }
    }

    fn call_with(arguments: &str) -> ToolCall {
        ToolCall {
            id: "call-1".into(),
            name: "read_file".into(),
            arguments: arguments.into(),
        }
    }

    #[test]
    fn malformed_subagent_controls_are_rejected_before_dispatch() {
        let definition = crate::subagent::definition();
        let mut call = call_with(r#"{"action":"stop"}"#);
        call.name = definition.name.clone();
        assert!(definition.validate(&call).is_err());
        call.arguments = r#"{"action":"status"}"#.into();
        assert!(definition.validate(&call).is_ok());
    }

    #[test]
    fn invalid_json_reports_safe_position_and_sanitized_duplicate_keys() {
        let def = read_definition();
        let sentinel = "PRIVATE_SENTINEL_VALUE";

        let truncated = def
            .validate(&call_with(&format!("{{\"path\":\"{sentinel}\"")))
            .unwrap_err();
        assert!(
            matches!(&truncated, ToolError::InvalidJson { detail } if detail == "line 1 column 32"),
            "{truncated:?}"
        );
        assert!(!truncated.to_string().contains(sentinel));

        let trailing = def
            .validate(&call_with(&format!("{{\"path\":\"{sentinel}\"}} trailing")))
            .unwrap_err();
        assert!(
            matches!(&trailing, ToolError::InvalidJson { detail } if detail.starts_with("line 1 column ")),
            "{trailing:?}"
        );
        assert!(!trailing.to_string().contains(sentinel));
        assert!(!trailing.to_string().contains("trailing"));

        let duplicate = def
            .validate(&call_with(&format!(
                "{{\"path\":\"{sentinel}\",\"path\":\"other\"}}"
            )))
            .unwrap_err();
        assert!(
            matches!(&duplicate, ToolError::InvalidJson { detail } if detail == "duplicate key `path`"),
            "{duplicate:?}"
        );
        assert!(!duplicate.to_string().contains(sentinel));

        for non_object in [
            format!("[\"{sentinel}\"]"),
            "null".into(),
            format!("\"{sentinel}\""),
        ] {
            let err = def.validate(&call_with(&non_object)).unwrap_err();
            assert!(
                matches!(&err, ToolError::InvalidJson { detail } if detail.starts_with("line 1 column ")),
                "{err:?}"
            );
            assert!(!err.to_string().contains(sentinel));
        }

        let long_key = "k".repeat(65);
        for unsafe_key in [long_key.as_str(), "bad\\nkey", "secret key"] {
            let raw = format!("{{\"{unsafe_key}\":\"{sentinel}\",\"{unsafe_key}\":\"two\"}}");
            let err = def.validate(&call_with(&raw)).unwrap_err();
            let text = err.to_string();
            assert!(
                matches!(&err, ToolError::InvalidJson { detail } if detail == "duplicate key `<invalid name>`"),
                "{err:?}"
            );
            assert!(!text.contains(unsafe_key), "{text}");
            assert!(!text.contains(sentinel), "{text}");
        }
    }

    #[test]
    fn string_or_object_fields_accept_strings_and_objects_only() {
        let definition = ToolDefinition {
            name: "headers_test".into(),
            description: "Headers".into(),
            fields: [(
                "headers".into(),
                Field {
                    kind: FieldType::StringOrObject,
                    required: true,
                },
            )]
            .into(),
        };
        let schema = definition.schema();
        assert_eq!(
            schema["properties"]["headers"]["type"],
            json!(["string", "object"])
        );
        for arguments in [
            json!({"headers": "{\"X-Test\":\"1\"}"}),
            json!({"headers": {"X-Test": "1"}}),
        ] {
            assert!(
                definition
                    .validate(&ToolCall {
                        id: "c1".into(),
                        name: "headers_test".into(),
                        arguments: arguments.to_string(),
                    })
                    .is_ok()
            );
        }
        let invalid = definition
            .validate(&ToolCall {
                id: "c2".into(),
                name: "headers_test".into(),
                arguments: json!({"headers": ["not", "headers"]}).to_string(),
            })
            .unwrap_err();
        assert!(matches!(invalid, ToolError::WrongType { .. }));
    }
}
