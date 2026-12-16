use super::*;
use std::{collections::BTreeSet, io::Read};

pub(super) fn create_sandbox(
    workspace: &WorkspaceInner,
    deadline: SubprocessDeadline<'_>,
) -> Result<Sandbox> {
    let sandbox = Sandbox::new_until(deadline)?;
    if workspace.root.contains(&fs::canonicalize(&sandbox.work)?) {
        return Err(Error::scope(
            None,
            "temporary sandbox directory is inside the workspace root",
        ));
    }
    Ok(sandbox)
}

#[cfg(test)]
pub(crate) fn measure_shell_setup(
    workspace: &WorkspaceInner,
    path: &Relative,
    cancel: &CancellationToken,
) -> Result<[Duration; 3]> {
    use std::time::Instant;

    let deadline = SubprocessDeadline::new(cancel, PREVIEW_SETUP_TIMEOUT);
    let path = snapshot_scope(workspace, path)?;
    let start = Instant::now();
    let sandbox = create_sandbox(workspace, deadline)?;
    let created = Instant::now();
    let mut remaining = MAX_COPY;
    snapshot(workspace, &path, &sandbox, deadline, &mut remaining, false)?;
    Ok([Duration::ZERO, created - start, created.elapsed()])
}

pub(super) struct SnapshotOptions {
    pub(super) read_only: bool,
    pub(super) reparses: ReparsePolicy,
    pub(super) respect_ignore_rules: bool,
}

pub(super) fn snapshot(
    workspace: &WorkspaceInner,
    path: &Relative,
    sandbox: &Sandbox,
    deadline: SubprocessDeadline<'_>,
    remaining: &mut u64,
    read_only: bool,
) -> Result<BTreeSet<String>> {
    snapshot_with_options(
        workspace,
        path,
        sandbox,
        deadline,
        remaining,
        SnapshotOptions {
            read_only,
            reparses: ReparsePolicy::Reject,
            respect_ignore_rules: false,
        },
    )
}

pub(super) fn snapshot_with_options(
    workspace: &WorkspaceInner,
    path: &Relative,
    sandbox: &Sandbox,
    deadline: SubprocessDeadline<'_>,
    remaining: &mut u64,
    options: SnapshotOptions,
) -> Result<BTreeSet<String>> {
    let check = || deadline.check(Error::SetupTimeout("copying the workspace"));
    check()?;
    fs::create_dir_all(path.join(&sandbox.work))?;
    let mut entries = 0;
    let mut omitted = BTreeSet::new();
    let mut ignore_rules = options
        .respect_ignore_rules
        .then(|| search::IgnoreRules::new(workspace));
    walk(
        workspace,
        path,
        options.reparses,
        &check,
        &mut |path, entry| {
            if matches!(
                entry,
                ViewEntry::OmittedDirectory | ViewEntry::OmittedReparse
            ) {
                omitted.insert(path.text().to_owned());
                return Ok(false);
            }
            if let Some(rules) = ignore_rules.as_mut()
                && matches!(entry, ViewEntry::Directory)
                && rules.ignored(path, true)?
            {
                omitted.insert(path.text().to_owned());
                return Ok(false);
            }
            charge_entry(&mut entries, path)?;
            let destination = path.join(&sandbox.work);
            match entry {
                ViewEntry::Directory => fs::create_dir(destination)?,
                ViewEntry::File(..) => {
                    copy_source(workspace, path, &destination, remaining, &check)?;
                    if options.read_only {
                        let mut permissions = fs::metadata(&destination)?.permissions();
                        permissions.set_readonly(true);
                        fs::set_permissions(&destination, permissions)?;
                    }
                }
                ViewEntry::OmittedDirectory | ViewEntry::OmittedReparse => unreachable!(),
            }
            Ok(true)
        },
    )?;
    Ok(omitted)
}

pub(super) fn snapshot_scope(workspace: &WorkspaceInner, requested: &Relative) -> Result<Relative> {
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

pub(super) fn copy_source(
    workspace: &WorkspaceInner,
    source: &Relative,
    destination: &Path,
    remaining: &mut u64,
    check: &impl Fn() -> Result<()>,
) -> Result<()> {
    copy_source_with_limit(
        workspace,
        source,
        destination,
        MAX_COPY_FILE,
        MAX_COPY,
        remaining,
        check,
    )
}

pub(super) fn copy_source_with_limit(
    workspace: &WorkspaceInner,
    source: &Relative,
    destination: &Path,
    file_limit: u64,
    total_limit: u64,
    remaining: &mut u64,
    check: &impl Fn() -> Result<()>,
) -> Result<()> {
    let path = source.text();
    let (_parent, source) = workspace.root.file(source)?;
    let size = source.metadata()?.len();
    if size > file_limit {
        return Err(Error::CopyFileLimit {
            path: path.into(),
            limit: file_limit,
        });
    }
    *remaining = remaining
        .checked_sub(size)
        .ok_or_else(|| Error::CopyBytesLimit {
            path: path.into(),
            limit: total_limit,
        })?;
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
