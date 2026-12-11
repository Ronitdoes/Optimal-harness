use super::{Desktop, Permissions, SessionKey, attachments, theme::*};
use gpui_kit::component::{
    Disableable, Selectable, Sizable,
    button::{Button, ButtonVariants},
    input::{Input, Textarea},
    menu::{DropdownMenu, PopupMenuItem},
    popover::Popover,
    tooltip::Tooltip,
};
use gpui_kit::{
    Anchor, AnyElement, Bounds, Context, Div, Focusable, FontWeight, IntoElement, Keystroke,
    MouseButton, PathBuilder, Render, SharedString, Window, canvas, div, fill, point, prelude::*,
    px, relative, rgb, rgba, size,
};
use optimal::model::{ReasoningCapabilities, ReasoningEffort, ReasoningSetting};
use optimal::protocol::desktop::PromptContext;
use std::{
    cell::RefCell, collections::BTreeMap, f32::consts::TAU, path::Path, rc::Rc, time::Instant,
};

struct RipplePoint {
    x: f32,
    y: f32,
    sin: f32,
    cos: f32,
    fade: f32,
}

fn compact_tokens(tokens: u64) -> String {
    let (unit, suffix) = match tokens {
        1_000_000.. => (1_000_000., "M"),
        1_000.. => (1_000., "k"),
        _ => return tokens.to_string(),
    };
    let number = format!("{:.1}", tokens as f64 / unit);
    format!("{}{suffix}", number.trim_end_matches(".0"))
}

fn context_limit(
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

fn context_ring(ratio: f32) -> impl IntoElement {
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
                // Keep the first bit of usage visible on the small ring.
                stroke(ratio.max(0.025), MUTED);
            }
        },
    )
    .size(px(15.))
}

pub(super) struct PromptRipple {
    started: Instant,
    geometry: Rc<RefCell<RippleGeometry>>,
}

#[derive(Default)]
struct RippleGeometry {
    size: (f32, f32),
    points: Vec<RipplePoint>,
}

impl RippleGeometry {
    fn resize(&mut self, width: f32, height: f32) {
        if self.size == (width, height) {
            return;
        }
        self.size = (width, height);
        self.points.clear();
        if width < 24. || height < 12. {
            return;
        }
        let step = 6.;
        let rows = ((height - 4.) / step).floor().max(1.) as usize;
        let columns = (width / step).floor() as usize;
        let x_offset = (width - columns.saturating_sub(1) as f32 * step) * 0.5;
        let y_offset = (height - (rows - 1) as f32 * step) * 0.5;
        let mid_row = (rows as f32 - 1.) * 0.5;
        self.points.reserve(rows * columns);
        for row in 0..rows {
            let wave_y = (row as f32 - mid_row) * 12.;
            for column in 0..columns {
                let x = column as f32 * step;
                let distance = (x - width * 0.5).hypot(wave_y);
                let (sin, cos) = (distance / 44. * TAU).sin_cos();
                self.points.push(RipplePoint {
                    x: x_offset + x,
                    y: y_offset + row as f32 * step,
                    sin,
                    cos,
                    fade: (x / 28.).min((width - x) / 28.).clamp(0., 1.),
                });
            }
        }
    }
}

impl Default for PromptRipple {
    fn default() -> Self {
        Self {
            started: Instant::now(),
            geometry: Rc::default(),
        }
    }
}

impl Render for PromptRipple {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let reduced = cx.reduce_motion() || super::motion::reduced_motion();
        let animate = !reduced && window.is_window_active();
        let phase = if reduced {
            0.
        } else {
            self.started.elapsed().as_secs_f32()
        };
        let view = cx.entity_id();
        let geometry = self.geometry.clone();
        canvas(
            move |bounds, window, _| {
                let mut points = geometry.borrow_mut();
                points.resize(bounds.size.width.into(), bounds.size.height.into());
                if animate
                    && !points.points.is_empty()
                    && bounds.intersects(&window.content_mask().bounds)
                {
                    window.on_next_frame(move |_, cx| cx.notify(view));
                }
                drop(points);
                geometry
            },
            move |bounds, geometry, window, _| {
                let (sin, cos) = (phase * 0.65 * TAU).sin_cos();
                for dot in &geometry.borrow().points {
                    let wave = dot.cos * cos + dot.sin * sin;
                    let strength = (0.5 + 0.5 * wave).powi(4) * dot.fade;
                    let (dot_size, alpha) = if strength > 0.78 {
                        (2.0, 0x32)
                    } else if strength > 0.54 {
                        (1.75, 0x24)
                    } else if strength > 0.31 {
                        (1.5, 0x18)
                    } else if strength > 0.13 {
                        (1.0, 0x0e)
                    } else {
                        continue;
                    };
                    window.paint_quad(fill(
                        Bounds::new(
                            bounds.origin
                                + point(px(dot.x - dot_size * 0.5), px(dot.y - dot_size * 0.5)),
                            size(px(dot_size), px(dot_size)),
                        ),
                        rgba(0xffffff00 | alpha),
                    ));
                }
            },
        )
        .size_full()
    }
}

