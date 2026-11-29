use super::*;
#[cfg(all(windows, feature = "workspace"))]
use crate::tools::Decision;
use crate::{
    model::{Message, MessageMetadata},
    protocol::desktop::Transcript,
    session::{RunSpec, RunStatus, sqlite::Event},
};
use serde_json::json;
use std::{
    env,
    path::Path,
    process::{Child, Command, Stdio},
};

fn key() -> SessionKey {
    SessionKey {
        session: "fixture".into(),
        branch: "main".into(),
    }
}
fn config() -> SessionConfig {
    SessionConfig {
        tokens: Default::default(),
        reasoning: Default::default(),
        workspace: String::new(),
        model: backend::DEMO_MODEL.into(),
        allow_write: false,
        allow_shell: false,
        full_control: false,
        protected: Vec::new(),
    }
}

#[tokio::test]
async fn reasoning_configuration_survives_reopen_and_old_frames_default_to_auto() {
    use crate::model::{ReasoningEffort, ReasoningSetting};

    let scratch = crate::test_scratch();
    let path = scratch.path().join("reasoning-settings.sqlite");
    let mut legacy = serde_json::to_value(config()).unwrap();
    assert!(legacy.get("reasoning").is_none());
    let decoded: SessionConfig = serde_json::from_value(legacy.take()).unwrap();
    assert_eq!(decoded.reasoning, ReasoningSetting::Auto);
    let frame: Frame = serde_json::from_value(json!({
        "type":"settings", "saved_key":false, "environment_key":false, "models":["legacy"]
    }))
    .unwrap();
    assert!(
        matches!(frame, Frame::Settings { reasoning_models, .. } if reasoning_models.is_empty())
    );

    let database = Database::open(&path).await.unwrap();
    let configuration = SessionConfig {
        reasoning: ReasoningSetting::Effort(ReasoningEffort::High),
        ..config()
    };
    database
        .configure(&key().session, configuration.clone())
        .await
        .unwrap();
    drop(database);
    let reopened = Database::open(&path).await.unwrap();
    assert_eq!(reopened.configuration(&key()).await.unwrap(), configuration);
}

struct Harness {
    database: Database,
    endpoint: Endpoint,
    stop: CancellationToken,
    task: tokio::task::JoinHandle<Result<()>>,
}

impl Harness {
    async fn start(path: &Path, instance: &str) -> Self {
        let database = Database::open(path).await.unwrap();
        let service = Service::new(database.clone(), true).await.unwrap();
        let endpoint = Endpoint::for_user(instance).unwrap();
        let stop = CancellationToken::new();
        let owner = stop.clone();
        let address = endpoint.clone();
        let task = tokio::spawn(async move { service.serve(address, owner).await });
        wait_ready(&endpoint).await;
        Self {
            database,
            endpoint,
            stop,
            task,
        }
    }

    async fn configure(&self, configuration: SessionConfig) {
        assert!(matches!(
            command(
                &self.endpoint,
                Request::Configure {
                    session: key().session,
                    configuration,
                }
            )
            .await
            .unwrap(),
            Frame::Accepted
        ));
    }

    async fn prompt(&self, text: &str) {
        command(
            &self.endpoint,
            Request::Start {
                key: key(),
                input: Start::Prompt { text: text.into() },
            },
        )
        .await
        .unwrap();
    }

    async fn shutdown(self) {
        self.stop.cancel();
        self.task.await.unwrap().unwrap();
    }
}

fn instance(dir: &tempfile::TempDir) -> String {
    dir.path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .trim_start_matches('.')
        .to_owned()
}

#[tokio::test]
async fn deleting_a_chat_closes_its_feed_and_removes_it_from_navigation() {
    let dir = tempfile::tempdir().unwrap();
    let harness = Harness::start(&dir.path().join("delete.sqlite"), &instance(&dir)).await;
    harness.configure(config()).await;
    let mut pipe = subscribe(&harness.endpoint, key(), 0).await.unwrap();
    assert!(matches!(
        time::timeout(Duration::from_secs(5), wire::read(&mut pipe))
            .await
            .unwrap()
            .and_then(wire::version)
            .unwrap(),
        Frame::Snapshot { .. }
    ));

    assert!(matches!(
        command(
            &harness.endpoint,
            Request::DeleteSession {
                session: key().session
            }
        )
        .await
        .unwrap(),
        Frame::Accepted
    ));
    assert!(matches!(
        time::timeout(Duration::from_secs(5), wire::read(&mut pipe))
            .await
            .unwrap()
            .and_then(wire::version)
            .unwrap(),
        Frame::SessionUnavailable
    ));
    assert!(matches!(
        command(&harness.endpoint, Request::List).await.unwrap(),
        Frame::Sessions { entries } if entries.is_empty()
    ));
    harness.shutdown().await;
}

