use super::*;
pub(crate) enum Reply {
    List,
    DeleteSession(String),
    Configure(SessionKey, SessionConfig, bool),
    Prompt(SessionKey),
    Control(SessionKey),
    Resolve(SessionKey),
    Settings(String),
    PickerCatalog(String),
    ConfiguredProviders,
    CatalogReset,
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
    ContextSnapshot(SessionKey, u64),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RightPane {
    None,
    Files,
}

#[derive(Clone, Copy)]
pub(crate) enum ConversationRow {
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
    QuestionCard {
        id: i64,
        sequence: i64,
    },
}

#[derive(Clone)]
pub(crate) struct Smoke {
    pub(crate) mode: SmokeMode,
    pub(crate) done: Rc<Cell<bool>>,
}

#[derive(Clone)]
pub(crate) enum SmokeMode {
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
pub(crate) struct Race {
    pub(crate) pending: [Option<i64>; 2],
    pub(crate) decisions: [Option<(i64, Decision)>; 2],
    pub(crate) submitted: bool,
}

pub(crate) enum Update {
    CredentialChanged {
        provider: String,
        result: Result<bool, String>,
    },
    Automation(String),
    Reply(Reply, Box<std::result::Result<Frame, ReplyError>>),
    Feed(u64, Box<Frame>),
    Disconnected(u64, String),
    HistoryRetry(u64),
    SessionPoll,
    WorkspaceFiles {
        workspace: String,
        files: Vec<String>,
    },
    #[cfg(windows)]
    CopilotCode(String, String),
    #[cfg(windows)]
    CopilotConnected(std::result::Result<(), String>),
}

pub(crate) struct ReplyError {
    pub(crate) message: String,
    pub(crate) unavailable: bool,
}

pub(crate) struct Fields {
    pub(crate) key: Entity<Input>,
    pub(crate) chat_search: Entity<InputState>,
    pub(crate) model_search: Entity<InputState>,
    pub(crate) provider_search: Entity<InputState>,
    #[cfg(windows)]
    pub(crate) workflow_name: Entity<InputState>,
    #[cfg(windows)]
    pub(crate) workflow_prompt: Entity<InputState>,
    #[cfg(windows)]
    pub(crate) workflow_minutes: Entity<InputState>,
    pub(crate) operation: Entity<InputState>,
    pub(crate) composer_models: Entity<InputState>,
    pub(crate) composer_projects: Entity<InputState>,
    pub(crate) context_limit: Entity<InputState>,
    pub(crate) input_limit: Entity<InputState>,
    pub(crate) output_limit: Entity<InputState>,
    pub(crate) prompt: Entity<TextareaState>,
}

pub(crate) struct FocusScopes {
    pub(crate) sessions: FocusHandle,
    pub(crate) right: FocusHandle,
    pub(crate) conversation: FocusHandle,
    pub(crate) preview: FocusHandle,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Permissions {
    #[cfg(unix)]
    #[default]
    ReadOnly,
    ShellOff,
    ShellOn,
    #[cfg_attr(windows, default)]
    FullControl,
}

pub(crate) struct Desktop {
    pub(crate) question_drafts: BTreeMap<i64, questions::Draft>,
    pub(crate) connection: Connection,
    pub(crate) runtime: Handle,
    pub(crate) channel: mpsc::Sender<Update>,
    pub(crate) fields: Fields,
    pub(crate) draft_has_text: bool,
    pub(crate) attachments: Vec<PromptAttachment>,
    pub(crate) inline_file_tags: std::collections::HashSet<String>,
    pub(crate) attachment_picker_open: bool,
    pub(crate) attachment_menu_dismissed: bool,
    pub(crate) at_selection: usize,
    pub(crate) workspace_files_owner: String,
    pub(crate) workspace_files: Vec<String>,
    pub(crate) workspace_files_loading: bool,
    pub(crate) _slash_keys: gpui_kit::Subscription,
    pub(crate) slash_selection: Option<usize>,
    pub(crate) plan_mode: bool,
    pub(crate) sessions: Vec<SessionEntry>,
    pub(crate) sessions_loaded: bool,
    pub(crate) session_poll_scheduled: bool,
    pub(crate) prepared_draft: Option<(SessionKey, SessionConfig)>,
    pub(crate) auto_select_session: bool,
    pub(crate) deleting_sessions: BTreeSet<String>,
    pub(crate) projects: projects::Projects,
    pub(crate) selected: Option<SessionKey>,
    pub(crate) hovered_tab: Option<Option<SessionKey>>,
    pub(crate) open_sessions: Vec<sessions::SessionTab>,
    pub(crate) transcript: Transcript,
    pub(crate) conversation_rows: Vec<ConversationRow>,
    pub(crate) history: history::WindowState,
    pub(crate) history_limit: usize,
    pub(crate) history_requests: HashMap<SessionKey, u64>,
    pub(crate) history_cache: std::collections::VecDeque<SessionKey>,
    pub(crate) history_bookmarks: std::collections::VecDeque<(SessionKey, history::Anchor)>,
    pub(crate) expanded_thinking: BTreeSet<i64>,
    pub(crate) expanded_prompts: BTreeSet<i64>,
    pub(crate) expanded_turns: BTreeSet<i64>,
    pub(crate) expanded_commands: HashSet<String>,
    pub(crate) copied_prompt: Option<i64>,
    pub(crate) list: ListState,
    pub(crate) transcript_dirty_from: Option<usize>,
    pub(crate) transcript_wheel: scroll::Wheel,
    pub(crate) project_scroll: scroll::PaneScroll,
    pub(crate) tree_scroll: scroll::PaneScroll,
    pub(crate) models_scroll: scroll::PaneScroll,
    pub(crate) composer_models_scroll: scroll::PaneScroll,
    pub(crate) composer_projects_scroll: scroll::PaneScroll,
    pub(crate) generation: u64,
    pub(crate) feed: CancellationToken,
    pub(crate) cursor: Arc<AtomicI64>,
    pub(crate) connected: bool,
    pub(crate) feed_notice: Option<String>,
    pub(crate) service_ready: Option<bool>,
    pub(crate) submitting: bool,
    pub(crate) pending_prompt: Option<(i64, AttachedPrompt, bool)>,
    pub(crate) local_prompts: Vec<TranscriptItem>,
    pub(crate) next_local_prompt: i64,
    pub(crate) model_picker_open: bool,
    pub(crate) model_picker_focus: Option<FocusHandle>,
    pub(crate) composer_model_popover_open: bool,
    pub(crate) composer_model_highlight: usize,
    pub(crate) token_limits_open: bool,
    pub(crate) new_permissions: Permissions,
    pub(crate) new_tokens: TokenLimits,
    pub(crate) new_reasoning: ReasoningSetting,
    pub(crate) sessions_open: bool,
    pub(crate) sidebar_search_open: bool,
    pub(crate) right_pane: RightPane,
    pub(crate) layout: Option<motion::Layout>,
    pub(crate) pane_widths: motion::PaneWidths,
    pub(crate) motion: motion::DesktopMotion,
    pub(crate) prompt_ripple: Entity<composer::PromptRipple>,
    pub(crate) status_loader: Entity<view::StatusLoader>,
    pub(crate) status_shimmer: Entity<view::ShimmerText>,
    pub(crate) drafting_shimmer: Entity<view::ShimmerText>,
    pub(crate) thinking_shimmer: Entity<view::ShimmerText>,
    pub(crate) live_tool_shimmers: HashMap<String, Entity<view::ShimmerText>>,
    pub(crate) task_spinner: Entity<planning::TaskSpinner>,
    pub(crate) focus: FocusScopes,
    pub(crate) files: files::Files,
    pub(crate) workspace: String,
    pub(crate) model: String,
    pub(crate) provider: String,
    pub(crate) catalog_provider: String,
    pub(crate) providers: Vec<optimal_providers::ProviderInfo>,
    #[cfg(windows)]
    pub(crate) copilot_signing_in: bool,
    #[cfg(windows)]
    pub(crate) copilot_code: Option<(String, String)>,
    pub(crate) provider_picker_open: bool,
    pub(crate) automation_open: bool,
    pub(crate) automation_result: String,
    pub(crate) operation_open: bool,
    pub(crate) operation_running: bool,
    pub(crate) operation_result: Option<String>,
    pub(crate) models: Vec<String>,
    pub(crate) reasoning_models: BTreeMap<String, ReasoningCapabilities>,
    pub(crate) context_windows: BTreeMap<String, u64>,
    pub(crate) model_info: BTreeMap<String, optimal_providers::ModelDisplayInfo>,
    pub(crate) configured_providers: Vec<String>,
    pub(crate) provider_catalogs: BTreeMap<String, model_picker::recent::ProviderCatalog>,
    pub(crate) recent_models: Vec<model_picker::recent::RecentModel>,
    pub(crate) models_loading: bool,
    pub(crate) credential: String,
    pub(crate) key_pending: bool,
    pub(crate) has_saved_key: bool,
    pub(crate) detail: Option<(i64, i64)>,
    pub(crate) detail_item: Option<Arc<TranscriptItem>>,
    pub(crate) inline_diffs: diff_view::InlineDiffs,
    pub(crate) detail_loading: bool,
    pub(crate) detail_requested: Option<i64>,
    pub(crate) artifact: Option<Arc<str>>,
    pub(crate) artifact_loading: bool,
    pub(crate) expanded_run_summaries: BTreeSet<i64>,
    pub(crate) run_summary_scroll: scroll::PaneScroll,
    pub(crate) undoing_run: Option<i64>,
    pub(crate) diff_preview: Option<run_summary::DiffPreview>,
    pub(crate) plan_preview: Option<planning::PlanPreview>,
    pub(crate) context_preview: Option<context_view::ContextViewState>,
    pub(crate) plan_contents: HashMap<String, String>,
    pub(crate) revising_plan: Option<String>,
    pub(crate) plan_revision_input: Entity<InputState>,
    pub(crate) resolving_plan: Option<String>,
    pub(crate) terminal_open: bool,
    pub(crate) terminal_height: f32,
    pub(crate) terminal: Option<Entity<terminal::TerminalPane>>,
    pub(crate) notice: Option<String>,
    pub(crate) smoke: Option<Smoke>,
    pub(crate) smoke_started: bool,
    pub(crate) preview_renders: usize,
    pub(crate) smoke_rendered_rows: RefCell<BTreeSet<usize>>,
}
