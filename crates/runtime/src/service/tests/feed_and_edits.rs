use super::*;

#[tokio::test]
async fn manual_compaction_round_trips_through_the_desktop_feed() {
    let scratch = crate::test_scratch();
    let server = Harness::start(&scratch.path().join("compact.sqlite"), &instance(&scratch)).await;
    server.configure(config()).await;
    let mut transcript = Transcript::default();
    let mut pipe = subscribe(&server.endpoint, key(), 0).await.unwrap();
    until(&mut pipe, &mut transcript, Transcript::synced).await;
    server.prompt(&"review the parser ".repeat(300)).await;
    until(&mut pipe, &mut transcript, |view| {
        committed(view) && !view.activity.active
    })
    .await;
    let before = assistant_count(&transcript);
    assert!(matches!(
        command(
            &server.endpoint,
            Request::Start {
                key: key(),
                input: Start::Compact
            }
        )
        .await
        .unwrap(),
        Frame::Accepted
    ));
    until(&mut pipe, &mut transcript, |view| {
        assistant_count(view) > before && !view.activity.active
    })
    .await;
    assert!(!transcript.activity.compacting);
    assert!(
        transcript
            .activity
            .last_finished_run
            .as_ref()
            .is_some_and(|run| !run.eligible)
    );
    assert!(transcript.activity.status.is_none());
    let snapshot = server
        .database
        .context_snapshot(key())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(snapshot.compaction_count, 1);
    server.shutdown().await;
}

#[test]
fn compaction_has_one_transient_status_and_preserves_other_notices() {
    let mut live = LiveBranch::default();
    execution::apply_live_event(&mut live, &RunEvent::State(RunState::PreparingContext));
    for (chunk, total) in [(1, 1), (1, 2), (2, 2)] {
        execution::apply_live_event(&mut live, &RunEvent::Compacting { chunk, total });
        assert!(live.activity.compacting);
        assert!(live.activity.status.is_none());
    }
    live.activity.status = Some("Keep this warning".into());
    execution::apply_live_event(&mut live, &RunEvent::Compacting { chunk: 1, total: 1 });
    execution::apply_live_event(&mut live, &RunEvent::State(RunState::WaitingForModel));
    assert!(!live.activity.compacting);
    assert_eq!(live.activity.status.as_deref(), Some("Keep this warning"));
}

use std::{
    env,
    process::{Child, Command, Stdio},
};

#[cfg(all(unix, feature = "workspace"))]
#[tokio::test]
async fn unix_denial_never_dispatches_an_approved_mode_command() {
    let scratch = crate::test_scratch();
    let workspace = scratch.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let server = Harness::start(&scratch.path().join("deny.sqlite"), &instance(&scratch)).await;
    server
        .configure(SessionConfig {
            workspace: workspace.display().to_string(),
            allow_write: true,
            allow_shell: true,
            ..config()
        })
        .await;
    let mut transcript = Transcript::default();
    let mut stream = subscribe(&server.endpoint, key(), 0).await.unwrap();
    until(&mut stream, &mut transcript, Transcript::synced).await;
    server.prompt("Exercise shell alias persistence").await;
    until(&mut stream, &mut transcript, |v| !v.pending.is_empty()).await;
    let (&id, pending) = transcript.pending.first_key_value().unwrap();
    assert_eq!(pending.operation.name(), "execute_command");
    assert_eq!(pending.operation.arguments()["shell"], "sh");
    command(
        &server.endpoint,
        Request::Resolve {
            id,
            decision: Decision::Deny,
        },
    )
    .await
    .unwrap();
    until(&mut stream, &mut transcript, committed).await;
    assert_eq!(transcript.latest_decision, Some((id, Decision::Deny)));
    assert!(!workspace.join("alias-test.txt").exists());
    assert!(
        !server
            .database
            .replay("fixture", 0)
            .await
            .unwrap()
            .iter()
            .any(|event| event.kind == "dispatch_claimed")
    );
    drop(stream);
    server.shutdown().await;
}

#[cfg(all(windows, feature = "workspace"))]
#[tokio::test]
async fn desktop_executes_shell_alias_once_and_continues_to_final_answer() {
    let scratch = crate::test_scratch();
    let workspace = scratch.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let server = Harness::start(&scratch.path().join("alias.sqlite"), &instance(&scratch)).await;
    server
        .configure(SessionConfig {
            workspace: workspace.display().to_string(),
            allow_write: true,
            allow_shell: true,
            full_control: true,
            ..config()
        })
        .await;
    let mut transcript = Transcript::default();
    let mut pipe = subscribe(&server.endpoint, key(), 0).await.unwrap();
    until(&mut pipe, &mut transcript, Transcript::synced).await;
    server.prompt("Exercise shell alias persistence").await;
    until(&mut pipe, &mut transcript, committed).await;
    assert_eq!(
        std::fs::read_to_string(workspace.join("alias-test.txt"))
            .unwrap()
            .trim(),
        "once"
    );
    assert!(
        matches!(transcript.items.last().unwrap().message.content.as_slice(),
        [Content::Text { text }] if text == backend::DEMO_ANSWER)
    );
    drop(pipe);
    server.shutdown().await;
}

#[cfg(feature = "workspace")]
#[tokio::test]
async fn desktop_replaces_rejected_previews_and_completes_after_two_validation_errors() {
    let scratch = crate::test_scratch();
    let workspace = scratch.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let server = Harness::start(
        &scratch.path().join("validation.sqlite"),
        &instance(&scratch),
    )
    .await;
    server
        .configure(SessionConfig {
            workspace: workspace.display().to_string(),
            allow_write: true,
            ..config()
        })
        .await;
    let mut transcript = Transcript::default();
    let mut pipe = subscribe(&server.endpoint, key(), 0).await.unwrap();
    until(&mut pipe, &mut transcript, Transcript::synced).await;
    server.prompt("Exercise tool validation recovery").await;
    until(&mut pipe, &mut transcript, |view| {
        view.preview
            .as_ref()
            .is_some_and(|preview| preview.text == "Rejected draft")
    })
    .await;
    let rejected_id = transcript.preview.as_ref().unwrap().id;
    until(&mut pipe, &mut transcript, |view| {
        view.preview
            .as_ref()
            .is_some_and(|preview| preview.text == "Correction draft")
    })
    .await;
    assert!(transcript.preview.as_ref().unwrap().id > rejected_id);
    assert!(
        transcript
            .activity
            .status
            .as_deref()
            .is_some_and(|s| s.contains("Retrying (1/4)")
                && s.contains("New proposal for write_file")
                && s.contains("did not run"))
    );
    until(&mut pipe, &mut transcript, |view| {
        committed(view) && !view.activity.active
    })
    .await;
    assert!(transcript.activity.status.is_none());
    assert!(transcript.preview.is_none() && transcript.pending.is_empty());
    assert_eq!(assistant_count(&transcript), 1);
    assert!(!workspace.join("fixture.txt").exists());
    let reopened = server
        .database
        .attach(&key().session, &key().branch)
        .await
        .unwrap();
    let events = server.database.replay(&key().session, 0).await.unwrap();
    let first = events
        .iter()
        .find(|e| e.kind == "tool_proposal_rejected")
        .unwrap();
    assert_eq!(first.payload["proposal_id"], rejected_id);
    assert_eq!(first.payload["calls"][0]["tool"], "write_file");
    assert!(first.payload["prior_batch_id"].is_null());
    assert_eq!(reopened.history().len(), 2);
    assert!(matches!(reopened.history()[1].content.as_slice(),
        [Content::Text { text }] if text == "Recovered after two rejected writes."));
    assert_eq!(reopened.history()[0].role, Role::User);
    drop(pipe);
    server.shutdown().await;
}

