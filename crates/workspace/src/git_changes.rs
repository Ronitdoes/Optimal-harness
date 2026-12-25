#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum GitDiffScope {
    #[default]
    All,
    Staged,
    Unstaged,
}

impl GitDiffScope {
    pub(crate) fn parse(raw: Option<&str>) -> Result<Self, &'static str> {
        match raw.unwrap_or("all") {
            "all" => Ok(Self::All),
            "staged" => Ok(Self::Staged),
            "unstaged" => Ok(Self::Unstaged),
            _ => Err("scope must be all, staged, or unstaged."),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct GitOptions {
    pub(crate) include_changes: bool,
    pub(crate) stat: bool,
    pub(crate) scope: GitDiffScope,
    pub(crate) range: Option<String>,
}

pub(crate) fn validate_range(raw: &str) -> Result<String, &'static str> {
    if raw.is_empty()
        || raw.len() > 256
        || raw.starts_with('-')
        || raw.bytes().any(|b| b <= 0x20 || b == 0x7f)
        || raw.contains(['\\', ':', '@'])
    {
        return Err("range must be a safe Git revision or range without flags or whitespace.");
    }
    if !raw
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/' | b'~' | b'^'))
    {
        return Err("range contains unsupported characters.");
    }
    if raw.contains("...") || raw.split("..").count() > 2 {
        return Err("range must specify a single ref or A..B range.");
    }
    Ok(raw.to_owned())
}

pub(crate) fn patch_stat(patch: &str) -> Vec<serde_json::Value> {
    let mut entries = Vec::new();
    let mut path: Option<String> = None;
    let mut added = 0usize;
    let mut removed = 0usize;
    let flush = |entries: &mut Vec<serde_json::Value>,
                 path: &mut Option<String>,
                 added: &mut usize,
                 removed: &mut usize| {
        if let Some(file) = path.take() {
            entries.push(serde_json::json!({
                "path": file,
                "added": *added,
                "removed": *removed,
            }));
        }
        *added = 0;
        *removed = 0;
    };
    for line in patch.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            flush(&mut entries, &mut path, &mut added, &mut removed);
            let target = rest
                .split_once(" b/")
                .map(|(_, b)| b)
                .unwrap_or(rest)
                .trim_matches('"');
            path = Some(target.to_owned());
        } else if line.starts_with("+++ ") || line.starts_with("--- ") || line.starts_with("@@") {
            continue;
        } else if line.starts_with('+') {
            added += 1;
        } else if line.starts_with('-') {
            removed += 1;
        }
    }
    flush(&mut entries, &mut path, &mut added, &mut removed);
    entries
}

fn filter_porcelain(porcelain: &str, scope: GitDiffScope) -> String {
    let mut out = String::new();
    for line in porcelain.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.len() < 4 {
            continue;
        }
        let index = trimmed.as_bytes()[0] as char;
        let worktree = trimmed.as_bytes()[1] as char;
        let keep = match scope {
            GitDiffScope::All => true,
            GitDiffScope::Staged => index != ' ' && index != '?',
            GitDiffScope::Unstaged => worktree != ' ' && worktree != '?',
        };
        if keep {
            out.push_str(line);
        }
    }
    out
}

pub(crate) fn apply_options(
    result: &mut serde_json::Value,
    porcelain: &str,
    diff: bool,
    has_file: bool,
    options: &GitOptions,
) {
    let scoped_porcelain;
    let effective_porcelain = if diff && options.scope != GitDiffScope::All {
        scoped_porcelain = filter_porcelain(porcelain, options.scope);
        result["porcelain"] = serde_json::json!(scoped_porcelain);
        scoped_porcelain.as_str()
    } else {
        porcelain
    };
    if options.include_changes {
        result["changes"] = serde_json::json!(changes(effective_porcelain));
    }
    if diff {
        match options.scope {
            GitDiffScope::All => {}
            GitDiffScope::Staged => {
                result.as_object_mut().map(|m| m.remove("unstaged"));
            }
            GitDiffScope::Unstaged => {
                result.as_object_mut().map(|m| m.remove("staged"));
            }
        }
        if options.stat {
            let mut stat = serde_json::Map::new();
            if let Some(staged) = result.get("staged").and_then(serde_json::Value::as_str) {
                stat.insert("staged".into(), serde_json::json!(patch_stat(staged)));
            }
            if let Some(unstaged) = result.get("unstaged").and_then(serde_json::Value::as_str) {
                stat.insert("unstaged".into(), serde_json::json!(patch_stat(unstaged)));
            }
            if let Some(range) = result.get("range_diff").and_then(serde_json::Value::as_str) {
                stat.insert("range".into(), serde_json::json!(patch_stat(range)));
            }
            if let Some(map) = result.as_object_mut() {
                map.remove("staged");
                map.remove("unstaged");
                map.remove("range_diff");
                map.insert("stat".into(), serde_json::Value::Object(stat));
            }
        }
    }
    if has_file
        && effective_porcelain.is_empty()
        && (!diff
            || (result["staged"].as_str().unwrap_or_default().is_empty()
                && result["unstaged"].as_str().unwrap_or_default().is_empty()
                && result["range_diff"].as_str().unwrap_or_default().is_empty()
                && result.get("stat").is_none_or(|s| {
                    s.as_object()
                        .is_none_or(|m| m.values().all(|v| v.as_array().is_none_or(Vec::is_empty)))
                })))
    {
        result["note"] = serde_json::json!("No changes for this file.");
    }
}

pub(crate) fn changes(porcelain: &str) -> Vec<serde_json::Value> {
    porcelain
        .split_inclusive('\n')
        .filter_map(|line| {
            let line = line.trim_end_matches(['\r', '\n']);
            if line.len() < 4 {
                return None;
            }
            let index = line.as_bytes()[0] as char;
            let worktree = line.as_bytes()[1] as char;
            let path = line.get(3..)?.trim_matches('"');
            if path.is_empty() {
                return None;
            }
            let status = match (index, worktree) {
                ('?', '?') => "untracked",
                ('!', '!') => "ignored",
                ('U', _) | (_, 'U') | ('A', 'A') | ('D', 'D') => "unmerged",
                ('R', _) | (_, 'R') => "renamed",
                ('C', _) | (_, 'C') => "copied",
                ('A', _) | (_, 'A') => "added",
                ('D', _) | (_, 'D') => "deleted",
                _ => "modified",
            };
            Some(serde_json::json!({
                "path": path,
                "status": status,
                "index": index.to_string(),
                "worktree": worktree.to_string(),
                "staged": index != ' ' && index != '?',
                "unstaged": worktree != ' ' && worktree != '?',
                "untracked": index == '?' && worktree == '?',
            }))
        })
        .collect()
}
