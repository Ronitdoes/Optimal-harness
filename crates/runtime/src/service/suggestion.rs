use super::*;
use crate::storage::sqlite::SuggestionUsageRecord;
use optimal_core::{
    agent::suggestion::{
        REQUEST_TIMEOUT, SuggestionRequestContext, prepare_messages_without_compaction,
        resolve_generation_settings, sanitize_and_validate,
    },
    model::{
        FinishReason, ModelError, ModelEvent, ModelProvider, ModelRequest, TokenUsage, ToolChoice,
    },
};
use std::time::Instant;

struct InFlightGuard {
    service: Service,
    key: SessionKey,
    run_id: i64,
    request_id: u64,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let mut live = self
            .service
            .live
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        if let Some(branch) = live.branches.get_mut(&self.key)
            && branch.in_flight_suggestion.as_ref().is_some_and(|entry| {
                entry.run_id == self.run_id && entry.request_id == self.request_id
            })
        {
            branch.in_flight_suggestion = None;
        }
    }
}

impl Service {
    pub(super) fn cancel_suggestion(&self, key: &SessionKey, run_id: i64, request_id: u64) {
        let mut live = self.live.lock().expect("service live state");
        if let Some(branch) = live.branches.get_mut(key)
            && branch
                .in_flight_suggestion
                .as_ref()
                .is_some_and(|entry| entry.run_id == run_id && entry.request_id == request_id)
            && let Some(entry) = branch.in_flight_suggestion.take()
        {
            entry.cancellation.cancel();
        }
    }

    fn claim_suggestion(
        &self,
        key: &SessionKey,
        run_id: i64,
        request_id: u64,
    ) -> Option<CancellationToken> {
        let mut live = self.live.lock().expect("service live state");
        if live.stopping || !self.suggestion_budget_allows(key) {
            return None;
        }
        let branch = live.branches.get_mut(key)?;
        if branch.controls.is_some() || branch.activity.active {
            return None;
        }
        if branch.activity.last_finished_run
            != Some(wire::FinishedRun {
                run_id,
                eligible: true,
            })
        {
            return None;
        }
        if branch.suggestion_consumed_run == Some(run_id) || branch.in_flight_suggestion.is_some() {
            return None;
        }
        let cancellation = CancellationToken::new();
        branch.suggestion_consumed_run = Some(run_id);
        branch.in_flight_suggestion = Some(InFlightSuggestion {
            run_id,
            request_id,
            cancellation: cancellation.clone(),
        });
        Some(cancellation)
    }

    fn suggestion_still_valid(
        &self,
        key: &SessionKey,
        run_id: i64,
        request_id: u64,
        cancellation: &CancellationToken,
    ) -> bool {
        if cancellation.is_cancelled() {
            return false;
        }
        let live = self.live.lock().expect("service live state");
        if live.stopping {
            return false;
        }
        live.branches.get(key).is_some_and(|branch| {
            branch.controls.is_none()
                && !branch.activity.active
                && branch
                    .in_flight_suggestion
                    .as_ref()
                    .is_some_and(|entry| entry.run_id == run_id && entry.request_id == request_id)
        })
    }