#[tokio::test]
async fn desktop_reopens_an_incomplete_response_and_continues_the_same_prompt() {
    let scratch = tempfile::tempdir().unwrap();
    let server = Harness::start(
        &scratch.path().join("truncated.sqlite"),
        &instance(&scratch),
    )
    .await;
    let mut configuration = config();
    configuration.tokens.max_output_tokens = Some(12_288);
    server.configure(configuration).await;
    let mut store = server.database.attach("fixture", "main").await.unwrap();
    store
        .begin(
            RunSpec {
                provider: "offline".into(),
                model: backend::DEMO_MODEL.into(),
                scope: json!(null),
                reasoning: Default::default(),
            },
            false,
        )
        .await
        .unwrap();
    let prompt = Message::text(Role::User, "Explain this workspace");
    store.append(vec![prompt.clone()]).await.unwrap();
    let mut partial = Message::text(Role::Assistant, "An unfinished answer");
    partial.metadata.finish_reason = Some(FinishReason::Length);
    store
        .finish(RunStatus::Truncated, Some(partial.clone()))
        .await
        .unwrap();
    drop(store);

    let mut pipe = subscribe(&server.endpoint, key(), 0).await.unwrap();
    let mut view = Transcript::default();
    until(&mut pipe, &mut view, |view| {
        view.synced() && view.durable_status.as_deref() == Some("truncated")
    })
    .await;
    assert_eq!(view.items.last().unwrap().message, partial);
    assert!(matches!(
        command(
            &server.endpoint,
            Request::Start {
                key: key(),
                input: Start::Continue
            }
        )
        .await
        .unwrap(),
        Frame::Accepted
    ));
    until(&mut pipe, &mut view, committed).await;
    assert_eq!(
        view.items
            .iter()
            .filter(|item| item.message.role == Role::User)
            .count(),
        1
    );
    assert_eq!(view.items.first().unwrap().message, prompt);
    assert_eq!(assistant_count(&view), 2);
    let journal = server.database.replay("fixture", 0).await.unwrap();
    let attempt = journal
        .iter()
        .find(|event| event.kind == "model_attempt")
        .unwrap();
    assert_eq!(attempt.payload["requested_output_tokens"], 12_288);
    assert_eq!(attempt.payload["output_limit_source"], "explicit");
    assert!(attempt.payload["estimated_input_tokens"].as_u64().unwrap() > 0);
    assert_eq!(attempt.payload["context_window_tokens"], 200_000);
    let context = view
        .prompt_context
        .expect("desktop projected prompt context");
    assert_eq!(context.window_tokens, Some(200_000));
    assert!(context.input_tokens > 0);
    assert_eq!(attempt.payload["finish_reason"], "stop");
    assert_eq!(attempt.payload["outcome"], "finished");
    assert_eq!(attempt.payload["provider_requests"], 0);
    assert_eq!(attempt.payload["provider_retries"], 0);
    assert!(attempt.payload["duration_ms"].is_u64());
    server.shutdown().await;
}

#[cfg(all(unix, feature = "workspace"))]
#[tokio::test]
async fn unix_cascade_undo_uses_published_snapshots_across_suspension() {
    use optimal_core::{model::ToolCall, tools::ToolOutcome};
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().canonicalize().unwrap().join("project");
    std::fs::create_dir(&project).unwrap();
    let file = project.join("notes");
    std::fs::write(&file, "start").unwrap();
    let db = Database::open(dir.path().join("profile.sqlite"))
        .await
        .unwrap();
    let service = Service::new(db.clone(), true).await.unwrap();
    let configuration = SessionConfig {
        workspace: project.display().to_string(),
        allow_write: true,
        ..config()
    };
    db.configure("fixture", configuration.clone())
        .await
        .unwrap();
    let mut ids = Vec::new();
    for replacement in ["one", "two"] {
        let mut store = db.attach("fixture", "main").await.unwrap();
        store
            .begin(
                RunSpec {
                    provider: "offline".into(),
                    model: backend::DEMO_MODEL.into(),
                    scope: json!(null),
                    reasoning: Default::default(),
                },
                false,
            )
            .await
            .unwrap();
        let id = store.last_run_id().unwrap();
        ids.push(id);
        let (tools, tracker) =
            backend::tools_with_tracker(&configuration, db.path(), None, false, None)
                .await
                .unwrap();
        let call = |name: &str, args: serde_json::Value| {
            tools
                .definitions()
                .iter()
                .find(|d| d.name == name)
                .unwrap()
                .validate(&ToolCall {
                    id: "test".into(),
                    name: name.into(),
                    arguments: args.to_string(),
                })
                .unwrap()
        };
        let token = CancellationToken::new();
        let ToolOutcome::Success { result } = tools
            .execute(&call("read_file", json!({"path":"notes"})), &token)
            .await
        else {
            panic!()
        };
        let edit = call(
            "write_file",
            json!({"path":"notes","revision":result["revision"],"content":replacement}),
        );
        assert!(tools.requires_approval(&edit));
        assert!(matches!(
            tools.execute(&edit, &token).await,
            ToolOutcome::Applied { .. }
        ));
        db.unix_edits(id, tracker.unwrap().take(), false)
            .await
            .unwrap();
        if replacement == "two" {
            std::fs::write(&file, "outside save").unwrap();
        }
        store
            .finish(
                RunStatus::Completed,
                Some(Message::text(Role::Assistant, "Done")),
            )
            .await
            .unwrap();
        drop(store);
        let records = db.unix_edits(id, Vec::new(), true).await.unwrap();
        let (summary, diff) =
            optimal_workspace::summarize(id, configuration.workspace.clone(), "completed", records)
                .unwrap();
        db.record_run_summary(id, summary, diff).await.unwrap();
    }
    let undo = || Request::UndoRun {
        key: key(),
        run_id: ids[0],
    };
    assert!(service.request(undo()).await.is_err());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "outside save");
    std::fs::write(&file, "two").unwrap();
    let result = service.request(undo()).await.unwrap();
    assert!(
        matches!(result,Frame::RunUndone{reverted_run_ids,..} if reverted_run_ids==vec![ids[1],ids[0]])
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "start");
}

#[cfg(all(unix, feature = "workspace"))]
#[tokio::test]
async fn approved_unix_creation_survives_restart_and_undo_refuses_outside_saves() {
    let scratch = tempfile::tempdir().unwrap();
    let repo = scratch.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let db = scratch.path().join("undo.sqlite");
    let name = instance(&scratch);
    let server = Harness::start(&db, &name).await;
    server
        .configure(SessionConfig {
            workspace: repo.display().to_string(),
            allow_write: true,
            ..config()
        })
        .await;
    let mut pipe = subscribe(&server.endpoint, key(), 0).await.unwrap();
    let mut view = Transcript::default();
    server.prompt("Write the demo file").await;
    until(&mut pipe, &mut view, |v| !v.pending.is_empty()).await;
    let path = repo.join("optimal-demo.txt");
    assert!(!path.exists());
    let id = *view.pending.first_key_value().unwrap().0;
    command(
        &server.endpoint,
        Request::Resolve {
            id,
            decision: Decision::Allow,
        },
    )
    .await
    .unwrap();
    until(&mut pipe, &mut view, committed).await;
    drop(pipe);
    server.shutdown().await;
    let original = std::fs::read(&path).unwrap();
    let server = Harness::start(&db, &name).await;
    let (_, _, state) = server
        .database
        .history_snapshot(key(), None, 30)
        .await
        .unwrap()
        .unwrap();
    let summary = state.latest_run_summary.unwrap();
    assert_eq!(summary.files[0].path, "optimal-demo.txt");
    let run_id = summary.run_id;
    let undo = || Request::UndoRun { key: key(), run_id };
    std::fs::write(&path, "external").unwrap();
    assert!(command(&server.endpoint, undo()).await.is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "external");
    std::fs::write(&path, original).unwrap();
    assert!(matches!(
        command(&server.endpoint, undo()).await.unwrap(),
        Frame::RunUndone { .. }
    ));
    assert!(!path.exists());
    server.shutdown().await;
}

#[cfg(all(unix, feature = "workspace"))]
#[tokio::test]
async fn unix_workspace_rechecks_saved_grants_when_opening_tools() {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("service.sqlite");
    let mut configuration = SessionConfig {
        workspace: dir.path().to_string_lossy().into_owned(),
        ..config()
    };
    backend::validate(&mut configuration, true, &database)
        .await
        .unwrap();
    let tools = backend::tools(&configuration, &database).await.unwrap();
    assert_eq!(tools.definitions().len(), 5);
    for (write, shell, full) in [
        (true, true, false),
        (false, true, false),
        (true, true, true),
    ] {
        configuration.allow_write = write;
        configuration.allow_shell = shell;
        configuration.full_control = full;
        if write {
            backend::validate(&mut configuration, true, &database)
                .await
                .unwrap();
            let tools = backend::tools(&configuration, &database).await.unwrap();
            assert_eq!(tools.approval_scope()["shell_execution"], "host");
            assert_eq!(tools.approval_scope()["full_control"], full);
            continue;
        }
        assert!(
            backend::validate(&mut configuration, true, &database)
                .await
                .is_err()
        );
        assert!(backend::tools(&configuration, &database).await.is_err());
    }
}

