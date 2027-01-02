use super::*;
use crate::app::Start;

#[derive(Clone, Copy)]
pub(super) enum Picker {
    Project,
}

impl Picker {
    fn id(self) -> &'static str {
        match self {
            Self::Project => "composer-projects",
        }
    }

    fn search_label(self) -> &'static str {
        match self {
            Self::Project => "Search projects",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SlashCommand {
    Compact,
    Connect,
    Models,
    Plan,
    Browser,
    Skills,
    Mcp,
}

impl SlashCommand {
    const ALL: [Self; 7] = [
        Self::Connect,
        Self::Compact,
        Self::Models,
        Self::Plan,
        Self::Browser,
        Self::Skills,
        Self::Mcp,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Connect => "/connect",
            Self::Compact => "/compact",
            Self::Models => "/models",
            Self::Plan => "/plan",
            Self::Browser => "/browser",
            Self::Skills => "/skills",
            Self::Mcp => "/mcp",
        }
    }

    fn description(self, plan_mode: bool) -> &'static str {
        match self {
            Self::Connect => "Connect a provider",
            Self::Compact => "Summarize earlier conversation history",
            Self::Models => "Browse and select models",
            Self::Plan if plan_mode => "Exit Plan mode",
            Self::Plan => "Enter read-only Plan mode",
            Self::Browser => "Open the embedded browser",
            Self::Skills => "Choose a built-in, project or profile skill",
            Self::Mcp => "Browse configured MCP servers",
        }
    }

    fn matching_token(token: &str, allow_mode_only: bool) -> impl Iterator<Item = Self> + '_ {
        Self::ALL.into_iter().filter(move |command| {
            (allow_mode_only || *command == Self::Plan)
                && token.starts_with('/')
                && (command.name().starts_with(token)
                    || command.name() == token.trim_end_matches([' ', '\t']))
        })
    }

    fn active_query(text: &str, cursor: usize) -> Option<(usize, &str, bool)> {
        let prefix = text.get(..cursor)?;
        if prefix.starts_with('/')
            && text[cursor..].trim().is_empty()
            && !prefix
                .trim_end_matches([' ', '\t'])
                .contains(char::is_whitespace)
        {
            return Self::matching_token(prefix, true)
                .next()
                .map(|_| (0, prefix, true));
        }
        let start = prefix.rfind(char::is_whitespace).map_or(0, |ws| {
            ws + prefix[ws..].chars().next().map_or(1, char::len_utf8)
        });
        let token = &prefix[start..];
        let at_start = start == 0 && text[cursor..].trim().is_empty();
        Self::matching_token(token, at_start)
            .next()
            .map(|_| (start, token, at_start))
    }

    pub(super) fn matching(text: &str, cursor: usize) -> impl Iterator<Item = Self> + '_ {
        let (token, at_start) = Self::active_query(text, cursor)
            .map(|(_, token, at_start)| (token, at_start))
            .unwrap_or(("", false));
        Self::matching_token(token, at_start)
    }
}

pub(super) struct PermissionOption {
    pub(super) mode: Permissions,
    pub(super) title: &'static str,
    detail: &'static str,
    icon_path: &'static str,
    warning: bool,
}

const PERMISSION_WARN: u32 = 0xea7c38;

pub(super) const PERMISSION_OPTIONS: &[PermissionOption] = &[
    PermissionOption {
        mode: Permissions::ReadOnly,
        title: "Read only",
        detail: "Browse, search and inspect Git changes. File edits are off.",
        icon_path: SHIELD,
        warning: false,
    },
    PermissionOption {
        mode: Permissions::ShellOff,
        title: "Ask before edits",
        detail: "Approve each creation, change or deletion. Shell commands stay off.",
        icon_path: "icons/hand.svg",
        warning: false,
    },
    PermissionOption {
        mode: Permissions::ShellOn,
        title: "Ask before edits and commands",
        detail: "Approve each edit or command. Commands can change files outside the project and cannot be undone.",
        icon_path: TERMINAL,
        warning: true,
    },
    PermissionOption {
        mode: Permissions::FullControl,
        title: "Full control",
        detail: "Allow edits, commands, managed browser navigation and built-in Computer Use without asking. Actions can affect other apps, sites and files.",
        icon_path: "icons/shield-alert.svg",
        warning: true,
    },
];

