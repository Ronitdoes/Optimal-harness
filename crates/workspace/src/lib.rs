mod contention;
mod definitions;
mod diagnostics;
mod git_changes;
mod instructions;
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
