use super::search::IgnoreRules;
use super::{
    DirIgnorePresence, Error, MAX_COPY_FILE, Relative, Result, WorkspaceInner, check_cancel, paths,
};
use optimal_core::presentation::diff::{
    RunFileStatus, consolidated_unified_diff, format_git_patch_section,
};
use rayon::prelude::*;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
};

const GIT_READERS: usize = 16;
const GIT_CAPTURE_LIMIT: usize = 256 * 1024;
const MAX_EXCLUDED_DIRECTORIES: usize = 256;
#[path = "../git_data.rs"]
mod data;
use data::*;
const MAX_INDEX_BYTES: usize = 8 * 1024 * 1024;
const WINDOWS_TO_UNIX_EPOCH_100NS: u64 = 116_444_736_000_000_000;

pub(super) fn try_git(
    workspace: &WorkspaceInner,
    path: &Relative,
    diff: bool,
    file: Option<&Relative>,
    cancel: &CancellationToken,
) -> Result<Option<Value>> {
    let _timer = optimal_core::perf::GIT_NS.timer();
    let root_dir = Arc::new(workspace.root.directory(&Relative::parse(".")?)?);
    let _scope_guard = if path.text() != "." {
        Some(workspace.root.directory(path)?)
    } else {
        None
    };
    let dot_git_meta = match fs::symlink_metadata(root_dir.path.join(".git")) {
        Ok(meta) => meta,
        Err(_) => return Ok(None),
    };
    if dot_git_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 || !dot_git_meta.is_dir()
    {
        return Ok(None);
    }

    let git_rel = |name: &str| Relative::parse(&format!(".git/{name}"));
    static READERS: OnceLock<Option<rayon::ThreadPool>> = OnceLock::new();
    let readers = READERS.get_or_init(|| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(GIT_READERS)
            .build()
            .ok()
    });
    let dot_git_dir = workspace.root.directory(&Relative::parse(".git")?)?;
    let read_dot_git = |name: &str, limit: usize| -> Result<Option<Vec<u8>>> {
        match dot_git_dir.open_child_file_with_info(
            &workspace.root,
            std::ffi::OsStr::new(name),
            windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ
                | windows_sys::Win32::Storage::FileSystem::FILE_SHARE_WRITE
                | windows_sys::Win32::Storage::FileSystem::FILE_SHARE_DELETE,
            true,
        ) {
            Ok((file, info)) => {
                let size = (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow);
                if size as usize > limit {
                    return Ok(None);
                }
                Ok(Some(paths::read_sized(&file, size, limit)?))
            }
            Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => Ok(Some(Vec::new())),
            Err(Error::Denied | Error::IsADirectory) => Ok(None),
            Err(e) => Err(e),
        }
    };
    let config = read_repo_config_from_bytes(read_dot_git("config", 64 * 1024)?)?;
    let attrs = has_non_empty_gitattributes(workspace, &root_dir, path)?;
    let head = read_dot_git("HEAD", 4096)?;
    let index = read_index_from_dir(workspace, &dot_git_dir)?;
    let Some(config) = config else {
        return Ok(None);
    };
    if attrs {
        return Ok(None);
    }
    let Some(head_bytes) = head else {
        return Ok(None);
    };
    let Ok(head_str) = std::str::from_utf8(&head_bytes) else {
        return Ok(None);
    };
    let head_oid = match resolve_head(workspace, head_str.trim_end_matches(['\r', '\n']))? {
        HeadResolution::Unborn => None,
        HeadResolution::Commit(oid) => Some(oid),
        HeadResolution::Unsupported => return Ok(None),
    };

    let (index_entries, index_mtime_unix_sec) = match index {
        Some(parsed) => parsed,
        None => return Ok(None),
    };

    let mut objects = ObjectStore::new(&root_dir.path);
    let head_files = match head_oid {
        Some(oid) => match load_head_tree(&mut objects, oid)? {
            Some(tree) => tree,
            None => return Ok(None),
        },
        None => BTreeMap::new(),
    };

    let target = file.unwrap_or(path);
    let target_is_exact = file.is_some();
    let matches_target = |rel: &str| -> bool {
        if target_is_exact {
            rel == target.text()
        } else if target.text() == "." {
            true
        } else {
            rel == target.text()
                || rel
                    .strip_prefix(target.text())
                    .is_some_and(|rest| rest.starts_with('/'))
        }
    };

    let mut ignore_rules = IgnoreRules::new(workspace);
    let mut untracked = Vec::new();
    let mut excluded_dirs = BTreeSet::new();
    let work = root_dir.path.clone();
    let mut dir_cache = HashMap::<PathBuf, bool>::new();
    if file.is_none() {
        let start_dir = if path.text() == "." {
            root_dir.clone()
        } else {
            Arc::new(workspace.root.directory(path)?)
        };
        let extra_excludes = read_git_small_file(workspace, &git_rel("info/exclude")?, 64 * 1024)?;
        let compiled_exclude = extra_excludes
            .as_deref()
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
            .filter(|text| !text.is_empty())
            .map(CompiledExclude::compile);
        if is_path_or_ancestor_git_ignored(
            workspace,
            path,
            true,
            &mut ignore_rules,
            compiled_exclude.as_ref(),
        )? {
            if path.text() != "." {
                record_excluded_dir(&mut excluded_dirs, path.text());
            }
        } else if !collect_untracked(
            workspace,
            path,
            start_dir,
            &index_entries,
            compiled_exclude.as_ref(),
            &mut ignore_rules,
            &mut dir_cache,
            &mut excluded_dirs,
            &mut untracked,
            cancel,
        )? {
            return Ok(None);
        }
    } else if let Some(target_file) = file
        && !index_entries.contains_key(target_file.text())
    {
        if !is_path_allowed(workspace, &work, target_file, &mut dir_cache) {
        } else {
            match workspace.root.file_with_size(target_file) {
                Ok((_p, f, _)) => {
                    drop(f);
                    let extra =
                        read_git_small_file(workspace, &git_rel("info/exclude")?, 64 * 1024)?;
                    let compiled_exclude = extra
                        .as_deref()
                        .and_then(|bytes| std::str::from_utf8(bytes).ok())
                        .filter(|text| !text.is_empty())
                        .map(CompiledExclude::compile);
                    let ignored = is_path_or_ancestor_git_ignored(
                        workspace,
                        target_file,
                        false,
                        &mut ignore_rules,
                        compiled_exclude.as_ref(),
                    )?;
                    if !ignored {
                        untracked.push(target_file.text().to_owned());
                    }
                }
                Err(Error::Io(e))
                    if e.kind() == std::io::ErrorKind::NotFound
                        && !head_files.contains_key(target_file.text()) =>
                {
                    return Err(Error::Io(e));
                }
                Err(_) => {}
            }
        }
    }

    type StagedCandidate = (Option<[u8; 20]>, Option<[u8; 20]>);
    let mut porcelain_entries: BTreeMap<String, String> = BTreeMap::new();
    let mut staged_candidates: BTreeMap<String, StagedCandidate> = BTreeMap::new();
    let mut unstaged_candidates: BTreeMap<String, ([u8; 20], Option<Vec<u8>>)> = BTreeMap::new();

    for (rel_str, &(head_mode, head_blob_oid)) in &head_files {
        if !matches_target(rel_str) || index_entries.contains_key(rel_str) {
            continue;
        }
        if !is_simple_ascii_path(rel_str) {
            return Ok(None);
        }
        let Ok(rel) = Relative::parse(rel_str) else {
            continue;
        };
        if !workspace.allows(&rel)
            || !is_parent_dirs_allowed(workspace, &work, &rel, &mut dir_cache)
        {
            continue;
        }
        if !matches!(head_mode, 0o100644 | 0o100755) {
            return Ok(None);
        }
        porcelain_entries.insert(rel_str.clone(), format!("D  {rel_str}\n"));
        if diff {
            staged_candidates.insert(rel_str.clone(), (Some(head_blob_oid), None));
        }
    }

    let mut tracked = Vec::new();
    for (rel_str, entry) in &index_entries {
        if !matches_target(rel_str) {
            continue;
        }
        if !is_simple_ascii_path(rel_str) {
            return Ok(None);
        }
        let Ok(rel) = Relative::parse(rel_str) else {
            continue;
        };
        if !workspace.allows(&rel)
            || !is_parent_dirs_allowed(workspace, &work, &rel, &mut dir_cache)
        {
            continue;
        }
        check_cancel(cancel)?;
        let x = match head_files.get(rel_str) {
            None => {
                if diff {
                    staged_candidates.insert(rel_str.clone(), (None, Some(entry.oid)));
                }
                'A'
            }
            Some(&(head_mode, head_oid)) => {
                if !matches!(head_mode, 0o100644 | 0o100755) || head_mode != entry.mode {
                    return Ok(None);
                }
                if head_oid != entry.oid {
                    if diff {
                        staged_candidates
                            .insert(rel_str.clone(), (Some(head_oid), Some(entry.oid)));
                    }
                    'M'
                } else {
                    ' '
                }
            }
        };

        tracked.push((rel_str, entry, rel, x));
    }

    let inspect = |parent: &mut Option<(String, paths::Directory)>,
                   (_, entry, rel, _): &(&String, &IndexEntry, Relative, char)| {
        check_cancel(cancel)?;
        if entry.assume_valid {
            return Ok(WorktreeState::Clean);
        }
        inspect_worktree_entry(
            workspace,
            rel,
            parent,
            entry,
            config.autocrlf,
            index_mtime_unix_sec,
        )
    };
    let states: Vec<_> = match readers {
        Some(pool) if tracked.len() > 1 => {
            pool.install(|| tracked.par_iter().map_init(|| None, inspect).collect())
        }
        _ => {
            let mut parent = None;
            tracked
                .iter()
                .map(|item| inspect(&mut parent, item))
                .collect()
        }
    };
    for ((rel_str, entry, _, x), state) in tracked.iter().zip(states) {
        let y = match state? {
            WorktreeState::Clean => ' ',
            WorktreeState::Deleted => {
                if diff {
                    unstaged_candidates.insert((*rel_str).clone(), (entry.oid, None));
                }
                'D'
            }
            WorktreeState::Modified(normalized_bytes) => {
                if diff {
                    unstaged_candidates
                        .insert((*rel_str).clone(), (entry.oid, Some(normalized_bytes)));
                }
                'M'
            }
            WorktreeState::Unsupported => return Ok(None),
        };
        if *x != ' ' || y != ' ' {
            porcelain_entries.insert((*rel_str).clone(), format!("{x}{y} {rel_str}\n"));
        }
    }

    for rel_str in untracked {
        let lookup = rel_str.strip_suffix('/').unwrap_or(&rel_str);
        if !is_simple_ascii_path(lookup) {
            return Ok(None);
        }
        let Ok(rel) = Relative::parse(lookup) else {
            continue;
        };
        if !workspace.allows(&rel)
            || !is_parent_dirs_allowed(workspace, &work, &rel, &mut dir_cache)
        {
            continue;
        }
        porcelain_entries
            .entry(rel_str.clone())
            .or_insert_with(|| format!("?? {rel_str}\n"));
    }

    let mut porcelain = String::new();
    let mut status_truncated = false;
    for line in porcelain_entries.values() {
        if porcelain.len() + line.len() > GIT_CAPTURE_LIMIT {
            status_truncated = true;
            break;
        }
        porcelain.push_str(line);
    }

    let excluded_directories: Vec<String> = excluded_dirs.into_iter().collect();
    let mut result = json!({
        "porcelain": porcelain,
        "truncated": status_truncated,
        "excluded_directories": excluded_directories,
    });
    if diff {
        let (staged, staged_truncated) =
            match format_diff_map(&mut objects, &staged_candidates, DiffSource::Staged)? {
                Some(res) => res,
                None => return Ok(None),
            };
        let (unstaged, unstaged_truncated) =
            match format_diff_map(&mut objects, &unstaged_candidates, DiffSource::Unstaged)? {
                Some(res) => res,
                None => return Ok(None),
            };
        result["staged"] = staged.into();
        result["unstaged"] = unstaged.into();
        let any_truncated = status_truncated || staged_truncated || unstaged_truncated;
        result["truncated"] = any_truncated.into();
        if any_truncated {
            result["git_capture"] = json!({
                "limit_bytes": GIT_CAPTURE_LIMIT,
                "status_truncated": status_truncated,
                "staged_truncated": staged_truncated,
                "unstaged_truncated": unstaged_truncated,
                "file": file.map(Relative::text),
            });
        }
    } else if status_truncated {
        result["git_capture"] = json!({
            "limit_bytes": GIT_CAPTURE_LIMIT,
            "status_truncated": true,
            "staged_truncated": false,
            "unstaged_truncated": false,
            "file": file.map(Relative::text),
        });
    }

    Ok(Some(result))
}

