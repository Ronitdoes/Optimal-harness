mod charts;
mod render;

use crate::app::{Desktop, Reply, ReplyError, files::Load, scroll, theme::*};
use gpui_kit::{ClipboardItem, Context, SharedString, Window};
use optimal_core::agent::ContextCategory;
use optimal_runtime::protocol::desktop::{ContextSnapshot, Frame, Request, SessionKey};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum ChartMode {
    #[default]
    Added,
    Total,
    Cache,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum ViewMode {
    #[default]
    Visual,
    Raw,
}

pub(crate) struct ContextViewState {
    pub(crate) data: Load<ContextSnapshot>,
    pub(crate) chart_mode: ChartMode,
    pub(crate) view_mode: ViewMode,
    pub(crate) selected_category: Option<ContextCategory>,
    pub(crate) hovered_category: Option<ContextCategory>,
    pub(crate) hovered_setup: bool,
    pub(crate) expanded_rows: BTreeSet<String>,
    pub(crate) selected_tool: Option<String>,
    pub(crate) hovered_bar: Option<usize>,
    pub(crate) scroll: scroll::PaneScroll,
    pub(crate) raw_scroll: scroll::PaneScroll,
    pub(crate) tool_detail_scroll: scroll::PaneScroll,
    pub(crate) request_seq: u64,
    pub(crate) raw_json: Option<SharedString>,
}

impl ContextViewState {
    pub(crate) fn new(request_seq: u64) -> Self {
        Self {
            data: Load::Pending(request_seq),
            chart_mode: ChartMode::Added,
            view_mode: ViewMode::Visual,
            selected_category: None,
            hovered_category: None,
            hovered_setup: false,
            expanded_rows: BTreeSet::new(),
            selected_tool: None,
            hovered_bar: None,
            scroll: scroll::PaneScroll::default(),
            raw_scroll: scroll::PaneScroll::default(),
            tool_detail_scroll: scroll::PaneScroll::default(),
            request_seq,
            raw_json: None,
        }
    }
}

pub(crate) fn category_color(category: ContextCategory) -> u32 {
    match category {
        ContextCategory::Shell => CTX_SHELL,
        ContextCategory::Files => CTX_FILES,
        ContextCategory::Thinking => CTX_THINKING,
        ContextCategory::HttpMedia => CTX_HTTP,
        ContextCategory::Planning => CTX_PLANNING,
        ContextCategory::Messages => CTX_MESSAGES,
        ContextCategory::Notices => CTX_NOTICES,
    }
}

pub(crate) fn category_bg(category: ContextCategory) -> u32 {
    match category {
        ContextCategory::Shell => CTX_SHELL_BG,
        ContextCategory::Files => CTX_FILES_BG,
        ContextCategory::Thinking => CTX_THINKING_BG,
        ContextCategory::HttpMedia => CTX_HTTP_BG,
        ContextCategory::Planning => CTX_PLANNING_BG,
        ContextCategory::Messages => CTX_MESSAGES_BG,
        ContextCategory::Notices => CTX_NOTICES_BG,
    }
}

pub(crate) fn category_icon(category: ContextCategory) -> &'static str {
    match category {
        ContextCategory::Shell => TERMINAL,
        ContextCategory::Files => FILE,
        ContextCategory::Thinking => BRAIN,
        ContextCategory::HttpMedia => ARROW_LEFT_RIGHT,
        ContextCategory::Planning => CLIPBOARD_LIST,
        ContextCategory::Messages => MESSAGE,
        ContextCategory::Notices => INFO,
    }
}

pub(crate) fn setup_icon(id: &str) -> &'static str {
    match id {
        "tool_catalog" => LAYOUT_LIST,
        "system" => SLIDERS,
        _ => LAYERS,
    }
}

pub(crate) fn compact_tokens(tokens: u64) -> String {
    let (unit, suffix) = match tokens {
        1_000_000.. => (1_000_000., "M"),
        1_000.. => (1_000., "k"),
        _ => return tokens.to_string(),
    };
    let decimals = if tokens >= 10_000 && tokens < 1_000_000 {
        0
    } else if tokens >= 1_000_000 {
        2
    } else {
        1
    };
    let number = format!("{:.decimals$}", tokens as f64 / unit);
    let trimmed = if decimals > 0 {
        number.trim_end_matches('0').trim_end_matches('.')
    } else {
        number.as_str()
    };
    format!("{trimmed}{suffix}")
}

pub(crate) fn format_pct(pct: f64) -> String {
    if pct <= 0.0 {
        "0%".into()
    } else if pct < 0.1 {
        "<0.1%".into()
    } else if pct < 1.0 {
        format!("{pct:.1}%")
    } else {
        format!("{pct:.0}%")
    }
}

pub(crate) fn format_cache_hit(ratio: f64) -> String {
    let pct = (ratio * 100.0).clamp(0.0, 100.0);
    format!("{pct:.2}%")
}

pub(crate) fn category_by_index(index: usize) -> ContextCategory {
    ContextCategory::ALL[index.min(ContextCategory::ALL.len() - 1)]
}

impl Desktop {
    pub(crate) fn toggle_context_view(&mut self, cx: &mut Context<Self>) {
        if self.context_preview.is_some() {
            self.close_context_view();
            cx.notify();
            return;
        }
        self.open_context_view(cx);
    }

