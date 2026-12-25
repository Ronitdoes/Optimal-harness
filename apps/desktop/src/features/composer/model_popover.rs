use super::{menus::*, *};
use crate::app::model_picker::recent::{ProviderCatalog, RecentModel, clean_display_name};
use gpui_kit::component::button::ButtonCustomVariant;
use std::collections::BTreeSet;

const POPOVER_WIDTH: f32 = 368.;
const LIST_MAX_HEIGHT: f32 = 300.;
const ROW_HEIGHT: f32 = 32.;
const HEADER_HEIGHT: f32 = 27.;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PopoverChoice {
    pub(super) provider: String,
    pub(super) model: String,
    pub(super) reasoning: Option<ReasoningSetting>,
}

#[derive(Clone, Debug)]
struct RowEntry {
    provider: String,
    provider_label: String,
    model: String,
    display_name: String,
    effort_label: Option<&'static str>,
    reasoning: Option<ReasoningSetting>,
    free: bool,
    is_recent: bool,
    is_current: bool,
    context_tokens: Option<u64>,
}

struct ProviderGroup {
    name: String,
    loading: bool,
    rows: Vec<RowEntry>,
}

fn effort_rank(effort: ReasoningEffort) -> u8 {
    match effort {
        ReasoningEffort::Minimal => 0,
        ReasoningEffort::Low => 1,
        ReasoningEffort::Medium => 2,
        ReasoningEffort::High => 3,
        ReasoningEffort::Xhigh => 4,
        ReasoningEffort::Max => 5,
    }
}

pub(super) fn short_reasoning_label(setting: ReasoningSetting) -> &'static str {
    match setting {
        ReasoningSetting::Auto => "Auto",
        ReasoningSetting::On => "On",
        ReasoningSetting::Off => "Off",
        ReasoningSetting::Effort(ReasoningEffort::Max) => "Max",
        ReasoningSetting::Effort(ReasoningEffort::Xhigh) => "XHigh",
        ReasoningSetting::Effort(ReasoningEffort::High) => "High",
        ReasoningSetting::Effort(ReasoningEffort::Medium) => "Medium",
        ReasoningSetting::Effort(ReasoningEffort::Low) => "Low",
        ReasoningSetting::Effort(ReasoningEffort::Minimal) => "Minimal",
    }
}

pub(super) fn footer_reasoning_options(
    capability: &ReasoningCapabilities,
) -> Vec<ReasoningSetting> {
    let mut efforts = capability.efforts.clone();
    efforts.sort_by_key(|effort| effort_rank(*effort));
    efforts.dedup();
    match (capability.mandatory, efforts.as_slice()) {
        (true, []) => vec![ReasoningSetting::On],
        (false, []) => vec![ReasoningSetting::Off, ReasoningSetting::On],
        (false, &[single]) => vec![ReasoningSetting::Off, ReasoningSetting::Effort(single)],
        _ => efforts.into_iter().map(ReasoningSetting::Effort).collect(),
    }
}

pub(super) fn active_effort_label(
    capability: Option<&ReasoningCapabilities>,
    setting: ReasoningSetting,
) -> Option<&'static str> {
    let capability = capability?;
    if let Some(fixed) = fixed_reasoning(capability) {
        return Some(fixed);
    }
    if !setting.is_auto() && capability.allows(setting) {
        return Some(short_reasoning_label(setting));
    }
    capability
        .default_effort
        .map(|effort| short_reasoning_label(ReasoningSetting::Effort(effort)))
        .or_else(|| (capability.default_enabled == Some(true)).then_some("On"))
}

pub(super) fn model_trigger_parts(
    display_name: &str,
    effort_label: Option<&'static str>,
) -> (String, Option<&'static str>) {
    if display_name.is_empty() {
        ("Select model".to_owned(), None)
    } else {
        (display_name.to_owned(), effort_label)
    }
}

