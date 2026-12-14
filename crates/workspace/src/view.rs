mod git;
mod search;
mod snapshot;

pub(super) use git::git;
pub(super) use search::{DEFAULT_MAX_MATCHES, IgnoreRules, MAX_SEARCH_MATCHES, SearchOptions};
#[cfg(test)]
pub(super) use snapshot::measure_shell_setup;
use snapshot::*;

use super::{
    Error, Result, SubprocessDeadline, WorkspaceInner, check_cancel, files, output,
    paths::{self, Relative},
    runner::{self, Arguments, Sandbox, ShellInvocation},
};
use serde_json::{Value, json};
use std::{
    ffi::{OsStr, OsString},
    fs, io,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

const MAX_ENTRIES: usize = 8192;
pub(super) const MAX_COPY: u64 = 128 * 1024 * 1024;
pub(super) const MAX_COPY_FILE: u64 = 32 * 1024 * 1024;
pub(super) const VIEW_TIMEOUT: Duration = Duration::from_secs(15);
pub(super) const SHELL_TIMEOUT: Duration = Duration::from_secs(45);
pub(super) const PREVIEW_SETUP_TIMEOUT: Duration = Duration::from_secs(120);
pub(super) const HOST_SHELL_TIMEOUT: Duration = Duration::from_secs(240);

pub(super) fn list(
    workspace: &WorkspaceInner,
    path: &Relative,
    include_revisions: bool,
    cancel: &CancellationToken,
) -> Result<Value> {
    let directory = workspace.root.directory(path)?;
    let mut entries = Vec::new();
    let mut truncated = false;
    let mut skipped_reparse_entries = 0;
    let mut bytes = 0;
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
        let item = if entry.file_type()?.is_dir() {
            workspace.root.directory(&child)?;
            let mut item = json!({ "path": child.text(), "kind": "directory" });
            if let Some(status) = copy_status(workspace, &child, &entry.path(), cancel)? {
                item["copy_status"] = json!(status);
            }
            item
        } else {
            match workspace.root.file(&child) {
                Ok(_) => {
                    let mut item = json!({ "path": child.text(), "kind": "file" });
                    if include_revisions
                        && let Some(revision) = files::file_revision(&workspace.root, &child)
                    {
                        item["revision"] = json!(revision);
                    }
                    item
                }
                Err(Error::Denied) => continue,
                Err(error) => return Err(error),
            }
        };
        bytes += item.to_string().len() + 1;
        if bytes > 16 * 1024 || entries.len() == MAX_ENTRIES {
            truncated = true;
            break;
        }
        entries.push(item);
    }
    entries.sort_by(|left, right| left["path"].as_str().cmp(&right["path"].as_str()));
    let mut result =
        json!({ "entries": entries, "truncated": truncated || skipped_reparse_entries > 0 });
    if skipped_reparse_entries > 0 {
        result["skipped_reparse_entries"] = json!(skipped_reparse_entries);
        if !truncated {
            result["truncation_reason"] = json!("reparse_points");
        }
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

pub(super) fn omitted_directory(path: &Relative, absolute: &Path) -> Result<bool> {
    if path.parts().any(build_directory) {
        return Ok(true);
    }
    // Keep nested repositories out of a parent workspace copy. They can be
    // opened as their own workspace or searched by specifying their path.
    match fs::symlink_metadata(absolute.join(".git")) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

pub(super) enum ViewEntry<'a> {
    File(&'a fs::DirEntry),
    Directory,
    OmittedDirectory,
    OmittedReparse,
}

#[derive(Clone, Copy)]
pub(super) enum ReparsePolicy {
    Reject,
    Skip,
}

/// Visit entries in the workspace view. The visitor can decline a directory
/// before its children are enumerated, for example when search ignores it.
pub(super) fn walk(
    workspace: &WorkspaceInner,
    path: &Relative,
    reparses: ReparsePolicy,
    check: &impl Fn() -> Result<()>,
    visit: &mut impl FnMut(&Relative, ViewEntry<'_>) -> Result<bool>,
) -> Result<()> {
    walk_with_exclusions(workspace, path, reparses, false, check, visit)
}

pub(super) fn walk_with_exclusions(
    workspace: &WorkspaceInner,
    path: &Relative,
    reparses: ReparsePolicy,
    include_excluded: bool,
    check: &impl Fn() -> Result<()>,
    visit: &mut impl FnMut(&Relative, ViewEntry<'_>) -> Result<bool>,
) -> Result<()> {
    let directory = workspace.root.directory(path)?;
    for entry in fs::read_dir(&directory.path)? {
        check()?;
        let entry = entry?;
        let child = path
            .child(&entry.file_name())
            .map_err(|_| Error::scope(None, "directory entry name is outside allowed scope"))?;
        if !workspace.allows(&child) {
            continue;
        }
        if is_reparse(&entry)? {
            match reparses {
                ReparsePolicy::Reject => {
                    return Err(Error::ReparseInSnapshot(Some(child.text().to_owned())));
                }
                ReparsePolicy::Skip => {
                    visit(&child, ViewEntry::OmittedReparse)?;
                    continue;
                }
            }
        }
        if entry.file_type()?.is_dir() {
            if !include_excluded && omitted_directory(&child, &entry.path())? {
                visit(&child, ViewEntry::OmittedDirectory)?;
            } else if visit(&child, ViewEntry::Directory)? {
                walk_with_exclusions(workspace, &child, reparses, include_excluded, check, visit)?;
            }
        } else {
            visit(&child, ViewEntry::File(&entry))?;
        }
    }
    Ok(())
}

pub(super) fn charge_entry(entries: &mut usize, path: &Relative) -> Result<()> {
    *entries += 1;
    if *entries > MAX_ENTRIES {
        return Err(Error::TreeLimit {
            path: path.text().into(),
            limit: MAX_ENTRIES,
        });
    }
    Ok(())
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

fn copy_status(
    workspace: &WorkspaceInner,
    path: &Relative,
    absolute: &Path,
    cancel: &CancellationToken,
) -> Result<Option<&'static str>> {
    if omitted_directory(path, absolute)? {
        return Ok(Some("excluded"));
    }
    let mut entries = 0;
    let mut remaining = MAX_COPY;
    let result = walk(
        workspace,
        path,
        ReparsePolicy::Reject,
        &|| check_cancel(cancel),
        &mut |path, entry| {
            match entry {
                ViewEntry::OmittedDirectory => return Ok(false),
                ViewEntry::File(entry) => {
                    charge_copy(entry.metadata()?.len(), path.text(), &mut remaining)?
                }
                ViewEntry::Directory => (),
                ViewEntry::OmittedReparse => unreachable!(),
            }
            charge_entry(&mut entries, path)?;
            Ok(true)
        },
    );
    match result {
        Ok(()) => Ok(None),
        Err(
            Error::TreeLimit { .. } | Error::CopyFileLimit { .. } | Error::CopyBytesLimit { .. },
        ) => Ok(Some("over_limit")),
        Err(Error::Cancelled) => Err(Error::Cancelled),
        Err(_) => Ok(Some("unavailable")),
    }
}

pub(super) fn search(
    workspace: &WorkspaceInner,
    path: &Relative,
    pattern: &str,
    filenames: bool,
    options: SearchOptions,
    cancel: &CancellationToken,
) -> Result<Value> {
    if !options.include_excluded && path.parts().any(build_directory) {
        return Ok(json!({
            "matches": [],
            "truncated": true,
            "copy_status": "excluded",
            "truncation_reason": "path_excluded",
            "scope_note": "This path is inside an excluded build directory. Set include_excluded: true to search it."
        }));
    }
    search::internal(workspace, path, pattern, filenames, options, cancel)
}

#[derive(Default, Clone, Copy)]
pub(super) struct ShellOptions {
    pub(super) timeout: Option<Duration>,
}

pub(super) fn shell(
    workspace: &WorkspaceInner,
    path: &Relative,
    invocation: ShellInvocation<'_>,
    preview: Option<&super::files::Proposal>,
    options: ShellOptions,
    cancel: &CancellationToken,
) -> Result<output::Command> {
    let summary = invocation.summary();
    let unicode = matches!(invocation, ShellInvocation::Cmd { unicode: true, .. });
    if preview.is_none() {
        let directory = workspace.root.directory(path)?;
        let cwd = directory.command_path();
        let timeout = options.timeout.unwrap_or(HOST_SHELL_TIMEOUT);
        let output = runner::host_invocation(
            workspace.programs.credential_filter,
            &cwd,
            invocation,
            SubprocessDeadline::new(cancel, timeout),
            output::CAPTURE_LIMIT,
        )?;
        return Ok(output::Command::new(
            output,
            unicode,
            path.clone(),
            false,
            &summary,
        ));
    }
    command_in_snapshot(
        workspace,
        path,
        invocation,
        preview,
        options,
        SubprocessDeadline::new(cancel, PREVIEW_SETUP_TIMEOUT),
        true,
    )
    .map_err(|error| match error {
        Error::RevisionMismatch => Error::PreviewStale,
        Error::ScopeUnavailable { path, detail } => {
            Error::PreviewIsolationUnavailable { path, detail }
        }
        Error::ReparseInSnapshot(path) => Error::PreviewIsolationUnavailable {
            path,
            detail: "contains a reparse point".into(),
        },
        error => error,
    })
}

#[cfg(test)]
pub(super) fn isolated_shell_until(
    workspace: &WorkspaceInner,
    path: &Relative,
    command: &str,
    preview: Option<&super::files::Proposal>,
    options: ShellOptions,
    deadline: SubprocessDeadline<'_>,
) -> Result<output::Command> {
    command_in_snapshot(
        workspace,
        path,
        ShellInvocation::Cmd {
            command,
            unicode: false,
        },
        preview,
        options,
        deadline,
        true,
    )
}

pub(super) fn inspect_command(
    workspace: &WorkspaceInner,
    path: &Relative,
    invocation: ShellInvocation<'_>,
    options: ShellOptions,
    cancel: &CancellationToken,
) -> Result<output::Command> {
    command_in_snapshot(
        workspace,
        path,
        invocation,
        None,
        options,
        SubprocessDeadline::new(cancel, PREVIEW_SETUP_TIMEOUT),
        false,
    )
}

fn command_in_snapshot(
    workspace: &WorkspaceInner,
    path: &Relative,
    invocation: ShellInvocation<'_>,
    preview: Option<&super::files::Proposal>,
    options: ShellOptions,
    deadline: SubprocessDeadline<'_>,
    writable: bool,
) -> Result<output::Command> {
    let path = snapshot_scope(workspace, path).map_err(|error| match error {
        Error::Denied if preview.is_some() => Error::PreviewPathOutsideCopy,
        error => error,
    })?;
    if let Some(preview) = preview {
        preview.validate_source(&workspace.root)?;
    }
    let mut sandbox = create_sandbox(workspace, deadline)?;
    let mut remaining = MAX_COPY;
    snapshot(
        workspace,
        &path,
        &sandbox,
        deadline,
        &mut remaining,
        !writable,
    )?;
    if let Some(preview) = preview {
        deadline.check(Error::SetupTimeout("applying the workspace preview"))?;
        preview.apply_in_copy(&workspace.root, &sandbox.work)?;
    }
    let mut extra_paths: Vec<PathBuf> = Vec::new();
    for file in &workspace.programs.command_files {
        if let Some(parent) = file.parent()
            && !extra_paths.iter().any(|existing| existing == parent)
        {
            extra_paths.push(parent.to_path_buf());
        }
    }
    sandbox.work = path.join(&sandbox.work);
    deadline.check(Error::SetupTimeout("starting the command"))?;
    let timeout = options.timeout.unwrap_or(SHELL_TIMEOUT);
    let summary = invocation.summary();
    let unicode = matches!(invocation, ShellInvocation::Cmd { unicode: true, .. });
    let path_str = std::env::join_paths(
        extra_paths
            .iter()
            .map(PathBuf::as_path)
            .map(Path::to_path_buf)
            .chain(
                std::env::var_os("PATH")
                    .into_iter()
                    .flat_map(|v| std::env::split_paths(&v).collect::<Vec<_>>()),
            ),
    )
    .ok();
    let (program, argv, staged) = invocation.resolve(&sandbox.work, path_str.as_deref(), None)?;
    let arguments = match (&invocation, &staged) {
        (ShellInvocation::Cmd { unicode, .. }, Some((cmd_path, _))) => {
            Arguments::Cmd(cmd_path, *unicode)
        }
        (ShellInvocation::Cmd { command, unicode }, None) => Arguments::Cmd(command, *unicode),
        (ShellInvocation::PowerShell { .. } | ShellInvocation::Argv { .. }, _) => {
            Arguments::Argv(&argv)
        }
    };
    let output = sandbox.run_until(
        workspace.programs.credential_filter,
        &program,
        arguments,
        &[],
        &extra_paths,
        SubprocessDeadline::new(deadline.cancel, timeout),
        output::CAPTURE_LIMIT,
    )?;
    Ok(output::Command::new(output, unicode, path, true, &summary))
}

pub(super) fn arguments(args: &[&str]) -> Vec<OsString> {
    args.iter().map(OsString::from).collect()
}
