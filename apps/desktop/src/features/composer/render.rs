use super::{menus::*, *};

pub(super) fn compact_tokens(tokens: u64) -> String {
    let (unit, suffix) = match tokens {
        1_000_000.. => (1_000_000., "M"),
        1_000.. => (1_000., "k"),
        _ => return tokens.to_string(),
    };
    let number = format!("{:.1}", tokens as f64 / unit);
    format!("{}{suffix}", number.trim_end_matches(".0"))
}

pub(super) fn context_limit(
    context: &PromptContext,
    selected_model: &str,
    configured: Option<u64>,
    catalog: &BTreeMap<String, u64>,
) -> Option<u64> {
    let model = context.model.as_deref().unwrap_or(selected_model);
    context
        .window_tokens
        .filter(|&limit| limit > 0)
        .or_else(|| {
            catalog
                .get(model)
                .copied()
                .into_iter()
                .chain(configured.filter(|_| model == selected_model))
                .min()
        })
}

pub(super) fn context_ring(ratio: f32) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let center = bounds.center();
            let radius = px(6.5);
            let radii = point(radius, radius);
            let top = center - point(px(0.), radius);
            let at = |fraction: f32| {
                let angle = TAU * fraction;
                center + point(radius * angle.sin(), -radius * angle.cos())
            };
            let mut stroke = |fraction: f32, color| {
                let mut arc = PathBuilder::stroke(px(2.));
                arc.move_to(top);
                if fraction > 0.5 {
                    arc.arc_to(radii, px(0.), false, true, at(0.5));
                }
                let end = if fraction >= 1. { top } else { at(fraction) };
                arc.arc_to(radii, px(0.), false, true, end);
                if let Ok(path) = arc.build() {
                    window.paint_path(path, rgb(color));
                }
            };
            stroke(1., 0x444444);
            if ratio > 0. {
                stroke(ratio.max(0.025), MUTED);
            }
        },
    )
    .size(px(15.))
}

impl Desktop {
    pub(crate) fn context_limit(&self, context: &PromptContext) -> Option<u64> {
        let configured = self
            .selected_config()
            .map_or(&self.new_tokens, |config| &config.tokens)
            .max_context_tokens;
        context_limit(context, &self.model, configured, &self.context_windows)
    }