const CHAT_PERMISSIONS: &[PermissionOption] = &[
    PermissionOption {
        mode: Permissions::ShellOn,
        title: "Ask before computer use",
        detail: "Review each request to open, inspect or control a desktop app.",
        icon_path: SHIELD,
        warning: false,
    },
    PermissionOption {
        mode: Permissions::FullControl,
        title: "Full control",
        detail: "Let Optimal browse the web and open, inspect or control desktop apps without asking. Press Esc three times to stop Computer Use.",
        icon_path: "icons/shield-alert.svg",
        warning: true,
    },
];

impl Desktop {
    pub(super) fn slash_cursor(&self, text: &str, cx: &Context<Self>) -> usize {
        self.fields
            .prompt
            .read(cx)
            .selected_range()
            .start
            .min(text.len())
    }

    pub(crate) fn prompt_changed(&mut self, text: &str, cx: &mut Context<Self>) {
        if self.prompt_history_applied_text.as_deref() != Some(text) {
            self.prompt_history_index = None;
            self.prompt_history_draft = None;
            self.prompt_history_applied_text = None;
        }
        self.filter_extensions(text);
        self.draft_has_text = !text.trim().is_empty();
        if !text.is_empty() {
            self.clear_suggestion_without_window(cx);
        }
        if !self.inline_file_tags.is_empty() {
            let present: std::collections::HashSet<String> = self
                .fields
                .prompt
                .read(cx)
                .tokens()
                .iter()
                .map(|span| span.token().id().to_string())
                .collect();
            let removed: Vec<String> = self
                .inline_file_tags
                .iter()
                .filter(|name| !present.contains(*name))
                .cloned()
                .collect();
            for name in removed {
                self.inline_file_tags.remove(&name);
                self.attachments.retain(|attachment| {
                    !matches!(
                        &attachment.content,
                        optimal_runtime::protocol::desktop::AttachmentContent::Text(_)
                    ) || attachment.name != name
                });
            }
        }
        let cursor = self.slash_cursor(text, cx);
        self.slash_selection = if self.extension_picker.is_none() {
            SlashCommand::matching(text, cursor).next().map(|_| 0)
        } else {
            None
        };
        self.attachment_menu_dismissed = false;
        self.at_selection = 0;
        if self.active_at_query(text, cx).is_some() {
            self.ensure_workspace_files(cx);
        }
        cx.notify();
    }

    pub(crate) fn navigate_slash_menu(
        &mut self,
        key: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.navigate_extensions(key, window, cx) {
            return true;
        }
        if key.modifiers.number_of_modifiers() == 0 && self.attachment_menu_open(window, cx) {
            let text = self.fields.prompt.read(cx).value().to_string();
            let count = self.at_menu_count(&text, cx);
            if count > 0 {
                match key.key.as_str() {
                    "up" => {
                        self.at_selection = (self.at_selection + count - 1) % count;
                        cx.stop_propagation();
                        cx.notify();
                        return true;
                    }
                    "down" => {
                        self.at_selection = (self.at_selection + 1) % count;
                        cx.stop_propagation();
                        cx.notify();
                        return true;
                    }
                    "tab" => {
                        if self.accept_selected_at_item(window, cx) {
                            cx.stop_propagation();
                            return true;
                        }
                        return true;
                    }
                    "escape" => {
                        self.attachment_menu_dismissed = true;
                        cx.stop_propagation();
                        cx.notify();
                        return true;
                    }
                    _ => {}
                }
            }
        }
        let Some(selected) = self.slash_selection else {
            return false;
        };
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
        let text = self.fields.prompt.read(cx).value().to_string();
        let cursor = self.slash_cursor(&text, cx);
        let count = SlashCommand::matching(&text, cursor).count();
        if count == 0 {
            return false;
        }
        if key.key == "tab"
            && let Some(command) = SlashCommand::matching(&text, cursor).nth(selected)
        {
            if self.complete_slash_command(command, &text, cursor, window, cx) {
                cx.stop_propagation();
            }
            return true;
        }
        self.slash_selection = match key.key.as_str() {
            "up" => Some((selected + count - 1) % count),
            "down" => Some((selected + 1) % count),
            "escape" => None,
            _ => return false,
        };
        cx.stop_propagation();
        cx.notify();
        true
    }