fn matches_query(query: &str, display_name: &str, model_id: &str, provider_name: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    display_name.to_lowercase().contains(query)
        || model_id.to_lowercase().contains(query)
        || provider_name.to_lowercase().contains(query)
}

fn ordered_provider_ids(
    configured: &[String],
    active_provider: &str,
    catalog_provider: &str,
    catalogs: &BTreeMap<String, ProviderCatalog>,
    providers: &[optimal_providers::ProviderInfo],
) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut ordered = Vec::new();
    for id in std::iter::once(active_provider)
        .chain(std::iter::once(catalog_provider))
        .chain(configured.iter().map(String::as_str))
    {
        if !id.is_empty() && seen.insert(id.to_owned()) {
            ordered.push(id.to_owned());
        }
    }
    let name_of = |id: &str| {
        providers
            .iter()
            .find(|p| p.id == id)
            .map_or(id, |p| p.name.as_str())
            .to_ascii_lowercase()
    };
    let tail_start = ordered
        .iter()
        .position(|id| id != active_provider && id != catalog_provider)
        .unwrap_or(ordered.len());
    ordered[tail_start..].sort_by_key(|a| name_of(a));
    ordered.retain(|id| {
        id == active_provider
            || id == catalog_provider
            || configured.iter().any(|c| c == id)
            || catalogs.get(id).is_some_and(|c| !c.models.is_empty())
    });
    ordered
}

fn build_sections(desktop: &Desktop, query: &str) -> (Vec<RowEntry>, Vec<ProviderGroup>) {
    let current_provider = desktop.provider.as_str();
    let current_model = desktop.model.as_str();
    let current_reasoning = desktop.reasoning();

    let recent_rows: Vec<RowEntry> = desktop
        .recent_models
        .iter()
        .filter_map(|recent: &RecentModel| {
            let provider_label = desktop.provider_display_name(&recent.provider);
            let info = desktop.model_display_info(&recent.provider, &recent.model);
            let free = info.map_or(recent.free, |info| info.free);
            let display_name = info.map_or_else(
                || recent.display_name.clone(),
                |info| clean_display_name(&recent.model, Some(&info.name), free),
            );
            if !matches_query(query, &display_name, &recent.model, &provider_label) {
                return None;
            }
            let cap = desktop.reasoning_capability(&recent.provider, &recent.model);
            let is_current = recent.provider == current_provider && recent.model == current_model;
            let effective_setting = if is_current {
                current_reasoning
            } else {
                recent.reasoning
            };
            let effort_label = active_effort_label(cap, effective_setting).or_else(|| {
                (!effective_setting.is_auto()).then(|| short_reasoning_label(effective_setting))
            });
            let context_tokens = desktop
                .provider_catalogs
                .get(&recent.provider)
                .and_then(|c| c.context_windows.get(&recent.model).copied())
                .or_else(|| desktop.context_windows.get(&recent.model).copied());
            Some(RowEntry {
                provider: recent.provider.clone(),
                provider_label,
                model: recent.model.clone(),
                display_name,
                effort_label,
                reasoning: Some(recent.reasoning),
                free,
                is_recent: true,
                is_current,
                context_tokens,
            })
        })
        .collect();

    let provider_ids = ordered_provider_ids(
        &desktop.configured_providers,
        current_provider,
        &desktop.catalog_provider,
        &desktop.provider_catalogs,
        &desktop.providers,
    );

    let mut groups = Vec::new();
    for id in provider_ids {
        let provider_label = desktop.provider_display_name(&id);
        let catalog = desktop.provider_catalogs.get(&id);
        let models: Vec<String> = if let Some(catalog) = catalog {
            if !catalog.models.is_empty() {
                catalog.models.clone()
            } else if id == desktop.catalog_provider {
                desktop.models.clone()
            } else if id == current_provider && !current_model.is_empty() {
                vec![current_model.to_owned()]
            } else {
                Vec::new()
            }
        } else if id == desktop.catalog_provider {
            desktop.models.clone()
        } else if id == current_provider && !current_model.is_empty() {
            vec![current_model.to_owned()]
        } else {
            Vec::new()
        };
        let loading = catalog.map_or(
            id == desktop.catalog_provider && desktop.models_loading,
            |c| c.loading,
        );
        let mut rows = Vec::new();
        for model in models {
            if model.is_empty() {
                continue;
            }
            let info = desktop.model_display_info(&id, &model);
            let free = info.map_or_else(|| model.ends_with(":free"), |info| info.free);
            let display_name = clean_display_name(&model, info.map(|i| i.name.as_str()), free);
            if !matches_query(query, &display_name, &model, &provider_label) {
                continue;
            }
            let cap = desktop.reasoning_capability(&id, &model);
            let is_current = id == current_provider && model == current_model;
            let recent_match = desktop
                .recent_models
                .iter()
                .find(|entry| entry.provider == id && entry.model == model);
            let effort_label = if is_current {
                active_effort_label(cap, current_reasoning)
            } else if let Some(recent) = recent_match {
                active_effort_label(cap, recent.reasoning)
            } else {
                cap.and_then(|c| c.default_effort)
                    .map(|effort| short_reasoning_label(ReasoningSetting::Effort(effort)))
            };
            let context_tokens = catalog
                .and_then(|c| c.context_windows.get(&model).copied())
                .or_else(|| desktop.context_windows.get(&model).copied());
            rows.push(RowEntry {
                provider: id.clone(),
                provider_label: provider_label.clone(),
                model,
                display_name,
                effort_label,
                reasoning: None,
                free,
                is_recent: false,
                is_current,
                context_tokens,
            });
        }
        if !rows.is_empty() || (loading && query.is_empty()) {
            groups.push(ProviderGroup {
                name: provider_label,
                loading,
                rows,
            });
        }
    }
    (recent_rows, groups)
}