#[derive(Clone, Copy)]
enum DiffSource {
    Staged,
    Unstaged,
}

fn format_diff_map<T>(
    objects: &mut ObjectStore,
    entries: &BTreeMap<String, T>,
    kind: DiffSource,
) -> Result<Option<(String, bool)>>
where
    T: DiffPair,
{
    let mut out = String::new();
    let mut truncated = false;
    for (path, pair) in entries {
        let Some((old_bytes, new_bytes)) = pair.resolve(objects)? else {
            return Ok(None);
        };
        if old_bytes.as_deref().is_some_and(is_binary)
            || new_bytes.as_deref().is_some_and(is_binary)
        {
            return Ok(None);
        }
        let old_str = match old_bytes.as_deref() {
            Some(bytes) => match std::str::from_utf8(bytes) {
                Ok(text) => Some(text),
                Err(_) => return Ok(None),
            },
            None => None,
        };
        let new_str = match new_bytes.as_deref() {
            Some(bytes) => match std::str::from_utf8(bytes) {
                Ok(text) => Some(text),
                Err(_) => return Ok(None),
            },
            None => None,
        };
        if old_str == new_str {
            continue;
        }
        let status = match (old_str.is_some(), new_str.is_some()) {
            (false, true) => RunFileStatus::Created,
            (true, false) => RunFileStatus::Deleted,
            _ => RunFileStatus::Modified,
        };
        let body = consolidated_unified_diff(
            old_str.map(|_| path.as_str()),
            new_str.map(|_| path.as_str()),
            old_str,
            new_str,
        );
        if body.is_empty() {
            continue;
        }
        let section = format_git_patch_section(path, status, &body);
        if out.len() + section.len() > GIT_CAPTURE_LIMIT {
            truncated = true;
            break;
        }
        out.push_str(&section);
    }
    let _ = kind;
    Ok(Some((out, truncated)))
}