    fn complete_slash_command(
        &mut self,
        command: SlashCommand,
        text: &str,
        cursor: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((start, token, standalone)) = SlashCommand::active_query(text, cursor) else {
            return false;
        };
        if standalone {
            self.run_slash_command(command, window, cx);
            return true;
        }
        if self.prompt_locked() || self.transcript.activity.active {
            self.notice = Some("Finish or stop the active run before changing Plan mode.".into());
            cx.notify();
            return true;
        }
        let suffix = &text[cursor..];
        let token_tail = suffix.split_whitespace().next().unwrap_or_default();
        let end = if !suffix.starts_with(char::is_whitespace)
            && command.name().strip_prefix(token) == Some(token_tail)
        {
            cursor + token_tail.len()
        } else {
            cursor
        };
        let updated = format!("{}{}", &text[..start], &text[end..]);
        let next_cursor = start;
        self.plan_mode = true;
        self.set_draft_with_cursor(updated, next_cursor, window, cx);
        self.slash_selection = None;
        cx.notify();
        true
    }

    pub(crate) fn submit_slash_command(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.extension_picker.is_some() {
            self.accept_extension(window, cx);
            return true;
        }
        let cursor = self.slash_cursor(text, cx);
        let selected = if self
            .fields
            .prompt
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
        {
            self.slash_selection
        } else {
            None
        };
        if let Some(index) = selected
            && let Some(command) = SlashCommand::matching(text, cursor).nth(index)
        {
            return self.complete_slash_command(command, text, cursor, window, cx);
        }
        if let Some(command) =
            SlashCommand::matching(text, cursor).find(|command| command.name() == text.trim())
        {
            self.run_slash_command(command, window, cx);
            return true;
        }
        false
    }

    fn run_slash_command(
        &mut self,
        command: SlashCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if command == SlashCommand::Compact {
            if self.prompt_locked()
                || self.transcript.activity.active
                || self.pending_tab.is_some()
                || !self.attachments.is_empty()
            {
                self.notice = Some(
                    "Compact an idle conversation without attachments or a shared tab.".into(),
                );
            } else if let Some(key) = self.selected.clone() {
                self.set_draft(String::new(), window, cx);
                self.notice = None;
                self.submitting = true;
                self.send(
                    Request::Start {
                        key: key.clone(),
                        input: Start::Compact,
                    },
                    Reply::Prompt(key),
                );
            } else {
                self.notice = Some("Open a conversation to compact its history.".into());
            }
            cx.notify();
            return;
        }
        if matches!(command, SlashCommand::Skills | SlashCommand::Mcp) {
            self.open_extensions(command == SlashCommand::Skills, window, cx);
            return;
        }
        if command == SlashCommand::Browser {
            if self.prompt_locked() || self.transcript.activity.active || self.plan_mode {
                self.notice =
                    Some("Start a new prompt outside Plan mode to use the browser.".into());
            } else {
                self.set_draft("/browser ".into(), window, cx);
                self.slash_selection = None;
                self.notice =
                    Some("Describe the browser task. Each new site needs your approval.".into());
            }
            cx.notify();
            return;
        }
        if command == SlashCommand::Plan && !self.toggle_plan_mode(cx) {
            return;
        }
        self.set_draft(String::new(), window, cx);
        self.notice = None;
        if command != SlashCommand::Plan {
            if command == SlashCommand::Connect {
                self.provider_picker_open = true;
                if !self.model_picker_open {
                    self.toggle_model_picker(window, cx);
                }
                self.fields
                    .provider_search
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.model_picker_focus =
                    Some(self.fields.provider_search.read(cx).focus_handle(cx));
            } else {
                self.model_picker_open = false;
                self.composer_model_popover_open = true;
                self.composer_model_highlight = 0;
                self.fields
                    .composer_models
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.send(Request::ConfiguredProviders, Reply::ConfiguredProviders);
                self.ensure_picker_catalogs();
            }
        }
        cx.notify();
    }

    pub(super) fn toggle_plan_mode(&mut self, cx: &mut Context<Self>) -> bool {
        if self.prompt_locked() || self.transcript.activity.active {
            self.notice = Some("Finish or stop the active run before changing Plan mode.".into());
            cx.notify();
            return false;
        }
        self.plan_mode = !self.plan_mode;
        cx.notify();
        true
    }

