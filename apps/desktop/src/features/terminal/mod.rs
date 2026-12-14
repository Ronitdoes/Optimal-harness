mod input;
mod pane;
mod pty;
mod screen;
#[cfg(test)]
mod tests;

pub(crate) use input::encode_key;
pub(crate) use pane::{CloseTerminal, TerminalPane};

use crate::theme::*;
use gpui_kit::component::{Sizable, button::ButtonVariants};
use gpui_kit::{
    App, Bounds, ClipboardItem, Context, Div, FocusHandle, Focusable, FontWeight, HighlightStyle,
    IntoElement, KeyDownEvent, Pixels, Render, ScrollDelta, ScrollEvent, SharedString, StyledText,
    UniformListScrollHandle, Window,
    base::{Scrollbar, ScrollbarMode},
    canvas, div,
    prelude::*,
    px, rgb, rgba, uniform_list,
};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::mpsc,
};

const MAX_SCROLLBACK: usize = 2000;
const FONT_SIZE_PX: f32 = 13.0;
const LINE_HEIGHT_PX: f32 = 19.0;
const DEFAULT_COLS: u16 = 100;
const DEFAULT_ROWS: u16 = 14;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum ShellKind {
    #[default]
    Default,
    #[cfg(windows)]
    Cmd,
}

impl ShellKind {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Default => {
                #[cfg(windows)]
                {
                    "PowerShell"
                }
                #[cfg(not(windows))]
                {
                    "Shell"
                }
            }
            #[cfg(windows)]
            Self::Cmd => "cmd",
        }
    }
}