#[derive(Clone, Copy)]
enum Picker {
    Model,
    Project,
}

impl Picker {
    fn id(self) -> &'static str {
        match self {
            Self::Model => "composer-models",
            Self::Project => "composer-projects",
        }
    }

    fn search_label(self) -> &'static str {
        match self {
            Self::Model => "Search models",
            Self::Project => "Search projects",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SlashCommand {
    Connect,
    Models,
    Plan,
}

impl SlashCommand {
    const ALL: [Self; 3] = [Self::Connect, Self::Models, Self::Plan];

    fn name(self) -> &'static str {
        match self {
            Self::Connect => "/connect",
            Self::Models => "/models",
            Self::Plan => "/plan",
        }
    }

    fn description(self, plan_mode: bool) -> &'static str {
        match self {
            Self::Connect => "Connect a provider",
            Self::Models => "Browse and select models",
            Self::Plan if plan_mode => "Exit Plan mode",
            Self::Plan => "Enter read-only Plan mode",
        }
    }

    fn matching_token(token: &str, allow_mode_only: bool) -> impl Iterator<Item = Self> + '_ {
        Self::ALL.into_iter().filter(move |command| {
            (allow_mode_only || *command == Self::Plan)
                && token.starts_with('/')
                && (command.name().starts_with(token)
                    || command.name() == token.trim_end_matches([' ', '\t']))
        })
    }

    fn active_query(text: &str, cursor: usize) -> Option<(usize, &str, bool)> {
        let prefix = text.get(..cursor)?;
        if prefix.starts_with('/')
            && text[cursor..].trim().is_empty()
            && !prefix.trim_end_matches([' ', '\t']).contains(char::is_whitespace)
        {
            return Self::matching_token(prefix, true)
                .next()
                .map(|_| (0, prefix, true));
        }
        let start = prefix.rfind(char::is_whitespace).map_or(0, |ws| {
            ws + prefix[ws..]
                .chars()
                .next()
                .map_or(1, char::len_utf8)
        });
        let token = &prefix[start..];
        let at_start = start == 0 && text[cursor..].trim().is_empty();
        Self::matching_token(token, at_start)
            .next()
            .map(|_| (start, token, at_start))
    }

    fn matching(text: &str, cursor: usize) -> impl Iterator<Item = Self> + '_ {
        let (token, at_start) = Self::active_query(text, cursor)
            .map(|(_, token, at_start)| (token, at_start))
            .unwrap_or(("", false));
        Self::matching_token(token, at_start)
    }
}

#[cfg(test)]
#[test]
fn slash_commands_match_standalone_and_inline_plan_tokens() {
    assert_eq!(SlashCommand::matching("/", 1).count(), 3);
    assert_eq!(
        SlashCommand::matching("/mo", 3).next(),
        Some(SlashCommand::Models)
    );
    assert_eq!(
        SlashCommand::matching("/plan ", 6).next(),
        Some(SlashCommand::Plan)
    );
    assert_eq!(
        SlashCommand::matching("please use /pl", 14).next(),
        Some(SlashCommand::Plan)
    );
    assert_eq!(
        SlashCommand::matching("design /plan then code", 12).next(),
        Some(SlashCommand::Plan)
    );
    for (prompt, cursor) in [
        ("/home/project", 13),
        ("/pl ", 4),
        ("please use /mo", 14),
        ("src/plan", 8),
    ] {
        assert!(
            SlashCommand::matching(prompt, cursor).next().is_none(),
            "{prompt}"
        );
    }
}

struct PermissionOption {
    mode: Permissions,
    title: &'static str,
    detail: &'static str,
    icon_path: &'static str,
    warning: bool,
}

const PERMISSION_WARN: u32 = 0xea7c38;

const PERMISSION_OPTIONS: [PermissionOption; 3] = [
    PermissionOption {
        mode: Permissions::ShellOff,
        title: "Shell off",
        detail: "Ask before file writes. Windows shell and proposal tests are off.",
        icon_path: "icons/hand.svg",
        warning: false,
    },
    PermissionOption {
        mode: Permissions::ShellOn,
        title: "Shell on",
        detail: "Ask before file writes or commands. The Windows shell can reach files outside the workspace.",
        icon_path: TERMINAL,
        warning: false,
    },
    PermissionOption {
        mode: Permissions::FullControl,
        title: "Full control",
        detail: "Automatically allow file writes and commands. The Windows shell can reach files outside the workspace.",
        icon_path: "icons/shield-alert.svg",
        warning: true,
    },
];

