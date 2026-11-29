mod composer;
mod connection;
mod files;
mod input;
mod motion;
mod projects;
mod scroll;
mod sessions;
mod theme;
mod view;

use anyhow::{Context as _, Result, bail, ensure};
use connection::Connection;
use gpui_kit::component::input::{InputEvent, InputState, RopeExt, TextareaState};
use gpui_kit::{
    App, AppContext, Bounds, Context, Entity, FocusHandle, Focusable, FollowMode, ListState,
    Window, WindowBackgroundAppearance, WindowBounds, WindowOptions, px, size,
};
use input::{Input, Submitted};
use optimal::{
    agent::RunState,
    model::{Content, Message, ReasoningCapabilities, ReasoningSetting, Role, TokenLimits},
    protocol::desktop::{
        self as wire, Frame, Request, SessionConfig, SessionEntry, SessionKey, Start, Transcript,
        TranscriptItem,
    },
    service,
    tools::Decision,
};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    },
    time::Duration,
};
use tokio::{runtime::Handle, sync::mpsc, time};
use tokio_util::sync::CancellationToken;

const ANSWER: &str = "The service is connected.\n\nThe transcript can be replayed exactly once.";
const SMOKE_PROMPT: &str = "Check the service connection.";
const SMOKE_DRAFT: &str = "This draft was entered while the prompt was sending.";

enum Reply {
    List,
    DeleteSession(String),
    Configure(SessionKey, SessionConfig, bool),
    Prompt(SessionKey),
    Control(SessionKey),
    Resolve(SessionKey),
    Settings,
    Catalog,
    Artifact(SessionKey),
    Configuration(SessionKey, SessionConfig),
    Workspace(files::Pending),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RightPane {
    None,
    Activity,
    Files,
}

#[derive(Clone, Copy)]
enum ConversationRow {
    Message(usize),
    Activity {
        first: usize,
        end: usize,
        expanded: bool,
    },
}

#[derive(Clone)]
struct Smoke {
    mode: SmokeMode,
    done: Rc<Cell<bool>>,
}

#[derive(Clone)]
enum SmokeMode {
    Conversation {
        long: bool,
    },
    Prepare {
        workspace: String,
    },
    Vote {
        index: usize,
        race: Rc<RefCell<Race>>,
    },
}

#[derive(Default)]
struct Race {
    pending: [Option<i64>; 2],
    decisions: [Option<(i64, Decision)>; 2],
    submitted: bool,
}

enum Update {
    Reply(Reply, std::result::Result<Frame, ReplyError>),
    ContextWindows(BTreeMap<String, u64>),
    Feed(u64, Frame),
    Disconnected(u64, String),
}

struct ReplyError {
    message: String,
    unavailable: bool,
}

struct Fields {
    key: Entity<Input>,
    chat_search: Entity<InputState>,
    model_search: Entity<InputState>,
    composer_models: Entity<InputState>,
    composer_projects: Entity<InputState>,
    context_limit: Entity<InputState>,
    input_limit: Entity<InputState>,
    output_limit: Entity<InputState>,
    prompt: Entity<TextareaState>,
}

struct FocusScopes {
    sessions: FocusHandle,
    right: FocusHandle,
    conversation: FocusHandle,
    preview: FocusHandle,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Permissions {
    ShellOff,
    ShellOn,
    FullControl,
}

impl Permissions {
    fn apply(self, config: &mut SessionConfig) {
        let has_workspace = !config.workspace.is_empty();
        config.allow_write = has_workspace;
        config.allow_shell = has_workspace && self != Self::ShellOff;
        config.full_control = has_workspace && self == Self::FullControl;
    }
}

#[cfg(test)]
mod permission_tests {
    use super::*;

    #[test]
    fn composer_modes_enable_writes_and_choose_shell_access() {
        let mut config = SessionConfig {
            tokens: Default::default(),
            reasoning: Default::default(),
            workspace: "workspace".into(),
            model: "model".into(),
            protected: vec!["private.txt".into()],
            allow_write: false,
            allow_shell: false,
            full_control: false,
        };
        for (mode, shell, full_control) in [
            (Permissions::ShellOff, false, false),
            (Permissions::ShellOn, true, false),
            (Permissions::FullControl, true, true),
        ] {
            mode.apply(&mut config);
            assert!(config.allow_write);
            assert_eq!(config.allow_shell, shell);
            assert_eq!(config.full_control, full_control);
        }
        assert_eq!(config.protected, ["private.txt"]);
        config.workspace.clear();
        Permissions::FullControl.apply(&mut config);
        assert!(!config.allow_write && !config.allow_shell && !config.full_control);
    }

