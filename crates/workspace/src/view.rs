mod git;
mod git_native;
mod search;
pub(in crate::windows) mod search_index;

use super::{
    Error, Result, SubprocessDeadline, WorkspaceInner, check_cancel, files, output,
    paths::{self, Relative},
    runner::{self, ShellInvocation},
};
pub(super) use git::git;
#[cfg(test)]
pub(super) use search::external_search_for_test;
pub(super) use search::{DEFAULT_MAX_MATCHES, IgnoreRules, MAX_SEARCH_MATCHES, SearchOptions};
use serde_json::{Value, json};
use std::{
    ffi::OsString, fs, io, os::windows::fs::MetadataExt, path::PathBuf, sync::Arc, time::Duration,
};
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

const MAX_ENTRIES: usize = 8192;
pub(super) const MAX_COPY: u64 = 128 * 1024 * 1024;
pub(super) const MAX_COPY_FILE: u64 = 32 * 1024 * 1024;
pub(super) const VIEW_TIMEOUT: Duration = Duration::from_secs(15);
pub(super) const HOST_SHELL_TIMEOUT: Duration = Duration::from_secs(240);

pub(super) fn list(
    workspace: &WorkspaceInner,
    path: &Relative,
    include_revisions: bool,
    offset: usize,
    cancel: &CancellationToken,
) -> Result<Value> {
    let directory = workspace.root.directory(path)?;
    let mut rules = (!path.external()).then(|| IgnoreRules::new(workspace));
    let mut collected = Vec::new();
    let mut hit_cap = false;
    let mut skipped_reparse_entries = 0;
    let mut skipped_hard_links = 0;
    for entry in fs::read_dir(&directory.path)? {
        check_cancel(cancel)?;
        let entry = entry?;
        let Ok(child) = path.child(&entry.file_name()) else {
            continue;
        };
        if !workspace.allows(&child) {
            continue;
        }
        if is_reparse(&entry)? {
            skipped_reparse_entries += 1;
            continue;
        }
        let is_dir = entry.file_type()?.is_dir();
        if collected.len() == MAX_ENTRIES {
            hit_cap = true;
            break;
        }
        collected.push((entry, child, is_dir));
    }
    collected.sort_by(|left, right| left.1.text().cmp(right.1.text()));
    let mut items = Vec::with_capacity(collected.len());
    for (entry, child, is_dir) in collected {
        check_cancel(cancel)?;
        if is_dir {
            workspace.root.directory(&child)?;
            let mut item = json!({ "path": child.text(), "kind": "directory" });
            let excluded = child.parts().next_back().is_some_and(build_directory)
                || rules
                    .as_mut()
                    .and_then(|r| r.ignored(&child, true).ok())
                    .unwrap_or(false);
            if excluded {
                item["excluded_from_default_search"] = json!(true);
            }
            items.push(item);
        } else {
            match paths::validate_listing(&entry.path()) {
                Ok(_) => {
                    let mut item = json!({ "path": child.text(), "kind": "file" });
                    if rules
                        .as_mut()
                        .and_then(|r| r.ignored(&child, false).ok())
                        .unwrap_or(false)
                    {
                        item["excluded_from_default_search"] = json!(true);
                    }
                    items.push(item);
                }
                Err(Error::HardLink) => {
                    skipped_hard_links += 1;
                }
                Err(Error::Denied) => {}
                Err(error) => return Err(error),
            }
        }
    }
    let total_entries = items.len();
    let mut entries = Vec::new();
    let mut truncated = hit_cap;
    let mut bytes = 0;
    for mut item in items.into_iter().skip(offset) {
        check_cancel(cancel)?;
        if include_revisions
            && item["kind"] == "file"
            && let Some(text) = item["path"].as_str()
            && let Ok(child) = workspace.scoped(text)
            && let Some(revision) = files::file_revision(&workspace.root, &child)
        {
            item["revision"] = json!(revision);
        }
        bytes += item.to_string().len() + 1;
        if bytes > 16 * 1024 {
            truncated = true;
            break;
        }
        entries.push(item);
    }
    let next_offset =
        (truncated && offset + entries.len() < total_entries).then_some(offset + entries.len());
    let mut result = json!({
        "entries": entries,
        "total_entries": total_entries,
        "truncated": truncated || skipped_reparse_entries > 0 || skipped_hard_links > 0
    });
    if let Some(next_offset) = next_offset {
        result["next_offset"] = json!(next_offset);
    }
    if skipped_reparse_entries > 0 {
        result["skipped_reparse_entries"] = json!(skipped_reparse_entries);
    }
    if skipped_hard_links > 0 {
        result["skipped_hard_links"] = json!(skipped_hard_links);
    }
    if !truncated && (skipped_reparse_entries > 0 || skipped_hard_links > 0) {
        result["truncation_reason"] = json!(if skipped_reparse_entries > 0 {
            "reparse_points"
        } else {
            "hard_links"
        });
    }
    Ok(result)
}

