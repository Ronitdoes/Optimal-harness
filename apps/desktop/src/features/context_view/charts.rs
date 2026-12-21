use super::*;
use crate::app::Desktop;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::{
    Bounds, Div, Entity, FontWeight, PathBuilder, canvas, div, fill, point, prelude::*, px, rgb,
    rgba, size,
};
use optimal_runtime::protocol::desktop::{ContextSnapshot, ContextTurnPoint};
use std::f32::consts::TAU;

pub(super) const MAX_CHART_BARS: usize = 48;
const DIM_ALPHA: u32 = 0x38;

fn dim_color(color: u32, dimmed: bool) -> gpui_kit::Rgba {
    if dimmed {
        rgba((color << 8) | DIM_ALPHA)
    } else {
        rgb(color)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TimelineBucket {
    pub(super) first_index: usize,
    pub(super) last_index: usize,
    pub(super) added_tokens: u64,
    pub(super) total_tokens: u64,
    pub(super) category_deltas: [u64; 7],
    pub(super) category_totals: [u64; 7],
    pub(super) dominant: Option<ContextCategory>,
    pub(super) cached_tokens: Option<u64>,
    pub(super) cache_creation_tokens: Option<u64>,
    pub(super) uncached_tokens: Option<u64>,
    pub(super) compaction_before: bool,
}

impl TimelineBucket {
    pub(super) fn range_label(&self) -> String {
        if self.first_index == self.last_index {
            format!("#{}", self.first_index)
        } else {
            format!("#{}–#{}", self.first_index, self.last_index)
        }
    }
}

pub(super) fn bucket_timeline(points: &[ContextTurnPoint], max_bars: usize) -> Vec<TimelineBucket> {
    if points.is_empty() || max_bars == 0 {
        return Vec::new();
    }
    let chunk_size = points.len().div_ceil(max_bars);
    points
        .chunks(chunk_size)
        .map(|chunk| {
            let first = &chunk[0];
            let last = chunk.last().unwrap();
            let mut added_tokens = 0u64;
            let mut category_deltas = [0u64; 7];
            let mut compaction_before = false;
            let mut any_cached = false;
            let mut any_created = false;
            let mut any_uncached = false;
            let mut cached = 0u64;
            let mut created = 0u64;
            let mut uncached = 0u64;

            for pt in chunk {
                added_tokens = added_tokens.saturating_add(pt.added_tokens);
                for i in 0..7 {
                    category_deltas[i] = category_deltas[i].saturating_add(pt.category_deltas[i]);
                }
                compaction_before |= pt.compaction_before;
                if let Some(v) = pt.cached_tokens {
                    any_cached = true;
                    cached = cached.saturating_add(v);
                }
                if let Some(v) = pt.cache_creation_tokens {
                    any_created = true;
                    created = created.saturating_add(v);
                }
                if let Some(v) = pt.uncached_tokens {
                    any_uncached = true;
                    uncached = uncached.saturating_add(v);
                }
            }

            let dominant = category_deltas
                .iter()
                .enumerate()
                .filter(|(_, val)| **val > 0)
                .max_by_key(|(_, val)| **val)
                .map(|(idx, _)| category_by_index(idx));

            TimelineBucket {
                first_index: first.index,
                last_index: last.index,
                added_tokens,
                total_tokens: last.total_tokens,
                category_deltas,
                category_totals: last.category_totals,
                dominant,
                cached_tokens: any_cached.then_some(cached),
                cache_creation_tokens: any_created.then_some(created),
                uncached_tokens: any_uncached.then_some(uncached),
                compaction_before,
            }
        })
        .collect()
}

pub(super) fn context_progress_ring(ratio: f32, ring_px: f32) -> impl IntoElement {
    let clamped = ratio.clamp(0.0, 1.0);
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let center = bounds.center();
            let radius = px((ring_px - 3.0) * 0.5);
            let radii = point(radius, radius);
            let top = center - point(px(0.), radius);
            let at = |fraction: f32| {
                let angle = TAU * fraction;
                center + point(radius * angle.sin(), -radius * angle.cos())
            };
            let mut stroke = |fraction: f32, color| {
                let mut arc = PathBuilder::stroke(px(2.0));
                arc.move_to(top);
                if fraction > 0.5 {
                    arc.arc_to(radii, px(0.), false, true, at(0.5));
                }
                let end = if fraction >= 1.0 { top } else { at(fraction) };
                arc.arc_to(radii, px(0.), false, true, end);
                if let Ok(path) = arc.build() {
                    window.paint_path(path, rgb(color));
                }
            };
            stroke(1.0, 0x3a3a3d);
            if clamped > 0.0 {
                stroke(clamped.max(0.025), TEXT);
            }
        },
    )
    .size(px(ring_px))
    .flex_none()
}

