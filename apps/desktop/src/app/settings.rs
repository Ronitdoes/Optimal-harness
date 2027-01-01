use super::*;
impl Desktop {
    pub(crate) fn session_title<'a>(&'a self, key: &'a SessionKey) -> &'a str {
        self.projects
            .session_index(key)
            .map(|index| &self.sessions[index])
            .and_then(|entry| entry.title.as_deref())
            .unwrap_or_else(|| projects::fallback_title(key))
    }

    pub(crate) fn selected_config(&self) -> Option<&SessionConfig> {
        self.selected
            .as_ref()
            .and_then(|key| self.projects.session_index(key))
            .map(|index| &self.sessions[index])
            .and_then(|entry| entry.config.as_ref())
            .or_else(|| {
                self.prepared_draft
                    .as_ref()
                    .filter(|(key, _)| Some(key) == self.selected.as_ref())
                    .map(|(_, config)| config)
            })
    }

    pub(crate) fn persist_configuration(&mut self, configuration: SessionConfig) {
        let key = self
            .selected
            .clone()
            .expect("configuration belongs to the selected session");
        self.submitting = true;
        self.send(
            Request::Configure {
                session: key.session.clone(),
                configuration: configuration.clone(),
            },
            Reply::Configuration(key, configuration),
        );
    }

    pub(crate) fn provider_display_name(&self, id: &str) -> String {
        self.providers
            .iter()
            .find(|provider| provider.id == id)
            .map_or_else(|| id.to_owned(), |provider| provider.name.clone())
    }

    pub(crate) fn model_display_info(
        &self,
        provider: &str,
        model: &str,
    ) -> Option<&optimal_providers::ModelDisplayInfo> {
        self.provider_catalogs
            .get(provider)
            .and_then(|catalog| catalog.model_info.get(model))
            .or_else(|| {
                (provider == self.catalog_provider)
                    .then(|| self.model_info.get(model))
                    .flatten()
            })
    }

    pub(crate) fn model_display_name(&self, provider: &str, model: &str) -> String {
        if let Some(info) = self.model_display_info(provider, model) {
            return model_picker::recent::clean_display_name(model, Some(&info.name), info.free);
        }
        if let Some(recent) = self
            .recent_models
            .iter()
            .find(|entry| entry.provider == provider && entry.model == model)
        {
            return recent.display_name.clone();
        }
        model_picker::recent::clean_display_name(model, None, model.ends_with(":free"))
    }

    pub(crate) fn reasoning_capability(
        &self,
        provider: &str,
        model: &str,
    ) -> Option<&ReasoningCapabilities> {
        self.provider_catalogs
            .get(provider)
            .and_then(|catalog| catalog.reasoning_models.get(model))
            .or_else(|| {
                (provider == self.catalog_provider)
                    .then(|| self.reasoning_models.get(model))
                    .flatten()
            })
    }

    pub(crate) fn persist_recent_models(&self) {
        let directory = self.connection.0.directory.clone();
        let items = self.recent_models.clone();
        self.runtime.spawn(async move {
            let _ = tokio::task::spawn_blocking(move || {
                model_picker::recent::save_recent(&directory, &items);
            })
            .await;
        });
    }

    pub(crate) fn record_recent_model(
        &mut self,
        provider: &str,
        model: &str,
        reasoning: ReasoningSetting,
    ) {
        if model.is_empty() {
            return;
        }
        let info = self.model_display_info(provider, model);
        let free = info.map_or_else(|| model.ends_with(":free"), |info| info.free);
        let display_name = model_picker::recent::clean_display_name(
            model,
            info.map(|info| info.name.as_str()),
            free,
        );
        model_picker::recent::record_recent(
            &mut self.recent_models,
            model_picker::recent::RecentModel {
                provider: provider.to_owned(),
                model: model.to_owned(),
                display_name,
                reasoning,
                free,
            },
        );
        self.persist_recent_models();
    }