    pub(super) fn slash_menu(&self, selected: usize, text: &str, cx: &mut Context<Self>) -> Div {
        let cursor = self.slash_cursor(text, cx);
        let standalone =
            SlashCommand::active_query(text, cursor).is_some_and(|(_, _, standalone)| standalone);
        let text_owned = text.to_owned();
        div()
            .absolute()
            .bottom(relative(1.))
            .left_2()
            .max_w(relative(1.))
            .w(px(325.))
            .mb_1()
            .p_1()
            .rounded(px(10.))
            .border_1()
            .border_color(rgba(LINE))
            .bg(rgba(CARD))
            .shadow_md()
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .children(
                SlashCommand::matching(text, cursor)
                    .enumerate()
                    .map(|(index, command)| {
                        let draft = text_owned.clone();
                        row_button(command.name(), command.description(self.plan_mode))
                            .tab_stop(false)
                            .selected(index == selected)
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(div().w(px(81.)).flex_none().child(command.name()))
                                    .child(
                                        muted(if !standalone && command == SlashCommand::Plan {
                                            "Enter read-only Plan mode"
                                        } else {
                                            command.description(self.plan_mode)
                                        })
                                        .truncate(),
                                    ),
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let cursor = this.slash_cursor(&draft, cx);
                                this.complete_slash_command(command, &draft, cursor, window, cx);
                            }))
                    }),
            )
    }

    pub(super) fn branch_context(
        &self,
        key: &SessionKey,
        locked: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut indices: Vec<_> = self.projects.branch_indices(&key.session).collect();
        let branch = key.branch.clone();
        if indices.len() < 2 {
            return muted(branch).max_w(px(92.)).min_w_0().truncate();
        }
        indices.sort_unstable();
        let branches: Vec<_> = indices
            .into_iter()
            .map(|index| self.sessions[index].key.clone())
            .collect();
        let selected = key.clone();
        let view = cx.weak_entity();
        div().min_w_0().child(
            button("composer-branch", branch)
                .ghost()
                .small()
                .max_w(px(92.))
                .dropdown_caret(true)
                .disabled(locked)
                .accessibility_label("Session branch")
                .dropdown_menu_with_anchor(Anchor::BottomLeft, move |menu, _, _| {
                    branches
                        .iter()
                        .fold(menu.label("Branches"), |menu, branch| {
                            let view = view.clone();
                            let key = branch.clone();
                            menu.item(
                                PopupMenuItem::new(branch.branch.clone())
                                    .checked(*branch == selected)
                                    .on_click(move |_, window, app| {
                                        let _ = view.update(app, |this, cx| {
                                            if !this.submitting
                                                && this.selected.as_ref() != Some(&key)
                                            {
                                                this.select(key.clone(), window, cx);
                                                this.focus_prompt(window, cx);
                                                cx.notify();
                                            }
                                        });
                                    }),
                            )
                        })
                }),
        )
    }

    pub(super) fn search_picker(
        &self,
        picker: Picker,
        trigger: Button,
        cx: &mut Context<Self>,
    ) -> Popover {
        let search = self.fields.composer_projects.clone();
        let focus = search.read(cx).focus_handle(cx);
        let view = cx.weak_entity();
        let open_search = search.clone();
        let wheel = self.composer_projects_scroll.wheel.clone();
        Popover::new(picker.id())
            .anchor(Anchor::BottomLeft)
            .track_focus(&focus)
            .trigger(trigger)
            .on_open_change(move |open, window, app| {
                wheel.cancel();
                if *open {
                    open_search.update(app, |input, cx| input.set_value("", window, cx));
                }
            })
            .content(move |_, _, cx| {
                let Some(desktop) = view.upgrade() else {
                    return div();
                };
                let desktop = desktop.read(cx);
                let scroll = &desktop.composer_projects_scroll;
                let query = search.read(cx).value().trim().to_lowercase();
                let options = desktop.picker_options(picker, &query);
                let locked = desktop.submitting;
                div()
                    .w(px(280.))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        Input::new(&search)
                            .prefix(icon(SEARCH, 13.))
                            .small()
                            .text_size(px(UI_FONT_SIZE))
                            .aria_label(picker.search_label()),
                    )
                    .child(
                        scroll.vertical(
                            div()
                                .id(picker.id())
                                .max_h(px(192.))
                                .flex()
                                .flex_col()
                                .when(options.is_empty(), |list| {
                                    list.child(muted("No matches").p_2())
                                })
                                .children(options.into_iter().enumerate().map(
                                    |(index, (name, value, selected))| {
                                        let view = view.clone();
                                        row_button(("composer-choice", index), name.clone())
                                            .h(px(29.))
                                            .selected(selected)
                                            .disabled(locked)
                                            .tooltip(value.clone())
                                            .child(
                                                div()
                                                    .w_full()
                                                    .min_w_0()
                                                    .flex()
                                                    .items_center()
                                                    .gap_2()
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .truncate()
                                                            .child(name),
                                                    )
                                                    .when(selected, |row| {
                                                        row.child(icon("icons/check.svg", 13.))
                                                    }),
                                            )
                                            .on_click(cx.listener(move |popover, _, window, cx| {
                                                popover.dismiss(window, cx);
                                                let _ = view.update(cx, |this, cx| {
                                                    this.use_workspace(value.clone(), window, cx)
                                                });
                                            }))
                                    },
                                )),
                        ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .pt_1()
                            .border_t_1()
                            .border_color(rgba(LINE))
                            .child(
                                button("picker-extra", "Choose folder…")
                                    .ghost()
                                    .small()
                                    .on_click(cx.listener({
                                        let view = view.clone();
                                        move |popover, _, window, cx| {
                                            popover.dismiss(window, cx);
                                            let _ = view.update(cx, |this, cx| {
                                                this.pick_project(window, cx)
                                            });
                                        }
                                    })),
                            )
                            .child(
                                button("picker-no-project", "No workspace")
                                    .ghost()
                                    .small()
                                    .disabled(locked)
                                    .on_click(cx.listener({
                                        let view = view.clone();
                                        move |popover, _, window, cx| {
                                            popover.dismiss(window, cx);
                                            let _ = view.update(cx, |this, cx| {
                                                this.use_workspace(String::new(), window, cx)
                                            });
                                        }
                                    })),
                            ),
                    )
            })
    }

    fn picker_options(&self, picker: Picker, query: &str) -> Vec<(String, String, bool)> {
        match picker {
            Picker::Project => self
                .projects
                .workspaces()
                .filter(|path| path.to_lowercase().contains(query))
                .map(|path| {
                    let name = Path::new(path).file_name().map_or_else(
                        || path.to_owned(),
                        |name| name.to_string_lossy().into_owned(),
                    );
                    (name, path.to_owned(), path == self.workspace)
                })
                .collect(),
        }
    }

    fn use_workspace(&mut self, workspace: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.submitting || self.workspace == workspace {
            return;
        }
        if self.selected.is_some() {
            self.new_session_in(workspace, window, cx);
        } else {
            self.set_draft_workspace(workspace);
            self.focus_prompt(window, cx);
            cx.notify();
        }
    }

    pub(super) fn permission_picker(
        &self,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let selected = self.permissions();
        let options = if self.workspace.is_empty() {
            CHAT_PERMISSIONS
        } else {
            PERMISSION_OPTIONS
        };
        let name = options
            .iter()
            .find(|option| Some(option.mode) == selected)
            .map_or(options[0].title, |option| option.title);
        let view = cx.weak_entity();
        let trigger = if compact {
            icon_button("composer-permissions", SHIELD, name).small()
        } else {
            action_icon(button("composer-permissions", name).ghost(), SHIELD)
                .small()
                .dropdown_caret(true)
        };
        Popover::new("composer-permissions")
            .anchor(Anchor::BottomRight)
            .p_2()
            .rounded(px(14.))
            .bg(rgba(CARD))
            .border_1()
            .border_color(rgba(LINE))
            .trigger(trigger)
            .content(move |_, _, cx| {
                let Some(desktop) = view.upgrade() else {
                    return div();
                };
                let desktop = desktop.read(cx);
                let selected = desktop.permissions();
                let locked = desktop.submitting || desktop.transcript.activity.active;
                let status_hint = locked.then_some("Running");
                div()
                    .w(px(396.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .px(px(10.))
                            .pt(px(4.))
                            .pb(px(8.))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .text_color(rgb(MUTED))
                                    .child("How should Optimal actions be approved?"),
                            )
                            .when_some(status_hint, |header, hint| {
                                header.child(
                                    div().text_size(px(12.)).text_color(rgb(DIM)).child(hint),
                                )
                            }),
                    )
                    .children(options.iter().map(|option| {
                        let mode = option.mode;
                        let is_selected = selected == Some(mode);
                        let title_color = if option.warning {
                            PERMISSION_WARN
                        } else {
                            TEXT
                        };
                        let detail_color = if option.warning {
                            PERMISSION_WARN
                        } else {
                            MUTED
                        };
                        let icon_color = if option.warning {
                            PERMISSION_WARN
                        } else {
                            MUTED
                        };
                        let view = view.clone();
                        div()
                            .id(SharedString::from(format!(
                                "permission-option:{}",
                                option.title
                            )))
                            .w_full()
                            .rounded(px(10.))
                            .px(px(10.))
                            .py(px(8.))
                            .flex()
                            .items_center()
                            .gap(px(12.))
                            .when(locked, |row| row.opacity(0.45))
                            .when(!locked, |row| {
                                row.cursor_pointer().hover(|style| style.bg(rgba(HOVER)))
                            })
                            .when(is_selected, |row| row.bg(rgba(NAV_HOVER)))
                            .child(icon(option.icon_path, 18.).text_color(rgb(icon_color)))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.))
                                    .child(
                                        div()
                                            .text_size(px(14.))
                                            .line_height(px(18.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(title_color))
                                            .child(option.title),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .line_height(px(16.))
                                            .text_color(rgb(detail_color))
                                            .child(option.detail),
                                    ),
                            )
                            .when(is_selected, |row| {
                                row.child(icon(CHECK, 16.).text_color(rgb(title_color)))
                            })
                            .on_click(cx.listener(move |popover, _, window, cx| {
                                if locked {
                                    return;
                                }
                                popover.dismiss(window, cx);
                                let _ =
                                    view.update(cx, |this, cx| this.choose_permissions(mode, cx));
                            }))
                    }))
                    .child(
                        div().px(px(10.)).py(px(6.)).text_size(px(12.5)).line_height(px(16.))
                            .text_color(rgb(MUTED))
                            .child(if desktop.workspace.is_empty() {
                                "Project file tools and shell commands are off in this chat."
                            } else {
                                "File tools can read sensitive local files outside the project. Commands run as you and can change live files."
                            }),
                    )
            })
    }
}

