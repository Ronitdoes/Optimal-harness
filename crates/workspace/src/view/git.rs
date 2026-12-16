use super::{snapshot::*, *};
use crate::runner::Captured;
use std::{collections::BTreeSet, env, io::Read, os::windows::fs::MetadataExt};

const GIT_CAPTURE_LIMIT: usize = 256 * 1024;
const GIT_CONFIG_LIMIT: usize = 256 * 1024;
const MAX_GIT_METADATA_BYTES: u64 = 512 * 1024 * 1024;
const MAX_GIT_METADATA_FILE: u64 = 512 * 1024 * 1024;
const GIT_ENV: &[(&str, &str)] = &[
    ("GIT_CONFIG_GLOBAL", "NUL"),
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_OPTIONAL_LOCKS", "0"),
    ("GIT_TERMINAL_PROMPT", "0"),
];

struct PreparedGit {
    sandbox: Sandbox,
    program: PathBuf,
    config: Vec<OsString>,
    excludes: Vec<String>,
    omitted: BTreeSet<String>,
}

fn prepare_git(
    workspace: &WorkspaceInner,
    path: &Relative,
    file: Option<&Relative>,
    cancel: &CancellationToken,
) -> Result<PreparedGit> {
    let git = workspace
        .programs
        .git
        .as_ref()
        .ok_or(Error::ProgramUnavailable)?
        .clone();
    let deadline = SubprocessDeadline::new(cancel, SHELL_TIMEOUT);
    let sandbox = create_sandbox(workspace, deadline)?;
    let installed = git.parent().ok_or(Error::ProgramUnavailable)?;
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
        snapshot_with_options(
            workspace,
            path,
            &sandbox,
            deadline,
            &mut remaining,
            SnapshotOptions {
                read_only: false,
                reparses: ReparsePolicy::Skip,
                respect_ignore_rules: true,
            },
        )?
    };
    let target = file.unwrap_or(path);
    copy_git_ancestors(workspace, target, &sandbox.work, deadline, &mut remaining)?;
    let mut git_remaining = MAX_GIT_METADATA_BYTES;
    let has_head = git_metadata(workspace, &sandbox.work, deadline, &mut git_remaining)?;
    let config_copy = sandbox.temp.join("source.config");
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
        deadline,
        &mut git_remaining,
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
    })
}

fn installed_git_configs(bin: &Path) -> Vec<PathBuf> {
    let mut configs = Vec::new();
    if let Some(mingw) = bin.parent()
        && ["mingw64", "mingw32", "clangarm64"].iter().any(|name| {
            mingw
                .file_name()
                .is_some_and(|part| part.eq_ignore_ascii_case(name))
        })
        && let Some(installation) = mingw.parent()
    {
        configs.push(installation.join("etc/gitconfig"));
    }
    let home = env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    let xdg = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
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
        && let Some(last) = optimal_core::presentation::diff::file_patches(&text).last()
    {
        // A following file header proves the preceding patch ended before the cap.
        text.truncate(text.len() - last.len());
    }
    text
}