    pub(super) async fn request_suggestion(
        &self,
        key: SessionKey,
        run_id: i64,
        request_id: u64,
    ) -> Result<Frame> {
        let empty = |key: SessionKey| Frame::Suggestion {
            key,
            run_id,
            request_id,
            text: None,
        };
        if self.demo {
            return Ok(empty(key));
        }
        let Some(cancellation) = self.claim_suggestion(&key, run_id, request_id) else {
            return Ok(empty(key));
        };
        let _guard = InFlightGuard {
            service: self.clone(),
            key: key.clone(),
            run_id,
            request_id,
        };
        if self
            .database
            .has_pending_decision(key.clone())
            .await
            .unwrap_or(true)
        {
            return Ok(empty(key));
        }
        let Some((config, history, checkpoint)) = self
            .database
            .load_branch_for_suggestion(key.clone())
            .await
            .ok()
            .flatten()
        else {
            return Ok(empty(key));
        };
        if optimal_providers::is_single_slot_local(&config.provider) {
            return Ok(empty(key));
        }
        let provider = match backend::provider(self.demo, &config.provider, &config.model).await {
            Ok(provider) => provider,
            Err(_) => return Ok(empty(key)),
        };
        let planning = self
            .database
            .latest_run_spec(&key)
            .await
            .ok()
            .flatten()
            .is_some_and(|spec| spec.scope["question_plan_mode"] == true);
        let tools_owned =
            backend::tools_with_tracker(&config, self.database.path(), None, planning, None)
                .await
                .ok()
                .map(|(tools, _)| tools);
        let text = self
            .execute_suggestion(
                &key,
                run_id,
                request_id,
                &config,
                &history,
                checkpoint.as_ref(),
                provider.as_ref(),
                tools_owned
                    .as_ref()
                    .map_or(&[][..], |tools| tools.definitions()),
                planning,
                &cancellation,
            )
            .await;
        Ok(Frame::Suggestion {
            key,
            run_id,
            request_id,
            text,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_suggestion(
        &self,
        key: &SessionKey,
        run_id: i64,
        request_id: u64,
        config: &SessionConfig,
        history: &[Message],
        checkpoint: Option<&optimal_core::session::Checkpoint>,
        provider: &dyn ModelProvider,
        tools: &[optimal_core::tools::ToolDefinition],
        planning: bool,
        cancellation: &CancellationToken,
    ) -> Option<String> {
        let capabilities = provider.capabilities(&config.model)?;
        let (reasoning, max_output_tokens) = resolve_generation_settings(capabilities);
        let mut instructions = execution::base_instructions(planning, self.demo);
        if !planning {
            let shell = capabilities.supports_tools
                && tools.iter().any(|tool| tool.name == "execute_command");
            instructions.push(Message::text(
                Role::System,
                execution::shell_instruction(shell),
            ));
        }
        let offered_tools = if capabilities.supports_tools {
            tools
        } else {
            &[]
        };
        let limits = RunLimits {
            tokens: config.tokens.clone(),
            reasoning,
            ..RunLimits::default()
        };
        let Some(messages) = prepare_messages_without_compaction(SuggestionRequestContext {
            provider: &config.provider,
            model: &config.model,
            history,
            checkpoint,
            instructions: &instructions,
            tools: offered_tools,
            capabilities,
            limits: &limits,
            can_omit_output: provider.allows_provider_selected_output(&config.model),
            reasoning,
            max_output_tokens,
            task_start: None,
        }) else {
            let _ = self
                .database
                .record_suggestion_usage(
                    key.clone(),
                    SuggestionUsageRecord {
                        run_id: Some(run_id),
                        request_id: None,
                        provider: config.provider.clone(),
                        model: config.model.clone(),
                        usage: None,
                        outcome: "skipped_context".into(),
                        duration_ms: Some(0),
                    },
                )
                .await;
            return None;
        };
        if !self.suggestion_still_valid(key, run_id, request_id, cancellation) {
            return None;
        }
        let request = ModelRequest {
            model: &config.model,
            messages: &messages,
            tools: offered_tools,
            tool_choice: Some(ToolChoice::None),
            max_output_tokens: Some(max_output_tokens),
            reasoning,
        };
        let started = Instant::now();
        let mut raw_text = String::new();
        let mut usage: Option<TokenUsage> = None;
        let mut provider_request_id: Option<String> = None;
        let mut had_tool_calls = false;
        let mut attempted = false;
        let mut sink = |event: ModelEvent| {
            match event {
                ModelEvent::RequestAttempted => {
                    attempted = true;
                }
                ModelEvent::Started { request_id } => {
                    provider_request_id = request_id;
                }
                ModelEvent::TextDelta(delta) => {
                    if raw_text.len() <= optimal_core::agent::suggestion::MAX_SUGGESTION_CHARS * 4 {
                        raw_text.push_str(&delta);
                    }
                }
                ModelEvent::ReasoningDelta(_) | ModelEvent::ContinuationDelta(_) => {}
                ModelEvent::ToolCallStarted { .. } | ModelEvent::ToolArgumentsDelta { .. } => {
                    had_tool_calls = true;
                    return Err(ModelError::Cancelled);
                }
                ModelEvent::UsageUpdated(updated) => {
                    usage = Some(updated);
                }
            }
            Ok(())
        };
        let stream_result = tokio::select! {
            biased;
            () = cancellation.cancelled() => None,
            outcome = tokio::time::timeout(
                REQUEST_TIMEOUT,
                provider.stream_with_limit(request, &mut sink, 1),
            ) => Some(outcome),
        };
        let duration_ms = u64::try_from(started.elapsed().as_millis()).ok();
        let (validated, outcome) = match stream_result {
            None => (None, "cancelled"),
            Some(Err(_)) => (None, "timeout"),
            Some(Ok(_)) if had_tool_calls => (None, "tool_call"),
            Some(Ok(Ok(finish))) => {
                match sanitize_and_validate(&raw_text, had_tool_calls, Some(&finish)) {
                    Some(text) => (Some(text), "ok"),
                    None if raw_text.trim().is_empty() && finish == FinishReason::Stop => {
                        (None, "empty")
                    }
                    None => (None, "rejected"),
                }
            }
            Some(Ok(Err(ModelError::Cancelled))) => (None, "cancelled"),
            Some(Ok(Err(_))) => (None, "error"),
        };
        if attempted || usage.is_some() || matches!(outcome, "timeout" | "error") {
            let _ = self
                .database
                .record_suggestion_usage(
                    key.clone(),
                    SuggestionUsageRecord {
                        run_id: Some(run_id),
                        request_id: provider_request_id,
                        provider: config.provider.clone(),
                        model: config.model.clone(),
                        usage,
                        outcome: outcome.into(),
                        duration_ms,
                    },
                )
                .await;
        }
        if !self.suggestion_still_valid(key, run_id, request_id, cancellation) {
            return None;
        }
        validated
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use optimal_core::model::{BoxFuture, ModelCapabilities, ModelSink};

    struct ScriptedProvider {
        caps: ModelCapabilities,
        reply: String,
        finish: FinishReason,
        usage: Option<TokenUsage>,
        emit_tool_call: bool,
        gate: Option<Arc<tokio::sync::Notify>>,
        entered: Option<Arc<tokio::sync::Notify>>,
        calls: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl ModelProvider for ScriptedProvider {
        fn name(&self) -> &str {
            "scripted"
        }

        fn capabilities(&self, model: &str) -> Option<&ModelCapabilities> {
            (model == self.caps.id).then_some(&self.caps)
        }

        fn stream<'a>(
            &'a self,
            _request: ModelRequest<'a>,
            emit: &'a mut ModelSink<'_>,
        ) -> BoxFuture<'a, std::result::Result<FinishReason, ModelError>> {
            self.stream_with_limit(_request, emit, 1)
        }

        fn stream_with_limit<'a>(
            &'a self,
            request: ModelRequest<'a>,
            emit: &'a mut ModelSink<'_>,
            max_requests: u32,
        ) -> BoxFuture<'a, std::result::Result<FinishReason, ModelError>> {
            assert_eq!(max_requests, 1);
            assert_eq!(request.tool_choice, Some(ToolChoice::None));
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let reply = self.reply.clone();
            let finish = self.finish.clone();
            let usage = self.usage.clone();
            let emit_tool_call = self.emit_tool_call;
            let gate = self.gate.clone();
            let entered = self.entered.clone();
            Box::pin(async move {
                emit(ModelEvent::RequestAttempted)?;
                emit(ModelEvent::Started {
                    request_id: Some("sug-1".into()),
                })?;
                if let Some(entered) = entered {
                    entered.notify_one();
                }
                if let Some(gate) = gate {
                    gate.notified().await;
                }
                if let Some(u) = usage {
                    emit(ModelEvent::UsageUpdated(u))?;
                }
                if emit_tool_call {
                    emit(ModelEvent::ToolCallStarted {
                        index: 0,
                        id: "c1".into(),
                        name: "read_file".into(),
                    })?;
                    return Ok(FinishReason::ToolCalls);
                }
                if !reply.is_empty() {
                    emit(ModelEvent::TextDelta(reply))?;
                }
                Ok(finish)
            })
        }
    }

    async fn fixture_service() -> (tempfile::TempDir, Service, SessionKey, SessionConfig) {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path().join("suggestions.db"))
            .await
            .unwrap();
        let key = SessionKey {
            session: "s1".into(),
            branch: "main".into(),
        };
        let config = SessionConfig {
            tokens: Default::default(),
            reasoning: Default::default(),
            workspace: String::new(),
            model: "test-model".into(),
            provider: "scripted".into(),
            allow_write: false,
            allow_shell: false,
            full_control: false,
            protected: Vec::new(),
        };
        db.configure("s1", config.clone()).await.unwrap();
        db.seed_suggestion_fixture(
            "INSERT INTO runs(id,branch_id,spec,status) VALUES (1,(SELECT id FROM branches LIMIT 1),'{}','completed');
             INSERT INTO events(id,session_id,run_id,sequence,kind,payload)
               VALUES (1,(SELECT id FROM sessions LIMIT 1),1,1,'message','{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"hello\"}]}');
             UPDATE branches SET head=1;",
        )
        .await
        .unwrap();
        let service = Service::new(db, false).await.unwrap();
        {
            let mut live = service.live.lock().unwrap();
            let branch = live.branches.entry(key.clone()).or_default();
            branch.activity.last_finished_run = Some(wire::FinishedRun {
                run_id: 1,
                eligible: true,
            });
        }
        (dir, service, key, config)
    }

