pub(crate) mod assets;
pub mod typography;
use gpui_kit::component::{
    ActiveTheme, Icon, Sizable, Theme, ThemeMode,
    button::{Button, ButtonCustomVariant, ButtonVariants},
    label::Label,
    skeleton::Skeleton,
};
use gpui_kit::{App, Div, ElementId, FontWeight, SharedString, div, prelude::*, px, rgb, rgba};

pub use typography::{FontFamily, MONO_FONT, TypographyExt, TypographyRole, UI_FONT, UI_FONT_SIZE};

pub const SHELL: u32 = 0x00000000;
pub const WORKSPACE: u32 = 0x161617;
pub const NAV_HOVER: u32 = 0xffffff0c;
pub const NAV_SELECTED: u32 = 0xffffff18;
pub const TAB_OUTLINE: u32 = 0xffffff17;
pub const SURFACE_RADIUS: f32 = 11.;
pub const TEXT: u32 = 0xfafafa;
pub const MUTED: u32 = 0xa3a3a3;
pub const DIM: u32 = 0x8a8a8a;
pub const ACCENT: u32 = 0xe5e5e5;
pub const DANGER: u32 = 0xffacac;
pub const GOLD: u32 = 0xf2ca8e;
pub const SUCCESS: u32 = 0xa3d5b1;
pub const DIFF_ADD: u32 = 0x4ac276;
pub const DIFF_DEL: u32 = 0xe5645f;
pub const INLINE_CODE: u32 = 0x9fd0d8;
pub const LINK_TEXT: u32 = 0xadd2ff;
pub const PLAN_LINK: u32 = 0x479eff;
pub const PLAN_LINK_HOVER: u32 = 0x73b6ff;
pub const PLAN_BADGE_BG: u32 = 0x479eff14;
pub const PLAN_BADGE_BORDER: u32 = 0x479eff38;
pub const TASK_PENDING_TEXT: u32 = 0xd4d4d4;
pub const TASK_SKIPPED_TEXT: u32 = 0x737373;

pub const CTX_SHELL: u32 = 0x5d9973;
pub const CTX_SHELL_BG: u32 = 0x263129;
pub const CTX_FILES: u32 = 0x6f86bc;
pub const CTX_FILES_BG: u32 = 0x252831;
pub const CTX_THINKING: u32 = 0xa99460;
pub const CTX_THINKING_BG: u32 = 0x2d2922;
pub const CTX_HTTP: u32 = 0x9077ad;
pub const CTX_HTTP_BG: u32 = 0x2b2530;
pub const CTX_PLANNING: u32 = 0x6494a8;
pub const CTX_PLANNING_BG: u32 = 0x232b2f;
pub const CTX_MESSAGES: u32 = 0xe8e8ea;
pub const CTX_MESSAGES_BG: u32 = 0x28282b;
pub const CTX_NOTICES: u32 = 0xb4b4ba;
pub const CTX_NOTICES_BG: u32 = 0x262629;
pub const CTX_CACHE_READ: u32 = 0x5d9973;
pub const CTX_CACHE_WRITE: u32 = 0xa99460;
pub const CTX_CACHE_MISS: u32 = 0x4b4b52;

pub const PANEL: u32 = 0x141414ff;
pub const CARD: u32 = 0x202020ff;
pub const TASK_CARD_BG: u32 = 0x18181aff;
pub const SUMMARY_SURFACE: u32 = 0x1b1b1dff;
pub const SUMMARY_BADGE: u32 = 0x252528ff;
pub const SUMMARY_BADGE_BORDER: u32 = 0x35353aff;
pub const HOVER: u32 = 0x262626ff;
pub const PRESSED: u32 = 0x3a3a3aff;
pub const SELECTED: u32 = 0x303030ff;
pub const TEXT_SELECTION: u32 = 0x28508aff;
pub const LINE: u32 = 0x2d2d2dff;
pub const FOCUS: u32 = 0x737373ff;
pub const INPUT: u32 = 0x171717ff;
pub const COMPOSER: u32 = 0x171717ff;
pub const BUBBLE: u32 = 0x242424ff;
pub const WARNING_SURFACE: u32 = 0x2b241dff;
pub const WARNING_BORDER: u32 = 0x55432eff;

