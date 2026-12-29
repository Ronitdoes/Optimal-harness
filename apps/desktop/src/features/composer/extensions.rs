use super::*;
use optimal_runtime::service::extensions::{self, Entry};

pub(crate) struct ExtensionPicker {
    skills: bool,
    workspace: String,
    entries: Vec<Entry>,
    query: String,
    selected: usize,
    status: String,
    loading: bool,
}

impl ExtensionPicker {
    fn matches(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(|entry| {
            self.query.is_empty()
                || entry.name.to_lowercase().contains(&self.query)
                || entry.detail.to_lowercase().contains(&self.query)
        })
    }
}

impl Desktop {
    pub(super) fn open_extensions(
        &mut self,
        skills: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let profile = self.connection.0.directory.clone();
        let workspace = self.workspace.clone();
        self.set_draft(
            if skills {
                "/skills ".into()
            } else {
                "/mcp ".into()
            },
            window,
            cx,
        );
        self.slash_selection = None;
        self.extension_picker = Some(ExtensionPicker {
            skills,
            workspace: workspace.clone(),
            entries: Vec::new(),
            query: String::new(),
            selected: 0,
            status: "Loading…".into(),
            loading: true,
        });
        let lookup = cx.background_executor().spawn(async move {
            let (entries, warnings) = extensions::inspect(&profile, Path::new(&workspace), skills);
            let status = if !warnings.is_empty() {
                warnings.join(" ")
            } else if skills && entries.is_empty() {
                "Add .optimal/skills/<name>/SKILL.md to this project or skills/<name>/SKILL.md to your profile.".into()
            } else if !skills && entries.is_empty() {
                format!("Add servers to {}", extensions::display_path(&profile.join("mcp.json")))
            } else if skills {
                "Select a skill to mention it in your prompt.".into()
            } else {
                "Select a server to draft a request. Discovery requires approval and shell access.".into()
            };
            (workspace, entries, status)
        });
        cx.spawn(async move |this, cx| {
            let (workspace, entries, status) = lookup.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(picker) = &mut this.extension_picker
                    && picker.skills == skills
                    && picker.workspace == workspace
                {
                    picker.entries = entries;
                    picker.loading = false;
                    picker.status = status;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn filter_extensions(&mut self, text: &str) {
        let Some(picker) = &mut self.extension_picker else {
            return;
        };
        let prefix = if picker.skills { "/skills " } else { "/mcp " };
        if let Some(query) = text.strip_prefix(prefix)
            && picker.workspace == self.workspace
        {
            picker.query = query.trim().to_lowercase();
            picker.selected = 0;
        } else {
            self.extension_picker = None;
        }
    }

    pub(super) fn navigate_extensions(
        &mut self,
        key: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if key.modifiers.number_of_modifiers() != 0
            || !self
                .fields
                .prompt
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
        {
            return false;
        }
        let Some(picker) = &mut self.extension_picker else {
            return false;
        };
        let count = picker.matches().count().max(1);
        match key.key.as_str() {
            "up" => picker.selected = (picker.selected + count - 1) % count,
            "down" => picker.selected = (picker.selected + 1) % count,
            "tab" => self.accept_extension(window, cx),
            "escape" => {
                self.extension_picker = None;
                self.set_draft(String::new(), window, cx);
            }
            _ => return false,
        }
        cx.stop_propagation();
        cx.notify();
        true
    }

    pub(super) fn accept_extension(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(picker) = &self.extension_picker else {
            return;
        };
        let Some(entry) = picker.matches().nth(picker.selected) else {
            return;
        };
        if picker.workspace != self.workspace {
            self.extension_picker = None;
            return;
        }
        let project_allows_commands = !self.workspace.is_empty()
            && matches!(
                self.permissions(),
                Some(Permissions::ShellOn | Permissions::FullControl)
            );
        if picker.skills
            && entry.name == "computer-use"
            && (self.plan_mode || (!self.workspace.is_empty() && !project_allows_commands))
        {
            self.notice = Some("Computer use is available outside Plan mode. In a project, choose Ask before edits and commands or Full control.".into());
            cx.notify();
            return;
        }
        if entry.requires_mcp && (self.plan_mode || !project_allows_commands) {
            self.notice =
                Some("MCP requires a project with commands enabled outside Plan mode.".into());
            cx.notify();
            return;
        }
        let prompt = if picker.skills {
            format!("Use the `{}` skill to ", entry.name)
        } else {
            format!("Use the `{}` MCP server to ", entry.name)
        };
        self.extension_picker = None;
        self.set_draft(prompt, window, cx);
        cx.notify();
    }

    pub(super) fn extension_menu(&self, picker: &ExtensionPicker, cx: &mut Context<Self>) -> Div {
        let total = picker.matches().count();
        let first = picker.selected.saturating_sub(4);
        let label = if picker.skills {
            "Skills"
        } else {
            "MCP servers"
        };
        let status = if !picker.loading && total == 0 && !picker.entries.is_empty() {
            "No matches. Try a different search.".into()
        } else {
            picker.status.clone()
        };
        div()
            .absolute()
            .bottom(relative(1.))
            .left_2()
            .w(px(412.))
            .max_w(relative(1.))
            .mb_1()
            .p_1()
            .rounded(px(10.))
            .border_1()
            .border_color(rgba(LINE))
            .bg(rgba(CARD))
            .shadow_md()
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .child(muted(format!("{label} · {total}")).px_2().py_1())
            .children(
                picker
                    .matches()
                    .enumerate()
                    .skip(first)
                    .take(5)
                    .map(|(index, entry)| {
                        let name = entry.name.clone();
                        let tooltip = format!("{}\n{}", entry.detail, entry.source);
                        row_button(("extension", index), name.clone())
                            .tab_stop(false)
                            .selected(index == picker.selected)
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(div().flex_none().child(name))
                                    .child(muted(entry.detail.clone()).truncate()),
                            )
                            .tooltip(tooltip)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if let Some(menu) = &mut this.extension_picker {
                                    menu.selected = index;
                                }
                                this.accept_extension(window, cx);
                            }))
                    }),
            )
            .child(muted(status).px_2().py_1().max_h(px(66.)).overflow_hidden())
    }
}
