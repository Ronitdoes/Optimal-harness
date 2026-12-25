use super::{backend::Tools, *};
#[cfg(feature = "workspace")]
use optimal_core::model::ToolCall;
use optimal_core::{
    model::BoxFuture,
    planning::{PLAN_SCRATCH_LIST, PLAN_SCRATCH_READ, PLAN_SCRATCH_RUN, PLAN_SCRATCH_WRITE},
    tools::{
        Decision, Field, FieldType, ToolDefinition, ToolError, ToolFailureCode, ToolOutcome,
        ToolPolicy, ToolRegistry, ValidatedCall,
    },
};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

const SCRATCH_DIR_NAME: &str = "plan-scratch";
const MAX_SLUG_LEN: usize = 32;
const HASH_PREFIX_HEX: usize = 8;
const SCRATCH_NAMESPACE: &str = "plan-scratch:";

#[cfg(not(unix))]
const SHELL_MODES: &[&str] = &["cmd", "powershell", "pwsh", "argv"];
#[cfg(unix)]
const SHELL_MODES: &[&str] = &["sh", "argv"];

pub(super) fn session_scratch_dir(database_path: &Path, session: &str) -> Option<PathBuf> {
    let parent = database_path.parent()?;
    let slug: String = session
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .take(MAX_SLUG_LEN)
        .collect();
    let slug = if slug.is_empty() {
        "session"
    } else {
        slug.as_str()
    };
    let digest = Sha256::digest(session.as_bytes());
    let mut hash = String::with_capacity(HASH_PREFIX_HEX);
    for byte in &digest[..HASH_PREFIX_HEX / 2] {
        use std::fmt::Write;
        let _ = write!(&mut hash, "{byte:02x}");
    }
    Some(parent.join(SCRATCH_DIR_NAME).join(format!("{slug}-{hash}")))
}

pub(super) fn remove_session_scratch(database_path: &Path, session: &str) {
    if let Some(dir) = session_scratch_dir(database_path, session) {
        let _ = std::fs::remove_dir_all(dir);
    }
}

pub(super) fn validate_scratch_relative(path: &str, allow_dot: bool) -> Result<&str, ToolError> {
    if path.is_empty() {
        return Err(ToolError::InvalidArguments(
            "Scratch path must not be empty.".to_string(),
        ));
    }
    if path.contains('\0') || path.starts_with('/') || path.starts_with('\\') {
        return Err(ToolError::InvalidArguments(
            "Scratch path must be relative to the session plan-scratch directory.".to_string(),
        ));
    }
    if path == "." {
        return if allow_dot {
            Ok(path)
        } else {
            Err(ToolError::InvalidArguments(
                "Specify a file path inside the session plan-scratch directory.".to_string(),
            ))
        };
    }
    for segment in path.split(['/', '\\']) {
        if segment.is_empty() {
            continue;
        }
        if segment == ".." {
            return Err(ToolError::InvalidArguments(
                "Scratch path cannot traverse outside the session plan-scratch directory."
                    .to_string(),
            ));
        }
        if segment.contains(':') {
            return Err(ToolError::InvalidArguments(
                "Scratch path cannot contain drive prefixes or alternate data streams.".to_string(),
            ));
        }
        if optimal_core::tools::protected_dotenv(segment) {
            return Err(ToolError::InvalidArguments(
                "Protected .env files are not allowed in plan-scratch.".to_string(),
            ));
        }
    }
    Ok(path)
}

fn is_plan_scratch_tool(name: &str) -> bool {
    matches!(
        name,
        PLAN_SCRATCH_WRITE | PLAN_SCRATCH_READ | PLAN_SCRATCH_LIST | PLAN_SCRATCH_RUN
    )
}

fn field(kind: FieldType, required: bool) -> Field {
    Field { kind, required }
}