pub const NAV: &str = "icons/panel-left.svg";
pub const PLUS: &str = "icons/plus.svg";
pub const REFRESH: &str = "icons/refresh-cw.svg";
pub const FOLDER: &str = "icons/folder.svg";
pub const FOLDER_OPEN: &str = "icons/folder-open.svg";
pub const FILE: &str = "icons/file-text.svg";
pub const TERMINAL: &str = "icons/square-terminal.svg";
pub const SHIELD: &str = "icons/settings-2.svg";
pub const RIGHT: &str = "icons/chevron-right.svg";
pub const DOWN: &str = "icons/chevron-down.svg";
pub const CHEVRON_UP: &str = "icons/chevron-up.svg";
pub const UP: &str = "icons/arrow-up.svg";
pub const ARROW_RIGHT: &str = "icons/arrow-right.svg";
pub const PENCIL: &str = "icons/pencil.svg";
pub const TRASH: &str = "icons/trash.svg";
pub const SEARCH: &str = "icons/search.svg";
pub const CLOSE: &str = "icons/close.svg";
pub const COPY: &str = "icons/copy.svg";
pub const CHECK: &str = "icons/check.svg";
pub const STOP: &str = "icons/square.svg";
pub const LINK: &str = "icons/external-link.svg";
pub const FILE_DIFF: &str = "icons/file-diff.svg";
pub const UNDO: &str = "icons/undo-2.svg";
pub const CIRCLE: &str = "icons/circle.svg";
pub const CIRCLE_CHECK: &str = "icons/circle-check.svg";
pub const CIRCLE_X: &str = "icons/circle-x.svg";
pub const CIRCLE_MINUS: &str = "icons/circle-minus.svg";
pub const PLAN_ICON: &str = "icons/list-todo.svg";
pub const DOWNLOAD: &str = "icons/download.svg";
pub const INFO: &str = "icons/info.svg";
pub const MESSAGE: &str = "icons/message-square.svg";
pub const SLIDERS: &str = "icons/sliders-horizontal.svg";
pub const GLOBE: &str = "icons/globe.svg";
pub const SPARKLES: &str = "icons/sparkles.svg";
pub const BRAIN: &str = "icons/brain.svg";
pub const ARROW_LEFT_RIGHT: &str = "icons/arrow-left-right.svg";
pub const CLIPBOARD_LIST: &str = "icons/clipboard-list.svg";
pub const LAYERS: &str = "icons/layers.svg";
pub const LAYOUT_LIST: &str = "icons/layout-list.svg";
pub const CALENDAR_CLOCK: &str = "icons/calendar-clock.svg";
pub const ACTIVITY: &str = "icons/activity.svg";
pub const TARGET: &str = "icons/target.svg";
pub const PLAY: &str = "icons/play.svg";
pub const WORKFLOW: &str = "icons/workflow.svg";
pub const BRAND_SVG: &[u8] = include_bytes!("../../assets/theta.svg");

pub fn init(app: &mut App) {
    let trace = std::env::var_os("OPTIMAL_BENCH_TRACE").is_some();
    let started = std::time::Instant::now();
    if let Err(error) = typography::register_fonts(app) {
        eprintln!("Failed to register bundled typography fonts: {error:#}");
    }
    if trace {
        eprintln!(
            "OPTIMAL_BENCH font_register_ms={:.3}",
            started.elapsed().as_secs_f64() * 1_000.0
        );
    }
    Theme::change(ThemeMode::Dark, None, app);
    Theme::update(app, |theme| {
        theme.font_family = UI_FONT.into();
        theme.font_size = px(UI_FONT_SIZE);
        theme.mono_font_family = MONO_FONT.into();
        theme.mono_font_size = px(TypographyRole::CodeBlock.spec().size);
        theme.radius = px(7.);
        theme.radius_lg = px(12.);
        theme.shadow = false;
        theme.background = rgba(SHELL).into();
        theme.foreground = rgb(TEXT).into();
        theme.border = rgba(LINE).into();
        theme.ring = rgba(FOCUS).into();
        theme.primary = rgb(TEXT).into();
        theme.primary_foreground = rgb(0x171717).into();
        theme.primary_hover = rgb(0xe5e5e5).into();
        theme.primary_active = rgb(0xd4d4d4).into();
        theme.button_primary = theme.primary;
        theme.button_primary_foreground = theme.primary_foreground;
        theme.button_primary_hover = theme.primary_hover;
        theme.button_primary_active = theme.primary_active;
        theme.button = rgba(CARD).into();
        theme.button_foreground = theme.foreground;
        theme.button_hover = rgba(HOVER).into();
        theme.button_active = rgba(PRESSED).into();
        theme.secondary = rgba(CARD).into();
        theme.secondary_foreground = rgb(TEXT).into();
        theme.secondary_hover = rgba(HOVER).into();
        theme.secondary_active = rgba(SELECTED).into();
        theme.accent = rgba(SELECTED).into();
        theme.accent_foreground = rgb(ACCENT).into();
        theme.muted = rgba(PANEL).into();
        theme.muted_foreground = rgb(MUTED).into();
        theme.input = rgba(LINE).into();
        theme.caret = rgb(ACCENT).into();
        theme.selection = rgba(TEXT_SELECTION).into();
        theme.title_bar = rgba(SHELL).into();
        theme.title_bar_border = rgba(LINE).into();
        theme.popover = rgba(CARD).into();
        theme.popover_foreground = rgb(TEXT).into();
        theme.danger = rgb(DANGER).into();
        theme.danger_foreground = rgb(0x351c24).into();
        theme.danger_hover = rgb(0xffc0c0).into();
        theme.danger_active = rgb(0xe8959a).into();
        theme.overlay = rgba(0x0000009e).into();
        theme.skeleton = rgba(0xffffff16).into();
    });
}