    pub(crate) fn composer(&self, compact: bool, window: &Window, cx: &mut Context<Self>) -> Div {
        let active = self.transcript.activity.active;
        let locked = self.prompt_locked() || self.has_pending_questions();
        let plan = self.plan_mode;
        let input = self.fields.prompt.read(cx);
        let focused = input.focus_handle(cx).is_focused(window);
        let has_draft = self.draft_has_text || !self.attachments.is_empty();
        let show_attachment_menu = self.attachment_menu_open(window, cx);
        let ghost_suggestion = (!has_draft
            && !locked
            && !active
            && !show_attachment_menu
            && self.slash_selection.is_none()
            && self.fields.prompt.read(cx).value().is_empty())
        .then(|| self.suggestion.visible_text().cloned())
        .flatten();
        let projects = self.search_picker(
            Picker::Project,
            action_icon(
                button("composer-project", self.workspace_name()).ghost(),
                FOLDER,
            )
            .small()
            .max_w(px(if compact { 136. } else { 196. }))
            .dropdown_caret(true)
            .disabled(locked),
            cx,
        );
        let models = self.model_popover(compact, locked || active, cx);
        div()
            .relative()
            .w_full()
            .flex()
            .flex_col()
            .gap_1()
            .p_1()
            .rounded(px(17.))
            .border_1()
            .border_color(rgba(LINE))
            .bg(rgba(PANEL))
            .shadow_sm()
            .child(
                div()
                    .relative()
                    .flex()
                    .items_center()
                    .gap_1()
                    .min_w_0()
                    .px_2()
                    .py_1()
                    .rounded(px(12.))
                    .overflow_hidden()
                    .child(
                        div().absolute().inset_0().child(
                            self.prompt_ripple
                                .clone()
                                .cached(div().size_full().style().clone()),
                        ),
                    )
                    .child(
                        muted(if compact { "Local" } else { "Local workspace" })
                            .flex_none()
                            .mr_1(),
                    )
                    .child(projects)
                    .when_some(self.selected.as_ref(), |bar, key| {
                        bar.child(muted("/").text_color(rgb(DIM)))
                            .child(self.branch_context(key, locked, cx))
                    }),
            )
            .child(
                div()
                    .id("composer")
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .rounded(px(13.))
                    .border_1()
                    .border_color(rgba(if focused { FOCUS } else { LINE }))
                    .bg(rgba(COMPOSER))
                    .when(self.has_image_attachments(), |composer| {
                        composer.child(self.image_attachment_chips(cx))
                    })
                    .when(plan, |composer| {
                        composer.child(
                            div().px_3().pt_2().flex().items_center().child(
                                div()
                                    .id("composer-plan")
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .px(px(6.))
                                    .py(px(2.))
                                    .rounded(px(6.))
                                    .when(self.plan_mode && !(locked || active), |el| {
                                        el.cursor_pointer()
                                            .hover(|s| s.bg(rgba(HOVER)))
                                            .tooltip(|window, app| {
                                                Tooltip::new("Plan mode active · Click to exit")
                                                    .build(window, app)
                                            })
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.toggle_plan_mode(cx);
                                                this.focus_prompt(window, cx);
                                            }))
                                    })
                                    .child(icon(PLAN_ICON, 13.).text_color(rgb(DIM)))
                                    .child(
                                        div()
                                            .text_size(px(UI_FONT_SIZE))
                                            .line_height(px(18.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(PLAN_LINK))
                                            .child("plan"),
                                    ),
                            ),
                        )
                    })
                    .child(
                        div()
                            .relative()
                            .w_full()
                            .min_h(px(43.))
                            .px_3()
                            .when(!plan, |box_div| box_div.pt_2())
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(6.))
                            .children(self.file_attachment_chips(cx))
                            .when_some(ghost_suggestion.clone(), |box_div, text| {
                                let announcement = SharedString::from(format!(
                                    "{text}. Press Tab to accept, Escape to dismiss."
                                ));
                                box_div
                                    .child(
                                        div()
                                            .absolute()
                                            .left(px(12.))
                                            .right(px(12.))
                                            .top(px(if plan { 2. } else { 10. }))
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .truncate()
                                            .typography(TypographyRole::ComposerText)
                                            .text_color(rgb(MUTED))
                                            .child(text),
                                    )
                                    .child(
                                        div()
                                            .id("prompt-suggestion-live")
                                            .absolute()
                                            .size(px(1.))
                                            .overflow_hidden()
                                            .opacity(0.)
                                            .role(gpui_kit::accesskit::Role::Status)
                                            .aria_label(announcement)
                                            .a11y_synthetic_children(move |builder| {
                                                builder
                                                    .parent_node()
                                                    .set_live(gpui_kit::accesskit::Live::Polite);
                                            }),
                                    )
                            })
                            .child(
                                Textarea::new(&self.fields.prompt)
                                    .appearance(false)
                                    .aria_label("Message")
                                    .typography(TypographyRole::ComposerText)
                                    .flex_1()
                                    .min_w(px(160.))
                                    .token(|ctx, _window, _cx| {
                                        div()
                                            .flex_none()
                                            .h(px(22.))
                                            .flex()
                                            .items_center()
                                            .gap_1()
                                            .px(px(6.))
                                            .rounded_md()
                                            .bg(rgba(if ctx.is_selected() { HOVER } else { PANEL }))
                                            .border_1()
                                            .border_color(rgba(if ctx.is_selected() {
                                                FOCUS
                                            } else {
                                                LINE
                                            }))
                                            .text_size(px(UI_FONT_SIZE - 1.))
                                            .text_color(rgb(TEXT))
                                            .child(icon(FILE, 12.).text_color(rgb(MUTED)))
                                            .child(
                                                div()
                                                    .max_w(px(175.))
                                                    .truncate()
                                                    .child(ctx.token().label().clone()),
                                            )
                                    })
                                    .on_paste({
                                        let entity = cx.entity();
                                        move |clipboard, window, app| {
                                            entity.update(app, |this, cx| {
                                                this.paste_clipboard(clipboard, window, cx)
                                            })
                                        }
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .px_2()
                            .pb_2()
                            .child(
                                div()
                                    .flex_1()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .child(
                                        icon_button("composer-media", PLUS, "Add images")
                                            .disabled(locked || self.attachment_picker_open)
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.pick_attachments(
                                                    attachments::Kind::Image,
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    )
                                    .child(self.context_window(cx))
                                    .child(models)
                                    .when(ghost_suggestion.is_some(), |bar| {
                                        bar.child(
                                            div()
                                                .flex_none()
                                                .ml_2()
                                                .whitespace_nowrap()
                                                .text_size(px(11.5))
                                                .text_color(rgb(DIM))
                                                .child("Tab to accept · Esc to dismiss"),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .flex_none()
                                    .child(self.permission_picker(compact, cx))
                                    .when(
                                        active
                                            && self.draft_has_text
                                            && self.attachments.is_empty()
                                            && !self.plan_mode,
                                        |bar| {
                                            bar.child(
                                                button("steer", "Steer")
                                                    .small()
                                                    .disabled(locked)
                                                    .on_click(cx.listener(
                                                        |this, _, window, cx| {
                                                            this.submit(window, cx);
                                                            this.focus_prompt(window, cx);
                                                        },
                                                    )),
                                            )
                                        },
                                    )
                                    .child(
                                        run_button(active, cx)
                                            .disabled(
                                                !active
                                                    && (!has_draft
                                                        || locked
                                                        || self.attachment_picker_open),
                                            )
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                if active {
                                                    this.stop();
                                                } else {
                                                    this.submit(window, cx);
                                                    this.focus_prompt(window, cx);
                                                }
                                            })),
                                    ),
                            ),
                    ),
            )
            .when_some(
                self.slash_selection.filter(|_| focused),
                |composer, selected| {
                    composer.child(self.slash_menu(
                        selected,
                        &self.fields.prompt.read(cx).value(),
                        cx,
                    ))
                },
            )
            .when(show_attachment_menu, |composer| {
                composer.child(self.attachment_menu(cx))
            })
    }

    fn context_window(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let configured = self
            .selected_config()
            .map_or(&self.new_tokens, |config| &config.tokens)
            .max_context_tokens;
        let open = self.context_preview.is_some();
        let (ratio, summary, detail) = match self.transcript.prompt_context.as_ref() {
            Some(context) => {
                let input = context.input_tokens;
                let prefix = if context.estimated { "≈" } else { "" };
                let used = compact_tokens(input);
                match self.context_limit(context) {
                    Some(window) => {
                        let ratio = input as f64 / window as f64;
                        let percent = ratio * 100.;
                        let left = (100. - percent).max(0.);
                        (
                            ratio.clamp(0., 1.) as f32,
                            format!("{prefix}{percent:.1}% used ({left:.1}% left)"),
                            Some(format!(
                                "{prefix}{used} / {} tokens used",
                                compact_tokens(window)
                            )),
                        )
                    }
                    None => (0., format!("{prefix}{used} tokens used"), None),
                }
            }
            None => match configured {
                Some(window) => (0., format!("{} token cap", compact_tokens(window)), None),
                None => (0., "Usage appears after a model request".into(), None),
            },
        };
        div()
            .id("prompt-context-window")
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .size(px(24.))
            .rounded(px(6.))
            .cursor_pointer()
            .when(open, |el| el.bg(rgba(SELECTED)))
            .hover(|s| s.bg(rgba(HOVER)))
            .active(|s| s.bg(rgba(PRESSED)))
            .aria_label(format!("Context window, {summary}"))
            .on_click(cx.listener(|this, _, _, cx| {
                this.toggle_context_view(cx);
            }))
            .tooltip(move |window, cx| {
                let summary = summary.clone();
                let detail = detail.clone();
                Tooltip::element(move |_, _| {
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_1()
                        .px_2()
                        .py_1()
                        .child(muted("Context window"))
                        .child(div().child(summary.clone()))
                        .children(detail.clone().map(|text| div().child(text)))
                        .child(muted("Click for breakdown"))
                })
                .build(window, cx)
            })
            .child(context_ring(ratio))
    }
}
