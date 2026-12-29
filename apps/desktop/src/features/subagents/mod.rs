pub(crate) mod identity;
pub(crate) use identity::{
    SubagentIdentity, assign_identities, format_running_summary, identity_for_single, persona_icon,
};

use crate::{
    app::{
        Desktop, Reply, Request, SessionKey, Transcript, TranscriptItem, history,
        markdown::Markdown,
        motion::{
            MotionKey, TranscriptMotion, TranscriptMotionTick, collapsible, reveal,
            rotating_chevron,
        },
        scroll,
        wire::{self, Frame, LiveSubagent, SubagentSummary},
    },
    layout::CONVERSATION_WIDTH,
    rendering::{
        code as code_view,
        tool_calls::{
            command_text_from_value, compact_discovery_summary, compact_inline_text,
            is_command_tool, read_line_range_label,
        },
        transcript::{collapsed_prompt_preview, format_worked_duration},
    },
    services::feed::listen_subagent,
    theme::*,
};
use gpui_kit::{
    Context, Div, Entity, FollowMode, FontWeight, ListState, SharedString, Window,
    component::{Sizable, button::ButtonVariants},
    div, list,
    prelude::*,
    px, rgb, rgba,
};
use optimal_core::model::{Content, Role};
use std::{
    collections::{BTreeSet, HashSet},
    sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub(crate) struct ResolvedSubagent {
    pub(crate) name: String,
    pub(crate) identity: SubagentIdentity,
    pub(crate) display_name: String,
    pub(crate) model: String,
    pub(crate) state: String,
    pub(crate) status_label: String,
    pub(crate) tool: Option<String>,
    pub(crate) key: Option<SessionKey>,
    pub(crate) live_id: Option<u64>,
    pub(crate) started_at_ms: Option<u64>,
    pub(crate) duration_ms: Option<u64>,
}

#[derive(Clone)]
enum SubagentRow {
    Message(usize),
    ToolGroup { key: usize, summary: String },
    ToolDetail { item: usize, call: usize },
    LiveTail,
}

pub(crate) struct SubagentView {
    pub(crate) key: SessionKey,
    pub(crate) name: String,
    pub(crate) identity: SubagentIdentity,
    pub(crate) display_name: String,
    pub(crate) model: String,
    pub(crate) state: String,
    pub(crate) live_id: Option<u64>,
    pub(crate) started_at_ms: Option<u64>,
    pub(crate) duration_ms: Option<u64>,
    pub(crate) transcript: Transcript,
    rows: Vec<SubagentRow>,
    pub(crate) list: ListState,
    pub(crate) wheel: scroll::Wheel,
    pub(crate) expanded_prompts: BTreeSet<i64>,
    pub(crate) expanded_groups: BTreeSet<usize>,
    pub(crate) expanded_commands: HashSet<String>,
    pub(crate) motion: TranscriptMotion,
    pub(crate) generation: u64,
    pub(crate) feed: CancellationToken,
    pub(crate) cursor: Arc<AtomicI64>,
    pub(crate) connected: bool,
    pub(crate) notice: Option<String>,
    has_older: bool,
    loading_older: bool,
    tick_scheduled: bool,
    seeded: bool,
}

impl Drop for SubagentView {
    fn drop(&mut self) {
        self.feed.cancel();
    }
}

pub(crate) fn active_subagent_pill_entries(
    entries: Vec<ResolvedSubagent>,
) -> Vec<ResolvedSubagent> {
    entries
        .into_iter()
        .filter(|entry| entry.live_id.is_some())
        .collect()
}

pub(crate) fn humanize_subagent_name(slug: &str) -> String {
    let tail = slug.rsplit('/').next().unwrap_or(slug);
    let words: Vec<String> = tail
        .split(['-', '_'])
        .filter(|part| !part.is_empty())
        .map(|part| part.to_owned())
        .collect();
    if words.is_empty() {
        return slug.to_owned();
    }
    let mut out = words.join(" ");
    if let Some(first) = out.get_mut(0..1) {
        first.make_ascii_uppercase();
    }
    out
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn subagent_status_label(state: &str, live: Option<&LiveSubagent>) -> String {
    if let Some(agent) = live {
        let label = crate::app::view::state_label(agent.state);
        return if label.is_empty() {
            "Running".to_owned()
        } else {
            label.to_owned()
        };
    }
    match state {
        "running" | "started" => "Started".to_owned(),
        "completed" => "Completed".to_owned(),
        "cancelled" => "Stopped".to_owned(),
        "interrupted" => "Interrupted".to_owned(),
        "failed" => "Failed".to_owned(),
        "limit_reached" => "Limit reached".to_owned(),
        other => {
            let mut label = other.replace('_', " ");
            if let Some(first) = label.get_mut(0..1) {
                first.make_ascii_uppercase();
            }
            label
        }
    }
}

fn row_verb_for_state(state: &str, is_live: bool) -> &'static str {
    if is_live {
        return "Started";
    }
    match state {
        "completed" => "Completed",
        "failed" => "Failed",
        "cancelled" => "Stopped",
        "interrupted" => "Interrupted",
        "limit_reached" => "Limit reached",
        _ => "Started",
    }
}

fn build_tool_summary(items: &[TranscriptItem], first: usize, end: usize) -> String {
    let summary = crate::rendering::transcript::summarize_activity(&items[first..end]);
    if summary.has_items() {
        summary.compact_label()
    } else {
        "Tool activity".to_owned()
    }
}

fn build_subagent_rows(
    items: &[TranscriptItem],
    expanded_groups: &BTreeSet<usize>,
    show_live_tail: bool,
) -> Vec<SubagentRow> {
    let mut rows = Vec::new();
    let mut index = 0usize;
    while index < items.len() {
        let item = &items[index];
        if item.message.role == Role::User && item.message.metadata.hidden {
            index += 1;
            continue;
        }
        if item.message.role == Role::User {
            rows.push(SubagentRow::Message(index));
            index += 1;
            continue;
        }
        let has_text = item
            .message
            .content
            .iter()
            .any(|part| matches!(part, Content::Text { text } if !text.trim().is_empty()));
        let has_calls = item
            .message
            .content
            .iter()
            .any(|part| matches!(part, Content::ToolCall(_)));
        if item.message.role == Role::Assistant && has_text {
            rows.push(SubagentRow::Message(index));
        }
        if has_calls || item.message.role == Role::Tool {
            let first = index;
            while index < items.len() {
                let current = &items[index];
                if current.message.role == Role::User {
                    break;
                }
                let text =
                    current.message.content.iter().any(
                        |part| matches!(part, Content::Text { text } if !text.trim().is_empty()),
                    );
                let calls = current
                    .message
                    .content
                    .iter()
                    .any(|part| matches!(part, Content::ToolCall(_)));
                if index > first && current.message.role == Role::Assistant && text && !calls {
                    break;
                }
                if !calls && current.message.role != Role::Tool {
                    break;
                }
                index += 1;
            }
            let summary = build_tool_summary(items, first, index);
            let group_key = items[first].event_id.max(0) as usize;
            rows.push(SubagentRow::ToolGroup {
                key: group_key,
                summary,
            });
            if expanded_groups.contains(&group_key) {
                for (item_ix, entry) in items.iter().enumerate().take(index).skip(first) {
                    for (call_ix, part) in entry.message.content.iter().enumerate() {
                        if matches!(part, Content::ToolCall(_)) {
                            rows.push(SubagentRow::ToolDetail {
                                item: item_ix,
                                call: call_ix,
                            });
                        }
                    }
                }
            }
            continue;
        }
        index += 1;
    }
    if show_live_tail {
        rows.push(SubagentRow::LiveTail);
    }
    rows
}

fn total_run_duration_ms(transcript: &Transcript) -> Option<u64> {
    if transcript.runs.is_empty() {
        return None;
    }
    let total = transcript
        .runs
        .values()
        .fold(0u64, |acc, info| acc.saturating_add(info.active_ms));
    (total > 0).then_some(total)
}

fn merge_sorted_items(existing: &mut Vec<TranscriptItem>, incoming: Vec<TranscriptItem>) {
    for item in incoming {
        let pos = existing.partition_point(|current| current.sequence < item.sequence);
        if existing
            .get(pos)
            .is_some_and(|current| current.event_id == item.event_id)
        {
            existing[pos] = item;
        } else {
            existing.insert(pos, item);
        }
    }
}

impl SubagentView {
    pub(crate) fn rebuild_rows(&mut self) {
        let following = self.list.is_following_tail();
        let show_tail = self.transcript.activity.active || self.transcript.preview.is_some();
        let rows = build_subagent_rows(&self.transcript.items, &self.expanded_groups, show_tail);
        let old_count = self.list.item_count();
        let new_count = rows.len();
        self.rows = rows;
        if old_count != new_count {
            if new_count > old_count {
                self.list
                    .splice(old_count..old_count, new_count - old_count);
            } else {
                self.list.splice(new_count..old_count, 0);
            }
        }
        if new_count > 0 {
            self.list.remeasure_items(0..new_count);
        }
        if following {
            self.list.set_follow_mode(FollowMode::Tail);
        }
    }

    pub(crate) fn reset_rows(&mut self, follow_tail: bool) {
        let show_tail = self.transcript.activity.active || self.transcript.preview.is_some();
        let rows = build_subagent_rows(&self.transcript.items, &self.expanded_groups, show_tail);
        let new_count = rows.len();
        self.rows = rows;
        self.list.reset(new_count);
        if follow_tail {
            self.list.set_follow_mode(FollowMode::Tail);
        } else {
            self.list.pause_following_tail();
        }
    }

    pub(crate) fn is_running(&self) -> bool {
        self.live_id.is_some() || self.transcript.activity.active
    }

    pub(crate) fn remeasure_active_motion(&self, tick: &TranscriptMotionTick) {
        for &row_id in &tick.remeasure_row_ids {
            let idx = row_id as usize;
            if idx < self.list.item_count() {
                self.list.remeasure_items(idx..idx + 1);
            }
        }
        if tick.remeasure_tail && self.list.item_count() > 0 {
            let tail = self.list.item_count() - 1;
            self.list.remeasure_items(tail..tail + 1);
        }
    }
}

impl Desktop {
    pub(crate) fn sync_live_subagents(&mut self) {
        for live in &self.transcript.activity.subagents {
            let child_name = live.name.rsplit('/').next().unwrap_or(&live.name);
            let Some(key) = live.key.clone() else {
                continue;
            };
            if let Some(existing) = self
                .transcript
                .subagents
                .iter_mut()
                .find(|entry| entry.name == child_name)
            {
                existing.key = key;
                existing.model.clone_from(&live.model);
                existing.state = "running".to_owned();
                if existing.started_at_ms.is_none() {
                    existing.started_at_ms = live.started_at_ms;
                }
            } else {
                self.transcript.subagents.push(SubagentSummary {
                    key,
                    name: child_name.to_owned(),
                    model: live.model.clone(),
                    state: "running".to_owned(),
                    duration_ms: None,
                    started_at_ms: live.started_at_ms,
                });
            }
        }
        self.sync_subagent_view_status();
    }

    pub(crate) fn sync_subagent_report_metadata(&mut self, item: &TranscriptItem) {
        if !item.message.metadata.subagent {
            return;
        }
        let [Content::Text { text }] = item.message.content.as_slice() else {
            return;
        };
        let Some((_, payload)) = text.split_once('\n') else {
            return;
        };
        let Ok(data) = serde_json::from_str::<serde_json::Value>(payload) else {
            return;
        };
        if data["kind"].as_str() != Some("report") {
            return;
        }
        let Some(name) = data["agent"].as_str() else {
            return;
        };
        let state = data["state"].as_str().unwrap_or("completed");
        let duration_ms = data["duration_ms"].as_u64();
        if let Some(existing) = self
            .transcript
            .subagents
            .iter_mut()
            .find(|entry| entry.name == name)
        {
            existing.state = state.to_owned();
            if duration_ms.is_some() {
                existing.duration_ms = duration_ms;
            }
        }
        self.sync_subagent_view_status();
    }

    pub(crate) fn sync_subagent_view_status(&mut self) {
        let Some(target_name) = self.subagent_view.as_ref().map(|view| view.name.clone()) else {
            return;
        };
        let resolved = self.resolve_subagent(&target_name);
        if let Some(view) = &mut self.subagent_view {
            if let Some(info) = resolved {
                view.live_id = info.live_id;
                view.state = info.state;
                if !info.model.is_empty() {
                    view.model = info.model;
                }
                if info.started_at_ms.is_some() {
                    view.started_at_ms = info.started_at_ms;
                }
                if info.duration_ms.is_some() {
                    view.duration_ms = info.duration_ms;
                }
            } else {
                view.live_id = None;
            }
        }
    }

    pub(crate) fn subagent_identity(&self, name: &str) -> (SubagentIdentity, String) {
        let session = self
            .selected
            .as_ref()
            .map(|key| key.session.as_str())
            .unwrap_or_default();
        let short = name.rsplit('/').next().unwrap_or(name);
        let mut slugs: Vec<&str> = self
            .transcript
            .activity
            .subagents
            .iter()
            .map(|live| live.name.as_str())
            .chain(self.transcript.subagents.iter().map(|s| s.name.as_str()))
            .chain(std::iter::once(short))
            .collect();
        let map = assign_identities(session, slugs.drain(..));
        map.get(short)
            .cloned()
            .unwrap_or_else(|| identity_for_single(session, short))
    }

    pub(crate) fn subagent_entries(&self) -> Vec<ResolvedSubagent> {
        let session = self
            .selected
            .as_ref()
            .map(|key| key.session.as_str())
            .unwrap_or_default();
        let identities = assign_identities(
            session,
            self.transcript
                .activity
                .subagents
                .iter()
                .map(|live| live.name.as_str())
                .chain(self.transcript.subagents.iter().map(|p| p.name.as_str())),
        );
        let mut entries = Vec::new();
        let mut seen = HashSet::new();
        for live in &self.transcript.activity.subagents {
            let short = live.name.rsplit('/').next().unwrap_or(&live.name);
            seen.insert(short.to_owned());
            let (identity, display_name) = identities
                .get(short)
                .cloned()
                .unwrap_or_else(|| identity_for_single(session, short));
            let persisted = self
                .transcript
                .subagents
                .iter()
                .find(|item| item.name == short);
            entries.push(ResolvedSubagent {
                name: short.to_owned(),
                identity,
                display_name,
                model: live.model.clone(),
                state: "running".to_owned(),
                status_label: subagent_status_label("running", Some(live)),
                tool: live.tool.clone(),
                key: live
                    .key
                    .clone()
                    .or_else(|| persisted.map(|p| p.key.clone())),
                live_id: Some(live.id),
                started_at_ms: live
                    .started_at_ms
                    .or_else(|| persisted.and_then(|p| p.started_at_ms)),
                duration_ms: persisted.and_then(|p| p.duration_ms),
            });
        }
        for persisted in &self.transcript.subagents {
            if seen.contains(&persisted.name) {
                continue;
            }
            let (identity, display_name) = identities
                .get(persisted.name.as_str())
                .cloned()
                .unwrap_or_else(|| identity_for_single(session, &persisted.name));
            entries.push(ResolvedSubagent {
                name: persisted.name.clone(),
                identity,
                display_name,
                model: persisted.model.clone(),
                state: persisted.state.clone(),
                status_label: subagent_status_label(&persisted.state, None),
                tool: None,
                key: Some(persisted.key.clone()),
                live_id: None,
                started_at_ms: persisted.started_at_ms,
                duration_ms: persisted.duration_ms,
            });
        }
        entries
    }

    pub(crate) fn resolve_subagent(&self, name: &str) -> Option<ResolvedSubagent> {
        let short = name.rsplit('/').next().unwrap_or(name);
        self.subagent_entries()
            .into_iter()
            .find(|entry| entry.name == short)
    }

    pub(crate) fn inline_subagent_row(
        &self,
        entity: &Entity<Self>,
        item_ix: usize,
        call_ix: usize,
    ) -> Div {
        let Some(item) = self.transcript.items.get(item_ix) else {
            return div();
        };
        let Some(Content::ToolCall(call)) = item.message.content.get(call_ix) else {
            return div();
        };
        let Some(agent_name) = history::is_subagent_launch_call(call) else {
            return div();
        };
        let resolved = self.resolve_subagent(&agent_name);
        let paired_result = history::paired_tool_entry(&self.transcript.items, &call.id)
            .map(|(_, res)| res)
            .and_then(|res| res.get("result"));
        let rejected = paired_result.filter(|res| res["ok"] == false);
        let is_live = resolved.as_ref().is_some_and(|r| r.live_id.is_some());
        let state = resolved.as_ref().map_or("started", |r| r.state.as_str());
        let clickable = resolved.as_ref().is_some_and(|r| r.key.is_some());
        let (identity, display_name) = resolved
            .as_ref()
            .map(|r| (r.identity, r.display_name.clone()))
            .unwrap_or_else(|| self.subagent_identity(&agent_name));
        let is_followup = item.run_id.is_some_and(|run_id| {
            self.transcript.items.iter().take(item_ix).any(|earlier| {
                earlier
                    .run_id
                    .is_some_and(|earlier_run| earlier_run < run_id)
                    && earlier.message.content.iter().any(|part| match part {
                        Content::ToolCall(tc) => {
                            history::is_subagent_launch_call(tc).as_deref()
                                == Some(agent_name.as_str())
                        }
                        _ => false,
                    })
            })
        });
        let (leading, primary_text, tip) = if let Some(err) = rejected {
            let code = err["error_code"].as_str().unwrap_or("failed");
            let msg = err["result"]
                .as_str()
                .unwrap_or("Could not start subagent.");
            let (status, bar_color) = if code == "busy" {
                ("busy", (GOLD << 8) | 0xff)
            } else {
                ("failed", (DANGER << 8) | 0xff)
            };
            (
                div()
                    .flex_none()
                    .w(px(2.))
                    .h(px(14.))
                    .rounded_full()
                    .bg(rgba(bar_color))
                    .into_any_element(),
                format!("{display_name} {status}"),
                format!("{display_name} · {msg}"),
            )
        } else if is_followup {
            let tip = match &resolved {
                Some(info) => {
                    let model = self.model_display_name(&self.provider, &info.model);
                    format!("{display_name} · {} · {model}", info.status_label)
                }
                None => format!("{display_name} · Open conversation"),
            };
            (
                icon(MESSAGE, 13.).text_color(rgb(MUTED)).into_any_element(),
                format!("Sent message to {display_name}"),
                tip,
            )
        } else {
            let verb = match row_verb_for_state(state, is_live) {
                "Completed" => "finished",
                "Failed" => "failed",
                "Stopped" => "stopped",
                "Interrupted" => "interrupted",
                "Limit reached" => "reached limit",
                _ => "started",
            };
            let tip = match &resolved {
                Some(info) => {
                    let model = self.model_display_name(&self.provider, &info.model);
                    format!("{display_name} · {} · {model}", info.status_label)
                }
                None => format!("{display_name} · Open conversation"),
            };
            (
                persona_icon(identity, 14.).into_any_element(),
                format!("{display_name} {verb}"),
                tip,
            )
        };
        let handle = entity.clone();
        let target_name = agent_name.clone();
        let enter = self
            .transcript_motion
            .progress(&MotionKey::SubagentRow(item.event_id, call_ix), true);
        reveal(
            div().w_full().min_w_0().py(px(2.)).child(
                div()
                    .id(SharedString::from(format!(
                        "subagent-launch-{}-{}",
                        item.event_id, call_ix
                    )))
                    .max_w_full()
                    .min_w_0()
                    .min_h(px(26.))
                    .px(px(6.))
                    .py(px(3.))
                    .rounded(px(6.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .when(clickable, |el| {
                        el.cursor_pointer()
                            .hover(|style| style.bg(rgba(NAV_HOVER)))
                            .active(|style| style.bg(rgba(PRESSED)))
                            .on_click(move |_, window, app| {
                                let name = target_name.clone();
                                handle.update(app, |this, cx| {
                                    this.open_subagent_by_name(&name, window, cx);
                                });
                            })
                    })
                    .tooltip(move |window, app| {
                        gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, app)
                    })
                    .child(leading)
                    .child(
                        div()
                            .flex_none()
                            .typography(TypographyRole::ToolFileName)
                            .text_color(rgb(TEXT))
                            .child(primary_text),
                    ),
            ),
            enter,
            0.,
            6.,
            0.0,
        )
    }

    pub(crate) fn open_subagent_by_name(
        &mut self,
        name: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(info) = self.resolve_subagent(name) else {
            self.notice = Some(format!("Subagent {name} is no longer available."));
            cx.notify();
            return;
        };
        let Some(key) = info.key else {
            self.notice = Some(format!("Subagent {name} has no saved conversation yet."));
            cx.notify();
            return;
        };
        self.subagent_popover_open = false;
        if self
            .subagent_view
            .as_ref()
            .is_some_and(|view| view.key == key)
        {
            return;
        }
        let next_gen = self.subagent_view.as_ref().map_or(1, |v| v.generation + 1);
        let feed = CancellationToken::new();
        let cursor = Arc::new(AtomicI64::new(-1));
        let mut view = SubagentView {
            key: key.clone(),
            name: info.name,
            identity: info.identity,
            display_name: info.display_name,
            model: info.model,
            state: info.state,
            live_id: info.live_id,
            started_at_ms: info.started_at_ms,
            duration_ms: info.duration_ms,
            transcript: Transcript::default(),
            rows: Vec::new(),
            list: Desktop::conversation_list(),
            wheel: scroll::Wheel::default(),
            expanded_prompts: BTreeSet::new(),
            expanded_groups: BTreeSet::new(),
            expanded_commands: HashSet::new(),
            motion: TranscriptMotion::default(),
            generation: next_gen,
            feed: feed.clone(),
            cursor: cursor.clone(),
            connected: false,
            notice: None,
            has_older: false,
            loading_older: false,
            tick_scheduled: false,
            seeded: false,
        };
        let is_running = view.is_running();
        let connection = self.connection.clone();
        let channel = self.channel.clone();
        let limit = wire::MAX_HISTORY_LIMIT;
        self.runtime.spawn(async move {
            tokio::select! {
                () = feed.cancelled() => (),
                () = listen_subagent(connection, key, next_gen, channel, cursor, None, limit) => (),
            }
        });
        view.rebuild_rows();
        self.subagent_view = Some(view);
        if is_running {
            self.schedule_subagent_tick(cx);
        }
        cx.notify();
    }

    pub(crate) fn close_subagent_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(view) = self.subagent_view.take() {
            view.feed.cancel();
            self.focus_prompt(window, cx);
            cx.notify();
        }
    }

    pub(crate) fn schedule_subagent_tick(&mut self, cx: &mut Context<Self>) {
        let Some(view) = &mut self.subagent_view else {
            return;
        };
        if !view.is_running() || view.tick_scheduled {
            return;
        }
        view.tick_scheduled = true;
        let timer = cx.background_executor().timer(Duration::from_secs(1));
        cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |this, cx| {
                this.handle_subagent_tick(cx);
            });
        })
        .detach();
    }

    pub(crate) fn handle_subagent_tick(&mut self, cx: &mut Context<Self>) {
        let should_reschedule = if let Some(view) = &mut self.subagent_view {
            view.tick_scheduled = false;
            view.is_running()
        } else {
            false
        };
        if should_reschedule {
            self.schedule_subagent_tick(cx);
        }
        cx.notify();
    }

    pub(crate) fn handle_subagent_disconnected(&mut self, generation: u64, message: String) {
        let Some(view) = self
            .subagent_view
            .as_mut()
            .filter(|v| v.generation == generation)
        else {
            return;
        };
        view.connected = false;
        view.notice = Some(message);
    }

    pub(crate) fn handle_subagent_feed(
        &mut self,
        generation: u64,
        frame: Frame,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = self
            .subagent_view
            .as_mut()
            .filter(|v| v.generation == generation)
        else {
            return;
        };
        match frame {
            Frame::SessionUnavailable => {
                view.notice = Some("Subagent conversation is no longer available.".into());
                view.connected = false;
                view.feed.cancel();
            }
            Frame::Error { message } => {
                view.notice = Some(message);
                view.connected = false;
                view.feed.cancel();
            }
            Frame::WindowStart {
                through,
                page,
                state,
            } => {
                if view.transcript.apply_window_state(through, *state).is_ok() {
                    let follow = view.list.is_following_tail() || !view.seeded;
                    view.transcript.runs.extend(page.runs);
                    view.transcript.items =
                        page.items.into_iter().map(TranscriptItem::from).collect();
                    view.has_older = page.has_older;
                    view.loading_older = false;
                    view.seeded = true;
                    view.connected = true;
                    view.notice = None;
                    view.cursor.store(view.transcript.cursor, Ordering::Release);
                    view.reset_rows(follow);
                }
            }
            Frame::WindowCommit { item } => {
                let item = TranscriptItem::from(item);
                if matches!(view.transcript.observe_window_commit(&item), Ok(true)) {
                    let pos = view
                        .transcript
                        .items
                        .partition_point(|existing| existing.sequence < item.sequence);
                    if view
                        .transcript
                        .items
                        .get(pos)
                        .is_some_and(|existing| existing.event_id == item.event_id)
                    {
                        view.transcript.items[pos] = item;
                    } else {
                        view.transcript.items.insert(pos, item);
                    }
                    view.cursor.store(view.transcript.cursor, Ordering::Release);
                    view.rebuild_rows();
                }
            }
            other => {
                let was_active = view.transcript.activity.active;
                if view.transcript.apply(other).is_ok() {
                    view.cursor.store(view.transcript.cursor, Ordering::Release);
                    if !view.connected && view.transcript.synced() {
                        view.connected = true;
                        view.notice = None;
                    }
                    if was_active && !view.transcript.activity.active {
                        view.duration_ms = view
                            .duration_ms
                            .or_else(|| total_run_duration_ms(&view.transcript));
                    }
                    view.rebuild_rows();
                }
            }
        }
        let running = self
            .subagent_view
            .as_ref()
            .is_some_and(SubagentView::is_running);
        if running {
            self.schedule_subagent_tick(cx);
        }
        cx.notify();
    }

    pub(crate) fn request_subagent_older(&mut self, cx: &mut Context<Self>) {
        let Some(view) = &mut self.subagent_view else {
            return;
        };
        if view.loading_older || !view.has_older {
            return;
        }
        let Some(first_seq) = view.transcript.items.first().map(|item| item.sequence) else {
            return;
        };
        let key = view.key.clone();
        let epoch = view.generation;
        let cursor = wire::HistoryCursor::Before {
            sequence: first_seq,
        };
        view.loading_older = true;
        view.notice = None;
        self.send(
            Request::History {
                key: key.clone(),
                cursor,
                limit: wire::MAX_HISTORY_LIMIT,
            },
            Reply::History(key, epoch, cursor),
        );
        cx.notify();
    }

    pub(crate) fn apply_subagent_history_reply(
        &mut self,
        key: SessionKey,
        epoch: u64,
        _cursor: wire::HistoryCursor,
        result: Result<Frame, crate::app::ReplyError>,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = self
            .subagent_view
            .as_mut()
            .filter(|v| v.key == key && v.generation == epoch)
        else {
            return;
        };
        view.loading_older = false;
        match result {
            Ok(Frame::HistoryPage { page }) => {
                view.has_older = page.has_older;
                view.transcript.runs.extend(page.runs);
                let incoming = page.items.into_iter().map(TranscriptItem::from).collect();
                merge_sorted_items(&mut view.transcript.items, incoming);
                view.reset_rows(false);
            }
            Ok(Frame::SessionUnavailable) => {
                view.has_older = false;
            }
            _ => {
                view.notice = Some("Could not load earlier subagent messages.".into());
            }
        }
        cx.notify();
    }

    pub(crate) fn subagent_transcript_list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(view) = &self.subagent_view else {
            return div().flex_1().min_h_0().w_full().into_any_element();
        };
        let entity = cx.entity();
        let desktop_ref = entity.downgrade();
        let count = view.list.item_count();
        let list_state = view.list.clone();
        let generation = view.generation;
        let wheel = view.wheel.clone();
        let list_element = list(list_state.clone(), move |index, _, app| {
            let desktop = entity.read(app);
            let Some(view) = &desktop.subagent_view else {
                return div().into_any_element();
            };
            let Some(row) = view.rows.get(index).cloned() else {
                return div().into_any_element();
            };
            let content = match row {
                SubagentRow::Message(item_ix) => {
                    let Some(item) = view.transcript.items.get(item_ix) else {
                        return div().into_any_element();
                    };
                    if item.message.role == Role::User {
                        let text = item
                            .message
                            .content
                            .iter()
                            .filter_map(|part| match part {
                                Content::Text { text } if !text.is_empty() => Some(text.as_str()),
                                _ => None,
                            })
                            .collect::<Vec<_>>()
                            .join("\n\n");
                        let preview = collapsed_prompt_preview(&text);
                        let expanded = view.expanded_prompts.contains(&item.id);
                        let shown = if !expanded {
                            preview.as_deref().unwrap_or(&text)
                        } else {
                            &text
                        };
                        let is_long = preview.is_some();
                        let row_id = item.id;
                        let handle = entity.clone();
                        div().w_full().pt_4().pb_4().flex().justify_end().child(
                            div()
                                .max_w(gpui_kit::relative(0.84))
                                .px_4()
                                .py_3()
                                .rounded(px(14.))
                                .border_1()
                                .border_color(rgba(LINE))
                                .bg(rgba(BUBBLE))
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .typography(TypographyRole::UserMessage)
                                        .text_color(rgb(TEXT))
                                        .child(shown.to_owned()),
                                )
                                .when(is_long, |bubble| {
                                    bubble.child(
                                        div()
                                            .id(("subagent-prompt-toggle", row_id as usize))
                                            .cursor_pointer()
                                            .flex()
                                            .items_center()
                                            .gap(px(4.))
                                            .typography(TypographyRole::SecondaryLabel)
                                            .text_color(rgb(MUTED))
                                            .hover(|s| s.text_color(rgb(TEXT)))
                                            .on_click(move |_, _, app| {
                                                handle.update(app, |this, cx| {
                                                    if let Some(view) = &mut this.subagent_view {
                                                        if !view.expanded_prompts.remove(&row_id) {
                                                            view.expanded_prompts.insert(row_id);
                                                        }
                                                        view.list.remeasure_items(index..index + 1);
                                                    }
                                                    cx.notify();
                                                });
                                            })
                                            .child(if expanded { "Show less" } else { "Read more" })
                                            .child(icon(
                                                if expanded { CHEVRON_UP } else { DOWN },
                                                12.,
                                            )),
                                    )
                                }),
                        )
                    } else {
                        let body = item.message.content.iter().enumerate().filter_map(
                            |(part_ix, part)| match part {
                                Content::Text { text } if !text.trim().is_empty() => Some(
                                    Markdown::new(
                                        text,
                                        format!("sub-{generation}-{}-{part_ix}", item.id),
                                        history::RowMeasurement(entity.downgrade(), item.id),
                                    )
                                    .into_any_element(),
                                ),
                                _ => None,
                            },
                        );
                        div()
                            .w_full()
                            .py_2()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .children(body)
                    }
                }
                SubagentRow::ToolGroup { key, summary, .. } => {
                    let expanded = view.expanded_groups.contains(&key);
                    let progress = view
                        .motion
                        .progress(&MotionKey::SubagentGroup(key), expanded);
                    let handle = entity.clone();
                    div().w_full().py_1().child(
                        div()
                            .id(("subagent-tool-group", key))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .py_1()
                            .typography(TypographyRole::ToolLabel)
                            .text_color(rgb(MUTED))
                            .hover(|style| style.text_color(rgb(TEXT)))
                            .on_click(move |_, _, app| {
                                handle.update(app, |this, cx| {
                                    if let Some(view) = &mut this.subagent_view {
                                        let opening = !view.expanded_groups.remove(&key);
                                        if opening {
                                            view.expanded_groups.insert(key);
                                        }
                                        let reduced = cx.reduce_motion()
                                            || crate::app::motion::reduced_motion();
                                        view.motion.toggle(
                                            MotionKey::SubagentGroup(key),
                                            opening,
                                            None,
                                            false,
                                            reduced,
                                        );
                                        view.rebuild_rows();
                                        if opening && !reduced {
                                            for (stagger_ix, r) in
                                                view.rows.iter().skip(index + 1).enumerate()
                                            {
                                                if let SubagentRow::ToolDetail { item, call } = *r {
                                                    view.motion.enter_staggered(
                                                        MotionKey::SubagentDetail(item, call),
                                                        stagger_ix,
                                                        None,
                                                        false,
                                                    );
                                                } else {
                                                    break;
                                                }
                                            }
                                        }
                                    }
                                    cx.notify();
                                });
                            })
                            .child(summary)
                            .child(rotating_chevron(12., progress, MUTED)),
                    )
                }
                SubagentRow::ToolDetail {
                    item: item_ix,
                    call: call_ix,
                } => {
                    let Some(item) = view.transcript.items.get(item_ix) else {
                        return div().into_any_element();
                    };
                    let Some(Content::ToolCall(call)) = item.message.content.get(call_ix) else {
                        return div().into_any_element();
                    };
                    let detail_enter = view
                        .motion
                        .progress(&MotionKey::SubagentDetail(item_ix, call_ix), true);
                    let paired = history::paired_tool_entry(&view.transcript.items, &call.id)
                        .map(|(_, res)| res);
                    let args = serde_json::from_str::<serde_json::Value>(&call.arguments).ok();
                    let detail_el = if is_command_tool(&call.name) {
                        let raw_cmd = args
                            .as_ref()
                            .and_then(command_text_from_value)
                            .unwrap_or_else(|| call.name.clone());
                        let summary_cmd =
                            compact_inline_text(&raw_cmd).unwrap_or_else(|| raw_cmd.clone());
                        let expanded = view.expanded_commands.contains(&call.id);
                        let motion_key = MotionKey::SubagentCommand(call.id.clone());
                        let progress = view.motion.progress(&motion_key, expanded);
                        let visible = view.motion.is_visible(&motion_key, expanded);
                        let measured_height = view.motion.measured_height(&motion_key);
                        let heights = view.motion.heights();
                        let call_id = call.id.clone();
                        let handle = entity.clone();
                        let stdout = paired
                            .and_then(|res| res["result"]["stdout"].as_str())
                            .unwrap_or_default()
                            .to_owned();
                        let stderr = paired
                            .and_then(|res| res["result"]["stderr"].as_str())
                            .unwrap_or_default()
                            .to_owned();
                        div()
                            .w_full()
                            .pl_3()
                            .py(px(2.))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .id(SharedString::from(format!("sub-cmd-{}", call.id)))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .px(px(6.))
                                    .py(px(2.))
                                    .rounded(px(6.))
                                    .hover(|s| s.bg(rgba(NAV_HOVER)))
                                    .on_click(move |_, _, app| {
                                        let id = call_id.clone();
                                        handle.update(app, |this, cx| {
                                            if let Some(view) = &mut this.subagent_view {
                                                let opening = !view.expanded_commands.remove(&id);
                                                if opening {
                                                    view.expanded_commands.insert(id.clone());
                                                }
                                                let reduced = cx.reduce_motion()
                                                    || crate::app::motion::reduced_motion();
                                                view.motion.toggle(
                                                    MotionKey::SubagentCommand(id),
                                                    opening,
                                                    Some(index as i64),
                                                    false,
                                                    reduced,
                                                );
                                                view.list.remeasure_items(index..index + 1);
                                            }
                                            cx.notify();
                                        });
                                    })
                                    .child(
                                        div()
                                            .flex_none()
                                            .typography(TypographyRole::ToolLabel)
                                            .text_color(rgb(MUTED))
                                            .child("Ran"),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .typography(TypographyRole::ToolCommand)
                                            .text_color(rgb(TEXT))
                                            .child(summary_cmd),
                                    )
                                    .child(rotating_chevron(12., progress, MUTED)),
                            )
                            .when(visible, |col| {
                                col.child(collapsible(
                                    code_view::command_card(
                                        SharedString::from(format!("sub-cmd-card-{}", call.id)),
                                        desktop.workspace_name(),
                                        raw_cmd,
                                        stdout,
                                        stderr,
                                        None,
                                    ),
                                    progress,
                                    measured_height,
                                    motion_key,
                                    heights,
                                ))
                            })
                    } else if call.name == "read_file" {
                        let path = args
                            .as_ref()
                            .and_then(|v| v["path"].as_str())
                            .unwrap_or("file");
                        let (_, basename) = crate::app::run_summary::split_dir_and_name(path);
                        let range = read_line_range_label(args.as_ref(), paired);
                        div()
                            .w_full()
                            .pl_3()
                            .py(px(2.))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .typography(TypographyRole::ToolLabel)
                                    .text_color(rgb(MUTED))
                                    .child("Read"),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .typography(TypographyRole::ToolFileName)
                                    .text_color(rgb(TEXT))
                                    .child(basename.to_owned()),
                            )
                            .when_some(range, |line, r| {
                                line.child(
                                    div()
                                        .typography(TypographyRole::ToolCommand)
                                        .text_color(rgb(DIM))
                                        .child(r),
                                )
                            })
                    } else if let Some((verb, glyph, primary, ctx_text)) =
                        compact_discovery_summary(call, args.as_ref())
                    {
                        div()
                            .w_full()
                            .pl_3()
                            .py(px(2.))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .typography(TypographyRole::ToolLabel)
                                    .text_color(rgb(MUTED))
                                    .child(verb),
                            )
                            .child(icon(glyph, 12.).text_color(rgb(MUTED)))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .typography(TypographyRole::ToolCommand)
                                    .text_color(rgb(TEXT))
                                    .child(primary),
                            )
                            .when_some(ctx_text, |line, ctx_val| {
                                line.child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .typography(TypographyRole::ToolCommand)
                                        .text_color(rgb(DIM))
                                        .child(ctx_val),
                                )
                            })
                    } else {
                        div()
                            .w_full()
                            .pl_3()
                            .py(px(2.))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .typography(TypographyRole::ToolLabel)
                                    .text_color(rgb(MUTED))
                                    .child(call.name.replace('_', " ")),
                            )
                    };
                    reveal(detail_el, detail_enter, 0., 6., 0.0)
                }
                SubagentRow::LiveTail => div()
                    .w_full()
                    .py_2()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .when_some(view.transcript.preview.as_ref(), |col, preview| {
                        let enter = view
                            .motion
                            .progress(&MotionKey::PreviewText(preview.id), true);
                        col.when(!preview.text.is_empty(), |col| {
                            col.child(reveal(
                                div().w_full().min_w_0().child(Markdown::new(
                                    &preview.text,
                                    format!("sub-preview-{generation}-{}", preview.id),
                                    history::RowMeasurement(entity.downgrade(), preview.id),
                                )),
                                enter,
                                0.,
                                6.,
                                0.0,
                            ))
                        })
                    })
                    .when(view.transcript.activity.active, |col| {
                        col.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .py_1()
                                .child(desktop.working_shimmer.clone()),
                        )
                    }),
            };
            div()
                .w_full()
                .flex()
                .justify_center()
                .when(index == 0, |row| row.pt_4())
                .when(index + 1 == count, |row| row.pb_4())
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .max_w(px(CONVERSATION_WIDTH))
                        .child(content),
                )
                .into_any_element()
        })
        .flex_1()
        .min_h_0()
        .w_full();
        let has_older = view.has_older;
        let loading_older = view.loading_older;
        let list_view = wheel.transcript(list_element, list_state, desktop_ref, generation);
        if !has_older && !loading_older {
            return list_view.into_any_element();
        }
        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .w_full()
                    .pt_2()
                    .pb_1()
                    .flex()
                    .justify_center()
                    .child(if loading_older {
                        div()
                            .rounded(px(8.))
                            .px_2()
                            .py_1()
                            .bg(rgba(CARD))
                            .child(muted("Loading earlier messages…"))
                            .into_any_element()
                    } else {
                        button("load-older-subagent", "Load earlier messages")
                            .ghost()
                            .xsmall()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.request_subagent_older(cx);
                            }))
                            .into_any_element()
                    }),
            )
            .child(list_view)
            .into_any_element()
    }

    pub(crate) fn subagent_footer(&self, cx: &mut Context<Self>) -> Div {
        let Some(view) = &self.subagent_view else {
            return div();
        };
        let running = view.is_running();
        let status_text = if running {
            "Running"
        } else {
            match view.state.as_str() {
                "completed" => "Completed",
                "cancelled" => "Stopped",
                "interrupted" => "Interrupted",
                "failed" => "Failed",
                "limit_reached" => "Limit reached",
                _ => "Finished",
            }
        };
        let elapsed_ms = if running {
            view.started_at_ms
                .map(|started| now_epoch_ms().saturating_sub(started))
        } else {
            view.duration_ms
                .or_else(|| total_run_duration_ms(&view.transcript))
        };
        let model_label = self.model_display_name(&self.provider, &view.model);
        let mut meta_parts = vec![view.display_name.clone(), status_text.to_owned()];
        if let Some(ms) = elapsed_ms {
            meta_parts.push(format_worked_duration(ms));
        }
        if !model_label.is_empty() {
            meta_parts.push(model_label);
        }
        let meta = meta_parts.join(" · ");
        let live_id = view.live_id;
        let parent_key = self.selected.clone();
        div()
            .w_full()
            .max_w(px(CONVERSATION_WIDTH))
            .flex_none()
            .h(px(44.))
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .px_1()
            .border_t_1()
            .border_color(rgba(LINE))
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(persona_icon(view.identity, 14.))
                    .when(running, |row| row.child(self.status_loader.clone()))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(13.))
                            .text_color(rgb(MUTED))
                            .child(meta),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .when_some(live_id.zip(parent_key), |actions, (id, key)| {
                        actions.child(
                            button("subagent-view-stop", "Stop")
                                .ghost()
                                .xsmall()
                                .on_click(cx.listener(move |this, _, _, _| {
                                    this.send(
                                        Request::StopSubagent {
                                            key: key.clone(),
                                            id,
                                        },
                                        Reply::Control(key.clone()),
                                    );
                                })),
                        )
                    })
                    .child(
                        div()
                            .id("subagent-back-main")
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .px(px(6.))
                            .py(px(4.))
                            .rounded(px(6.))
                            .text_size(px(13.))
                            .text_color(rgb(MUTED))
                            .hover(|style| style.text_color(rgb(TEXT)).bg(rgba(NAV_HOVER)))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.close_subagent_view(window, cx);
                            }))
                            .child("Main session")
                            .child(
                                div()
                                    .px(px(5.))
                                    .py(px(1.))
                                    .rounded(px(4.))
                                    .bg(rgba(CARD))
                                    .border_1()
                                    .border_color(rgba(LINE))
                                    .text_size(px(10.5))
                                    .line_height(px(13.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(MUTED))
                                    .child("ESC"),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn humanizes_subagent_slugs() {
        assert_eq!(humanize_subagent_name("core-audit"), "Core audit");
        assert_eq!(
            humanize_subagent_name("audit_providers_adapter"),
            "Audit providers adapter"
        );
        assert_eq!(
            humanize_subagent_name("parent/child-worker"),
            "Child worker"
        );
    }

    #[test]
    fn formats_tool_summary_counts() {
        let item = TranscriptItem {
            id: 1,
            event_id: 1,
            sequence: 1,
            run_id: Some(1),
            bytes: 0,
            message: optimal_core::model::Message {
                role: Role::Assistant,
                content: vec![
                    Content::ToolCall(optimal_core::model::ToolCall {
                        id: "c1".into(),
                        name: "execute_command".into(),
                        arguments: "{}".into(),
                    }),
                    Content::ToolCall(optimal_core::model::ToolCall {
                        id: "c2".into(),
                        name: "read_file".into(),
                        arguments: "{}".into(),
                    }),
                    Content::ToolCall(optimal_core::model::ToolCall {
                        id: "c3".into(),
                        name: "read_file".into(),
                        arguments: "{}".into(),
                    }),
                ],
                metadata: Default::default(),
            },
        };
        assert_eq!(
            build_tool_summary(&[item], 0, 1),
            "Read 2 files · Ran 1 command"
        );
    }

    #[test]
    fn active_subagent_pill_entries_hides_cancelled_and_completed_workers() {
        let entry = |name: &str, state: &str, live_id: Option<u64>| {
            let (identity, display_name) = identity_for_single("test", name);
            ResolvedSubagent {
                name: name.into(),
                identity,
                display_name,
                model: "m".into(),
                state: state.into(),
                status_label: state.into(),
                tool: None,
                key: None,
                live_id,
                started_at_ms: None,
                duration_ms: None,
            }
        };
        let filtered = active_subagent_pill_entries(vec![
            entry("a", "cancelled", None),
            entry("b", "completed", None),
            entry("c", "running", Some(3)),
            entry("d", "failed", None),
        ]);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].name, "c");
        assert!(active_subagent_pill_entries(vec![entry("a", "cancelled", None)]).is_empty());
    }

    #[test]
    fn merge_sorted_items_deduplicates_and_orders_by_sequence() {
        let make = |event_id: i64, sequence: i64| TranscriptItem {
            id: event_id,
            event_id,
            sequence,
            run_id: Some(1),
            bytes: 0,
            message: optimal_core::model::Message {
                role: Role::Assistant,
                content: vec![Content::Text {
                    text: format!("e{event_id}"),
                }],
                metadata: Default::default(),
            },
        };
        let mut existing = vec![make(3, 30), make(4, 40)];
        merge_sorted_items(&mut existing, vec![make(1, 10), make(2, 20), make(3, 30)]);
        let seqs: Vec<i64> = existing.iter().map(|item| item.sequence).collect();
        assert_eq!(seqs, vec![10, 20, 30, 40]);
    }
}
