use super::*;

#[cfg(unix)]
const PROJECT: &str = "Approval project";

#[cfg(unix)]
pub(super) fn create_test_project(profile: &std::path::Path) -> Result<String> {
    use std::os::unix::fs::DirBuilderExt;
    // A prepare run must never attach to an existing user profile.
    std::fs::DirBuilder::new().mode(0o700).create(profile)?;
    let project = profile.canonicalize()?.join(PROJECT);
    std::fs::DirBuilder::new().mode(0o700).create(&project)?;
    project
        .into_os_string()
        .into_string()
        .map_err(|_| anyhow::anyhow!("Use a Unicode test path"))
}

impl Desktop {
    #[cfg(unix)]
    pub(crate) fn smoke_approval(&self) -> Option<i64> {
        let key = self.selected.as_ref()?;
        let config = self.selected_config()?;
        let (id, approval) = self.transcript.pending.first_key_value()?;
        let op = &approval.operation;
        let project = self.connection.0.directory.join(PROJECT);
        (key.session == "desktop-approvals"
            && key.branch == "main"
            && self.transcript.synced()
            && self.transcript.pending.len() == 1
            && config.model == "optimal/demo"
            && !config.allow_shell
            && !config.full_control
            && config.allow_write
            && std::path::Path::new(&config.workspace) == project
            && op.id() == "demo-write"
            && op.name() == "write_file"
            && op.arguments().len() == 2
            && op
                .arguments()
                .get("path")
                .is_some_and(|p| p == "optimal-demo.txt")
            && op
                .arguments()
                .get("content")
                .is_some_and(|s| s == "Written by the Optimal offline fixture.\n"))
        .then_some(*id)
    }

    #[cfg(unix)]
    pub(crate) fn smoke_edit_committed(&self) -> bool {
        !self.transcript.activity.active
            && self.transcript.pending.is_empty()
            && self
                .transcript
                .latest_run_summary
                .as_ref()
                .is_some_and(|summary| {
                    summary.files.len() == 1
                        && summary.files[0].path == "optimal-demo.txt"
                        && summary.total_added == 1
                        && summary.total_removed == 0
                        && !summary.diff_artifact.is_empty()
                })
    }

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
