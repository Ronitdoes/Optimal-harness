use super::*;
use crate::features::composer::preferences::WorkflowRunMode;

impl Desktop {
    pub(super) fn workflows_tab(&self, cx: &mut Context<Self>) -> Div {
        let scan = &self.automations.workflows_scan;
        let run_mode = self.composer_preferences.workflow_run_mode;
        let view = cx.weak_entity();
        let default_project = self
            .projects
            .workspaces()
            .find(|path| *path == self.workspace)
            .or_else(|| self.projects.workspaces().next())
            .unwrap_or("")
            .to_owned();

        let toolbar = div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .text_size(px(15.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(TEXT))
                    .child("Saved workflows"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        button(
                            "workflow-settings-button",
                            format!("Workflow settings  {}", run_mode.label()),
                        )
                        .ghost()
                        .small()
                        .icon(gpui_kit::component::Icon::default().path(SLIDERS))
                        .text_color(rgb(MUTED))
                        .dropdown_menu_with_anchor(
                            Anchor::BottomRight,
                            move |menu, _, _| {
                                let mode_item = |mode: WorkflowRunMode,
                                             target: gpui_kit::WeakEntity<Desktop>| {
                                PopupMenuItem::new(mode.label())
                                    .checked(mode == run_mode)
                                    .on_click(move |_, _, app| {
                                        let _ = target.update(app, |this, cx| {
                                            this.set_workflow_run_mode(mode, cx);
                                        });
                                    })
                            };
                                menu.label("How saved workflows run")
                                    .item(mode_item(WorkflowRunMode::OnCommand, view.clone()))
                                    .item(mode_item(WorkflowRunMode::ReviewBeforeRun, view.clone()))
                            },
                        ),
                    )
                    .child(
                        icon_button("refresh-workflows", REFRESH, "Refresh saved workflows")
                            .size(px(30.))
                            .rounded(px(7.))
                            .border_1()
                            .border_color(rgba(LINE))
                            .disabled(self.automations.workflows_loading)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.scan_saved_workflows(cx);
                            })),
                    ),
            );

        let warnings = (!scan.warnings.is_empty()).then(|| {
            div()
                .w_full()
                .px_3p5()
                .py_2p5()
                .rounded(px(8.))
                .bg(rgba(WARNING_SURFACE))
                .border_1()
                .border_color(rgba(WARNING_BORDER))
                .text_size(px(12.5))
                .text_color(rgb(GOLD))
                .child(scan.warnings.join(" "))
        });

        let global_section = div()
            .w_full()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(px(15.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(TEXT))
                                    .child("Global"),
                            )
                            .child(
                                div()
                                    .px_2()
                                    .py_0p5()
                                    .rounded(px(6.))
                                    .border_1()
                                    .border_color(rgba(LINE))
                                    .bg(rgba(TASK_CARD_BG))
                                    .text_size(px(11.5))
                                    .text_color(rgb(DIM))
                                    .child("Visible from every project"),
                            ),
                    )
                    .child(
                        action_icon(
                            button("create-global-workflow", "Create in chat")
                                .primary()
                                .h(px(34.))
                                .px_3p5()
                                .rounded(px(8.))
                                .font_weight(FontWeight::MEDIUM),
                            PLUS,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.create_workflow_in_chat(String::new(), None, window, cx);
                        })),
                    ),
            )
            .child(if scan.global.is_empty() {
                div()
                    .text_size(px(13.5))
                    .line_height(px(20.))
                    .text_color(rgb(DIM))
                    .child(
                        "No global workflows yet. Good for flows that depend on no particular project, such as deep research.",
                    )
            } else {
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_2p5()
                    .children(
                        scan.global
                            .iter()
                            .enumerate()
                            .map(|(index, workflow)| {
                                self.workflow_card("global", index, workflow.clone(), cx)
                            }),
                    )
            });

        let project_section = if scan.projects.is_empty() {
            div()
                .w_full()
                .min_h(px(220.))
                .rounded(px(CARD_RADIUS))
                .border_1()
                .border_color(rgba(LINE))
                .px_6()
                .py(px(56.))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_3()
                .child(
                    div()
                        .text_size(px(15.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0xe5e5e5))
                        .child("No saved workflows in your open projects yet"),
                )
                .child(
                    div()
                        .max_w(px(460.))
                        .text_size(px(13.5))
                        .line_height(px(20.))
                        .text_color(rgb(DIM))
                        .text_center()
                        .child(
                            "Design a workflow with Optimal in chat, then have it save the workflow to a project once it works. Projects that aren't open don't appear here.",
                        ),
                )
                .child(
                    div().pt_2().child(
                        action_icon(
                            button("create-project-workflow", "Create in chat")
                                .primary()
                                .h(px(34.))
                                .px_3p5()
                                .rounded(px(8.))
                                .font_weight(FontWeight::MEDIUM),
                            PLUS,
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.create_workflow_in_chat(default_project.clone(), None, window, cx);
                        })),
                    ),
                )
        } else {
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap_5()
                .children(
                    scan.projects
                        .iter()
                        .enumerate()
                        .map(|(group_index, group)| {
                            let project_name = Path::new(&group.workspace).file_name().map_or_else(
                                || group.workspace.clone(),
                                |name| name.to_string_lossy().into_owned(),
                            );
                            let create_workspace = group.workspace.clone();
                            div()
                                .w_full()
                                .flex()
                                .flex_col()
                                .gap_2p5()
                                .child(
                                    div()
                                        .w_full()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap_3()
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap_2()
                                                .min_w_0()
                                                .child(icon(FOLDER, 15.).text_color(rgb(MUTED)))
                                                .child(
                                                    div()
                                                        .text_size(px(14.))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(rgb(TEXT))
                                                        .child(project_name),
                                                )
                                                .child(
                                                    div()
                                                        .min_w_0()
                                                        .truncate()
                                                        .text_size(px(12.))
                                                        .text_color(rgb(DIM))
                                                        .child(group.workspace.clone()),
                                                ),
                                        )
                                        .child(
                                            action_icon(
                                                button(
                                                    ("create-project-workflow-group", group_index),
                                                    "Create in chat",
                                                )
                                                .ghost()
                                                .small(),
                                                PLUS,
                                            )
                                            .on_click(
                                                cx.listener(move |this, _, window, cx| {
                                                    this.create_workflow_in_chat(
                                                        create_workspace.clone(),
                                                        None,
                                                        window,
                                                        cx,
                                                    );
                                                }),
                                            ),
                                        ),
                                )
                                .children(group.workflows.iter().enumerate().map(
                                    |(index, workflow)| {
                                        self.workflow_card(
                                            if group_index == 0 { "proj-0" } else { "proj-n" },
                                            group_index * 100 + index,
                                            workflow.clone(),
                                            cx,
                                        )
                                    },
                                ))
                        }),
                )
        };

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(24.))
            .child(toolbar)
            .children(warnings)
            .child(global_section)
            .child(project_section)
    }

    fn workflow_card(
        &self,
        scope_prefix: &'static str,
        index: usize,
        workflow: SavedWorkflow,
        cx: &mut Context<Self>,
    ) -> Div {
        let view = cx.weak_entity();
        let run_workflow = workflow.clone();
        let edit_workflow = workflow.clone();
        let delete_workflow = workflow.clone();
        div()
            .w_full()
            .rounded(px(10.))
            .border_1()
            .border_color(rgba(LINE))
            .bg(rgba(TASK_CARD_BG))
            .px_4()
            .py_3p5()
            .flex()
            .items_start()
            .justify_between()
            .gap_4()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_start()
                    .gap_3()
                    .child(
                        div()
                            .size(px(30.))
                            .mt_0p5()
                            .flex_none()
                            .rounded(px(8.))
                            .bg(rgba(CARD))
                            .border_1()
                            .border_color(rgba(LINE))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(icon(WORKFLOW, 15.).text_color(rgb(TEXT))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_size(px(14.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(TEXT))
                                            .child(workflow.name.clone()),
                                    )
                                    .children(workflow.arguments.iter().map(|arg| {
                                        div()
                                            .px_1p5()
                                            .py_0p5()
                                            .rounded(px(5.))
                                            .bg(rgba(SUMMARY_BADGE))
                                            .border_1()
                                            .border_color(rgba(SUMMARY_BADGE_BORDER))
                                            .font_family(MONO_FONT)
                                            .text_size(px(11.))
                                            .text_color(rgb(MUTED))
                                            .child(format!("{{{{{}}}}}", arg.name))
                                    })),
                            )
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .line_height(px(19.))
                                    .text_color(rgb(MUTED))
                                    .child(workflow.description.clone()),
                            ),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        action_icon(
                            button(
                                SharedString::from(format!("{scope_prefix}-run-{index}")),
                                "Run",
                            )
                            .small(),
                            PLAY,
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                let needs_dialog = !run_workflow.arguments.is_empty()
                                    || this.composer_preferences.workflow_run_mode
                                        == WorkflowRunMode::ReviewBeforeRun;
                                if needs_dialog {
                                    this.open_workflow_run_modal(run_workflow.clone(), window, cx);
                                } else if let Err(err) = this.launch_workflow_prompt(
                                    &run_workflow,
                                    &BTreeMap::new(),
                                    window,
                                    cx,
                                ) {
                                    this.automations.result = err.to_string();
                                    cx.notify();
                                }
                            },
                        )),
                    )
                    .child(
                        icon_button(
                            SharedString::from(format!("{scope_prefix}-menu-{index}")),
                            "icons/ellipsis.svg",
                            "Workflow options",
                        )
                        .size(px(28.))
                        .rounded(px(7.))
                        .dropdown_menu_with_anchor(
                            Anchor::BottomRight,
                            move |menu, _, _| {
                                let edit_view = view.clone();
                                let edit_item = edit_workflow.clone();
                                let delete_view = view.clone();
                                let delete_item = delete_workflow.clone();
                                menu.item(PopupMenuItem::new("Edit in chat").on_click(
                                    move |_, window, app| {
                                        let _ = edit_view.update(app, |this, cx| {
                                            this.create_workflow_in_chat(
                                                edit_item.workspace.clone().unwrap_or_default(),
                                                Some(edit_item.file_path.clone()),
                                                window,
                                                cx,
                                            );
                                        });
                                    },
                                ))
                                .item(
                                    PopupMenuItem::new("Delete…").on_click(
                                        move |_, window, app| {
                                            let _ = delete_view.update(app, |this, cx| {
                                                this.confirm_delete_workflow(
                                                    delete_item.clone(),
                                                    window,
                                                    cx,
                                                );
                                            });
                                        },
                                    ),
                                )
                            },
                        ),
                    ),
            )
    }
}