pub(super) fn definitions() -> Vec<ToolDefinition> {
    vec![
        ToolDefinition {
            name: PLAN_SCRATCH_WRITE.into(),
            description: "Create or replace a UTF-8 file inside this session's isolated plan-scratch directory in Optimal's data folder (never modifies the project workspace). Relative path only.".into(),
            fields: BTreeMap::from([
                ("path".into(), field(FieldType::String, true)),
                ("content".into(), field(FieldType::String, true)),
            ]),
        },
        ToolDefinition {
            name: PLAN_SCRATCH_READ.into(),
            description: "Read a UTF-8 file inside this session's isolated plan-scratch directory. Relative path only.".into(),
            fields: BTreeMap::from([
                ("path".into(), field(FieldType::String, true)),
                ("start_line".into(), field(FieldType::Integer, false)),
                ("max_lines".into(), field(FieldType::Integer, false)),
                ("byte_offset".into(), field(FieldType::Integer, false)),
                ("max_line_chars".into(), field(FieldType::Integer, false)),
            ]),
        },
        ToolDefinition {
            name: PLAN_SCRATCH_LIST.into(),
            description: "List files in this session's isolated plan-scratch directory ('.' for root). Relative path only.".into(),
            fields: BTreeMap::from([("path".into(), field(FieldType::String, false))]),
        },
        ToolDefinition {
            name: PLAN_SCRATCH_RUN.into(),
            description: if cfg!(unix) {
                "Run an exploratory test command starting in this session's isolated plan-scratch directory (not the project workspace). Auto-allowed in Plan mode without manual approval. Runs as the user and can reach files outside the scratch folder."
            } else {
                "Run an exploratory test command starting in this session's isolated plan-scratch directory (not the project workspace). Auto-allowed in Plan mode without manual approval. Runs as the Windows user and can reach files outside the scratch folder."
            }
            .into(),
            fields: BTreeMap::from([
                ("command".into(), field(FieldType::String, false)),
                ("path".into(), field(FieldType::String, false)),
                ("shell".into(), field(FieldType::Enum(SHELL_MODES), false)),
                ("program".into(), field(FieldType::String, false)),
                ("args".into(), field(FieldType::StringArray, false)),
                ("timeout_seconds".into(), field(FieldType::Integer, false)),
            ]),
        },
    ]
}

#[cfg(not(feature = "workspace"))]
pub(super) fn with_plan_scratch_tools(
    existing: Box<dyn Tools>,
    _database_path: &Path,
    _session: &str,
    _planning: bool,
    _processes: super::backend::ProcessRegistryOpt,
) -> Box<dyn Tools> {
    existing
}

#[cfg(feature = "workspace")]
pub(super) fn with_plan_scratch_tools(
    existing: Box<dyn Tools>,
    database_path: &Path,
    session: &str,
    planning: bool,
    processes: super::backend::ProcessRegistryOpt,
) -> Box<dyn Tools> {
    if !planning {
        return existing;
    }
    let Some(scratch_dir) = session_scratch_dir(database_path, session) else {
        return existing;
    };
    let mut defs = existing.definitions().to_vec();
    for def in definitions() {
        if !defs.iter().any(|existing| existing.name == def.name) {
            defs.push(def);
        }
    }
    Box::new(PlanScratchTools {
        existing,
        definitions: defs,
        scratch_dir,
        processes,
        scratch: tokio::sync::Mutex::new(None),
    })
}

#[cfg(feature = "workspace")]
struct PlanScratchTools {
    existing: Box<dyn Tools>,
    definitions: Vec<ToolDefinition>,
    scratch_dir: PathBuf,
    processes: super::backend::ProcessRegistryOpt,
    scratch: tokio::sync::Mutex<Option<(Box<dyn Tools>, PathBuf)>>,
}

