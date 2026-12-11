use super::*;
#[cfg(all(windows, feature = "workspace"))]
use crate::tools::Decision;
use crate::{
    model::{Content, Message, MessageMetadata},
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
        provider: crate::providers::default_provider(),
        allow_write: false,
        allow_shell: false,
        full_control: false,
        protected: Vec::new(),
    }
}

async fn wait_for_question(service: &Service, key: &SessionKey) -> crate::questions::QuestionCard {
    time::timeout(Duration::from_secs(5), async {
        loop {
            if service.snapshot(key).0.state == Some(RunState::WaitingForUser) {
                let (_, _, state) = service
                    .database
                    .history_snapshot(key.clone(), None, wire::DEFAULT_HISTORY_LIMIT)
                    .await
                    .unwrap()
                    .unwrap();
                return state.pending_questions.into_iter().next().unwrap();
            }
            time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn ask_user_recovers_plan_run_and_resumes_original_batch_once() {
    use crate::questions::{Answer, Answers, QuestionStatus};
    let scratch = crate::test_scratch();
    let path = scratch.path().join("questions.sqlite");
    let db = Database::open(&path).await.unwrap();
    let key = key();
    db.configure(&key.session, config()).await.unwrap();
    let service = Service::new(db.clone(), true).await.unwrap();
    service
        .start(
            key.clone(),
            Start::Plan {
                text: "Exercise native clarification".into(),
            },
        )
        .await
        .unwrap();
    let card = wait_for_question(&service, &key).await;
    let (_, page, _) = db
        .history_snapshot(key.clone(), None, wire::DEFAULT_HISTORY_LIMIT)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(page.questions, std::slice::from_ref(&card));
    assert!(
        page.task_lists.is_empty(),
        "the sibling ran before the answer"
    );
    assert!(matches!(
        service.prepare_shutdown().await.unwrap(),
        Frame::Accepted
    ));
    service
        .live
        .lock()
        .unwrap()
        .controls(&key)
        .unwrap()
        .input
        .suspend
        .cancel();
    service.runs.close();
    time::timeout(Duration::from_secs(5), service.runs.wait())
        .await
        .unwrap();
    drop(service);
    drop(db);

    let db = Database::open_existing(&path).await.unwrap();
    let service = Service::new(db.clone(), true).await.unwrap();
    let waiting = db.waiting_question_run(&key).await.unwrap().unwrap();
    assert_eq!(waiting.1.scope["question_plan_mode"], true);
    let (_, _, state) = db
        .history_snapshot(key.clone(), None, wire::DEFAULT_HISTORY_LIMIT)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(state.pending_questions, std::slice::from_ref(&card));
    assert!(
        db.answer_question(&key.session, "wrong-branch", card.id, Answers::new())
            .await
            .is_err()
    );
    assert!(
        db.answer_question(&key.session, &key.branch, card.id, Answers::new())
            .await
            .is_err()
    );
    let answers = Answers::from([(
        "goal".into(),
        Answer::Text {
            text: "Improve recovery".into(),
        },
    )]);
    let response = service
        .request(Request::AnswerQuestions {
            key: key.clone(),
            id: card.id,
            answers: answers.clone(),
        })
        .await
        .unwrap();
    assert!(
        matches!(response, Frame::QuestionAnswered { card, resume_error: None } if card.status == QuestionStatus::Answered)
    );
    service.runs.close();
    time::timeout(Duration::from_secs(8), service.runs.wait())
        .await
        .unwrap();
    let (duplicate, dormant) = db
        .answer_question(&key.session, &key.branch, card.id, answers)
        .await
        .unwrap();
    assert!(!dormant);
    assert_eq!(duplicate.answers["notes"], Answer::Skipped);
    assert!(
        db.answer_question(
            &key.session,
            &key.branch,
            card.id,
            Answers::from([(
                "goal".into(),
                Answer::Text {
                    text: "Different answer".into()
                }
            )])
        )
        .await
        .is_err()
    );
    let (_, page, state) = db
        .history_snapshot(key.clone(), None, wire::DEFAULT_HISTORY_LIMIT)
        .await
        .unwrap()
        .unwrap();
    assert!(state.pending_questions.is_empty());
    assert_eq!(page.questions, [duplicate]);
    assert_eq!(
        page.task_lists.len(),
        1,
        "the sibling runs once after the answer"
    );
    let store = db.attach(&key.session, &key.branch).await.unwrap();
    assert_eq!(
        store
            .history()
            .iter()
            .filter(|message| message.role == Role::User)
            .count(),
        1
    );
    assert!(store.history().iter().any(|message| matches!(
        message.content.as_slice(),
        [Content::ToolResult { call_id, result }] if call_id == "clarification-fixture"
            && result["result"]["answers"]["goal"]["text"] == "Improve recovery"
    )));
}

#[tokio::test]
async fn ask_user_cancellation_closes_the_card_and_blocks_late_answers() {
    use crate::questions::{Answer, Answers, QuestionStatus};
    let scratch = crate::test_scratch();
    let db = Database::open(scratch.path().join("questions-cancel.sqlite"))
        .await
        .unwrap();
    let key = key();
    db.configure(&key.session, config()).await.unwrap();
    let service = Service::new(db.clone(), true).await.unwrap();
    service
        .start(
            key.clone(),
            Start::Prompt {
                text: "Exercise native clarification".into(),
            },
        )
        .await
        .unwrap();
    let card = wait_for_question(&service, &key).await;
    service
        .request(Request::Stop { key: key.clone() })
        .await
        .unwrap();
    service.runs.close();
    time::timeout(Duration::from_secs(5), service.runs.wait())
        .await
        .unwrap();
    assert!(
        db.answer_question(
            &key.session,
            &key.branch,
            card.id,
            Answers::from([(
                "goal".into(),
                Answer::Text {
                    text: "Too late".into()
                }
            )])
        )
        .await
        .is_err()
    );
    assert!(
        service
            .request(Request::ResumeQuestionRun {
                key: key.clone(),
                run_id: card.run_id
            })
            .await
            .is_err()
    );
    let (_, page, state) = db
        .history_snapshot(key, None, wire::DEFAULT_HISTORY_LIMIT)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(page.questions[0].status, QuestionStatus::Cancelled);
    assert!(state.pending_questions.is_empty());
    assert!(page.task_lists.is_empty());
}

#[tokio::test]
async fn ask_user_live_submission_wakes_waiter_and_replays_same_answer() {
    use crate::questions::{Answer, Answers, QuestionStatus};
    let scratch = crate::test_scratch();
    let db = Database::open(scratch.path().join("question-wake.sqlite"))
        .await
        .unwrap();
    let key = key();
    db.configure(&key.session, config()).await.unwrap();
    let service = Service::new(db.clone(), true).await.unwrap();
    service
        .start(
            key.clone(),
            Start::Prompt {
                text: "Exercise native clarification".into(),
            },
        )
        .await
        .unwrap();
    let card = wait_for_question(&service, &key).await;
    let request = || Request::AnswerQuestions {
        key: key.clone(),
        id: card.id,
        answers: Answers::from([(
            "goal".into(),
            Answer::Text {
                text: "Use the native form".into(),
            },
        )]),
    };
    let (first, retry) = tokio::join!(service.request(request()), service.request(request()));
    let read = |frame: Frame| match frame {
        Frame::QuestionAnswered {
            card,
            resume_error: None,
        } => card,
        other => panic!("unexpected submission reply: {other:?}"),
    };
    let card = read(first.unwrap());
    assert_eq!(card.status, QuestionStatus::Answered);
    assert_eq!(card, read(retry.unwrap()));
    service.runs.close();
    time::timeout(Duration::from_secs(8), service.runs.wait())
        .await
        .unwrap();
    assert_eq!(service.snapshot(&key).0.state, Some(RunState::Completed));
    let (through, _, _) = db
        .history_snapshot(key.clone(), None, wire::DEFAULT_HISTORY_LIMIT)
        .await
        .unwrap()
        .unwrap();
    let frames = db
        .window_events(key.clone(), card.created_sequence - 1, through)
        .await
        .unwrap();
    assert_eq!(
        frames
            .iter()
            .filter(|(_, frame)| matches!(frame,
        Some(Frame::Durable { event }) if event.kind == "question_updated"))
            .count(),
        2
    );
    let page = db
        .history(
            key,
            wire::HistoryCursor::Before {
                sequence: through + 1,
            },
            wire::DEFAULT_HISTORY_LIMIT,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(page.questions, [card]);
}

#[tokio::test]
async fn attached_text_is_durable_and_images_require_a_vision_model() {
    use wire::{AttachedPrompt, AttachmentContent, PromptAttachment};

    let scratch = crate::test_scratch();
    let database = Database::open(&scratch.path().join("attachment.sqlite"))
        .await
        .unwrap();
    let key = key();
    database.configure(&key.session, config()).await.unwrap();
    let service = Service::new(database.clone(), true).await.unwrap();
    let image = AttachedPrompt {
        text: String::new(),
        attachments: vec![PromptAttachment {
            name: "pixel.png".into(),
            content: AttachmentContent::Image(concat!(
                "data:image/png;base64,",
                "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jKxQAAAAASUVORK5CYII="
            ).into()),
        }],
    };
    assert!(image.validate().is_ok());
    let error = service
        .start(
            key.clone(),
            Start::Attached {
                prompt: image,
                plan: false,
            },
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("does not accept images"));

    let prompt = AttachedPrompt {
        text: "Review this file.".into(),
        attachments: vec![PromptAttachment {
            name: "notes.txt".into(),
            content: AttachmentContent::Text("Attachment body".into()),
        }],
    };
    service
        .start(
            key.clone(),
            Start::Attached {
                prompt: prompt.clone(),
                plan: true,
            },
        )
        .await
        .unwrap();
    service.runs.close();
    time::timeout(Duration::from_secs(12), service.runs.wait())
        .await
        .unwrap();
    let store = database.attach(&key.session, &key.branch).await.unwrap();
    let mut expected = prompt.message();
    expected.metadata.plan = true;
    assert_eq!(store.history().first(), Some(&expected));
}

#[cfg(all(windows, feature = "workspace"))]
#[tokio::test]
async fn plan_mode_creates_read_only_tools_for_a_full_control_session() {
    let scratch = crate::test_scratch();
    let workspace = scratch.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let db = scratch.path().join("plan.sqlite");
    let configuration = SessionConfig {
        workspace: workspace.to_string_lossy().into_owned(),
        allow_write: true,
        allow_shell: true,
        full_control: true,
        ..config()
    };
    let (planning, _) = backend::tools_with_tracker(&configuration, &db, None, true)
        .await
        .unwrap();
    let names: Vec<_> = planning
        .definitions()
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    assert_eq!(
        names,
        [
            "read_file",
            "list_files",
            "search",
            "inspect_command",
            "git_status",
            "git_diff",
            "read_command_output"
        ]
    );
    assert_eq!(planning.approval_scope()["write"], false);
    assert_eq!(planning.approval_scope()["shell"], false);
    assert_eq!(
        planning.approval_scope()["shell_execution"],
        "isolated_read_only"
    );
    let normal = backend::tools(&configuration, &db).await.unwrap();
    assert_eq!(normal.approval_scope()["write"], true);
    assert_eq!(normal.approval_scope()["shell"], true);
    let shell_off = backend::tools(
        &SessionConfig {
            allow_shell: false,
            full_control: false,
            ..configuration.clone()
        },
        &db,
    )
    .await
    .unwrap();
    assert!(
        shell_off
            .definitions()
            .iter()
            .any(|tool| tool.name == "edit_file")
    );
    assert!(
        !shell_off
            .definitions()
            .iter()
            .any(|tool| tool.name == "execute_command")
    );

    let database = Database::open(&db).await.unwrap();
    let key = key();
    database
        .configure(&key.session, configuration.clone())
        .await
        .unwrap();
    let service = Service::new(database.clone(), true).await.unwrap();
    service
        .start(
            key.clone(),
            Start::Plan {
                text: "Write the demo file".into(),
            },
        )
        .await
        .unwrap();
    time::timeout(Duration::from_secs(12), async {
        while service.snapshot(&key).0.active {
            time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    service.start(key.clone(), Start::Retry).await.unwrap();
    service.runs.close();
    time::timeout(Duration::from_secs(12), service.runs.wait())
        .await
        .unwrap();
    assert_eq!(
        service.live.lock().unwrap().branches[&key].activity.state,
        Some(RunState::Completed)
    );
    assert!(!workspace.join("optimal-demo.txt").exists());
    assert!(service.snapshot(&key).0.planning);
    assert_eq!(database.configuration(&key).await.unwrap(), configuration);
    let store = database.attach(&key.session, &key.branch).await.unwrap();
    assert!(store.history().first().is_some_and(|msg| msg.metadata.plan));
    database
        .fork(&key.session, &key.branch, "plan-copy")
        .await
        .unwrap();
    let fork = SessionKey {
        branch: "plan-copy".into(),
        ..key
    };
    let inherited = database.latest_run_spec(&fork).await.unwrap().unwrap();
    assert_eq!(inherited.scope["question_plan_mode"], true);
}

#[tokio::test]
async fn provider_jobs_survive_restart_and_keep_the_original_model() {
    let scratch = crate::test_scratch();
    let path = scratch.path().join("provider-jobs.sqlite");
    let database = Database::open(&path).await.unwrap();
    let mut job = crate::providers::ProviderJob {
        provider: "openrouter".into(),
        model: "fixture/video".into(),
        id: "generation-1".into(),
        status: "pending".into(),
    };
    database.record_provider_job(job.clone()).await.unwrap();
    drop(database);

    let database = Database::open_existing(&path).await.unwrap();
    assert_eq!(database.provider_jobs().await.unwrap()[0].status, "pending");
    job.status = "completed".into();
    database.record_provider_job(job.clone()).await.unwrap();
    job.model = "fixture/different".into();
    assert!(database.record_provider_job(job).await.is_err());
    let jobs = database.provider_jobs().await.unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].model, "fixture/video");
    assert_eq!(jobs[0].status, "completed");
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
        Self::start_with_demo(path, instance, true).await
    }

    async fn start_with_demo(path: &Path, instance: &str, demo: bool) -> Self {
        let database = Database::open(path).await.unwrap();
        let service = Service::new(database.clone(), demo).await.unwrap();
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

#[tokio::test]
async fn provider_settings_list_bundled_gateways_and_saved_token_harbor_model() {
    let scratch = crate::test_scratch();
    let path = scratch.path().join("provider-settings.sqlite");
    let name = instance(&scratch);
    let harness = Harness::start_with_demo(&path, &name, false).await;
    let saved = SessionConfig {
        provider: "tokenharbor".into(),
        model: "deepseek-v4.1-flash:free".into(),
        ..config()
    };
    harness.configure(saved.clone()).await;
    harness.shutdown().await;

    let restarted = Harness::start_with_demo(&path, &name, false).await;
    assert_eq!(
        restarted.database.configuration(&key()).await.unwrap(),
        saved
    );
    for (provider, model) in [
        ("openference", "GLM-5.3"),
        ("crowllm", "deepseek-ai/deepseek-v4.1-flash-1017"),
        (saved.provider.as_str(), saved.model.as_str()),
    ] {
        let reply = command(
            &restarted.endpoint,
            Request::ProviderSettings {
                provider: provider.into(),
            },
        )
        .await
        .unwrap();
        assert!(
            matches!(reply, Frame::Settings { models, .. } if models.iter().any(|id| id == model))
        );
    }
    restarted.shutdown().await;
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
async fn saved_openrouter_history_reopens_and_unlisted_model_requires_replacement() {
    let scratch = crate::test_scratch();
    let path = scratch.path().join("saved-openrouter.sqlite");
    let name = instance(&scratch);
    let harness = Harness::start_with_demo(&path, &name, false).await;
    let saved = SessionConfig {
        model: "openrouter/previous-live-only-fixture".into(),
        ..config()
    };
    harness.configure(saved.clone()).await;
    let mut store = harness.database.attach("fixture", "main").await.unwrap();
    let historic = Message::text(Role::User, "Previous conversation");
    let answer = Message::text(Role::Assistant, "Previous answer");
    store
        .begin(
            RunSpec {
                provider: saved.provider.clone(),
                model: saved.model.clone(),
                scope: json!(null),
                reasoning: Default::default(),
            },
            false,
        )
        .await
        .unwrap();
    store.append(vec![historic.clone()]).await.unwrap();
    store
        .finish(RunStatus::Completed, Some(answer.clone()))
        .await
        .unwrap();
    drop(store);
    harness.shutdown().await;

    let reopened = Harness::start_with_demo(&path, &name, false).await;
    assert_eq!(
        reopened.database.configuration(&key()).await.unwrap(),
        saved
    );
    let settings = command(
        &reopened.endpoint,
        Request::ProviderSettings {
            provider: saved.provider.clone(),
        },
    )
    .await
    .unwrap();
    assert!(
        matches!(settings, Frame::Settings { models, context_windows, .. }
        if models.iter().any(|id| id == "openrouter/auto")
            && !models.contains(&saved.model)
            && context_windows.get("openrouter/auto").is_some_and(|&limit| limit > 0))
    );
    let result = command(
        &reopened.endpoint,
        Request::Start {
            key: key(),
            input: Start::Prompt {
                text: "New message".into(),
            },
        },
    )
    .await;
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("Select an available model")
    );
    let store = reopened.database.attach("fixture", "main").await.unwrap();
    assert_eq!(store.history(), &[historic, answer]);
    drop(store);
    reopened
        .configure(SessionConfig {
            model: "openrouter/auto".into(),
            ..saved
        })
        .await;
    assert_eq!(
        reopened.database.configuration(&key()).await.unwrap().model,
        "openrouter/auto"
    );
    reopened.shutdown().await;
}

#[cfg(all(windows, feature = "workspace"))]
#[tokio::test]
async fn run_slots_include_pending_approvals_and_shutdown_waits_for_idle() {
    let scratch = crate::test_scratch();
    let harness = Harness::start(&scratch.path().join("service.sqlite"), &instance(&scratch)).await;
    let mut keys = Vec::new();
    for index in 0..=MAX_ACTIVE_RUNS {
        let session = format!("fixture-{index}");
        let workspace = scratch.path().join(&session);
        std::fs::create_dir(&workspace).unwrap();
        command(
            &harness.endpoint,
            Request::Configure {
                session: session.clone(),
                configuration: SessionConfig {
                    workspace: workspace.to_string_lossy().into_owned(),
                    allow_write: true,
                    ..config()
                },
            },
        )
        .await
        .unwrap();
        keys.push(SessionKey {
            session,
            branch: "main".into(),
        });
    }
    let prompt = |key: &SessionKey| Request::Start {
        key: key.clone(),
        input: Start::Prompt {
            text: "Write the demo file".into(),
        },
    };
    for key in &keys[..MAX_ACTIVE_RUNS] {
        assert!(matches!(
            command(&harness.endpoint, prompt(key)).await.unwrap(),
            Frame::Accepted
        ));
    }
    time::timeout(Duration::from_secs(8), async {
        while harness.database.pending().await.unwrap().len() != MAX_ACTIVE_RUNS {
            time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("all runs are awaiting approval");

    let excess = &keys[MAX_ACTIVE_RUNS];
    let rejection = command(&harness.endpoint, prompt(excess))
        .await
        .unwrap_err();
    assert!(rejection.to_string().contains("four active runs"));
    assert!(
        harness
            .database
            .replay(&excess.session, 0)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        command(&harness.endpoint, Request::Shutdown)
            .await
            .unwrap_err()
            .to_string()
            .contains("active runs")
    );

    command(
        &harness.endpoint,
        Request::Stop {
            key: keys[0].clone(),
        },
    )
    .await
    .unwrap();
    time::timeout(Duration::from_secs(8), async {
        loop {
            match command(&harness.endpoint, prompt(excess)).await {
                Ok(Frame::Accepted) => break,
                Err(error) if error.to_string().contains("four active runs") => (),
                result => panic!("unexpected result when reusing a run slot: {result:?}"),
            }
            time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("cancellation freed a run slot");

    for key in &keys[1..] {
        command(&harness.endpoint, Request::Stop { key: key.clone() })
            .await
            .unwrap();
    }
    time::timeout(Duration::from_secs(8), async {
        loop {
            match command(&harness.endpoint, Request::Shutdown).await {
                Ok(Frame::Accepted) => break,
                Err(error) if error.to_string().contains("active runs") => (),
                result => panic!("unexpected shutdown result: {result:?}"),
            }
            time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("idle service accepted shutdown");
    time::timeout(Duration::from_secs(8), harness.task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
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

#[cfg(all(windows, feature = "workspace"))]
#[tokio::test]
async fn desktop_replaces_rejected_preview_and_reports_the_terminal_validation_error() {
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
    until(&mut pipe, &mut transcript, |view| {
        !view.activity.active && view.activity.status.is_some()
    })
    .await;
    assert_eq!(transcript.activity.state, Some(RunState::Failed));
    assert_eq!(
        transcript.activity.status.as_deref(),
        Some("Tool `write_file` rejected: unknown field `retry_field`")
    );
    assert!(transcript.preview.is_none() && transcript.pending.is_empty());
    assert_eq!(assistant_count(&transcript), 0);
    assert!(!workspace.join("fixture.txt").exists());
    let reopened = server
        .database
        .attach(&key().session, &key().branch)
        .await
        .unwrap();
    assert_eq!(reopened.history().len(), 1);
    assert_eq!(reopened.history()[0].role, Role::User);
    drop(pipe);
    server.shutdown().await;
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
    use crate::presentation::diff::{RunEditFile, RunEditSummary, RunFileStatus};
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

    let readme_pre_sha = format!("{:x}", Sha256::digest(b"old\n"));
    let readme_post_sha = format!("{:x}", Sha256::digest(b"new\n"));
    let doc_post_sha = format!("{:x}", Sha256::digest(b"created\n"));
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
    use crate::presentation::diff::{RunEditFile, RunEditSummary, RunFileStatus};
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
    let sha = |b: &[u8]| format!("{:x}", Sha256::digest(b));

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

    // Turn 1: edits main.rs (v0 -> v1) and config.rs (c0 -> c1)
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

    // Turn 2: edits main.rs (v1 -> v2) and creates tools.rs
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

    // Turn 3 (cancelled mid-flight after creating memory.rs)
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

    // History page exposes all three checkpoints cleanly.
    let (_, page, _) = db.history_snapshot(key(), None, 30).await.unwrap().unwrap();
    assert_eq!(page.run_summaries.len(), 3);
    assert_eq!(
        page.run_summaries[&run3].status.as_deref(),
        Some("cancelled")
    );

    // UndoPreview on Turn 2 lists Turn 3 and Turn 2 and detects external modifications.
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

    // Restoring matching disk state allows clean cascade undo of Turn 2 (+ Turn 3).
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
