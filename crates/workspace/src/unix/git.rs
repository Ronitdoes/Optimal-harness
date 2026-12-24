use super::{Error, MAX_FILE, Result, Root, fs, scan};
use optimal_core::presentation::diff::{
    RunFileStatus, consolidated_unified_diff, format_git_patch_section,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    os::unix::fs::MetadataExt,
};
use tokio_util::sync::CancellationToken;

#[path = "../git_data.rs"]
mod data;
use data::{ObjectStore, git_blob_oid, load_head_tree, parse_hex_oid, parse_index};

fn optional(root: &Root, path: &str, limit: usize) -> Result<Option<Vec<u8>>> {
    match root.read(path, true, limit) {
        Ok((bytes, _)) => Ok(Some(bytes)),
        Err(Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

fn head(root: &Root) -> Result<Option<[u8; 20]>> {
    let bytes = optional(root, ".git/HEAD", 4096)?.ok_or(Error::Git)?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| Error::Git)?
        .trim_end();
    let Some(branch) = text.strip_prefix("ref: ") else {
        return Ok(Some(parse_hex_oid(text).ok_or(Error::Git)?));
    };
    if !branch.starts_with("refs/heads/") || !fs::visible(branch) {
        return Err(Error::Git);
    }
    if let Some(bytes) = optional(root, &format!(".git/{branch}"), 128)? {
        let text = std::str::from_utf8(&bytes).map_err(|_| Error::Git)?;
        return Ok(Some(parse_hex_oid(text.trim()).ok_or(Error::Git)?));
    }
    if let Some(bytes) = optional(root, ".git/packed-refs", 1024 * 1024)? {
        for line in std::str::from_utf8(&bytes).map_err(|_| Error::Git)?.lines() {
            if let Some((hex, name)) = line.split_once(' ')
                && name == branch
            {
                return Ok(Some(parse_hex_oid(hex).ok_or(Error::Git)?));
            }
        }
    }
    Ok(None)
}

fn blob(objects: &mut ObjectStore, id: Option<[u8; 20]>) -> Result<Option<String>> {
    id.map(|id| {
        let bytes = objects.read_blob(id)?.ok_or(Error::Git)?;
        if bytes.len() > MAX_FILE {
            return Err(Error::Limit);
        }
        super::page::text(bytes)
    })
    .transpose()
}

fn change<T: PartialEq>(old: Option<T>, new: Option<T>) -> char {
    match (old, new) {
        (Some(_), None) => 'D',
        (None, Some(_)) => 'A',
        (a, b) if a != b => 'M',
        _ => ' ',
    }
}

const CAP: usize = 256 * 1024;
fn append(out: &mut String, value: &str) -> bool {
    if out.len() + value.len() > CAP {
        return false;
    }
    out.push_str(value);
    true
}

fn patch(out: &mut String, name: &str, old: Option<&str>, new: Option<&str>) -> Result<bool> {
    let status = match (old, new) {
        (None, _) => RunFileStatus::Created,
        (_, None) => RunFileStatus::Deleted,
        _ => RunFileStatus::Modified,
    };
    let body = consolidated_unified_diff(old.map(|_| name), new.map(|_| name), old, new);
    if body.is_empty() {
        return Err(Error::Git);
    }
    Ok(append(out, &format_git_patch_section(name, status, &body)))
}

fn inspect_external_file(
    root: &Root,
    name: &str,
    diff: bool,
    cancel: &CancellationToken,
) -> Result<Value> {
    let (parent, local) = root.target(name)?;
    if local == "." {
        return Err(Error::Denied);
    }
    let full = parent.location().join(&local);
    let mut dir = full.parent().ok_or(Error::Git)?.to_path_buf();
    loop {
        if std::fs::symlink_metadata(dir.join(".git")).is_ok() {
            let tree = Root::pin(&dir)?;
            let relative = full.strip_prefix(tree.location()).map_err(|_| Error::Git)?;
            let relative = relative.to_str().ok_or(Error::Denied)?.replace('\\', "/");
            return inspect(&tree, ".", Some(&relative), diff, cancel);
        }
        if !dir.pop() {
            return Err(Error::Git);
        }
    }
}

pub(super) fn inspect(
    root: &Root,
    path: &str,
    file: Option<&str>,
    diff: bool,
    cancel: &CancellationToken,
) -> Result<Value> {
    if let Some(name) = file
        && fs::external(name)
    {
        return inspect_external_file(root, name, diff, cancel);
    }
    if fs::external(path) {
        let tree = root.directory_root(path)?;
        let relative = file.map(|name| tree.display_path(name)).transpose()?;
        return inspect(&tree, ".", relative.as_deref(), diff, cancel);
    }
    root.open(path, true, false)?;
    let scope =
        |name: &str| path == "." || name.strip_prefix(path).is_some_and(|s| s.starts_with('/'));
    if file.is_some_and(|f| !fs::visible(f) || !scope(f)) {
        return Err(Error::Denied);
    }
    let mut objects = ObjectStore::new(root);
    let head = match head(root)? {
        Some(id) => load_head_tree(&mut objects, id)?.ok_or(Error::Git)?,
        None => BTreeMap::new(),
    };
    let index = match optional(root, ".git/index", 8 * 1024 * 1024)? {
        Some(bytes) => parse_index(&bytes, 0)?.ok_or(Error::Git)?.0,
        None => BTreeMap::new(),
    };
    let mut paths: BTreeSet<_> = head
        .keys()
        .chain(index.keys())
        .filter(|s| fs::visible(s) && scope(s) && file.is_none_or(|f| f == s.as_str()))
        .cloned()
        .collect();
    let mut complete = true;
    if let Some(file) = file {
        match root.open(file, false, false) {
            Ok(_) => {
                paths.insert(file.to_owned());
            }
            Err(Error::Io(e))
                if e.kind() == io::ErrorKind::NotFound
                    && !head.contains_key(file)
                    && !index.contains_key(file) =>
            {
                return Err(Error::Io(e));
            }
            Err(_) => {}
        }
    } else {
        complete = scan::walk(root, path, false, cancel, &mut |name| {
            paths.insert(name.to_owned());
            Ok(true)
        })?;
    }

    let (mut porcelain, mut staged, mut unstaged) = (String::new(), String::new(), String::new());
    let mut truncated = false;
    let mut budget = 128 * 1024 * 1024;
    for name in paths {
        if cancel.is_cancelled() {
            return Err(Error::Changed);
        }
        let old = head.get(&name).copied();
        let entry = index.get(&name);
        let staged_id = entry.map(|e| (e.mode, e.oid));
        let x = change(old, staged_id);
        if entry.is_none() && old.is_none() {
            if !append(&mut porcelain, &format!("?? {name}\n")) {
                truncated = true;
                break;
            }
            continue;
        }
        let work = match root.read(&name, false, MAX_FILE) {
            Ok((bytes, meta)) => {
                if bytes.len() > budget {
                    return Err(Error::Limit);
                }
                budget -= bytes.len();
                let mode = if meta.mode() & 0o100 != 0 {
                    0o100755
                } else {
                    0o100644
                };
                Some(((mode, git_blob_oid(&bytes)), bytes))
            }
            Err(Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => None,
            Err(err) => return Err(err),
        };
        let y = if entry.is_none() {
            ' '
        } else {
            change(staged_id, work.as_ref().map(|w| w.0))
        };
        if x == ' ' && y == ' ' {
            continue;
        }
        if !append(&mut porcelain, &format!("{x}{y} {name}\n"))
            || (entry.is_none()
                && work.is_some()
                && !append(&mut porcelain, &format!("?? {name}\n")))
        {
            truncated = true;
            break;
        }
        if diff {
            let middle = blob(&mut objects, entry.map(|e| e.oid))?;
            if x != ' ' {
                let before = blob(&mut objects, old.map(|e| e.1))?;
                if !patch(&mut staged, &name, before.as_deref(), middle.as_deref())? {
                    truncated = true;
                    break;
                }
            }
            if y != ' ' {
                let after = work.map(|w| super::page::text(w.1)).transpose()?;
                if !patch(&mut unstaged, &name, middle.as_deref(), after.as_deref())? {
                    truncated = true;
                    break;
                }
            }
        }
    }
    let change_list = crate::git_changes::changes(&porcelain);
    let mut result = json!({"porcelain":porcelain,"truncated":truncated,"coverage_complete":complete && !truncated,
        "excluded_directories":[], "path_base":root.display_root(), "changes":change_list,
        "scope_note":"Raw file comparison. Untracked paths use project search exclusions. Git filters and attributes are not applied."});
    if diff {
        result["staged"] = staged.into();
        result["unstaged"] = unstaged.into();
    }
    Ok(result)
}
