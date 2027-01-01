use crate::layout::*;
use optimal_runtime::protocol::desktop as wire;
mod automation;
pub(crate) mod recent;
pub(crate) fn token_field(
    name: &'static str,
    state: &Entity<gpui_kit::component::input::InputState>,
) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .child(muted(name))
        .child(
            div().w(px(124.)).child(
                Input::new(state)
                    .aria_label(name)
                    .small()
                    .text_size(px(UI_FONT_SIZE)),
            ),
        )
}

impl Desktop {
    pub(crate) fn model_picker(&self, width: f32, cx: &mut Context<Self>) -> Div {
        if self.automation_open {
            return self.automation_panel(width, cx);
        }
        let provider_query = self
            .fields
            .provider_search
            .read(cx)
            .value()
            .trim()
            .to_lowercase();
        let matching_providers = self.providers.iter().filter(|provider| {
            provider.id.contains(&provider_query)
                || provider.name.to_lowercase().contains(&provider_query)
        });
        let current_provider = self
            .providers
            .iter()
            .find(|provider| provider.id == self.catalog_provider);
        let filter = self
            .fields
            .model_search
            .read(cx)
            .value()
            .trim()
            .to_lowercase();
        let mut models = self
            .models
            .iter()
            .filter(|model| model.to_lowercase().contains(&filter))
            .peekable();
        let no_matches = models.peek().is_none() && !filter.is_empty();
        let locked = self.submitting || self.transcript.activity.active;
        panel(width)
            .child(panel_header("Models and providers")
            .child(button("open-automation", "Automation").on_click(cx.listener(|this,_,_,cx|{
                this.automation_open=true;
                cx.notify();
            })))
            .child(
                icon_button("close-models", CLOSE, "Close model picker").on_click(
                    cx.listener(|this, _, window, cx| this.toggle_model_picker(window, cx)),
                ),
            ))
            .child(
                div()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(button("provider-picker", current_provider.map_or("Choose provider", |provider| provider.name.as_str()).to_owned())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.provider_picker_open = !this.provider_picker_open;
                                    cx.notify();
                                })))
                            .when_some(current_provider.filter(|provider| !provider.chat), |section, provider| {
                                if provider.operations.is_empty() {
                                    section.child(muted("Connection support is unavailable."))
                                } else {
                                    section.child(muted("This provider offers model operations here."))
                                }
                            })
                            .when(!self.credential.is_empty(), |section| {
                                section.child(muted(self.credential.clone()))
                            }),
                    )
                    .when(self.catalog_provider == "llamacpp", |section| {
                        let status = self.local_server_status.as_ref();
                        let state = status.map(|s| &s.state);
                        let is_running =
                            matches!(state, Some(wire::LocalServerState::Running));
                        let is_starting =
                            matches!(state, Some(wire::LocalServerState::Starting))
                                || self.local_server_busy;
                        let managed = status.is_some_and(|s| s.managed);
                        let summary = match status {
                            Some(s) => match s.state {
                                wire::LocalServerState::Running if s.managed => {
                                    format!("Running (managed) · {}", s.endpoint)
                                }
                                wire::LocalServerState::Running => {
                                    format!("Running (external) · {}", s.endpoint)
                                }
                                wire::LocalServerState::Starting => {
                                    format!("Starting… · {}", s.endpoint)
                                }
                                wire::LocalServerState::Stopped if !s.configured => {
                                    "Stopped · configure llamacpp.json".into()
                                }
                                wire::LocalServerState::Stopped => s
                                    .error
                                    .clone()
                                    .unwrap_or_else(|| format!("Stopped · {}", s.endpoint)),
                            },
                            None => "Checking local server…".into(),
                        };
                        let selected_loops = self.local_server_loops;
                        section.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .p_2()
                                .rounded(px(6.))
                                .border_1()
                                .border_color(rgba(LINE))
                                .child(muted(summary))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .child(muted("Loops:"))
                                        .children((1u8..=4).map(|count| {
                                            button(
                                                gpui_kit::SharedString::from(format!(
                                                    "llamacpp-loops-{count}"
                                                )),
                                                count.to_string(),
                                            )
                                            .small()
                                            .selected(selected_loops == count)
                                            .disabled(is_starting)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.local_server_loops = count;
                                                cx.notify();
                                            }))
                                        })),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            button("llamacpp-start", "Start")
                                                .small()
                                                .disabled(is_running || is_starting)
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.local_server_busy = true;
                                                    this.send(
                                                        Request::LocalServerStart {
                                                            loops: Some(this.local_server_loops),
                                                        },
                                                        Reply::LocalServerStart,
                                                    );
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            button("llamacpp-stop", "Stop")
                                                .small()
                                                .disabled(!managed || is_starting)
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.local_server_busy = true;
                                                    this.send(
                                                        Request::LocalServerStop,
                                                        Reply::LocalServerStop,
                                                    );
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            button("llamacpp-refresh", "Refresh")
                                                .ghost()
                                                .small()
                                                .disabled(is_starting)
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.refresh_provider_catalog();
                                                    cx.notify();
                                                })),
                                        ),
                                ),
                        )
                    })
                    .when(self.provider_picker_open, |section| {
                        section.child(Input::new(&self.fields.provider_search).aria_label("Search providers").small())
                            .child(div().id("provider-results").max_h(px(200.)).overflow_y_scroll()
                                .children(matching_providers.map(|provider| {
                                    let id = provider.id.clone();
                                    row_button(gpui_kit::SharedString::from(format!("provider:{id}")), provider.name.clone())
                                        .selected(id == self.catalog_provider)
                                        .child(div().truncate().child(provider.name.clone()))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.fields.key.update(cx, |field, cx| field.set(String::new(), cx));
                                            this.use_catalog(id.clone());
                                            cx.notify();
                                        }))
                                })))
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().flex_1().min_w_0().child(self.fields.key.clone()))
                            .child(
                                button("save-key", "Save key")
                                    .disabled(self.key_pending)
                                    .on_click(cx.listener(|this, _, _, cx| this.store_key(cx))),
                            )
                    )
                    .when(self.has_saved_key, |section| {
                        section.child(button("remove-key", "Remove saved key")
                            .disabled(self.key_pending)
                            .on_click(cx.listener(|this, _, _, cx| this.change_key(None, cx))))
                    })
                    .when(optimal_providers::has_user_overrides(), |section| {
                        let provider_overridden =
                            optimal_providers::is_provider_overridden(&self.catalog_provider);
                        section.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_2()
                                .when(provider_overridden, |row| {
                                    row.child(
                                        button("reset-provider-catalog", "Reset provider")
                                            .ghost()
                                            .small()
                                            .on_click(cx.listener(|this, _, _, _| {
                                                this.send(
                                                    Request::ResetCatalog {
                                                        provider: Some(
                                                            this.catalog_provider.clone(),
                                                        ),
                                                    },
                                                    Reply::CatalogReset,
                                                );
                                            })),
                                    )
                                })
                                .child(
                                    button("reset-all-catalog", "Reset catalog overrides")
                                        .ghost()
                                        .small()
                                        .on_click(cx.listener(|this, _, _, _| {
                                            this.send(
                                                Request::ResetCatalog { provider: None },
                                                Reply::CatalogReset,
                                            );
                                        })),
                                ),
                        )
                    })
                    .map(|section| {
                        let section = match current_provider.filter(|p| !p.local && !p.env.is_empty()) {
                                Some(provider) => section.child(muted(format!("Environment: {}", provider.env.join(", ")))),
                                None => section,
                            }
                        ;
                        section.when(self.catalog_provider == "github-copilot", |section| {
                            section.child(button("copilot-connect", if self.copilot_signing_in { "Waiting for GitHub…" } else { "Sign in with GitHub" })
                                .on_click(cx.listener(|this, _, _, cx| this.connect_copilot(cx))))
                                .when_some(self.copilot_code.as_ref(), |section, (url, code)| {
                                    section.child(muted(format!("Open {url} and enter {code}.")))
                                })
                        })
                    })
                    .child(
                        Input::new(&self.fields.model_search)
                            .aria_label("Search models")
                            .prefix(icon(SEARCH, 14.))
                            .small()
                            .text_size(px(UI_FONT_SIZE)),
                    ),
            )
            .child(div().px_3().pb_2()
                .child(button("provider-operation-toggle", "Model operations").on_click(cx.listener(|this, _, _, cx| {
                    this.operation_open = !this.operation_open;
                    cx.notify();
                })))
                .when(self.operation_open, |panel| {
                    panel.child(muted("Enter an operation, a model, options, and any input or output path."))
                        .child(Input::new(&self.fields.operation).aria_label("Operation JSON").small())
                        .child(button("provider-operation-run", if self.operation_running { "Running…" } else { "Run" })
                            .on_click(cx.listener(|this, _, _, cx| this.run_provider_operation(cx))))
                        .child(button("provider-jobs", "Video jobs")
                            .on_click(cx.listener(|this, _, _, _| this.send(Request::ProviderJobs, Reply::ProviderJobs))))
                        .when_some(self.operation_result.as_ref(), |panel, result| {
                            panel.child(div().id("operation-result").max_h(px(160.)).overflow_y_scroll().child(muted(result.clone())))
                        })
                }))
            .child(
                self.models_scroll.vertical(
                    div()
                        .id("model-list")
                        .min_h_0()
                        .flex_1()
                        .px_3()
                        .pb_3()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .when(no_matches, |list| {
                            list.child(muted("No models match this search.").p_2())
                        })
                        .when(
                            self.models_loading && self.models.is_empty() && filter.is_empty(),
                            |list| {
                                list.children(skeleton_list_rows(
                                    &[220., 185., 245., 170., 210., 235., 165., 195.],
                                    14.,
                                    8.,
                                    7.,
                                ))
                            },
                        )
                        .when(
                            !self.models_loading && self.models.is_empty() && filter.is_empty(),
                            |list| list.child(muted("The model catalog is currently empty.").p_2()),
                        )
                        .children(models.map(|model| {
                            let selected = *model == self.model && self.provider == self.catalog_provider;
                            let model = model.clone();
                            let id = gpui_kit::SharedString::from(format!("model:{model}"));
                            row_button(id, model.clone())
                                .selected(selected)
                                .disabled(locked)
                                .child(div().w_full().min_w_0().truncate().child(model.clone()))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.choose_model(model.clone(), cx)
                                }))
                        })),
                ),
            )
            .child(
                div()
                    .flex_none()
                    .border_t_1()
                    .border_color(rgba(LINE))
                    .p_3()
                    .child(
                        row_button("token-limits", "Session token limits")
                            .aria_expanded(self.token_limits_open)
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .justify_between()
                                    .items_center()
                                    .child(title("Session token limits"))
                                    .child(icon(
                                        if self.token_limits_open { DOWN } else { RIGHT },
                                        14.,
                                    )),
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.token_limits_open = !this.token_limits_open;
                                cx.notify();
                            })),
                    )
                    .when(self.token_limits_open, |section| {
                        section.child(
                            div()
                                .p_2()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(muted(
                                    "Blank uses model limits and a 32,768-token reply cap.",
                                ))
                                .child(token_field("Model context", &self.fields.context_limit))
                                .child(token_field("Maximum input", &self.fields.input_limit))
                                .child(token_field("Maximum output", &self.fields.output_limit))
                                .child(
                                    button("save-token-limits", "Save limits")
                                        .disabled(locked)
                                        .on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.save_token_limits(cx)
                                            }),
                                        ),
                                ),
                        )
                    }),
            )
    }
}
