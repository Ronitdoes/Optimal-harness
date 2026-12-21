use super::*;
use crate::app::{Desktop, files::Load, theme::*};
use gpui_kit::base::SelectableText;
use gpui_kit::component::{Sizable, button::ButtonVariants, tooltip::Tooltip};
use gpui_kit::{
    ClipboardItem, Context, Div, Entity, FontWeight, SharedString, div, prelude::*, px, rgb, rgba,
};
use optimal_runtime::protocol::desktop::ContextSnapshot;

impl Desktop {
    pub(crate) fn context_preview(&self, cx: &mut Context<Self>) -> Option<Div> {
        let state = self.context_preview.as_ref()?;
        let entity = cx.entity();
        let is_raw = state.view_mode == ViewMode::Raw;
        let has_ready = matches!(state.data, Load::Ready(_));

        let header = div()
            .h(px(53.))
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .px_3()
            .border_b_1()
            .border_color(rgba(LINE))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .min_w_0()
                    .child(icon(CIRCLE, 14.).text_color(rgb(MUTED)))
                    .child(title("Context")),
            )
            .child(div().flex().items_center().gap_1().child(
                icon_button("close-context-view", CLOSE, "Close context viewer").on_click(
                    cx.listener(|this, _, _, cx| {
                        this.close_context_view();
                        cx.notify();
                    }),
                ),
            ));

        let body: gpui_kit::AnyElement = match &state.data {
            Load::Pending(_) => div()
                .p_5()
                .flex()
                .flex_col()
                .gap_4()
                .child(skeleton_bar(240., 22.))
                .child(skeleton_bar(420., 84.).rounded(px(10.)))
                .child(skeleton_bar(420., 84.).rounded(px(10.)))
                .child(skeleton_stack(&[360., 320., 280., 240.], 16., 10.))
                .into_any_element(),
            Load::Failed(message) => div()
                .p_5()
                .child(muted(message.clone()).text_color(rgb(DANGER)))
                .into_any_element(),
            Load::Ready(snapshot) if is_raw => {
                let raw_text = state.raw_json.clone().unwrap_or_else(|| "{}".into());
                let copy_text = raw_text.clone();
                let container = div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .p_4()
                    .child(self.context_summary_strip(snapshot, state, has_ready, cx))
                    .child(
                        div()
                            .w_full()
                            .rounded(px(10.))
                            .border_1()
                            .border_color(rgba(LINE))
                            .bg(rgba(TASK_CARD_BG))
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .px_3()
                                    .py_2()
                                    .border_b_1()
                                    .border_color(rgba(LINE))
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(MUTED))
                                            .child("Raw snapshot JSON"),
                                    )
                                    .child(
                                        button("copy-context-raw", "Copy")
                                            .ghost()
                                            .small()
                                            .on_click(move |_, _, app| {
                                                app.write_to_clipboard(ClipboardItem::new_string(
                                                    copy_text.to_string(),
                                                ));
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .p_3()
                                    .font_family(MONO_FONT)
                                    .text_size(px(12.))
                                    .line_height(px(18.))
                                    .text_color(rgb(0xd4d4d8))
                                    .child(SelectableText::new("context-raw-json", raw_text)),
                            ),
                    );
                state
                    .raw_scroll
                    .vertical(
                        div()
                            .id("context-raw-scroll")
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .child(container),
                    )
                    .into_any_element()
            }
            Load::Ready(snapshot) => {
                if snapshot.message_count == 0 && snapshot.attempt_count == 0 {
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .p_8()
                        .gap_2()
                        .child(icon(CIRCLE, 22.).text_color(rgb(DIM)))
                        .child(
                            div()
                                .text_size(px(14.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(TEXT))
                                .child("No context usage yet"),
                        )
                        .child(
                            muted("Send a message to inspect token breakdown, timeline, and cache metrics."),
                        )
                        .into_any_element()
                } else {
                    let content = div()
                        .w_full()
                        .p_4()
                        .flex()
                        .flex_col()
                        .gap(px(18.))
                        .child(self.context_summary_strip(snapshot, state, has_ready, cx))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(8.))
                                .child(section_heading("Context used", None))
                                .child(charts::treemap_strip(
                                    &entity,
                                    snapshot,
                                    state.selected_category,
                                    state.hovered_category,
                                    state.hovered_setup,
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(8.))
                                .child(self.timeline_header(state.chart_mode, cx))
                                .child(charts::timeline_chart(
                                    &entity,
                                    snapshot,
                                    state.chart_mode,
                                    state.hovered_bar,
                                    state.hovered_category,
                                )),
                        )
                        .child(self.session_section(&entity, snapshot, state))
                        .child(self.setup_section(&entity, snapshot, state));

                    state
                        .scroll
                        .vertical(
                            div()
                                .id("context-visual-scroll")
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .child(content),
                        )
                        .into_any_element()
                }
            }
        };

