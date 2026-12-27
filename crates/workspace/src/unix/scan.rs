use super::{Error, MAX_FILE, Result, Root, fs, number, revision};
use ignore::gitignore::GitignoreBuilder;
use optimal_core::tools::ValidatedCall;
use rustix::fs::{AtFlags, FileType, statat};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

fn join(dir: &str, name: &str) -> String {
    if dir == "." {
        name.to_owned()
    } else {
        format!("{}/{name}", dir.trim_end_matches('/'))
    }
}

fn directory(parent: &std::fs::File, name: &str) -> Result<bool> {
    let meta = statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
    match FileType::from_raw_mode(meta.st_mode) {
        FileType::Directory => Ok(true),
        FileType::RegularFile if meta.st_nlink == 1 => Ok(false),
        FileType::RegularFile => Err(Error::HardLink),
        _ => Err(Error::Denied),
    }
}

pub(super) fn list(
    root: &Root,
    path: &str,
    revisions: bool,
    offset: usize,
    cancel: &CancellationToken,
) -> Result<Value> {
    let dir = root.open(path, true, false)?;
    let mut remaining = fs::MAX_ENTRIES;
    let mut names = fs::names(&dir, &mut remaining)?;
    names.sort();
    let mut collected = Vec::new();
    let mut skipped_hard_links = 0;
    for name in names {
        if cancel.is_cancelled() {
            return Err(Error::Changed);
        }
        if !fs::visible(&name) {
            continue;
        }
        let is_dir = match directory(&dir, &name) {
            Ok(is_dir) => is_dir,
            Err(Error::HardLink) => {
                skipped_hard_links += 1;
                continue;
            }
            Err(_) => continue,
        };
        let child = join(path, &name);
        if root.open(&child, is_dir, false).is_err() {
            continue;
        }
        collected.push((name, child, is_dir));
    }
    let total_entries = collected.len();
    let mut entries = Vec::new();
    let mut truncated = false;
    let mut budget = 256 * 1024;
    for (name, child, is_dir) in collected.into_iter().skip(offset) {
        if cancel.is_cancelled() {
            return Err(Error::Changed);
        }
        let mut item = json!({"path":child, "kind":if is_dir { "directory" } else { "file" }});
        if is_dir
            && matches!(
                name.as_str(),
                "target" | "node_modules" | ".next" | ".venv" | "__pycache__"
            )
        {
            item["excluded_from_default_search"] = json!(true);
        }
        if revisions
            && !is_dir
            && let Ok((bytes, meta)) = root.read(&child, false, MAX_FILE)
        {
            item["revision"] = revision(&meta, &bytes).into();
        }
        let cost = item.to_string().len() + 1;
        if entries.len() >= 1000 || cost > budget {
            truncated = true;
            break;
        }
        budget -= cost;
        entries.push(item);
    }
    let next_offset =
        (truncated && offset + entries.len() < total_entries).then_some(offset + entries.len());
    let mut result = json!({
        "entries": entries,
        "total_entries": total_entries,
        "truncated": truncated || skipped_hard_links > 0
    });
    if let Some(next_offset) = next_offset {
        result["next_offset"] = json!(next_offset);
    }
    if skipped_hard_links > 0 {
        result["skipped_hard_links"] = json!(skipped_hard_links);
        if !truncated {
            result["truncation_reason"] = json!("hard_links");
        }
    }
    Ok(result)
}

pub(super) struct GitWalk<'a> {
    pub(super) files: &'a mut dyn FnMut(&str) -> Result<bool>,
    pub(super) nested_repos: &'a mut dyn FnMut(&str) -> Result<bool>,
    pub(super) excluded_dirs: &'a mut dyn FnMut(&str),
}

pub(super) fn walk(
    root: &Root,
    start: &str,
    include: bool,
    cancel: &CancellationToken,
    visit: &mut impl FnMut(&str) -> Result<bool>,
) -> Result<bool> {
    walk_inner(root, start, include, cancel, visit, None)
}

pub(super) fn walk_git(
    root: &Root,
    start: &str,
    cancel: &CancellationToken,
    callbacks: &mut GitWalk<'_>,
) -> Result<bool> {
    let mut nested = |path: &str| (callbacks.nested_repos)(path);
    let mut excluded = |path: &str| (callbacks.excluded_dirs)(path);
    let mut files = |path: &str| (callbacks.files)(path);
    walk_inner(
        root,
        start,
        false,
        cancel,
        &mut files,
        Some((&mut nested, &mut excluded)),
    )
}