fn is_reparse(entry: &fs::DirEntry) -> io::Result<bool> {
    Ok(entry.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
}

fn build_directory(name: &str) -> bool {
    ["target", "node_modules", ".next", ".venv", "__pycache__"]
        .iter()
        .any(|directory| name.eq_ignore_ascii_case(directory))
}

fn omitted_directory_in_buf(path: &Relative, probe: &mut PathBuf, name: &OsString) -> Result<bool> {
    if path.parts().next_back().is_some_and(build_directory) {
        return Ok(true);
    }
    probe.push(name);
    probe.push(".git");
    let status = match fs::symlink_metadata(&*probe) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    };
    probe.pop();
    probe.pop();
    status
}

#[derive(Clone, Copy, Default)]
pub(super) struct DirIgnorePresence {
    pub(super) gitignore: bool,
    pub(super) ignore: bool,
}

pub(super) enum Walk {
    Descend,
    Skip,
    Stop,
}

pub(super) trait SearchVisitor {
    fn enter_directory(
        &mut self,
        path: &Relative,
        directory: &Arc<paths::Directory>,
        presence: DirIgnorePresence,
    ) -> Result<()>;

    fn leave_directory(&mut self);

    fn omitted_reparse(&mut self, child: &Relative) -> Result<Walk>;

    fn directory(&mut self, child: &Relative, omitted: bool) -> Result<Walk>;

    fn file(
        &mut self,
        child: Relative,
        name: OsString,
        size: u64,
        directory: &Arc<paths::Directory>,
    ) -> Result<Walk>;
}

