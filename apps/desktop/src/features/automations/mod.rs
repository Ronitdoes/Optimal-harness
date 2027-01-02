mod dialogs;
mod scheduled;
mod workflows;

use crate::app::{Desktop, SessionKey, Update, scroll, theme::*};
use crate::services::automation::{Schedule, Workflow, format_timestamp};
use gpui_kit::component::{
    Disableable, Selectable, Sizable, WindowExt,
    button::ButtonVariants,
    input::{Input, InputEvent, InputState, Textarea, TextareaState},
    menu::{DropdownMenu, PopupMenuItem},
};
use gpui_kit::{
    Anchor, BoxShadow, Context, Div, ElementId, Entity, Focusable, FontWeight, SharedString,
    Subscription, Window, div, point, prelude::*, px, rgb, rgba,
};
use optimal_runtime::service::extensions::{
    self, SavedWorkflow, WorkflowScan, global_workflows_dir, project_workflows_dir,
    render_workflow_prompt,
};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

pub(super) const PAGE_MAX_WIDTH: f32 = 880.;
const CARD_RADIUS: f32 = 12.;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum AutomationsTab {
    #[default]
    Scheduled,
    Workflows,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ScheduleKind {
    Daily,
    Weekdays,
    Weekly,
    Interval,
    Idle,
    Manual,
}

impl ScheduleKind {
    pub(super) const ALL: [Self; 6] = [
        Self::Daily,
        Self::Weekdays,
        Self::Weekly,
        Self::Interval,
        Self::Idle,
        Self::Manual,
    ];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Daily => "Daily",
            Self::Weekdays => "Weekdays",
            Self::Weekly => "Weekly",
            Self::Interval => "Interval",
            Self::Idle => "When idle",
            Self::Manual => "Manual",
        }
    }

    pub(super) fn from_schedule(schedule: Schedule) -> Self {
        match schedule {
            Schedule::Daily { .. } => Self::Daily,
            Schedule::Weekdays { .. } => Self::Weekdays,
            Schedule::Weekly { .. } => Self::Weekly,
            Schedule::Interval { .. } => Self::Interval,
            Schedule::Idle => Self::Idle,
            Schedule::Manual => Self::Manual,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct AutomationTemplate {
    pub(super) id: &'static str,
    pub(super) title: &'static str,
    pub(super) description: &'static str,
    pub(super) schedule: Schedule,
    pub(super) icon: &'static str,
    pub(super) prompt: &'static str,
}

pub(super) const AUTOMATION_TEMPLATES: [AutomationTemplate; 4] = [
    AutomationTemplate {
        id: "morning-dev-brief",
        title: "Morning dev brief",
        description: "Summarize commits, module changes, CI status, and follow-ups since the previous workday, then produce no more than three priority actions.",
        schedule: Schedule::Weekdays { hour: 9, minute: 0 },
        icon: TARGET,
        prompt: "Summarize commits, module changes, CI status, and open follow-ups since the previous workday. Produce at most three concise priority actions with concrete file or check references.",
    },
    AutomationTemplate {
        id: "risk-scan",
        title: "Risk scan",
        description: "Inspect code changes from the last 24 hours for high-confidence risks involving runtime failures, data loss, security issues, or regressions.",
        schedule: Schedule::Daily {
            hour: 10,
            minute: 0,
        },
        icon: ACTIVITY,
        prompt: "Inspect code changes from the last 24 hours in this repository for high-confidence risks involving runtime failures, data loss, security regressions, or broken invariants. Report only actionable findings with file paths and reproduction clues.",
    },
    AutomationTemplate {
        id: "release-brief",
        title: "Release brief",
        description: "Organize PRs and commits merged this week into Features, Fixes, Experience improvements, and Engineering notes with concrete references.",
        schedule: Schedule::Weekly {
            weekday: 4,
            hour: 16,
            minute: 0,
        },
        icon: FILE,
        prompt: "Review commits and changes merged this week and draft a concise release brief organized into Features, Fixes, Experience improvements, and Engineering notes. Cite specific commits or paths.",
    },
    AutomationTemplate {
        id: "doc-sync-check",
        title: "Documentation sync check",
        description: "Compare code, configuration, API, and documentation changes from the last seven days. Identify high-confidence drift and stale guides.",
        schedule: Schedule::Weekly {
            weekday: 2,
            hour: 15,
            minute: 0,
        },
        icon: LAYOUT_LIST,
        prompt: "Compare code, configuration, API, and documentation changes from the last seven days. Identify high-confidence mismatches where docs, commands, or examples no longer match the implementation.",
    },
];

pub(super) struct ScheduledTaskModal {
    pub(super) original_name: Option<String>,
    pub(super) target_key: Option<SessionKey>,
    pub(super) kind: ScheduleKind,
    pub(super) weekday: u8,
    pub(super) template_id: Option<String>,
    pub(super) error: Option<String>,
    pub(super) name_input: Entity<InputState>,
    pub(super) time_input: Entity<InputState>,
    pub(super) minutes_input: Entity<InputState>,
    pub(super) prompt_input: Entity<TextareaState>,
    pub(super) _subscriptions: Vec<Subscription>,
}

pub(super) struct WorkflowRunModal {
    pub(super) workflow: SavedWorkflow,
    pub(super) values: Vec<(String, Entity<InputState>)>,
    pub(super) error: Option<String>,
    pub(super) _subscriptions: Vec<Subscription>,
}

pub(crate) struct AutomationsState {
    pub(crate) open: bool,
    pub(crate) tab: AutomationsTab,
    pub(crate) tools_open: bool,
    pub(crate) result: String,
    pub(crate) scroll: scroll::PaneScroll,
    pub(crate) workflows_scan: WorkflowScan,
    pub(crate) workflows_loading: bool,
    pub(crate) scan_generation: u64,
    pub(super) task_modal: Option<ScheduledTaskModal>,
    pub(super) run_modal: Option<WorkflowRunModal>,
    pub(super) operation_input: Entity<InputState>,
}

impl AutomationsState {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Desktop>) -> Self {
        let operation_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Operation JSON"));
        Self {
            open: false,
            tab: AutomationsTab::Scheduled,
            tools_open: false,
            result: String::new(),
            scroll: Default::default(),
            workflows_scan: WorkflowScan::default(),
            workflows_loading: false,
            scan_generation: 0,
            task_modal: None,
            run_modal: None,
            operation_input,
        }
    }
}

pub(super) fn switch_pill(
    id: impl Into<ElementId>,
    checked: bool,
    aria_label: &'static str,
) -> gpui_kit::Stateful<Div> {
    let track_bg = if checked { TEXT } else { 0x3f3f44 };
    let thumb_bg = if checked { 0x171717 } else { 0xf4f4f5 };
    div()
        .id(id)
        .w(px(38.))
        .h(px(22.))
        .p(px(2.))
        .flex_none()
        .cursor_pointer()
        .rounded_full()
        .bg(rgb(track_bg))
        .border_1()
        .border_color(rgba(if checked { 0xffffff22 } else { LINE }))
        .flex()
        .items_center()
        .when(checked, |track| track.justify_end())
        .when(!checked, |track| track.justify_start())
        .role(gpui_kit::accesskit::Role::Switch)
        .aria_label(aria_label)
        .aria_toggled(if checked {
            gpui_kit::accesskit::Toggled::True
        } else {
            gpui_kit::accesskit::Toggled::False
        })
        .child(div().size(px(16.)).rounded_full().bg(rgb(thumb_bg)))
}

pub(super) fn template_icon(id: Option<&str>) -> &'static str {
    id.and_then(|value| {
        AUTOMATION_TEMPLATES
            .iter()
            .find(|template| template.id == value)
            .map(|template| template.icon)
    })
    .unwrap_or(CALENDAR_CLOCK)
}