impl Desktop {
    fn slash_cursor(&self, text: &str, cx: &Context<Self>) -> usize {
        self.fields
            .prompt
            .read(cx)
            .selected_range()
            .start
            .min(text.len())
    }

    pub(super) fn prompt_changed(&mut self, text: &str, cx: &mut Context<Self>) {
        self.draft_has_text = !text.trim().is_empty();
        let cursor = self.slash_cursor(text, cx);
        self.slash_selection = SlashCommand::matching(text, cursor).next().map(|_| 0);
        self.attachment_menu_dismissed = false;
        self.at_selection = 0;
        if self.active_at_query(text, cx).is_some() {
            self.ensure_workspace_files(cx);
        }
        cx.notify();
    }

    pub(super) fn navigate_slash_menu(
        &mut self,
        key: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if key.modifiers.number_of_modifiers() == 0 && self.attachment_menu_open(window, cx) {
            let text = self.fields.prompt.read(cx).value().to_string();
            let count = self.at_menu_count(&text, cx);
            if count > 0 {
                match key.key.as_str() {
                    "up" => {
                        self.at_selection = (self.at_selection + count - 1) % count;
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                    "down" => {
                        self.at_selection = (self.at_selection + 1) % count;
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                    "tab" => {
                        if self.accept_selected_at_item(window, cx) {
                            cx.stop_propagation();
                        }
                        return;
                    }
                    "escape" => {
                        self.attachment_menu_dismissed = true;
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                    _ => {}
                }
            }
        }
        let Some(selected) = self.slash_selection else {
            return;
        };
        if key.modifiers.number_of_modifiers() != 0
            || !self.fields.prompt.read(cx).focus_handle(cx).is_focused(window)
        {
            return;
        }
        let text = self.fields.prompt.read(cx).value().to_string();
        let cursor = self.slash_cursor(&text, cx);
        let count = SlashCommand::matching(&text, cursor).count();
        if count == 0 {
            return;
        }
        if key.key == "tab"
            && let Some(command) = SlashCommand::matching(&text, cursor).nth(selected)
        {
            if self.complete_slash_command(command, &text, cursor, window, cx) {
                cx.stop_propagation();
            }
            return;
        }
        self.slash_selection = match key.key.as_str() {
            "up" => Some((selected + count - 1) % count),
            "down" => Some((selected + 1) % count),
            "escape" => None,
            _ => return,
        };
        cx.stop_propagation();
        cx.notify();
    }

    fn complete_slash_command(
        &mut self,
        command: SlashCommand,
        text: &str,
        cursor: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((start, token, standalone)) = SlashCommand::active_query(text, cursor) else {
            return false;
        };
        if standalone {
            self.run_slash_command(command, window, cx);
            return true;
        }
        // Only Plan is offered inline. Keep the prompt and consume the selected token.
        if self.prompt_locked() || self.transcript.activity.active {
            self.notice = Some("Finish or stop the active run before changing Plan mode.".into());
            cx.notify();
            return true;
        }
        let suffix = &text[cursor..];
        let token_tail = suffix.split_whitespace().next().unwrap_or_default();
        let end = if !suffix.starts_with(char::is_whitespace)
            && command.name().strip_prefix(token) == Some(token_tail)
        {
            cursor + token_tail.len()
        } else {
            cursor
        };
        let updated = format!("{}{}", &text[..start], &text[end..]);
        let next_cursor = start;
        self.plan_mode = true;
        self.set_draft_with_cursor(updated, next_cursor, window, cx);
        self.slash_selection = None;
        cx.notify();
        true
    }

    pub(super) fn submit_slash_command(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let cursor = self.slash_cursor(text, cx);
        let selected = if self.fields.prompt.read(cx).focus_handle(cx).is_focused(window) {
            self.slash_selection
        } else {
            None
        };
        if let Some(index) = selected
            && let Some(command) = SlashCommand::matching(text, cursor).nth(index)
        {
            return self.complete_slash_command(command, text, cursor, window, cx);
        }
        if let Some(command) = SlashCommand::matching(text, cursor)
            .find(|command| command.name() == text.trim())
        {
            self.run_slash_command(command, window, cx);
            return true;
        }
        false
    }

    fn run_slash_command(
        &mut self,
        command: SlashCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if command == SlashCommand::Plan && !self.toggle_plan_mode(cx) {
            return;
        }
        self.set_draft(String::new(), window, cx);
        self.notice = None;
        if command != SlashCommand::Plan {
            let connect = command == SlashCommand::Connect;
            self.provider_picker_open = connect;
            if !self.model_picker_open {
                self.toggle_model_picker(window, cx);
            }
            let search = if connect {
                &self.fields.provider_search
            } else {
                &self.fields.model_search
            };
            search.update(cx, |input, cx| input.set_value("", window, cx));
            self.model_picker_focus = Some(search.read(cx).focus_handle(cx));
        }
        cx.notify();
    }

    fn toggle_plan_mode(&mut self, cx: &mut Context<Self>) -> bool {
        if self.prompt_locked() || self.transcript.activity.active {
            self.notice = Some("Finish or stop the active run before changing Plan mode.".into());
            cx.notify();
            return false;
        }
        self.plan_mode = !self.plan_mode;
        cx.notify();
        true
    }

    fn slash_menu(&self, selected: usize, text: &str, cx: &mut Context<Self>) -> Div {
        let cursor = self.slash_cursor(text, cx);
        let standalone = SlashCommand::active_query(text, cursor)
            .is_some_and(|(_, _, standalone)| standalone);
        let text_owned = text.to_owned();
        div()
            .absolute()
            .bottom(relative(1.))
            .left_2()
            .max_w(relative(1.))
            .w(px(325.))
            .mb_1()
            .p_1()
            .rounded(px(10.))
            .border_1()
            .border_color(rgba(LINE))
            .bg(rgba(CARD))
            .shadow_md()
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .children(
                SlashCommand::matching(text, cursor)
                    .enumerate()
                    .map(|(index, command)| {
                        let draft = text_owned.clone();
                        row_button(command.name(), command.description(self.plan_mode))
                            .tab_stop(false)
                            .selected(index == selected)
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(div().w(px(81.)).flex_none().child(command.name()))
                                    .child(
                                        muted(if !standalone && command == SlashCommand::Plan {
                                            "Enter read-only Plan mode"
                                        } else {
                                            command.description(self.plan_mode)
                                        })
                                        .truncate(),
                                    ),
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let cursor = this.slash_cursor(&draft, cx);
                                this.complete_slash_command(command, &draft, cursor, window, cx);
                            }))
                    }),
            )
    }

