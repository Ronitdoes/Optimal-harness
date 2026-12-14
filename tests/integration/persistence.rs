use optimal_core::{
    agent::RunError,
    model::{Content, Message, Role, ToolCall},
    session::{SessionStore, tool_message},
    tools::ToolOutcome,
};
use optimal_runtime::storage::sqlite::Database;
use serde_json::{Value, json};
#[cfg(test)]
fn test_scratch() -> tempfile::TempDir {
    if let Some(parent) = std::env::var_os("OPTIMAL_TEST_SCRATCH_ROOT") {
        return tempfile::tempdir_in(parent).unwrap();
    }
    let parent = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|dir| dir.parent())
        .expect("integration test crate resides two levels below workspace root")
        .join("target")
        .join("qa-scratch");
    std::fs::create_dir_all(&parent).unwrap();
    tempfile::tempdir_in(parent).unwrap()
}

#[tokio::test]
async fn active_prompt_and_steering_survive_compaction_restart_and_fork() {
    use optimal_core::session::{RunSpec, RunStatus};

    let scratch = crate::test_scratch();
    let path = scratch.path().join("compaction.sqlite");
    let db = Database::open(&path).await.unwrap();
    let mut store = db.attach("task", "main").await.unwrap();
    let spec = || RunSpec {
        model: "fixture".into(),
        provider: "fixture".into(),
        scope: Value::Null,
        reasoning: Default::default(),
    };
    store.begin(spec(), false).await.unwrap();
    store
        .append(vec![Message::text(Role::User, "A different earlier task.")])
        .await
        .unwrap();
    store
        .finish(
            RunStatus::Completed,
            Some(Message::text(Role::Assistant, "Earlier answer.")),
        )
        .await
        .unwrap();
    store.begin(spec(), false).await.unwrap();
    let required = [
        Message::text(
            Role::User,
            format!(
                "{}Keep ZEBRA-42 and keep all writes in scratch.",
                "Original instruction. ".repeat(11)
            ),
        ),
        Message::text(
            Role::User,
            "Preserve the intermediate steering instruction exactly.",
        ),
        Message::text(
            Role::User,
            "Continue using the latest steering instruction.",
        ),
    ];
    let mut calls = Message::text(Role::Assistant, "Reading the results.");
    calls.content.push(Content::ToolCall(ToolCall {
        id: "evidence".into(),
        name: "execute".into(),
        arguments: "{}".into(),
    }));
    let latest = tool_message(
        "evidence",
        &ToolOutcome::Success {
            result: json!("result ".repeat(1_200)),
        },
    );
    store
        .append(vec![
            required[0].clone(),
            Message::text(Role::Assistant, "older assistant analysis ".repeat(150)),
            required[1].clone(),
            Message::text(Role::Assistant, "intermediate output ".repeat(150)),
            required[2].clone(),
            calls.clone(),
            latest,
        ])
        .await
        .unwrap();
    let instructions = [Message::text(
        Role::System,
        "System instructions remain exact.",
    )];

    let assert_context = |prepared: &[Message]| {
        assert_eq!(prepared.first(), instructions.first());
        assert_eq!(
            prepared
                .iter()
                .filter(|m| required.contains(m))
                .cloned()
                .collect::<Vec<_>>(),
            required
        );
        assert!(prepared.contains(&calls));
        assert!(matches!(prepared.last().unwrap().content.as_slice(),
                [Content::ToolResult { call_id, result }] if call_id == "evidence" && result["context_truncated"] == true));
    };
    let prepared = optimal_core::agent::prepare_fixture(&mut store, &instructions, 1050, 150)
        .await
        .unwrap();
    assert_context(&prepared);
    assert!(store.checkpoint().is_some());
    store.finish(RunStatus::Interrupted, None).await.unwrap();
    drop((store, db));

    let reopened = Database::open(&path).await.unwrap();
    let mut resumed = reopened.attach("task", "main").await.unwrap();
    resumed.begin(spec(), true).await.unwrap();
    assert_eq!(resumed.task_start(), Some(2));
    assert_context(
        &optimal_core::agent::prepare_fixture(&mut resumed, &instructions, 1050, 150)
            .await
            .unwrap(),
    );
    assert!(matches!(
        optimal_core::agent::prepare_fixture(&mut resumed, &instructions, 120, 50).await,
        Err(RunError::Limit("context tokens"))
    ));
    resumed.finish(RunStatus::Interrupted, None).await.unwrap();
    drop(resumed);

    reopened.fork("task", "main", "alternate").await.unwrap();
    let mut fork = reopened.attach("task", "alternate").await.unwrap();
    fork.begin(spec(), true).await.unwrap();
    assert_eq!(fork.task_start(), Some(2));
    assert_context(
        &optimal_core::agent::prepare_fixture(&mut fork, &instructions, 1050, 150)
            .await
            .unwrap(),
    );
    fork.finish(RunStatus::Interrupted, None).await.unwrap();
}
#[tokio::test]
async fn replay_measures_provider_retries_and_tool_dispatch_without_payloads() {
    let scratch = crate::test_scratch();
    let db = Database::open(scratch.path().join("metrics.sqlite"))
        .await
        .unwrap();
    let mut store = db.attach("metrics", "main").await.unwrap();
    optimal_providers::transport_tests::record_metrics(&mut store).await;
    let replay = db.replay("metrics", 0).await.unwrap();
    let metrics: Vec<_> = replay
        .iter()
        .filter(|event| matches!(event.kind.as_str(), "model_attempt" | "tool_dispatch"))
        .collect();
    assert_eq!(
        metrics
            .iter()
            .map(|event| event.kind.as_str())
            .collect::<Vec<_>>(),
        ["model_attempt", "tool_dispatch", "model_attempt"]
    );
    let first = &metrics[0].payload;
    let tool = &metrics[1].payload;
    let answer = &metrics[2].payload;
    assert_eq!(first["provider_requests"], 2);
    assert_eq!(first["provider_retries"], 1);
    assert_eq!(first["outcome"], "finished");
    assert_eq!(first["finish_reason"], "tool_calls");
    assert_eq!(tool["position"], 0);
    assert_eq!(tool["outcome"], "success");
    assert_eq!(answer["provider_requests"], 1);
    assert_eq!(answer["provider_retries"], 0);
    assert_eq!(answer["usage"]["total_tokens"], 16);
    for event in metrics {
        let encoded = event.payload.to_string();
        for sensitive in [
            "sanitized-fixture-key",
            "Private fixture prompt",
            "sample",
            "found",
        ] {
            assert!(
                !encoded.contains(sensitive),
                "diagnostics included {sensitive}"
            );
        }
        assert!(event.payload["duration_ms"].is_u64());
        println!("QA replay {} {}", event.kind, event.payload);
    }
}