pub(super) fn context_stacked_bar(
    snapshot: &ContextSnapshot,
    hovered: Option<ContextCategory>,
) -> impl IntoElement {
    let window_tokens = snapshot
        .window_tokens
        .filter(|&w| w > 0)
        .unwrap_or_else(|| snapshot.used_tokens.max(1));
    let segments: Vec<(Option<ContextCategory>, u32, f32)> = snapshot
        .categories
        .iter()
        .filter(|c| c.tokens > 0)
        .map(|c| {
            (
                Some(c.category),
                category_color(c.category),
                (c.tokens as f32 / window_tokens as f32).clamp(0.0, 1.0),
            )
        })
        .chain((snapshot.setup_total > 0).then(|| {
            (
                None,
                0x71717a,
                (snapshot.setup_total as f32 / window_tokens as f32).clamp(0.0, 1.0),
            )
        }))
        .collect();
    let threshold_frac = snapshot
        .compaction_threshold_tokens
        .map(|t| (t as f32 / window_tokens as f32).clamp(0.02, 0.99));
    let tip = match (
        snapshot.compaction_threshold_tokens,
        snapshot.reserve_tokens,
    ) {
        (Some(threshold), Some(reserve)) => format!(
            "Compaction triggers at {} tokens ({} reserved for output)",
            compact_tokens(threshold),
            compact_tokens(reserve)
        ),
        (Some(threshold), None) => {
            format!(
                "Compaction triggers at {} tokens",
                compact_tokens(threshold)
            )
        }
        _ => "Context window utilization".into(),
    };

    div()
        .id("context-top-bar")
        .w_full()
        .h(px(10.))
        .flex()
        .items_center()
        .tooltip(move |window, app| Tooltip::new(tip.clone()).build(window, app))
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, (), window, _| {
                    let bar_h = px(3.0);
                    let y = bounds.origin.y + (bounds.size.height - bar_h) * 0.5;
                    let total_w: f32 = bounds.size.width.into();
                    window.paint_quad(fill(
                        Bounds::new(point(bounds.origin.x, y), size(bounds.size.width, bar_h)),
                        rgb(0x2d2d30),
                    ));
                    let mut x: f32 = 0.0;
                    for (cat, color, frac) in &segments {
                        let w = (total_w * *frac).max(2.0);
                        if x >= total_w {
                            break;
                        }
                        let draw_w = w.min(total_w - x);
                        let dimmed = hovered.is_some() && *cat != hovered;
                        window.paint_quad(fill(
                            Bounds::new(
                                point(bounds.origin.x + px(x), y),
                                size(px((draw_w - 1.0).max(1.0)), bar_h),
                            ),
                            dim_color(*color, dimmed),
                        ));
                        x += draw_w;
                    }
                    if let Some(frac) = threshold_frac {
                        let tx = bounds.origin.x + px((total_w * frac).round());
                        window.paint_quad(fill(
                            Bounds::new(
                                point(tx, bounds.origin.y),
                                size(px(1.5), bounds.size.height),
                            ),
                            rgba(0xd4d4d888),
                        ));
                    }
                },
            )
            .size_full(),
        )
}