    #[test]
    fn a_model_change_resets_reasoning_and_model_specific_token_caps() {
        use optimal::model::ReasoningEffort;

        let mut model = "first".into();
        let mut tokens = TokenLimits {
            max_context_tokens: Some(200),
            max_input_tokens: Some(100),
            max_output_tokens: Some(50),
            ..TokenLimits::default()
        };
        let selected = ReasoningSetting::Effort(ReasoningEffort::High);
        let mut reasoning = selected;
        set_model(&mut model, &mut tokens, &mut reasoning, "first".into());
        assert_eq!(reasoning, selected);
        set_model(&mut model, &mut tokens, &mut reasoning, "second".into());
        assert_eq!(model, "second");
        assert_eq!(reasoning, ReasoningSetting::Auto);
        assert_eq!(tokens.max_context_tokens, None);
        assert_eq!(tokens.max_input_tokens, None);
        assert_eq!(tokens.max_output_tokens, Some(50));
    }
}

fn set_model(
    model: &mut String,
    tokens: &mut TokenLimits,
    reasoning: &mut ReasoningSetting,
    next: String,
) {
    if *model != next {
        tokens.max_context_tokens = None;
        tokens.max_input_tokens = None;
        *reasoning = ReasoningSetting::Auto;
        *model = next;
    }
}

struct Desktop {
    connection: Connection,
    runtime: Handle,
    channel: mpsc::Sender<Update>,
    fields: Fields,
    draft_has_text: bool,
    sessions: Vec<SessionEntry>,
    sessions_loaded: bool,
    prepared_draft: Option<(SessionKey, SessionConfig)>,
    auto_select_session: bool,
    deleting_sessions: BTreeSet<String>,
    projects: projects::Projects,
    selected: Option<SessionKey>,
    hovered_tab: Option<Option<SessionKey>>,
    open_sessions: Vec<sessions::SessionTab>,
    transcript: Transcript,
    conversation_rows: Vec<ConversationRow>,
    expanded_thinking: BTreeSet<i64>,
    expanded_prompts: BTreeSet<i64>,
    copied_prompt: Option<i64>,
    list: ListState,
    transcript_dirty_from: Option<usize>,
    transcript_wheel: scroll::Wheel,
    project_scroll: scroll::PaneScroll,
    tree_scroll: scroll::PaneScroll,
    inspector_scroll: scroll::PaneScroll,
    inspector_body: Entity<view::InspectorBody>,
    models_scroll: scroll::PaneScroll,
    composer_models_scroll: scroll::PaneScroll,
    composer_projects_scroll: scroll::PaneScroll,
    generation: u64,
    feed: CancellationToken,
    cursor: Arc<AtomicI64>,
    connected: bool,
    feed_notice: Option<String>,
    service_ready: Option<bool>,
    submitting: bool,
    pending_prompt: Option<(i64, String)>,
    local_prompts: Vec<TranscriptItem>,
    next_local_prompt: i64,
    model_picker_open: bool,
    token_limits_open: bool,
    new_permissions: Permissions,
    new_tokens: TokenLimits,
    new_reasoning: ReasoningSetting,
    sessions_open: bool,
    sidebar_search_open: bool,
    right_pane: RightPane,
    layout: Option<motion::Layout>,
    pane_widths: motion::PaneWidths,
    motion: motion::DesktopMotion,
    prompt_ripple: Entity<composer::PromptRipple>,
    status_loader: Entity<view::StatusLoader>,
    focus: FocusScopes,
    files: files::Files,
    workspace: String,
    model: String,
    models: Vec<String>,
    reasoning_models: BTreeMap<String, ReasoningCapabilities>,
    context_windows: BTreeMap<String, u64>,
    context_catalog_requested: bool,
    models_loading: bool,
    credential: String,
    detail: Option<usize>,
    artifact: Option<Arc<str>>,
    artifact_loading: bool,
    notice: Option<String>,
    smoke: Option<Smoke>,
    smoke_started: bool,
    preview_renders: usize,
}

impl Desktop {
    fn new(
        connection: Connection,
        runtime: Handle,
        channel: mpsc::Sender<Update>,
        smoke: Option<Smoke>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut input = |cx: &mut Context<Self>, hint| {
            cx.new(|cx| InputState::new(window, cx).placeholder(hint))
        };
        let current = std::env::current_dir()
            .ok()
            .map_or_else(String::new, |path| {
                path.canonicalize()
                    .unwrap_or(path)
                    .to_string_lossy()
                    .into_owned()
            });
        let fields = Fields {
            key: cx.new(|cx| Input::new("OpenRouter API key", String::new(), false, true, cx)),
            chat_search: input(cx, "Search"),
            model_search: input(cx, "Search models"),
            composer_models: input(cx, "Search models"),
            composer_projects: input(cx, "Search projects"),
            context_limit: input(cx, "Default"),
            input_limit: input(cx, "Default"),
            output_limit: input(cx, "Default or auto"),
            prompt: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .placeholder("Ask a question or describe a task…")
                    .auto_grow(1, 4)
                    .submit_on_enter(true)
            }),
        };
        cx.subscribe_in(
            &fields.prompt,
            window,
            |this, input, event, window, cx| match event {
                InputEvent::PressEnter { shift: false, .. } => this.submit(window, cx),
                InputEvent::Change => {
                    let has_text = input.read(cx).text().chars().any(|ch| !ch.is_whitespace());
                    if this.draft_has_text != has_text {
                        this.draft_has_text = has_text;
                        cx.notify();
                    }
                }
                InputEvent::Focus | InputEvent::Blur => cx.notify(),
                InputEvent::PressEnter { shift: true, .. } => {}
            },
        )
        .detach();
        cx.subscribe(&fields.model_search, |_, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        cx.subscribe(&fields.chat_search, |this, input, event, cx| match event {
            InputEvent::Change => {
                let value = input.read(cx).value();
                this.projects.set_query(&value);
                if !value.trim().is_empty() {
                    this.sidebar_search_open = true;
                }
                cx.notify();
            }
            InputEvent::Blur if input.read(cx).value().trim().is_empty() => {
                this.sidebar_search_open = false;
                cx.notify();
            }
            _ => {}
        })
        .detach();
        cx.subscribe(&fields.key, |this, _, _: &Submitted, cx| this.store_key(cx))
            .detach();
        cx.observe_window_activation(window, |this, _, cx| {
            this.prompt_ripple.update(cx, |_, cx| cx.notify());
        })
        .detach();
        let inspector_scroll = scroll::PaneScroll::default();
        let desktop = cx.weak_entity();
        let inspector_body =
            cx.new(|_| view::InspectorBody::new(desktop, inspector_scroll.clone()));
        let this = Self {
            connection,
            runtime,
            channel,
            fields,
            draft_has_text: false,
            sessions: Vec::new(),
            sessions_loaded: false,
            prepared_draft: None,
            auto_select_session: true,
            deleting_sessions: BTreeSet::new(),
            projects: projects::Projects::new(current.clone()),
            selected: None,
            hovered_tab: None,
            open_sessions: Vec::new(),
            transcript: Transcript::default(),
            conversation_rows: Vec::new(),
            expanded_thinking: BTreeSet::new(),
            expanded_prompts: BTreeSet::new(),
            copied_prompt: None,
            list: Self::conversation_list(),
            transcript_dirty_from: None,
            transcript_wheel: Default::default(),
            project_scroll: Default::default(),
            tree_scroll: Default::default(),
            inspector_scroll,
            inspector_body,
            models_scroll: Default::default(),
            composer_models_scroll: Default::default(),
            composer_projects_scroll: Default::default(),
            generation: 0,
            feed: CancellationToken::new(),
            cursor: Arc::default(),
            connected: false,
            feed_notice: None,
            service_ready: None,
            submitting: false,
            pending_prompt: None,
            local_prompts: Vec::new(),
            next_local_prompt: -1,
            model_picker_open: false,
            token_limits_open: false,
            new_permissions: Permissions::ShellOff,
            new_tokens: TokenLimits::default(),
            new_reasoning: ReasoningSetting::Auto,
            sessions_open: true,
            sidebar_search_open: false,
            right_pane: RightPane::None,
            layout: None,
            pane_widths: motion::PaneWidths::default(),
            motion: motion::DesktopMotion::default(),
            prompt_ripple: cx.new(|_| composer::PromptRipple::default()),
            status_loader: cx.new(|_| view::StatusLoader::default()),
            focus: FocusScopes {
                sessions: cx.focus_handle(),
                right: cx.focus_handle(),
                conversation: cx.focus_handle(),
                preview: cx.focus_handle(),
            },
            files: files::Files::new(window, cx),
            workspace: current,
            model: "baidu/ernie-5.5-flash-preview:free".into(),
            models: Vec::new(),
            reasoning_models: BTreeMap::new(),
            context_windows: BTreeMap::new(),
            context_catalog_requested: false,
            models_loading: true,
            credential: String::new(),
            detail: None,
            artifact: None,
            artifact_loading: false,
            notice: None,
            smoke,
            smoke_started: false,
            preview_renders: 0,
        };
        this.send(Request::List, Reply::List);
        this.send(Request::Settings { load_models: true }, Reply::Catalog);
        this
    }

