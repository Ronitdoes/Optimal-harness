use crate::model::{BoxFuture, ToolCall};
use serde::{Deserialize, Deserializer, Serialize, de};
use serde_json::{Map, Value, json};
use std::{collections::BTreeMap, fmt};
use tokio_util::sync::CancellationToken;

/// Tool schemas describe closed objects with scalar, enum, and array fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldType {
    String,
    Integer,
    Number,
    Boolean,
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
            Self::Enum(_) => "string",
            Self::StringArray | Self::ObjectArray(_) => "array",
        }
    }

    fn json_schema(self) -> Value {
        match self {
            Self::String | Self::Integer | Self::Number | Self::Boolean => {
                json!({ "type": self.json_type() })
            }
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

#[derive(Debug, Clone)]
pub struct Field {
    pub kind: FieldType,
    pub required: bool,
}

#[derive(Debug, Clone)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub fields: BTreeMap<String, Field>,
}

impl ToolDefinition {
    pub fn schema(&self) -> Value {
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
        json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false
        })
    }

    pub(crate) fn validate(&self, call: &ToolCall) -> Result<ValidatedCall, ToolError> {
        let Arguments(arguments) =
            serde_json::from_str(&call.arguments).map_err(|_| ToolError::InvalidJson)?;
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
        Ok(ValidatedCall {
            id: call.id.clone(),
            name: call.name.clone(),
            arguments,
        })
    }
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

impl<'de> Deserialize<'de> for Arguments {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ArgumentVisitor;
        impl<'de> de::Visitor<'de> for ArgumentVisitor {
            type Value = Arguments;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an object with unique keys")
            }

            fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<Arguments, A::Error> {
                let mut arguments = Map::new();
                while let Some((key, value)) = map.next_entry()? {
                    if arguments.insert(key, value).is_some() {
                        return Err(de::Error::custom("duplicate argument"));
                    }
                }
                Ok(Arguments(arguments))
            }
        }
        deserializer.deserialize_map(ArgumentVisitor)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    #[error("tool was not offered to the model")]
    UnknownTool,
    #[error("Plan mode keeps the live workspace read-only. Use inspect_command if offered. To run commands against the live workspace, exit Plan mode and select a permission setting with shell access.")]
    PlanShellRestricted,
    #[error("tool arguments must be a valid JSON object with unique keys")]
    InvalidJson,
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
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ValidatedCall {
    id: String,
    name: String,
    arguments: Map<String, Value>,
}

impl ValidatedCall {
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
    NotADirectory,
    StartLineOutOfRange,
    InvalidByteOffset,
    PreviewMissing,
    PreviewStale,
    PreviewPathOutsideCopy,
    PreviewIsolationUnavailable,
    PermissionAuditTooLarge,
    PermissionAuditTimedOut,
}

impl ToolOutcome {
    pub(crate) fn category(&self) -> &'static str {
        match self {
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

pub trait ToolPolicy: Send + Sync {
    fn unoffered_tool(&self, _name: &str) -> ToolError {
        ToolError::UnknownTool
    }
    fn authorize<'a>(&'a self, call: &'a ValidatedCall) -> BoxFuture<'a, Decision>;

    /// Decide a manual approval when the session has no approval journal.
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

pub trait ToolRegistry: Send + Sync {
    fn definitions(&self) -> &[ToolDefinition];

    /// Mark a validated call as independent of other read-only calls in the batch.
    fn supports_parallel(&self, _call: &ValidatedCall) -> bool {
        false
    }

    fn execute<'a>(
        &'a self,
        call: &'a ValidatedCall,
        cancellation: &'a CancellationToken,
    ) -> BoxFuture<'a, ToolOutcome>;

    /// Release run-scoped resources after the terminal state has been published.
    fn finish_run(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }

    /// A cooperative registry can return effects that committed just as a run stopped.
    fn awaits_cancellation(&self) -> bool {
        false
    }
}