    pub(crate) fn ensure_picker_catalogs(&mut self) {
        let mut ids: Vec<String> = self.configured_providers.clone();
        for extra in std::iter::once(self.provider.as_str())
            .chain(std::iter::once(self.catalog_provider.as_str()))
            .chain(
                self.recent_models
                    .iter()
                    .map(|entry| entry.provider.as_str()),
            )
        {
            if !extra.is_empty() && !ids.iter().any(|id| id == extra) {
                ids.push(extra.to_owned());
            }
        }
        for id in ids {
            let entry = self.provider_catalogs.entry(id.clone()).or_default();
            if !entry.loaded && !entry.loading {
                entry.loading = true;
                self.send(
                    Request::ProviderSettings {
                        provider: id.clone(),
                    },
                    Reply::PickerCatalog(id),
                );
            }
        }
    }

    pub(crate) fn choose_model(&mut self, model: String, cx: &mut Context<Self>) {
        let provider = self.catalog_provider.clone();
        self.choose_provider_model(provider, model, None, cx);
    }

    pub(crate) fn choose_provider_model(
        &mut self,
        provider: String,
        model: String,
        reasoning_override: Option<ReasoningSetting>,
        cx: &mut Context<Self>,
    ) {
        if self.submitting || self.transcript.activity.active {
            return;
        }
        self.clear_suggestion_without_window(cx);
        let target_reasoning = |current: ReasoningSetting, cap: Option<&ReasoningCapabilities>| {
            reasoning_override
                .filter(|&setting| cap.is_some_and(|c| c.allows(setting)) || setting.is_auto())
                .unwrap_or(current)
        };
        let cap = self.reasoning_capability(&provider, &model).cloned();
        if let Some(mut configuration) = self.selected_config().cloned() {
            if configuration.provider != provider {
                configuration.provider.clone_from(&provider);
                configuration.tokens = TokenLimits::default();
                configuration.reasoning = ReasoningSetting::Auto;
            }
            set_model(
                &mut configuration.model,
                &mut configuration.tokens,
                &mut configuration.reasoning,
                model.clone(),
            );
            configuration.reasoning = target_reasoning(configuration.reasoning, cap.as_ref());
            let final_reasoning = configuration.reasoning;
            self.persist_configuration(configuration);
            self.composer_model_popover_open = false;
            self.record_recent_model(&provider, &model, final_reasoning);
        } else {
            if self.provider != provider {
                self.provider.clone_from(&provider);
                self.new_tokens = TokenLimits::default();
                self.new_reasoning = ReasoningSetting::Auto;
            }
            set_model(
                &mut self.model,
                &mut self.new_tokens,
                &mut self.new_reasoning,
                model.clone(),
            );
            self.new_reasoning = target_reasoning(self.new_reasoning, cap.as_ref());
            let final_reasoning = self.new_reasoning;
            self.model_picker_open = false;
            self.composer_model_popover_open = false;
            self.record_recent_model(&provider, &model, final_reasoning);
        }
        cx.notify();
    }

    pub(crate) fn toggle_composer_model_picker(&mut self, cx: &mut Context<Self>) {
        self.composer_model_popover_open = !self.composer_model_popover_open;
        if self.composer_model_popover_open {
            self.model_picker_open = false;
            self.composer_model_highlight = 0;
            self.send(Request::ConfiguredProviders, Reply::ConfiguredProviders);
            self.ensure_picker_catalogs();
        }
        cx.notify();
    }

    pub(crate) fn reasoning(&self) -> ReasoningSetting {
        self.selected_config()
            .map_or(self.new_reasoning, |config| config.reasoning)
    }

    pub(crate) fn choose_reasoning(
        &mut self,
        model: &str,
        setting: ReasoningSetting,
        cx: &mut Context<Self>,
    ) {
        if self.submitting
            || self.pending_prompt.is_some()
            || self.transcript.activity.active
            || self.model != model
            || self.reasoning() == setting
            || !self
                .reasoning_capability(&self.provider, model)
                .is_some_and(|capability| capability.allows(setting))
        {
            return;
        }
        let provider = self.provider.clone();
        if let Some(mut configuration) = self.selected_config().cloned() {
            configuration.reasoning = setting;
            self.persist_configuration(configuration);
        } else if self.selected.is_none() {
            self.new_reasoning = setting;
        }
        if model_picker::recent::update_recent_reasoning(
            &mut self.recent_models,
            &provider,
            model,
            setting,
        ) {
            self.persist_recent_models();
        }
        cx.notify();
    }