    fn send(&self, request: Request, reply: Reply) {
        let connection = self.connection.clone();
        let channel = self.channel.clone();
        self.runtime.spawn(async move {
            let result = match connection.open().await {
                Ok(mut client) => service::exchange(&mut client, request)
                    .await
                    .map_err(|error| {
                        let delete_disconnected = matches!(reply, Reply::DeleteSession(_))
                            && error.downcast_ref::<std::io::Error>()
                                .is_some_and(|error| matches!(
                                    error.kind(),
                                    std::io::ErrorKind::UnexpectedEof
                                        | std::io::ErrorKind::BrokenPipe
                                        | std::io::ErrorKind::ConnectionReset
                                ));
                        ReplyError {
                            message: if delete_disconnected {
                                "The service closed the connection before confirming deletion. If you started the service separately, restart it with the updated optimal.exe.".into()
                            } else {
                                error.to_string()
                            },
                            unavailable: false,
                        }
                    }),
                Err(error) => Err(ReplyError {
                    message: error.to_string(),
                    unavailable: true,
                }),
            };
            let _ = channel.send(Update::Reply(reply, result)).await;
        });
    }

    fn set_draft(&mut self, value: String, window: &mut Window, cx: &mut Context<Self>) {
        self.draft_has_text = !value.trim().is_empty();
        self.fields.prompt.update(cx, |input, cx| {
            let end = value.len();
            input.set_value(value, window, cx);
            if end > 0 && input.focus_handle(cx).is_focused(window) {
                let end = input.text().offset_to_position(end);
                input.set_cursor_position(end, window, cx);
            }
        });
    }

    fn connect_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.feed.cancel();
        self.feed = CancellationToken::new();
        self.cursor = Arc::new(AtomicI64::new(self.transcript.cursor));
        self.generation += 1;
        self.transcript.disconnected();
        self.sync_transcript_list(self.conversation_rows.len(), false);
        self.files.reset(window, cx);
        self.feed_notice = None;
        self.connected = false;
        self.artifact_loading = false;
        self.populate();
        self.populate_token_limits(window, cx);
        if self.right_pane == RightPane::Files {
            self.load_workspace_root();
        }
        if let Some(key) = self.selected.clone() {
            self.spawn_feed(key);
        }
    }

    fn forget_session(&mut self, session: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.sessions.retain(|entry| entry.key.session != session);
        self.projects.reindex(&self.sessions);
        self.open_sessions
            .retain(|tab| tab.key.as_ref().is_none_or(|key| key.session != session));
        if self
            .hovered_tab
            .as_ref()
            .and_then(|key| key.as_ref())
            .is_some_and(|key| key.session == session)
        {
            self.hovered_tab = None;
        }
        if self
            .selected
            .as_ref()
            .is_some_and(|key| key.session == session)
        {
            let next = self
                .open_sessions
                .iter()
                .rfind(|tab| tab.shown)
                .map(|tab| tab.key.clone())
                .unwrap_or_else(|| {
                    self.sessions
                        .iter()
                        .find(|entry| {
                            entry
                                .config
                                .as_ref()
                                .is_some_and(|config| config.workspace == self.workspace)
                        })
                        .or_else(|| self.sessions.first())
                        .map(|entry| entry.key.clone())
                });
            if let Some(next) = next {
                self.select(next, window, cx);
            } else {
                self.activate_session(None, window, cx);
            }
            self.reveal_prompt(window, cx);
        }
        self.send(Request::List, Reply::List);
    }

    fn populate(&mut self) {
        if let Some(config) = self.selected_config() {
            let workspace = config.workspace.clone();
            let model = config.model.clone();
            self.workspace = workspace;
            self.model = model;
        } else if self
            .sessions
            .iter()
            .any(|entry| Some(&entry.key) == self.selected.as_ref())
        {
            self.workspace.clear();
        }
    }

