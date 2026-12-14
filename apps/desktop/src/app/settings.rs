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

    pub(crate) fn choose_model(&mut self, model: String, cx: &mut Context<Self>) {
        if self.submitting || self.transcript.activity.active {
            return;
        }
        if let Some(mut configuration) = self.selected_config().cloned() {
            if configuration.provider != self.catalog_provider {
                configuration.provider.clone_from(&self.catalog_provider);
                configuration.tokens = TokenLimits::default();
                configuration.reasoning = ReasoningSetting::Auto;
            }
            set_model(
                &mut configuration.model,
                &mut configuration.tokens,
                &mut configuration.reasoning,
                model,
            );
            self.persist_configuration(configuration);
        } else {
            if self.provider != self.catalog_provider {
                self.provider.clone_from(&self.catalog_provider);
                self.new_tokens = TokenLimits::default();
                self.new_reasoning = ReasoningSetting::Auto;
            }
            set_model(
                &mut self.model,
                &mut self.new_tokens,
                &mut self.new_reasoning,
                model,
            );
            self.model_picker_open = false;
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
                .reasoning_models
                .get(model)
                .is_some_and(|capability| capability.allows(setting))
        {
            return;
        }
        if let Some(mut configuration) = self.selected_config().cloned() {
            configuration.reasoning = setting;
            self.persist_configuration(configuration);
        } else if self.selected.is_none() {
            self.new_reasoning = setting;
        }
        cx.notify();
    }

    pub(crate) fn permissions(&self) -> Option<Permissions> {
        if let Some(config) = self.selected_config() {
            if !config.allow_write {
                return None;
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
        if self.submitting || self.transcript.activity.active || self.workspace.is_empty() {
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
            self.populate_token_limits(window, cx);
            if !self.models_loading {
                self.refresh_provider_catalog();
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
        let key = zeroize::Zeroizing::new(self.fields.key.read(cx).text.clone());
        match optimal_providers::credentials::store_provider(&self.catalog_provider, &key) {
            Ok(()) => {
                self.fields
                    .key
                    .update(cx, |field, cx| field.set(String::new(), cx));
                self.notice = Some("API key saved in Windows Credential Manager.".into());
                self.refresh_provider_catalog();
            }
            Err(error) => self.notice = Some(error.to_string()),
        }
        cx.notify();
    }

    pub(crate) fn use_catalog(&mut self, provider: String) {
        self.provider_picker_open = false;
        if self.catalog_provider != provider {
            self.catalog_provider = provider;
            self.models.clear();
            self.reasoning_models.clear();
            self.context_windows.clear();
            self.credential.clear();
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
            Reply::Settings(provider),
        );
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