    fn test_caps() -> ModelCapabilities {
        ModelCapabilities {
            id: "test-model".into(),
            supports_tools: true,
            supports_reasoning: false,
            reasoning: None,
            input_modalities: vec!["text".into()],
            output_modalities: vec!["text".into()],
            context_tokens: Some(8192),
            max_input_tokens: None,
            max_output_tokens: Some(4096),
        }
    }

    #[tokio::test]
    async fn records_tagged_usage_once_and_blocks_duplicate_or_tool_call() {
        let (_dir, service, key, config) = fixture_service().await;
        let history = vec![Message::text(Role::User, "hello")];
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let provider = ScriptedProvider {
            caps: test_caps(),
            reply: "Run the test suite".into(),
            finish: FinishReason::Stop,
            usage: Some(TokenUsage {
                prompt_tokens: 500,
                completion_tokens: 5,
                total_tokens: 505,
                cached_input_tokens: Some(420),
                cache_creation_tokens: None,
                cost: None,
            }),
            emit_tool_call: false,
            gate: None,
            entered: None,
            calls: Arc::clone(&calls),
        };
        let events_before = service.database.replay("s1", 0).await.unwrap().len();
        let token = service.claim_suggestion(&key, 1, 10).unwrap();
        let _guard = InFlightGuard {
            service: service.clone(),
            key: key.clone(),
            run_id: 1,
            request_id: 10,
        };
        let text = service
            .execute_suggestion(
                &key,
                1,
                10,
                &config,
                &history,
                None,
                &provider,
                &[],
                false,
                &token,
            )
            .await;
        assert_eq!(text.as_deref(), Some("Run the test suite"));
        assert!(service.claim_suggestion(&key, 1, 11).is_none());
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(
            service.database.replay("s1", 0).await.unwrap().len(),
            events_before
        );
        let usage = service
            .database
            .suggestion_usage_for_session("s1")
            .await
            .unwrap();
        assert_eq!(usage.len(), 1);
        assert_eq!(usage[0].outcome, "ok");
        assert_eq!(usage[0].run_id, Some(1));
        assert_eq!(
            usage[0].usage.as_ref().and_then(|u| u.cached_input_tokens),
            Some(420)
        );
        drop(_guard);

        {
            let mut live = service.live.lock().unwrap();
            live.branches.get_mut(&key).unwrap().suggestion_consumed_run = None;
        }
        let tool_provider = ScriptedProvider {
            caps: test_caps(),
            reply: "should be discarded".into(),
            finish: FinishReason::Stop,
            usage: None,
            emit_tool_call: true,
            gate: None,
            entered: None,
            calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        };
        let token2 = service.claim_suggestion(&key, 1, 12).unwrap();
        let _guard2 = InFlightGuard {
            service: service.clone(),
            key: key.clone(),
            run_id: 1,
            request_id: 12,
        };
        let result = service
            .execute_suggestion(
                &key,
                1,
                12,
                &config,
                &history,
                None,
                &tool_provider,
                &[],
                false,
                &token2,
            )
            .await;
        assert_eq!(result, None);
        let usage = service
            .database
            .suggestion_usage_for_session("s1")
            .await
            .unwrap();
        assert_eq!(usage.len(), 2);
        assert_eq!(usage[1].outcome, "tool_call");
    }