type ResolvedDiffPair = Option<(Option<Vec<u8>>, Option<Vec<u8>>)>;

trait DiffPair {
    fn resolve(&self, objects: &mut ObjectStore) -> Result<ResolvedDiffPair>;
}

impl DiffPair for (Option<[u8; 20]>, Option<[u8; 20]>) {
    fn resolve(&self, objects: &mut ObjectStore) -> Result<ResolvedDiffPair> {
        let old = match self.0 {
            Some(oid) => match objects.read_blob(oid)? {
                Some(bytes) => Some(bytes),
                None => return Ok(None),
            },
            None => None,
        };
        let new = match self.1 {
            Some(oid) => match objects.read_blob(oid)? {
                Some(bytes) => Some(bytes),
                None => return Ok(None),
            },
            None => None,
        };
        Ok(Some((old, new)))
    }
}

impl DiffPair for ([u8; 20], Option<Vec<u8>>) {
    fn resolve(&self, objects: &mut ObjectStore) -> Result<ResolvedDiffPair> {
        let old = match objects.read_blob(self.0)? {
            Some(bytes) => Some(bytes),
            None => return Ok(None),
        };
        Ok(Some((old, self.1.clone())))
    }
}

fn is_binary(bytes: &[u8]) -> bool {
    memchr::memchr(0, bytes).is_some()
}