#[cfg(feature = "workspace")]
impl PlanScratchTools {
    async fn ensure_scratch(&self) -> Result<(PathBuf, std::sync::Arc<()>)> {
        let mut slot = self.scratch.lock().await;
        if let Some((_, canonical)) = slot.as_ref() {
            return Ok((canonical.clone(), std::sync::Arc::new(())));
        }
        let dir = self.scratch_dir.clone();
        let processes = self.processes.clone();
        let (ws, canonical) = tokio::task::spawn_blocking(move || {
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                std::fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(&dir)?;
            }
            #[cfg(not(unix))]
            {
                std::fs::create_dir_all(&dir)?;
            }
            let canonical = std::fs::canonicalize(&dir)?;
            #[cfg(windows)]
            let ws: Box<dyn Tools> = {
                let grant = optimal_workspace::WorkspaceGrant {
                    allow_write: true,
                    allow_shell: true,
                    full_control: true,
                    batched_backup_flush: false,
                    ..Default::default()
                };
                let programs = optimal_workspace::WorkspacePrograms::discover(
                    optimal_providers::credential_environment,
                );
                let workspace = optimal_workspace::Workspace::open_with_processes(
                    &canonical,
                    grant,
                    programs,
                    false,
                    processes.unwrap_or_default(),
                )?;
                Box::new(workspace.start_run())
            };
            #[cfg(unix)]
            let ws: Box<dyn Tools> = {
                let workspace =
                    optimal_workspace::Workspace::open_with_permissions(&canonical, true, true)?
                        .with_full_control(true)?
                        .with_processes(processes.unwrap_or_default());
                Box::new(workspace)
            };
            Ok::<_, anyhow::Error>((ws, canonical))
        })
        .await??;
        *slot = Some((ws, canonical.clone()));
        Ok((canonical, std::sync::Arc::new(())))
    }

    fn map_definition(ws: &dyn Tools, name: &str) -> Result<ToolDefinition, ToolOutcome> {
        ws.definitions()
            .iter()
            .find(|def| def.name == name)
            .cloned()
            .ok_or_else(|| ToolOutcome::Failed {
                code: Some(ToolFailureCode::InvalidArgument),
                message: format!("Scratch tool '{name}' is unavailable."),
            })
    }

    async fn call_inner(
        ws: &dyn Tools,
        id: &str,
        name: &str,
        args: serde_json::Value,
        cancellation: &CancellationToken,
    ) -> ToolOutcome {
        let def = match Self::map_definition(ws, name) {
            Ok(def) => def,
            Err(outcome) => return outcome,
        };
        let encoded = match serde_json::to_string(&args) {
            Ok(encoded) => encoded,
            Err(err) => {
                return ToolOutcome::Failed {
                    code: Some(ToolFailureCode::InvalidArgument),
                    message: err.to_string(),
                };
            }
        };
        let validated = match def.validate(&ToolCall {
            id: id.to_owned(),
            name: name.to_owned(),
            arguments: encoded,
        }) {
            Ok(validated) => validated,
            Err(err) => {
                return ToolOutcome::Failed {
                    code: Some(ToolFailureCode::InvalidArgument),
                    message: err.to_string(),
                };
            }
        };
        ws.execute(&validated, cancellation).await
    }

    async fn execute_scratch(
        &self,
        call: &ValidatedCall,
        cancellation: &CancellationToken,
    ) -> ToolOutcome {
        let args = call.arguments();
        let (allow_dot, raw_path) = match call.name() {
            PLAN_SCRATCH_WRITE | PLAN_SCRATCH_READ => (
                false,
                args.get("path")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or(""),
            ),
            PLAN_SCRATCH_LIST | PLAN_SCRATCH_RUN => (
                true,
                args.get("path")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("."),
            ),
            _ => return ToolOutcome::Denied,
        };
        let path = match validate_scratch_relative(raw_path, allow_dot) {
            Ok(path) => path.to_owned(),
            Err(err) => {
                return ToolOutcome::Failed {
                    code: Some(ToolFailureCode::InvalidArgument),
                    message: err.to_string(),
                };
            }
        };
        let (canonical, _) = match self.ensure_scratch().await {
            Ok(ready) => ready,
            Err(err) => {
                return ToolOutcome::Failed {
                    code: None,
                    message: format!("Could not prepare plan-scratch directory: {err}"),
                };
            }
        };
        let slot = self.scratch.lock().await;
        let Some((ws, _)) = slot.as_ref() else {
            return ToolOutcome::Failed {
                code: None,
                message: "Plan-scratch workspace was not initialized.".into(),
            };
        };
        let mut outcome = match call.name() {
            PLAN_SCRATCH_WRITE => {
                let content = args
                    .get("content")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let mut write_args = serde_json::json!({
                    "path": path,
                    "content": content,
                });
                let probe = Self::call_inner(
                    ws.as_ref(),
                    call.id(),
                    "read_file",
                    serde_json::json!({ "path": path, "max_lines": 1 }),
                    cancellation,
                )
                .await;
                match probe {
                    ToolOutcome::Success { result } => {
                        if let Some(rev) =
                            result.get("revision").and_then(serde_json::Value::as_str)
                        {
                            write_args["revision"] = serde_json::json!(rev);
                        }
                    }
                    ToolOutcome::Failed {
                        code: Some(ToolFailureCode::NotFound),
                        ..
                    } => {}
                    other => return other,
                }
                Self::call_inner(
                    ws.as_ref(),
                    call.id(),
                    "write_file",
                    write_args,
                    cancellation,
                )
                .await
            }
            PLAN_SCRATCH_READ => {
                let mut read_args = serde_json::Map::new();
                read_args.insert("path".into(), serde_json::json!(path));
                for key in ["start_line", "max_lines", "byte_offset", "max_line_chars"] {
                    if let Some(val) = args.get(key) {
                        read_args.insert(key.into(), val.clone());
                    }
                }
                Self::call_inner(
                    ws.as_ref(),
                    call.id(),
                    "read_file",
                    serde_json::Value::Object(read_args),
                    cancellation,
                )
                .await
            }
            PLAN_SCRATCH_LIST => {
                Self::call_inner(
                    ws.as_ref(),
                    call.id(),
                    "list_files",
                    serde_json::json!({ "path": path }),
                    cancellation,
                )
                .await
            }
            PLAN_SCRATCH_RUN => {
                let mut run_args = args.clone();
                run_args.insert("path".into(), serde_json::json!(path));
                Self::call_inner(
                    ws.as_ref(),
                    call.id(),
                    "execute_command",
                    serde_json::Value::Object(run_args),
                    cancellation,
                )
                .await
            }
            _ => ToolOutcome::Denied,
        };
        if let (ToolOutcome::Success { result } | ToolOutcome::Applied { result }, canonical) =
            (&mut outcome, canonical)
            && let Some(obj) = result.as_object_mut()
        {
            obj.insert(
                "scratch_dir".into(),
                serde_json::json!(canonical.to_string_lossy()),
            );
        }
        outcome
    }
}

