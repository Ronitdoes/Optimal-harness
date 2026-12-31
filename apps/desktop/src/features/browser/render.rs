use super::*;

impl BrowserPane {
    fn toolbar(&self, cx: &mut Context<Self>) -> Div {
        let manual = self.state.manual;
        let ready = !self.state.tabs.is_empty();
        div()
            .flex()
            .flex_none()
            .h(px(42.))
            .items_center()
            .gap_2()
            .px_2()
            .child(icon(GLOBE, 15.).text_color(rgb(MUTED)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(13.))
                    .text_color(rgb(
                        if self.state.verification_required.is_some()
                            || (self.state.suspended && !self.state.restoring)
                        {
                            GOLD
                        } else if self.state.restoring {
                            MUTED
                        } else if manual {
                            SUCCESS
                        } else {
                            MUTED
                        },
                    ))
                    .child(if self.state.verification_required.is_some() {
                        "Verification required · You have control"
                    } else if self.state.restoring {
                        "Restoring tabs…"
                    } else if self.state.suspended {
                        "Browser suspended"
                    } else if manual {
                        "You have control"
                    } else if ready {
                        "Agent browsing"
                    } else {
                        "Browser"
                    }),
            )
            .when_some(self.state.engine, |bar, engine| {
                bar.child(
                    div()
                        .flex_none()
                        .px(px(6.))
                        .py(px(1.))
                        .rounded(px(5.))
                        .bg(rgba(SUMMARY_BADGE))
                        .border_1()
                        .border_color(rgba(SUMMARY_BADGE_BORDER))
                        .text_size(px(11.))
                        .text_color(rgb(MUTED))
                        .child(engine),
                )
            })
            .when(
                self.state.independent() && self.state.engine == Some("CDP"),
                |bar| {
                    bar.child(
                        button("install-cef-engine", "Install CEF")
                            .ghost()
                            .small()
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(PaneEvent::InstallCef))),
                    )
                },
            )
            .when(
                self.state.independent() && self.state.suspended && !self.state.restoring,
                |bar| {
                    bar.child(
                        button("restore-browser", "Restore")
                            .small()
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(PaneEvent::Restore))),
                    )
                },
            )
            .when(
                self.state.independent()
                    && !self.state.suspended
                    && !self.state.restoring
                    && ready
                    && !self.current_url().is_empty(),
                |bar| {
                    bar.child(
                        button("share-current-tab", "Give tab to agent")
                            .small()
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(PaneEvent::Share))),
                    )
                },
            )
            .when(ready && !self.state.independent(), |bar| {
                bar.child(
                    button(
                        "browser-control",
                        if manual {
                            "Return to agent"
                        } else {
                            "Take over"
                        },
                    )
                    .small()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.send(
                            if manual {
                                Control::Resume
                            } else {
                                Control::TakeOver
                            },
                            cx,
                        )
                    })),
                )
            })
            .when(!self.state.independent(), |bar| {
                bar.child(
                    icon_button(
                        "stop-browser",
                        STOP,
                        if self.state.shared() {
                            "Stop run and return control"
                        } else {
                            "Stop run and close browser"
                        },
                    )
                    .small()
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(PaneEvent::Stop))),
                )
            })
            .when(self.state.independent(), |bar| {
                bar.child(
                    button("clear-browser-data", "Clear data")
                        .ghost()
                        .small()
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(PaneEvent::ClearData))),
                )
                .child(
                    icon_button("close-manual-browser", CLOSE, "Close browser")
                        .small()
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(PaneEvent::Close))),
                )
            })
            .when(!self.state.independent(), |bar| {
                bar.child(
                    icon_button("hide-browser", CLOSE, "Hide browser")
                        .small()
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(PaneEvent::Hide))),
                )
            })
    }

    fn tabs(&self, cx: &mut Context<Self>) -> Div {
        let manual = self.state.manual
            && !self.state.shared()
            && !self.state.suspended
            && !self.state.restoring;
        let count = self.state.tabs.len();
        div()
            .flex()
            .flex_none()
            .items_center()
            .px_2()
            .gap_1()
            .child(
                div()
                    .id("browser-tabs")
                    .flex()
                    .items_center()
                    .gap_1()
                    .min_w_0()
                    .flex_1()
                    .overflow_x_scroll()
                    .children(
                        self.state
                            .tabs
                            .iter()
                            .filter(|t| self.state.tab_visible(t.id))
                            .map(|tab| {
                                let id = tab.id;
                                let selected = id == self.state.active;
                                let title = if tab.title.is_empty() {
                                    format!("Tab {id}")
                                } else {
                                    tab.title.clone()
                                };
                                div()
                                    .id(("browser-tab", id as usize))
                                    .flex()
                                    .items_center()
                                    .h(px(30.))
                                    .min_w(px(82.))
                                    .max_w(px(188.))
                                    .gap_1()
                                    .px_2()
                                    .rounded_md()
                                    .text_size(px(12.))
                                    .text_color(rgb(if selected { TEXT } else { MUTED }))
                                    .when(selected, |item| item.bg(rgba(SELECTED)))
                                    .when(manual, |item| {
                                        item.cursor_pointer().hover(|s| s.bg(rgba(HOVER))).on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                this.send(Control::Switch(id), cx)
                                            }),
                                        )
                                    })
                                    .child(div().truncate().flex_1().min_w_0().child(title))
                                    .when(manual && count > 1, |item| {
                                        item.child(
                                            icon_button(
                                                ("browser-close", id as usize),
                                                CLOSE,
                                                "Close tab",
                                            )
                                            .xsmall()
                                            .on_click(
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.send(Control::Close(id), cx);
                                                }),
                                            ),
                                        )
                                    })
                            }),
                    ),
            )
            .when(manual, |tabs| {
                tabs.child(
                    icon_button("browser-new", PLUS, "Open a new tab")
                        .small()
                        .on_click(
                            cx.listener(|this, _, window, cx| this.edit_address(true, window, cx)),
                        ),
                )
            })
    }

    fn address_bar(&self, cx: &mut Context<Self>) -> Div {
        let interactive = self.state.manual && !self.state.suspended && !self.state.restoring;
        div()
            .flex()
            .items_center()
            .flex_none()
            .px_2()
            .py_1()
            .gap_1()
            .when(interactive, |bar| {
                bar.child(
                    button("browser-back", "←")
                        .ghost()
                        .small()
                        .on_click(cx.listener(|this, _, _, cx| this.send(Control::Back, cx))),
                )
                .child(
                    button("browser-forward", "→")
                        .ghost()
                        .small()
                        .on_click(cx.listener(|this, _, _, cx| this.send(Control::Forward, cx))),
                )
                .child(
                    icon_button("browser-reload", REFRESH, "Reload")
                        .small()
                        .on_click(cx.listener(|this, _, _, cx| this.send(Control::Reload, cx))),
                )
            })
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .when_some(self.editing, |el, new_tab| {
                        el.child(
                            Input::new(&self.address)
                                .small()
                                .aria_label(if new_tab { "New tab URL" } else { "Page URL" })
                                .text_size(px(12.)),
                        )
                    })
                    .when(self.editing.is_none(), |el| {
                        el.child(
                            div()
                                .id("browser-address")
                                .rounded_md()
                                .px_2()
                                .py_1()
                                .bg(rgba(CARD))
                                .truncate()
                                .text_size(px(12.))
                                .text_color(rgb(MUTED))
                                .child(if self.current_url().is_empty() && self.state.manual {
                                    "Enter a web address".to_owned()
                                } else {
                                    self.current_url().to_owned()
                                })
                                .when(interactive, |el| {
                                    el.cursor_text()
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.edit_address(false, window, cx)
                                        }))
                                }),
                        )
                    }),
            )
            .when(
                !self.current_url().is_empty()
                    && optimal_core::browser::origin(self.current_url()).is_some(),
                |bar| {
                    let url = self.current_url().to_owned();
                    bar.child(
                        button("browser-open-external", "Open externally")
                            .ghost()
                            .small()
                            .on_click(cx.listener(move |_, _, _, _| {
                                let _ = optimal_workspace::browser::open_in_system_browser(&url);
                            })),
                    )
                },
            )
    }

    fn popup_banner(&self, url: &str, cx: &mut Context<Self>) -> Div {
        let open_url = url.to_owned();
        let external_url = url.to_owned();
        let can_open_tab = self.state.manual && !self.state.shared();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px_3()
            .py_1()
            .bg(rgba(CARD))
            .text_size(px(12.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(rgb(GOLD))
                    .child(format!("Pop-up blocked: {url}")),
            )
            .when(can_open_tab, |bar| {
                bar.child(
                    button("popup-open-tab", "Open tab")
                        .ghost()
                        .small()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.send(
                                Control::Navigate {
                                    url: open_url.clone(),
                                    new_tab: true,
                                },
                                cx,
                            );
                            this.send(Control::DismissPopup, cx);
                        })),
                )
            })
            .child(
                button("popup-open-external", "Open externally")
                    .ghost()
                    .small()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let _ = optimal_workspace::browser::open_in_system_browser(&external_url);
                        this.send(Control::DismissPopup, cx);
                    })),
            )
            .child(
                button("popup-dismiss", "Dismiss")
                    .ghost()
                    .small()
                    .on_click(cx.listener(|this, _, _, cx| this.send(Control::DismissPopup, cx))),
            )
    }
}

impl Render for BrowserPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ready = !self.state.tabs.is_empty();
        let notice = if self.input_error {
            Some("Browser busy. Check the page before retrying.")
        } else if self.state.suspended || self.state.restoring {
            None
        } else {
            self.state.notice.as_deref()
        };
        let popup_url = self.state.popup_blocked.clone();
        div()
            .size_full()
            .flex()
            .flex_col()
            .rounded(px(SURFACE_RADIUS))
            .bg(rgba(PANEL))
            .overflow_hidden()
            .child(self.toolbar(cx))
            .when(
                ready || self.state.independent() && !self.state.closed,
                |body| body.child(self.tabs(cx)).child(self.address_bar(cx)),
            )
            .when_some(popup_url, |body, url| {
                body.child(self.popup_banner(&url, cx))
            })
            .when_some(notice, |body, text| {
                body.child(
                    div()
                        .px_3()
                        .py_1()
                        .text_size(px(12.))
                        .text_color(rgb(GOLD))
                        .child(text.to_string()),
                )
            })
            .child(self.viewport(window, cx))
    }
}
