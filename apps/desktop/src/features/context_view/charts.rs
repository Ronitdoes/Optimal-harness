use super::*;
use crate::app::Desktop;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::{
    Bounds, Div, Entity, FontWeight, PathBuilder, canvas, div, fill, point, prelude::*, px, rgb,
    rgba, size,
};
use optimal_runtime::protocol::desktop::ContextSnapshot;
use std::f32::consts::TAU;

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

pub(super) fn context_stacked_bar(snapshot: &ContextSnapshot) -> impl IntoElement {
    let window_tokens = snapshot
        .window_tokens
        .filter(|&w| w > 0)
        .unwrap_or_else(|| snapshot.used_tokens.max(1));
    let segments: Vec<(u32, f32)> = snapshot
        .categories
        .iter()
        .filter(|c| c.tokens > 0)
        .map(|c| {
            (
                category_color(c.category),
                (c.tokens as f32 / window_tokens as f32).clamp(0.0, 1.0),
            )
        })
        .chain((snapshot.setup_total > 0).then(|| {
            (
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
                    // Track
                    window.paint_quad(fill(
                        Bounds::new(point(bounds.origin.x, y), size(bounds.size.width, bar_h)),
                        rgb(0x2d2d30),
                    ));
                    // Segments
                    let mut x: f32 = 0.0;
                    for (color, frac) in &segments {
                        let w = (total_w * *frac).max(2.0);
                        if x >= total_w {
                            break;
                        }
                        let draw_w = w.min(total_w - x);
                        window.paint_quad(fill(
                            Bounds::new(
                                point(bounds.origin.x + px(x), y),
                                size(px((draw_w - 1.0).max(1.0)), bar_h),
                            ),
                            rgb(*color),
                        ));
                        x += draw_w;
                    }
                    // Compaction threshold marker tick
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
        let pct = item.share_pct;
        let flex_weight = (item.tokens as f32 / denom * 1000.0).max(55.0);
        let narrow = pct < 14.0;
        let handle = entity.clone();
        let label = cat.label();
        let tokens_str = compact_tokens(item.tokens);
        let pct_str = format_pct(pct);
        let tip = format!("{label}: {tokens_str} tokens ({pct_str})");

        container = container.child(
            div()
                .id(SharedString::from(format!("ctx-tile-{}", cat.as_id())))
                .h_full()
                .min_w(px(if narrow { 46. } else { 78. }))
                .flex_basis(px(0.))
                .flex_grow(flex_weight)
                .rounded(px(7.))
                .bg(rgb(category_bg(cat)))
                .border_1()
                .border_color(rgba(if is_selected {
                    (category_color(cat) << 8) | 0xff
                } else {
                    0xffffff0f
                }))
                .px(px(9.))
                .py(px(8.))
                .flex()
                .flex_col()
                .justify_between()
                .overflow_hidden()
                .cursor_pointer()
                .hover(|s| s.border_color(rgba(0xffffff2e)))
                .tooltip(move |window, app| Tooltip::new(tip.clone()).build(window, app))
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
                        .when(!narrow, |row| {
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
                                .text_size(px(if narrow { 11.5 } else { 14. }))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(TEXT))
                                .child(pct_str),
                        )
                        .when(!narrow, |row| {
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
        container = container.child(
            div()
                .id("ctx-tile-setup-pill")
                .w(px(26.))
                .h_full()
                .flex_none()
                .rounded(px(7.))
                .bg(rgba(CARD))
                .border_1()
                .border_color(rgba(0xffffff14))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(|s| s.bg(rgba(HOVER)).border_color(rgba(0xffffff2c)))
                .tooltip(move |window, app| Tooltip::new(tip.clone()).build(window, app))
                .child(icon(SLIDERS, 12.).text_color(rgb(MUTED))),
        );
    }

    container
}

pub(super) fn timeline_chart(
    snapshot: &ContextSnapshot,
    mode: ChartMode,
    hovered_bar: Option<usize>,
) -> Div {
    let points = snapshot.timeline.clone();
    let count = points.len();
    let first_label = points
        .first()
        .map(|p| format!("#{} · {}", p.index, compact_tokens(p.total_tokens)))
        .unwrap_or_else(|| "#0".into());
    let last_label = points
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
            ChartMode::Added => points
                .iter()
                .map(|p| {
                    let cat_sum: u64 = p.category_deltas.iter().sum();
                    cat_sum.max(p.added_tokens)
                })
                .max()
                .unwrap_or(1)
                .max(1),
            ChartMode::Total => points
                .iter()
                .map(|p| {
                    let cat_sum: u64 = p.category_totals.iter().sum();
                    cat_sum.max(p.total_tokens)
                })
                .max()
                .unwrap_or(1)
                .max(1),
            ChartMode::Cache => points
                .iter()
                .map(|p| {
                    p.cached_tokens
                        .unwrap_or(0)
                        .saturating_add(p.cache_creation_tokens.unwrap_or(0))
                        .saturating_add(p.uncached_tokens.unwrap_or(0))
                        .max(p.total_tokens)
                })
                .max()
                .unwrap_or(1)
                .max(1),
        };
        let chart_points = points.clone();
        canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                let n = chart_points.len();
                if n == 0 {
                    return;
                }
                let w: f32 = bounds.size.width.into();
                let h: f32 = bounds.size.height.into();
                let gap = if n > 40 { 1.5 } else { 2.5 };
                let bar_w = ((w - gap * (n.saturating_sub(1) as f32)) / n as f32).clamp(2.0, 18.0);
                let start_x = bounds.origin.x;
                let baseline_y = bounds.origin.y + px(h);

                for (i, pt) in chart_points.iter().enumerate() {
                    let x = start_x + px(i as f32 * (bar_w + gap));
                    if pt.compaction_before {
                        window.paint_quad(fill(
                            Bounds::new(point(x - px(1.), bounds.origin.y), size(px(1.), px(h))),
                            rgba(0xf2ca8e66),
                        ));
                    }
                    let mut y_cursor = baseline_y;
                    let mut draw_segment =
                        |y_cursor: &mut gpui_kit::Pixels, val: u64, color: u32| {
                            if val == 0 {
                                return;
                            }
                            let seg_h = ((val as f32 / max_val as f32) * h).max(2.0);
                            let top = (*y_cursor - px(seg_h)).max(bounds.origin.y);
                            let actual_h = *y_cursor - top;
                            if actual_h > px(0.0) {
                                window.paint_quad(fill(
                                    Bounds::new(point(x, top), size(px(bar_w), actual_h)),
                                    rgb(color),
                                ));
                            }
                            *y_cursor = top;
                        };

                    match mode {
                        ChartMode::Added => {
                            let cat_sum: u64 = pt.category_deltas.iter().sum();
                            if cat_sum == 0 {
                                let base = pt.added_tokens.max(1);
                                draw_segment(&mut y_cursor, base, 0xe8e8ea);
                            } else {
                                // Stack non-zero category deltas cleanly.
                                for (cat_idx, &val) in pt.category_deltas.iter().enumerate() {
                                    if val > 0 {
                                        let color = category_color(category_by_index(cat_idx));
                                        draw_segment(&mut y_cursor, val, color);
                                    }
                                }
                            }
                        }
                        ChartMode::Total => {
                            let cat_sum: u64 = pt.category_totals.iter().sum();
                            if cat_sum == 0 {
                                draw_segment(&mut y_cursor, pt.total_tokens, 0x71717a);
                            } else {
                                for (cat_idx, &val) in pt.category_totals.iter().enumerate() {
                                    if val > 0 {
                                        let color = category_color(category_by_index(cat_idx));
                                        draw_segment(&mut y_cursor, val, color);
                                    }
                                }
                            }
                        }
                        ChartMode::Cache => {
                            if let Some(cached) = pt.cached_tokens {
                                draw_segment(&mut y_cursor, cached, CTX_CACHE_READ);
                                if let Some(created) = pt.cache_creation_tokens {
                                    draw_segment(&mut y_cursor, created, CTX_CACHE_WRITE);
                                }
                                if let Some(uncached) = pt.uncached_tokens {
                                    draw_segment(&mut y_cursor, uncached, CTX_CACHE_MISS);
                                }
                            } else {
                                draw_segment(&mut y_cursor, pt.total_tokens, 0x35353a);
                            }
                        }
                    }

                    if hovered_bar == Some(i) {
                        window.paint_quad(fill(
                            Bounds::new(point(x, bounds.origin.y), size(px(bar_w), px(h))),
                            rgba(0xffffff18),
                        ));
                    }
                }
            },
        )
        .w_full()
        .h(px(64.))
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