fn walk_inner(
    root: &Root,
    start: &str,
    include: bool,
    cancel: &CancellationToken,
    visit: &mut impl FnMut(&str) -> Result<bool>,
    mut git: Option<(&mut dyn FnMut(&str) -> Result<bool>, &mut dyn FnMut(&str))>,
) -> Result<bool> {
    let mut remaining = fs::MAX_ENTRIES;
    let mut stack = vec![(
        start.to_owned(),
        Vec::<Arc<ignore::gitignore::Gitignore>>::new(),
    )];
    let mut complete = true;
    let mut ignore_budget = 1024 * 1024;
    while let Some((path, mut rules)) = stack.pop() {
        let dir = root.open(&path, true, false)?;
        let names = fs::names(&dir, &mut remaining)?;
        if !include && names.iter().any(|s| s == ".gitignore") {
            let (bytes, _) =
                root.read(&join(&path, ".gitignore"), false, ignore_budget.min(65536))?;
            ignore_budget -= bytes.len();
            let mut builder = GitignoreBuilder::new(if path == "." { "" } else { &path });
            for line in std::str::from_utf8(&bytes)
                .map_err(|_| Error::Text)?
                .lines()
            {
                builder.add_line(None, line).map_err(|_| Error::Invalid)?;
            }
            rules.push(Arc::new(builder.build().map_err(|_| Error::Invalid)?));
        }
        for name in names {
            if cancel.is_cancelled() {
                return Err(Error::Changed);
            }
            let child = join(&path, &name);
            if !fs::visible(&name) {
                if name != ".git" {
                    complete = false;
                    if let Some((_, excluded_dirs)) = git.as_mut()
                        && let Ok(meta) = statat(&dir, &name, AtFlags::SYMLINK_NOFOLLOW)
                        && matches!(
                            FileType::from_raw_mode(meta.st_mode),
                            FileType::Directory | FileType::Symlink
                        )
                    {
                        excluded_dirs(&child);
                    }
                }
                continue;
            }
            let Ok(is_dir) = directory(&dir, &name) else {
                complete = false;
                if let Some((_, excluded_dirs)) = git.as_mut()
                    && let Ok(meta) = statat(&dir, &name, AtFlags::SYMLINK_NOFOLLOW)
                    && FileType::from_raw_mode(meta.st_mode) == FileType::Symlink
                {
                    excluded_dirs(&child);
                }
                continue;
            };
            if !include
                && (rules
                    .iter()
                    .rev()
                    .map(|rule| rule.matched(&child, is_dir))
                    .find(|m| !m.is_none())
                    .is_some_and(|m| m.is_ignore())
                    || (is_dir
                        && matches!(
                            name.as_str(),
                            "target" | "node_modules" | ".next" | ".venv" | "__pycache__"
                        )))
            {
                complete = false;
                if is_dir && let Some((_, excluded_dirs)) = git.as_mut() {
                    excluded_dirs(&child);
                }
                continue;
            }
            let Ok(opened) = root.open(&child, is_dir, false) else {
                complete = false;
                if is_dir && let Some((_, excluded_dirs)) = git.as_mut() {
                    excluded_dirs(&child);
                }
                continue;
            };
            if is_dir {
                if !include && statat(&opened, ".git", AtFlags::SYMLINK_NOFOLLOW).is_ok() {
                    if let Some((nested_repos, _)) = git.as_mut() {
                        if !nested_repos(&child)? {
                            return Ok(false);
                        }
                    } else {
                        complete = false;
                    }
                    continue;
                }
                stack.push((child, rules.clone()));
            } else if !visit(&child)? {
                return Ok(false);
            }
        }
    }
    Ok(complete)
}

