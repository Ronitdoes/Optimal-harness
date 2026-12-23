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
        _ => Err(Error::Denied),
    }
}

pub(super) fn list(
    root: &Root,
    path: &str,
    revisions: bool,
    cancel: &CancellationToken,
) -> Result<Value> {
    let dir = root.open(path, true, false)?;
    let mut remaining = fs::MAX_ENTRIES;
    let mut entries = Vec::new();
    let mut truncated = false;
    let mut budget = 256 * 1024;
    for name in fs::names(&dir, &mut remaining)? {
        if cancel.is_cancelled() {
            return Err(Error::Changed);
        }
        if !fs::visible(&name) {
            continue;
        }
        let Ok(is_dir) = directory(&dir, &name) else {
            continue;
        };
        let child = join(path, &name);
        if root.open(&child, is_dir, false).is_err() {
            continue;
        }
        let mut item = json!({"path":child, "kind":if is_dir { "directory" } else { "file" }});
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
    Ok(json!({"entries":entries,"truncated":truncated}))
}

pub(super) fn walk(
    root: &Root,
    start: &str,
    include: bool,
    cancel: &CancellationToken,
    visit: &mut impl FnMut(&str) -> Result<bool>,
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
            if !fs::visible(&name) {
                if name != ".git" {
                    complete = false;
                }
                continue;
            }
            let Ok(is_dir) = directory(&dir, &name) else {
                complete = false;
                continue;
            };
            let child = join(&path, &name);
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
                continue;
            }
            let Ok(opened) = root.open(&child, is_dir, false) else {
                complete = false;
                continue;
            };
            if is_dir {
                if !include && statat(&opened, ".git", AtFlags::SYMLINK_NOFOLLOW).is_ok() {
                    complete = false;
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
        _ => return Err(Error::Invalid),
    };
    let limit = number(call, "max_matches", 100)?;
    if !(1..=1000).contains(&limit) || pattern.len() > 2048 {
        return Err(Error::Invalid);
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
                .map_err(|_| Error::Invalid)?,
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
    let mut truncated = false;
    let mut skipped = false;
    let mut output = 256 * 1024;
    let mut input = 64 * 1024 * 1024;
    let mut push = |s: String| {
        let cost = json!(s).to_string().len() + 1;
        if matches.len() == limit || cost > output {
            truncated = true;
            return false;
        }
        output -= cost;
        matches.push(s);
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
            skipped = true;
            return Ok(true);
        }
        if filename {
            return Ok(!is_match(name) || push(name.to_owned()));
        }
        let Ok((bytes, _)) = root.read(name, false, MAX_FILE) else {
            skipped = true;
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
            skipped = true;
            return Ok(true);
        };
        for (i, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
            if is_match(line) && !push(format!("{name}:{}:{line}", i + 1)) {
                return Ok(false);
            }
        }
        Ok(true)
    };
    let complete = if fs::visible_target(path) && root.open(path, false, false).is_ok() {
        visit(path)?
    } else {
        walk(
            root,
            path,
            flag("include_excluded", false),
            cancel,
            &mut visit,
        )?
    };
    Ok(
        json!({"matches":matches,"truncated":truncated,"coverage_complete":complete && !skipped,"max_matches":limit}),
    )
}
