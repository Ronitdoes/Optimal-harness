use super::*;

async fn wait_for_question(
    service: &Service,
    key: &SessionKey,
) -> optimal_core::questions::QuestionCard {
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
    use optimal_core::questions::{Answer, Answers, QuestionStatus};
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
    use optimal_core::questions::{Answer, Answers, QuestionStatus};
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
    use optimal_core::questions::{Answer, Answers, QuestionStatus};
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

#[cfg(feature = "workspace")]
#[tokio::test]
async fn protected_file_after_answer_stops_without_replaying_or_saving_the_preview() {
    use optimal_core::questions::{Answer, Answers};
    let scratch = crate::test_scratch();
    let workspace = scratch.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let db = Database::open(scratch.path().join("protected.sqlite"))
        .await
        .unwrap();
    let key = key();
    db.configure(
        &key.session,
        SessionConfig {
            workspace: workspace.display().to_string(),
            allow_write: true,
            allow_shell: true,
            full_control: true,
            ..config()
        },
    )
    .await
    .unwrap();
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
    let answers = Answers::from([(
        "goal".into(),
        Answer::Text {
            text: "Write .env.synthetic".into(),
        },
    )]);
    service
        .request(Request::AnswerQuestions {
            key: key.clone(),
            id: card.id,
            answers,
        })
        .await
        .unwrap();
    service.runs.close();
    time::timeout(Duration::from_secs(8), service.runs.wait())
        .await
        .unwrap();
    let (activity, preview) = service.snapshot(&key);
    assert_eq!(activity.state, Some(RunState::Completed));
    assert!(preview.is_none() && activity.status.is_none());
    let events = db.replay(&key.session, 0).await.unwrap();
    let count = |kind: &str| events.iter().filter(|e| e.kind == kind).count();
    assert_eq!(count("model_attempt"), 3);
    assert_eq!(count("tool_recorded"), 2);
    let corrections: Vec<_> = events
        .iter()
        .filter(|e| e.kind == "tool_correction")
        .map(|e| &e.payload)
        .collect();
    assert_eq!(corrections.len(), 2);
    let rejected: Vec<_> = events
        .iter()
        .filter(|e| e.kind == "tool_proposal_rejected")
        .map(|e| &e.payload)
        .collect();
    assert_eq!(rejected.len(), 2);
    assert_ne!(rejected[0]["proposal_id"], rejected[1]["proposal_id"]);
    assert!(rejected[0]["prior_batch_id"].is_i64());
    assert_eq!(rejected[0]["prior_batch_id"], rejected[1]["prior_batch_id"]);
    for proposal in rejected {
        assert_eq!(proposal["calls"].as_array().unwrap().len(), 2);
        assert_eq!(proposal["calls"][1]["call_id"], "fixture-1");
        assert_eq!(
            proposal["calls"][1]["arguments_sha256"]
                .as_str()
                .unwrap()
                .len(),
            64
        );
        assert_eq!(proposal["corrections"][0]["kind"], "protected_file");
    }
    for (i, record) in corrections.iter().enumerate() {
        assert_eq!(
            **record,
            json!({"position":2,"kind":"protected_file","tool":"write_file","attempt":i+1,"retry":i==0})
        );
    }
    let store = db.attach(&key.session, &key.branch).await.unwrap();
    let saved = serde_json::to_string(store.history()).unwrap();
    assert!(saved.contains("direct request in chat"));
    for secret in [
        "Pending draft",
        "Synthetic reasoning",
        "PRIVATE_TEST_VALUE",
        "sibling.txt",
    ] {
        assert!(!saved.contains(secret));
        assert!(
            !events
                .iter()
                .any(|e| e.payload.to_string().contains(secret))
        );
    }
    assert_eq!(std::fs::read_dir(&workspace).unwrap().count(), 0);
}