pub(crate) fn git(
    workspace: &WorkspaceInner,
    path: &Relative,
    diff: bool,
    file: Option<&Relative>,
    cancel: &CancellationToken,
) -> Result<Value> {
    if file.is_some_and(|file| file.text() == ".") {
        return Err(Error::Invalid);
    }
    if let Some(native) = super::git_native::try_git(workspace, path, diff, file, cancel)? {
        return Ok(native);
    }
    let program = workspace
        .programs
        .git
        .as_ref()
        .ok_or(Error::ProgramUnavailable)?
        .clone();
    let root_dir = workspace.root.directory(&Relative::parse(".")?)?;
    let work = root_dir.command_path();
    let _scope_guard = if path.text() != "." {
        Some(workspace.root.directory(path)?)
    } else {
        None
    };
    let target = file.unwrap_or(path);
    let excludes: Vec<String> = workspace
        .protected
        .iter()
        .map(|p| format!(":(top,exclude,literal){}", p.text()))
        .collect();
    let deadline = SubprocessDeadline::new(cancel, VIEW_TIMEOUT);
    let run_git = |args: &[&str]| -> Result<Captured> {
        let _timer = optimal_core::perf::GIT_NS.timer();
        let mut command = arguments(&[
            "--no-pager",
            "--no-replace-objects",
            "--git-dir=.git",
            "--work-tree=.",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.untrackedCache=true",
            "-c",
            "core.quotePath=true",
            "-c",
            "core.filemode=false",
            "-c",
            "safe.directory=*",
        ]);
        command.extend(arguments(args));
        command.push("--".into());
        if target.text() != "." {
            command.push(format!(":(top,literal){}", target.text()).into());
        }
        command.extend(excludes.iter().map(OsString::from));
        let output = runner::host_argv_with_env(
            &work,
            &program,
            &command,
            GIT_ENV,
            deadline,
            GIT_CAPTURE_LIMIT,
        )?;
        if output.truncated || output.code == Some(0) {
            Ok(output)
        } else {
            Err(Error::Git)
        }
    };
    let status = || {
        run_git(&[
            "status",
            "--porcelain=v1",
            "--untracked-files=all",
            "--no-renames",
            "--ignore-submodules=all",
        ])
    };

    let flags = [
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-renames",
        "--ignore-submodules=all",
        "--color=never",
    ];
    // All commands disable optional locks. Join before releasing the pinned root
    // even if a sibling fails. Prefer the status error, then the diff errors.
    let (status, patches) = if diff {
        std::thread::scope(|scope| {
            let mut cached = flags.to_vec();
            cached.push("--cached");
            let pending_status = std::thread::Builder::new().spawn_scoped(scope, &status);
            let pending_diff = std::thread::Builder::new().spawn_scoped(scope, || run_git(&flags));
            let staged = run_git(&cached);
            let unstaged = pending_diff.map_or_else(
                |_| run_git(&flags),
                |worker| worker.join().unwrap_or(Err(Error::Git)),
            );
            let status = pending_status.map_or_else(
                |_| status(),
                |worker| worker.join().unwrap_or(Err(Error::Git)),
            );
            (status, Some((unstaged, staged)))
        })
    } else {
        (status(), None)
    };
    let status = status?;
    let mut directories = std::collections::HashMap::<PathBuf, bool>::new();
    let _filter = optimal_core::perf::GIT_FILTER_NS.timer();
    let porcelain_raw = String::from_utf8_lossy(&status.stdout);
    let porcelain_raw = if status.truncated {
        porcelain_raw
            .rsplit_once('\n')
            .map_or("", |(lines, _)| &porcelain_raw[..lines.len() + 1])
    } else {
        &porcelain_raw
    };
    let porcelain: String = porcelain_raw
        .split_inclusive('\n')
        .filter(|line| {
            let trimmed = line.trim_end_matches(['\r', '\n']);
            let path_part = trimmed.get(3..).unwrap_or("").trim_matches('"');
            let path_part = path_part.trim_end_matches('/');
            let Ok(rel) = Relative::parse(path_part) else {
                return false;
            };
            if !workspace.allows(&rel) {
                return false;
            }
            let mut cur = work.clone();
            for part in rel.parts() {
                cur.push(part);
                if let Some(allowed) = directories.get(&cur) {
                    if !*allowed {
                        return false;
                    }
                    continue;
                }
                if let Ok(meta) = fs::symlink_metadata(&cur) {
                    let allowed = meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
                        && (!meta.is_dir() || !cur.join(".git").exists());
                    if meta.is_dir() {
                        directories.insert(cur.clone(), allowed);
                    }
                    if !allowed {
                        return false;
                    }
                }
            }
            true
        })
        .collect();
    drop(_filter);
    let mut result = json!({
        "porcelain": porcelain,
        "truncated": status.truncated,
        "excluded_directories": Vec::<String>::new(),
    });
    let mut capture = json!({
        "limit_bytes": GIT_CAPTURE_LIMIT,
        "status_truncated": status.truncated,
        "staged_truncated": false,
        "unstaged_truncated": false,
        "file": file.map(Relative::text),
    });
    if let Some((unstaged, staged)) = patches {
        let (unstaged, staged) = (unstaged?, staged?);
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
            None,
            self.program,
            Arguments::Argv(&command),
            GIT_ENV,
            &[],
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
            None,
            self.program,
            Arguments::Argv(&command),
            GIT_ENV,
            &[],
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
        let record = std::str::from_utf8(record)
            .map_err(|_| Error::scope(None, "git index path metadata is not valid UTF-8"))?;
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
    deadline: SubprocessDeadline<'_>,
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
            deadline,
            remaining,
        )?;
    }
    let head_path = source("HEAD")?;
    copy_git_file(
        workspace,
        &head_path,
        &dot_git.join("HEAD"),
        remaining,
        deadline,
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
            deadline,
            remaining,
        )?;
        if copy_optional(
            workspace,
            &source("packed-refs")?,
            &dot_git.join("packed-refs"),
            deadline,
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
        deadline,
        remaining,
    )?;
    let objects = workspace.root.directory(&source("objects")?)?;
    for entry in fs::read_dir(&objects.path)? {
        deadline.check(Error::SetupTimeout("copying Git metadata"))?;
        let entry = entry?;
        let name = entry.file_name().into_string().map_err(|_| Error::Git)?;
        if name != "pack" && !oid(&name, 2) {
            continue;
        }
        let prefix = format!("objects/{name}");
        let directory = workspace.root.directory(&source(&prefix)?)?;
        fs::create_dir(dot_git.join(&prefix))?;
        for child in fs::read_dir(&directory.path)? {
            deadline.check(Error::SetupTimeout("copying Git metadata"))?;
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
                copy_git_file(
                    workspace,
                    &source(&file)?,
                    &dot_git.join(&file),
                    remaining,
                    deadline,
                )?;
            }
        }
    }
    Ok(has_head)
}

