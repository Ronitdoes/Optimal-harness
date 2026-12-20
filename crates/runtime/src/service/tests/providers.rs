use super::*;

#[tokio::test]
async fn provider_jobs_survive_restart_and_keep_the_original_model() {
    let scratch = crate::test_scratch();
    let path = scratch.path().join("provider-jobs.sqlite");
    let database = Database::open(&path).await.unwrap();
    let mut job = optimal_providers::ProviderJob {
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
    use optimal_core::model::{ReasoningEffort, ReasoningSetting};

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
        matches!(frame, Frame::Settings { reasoning_models, model_info, .. } if reasoning_models.is_empty() && model_info.is_empty())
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
        matches!(settings, Frame::Settings { models, context_windows, model_info, .. }
        if models.iter().any(|id| id == "openrouter/auto")
            && !models.contains(&saved.model)
            && context_windows.get("openrouter/auto").is_some_and(|&limit| limit > 0)
            && model_info.get("openrouter/auto").is_some_and(|info| !info.name.is_empty()))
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
