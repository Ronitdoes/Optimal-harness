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
            .w_full()
            .overflow_hidden()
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
            .children(self.session_tabs(window, show_sessions, sessions_width, cx))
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
                        icon_button("toggle-browser-pane", GLOBE, "Open or hide browser")
                            .size(px(30.))
                            .selected(self.browser_open(cx))
                            .toggled(self.browser_open(cx))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.toggle_browser(window, cx)),
                            ),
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
            .when(cfg!(windows), |bar| {
                bar.child(
                    div()
                        .flex()
                        .flex_none()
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
            })
    }

    pub(crate) fn session_tabs(
        &self,
        window: &Window,
        show_sidebar: bool,
        sessions_width: f32,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        const MIN_TAB: f32 = 144.;
        const MAX_TAB: f32 = 256.;
        const GAP: f32 = 4.;
        const OVERFLOW: f32 = 30.;
        let chrome = titlebar_chrome_width(show_sidebar, sessions_width, cfg!(windows));
        let available = (f32::from(window.viewport_size().width) - chrome).max(MIN_TAB);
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
            let selected = !self.automations.open && self.selected == key;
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
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .flex()
                                    .items_center()
                                    .child(faded_title(
                                        name.clone(),
                                        if selected {
                                            TypographyRole::ActiveSession
                                        } else {
                                            TypographyRole::SessionTitle
                                        },
                                        if selected { TEXT } else { MUTED },
                                        window,
                                    )),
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
pub(crate) fn faded_title(
    text: String,
    role: TypographyRole,
    color_hex: u32,
    window: &Window,
) -> impl IntoElement {
    let spec = role.spec();
    let font_size = px(spec.size);
    let line_height = px(spec.line_height);
    let base_color: Hsla = rgb(color_hex).into();
    let run = TextRun {
        len: text.len(),
        font: typography::role_font(role),
        color: base_color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let shaped = window
        .text_system()
        .shape_line(SharedString::from(text), font_size, &[run], None);
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            const FADE_WIDTH: f32 = 28.;
            let avail_w = f32::from(bounds.size.width);
            if avail_w <= 0. {
                return;
            }
            let overflows = f32::from(shaped.width) > avail_w + 0.5;
            let fade_start = (avail_w - FADE_WIDTH).max(0.);
            let padding_top = (line_height - shaped.ascent - shaped.descent) / 2.0;
            let baseline_y = bounds.origin.y + padding_top + shaped.ascent;
            for run in &shaped.runs {
                for (glyph_ix, glyph) in run.glyphs.iter().enumerate() {
                    let gx = f32::from(glyph.position.x);
                    if gx >= avail_w {
                        break;
                    }
                    let color = if overflows && gx > fade_start {
                        let next_x = run
                            .glyphs
                            .get(glyph_ix + 1)
                            .map(|next| f32::from(next.position.x))
                            .unwrap_or(f32::from(shaped.width))
                            .max(gx);
                        let center_x = (gx + next_x) * 0.5;
                        let t = ((center_x - fade_start) / (avail_w - fade_start).max(1.))
                            .clamp(0., 1.);
                        let alpha = (1. - t).powf(1.2);
                        base_color.opacity(alpha)
                    } else {
                        base_color
                    };
                    if color.a <= 0.01 {
                        continue;
                    }
                    let glyph_origin = point(
                        bounds.origin.x + glyph.position.x,
                        baseline_y + glyph.position.y,
                    );
                    if glyph.is_emoji {
                        let _ = window.paint_emoji(
                            glyph_origin,
                            run.font_id,
                            glyph.id,
                            shaped.font_size,
                        );
                    } else {
                        let _ = window.paint_glyph(
                            glyph_origin,
                            run.font_id,
                            glyph.id,
                            shaped.font_size,
                            color,
                        );
                    }
                }
            }
        },
    )
    .w_full()
    .h(line_height)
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

fn titlebar_chrome_width(
    show_sidebar: bool,
    sessions_width: f32,
    has_caption_buttons: bool,
) -> f32 {
    const BRAND_AND_TOGGLE_WITH_NEW_CHAT: f32 = 256.;
    const RIGHT_ICONS_AND_DRAG: f32 = 130.;
    const SAFETY_MARGIN: f32 = 16.;
    let left = if show_sidebar {
        sessions_width.max(0.) + 4.
    } else {
        BRAND_AND_TOGGLE_WITH_NEW_CHAT
    };
    let caption = if has_caption_buttons {
        3. * CAPTION_BUTTON_WIDTH
    } else {
        0.
    };
    left + RIGHT_ICONS_AND_DRAG + caption + SAFETY_MARGIN
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titlebar_chrome_tracks_sidebar_and_keeps_windows_controls_visible() {
        let default_win = titlebar_chrome_width(true, SESSIONS_WIDTH, true);
        assert!(default_win >= SESSIONS_WIDTH + 4. + 106. + 24. + 3. * CAPTION_BUTTON_WIDTH);
        let wide_win = titlebar_chrome_width(true, MAX_SESSIONS_WIDTH, true);
        assert_eq!(wide_win - default_win, MAX_SESSIONS_WIDTH - SESSIONS_WIDTH);
        let collapsed_win = titlebar_chrome_width(false, 0., true);
        assert!(collapsed_win >= 141. + 210. + 24. + 3. * CAPTION_BUTTON_WIDTH);
        let mac = titlebar_chrome_width(true, SESSIONS_WIDTH, false);
        assert_eq!(default_win - mac, 3. * CAPTION_BUTTON_WIDTH);
    }
}
