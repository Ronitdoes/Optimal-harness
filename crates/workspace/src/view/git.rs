use super::*;
use crate::runner::Captured;
const GIT_CAPTURE_LIMIT: usize = 256 * 1024;
const GIT_ENV: &[(&str, &str)] = &[
    ("GIT_CONFIG_GLOBAL", "NUL"),
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_OPTIONAL_LOCKS", "0"),
    ("GIT_TERMINAL_PROMPT", "0"),
];

fn captured_patch(output: &Captured) -> String {
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    if output.truncated
        && let Some(last) = optimal_core::presentation::diff::file_patches(&text).last()
    {
        text.truncate(text.len() - last.len());
    }
    text
}

fn path_base(root: &paths::Root) -> String {
    let mut text = root.display_name();
    if let Some(stripped) = text.strip_prefix(r"\\?\") {
        text = stripped.to_owned();
    }
    text.replace('\\', "/")
}

fn finish_git(
    workspace: &WorkspaceInner,
    mut result: Value,
    diff: bool,
    has_file: bool,
    options: &crate::git_changes::GitOptions,
) -> Value {
    result["path_base"] = json!(path_base(&workspace.root));
    let porcelain = result["porcelain"].as_str().unwrap_or_default().to_owned();
    crate::git_changes::apply_options(&mut result, &porcelain, diff, has_file, options);
    result
}

fn local_workspace(workspace: &WorkspaceInner, root: paths::Root) -> WorkspaceInner {
    WorkspaceInner {
        root: Arc::new(root),
        grant: workspace.grant.clone(),
        programs: workspace.programs.clone(),
        definitions: vec![],
        processes: workspace.processes.clone(),
        agents_watch: super::search_index::AgentsWatch::new(),
        agents_cache: std::sync::Mutex::default(),
    }
}

fn nested_repo(
    workspace: &WorkspaceInner,
    path: &Relative,
    file: Option<&Relative>,
) -> Result<Option<(WorkspaceInner, Relative, Option<Relative>)>> {
    let target = file.unwrap_or(path);
    if target.text() == "." || target.external() {
        return Ok(None);
    }
    let start_text = if file.is_some() {
        match target.text().rsplit_once('/') {
            Some((parent, _)) if !parent.is_empty() => parent.to_owned(),
            _ => return Ok(None),
        }
    } else {
        path.text().to_owned()
    };
    let start_rel = Relative::parse(&start_text)?;
    workspace.root.directory(&start_rel)?;
    let mut parts: Vec<&str> = start_rel.parts().collect();
    while !parts.is_empty() {
        let prefix_text = parts.join("/");
        let prefix = Relative::parse(&prefix_text)?;
        let dir = workspace.root.directory(&prefix)?;
        if fs::symlink_metadata(dir.path.join(".git")).is_ok() {
            let root = paths::Root::open_verbatim(dir.path)?;
            let local = local_workspace(workspace, root);
            let relative_text = if target.text() == prefix_text {
                ".".to_owned()
            } else {
                target
                    .text()
                    .strip_prefix(&format!("{prefix_text}/"))
                    .unwrap_or(target.text())
                    .to_owned()
            };
            let relative = Relative::parse(&relative_text)?;
            let (local_path, local_file) = if file.is_some() {
                (Relative::parse(".")?, Some(relative))
            } else {
                (relative, None)
            };
            return Ok(Some((local, local_path, local_file)));
        }
        parts.pop();
    }
    Ok(None)
}

