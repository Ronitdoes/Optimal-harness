use super::*;

impl Team {
    fn allowed(&self, call: &ValidatedCall) -> bool {
        #[cfg(feature = "workspace")]
        if matches!(
            call.name(),
            extensions::SKILL | extensions::LIST | extensions::CALL
        ) {
            return self.parent.is_none()
                && !self.cancel.is_cancelled()
                && self.definitions.iter().any(|tool| tool.name == call.name());
        }
        if optimal_core::browser::is_browser(call.name()) {
            #[cfg(feature = "workspace")]
            return self.parent.is_none() && self.browser.is_some() && !self.cancel.is_cancelled();
            #[cfg(not(feature = "workspace"))]
            return false;
        }
        self.parent.is_none()
            || (child_allowed(self.settings.profile, call.name()) && !call.targets_dotenv())
    }

    fn shared_workspace(&self) -> bool {
        self.parent.is_some() || self.mailbox.initialized()
    }

    fn tool_decision<'a>(&'a self, call: &'a ValidatedCall) -> BoxFuture<'a, Decision> {
        if !self.allowed(call) {
            return Box::pin(async { Decision::Deny });
        }
        #[cfg(feature = "workspace")]
        if matches!(
            call.name(),
            extensions::SKILL | extensions::LIST | extensions::CALL
        ) {
            return Box::pin(async { Decision::Allow });
        }
        if call.name() == TOOL || optimal_core::browser::is_browser(call.name()) {
            return Box::pin(async { Decision::Allow });
        }
        self.shared.tools.authorize(call)
    }
}

impl ToolPolicy for Team {
    fn unoffered_tool(&self, name: &str) -> ToolError {
        self.shared.tools.unoffered_tool(name)
    }

    fn authorize<'a>(&'a self, call: &'a ValidatedCall) -> BoxFuture<'a, Decision> {
        #[cfg(feature = "workspace")]
        if self.extensions.has_desktop_control() && !call.is_computer_use() {
            return Box::pin(async move {
                if !self.extensions.computer.close().await {
                    return Decision::Deny;
                }
                self.tool_decision(call).await
            });
        }
        self.tool_decision(call)
    }

    fn approval_scope(&self) -> Value {
        let mut scope = self.shared.tools.approval_scope();
        #[cfg(feature = "workspace")]
        self.extensions.bind_scope(&mut scope);
        #[cfg(feature = "workspace")]
        if let Some(browser) = &self.browser {
            scope["browser_automatic"] = json!(browser.is_automatic());
        }
        if self.parent.is_some() {
            scope["subagent"] = json!(self.path);
            scope["profile"] = json!(self.settings.profile);
        }
        scope
    }

    fn requires_approval(&self, call: &ValidatedCall) -> bool {
        #[cfg(feature = "workspace")]
        match call.name() {
            extensions::SKILL => return false,
            extensions::LIST | extensions::CALL => {
                return !(self.parent.is_none()
                    && call.is_computer_use()
                    && self.extensions.automatic_computer());
            }
            _ => {}
        }
        #[cfg(feature = "workspace")]
        if optimal_core::browser::is_browser(call.name()) {
            return self
                .browser
                .as_ref()
                .is_none_or(|browser| browser.requires_approval(call));
        }
        call.name() != TOOL
            && (self.shared.tools.requires_approval(call)
                || (self.settings.profile == Profile::Review
                    && !inspection(call.name())
                    && !call.name().starts_with("plan_scratch_")))
    }
}

impl ToolRegistry for Team {
    #[cfg(feature = "workspace")]
    fn validate_input(&self, call: &ValidatedCall, history: &[Message]) -> Result<(), ToolError> {
        self.extensions.validate(call, history)
    }

    #[cfg(feature = "workspace")]
    fn wait_for_control(&self) -> Option<BoxFuture<'_, ()>> {
        let browser = self.browser.as_ref()?;
        browser
            .is_manual()
            .then(|| Box::pin(browser.wait_for_control()) as BoxFuture<'_, ()>)
    }

    #[cfg(feature = "workspace")]
    fn observation_image(&self, call_id: &str) -> Option<String> {
        self.extensions
            .computer
            .image(call_id)
            .or_else(|| self.browser.as_ref()?.image(call_id))
    }

    fn definitions(&self) -> &[ToolDefinition] {
        &self.definitions
    }

