mod extensions;
mod menus;
pub(crate) use extensions::ExtensionPicker;
pub(crate) fn permission_menu() -> impl Iterator<Item = (Permissions, &'static str)> {
    menus::PERMISSION_OPTIONS
        .iter()
        .map(|option| (option.mode, option.title))
}
mod model_popover;
pub(crate) mod preferences;
mod prompt_history;
mod queue;
pub(crate) use queue::{QueuedMessage, queue_can_auto_dispatch};
mod render;
mod ripple;
pub(crate) mod suggestion;
#[cfg(test)]
mod tests;

pub(crate) use ripple::PromptRipple;

use crate::app::{Desktop, Permissions, Reply, Request, SessionKey, attachments, theme::*};
use gpui_kit::component::{
    Disableable, Selectable, Sizable,
    button::{Button, ButtonVariants},
    input::{Input, Textarea},
    menu::{DropdownMenu, PopupMenuItem},
    popover::Popover,
    tooltip::Tooltip,
};
use gpui_kit::{
    Anchor, Bounds, Context, Div, Focusable, FontWeight, IntoElement, Keystroke, MouseButton,
    PathBuilder, Render, SharedString, Window, canvas, div, fill, point, prelude::*, px, relative,
    rgb, rgba, size,
};
use optimal_core::model::{ReasoningCapabilities, ReasoningEffort, ReasoningSetting};
use optimal_runtime::protocol::desktop::PromptContext;
use std::{
    cell::RefCell, collections::BTreeMap, f32::consts::TAU, path::Path, rc::Rc, time::Instant,
};