pub(super) fn treemap_strip(
    entity: &Entity<Desktop>,
    snapshot: &ContextSnapshot,
    selected: Option<ContextCategory>,
    hovered: Option<ContextCategory>,
    hovered_setup: bool,
) -> Div {
    let denom = snapshot.used_tokens.max(1) as f32;
    let visible: Vec<_> = snapshot
        .categories
        .iter()
        .filter(|c| c.tokens > 0 && (c.tokens as f32 / denom) >= 0.03)
        .take(4)
        .collect();
    let shown_sum: u64 = visible.iter().map(|c| c.tokens).sum();
    let other_tokens = snapshot.used_tokens.saturating_sub(shown_sum);

    let mut container = div()
        .w_full()
        .h(px(86.))
        .rounded(px(10.))
        .border_1()
        .border_color(rgba(LINE))
        .bg(rgba(TASK_CARD_BG))
        .p(px(4.))
        .flex()
        .gap(px(4.));

    if visible.is_empty() {
        return container.items_center().justify_center().child(
            div()
                .text_size(px(12.5))
                .text_color(rgb(DIM))
                .child("No session tokens recorded yet"),
        );
    }

    for item in &visible {
        let cat = item.category;
        let is_selected = selected == Some(cat);
        let is_hovered = hovered == Some(cat);
        let pct = item.share_pct;
        let flex_weight = (item.tokens as f32 / denom * 1000.0).max(55.0);
        let show_label = pct >= 8.0;
        let show_tokens = pct >= 14.0;
        let handle = entity.clone();
        let hover_handle = entity.clone();
        let label = cat.label();
        let tokens_str = compact_tokens(item.tokens);
        let pct_str = format_pct(pct);
        let tip = format!("{label}: {tokens_str} tokens ({pct_str})");
        let border_color = if is_selected {
            (category_color(cat) << 8) | 0xff
        } else if is_hovered {
            (category_color(cat) << 8) | 0xcc
        } else {
            0xffffff0f
        };

        container = container.child(
            div()
                .id(SharedString::from(format!("ctx-tile-{}", cat.as_id())))
                .h_full()
                .min_w(px(if show_label { 72. } else { 46. }))
                .flex_basis(px(0.))
                .flex_grow(flex_weight)
                .rounded(px(7.))
                .bg(rgb(category_bg(cat)))
                .border_1()
                .border_color(rgba(border_color))
                .px(px(9.))
                .py(px(8.))
                .flex()
                .flex_col()
                .justify_between()
                .overflow_hidden()
                .cursor_pointer()
                .tooltip(move |window, app| Tooltip::new(tip.clone()).build(window, app))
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
                .on_click(move |_, _, app| {
                    handle.update(app, |this, cx| {
                        if let Some(state) = &mut this.context_preview {
                            if state.selected_category == Some(cat) {
                                state.selected_category = None;
                            } else {
                                state.selected_category = Some(cat);
                                state.expanded_rows.insert(cat.as_id().into());
                            }
                            cx.notify();
                        }
                    });
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .min_w_0()
                        .child(icon(category_icon(cat), 12.).text_color(rgb(category_color(cat))))
                        .when(show_label, |row| {
                            row.child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(TEXT))
                                    .child(label),
                            )
                        }),
                )
                .child(
                    div()
                        .flex()
                        .items_baseline()
                        .gap(px(5.))
                        .min_w_0()
                        .child(
                            div()
                                .text_size(px(if show_tokens { 14. } else { 12. }))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(TEXT))
                                .child(pct_str),
                        )
                        .when(show_tokens, |row| {
                            row.child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(rgb(DIM))
                                    .child(tokens_str),
                            )
                        }),
                ),
        );
    }

    if other_tokens > 0 || snapshot.setup_total > 0 {
        let other_pct = format_pct(other_tokens as f64 / denom as f64 * 100.0);
        let tip = format!(
            "Other & Setup: {} tokens ({other_pct})",
            compact_tokens(other_tokens)
        );
        let hover_handle = entity.clone();
        container = container.child(
            div()
                .id("ctx-tile-setup-pill")
                .w(px(26.))
                .h_full()
                .flex_none()
                .rounded(px(7.))
                .bg(rgba(if hovered_setup { HOVER } else { CARD }))
                .border_1()
                .border_color(rgba(if hovered_setup {
                    0xffffff40
                } else {
                    0xffffff14
                }))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .tooltip(move |window, app| Tooltip::new(tip.clone()).build(window, app))
                .on_hover(move |entering, _, app| {
                    hover_handle.update(app, |this, cx| {
                        if let Some(state) = &mut this.context_preview {
                            let next = *entering;
                            if state.hovered_setup != next {
                                state.hovered_setup = next;
                                cx.notify();
                            }
                        }
                    });
                })
                .child(icon(LAYERS, 12.).text_color(rgb(if hovered_setup { TEXT } else { MUTED }))),
        );
    }

    container
}