    fn spawn_feed(&self, key: SessionKey) {
        let connection = self.connection.clone();
        let generation = self.generation;
        let channel = self.channel.clone();
        let cursor = self.cursor.clone();
        let cancellation = self.feed.clone();
        self.runtime.spawn(async move {
            tokio::select! {
                () = cancellation.cancelled() => (),
                () = listen(connection, key, generation, channel, cursor) => (),
            }
        });
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.submitting
            || self.pending_prompt.is_some()
            || self
                .selected
                .as_ref()
                .is_some_and(|key| self.deleting_sessions.contains(&key.session))
        {
            return;
        }
        let text = self.fields.prompt.read(cx).value().to_string();
        if text.trim().is_empty() {
            return;
        }
        let id = self.next_local_prompt;
        self.next_local_prompt -= 1;
        self.pending_prompt = Some((id, text.clone()));
        self.local_prompts.push(TranscriptItem {
            id,
            message: Message::text(Role::User, text.clone()),
        });
        self.motion.show_prompt(id);
        self.sync_transcript_list(self.conversation_rows.len(), false);
        self.set_draft(String::new(), window, cx);
        self.scroll_to_bottom(cx);
        self.notice = None;
        let Some(key) = self.selected.clone() else {
            self.auto_select_session = false;
            self.create_session(self.workspace.clone(), true, cx);
            return;
        };
        self.send_prompt(key, text, cx);
    }

    fn send_prompt(&mut self, key: SessionKey, text: String, cx: &mut Context<Self>) {
        self.submitting = true;
        let request = if self.transcript.activity.active {
            Request::Steer {
                key: key.clone(),
                text,
            }
        } else {
            Request::Start {
                key: key.clone(),
                input: Start::Prompt { text },
            }
        };
        self.send(request, Reply::Prompt(key));
        cx.notify();
    }

