use crate::model::{BoxFuture, ToolCall};
use serde::{Deserialize, Deserializer, Serialize, de};
use serde_json::{Map, Value, json};
use std::{collections::BTreeMap, fmt};
use tokio_util::sync::CancellationToken;

/// Phase 1 tool schemas describe closed objects with scalar fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldType {
    String,
    Integer,
    Number,
    Boolean,
}

impl FieldType {
    fn json_type(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Integer => "integer",
            Self::Number => "number",
            Self::Boolean => "boolean",
        }
    }

    fn accepts(self, value: &Value) -> bool {
        match self {
            Self::String => value.is_string(),
            Self::Integer => value.is_i64() || value.is_u64(),
            Self::Number => value.is_number(),
            Self::Boolean => value.is_boolean(),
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
            .map(|(name, field)| (name.clone(), json!({ "type": field.kind.json_type() })))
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
            let field = self.fields.get(name).ok_or(ToolError::UnknownField)?;
            if !field.kind.accepts(value) {
                return Err(ToolError::WrongType(name.clone()));
            }
        }
        for (name, field) in &self.fields {
            if field.required && !arguments.contains_key(name) {
                return Err(ToolError::MissingField(name.clone()));
            }
        }
        Ok(ValidatedCall {
            id: call.id.clone(),
            name: call.name.clone(),
            arguments,
        })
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
    #[error("tool arguments must be a valid JSON object with unique keys")]
    InvalidJson,
    #[error("tool arguments contain an unknown field")]
    UnknownField,
    #[error("tool argument {0} has the wrong type")]
    WrongType(String),
    #[error("required tool argument {0} is missing")]
    MissingField(String),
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
    Interrupted,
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
}

impl ToolOutcome {
    pub(crate) fn category(&self) -> &'static str {
        match self {
            Self::Success { .. } => "success",
            Self::Applied { .. } => "applied",
            Self::Failed { .. } => "failed",
            Self::Denied => "denied",
            Self::Interrupted => "interrupted",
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