    pub(crate) fn open_context_view(&mut self, cx: &mut Context<Self>) {
        if !self.files.is_preview_open()
            && self.diff_preview.is_none()
            && self.plan_preview.is_none()
            && self.context_preview.is_none()
        {
            self.motion.open_preview();
        }
        self.files.close_preview();
        self.close_run_diff_preview();
        self.close_plan_preview();

        let next_seq = self
            .context_preview
            .as_ref()
            .map_or(1, |state| state.request_seq + 1);
        if self.context_preview.is_none() {
            self.context_preview = Some(ContextViewState::new(next_seq));
        } else if let Some(state) = &mut self.context_preview {
            state.request_seq = next_seq;
        }
        self.fetch_context_snapshot(next_seq);
        cx.notify();
    }

    pub(crate) fn refresh_context_view(&mut self, cx: &mut Context<Self>) {
        let Some(state) = &mut self.context_preview else {
            return;
        };
        let next_seq = state.request_seq + 1;
        state.request_seq = next_seq;
        self.fetch_context_snapshot(next_seq);
        cx.notify();
    }

    fn fetch_context_snapshot(&self, seq: u64) {
        let Some(key) = self.selected.clone() else {
            return;
        };
        self.send(
            Request::ContextSnapshot { key: key.clone() },
            Reply::ContextSnapshot(key, seq),
        );
    }

    pub(crate) fn close_context_view(&mut self) {
        if let Some(state) = self.context_preview.take() {
            state.scroll.wheel.cancel();
            state.raw_scroll.wheel.cancel();
            state.tool_detail_scroll.wheel.cancel();
        }
    }

    pub(crate) fn apply_context_snapshot(
        &mut self,
        key: &SessionKey,
        seq: u64,
        result: Result<Frame, ReplyError>,
    ) {
        if self.selected.as_ref() != Some(key) {
            return;
        }
        let Some(state) = &mut self.context_preview else {
            return;
        };
        if state.request_seq != seq {
            return;
        }
        match result {
            Ok(Frame::ContextSnapshot { snapshot }) => {
                state.raw_json = serde_json::to_string_pretty(&snapshot)
                    .ok()
                    .map(SharedString::from);
                state.data = Load::Ready(snapshot);
            }
            Ok(Frame::SessionUnavailable) => {
                state.raw_json = None;
                state.data = Load::Ready(ContextSnapshot::default());
            }
            Ok(_) => {
                state.raw_json = None;
                state.data =
                    Load::Failed("The service returned an unexpected context reply.".into());
            }
            Err(error) => {
                if !matches!(state.data, Load::Ready(_)) {
                    state.data = Load::Failed(error.message);
                }
            }
        }
    }

    pub(crate) fn export_context_json(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(json) = self
            .context_preview
            .as_ref()
            .and_then(|s| s.raw_json.clone())
        else {
            return;
        };
        let default_name = self
            .selected
            .as_ref()
            .map(|k| format!("context-{}-{}.json", k.session, k.branch))
            .unwrap_or_else(|| "context-snapshot.json".into());
        let dir = if !self.workspace.is_empty() {
            std::path::PathBuf::from(&self.workspace)
        } else {
            std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."))
        };
        let receiver = cx.prompt_for_new_path(&dir, Some(&default_name));
        let json_for_save = json.to_string();
        let json_fallback = json.clone();
        let _ = window;
        cx.spawn(async move |this, cx| match receiver.await {
            Ok(Ok(Some(path))) => {
                let write_res = std::fs::write(&path, json_for_save.as_bytes());
                let _ = this.update(cx, |this, cx| {
                    match write_res {
                        Ok(()) => {
                            let file_name = path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| path.display().to_string());
                            this.notice =
                                Some(format!("Exported context snapshot to {file_name}."));
                        }
                        Err(err) => {
                            cx.write_to_clipboard(ClipboardItem::new_string(
                                json_fallback.to_string(),
                            ));
                            this.notice = Some(format!(
                                "Could not save file ({err}). Copied JSON to clipboard."
                            ));
                        }
                    }
                    cx.notify();
                });
            }
            Ok(Ok(None)) => {}
            _ => {
                let _ = this.update(cx, |this, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(json_fallback.to_string()));
                    this.notice = Some("Copied context snapshot JSON to clipboard.".into());
                    cx.notify();
                });
            }
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_tokens_and_percentages() {
        assert_eq!(compact_tokens(53), "53");
        assert_eq!(compact_tokens(883), "883");
        assert_eq!(compact_tokens(1_400), "1.4k");
        assert_eq!(compact_tokens(6_900), "6.9k");
        assert_eq!(compact_tokens(158_000), "158k");
        assert_eq!(compact_tokens(1_050_000), "1.05M");
        assert_eq!(compact_tokens(2_000_000), "2M");

        assert_eq!(format_pct(0.0), "0%");
        assert_eq!(format_pct(0.02), "<0.1%");
        assert_eq!(format_pct(0.3), "0.3%");
        assert_eq!(format_pct(37.4), "37%");
        assert_eq!(format_cache_hit(0.7962), "79.62%");
    }
}
