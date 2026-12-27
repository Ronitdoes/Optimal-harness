use crate::tools::{Field, FieldType, ToolDefinition, ValidatedCall};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    time::{SystemTime, UNIX_EPOCH},
};

pub const MANAGE_TASKS_TOOL: &str = "manage_tasks";
pub const SUBMIT_PLAN_TOOL: &str = "submit_plan";
pub const FINISH_DISCUSSION: &str = "finish_discussion";
pub const PLAN_SCRATCH_WRITE: &str = "plan_scratch_write";
pub const PLAN_SCRATCH_READ: &str = "plan_scratch_read";
pub const PLAN_SCRATCH_LIST: &str = "plan_scratch_list";
pub const PLAN_SCRATCH_RUN: &str = "plan_scratch_run";

pub fn discussion_definition() -> ToolDefinition {
    ToolDefinition {
        name: FINISH_DISCUSSION.into(),
        description: "Answer a purely informational question in Plan mode. Use alone. Never use for a change request, plan, revision, or unresolved decision.".into(),
        fields: [("answer".into(), Field { kind: FieldType::String, required: true })].into(),
    }
}

pub fn plan_tool_allowed(name: &str) -> bool {
    matches!(
        name,
        "skill"
            | "read_file"
            | "list_files"
            | "search"
            | "git_status"
            | "git_diff"
            | "read_tool_output"
            | "read_compacted_record"
            | "search_compacted_history"
            | "inspect_catalog"
            | "fetch_provider_models"
            | PLAN_SCRATCH_WRITE
            | PLAN_SCRATCH_READ
            | PLAN_SCRATCH_LIST
            | PLAN_SCRATCH_RUN
            | MANAGE_TASKS_TOOL
            | SUBMIT_PLAN_TOOL
            | FINISH_DISCUSSION
            | crate::questions::ASK_USER
            | crate::subagent::TOOL
    )
}

pub const MAX_TASKS_PER_LIST: usize = 64;
pub const MAX_TASK_DESCRIPTION_BYTES: usize = 1024;
pub const MAX_PLAN_TITLE_BYTES: usize = 256;
pub const MAX_PLAN_CONTENT_BYTES: usize = 512 * 1024;
pub const OPEN_TASK_EXAMPLE_LIMIT: usize = 8;

const TASK_ACTIONS: &[&str] = &["create", "add", "update", "reorder"];
const TASK_STATUSES: &[&str] = &["pending", "in_progress", "completed", "failed", "skipped"];
const PLAN_TOOL_STATUSES: &[&str] = &["drafting", "awaiting_approval"];
const TASK_ITEM_FIELDS: &[(&str, FieldType, bool)] = &[
    ("id", FieldType::String, false),
    ("description", FieldType::String, false),
    ("status", FieldType::Enum(TASK_STATUSES), false),
    ("failure_reason", FieldType::String, false),
];

pub fn now_millis() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(i64::MAX)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    #[default]
    Pending,
    InProgress,
    Completed,
    Failed,
    Skipped,
}

