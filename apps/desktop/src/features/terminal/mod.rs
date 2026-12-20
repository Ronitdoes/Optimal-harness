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
    #[cfg(unix)]
    Sh,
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
            #[cfg(unix)]
            Self::Sh => "sh",
        }
    }
}

pub(crate) fn check_terminal(cwd: &Path) -> anyhow::Result<()> {
    let (tx, rx) = mpsc::channel();
    #[cfg(windows)]
    let shell = ShellKind::Cmd;
    #[cfg(unix)]
    let shell = ShellKind::Sh;
    let mut terminal = pty::spawn_pty(&pty::clean_cwd(cwd), shell, 80, 12, tx)?;
    terminal.resize(90, 16)?;
    #[cfg(windows)]
    terminal.write_input(b"set /a 12345+67890\r\n")?;
    #[cfg(unix)]
    terminal.write_input(b"echo $((12345+67890))\n")?;
    let mut bytes = Vec::new();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(8);
    while let Ok(pty::PtyEvent::Output(output)) =
        rx.recv_timeout(until.saturating_duration_since(std::time::Instant::now()))
    {
        bytes.extend_from_slice(&output);
        if bytes.windows(5).any(|s| s == b"80235") {
            return Ok(());
        }
        if bytes.len() > 1024 * 1024 || std::time::Instant::now() >= until {
            break;
        }
    }
    anyhow::bail!("The integrated terminal failed to return the computed result")
}