    pub(crate) fn permissions(&self) -> Option<Permissions> {
        if let Some(config) = self.selected_config() {
            if config.workspace.is_empty() {
                return Some(if config.full_control {
                    Permissions::FullControl
                } else {
                    Permissions::default()
                });
            }
            if !config.allow_write {
                return Some(Permissions::ReadOnly);
            }
            return Some(if config.full_control {
                Permissions::FullControl
            } else if config.allow_shell {
                Permissions::ShellOn
            } else {
                Permissions::ShellOff
            });
        }
        Some(self.new_permissions)
    }

    pub(crate) fn choose_permissions(&mut self, permissions: Permissions, cx: &mut Context<Self>) {
        if self.submitting || self.transcript.activity.active {
            return;
        }
        if let Some(mut configuration) = self.selected_config().cloned() {
            permissions.apply(&mut configuration);
            self.persist_configuration(configuration);
        } else if self.selected.is_none() {
            self.new_permissions = permissions;
        }
        cx.notify();
    }
}
impl Desktop {
    pub(crate) fn toggle_model_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.model_picker_open = !self.model_picker_open;
        if self.model_picker_open {
            self.composer_model_popover_open = false;
            self.populate_token_limits(window, cx);
            if !self.models_loading {
                self.refresh_provider_catalog();
            }
            if self.catalog_provider == "llamacpp" {
                self.send(Request::LocalServerStatus, Reply::LocalServerStatus);
            }
        }
        cx.notify();
    }

    pub(crate) fn populate_token_limits(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tokens = self
            .selected_config()
            .map_or(&self.new_tokens, |config| &config.tokens);
        let text = |value: Option<u64>| value.map_or_else(String::new, |n| n.to_string());
        let output = if tokens.provider_selected_output {
            "auto".into()
        } else {
            text(tokens.max_output_tokens)
        };
        for (field, value) in [
            (&self.fields.context_limit, text(tokens.max_context_tokens)),
            (&self.fields.input_limit, text(tokens.max_input_tokens)),
            (&self.fields.output_limit, output),
        ] {
            field.update(cx, |input, cx| input.set_value(value, window, cx));
        }
    }

    pub(crate) fn save_token_limits(&mut self, cx: &mut Context<Self>) {
        if self.submitting || self.transcript.activity.active {
            return;
        }
        self.clear_suggestion_without_window(cx);
        let parse = |value: &str| match value.trim() {
            "" => Ok(None),
            value => value
                .parse::<u64>()
                .ok()
                .filter(|&n| n > 0)
                .map(Some)
                .ok_or("Enter a positive token limit or leave it blank."),
        };
        let output = self.fields.output_limit.read(cx).value();
        let automatic = output.trim().eq_ignore_ascii_case("auto");
        let tokens = (|| {
            Ok::<_, &str>(TokenLimits {
                max_context_tokens: parse(&self.fields.context_limit.read(cx).value())?,
                max_input_tokens: parse(&self.fields.input_limit.read(cx).value())?,
                max_output_tokens: if automatic { None } else { parse(&output)? },
                provider_selected_output: automatic,
            })
        })();
        match tokens {
            Ok(tokens) => {
                if let Some(mut configuration) = self.selected_config().cloned() {
                    configuration.tokens = tokens;
                    self.persist_configuration(configuration);
                } else {
                    self.new_tokens = tokens;
                }
                self.notice = None;
            }
            Err(message) => self.notice = Some(message.into()),
        }
        cx.notify();
    }

    pub(crate) fn store_key(&mut self, cx: &mut Context<Self>) {
        if self.key_pending {
            return;
        }
        let key = zeroize::Zeroizing::new(self.fields.key.read(cx).text.clone());
        self.fields
            .key
            .update(cx, |field, cx| field.set(String::new(), cx));
        self.change_key(Some(key), cx);
    }

    pub(crate) fn change_key(
        &mut self,
        key: Option<zeroize::Zeroizing<String>>,
        cx: &mut Context<Self>,
    ) {
        if self.key_pending {
            return;
        }
        self.key_pending = true;
        let channel = self.channel.clone();
        let provider = self.catalog_provider.clone();
        self.runtime.spawn(async move {
            let id = provider.clone();
            let result = tokio::task::spawn_blocking(move || {
                use optimal_providers::credentials::{clear_provider, store_provider};
                match key {
                    Some(secret) => store_provider(&id, &secret).map(|()| true),
                    None => clear_provider(&id).map(|()| false),
                }
            })
            .await
            .map_err(|_| "Credential operation interrupted.".to_owned())
            .and_then(|result| result.map_err(|error| error.to_string()));
            let _ = channel
                .send(Update::CredentialChanged { provider, result })
                .await;
        });
        cx.notify();
    }

    pub(crate) fn use_catalog(&mut self, provider: String) {
        self.provider_picker_open = false;
        if self.catalog_provider != provider {
            self.catalog_provider = provider;
            self.models.clear();
            self.reasoning_models.clear();
            self.context_windows.clear();
            self.model_info.clear();
            self.credential.clear();
            self.has_saved_key = false;
            self.refresh_provider_catalog();
        }
    }

    pub(crate) fn refresh_provider_catalog(&mut self) {
        let provider = self.catalog_provider.clone();
        self.models_loading = true;
        self.send(
            Request::ProviderSettings {
                provider: provider.clone(),
            },
            Reply::Settings(provider.clone()),
        );
        if provider == "llamacpp" {
            self.send(Request::LocalServerStatus, Reply::LocalServerStatus);
        }
    }

    pub(crate) fn connect_copilot(&mut self, cx: &mut Context<Self>) {
        if self.copilot_signing_in {
            return;
        }
        self.copilot_signing_in = true;
        let channel = self.channel.clone();
        self.runtime.spawn(async move {
            let result = async {
                let flow = optimal_providers::copilot::start().await?;
                if channel
                    .send(Update::CopilotCode(
                        flow.verification_url.to_string(),
                        flow.user_code.clone(),
                    ))
                    .await
                    .is_err()
                {
                    return Ok(());
                }
                flow.finish().await
            }
            .await;
            let _ = channel
                .send(Update::CopilotConnected(
                    result.map_err(|error| error.to_string()),
                ))
                .await;
        });
        cx.notify();
    }

    pub(crate) fn run_provider_operation(&mut self, cx: &mut Context<Self>) {
        #[derive(serde::Deserialize)]
        #[serde(untagged)]
        enum Action {
            Export {
                artifact: String,
                output: std::path::PathBuf,
            },
            Run(Input),
        }
        #[derive(serde::Deserialize)]
        struct Input {
            operation: optimal_providers::Operation,
            model: String,
            #[serde(default = "default_options")]
            options: serde_json::Value,
            input: Option<std::path::PathBuf>,
            output: Option<std::path::PathBuf>,
        }
        fn default_options() -> serde_json::Value {
            serde_json::json!({})
        }
        if self.operation_running {
            return;
        }
        match serde_json::from_str::<Action>(&self.fields.operation.read(cx).value()) {
            Ok(action) => {
                self.operation_running = true;
                self.operation_result = None;
                let request = match action {
                    Action::Export { artifact, output } => Request::ExportArtifact {
                        digest: artifact,
                        output,
                    },
                    Action::Run(input) => Request::RunProviderOperation {
                        provider: self.catalog_provider.clone(),
                        model: input.model,
                        operation: input.operation,
                        options: input.options,
                        input: input.input,
                        output: input.output,
                    },
                };
                self.send(request, Reply::ProviderOperation);
            }
            Err(error) => self.operation_result = Some(error.to_string()),
        }
        cx.notify();
    }
}
