mod panels;
mod resize;
mod shell;
mod shortcuts;
pub(crate) use crate::app::{
    ConversationRow, Desktop, Reply, RightPane, SmokeMode, attachments, code_view, diff_view,
    history::RowMeasurement,
    markdown::{Markdown, MarkdownRole},
    motion::{
        COMPACT_WIDTH, Dock, Entrances, Layout, MAX_RIGHT_WIDTH, MAX_SESSIONS_WIDTH,
        MAX_TERMINAL_HEIGHT, MIN_CONVERSATION_WIDTH, MIN_PREVIEW_WIDTH, MIN_RIGHT_WIDTH,
        MIN_SESSIONS_WIDTH, MIN_TERMINAL_HEIGHT, MotionFrame, MotionKey, SESSIONS_WIDTH,
        SPLIT_WIDTH, TERMINAL_DEFAULT_HEIGHT, collapsible, reveal, rotating_chevron,
    },
    theme::*,
};
pub(crate) use crate::rendering::{status::*, tool_calls::*, transcript::*};
use crate::services::computer_control::ActiveControl;
pub(crate) use gpui_kit::base::{
    InteractiveElementExt, ResizeHandleContext, ResizeHandleState, SelectableText, Tab, Tabs,
};
pub(crate) use gpui_kit::component::{
    Disableable, Selectable, Sizable,
    button::{Button, ButtonVariants},
    input::Input,
    menu::{DropdownMenu, PopupMenuItem},
    resizable::resize_handle,
    tooltip::Tooltip,
};
pub(crate) use gpui_kit::{
    App, Axis, Bounds, BoxShadow, ClickEvent, Context, Div, DragMoveEvent, Entity, FocusHandle,
    Focusable, Font, FontWeight, Hsla, IntoElement, KeyDownEvent, ObjectFit, Pixels, Render, Rgba,
    ShapedLine, SharedString, TextRun, Window, WindowControlArea, canvas, div, fill, img, list,
    point, prelude::*, px, rgb, rgba, size,
};
pub(crate) use optimal_core::{
    agent::RunState,
    model::{Content, Role, ToolCall},
    presentation::{StatusTone, tool_status},
    tools::Decision,
};
pub(crate) use optimal_runtime::protocol::desktop::{Request, TranscriptItem};
pub(crate) use panels::faded_title;
use panels::*;
use resize::*;
pub(crate) use std::{
    cell::Cell,
    f32::consts::PI,
    path::Path,
    rc::Rc,
    time::{Duration, Instant},
};

pub(crate) const CONVERSATION_WIDTH: f32 = 744.;
pub(crate) const SESSIONS_INSET: f32 = 5.;
pub(crate) const CAPTION_BUTTON_WIDTH: f32 = 46.;
pub(crate) const LOADER_FRAME_MS: u64 = 33;
pub(crate) const SHIMMER_CYCLE_SECS: f32 = 1.75;

#[cfg(test)]
mod prompt_preview_tests {
    use super::*;

    #[test]
    fn short_prompts_are_not_capped() {
        assert_eq!(collapsed_prompt_preview("Fix the build error."), None);
        assert_eq!(
            collapsed_prompt_preview("Line 1\nLine 2\nLine 3\nLine 4\nLine 5"),
            None
        );
    }

    #[test]
    fn multiline_prompts_are_capped_with_ellipsis() {
        let long = (1..=12)
            .map(|i| format!("- Rule number {i} for testing"))
            .collect::<Vec<_>>()
            .join("\n");
        let preview = collapsed_prompt_preview(&long).expect("expected capped preview");
        assert!(preview.ends_with('…'));
        assert!(preview.lines().count() <= PROMPT_MAX_LINES);
        assert!(preview.contains("Rule number 1"));
        assert!(!preview.contains("Rule number 12"));
    }

    #[test]
    fn single_long_paragraph_breaks_cleanly_on_utf8_word_boundary() {
        let long = "Inspect the workspace carefully and verify every detail — ".repeat(15);
        let preview = collapsed_prompt_preview(&long).expect("expected capped preview");
        assert!(preview.ends_with('…'));
        assert!(preview.chars().count() <= PROMPT_MAX_CHARS + 1);
    }