fn is_simple_ascii_path(path: &str) -> bool {
    path.bytes()
        .all(|b| (0x20..0x7f).contains(&b) && b != b'"' && b != b'\\')
}

fn is_parent_dirs_allowed(
    workspace: &WorkspaceInner,
    work: &Path,
    rel: &Relative,
    cache: &mut HashMap<PathBuf, bool>,
) -> bool {
    if !workspace.allows(rel) {
        return false;
    }
    let mut cur = work.to_owned();
    let mut parts = rel.parts().peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            break;
        }
        cur.push(part);
        if let Some(&allowed) = cache.get(&cur) {
            if !allowed {
                return false;
            }
            continue;
        }
        if let Ok(meta) = fs::symlink_metadata(&cur) {
            let allowed = meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
                && (!meta.is_dir() || !cur.join(".git").exists());
            if meta.is_dir() {
                cache.insert(cur.clone(), allowed);
            }
            if !allowed {
                return false;
            }
        }
    }
    true
}

fn is_path_allowed(
    workspace: &WorkspaceInner,
    work: &Path,
    rel: &Relative,
    cache: &mut HashMap<PathBuf, bool>,
) -> bool {
    if !workspace.allows(rel) {
        return false;
    }
    let mut cur = work.to_owned();
    for part in rel.parts() {
        cur.push(part);
        if let Some(&allowed) = cache.get(&cur) {
            if !allowed {
                return false;
            }
            continue;
        }
        if let Ok(meta) = fs::symlink_metadata(&cur) {
            let allowed = meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
                && (!meta.is_dir() || !cur.join(".git").exists());
            if meta.is_dir() {
                cache.insert(cur.clone(), allowed);
            }
            if !allowed {
                return false;
            }
        }
    }
    true
}