    pub(super) fn context_limit(&self, context: &PromptContext) -> Option<u64> {
        let configured = self
            .selected_config()
            .map_or(&self.new_tokens, |config| &config.tokens)
            .max_context_tokens;
        context_limit(context, &self.model, configured, &self.context_windows)
    }

    pub(super) fn composer(&self, compact: bool, window: &Window, cx: &mut Context<Self>) -> Div {
        let active = self.transcript.activity.active;
        let locked = self.prompt_locked() || self.has_pending_questions();
        let plan = self.plan_mode;
        let input = self.fields.prompt.read(cx);
        let focused = input.focus_handle(cx).is_focused(window);
        let has_draft = self.draft_has_text || !self.attachments.is_empty();
        let show_attachment_menu = self.attachment_menu_open(window, cx);
        let model = self
            .model
            .split_once('/')
            .map_or(self.model.as_str(), |(_, model)| model);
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
        let models = self.search_picker(
            Picker::Model,
            action_icon(
                button(
                    "composer-model",
                    if model.is_empty() {
                        "Select model"
                    } else {
                        model
                    },
                )
                .ghost(),
                MODEL,
            )
            .small()
            .dropdown_caret(true)
            .max_w(px(if compact { 104. } else { 225. }))
            .tooltip(self.model.clone()),
            cx,
        );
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
                    .when(!self.attachments.is_empty(), |composer| {
                        composer.child(self.attachment_chips(cx))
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
                            .child(
                                Textarea::new(&self.fields.prompt)
                                    .appearance(false)
                                    .aria_label("Message")
                                    .text_size(px(UI_FONT_SIZE))
                                    .w_full()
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
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .min_w_0()
                                    .child(
                                        icon_button(
                                            "composer-media",
                                            PLUS,
                                            "Add images",
                                        )
                                        .disabled(locked || self.attachment_picker_open)
                                        .on_click(
                                            cx.listener(|this, _, window, cx| {
                                                this.pick_attachments(attachments::Kind::Image, window, cx);
                                            }),
                                        ),
                                    )
                                    .child(self.context_window())
                                    .child(models)
                                    .children(self.reasoning_picker(compact, locked || active, cx)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .flex_none()
                                    .when(plan, |bar| {
                                        bar.child(
                                            div()
                                                .id("composer-read-only")
                                                .tooltip(|window, app| {
                                                    Tooltip::new("Plan mode is read-only — no file edits or shell commands")
                                                        .build(window, app)
                                                })
                                                .child(
                                                    plan_pill(SHIELD, 12., 12.5, "Read only")
                                                        .h(px(26.))
                                                        .px(px(9.)),
                                                ),
                                        )
                                    })
                                    .when(!plan, |bar| bar.child(self.permission_picker(compact, cx)))
                                    .when(active && self.draft_has_text && self.attachments.is_empty() && !self.plan_mode, |bar| {
                                        bar.child(
                                            button("steer", "Steer")
                                                .small()
                                                .disabled(locked)
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.submit(window, cx);
                                                    this.focus_prompt(window, cx);
                                                })),
                                        )
                                    })
                                    .child(
                                        run_button(active, cx)
                                            .disabled(!active && (!has_draft || locked || self.attachment_picker_open))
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
            .when_some(self.slash_selection.filter(|_| focused), |composer, selected| {
                composer.child(self.slash_menu(selected, &self.fields.prompt.read(cx).value(), cx))
            })
            .when(show_attachment_menu, |composer| composer.child(self.attachment_menu(cx)))
    }

    fn context_window(&self) -> impl IntoElement {
        let configured = self
            .selected_config()
            .map_or(&self.new_tokens, |config| &config.tokens)
            .max_context_tokens;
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
            .aria_label(format!("Context window, {summary}"))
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
                })
                .build(window, cx)
            })
            .child(context_ring(ratio))
    }

    fn reasoning_picker(
        &self,
        compact: bool,
        locked: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let capability = self.reasoning_models.get(&self.model)?;
        let fixed = fixed_reasoning(capability);
        let setting = self.reasoning();
        let label = fixed.unwrap_or_else(|| {
            if capability.allows(setting) {
                reasoning_label(setting)
            } else {
                "Unavailable"
            }
        });
        let trigger = button("composer-reasoning", reasoning_trigger_text(label, compact))
            .ghost()
            .small()
            .accessibility_label(if fixed.is_some() {
                format!("Reasoning: {label} (required)")
            } else {
                format!("Reasoning: {label}")
            })
            .disabled(locked || fixed.is_some());
        if fixed.is_some() {
            return Some(
                trigger
                    .tooltip("This model requires this reasoning setting")
                    .into_any_element(),
            );
        }
        let options = reasoning_options(capability);
        let view = cx.weak_entity();
        let model = self.model.clone();
        let tooltip = match (capability.default_enabled, capability.default_effort) {
            (Some(false), _) => "Model default: Off".to_owned(),
            (_, Some(effort)) => format!(
                "Model default: {}",
                reasoning_label(ReasoningSetting::Effort(effort))
            ),
            (Some(true), None) => "Model default: On".to_owned(),
            (None, None) => "Reasoning effort".to_owned(),
        };
        Some(
            trigger
                .tooltip(tooltip)
                .dropdown_caret(true)
                .dropdown_menu_with_anchor(Anchor::BottomLeft, move |menu, _, _| {
                    options
                        .iter()
                        .fold(menu.label("Reasoning"), |menu, &option| {
                            let view = view.clone();
                            let model = model.clone();
                            menu.item(
                                PopupMenuItem::new(reasoning_label(option))
                                    .checked(option == setting)
                                    .on_click(move |_, _, app| {
                                        let _ = view.update(app, |this, cx| {
                                            this.choose_reasoning(&model, option, cx)
                                        });
                                    }),
                            )
                        })
                })
                .into_any_element(),
        )
    }

    fn branch_context(&self, key: &SessionKey, locked: bool, cx: &mut Context<Self>) -> Div {
        let mut indices: Vec<_> = self.projects.branch_indices(&key.session).collect();
        let branch = key.branch.clone();
        if indices.len() < 2 {
            return muted(branch).max_w(px(92.)).min_w_0().truncate();
        }
        indices.sort_unstable();
        let branches: Vec<_> = indices
            .into_iter()
            .map(|index| self.sessions[index].key.clone())
            .collect();
        let selected = key.clone();
        let view = cx.weak_entity();
        div().min_w_0().child(
            button("composer-branch", branch)
                .ghost()
                .small()
                .max_w(px(92.))
                .dropdown_caret(true)
                .disabled(locked)
                .accessibility_label("Session branch")
                .dropdown_menu_with_anchor(Anchor::BottomLeft, move |menu, _, _| {
                    branches
                        .iter()
                        .fold(menu.label("Branches"), |menu, branch| {
                            let view = view.clone();
                            let key = branch.clone();
                            menu.item(
                                PopupMenuItem::new(branch.branch.clone())
                                    .checked(*branch == selected)
                                    .on_click(move |_, window, app| {
                                        let _ = view.update(app, |this, cx| {
                                            if !this.submitting
                                                && this.selected.as_ref() != Some(&key)
                                            {
                                                this.select(key.clone(), window, cx);
                                                this.focus_prompt(window, cx);
                                                cx.notify();
                                            }
                                        });
                                    }),
                            )
                        })
                }),
        )
    }

    fn search_picker(&self, picker: Picker, trigger: Button, cx: &mut Context<Self>) -> Popover {
        let search = match picker {
            Picker::Model => self.fields.composer_models.clone(),
            Picker::Project => self.fields.composer_projects.clone(),
        };
        let focus = search.read(cx).focus_handle(cx);
        let view = cx.weak_entity();
        let open_view = view.clone();
        let open_search = search.clone();
        let wheel = match picker {
            Picker::Model => self.composer_models_scroll.wheel.clone(),
            Picker::Project => self.composer_projects_scroll.wheel.clone(),
        };
        Popover::new(picker.id())
            .anchor(Anchor::BottomLeft)
            .track_focus(&focus)
            .trigger(trigger)
            .on_open_change(move |open, window, app| {
                wheel.cancel();
                if *open {
                    open_search.update(app, |input, cx| input.set_value("", window, cx));
                    if matches!(picker, Picker::Model) {
                        let _ = open_view.update(app, |this, cx| {
                            if this.models.is_empty() && !this.models_loading {
                                this.refresh_provider_catalog();
                                cx.notify();
                            }
                        });
                    }
                }
            })
            .content(move |_, _, cx| {
                let Some(desktop) = view.upgrade() else {
                    return div();
                };
                let desktop = desktop.read(cx);
                let scroll = match picker {
                    Picker::Model => &desktop.composer_models_scroll,
                    Picker::Project => &desktop.composer_projects_scroll,
                };
                let query = search.read(cx).value().trim().to_lowercase();
                let options = desktop.picker_options(picker, &query);
                let locked = desktop.submitting
                    || matches!(picker, Picker::Model) && desktop.transcript.activity.active;
                div()
                    .w(px(280.))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        Input::new(&search)
                            .prefix(icon(SEARCH, 13.))
                            .small()
                            .text_size(px(UI_FONT_SIZE))
                            .aria_label(picker.search_label()),
                    )
                    .child(
                        scroll.vertical(
                            div()
                                .id(picker.id())
                                .max_h(px(192.))
                                .flex()
                                .flex_col()
                                .when(
                                    matches!(picker, Picker::Model)
                                        && desktop.models_loading
                                        && options.is_empty()
                                        && query.is_empty(),
                                    |list| {
                                        list.children(skeleton_list_rows(
                                            &[210., 175., 230., 190., 205.],
                                            14.,
                                            8.,
                                            7.,
                                        ))
                                    },
                                )
                                .when(
                                    options.is_empty()
                                        && !(matches!(picker, Picker::Model)
                                            && desktop.models_loading
                                            && query.is_empty()),
                                    |list| list.child(muted("No matches").p_2()),
                                )
                                .children(options.into_iter().enumerate().map(
                                    |(index, (name, value, selected))| {
                                        let view = view.clone();
                                        row_button(("composer-choice", index), name.clone())
                                            .h(px(29.))
                                            .selected(selected)
                                            .disabled(locked)
                                            .tooltip(value.clone())
                                            .child(
                                                div()
                                                    .w_full()
                                                    .min_w_0()
                                                    .flex()
                                                    .items_center()
                                                    .gap_2()
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .truncate()
                                                            .child(name),
                                                    )
                                                    .when(selected, |row| {
                                                        row.child(icon("icons/check.svg", 13.))
                                                    }),
                                            )
                                            .on_click(cx.listener(move |popover, _, window, cx| {
                                                popover.dismiss(window, cx);
                                                let _ = view.update(cx, |this, cx| match picker {
                                                    Picker::Model
                                                        if this.model != value
                                                            || this.provider
                                                                != this.catalog_provider =>
                                                    {
                                                        this.choose_model(value.clone(), cx)
                                                    }
                                                    Picker::Model => (),
                                                    Picker::Project => this.use_workspace(
                                                        value.clone(),
                                                        window,
                                                        cx,
                                                    ),
                                                });
                                            }))
                                    },
                                )),
                        ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .pt_1()
                            .border_t_1()
                            .border_color(rgba(LINE))
                            .child(
                                button(
                                    "picker-extra",
                                    match picker {
                                        Picker::Model => "Model settings",
                                        Picker::Project => "Choose folder…",
                                    },
                                )
                                .ghost()
                                .small()
                                .on_click(cx.listener({
                                    let view = view.clone();
                                    move |popover, _, window, cx| {
                                        popover.dismiss(window, cx);
                                        let _ = view.update(cx, |this, cx| match picker {
                                            Picker::Model if !this.model_picker_open => {
                                                this.toggle_model_picker(window, cx)
                                            }
                                            Picker::Model => (),
                                            Picker::Project => this.pick_project(window, cx),
                                        });
                                    }
                                })),
                            )
                            .when(matches!(picker, Picker::Project), |footer| {
                                let view = view.clone();
                                footer.child(
                                    button("picker-no-project", "No workspace")
                                        .ghost()
                                        .small()
                                        .disabled(locked)
                                        .on_click(cx.listener(move |popover, _, window, cx| {
                                            popover.dismiss(window, cx);
                                            let _ = view.update(cx, |this, cx| {
                                                this.use_workspace(String::new(), window, cx)
                                            });
                                        })),
                                )
                            }),
                    )
            })
    }

    fn picker_options(&self, picker: Picker, query: &str) -> Vec<(String, String, bool)> {
        match picker {
            Picker::Model => std::iter::once(&self.model)
                .chain(self.models.iter().filter(|model| *model != &self.model))
                .filter(|model| !model.is_empty() && model.to_lowercase().contains(query))
                .map(|model| (model.clone(), model.clone(), *model == self.model))
                .collect(),
            Picker::Project => self
                .projects
                .workspaces()
                .filter(|path| path.to_lowercase().contains(query))
                .map(|path| {
                    let name = Path::new(path).file_name().map_or_else(
                        || path.to_owned(),
                        |name| name.to_string_lossy().into_owned(),
                    );
                    (name, path.to_owned(), path == self.workspace)
                })
                .collect(),
        }
    }

    fn use_workspace(&mut self, workspace: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.submitting || self.workspace == workspace {
            return;
        }
        if self.selected.is_some() {
            self.new_session_in(workspace, window, cx);
        } else {
            self.workspace = workspace;
            self.focus_prompt(window, cx);
            cx.notify();
        }
    }

    fn permission_picker(&self, compact: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = self.permissions();
        let name = if self.workspace.is_empty() {
            "No workspace grants"
        } else {
            PERMISSION_OPTIONS
                .iter()
                .find(|option| Some(option.mode) == selected)
                .map_or("Read only", |option| option.title)
        };
        let view = cx.weak_entity();
        let trigger = if compact {
            icon_button("composer-permissions", SHIELD, name).small()
        } else {
            action_icon(button("composer-permissions", name).ghost(), SHIELD)
                .small()
                .dropdown_caret(true)
        };
        Popover::new("composer-permissions")
            .anchor(Anchor::BottomRight)
            .p_2()
            .rounded(px(14.))
            .bg(rgba(CARD))
            .border_1()
            .border_color(rgba(LINE))
            .trigger(trigger)
            .content(move |_, _, cx| {
                let Some(desktop) = view.upgrade() else {
                    return div();
                };
                let desktop = desktop.read(cx);
                let selected = desktop.permissions();
                let locked = desktop.workspace.is_empty()
                    || desktop.submitting
                    || desktop.transcript.activity.active;
                let status_hint = if desktop.workspace.is_empty() {
                    Some("No workspace")
                } else if desktop.submitting || desktop.transcript.activity.active {
                    Some("Running")
                } else {
                    None
                };
                div()
                    .w(px(396.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .px(px(10.))
                            .pt(px(4.))
                            .pb(px(8.))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .text_color(rgb(MUTED))
                                    .child("How should Optimal actions be approved?"),
                            )
                            .when_some(status_hint, |header, hint| {
                                header.child(
                                    div().text_size(px(12.)).text_color(rgb(DIM)).child(hint),
                                )
                            }),
                    )
                    .children(PERMISSION_OPTIONS.iter().map(|option| {
                        let mode = option.mode;
                        let is_selected = selected == Some(mode);
                        let title_color = if option.warning {
                            PERMISSION_WARN
                        } else {
                            TEXT
                        };
                        let detail_color = if option.warning {
                            PERMISSION_WARN
                        } else {
                            MUTED
                        };
                        let icon_color = if option.warning {
                            PERMISSION_WARN
                        } else {
                            MUTED
                        };
                        let view = view.clone();
                        div()
                            .id(SharedString::from(format!(
                                "permission-option:{}",
                                option.title
                            )))
                            .w_full()
                            .rounded(px(10.))
                            .px(px(10.))
                            .py(px(8.))
                            .flex()
                            .items_center()
                            .gap(px(12.))
                            .when(locked, |row| row.opacity(0.45))
                            .when(!locked, |row| {
                                row.cursor_pointer().hover(|style| style.bg(rgba(HOVER)))
                            })
                            .when(is_selected, |row| row.bg(rgba(NAV_HOVER)))
                            .child(icon(option.icon_path, 18.).text_color(rgb(icon_color)))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.))
                                    .child(
                                        div()
                                            .text_size(px(14.))
                                            .line_height(px(18.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(title_color))
                                            .child(option.title),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .line_height(px(16.))
                                            .text_color(rgb(detail_color))
                                            .child(option.detail),
                                    ),
                            )
                            .when(is_selected, |row| {
                                row.child(icon(CHECK, 16.).text_color(rgb(title_color)))
                            })
                            .on_click(cx.listener(move |popover, _, window, cx| {
                                if locked {
                                    return;
                                }
                                popover.dismiss(window, cx);
                                let _ =
                                    view.update(cx, |this, cx| this.choose_permissions(mode, cx));
                            }))
                    }))
                    .child(
                        div().px(px(10.)).py(px(6.)).text_size(px(12.5)).line_height(px(16.))
                            .text_color(rgb(MUTED))
                            .child("Proposal tests run in isolated copies. Ordinary shell commands run as your Windows user and can reach paths protected by the file tools."),
                    )
            })
    }
}

