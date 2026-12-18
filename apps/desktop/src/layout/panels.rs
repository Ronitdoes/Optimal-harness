use super::*;
pub(crate) fn pane_gap() -> Div {
    div().w(px(4.)).h_full().flex_none()
}

pub(crate) fn dock_shell(
    width: f32,
    left: bool,
    panel: Option<Div>,
    focus: &FocusHandle,
) -> Option<Div> {
    (width > 0.01).then(|| {
        div()
            .w(px(width))
            .h_full()
            .flex_none()
            .flex()
            .when(left, |dock| dock.justify_end())
            .overflow_hidden()
            .when(!left, |dock| {
                dock.rounded(px(SURFACE_RADIUS)).bg(rgb(WORKSPACE))
            })
            .when_some(panel, |dock, panel| dock.track_focus(focus).child(panel))
    })
}

impl Desktop {
    pub(crate) fn titlebar(
        &self,
        window: &Window,
        show_sessions: bool,
        sessions_width: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let files_selected = self.right_pane == RightPane::Files && !self.model_picker_open;
        div()
            .h(px(44.))
            .flex_none()
            .flex()
            .items_center()
            .child(
                div()
                    .h_full()
                    .flex_none()
                    .flex()
                    .items_center()
                    .pl(px(12.))
                    .gap(px(6.))
                    .when(sessions_width > 0.01, |rail| {
                        rail.min_w(px(sessions_width + 4.))
                    })
                    .when(sessions_width <= 0.01, |rail| rail.pr(px(6.)))
                    .child(
                        div()
                            .id("titlebar-brand")
                            .window_control_area(WindowControlArea::Drag)
                            .h_full()
                            .px(px(2.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(7.))
                            .child(brand_mark(16.).text_color(rgb(TEXT)))
                            .child(div().typography(TypographyRole::AppTitle).child("Optimal")),
                    )
                    .child(
                        icon_button("toggle-sessions", NAV, "Sessions · Ctrl+B")
                            .size(px(30.))
                            .selected(show_sessions)
                            .toggled(show_sessions)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.toggle_sessions(window, cx)),
                            ),
                    )
                    .when(sessions_width > 0.01, |rail| {
                        rail.child(
                            div()
                                .id("titlebar-left-drag")
                                .window_control_area(WindowControlArea::Drag)
                                .h_full()
                                .flex_1(),
                        )
                    }),
            )
            .children(self.session_tabs(window, show_sessions, cx))
            .child(
                div()
                    .id("titlebar-drag")
                    .window_control_area(WindowControlArea::Drag)
                    .h_full()
                    .min_w(px(24.))
                    .flex_1(),
            )
            .child(
                div()
                    .h_full()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1()
                    .pr_2()
                    .when(!show_sessions, |bar| {
                        bar.child(
                            action_icon(button("new-session", "New chat"), PLUS)
                                .w(px(100.))
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.new_session(window, cx)),
                                ),
                        )
                    })
                    .child(
                        icon_button("toggle-files", FOLDER, "Workspace files")
                            .size(px(30.))
                            .selected(files_selected)
                            .toggled(files_selected)
                            .on_click(cx.listener(|this, _, window, cx| {
                                if this.files.is_preview_open()
                                    && this.right_pane == RightPane::Files
                                    && !this.model_picker_open
                                    && window.viewport_size().width < px(COMPACT_WIDTH)
                                {
                                    this.files.close_preview();
                                    cx.notify();
                                } else {
                                    this.toggle_pane(RightPane::Files, cx);
                                }
                            })),
                    )
                    .child(
                        icon_button("toggle-terminal", TERMINAL, "Toggle terminal (Ctrl+`)")
                            .size(px(30.))
                            .selected(self.terminal_open)
                            .toggled(self.terminal_open)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_terminal(window, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .h_full()
                    .child(caption_button(
                        "minimize",
                        "icons/window-minimize.svg",
                        WindowControlArea::Min,
                    ))
                    .child(caption_button(
                        "maximize",
                        if window.is_maximized() {
                            "icons/window-restore.svg"
                        } else {
                            "icons/window-maximize.svg"
                        },
                        WindowControlArea::Max,
                    ))
                    .child(caption_button(
                        "close",
                        "icons/window-close.svg",
                        WindowControlArea::Close,
                    )),
            )
    }

    pub(crate) fn session_tabs(
        &self,
        window: &Window,
        show_sidebar: bool,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        const MIN_TAB: f32 = 144.;
        const MAX_TAB: f32 = 256.;
        const GAP: f32 = 4.;
        const OVERFLOW: f32 = 30.;
        // Leave space for the brand, drag area, application actions and caption buttons.
        let chrome = if show_sidebar { 416. } else { 354. } + 3. * CAPTION_BUTTON_WIDTH;
        let available = f32::from(window.viewport_size().width) - chrome;
        let tabs: Vec<_> = self.open_sessions.iter().filter(|tab| tab.shown).collect();
        if tabs.is_empty() {
            return None;
        }
        let fits = |width: f32| (((width + GAP) / (MIN_TAB + GAP)) as usize).max(1);
        let overflow = tabs.len() > fits(available);
        let strip_width = available - if overflow { OVERFLOW + GAP } else { 0. };
        let visible = fits(strip_width).min(tabs.len());
        let tab_width = ((strip_width + GAP) / visible as f32 - GAP).clamp(MIN_TAB, MAX_TAB);
        let active = tabs
            .iter()
            .position(|tab| tab.key == self.selected)
            .unwrap_or(0);
        let is_visible =
            |index: usize| index < visible.saturating_sub(1) || index == active.max(visible - 1);
        let mut strip = Tabs::new("working-sessions")
            .flex()
            .items_center()
            .gap(px(GAP));
        let mut hidden = Vec::new();
        for (index, tab) in tabs.iter().enumerate() {
            let key = tab.key.clone();
            let name = key.as_ref().map_or_else(
                || "New chat".to_owned(),
                |key| {
                    let title = self.session_title(key);
                    if key.branch == "main" {
                        title.to_owned()
                    } else {
                        format!("{title} · {}", key.branch)
                    }
                },
            );
            if !is_visible(index) {
                hidden.push((key, name));
                continue;
            }
            let selected = self.selected == key;
            let hovered = self.hovered_tab.as_ref() == Some(&key);
            let show_close = selected || hovered;
            let id = key.as_ref().map_or_else(
                || "draft-tab".to_owned(),
                |key| format!("session-tab:{}:{}", key.session, key.branch),
            );
            let hover_key = key.clone();
            let switch_key = key.clone();
            let close_key = key.clone();
            strip = strip.child(
                div()
                    .id(SharedString::from(format!("{id}:pill")))
                    .w(px(tab_width))
                    .h(px(34.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .rounded_full()
                    .when(selected, |pill| {
                        pill.bg(rgba(NAV_SELECTED))
                            .border_1()
                            .border_color(rgba(TAB_OUTLINE))
                    })
                    .when(!selected && hovered, |pill| pill.bg(rgba(NAV_HOVER)))
                    .when(show_close, |pill| pill.pr(px(4.)))
                    .on_hover(cx.listener(move |this, &is_hovered, _, cx| {
                        if is_hovered {
                            if this.hovered_tab.as_ref() != Some(&hover_key) {
                                this.hovered_tab = Some(hover_key.clone());
                                cx.notify();
                            }
                        } else if this.hovered_tab.as_ref() == Some(&hover_key) {
                            this.hovered_tab = None;
                            cx.notify();
                        }
                    }))
                    .child(
                        Tab::new(SharedString::from(id.clone()))
                            .accessibility_label(name.clone())
                            .set_position(index + 1, tabs.len())
                            .selected(selected)
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .rounded_full()
                            .px(px(11.))
                            .when(show_close, |tab| tab.pl(px(10.)).pr(px(4.)))
                            .border_1()
                            .border_color(rgba(0))
                            .text_color(rgb(if selected { TEXT } else { MUTED }))
                            .focus_visible(|style| style.border_color(rgba(FOCUS)))
                            .child(
                                div().w_full().min_w_0().flex().items_center().child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .typography(if selected {
                                            TypographyRole::ActiveSession
                                        } else {
                                            TypographyRole::SessionTitle
                                        })
                                        .child(name),
                                ),
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.switch_session(switch_key.clone(), window, cx)
                            })),
                    )
                    .when(show_close, |pill| {
                        pill.child(
                            icon_button(
                                SharedString::from(format!("{id}:close")),
                                CLOSE,
                                "Close tab",
                            )
                            .size(px(25.))
                            .rounded_full()
                            .text_color(rgb(MUTED))
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.close_session_tab(close_key.clone(), window, cx)
                                },
                            )),
                        )
                    }),
            );
        }
        let view = cx.weak_entity();
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(GAP))
                .child(strip)
                .when(!hidden.is_empty(), |bar| {
                    bar.child(
                        icon_button("more-sessions", "icons/ellipsis.svg", "More sessions")
                            .size(px(OVERFLOW))
                            .dropdown_menu(move |menu, _, _| {
                                hidden
                                    .iter()
                                    .fold(menu.scrollable(true), |menu, (key, name)| {
                                        let view = view.clone();
                                        let key = key.clone();
                                        menu.item(PopupMenuItem::new(name.clone()).on_click(
                                            move |_, window, app| {
                                                let _ = view.update(app, |this, cx| {
                                                    this.switch_session(key.clone(), window, cx)
                                                });
                                            },
                                        ))
                                    })
                            }),
                    )
                }),
        )
    }
}
pub(crate) fn caption_button(
    id: &'static str,
    path: &'static str,
    area: WindowControlArea,
) -> impl IntoElement {
    div()
        .id(id)
        .window_control_area(area)
        .w(px(CAPTION_BUTTON_WIDTH))
        .h_full()
        .flex()
        .items_center()
        .justify_center()
        .text_color(rgb(TEXT))
        .hover(move |style| {
            if area == WindowControlArea::Close {
                style.bg(rgb(0xc42b1c)).text_color(rgb(0xffffff))
            } else {
                style.bg(rgba(HOVER)).text_color(rgb(TEXT))
            }
        })
        .child(icon(path, 18.))
}