#[derive(Clone, Copy)]
enum AutoCrlf {
    False,
    True,
    Input,
}

struct RepoConfig {
    autocrlf: AutoCrlf,
}

fn read_repo_config_from_bytes(bytes: Option<Vec<u8>>) -> Result<Option<RepoConfig>> {
    let mut autocrlf = AutoCrlf::False;
    let Some(bytes) = bytes else {
        return Ok(None);
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return Ok(None);
    };
    let mut section = String::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') {
            let Some(end) = line.find(']') else {
                return Ok(None);
            };
            section = line[1..end].trim().to_ascii_lowercase();
            if section.starts_with("include")
                || section.starts_with("filter ")
                || section == "extensions"
            {
                return Ok(None);
            }
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let value = v.split('#').next().unwrap_or(v).trim().to_ascii_lowercase();
        if section == "core" {
            match key.as_str() {
                "autocrlf" => {
                    autocrlf = match value.as_str() {
                        "true" | "yes" | "on" | "1" => AutoCrlf::True,
                        "input" => AutoCrlf::Input,
                        "false" | "no" | "off" | "0" => AutoCrlf::False,
                        _ => return Ok(None),
                    };
                }
                "eol" | "attributesfile" | "excludesfile" | "fsmonitor" | "splitindex" => {
                    return Ok(None);
                }
                _ => {}
            }
        }
    }
    Ok(Some(RepoConfig { autocrlf }))
}

fn has_non_empty_gitattributes(
    workspace: &WorkspaceInner,
    root_dir: &paths::Directory,
    path: &Relative,
) -> Result<bool> {
    if read_git_small_file(
        workspace,
        &Relative::parse(".git/info/attributes")?,
        64 * 1024,
    )?
    .is_some_and(|b| !b.is_empty())
    {
        return Ok(true);
    }
    if root_dir.path.join(".gitattributes").exists() {
        return Ok(true);
    }
    let _ = (workspace, path);
    Ok(false)
}

fn read_git_small_file(
    workspace: &WorkspaceInner,
    rel: &Relative,
    limit: usize,
) -> Result<Option<Vec<u8>>> {
    match workspace.root.file_with_size(rel) {
        Ok((_parent, file, size)) => {
            if size as usize > limit {
                return Ok(None);
            }
            Ok(Some(paths::read_sized(&file, size, limit)?))
        }
        Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => Ok(Some(Vec::new())),
        Err(Error::Denied | Error::IsADirectory) => Ok(None),
        Err(e) => Err(e),
    }
}

enum HeadResolution {
    Unborn,
    Commit([u8; 20]),
    Unsupported,
}

fn resolve_head(workspace: &WorkspaceInner, head: &str) -> Result<HeadResolution> {
    if head.is_empty() {
        return Ok(HeadResolution::Unsupported);
    }
    if let Some(oid) = parse_hex_oid(head) {
        return Ok(HeadResolution::Commit(oid));
    }
    let Some(refname) = head.strip_prefix("ref: ") else {
        return Ok(HeadResolution::Unsupported);
    };
    if !refname.starts_with("refs/") || refname.contains("..") {
        return Ok(HeadResolution::Unsupported);
    }
    let rel = Relative::parse(&format!(".git/{refname}"))?;
    match workspace.root.file_with_size(&rel) {
        Ok((_p, f, sz)) if sz <= 256 => {
            let bytes = paths::read_sized(&f, sz, 256)?;
            if let Ok(s) = std::str::from_utf8(&bytes)
                && let Some(oid) = parse_hex_oid(s.trim())
            {
                return Ok(HeadResolution::Commit(oid));
            }
            return Ok(HeadResolution::Unsupported);
        }
        Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {}
        _ => return Ok(HeadResolution::Unsupported),
    }
    if let Some(packed) =
        read_git_small_file(workspace, &Relative::parse(".git/packed-refs")?, 512 * 1024)?
        && let Ok(text) = std::str::from_utf8(&packed)
    {
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with('^') {
                continue;
            }
            if let Some((hex, name)) = line.split_once(' ')
                && name == refname
                && let Some(oid) = parse_hex_oid(hex)
            {
                return Ok(HeadResolution::Commit(oid));
            }
        }
        return Ok(HeadResolution::Unborn);
    }
    Ok(HeadResolution::Unsupported)
}