fn fixed_reasoning(capability: &ReasoningCapabilities) -> Option<&'static str> {
    match (capability.mandatory, capability.efforts.as_slice()) {
        (true, []) => Some("On"),
        (true, &[effort]) => Some(reasoning_label(ReasoningSetting::Effort(effort))),
        _ => None,
    }
}

fn reasoning_options(capability: &ReasoningCapabilities) -> Vec<ReasoningSetting> {
    [
        ReasoningSetting::Auto,
        ReasoningSetting::On,
        ReasoningSetting::Off,
    ]
    .into_iter()
    .filter(|&option| capability.allows(option))
    .chain(
        capability
            .efforts
            .iter()
            .copied()
            .map(ReasoningSetting::Effort),
    )
    .collect()
}

fn reasoning_label(setting: ReasoningSetting) -> &'static str {
    match setting {
        ReasoningSetting::Auto => "Auto",
        ReasoningSetting::On => "On",
        ReasoningSetting::Off => "Off",
        ReasoningSetting::Effort(ReasoningEffort::Max) => "Max",
        ReasoningSetting::Effort(ReasoningEffort::Xhigh) => "Extra high",
        ReasoningSetting::Effort(ReasoningEffort::High) => "High",
        ReasoningSetting::Effort(ReasoningEffort::Medium) => "Medium",
        ReasoningSetting::Effort(ReasoningEffort::Low) => "Low",
        ReasoningSetting::Effort(ReasoningEffort::Minimal) => "Minimal",
    }
}