#[cfg(windows)]
#[tokio::test]
async fn live_session_database_is_excluded_from_workspace_tools() {
    use optimal_core::{
        model::ToolCall,
        tools::{Decision, ToolPolicy, ToolRegistry},
    };
    use optimal_workspace::{Workspace, WorkspaceGrant, WorkspacePrograms};
    let scratch = test_scratch();
    let root = scratch.path();
    let database = Database::open(root.join("conversation.sqlite"))
        .await
        .unwrap();
    let _store = database.attach("fixture", "main").await.unwrap();
    let mut grant = WorkspaceGrant::default();
    grant.protect_database(root, database.path()).unwrap();
    let run = Workspace::open(root, grant, WorkspacePrograms::default())
        .unwrap()
        .start_run();
    let read = run
        .definitions()
        .iter()
        .find(|d| d.name == "read_file")
        .unwrap();
    for suffix in ["", "-wal", "-shm", "-journal", ".runner.lock"] {
        let call = read
            .validate(&ToolCall {
                id: "read".into(),
                name: "read_file".into(),
                arguments: json!({"path":format!("conversation.sqlite{suffix}")}).to_string(),
            })
            .unwrap();
        assert!(
            run.authorize(&call).await == Decision::Deny
                || matches!(
                    run.execute(&call, &tokio_util::sync::CancellationToken::new())
                        .await,
                    ToolOutcome::Denied
                )
        );
    }
}