fn read_index_from_dir(
    workspace: &WorkspaceInner,
    dot_git_dir: &paths::Directory,
) -> Result<Option<(BTreeMap<String, IndexEntry>, u32)>> {
    let (bytes, index_mtime_sec) = match dot_git_dir.open_child_file_with_info(
        &workspace.root,
        std::ffi::OsStr::new("index"),
        windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ
            | windows_sys::Win32::Storage::FileSystem::FILE_SHARE_WRITE
            | windows_sys::Win32::Storage::FileSystem::FILE_SHARE_DELETE,
        true,
    ) {
        Ok((f, info)) => {
            let size = (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow);
            if size as usize > MAX_INDEX_BYTES {
                return Ok(None);
            }
            let win_100ns = (u64::from(info.ftLastWriteTime.dwHighDateTime) << 32)
                | u64::from(info.ftLastWriteTime.dwLowDateTime);
            let modified = win_100ns
                .checked_sub(WINDOWS_TO_UNIX_EPOCH_100NS)
                .map_or(0, |d| (d / 10_000_000) as u32);
            (paths::read_sized(&f, size, MAX_INDEX_BYTES)?, modified)
        }
        Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Some((BTreeMap::new(), 0)));
        }
        Err(_) => return Ok(None),
    };
    parse_index(&bytes, index_mtime_sec)
}

enum WorktreeState {
    Clean,
    Deleted,
    Modified(Vec<u8>),
    Unsupported,
}

fn inspect_worktree_entry(
    workspace: &WorkspaceInner,
    rel: &Relative,
    last_parent: &mut Option<(String, paths::Directory)>,
    entry: &IndexEntry,
    autocrlf: AutoCrlf,
    index_mtime_sec: u32,
) -> Result<WorktreeState> {
    let (parent, name) = rel.text().rsplit_once('/').unwrap_or(("", rel.text()));
    let opened = (|| -> Result<_> {
        if last_parent.as_ref().is_none_or(|(key, _)| key != parent) {
            let (pin, _) = workspace.root.target(rel)?;
            *last_parent = Some((parent.to_owned(), pin));
        }
        let (_, pin) = last_parent.as_ref().expect("pinned parent");
        pin.open_child_file_with_info(
            &workspace.root,
            std::ffi::OsStr::new(name),
            windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ
                | windows_sys::Win32::Storage::FileSystem::FILE_SHARE_WRITE
                | windows_sys::Win32::Storage::FileSystem::FILE_SHARE_DELETE,
            false,
        )
    })();
    let (file, info) = match opened {
        Ok(opened) => opened,
        Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(WorktreeState::Deleted);
        }
        Err(Error::IsADirectory | Error::Denied) => return Ok(WorktreeState::Unsupported),
        Err(e) => return Err(e),
    };
    let size = (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow);
    if size > MAX_COPY_FILE {
        return Ok(WorktreeState::Unsupported);
    }
    let win_100ns = (u64::from(info.ftLastWriteTime.dwHighDateTime) << 32)
        | u64::from(info.ftLastWriteTime.dwLowDateTime);
    if let Some(unix_100ns) = win_100ns.checked_sub(WINDOWS_TO_UNIX_EPOCH_100NS) {
        let mtime_sec = (unix_100ns / 10_000_000) as u32;
        let mtime_nsec = ((unix_100ns % 10_000_000) * 100) as u32;
        let not_racy = index_mtime_sec > 0 && mtime_sec + 1 < index_mtime_sec;
        if not_racy
            && u64::from(entry.file_size) == size
            && entry.mtime_sec == mtime_sec
            && entry.mtime_nsec == mtime_nsec
        {
            return Ok(WorktreeState::Clean);
        }
    }
    let mut bytes = Vec::new();
    let exact = paths::read_exact_into(&file, size as usize, MAX_COPY_FILE as usize, &mut bytes)?;
    if !exact {
        bytes = paths::read(&file, MAX_COPY_FILE as usize)?;
    }
    let raw_oid = git_blob_oid(&bytes);
    let raw_differs = raw_oid != entry.oid;
    let raw_len = bytes.len();
    let normalized = normalize_worktree_bytes(bytes, autocrlf);
    if normalized.len() == raw_len {
        if raw_differs {
            let (_, pin) = last_parent.as_ref().expect("pinned parent");
            pin.verify_child_name(&file, std::ffi::OsStr::new(name))?;
            return Ok(WorktreeState::Modified(normalized));
        }
        return Ok(WorktreeState::Clean);
    }
    if git_blob_oid(&normalized) == entry.oid {
        Ok(WorktreeState::Unsupported)
    } else {
        let (_, pin) = last_parent.as_ref().expect("pinned parent");
        pin.verify_child_name(&file, std::ffi::OsStr::new(name))?;
        Ok(WorktreeState::Modified(normalized))
    }
}