    #[test]
    fn status_loader_keeps_all_sixteen_dots_within_visible_alpha_bounds() {
        for step in 0..8 {
            let alphas = status_loader_alphas(step as f32 * 0.25);
            assert!(alphas.iter().all(|&alpha| (0x2a..=0xf0).contains(&alpha)));
            assert!(alphas.iter().max() > alphas.iter().min());
        }
    }

    #[test]
    fn formats_worked_duration_labels() {
        assert_eq!(format_worked_duration(450), "<1s");
        assert_eq!(format_worked_duration(42_000), "42s");
        assert_eq!(format_worked_duration(458_000), "7m 38s");
        assert_eq!(format_worked_duration(3_900_000), "1h 5m");
    }

    #[test]
    fn shimmer_loops_seamlessly_with_soft_bell_falloff() {
        let width = 120.0;
        for x in [0.0, 30.0, 60.0, 90.0, 120.0] {
            assert_eq!(shimmer_intensity(x, width, 0.0), 0.0);
            assert!(shimmer_intensity(x, width, 0.9999) < 1e-4);
        }
        let center = shimmer_intensity(60.0, width, 0.5);
        assert!((center - 1.0).abs() < 1e-5);
        let left = shimmer_intensity(40.0, width, 0.5);
        let right = shimmer_intensity(80.0, width, 0.5);
        assert!((left - right).abs() < 1e-5);
        assert!(left > 0.0 && left < center);
    }

    #[test]
    fn shimmer_animates_only_actively_running_states() {
        for active_state in [
            RunState::PreparingContext,
            RunState::WaitingForModel,
            RunState::StreamingResponse,
            RunState::ValidatingTools,
            RunState::ExecutingTools,
            RunState::RecordingResults,
        ] {
            assert!(is_active_execution_state(active_state));
        }
        for inactive_or_paused in [
            RunState::Idle,
            RunState::AwaitingApproval,
            RunState::WaitingForUser,
            RunState::Completed,
            RunState::Cancelled,
            RunState::Interrupted,
            RunState::Failed,
            RunState::LimitReached,
        ] {
            assert!(!is_active_execution_state(inactive_or_paused));
            assert_eq!(
                visible_activity_state(false, true, Some(inactive_or_paused)),
                None
            );
        }
        assert_eq!(
            visible_activity_state(true, true, Some(RunState::Completed)),
            Some(RunState::WaitingForUser)
        );
        assert_eq!(
            visible_activity_state(false, true, Some(RunState::StreamingResponse)),
            Some(RunState::StreamingResponse)
        );
        assert_eq!(
            visible_activity_state(false, false, Some(RunState::StreamingResponse)),
            None
        );
    }

    #[test]
    fn lerp_color_stays_between_muted_and_peak_white() {
        let base_hsla: Hsla = rgb(MUTED).into();
        let peak_hsla: Hsla = rgb(TEXT).into();
        let at_zero = lerp_rgb_hex(MUTED, TEXT, 0.0);
        let at_one = lerp_rgb_hex(MUTED, TEXT, 1.0);
        assert!((at_zero.l - base_hsla.l).abs() < 1e-3);
        assert!((at_one.l - peak_hsla.l).abs() < 1e-3);
    }

    #[test]
    fn notice_tone_and_label_classify_cancelled_limits_and_loops() {
        assert_eq!(format_notice_label("run cancelled".into()), "Run cancelled");
        assert_eq!(
            format_notice_label("Repeated tool call blocked".into()),
            "Repeated tool call blocked"
        );
        assert_eq!(notice_tone("run cancelled"), NoticeTone::Warning);
        assert_eq!(
            notice_tone("Run limit reached. Send a follow-up to use the saved results."),
            NoticeTone::Warning
        );
        assert_eq!(
            notice_tone("Repeated tool call blocked"),
            NoticeTone::Warning
        );
        assert_eq!(notice_tone("Compacting context (1/2)"), NoticeTone::Info);
        assert_eq!(
            notice_tone("Request failed: service unavailable"),
            NoticeTone::Error
        );
    }
}