#[cfg(feature = "workspace")]
#[tokio::test]
async fn workspace_browser_lists_live_files_and_pages_local_paths() {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("service.sqlite");
    let service = Harness::start(&database, &instance(&dir)).await;
    std::fs::write(
        dir.path().join("example.rs"),
        "pub fn example() {}\n".repeat(165),
    )
    .unwrap();
    std::fs::write(dir.path().join("notes.txt"), "protected").unwrap();
    #[cfg(unix)]
    std::fs::write(dir.path().join(".env"), "private").unwrap();
    service
        .configure(SessionConfig {
            tokens: Default::default(),
            workspace: dir.path().to_string_lossy().into_owned(),
            protected: vec!["notes.txt".into()],
            ..config()
        })
        .await;

    let Frame::WorkspaceDirectory { entries, truncated } = command(
        &service.endpoint,
        Request::WorkspaceDirectory {
            key: key(),
            path: ".".into(),
        },
    )
    .await
    .unwrap() else {
        panic!("expected the workspace listing")
    };
    assert!(!truncated);
    assert!(entries.iter().any(|entry| entry.path == "example.rs"));
    assert!(entries.iter().any(|entry| entry.path == "notes.txt"));
    #[cfg(unix)]
    assert!(!entries.iter().any(|entry| entry.path == ".env"));
    let Frame::WorkspaceFile {
        lines,
        truncated: true,
        next_line: Some(next_line),
    } = command(
        &service.endpoint,
        Request::WorkspaceFile {
            key: key(),
            path: "example.rs".into(),
            start_line: 1,
        },
    )
    .await
    .unwrap()
    else {
        panic!("expected the first page of source")
    };
    assert_eq!(lines[0].number, 1);
    assert_eq!(lines[0].text, "pub fn example() {}");
    assert_eq!(next_line, 161);
    for path in [
        "example.rs:stream",
        "missing-file.txt",
        #[cfg(unix)]
        ".env",
    ] {
        assert!(
            command(
                &service.endpoint,
                Request::WorkspaceFile {
                    key: key(),
                    path: path.into(),
                    start_line: 1
                },
            )
            .await
            .is_err()
        );
    }
    service.shutdown().await;
}

#[tokio::test]
async fn named_endpoint_restores_partial_preview_and_replays_a_lost_final_delivery() {
    let scratch = crate::test_scratch();
    let server = Harness::start(
        &scratch.path().join("reconnect.sqlite"),
        &instance(&scratch),
    )
    .await;
    server.configure(config()).await;
    let mut original = Transcript::default();
    let mut uninterrupted = subscribe(&server.endpoint, key(), 0).await.unwrap();
    until(&mut uninterrupted, &mut original, Transcript::synced).await;
    let prompt = "Reply to this fixture.\n".repeat(4_000);
    server.prompt(&prompt).await;
    let mut resumed = Transcript::default();
    let mut first = subscribe(&server.endpoint, key(), 0).await.unwrap();
    until(&mut first, &mut resumed, |view| {
        view.preview
            .as_ref()
            .is_some_and(|preview| preview.next_offset > 0)
    })
    .await;
    let partial = resumed.preview.clone().unwrap();
    drop(first);
    resumed.disconnected();
    let mut second = subscribe(&server.endpoint, key(), resumed.cursor)
        .await
        .unwrap();
    until(&mut second, &mut resumed, Transcript::synced).await;
    let restored = resumed.preview.clone().unwrap();
    assert_eq!(restored.id, partial.id);
    assert!(restored.text.starts_with(&partial.text));
    assert_eq!(restored.next_offset, restored.text.len());
    resumed
        .apply(Frame::Delta {
            id: restored.id,
            offset: 0,
            text: restored.text.clone(),
            reasoning: None,
        })
        .unwrap();
    assert_eq!(resumed.preview.as_ref(), Some(&restored));
    assert!(
        resumed
            .apply(Frame::Delta {
                id: restored.id,
                offset: restored.next_offset + 1,
                text: "gap".into(),
                reasoning: None
            })
            .is_err()
    );
    for _ in 0..2 {
        resumed
            .apply(Frame::Delta {
                id: restored.id,
                offset: restored.next_offset,
                text: String::new(),
                reasoning: Some(wire::ReasoningDelta {
                    offset: 0,
                    text: "Thinking…".into(),
                }),
            })
            .unwrap();
    }
    let preview = resumed.preview.as_ref().unwrap();
    assert_eq!(preview.reasoning, "Thinking…");
    assert_eq!(preview.text, restored.text);
    until(&mut uninterrupted, &mut original, committed).await;
    assert_eq!(assistant_count(&resumed), 0);
    drop(second);
    resumed.disconnected();
    let mut final_connection = subscribe(&server.endpoint, key(), resumed.cursor)
        .await
        .unwrap();
    until(&mut final_connection, &mut resumed, |view| {
        view.synced() && committed(view)
    })
    .await;
    assert_eq!(resumed.items, original.items);
    assert_eq!(resumed.items[0].message, Message::text(Role::User, prompt));
    let assistant = resumed.items.last().unwrap();
    assert!(
        matches!(assistant.message.content.as_slice(), [Content::Text { text }] if text == backend::DEMO_ANSWER)
    );
    assert_eq!(assistant.id, partial.id);
    assert_eq!(assistant_count(&resumed), 1);
    assert!(resumed.preview.is_none());
    assert!(
        server
            .database
            .replay("fixture", 0)
            .await
            .unwrap()
            .iter()
            .any(|event| event.kind == "run_finished")
    );
    server.shutdown().await;
}