pub(super) fn parse_time_hhmm(raw: &str) -> anyhow::Result<(u8, u8)> {
    let trimmed = raw.trim();
    let (h, m) = trimmed
        .split_once(':')
        .ok_or_else(|| anyhow::anyhow!("Use 24-hour HH:MM format, for example 09:00."))?;
    let hour: u8 = h
        .trim()
        .parse()
        .map_err(|_| anyhow::anyhow!("Enter an hour between 00 and 23."))?;
    let minute: u8 = m
        .trim()
        .parse()
        .map_err(|_| anyhow::anyhow!("Enter a minute between 00 and 59."))?;
    anyhow::ensure!(
        hour < 24 && minute < 60,
        "Enter a valid time between 00:00 and 23:59."
    );
    Ok((hour, minute))
}

pub(super) fn workflow_authoring_prompt(
    profile: &Path,
    workspace: Option<&Path>,
    existing_path: Option<&str>,
) -> String {
    if let Some(path) = existing_path {
        return format!(
            "Help me review and update the saved workflow at `{path}`. Keep its YAML frontmatter (`name`, `description`, optional `arguments` list with `name`, `label`, `default`, `required`) and markdown prompt body using `{{{{argument_name}}}}` placeholders."
        );
    }
    let directory = match workspace {
        Some(project) => extensions::display_path(&project_workflows_dir(project)),
        None => extensions::display_path(&global_workflows_dir(profile)),
    };
    let scope_note = if workspace.is_some() {
        "this project"
    } else {
        "my global profile (visible from every project)"
    };
    format!(
        "Help me design a reusable workflow for {scope_note}. Ask me what it should do and what arguments it needs, then save it as a `.md` file inside `{directory}` using YAML frontmatter (`name`, `description`, optional `arguments` list with `name`, `label`, `default`, `required`) followed by the prompt template using `{{{{argument_name}}}}` placeholders."
    )
}