        let modal = match (&state.data, &state.selected_detail) {
            (Load::Ready(snapshot), Some(name)) => {
                self.context_detail_modal(&entity, snapshot, state, name)
            }
            _ => None,
        };

        Some(
            div()
                .relative()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .flex()
                .flex_col()
                .rounded(px(SURFACE_RADIUS))
                .overflow_hidden()
                .bg(rgb(WORKSPACE))
                .child(header)
                .child(div().flex_1().min_h_0().flex().flex_col().child(body))
                .when_some(modal, |root, overlay| root.child(overlay)),
        )
    }

    fn context_detail_modal(
        &self,
        entity: &Entity<Desktop>,
        snapshot: &ContextSnapshot,
        state: &ContextViewState,
        selection: &(String, usize),
    ) -> Option<gpui_kit::Stateful<Div>> {
        let (group, index) = selection;
        let (title, tokens, detail, count) = if let Some(row) =
            snapshot.setup_rows.iter().find(|row| &row.id == group)
        {
            let item = row.items.get(*index)?;
            let detail = item
                .detail
                .as_ref()
                .or_else(|| snapshot.tool_details.get(&item.name))
                .cloned()
                .unwrap_or_else(|| "This session recorded the name and token count only.".into());
            (&item.name, item.tokens, detail, row.items.len())
        } else {
            let row = snapshot
                .categories
                .iter()
                .find(|row| row.category.as_id() == group)?;
            let item = row.top_items.get(*index)?;
            (
                &item.label,
                item.tokens,
                item.detail
                    .clone()
                    .unwrap_or_else(|| "No preview was recorded.".into()),
                row.top_items.len(),
            )
        };
        let prev_name = index.checked_sub(1).map(|i| (group.clone(), i));
        let next_name = (*index + 1 < count).then(|| (group.clone(), *index + 1));

        let close_backdrop = entity.clone();
        let close_btn = entity.clone();
        let copy_text = detail.clone();
        let prev_entity = entity.clone();
        let next_entity = entity.clone();

        let dialog = div()
            .id("ctx-tool-detail-dialog")
            .w_full()
            .max_w(px(640.))
            .max_h(gpui_kit::relative(0.86))
            .rounded(px(12.))
            .border_1()
            .border_color(rgba(LINE))
            .bg(rgb(0x18181a))
            .flex()
            .flex_col()
            .overflow_hidden()
            .on_click(|_, _, _| {})
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px(px(14.))
                    .py(px(10.))
                    .border_b_1()
                    .border_color(rgba(LINE))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .min_w_0()
                            .child(icon(LAYOUT_LIST, 14.).text_color(rgb(MUTED)))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(MONO_FONT)
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(TEXT))
                                    .child(title.to_owned()),
                            )
                            .when(tokens > 0, |row| {
                                row.child(
                                    div()
                                        .flex_none()
                                        .text_size(px(11.5))
                                        .text_color(rgb(DIM))
                                        .child(format!("~{tokens} tok")),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .flex_none()
                            .when_some(prev_name, |bar, target| {
                                bar.child(
                                    div()
                                        .id("ctx-tool-prev")
                                        .size(px(24.))
                                        .rounded(px(6.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .hover(|s| s.bg(rgba(HOVER)))
                                        .tooltip(|w, a| Tooltip::new("Previous tool").build(w, a))
                                        .on_click(move |_, _, app| {
                                            prev_entity.update(app, |this, cx| {
                                                if let Some(state) = &mut this.context_preview {
                                                    state.selected_detail = Some(target.clone());
                                                    cx.notify();
                                                }
                                            });
                                        })
                                        .child(icon(CHEVRON_UP, 13.).text_color(rgb(MUTED))),
                                )
                            })
                            .when_some(next_name, |bar, target| {
                                bar.child(
                                    div()
                                        .id("ctx-tool-next")
                                        .size(px(24.))
                                        .rounded(px(6.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .hover(|s| s.bg(rgba(HOVER)))
                                        .tooltip(|w, a| Tooltip::new("Next tool").build(w, a))
                                        .on_click(move |_, _, app| {
                                            next_entity.update(app, |this, cx| {
                                                if let Some(state) = &mut this.context_preview {
                                                    state.selected_detail = Some(target.clone());
                                                    cx.notify();
                                                }
                                            });
                                        })
                                        .child(icon(DOWN, 13.).text_color(rgb(MUTED))),
                                )
                            })
                            .child(button("ctx-tool-copy", "Copy").ghost().small().on_click(
                                move |_, _, app| {
                                    app.write_to_clipboard(ClipboardItem::new_string(
                                        copy_text.clone(),
                                    ));
                                },
                            ))
                            .child(
                                icon_button("ctx-tool-close", CLOSE, "Close details").on_click(
                                    move |_, _, app| {
                                        close_btn.update(app, |this, cx| {
                                            if let Some(state) = &mut this.context_preview {
                                                state.selected_detail = None;
                                                cx.notify();
                                            }
                                        });
                                    },
                                ),
                            ),
                    ),
            )
            .child(
                state.tool_detail_scroll.vertical(
                    div()
                        .id("ctx-tool-detail-scroll")
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .p(px(14.))
                        .font_family(MONO_FONT)
                        .text_size(px(12.))
                        .line_height(px(18.))
                        .text_color(rgb(0xd4d4d8))
                        .child(SelectableText::new(
                            SharedString::from(format!("ctx-detail-{group}-{index}")),
                            detail,
                        )),
                ),
            );

        Some(
            div()
                .id("ctx-tool-detail-backdrop")
                .absolute()
                .inset_0()
                .p_4()
                .bg(rgba(0x000000a8))
                .flex()
                .items_center()
                .justify_center()
                .on_click(move |_, _, app| {
                    close_backdrop.update(app, |this, cx| {
                        if let Some(state) = &mut this.context_preview {
                            state.selected_detail = None;
                            cx.notify();
                        }
                    });
                })
                .child(dialog),
        )
    }

    fn context_summary_strip(
        &self,
        snapshot: &ContextSnapshot,
        state: &ContextViewState,
        has_ready: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let prefix = if snapshot.estimated { "≈" } else { "" };
        let ratio = snapshot
            .window_tokens
            .filter(|&w| w > 0)
            .map(|w| (snapshot.used_tokens as f64 / w as f64).clamp(0.0, 1.0))
            .unwrap_or(0.0);
        let pct_label = snapshot
            .window_tokens
            .filter(|&w| w > 0)
            .map(|w| {
                format!(
                    "{prefix}{:.0}%",
                    (snapshot.used_tokens as f64 / w as f64) * 100.0
                )
            })
            .unwrap_or_else(|| "—".into());
        let frac_label = match snapshot.window_tokens.filter(|&w| w > 0) {
            Some(window) => format!(
                "{prefix}{} / {}",
                compact_tokens(snapshot.used_tokens),
                compact_tokens(window)
            ),
            None => format!("{prefix}{} used", compact_tokens(snapshot.used_tokens)),
        };
        let is_raw = state.view_mode == ViewMode::Raw;

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .min_w_0()
                            .flex_wrap()
                            .child(charts::context_progress_ring(ratio as f32, 16.))
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(TEXT))
                                    .child(pct_label),
                            )
                            .child(div().text_color(rgb(DIM)).child("·"))
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .text_color(rgb(MUTED))
                                    .child(frac_label),
                            )
                            .when_some(snapshot.cache_hit_ratio, |row, hit| {
                                row.child(div().text_color(rgb(DIM)).child("·")).child(
                                    div()
                                        .text_size(px(13.))
                                        .text_color(rgb(MUTED))
                                        .child(format!("Cache hit {}", format_cache_hit(hit))),
                                )
                            })
                            .when(snapshot.compaction_count > 0, |row| {
                                row.child(div().text_color(rgb(DIM)).child("·")).child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(rgb(GOLD))
                                        .child(format!("{} compacted", snapshot.compaction_count)),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .flex_none()
                            .child(
                                div()
                                    .id("context-toggle-raw")
                                    .px(px(8.))
                                    .py(px(3.))
                                    .rounded(px(6.))
                                    .bg(rgba(if is_raw { SELECTED } else { 0 }))
                                    .border_1()
                                    .border_color(rgba(if is_raw { LINE } else { 0 }))
                                    .text_size(px(12.5))
                                    .font_weight(if is_raw {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(rgb(if is_raw { TEXT } else { MUTED }))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(rgba(HOVER)).text_color(rgb(TEXT)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(state) = &mut this.context_preview {
                                            state.view_mode = match state.view_mode {
                                                ViewMode::Visual => ViewMode::Raw,
                                                ViewMode::Raw => ViewMode::Visual,
                                            };
                                            cx.notify();
                                        }
                                    }))
                                    .child("Raw"),
                            )
                            .when(has_ready, |bar| {
                                bar.child(
                                    icon_button(
                                        "context-export-json",
                                        DOWNLOAD,
                                        "Export context snapshot as JSON",
                                    )
                                    .size(px(26.))
                                    .on_click(cx.listener(
                                        |this, _, window, cx| {
                                            this.export_context_json(window, cx);
                                        },
                                    )),
                                )
                            }),
                    ),
            )
            .child(charts::context_stacked_bar(
                snapshot,
                state.hovered_category,
            ))
    }

    fn timeline_header(&self, mode: ChartMode, cx: &mut Context<Self>) -> Div {
        let tab = |id: &'static str, label: &'static str, target: ChartMode| {
            let active = mode == target;
            div()
                .id(id)
                .px(px(6.))
                .py(px(2.))
                .rounded(px(5.))
                .cursor_pointer()
                .text_size(px(12.))
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(rgb(if active { TEXT } else { DIM }))
                .hover(|s| s.text_color(rgb(TEXT)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(state) = &mut this.context_preview {
                        state.chart_mode = target;
                        cx.notify();
                    }
                }))
                .child(label)
        };
        div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(MUTED))
                    .child("Added over time"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(tab("ctx-chart-added", "Added", ChartMode::Added))
                    .child(tab("ctx-chart-total", "Total", ChartMode::Total))
                    .child(tab("ctx-chart-cache", "Cache", ChartMode::Cache)),
            )
    }

    fn session_section(
        &self,
        entity: &Entity<Desktop>,
        snapshot: &ContextSnapshot,
        state: &ContextViewState,
    ) -> Div {
        let denom = snapshot.used_tokens.max(1);
        let rows: Vec<_> = snapshot
            .categories
            .iter()
            .filter(|c| {
                c.tokens > 0 || matches!(c.category, optimal_core::agent::ContextCategory::Messages)
            })
            .collect();

        let mut list = div().w_full().flex().flex_col().gap(px(2.));

        for item in rows {
            let cat = item.category;
            let row_id = cat.as_id();
            let expanded = state.expanded_rows.contains(row_id);
            let selected = state.selected_category == Some(cat);
            let hovered = state.hovered_category == Some(cat);
            let highlighted = hovered || selected || expanded;
            let color = category_color(cat);
            let bar_frac = (item.tokens as f32 / denom as f32).clamp(0.0, 1.0);
            let in_hint = if item.tokens > 0 && item.input_tokens > 0 && item.output_tokens > 0 {
                let in_pct =
                    ((item.input_tokens as f64 / item.tokens as f64) * 100.0).round() as u64;
                Some(format!("{in_pct}% in"))
            } else {
                None
            };
            let has_details = !item.top_items.is_empty();
            let handle = entity.clone();
            let hover_handle = entity.clone();
            let key = row_id.to_owned();

            let row_el = div()
                .id(SharedString::from(format!("ctx-row-{row_id}")))
                .w_full()
                .min_h(px(30.))
                .px(px(8.))
                .py(px(5.))
                .rounded(px(6.))
                .flex()
                .items_center()
                .gap(px(10.))
                .when(selected, |r| r.bg(rgba(NAV_SELECTED)))
                .when(!selected && hovered, |r| r.bg(rgba(NAV_HOVER)))
                .on_hover(move |entering, _, app| {
                    hover_handle.update(app, |this, cx| {
                        if let Some(state) = &mut this.context_preview {
                            if *entering {
                                if state.hovered_category != Some(cat) {
                                    state.hovered_category = Some(cat);
                                    cx.notify();
                                }
                            } else if state.hovered_category == Some(cat) {
                                state.hovered_category = None;
                                cx.notify();
                            }
                        }
                    });
                })
                .when(has_details, |r| {
                    r.cursor_pointer().on_click(move |_, _, app| {
                        handle.update(app, |this, cx| {
                            if let Some(state) = &mut this.context_preview {
                                if !state.expanded_rows.insert(key.clone()) {
                                    state.expanded_rows.remove(&key);
                                }
                                cx.notify();
                            }
                        });
                    })
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .flex_1()
                        .min_w_0()
                        .child(icon(category_icon(cat), 13.).text_color(rgb(color)))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(13.))
                                .font_weight(if highlighted {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(rgb(if highlighted { TEXT } else { MUTED }))
                                .child(cat.label()),
                        )
                        .when_some(in_hint, |r, hint| {
                            r.child(
                                div()
                                    .flex_none()
                                    .text_size(px(11.5))
                                    .text_color(rgb(DIM))
                                    .child(hint),
                            )
                        }),
                )
                .child(progress_meter(bar_frac, color))
                .child(
                    div()
                        .w(px(46.))
                        .flex_none()
                        .text_right()
                        .text_size(px(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(TEXT))
                        .child(compact_tokens(item.tokens)),
                )
                .child(
                    div()
                        .w(px(40.))
                        .flex_none()
                        .text_right()
                        .text_size(px(12.))
                        .text_color(rgb(DIM))
                        .child(format_pct(item.share_pct)),
                );

            list = list.child(row_el);
            if expanded && has_details {
                list = list.child(
                    div()
                        .pl(px(28.))
                        .pr(px(10.))
                        .pb(px(6.))
                        .flex()
                        .flex_col()
                        .gap(px(3.))
                        .children(item.top_items.iter().enumerate().map(|(i, contrib)| {
                            let click_entity = entity.clone();
                            let tip = contrib.label.clone();
                            div()
                                .id(SharedString::from(format!("ctx-contrib-{row_id}-{i}")))
                                .cursor_pointer()
                                .rounded(px(5.))
                                .px(px(6.))
                                .py(px(3.))
                                .hover(|s| s.bg(rgba(NAV_HOVER)))
                                .on_click(move |_, _, app| {
                                    click_entity.update(app, |this, cx| {
                                        if let Some(state) = &mut this.context_preview {
                                            state.selected_detail = Some((row_id.to_owned(), i));
                                            cx.notify();
                                        }
                                    });
                                })
                                .w_full()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .text_size(px(11.5))
                                .tooltip(move |w, a| Tooltip::new(tip.clone()).build(w, a))
                                .child(
                                    div()
                                        .min_w_0()
                                        .flex_1()
                                        .truncate()
                                        .font_family(MONO_FONT)
                                        .text_color(rgb(DIM))
                                        .child(contrib.label.clone()),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .text_color(rgb(MUTED))
                                        .child(compact_tokens(contrib.tokens)),
                                )
                        })),
                );
            }
        }

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(section_heading(
                "Session",
                Some(compact_tokens(snapshot.session_total)),
            ))
            .child(list)
            .when(snapshot.excluded_reasoning_tokens > 0, |sec| {
                sec.child(
                    div()
                        .px(px(8.))
                        .text_size(px(11.5))
                        .text_color(rgb(DIM))
                        .child(format!(
                            "{} reasoning tokens from a different model are excluded from active context.",
                            compact_tokens(snapshot.excluded_reasoning_tokens)
                        )),
                )
            })
    }

    fn setup_section(
        &self,
        entity: &Entity<Desktop>,
        snapshot: &ContextSnapshot,
        state: &ContextViewState,
    ) -> Div {
        let denom = snapshot.used_tokens.max(1);
        let hover_card = entity.clone();
        let mut card = div()
            .id("ctx-setup-card")
            .w_full()
            .rounded(px(10.))
            .border_1()
            .border_color(rgba(if state.hovered_setup {
                0xffffff38
            } else {
                LINE
            }))
            .bg(rgba(TASK_CARD_BG))
            .p(px(6.))
            .flex()
            .flex_col()
            .gap(px(2.))
            .on_hover(move |entering, _, app| {
                hover_card.update(app, |this, cx| {
                    if let Some(state) = &mut this.context_preview {
                        let next = *entering;
                        if state.hovered_setup != next {
                            state.hovered_setup = next;
                            cx.notify();
                        }
                    }
                });
            });

        for row in &snapshot.setup_rows {
            let row_key = format!("setup:{}", row.id);
            let expanded = state.expanded_rows.contains(&row_key);
            let bar_frac = (row.tokens as f32 / denom as f32).clamp(0.0, 1.0);
            let has_items = !row.items.is_empty();
            let handle = entity.clone();
            let toggle_key = row_key.clone();

            card = card.child(
                div()
                    .id(SharedString::from(format!("ctx-setup-{}", row.id)))
                    .w_full()
                    .min_h(px(30.))
                    .px(px(8.))
                    .py(px(5.))
                    .rounded(px(6.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .when(has_items, |el| {
                        el.cursor_pointer()
                            .hover(|s| s.bg(rgba(NAV_HOVER)))
                            .on_click(move |_, _, app| {
                                handle.update(app, |this, cx| {
                                    if let Some(state) = &mut this.context_preview {
                                        if !state.expanded_rows.insert(toggle_key.clone()) {
                                            state.expanded_rows.remove(&toggle_key);
                                        }
                                        cx.notify();
                                    }
                                });
                            })
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .flex_1()
                            .min_w_0()
                            .child(icon(setup_icon(&row.id), 13.).text_color(rgb(MUTED)))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(TEXT))
                                    .child(row.label.clone()),
                            )
                            .when(row.estimated && row.tokens > 0, |el| {
                                el.child(
                                    div()
                                        .flex_none()
                                        .text_size(px(11.))
                                        .text_color(rgb(DIM))
                                        .child("est."),
                                )
                            }),
                    )
                    .child(progress_meter(bar_frac, 0x9a9aa2))
                    .child(
                        div()
                            .w(px(46.))
                            .flex_none()
                            .text_right()
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(TEXT))
                            .child(compact_tokens(row.tokens)),
                    )
                    .child(
                        div()
                            .w(px(40.))
                            .flex_none()
                            .text_right()
                            .text_size(px(12.))
                            .text_color(rgb(DIM))
                            .child(format_pct(row.share_pct)),
                    ),
            );

            if expanded && has_items {
                card = card.child(
                    div()
                        .pl(px(22.))
                        .pr(px(6.))
                        .pb(px(6.))
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .children(row.items.iter().enumerate().map(|(index, item)| {
                            let clickable = row.id != "tool_catalog"
                                || snapshot.tool_details.contains_key(&item.name);
                            let click_entity = entity.clone();
                            let selection = (row.id.clone(), index);
                            div()
                                .id(SharedString::from(format!(
                                    "ctx-setup-item-{}-{}-{index}",
                                    row.id, item.name
                                )))
                                .w_full()
                                .px(px(6.))
                                .py(px(3.))
                                .rounded(px(5.))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .text_size(px(11.5))
                                .when(clickable, |el| {
                                    el.cursor_pointer()
                                        .hover(|s| s.bg(rgba(NAV_HOVER)))
                                        .tooltip(|w, a| Tooltip::new("View details").build(w, a))
                                        .on_click(move |_, _, app| {
                                            click_entity.update(app, |this, cx| {
                                                if let Some(state) = &mut this.context_preview {
                                                    state.selected_detail = Some(selection.clone());
                                                    cx.notify();
                                                }
                                            });
                                        })
                                })
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .font_family(MONO_FONT)
                                        .text_color(rgb(if clickable { MUTED } else { DIM }))
                                        .child(item.name.clone()),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .text_color(rgb(MUTED))
                                        .child(compact_tokens(item.tokens)),
                                )
                        })),
                );
            }
        }

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(section_heading(
                "Setup & rules",
                Some(compact_tokens(snapshot.setup_total)),
            ))
            .child(card)
    }
}

fn section_heading(label: &'static str, right: Option<String>) -> Div {
    div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .px(px(2.))
        .child(
            div()
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(MUTED))
                .child(label),
        )
        .when_some(right, |row, value| {
            row.child(div().text_size(px(12.)).text_color(rgb(DIM)).child(value))
        })
}

fn progress_meter(frac: f32, color: u32) -> Div {
    let pct = frac.clamp(0.0, 1.0) * 100.0;
    div()
        .w(px(72.))
        .h(px(3.5))
        .flex_none()
        .rounded_full()
        .bg(rgb(0x2a2a2d))
        .overflow_hidden()
        .when(frac > 0.0, |track| {
            track.child(
                div()
                    .h_full()
                    .rounded_full()
                    .bg(rgb(color))
                    .w(gpui_kit::relative(pct / 100.0)),
            )
        })
}