pub(super) fn fixed_reasoning(capability: &ReasoningCapabilities) -> Option<&'static str> {
    match (capability.mandatory, capability.efforts.as_slice()) {
        (true, []) => Some("On"),
        (true, &[effort]) => Some(reasoning_label(ReasoningSetting::Effort(effort))),
        _ => None,
    }
}

#[cfg(test)]
pub(super) fn reasoning_options(capability: &ReasoningCapabilities) -> Vec<ReasoningSetting> {
    [
        ReasoningSetting::Auto,
        ReasoningSetting::On,
        ReasoningSetting::Off,
    ]
    .into_iter()
    .filter(|&option| capability.allows(option))
    .chain(
        capability
            .efforts
            .iter()
            .copied()
            .map(ReasoningSetting::Effort),
    )
    .collect()
}

fn reasoning_label(setting: ReasoningSetting) -> &'static str {
    match setting {
        ReasoningSetting::Auto => "Auto",
        ReasoningSetting::On => "On",
        ReasoningSetting::Off => "Off",
        ReasoningSetting::Effort(ReasoningEffort::Max) => "Max",
        ReasoningSetting::Effort(ReasoningEffort::Xhigh) => "Extra high",
        ReasoningSetting::Effort(ReasoningEffort::High) => "High",
        ReasoningSetting::Effort(ReasoningEffort::Medium) => "Medium",
        ReasoningSetting::Effort(ReasoningEffort::Low) => "Low",
        ReasoningSetting::Effort(ReasoningEffort::Minimal) => "Minimal",
    }
}

#[cfg(test)]
pub(super) fn reasoning_trigger_text(label: &str, compact: bool) -> String {
    if compact {
        label.to_owned()
    } else {
        format!("Reasoning · {label}")
    }
}