pub(super) fn timeline_chart(
    entity: &Entity<Desktop>,
    snapshot: &ContextSnapshot,
    mode: ChartMode,
    hovered_bar: Option<usize>,
    hovered_category: Option<ContextCategory>,
) -> Div {
    let buckets = bucket_timeline(&snapshot.timeline, MAX_CHART_BARS);
    let count = buckets.len();
    let first_label = snapshot
        .timeline
        .first()
        .map(|p| format!("#{} · {}", p.index, compact_tokens(p.total_tokens)))
        .unwrap_or_else(|| "#0".into());
    let last_label = snapshot
        .timeline
        .last()
        .map(|p| format!("#{} · {}", p.index, compact_tokens(p.total_tokens)))
        .unwrap_or_default();
    let center_label = match mode {
        ChartMode::Added => {
            if snapshot.peak_added_tokens > 0 {
                format!("peak +{}", compact_tokens(snapshot.peak_added_tokens))
            } else {
                String::new()
            }
        }
        ChartMode::Total => snapshot
            .window_tokens
            .map(|w| format!("cap {}", compact_tokens(w)))
            .unwrap_or_default(),
        ChartMode::Cache => snapshot
            .cache_hit_ratio
            .map(|r| format!("avg hit {}", format_cache_hit(r)))
            .unwrap_or_else(|| "no cache data".into()),
    };

    let empty_cache = mode == ChartMode::Cache && !snapshot.cache_reported;
    let body: gpui_kit::AnyElement = if count == 0 {
        div()
            .h(px(72.))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(12.))
            .text_color(rgb(DIM))
            .child("Timeline appears after the first model request")
            .into_any_element()
    } else if empty_cache {
        div()
            .h(px(72.))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(12.))
            .text_color(rgb(DIM))
            .child("This provider did not report prompt cache metrics")
            .into_any_element()
    } else {
        let max_val: u64 = match mode {
            ChartMode::Added => buckets
                .iter()
                .map(|b| {
                    let cat_sum: u64 = b.category_deltas.iter().sum();
                    cat_sum.max(b.added_tokens)
                })
                .max()
                .unwrap_or(1)
                .max(1),
            ChartMode::Total => buckets
                .iter()
                .map(|b| {
                    let cat_sum: u64 = b.category_totals.iter().sum();
                    cat_sum.max(b.total_tokens)
                })
                .max()
                .unwrap_or(1)
                .max(1),
            ChartMode::Cache => buckets
                .iter()
                .map(|b| {
                    b.cached_tokens
                        .unwrap_or(0)
                        .saturating_add(b.cache_creation_tokens.unwrap_or(0))
                        .saturating_add(b.uncached_tokens.unwrap_or(0))
                        .max(b.total_tokens)
                })
                .max()
                .unwrap_or(1)
                .max(1),
        };
        let chart_buckets = buckets.clone();
        let bar_canvas = canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                let n = chart_buckets.len();
                if n == 0 {
                    return;
                }
                let w: f32 = bounds.size.width.into();
                let h: f32 = bounds.size.height.into();
                let gap = 3.0_f32;
                let bar_w = ((w - gap * (n.saturating_sub(1) as f32)) / n as f32).max(2.0);
                let start_x = bounds.origin.x;
                let baseline_y = bounds.origin.y + px(h);

                for (i, bucket) in chart_buckets.iter().enumerate() {
                    let x = start_x + px(i as f32 * (bar_w + gap));
                    if bucket.compaction_before {
                        window.paint_quad(fill(
                            Bounds::new(point(x - px(1.5), bounds.origin.y), size(px(1.), px(h))),
                            rgba(0xf2ca8e66),
                        ));
                    }
                    let mut y_cursor = baseline_y;
                    let mut draw_segment = |y_cursor: &mut gpui_kit::Pixels,
                                            val: u64,
                                            color: u32,
                                            dimmed: bool,
                                            sqrt: bool| {
                        if val == 0 {
                            return;
                        }
                        let norm = (val as f32 / max_val as f32).clamp(0.0, 1.0);
                        let frac = if sqrt { norm.sqrt() } else { norm };
                        let seg_h = (frac * h).max(3.0);
                        let top = (*y_cursor - px(seg_h)).max(bounds.origin.y);
                        let actual_h = *y_cursor - top;
                        if actual_h > px(0.0) {
                            window.paint_quad(fill(
                                Bounds::new(point(x, top), size(px(bar_w), actual_h)),
                                dim_color(color, dimmed),
                            ));
                        }
                        *y_cursor = top;
                    };

                    match mode {
                        ChartMode::Added => {
                            let cat_sum: u64 = bucket.category_deltas.iter().sum();
                            let total = cat_sum.max(bucket.added_tokens);
                            let dom = bucket.dominant;
                            match (hovered_category, dom) {
                                (Some(target), Some(_)) => {
                                    let target_idx = ContextCategory::ALL
                                        .iter()
                                        .position(|&c| c == target)
                                        .unwrap_or(0);
                                    let target_val = bucket.category_deltas[target_idx];
                                    let bar_frac = (total as f32 / max_val as f32).clamp(0.0, 1.0);
                                    let total_h = (bar_frac.sqrt() * h).max(3.0);
                                    if target_val > 0 {
                                        let share = if cat_sum > 0 {
                                            (target_val as f32 / cat_sum as f32).clamp(0.0, 1.0)
                                        } else {
                                            1.0
                                        };
                                        let bright_h = (total_h * share).max(3.0);
                                        let rest_h = (total_h - bright_h).max(0.0);
                                        let bright_top =
                                            (baseline_y - px(bright_h)).max(bounds.origin.y);
                                        window.paint_quad(fill(
                                            Bounds::new(
                                                point(x, bright_top),
                                                size(px(bar_w), baseline_y - bright_top),
                                            ),
                                            rgb(category_color(target)),
                                        ));
                                        if rest_h > 0.5 {
                                            let dom_color = dom.map_or(0x71717a, category_color);
                                            let rest_top =
                                                (bright_top - px(rest_h)).max(bounds.origin.y);
                                            window.paint_quad(fill(
                                                Bounds::new(
                                                    point(x, rest_top),
                                                    size(px(bar_w), bright_top - rest_top),
                                                ),
                                                dim_color(dom_color, true),
                                            ));
                                        }
                                    } else {
                                        let dom_color = dom.map_or(0x71717a, category_color);
                                        draw_segment(&mut y_cursor, total, dom_color, true, true);
                                    }
                                }
                                (_, Some(dom_cat)) => {
                                    draw_segment(
                                        &mut y_cursor,
                                        total,
                                        category_color(dom_cat),
                                        false,
                                        true,
                                    );
                                }
                                (_, None) => {
                                    let dimmed = hovered_category.is_some();
                                    draw_segment(
                                        &mut y_cursor,
                                        bucket.added_tokens.max(1),
                                        0x71717a,
                                        dimmed,
                                        true,
                                    );
                                }
                            }
                        }
                        ChartMode::Total => {
                            let cat_sum: u64 = bucket.category_totals.iter().sum();
                            if cat_sum == 0 {
                                let dimmed = hovered_category.is_some();
                                draw_segment(
                                    &mut y_cursor,
                                    bucket.total_tokens,
                                    0x71717a,
                                    dimmed,
                                    false,
                                );
                            } else {
                                for (cat_idx, &val) in bucket.category_totals.iter().enumerate() {
                                    if val > 0 {
                                        let cat = category_by_index(cat_idx);
                                        let dimmed = hovered_category.is_some()
                                            && hovered_category != Some(cat);
                                        draw_segment(
                                            &mut y_cursor,
                                            val,
                                            category_color(cat),
                                            dimmed,
                                            false,
                                        );
                                    }
                                }
                            }
                        }
                        ChartMode::Cache => {
                            if let Some(cached) = bucket.cached_tokens {
                                draw_segment(&mut y_cursor, cached, CTX_CACHE_READ, false, false);
                                if let Some(created) = bucket.cache_creation_tokens {
                                    draw_segment(
                                        &mut y_cursor,
                                        created,
                                        CTX_CACHE_WRITE,
                                        false,
                                        false,
                                    );
                                }
                                if let Some(uncached) = bucket.uncached_tokens {
                                    draw_segment(
                                        &mut y_cursor,
                                        uncached,
                                        CTX_CACHE_MISS,
                                        false,
                                        false,
                                    );
                                }
                            } else {
                                draw_segment(
                                    &mut y_cursor,
                                    bucket.total_tokens,
                                    0x35353a,
                                    false,
                                    false,
                                );
                            }
                        }
                    }

                    if hovered_bar == Some(i) {
                        window.paint_quad(fill(
                            Bounds::new(point(x, bounds.origin.y), size(px(bar_w), px(h))),
                            rgba(0xffffff14),
                        ));
                    }
                }
            },
        )
        .size_full();

        let mut overlay = div()
            .absolute()
            .inset_0()
            .flex()
            .items_stretch()
            .gap(px(3.));
        for (i, bucket) in buckets.iter().enumerate() {
            let range = bucket.range_label();
            let tip = match mode {
                ChartMode::Added => {
                    let dom = bucket.dominant.map_or("Mixed", ContextCategory::label);
                    format!("{range} · +{} ({dom})", compact_tokens(bucket.added_tokens))
                }
                ChartMode::Total => {
                    format!("{range} · {} total", compact_tokens(bucket.total_tokens))
                }
                ChartMode::Cache => {
                    let cached = bucket.cached_tokens.unwrap_or(0);
                    let uncached = bucket.uncached_tokens.unwrap_or(0);
                    let denom = cached.saturating_add(uncached).max(1);
                    format!(
                        "{range} · {} cached ({})",
                        compact_tokens(cached),
                        format_cache_hit(cached as f64 / denom as f64)
                    )
                }
            };
            let hover_handle = entity.clone();
            overlay = overlay.child(
                div()
                    .id(SharedString::from(format!("ctx-bar-{i}")))
                    .flex_1()
                    .h_full()
                    .tooltip(move |window, app| Tooltip::new(tip.clone()).build(window, app))
                    .on_hover(move |entering, _, app| {
                        hover_handle.update(app, |this, cx| {
                            if let Some(state) = &mut this.context_preview {
                                if *entering {
                                    if state.hovered_bar != Some(i) {
                                        state.hovered_bar = Some(i);
                                        cx.notify();
                                    }
                                } else if state.hovered_bar == Some(i) {
                                    state.hovered_bar = None;
                                    cx.notify();
                                }
                            }
                        });
                    }),
            );
        }

        div()
            .relative()
            .w_full()
            .h(px(64.))
            .child(bar_canvas)
            .child(overlay)
            .into_any_element()
    };

    div()
        .w_full()
        .rounded(px(10.))
        .border_1()
        .border_color(rgba(LINE))
        .bg(rgba(TASK_CARD_BG))
        .px(px(10.))
        .pt(px(10.))
        .pb(px(7.))
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(body)
        .when(count > 0, |card| {
            card.child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_size(px(11.))
                    .text_color(rgb(DIM))
                    .child(div().child(first_label))
                    .child(div().child(center_label))
                    .child(div().child(last_label)),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pt(index: usize, added: u64, total: u64, deltas: [u64; 7]) -> ContextTurnPoint {
        ContextTurnPoint {
            index,
            run_id: None,
            sequence: index as i64,
            model: None,
            total_tokens: total,
            added_tokens: added,
            category_deltas: deltas,
            category_totals: deltas,
            cached_tokens: Some(total / 2),
            cache_creation_tokens: Some(0),
            uncached_tokens: Some(total / 2),
            compaction_before: false,
            estimated: false,
        }
    }

    #[test]
    fn bucket_timeline_preserves_short_histories_and_caps_long_ones() {
        let short: Vec<_> = (1..=10)
            .map(|i| pt(i, 100, i as u64 * 100, [100, 0, 0, 0, 0, 0, 0]))
            .collect();
        let short_buckets = bucket_timeline(&short, MAX_CHART_BARS);
        assert_eq!(short_buckets.len(), 10);
        assert_eq!(short_buckets[0].range_label(), "#1");
        assert_eq!(short_buckets[0].dominant, Some(ContextCategory::Shell));

        let long: Vec<_> = (1..=189)
            .map(|i| {
                let mut deltas = [0; 7];
                deltas[1] = 200; // Files
                if i == 50 {
                    deltas[5] = 144_000; // Messages outlier spike
                }
                pt(i, deltas.iter().sum(), i as u64 * 200, deltas)
            })
            .collect();
        let long_buckets = bucket_timeline(&long, MAX_CHART_BARS);
        assert!(long_buckets.len() <= MAX_CHART_BARS);
        assert_eq!(long_buckets.first().unwrap().first_index, 1);
        assert_eq!(long_buckets.last().unwrap().last_index, 189);
        let spike = long_buckets
            .iter()
            .find(|b| b.first_index <= 50 && b.last_index >= 50)
            .unwrap();
        assert_eq!(spike.dominant, Some(ContextCategory::Messages));
        assert!(spike.added_tokens >= 144_000);
    }
}