    fn restore_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((id, mut text)) = self.pending_prompt.take()
            && let Some(index) = self.local_prompts.iter().position(|prompt| prompt.id == id)
        {
            self.local_prompts.remove(index);
            self.sync_transcript_list(self.conversation_rows.len(), false);
            self.motion.cancel_prompt();
            self.expanded_prompts.remove(&id);
            let draft = self.fields.prompt.read(cx).value();
            if !draft.is_empty() {
                text.push_str("\n\n");
                text.push_str(&draft);
            }
            self.set_draft(text, window, cx);
        }
    }

    fn stop(&self) {
        if let Some(key) = self.selected.clone()
            && self.transcript.activity.active
        {
            self.send(Request::Stop { key: key.clone() }, Reply::Control(key));
        }
    }

    fn new_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.new_session_in(self.workspace.clone(), window, cx);
    }

    fn new_session_in(&mut self, workspace: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.submitting {
            return;
        }
        self.auto_select_session = false;
        self.model_picker_open = false;
        if self.right_pane == RightPane::Files {
            self.right_pane = RightPane::None;
        }
        self.switch_session(None, window, cx);
        if !self.submitting {
            self.workspace = workspace;
            self.notice = None;
        }
        self.focus_prompt(window, cx);
        cx.notify();
    }

    fn create_session(&mut self, workspace: String, send_draft: bool, cx: &mut Context<Self>) {
        self.show_session_tab(None);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let session = format!("chat-auto-{}-{now}", std::process::id());
        let key = SessionKey {
            session: session.clone(),
            branch: "main".into(),
        };
        self.submitting = true;
        self.model_picker_open = false;
        let protected = self
            .selected_config()
            .filter(|config| config.workspace == workspace)
            .or_else(|| {
                self.sessions
                    .iter()
                    .filter_map(|entry| entry.config.as_ref())
                    .find(|config| config.workspace == workspace)
            })
            .map_or_else(Vec::new, |config| config.protected.clone());
        let mut configuration = SessionConfig {
            tokens: self.new_tokens.clone(),
            reasoning: self.new_reasoning,
            workspace,
            model: self.model.clone(),
            protected,
            allow_write: false,
            allow_shell: false,
            full_control: false,
        };
        self.new_permissions.apply(&mut configuration);
        self.send(
            Request::Configure {
                session,
                configuration: configuration.clone(),
            },
            Reply::Configure(key, configuration, send_draft),
        );
        cx.notify();
    }

    fn session_title<'a>(&'a self, key: &'a SessionKey) -> &'a str {
        self.projects
            .session_index(key)
            .map(|index| &self.sessions[index])
            .and_then(|entry| entry.title.as_deref())
            .unwrap_or_else(|| projects::fallback_title(key))
    }

    fn selected_config(&self) -> Option<&SessionConfig> {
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

    fn persist_configuration(&mut self, configuration: SessionConfig) {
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

    fn choose_model(&mut self, model: String, cx: &mut Context<Self>) {
        if self.submitting || self.transcript.activity.active {
            return;
        }
        if let Some(mut configuration) = self.selected_config().cloned() {
            set_model(
                &mut configuration.model,
                &mut configuration.tokens,
                &mut configuration.reasoning,
                model,
            );
            self.persist_configuration(configuration);
        } else {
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

    fn reasoning(&self) -> ReasoningSetting {
        self.selected_config()
            .map_or(self.new_reasoning, |config| config.reasoning)
    }

    fn choose_reasoning(&mut self, model: &str, setting: ReasoningSetting, cx: &mut Context<Self>) {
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

    fn permissions(&self) -> Option<Permissions> {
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

    fn choose_permissions(&mut self, permissions: Permissions, cx: &mut Context<Self>) {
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

    fn focus_prompt(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.fields
            .prompt
            .read(cx)
            .focus_handle(cx)
            .focus(window, cx);
    }

    pub(super) fn scroll_to_bottom(&mut self, cx: &mut Context<Self>) {
        self.transcript_wheel.cancel();
        self.list.set_follow_mode(FollowMode::Tail);
        cx.notify();
    }

    pub(super) fn copy_prompt(&mut self, id: i64, text: String, cx: &mut Context<Self>) {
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

    pub(super) fn open_sidebar_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    pub(super) fn close_sidebar_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar_search_open = false;
        self.fields
            .chat_search
            .update(cx, |input, cx| input.set_value(String::new(), window, cx));
        self.focus_prompt(window, cx);
        cx.notify();
    }

    fn toggle_pane(&mut self, pane: RightPane, cx: &mut Context<Self>) {
        let already_open = !self.model_picker_open && self.right_pane == pane;
        self.model_picker_open = false;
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

    fn resolve(&self, id: i64, decision: Decision) {
        if let Some(key) = self.selected.clone() {
            self.send(Request::Resolve { id, decision }, Reply::Resolve(key));
        }
    }

    fn toggle_model_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.model_picker_open = !self.model_picker_open;
        if self.model_picker_open {
            self.populate_token_limits(window, cx);
            if !self.models_loading {
                self.models_loading = true;
                self.send(Request::Settings { load_models: true }, Reply::Settings);
            }
        }
        cx.notify();
    }

    fn populate_token_limits(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    fn save_token_limits(&mut self, cx: &mut Context<Self>) {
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

    fn store_key(&mut self, cx: &mut Context<Self>) {
        let key = zeroize::Zeroizing::new(self.fields.key.read(cx).text.clone());
        match optimal::credentials::store_openrouter(&key) {
            Ok(()) => {
                self.fields
                    .key
                    .update(cx, |field, cx| field.set(String::new(), cx));
                self.notice = Some("API key saved in Windows Credential Manager.".into());
                self.models_loading = true;
                self.send(Request::Settings { load_models: true }, Reply::Settings);
            }
            Err(error) => self.notice = Some(error.to_string()),
        }
        cx.notify();
    }

    fn load_missing_context_limit(&mut self) {
        if self.context_catalog_requested || self.models_loading || self.smoke.is_some() {
            return;
        }
        let Some(context) = self.transcript.prompt_context.as_ref() else {
            return;
        };
        if self.context_limit(context).is_some() {
            return;
        }
        self.context_catalog_requested = true;
        let channel = self.channel.clone();
        self.runtime.spawn(async move {
            if let Ok(windows) = optimal::openrouter::public_context_windows().await {
                let _ = channel.send(Update::ContextWindows(windows)).await;
            }
        });
    }

    fn handle(&mut self, update: Update, window: &mut Window, cx: &mut Context<Self>) {
        match update {
            Update::ContextWindows(windows) => {
                for (model, limit) in windows {
                    self.context_windows.entry(model).or_insert(limit);
                }
            }
            Update::Disconnected(epoch, message) if epoch == self.generation => {
                let rows_before = self.conversation_rows.len();
                self.transcript.disconnected();
                self.connected = false;
                self.service_ready = Some(false);
                self.feed_notice = Some(message);
                self.sync_transcript_list(rows_before, false);
            }
            Update::Feed(epoch, frame) if epoch == self.generation => match frame {
                Frame::SessionUnavailable => {
                    if let Some(key) = self.selected.clone() {
                        self.forget_session(&key.session, window, cx);
                    }
                }
                Frame::Error { message } => {
                    self.feed_notice = Some(message);
                    self.connected = false;
                    self.feed.cancel();
                }
                frame => {
                    let pending_before = self.transcript.pending.len();
                    let before = self.transcript.items.len();
                    let rows_before = self.conversation_rows.len();
                    match self.transcript.apply(frame) {
                        Ok(()) => {
                            self.append_conversation_rows(before);
                            let committed = before != self.transcript.items.len();
                            self.sync_transcript_list(rows_before, committed);
                            if pending_before < self.transcript.pending.len()
                                && self.right_pane == RightPane::None
                                && !self.model_picker_open
                            {
                                self.right_pane = RightPane::Activity;
                            }
                            self.cursor.store(self.transcript.cursor, Ordering::Release);
                            if !self.connected && self.transcript.synced() {
                                self.feed_notice = None;
                                self.connected = true;
                                self.service_ready = Some(true);
                            }
                            if self.transcript.synced()
                                && !self.smoke_started
                                && let Some(smoke) = &self.smoke
                                && !matches!(smoke.mode, SmokeMode::Vote { .. })
                            {
                                self.smoke_started = true;
                                if matches!(smoke.mode, SmokeMode::Conversation { long: true }) {
                                    self.detail = self
                                        .transcript
                                        .items
                                        .iter()
                                        .rposition(|row| row.message.role == Role::Tool);
                                    self.right_pane = RightPane::Activity;
                                }
                                let prepare = matches!(smoke.mode, SmokeMode::Prepare { .. });
                                let text = if prepare {
                                    "Write the demo file"
                                } else {
                                    SMOKE_PROMPT
                                };
                                self.submit_smoke_prompt(text, !prepare, window, cx);
                            }
                            if let Some(smoke) = &self.smoke
                                    && let SmokeMode::Conversation { long } = smoke.mode
                                    && self.transcript.items.iter().any(|row| {
                                        row.message.role == Role::Assistant
                                            && row.message.content.iter().any(|part| matches!(part, Content::Text { text } if text == ANSWER))
                                    }) {
                                    let rows = self.transcript.items.len();
                                    let local_prompts = self.local_prompts.len();
                                    let detail_open = self.detail.is_some();
                                    let draft_retained = self.fields.prompt.read(cx).value().as_str()
                                        == SMOKE_DRAFT;
                                    let passed = self.preview_renders >= 2
                                        && rows >= if long { 2203 } else { 2 }
                                        && local_prompts == 0
                                        && (!long || detail_open)
                                        && draft_retained;
                                    smoke.done.set(passed);
                                    if !passed {
                                        eprintln!(
                                            "Smoke checks: preview renders={}, rows={rows}, local prompts={local_prompts}, tool output open={detail_open}, draft retained={draft_retained}",
                                            self.preview_renders,
                                        );
                                    }
                                    cx.quit();
                                }
                        }
                        Err(error) => {
                            self.feed_notice = Some(error.to_string());
                            self.feed.cancel();
                            self.feed = CancellationToken::new();
                            self.generation += 1;
                            self.connected = false;
                            self.transcript.disconnected();
                            self.sync_transcript_list(rows_before, false);
                            if let Some(key) = self.selected.clone() {
                                self.spawn_feed(key);
                            }
                        }
                    }
                }
            },
            Update::Reply(Reply::Workspace(pending), result) => {
                self.files
                    .apply(pending, result.map_err(|error| error.message), cx);
            }
            Update::Reply(reply, result) => {
                if self.handle_background_reply(&reply, &result) {
                    return;
                }
                match &reply {
                    Reply::DeleteSession(session) => {
                        self.deleting_sessions.remove(session);
                    }
                    Reply::List => self.sessions_loaded = true,
                    Reply::Settings | Reply::Catalog => self.models_loading = false,
                    Reply::Artifact(_) => self.artifact_loading = false,
                    _ => {}
                }
                let sends_prompt = matches!(reply, Reply::Prompt(_) | Reply::Configure(_, _, true));
                if matches!(
                    reply,
                    Reply::Prompt(_) | Reply::Configure(..) | Reply::Configuration(_, _)
                ) {
                    let rows_before = self.conversation_rows.len();
                    self.submitting = !sends_prompt && self.pending_prompt.is_some();
                    self.sync_transcript_list(rows_before, false);
                }
                let frame = match result {
                    Ok(frame) => {
                        if self.service_ready == Some(false) {
                            self.notice = None;
                        }
                        self.service_ready = Some(true);
                        frame
                    }
                    Err(error) => {
                        if matches!(reply, Reply::Catalog) {
                            return;
                        }
                        if error.unavailable {
                            self.service_ready = Some(false);
                        }
                        if sends_prompt {
                            self.restore_prompt(window, cx);
                        }
                        if matches!(reply, Reply::DeleteSession(_)) {
                            self.send(Request::List, Reply::List);
                        }
                        self.notice = Some(error.message);
                        return;
                    }
                };
                if sends_prompt && !matches!(frame, Frame::Accepted) {
                    self.restore_prompt(window, cx);
                    self.notice = Some("The service did not acknowledge the prompt.".into());
                    return;
                }
                match (reply, frame) {
                    (Reply::DeleteSession(session), Frame::Accepted) => {
                        self.forget_session(&session, window, cx);
                    }
                    (Reply::List, Frame::Sessions { mut entries }) => {
                        entries.retain(|entry| {
                            !entry.key.session.starts_with("chat-auto-") || entry.title.is_some()
                        });
                        self.sessions = entries;
                        self.projects.reindex(&self.sessions);
                        if self.prepared_draft.as_ref().is_some_and(|(draft, _)| {
                            self.sessions.iter().any(|entry| &entry.key == draft)
                        }) {
                            self.prepared_draft = None;
                        }
                        if self.selected.is_none()
                            && let Some(smoke) = self.smoke.clone()
                        {
                            match smoke.mode {
                                SmokeMode::Conversation { long: false } => {
                                    self.smoke_started = true;
                                    self.workspace.clear();
                                    self.model = "optimal/demo".into();
                                    self.submit_smoke_prompt(SMOKE_PROMPT, true, window, cx);
                                }
                                SmokeMode::Conversation { long: true } => {
                                    self.configure_smoke("desktop-smoke", String::new())
                                }
                                SmokeMode::Prepare { workspace } => {
                                    self.configure_smoke("desktop-approvals", workspace)
                                }
                                SmokeMode::Vote { .. } => {
                                    self.select(
                                        SessionKey {
                                            session: "desktop-approvals".into(),
                                            branch: "main".into(),
                                        },
                                        window,
                                        cx,
                                    );
                                }
                            }
                        } else if self.selected.is_none() && self.auto_select_session {
                            self.auto_select_session = false;
                            if let Some(entry) = self.sessions.first() {
                                self.select(entry.key.clone(), window, cx);
                            }
                        } else if !self.model_picker_open {
                            self.populate();
                        }
                    }
                    (Reply::Configure(key, configuration, send_draft), Frame::Accepted) => {
                        self.model_picker_open = false;
                        self.new_permissions = Permissions::ShellOff;
                        self.projects.reveal(&configuration.workspace);
                        self.prepared_draft = Some((key.clone(), configuration));
                        if let Some(tab) =
                            self.open_sessions.iter_mut().find(|tab| tab.key.is_none())
                        {
                            tab.key = Some(key.clone());
                        }
                        self.selected = Some(key.clone());
                        self.connect_session(window, cx);
                        if send_draft && let Some((_, text)) = self.pending_prompt.clone() {
                            self.send_prompt(key, text, cx);
                        }
                    }
                    (Reply::Configuration(key, configuration), Frame::Accepted) => {
                        self.model.clone_from(&configuration.model);
                        self.model_picker_open = false;
                        if let Some((draft, saved)) = &mut self.prepared_draft
                            && draft.session == key.session
                        {
                            *saved = configuration.clone();
                        }
                        for entry in &mut self.sessions {
                            if entry.key.session == key.session {
                                entry.config = Some(configuration.clone());
                            }
                        }
                        self.projects.reindex(&self.sessions);
                        self.populate_token_limits(window, cx);
                    }
                    (Reply::Prompt(key), Frame::Accepted) => {
                        self.pending_prompt = None;
                        if key.session.starts_with("chat-auto-") {
                            self.send(Request::List, Reply::List);
                        }
                    }
                    (Reply::Resolve(_), Frame::Decision { id, recorded }) => {
                        self.transcript.pending.remove(&id);
                        self.transcript.latest_decision = Some((id, recorded));
                    }
                    (
                        Reply::Settings | Reply::Catalog,
                        Frame::Settings {
                            saved_key,
                            environment_key,
                            models,
                            reasoning_models,
                            context_windows,
                        },
                    ) => {
                        self.credential = if saved_key {
                            "Windows Credential Manager"
                        } else if environment_key {
                            "Service environment"
                        } else {
                            "Add an OpenRouter key"
                        }
                        .into();
                        if !models.is_empty() {
                            self.models = models;
                            self.reasoning_models = reasoning_models;
                        }
                        self.context_windows.extend(context_windows);
                    }
                    (Reply::Artifact(_), Frame::Artifact { text }) => {
                        self.artifact = Some(text.into())
                    }
                    _ => (),
                }
            }
            _ => (),
        }
    }

    fn append_conversation_rows(&mut self, start: usize) {
        for (index, item) in self.transcript.items.iter().enumerate().skip(start) {
            let content = &item.message.content;
            let has_calls = content
                .iter()
                .any(|part| matches!(part, Content::ToolCall(_)));
            let is_result = item.message.role == Role::Tool;
            let has_visible_text = content
                .iter()
                .any(|part| matches!(part, Content::Text { text } if !text.trim().is_empty()));
            if item.message.role == Role::User
                && let Some(local) = self
                    .local_prompts
                    .iter()
                    .position(|prompt| prompt.message.content == *content)
            {
                let local_id = self.local_prompts.remove(local).id;
                self.motion.confirm_prompt(local_id, item.id);
                if self.expanded_prompts.remove(&local_id) {
                    self.expanded_prompts.insert(item.id);
                }
                if self.copied_prompt == Some(local_id) {
                    self.copied_prompt = None;
                }
            }
            if !is_result && (!has_calls || has_visible_text) {
                self.conversation_rows.push(ConversationRow::Message(index));
            }
            if is_result || has_calls {
                if let Some(ConversationRow::Activity { end, .. }) =
                    self.conversation_rows.last_mut()
                {
                    *end = index + 1;
                } else {
                    self.conversation_rows.push(ConversationRow::Activity {
                        first: index,
                        end: index + 1,
                        expanded: false,
                    });
                }
            }
        }
    }

    fn has_response_tail(&self) -> bool {
        self.transcript.preview.is_some()
            || (!self.conversation_rows.is_empty()
                && self.transcript.activity.active
                && self.transcript.activity.state.is_some_and(|state| state != RunState::Idle))
    }

    fn sync_transcript_list(&mut self, rows_before: usize, committed: bool) {
        let previous_count = self.list.item_count();
        let tail_count = self.local_prompts.len() + usize::from(self.has_response_tail());
        if committed || previous_count > rows_before || tail_count > 0 {
            // The latest activity row can grow while replaying results.
            let tail = if committed {
                rows_before.saturating_sub(1)
            } else {
                rows_before
            };
            self.transcript_dirty_from = Some(
                self.transcript_dirty_from
                    .map_or(tail, |start| start.min(tail)),
            );
        }
    }

    fn flush_transcript_list(&mut self) {
        if let Some(start) = self.transcript_dirty_from.take() {
            let after = self.conversation_rows.len()
                + self.local_prompts.len()
                + usize::from(self.has_response_tail());
            refresh_transcript_rows(&self.list, start, after);
        }
    }

    fn submit_smoke_prompt(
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
            || self.pending_prompt.as_ref().is_none_or(|(id, pending)| {
                pending != text
                    || self.local_prompts.last().is_none_or(|prompt| prompt.id != *id)
                    || self.list.item_count() <= self.conversation_rows.len()
            })
        {
            cx.quit();
        } else if enter_followup {
            self.set_draft(SMOKE_DRAFT.into(), window, cx);
        }
    }

    fn configure_smoke(&self, session: &str, workspace: String) {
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

fn refresh_transcript_rows(list: &ListState, start: usize, after: usize) {
    let before = list.item_count();
    let retained = before.min(after);
    if start < retained {
        list.remeasure_items(start..retained);
    }
    if before != after {
        list.splice(retained..before, after - retained);
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        self.feed.cancel();
    }
}

async fn listen(
    connection: Connection,
    key: SessionKey,
    generation: u64,
    channel: mpsc::Sender<Update>,
    cursor: Arc<AtomicI64>,
) {
    loop {
        let result = async {
            let mut stream = connection.open().await?;
            wire::write(
                &mut stream,
                Request::Subscribe {
                    key: key.clone(),
                    after: cursor.load(Ordering::Acquire),
                },
            )
            .await?;
            loop {
                let frame = wire::version(wire::read(&mut stream).await?)?;
                let feed_ended = matches!(frame, Frame::Error { .. } | Frame::SessionUnavailable);
                if channel.send(Update::Feed(generation, frame)).await.is_err() || feed_ended {
                    return Ok(());
                }
            }
        }
        .await;
        let Err(error): Result<()> = result else {
            return;
        };
        let message = format!("Reconnecting to the Optimal service · {error}");
        if channel
            .send(Update::Disconnected(generation, message))
            .await
            .is_err()
        {
            return;
        }
        time::sleep(Duration::from_millis(350)).await;
    }
}

fn open_window(
    app: &mut App,
    connection: Connection,
    runtime: Handle,
    smoke: Option<Smoke>,
) -> Result<Entity<Desktop>> {
    let mut bounds = Bounds::centered(None, size(px(1210.), px(790.)), app);
    if smoke
        .as_ref()
        .is_some_and(|smoke| matches!(smoke.mode, SmokeMode::Vote { index: 1, .. }))
    {
        bounds.origin.x += px(84.);
        bounds.origin.y += px(35.);
    }
    let (updates, mut incoming) = mpsc::channel(48);
    let (window, entity) = gpui_kit::open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(gpui_kit::TitlebarOptions {
                title: Some("Optimal".into()),
                appears_transparent: true,
                ..Default::default()
            }),
            window_min_size: Some(size(px(700.), px(500.))),
            window_background: WindowBackgroundAppearance::MicaBackdrop,
            // Keep on-demand transitions responsive when power or focus changes.
            inactive_frame_interval: Some(Duration::from_millis(16)),
            low_power_frame_interval: None,
            ..Default::default()
        },
        app,
        move |window, cx| {
            let desktop =
                cx.new(|cx| Desktop::new(connection, runtime, updates, smoke, window, cx));
            desktop.update(cx, |desktop, cx| desktop.focus_prompt(window, cx));
            desktop
        },
    )?;
    let view = entity.downgrade();
    let executor = app.background_executor().clone();
    app.spawn(async move |cx| {
        let mut next_frame = None;
        while let Some(update) = incoming.recv().await {
            let mut batch = Vec::with_capacity(128);
            batch.push(update);
            while batch.len() < 128 {
                match incoming.try_recv() {
                    Ok(update) => batch.push(update),
                    Err(_) => break,
                }
            }
            let result = window.update(cx, |_, window, app| {
                view.update(app, |this, cx| {
                    for update in batch {
                        this.handle(update, window, cx);
                    }
                    this.load_missing_context_limit();
                    cx.notify();
                })?;
                if next_frame.is_none() {
                    let (ready, frame) = tokio::sync::oneshot::channel();
                    window.on_next_frame(move |_, _| {
                        let _ = ready.send(());
                    });
                    next_frame = Some(frame);
                }
                Ok::<_, anyhow::Error>(())
            });
            if !matches!(result, Ok(Ok(()))) {
                break;
            }
            // Occluded windows may stop receiving display callbacks. Keep
            // processing their service events without stacking frame callbacks.
            if let Some(frame) = &mut next_frame {
                tokio::select! {
                    ready = frame => {
                        next_frame = None;
                        if ready.is_err() { break; }
                    }
                    _ = executor.timer(Duration::from_millis(32)) => {}
                }
            }
        }
    })
    .detach();
    Ok(entity)
}

pub fn run() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let mut smoke = None;
    let mut instance = None;
    let mut state = None;
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--instance" => instance = Some(args.next().context("--instance needs a name")?),
            "--data-dir" => {
                state = Some(args.next().context("--data-dir needs a directory")?.into())
            }
            "--service-smoke" => smoke = Some(SmokeMode::Conversation { long: false }),
            "--stress-smoke" => smoke = Some(SmokeMode::Conversation { long: true }),
            "--prepare-approval-smoke" => {
                smoke = Some(SmokeMode::Prepare {
                    workspace: args
                        .next()
                        .context("--prepare-approval-smoke needs a scratch workspace")?,
                })
            }
            "--approval-smoke" => {
                smoke = Some(SmokeMode::Vote {
                    index: 0,
                    race: Rc::default(),
                })
            }
            _ => bail!("unknown desktop option"),
        }
    }
    let managed = state.is_some() || (instance.is_none() && smoke.is_none());
    let connection = Connection::new(
        instance.unwrap_or_else(|| service::DEFAULT_INSTANCE.into()),
        managed,
        state,
    )?;
    let runtime = tokio::runtime::Runtime::new()?;
    let handle = runtime.handle().clone();
    let verified = Rc::new(Cell::new(false));
    let opened = Rc::new(Cell::new(false));
    let result = verified.clone();
    let window_opened = opened.clone();
    let verify = smoke.is_some();
    let check_message = match &smoke {
        Some(SmokeMode::Conversation { long: true }) => {
            "GPUI replayed 2,200 historical rows and rendered the streamed answer."
        }
        Some(SmokeMode::Conversation { long: false }) => {
            "GPUI rendered live previews and the committed service transcript."
        }
        Some(SmokeMode::Prepare { .. }) => {
            "GPUI rendered a pending approval and closed its connection."
        }
        Some(SmokeMode::Vote { .. }) => {
            "Two GPUI windows restored the approval and rendered the same recorded decision."
        }
        None => "",
    };
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |app: &mut App| {
            gpui_kit::init(app);
            theme::init(app);
            let launched = (|| -> Result<Vec<Entity<Desktop>>> {
                let first = open_window(
                    app,
                    connection.clone(),
                    handle.clone(),
                    smoke.clone().map(|mode| Smoke {
                        mode,
                        done: result.clone(),
                    }),
                )?;
                if let Some(SmokeMode::Vote { race, .. }) = &smoke {
                    let second = open_window(
                        app,
                        connection,
                        handle,
                        Some(Smoke {
                            mode: SmokeMode::Vote {
                                index: 1,
                                race: race.clone(),
                            },
                            done: result.clone(),
                        }),
                    )?;
                    Ok(vec![first, second])
                } else {
                    Ok(vec![first])
                }
            })();
            let windows = match launched {
                Ok(windows) => {
                    window_opened.set(true);
                    windows
                }
                Err(error) => {
                    eprintln!("Opening the desktop failed: {error}");
                    app.quit();
                    return;
                }
            };
            app.on_window_closed(|app, _| {
                if app.windows().is_empty() {
                    app.quit();
                }
            })
            .detach();
            app.activate(true);
            if let Some(mode) = smoke {
                let executor = app.background_executor().clone();
                app.spawn(async move |cx| {
                    let deadline = std::time::Instant::now() + Duration::from_secs(30);
                    while std::time::Instant::now() < deadline && !result.get() {
                        executor.timer(Duration::from_millis(40)).await;
                        if let SmokeMode::Vote { race, .. } = &mode {
                            let mut race = race.borrow_mut();
                            if let [Some(first), Some(second)] = race.pending
                                && first == second
                                && !race.submitted
                            {
                                race.submitted = true;
                                let _ = windows[0]
                                    .update(cx, |view, _| view.resolve(first, Decision::Allow));
                                let _ = windows[1]
                                    .update(cx, |view, _| view.resolve(second, Decision::Deny));
                            }
                            if let [Some(left), Some(right)] = race.decisions {
                                result.set(race.submitted && left == right);
                                break;
                            }
                        }
                    }
                    let _ = cx.update(|cx| cx.quit());
                })
                .detach();
            }
        });
    ensure!(opened.get(), "the GPUI desktop window did not open");
    if verify {
        ensure!(
            verified.get(),
            "the GPUI service smoke did not reach its expected state"
        );
        println!("PASS: {check_message}");
    }
    Ok(())
}