    fn project_instructions(
        &self,
        task: &[Message],
    ) -> BoxFuture<'static, Vec<ProjectInstruction>> {
        self.shared.tools.project_instructions(task)
    }

    fn supports_parallel(&self, call: &ValidatedCall) -> bool {
        call.name() != TOOL
            && !optimal_core::browser::is_browser(call.name())
            && self.shared.tools.supports_parallel(call)
    }

    fn exclusive_path_key(&self, call: &ValidatedCall) -> Option<String> {
        self.shared.tools.exclusive_path_key(call)
    }

    fn mutation_path_keys(&self, call: &ValidatedCall) -> Vec<String> {
        self.shared.tools.mutation_path_keys(call)
    }

    fn subagent_reports(&self, wait: bool) -> Option<BoxFuture<'_, Vec<Message>>> {
        let mailbox = self.mailbox.get()?;
        Some(Box::pin(async move {
            mailbox
                .receive(wait, MAX_WORKERS)
                .await
                .iter()
                .map(subagent::output)
                .collect()
        }))
    }

    fn execute<'a>(
        &'a self,
        call: &'a ValidatedCall,
        cancel: &'a CancellationToken,
    ) -> BoxFuture<'a, ToolOutcome> {
        self.execute_with_output(call, cancel, None)
    }

    fn execute_with_output<'a>(
        &'a self,
        call: &'a ValidatedCall,
        cancel: &'a CancellationToken,
        on_output: Option<ToolOutputSink<'a>>,
    ) -> BoxFuture<'a, ToolOutcome> {
        if !self.allowed(call) {
            return Box::pin(async { ToolOutcome::Denied });
        }
        #[cfg(feature = "workspace")]
        if matches!(
            call.name(),
            extensions::SKILL | extensions::LIST | extensions::CALL
        ) {
            return Box::pin(async move {
                let _guard = if call.name() != extensions::SKILL {
                    Some(tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return ToolOutcome::Interrupted {result:None},
                        guard = self.shared.mutation.lock() => guard,
                    })
                } else {
                    None
                };
                self.extensions.execute(call, cancel).await
            });
        }
        #[cfg(feature = "workspace")]
        if optimal_core::browser::is_browser(call.name()) {
            let browser = self.browser.as_ref().expect("active browser grant");
            return Box::pin(browser.execute(call, cancel));
        }
        if call.name() == TOOL {
            return Box::pin(async move {
                let Ok(request) = subagent::parse(call) else {
                    return ToolOutcome::Denied;
                };
                match self.control(request, cancel).await {
                    Ok(result) => ToolOutcome::Success { result },
                    Err(_) if cancel.is_cancelled() || self.cancel.is_cancelled() => {
                        ToolOutcome::Interrupted { result: None }
                    }
                    Err(_) => ToolOutcome::Failed {
                        message: "Could not update subagent state. Check status before retrying."
                            .into(),
                        code: None,
                    },
                }
            });
        }
        if !self.shared_workspace() || inspection(call.name()) {
            return self
                .shared
                .tools
                .execute_with_output(call, cancel, on_output);
        }
        Box::pin(async move {
            let _guard = tokio::select! {
                biased;
                _ = cancel.cancelled() => return ToolOutcome::Interrupted {result:None},
                guard = self.shared.mutation.lock() => guard,
            };
            self.shared
                .tools
                .execute_with_output(call, cancel, on_output)
                .await
        })
    }

    fn execute_batch_edits<'a>(
        &'a self,
        calls: &'a [ValidatedCall],
        cancel: &'a CancellationToken,
    ) -> Option<BoxFuture<'a, Vec<ToolOutcome>>> {
        if calls.iter().any(|call| !self.allowed(call)) {
            return None;
        }
        let future = self.shared.tools.execute_batch_edits(calls, cancel)?;
        if !self.shared_workspace() {
            return Some(future);
        }
        Some(Box::pin(async move {
            let _guard = tokio::select! {
                biased;
                _ = cancel.cancelled() => return vec![ToolOutcome::Interrupted {result:None};calls.len()],
                guard = self.shared.mutation.lock() => guard,
            };
            future.await
        }))
    }

    fn stop_subagents(&self) -> Option<BoxFuture<'_, ()>> {
        if self.workers.is_empty() {
            return None;
        }
        Some(Box::pin(async move {
            self.cancel.cancel();
            self.workers.close();
            self.workers.wait().await;
        }))
    }

    fn finish_run(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            #[cfg(feature = "workspace")]
            self.extensions.computer.close().await;
            #[cfg(feature = "workspace")]
            if let Some(browser) = &self.browser {
                browser.finish().await;
            }
            if let Some(stop) = self.stop_subagents() {
                stop.await;
            }
            if self.parent.is_none() {
                self.shared.tools.finish_run().await;
            }
        })
    }

    fn awaits_cancellation(&self) -> bool {
        true
    }
}

impl Drop for Team {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}
