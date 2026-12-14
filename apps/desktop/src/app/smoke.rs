use super::*;
impl Desktop {
    pub(crate) fn submit_smoke_prompt(
        &mut self,
        text: &str,
        enter_followup: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_draft(text.into(), window, cx);
        self.submit(window, cx);
        self.flush_transcript_list();
        if !self.fields.prompt.read(cx).value().is_empty()
            || self.pending_prompt.as_ref().is_none_or(|(id, pending, _)| {
                pending.text != text
                    || self
                        .local_prompts
                        .last()
                        .is_none_or(|prompt| prompt.id != *id)
                    || self.list.item_count() <= self.conversation_rows.len()
            })
        {
            cx.quit();
        } else if enter_followup {
            self.set_draft(SMOKE_DRAFT.into(), window, cx);
        }
    }

    pub(crate) fn configure_smoke(&self, session: &str, workspace: String) {
        let key = SessionKey {
            session: session.into(),
            branch: "main".into(),
        };
        let configuration = SessionConfig {
            tokens: Default::default(),
            reasoning: Default::default(),
            allow_write: !workspace.is_empty(),
            workspace,
            model: "optimal/demo".into(),
            provider: optimal_providers::default_provider(),
            allow_shell: false,
            full_control: false,
            protected: Vec::new(),
        };
        self.send(
            Request::Configure {
                session: key.session.clone(),
                configuration: configuration.clone(),
            },
            Reply::Configure(key, configuration, false),
        );
    }
}