impl TaskStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "pending" => Some(Self::Pending),
            "in_progress" => Some(Self::InProgress),
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            "skipped" => Some(Self::Skipped),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskItem {
    pub id: String,
    pub description: String,
    pub status: TaskStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_reason: Option<String>,
    pub position: usize,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskList {
    pub id: String,
    pub run_id: i64,
    pub created_sequence: i64,
    #[serde(default)]
    pub last_sequence: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub tasks: Vec<TaskItem>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OpenTask {
    pub id: String,
    pub status: TaskStatus,
    pub description: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OpenTaskSummary {
    pub list_id: Option<String>,
    pub from_prior_run: bool,
    pub pending: usize,
    pub in_progress: usize,
    pub examples: Vec<OpenTask>,
}

impl OpenTaskSummary {
    pub fn total(&self) -> usize {
        self.pending + self.in_progress
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    Drafting,
    AwaitingApproval,
    ProceededWith,
    Rejected,
    Revised,
}

impl PlanStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Drafting => "drafting",
            Self::AwaitingApproval => "awaiting_approval",
            Self::ProceededWith => "proceeded_with",
            Self::Rejected => "rejected",
            Self::Revised => "revised",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "drafting" => Some(Self::Drafting),
            "awaiting_approval" => Some(Self::AwaitingApproval),
            "proceeded_with" => Some(Self::ProceededWith),
            "rejected" => Some(Self::Rejected),
            "revised" => Some(Self::Revised),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Drafting => "Drafting plan",
            Self::AwaitingApproval => "Awaiting approval",
            Self::ProceededWith => "Proceeded with",
            Self::Rejected => "Rejected",
            Self::Revised => "Revised",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImplementationPlan {
    pub id: String,
    pub run_id: i64,
    pub created_sequence: i64,
    #[serde(default)]
    pub last_sequence: i64,
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_artifact: Option<String>,
    pub status: PlanStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feedback: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum PlanAction {
    Approve,
    Reject {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    RequestRevision {
        feedback: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskSpec {
    pub description: String,
    pub status: TaskStatus,
    pub failure_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskPatch {
    pub id: String,
    pub description: Option<String>,
    pub status: Option<TaskStatus>,
    pub failure_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskCommand {
    Create {
        phase: Option<String>,
        tasks: Vec<TaskSpec>,
    },
    Add {
        list_id: Option<String>,
        tasks: Vec<TaskSpec>,
    },
    Update {
        list_id: Option<String>,
        updates: Vec<TaskPatch>,
    },
    Reorder {
        list_id: Option<String>,
        task_ids: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanCommand {
    pub title: String,
    pub content: String,
    pub status: PlanStatus,
}

pub fn manage_tasks_definition() -> ToolDefinition {
    let mut fields = BTreeMap::new();
    fields.insert(
        "action".into(),
        Field {
            kind: FieldType::Enum(TASK_ACTIONS),
            required: true,
        },
    );
    fields.insert(
        "list_id".into(),
        Field {
            kind: FieldType::String,
            required: false,
        },
    );
    fields.insert(
        "phase".into(),
        Field {
            kind: FieldType::String,
            required: false,
        },
    );
    fields.insert(
        "tasks".into(),
        Field {
            kind: FieldType::ObjectArray(TASK_ITEM_FIELDS),
            required: false,
        },
    );
    fields.insert(
        "task_ids".into(),
        Field {
            kind: FieldType::StringArray,
            required: false,
        },
    );
    ToolDefinition {
        name: MANAGE_TASKS_TOOL.into(),
        description: concat!(
            "Track live execution progress in a structured task list. ",
            "Use action='create' to start a new phase task list (optional 'phase' and 'tasks': [{description, status?}]), ",
            "'add' to append tasks to the current or specified 'list_id', ",
            "'update' with 'tasks': [{id, description?, status?, failure_reason?}] to mark tasks in_progress/completed/failed/skipped or edit descriptions, ",
            "and 'reorder' with 'task_ids' containing every unique task id in the target list."
        )
        .into(),
        fields,
    }
}

pub fn submit_plan_definition() -> ToolDefinition {
    let mut fields = BTreeMap::new();
    fields.insert(
        "title".into(),
        Field {
            kind: FieldType::String,
            required: true,
        },
    );
    fields.insert(
        "content".into(),
        Field {
            kind: FieldType::String,
            required: true,
        },
    );
    fields.insert(
        "status".into(),
        Field {
            kind: FieldType::Enum(PLAN_TOOL_STATUSES),
            required: false,
        },
    );
    ToolDefinition {
        name: SUBMIT_PLAN_TOOL.into(),
        description: concat!(
            "Submit a structured implementation plan in read-only Plan mode. ",
            "Pass a concise 'title' and the complete Markdown implementation plan in 'content'. ",
            "Optional 'status' can be 'drafting' or 'awaiting_approval' (default). ",
            "Submit alone after closing investigation tasks. Awaiting approval ends planning and presents the plan card."
        )
        .into(),
        fields,
    }
}

pub fn parse_task_command(call: &ValidatedCall) -> Result<TaskCommand, String> {
    let args = call.arguments();
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .ok_or_else(|| "manage_tasks requires an `action` field".to_owned())?;
    let list_id = optional_non_empty(args.get("list_id"))?;
    let phase = optional_non_empty(args.get("phase"))?;

    match action {
        "create" => {
            let items = args
                .get("tasks")
                .and_then(Value::as_array)
                .ok_or_else(|| "action 'create' requires a non-empty `tasks` array".to_owned())?;
            let tasks = parse_task_specs(items)?;
            if tasks.is_empty() {
                return Err("action 'create' requires at least one task".into());
            }
            Ok(TaskCommand::Create { phase, tasks })
        }
        "add" => {
            let items = args
                .get("tasks")
                .and_then(Value::as_array)
                .ok_or_else(|| "action 'add' requires a non-empty `tasks` array".to_owned())?;
            let tasks = parse_task_specs(items)?;
            if tasks.is_empty() {
                return Err("action 'add' requires at least one task".into());
            }
            Ok(TaskCommand::Add { list_id, tasks })
        }
        "update" => {
            let items = args
                .get("tasks")
                .and_then(Value::as_array)
                .ok_or_else(|| "action 'update' requires a `tasks` array".to_owned())?;
            if items.is_empty() {
                return Err("action 'update' requires at least one task update".into());
            }
            let mut updates = Vec::with_capacity(items.len());
            for (index, item) in items.iter().enumerate() {
                let position = index + 1;
                let obj = item
                    .as_object()
                    .ok_or_else(|| format!("task update {position} must be an object"))?;
                let id = obj
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| format!("task update {position} requires a non-empty `id`"))?
                    .to_owned();
                let description = optional_description(obj.get("description"))?;
                let status = obj
                    .get("status")
                    .and_then(Value::as_str)
                    .map(|s| {
                        TaskStatus::parse(s).ok_or_else(|| {
                            format!("task update {position} has invalid status `{s}`")
                        })
                    })
                    .transpose()?;
                let failure_reason = optional_non_empty(obj.get("failure_reason"))?;
                if description.is_none() && status.is_none() && failure_reason.is_none() {
                    return Err(format!(
                        "task update {position} for `{id}` must specify `description`, `status`, or `failure_reason`"
                    ));
                }
                updates.push(TaskPatch {
                    id,
                    description,
                    status,
                    failure_reason,
                });
            }
            Ok(TaskCommand::Update { list_id, updates })
        }
        "reorder" => {
            let ids = args
                .get("task_ids")
                .and_then(Value::as_array)
                .ok_or_else(|| "action 'reorder' requires `task_ids`".to_owned())?;
            let mut task_ids = Vec::with_capacity(ids.len());
            let mut seen = HashSet::with_capacity(ids.len());
            for value in ids {
                let id = value
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "`task_ids` entries must be non-empty strings".to_owned())?;
                if !seen.insert(id.to_owned()) {
                    return Err(format!("duplicate task id `{id}` in `task_ids`"));
                }
                task_ids.push(id.to_owned());
            }
            if task_ids.is_empty() {
                return Err("`task_ids` must not be empty".into());
            }
            Ok(TaskCommand::Reorder { list_id, task_ids })
        }
        other => Err(format!("unsupported manage_tasks action `{other}`")),
    }
}

pub fn parse_plan_command(call: &ValidatedCall) -> Result<PlanCommand, String> {
    let args = call.arguments();
    let title = args
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "submit_plan requires a non-empty `title`".to_owned())?;
    if title.len() > MAX_PLAN_TITLE_BYTES {
        return Err(format!(
            "plan title exceeds {MAX_PLAN_TITLE_BYTES}-byte limit"
        ));
    }
    let content = args
        .get("content")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "submit_plan requires non-empty Markdown `content`".to_owned())?;
    if content.len() > MAX_PLAN_CONTENT_BYTES {
        return Err(format!(
            "plan content exceeds {MAX_PLAN_CONTENT_BYTES}-byte limit"
        ));
    }
    let status = match args.get("status").and_then(Value::as_str) {
        Some("drafting") => PlanStatus::Drafting,
        Some("awaiting_approval") | None => PlanStatus::AwaitingApproval,
        Some(other) => return Err(format!("invalid submit_plan status `{other}`")),
    };
    Ok(PlanCommand {
        title: title.to_owned(),
        content: content.to_owned(),
        status,
    })
}

pub fn compact_task_list_result(list: &TaskList) -> Value {
    let tasks: Vec<Value> = list
        .tasks
        .iter()
        .map(|task| {
            let mut item = json!({
                "id": task.id,
                "description": task.description,
                "status": task.status.as_str(),
            });
            if let Some(reason) = &task.failure_reason {
                item["failure_reason"] = json!(reason);
            }
            item
        })
        .collect();
    let mut out = json!({
        "list_id": list.id,
        "tasks": tasks,
    });
    if let Some(phase) = &list.phase {
        out["phase"] = json!(phase);
    }
    out
}

pub fn compact_plan_result(plan: &ImplementationPlan) -> Value {
    json!({
        "plan_id": plan.id,
        "title": plan.title,
        "status": plan.status.as_str(),
    })
}

pub fn apply_task_command_in_memory(
    lists: &mut Vec<TaskList>,
    run_id: i64,
    sequence: i64,
    command: TaskCommand,
) -> Result<TaskList, String> {
    let now = now_millis();
    match command {
        TaskCommand::Create { phase, tasks } => {
            if tasks.len() > MAX_TASKS_PER_LIST {
                return Err(format!("task list exceeds {MAX_TASKS_PER_LIST} items"));
            }
            let list_index = lists.iter().filter(|l| l.run_id == run_id).count() + 1;
            let list_id = format!("tl-{run_id}-{list_index}");
            let items = tasks
                .into_iter()
                .enumerate()
                .map(|(position, spec)| TaskItem {
                    id: format!("t-{run_id}-{list_index}-{}", position + 1),
                    description: spec.description,
                    status: spec.status,
                    failure_reason: spec.failure_reason,
                    position,
                    created_at_ms: now,
                    updated_at_ms: now,
                })
                .collect();
            let list = TaskList {
                id: list_id,
                run_id,
                created_sequence: sequence,
                last_sequence: sequence,
                phase,
                created_at_ms: now,
                updated_at_ms: now,
                tasks: items,
            };
            lists.push(list.clone());
            Ok(list)
        }
        TaskCommand::Add { list_id, tasks } => {
            let list = target_list_mut(lists, run_id, list_id.as_deref(), false)?;
            if list.tasks.len() + tasks.len() > MAX_TASKS_PER_LIST {
                return Err(format!("task list exceeds {MAX_TASKS_PER_LIST} items"));
            }
            let mut next_num = list.tasks.len() + 1;
            for spec in tasks {
                let mut id = format!("{}-{next_num}", list.id.replacen("tl-", "t-", 1));
                while list.tasks.iter().any(|t| t.id == id) {
                    next_num += 1;
                    id = format!("{}-{next_num}", list.id.replacen("tl-", "t-", 1));
                }
                let position = list.tasks.len();
                list.tasks.push(TaskItem {
                    id,
                    description: spec.description,
                    status: spec.status,
                    failure_reason: spec.failure_reason,
                    position,
                    created_at_ms: now,
                    updated_at_ms: now,
                });
                next_num += 1;
            }
            list.last_sequence = sequence;
            list.updated_at_ms = now;
            Ok(list.clone())
        }
        TaskCommand::Update { list_id, updates } => {
            let list = target_list_mut(lists, run_id, list_id.as_deref(), true)?;
            for patch in updates {
                let item = list
                    .tasks
                    .iter_mut()
                    .find(|t| t.id == patch.id)
                    .ok_or_else(|| format!("task `{}` was not found in `{}`", patch.id, list.id))?;
                if let Some(description) = patch.description {
                    item.description = description;
                }
                if let Some(status) = patch.status {
                    item.status = status;
                    if status != TaskStatus::Failed {
                        item.failure_reason = None;
                    }
                }
                if let Some(reason) = patch.failure_reason {
                    item.failure_reason = Some(reason);
                }
                item.updated_at_ms = now;
            }
            list.last_sequence = sequence;
            list.updated_at_ms = now;
            Ok(list.clone())
        }
        TaskCommand::Reorder { list_id, task_ids } => {
            let list = target_list_mut(lists, run_id, list_id.as_deref(), false)?;
            if task_ids.len() != list.tasks.len() {
                return Err(format!(
                    "`task_ids` must list all {} tasks in `{}`",
                    list.tasks.len(),
                    list.id
                ));
            }
            let mut reordered = Vec::with_capacity(list.tasks.len());
            for (position, id) in task_ids.into_iter().enumerate() {
                let pos = list
                    .tasks
                    .iter()
                    .position(|t| t.id == id)
                    .ok_or_else(|| format!("task `{id}` was not found in `{}`", list.id))?;
                let mut item = list.tasks.remove(pos);
                item.position = position;
                item.updated_at_ms = now;
                reordered.push(item);
            }
            list.tasks = reordered;
            list.last_sequence = sequence;
            list.updated_at_ms = now;
            Ok(list.clone())
        }
    }
}

fn target_list_mut<'a>(
    lists: &'a mut [TaskList],
    run_id: i64,
    list_id: Option<&str>,
    allow_prior_fallback: bool,
) -> Result<&'a mut TaskList, String> {
    match list_id {
        Some(id) => {
            let list = lists
                .iter_mut()
                .find(|l| l.id == id)
                .ok_or_else(|| format!("task list `{id}` was not found"))?;
            if list.run_id > run_id {
                return Err(format!(
                    "task list `{id}` belongs to a later turn and cannot be modified"
                ));
            }
            Ok(list)
        }
        None => {
            let current_pos = lists.iter().rposition(|l| l.run_id == run_id);
            let target_pos = current_pos.or_else(|| {
                allow_prior_fallback
                    .then(|| lists.iter().rposition(|l| l.run_id < run_id))
                    .flatten()
            });
            target_pos
                .map(|idx| &mut lists[idx])
                .ok_or_else(|| "no active task list exists in this turn; create one first".into())
        }
    }
}

pub fn extract_streaming_plan_title(arguments: &str) -> Option<String> {
    let key_idx = arguments.find("\"title\"")?;
    let after_key = &arguments[key_idx + "\"title\"".len()..];
    let colon_idx = after_key.find(':')?;
    let after_colon = after_key[colon_idx + 1..].trim_start();
    let rest = after_colon.strip_prefix('"')?;
    let mut out = String::new();
    let mut escaped = false;
    for ch in rest.chars() {
        if escaped {
            match ch {
                'n' => out.push(' '),
                't' => out.push(' '),
                '"' | '\\' | '/' => out.push(ch),
                _ => out.push(ch),
            }
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '"' => break,
            c if !c.is_control() => out.push(c),
            _ => {}
        }
        if out.len() >= MAX_PLAN_TITLE_BYTES {
            break;
        }
    }
    let trimmed = out.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn optional_non_empty(value: Option<&Value>) -> Result<Option<String>, String> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => {
            let trimmed = text.trim();
            Ok((!trimmed.is_empty()).then(|| trimmed.to_owned()))
        }
        Some(_) => Err("expected a string value".into()),
    }
}

fn optional_description(value: Option<&Value>) -> Result<Option<String>, String> {
    let Some(text) = optional_non_empty(value)? else {
        return Ok(None);
    };
    if text.len() > MAX_TASK_DESCRIPTION_BYTES {
        return Err(format!(
            "task description exceeds {MAX_TASK_DESCRIPTION_BYTES}-byte limit"
        ));
    }
    Ok(Some(text))
}

fn parse_task_specs(items: &[Value]) -> Result<Vec<TaskSpec>, String> {
    if items.len() > MAX_TASKS_PER_LIST {
        return Err(format!("task list exceeds {MAX_TASKS_PER_LIST} items"));
    }
    let mut specs = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let position = index + 1;
        let obj = item
            .as_object()
            .ok_or_else(|| format!("task {position} must be an object"))?;
        let description = optional_description(obj.get("description"))?
            .ok_or_else(|| format!("task {position} requires a non-empty `description`"))?;
        let status = match obj.get("status").and_then(Value::as_str) {
            Some(raw) => TaskStatus::parse(raw)
                .ok_or_else(|| format!("task {position} has invalid status `{raw}`"))?,
            None => TaskStatus::Pending,
        };
        let failure_reason = optional_non_empty(obj.get("failure_reason"))?;
        specs.push(TaskSpec {
            description,
            status,
            failure_reason,
        });
    }
    Ok(specs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ToolCall;

    #[test]
    fn tool_definitions_validate_structured_arguments_and_produce_json_schemas() {
        let task_def = manage_tasks_definition();
        let schema = task_def.schema();
        assert_eq!(schema["properties"]["action"]["enum"][0], "create");
        assert_eq!(schema["properties"]["tasks"]["type"], "array");
        assert_eq!(
            schema["properties"]["tasks"]["items"]["additionalProperties"],
            false
        );

        let valid = task_def
            .validate(&ToolCall {
                id: "c1".into(),
                name: MANAGE_TASKS_TOOL.into(),
                arguments: json!({
                    "action": "create",
                    "phase": "investigation",
                    "tasks": [
                        { "description": "Audit persistence layer", "status": "in_progress" },
                        { "description": "Draft implementation plan" }
                    ]
                })
                .to_string(),
            })
            .unwrap();
        let cmd = parse_task_command(&valid).unwrap();
        assert!(matches!(cmd, TaskCommand::Create { phase: Some(_), tasks } if tasks.len() == 2));

        let invalid_enum = task_def.validate(&ToolCall {
            id: "c2".into(),
            name: MANAGE_TASKS_TOOL.into(),
            arguments: json!({ "action": "bogus" }).to_string(),
        });
        assert!(invalid_enum.is_err());

        let plan_def = submit_plan_definition();
        let valid_plan = plan_def
            .validate(&ToolCall {
                id: "p1".into(),
                name: SUBMIT_PLAN_TOOL.into(),
                arguments: json!({
                    "title": "Per Turn Checkpoints",
                    "content": "## Goal\nImplement checkpoints."
                })
                .to_string(),
            })
            .unwrap();
        let plan_cmd = parse_plan_command(&valid_plan).unwrap();
        assert_eq!(plan_cmd.status, PlanStatus::AwaitingApproval);
    }

    #[test]
    fn in_memory_task_lifecycle_supports_add_update_reorder_and_turn_isolation() {
        let mut lists = Vec::new();
        let created = apply_task_command_in_memory(
            &mut lists,
            10,
            1,
            TaskCommand::Create {
                phase: Some("implementation".into()),
                tasks: vec![
                    TaskSpec {
                        description: "Step A".into(),
                        status: TaskStatus::Pending,
                        failure_reason: None,
                    },
                    TaskSpec {
                        description: "Step B".into(),
                        status: TaskStatus::Pending,
                        failure_reason: None,
                    },
                ],
            },
        )
        .unwrap();
        assert_eq!(created.id, "tl-10-1");
        assert_eq!(created.tasks[0].id, "t-10-1-1");

        let added = apply_task_command_in_memory(
            &mut lists,
            10,
            2,
            TaskCommand::Add {
                list_id: None,
                tasks: vec![TaskSpec {
                    description: "Step C".into(),
                    status: TaskStatus::Pending,
                    failure_reason: None,
                }],
            },
        )
        .unwrap();
        assert_eq!(added.tasks.len(), 3);

        let updated = apply_task_command_in_memory(
            &mut lists,
            10,
            3,
            TaskCommand::Update {
                list_id: Some("tl-10-1".into()),
                updates: vec![
                    TaskPatch {
                        id: "t-10-1-1".into(),
                        description: None,
                        status: Some(TaskStatus::Completed),
                        failure_reason: None,
                    },
                    TaskPatch {
                        id: "t-10-1-2".into(),
                        description: Some("Step B revised".into()),
                        status: Some(TaskStatus::Failed),
                        failure_reason: Some("compile error".into()),
                    },
                ],
            },
        )
        .unwrap();
        assert_eq!(updated.tasks[0].status, TaskStatus::Completed);
        assert_eq!(updated.tasks[1].description, "Step B revised");
        assert_eq!(
            updated.tasks[1].failure_reason.as_deref(),
            Some("compile error")
        );

        let reordered = apply_task_command_in_memory(
            &mut lists,
            10,
            4,
            TaskCommand::Reorder {
                list_id: None,
                task_ids: vec!["t-10-1-3".into(), "t-10-1-1".into(), "t-10-1-2".into()],
            },
        )
        .unwrap();
        assert_eq!(reordered.tasks[0].id, "t-10-1-3");
        assert_eq!(reordered.tasks[0].position, 0);

        let later_turn = apply_task_command_in_memory(
            &mut lists,
            9,
            5,
            TaskCommand::Add {
                list_id: Some("tl-10-1".into()),
                tasks: vec![TaskSpec {
                    description: "Illegal".into(),
                    status: TaskStatus::Pending,
                    failure_reason: None,
                }],
            },
        );
        assert!(later_turn.is_err());

        let corrected = apply_task_command_in_memory(
            &mut lists,
            11,
            6,
            TaskCommand::Update {
                list_id: Some("tl-10-1".into()),
                updates: vec![TaskPatch {
                    id: "t-10-1-2".into(),
                    description: None,
                    status: Some(TaskStatus::Completed),
                    failure_reason: None,
                }],
            },
        )
        .unwrap();
        assert_eq!(corrected.tasks[1].status, TaskStatus::Completed);
    }

    #[test]
    fn reorder_interleaves_completed_and_pending_tasks_in_exact_requested_order() {
        let mut lists = Vec::new();
        let created = apply_task_command_in_memory(
            &mut lists,
            1,
            1,
            TaskCommand::Create {
                phase: Some("audit".into()),
                tasks: vec![
                    TaskSpec {
                        description: "Done 1".into(),
                        status: TaskStatus::Completed,
                        failure_reason: None,
                    },
                    TaskSpec {
                        description: "Done 2".into(),
                        status: TaskStatus::Completed,
                        failure_reason: None,
                    },
                    TaskSpec {
                        description: "Done 3".into(),
                        status: TaskStatus::Completed,
                        failure_reason: None,
                    },
                    TaskSpec {
                        description: "Pending 4".into(),
                        status: TaskStatus::Pending,
                        failure_reason: None,
                    },
                    TaskSpec {
                        description: "Active 5".into(),
                        status: TaskStatus::InProgress,
                        failure_reason: None,
                    },
                    TaskSpec {
                        description: "Pending 6".into(),
                        status: TaskStatus::Pending,
                        failure_reason: None,
                    },
                ],
            },
        )
        .unwrap();
        let requested = vec![
            created.tasks[5].id.clone(),
            created.tasks[4].id.clone(),
            created.tasks[0].id.clone(),
            created.tasks[1].id.clone(),
            created.tasks[3].id.clone(),
            created.tasks[2].id.clone(),
        ];
        let reordered = apply_task_command_in_memory(
            &mut lists,
            1,
            2,
            TaskCommand::Reorder {
                list_id: None,
                task_ids: requested.clone(),
            },
        )
        .unwrap();
        let actual: Vec<String> = reordered.tasks.iter().map(|t| t.id.clone()).collect();
        assert_eq!(actual, requested);
        for (idx, task) in reordered.tasks.iter().enumerate() {
            assert_eq!(task.position, idx);
        }
    }

    #[test]
    fn extracts_partial_streaming_plan_title() {
        assert_eq!(
            extract_streaming_plan_title(r#"{"title":"Per Turn Checkpoints"#),
            Some("Per Turn Checkpoints".into())
        );
        assert_eq!(
            extract_streaming_plan_title("{\"content\":\"## Plan\"}"),
            None
        );
    }

    #[test]
    fn plan_mode_allows_scratch_tools_and_keeps_project_mutations_blocked() {
        for allowed in [
            "skill",
            PLAN_SCRATCH_WRITE,
            PLAN_SCRATCH_READ,
            PLAN_SCRATCH_LIST,
            PLAN_SCRATCH_RUN,
        ] {
            assert!(plan_tool_allowed(allowed), "{allowed}");
        }
        for blocked in [
            "mcp_list_tools",
            "mcp_call",
            "write_file",
            "edit_file",
            "delete_file",
            "delete_directory",
            "batch_file_ops",
            "execute_command",
            "bg_process",
            "wait_for",
            "http_request",
        ] {
            assert!(!plan_tool_allowed(blocked), "{blocked}");
        }
    }
}
