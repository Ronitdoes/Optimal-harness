mod attachments;
mod code_view;
mod composer;
mod connection;
mod diff_view;
mod files;
mod history;
mod input;
mod markdown;
mod motion;
mod planning;
mod projects;
mod questions;
mod run_summary;
mod scroll;
mod sessions;
mod terminal;
mod theme;
mod view;

use anyhow::{Context as _, Result, bail, ensure};
use connection::Connection;
use gpui_kit::component::input::{InputEvent, InputState, RopeExt, TextareaState};
use gpui_kit::{
    App, AppContext, Bounds, Context, Entity, FocusHandle, Focusable, FollowMode, FontWeight,
    ListState, Window, WindowBackgroundAppearance, WindowBounds, WindowOptions, px, size,
};
use input::{Input, Submitted};
use optimal::{
    agent::RunState,
    model::{Content, ReasoningCapabilities, ReasoningSetting, Role, TokenLimits},
    protocol::desktop::{
        self as wire, AttachedPrompt, Frame, PromptAttachment, Request, SessionConfig, SessionEntry,
        SessionKey, Start, Transcript, TranscriptItem,
    },
    service,
    tools::Decision,
};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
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
    Settings(String),
    Catalog,
    ProviderOperation,
    ProviderJobs,
    Configuration(SessionKey, SessionConfig),
    Workspace(files::Pending),
    History(SessionKey, u64, wire::HistoryCursor),
    InlineDiff(u64, i64),
    RunDiffArtifact(SessionKey, i64, String),
    UndoPreview(SessionKey, i64),
    UndoRun(SessionKey, i64),
    ResolvePlan(SessionKey, String),
    AnswerQuestions(SessionKey, i64),
    PlanArtifact(SessionKey, String, String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RightPane {
    None,
    Files,
}

#[derive(Clone, Copy)]
enum ConversationRow {
    TurnSummary {
        run_id: i64,
        first: usize,
        #[allow(dead_code)]
        end: usize,
        duration_ms: u64,
        #[allow(dead_code)]
        final_event_id: Option<i64>,
        expanded: bool,
    },
    CheckpointSummary {
        run_id: i64,
        first: usize,
    },
    Message(usize),
    Activity {
        first: usize,
        end: usize,
        id: i64,
        expanded: bool,
    },
    ActivityItem(usize),
    PlanCard(usize),
    TaskListCard(usize),
    QuestionCard { id: i64, sequence: i64 },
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
    Reply(Reply, Box<std::result::Result<Frame, ReplyError>>),
    Feed(u64, Box<Frame>),
    Disconnected(u64, String),
    HistoryRetry(u64),
    SessionPoll,
    WorkspaceFiles {
        workspace: String,
        files: Vec<String>,
    },
    CopilotCode(String, String),
    CopilotConnected(std::result::Result<(), String>),
}

struct ReplyError {
    message: String,
    unavailable: bool,
}

struct Fields {
    key: Entity<Input>,
    chat_search: Entity<InputState>,
    model_search: Entity<InputState>,
    provider_search: Entity<InputState>,
    operation: Entity<InputState>,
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

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Permissions {
    ShellOff,
    ShellOn,
    #[default]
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

fn set_session_entry_active(entries: &mut [SessionEntry], key: &SessionKey, active: bool) {
    if let Some(entry) = entries.iter_mut().find(|entry| &entry.key == key) {
        entry.active = active;
    }
}

#[cfg(test)]
mod session_activity_tests {
    use super::*;

    #[test]
    fn clearing_stale_active_flag_updates_matching_session_entry() {
        let target = SessionKey {
            session: "audit".into(),
            branch: "main".into(),
        };
        let other = SessionKey {
            session: "other".into(),
            branch: "main".into(),
        };
        let mut entries = vec![
            SessionEntry {
                key: target.clone(),
                config: None,
                title: Some("deeply audit the harness".into()),
                active: true,
            },
            SessionEntry {
                key: other.clone(),
                config: None,
                title: Some("other".into()),
                active: true,
            },
        ];

        set_session_entry_active(&mut entries, &target, false);
        assert!(!entries[0].active);
        assert!(entries[1].active);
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
            provider: optimal::providers::default_provider(),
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
        Permissions::default().apply(&mut config);
        assert!(config.allow_write && config.allow_shell && config.full_control);
        assert!(Permissions::default() == Permissions::FullControl);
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

    #[test]
    fn desktop_assets_include_custom_icons() {
        use gpui_kit::AssetSource as _;

        for path in [
            "icons/hand.svg",
            "icons/square-terminal.svg",
            "icons/shield-alert.svg",
            "icons/code.svg",
            "icons/file-diff.svg",
            "icons/text-wrap.svg",
            "icons/undo-2.svg",
            "icons/chevron-up.svg",
            "icons/circle.svg",
            "icons/circle-check.svg",
            "icons/circle-minus.svg",
            "icons/circle-x.svg",
            "icons/list-todo.svg",
        ] {
            let loaded = DesktopAssets
                .load(path)
                .expect("asset lookup should succeed");
            assert!(loaded.is_some(), "missing icon asset: {path}");
        }
    }
}

gpui_kit::assets::icon_assets!(
    ExtraIcons,
    [
        Circle,
        CircleCheck,
        CircleMinus,
        CircleX,
        Code,
        FileDiff,
        Hand,
        ListTodo,
        ShieldAlert,
        TextWrap
    ]
);

struct DesktopAssets;

impl gpui_kit::AssetSource for DesktopAssets {
    fn load(&self, path: &str) -> Result<Option<std::borrow::Cow<'static, [u8]>>> {
        if let Some(bytes) = ExtraIcons.load(path)? {
            return Ok(Some(bytes));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<gpui_kit::SharedString>> {
        let mut items = gpui_kit::assets::Assets.list(path)?;
        items.extend(ExtraIcons.list(path)?);
        Ok(items)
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
    question_drafts: BTreeMap<i64, questions::Draft>,
    connection: Connection,
    runtime: Handle,
    channel: mpsc::Sender<Update>,
    fields: Fields,
    draft_has_text: bool,
    attachments: Vec<PromptAttachment>,
    attachment_picker_open: bool,
    attachment_menu_dismissed: bool,
    at_selection: usize,
    workspace_files_owner: String,
    workspace_files: Vec<String>,
    workspace_files_loading: bool,
    _slash_keys: gpui_kit::Subscription,
    slash_selection: Option<usize>,
    plan_mode: bool,
    sessions: Vec<SessionEntry>,
    sessions_loaded: bool,
    session_poll_scheduled: bool,
    prepared_draft: Option<(SessionKey, SessionConfig)>,
    auto_select_session: bool,
    deleting_sessions: BTreeSet<String>,
    projects: projects::Projects,
    selected: Option<SessionKey>,
    hovered_tab: Option<Option<SessionKey>>,
    open_sessions: Vec<sessions::SessionTab>,
    transcript: Transcript,
    conversation_rows: Vec<ConversationRow>,
    history: history::WindowState,
    history_limit: usize,
    history_requests: HashMap<SessionKey, u64>,
    history_cache: std::collections::VecDeque<SessionKey>,
    history_bookmarks: std::collections::VecDeque<(SessionKey, history::Anchor)>,
    expanded_thinking: BTreeSet<i64>,
    expanded_prompts: BTreeSet<i64>,
    expanded_turns: BTreeSet<i64>,
    expanded_commands: HashSet<String>,
    copied_prompt: Option<i64>,
    list: ListState,
    transcript_dirty_from: Option<usize>,
    transcript_wheel: scroll::Wheel,
    project_scroll: scroll::PaneScroll,
    tree_scroll: scroll::PaneScroll,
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
    pending_prompt: Option<(i64, AttachedPrompt, bool)>,
    local_prompts: Vec<TranscriptItem>,
    next_local_prompt: i64,
    model_picker_open: bool,
    model_picker_focus: Option<FocusHandle>,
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
    status_shimmer: Entity<view::ShimmerText>,
    drafting_shimmer: Entity<view::ShimmerText>,
    thinking_shimmer: Entity<view::ShimmerText>,
    live_tool_shimmers: HashMap<String, Entity<view::ShimmerText>>,
    task_spinner: Entity<planning::TaskSpinner>,
    focus: FocusScopes,
    files: files::Files,
    workspace: String,
    model: String,
    provider: String,
    catalog_provider: String,
    providers: Vec<optimal::providers::ProviderInfo>,
    copilot_signing_in: bool,
    copilot_code: Option<(String, String)>,
    provider_picker_open: bool,
    operation_open: bool,
    operation_running: bool,
    operation_result: Option<String>,
    models: Vec<String>,
    reasoning_models: BTreeMap<String, ReasoningCapabilities>,
    context_windows: BTreeMap<String, u64>,
    models_loading: bool,
    credential: String,
    detail: Option<(i64, i64)>,
    detail_item: Option<Arc<TranscriptItem>>,
    inline_diffs: diff_view::InlineDiffs,
    detail_loading: bool,
    detail_requested: Option<i64>,
    artifact: Option<Arc<str>>,
    artifact_loading: bool,
    expanded_run_summaries: BTreeSet<i64>,
    run_summary_scroll: scroll::PaneScroll,
    undoing_run: Option<i64>,
    diff_preview: Option<run_summary::DiffPreview>,
    plan_preview: Option<planning::PlanPreview>,
    plan_contents: HashMap<String, String>,
    revising_plan: Option<String>,
    plan_revision_input: Entity<InputState>,
    resolving_plan: Option<String>,
    terminal_open: bool,
    terminal_height: f32,
    terminal: Option<Entity<terminal::TerminalPane>>,
    notice: Option<String>,
    smoke: Option<Smoke>,
    smoke_started: bool,
    preview_renders: usize,
    smoke_rendered_rows: RefCell<BTreeSet<usize>>,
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
        let executable_directory = std::env::current_exe().ok().and_then(|path| {
            path.parent()
                .map(|parent| parent.canonicalize().unwrap_or_else(|_| parent.to_owned()))
        });
        let current = std::env::current_dir()
            .ok()
            .map(|path| path.canonicalize().unwrap_or(path))
            .filter(|path| executable_directory.as_ref() != Some(path))
            .map_or_else(String::new, |path| path.to_string_lossy().into_owned());
        let fields = Fields {
            key: cx.new(|cx| Input::new("Provider API key", String::new(), false, true, cx)),
            chat_search: input(cx, "Search"),
            model_search: input(cx, "Search models"),
            provider_search: input(cx, "Search providers"),
            operation: input(cx, "Operation JSON"),
            composer_models: input(cx, "Search models"),
            composer_projects: input(cx, "Search projects"),
            context_limit: input(cx, "Default"),
            input_limit: input(cx, "Default"),
            output_limit: input(cx, "Default or auto"),
            prompt: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .placeholder("Ask a question · / commands · @ attach files")
                    .auto_grow(1, 4)
                    .submit_on_enter(true)
            }),
        };
        cx.subscribe_in(
            &fields.prompt,
            window,
            |this, input, event, window, cx| match event {
                InputEvent::PressEnter { shift: false, .. } => this.submit(window, cx),
                InputEvent::Change => this.prompt_changed(&input.read(cx).value(), cx),
                InputEvent::Focus | InputEvent::Blur => cx.notify(),
                InputEvent::PressEnter { shift: true, .. } => {}
            },
        )
        .detach();
        let desktop = cx.weak_entity();
        let slash_keys = cx.intercept_keystrokes(move |event, window, cx| {
            if matches!(
                event.keystroke.key.as_str(),
                "up" | "down" | "tab" | "escape"
            ) {
                let _ = desktop.update(cx, |this, cx| {
                    this.navigate_slash_menu(&event.keystroke, window, cx);
                });
            }
        });
        cx.subscribe(&fields.model_search, |_, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        cx.subscribe(&fields.provider_search, |_, _, event, cx| {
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
        let plan_revision_input = cx
            .new(|cx| InputState::new(window, cx).placeholder("Describe requested changes to the plan"));
        cx.subscribe(&plan_revision_input, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            } else if matches!(event, InputEvent::PressEnter { .. })
                && let Some(plan_id) = this.revising_plan.clone()
            {
                let feedback = this.plan_revision_input.read(cx).value();
                let trimmed = feedback.trim().to_owned();
                if !trimmed.is_empty() {
                    this.resolve_plan(
                        plan_id,
                        optimal::planning::PlanAction::RequestRevision { feedback: trimmed },
                        cx,
                    );
                }
            }
        })
        .detach();
        let this = Self {
            question_drafts: BTreeMap::new(),
            connection,
            runtime,
            channel,
            fields,
            draft_has_text: false,
            attachments: Vec::new(),
            attachment_picker_open: false,
            attachment_menu_dismissed: false,
            at_selection: 0,
            workspace_files_owner: String::new(),
            workspace_files: Vec::new(),
            workspace_files_loading: false,
            _slash_keys: slash_keys,
            slash_selection: None,
            plan_mode: false,
            sessions: Vec::new(),
            sessions_loaded: false,
            session_poll_scheduled: false,
            prepared_draft: None,
            auto_select_session: true,
            deleting_sessions: BTreeSet::new(),
            projects: projects::Projects::new(current.clone()),
            selected: None,
            hovered_tab: None,
            open_sessions: Vec::new(),
            transcript: Transcript::default(),
            conversation_rows: Vec::new(),
            history: Default::default(),
            history_limit: history::page_size(),
            history_requests: HashMap::new(),
            history_cache: Default::default(),
            history_bookmarks: Default::default(),
            expanded_thinking: BTreeSet::new(),
            expanded_prompts: BTreeSet::new(),
            expanded_turns: BTreeSet::new(),
            expanded_commands: HashSet::new(),
            copied_prompt: None,
            list: Self::conversation_list(),
            transcript_dirty_from: None,
            transcript_wheel: Default::default(),
            project_scroll: Default::default(),
            tree_scroll: Default::default(),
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
            model_picker_focus: None,
            token_limits_open: false,
            new_permissions: Permissions::FullControl,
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
            status_shimmer: cx.new(|_| {
                view::ShimmerText::new(
                    FontWeight::MEDIUM,
                    px(13.5),
                    px(18.),
                    theme::MUTED,
                    theme::TEXT,
                    theme::TEXT,
                )
            }),
            drafting_shimmer: cx.new(|_| {
                view::ShimmerText::new(
                    FontWeight::NORMAL,
                    px(13.5),
                    px(19.),
                    theme::MUTED,
                    theme::TEXT,
                    theme::MUTED,
                )
            }),
            thinking_shimmer: cx.new(|_| {
                view::ShimmerText::new(
                    FontWeight::MEDIUM,
                    px(theme::UI_FONT_SIZE),
                    px(20.),
                    theme::MUTED,
                    theme::TEXT,
                    theme::MUTED,
                )
            }),
            task_spinner: cx.new(|_| planning::TaskSpinner::default()),
            focus: FocusScopes {
                sessions: cx.focus_handle(),
                right: cx.focus_handle(),
                conversation: cx.focus_handle(),
                preview: cx.focus_handle(),
            },
            files: files::Files::new(window, cx),
            workspace: current,
            model: "baidu/ernie-5.5-flash-preview:free".into(),
            provider: optimal::providers::default_provider(),
            catalog_provider: optimal::providers::default_provider(),
            providers: optimal::providers::list(),
            copilot_signing_in: false,
            copilot_code: None,
            provider_picker_open: false,
            operation_open: false,
            operation_running: false,
            operation_result: None,
            models: Vec::new(),
            reasoning_models: BTreeMap::new(),
            context_windows: BTreeMap::new(),
            models_loading: true,
            credential: String::new(),
            detail: None,
            detail_item: None,
            inline_diffs: diff_view::InlineDiffs::default(),
            detail_loading: false,
            detail_requested: None,
            artifact: None,
            artifact_loading: false,
            expanded_run_summaries: BTreeSet::new(),
            live_tool_shimmers: HashMap::new(),
            run_summary_scroll: Default::default(),
            undoing_run: None,
            diff_preview: None,
            plan_preview: None,
            plan_contents: HashMap::new(),
            revising_plan: None,
            plan_revision_input,
            resolving_plan: None,
            terminal_open: false,
            terminal_height: motion::TERMINAL_DEFAULT_HEIGHT,
            terminal: None,
            notice: None,
            smoke,
            smoke_started: false,
            preview_renders: 0,
            smoke_rendered_rows: RefCell::default(),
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
            let _ = channel.send(Update::Reply(reply, Box::new(result))).await;
        });
    }

    fn set_draft(&mut self, value: String, window: &mut Window, cx: &mut Context<Self>) {
        let cursor = value.len();
        self.set_draft_with_cursor(value, cursor, window, cx);
    }

    pub(super) fn set_draft_with_cursor(
        &mut self,
        value: String,
        cursor: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prompt_changed(&value, cx);
        self.fields.prompt.update(cx, |input, cx| {
            let offset = cursor.min(value.len());
            input.set_value(value, window, cx);
            if offset > 0 && input.focus_handle(cx).is_focused(window) {
                let pos = input.text().offset_to_position(offset);
                input.set_cursor_position(pos, window, cx);
            }
        });
    }

    fn connect_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.feed.cancel();
        self.feed = CancellationToken::new();
        self.cursor = Arc::new(AtomicI64::new(if self.history.seeded {
            self.transcript.cursor
        } else {
            -1
        }));
        self.generation += 1;
        self.transcript.disconnected();
        self.sync_transcript_list(self.conversation_rows.len(), false);
        self.files.reset(window, cx);
        self.feed_notice = None;
        self.connected = false;
        self.artifact_loading = false;
        self.detail_loading = false;
        self.detail_requested = None;
        self.populate();
        self.populate_token_limits(window, cx);
        if self.right_pane == RightPane::Files {
            self.load_workspace_root();
        }
        if let Some(key) = self.selected.clone() {
            self.mark_history_smoke_open();
            self.spawn_feed(key);
        }
    }

    fn forget_session(
        &mut self,
        session: &str,
        refresh_list: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.history_cache.retain(|key| key.session != session);
        self.history_bookmarks
            .retain(|(key, _)| key.session != session);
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
        if refresh_list {
            self.send(Request::List, Reply::List);
        }
    }

    fn populate(&mut self) {
        if let Some(config) = self.selected_config() {
            let workspace = config.workspace.clone();
            let model = config.model.clone();
            let provider = config.provider.clone();
            self.workspace = workspace;
            self.model = model;
            if self.provider != provider {
                self.provider = provider;
                self.use_catalog(self.provider.clone());
            }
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
        let around = self.history.bookmark.map(|anchor| anchor.sequence);
        let limit = self.history_limit;
        self.runtime.spawn(async move {
            tokio::select! {
                () = cancellation.cancelled() => (),
                () = listen(connection, key, generation, channel, cursor, around, limit) => (),
            }
        });
    }

    fn prompt_locked(&self) -> bool {
        self.submitting
            || self.pending_prompt.is_some()
            || self
                .selected
                .as_ref()
                .is_some_and(|key| self.deleting_sessions.contains(&key.session))
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_pending_questions() {
            return;
        }
        let text = self.fields.prompt.read(cx).value().to_string();
        if self.submit_slash_command(&text, window, cx) {
            return;
        }
        if self.attachment_menu_open(window, cx) {
            self.accept_selected_at_item(window, cx);
            return;
        }
        let directives = optimal::protocol::desktop::parse_prompt_directives(&text);
        let plan_turn = self.plan_mode || directives.plan;
        if self.prompt_locked()
            || self.attachment_picker_open
            || (directives.text.is_empty() && self.attachments.is_empty())
        {
            return;
        }
        if self.transcript.activity.active && (plan_turn || !self.attachments.is_empty()) {
            self.notice = Some(
                if plan_turn {
                    "Finish or stop the active run before sending a planning prompt."
                } else {
                    "Finish or stop the active run before sending attachments."
                }
                .into(),
            );
            cx.notify();
            return;
        }
        if !self.transcript.activity.active
            && self.smoke.is_none()
            && self.provider == optimal::providers::DEFAULT_PROVIDER
            && self.model != "optimal/demo"
            && let Err(error) =
                optimal::providers::validate_bundled_chat_model(&self.provider, &self.model)
        {
            self.notice = Some(error.to_string());
            self.use_catalog(self.provider.clone());
            if !self.model_picker_open {
                self.toggle_model_picker(window, cx);
            }
            cx.notify();
            return;
        }
        let id = self.next_local_prompt;
        self.next_local_prompt -= 1;
        let prompt = AttachedPrompt {
            text: directives.text,
            attachments: std::mem::take(&mut self.attachments),
        };
        self.pending_prompt = Some((id, prompt.clone(), plan_turn));
        self.plan_mode = false;
        let mut message = prompt.message();
        message.metadata.plan = plan_turn;
        self.local_prompts.push(TranscriptItem {
            id,
            event_id: id,
            sequence: self.transcript.cursor,
            run_id: None,
            bytes: 0,
            message,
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
        self.send_prompt_with_plan(key, prompt, plan_turn, cx);
    }

    fn send_prompt_with_plan(
        &mut self,
        key: SessionKey,
        prompt: AttachedPrompt,
        plan_mode: bool,
        cx: &mut Context<Self>,
    ) {
        self.submitting = true;
        let request = if self.transcript.activity.active
            && !plan_mode
            && prompt.attachments.is_empty()
        {
            Request::Steer {
                key: key.clone(),
                text: prompt.text,
            }
        } else {
            Request::Start {
                key: key.clone(),
                input: Self::start_prompt(prompt, plan_mode),
            }
        };
        self.send(request, Reply::Prompt(key));
        cx.notify();
    }

    fn start_prompt(prompt: AttachedPrompt, plan_mode: bool) -> Start {
        if !prompt.attachments.is_empty() {
            Start::Attached {
                prompt,
                plan: plan_mode,
            }
        } else if plan_mode {
            Start::Plan { text: prompt.text }
        } else {
            Start::Prompt { text: prompt.text }
        }
    }

    fn restore_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((id, mut prompt, was_plan)) = self.pending_prompt.take()
            && let Some(index) = self.local_prompts.iter().position(|prompt| prompt.id == id)
        {
            self.local_prompts.remove(index);
            self.sync_transcript_list(self.conversation_rows.len(), false);
            self.motion.cancel_prompt();
            self.expanded_prompts.remove(&id);
            let draft = self.fields.prompt.read(cx).value();
            if !draft.is_empty() {
                if !prompt.text.is_empty() {
                    prompt.text.push_str("\n\n");
                }
                prompt.text.push_str(&draft);
            }
            if was_plan {
                self.plan_mode = true;
            }
            self.attachments = prompt.attachments;
            self.set_draft(prompt.text, window, cx);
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
            provider: self.provider.clone(),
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
        if self.history_has_newer() {
            self.request_latest();
            cx.notify();
            return;
        }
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
                self.refresh_provider_catalog();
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
        match optimal::credentials::store_provider(&self.catalog_provider, &key) {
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

    fn use_catalog(&mut self, provider: String) {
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

    fn refresh_provider_catalog(&mut self) {
        let provider = self.catalog_provider.clone();
        self.models_loading = true;
        self.send(
            Request::ProviderSettings {
                provider: provider.clone(),
            },
            Reply::Settings(provider),
        );
    }

    fn connect_copilot(&mut self, cx: &mut Context<Self>) {
        if self.copilot_signing_in {
            return;
        }
        self.copilot_signing_in = true;
        let channel = self.channel.clone();
        self.runtime.spawn(async move {
            let result = async {
                let flow = optimal::providers::copilot::start().await?;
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

    fn run_provider_operation(&mut self, cx: &mut Context<Self>) {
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
            operation: optimal::providers::Operation,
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

    fn handle(&mut self, update: Update, window: &mut Window, cx: &mut Context<Self>) {
        match update {
            Update::CopilotCode(url, code) => {
                self.copilot_code = Some((url, code));
                cx.notify();
            }
            Update::CopilotConnected(result) => {
                self.copilot_signing_in = false;
                self.copilot_code = None;
                match result {
                    Ok(()) => {
                        self.notice = Some("GitHub Copilot credentials saved.".into());
                        if self.catalog_provider == "github-copilot" {
                            self.refresh_provider_catalog();
                        }
                    }
                    Err(error) => self.notice = Some(error),
                }
                cx.notify();
            }
            Update::HistoryRetry(epoch) if epoch == self.generation => (),
            Update::SessionPoll => {
                self.session_poll_scheduled = false;
                if self.any_background_session_active() {
                    self.send(Request::List, Reply::List);
                    self.ensure_session_poll(cx);
                }
            }
            Update::WorkspaceFiles { workspace, files } => {
                if self.workspace_files_owner == workspace {
                    self.workspace_files = files;
                    self.workspace_files_loading = false;
                    cx.notify();
                }
            }
            Update::Reply(Reply::History(key, epoch, cursor), result) => {
                self.apply_history_reply(key, epoch, cursor, *result);
            }
            Update::Reply(Reply::InlineDiff(epoch, event_id), result) => {
                self.apply_inline_diff(epoch, event_id, *result);
            }
            Update::Reply(Reply::RunDiffArtifact(key, run_id, digest), result) => {
                self.apply_run_diff_artifact(&key, run_id, &digest, *result);
            }
            Update::Reply(Reply::UndoPreview(key, run_id), result) => {
                self.open_undo_preview_dialog(&key, run_id, *result, window, cx);
            }
            Update::Reply(Reply::UndoRun(key, run_id), result) => {
                if !self.handle_background_reply(&Reply::UndoRun(key.clone(), run_id), &result) {
                    self.apply_undo_run_reply(&key, run_id, *result);
                }
            }
            Update::Reply(Reply::ResolvePlan(key, plan_id), result) => {
                self.apply_resolve_plan_reply(&key, &plan_id, *result);
            }
            Update::Reply(Reply::AnswerQuestions(key, id), result) => {
                self.finish_question_submission(&key, id, *result);
            }
            Update::Reply(Reply::PlanArtifact(key, plan_id, digest), result) => {
                self.apply_plan_artifact(&key, &plan_id, &digest, *result);
            }
            Update::Disconnected(epoch, message) if epoch == self.generation => {
                if self.smoke.is_some() {
                    eprintln!("{message}");
                }
                let rows_before = self.conversation_rows.len();
                self.transcript.disconnected();
                self.connected = false;
                self.service_ready = Some(false);
                self.feed_notice = Some(message);
                self.sync_transcript_list(rows_before, false);
            }
            Update::Feed(epoch, frame) if epoch == self.generation => match *frame {
                Frame::SessionUnavailable => {
                    if let Some(key) = self.selected.clone() {
                        self.forget_session(&key.session, true, window, cx);
                    }
                }
                Frame::Error { message } => {
                    if self.smoke.is_some() {
                        eprintln!("History feed: {message}");
                    }
                    self.feed_notice = Some(if message == "invalid IPC packet" {
                        "Restart the Optimal service with the updated optimal.exe to open conversation history.".into()
                    } else {
                        message
                    });
                    self.connected = false;
                    self.feed.cancel();
                }
                frame => {
                    let rows_before = self.conversation_rows.len();
                    match self.apply_feed_frame(frame) {
                        Ok(()) => {
                            if let Some(selected) = self.selected.clone() {
                                let running = self.is_session_running(&selected);
                                self.sync_session_active(&selected, running);
                            }
                            if let Some(summary) = &self.transcript.latest_run_summary {
                                if summary.undone
                                    && self
                                        .diff_preview
                                        .as_ref()
                                        .is_some_and(|preview| preview.run_id == summary.run_id)
                                {
                                    self.close_run_diff_preview();
                                }
                            } else if self.transcript.activity.active && self.diff_preview.is_some()
                            {
                                self.close_run_diff_preview();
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
                                let prepare = matches!(smoke.mode, SmokeMode::Prepare { .. });
                                if matches!(smoke.mode, SmokeMode::Conversation { long: true }) {
                                    self.start_history_smoke(window, cx);
                                } else {
                                    let text = if prepare {
                                        "Write the demo file"
                                    } else {
                                        SMOKE_PROMPT
                                    };
                                    self.submit_smoke_prompt(text, !prepare, window, cx);
                                }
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
                                        && rows >= if long { self.history_limit } else { 2 }
                                        && (!long || self.history.smoke_verified())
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
                                    self.smoke = None;
                                    cx.quit();
                                }
                        }
                        Err(error) => {
                            self.feed_notice = Some(error.to_string());
                            self.feed.cancel();
                            self.feed = CancellationToken::new();
                            self.generation += 1;
                            self.inline_diffs.clear_loading();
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
                    .apply(pending, (*result).map_err(|error| error.message), cx);
            }
            Update::Reply(reply, result) => {
                let result = *result;
                if matches!(&reply, Reply::Settings(id) if id != &self.catalog_provider)
                    || matches!(&reply, Reply::Catalog if self.catalog_provider != "openrouter")
                {
                    return;
                }
                if matches!(&reply, Reply::ProviderOperation | Reply::ProviderJobs) {
                    if matches!(&reply, Reply::ProviderOperation) {
                        self.operation_running = false;
                    }
                    self.operation_result = Some(match result {
                        Ok(Frame::ProviderOperation { result }) => {
                            serde_json::to_string_pretty(&result).unwrap_or_default()
                        }
                        Ok(Frame::ProviderJobs { jobs }) => {
                            serde_json::to_string_pretty(&jobs).unwrap_or_default()
                        }
                        Ok(_) => "Unexpected service reply.".into(),
                        Err(error) => error.message,
                    });
                    cx.notify();
                    return;
                }
                if self.handle_background_reply(&reply, &result) {
                    return;
                }
                if self.smoke.is_some()
                    && matches!(reply, Reply::List | Reply::Configure(..))
                    && let Err(error) = &result
                {
                    eprintln!("Desktop smoke setup: {}", error.message);
                }
                match &reply {
                    Reply::DeleteSession(session) => {
                        self.deleting_sessions.remove(session);
                    }
                    Reply::List => self.sessions_loaded = true,
                    Reply::Settings(_) | Reply::Catalog => self.models_loading = false,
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
                        self.forget_session(&session, false, window, cx);
                    }
                    (Reply::List, Frame::Sessions { mut entries }) => {
                        entries.retain(|entry| {
                            !self.deleting_sessions.contains(&entry.key.session)
                                && (!entry.key.session.starts_with("chat-auto-")
                                    || entry.title.is_some())
                        });
                        self.sync_background_activity(&entries);
                        self.sessions = entries;
                        self.projects.reindex(&self.sessions);
                        if self.any_background_session_active() {
                            self.ensure_session_poll(cx);
                        }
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
                        self.new_permissions = Permissions::FullControl;
                        self.projects.reveal(&configuration.workspace);
                        self.prepared_draft = Some((key.clone(), configuration));
                        if let Some(tab) =
                            self.open_sessions.iter_mut().find(|tab| tab.key.is_none())
                        {
                            tab.key = Some(key.clone());
                        } else {
                            self.show_session_tab(Some(key.clone()));
                        }
                        self.selected = Some(key.clone());
                        self.connect_session(window, cx);
                        if send_draft && let Some((_, prompt, plan_mode)) = self.pending_prompt.clone() {
                            self.send_prompt_with_plan(key, prompt, plan_mode, cx);
                        }
                    }
                    (Reply::Configuration(key, configuration), Frame::Accepted) => {
                        self.model.clone_from(&configuration.model);
                        self.provider.clone_from(&configuration.provider);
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
                        Reply::Settings(_) | Reply::Catalog,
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
                            "API key setup"
                        }
                        .into();
                        self.models = models;
                        self.reasoning_models = reasoning_models;
                        self.context_windows.extend(context_windows);
                    }
                    _ => (),
                }
            }
            _ => (),
        }
    }

    pub(super) fn sync_session_active(&mut self, key: &SessionKey, active: bool) {
        set_session_entry_active(&mut self.sessions, key, active);
    }

    pub(super) fn is_session_running(&self, key: &SessionKey) -> bool {
        if self.selected.as_ref() == Some(key) {
            return self.visible_run_state().is_some()
                || self.submitting
                || self.pending_prompt.is_some();
        }
        if self
            .sessions
            .iter()
            .any(|entry| &entry.key == key && entry.active)
        {
            return true;
        }
        self.is_saved_session_running(key)
    }

    fn any_background_session_active(&self) -> bool {
        self.sessions
            .iter()
            .any(|entry| Some(&entry.key) != self.selected.as_ref() && entry.active)
            || self.any_saved_session_active()
    }

    pub(super) fn ensure_session_poll(&mut self, cx: &mut Context<Self>) {
        if self.session_poll_scheduled || !self.any_background_session_active() {
            return;
        }
        self.session_poll_scheduled = true;
        let channel = self.channel.clone();
        self.runtime.spawn(async move {
            time::sleep(Duration::from_secs(1)).await;
            let _ = channel.send(Update::SessionPoll).await;
        });
        cx.notify();
    }

    fn has_response_tail(&self) -> bool {
        !self.history_has_newer()
            && (self.transcript.preview.is_some()
                || !self.transcript.activity.active_tools.is_empty()
                || (!self.conversation_rows.is_empty()
                    && self.transcript.activity.active
                    && self
                        .transcript
                        .activity
                        .state
                        .is_some_and(|state| state != RunState::Idle)))
    }

    fn sync_transcript_list(&mut self, rows_before: usize, committed: bool) {
        let previous_count = self.list.item_count();
        let tail_count = self.visible_local_prompt_count() + usize::from(self.has_response_tail());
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
                + self.visible_local_prompt_count()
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
            provider: optimal::providers::default_provider(),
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
    around: Option<i64>,
    limit: usize,
) {
    loop {
        let result = async {
            let mut stream = connection.open().await?;
            let after = cursor.load(Ordering::Acquire);
            wire::write(
                &mut stream,
                Request::SubscribeWindow {
                    key: key.clone(),
                    after: (after >= 0).then_some(after),
                    around: (after < 0).then_some(around).flatten(),
                    limit,
                },
            )
            .await?;
            loop {
                let frame = wire::version(wire::read(&mut stream).await?)?;
                let feed_ended = matches!(frame, Frame::Error { .. } | Frame::SessionUnavailable);
                if channel.send(Update::Feed(generation, Box::new(frame))).await.is_err() || feed_ended {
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
        smoke.is_some(),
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
            "GPUI paged a long conversation, preserved its scroll anchor, and rendered the streamed answer."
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
        .with_assets(DesktopAssets)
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
                                windows[0]
                                    .update(cx, |view, _| view.resolve(first, Decision::Allow));
                                windows[1]
                                    .update(cx, |view, _| view.resolve(second, Decision::Deny));
                            }
                            if let [Some(left), Some(right)] = race.decisions {
                                result.set(race.submitted && left == right);
                                break;
                            }
                        }
                    }
                    cx.update(|cx| cx.quit());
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