pub(super) fn search(
    root: &Root,
    path: &str,
    call: &ValidatedCall,
    cancel: &CancellationToken,
) -> Result<Value> {
    let args = call.arguments();
    let flag = |k: &str, default| args.get(k).and_then(Value::as_bool).unwrap_or(default);
    let pattern = args
        .get("pattern")
        .and_then(Value::as_str)
        .ok_or(Error::Invalid)?;
    let filename = match args
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("content")
    {
        "filename" => true,
        "content" => false,
        _ => return Err(Error::InvalidDetail("mode must be content or filename.")),
    };
    let limit = number(call, "max_matches", 100)
        .map_err(|_| Error::InvalidDetail("max_matches must be an integer between 1 and 1000."))?;
    if !(1..=1000).contains(&limit) {
        return Err(Error::InvalidDetail(
            "max_matches must be an integer between 1 and 1000.",
        ));
    }
    if pattern.len() > 2048 {
        return Err(Error::InvalidDetail(
            "pattern must be at most 2048 bytes and contain no NUL characters.",
        ));
    }
    let case_sensitive = flag("case_sensitive", true);
    let literal = (case_sensitive
        && !pattern.is_empty()
        && !pattern.contains([
            '\\', '.', '^', '$', '|', '?', '*', '+', '(', ')', '[', ']', '{', '}',
        ]))
    .then(|| memchr::memmem::Finder::new(pattern.as_bytes()).into_owned());
    let regex = if literal.is_none() {
        Some(
            regex::RegexBuilder::new(pattern)
                .size_limit(2 * 1024 * 1024)
                .case_insensitive(!case_sensitive)
                .build()
                .map_err(|err| Error::InvalidSearchPattern(err.to_string()))?,
        )
    } else {
        None
    };
    let is_match = |text: &str| match (&literal, &regex) {
        (Some(finder), _) => finder.find(text.as_bytes()).is_some(),
        (_, Some(re)) => re.is_match(text),
        _ => false,
    };
    let mut matches = Vec::new();
    let mut hits = Vec::new();
    let include_hits = flag("include_hits", false);
    let mut truncated = false;
    let mut skipped_lockfiles = 0usize;
    let mut skipped_other = false;
    let mut excluded_skipped = 0usize;
    let mut output = 256 * 1024;
    let mut input = 64 * 1024 * 1024;
    let mut push = |s: String, hit: Value| {
        let cost = json!(s).to_string().len() + 1;
        if matches.len() == limit || cost > output {
            truncated = true;
            return false;
        }
        output -= cost;
        matches.push(s);
        if include_hits {
            hits.push(hit);
        }
        true
    };
    let mut visit = |name: &str| -> Result<bool> {
        if !flag("include_lockfiles", false)
            && matches!(
                name.rsplit('/').next(),
                Some(
                    "Cargo.lock"
                        | "yarn.lock"
                        | "pnpm-lock.yaml"
                        | "package-lock.json"
                        | "poetry.lock"
                        | "bun.lock"
                        | "composer.lock"
                )
            )
        {
            skipped_lockfiles += 1;
            return Ok(true);
        }
        if filename {
            return Ok(!is_match(name) || push(name.to_owned(), json!({"path": name})));
        }
        let Ok((bytes, _)) = root.read(name, false, MAX_FILE) else {
            skipped_other = true;
            return Ok(true);
        };
        if bytes.len() > input {
            return Err(Error::Limit);
        }
        input -= bytes.len();
        if let Some(finder) = &literal
            && finder.find(&bytes).is_none()
        {
            return Ok(true);
        }
        let Ok(text) = super::page::text(bytes) else {
            skipped_other = true;
            return Ok(true);
        };
        for (i, line) in super::page::strip_bom(&text).lines().enumerate() {
            let line_number = i + 1;
            if is_match(line)
                && !push(
                    format!("{name}:{line_number}:{line}"),
                    json!({"path": name, "line": line_number, "text": line}),
                )
            {
                return Ok(false);
            }
        }
        Ok(true)
    };
    let include_excluded = flag("include_excluded", false);
    let mut excluded_note = |_: &str| {
        excluded_skipped += 1;
    };
    let mut dummy_nested = |_: &str| Ok(true);
    let complete = if fs::visible_target(path) && root.open(path, false, false).is_ok() {
        visit(path)?
    } else if include_excluded {
        walk(root, path, true, cancel, &mut visit)?
    } else {
        let mut callbacks = GitWalk {
            files: &mut visit,
            nested_repos: &mut dummy_nested,
            excluded_dirs: &mut excluded_note,
        };
        walk_git(root, path, cancel, &mut callbacks)?
    };
    let skipped = skipped_lockfiles > 0 || skipped_other || excluded_skipped > 0;
    let mut result = json!({
        "matches": matches,
        "truncated": truncated,
        "coverage_complete": complete && !skipped,
        "max_matches": limit,
    });
    if include_hits {
        result["hits"] = json!(hits);
    }
    if excluded_skipped > 0 {
        result["excluded_directories_skipped"] = json!(excluded_skipped);
    }
    if skipped_lockfiles > 0 {
        result["lockfiles_skipped"] = json!(skipped_lockfiles);
    }
    let match_count = matches.len();
    let note = match (excluded_skipped > 0, skipped_lockfiles > 0) {
        (true, true) => Some(format!(
            "{match_count} match(es); {excluded_skipped} excluded or gitignored path(s) and {skipped_lockfiles} lockfile(s) skipped. Re-run with include_excluded: true for excluded/gitignored paths, include_lockfiles: true for lockfiles, or both to search all skipped items."
        )),
        (true, false) => Some(format!(
            "{match_count} match(es); {excluded_skipped} excluded or gitignored path(s) skipped. Re-run with include_excluded: true to search them."
        )),
        (false, true) => Some(format!(
            "{match_count} match(es); {skipped_lockfiles} lockfile(s) skipped. Re-run with include_lockfiles: true to search them."
        )),
        (false, false) => None,
    };
    if let Some(note) = note {
        result["scope_note"] = json!(note);
    }
    Ok(result)
}