impl Desktop {
    pub(crate) fn open_automations(&mut self, cx: &mut Context<Self>) {
        self.automations.open = true;
        self.composer_model_popover_open = false;
        self.model_picker_open = false;
        self.scan_saved_workflows(cx);
        cx.notify();
    }

    pub(crate) fn close_automations(&mut self) {
        self.automations.open = false;
        self.automations.task_modal = None;
        self.automations.run_modal = None;
    }

    pub(crate) fn dismiss_automations_modal(&mut self, cx: &mut Context<Self>) -> bool {
        if self.automations.task_modal.take().is_some()
            || self.automations.run_modal.take().is_some()
        {
            cx.notify();
            return true;
        }
        false
    }

    pub(super) fn dispatch_automation(&mut self, request: Value, cx: &mut Context<Self>) {
        let host = self.connection.0.clone();
        let channel = self.channel.clone();
        self.automations.result = "Running…".into();
        self.runtime.spawn(async move {
            let output = match host.execute(request, None).await {
                Ok(answer) => serde_json::to_string_pretty(&answer).unwrap_or_default(),
                Err(err) => err.to_string(),
            };
            let _ = channel.send(Update::Automation(output)).await;
        });
        cx.notify();
    }

    pub(crate) fn scan_saved_workflows(&mut self, cx: &mut Context<Self>) {
        self.automations.scan_generation += 1;
        let generation = self.automations.scan_generation;
        self.automations.workflows_loading = true;
        let profile = self.connection.0.directory.clone();
        let projects: Vec<PathBuf> = self.projects.workspaces().map(PathBuf::from).collect();
        let channel = self.channel.clone();
        self.runtime.spawn_blocking(move || {
            let scan = extensions::inspect_workflows(&profile, &projects);
            let _ = channel.blocking_send(Update::WorkflowsScanned { generation, scan });
        });
        cx.notify();
    }

    pub(crate) fn apply_workflows_scan(&mut self, generation: u64, scan: WorkflowScan) {
        if generation != self.automations.scan_generation {
            return;
        }
        self.automations.workflows_scan = scan;
        self.automations.workflows_loading = false;
    }

    pub(crate) fn toggle_keep_awake(&mut self, cx: &mut Context<Self>) {
        let next = !self.composer_preferences.keep_awake;
        self.composer_preferences.keep_awake = next;
        self.connection.0.keep_awake.set_enabled(next);
        if next {
            let (busy, _) = self.connection.0.service.desktop_activity();
            self.connection.0.keep_awake.set_active(busy);
        }
        let _ = self
            .preference_writer
            .send(self.composer_preferences.clone());
        cx.notify();
    }

    pub(super) fn set_workflow_run_mode(
        &mut self,
        mode: crate::features::composer::preferences::WorkflowRunMode,
        cx: &mut Context<Self>,
    ) {
        if self.composer_preferences.workflow_run_mode != mode {
            self.composer_preferences.workflow_run_mode = mode;
            let _ = self
                .preference_writer
                .send(self.composer_preferences.clone());
            cx.notify();
        }
    }