fn reasoning_trigger_text(label: &str, compact: bool) -> String {
    if compact {
        label.to_owned()
    } else {
        format!("Reasoning · {label}")
    }
}

#[cfg(test)]
#[test]
fn older_usage_uses_the_request_models_context_limit() {
    let mut context = PromptContext {
        input_tokens: 323_600,
        window_tokens: None,
        estimated: false,
        model: Some("provider/large".into()),
    };
    let windows = BTreeMap::from([("provider/large".into(), 475_000)]);
    assert_eq!(
        context_limit(&context, "provider/other", Some(16_000), &windows),
        Some(475_000)
    );
    assert_eq!(
        context_limit(&context, "provider/large", Some(400_000), &windows),
        Some(400_000)
    );
    assert_eq!(
        context_limit(&context, "provider/other", None, &BTreeMap::new()),
        None
    );
    context.window_tokens = Some(512_000);
    assert_eq!(
        context_limit(&context, "provider/other", None, &windows),
        Some(512_000)
    );
}

#[cfg(test)]
mod reasoning_tests {
    use super::*;

    #[test]
    fn menu_offers_advertised_levels_and_uses_short_labels_in_compact_layouts() {
        let mut model = ReasoningCapabilities {
            mandatory: true,
            efforts: vec![ReasoningEffort::High],
            default_effort: Some(ReasoningEffort::High),
            default_enabled: Some(true),
        };
        let fixed = fixed_reasoning(&model).unwrap();
        assert_eq!(reasoning_trigger_text(fixed, false), "Reasoning · High");
        assert_eq!(reasoning_trigger_text(fixed, true), "High");
        model.efforts.push(ReasoningEffort::Low);
        assert_eq!(fixed_reasoning(&model), None);
        assert_eq!(
            reasoning_options(&model),
            [
                ReasoningSetting::Auto,
                ReasoningSetting::Effort(ReasoningEffort::High),
                ReasoningSetting::Effort(ReasoningEffort::Low)
            ]
        );
        model.mandatory = false;
        assert_eq!(
            reasoning_options(&model),
            [
                ReasoningSetting::Auto,
                ReasoningSetting::Off,
                ReasoningSetting::Effort(ReasoningEffort::High),
                ReasoningSetting::Effort(ReasoningEffort::Low)
            ]
        );
        model.efforts.clear();
        assert_eq!(
            reasoning_options(&model),
            [
                ReasoningSetting::Auto,
                ReasoningSetting::On,
                ReasoningSetting::Off
            ]
        );
    }
}