pub(crate) fn git(
    workspace: &WorkspaceInner,
    path: &Relative,
    diff: bool,
    file: Option<&Relative>,
    options: &crate::git_changes::GitOptions,
    cancel: &CancellationToken,
) -> Result<Value> {
    if file.is_some_and(|file| file.text() == ".") {
        return Err(Error::InvalidDetail(
            "file must name a file, not the project root.",
        ));
    }
    let target = file.unwrap_or(path);
    if target.external() {
        let full = target.absolute(&workspace.root);
        let mut dir = if file.is_some() {
            full.parent().ok_or(Error::Invalid)?
        } else {
            full.as_path()
        };
        loop {
            let root = paths::Root::open_verbatim(dir.to_owned())?;
            if fs::symlink_metadata(dir.join(".git")).is_ok() {
                let relative = root.resolve(
                    full.to_str()
                        .ok_or(Error::Denied)?
                        .trim_start_matches(r"\\?\"),
                )?;
                let local = local_workspace(workspace, root);
                return if file.is_some() {
                    git(
                        &local,
                        &Relative::parse(".")?,
                        diff,
                        Some(&relative),
                        options,
                        cancel,
                    )
                } else {
                    git(&local, &relative, diff, None, options, cancel)
                };
            }
            dir = dir.parent().ok_or(Error::NotAGitRepository)?;
        }
    }
    if let Some((local, local_path, local_file)) = nested_repo(workspace, path, file)? {
        return git(
            &local,
            &local_path,
            diff,
            local_file.as_ref(),
            options,
            cancel,
        );
    }
    if options.range.is_none()
        && let Some(native) = super::git_native::try_git(workspace, path, diff, file, cancel)?
    {
        return Ok(finish_git(workspace, native, diff, file.is_some(), options));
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

        let exclude = ":(exclude,icase,glob)**/.env";
        command.push(exclude.into());
        let public = "example";
        for (i, letter) in public.char_indices() {
            command.push(format!("{exclude}.{}", "?".repeat(i)).into());
            command.push(format!("{exclude}.{}[!{letter}]*", &public[..i]).into());
        }
        command.push(format!("{exclude}.{public}?*").into());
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
        } else if String::from_utf8_lossy(&output.stderr)
            .to_ascii_lowercase()
            .contains("not a git repository")
        {
            Err(Error::NotAGitRepository)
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
    let (status, patches, range_diff) = if diff && let Some(range) = options.range.as_deref() {
        let mut args = flags.to_vec();
        args.push(range);
        let range_out = run_git(&args)?;
        (None, None, Some(range_out))
    } else if diff {
        let (status, patches) = std::thread::scope(|scope| {
            let mut cached = flags.to_vec();
            cached.push("--cached");
            let pending_status = std::thread::Builder::new().spawn_scoped(scope, status);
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
        });
        (Some(status?), patches, None)
    } else {
        (Some(status()?), None, None)
    };
    if let Some(range_out) = range_diff {
        let mut result = json!({
            "porcelain": "",
            "range": options.range,
            "range_diff": captured_patch(&range_out),
            "truncated": range_out.truncated,
            "excluded_directories": [],
        });
        if range_out.truncated {
            result["git_capture"] = json!({
                "limit_bytes": GIT_CAPTURE_LIMIT,
                "status_truncated": false,
                "staged_truncated": false,
                "unstaged_truncated": false,
                "range_truncated": true,
                "file": file.map(Relative::text),
            });
        }
        return Ok(finish_git(workspace, result, diff, file.is_some(), options));
    }
    let status = status.expect("status captured");
    let mut directories = std::collections::HashMap::<PathBuf, bool>::new();
    let mut excluded_dirs = std::collections::BTreeSet::<String>::new();
    const MAX_EXCLUDED_DIRECTORIES: usize = 256;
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
            let mut parts = rel.parts().peekable();
            while let Some(part) = parts.next() {
                cur.push(part);
                let is_final = parts.peek().is_none();
                if let Some(allowed) = directories.get(&cur) {
                    if !*allowed {
                        return false;
                    }
                    continue;
                }
                if let Ok(meta) = fs::symlink_metadata(&cur) {
                    let attrs = meta.file_attributes();
                    let is_reparse = attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0;
                    let is_dir = attrs
                        & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY
                        != 0;
                    let allowed =
                        !is_reparse && (!is_dir || !cur.join(".git").exists() || is_final);
                    if is_dir {
                        directories.insert(cur.clone(), allowed);
                        if !allowed
                            && excluded_dirs.len() < MAX_EXCLUDED_DIRECTORIES
                            && let Ok(dir_rel) = cur.strip_prefix(&work)
                            && let Some(dir_text) = dir_rel.to_str()
                        {
                            let normalized = dir_text.replace('\\', "/");
                            if !normalized.is_empty() && normalized != ".git" {
                                excluded_dirs.insert(normalized);
                            }
                        }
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
    let excluded_directories: Vec<String> = excluded_dirs.into_iter().collect();
    let mut result = json!({
        "porcelain": porcelain,
        "truncated": status.truncated,
        "excluded_directories": excluded_directories,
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
    if let Some(target_file) = file
        && workspace.allows(target_file)
        && porcelain.is_empty()
        && (!diff
            || (result["staged"].as_str().unwrap_or_default().is_empty()
                && result["unstaged"].as_str().unwrap_or_default().is_empty()))
        && let Err(Error::Io(e)) = workspace.root.file_with_size(target_file)
        && e.kind() == std::io::ErrorKind::NotFound
    {
        return Err(Error::Io(e));
    }
    if result["truncated"] == true {
        result["git_capture"] = capture;
    }
    Ok(finish_git(workspace, result, diff, file.is_some(), options))
}