fn flattened_choices_with_offsets(
    recent: &[RowEntry],
    groups: &[ProviderGroup],
) -> (Vec<PopoverChoice>, Vec<(f32, f32)>) {
    let mut choices = Vec::new();
    let mut offsets = Vec::new();
    let mut y = 0.0f32;
    if !recent.is_empty() {
        y += HEADER_HEIGHT;
        for row in recent {
            choices.push(PopoverChoice {
                provider: row.provider.clone(),
                model: row.model.clone(),
                reasoning: row.reasoning,
            });
            offsets.push((y, y + ROW_HEIGHT));
            y += ROW_HEIGHT;
        }
    }
    for group in groups {
        y += HEADER_HEIGHT;
        for row in &group.rows {
            choices.push(PopoverChoice {
                provider: row.provider.clone(),
                model: row.model.clone(),
                reasoning: row.reasoning,
            });
            offsets.push((y, y + ROW_HEIGHT));
            y += ROW_HEIGHT;
        }
    }
    (choices, offsets)
}

fn ensure_offset_visible(handle: &gpui_kit::ScrollHandle, top: f32, bottom: f32) {
    let current = -f32::from(handle.offset().y);
    let max_y = f32::from(handle.max_offset().y).max(0.);
    let target = if top < current {
        top
    } else if bottom > current + LIST_MAX_HEIGHT {
        bottom - LIST_MAX_HEIGHT
    } else {
        return;
    };
    handle.set_offset(point(px(0.), px(-target.clamp(0., max_y))));
}