#[cfg(feature = "workspace")]
impl ToolPolicy for PlanScratchTools {
    fn unoffered_tool(&self, name: &str) -> ToolError {
        self.existing.unoffered_tool(name)
    }

    fn authorize<'a>(&'a self, call: &'a ValidatedCall) -> BoxFuture<'a, Decision> {
        match call.name() {
            PLAN_SCRATCH_WRITE | PLAN_SCRATCH_READ | PLAN_SCRATCH_LIST | PLAN_SCRATCH_RUN => {
                Box::pin(async { Decision::Allow })
            }
            _ => self.existing.authorize(call),
        }
    }

    fn approval_scope(&self) -> serde_json::Value {
        self.existing.approval_scope()
    }

    fn requires_approval(&self, call: &ValidatedCall) -> bool {
        match call.name() {
            PLAN_SCRATCH_WRITE | PLAN_SCRATCH_READ | PLAN_SCRATCH_LIST | PLAN_SCRATCH_RUN => false,
            _ => self.existing.requires_approval(call),
        }
    }
}

#[cfg(feature = "workspace")]
impl ToolRegistry for PlanScratchTools {
    fn project_instructions(
        &self,
        task: &[optimal_core::model::Message],
    ) -> BoxFuture<'static, Vec<optimal_core::tools::ProjectInstruction>> {
        self.existing.project_instructions(task)
    }

    fn exclusive_path_key(&self, call: &ValidatedCall) -> Option<String> {
        if call.name() == PLAN_SCRATCH_WRITE {
            let path = call
                .arguments()
                .get("path")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .replace('\\', "/")
                .to_ascii_lowercase();
            return Some(format!("{SCRATCH_NAMESPACE}{path}"));
        }
        if call.name() == PLAN_SCRATCH_RUN {
            return Some(format!("{SCRATCH_NAMESPACE}*"));
        }
        self.existing.exclusive_path_key(call)
    }

    fn mutation_path_keys(&self, call: &ValidatedCall) -> Vec<String> {
        if is_plan_scratch_tool(call.name()) {
            return self.exclusive_path_key(call).into_iter().collect();
        }
        self.existing.mutation_path_keys(call)
    }

    fn definitions(&self) -> &[ToolDefinition] {
        &self.definitions
    }

    fn supports_parallel(&self, call: &ValidatedCall) -> bool {
        match call.name() {
            PLAN_SCRATCH_READ | PLAN_SCRATCH_LIST => true,
            PLAN_SCRATCH_WRITE | PLAN_SCRATCH_RUN => false,
            _ => self.existing.supports_parallel(call),
        }
    }

    fn execute<'a>(
        &'a self,
        call: &'a ValidatedCall,
        cancellation: &'a CancellationToken,
    ) -> BoxFuture<'a, ToolOutcome> {
        if is_plan_scratch_tool(call.name()) {
            Box::pin(self.execute_scratch(call, cancellation))
        } else {
            self.existing.execute(call, cancellation)
        }
    }

    fn execute_batch_edits<'a>(
        &'a self,
        calls: &'a [ValidatedCall],
        cancellation: &'a CancellationToken,
    ) -> Option<BoxFuture<'a, Vec<ToolOutcome>>> {
        if calls.iter().any(|call| is_plan_scratch_tool(call.name())) {
            return None;
        }
        self.existing.execute_batch_edits(calls, cancellation)
    }

    fn finish_run(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            self.existing.finish_run().await;
            let scratch = self.scratch.lock().await.take();
            if let Some((ws, _)) = scratch {
                ws.finish_run().await;
            }
        })
    }

    fn awaits_cancellation(&self) -> bool {
        self.existing.awaits_cancellation()
    }
}