fn copy_git_file(
    workspace: &WorkspaceInner,
    source: &Relative,
    destination: &Path,
    remaining: &mut u64,
    deadline: SubprocessDeadline<'_>,
) -> Result<()> {
    let check = || deadline.check(Error::SetupTimeout("copying Git metadata"));
    check()?;
    copy_source_with_limit(
        workspace,
        source,
        destination,
        MAX_GIT_METADATA_FILE,
        MAX_GIT_METADATA_BYTES,
        remaining,
        &check,
    )
}

fn copy_optional(
    workspace: &WorkspaceInner,
    source: &Relative,
    destination: &Path,
    deadline: SubprocessDeadline<'_>,
    remaining: &mut u64,
) -> Result<bool> {
    match copy_git_file(workspace, source, destination, remaining, deadline) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Workspace, WorkspaceGrant, WorkspacePrograms};

    #[test]
    fn copy_git_file_allows_packfiles_over_working_tree_file_limit() {
        let dir = crate::test_scratch();
        let root = dir.path();
        let pack_rel = ".git/objects/pack/pack-0123456789abcdef0123456789abcdef01234567.pack";
        fs::create_dir_all(root.join(".git/objects/pack")).unwrap();
        let oversized = super::super::MAX_COPY_FILE + 1024 * 1024;
        fs::File::create(root.join(pack_rel))
            .unwrap()
            .set_len(oversized)
            .unwrap();

        let ws = Workspace::open(
            root,
            WorkspaceGrant::default(),
            WorkspacePrograms::default(),
        )
        .unwrap();
        let cancel = CancellationToken::new();
        let deadline = SubprocessDeadline::new(&cancel, Duration::from_secs(15));
        let dest = dir.path().join("copied.pack");
        let mut remaining = MAX_GIT_METADATA_BYTES;
        copy_git_file(
            &ws.0,
            &Relative::parse(pack_rel).unwrap(),
            &dest,
            &mut remaining,
            deadline,
        )
        .unwrap();
        assert_eq!(fs::metadata(&dest).unwrap().len(), oversized);
        assert_eq!(remaining, MAX_GIT_METADATA_BYTES - oversized);
    }
}
