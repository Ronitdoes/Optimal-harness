mod audit;
mod search;

use super::{
    AUDIT_STAGE, Error, Result, SubprocessDeadline, WorkspaceInner, check_cancel, output,
    paths::{self, Relative},
    runner::{self, Arguments, Captured, Sandbox},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    env,
    ffi::{OsStr, OsString},
    fs,
    io::{self, Read},
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

const MAX_ENTRIES: usize = 8192;
const MAX_AUDIT_ENTRIES: usize = 262_144;
const MAX_COPY: u64 = 128 * 1024 * 1024;
const MAX_COPY_FILE: u64 = 32 * 1024 * 1024;
const VIEW_TIMEOUT: Duration = Duration::from_secs(15);
const GIT_CAPTURE_LIMIT: usize = 256 * 1024;
const GIT_CONFIG_LIMIT: usize = 256 * 1024;
const SHELL_TIMEOUT: Duration = Duration::from_secs(45);
const PREVIEW_SETUP_TIMEOUT: Duration = Duration::from_secs(120);
const HOST_SHELL_TIMEOUT: Duration = Duration::from_secs(240);
const GIT_ENV: &[(&str, &str)] = &[
    ("GIT_CONFIG_GLOBAL", "NUL"),
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_OPTIONAL_LOCKS", "0"),
    ("GIT_TERMINAL_PROMPT", "0"),
];

pub(super) fn list(
    workspace: &WorkspaceInner,
    path: &Relative,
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
                Ok(_) => json!({ "path": child.text(), "kind": "file" }),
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

fn omitted_directory(path: &Relative, absolute: &Path) -> Result<bool> {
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

enum ViewEntry<'a> {
    File(&'a fs::DirEntry),
    Directory,
    OmittedDirectory,
    OmittedReparse,
}

#[derive(Clone, Copy)]
enum ReparsePolicy {
    Reject,
    Skip,
}

/// Visit entries in the workspace view. The visitor can decline a directory
/// before its children are enumerated, for example when search ignores it.
fn walk(
    workspace: &WorkspaceInner,
    path: &Relative,
    reparses: ReparsePolicy,
    check: &impl Fn() -> Result<()>,
    visit: &mut impl FnMut(&Relative, ViewEntry<'_>) -> Result<bool>,
) -> Result<()> {
    let directory = workspace.root.directory(path)?;
    for entry in fs::read_dir(&directory.path)? {
        check()?;
        let entry = entry?;
        let child = path
            .child(&entry.file_name())
            .map_err(|_| Error::ScopeUnavailable)?;
        if !workspace.allows(&child) {
            continue;
        }
        if is_reparse(&entry)? {
            match reparses {
                ReparsePolicy::Reject => return Err(Error::ReparseInSnapshot),
                ReparsePolicy::Skip => {
                    visit(&child, ViewEntry::OmittedReparse)?;
                    continue;
                }
            }
        }
        if entry.file_type()?.is_dir() {
            if omitted_directory(&child, &entry.path())? {
                visit(&child, ViewEntry::OmittedDirectory)?;
            } else if visit(&child, ViewEntry::Directory)? {
                walk(workspace, &child, reparses, check, visit)?;
            }
        } else {
            visit(&child, ViewEntry::File(&entry))?;
        }
    }
    Ok(())
}

fn charge_entry(entries: &mut usize, path: &Relative) -> Result<()> {
    *entries += 1;
    if *entries > MAX_ENTRIES {
        return Err(Error::TreeLimit {
            path: path.text().into(),
            limit: MAX_ENTRIES,
        });
    }
    Ok(())
}

fn charge_copy(size: u64, path: &str, remaining: &mut u64) -> Result<()> {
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

fn audited_sandbox(
    workspace: &WorkspaceInner,
    writable: bool,
    deadline: SubprocessDeadline<'_>,
) -> Result<Sandbox> {
    audit_source(workspace, deadline).map_err(|error| match error {
        Error::ReparseInSnapshot => Error::ScopeUnavailable,
        error => error,
    })?;
    create_sandbox(workspace, writable, deadline)
}

fn audit_source(workspace: &WorkspaceInner, deadline: SubprocessDeadline<'_>) -> Result<()> {
    // Exclusions affect the snapshot. The package must still be unable to
    // access the original workspace, including excluded directories.
    audit::source(workspace.root.clone(), deadline).map_err(|error| match error {
        Error::AuditLimit { path, limit } => Error::AuditLimit {
            path: workspace
                .scoped(&path)
                .map_or_else(|_| ".".into(), |path| path.text().into()),
            limit,
        },
        Error::Cancelled | Error::SetupTimeout(_) | Error::ReparseInSnapshot => error,
        _ => Error::ScopeUnavailable,
    })
}

fn create_sandbox(
    workspace: &WorkspaceInner,
    writable: bool,
    deadline: SubprocessDeadline<'_>,
) -> Result<Sandbox> {
    let sandbox = Sandbox::new_until(writable, deadline)?;
    if workspace.root.contains(&fs::canonicalize(&sandbox.work)?) {
        return Err(Error::ScopeUnavailable);
    }
    Ok(sandbox)
}

#[cfg(test)]
pub(super) fn measure_shell_setup(
    workspace: &WorkspaceInner,
    path: &Relative,
    cancel: &CancellationToken,
) -> Result<[Duration; 3]> {
    use std::time::Instant;

    let deadline = SubprocessDeadline::new(cancel, PREVIEW_SETUP_TIMEOUT);
    let path = snapshot_scope(workspace, path)?;
    let start = Instant::now();
    audit_source(workspace, deadline)?;
    let audited = Instant::now();
    let sandbox = create_sandbox(workspace, true, deadline)?;
    let created = Instant::now();
    let mut remaining = MAX_COPY;
    snapshot(workspace, &path, &sandbox, deadline, &mut remaining)?;
    Ok([audited - start, created - audited, created.elapsed()])
}

fn snapshot(
    workspace: &WorkspaceInner,
    path: &Relative,
    sandbox: &Sandbox,
    deadline: SubprocessDeadline<'_>,
    remaining: &mut u64,
) -> Result<BTreeSet<String>> {
    let check = || deadline.check(Error::SetupTimeout("copying the workspace"));
    check()?;
    fs::create_dir_all(path.join(&sandbox.work))?;
    let mut entries = 0;
    let mut omitted = BTreeSet::new();
    walk(
        workspace,
        path,
        ReparsePolicy::Reject,
        &check,
        &mut |path, entry| {
            if matches!(entry, ViewEntry::OmittedDirectory) {
                omitted.insert(path.text().to_owned());
                return Ok(false);
            }
            charge_entry(&mut entries, path)?;
            let destination = path.join(&sandbox.work);
            match entry {
                ViewEntry::Directory => fs::create_dir(destination)?,
                ViewEntry::File(_) => {
                    copy_source(workspace, path, &destination, remaining, &check)?
                }
                ViewEntry::OmittedDirectory | ViewEntry::OmittedReparse => unreachable!(),
            }
            Ok(true)
        },
    )?;
    Ok(omitted)
}

fn snapshot_scope(workspace: &WorkspaceInner, requested: &Relative) -> Result<Relative> {
    if requested.text() == "." {
        return Ok(requested.clone());
    }
    let directory = workspace.root.directory(requested)?;
    let actual = fs::canonicalize(&directory.path)?;
    let name = workspace
        .root
        .relative_name(&actual)?
        .ok_or(Error::Denied)?;
    let scope = workspace.scoped(&name)?;

    let mut ancestor = Relative::parse(".")?;
    let root = workspace.root.directory(&ancestor)?;
    for part in scope.parts() {
        ancestor = ancestor.child(OsStr::new(part))?;
        if omitted_directory(&ancestor, &ancestor.join(&root.path))? {
            return Err(Error::Denied);
        }
    }
    Ok(scope)
}

fn copy_source(
    workspace: &WorkspaceInner,
    source: &Relative,
    destination: &Path,
    remaining: &mut u64,
    check: &impl Fn() -> Result<()>,
) -> Result<()> {
    let path = source.text();
    let (_parent, source) = workspace.root.file(source)?;
    paths::audit_acl(&source)?;
    let size = source.metadata()?.len();
    charge_copy(size, path, remaining)?;
    let mut input = (&source).take(size + 1);
    let mut output = fs::File::create_new(destination)?;
    let mut bytes = 0;
    while input.limit() != 0 {
        check()?;
        let copied = io::copy(&mut (&mut input).take(128 * 1024), &mut output)?;
        if copied == 0 {
            break;
        }
        bytes += copied;
    }
    if bytes != size {
        return Err(Error::Conflict);
    }
    Ok(())
}

fn program(source: &Path, destination: &Path) -> Result<PathBuf> {
    let name = source.file_name().ok_or(Error::ProgramUnavailable)?;
    let target = destination.join(name);
    let mut input = fs::File::open(source)?;
    let too_large = || Error::CopyFileLimit {
        path: name.to_string_lossy().into_owned(),
        limit: MAX_COPY_FILE,
    };
    if input.metadata()?.len() > MAX_COPY_FILE {
        return Err(too_large());
    }
    let mut output = fs::File::create_new(&target)?;
    if io::copy(&mut (&mut input).take(MAX_COPY_FILE + 1), &mut output)? > MAX_COPY_FILE {
        return Err(too_large());
    }
    Ok(target)
}

pub(super) fn search(
    workspace: &WorkspaceInner,
    path: &Relative,
    pattern: &str,
    filenames: bool,
    cancel: &CancellationToken,
) -> Result<Value> {
    if path.parts().any(build_directory) {
        return Ok(json!({
            "matches": [], "truncated": true, "copy_status": "excluded",
            "truncation_reason": "path_excluded"
        }));
    }
    // A scoped read does not need a subprocess or an ACL audit of unrelated
    // directories. The built-in walker opens each match through the workspace.
    if filenames || path.text() != "." {
        return search::internal(workspace, path, pattern, filenames, cancel);
    }
    match search_with_ripgrep(workspace, pattern, cancel) {
        Err(
            Error::ProgramUnavailable
            | Error::ReparseInSnapshot
            | Error::AuditLimit { .. }
            | Error::TreeLimit { .. }
            | Error::CopyFileLimit { .. }
            | Error::CopyBytesLimit { .. },
        ) => search::internal(workspace, path, pattern, false, cancel),
        // If the source audit stalled, another synchronous traversal of the
        // same tree cannot provide a bounded fallback.
        Err(Error::SetupTimeout(stage)) if stage != AUDIT_STAGE => {
            search::internal(workspace, path, pattern, false, cancel)
        }
        result => result,
    }
}

fn search_with_ripgrep(
    workspace: &WorkspaceInner,
    pattern: &str,
    cancel: &CancellationToken,
) -> Result<Value> {
    let rg = workspace
        .programs
        .ripgrep
        .as_ref()
        .ok_or(Error::ProgramUnavailable)?;
    let deadline = SubprocessDeadline::new(cancel, SHELL_TIMEOUT);
    audit_source(workspace, deadline)?;
    let sandbox = create_sandbox(workspace, false, deadline)?;
    let rg = match program(rg, &sandbox.bin) {
        Err(Error::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
            return Err(Error::ProgramUnavailable);
        }
        result => result?,
    };
    let mut remaining = MAX_COPY;
    snapshot(
        workspace,
        &Relative::parse(".")?,
        &sandbox,
        deadline,
        &mut remaining,
    )?;
    let args = arguments(&[
        "--no-config",
        "--color=never",
        "--hidden",
        "--no-require-git",
        "--no-ignore-global",
        "--path-separator=/",
        "--line-number",
        "--with-filename",
        "--max-columns=600",
        "--regexp",
        pattern,
        "--",
        ".",
    ]);
    let output = sandbox.run(
        &rg,
        Arguments::Argv(&args),
        &[],
        cancel,
        VIEW_TIMEOUT,
        runner::OUTPUT_LIMIT,
    )?;
    if !output.truncated && !matches!(output.code, Some(0 | 1)) {
        return Err(Error::ProgramUnavailable);
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let text = if output.truncated {
        text.rsplit_once('\n').map_or("", |(lines, _)| lines)
    } else {
        &text
    };
    Ok(json!({ "matches": text.lines().collect::<Vec<_>>(), "truncated": output.truncated }))
}

#[derive(Default, Clone, Copy)]
pub(super) struct ShellOptions {
    pub(super) unicode_output: bool,
}

pub(super) fn shell(
    workspace: &WorkspaceInner,
    path: &Relative,
    command: &str,
    preview: Option<&super::files::Proposal>,
    options: ShellOptions,
    cancel: &CancellationToken,
) -> Result<output::Command> {
    if preview.is_none() {
        let directory = workspace.root.directory(path)?;
        let cwd = directory.command_path();
        let output = runner::host_command(
            &cwd,
            command,
            options.unicode_output,
            SubprocessDeadline::new(cancel, HOST_SHELL_TIMEOUT),
            output::CAPTURE_LIMIT,
        )?;
        return Ok(output::Command::new(
            output,
            options.unicode_output,
            path.clone(),
            false,
        ));
    }
    isolated_shell_until(
        workspace,
        path,
        command,
        preview,
        options,
        SubprocessDeadline::new(cancel, PREVIEW_SETUP_TIMEOUT),
    )
    .map_err(|error| match error {
        Error::RevisionMismatch => Error::PreviewStale,
        Error::ScopeUnavailable | Error::ReparseInSnapshot => Error::PreviewIsolationUnavailable,
        error => error,
    })
}

pub(super) fn isolated_shell_until(
    workspace: &WorkspaceInner,
    path: &Relative,
    command: &str,
    preview: Option<&super::files::Proposal>,
    options: ShellOptions,
    deadline: SubprocessDeadline<'_>,
) -> Result<output::Command> {
    command_in_snapshot(workspace, path, command, preview, options, deadline, true)
}

pub(super) fn inspect_command(
    workspace: &WorkspaceInner,
    path: &Relative,
    command: &str,
    options: ShellOptions,
    cancel: &CancellationToken,
) -> Result<output::Command> {
    command_in_snapshot(workspace, path, command, None, options,
        SubprocessDeadline::new(cancel, PREVIEW_SETUP_TIMEOUT), false)
}

fn command_in_snapshot(
    workspace: &WorkspaceInner,
    path: &Relative,
    command: &str,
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
    let mut sandbox = audited_sandbox(workspace, writable, deadline)?;
    let mut remaining = MAX_COPY;
    snapshot(workspace, &path, &sandbox, deadline, &mut remaining)?;
    if let Some(preview) = preview {
        deadline.check(Error::SetupTimeout("applying the workspace preview"))?;
        preview.apply_in_copy(&workspace.root, &sandbox.work)?;
    }
    if workspace.programs.command_files.len() > 32 {
        return Err(Error::RuntimeFileLimit { limit: 32 });
    }
    for file in &workspace.programs.command_files {
        deadline.check(Error::SetupTimeout("copying command tools"))?;
        program(file, &sandbox.bin)?;
    }
    sandbox.work = path.join(&sandbox.work);
    deadline.check(Error::SetupTimeout("starting the command"))?;
    let output = sandbox.run_until(
        &runner::system32()?.join("cmd.exe"),
        Arguments::Cmd(command, options.unicode_output),
        &[],
        SubprocessDeadline::new(deadline.cancel, SHELL_TIMEOUT),
        output::CAPTURE_LIMIT,
    )?;
    Ok(output::Command::new(
        output,
        options.unicode_output,
        path,
        true,
    ))
}

struct PreparedGit {
    sandbox: Sandbox,
    program: PathBuf,
    config: Vec<OsString>,
    excludes: Vec<String>,
    omitted: BTreeSet<String>,
    has_head: bool,
}

fn prepare_git(
    workspace: &WorkspaceInner,
    path: &Relative,
    file: Option<&Relative>,
    cancel: &CancellationToken,
) -> Result<PreparedGit> {
    let binary = workspace
        .programs
        .git
        .as_ref()
        .ok_or(Error::ProgramUnavailable)?;
    let deadline = SubprocessDeadline::new(cancel, SHELL_TIMEOUT);
    let sandbox = audited_sandbox(workspace, false, deadline)?;
    let git = program(binary, &sandbox.bin)?;
    let installed = binary.parent().ok_or(Error::ProgramUnavailable)?;
    // The standard Git for Windows native binary uses these adjacent libraries.
    for library in [
        "libiconv-2.dll",
        "libintl-8.dll",
        "libpcre2-8-0.dll",
        "libwinpthread-1.dll",
        "zlib1.dll",
    ] {
        let source = installed.join(library);
        if source.is_file() {
            program(&source, &sandbox.bin)?;
        }
    }
    let mut remaining = MAX_COPY;
    let omitted = if let Some(file) = file {
        let destination = file.join(&sandbox.work);
        fs::create_dir_all(destination.parent().ok_or(Error::Invalid)?)?;
        let check = || deadline.check(Error::SetupTimeout("copying the workspace"));
        match copy_source(workspace, file, &destination, &mut remaining, &check) {
            Ok(()) => (),
            Err(Error::Io(error)) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
        BTreeSet::new()
    } else {
        snapshot(workspace, path, &sandbox, deadline, &mut remaining)?
    };
    let target = file.unwrap_or(path);
    copy_git_ancestors(workspace, target, &sandbox.work, deadline, &mut remaining)?;
    let has_head = git_metadata(workspace, &sandbox.work, cancel, &mut remaining)?;
    let config_copy = sandbox.bin.join("source.config");
    let mut view = Git {
        sandbox: &sandbox,
        program: &git,
        cancel,
        config: Vec::new(),
    };
    for source in installed_git_configs(installed) {
        deadline.check(Error::SetupTimeout("reading Git configuration"))?;
        if copy_installed_git_config(workspace, &source, &config_copy)? {
            let config = view.scoped_config(&config_copy);
            fs::remove_file(&config_copy)?;
            view.config.extend(config?);
        }
    }
    if copy_optional(
        workspace,
        &Relative::parse(".git/config")?,
        &config_copy,
        cancel,
        &mut remaining,
    )? {
        let config = view.scoped_config(&config_copy);
        fs::remove_file(&config_copy)?;
        view.config.extend(config?);
    }
    let mut excluded = omitted.clone();
    let index = view.inspect(&["ls-files", "--stage", "-z"], target)?;
    exclude(workspace, &index.stdout, file, &mut excluded)?;
    if has_head {
        let head = view.inspect(&["ls-tree", "--full-tree", "-r", "-z", "HEAD"], target)?;
        exclude(workspace, &head.stdout, file, &mut excluded)?;
    }
    let excludes: Vec<_> = excluded
        .into_iter()
        .map(|path| format!(":(top,exclude,literal){path}"))
        .collect();
    let config = view.config;
    Ok(PreparedGit {
        sandbox,
        program: git,
        config,
        excludes,
        omitted,
        has_head,
    })
}

fn installed_git_configs(bin: &Path) -> Vec<PathBuf> {
    let mut configs = Vec::new();
    if let Some(mingw) = bin.parent()
        && ["mingw64", "mingw32", "clangarm64"].iter().any(|name| {
            mingw.file_name().is_some_and(|part| part.eq_ignore_ascii_case(name))
        })
        && let Some(installation) = mingw.parent()
    {
        configs.push(installation.join("etc/gitconfig"));
    }
    let home = env::var_os("HOME").filter(|value| !value.is_empty())
        .or_else(|| env::var_os("USERPROFILE")).map(PathBuf::from);
    let xdg = env::var_os("XDG_CONFIG_HOME").map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| home.as_ref().map(|home| home.join(".config")));
    configs.extend(xdg.map(|root| root.join("git/config")));
    configs.extend(home.map(|home| home.join(".gitconfig")));
    configs
}

fn copy_installed_git_config(
    workspace: &WorkspaceInner,
    source: &Path,
    destination: &Path,
) -> Result<bool> {
    if !source.is_absolute() {
        return Ok(false);
    }
    let source = match fs::canonicalize(source) {
        Ok(source) => source,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    if workspace.root.contains(&source) || !source.is_file() {
        return Ok(false);
    }
    let mut config = Vec::new();
    fs::File::open(source)?
        .take(GIT_CONFIG_LIMIT as u64 + 1)
        .read_to_end(&mut config)?;
    if config.len() > GIT_CONFIG_LIMIT {
        return Err(Error::Git);
    }
    fs::write(destination, config)?;
    Ok(true)
}

fn captured_patch(output: &Captured) -> String {
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    if output.truncated
        && let Some(last) = crate::presentation::diff::file_patches(&text).last()
    {
        // A following file header proves the preceding patch ended before the cap.
        text.truncate(text.len() - last.len());
    }
    text
}

pub(super) fn git(
    workspace: &WorkspaceInner,
    path: &Relative,
    diff: bool,
    file: Option<&Relative>,
    cancel: &CancellationToken,
) -> Result<Value> {
    if file.is_some_and(|file| file.text() == ".") {
        return Err(Error::Invalid);
    }
    if let Some(file) = file {
        let mut parent = file.text();
        while let Some((directory, _)) = parent.rsplit_once('/') {
            match snapshot_scope(workspace, &Relative::parse(directory)?) {
                Ok(_) => break,
                Err(Error::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                    parent = directory;
                }
                Err(error) => return Err(error),
            }
        }
    }
    let path = snapshot_scope(workspace, path)?;
    let prepared = prepare_git(workspace, &path, file, cancel)?;
    let target = file.unwrap_or(&path);
    let view = Git {
        sandbox: &prepared.sandbox,
        program: &prepared.program,
        cancel,
        config: prepared.config,
    };
    let status = view.scoped(
        &[
            "status",
            "--porcelain=v1",
            "--untracked-files=all",
            "--no-renames",
            "--ignore-submodules=all",
        ],
        target,
        &prepared.excludes,
    )?;
    let porcelain = String::from_utf8_lossy(&status.stdout);
    let porcelain = if status.truncated {
        porcelain.rsplit_once('\n').map_or("", |(lines, _)| &porcelain[..lines.len() + 1])
    } else {
        &porcelain
    };
    let mut result = json!({
        "porcelain": porcelain,
        "truncated": status.truncated,
        "excluded_directories": prepared.omitted,
    });
    let mut capture = json!({
        "limit_bytes": GIT_CAPTURE_LIMIT,
        "status_truncated": status.truncated,
        "staged_truncated": false,
        "unstaged_truncated": false,
        "file": file.map(Relative::text),
    });
    if diff {
        let flags = [
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--ignore-submodules=all",
            "--color=never",
        ];
        let unstaged = view.scoped(&flags, target, &prepared.excludes)?;
        let mut flags = flags.to_vec();
        flags.push("--cached");
        let staged = view.scoped(&flags, target, &prepared.excludes)?;
        result["staged"] = captured_patch(&staged).into();
        result["unstaged"] = captured_patch(&unstaged).into();
        capture["staged_truncated"] = staged.truncated.into();
        capture["unstaged_truncated"] = unstaged.truncated.into();
        result["truncated"] = json!(status.truncated || staged.truncated || unstaged.truncated);
    }
    if result["truncated"] == true {
        result["git_capture"] = capture;
    }
    Ok(result)
}

pub(super) fn has_git_repo(workspace: &WorkspaceInner) -> bool {
    workspace.programs.git.is_some()
        && Relative::parse(".git")
            .ok()
            .is_some_and(|git_dir| workspace.root.directory(&git_dir).is_ok())
}

pub(super) fn git_dirty_paths(
    workspace: &WorkspaceInner,
    cancel: &CancellationToken,
) -> Result<BTreeSet<String>> {
    let root = Relative::parse(".")?;
    let prepared = prepare_git(workspace, &root, None, cancel)?;
    let view = Git {
        sandbox: &prepared.sandbox,
        program: &prepared.program,
        cancel,
        config: prepared.config,
    };
    parse_porcelain_z(&view, &prepared.excludes)
}

pub(super) fn git_post_shell_snapshot(
    workspace: &WorkspaceInner,
    already_tracked: &BTreeSet<String>,
    cancel: &CancellationToken,
) -> Result<std::collections::BTreeMap<String, Option<Vec<u8>>>> {
    let root = Relative::parse(".")?;
    let prepared = prepare_git(workspace, &root, None, cancel)?;
    let view = Git {
        sandbox: &prepared.sandbox,
        program: &prepared.program,
        cancel,
        config: prepared.config,
    };
    let dirty = parse_porcelain_z(&view, &prepared.excludes)?;
    let mut baselines = std::collections::BTreeMap::new();
    for path in dirty {
        if already_tracked.contains(&path) {
            continue;
        }
        let baseline = if prepared.has_head {
            view.blob(&format!("HEAD:{path}"))?
        } else {
            None
        };
        baselines.insert(path, baseline);
    }
    Ok(baselines)
}

fn parse_porcelain_z(
    view: &Git<'_>,
    excludes: &[String],
) -> Result<BTreeSet<String>> {
    let mut command = arguments(&[
        "status",
        "--porcelain=v1",
        "-z",
        "--untracked-files=all",
        "--no-renames",
        "--ignore-submodules=all",
    ]);
    command.push("--".into());
    command.extend(excludes.iter().map(OsString::from));
    let output = view.run(&command, 1024 * 1024)?;
    let mut paths = BTreeSet::new();
    for record in output
        .stdout
        .split(|&byte| byte == 0)
        .filter(|record| !record.is_empty())
    {
        let Ok(text) = std::str::from_utf8(record) else {
            continue;
        };
        let Some(path) = text.get(3..) else {
            continue;
        };
        if let Ok(rel) = Relative::parse(path)
            && !rel.text().is_empty()
            && rel.text() != "."
        {
            paths.insert(rel.text().to_owned());
        }
    }
    Ok(paths)
}

fn copy_git_ancestors(
    workspace: &WorkspaceInner,
    scope: &Relative,
    work: &Path,
    deadline: SubprocessDeadline<'_>,
    remaining: &mut u64,
) -> Result<()> {
    let mut ancestor = Relative::parse(".")?;
    let check = || deadline.check(Error::SetupTimeout("copying the workspace"));
    for part in scope.parts() {
        for name in [".gitignore", ".gitattributes"] {
            check()?;
            let source = ancestor.child(OsStr::new(name))?;
            if workspace.allows(&source) {
                match copy_source(workspace, &source, &source.join(work), remaining, &check) {
                    Ok(()) => (),
                    Err(Error::Io(error)) if error.kind() == io::ErrorKind::NotFound => (),
                    Err(error) => return Err(error),
                }
            }
        }
        ancestor = ancestor.child(OsStr::new(part))?;
    }
    Ok(())
}

struct Git<'a> {
    sandbox: &'a Sandbox,
    program: &'a Path,
    cancel: &'a CancellationToken,
    config: Vec<OsString>,
}

impl Git<'_> {
    fn scoped_config(&self, source: &Path) -> Result<Vec<OsString>> {
        let mut command = arguments(&["config", "--file"]);
        command.push(source.into());
        command.extend(arguments(&[
            "--no-includes",
            "--null",
            "--get-regexp",
            r"^core\.(autocrlf|eol|ignorecase)$",
        ]));
        let output = self.sandbox.run(
            self.program,
            Arguments::Argv(&command),
            GIT_ENV,
            self.cancel,
            VIEW_TIMEOUT,
            4096,
        )?;
        if output.truncated || !matches!(output.code, Some(0 | 1)) {
            return Err(Error::Git);
        }
        let raw = std::str::from_utf8(&output.stdout).map_err(|_| Error::Git)?;
        let mut config = Vec::new();
        for record in raw.split_terminator('\0') {
            let (key, value) = record.split_once('\n').unwrap_or((record, "true"));
            let value = value.to_ascii_lowercase();
            let valid = match key {
                "core.autocrlf" => value == "input" || git_boolean(&value),
                "core.ignorecase" => git_boolean(&value),
                "core.eol" => matches!(value.as_str(), "crlf" | "lf" | "native"),
                _ => false,
            };
            if !valid {
                return Err(Error::Git);
            }
            config.extend(["-c".into(), format!("{key}={value}").into()]);
        }
        Ok(config)
    }

    fn run(&self, args: &[OsString], limit: usize) -> Result<Captured> {
        let mut command = arguments(&[
            "--no-pager",
            "--no-replace-objects",
            "--git-dir=.git",
            "--work-tree=.",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.quotePath=true",
            "-c",
            "core.filemode=false",
        ]);
        command.extend_from_slice(&self.config);
        command.extend_from_slice(args);
        let output = self.sandbox.run(
            self.program,
            Arguments::Argv(&command),
            GIT_ENV,
            self.cancel,
            VIEW_TIMEOUT,
            limit,
        )?;
        if output.truncated || output.code == Some(0) {
            Ok(output)
        } else {
            // Git's stderr can include repository metadata or paths outside the grant.
            Err(Error::Git)
        }
    }

    fn inspect(&self, args: &[&str], path: &Relative) -> Result<Captured> {
        const LIMIT: usize = 1024 * 1024;
        let mut command = arguments(&["--literal-pathspecs"]);
        command.extend(arguments(args));
        if path.text() != "." {
            command.extend(arguments(&["--", path.text()]));
        }
        let output = self.run(&command, LIMIT)?;
        if output.truncated {
            Err(Error::OutputLimit {
                operation: "Git path inspection",
                limit: LIMIT,
            })
        } else {
            Ok(output)
        }
    }

    fn scoped(&self, args: &[&str], path: &Relative, excludes: &[String]) -> Result<Captured> {
        let mut command = arguments(args);
        command.push("--".into());
        if path.text() != "." {
            command.push(format!(":(top,literal){}", path.text()).into());
        }
        command.extend(excludes.iter().map(OsString::from));
        self.run(&command, GIT_CAPTURE_LIMIT)
    }

    fn blob(&self, spec: &str) -> Result<Option<Vec<u8>>> {
        let mut command = arguments(&[
            "--no-pager",
            "--no-replace-objects",
            "--git-dir=.git",
            "--work-tree=.",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.quotePath=true",
            "-c",
            "core.filemode=false",
        ]);
        command.extend_from_slice(&self.config);
        command.extend([OsString::from("cat-file"), OsString::from("-p"), OsString::from(spec)]);
        let output = self.sandbox.run(
            self.program,
            Arguments::Argv(&command),
            GIT_ENV,
            self.cancel,
            VIEW_TIMEOUT,
            super::paths::MAX_FILE,
        )?;
        if output.truncated {
            return Err(Error::OutputLimit {
                operation: "Git object inspection",
                limit: super::paths::MAX_FILE,
            });
        }
        if output.code == Some(0) {
            Ok(Some(output.stdout))
        } else {
            Ok(None)
        }
    }
}

fn git_boolean(value: &str) -> bool {
    matches!(
        value,
        "true" | "false" | "yes" | "no" | "on" | "off" | "0" | "1" | ""
    )
}

fn exclude(
    workspace: &WorkspaceInner,
    records: &[u8],
    file: Option<&Relative>,
    excluded: &mut BTreeSet<String>,
) -> Result<()> {
    for record in records
        .split(|&byte| byte == 0)
        .filter(|record| !record.is_empty())
    {
        let record = std::str::from_utf8(record).map_err(|_| Error::ScopeUnavailable)?;
        let (metadata, path) = record.split_once('\t').ok_or(Error::Git)?;
        let scoped = file.is_none_or(|file| file.text() == path)
            && Relative::parse(path).is_ok_and(|path| workspace.allows(&path));
        if !scoped || !(metadata.starts_with("100644 ") || metadata.starts_with("100755 ")) {
            excluded.insert(path.to_owned());
        }
    }
    Ok(())
}

fn git_metadata(
    workspace: &WorkspaceInner,
    work: &Path,
    cancel: &CancellationToken,
    remaining: &mut u64,
) -> Result<bool> {
    let dot_git = work.join(".git");
    fs::create_dir(&dot_git)?;
    fs::create_dir(dot_git.join("objects"))?;
    fs::create_dir(dot_git.join("info"))?;
    fs::create_dir_all(dot_git.join("refs/heads"))?;
    let source = |name: &str| Relative::parse(&format!(".git/{name}"));
    for file in ["info/exclude", "info/attributes"] {
        copy_optional(
            workspace,
            &source(file)?,
            &dot_git.join(file),
            cancel,
            remaining,
        )?;
    }
    let head_path = source("HEAD")?;
    copy_source(
        workspace,
        &head_path,
        &dot_git.join("HEAD"),
        remaining,
        &|| check_cancel(cancel),
    )?;
    let head = fs::read(dot_git.join("HEAD"))?;
    let head = std::str::from_utf8(&head)
        .map_err(|_| Error::Git)?
        .trim_end_matches(['\r', '\n']);
    let mut has_head = oid(head, 40);
    if let Some(reference) = head
        .strip_prefix("ref: ")
        .filter(|name| name.starts_with("refs/heads/"))
    {
        let relative = Relative::parse(reference)?;
        let destination = relative.join(&dot_git);
        fs::create_dir_all(destination.parent().ok_or(Error::Git)?)?;
        has_head = copy_optional(
            workspace,
            &source(reference)?,
            &destination,
            cancel,
            remaining,
        )?;
        if copy_optional(
            workspace,
            &source("packed-refs")?,
            &dot_git.join("packed-refs"),
            cancel,
            remaining,
        )? {
            let packed = fs::read_to_string(dot_git.join("packed-refs"))?;
            has_head |= packed.lines().any(|line| {
                line.split_once(' ')
                    .is_some_and(|(object, name)| oid(object, 40) && name == reference)
            });
        }
    } else if !has_head {
        return Err(Error::Git);
    }
    copy_optional(
        workspace,
        &source("index")?,
        &dot_git.join("index"),
        cancel,
        remaining,
    )?;
    let objects = workspace.root.directory(&source("objects")?)?;
    for entry in fs::read_dir(&objects.path)? {
        check_cancel(cancel)?;
        let entry = entry?;
        let name = entry.file_name().into_string().map_err(|_| Error::Git)?;
        if name != "pack" && !oid(&name, 2) {
            continue;
        }
        let prefix = format!("objects/{name}");
        let directory = workspace.root.directory(&source(&prefix)?)?;
        fs::create_dir(dot_git.join(&prefix))?;
        for child in fs::read_dir(&directory.path)? {
            check_cancel(cancel)?;
            let child = child?.file_name().into_string().map_err(|_| Error::Git)?;
            let keep = if name == "pack" {
                child
                    .strip_prefix("pack-")
                    .and_then(|file| file.split_once('.'))
                    .is_some_and(|(hash, ext)| oid(hash, 40) && matches!(ext, "idx" | "pack"))
            } else {
                oid(&child, 38)
            };
            if keep {
                let file = format!("{prefix}/{child}");
                copy_source(
                    workspace,
                    &source(&file)?,
                    &dot_git.join(&file),
                    remaining,
                    &|| check_cancel(cancel),
                )?;
            }
        }
    }
    Ok(has_head)
}

fn copy_optional(
    workspace: &WorkspaceInner,
    source: &Relative,
    destination: &Path,
    cancel: &CancellationToken,
    remaining: &mut u64,
) -> Result<bool> {
    match copy_source(workspace, source, destination, remaining, &|| {
        check_cancel(cancel)
    }) {
        Ok(()) => Ok(true),
        Err(Error::Io(error)) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn oid(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn arguments(args: &[&str]) -> Vec<OsString> {
    args.iter().map(OsString::from).collect()
}