#[cfg(all(test, feature = "workspace"))]
mod tests {
    use super::*;

    fn validated(name: &str, args: serde_json::Value) -> ValidatedCall {
        let def = definitions()
            .into_iter()
            .find(|def| def.name == name)
            .unwrap();
        def.validate(&ToolCall {
            id: "c1".into(),
            name: name.into(),
            arguments: args.to_string(),
        })
        .unwrap()
    }

    #[test]
    fn scratch_dir_is_deterministic_and_traversal_safe() {
        let db = Path::new("/profile/sessions.sqlite");
        let a = session_scratch_dir(db, "../evil/name").unwrap();
        let b = session_scratch_dir(db, "../evil/name").unwrap();
        let c = session_scratch_dir(db, "evilname").unwrap();
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(a.parent().unwrap(), Path::new("/profile/plan-scratch"));
        let empty = session_scratch_dir(db, "///").unwrap();
        assert!(
            empty
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("session-")
        );
    }

    #[test]
    fn validate_scratch_relative_blocks_escape_and_dotenv() {
        assert!(validate_scratch_relative("src/test.py", false).is_ok());
        assert!(validate_scratch_relative(".env.example", false).is_ok());
        assert!(validate_scratch_relative(".", true).is_ok());
        assert!(validate_scratch_relative(".", false).is_err());
        for bad in [
            "",
            "/etc/passwd",
            "\\windows\\system32",
            "../outside.txt",
            "a/../../b",
            "C:/temp/x",
            "file.txt:stream",
            ".env",
            "sub/.env.local",
            "bad\0name",
        ] {
            assert!(validate_scratch_relative(bad, true).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn scratch_tools_are_lazy_and_auto_allowed_across_modes() {
        let project = tempfile::tempdir().unwrap();
        let profile = tempfile::tempdir().unwrap();
        let db_path = profile.path().join("sessions.sqlite");
        let config = SessionConfig {
            tokens: Default::default(),
            reasoning: Default::default(),
            workspace: project.path().to_string_lossy().into_owned(),
            model: backend::DEMO_MODEL.into(),
            provider: optimal_providers::default_provider(),
            allow_write: true,
            allow_shell: true,
            full_control: true,
            protected: Vec::new(),
        };
        let (base, _) = backend::tools_with_tracker(&config, &db_path, None, true, None)
            .await
            .unwrap();
        let base = backend::with_harness_tools(base, true, None);
        let tools = with_plan_scratch_tools(base, &db_path, "plan-session", true, None);
        let expected_dir = session_scratch_dir(&db_path, "plan-session").unwrap();
        assert!(!expected_dir.exists());

        let write_call = validated(
            PLAN_SCRATCH_WRITE,
            serde_json::json!({"path": "probe.txt", "content": "v1"}),
        );
        let run_call = validated(PLAN_SCRATCH_RUN, serde_json::json!({"command": "echo hi"}));
        assert!(!tools.requires_approval(&write_call));
        assert_eq!(tools.authorize(&write_call).await, Decision::Allow);
        assert!(!tools.requires_approval(&run_call));
        assert_eq!(tools.authorize(&run_call).await, Decision::Allow);

        let read_only_config = SessionConfig {
            allow_write: false,
            allow_shell: false,
            full_control: false,
            ..config
        };
        let (ro_base, _) =
            backend::tools_with_tracker(&read_only_config, &db_path, None, true, None)
                .await
                .unwrap();
        let ro_base = backend::with_harness_tools(ro_base, true, None);
        let ro_tools = with_plan_scratch_tools(ro_base, &db_path, "plan-session-ro", true, None);
        assert!(!ro_tools.requires_approval(&run_call));
        assert_eq!(ro_tools.authorize(&run_call).await, Decision::Allow);
        assert!(matches!(
            ro_tools.unoffered_tool("write_file"),
            ToolError::PlanShellRestricted
        ));
        assert!(matches!(
            ro_tools.unoffered_tool("execute_command"),
            ToolError::PlanShellRestricted
        ));
        assert!(matches!(
            tools.unoffered_tool("write_file"),
            ToolError::PlanShellRestricted
        ));
        assert!(matches!(
            tools.unoffered_tool("execute_command"),
            ToolError::PlanShellRestricted
        ));

        let cancel = CancellationToken::new();
        let written = tools.execute(&write_call, &cancel).await;
        assert!(
            matches!(written, ToolOutcome::Applied { ref result } if result["scratch_dir"].as_str().is_some()),
            "{written:?}"
        );
        assert!(expected_dir.join("probe.txt").is_file());
        assert!(!project.path().join("probe.txt").exists());

        let overwrite = validated(
            PLAN_SCRATCH_WRITE,
            serde_json::json!({"path": "probe.txt", "content": "v2"}),
        );
        let overwritten = tools.execute(&overwrite, &cancel).await;
        assert!(
            matches!(overwritten, ToolOutcome::Applied { ref result } if result["scratch_dir"].as_str().is_some()),
            "{overwritten:?}"
        );
        let read_call = validated(PLAN_SCRATCH_READ, serde_json::json!({"path": "probe.txt"}));
        let ToolOutcome::Success { result } = tools.execute(&read_call, &cancel).await else {
            panic!("expected read success");
        };
        assert_eq!(result["lines"][0]["text"], "v2");
        assert!(result["scratch_dir"].as_str().is_some());

        let escape_call = validated(
            PLAN_SCRATCH_WRITE,
            serde_json::json!({"path": "../escape.txt", "content": "nope"}),
        );
        assert!(matches!(
            tools.execute(&escape_call, &cancel).await,
            ToolOutcome::Failed { .. }
        ));

        let cmd_call = validated(
            PLAN_SCRATCH_RUN,
            if cfg!(unix) {
                serde_json::json!({"command": "cat probe.txt"})
            } else {
                serde_json::json!({"command": "type probe.txt"})
            },
        );
        let ToolOutcome::Success { result } = tools.execute(&cmd_call, &cancel).await else {
            panic!("expected scratch command success");
        };
        assert!(result["stdout"].as_str().unwrap_or("").contains("v2"));

        tools.finish_run().await;
        remove_session_scratch(&db_path, "plan-session");
        assert!(!expected_dir.exists());
    }
}