    pub(super) fn create_workflow_in_chat(
        &mut self,
        workspace: String,
        existing_path: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let profile = self.connection.0.directory.clone();
        let workspace_path = (!workspace.is_empty()).then(|| Path::new(&workspace));
        let prompt = workflow_authoring_prompt(&profile, workspace_path, existing_path.as_deref());
        self.new_session_in(workspace, window, cx);
        self.set_draft(prompt, window, cx);
        self.focus_prompt(window, cx);
        cx.notify();
    }

    pub(super) fn launch_workflow_prompt(
        &mut self,
        workflow: &SavedWorkflow,
        values: &BTreeMap<String, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        let rendered = render_workflow_prompt(workflow, values)?;
        let workspace = workflow
            .workspace
            .clone()
            .unwrap_or_else(|| self.workspace.clone());
        self.automations.run_modal = None;
        self.new_session_in(workspace, window, cx);
        self.set_draft(rendered, window, cx);
        self.focus_prompt(window, cx);
        cx.notify();
        Ok(())
    }

    pub(super) fn confirm_delete_workflow(
        &self,
        workflow: SavedWorkflow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = format!("Delete workflow “{}”?", workflow.name);
        let view = cx.weak_entity();
        window.defer(cx, move |window, app| {
            window.open_dialog(app, move |dialog, _, _| {
                let workflow = workflow.clone();
                let view = view.clone();
                dialog
                    .title(title.clone())
                    .centered()
                    .width(px(380.))
                    .close_button(false)
                    .bg(rgba(0x1a1a1cf5))
                    .border_1()
                    .border_color(rgba(LINE))
                    .shadow(vec![BoxShadow {
                        color: rgba(0x000000cc).into(),
                        offset: point(px(0.), px(14.)),
                        blur_radius: px(32.),
                        spread_radius: px(4.),
                        inset: false,
                    }])
                    .on_ok(|_, _, _| false)
                    .child(muted(format!("This deletes {}.", workflow.file_path)))
                    .footer(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(button("cancel-delete-workflow", "Cancel").small().on_click(
                                |_, window, app| {
                                    window.close_dialog(app);
                                },
                            ))
                            .child(
                                button("confirm-delete-workflow", "Delete")
                                    .danger()
                                    .small()
                                    .on_click(move |_, window, app| {
                                        let _ = view.update(app, |this, cx| {
                                            let profile = this.connection.0.directory.clone();
                                            let is_project = workflow.workspace.is_some();
                                            let base = workflow
                                                .workspace
                                                .as_deref()
                                                .map(PathBuf::from)
                                                .unwrap_or(profile);
                                            let id = workflow.id.clone();
                                            let channel = this.channel.clone();
                                            let generation = this.automations.scan_generation + 1;
                                            this.automations.scan_generation = generation;
                                            let scan_profile = this.connection.0.directory.clone();
                                            let projects: Vec<PathBuf> = this
                                                .projects
                                                .workspaces()
                                                .map(PathBuf::from)
                                                .collect();
                                            this.runtime.spawn_blocking(move || {
                                                let outcome = extensions::delete_workflow(
                                                    &base, is_project, &id,
                                                );
                                                if let Err(err) = outcome {
                                                    let _ = channel.blocking_send(
                                                        Update::Automation(err.to_string()),
                                                    );
                                                }
                                                let scan = extensions::inspect_workflows(
                                                    &scan_profile,
                                                    &projects,
                                                );
                                                let _ = channel.blocking_send(
                                                    Update::WorkflowsScanned { generation, scan },
                                                );
                                            });
                                            cx.notify();
                                        });
                                        window.close_dialog(app);
                                    }),
                            ),
                    )
            });
        });
    }

