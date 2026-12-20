use super::*;
impl Desktop {
    pub(crate) fn focus_prompt(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.fields
            .prompt
            .read(cx)
            .focus_handle(cx)
            .focus(window, cx);
    }

    pub(crate) fn scroll_to_bottom(&mut self, cx: &mut Context<Self>) {
        self.transcript_wheel.cancel();
        if self.history_has_newer() {
            self.request_latest();
            cx.notify();
            return;
        }
        self.list.set_follow_mode(FollowMode::Tail);
        cx.notify();
    }

    pub(crate) fn copy_prompt(&mut self, id: i64, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text));
        self.copied_prompt = Some(id);
        cx.notify();
        let timer = cx.background_executor().timer(Duration::from_millis(1500));
        cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |this, cx| {
                if this.copied_prompt == Some(id) {
                    this.copied_prompt = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn open_sidebar_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.sessions_open {
            self.toggle_sessions(window, cx);
        }
        self.sidebar_search_open = true;
        self.fields
            .chat_search
            .read(cx)
            .focus_handle(cx)
            .focus(window, cx);
        cx.notify();
    }

    pub(crate) fn close_sidebar_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar_search_open = false;
        self.fields
            .chat_search
            .update(cx, |input, cx| input.set_value(String::new(), window, cx));
        self.focus_prompt(window, cx);
        cx.notify();
    }

    pub(crate) fn toggle_pane(&mut self, pane: RightPane, cx: &mut Context<Self>) {
        let already_open = !self.model_picker_open && self.right_pane == pane;
        self.model_picker_open = false;
        self.composer_model_popover_open = false;
        self.right_pane = if already_open { RightPane::None } else { pane };
        if self.right_pane == RightPane::Files {
            if self.selected.is_none() && !self.submitting && !self.workspace.is_empty() {
                self.create_session(self.workspace.clone(), false, cx);
            } else {
                self.load_workspace_root();
            }
        }
        cx.notify();
    }

    pub(crate) fn resolve(&self, id: i64, decision: Decision) {
        if let Some(key) = self.selected.clone() {
            self.send(Request::Resolve { id, decision }, Reply::Resolve(key));
        }
    }
}