pub(super) fn walk_search(
    workspace: &WorkspaceInner,
    path: &Relative,
    pinned: paths::Directory,
    include_excluded: bool,
    check: &impl Fn() -> Result<()>,
    visitor: &mut impl SearchVisitor,
) -> Result<Walk> {
    struct Entry {
        child: Relative,
        name: OsString,
        is_dir: bool,
        is_reparse: bool,
        size: u64,
    }
    let directory = Arc::new(pinned);
    let mut entries = Vec::new();
    let mut presence = DirIgnorePresence::default();
    for entry in fs::read_dir(&directory.path)? {
        check()?;
        let entry = entry?;
        let name = entry.file_name();
        let child = path
            .child(&name)
            .map_err(|_| Error::scope(None, "directory entry name is outside allowed scope"))?;
        if !workspace.allows(&child) {
            continue;
        }
        let metadata = entry.metadata()?;
        let is_reparse = metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0;
        let is_dir = metadata.is_dir();
        if !is_dir
            && !is_reparse
            && let Some(text) = name.to_str()
        {
            if text.eq_ignore_ascii_case(".gitignore") {
                presence.gitignore = true;
            } else if text.eq_ignore_ascii_case(".ignore") {
                presence.ignore = true;
            }
        }
        entries.push(Entry {
            child,
            name,
            is_dir,
            is_reparse,
            size: metadata.len(),
        });
    }
    visitor.enter_directory(path, &directory, presence)?;
    let mut status = Walk::Descend;
    let mut probe = PathBuf::new();
    for entry in entries {
        check()?;
        if entry.is_reparse {
            if matches!(visitor.omitted_reparse(&entry.child)?, Walk::Stop) {
                status = Walk::Stop;
                break;
            }
            continue;
        }
        if entry.is_dir {
            let omitted = if include_excluded {
                false
            } else {
                if probe.as_os_str().is_empty() {
                    probe.push(&directory.path);
                }
                omitted_directory_in_buf(&entry.child, &mut probe, &entry.name)?
            };
            match visitor.directory(&entry.child, omitted)? {
                Walk::Stop => {
                    status = Walk::Stop;
                    break;
                }
                Walk::Skip => continue,
                Walk::Descend => {}
            }
            let Some(component) = entry.child.parts().next_back() else {
                return Err(Error::Denied);
            };
            let child_dir = directory.descend(&workspace.root, component)?;
            if matches!(
                walk_search(
                    workspace,
                    &entry.child,
                    child_dir,
                    include_excluded,
                    check,
                    visitor,
                )?,
                Walk::Stop
            ) {
                status = Walk::Stop;
                break;
            }
            continue;
        }
        if matches!(
            visitor.file(entry.child, entry.name, entry.size, &directory)?,
            Walk::Stop
        ) {
            status = Walk::Stop;
            break;
        }
    }
    visitor.leave_directory();
    Ok(status)
}

pub(super) fn charge_copy(size: u64, path: &str, remaining: &mut u64) -> Result<()> {
    if size > MAX_COPY_FILE {
        return Err(Error::CopyFileLimit {
            path: path.into(),
            limit: MAX_COPY_FILE,
        });
    }
    *remaining = remaining
        .checked_sub(size)
        .ok_or_else(|| Error::CopyBytesLimit {
            path: path.into(),
            limit: MAX_COPY,
        })?;
    Ok(())
}

pub(super) fn search(
    workspace: &WorkspaceInner,
    path: &Relative,
    pattern: &str,
    filenames: bool,
    options: SearchOptions,
    cancel: &CancellationToken,
) -> Result<Value> {
    search::internal(workspace, path, pattern, filenames, options, cancel)
}

#[derive(Default, Clone, Copy)]
pub(super) struct ShellOptions {
    pub(super) timeout: Option<Duration>,
    pub(super) raw_stderr: bool,
}

pub(super) fn shell(
    workspace: &WorkspaceInner,
    path: &Relative,
    invocation: ShellInvocation<'_>,
    options: ShellOptions,
    on_output: Option<optimal_core::tools::ToolOutputSink<'_>>,
    cancel: &CancellationToken,
) -> Result<output::Command> {
    let summary = invocation.summary();
    let unicode = matches!(invocation, ShellInvocation::Cmd { unicode: true, .. });
    let is_powershell = matches!(invocation, ShellInvocation::PowerShell { .. });
    let is_cmd = matches!(invocation, ShellInvocation::Cmd { .. });
    let directory = workspace.root.directory(path)?;
    let cwd = directory.command_path();
    let timeout = options.timeout.unwrap_or(HOST_SHELL_TIMEOUT);
    let output = runner::host_invocation(
        workspace.programs.credential_filter,
        &cwd,
        invocation,
        SubprocessDeadline::new(cancel, timeout),
        output::CAPTURE_LIMIT,
        on_output,
    )?;
    Ok(output::Command::new(
        output,
        unicode,
        is_powershell,
        options.raw_stderr,
        is_cmd,
        path.clone(),
        &summary,
    ))
}

pub(super) fn arguments(args: &[&str]) -> Vec<OsString> {
    args.iter().map(OsString::from).collect()
}