    #[tokio::test]
    async fn cancellation_race_discards_late_reply_and_records_cancelled() {
        let (_dir, service, key, config) = fixture_service().await;
        let history = vec![Message::text(Role::User, "hello")];
        let entered = Arc::new(tokio::sync::Notify::new());
        let gate = Arc::new(tokio::sync::Notify::new());
        let provider = ScriptedProvider {
            caps: test_caps(),
            reply: "Too late".into(),
            finish: FinishReason::Stop,
            usage: None,
            emit_tool_call: false,
            gate: Some(Arc::clone(&gate)),
            entered: Some(Arc::clone(&entered)),
            calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        };
        let token = service.claim_suggestion(&key, 1, 20).unwrap();
        let svc = service.clone();
        let k = key.clone();
        let cfg = config.clone();
        let task = tokio::spawn(async move {
            let _guard = InFlightGuard {
                service: svc.clone(),
                key: k.clone(),
                run_id: 1,
                request_id: 20,
            };
            svc.execute_suggestion(
                &k,
                1,
                20,
                &cfg,
                &history,
                None,
                &provider,
                &[],
                false,
                &token,
            )
            .await
        });
        entered.notified().await;
        service.cancel_suggestion(&key, 1, 20);
        gate.notify_one();
        assert_eq!(task.await.unwrap(), None);
        let usage = service
            .database
            .suggestion_usage_for_session("s1")
            .await
            .unwrap();
        assert_eq!(usage.len(), 1);
        assert_eq!(usage[0].outcome, "cancelled");
    }
}