async fn wait_ready(endpoint: &Endpoint) {
    time::timeout(Duration::from_secs(8), async {
        while command(endpoint, Request::List).await.is_err() {
            time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("service became available");
}

async fn until<S: AsyncRead + Unpin>(
    pipe: &mut S,
    transcript: &mut Transcript,
    mut ready: impl FnMut(&Transcript) -> bool,
) {
    time::timeout(Duration::from_secs(12), async {
        while !ready(transcript) {
            let frame = wire::version(wire::read(pipe).await.unwrap()).unwrap();
            transcript.apply(frame).unwrap();
        }
    })
    .await
    .expect("desktop feed reached the expected state");
}

fn committed(view: &Transcript) -> bool {
    view.durable_status.as_deref() == Some("completed")
}

fn assistant_count(view: &Transcript) -> usize {
    view.items
        .iter()
        .filter(|item| item.message.role == Role::Assistant)
        .count()
}

#[tokio::test]
async fn automatic_session_title_uses_the_first_saved_prompt() {
    let scratch = tempfile::tempdir().unwrap();
    let db = Database::open(scratch.path().join("titles.sqlite"))
        .await
        .unwrap();
    db.configure("chat-auto-unsent", config()).await.unwrap();
    assert!(db.navigation().await.unwrap().is_empty());
    for session in ["existing-session", "chat-auto-1-1"] {
        db.configure(session, config()).await.unwrap();
        let mut store = db.attach(session, "main").await.unwrap();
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
            .append(vec![
                Message::text(Role::User, "  Explain\n the agent loop "),
                Message::text(Role::User, "A follow-up question"),
            ])
            .await
            .unwrap();
        store
            .finish(
                RunStatus::Completed,
                Some(Message::text(Role::Assistant, "Answer")),
            )
            .await
            .unwrap();
    }
    let entries = db.navigation().await.unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].title.as_deref(), Some("Explain the agent loop"));
    assert_eq!(entries[1].key.session, "existing-session");
    assert_eq!(entries[1].title, None);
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

#[cfg(all(windows, feature = "workspace"))]
#[tokio::test]
async fn workspace_browser_lists_and_pages_only_granted_paths() {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("service.sqlite");
    let service = Harness::start(&database, &instance(&dir)).await;
    std::fs::write(
        dir.path().join("example.rs"),
        "pub fn example() {}\n".repeat(165),
    )
    .unwrap();
    std::fs::write(dir.path().join("notes.txt"), "protected").unwrap();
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
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>(),
        ["example.rs"]
    );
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
    for path in ["notes.txt", "service.sqlite", "../example.rs"] {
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
    // The disconnected client has applied only the partial preview even
    // though the journal has committed the terminal message.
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

#[cfg(all(windows, feature = "workspace"))]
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
async fn service_isolates_overlapping_branch_runs_and_controls() {
    let scratch = crate::test_scratch();
    let server = Harness::start(&scratch.path().join("isolated.sqlite"), &instance(&scratch)).await;
    server.configure(config()).await;
    let primary = key();
    let sibling = SessionKey {
        branch: "sibling".into(),
        ..primary.clone()
    };
    command(
        &server.endpoint,
        Request::Fork {
            key: primary.clone(),
            branch: sibling.branch.clone(),
        },
    )
    .await
    .unwrap();

    let mut first_pipe = subscribe(&server.endpoint, primary.clone(), 0)
        .await
        .unwrap();
    let mut second_pipe = subscribe(&server.endpoint, sibling.clone(), 0)
        .await
        .unwrap();
    let mut first_view = Transcript::default();
    let mut second_view = Transcript::default();
    let start = |key, text: &str| {
        command(
            &server.endpoint,
            Request::Start {
                key,
                input: Start::Prompt { text: text.into() },
            },
        )
    };
    let (first, second) = tokio::join!(
        start(primary.clone(), "First branch only"),
        start(sibling.clone(), "Sibling branch only")
    );
    first.unwrap();
    second.unwrap();
    let ((), ()) = tokio::join!(
        until(&mut first_pipe, &mut first_view, |view| view
            .activity
            .active
            && view.preview.is_some()),
        until(&mut second_pipe, &mut second_view, |view| view
            .activity
            .active
            && view.preview.is_some())
    );
    assert_ne!(
        first_view.preview.as_ref().unwrap().id,
        second_view.preview.as_ref().unwrap().id
    );
    assert!(server.database.recover().await.is_err());

    let duplicate = start(primary.clone(), "Duplicate").await.unwrap_err();
    assert!(
        duplicate
            .to_string()
            .contains("this branch already has an active run")
    );
    command(
        &server.endpoint,
        Request::Stop {
            key: primary.clone(),
        },
    )
    .await
    .unwrap();
    let delete = command(
        &server.endpoint,
        Request::DeleteSession {
            session: primary.session.clone(),
        },
    )
    .await
    .unwrap_err();
    assert!(delete.to_string().contains("Stop this chat's run"));
    command(
        &server.endpoint,
        Request::Steer {
            key: sibling.clone(),
            text: "Sibling steering only".into(),
        },
    )
    .await
    .unwrap();

    let ((), ()) = tokio::join!(
        until(&mut first_pipe, &mut first_view, |view| view
            .durable_status
            .as_deref()
            == Some("cancelled")
            && !view.activity.active),
        until(&mut second_pipe, &mut second_view, |view| committed(view)
            && !view.activity.active),
    );
    for (view, expected, absent) in [
        (&first_view, "First branch only", "Sibling branch only"),
        (&second_view, "Sibling branch only", "First branch only"),
    ] {
        assert!(
            view.items
                .iter()
                .any(|row| row.message == Message::text(Role::User, expected))
        );
        assert!(
            !view
                .items
                .iter()
                .any(|row| row.message == Message::text(Role::User, absent))
        );
    }
    assert!(first_view.preview.is_none());
    assert!(
        second_view
            .items
            .iter()
            .any(|row| row.message == Message::text(Role::User, "Sibling steering only"))
    );

    let (first, second) = tokio::join!(
        start(primary.clone(), "Shutdown first"),
        start(sibling, "Shutdown second")
    );
    first.unwrap();
    second.unwrap();
    let database = server.database.clone();
    server.shutdown().await;
    let journal = database.replay(&primary.session, 0).await.unwrap();
    for branch in ["main", "sibling"] {
        assert!(
            journal
                .iter()
                .rev()
                .find(|event| event.branch == branch && event.kind == "run_finished")
                .is_some_and(|event| event.payload == "cancelled")
        );
    }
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
    let messages = (0..2200).map(|index| {
        if index % 11 == 0 {
            Message { role: Role::Tool, metadata: MessageMetadata::default(),
                content: vec![Content::ToolResult { call_id: format!("tool-{index}"),
                    result: json!({"status":"success","result":{"stdout":"visible log row\n".repeat(3000)}}) }] }
        } else {
            Message::text(if index % 2 == 0 { Role::User } else { Role::Assistant },
                format!("History message {index}"))
        }
    }).collect();
    store.append(messages).await.unwrap();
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

#[tokio::test]
async fn crashing_service_mid_stream_replay_clears_the_preview_and_marks_interrupted() {
    let scratch = crate::test_scratch();
    let path = scratch.path().join("crash.sqlite");
    let name = instance(&scratch);
    let endpoint = Endpoint::for_user(&name).unwrap();
    let child = Command::new(env::current_exe().unwrap())
        .args(["--exact", "service::tests::service_crash_fixture"])
        .env("OPTIMAL_PHASE4_DB", &path)
        .env("OPTIMAL_PHASE4_INSTANCE", &name)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut child = ChildGuard(child);
    wait_ready(&endpoint).await;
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
        db.execute_batch(include_str!("../session/sqlite/schema.sql"))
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
}
