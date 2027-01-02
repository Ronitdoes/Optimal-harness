use super::*;
impl Desktop {
    pub(crate) fn shortcuts(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mods = event.keystroke.modifiers;
        let control = mods.control || mods.platform;
        if event.keystroke.key != "escape" || mods.number_of_modifiers() != 0 {
            self.stop_keys = Default::default();
        }
        match (event.keystroke.key.as_str(), control) {
            ("tab", true) if mods.control && !mods.alt && !mods.platform => {
                self.cycle_session_tab(!mods.shift, window, cx)
            }
            ("tab", false) if mods.shift => window.focus_prev(cx),
            ("tab", false) => window.focus_next(cx),
            ("escape", _) => {
                if self.dismiss_automations_modal(cx) {
                } else if self.subagent_popover_open {
                    self.subagent_popover_open = false;
                    cx.notify();
                } else if self.subagent_view.is_some() {
                    self.close_subagent_view(window, cx);
                } else if self.sidebar_search_open
                    && self
                        .fields
                        .chat_search
                        .read(cx)
                        .focus_handle(cx)
                        .is_focused(window)
                {
                    self.close_sidebar_search(window, cx);
                } else if (self.transcript.activity.active || cx.has_global::<ActiveControl>())
                    && mods.number_of_modifiers() == 0
                    && !event.is_held
                    && self.stop_keys.press(std::time::Instant::now())
                {
                    if let Some(control) = cx.try_global::<ActiveControl>() {
                        control.0.cancel();
                    } else {
                        self.stop();
                    }
                }
            }
            ("f", true) => self.open_sidebar_search(window, cx),
            ("l", true) => self.reveal_prompt(window, cx),
            ("k", true) => self.toggle_composer_model_picker(cx),
            ("n", true) => self.new_session(window, cx),
            ("b", true) => self.toggle_sessions(window, cx),
            ("`" | "quoteleft", true) => self.toggle_terminal(window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    pub(crate) fn toggle_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.terminal_open = !self.terminal_open;
        if self.terminal_open {
            let cwd = if self.workspace.is_empty() {
                std::env::current_dir().unwrap_or_default()
            } else {
                std::path::PathBuf::from(&self.workspace)
            };
            let terminal = if let Some(existing) = &self.terminal {
                let entity = existing.clone();
                entity.update(cx, |pane, _| pane.sync_workspace(&cwd));
                entity
            } else {
                let created = cx.new(|cx| crate::app::terminal::TerminalPane::new(cwd, window, cx));
                cx.subscribe(
                    &created,
                    |this, _, _: &crate::app::terminal::CloseTerminal, cx| {
                        this.terminal_open = false;
                        cx.notify();
                    },
                )
                .detach();
                self.terminal = Some(created.clone());
                created
            };
            terminal.update(cx, |pane, cx| pane.focus(window, cx));
        } else {
            self.focus_prompt(window, cx);
        }
        cx.notify();
    }

    pub(crate) fn toggle_sessions(&mut self, window: &Window, cx: &mut Context<Self>) {
        let layout = self.layout_for(window, cx);
        if layout.compact && layout.right.is_some() {
            self.model_picker_open = false;
            self.composer_model_popover_open = false;
            self.right_pane = RightPane::None;
            self.sessions_open = true;
        } else {
            self.sessions_open = !self.sessions_open;
        }
        cx.notify();
    }

    pub(crate) fn reveal_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.automations.open {
            self.close_automations();
            cx.notify();
        }
        if !self.layout_for(window, cx).show_conversation() {
            self.browser_hidden = true;
            self.files.close_preview();
            self.close_run_diff_preview();
            self.close_plan_preview();
            self.close_context_view();
            cx.notify();
        }
        self.focus_prompt(window, cx);
    }
}