fn normalize_worktree_bytes(bytes: Vec<u8>, autocrlf: AutoCrlf) -> Vec<u8> {
    if matches!(autocrlf, AutoCrlf::False) || memchr::memchr(0, &bytes).is_some() {
        return bytes;
    }
    if !bytes.windows(2).any(|w| w == b"\r\n") {
        return bytes;
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            out.push(b'\n');
            i += 2;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

fn record_excluded_dir(excluded_dirs: &mut BTreeSet<String>, path: &str) {
    if excluded_dirs.len() < MAX_EXCLUDED_DIRECTORIES && !path.is_empty() && path != ".git" {
        excluded_dirs.insert(path.to_owned());
    }
}

#[expect(clippy::too_many_arguments)]
fn collect_untracked(
    workspace: &WorkspaceInner,
    path: &Relative,
    directory: Arc<paths::Directory>,
    index_entries: &BTreeMap<String, IndexEntry>,
    extra_exclude: Option<&CompiledExclude>,
    rules: &mut IgnoreRules<'_>,
    dir_cache: &mut HashMap<PathBuf, bool>,
    excluded_dirs: &mut BTreeSet<String>,
    out: &mut Vec<String>,
    cancel: &CancellationToken,
) -> Result<bool> {
    struct Entry {
        child: Relative,
        is_dir: bool,
    }
    let mut entries = Vec::new();
    let mut presence = DirIgnorePresence::default();
    for raw in fs::read_dir(&directory.path)? {
        check_cancel(cancel)?;
        let raw = raw?;
        let name = raw.file_name();
        let child = path
            .child(&name)
            .map_err(|_| Error::scope(None, "directory entry name is outside allowed scope"))?;
        if !workspace.allows(&child) {
            continue;
        }
        let meta = raw.metadata()?;
        let attrs = meta.file_attributes();
        if attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            if attrs & FILE_ATTRIBUTE_DIRECTORY != 0 {
                record_excluded_dir(excluded_dirs, child.text());
            }
            continue;
        }
        let is_dir = meta.is_dir();
        if !is_dir && let Some(text) = name.to_str() {
            if text.eq_ignore_ascii_case(".gitignore") {
                presence.gitignore = true;
            } else if text.eq_ignore_ascii_case(".ignore") {
                presence.ignore = true;
            }
        }
        entries.push(Entry { child, is_dir });
    }
    if !presence.gitignore && !presence.ignore {
        rules.note_no_rules(path);
    }
    for entry in entries {
        if entry.child.text() == ".git" {
            continue;
        }
        if entry.is_dir {
            let child_path = directory
                .path
                .join(entry.child.parts().next_back().unwrap_or(""));
            let has_nested_git = child_path.join(".git").exists();
            dir_cache.insert(child_path, !has_nested_git);
            if is_git_ignored(workspace, &entry.child, true, rules, extra_exclude)? {
                record_excluded_dir(excluded_dirs, entry.child.text());
                continue;
            }
            if has_nested_git {
                if !index_entries.contains_key(entry.child.text()) {
                    out.push(format!("{}/", entry.child.text()));
                }
                continue;
            }
            if !entry.child.text().is_ascii() {
                return Ok(false);
            }
            let Some(component) = entry.child.parts().next_back() else {
                return Ok(false);
            };
            let child_dir = Arc::new(directory.descend(&workspace.root, component)?);
            if !collect_untracked(
                workspace,
                &entry.child,
                child_dir,
                index_entries,
                extra_exclude,
                rules,
                dir_cache,
                excluded_dirs,
                out,
                cancel,
            )? {
                return Ok(false);
            }
        } else {
            if !index_entries.contains_key(entry.child.text())
                && !is_git_ignored(workspace, &entry.child, false, rules, extra_exclude)?
            {
                out.push(entry.child.text().to_owned());
            }
        }
    }
    Ok(true)
}

enum ExcludeMatcher {
    Glob(globset::GlobMatcher),
    Simple(String),
}

struct ExcludeRule {
    matcher: ExcludeMatcher,
    anchored: bool,
    dir_only: bool,
    negate: bool,
}

struct CompiledExclude(Vec<ExcludeRule>);

impl CompiledExclude {
    fn compile(text: &str) -> Self {
        let mut rules = Vec::new();
        for raw in text.lines() {
            let line = raw.trim_end();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let negate = line.starts_with('!');
            let pat = line.strip_prefix('!').unwrap_or(line);
            let dir_only = pat.ends_with('/');
            let pat = pat.strip_suffix('/').unwrap_or(pat);
            let anchored = pat.contains('/');
            let pat = pat.strip_prefix('/').unwrap_or(pat);
            let matcher = match globset::GlobBuilder::new(pat)
                .literal_separator(true)
                .backslash_escape(true)
                .build()
            {
                Ok(glob) => ExcludeMatcher::Glob(glob.compile_matcher()),
                Err(_) => ExcludeMatcher::Simple(pat.to_owned()),
            };
            rules.push(ExcludeRule {
                matcher,
                anchored,
                dir_only,
                negate,
            });
        }
        Self(rules)
    }

    fn matches(&self, rel_path: &str, is_dir: bool) -> bool {
        let mut ignored = false;
        let basename = rel_path.rsplit('/').next().unwrap_or(rel_path);
        for rule in &self.0 {
            if rule.dir_only && !is_dir {
                continue;
            }
            let target = if rule.anchored { rel_path } else { basename };
            let hit = match &rule.matcher {
                ExcludeMatcher::Glob(matcher) => matcher.is_match(target),
                ExcludeMatcher::Simple(pat) => glob_match_simple(pat, target),
            };
            if hit {
                ignored = !rule.negate;
            }
        }
        ignored
    }
}

fn is_path_or_ancestor_git_ignored(
    workspace: &WorkspaceInner,
    path: &Relative,
    is_dir: bool,
    rules: &mut IgnoreRules<'_>,
    extra_exclude: Option<&CompiledExclude>,
) -> Result<bool> {
    if path.text() == "." {
        return Ok(false);
    }
    let parts: Vec<&str> = path.parts().collect();
    let mut prefix = String::new();
    for (index, part) in parts.iter().enumerate() {
        if index > 0 {
            prefix.push('/');
        }
        prefix.push_str(part);
        let current_is_dir = if index + 1 == parts.len() {
            is_dir
        } else {
            true
        };
        let rel = Relative::parse(&prefix)?;
        if is_git_ignored(workspace, &rel, current_is_dir, rules, extra_exclude)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn is_git_ignored(
    _workspace: &WorkspaceInner,
    path: &Relative,
    is_dir: bool,
    rules: &mut IgnoreRules<'_>,
    extra_exclude: Option<&CompiledExclude>,
) -> Result<bool> {
    if rules.ignored(path, is_dir)? {
        return Ok(true);
    }
    if let Some(exclude) = extra_exclude {
        return Ok(exclude.matches(path.text(), is_dir));
    }
    Ok(false)
}

fn glob_match_simple(pattern: &str, text: &str) -> bool {
    if pattern == text {
        return true;
    }
    if let Some(suffix) = pattern.strip_prefix('*')
        && !suffix.contains(['*', '?', '['])
    {
        return text.ends_with(suffix);
    }
    if let Some(prefix) = pattern.strip_suffix('*')
        && !prefix.contains(['*', '?', '['])
    {
        return text.starts_with(prefix);
    }
    false
}