fn model_row(
    flat_index: usize,
    entry: &RowEntry,
    highlighted: bool,
    locked: bool,
    view: gpui_kit::WeakEntity<Desktop>,
    cx: &mut Context<gpui_kit::component::popover::PopoverState>,
) -> impl IntoElement {
    let provider = entry.provider.clone();
    let model = entry.model.clone();
    let reasoning = entry.reasoning;
    let tooltip_text = match entry.context_tokens {
        Some(tokens) => format!(
            "{} · {} context",
            entry.model,
            super::render::compact_tokens(tokens)
        ),
        None => entry.model.clone(),
    };
    let show_provider = entry.is_recent && !entry.provider_label.is_empty();
    let name_weight = if highlighted || entry.is_current {
        FontWeight::SEMIBOLD
    } else {
        FontWeight::MEDIUM
    };
    div()
        .id(("model-popover-row", flat_index))
        .w_full()
        .h(px(ROW_HEIGHT))
        .flex_none()
        .px(px(10.))
        .rounded(px(8.))
        .flex()
        .items_center()
        .gap(px(8.))
        .overflow_hidden()
        .tooltip(move |window, app| Tooltip::new(tooltip_text.clone()).build(window, app))
        .when(locked, |row| row.opacity(0.45))
        .when(highlighted, |row| row.bg(rgba(SELECTED)))
        .when(!highlighted && !locked, |row| {
            row.cursor_pointer()
                .hover(|style| style.bg(rgba(NAV_HOVER)))
        })
        .when(highlighted && !locked, |row| row.cursor_pointer())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(6.))
                .overflow_hidden()
                .child(
                    div()
                        .min_w_0()
                        .flex_shrink(1.)
                        .truncate()
                        .text_size(px(13.5))
                        .line_height(px(18.))
                        .font_weight(name_weight)
                        .text_color(rgb(TEXT))
                        .child(entry.display_name.clone()),
                )
                .when_some(entry.effort_label, |row, effort| {
                    row.child(
                        div()
                            .flex_none()
                            .text_size(px(13.))
                            .line_height(px(18.))
                            .text_color(rgb(MUTED))
                            .child(effort),
                    )
                })
                .when(show_provider, |row| {
                    row.child(
                        div()
                            .flex_none()
                            .text_size(px(13.))
                            .line_height(px(18.))
                            .text_color(rgb(DIM))
                            .child(format!("· {}", entry.provider_label)),
                    )
                })
                .when(entry.free, |row| {
                    row.child(
                        div()
                            .flex_none()
                            .text_size(px(13.))
                            .line_height(px(18.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(PLAN_LINK))
                            .child("Free"),
                    )
                }),
        )
        .on_click(cx.listener(move |popover, _, window, cx| {
            if locked {
                return;
            }
            popover.dismiss(window, cx);
            let _ = view.update(cx, |this, cx| {
                this.choose_provider_model(provider.clone(), model.clone(), reasoning, cx);
            });
        }))
}