pub fn skeleton_bar(width: f32, height: f32) -> Skeleton {
    Skeleton::new()
        .w(px(width))
        .max_w_full()
        .h(px(height))
        .rounded(px(5.))
}

pub fn skeleton_stack(widths: &[f32], height: f32, gap: f32) -> Div {
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(gap))
        .children(widths.iter().enumerate().map(|(index, width)| {
            let bar = skeleton_bar(*width, height);
            if index % 2 == 1 { bar.secondary() } else { bar }
        }))
}

pub fn skeleton_list_rows(widths: &[f32], height: f32, pad_x: f32, pad_y: f32) -> Vec<Div> {
    widths
        .iter()
        .enumerate()
        .map(|(index, width)| {
            let bar = skeleton_bar(*width, height);
            div().px(px(pad_x)).py(px(pad_y)).child(if index % 2 == 1 {
                bar.secondary()
            } else {
                bar
            })
        })
        .collect()
}

fn kit_icon(path: &'static str) -> Icon {
    Icon::default().path(path)
}

pub fn icon(path: &'static str, size: f32) -> Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .child(kit_icon(path).with_size(px(size)))
}

pub fn icon_rotated(path: &'static str, size: f32, angle_radians: f32) -> Div {
    div().flex_none().flex().items_center().child(
        kit_icon(path)
            .with_size(px(size))
            .rotate(gpui_kit::radians(angle_radians)),
    )
}

pub fn brand_mark(size: f32) -> Icon {
    Icon::default().data(BRAND_SVG).with_size(px(size))
}

pub fn muted(text: impl Into<SharedString>) -> Div {
    div().text_color(rgb(MUTED)).child(text.into())
}

pub fn title(text: impl Into<SharedString>) -> Div {
    div().font_weight(FontWeight::SEMIBOLD).child(text.into())
}

pub fn dot(color: u32) -> Div {
    div().size(px(6.)).flex_none().rounded_full().bg(rgb(color))
}

pub fn plan_pill(
    icon_path: &'static str,
    icon_size: f32,
    text_size: f32,
    label: &'static str,
) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(5.))
        .rounded_full()
        .bg(rgba(PLAN_BADGE_BG))
        .border_1()
        .border_color(rgba(PLAN_BADGE_BORDER))
        .child(icon(icon_path, icon_size).text_color(rgb(PLAN_LINK)))
        .child(
            div()
                .text_size(px(text_size))
                .line_height(px(text_size + 4.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(PLAN_LINK))
                .child(label),
        )
}

pub fn button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
    Button::new(id)
        .label(label)
        .text_size(px(UI_FONT_SIZE))
        .flex_none()
}

pub fn icon_button(id: impl Into<ElementId>, path: &'static str, hint: &'static str) -> Button {
    Button::new(id)
        .ghost()
        .flex_none()
        .icon(kit_icon(path))
        .tooltip(hint)
        .accessibility_label(hint)
}

pub fn action_icon(button: Button, path: &'static str) -> Button {
    button.icon(kit_icon(path))
}

pub fn row_button(id: impl Into<ElementId>, name: impl Into<SharedString>) -> Button {
    Button::new(id)
        .ghost()
        .w_full()
        .text_size(px(UI_FONT_SIZE))
        .flex_none()
        .accessibility_label(name)
}

pub fn run_button(active: bool, cx: &App) -> Button {
    let (glyph, label, hint) = if active {
        (STOP, "Stop", "Stop run · Esc ×3")
    } else {
        (UP, "Send", "Send · Enter")
    };
    let button = action_icon(
        Button::new("submit-prompt").accessibility_label(label),
        glyph,
    )
    .flex_none()
    .size(px(34.))
    .rounded(px(17.))
    .tooltip(hint);
    if active {
        button.custom(
            ButtonCustomVariant::new(cx)
                .color(rgba(WARNING_SURFACE).into())
                .foreground(rgb(DANGER).into())
                .hover(cx.theme().danger.opacity(0.18))
                .active(cx.theme().danger.opacity(0.25))
                .shadow(false),
        )
    } else {
        button.primary()
    }
}

pub fn panel(width: f32) -> Div {
    div().w(px(width)).flex_none().min_h_0().flex().flex_col()
}

pub fn panel_header(name: &'static str) -> Div {
    div()
        .h(px(53.))
        .flex_none()
        .flex()
        .items_center()
        .justify_between()
        .pl_4()
        .pr_2()
        .border_b_1()
        .border_color(rgba(LINE))
        .child(
            Label::new(name)
                .text_size(px(UI_FONT_SIZE))
                .font_weight(FontWeight::SEMIBOLD),
        )
}
