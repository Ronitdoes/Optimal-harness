//! Workspace tools for qualified local filesystems.

mod definitions;
/// Static metadata definitions for all workspace tools.
pub fn tool_definitions() -> Vec<optimal_core::tools::ToolDefinition> {
    definitions::definitions()
}

#[cfg(windows)]
#[path = "windows.rs"]
mod windows;
#[cfg(windows)]
pub use windows::*;

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::run_command_supervisor;
#[cfg(unix)]
pub use unix::{
    CascadeRestoreEntry, EditRecord, ProcessRegistry, RunEditTracker, UndoConflict, Workspace,
    summarize,
};
