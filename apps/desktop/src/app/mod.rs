mod actions;
mod lifecycle;
mod navigation;
mod settings;
mod smoke;
mod state;
mod updates;
pub(crate) use crate::components::input;
pub(crate) use crate::components::motion;
pub(crate) use crate::components::scroll;
pub(crate) use crate::features::attachments;
pub(crate) use crate::features::composer;
pub(crate) use crate::features::context_view;
pub(crate) use crate::features::files;
pub(crate) use crate::features::history;
pub(crate) use crate::features::model_picker;
pub(crate) use crate::features::planning;
pub(crate) use crate::features::projects;
pub(crate) use crate::features::questions;
pub(crate) use crate::features::run_summary;
pub(crate) use crate::features::sessions;
pub(crate) use crate::features::terminal;
pub(crate) use crate::rendering::code as code_view;
pub(crate) use crate::rendering::diff as diff_view;
pub(crate) use crate::rendering::markdown;
pub(crate) use crate::services::connection;
use crate::services::feed::listen;
use crate::theme::assets::DesktopAssets;
pub(crate) use crate::{rendering::status as view, theme};
use anyhow::{Context as _, Result, bail, ensure};
use connection::Connection;
use gpui_kit::component::input::{InputEvent, InputState, RopeExt, TextareaState};
use gpui_kit::{
    App, AppContext, AsyncApp, Bounds, Context, Entity, FocusHandle, Focusable, FollowMode,
    FontWeight, ListState, Window, WindowBackgroundAppearance, WindowBounds, WindowOptions, px,
    size,
};
use input::{Input, Submitted};
pub use lifecycle::run;
use optimal_core::{
    agent::RunState,
    model::{Content, ReasoningCapabilities, ReasoningSetting, Role, TokenLimits},
    tools::Decision,
};
pub(crate) use optimal_runtime::{
    protocol::desktop::{
        self as wire, AttachedPrompt, Frame, PromptAttachment, Request, SessionConfig,
        SessionEntry, SessionKey, Start, Transcript, TranscriptItem,
    },
    service,
};
pub(crate) use state::*;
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
pub(crate) const SMOKE_PROMPT: &str = "Check the service connection.";
const SMOKE_DRAFT: &str = "This draft was entered while the prompt was sending.";

impl Permissions {
    pub(crate) fn apply(self, config: &mut SessionConfig) {
        let has_workspace = !config.workspace.is_empty()
            && (cfg!(windows)
                || self == Self::ShellOff
                || (cfg!(target_os = "linux") && self == Self::ShellOn));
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
    fn composer_modes_respect_platform_permissions() {
        let mut config = SessionConfig {
            tokens: Default::default(),
            reasoning: Default::default(),
            workspace: "workspace".into(),
            model: "model".into(),
            provider: optimal_providers::default_provider(),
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
            assert_eq!(
                config.allow_write,
                cfg!(windows)
                    || mode == Permissions::ShellOff
                    || (cfg!(target_os = "linux") && mode == Permissions::ShellOn)
            );
            assert_eq!(config.allow_shell, config.allow_write && shell);
            assert_eq!(config.full_control, cfg!(windows) && full_control);
        }
        assert_eq!(config.protected, ["private.txt"]);
        Permissions::default().apply(&mut config);
        assert_eq!(
            config.allow_write && config.allow_shell && config.full_control,
            cfg!(windows)
        );
        assert_eq!(
            Permissions::default() == Permissions::FullControl,
            cfg!(windows)
        );
        #[cfg(unix)]
        assert!(!config.allow_write && !config.allow_shell && !config.full_control);
        config.workspace.clear();
        Permissions::FullControl.apply(&mut config);
        assert!(!config.allow_write && !config.allow_shell && !config.full_control);
    }

    #[test]
    fn a_model_change_resets_reasoning_and_model_specific_token_caps() {
        use optimal_core::model::ReasoningEffort;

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

pub(crate) fn refresh_transcript_rows(list: &ListState, start: usize, after: usize) {
    let before = list.item_count();
    let retained = before.min(after);
    if start < retained {
        list.remeasure_items(start..retained);
    }
    if before != after {
        list.splice(retained..before, after - retained);
    }
}
