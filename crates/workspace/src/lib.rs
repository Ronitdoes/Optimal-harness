//! Workspace tools for qualified local filesystems.

mod definitions;
#[cfg(windows)]
#[path = "windows.rs"]
mod windows;
#[cfg(windows)]
pub use windows::*;

#[cfg(unix)]
mod unix;
#[cfg(target_os = "linux")]
pub use unix::run_command_supervisor;
#[cfg(unix)]
pub use unix::{
    CascadeRestoreEntry, EditRecord, RunEditTracker, UndoConflict, Workspace, summarize,
};