#[tokio::test]
async fn a_commit_during_replay_handoff_arrives_once_with_the_exact_message_id() {
    let scratch = crate::test_scratch();
    let db = Database::open(scratch.path().join("handoff.sqlite"))
        .await
        .unwrap();
    db.configure("fixture", config()).await.unwrap();
    let mut store = db.attach("fixture", "main").await.unwrap();
    store
        .begin(
            RunSpec {
                provider: "offline".into(),
                model: backend::DEMO_MODEL.into(),
                scope: json!(null),
                reasoning: Default::default(),
            },
            false,
        )
        .await
        .unwrap();
    store
        .append(
            (0..80)
                .map(|i| Message::text(Role::User, format!("Seed {i} {}", "line ".repeat(30))))
                .collect(),
        )
        .await
        .unwrap();
    store
        .finish(
            RunStatus::Completed,
            Some(Message::text(Role::Assistant, "Seed response.")),
        )
        .await
        .unwrap();
    drop(store);
    let old_mark = db.feed_head(&key()).await.unwrap().through;
    let service = Service::new(db.clone(), true).await.unwrap();
    let (mut client, peer) = tokio::io::duplex(256);
    let connection = service.clone();
    let server = tokio::spawn(async move { connection.connection(peer).await });
    wire::write(
        &mut client,
        Request::Subscribe {
            key: key(),
            after: 0,
        },
    )
    .await
    .unwrap();
    let mut view = Transcript::default();
    let first = wire::version(wire::read::<Frame>(&mut client).await.unwrap()).unwrap();
    view.apply(first).unwrap();
    assert!(!view.synced());
    service
        .start(
            key(),
            Start::Prompt {
                text: "Commit during initial replay.".into(),
            },
        )
        .await
        .unwrap();
    time::timeout(Duration::from_secs(8), async {
        loop {
            let later = db.replay("fixture", old_mark).await.unwrap();
            if later
                .iter()
                .any(|event| event.kind == "run_finished" && event.payload == "completed")
            {
                break;
            }
            time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();
    until(&mut client, &mut view, Transcript::synced).await;
    assert_eq!(
        view.cursor, old_mark,
        "the initial replay used its original high-water mark"
    );
    assert_eq!(assistant_count(&view), 1);
    until(&mut client, &mut view, |view| {
        assistant_count(view) == 2 && committed(view)
    })
    .await;
    let final_event = db
        .replay("fixture", old_mark)
        .await
        .unwrap()
        .into_iter()
        .find(|event| event.kind == "message" && event.payload["role"] == "assistant")
        .unwrap();
    let transcript = view.items.clone();
    view.apply(Frame::Durable {
        event: final_event.clone(),
    })
    .unwrap();
    assert_eq!(view.items, transcript);
    assert_eq!(
        view.items.last().unwrap().id,
        final_event.payload["metadata"]["stream_id"]
            .as_i64()
            .unwrap()
    );
    let (mut complete, peer) = tokio::io::duplex(4096);
    let another = service.clone();
    let other = tokio::spawn(async move { another.connection(peer).await });
    wire::write(
        &mut complete,
        Request::Subscribe {
            key: key(),
            after: 0,
        },
    )
    .await
    .unwrap();
    let mut independent = Transcript::default();
    until(&mut complete, &mut independent, Transcript::synced).await;
    assert_eq!(view.items, independent.items);
    drop((client, complete));
    server.await.unwrap().unwrap();
    other.await.unwrap().unwrap();
}

#[cfg(feature = "workspace")]
#[tokio::test]
async fn recreated_desktop_client_restores_pending_approval_and_both_clients_observe_the_winner() {
    let scratch = crate::test_scratch();
    let repo = scratch.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let server = Harness::start(
        &scratch.path().join("approvals.sqlite"),
        &instance(&scratch),
    )
    .await;
    server
        .configure(SessionConfig {
            tokens: Default::default(),
            workspace: repo.to_string_lossy().into(),
            allow_write: true,
            ..config()
        })
        .await;
    let mut first = subscribe(&server.endpoint, key(), 0).await.unwrap();
    let mut initial = Transcript::default();
    server.prompt("Write the demo file").await;
    until(&mut first, &mut initial, |view| !view.pending.is_empty()).await;
    assert!(!repo.join("optimal-demo.txt").exists());
    let id = *initial.pending.first_key_value().unwrap().0;
    let mut window = connect(&server.endpoint).await.unwrap();
    wire::write(
        &mut window,
        Request::SubscribeWindow {
            key: key(),
            after: None,
            around: None,
            limit: wire::DEFAULT_HISTORY_LIMIT,
        },
    )
    .await
    .unwrap();
    let reply = time::timeout(Duration::from_secs(5), wire::read(&mut window))
        .await
        .unwrap()
        .and_then(wire::version)
        .unwrap();
    let Frame::WindowStart { state, .. } = reply else {
        panic!("{reply:?}")
    };
    assert_eq!(state.pending.get(&id).unwrap().id, id);
    drop(window);
    command(
        &server.endpoint,
        Request::Fork {
            key: key(),
            branch: "fork".into(),
        },
    )
    .await
    .unwrap();
    let mut fork = subscribe(
        &server.endpoint,
        SessionKey {
            session: "fixture".into(),
            branch: "fork".into(),
        },
        0,
    )
    .await
    .unwrap();
    let mut fork_view = Transcript::default();
    until(&mut fork, &mut fork_view, Transcript::synced).await;
    assert!(fork_view.pending.is_empty());
    assert_eq!(fork_view.items, initial.items);
    drop(fork);
    drop(first);
    drop(initial);
    let mut first = subscribe(&server.endpoint, key(), 0).await.unwrap();
    let mut second = subscribe(&server.endpoint, key(), 0).await.unwrap();
    let (mut first_view, mut second_view) = (Transcript::default(), Transcript::default());
    tokio::join!(
        until(&mut first, &mut first_view, |view| view
            .pending
            .contains_key(&id)),
        until(&mut second, &mut second_view, |view| view
            .pending
            .contains_key(&id))
    );
    let resolve = |decision| command(&server.endpoint, Request::Resolve { id, decision });
    let (a, b) = tokio::join!(resolve(Decision::Allow), resolve(Decision::Deny));
    let recorded = match a.unwrap() {
        Frame::Decision { recorded, .. } => recorded,
        frame => panic!("{frame:?}"),
    };
    assert!(matches!(b.unwrap(), Frame::Decision { recorded: other, .. } if other == recorded));
    tokio::join!(
        until(&mut first, &mut first_view, committed),
        until(&mut second, &mut second_view, committed)
    );
    assert_eq!(first_view.latest_decision, Some((id, recorded)));
    assert_eq!(second_view.latest_decision, Some((id, recorded)));
    assert_eq!(first_view.items, second_view.items);
    assert_eq!(
        repo.join("optimal-demo.txt").exists(),
        recorded == Decision::Allow
    );
    let journal = server.database.replay("fixture", 0).await.unwrap();
    assert_eq!(
        journal
            .iter()
            .filter(|event| event.kind == "dispatch_claimed")
            .count(),
        usize::from(recorded == Decision::Allow)
    );
    assert_eq!(
        journal
            .iter()
            .filter(|event| event.kind == "approval_resolved")
            .count(),
        1
    );
    assert_eq!(
        journal
            .iter()
            .filter(|event| event.kind == "tool_dispatch")
            .count(),
        usize::from(recorded == Decision::Allow)
    );
    server.shutdown().await;
}

#[tokio::test]
async fn service_crash_fixture() {
    let (Some(db), Ok(instance)) = (
        env::var_os("OPTIMAL_PHASE4_DB"),
        env::var("OPTIMAL_PHASE4_INSTANCE"),
    ) else {
        return;
    };
    let server = Service::new(Database::open(db).await.unwrap(), true)
        .await
        .unwrap();
    server
        .serve(
            Endpoint::for_user(&instance).unwrap(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn native_history_fixture() {
    let Some(path) = env::var_os("OPTIMAL_PHASE4_NATIVE_HISTORY") else {
        return;
    };
    let database = Database::open(path).await.unwrap();
    database.configure("desktop-smoke", config()).await.unwrap();
    let mut store = database.attach("desktop-smoke", "main").await.unwrap();
    store
        .begin(
            RunSpec {
                provider: "offline".into(),
                model: backend::DEMO_MODEL.into(),
                scope: json!(null),
                reasoning: Default::default(),
            },
            false,
        )
        .await
        .unwrap();
    let count = env::var("OPTIMAL_PHASE4_HISTORY_MESSAGES")
        .ok()
        .map(|value| value.parse::<usize>().expect("valid fixture message count"))
        .unwrap_or(2200);
    let messages = (0..count).map(|index| {
        if index % 11 == 0 {
            Message { role: Role::Tool, metadata: MessageMetadata::default(),
                content: vec![Content::ToolResult { call_id: format!("tool-{index}"),
                    result: json!({"status":"success","result":{"stdout":"visible log row\n".repeat(3000)}}) }] }
        } else if index % 13 == 0 {
            let mut message = Message::text(Role::Assistant, format!("## History message {index}\n\n{}",
                "A variable-height Markdown paragraph.\n\n```rust\nlet x = 42;\n```\n\n".repeat(4)));
            message.content.push(Content::Reasoning { text: "Reasoning about this history entry.\n".repeat(12) });
            message
        } else {
            Message::text(if index % 2 == 0 { Role::User } else { Role::Assistant },
                format!("History message {index}"))
        }
    }).collect();
    store.append(messages).await.unwrap();
    let edit = "--- a/src/example.rs\n+++ b/src/example.rs\n@@ -1,3 +1,3 @@\n fn greet() {\n-    println!(\"Hello, world!\");\n+    println!(\"Hello, Optimal!\");\n }\n";
    let mut staged = String::new();
    for n in 0..36 {
        use std::fmt::Write;
        let path = format!("examples/fixture-{n}.rs");
        write!(
            staged,
            "diff --git a/{path} b/{path}\n--- /dev/null\n+++ b/{path}\n@@ -0,0 +1,36 @@\n"
        )
        .unwrap();
        for line in 0..36 {
            writeln!(staged, "+const VALUE_{line}: &str = \"Example line for archived patch paging and horizontal scrolling {}\";", "0123456789".repeat(7)).unwrap();
        }
    }
    store
        .append(
            [
                json!({"status": "success", "result": {
                    "porcelain": "AM examples/fixture-0.rs\n", "staged": staged,
                    "unstaged": "diff --git a/examples/fixture-0.rs b/examples/fixture-0.rs\n--- a/examples/fixture-0.rs\n+++ b/examples/fixture-0.rs\n@@ -1 +1 @@\n-old\n+new\n",
                }}),
                json!({"status": "success", "result": {
                    "path": "src/example.rs", "edit": "unapplied", "diff": edit,
                }}),
                json!({"status": "applied", "result": {
                    "path": "src/example.rs", "edit": "applied", "diff": edit,
                }}),
            ]
            .into_iter()
            .enumerate()
            .map(|(n, result)| Message {
                role: Role::Tool,
                metadata: MessageMetadata::default(),
                content: vec![Content::ToolResult {
                    call_id: format!("diff-fixture-{n}"),
                    result,
                }],
            })
            .collect(),
        )
        .await
        .unwrap();
    store
        .finish(
            RunStatus::Completed,
            Some(Message::text(Role::Assistant, "Seed history complete.")),
        )
        .await
        .unwrap();
}

struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn start_crash_fixture(path: &Path, name: &str) -> (ChildGuard, Endpoint) {
    let endpoint = Endpoint::for_user(name).unwrap();
    let child = Command::new(env::current_exe().unwrap())
        .args([
            "--exact",
            "service::tests::feed_and_edits::service_crash_fixture",
        ])
        .env("OPTIMAL_PHASE4_DB", path)
        .env("OPTIMAL_PHASE4_INSTANCE", name)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let child = ChildGuard(child);
    wait_ready(&endpoint).await;
    (child, endpoint)
}

#[cfg(all(unix, feature = "workspace"))]
#[tokio::test]
async fn interrupted_approval_resumes_once_only_after_a_decision() {
    for decision in [Decision::Allow, Decision::Deny] {
        let scratch = crate::test_scratch();
        let path = scratch.path().join("approval.sqlite");
        let repo = scratch.path().join("Approval project");
        std::fs::create_dir(&repo).unwrap();
        let target = repo.join("optimal-demo.txt");
        let name = instance(&scratch);
        let (mut child, endpoint) = start_crash_fixture(&path, &name).await;
        command(
            &endpoint,
            Request::Configure {
                session: key().session,
                configuration: SessionConfig {
                    workspace: repo.canonicalize().unwrap().display().to_string(),
                    allow_write: true,
                    ..config()
                },
            },
        )
        .await
        .unwrap();
        let mut feed = subscribe(&endpoint, key(), 0).await.unwrap();
        command(
            &endpoint,
            Request::Start {
                key: key(),
                input: Start::Prompt {
                    text: "Write the demo file".into(),
                },
            },
        )
        .await
        .unwrap();
        let mut view = Transcript::default();
        until(&mut feed, &mut view, |v| !v.pending.is_empty()).await;
        let id = *view.pending.keys().next().unwrap();
        child.0.kill().unwrap();
        child.0.wait().unwrap();
        drop(feed);
        let server = Harness::start(&path, &name).await;
        let resume = |approval_id| {
            command(
                &server.endpoint,
                Request::ResumeApprovalRun {
                    key: key(),
                    approval_id,
                },
            )
        };
        assert!(resume(id).await.is_err());
        command(&server.endpoint, Request::Resolve { id, decision })
            .await
            .unwrap();
        assert!(resume(id + 1).await.is_err());
        assert!(!target.exists());
        let mut restored = subscribe(&server.endpoint, key(), 0).await.unwrap();
        let mut view = Transcript::default();
        until(&mut restored, &mut view, Transcript::synced).await;
        assert_eq!(view.latest_decision, Some((id, decision)));
        assert_eq!(
            view.durable_status.as_deref(),
            Some(wire::APPROVAL_CONTINUATION_STATUS)
        );
        let (a, b) = tokio::join!(resume(id), resume(id));
        assert_ne!(a.is_ok(), b.is_ok(), "{a:?} {b:?}");
        until(&mut restored, &mut view, committed).await;
        assert!(resume(id).await.is_err());
        assert_eq!(target.exists(), decision == Decision::Allow);
        let events = server.database.replay("fixture", 0).await.unwrap();
        let count = |kind: &str| events.iter().filter(|event| event.kind == kind).count();
        assert_eq!(count("run_resumed"), 1);
        assert_eq!(
            count("dispatch_claimed"),
            usize::from(decision == Decision::Allow)
        );
        drop(restored);
        server.shutdown().await;
    }
}

#[tokio::test]
async fn crashing_service_mid_stream_replay_clears_the_preview_and_marks_interrupted() {
    let scratch = crate::test_scratch();
    let path = scratch.path().join("crash.sqlite");
    let name = instance(&scratch);
    let (mut child, endpoint) = start_crash_fixture(&path, &name).await;
    command(
        &endpoint,
        Request::Configure {
            session: key().session,
            configuration: config(),
        },
    )
    .await
    .unwrap();
    let mut feed = subscribe(&endpoint, key(), 0).await.unwrap();
    command(
        &endpoint,
        Request::Start {
            key: key(),
            input: Start::Prompt {
                text: "Interrupt this reply.".into(),
            },
        },
    )
    .await
    .unwrap();
    let mut view = Transcript::default();
    until(&mut feed, &mut view, |view| {
        view.preview
            .as_ref()
            .is_some_and(|preview| preview.next_offset > 0)
    })
    .await;
    child.0.kill().unwrap();
    child.0.wait().unwrap();
    drop(feed);
    view.disconnected();
    let restarted = Harness::start(&path, &name).await;
    let mut restored = subscribe(&restarted.endpoint, key(), view.cursor)
        .await
        .unwrap();
    until(&mut restored, &mut view, |view| {
        view.synced() && view.durable_status.as_deref() == Some("interrupted")
    })
    .await;
    assert!(view.preview.is_none());
    assert_eq!(assistant_count(&view), 0);
    assert_eq!(view.items.len(), 1);
    restarted.shutdown().await;
}

#[test]
fn high_volume_projection_retains_stable_transcript_and_bounds_tool_details() {
    let mut view = Transcript::default();
    let start = std::time::Instant::now();
    for sequence in 1..=2200 {
        let details = sequence % 11 == 0;
        let message = if details {
            Message {
                role: Role::Tool,
                metadata: MessageMetadata::default(),
                content: vec![Content::ToolResult {
                    call_id: format!("command-{sequence}"),
                    result: json!({ "status":"success", "result": {"stdout":"x".repeat(48 * 1024)} }),
                }],
            }
        } else {
            Message::text(
                Role::Assistant,
                format!("Message {sequence}\nExact text 🦀"),
            )
        };
        view.apply(Frame::Durable {
            event: Event {
                id: sequence,
                sequence,
                run_id: Some(1),
                branch: "main".into(),
                kind: "message".into(),
                payload: serde_json::to_value(message).unwrap(),
            },
        })
        .unwrap();
    }
    let output = view
        .items
        .iter()
        .flat_map(|item| &item.message.content)
        .map(|part| match part {
            Content::ToolResult { result, .. } => result.to_string().len(),
            _ => 0,
        })
        .sum::<usize>();
    assert!(output <= 2 * 1024 * 1024 + 16_384);
    assert_eq!(view.items.len(), 2200);
    assert_eq!(
        view.items[1].message,
        Message::text(Role::Assistant, "Message 2\nExact text 🦀")
    );
    assert!(start.elapsed() < Duration::from_secs(10));
}

#[tokio::test]
async fn unknown_desktop_requests_receive_an_error_frame() {
    let dir = tempfile::tempdir().unwrap();
    let database = Database::open(dir.path().join("unknown-request.sqlite"))
        .await
        .unwrap();
    let service = Service::new(database, true).await.unwrap();
    let (peer, mut client) = tokio::io::duplex(1024);
    let connection = tokio::spawn(async move { service.connection(peer).await });
    wire::write(&mut client, json!({ "type": "unsupported_request" }))
        .await
        .unwrap();
    assert!(matches!(
        wire::read(&mut client).await.and_then(wire::version).unwrap(),
        Frame::Error { message } if message == "invalid IPC packet"
    ));
    connection.await.unwrap().unwrap();
}

#[tokio::test]
async fn the_client_rejects_wrong_versions_and_oversized_ipc_headers() {
    use tokio::io::AsyncWriteExt;
    assert!(
        wire::version(wire::Packet {
            version: 0,
            body: Frame::Accepted
        })
        .is_err()
    );
    let (mut writer, mut reader) = tokio::io::duplex(8);
    writer.write_u32(u32::MAX).await.unwrap();
    assert_eq!(
        wire::read::<Frame>(&mut reader).await.err().unwrap().kind(),
        io::ErrorKind::InvalidData
    );
}

#[tokio::test]
async fn steering_stop_and_retry_share_the_same_durable_service_session() {
    let scratch = crate::test_scratch();
    let server = Harness::start(&scratch.path().join("controls.sqlite"), &instance(&scratch)).await;
    server.configure(config()).await;
    let mut pipe = subscribe(&server.endpoint, key(), 0).await.unwrap();
    let mut view = Transcript::default();
    server.prompt("Original prompt.").await;
    until(&mut pipe, &mut view, |view| {
        view.preview
            .as_ref()
            .is_some_and(|preview| preview.next_offset > 0)
    })
    .await;
    command(
        &server.endpoint,
        Request::Steer {
            key: key(),
            text: "Steering input.".into(),
        },
    )
    .await
    .unwrap();
    until(&mut pipe, &mut view, |view| {
        committed(view) && !view.activity.active
    })
    .await;
    assert!(
        view.items
            .iter()
            .any(|row| row.message == Message::text(Role::User, "Steering input."))
    );
    let count = assistant_count(&view);
    server.prompt("Retry this later.").await;
    until(&mut pipe, &mut view, |view| {
        view.preview
            .as_ref()
            .is_some_and(|preview| preview.next_offset > 0)
    })
    .await;
    command(&server.endpoint, Request::Stop { key: key() })
        .await
        .unwrap();
    until(&mut pipe, &mut view, |view| {
        view.durable_status.as_deref() == Some("cancelled") && !view.activity.active
    })
    .await;
    assert_eq!(assistant_count(&view), count);
    assert!(view.preview.is_none());
    command(
        &server.endpoint,
        Request::Start {
            key: key(),
            input: Start::Retry,
        },
    )
    .await
    .unwrap();
    until(&mut pipe, &mut view, |view| {
        assistant_count(view) > count && committed(view)
    })
    .await;
    assert_eq!(
        view.items
            .iter()
            .filter(|row| row.message == Message::text(Role::User, "Retry this later."))
            .count(),
        1
    );
    server.shutdown().await;
}

#[tokio::test]
async fn version_one_journals_migrate_and_keep_their_conversation() {
    let scratch = crate::test_scratch();
    let path = scratch.path().join("version1.sqlite");
    {
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(include_str!("../../storage/sqlite/migrations/schema.sql"))
            .unwrap();
        db.execute_batch(
            "PRAGMA user_version=1;
            PRAGMA application_id=1330664525;
            INSERT INTO sessions(name,next_sequence) VALUES ('older',2);
            INSERT INTO branches(id,session_id,name) VALUES (1,1,'main');
            INSERT INTO runs(id,branch_id,spec,status) VALUES (1,1,'{}','completed');",
        )
        .unwrap();
        db.execute("INSERT INTO events(id,session_id,run_id,sequence,kind,payload) VALUES (1,1,1,1,'message',?)",
            [serde_json::to_string(&Message::text(Role::Assistant, "Previous answer.")).unwrap()]).unwrap();
        db.execute("UPDATE branches SET head=1 WHERE id=1", [])
            .unwrap();
    }
    let db = Database::open_existing(&path).await.unwrap();
    let entries = db.navigation().await.unwrap();
    assert_eq!(entries[0].key.session, "older");
    assert!(entries[0].config.is_none());
    db.configure("older", config()).await.unwrap();
    let store = db.attach("older", "main").await.unwrap();
    assert_eq!(
        store.history(),
        &[Message::text(Role::Assistant, "Previous answer.")]
    );
    let page = db
        .history(
            SessionKey {
                session: "older".into(),
                branch: "main".into(),
            },
            wire::HistoryCursor::Latest,
            30,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(page.items[0].message, store.history()[0]);
}

#[tokio::test]
async fn window_subscription_bootstraps_once_and_streams_independently_of_older_pages() {
    let scratch = crate::test_scratch();
    let db = Database::open(scratch.path().join("window.sqlite"))
        .await
        .unwrap();
    let service = Service::new(db.clone(), true).await.unwrap();
    let key = key();
    service
        .request(Request::Configure {
            session: key.session.clone(),
            configuration: config(),
        })
        .await
        .unwrap();
    let mut store = db.attach(&key.session, &key.branch).await.unwrap();
    store
        .begin(
            RunSpec {
                model: backend::DEMO_MODEL.into(),
                provider: "offline".into(),
                scope: json!(null),
                reasoning: Default::default(),
            },
            false,
        )
        .await
        .unwrap();
    store
        .append(
            (0..100)
                .map(|index| Message::text(Role::User, format!("Seed {index}")))
                .collect(),
        )
        .await
        .unwrap();
    store
        .finish(
            RunStatus::Completed,
            Some(Message::text(Role::Assistant, "Seed complete.")),
        )
        .await
        .unwrap();
    drop(store);

    let (mut pipe, peer) = tokio::io::duplex(4096);
    let feed = service.clone();
    let feed_task = tokio::spawn(async move { feed.connection(peer).await });
    wire::write(
        &mut pipe,
        Request::SubscribeWindow {
            key: key.clone(),
            after: None,
            around: None,
            limit: 30,
        },
    )
    .await
    .unwrap();
    let first = time::timeout(Duration::from_secs(5), wire::read(&mut pipe))
        .await
        .unwrap()
        .and_then(wire::version)
        .unwrap();
    let Frame::WindowStart {
        through,
        page,
        state,
    } = first
    else {
        panic!("{first:?}")
    };
    assert_eq!(page.items.len(), 30);
    assert!(page.has_older && !page.has_newer);
    let oldest = page.items[0].sequence;
    let tail = page.items.last().unwrap().sequence;
    let mut transcript = Transcript::default();
    transcript.apply_window_state(through, *state).unwrap();
    let history = tokio::spawn({
        let service = service.clone();
        let key = key.clone();
        async move {
            let (mut pipe, peer) = tokio::io::duplex(4096);
            let server = tokio::spawn(async move { service.connection(peer).await });
            wire::write(
                &mut pipe,
                Request::History {
                    key,
                    cursor: wire::HistoryCursor::Before { sequence: oldest },
                    limit: 30,
                },
            )
            .await
            .unwrap();
            let reply = wire::version(wire::read(&mut pipe).await.unwrap()).unwrap();
            server.await.unwrap().unwrap();
            reply
        }
    });
    service
        .start(
            key.clone(),
            Start::Prompt {
                text: "Check the bounded feed.".into(),
            },
        )
        .await
        .unwrap();
    time::timeout(Duration::from_secs(8), async {
        let mut commits = Vec::new();
        while transcript.durable_status.as_deref() != Some("completed") || commits.len() < 2 {
            match wire::version(wire::read(&mut pipe).await.unwrap()).unwrap() {
                Frame::WindowCommit { item } => {
                    assert!(item.sequence > tail);
                    let item = item.into();
                    assert!(transcript.observe_window_commit(&item).unwrap());
                    assert!(!transcript.observe_window_commit(&item).unwrap());
                    commits.push(item);
                }
                frame => transcript.apply(frame).unwrap(),
            }
        }
        assert_eq!(commits.len(), 2);
        assert!(transcript.preview.is_none());
        assert_eq!(
            commits[0].message,
            Message::text(Role::User, "Check the bounded feed.")
        );
        assert_eq!(commits[1].message.role, Role::Assistant);
    })
    .await
    .unwrap();
    let Frame::HistoryPage { page } = history.await.unwrap() else {
        panic!("expected older history")
    };
    assert_eq!(page.items.len(), 30);
    assert!(page.items.last().unwrap().sequence < oldest);
    drop(pipe);
    if let Err(error) = feed_task.await.unwrap() {
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    }

    let (mut pipe, peer) = tokio::io::duplex(4096);
    let feed_task = tokio::spawn(async move { service.connection(peer).await });
    wire::write(
        &mut pipe,
        Request::SubscribeWindow {
            key,
            after: Some(transcript.cursor),
            around: None,
            limit: 30,
        },
    )
    .await
    .unwrap();
    let first = time::timeout(Duration::from_secs(5), wire::read::<Frame>(&mut pipe))
        .await
        .unwrap()
        .and_then(wire::version)
        .unwrap();
    assert!(matches!(first, Frame::Snapshot { .. }));
    drop(pipe);
    if let Err(error) = feed_task.await.unwrap() {
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    }
}

#[cfg(all(windows, feature = "workspace"))]
#[tokio::test]
async fn service_run_summary_persists_through_window_start_and_undo_restores_workspace() {
    use optimal_core::presentation::diff::{RunEditFile, RunEditSummary, RunFileStatus};
    use sha2::{Digest, Sha256};

    let scratch = crate::test_scratch();
    let workspace = scratch.path().join("workspace");
    std::fs::create_dir_all(workspace.join("docs")).unwrap();
    std::fs::write(workspace.join("README.md"), "old\n").unwrap();
    let db = Database::open(scratch.path().join("undo.sqlite"))
        .await
        .unwrap();
    let service = Service::new(db.clone(), true).await.unwrap();
    let mut cfg = config();
    cfg.workspace = workspace.to_string_lossy().into_owned();
    cfg.allow_write = true;
    service
        .request(Request::Configure {
            session: key().session,
            configuration: cfg,
        })
        .await
        .unwrap();

    let mut store = db.attach(&key().session, &key().branch).await.unwrap();
    store
        .begin(
            RunSpec {
                model: backend::DEMO_MODEL.into(),
                provider: "offline".into(),
                scope: json!(null),
                reasoning: Default::default(),
            },
            false,
        )
        .await
        .unwrap();
    let run_id = store.last_run_id().unwrap();
    db.record_run_baseline(run_id, "README.md".into(), Some(b"old\n".to_vec()))
        .await
        .unwrap();
    db.record_run_baseline(run_id, "docs/new.md".into(), None)
        .await
        .unwrap();
    std::fs::write(workspace.join("README.md"), "new\n").unwrap();
    std::fs::write(workspace.join("docs/new.md"), "created\n").unwrap();
    store
        .finish(
            RunStatus::Completed,
            Some(Message::text(Role::Assistant, "Edited files.")),
        )
        .await
        .unwrap();
    drop(store);

    let readme_pre_sha = optimal_core::hex_lower(Sha256::digest(b"old\n").as_slice());
    let readme_post_sha = optimal_core::hex_lower(Sha256::digest(b"new\n").as_slice());
    let doc_post_sha = optimal_core::hex_lower(Sha256::digest(b"created\n").as_slice());
    let summary = RunEditSummary {
        run_id,
        files: vec![
            RunEditFile {
                path: "README.md".into(),
                old_path: None,
                added: 1,
                removed: 1,
                status: RunFileStatus::Modified,
                pre_sha256: Some(readme_pre_sha),
                post_sha256: Some(readme_post_sha),
                binary: false,
                snapshot_omitted: false,
            },
            RunEditFile {
                path: "docs/new.md".into(),
                old_path: None,
                added: 1,
                removed: 0,
                status: RunFileStatus::Created,
                pre_sha256: None,
                post_sha256: Some(doc_post_sha),
                binary: false,
                snapshot_omitted: false,
            },
        ],
        total_added: 2,
        total_removed: 1,
        diff_artifact: String::new(),
        undone: false,
        status: Some("completed".into()),
        workspace: None,
    };
    db.record_run_summary(
        run_id,
        summary,
        "diff --git a/README.md b/README.md\n--- a/README.md\n+++ b/README.md\n@@ -1 +1 @@\n-old\n+new\n".into(),
    )
    .await
    .unwrap();

    let (_, _, state) = db.history_snapshot(key(), None, 30).await.unwrap().unwrap();
    let loaded = state.latest_run_summary.expect("expected summary in state");
    assert_eq!(loaded.files.len(), 2);
    assert!(!loaded.undone);

    let reply = service
        .request(Request::UndoRun { key: key(), run_id })
        .await
        .unwrap();
    assert!(matches!(
        reply,
        Frame::RunUndone {
            run_id: id,
            reverted_run_ids,
        } if id == run_id && reverted_run_ids == vec![run_id]
    ));
    assert_eq!(
        std::fs::read_to_string(workspace.join("README.md")).unwrap(),
        "old\n"
    );
    assert!(!workspace.join("docs/new.md").exists());

    let (_, _, state_after) = db.history_snapshot(key(), None, 30).await.unwrap().unwrap();
    assert!(state_after.latest_run_summary.unwrap().undone);
    assert!(
        service
            .request(Request::UndoRun { key: key(), run_id })
            .await
            .is_err()
    );
}

#[cfg(all(windows, feature = "workspace"))]
#[tokio::test]
async fn cascade_undo_across_multiple_turns_previews_conflicts_and_reverts_in_order() {
    use optimal_core::presentation::diff::{RunEditFile, RunEditSummary, RunFileStatus};
    use sha2::{Digest, Sha256};

    let scratch = crate::test_scratch();
    let workspace = scratch.path().join("cascade-ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let mut cfg = config();
    cfg.workspace = workspace.to_string_lossy().into_owned();
    cfg.allow_write = true;
    let key = || SessionKey {
        session: "cascade".into(),
        branch: "main".into(),
    };
    let sha = |b: &[u8]| optimal_core::hex_lower(Sha256::digest(b).as_slice());

    std::fs::write(workspace.join("main.rs"), "v0\n").unwrap();
    std::fs::write(workspace.join("config.rs"), "c0\n").unwrap();

    let db = Database::open(scratch.path().join("cascade.sqlite"))
        .await
        .unwrap();
    let service = Service::new(db.clone(), true).await.unwrap();
    service
        .request(Request::Configure {
            session: "cascade".into(),
            configuration: cfg,
        })
        .await
        .unwrap();

    let record_turn = |title: &str,
                       run_status: RunStatus,
                       baselines: Vec<(&str, Option<&[u8]>)>,
                       files: Vec<RunEditFile>,
                       diff: &str| {
        let db = db.clone();
        let title = title.to_owned();
        let diff = diff.to_owned();
        let baselines: Vec<(String, Option<Vec<u8>>)> = baselines
            .into_iter()
            .map(|(p, b)| (p.to_owned(), b.map(<[u8]>::to_vec)))
            .collect();
        async move {
            let mut store = db.attach("cascade", "main").await.unwrap();
            store
                .begin(
                    RunSpec {
                        model: backend::DEMO_MODEL.into(),
                        provider: "offline".into(),
                        scope: json!(null),
                        reasoning: Default::default(),
                    },
                    false,
                )
                .await
                .unwrap();
            store
                .append(vec![Message::text(Role::User, title)])
                .await
                .unwrap();
            let run_id = store.last_run_id().unwrap();
            let final_msg = matches!(run_status, RunStatus::Completed | RunStatus::Truncated)
                .then(|| Message::text(Role::Assistant, "ok"));
            store.finish(run_status, final_msg).await.unwrap();
            drop(store);
            for (p, b) in baselines {
                db.record_run_baseline(run_id, p, b).await.unwrap();
            }
            let total_added = files.iter().map(|f| f.added).sum();
            let total_removed = files.iter().map(|f| f.removed).sum();
            db.record_run_summary(
                run_id,
                RunEditSummary {
                    run_id,
                    files,
                    total_added,
                    total_removed,
                    diff_artifact: String::new(),
                    undone: false,
                    status: Some(match run_status {
                        RunStatus::Completed => "completed".into(),
                        RunStatus::Cancelled => "cancelled".into(),
                        _ => "failed".into(),
                    }),
                    workspace: None,
                },
                diff,
            )
            .await
            .unwrap();
            run_id
        }
    };

    std::fs::write(workspace.join("main.rs"), "v1\n").unwrap();
    std::fs::write(workspace.join("config.rs"), "c1\n").unwrap();
    let run1 = record_turn(
        "turn 1",
        RunStatus::Completed,
        vec![("main.rs", Some(b"v0\n")), ("config.rs", Some(b"c0\n"))],
        vec![
            RunEditFile {
                path: "main.rs".into(),
                old_path: None,
                added: 1,
                removed: 1,
                status: RunFileStatus::Modified,
                pre_sha256: Some(sha(b"v0\n")),
                post_sha256: Some(sha(b"v1\n")),
                binary: false,
                snapshot_omitted: false,
            },
            RunEditFile {
                path: "config.rs".into(),
                old_path: None,
                added: 1,
                removed: 1,
                status: RunFileStatus::Modified,
                pre_sha256: Some(sha(b"c0\n")),
                post_sha256: Some(sha(b"c1\n")),
                binary: false,
                snapshot_omitted: false,
            },
        ],
        "diff --git a/main.rs b/main.rs\n--- a/main.rs\n+++ b/main.rs\n@@ -1 +1 @@\n-v0\n+v1\n",
    )
    .await;

    std::fs::write(workspace.join("main.rs"), "v2\n").unwrap();
    std::fs::write(workspace.join("tools.rs"), "t1\n").unwrap();
    let run2 = record_turn(
        "turn 2",
        RunStatus::Completed,
        vec![("main.rs", Some(b"v1\n")), ("tools.rs", None)],
        vec![
            RunEditFile {
                path: "main.rs".into(),
                old_path: None,
                added: 1,
                removed: 1,
                status: RunFileStatus::Modified,
                pre_sha256: Some(sha(b"v1\n")),
                post_sha256: Some(sha(b"v2\n")),
                binary: false,
                snapshot_omitted: false,
            },
            RunEditFile {
                path: "tools.rs".into(),
                old_path: None,
                added: 1,
                removed: 0,
                status: RunFileStatus::Created,
                pre_sha256: None,
                post_sha256: Some(sha(b"t1\n")),
                binary: false,
                snapshot_omitted: false,
            },
        ],
        "diff --git a/main.rs b/main.rs\n--- a/main.rs\n+++ b/main.rs\n@@ -1 +1 @@\n-v1\n+v2\n",
    )
    .await;

    std::fs::write(workspace.join("memory.rs"), "m1\n").unwrap();
    let run3 = record_turn(
        "turn 3",
        RunStatus::Cancelled,
        vec![("memory.rs", None)],
        vec![RunEditFile {
            path: "memory.rs".into(),
            old_path: None,
            added: 1,
            removed: 0,
            status: RunFileStatus::Created,
            pre_sha256: None,
            post_sha256: Some(sha(b"m1\n")),
            binary: false,
            snapshot_omitted: false,
        }],
        "diff --git a/memory.rs b/memory.rs\nnew file mode 100644\n--- /dev/null\n+++ b/memory.rs\n@@ -0,0 +1 @@\n+m1\n",
    )
    .await;

    let (_, page, _) = db.history_snapshot(key(), None, 30).await.unwrap().unwrap();
    assert_eq!(page.run_summaries.len(), 3);
    assert_eq!(
        page.run_summaries[&run3].status.as_deref(),
        Some("cancelled")
    );

    std::fs::write(workspace.join("main.rs"), "user manual change\n").unwrap();
    let preview_reply = service
        .request(Request::UndoPreview {
            key: key(),
            run_id: run2,
        })
        .await
        .unwrap();
    let Frame::UndoPreview { preview } = preview_reply else {
        panic!("expected UndoPreview");
    };
    assert_eq!(preview.turns.len(), 2);
    assert_eq!(preview.conflicts.len(), 1);
    assert_eq!(preview.conflicts[0].path, "main.rs");

    std::fs::write(workspace.join("main.rs"), "v2\n").unwrap();
    let undone = service
        .request(Request::UndoRun {
            key: key(),
            run_id: run2,
        })
        .await
        .unwrap();
    assert!(matches!(
        undone,
        Frame::RunUndone {
            run_id: id,
            reverted_run_ids,
        } if id == run2 && reverted_run_ids == vec![run3, run2]
    ));
    assert_eq!(
        std::fs::read_to_string(workspace.join("main.rs")).unwrap(),
        "v1\n"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.join("config.rs")).unwrap(),
        "c1\n"
    );
    assert!(!workspace.join("tools.rs").exists());
    assert!(!workspace.join("memory.rs").exists());

    let (_, page_after, _) = db.history_snapshot(key(), None, 30).await.unwrap().unwrap();
    assert!(!page_after.run_summaries[&run1].undone);
    assert!(page_after.run_summaries[&run2].undone);
    assert!(page_after.run_summaries[&run3].undone);
}

#[cfg(feature = "workspace")]
#[tokio::test]
async fn service_revert_preview_and_message_handles_files_conflicts_and_conversation_only() {
    use optimal_core::presentation::diff::{RunEditFile, RunEditSummary, RunFileStatus};
    use sha2::{Digest, Sha256};

    let scratch = crate::test_scratch();
    let workspace = scratch.path().join("revert-ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let mut cfg = config();
    cfg.workspace = workspace.to_string_lossy().into_owned();
    cfg.allow_write = true;
    let key = || SessionKey {
        session: "revert-svc".into(),
        branch: "main".into(),
    };
    let sha = |b: &[u8]| optimal_core::hex_lower(Sha256::digest(b).as_slice());

    std::fs::write(workspace.join("notes.txt"), "v0\n").unwrap();
    let db = Database::open(scratch.path().join("revert-svc.sqlite"))
        .await
        .unwrap();
    let service = Service::new(db.clone(), true).await.unwrap();
    service
        .request(Request::Configure {
            session: "revert-svc".into(),
            configuration: cfg.clone(),
        })
        .await
        .unwrap();

    let mut store = db.attach("revert-svc", "main").await.unwrap();
    store
        .begin(
            RunSpec {
                model: backend::DEMO_MODEL.into(),
                provider: "offline".into(),
                scope: json!(null),
                reasoning: Default::default(),
            },
            false,
        )
        .await
        .unwrap();
    store
        .append(vec![Message::text(Role::User, "edit notes")])
        .await
        .unwrap();
    let run1 = store.last_run_id().unwrap();
    #[cfg(unix)]
    {
        use optimal_core::{model::ToolCall, tools::ToolOutcome};
        let (tools, tracker) = backend::tools_with_tracker(&cfg, db.path(), None, false, None)
            .await
            .unwrap();
        let token = CancellationToken::new();
        let read = tools
            .definitions()
            .iter()
            .find(|d| d.name == "read_file")
            .unwrap()
            .validate(&ToolCall {
                id: "read".into(),
                name: "read_file".into(),
                arguments: json!({ "path": "notes.txt" }).to_string(),
            })
            .unwrap();
        let ToolOutcome::Success { result } = tools.execute(&read, &token).await else {
            panic!("expected to read notes.txt");
        };
        let edit = tools
            .definitions()
            .iter()
            .find(|d| d.name == "write_file")
            .unwrap()
            .validate(&ToolCall {
                id: "write".into(),
                name: "write_file".into(),
                arguments: json!({
                    "path": "notes.txt",
                    "revision": result["revision"],
                    "content": "v1\n"
                })
                .to_string(),
            })
            .unwrap();
        assert!(matches!(
            tools.execute(&edit, &token).await,
            ToolOutcome::Applied { .. }
        ));
        db.unix_edits(run1, tracker.unwrap().take(), false)
            .await
            .unwrap();
    }
    store
        .finish(
            RunStatus::Completed,
            Some(Message::text(Role::Assistant, "edited")),
        )
        .await
        .unwrap();
    drop(store);

    #[cfg(windows)]
    {
        std::fs::write(workspace.join("notes.txt"), "v1\n").unwrap();
        db.record_run_baseline(run1, "notes.txt".into(), Some(b"v0\n".to_vec()))
            .await
            .unwrap();
    }
    db.record_run_summary(
        run1,
        RunEditSummary {
            run_id: run1,
            files: vec![RunEditFile {
                path: "notes.txt".into(),
                old_path: None,
                added: 1,
                removed: 1,
                status: RunFileStatus::Modified,
                pre_sha256: Some(sha(b"v0\n")),
                post_sha256: Some(sha(b"v1\n")),
                binary: false,
                snapshot_omitted: false,
            }],
            total_added: 1,
            total_removed: 1,
            diff_artifact: String::new(),
            undone: false,
            status: Some("completed".into()),
            workspace: None,
        },
        "diff".into(),
    )
    .await
    .unwrap();

    let mut store = db.attach("revert-svc", "main").await.unwrap();
    store
        .begin(
            RunSpec {
                model: backend::DEMO_MODEL.into(),
                provider: "offline".into(),
                scope: json!(null),
                reasoning: Default::default(),
            },
            false,
        )
        .await
        .unwrap();
    store
        .append(vec![Message::text(Role::User, "read only")])
        .await
        .unwrap();
    store
        .finish(
            RunStatus::Completed,
            Some(Message::text(Role::Assistant, "ok")),
        )
        .await
        .unwrap();
    drop(store);

    let (_, page, _) = db.history_snapshot(key(), None, 30).await.unwrap().unwrap();
    let user_ids: Vec<i64> = page
        .items
        .iter()
        .filter(|i| i.message.role == Role::User)
        .map(|i| i.event_id)
        .collect();
    assert_eq!(user_ids.len(), 2);

    let ro_preview = service
        .request(Request::RevertPreview {
            key: key(),
            event_id: user_ids[1],
        })
        .await
        .unwrap();
    let Frame::RevertPreview { preview } = ro_preview else {
        panic!("expected RevertPreview");
    };
    assert_eq!(preview.prompt_text, "read only");
    assert!(preview.files.is_empty());
    assert!(preview.conflicts.is_empty());

    let reverted = service
        .request(Request::RevertMessage {
            key: key(),
            event_id: user_ids[1],
            undo_files: false,
        })
        .await
        .unwrap();
    assert!(matches!(
        reverted,
        Frame::MessageReverted { prompt_text, .. } if prompt_text == "read only"
    ));
    assert_eq!(
        std::fs::read_to_string(workspace.join("notes.txt")).unwrap(),
        "v1\n"
    );

    std::fs::write(workspace.join("notes.txt"), "external\n").unwrap();
    let conflict_preview = service
        .request(Request::RevertPreview {
            key: key(),
            event_id: user_ids[0],
        })
        .await
        .unwrap();
    let Frame::RevertPreview { preview } = conflict_preview else {
        panic!("expected RevertPreview");
    };
    assert_eq!(preview.files.len(), 1);
    assert_eq!(preview.conflicts.len(), 1);
    assert!(
        service
            .request(Request::RevertMessage {
                key: key(),
                event_id: user_ids[0],
                undo_files: true,
            })
            .await
            .is_err()
    );

    std::fs::write(workspace.join("notes.txt"), "v1\n").unwrap();
    let reverted_with_files = service
        .request(Request::RevertMessage {
            key: key(),
            event_id: user_ids[0],
            undo_files: true,
        })
        .await
        .unwrap();
    assert!(matches!(
        reverted_with_files,
        Frame::MessageReverted { prompt_text, .. } if prompt_text == "edit notes"
    ));
    assert_eq!(
        std::fs::read_to_string(workspace.join("notes.txt")).unwrap(),
        "v0\n"
    );
    let (_, empty_page, _) = db.history_snapshot(key(), None, 30).await.unwrap().unwrap();
    assert!(empty_page.items.is_empty());
}