fn section_header(label: impl Into<SharedString>, first: bool) -> Div {
    div()
        .h(px(HEADER_HEIGHT))
        .flex_none()
        .px(px(10.))
        .pt(px(if first { 4. } else { 8. }))
        .pb(px(3.))
        .flex()
        .items_center()
        .text_size(px(12.))
        .line_height(px(16.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(MUTED))
        .child(label.into())
}

impl Desktop {
    pub(crate) fn navigate_model_popover(
        &mut self,
        key: &Keystroke,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.composer_model_popover_open || key.modifiers.number_of_modifiers() != 0 {
            return false;
        }
        match key.key.as_str() {
            "escape" => {
                self.composer_model_popover_open = false;
                cx.stop_propagation();
                cx.notify();
                true
            }
            "up" | "down" => {
                let query = self
                    .fields
                    .composer_models
                    .read(cx)
                    .value()
                    .trim()
                    .to_lowercase();
                let (recent, groups) = build_sections(self, &query);
                let (choices, offsets) = flattened_choices_with_offsets(&recent, &groups);
                let count = choices.len();
                if count > 0 {
                    let current = self.composer_model_highlight.min(count - 1);
                    let next = if key.key == "up" {
                        (current + count - 1) % count
                    } else {
                        (current + 1) % count
                    };
                    self.composer_model_highlight = next;
                    if let Some(&(top, bottom)) = offsets.get(next) {
                        ensure_offset_visible(&self.composer_models_scroll.handle, top, bottom);
                    }
                    cx.notify();
                }
                cx.stop_propagation();
                true
            }
            _ => false,
        }
    }

    pub(crate) fn accept_highlighted_model(&mut self, cx: &mut Context<Self>) {
        if !self.composer_model_popover_open {
            return;
        }
        let query = self
            .fields
            .composer_models
            .read(cx)
            .value()
            .trim()
            .to_lowercase();
        let (recent, groups) = build_sections(self, &query);
        let (choices, _) = flattened_choices_with_offsets(&recent, &groups);
        if let Some(choice) = choices.get(self.composer_model_highlight) {
            self.choose_provider_model(
                choice.provider.clone(),
                choice.model.clone(),
                choice.reasoning,
                cx,
            );
        }
    }

    pub(super) fn model_popover(
        &self,
        compact: bool,
        locked: bool,
        cx: &mut Context<Self>,
    ) -> Popover {
        let search = self.fields.composer_models.clone();
        let focus = search.read(cx).focus_handle(cx);
        let view = cx.weak_entity();
        let open_view = view.clone();
        let open_search = search.clone();
        let wheel = self.composer_models_scroll.wheel.clone();
        let open = self.composer_model_popover_open;
        let display_name = self.model_display_name(&self.provider, &self.model);
        let capability = self.reasoning_capability(&self.provider, &self.model);
        let effort_label = active_effort_label(capability, self.reasoning());
        let (chip_name, chip_effort) = model_trigger_parts(&display_name, effort_label);
        let tooltip = if self.model.is_empty() {
            "Select model · Ctrl+K".to_owned()
        } else {
            format!(
                "{} · {} · Ctrl+K",
                self.model,
                self.provider_display_name(&self.provider)
            )
        };
        let trigger = Button::new("composer-model")
            .custom(
                ButtonCustomVariant::new(cx)
                    .color(rgba(if open { SELECTED } else { 0 }).into())
                    .foreground(rgb(TEXT).into())
                    .hover(rgba(HOVER).into())
                    .active(rgba(SELECTED).into())
                    .shadow(false),
            )
            .h(px(28.))
            .px(px(10.))
            .rounded(px(8.))
            .flex_shrink(1.)
            .min_w_0()
            .max_w(px(if compact { 165. } else { 320. }))
            .accessibility_label(match chip_effort {
                Some(effort) => format!("Model: {chip_name}, {effort}"),
                None => format!("Model: {chip_name}"),
            })
            .tooltip(tooltip)
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .overflow_hidden()
                    .child(
                        div()
                            .min_w_0()
                            .flex_shrink(1.)
                            .truncate()
                            .typography(TypographyRole::ModelSelector)
                            .text_color(rgb(TEXT))
                            .child(chip_name),
                    )
                    .when_some(chip_effort, |chip, effort| {
                        chip.child(
                            div()
                                .flex_none()
                                .typography(TypographyRole::ModelSelector)
                                .text_color(rgb(MUTED))
                                .child(effort),
                        )
                    })
                    .child(icon(DOWN, 12.).text_color(rgb(MUTED))),
            );
        Popover::new("composer-models")
            .anchor(Anchor::BottomLeft)
            .offset(px(8.))
            .open(open)
            .track_focus(&focus)
            .p_0()
            .rounded(px(12.))
            .bg(rgba(CARD))
            .border_1()
            .border_color(rgba(LINE))
            .shadow_md()
            .trigger(trigger)
            .on_open_change(move |is_open, window, app| {
                wheel.cancel();
                let is_open = *is_open;
                if is_open {
                    open_search.update(app, |input, cx| input.set_value("", window, cx));
                }
                let _ = open_view.update(app, |this, cx| {
                    this.composer_model_popover_open = is_open;
                    if is_open {
                        this.model_picker_open = false;
                        this.composer_model_highlight = 0;
                        this.composer_models_scroll
                            .handle
                            .set_offset(point(px(0.), px(0.)));
                        this.send(Request::ConfiguredProviders, Reply::ConfiguredProviders);
                        this.ensure_picker_catalogs();
                    }
                    cx.notify();
                });
            })
            .content(move |_, window, cx| {
                let Some(desktop_entity) = view.upgrade() else {
                    return div();
                };
                let query = search.read(cx).value().trim().to_lowercase();
                let search_focused = search.read(cx).focus_handle(cx).is_focused(window);
                let (
                    scroll,
                    recent,
                    groups,
                    highlight,
                    current_model,
                    current_reasoning,
                    footer_capability,
                    suggestions_enabled,
                ) = {
                    let desktop = desktop_entity.read(cx);
                    let (recent, groups) = build_sections(desktop, &query);
                    let total_rows =
                        recent.len() + groups.iter().map(|group| group.rows.len()).sum::<usize>();
                    let highlight = if total_rows == 0 {
                        0
                    } else {
                        desktop.composer_model_highlight.min(total_rows - 1)
                    };
                    let current_model = desktop.model.clone();
                    let current_provider = desktop.provider.clone();
                    let current_reasoning = desktop.reasoning();
                    let footer_capability = desktop
                        .reasoning_capability(&current_provider, &current_model)
                        .cloned();
                    let suggestions_enabled = desktop.composer_preferences.next_prompt_suggestions;
                    (
                        desktop.composer_models_scroll.clone(),
                        recent,
                        groups,
                        highlight,
                        current_model,
                        current_reasoning,
                        footer_capability,
                        suggestions_enabled,
                    )
                };
                let total_rows =
                    recent.len() + groups.iter().map(|group| group.rows.len()).sum::<usize>();
                let any_loading = groups.iter().any(|group| group.loading);
                let mut list = div()
                    .id("composer-models-list")
                    .max_h(px(LIST_MAX_HEIGHT))
                    .px(px(6.))
                    .pb(px(6.))
                    .flex()
                    .flex_col();
                let mut flat_index = 0usize;
                if !recent.is_empty() {
                    list = list.child(section_header("Recent", true));
                    for entry in &recent {
                        list = list.child(model_row(
                            flat_index,
                            entry,
                            flat_index == highlight,
                            locked,
                            view.clone(),
                            cx,
                        ));
                        flat_index += 1;
                    }
                }
                for (group_index, group) in groups.iter().enumerate() {
                    let is_first = recent.is_empty() && group_index == 0;
                    list = list.child(section_header(group.name.clone(), is_first));
                    if group.rows.is_empty() && group.loading {
                        list = list.children(skeleton_list_rows(
                            &[190., 225., 165., 205.],
                            13.,
                            10.,
                            8.,
                        ));
                    } else {
                        for entry in &group.rows {
                            list = list.child(model_row(
                                flat_index,
                                entry,
                                flat_index == highlight,
                                locked,
                                view.clone(),
                                cx,
                            ));
                            flat_index += 1;
                        }
                    }
                }
                if total_rows == 0 && !any_loading {
                    list = list.child(
                        div()
                            .px(px(10.))
                            .py(px(12.))
                            .text_size(px(13.))
                            .text_color(rgb(MUTED))
                            .child(if query.is_empty() {
                                "No models available."
                            } else {
                                "No models match this search."
                            }),
                    );
                }
                let footer = footer_capability.map(|capability| {
                    let options = footer_reasoning_options(&capability);
                    let fixed = fixed_reasoning(&capability).is_some();
                    let active_setting = if fixed {
                        options.first().copied()
                    } else if current_reasoning.is_auto() {
                        capability
                            .default_effort
                            .map(ReasoningSetting::Effort)
                            .or_else(|| {
                                capability.default_enabled.map(|enabled| {
                                    if enabled {
                                        ReasoningSetting::On
                                    } else {
                                        ReasoningSetting::Off
                                    }
                                })
                            })
                    } else {
                        Some(current_reasoning)
                    };
                    div()
                        .flex_none()
                        .border_t_1()
                        .border_color(rgba(LINE))
                        .px(px(10.))
                        .py(px(8.))
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .children(options.into_iter().enumerate().map(|(index, option)| {
                            let is_active = active_setting == Some(option);
                            let disabled = locked || fixed;
                            let model = current_model.clone();
                            let view = view.clone();
                            div()
                                .id(("model-effort-segment", index))
                                .flex_1()
                                .min_w_0()
                                .h(px(28.))
                                .px(px(6.))
                                .rounded(px(7.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .whitespace_nowrap()
                                .text_size(px(12.5))
                                .line_height(px(16.))
                                .font_weight(if is_active {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(rgb(if is_active { TEXT } else { MUTED }))
                                .when(is_active, |seg| seg.bg(rgba(SELECTED)))
                                .when(disabled && !is_active, |seg| seg.opacity(0.45))
                                .when(!disabled, |seg| {
                                    seg.cursor_pointer().when(!is_active, |s| {
                                        s.hover(|style| {
                                            style.bg(rgba(NAV_HOVER)).text_color(rgb(TEXT))
                                        })
                                    })
                                })
                                .child(short_reasoning_label(option))
                                .on_click(cx.listener(move |popover, _, window, cx| {
                                    if disabled {
                                        return;
                                    }
                                    popover.dismiss(window, cx);
                                    let _ = view.update(cx, |this, cx| {
                                        this.composer_model_popover_open = false;
                                        this.choose_reasoning(&model, option, cx);
                                    });
                                }))
                        }))
                });
                let toggle_view = view.clone();
                let suggestions_toggle = div()
                    .flex_none()
                    .border_t_1()
                    .border_color(rgba(LINE))
                    .px(px(10.))
                    .py(px(8.))
                    .child(
                        div()
                            .id("composer-next-prompt-suggestions-toggle")
                            .w_full()
                            .h(px(28.))
                            .px(px(8.))
                            .rounded(px(7.))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .cursor_pointer()
                            .hover(|style| style.bg(rgba(NAV_HOVER)))
                            .role(gpui_kit::accesskit::Role::Switch)
                            .aria_label("Next-prompt suggestions")
                            .aria_toggled(if suggestions_enabled {
                                gpui_kit::accesskit::Toggled::True
                            } else {
                                gpui_kit::accesskit::Toggled::False
                            })
                            .on_click(cx.listener(move |_, _, window, cx| {
                                let _ = toggle_view.update(cx, |this, cx| {
                                    this.toggle_next_prompt_suggestions(window, cx);
                                });
                            }))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .line_height(px(16.))
                                    .text_color(rgb(TEXT))
                                    .child("Next-prompt suggestions"),
                            )
                            .child(
                                div()
                                    .px(px(7.))
                                    .py(px(2.))
                                    .rounded(px(5.))
                                    .bg(rgba(if suggestions_enabled { SELECTED } else { INPUT }))
                                    .text_size(px(11.5))
                                    .line_height(px(14.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(if suggestions_enabled { TEXT } else { MUTED }))
                                    .child(if suggestions_enabled { "On" } else { "Off" }),
                            ),
                    );
                div()
                    .w(px(POPOVER_WIDTH))
                    .flex()
                    .flex_col()
                    .child(
                        div().px(px(10.)).pt(px(10.)).pb(px(6.)).child(
                            div()
                                .h(px(34.))
                                .px(px(10.))
                                .rounded(px(8.))
                                .bg(rgba(INPUT))
                                .border_1()
                                .border_color(rgba(if search_focused { FOCUS } else { LINE }))
                                .flex()
                                .items_center()
                                .child(
                                    Input::new(&search)
                                        .aria_label("Search models")
                                        .appearance(false)
                                        .bordered(false)
                                        .focus_bordered(false)
                                        .px_0()
                                        .py_0()
                                        .text_size(px(13.5)),
                                ),
                        ),
                    )
                    .child(scroll.vertical(list))
                    .children(footer)
                    .child(suggestions_toggle)
            })
    }
}