    pub(crate) fn automations_page(
        &self,
        center_width: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let active_tab = self.automations.tab;
        let subtitle = match active_tab {
            AutomationsTab::Scheduled => {
                "Schedule recurring tasks or queue background work that runs during idle time."
            }
            AutomationsTab::Workflows => {
                "Workflows saved in your open projects. Fill in the arguments and run them again."
            }
        };
        let header = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .gap(px(22.))
                    .child(self.tab_heading(
                        "automations-tab-scheduled",
                        "Automations",
                        active_tab == AutomationsTab::Scheduled,
                        AutomationsTab::Scheduled,
                        cx,
                    ))
                    .child(self.tab_heading(
                        "automations-tab-workflows",
                        "Workflows",
                        active_tab == AutomationsTab::Workflows,
                        AutomationsTab::Workflows,
                        cx,
                    )),
            )
            .child(
                div()
                    .text_size(px(14.))
                    .line_height(px(20.))
                    .text_color(rgb(MUTED))
                    .child(subtitle),
            );
        let two_column = center_width >= 720.;
        let content = match active_tab {
            AutomationsTab::Scheduled => self.scheduled_tab(two_column, cx),
            AutomationsTab::Workflows => self.workflows_tab(cx),
        };
        div()
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .rounded(px(SURFACE_RADIUS))
            .bg(rgb(WORKSPACE))
            .flex()
            .flex_col()
            .child(
                self.automations.scroll.vertical(
                    div()
                        .id("automations-page-scroll")
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .flex()
                        .justify_center()
                        .px(px(if two_column { 40. } else { 20. }))
                        .py(px(if two_column { 44. } else { 28. }))
                        .child(
                            div()
                                .w_full()
                                .max_w(px(PAGE_MAX_WIDTH))
                                .flex()
                                .flex_col()
                                .gap(px(28.))
                                .pb(px(32.))
                                .child(header)
                                .child(content),
                        ),
                ),
            )
            .when_some(self.automations.task_modal.as_ref(), |page, modal| {
                page.child(self.render_task_modal(modal, cx))
            })
            .when_some(self.automations.run_modal.as_ref(), |page, modal| {
                page.child(self.render_workflow_run_modal(modal, window, cx))
            })
    }

    fn tab_heading(
        &self,
        id: &'static str,
        label: &'static str,
        selected: bool,
        tab: AutomationsTab,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id(id)
            .cursor_pointer()
            .text_size(px(30.))
            .line_height(px(36.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(if selected { TEXT } else { DIM }))
            .when(!selected, |el| {
                el.hover(|style| style.text_color(rgb(MUTED)))
            })
            .role(gpui_kit::accesskit::Role::Tab)
            .aria_label(label)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.automations.tab = tab;
                if tab == AutomationsTab::Workflows {
                    this.scan_saved_workflows(cx);
                }
                cx.notify();
            }))
            .child(label)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_and_rejects_invalid_times() {
        assert_eq!(parse_time_hhmm("09:00").unwrap(), (9, 0));
        assert_eq!(parse_time_hhmm(" 23:59 ").unwrap(), (23, 59));
        assert!(parse_time_hhmm("24:00").is_err());
        assert!(parse_time_hhmm("09:60").is_err());
        assert!(parse_time_hhmm("0900").is_err());
    }

    #[test]
    fn templates_match_expected_schedules_and_prompts() {
        assert_eq!(AUTOMATION_TEMPLATES.len(), 4);
        assert_eq!(
            AUTOMATION_TEMPLATES[0].schedule.label(),
            "Every weekday at 09:00"
        );
        assert_eq!(AUTOMATION_TEMPLATES[1].schedule.label(), "Daily at 10:00");
        assert_eq!(
            AUTOMATION_TEMPLATES[2].schedule.label(),
            "Weekly on Fri at 16:00"
        );
        assert_eq!(
            AUTOMATION_TEMPLATES[3].schedule.label(),
            "Weekly on Wed at 15:00"
        );
        for template in AUTOMATION_TEMPLATES {
            assert!(template.schedule.validate().is_ok());
            assert!(!template.prompt.trim().is_empty());
        }
    }

    #[test]
    fn authoring_prompt_names_exact_target_directory() {
        let profile = Path::new("/tmp/optimal-profile");
        let project = Path::new("/tmp/my-repo");
        let global_prompt = workflow_authoring_prompt(profile, None, None);
        assert!(global_prompt.contains("workflows"));
        assert!(global_prompt.contains("every project"));

        let project_prompt = workflow_authoring_prompt(profile, Some(project), None);
        assert!(project_prompt.contains(".optimal"));
        assert!(project_prompt.contains("workflows"));

        let edit_prompt = workflow_authoring_prompt(
            profile,
            Some(project),
            Some("/tmp/my-repo/.optimal/workflows/review.md"),
        );
        assert!(edit_prompt.contains("/tmp/my-repo/.optimal/workflows/review.md"));
    }
}
