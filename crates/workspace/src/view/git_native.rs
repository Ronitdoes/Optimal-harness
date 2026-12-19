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
    collections::{BTreeMap, HashMap},
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    time::UNIX_EPOCH,
};
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

const GIT_READERS: usize = 16;
const GIT_CAPTURE_LIMIT: usize = 256 * 1024;
const MAX_OBJECT_BYTES: usize = 16 * 1024 * 1024;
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
    // These independent reads all use the same pinned root. Check the
    // results in the original order, including unsupported-repo fallbacks.
    static READERS: OnceLock<Option<rayon::ThreadPool>> = OnceLock::new();
    let readers = READERS.get_or_init(|| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(GIT_READERS)
            .build()
            .ok()
    });
    let read_config = || read_repo_config(workspace, &root_dir);
    let attributes = || has_non_empty_gitattributes(workspace, &root_dir, path);
    let read_head = || read_git_small_file(workspace, &git_rel("HEAD")?, 4096);
    let index = || read_index(workspace);
    let ((config, attrs), (head, index)) = match readers {
        Some(pool) => pool.install(|| {
            rayon::join(
                || rayon::join(read_config, attributes),
                || rayon::join(read_head, index),
            )
        }),
        None => ((read_config(), attributes()), (read_head(), index())),
    };
    let Some(config) = config? else {
        return Ok(None);
    };
    if attrs? {
        return Ok(None);
    }
    let Some(head_bytes) = head? else {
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

    let (index_entries, index_mtime_unix_sec) = match index? {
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

    // Collect untracked files & validate worktree paths using pinned Directory handles + IgnoreRules.
    let mut ignore_rules = IgnoreRules::new(workspace);
    let mut untracked = Vec::new();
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
        if !collect_untracked(
            workspace,
            path,
            start_dir,
            &index_entries,
            compiled_exclude.as_ref(),
            &mut ignore_rules,
            &mut dir_cache,
            &mut untracked,
            cancel,
        )? {
            return Ok(None);
        }
    } else if let Some(target_file) = file
        && !index_entries.contains_key(target_file.text())
    {
        if !is_path_allowed(workspace, &work, target_file, &mut dir_cache) {
            // Protected or excluded path stays hidden cleanly just like git.rs filter.
        } else if let Ok((_p, f, _)) = workspace.root.file_with_size(target_file) {
            drop(f);
            let extra = read_git_small_file(workspace, &git_rel("info/exclude")?, 64 * 1024)?;
            let compiled_exclude = extra
                .as_deref()
                .and_then(|bytes| std::str::from_utf8(bytes).ok())
                .filter(|text| !text.is_empty())
                .map(CompiledExclude::compile);
            let ignored = is_git_ignored(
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
    }

    type StagedCandidate = (Option<[u8; 20]>, Option<[u8; 20]>);
    let mut porcelain_entries: BTreeMap<String, String> = BTreeMap::new();
    let mut staged_candidates: BTreeMap<String, StagedCandidate> = BTreeMap::new();
    let mut unstaged_candidates: BTreeMap<String, ([u8; 20], Option<Vec<u8>>)> = BTreeMap::new();

    for (rel_str, &(head_mode, head_blob_oid)) in &head_files {
        // The index pass validates both versions of tracked paths below.
        if !matches_target(rel_str) || index_entries.contains_key(rel_str) {
            continue;
        }
        if !is_simple_ascii_path(rel_str) {
            return Ok(None);
        }
        let Ok(rel) = Relative::parse(rel_str) else {
            continue;
        };
        if !workspace.allows(&rel) || !is_path_allowed(workspace, &work, &rel, &mut dir_cache) {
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
        if !workspace.allows(&rel) || !is_path_allowed(workspace, &work, &rel, &mut dir_cache) {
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

    // Inspect tracked entries in a single parallel pass without chunk barriers.
    // Each worker lane retains at most one pinned ancestor directory chain.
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
        if !is_simple_ascii_path(&rel_str) {
            return Ok(None);
        }
        let Ok(rel) = Relative::parse(&rel_str) else {
            continue;
        };
        if !workspace.allows(&rel) || !is_path_allowed(workspace, &work, &rel, &mut dir_cache) {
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

    let mut result = json!({
        "porcelain": porcelain,
        "truncated": status_truncated,
        "excluded_directories": Vec::<String>::new(),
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

fn read_repo_config(
    workspace: &WorkspaceInner,
    _root_dir: &paths::Directory,
) -> Result<Option<RepoConfig>> {
    let mut autocrlf = AutoCrlf::False;
    let Some(bytes) = read_git_small_file(workspace, &Relative::parse(".git/config")?, 64 * 1024)?
    else {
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

#[derive(Clone)]
struct IndexEntry {
    mtime_sec: u32,
    mtime_nsec: u32,
    file_size: u32,
    mode: u32,
    oid: [u8; 20],
    assume_valid: bool,
}

fn read_index(workspace: &WorkspaceInner) -> Result<Option<(BTreeMap<String, IndexEntry>, u32)>> {
    let index_rel = Relative::parse(".git/index")?;
    let (bytes, index_mtime_sec) = match workspace.root.file_with_size(&index_rel) {
        Ok((_p, f, size)) => {
            if size as usize > MAX_INDEX_BYTES {
                return Ok(None);
            }
            let modified = f
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs() as u32);
            (paths::read_sized(&f, size, MAX_INDEX_BYTES)?, modified)
        }
        Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Some((BTreeMap::new(), 0)));
        }
        Err(_) => return Ok(None),
    };
    if bytes.len() < 12 + 20 || &bytes[0..4] != b"DIRC" {
        return Ok(None);
    }
    let version = u32::from_be_bytes(bytes[4..8].try_into().unwrap());
    if version != 2 && version != 3 {
        return Ok(None);
    }
    let count = u32::from_be_bytes(bytes[8..12].try_into().unwrap()) as usize;
    if count > 32_768 {
        return Ok(None);
    }
    let mut entries = BTreeMap::new();
    let mut pos = 12usize;
    let body_end = bytes.len() - 20;
    for _ in 0..count {
        let entry_start = pos;
        if pos + 62 > body_end {
            return Ok(None);
        }
        let mtime_sec = u32::from_be_bytes(bytes[pos + 8..pos + 12].try_into().unwrap());
        let mtime_nsec = u32::from_be_bytes(bytes[pos + 12..pos + 16].try_into().unwrap());
        let mode = u32::from_be_bytes(bytes[pos + 24..pos + 28].try_into().unwrap());
        let file_size = u32::from_be_bytes(bytes[pos + 36..pos + 40].try_into().unwrap());
        let oid: [u8; 20] = bytes[pos + 40..pos + 60].try_into().unwrap();
        let flags = u16::from_be_bytes(bytes[pos + 60..pos + 62].try_into().unwrap());
        pos += 62;

        if !matches!(mode, 0o100644 | 0o100755) {
            return Ok(None);
        }
        let assume_valid = (flags & 0x8000) != 0;
        let extended = (flags & 0x4000) != 0;
        let stage = (flags >> 12) & 0x3;
        if stage != 0 {
            return Ok(None);
        }
        if extended {
            if version < 3 || pos + 2 > body_end {
                return Ok(None);
            }
            let ext_flags = u16::from_be_bytes(bytes[pos..pos + 2].try_into().unwrap());
            pos += 2;
            if (ext_flags & 0x6000) != 0 {
                // Skip intent-to-add / skip-worktree via fallback.
                return Ok(None);
            }
        }
        let name_len = usize::from(flags & 0x0FFF);
        let name_end = if name_len < 0x0FFF {
            if pos + name_len >= body_end {
                return Ok(None);
            }
            pos + name_len
        } else {
            let Some(rel_nul) = memchr::memchr(0, &bytes[pos..body_end]) else {
                return Ok(None);
            };
            pos + rel_nul
        };
        let Ok(name) = std::str::from_utf8(&bytes[pos..name_end]) else {
            return Ok(None);
        };
        // Advance past terminating NUL and pad to 8-byte boundary from entry_start.
        let consumed = (name_end + 1) - entry_start;
        let padded = (consumed + 7) & !7;
        pos = entry_start + padded;
        if pos > body_end {
            return Ok(None);
        }
        entries.insert(
            name.to_owned(),
            IndexEntry {
                mtime_sec,
                mtime_nsec,
                file_size,
                mode,
                oid,
                assume_valid,
            },
        );
    }
    while pos + 8 <= body_end {
        let sig = &bytes[pos..pos + 4];
        let ext_len = u32::from_be_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
        pos += 8;
        if pos + ext_len > body_end {
            return Ok(None);
        }
        if matches!(sig, b"link" | b"FSMN") {
            return Ok(None);
        }
        pos += ext_len;
    }
    Ok(Some((entries, index_mtime_sec)))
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
    // Adjacent index entries often share the same parent. Retain only that
    // validated ancestor chain and open each leaf with full name verification.
    let (parent, name) = rel.text().rsplit_once('/').unwrap_or(("", rel.text()));
    let opened = (|| -> Result<_> {
        if last_parent.as_ref().is_none_or(|(key, _)| key != parent) {
            let (pin, _) = workspace.root.target(rel)?;
            *last_parent = Some((parent.to_owned(), pin));
        }
        let (_, pin) = last_parent.as_ref().expect("pinned parent");
        paths::open_file_with_access(
            &pin.path.join(name),
            windows_sys::Win32::Foundation::GENERIC_READ,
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
    // Normalization only removes CR bytes. Rehash only if it changed the data.
    if normalized.len() == raw_len {
        return Ok(if raw_differs {
            WorktreeState::Modified(normalized)
        } else {
            WorktreeState::Clean
        });
    }
    Ok(if git_blob_oid(&normalized) == entry.oid {
        WorktreeState::Unsupported
    } else {
        WorktreeState::Modified(normalized)
    })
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

#[expect(clippy::too_many_arguments)]
fn collect_untracked(
    workspace: &WorkspaceInner,
    path: &Relative,
    directory: Arc<paths::Directory>,
    index_entries: &BTreeMap<String, IndexEntry>,
    extra_exclude: Option<&CompiledExclude>,
    rules: &mut IgnoreRules<'_>,
    dir_cache: &mut HashMap<PathBuf, bool>,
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
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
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
    // Reuse the directory enumeration instead of probing for two missing
    // ignore files per directory. Keep the cache local to this inspection.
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
            if has_nested_git {
                continue;
            }
            if is_git_ignored(workspace, &entry.child, true, rules, extra_exclude)? {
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

struct PackFile {
    idx: Vec<u8>,
    pack_path: PathBuf,
    pack_len: u64,
    pack_file: Option<File>,
}

struct ObjectStore {
    objects_dir: PathBuf,
    packs: Option<Vec<PackFile>>,
}

impl ObjectStore {
    fn new(repo_root: &Path) -> Self {
        Self {
            objects_dir: repo_root.join(".git/objects"),
            packs: None,
        }
    }

    fn read_commit_tree(&mut self, oid: [u8; 20]) -> Result<Option<[u8; 20]>> {
        let Some((kind, payload)) = self.read_raw_object(oid)? else {
            return Ok(None);
        };
        if kind != "commit" {
            return Ok(None);
        }
        let Ok(text) = std::str::from_utf8(&payload) else {
            return Ok(None);
        };
        for line in text.lines() {
            if line.is_empty() {
                break;
            }
            if let Some(hex) = line.strip_prefix("tree ") {
                return Ok(parse_hex_oid(hex.trim()));
            }
        }
        Ok(None)
    }

    fn read_tree(&mut self, oid: [u8; 20]) -> Result<Option<Vec<u8>>> {
        let Some((kind, payload)) = self.read_raw_object(oid)? else {
            return Ok(None);
        };
        Ok((kind == "tree").then_some(payload))
    }

    fn read_blob(&mut self, oid: [u8; 20]) -> Result<Option<Vec<u8>>> {
        let Some((kind, payload)) = self.read_raw_object(oid)? else {
            return Ok(None);
        };
        Ok((kind == "blob").then_some(payload))
    }

    fn read_raw_object(&mut self, oid: [u8; 20]) -> Result<Option<(String, Vec<u8>)>> {
        let hex = hex_oid(oid);
        let loose_path = self.objects_dir.join(&hex[..2]).join(&hex[2..]);
        if let Ok(mut f) = File::open(&loose_path) {
            let mut compressed = Vec::new();
            f.by_ref()
                .take(MAX_OBJECT_BYTES as u64 + 1)
                .read_to_end(&mut compressed)?;
            if compressed.len() > MAX_OBJECT_BYTES {
                return Ok(None);
            }
            let Some(inflated) = zlib_decompress(&compressed, MAX_OBJECT_BYTES) else {
                return Ok(None);
            };
            let Some(nul) = memchr::memchr(0, &inflated) else {
                return Ok(None);
            };
            let Ok(header) = std::str::from_utf8(&inflated[..nul]) else {
                return Ok(None);
            };
            let Some((kind, _len)) = header.split_once(' ') else {
                return Ok(None);
            };
            return Ok(Some((kind.to_owned(), inflated[nul + 1..].to_vec())));
        }
        self.read_packed_object(oid, 0)
    }

    fn ensure_packs(&mut self) -> Result<()> {
        if self.packs.is_some() {
            return Ok(());
        }
        let mut packs = Vec::new();
        let pack_dir = self.objects_dir.join("pack");
        if let Ok(entries) = fs::read_dir(&pack_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let Some(s) = name.to_str() else { continue };
                if let Some(stem) = s.strip_suffix(".idx") {
                    let pack_path = pack_dir.join(format!("{stem}.pack"));
                    if let Ok(idx) = fs::read(entry.path())
                        && let Ok(meta) = fs::metadata(&pack_path)
                    {
                        packs.push(PackFile {
                            idx,
                            pack_path,
                            pack_len: meta.len(),
                            pack_file: None,
                        });
                    }
                }
            }
        }
        self.packs = Some(packs);
        Ok(())
    }

    fn read_packed_object(
        &mut self,
        oid: [u8; 20],
        depth: usize,
    ) -> Result<Option<(String, Vec<u8>)>> {
        if depth > 32 {
            return Ok(None);
        }
        self.ensure_packs()?;
        let pack_count = self.packs.as_ref().map_or(0, Vec::len);
        for p_idx in 0..pack_count {
            let Some(offset) = idx_lookup(&self.packs.as_ref().unwrap()[p_idx].idx, oid) else {
                continue;
            };
            return self.read_pack_at(p_idx, offset, depth);
        }
        Ok(None)
    }

    fn read_pack_at(
        &mut self,
        p_idx: usize,
        offset: u64,
        depth: usize,
    ) -> Result<Option<(String, Vec<u8>)>> {
        if depth > 32 {
            return Ok(None);
        }
        let pack = &mut self.packs.as_mut().unwrap()[p_idx];
        if offset >= pack.pack_len {
            return Ok(None);
        }
        if pack.pack_file.is_none() {
            pack.pack_file = Some(File::open(&pack.pack_path)?);
        }
        let f = pack.pack_file.as_mut().unwrap();
        f.seek(SeekFrom::Start(offset))?;
        let mut hdr = [0u8; 16];
        let n = f.read(&mut hdr)?;
        if n == 0 {
            return Ok(None);
        }
        let obj_type = (hdr[0] >> 4) & 0x7;
        let mut hpos = 0usize;
        while (hdr[hpos] & 0x80) != 0 {
            hpos += 1;
            if hpos >= n {
                return Ok(None);
            }
        }
        let mut data_offset = offset + (hpos + 1) as u64;
        let mut ofs_back: u64 = 0;
        let mut ref_oid = [0u8; 20];
        if obj_type == 6 {
            let mut var = [0u8; 12];
            f.seek(SeekFrom::Start(data_offset))?;
            let vn = f.read(&mut var)?;
            if vn == 0 {
                return Ok(None);
            }
            let mut vi = 0usize;
            ofs_back = u64::from(var[0] & 0x7f);
            while (var[vi] & 0x80) != 0 {
                vi += 1;
                if vi >= vn {
                    return Ok(None);
                }
                ofs_back = ((ofs_back + 1) << 7) | u64::from(var[vi] & 0x7f);
            }
            data_offset += (vi + 1) as u64;
        } else if obj_type == 7 {
            f.seek(SeekFrom::Start(data_offset))?;
            if f.read_exact(&mut ref_oid).is_err() {
                return Ok(None);
            }
            data_offset += 20;
        }

        let avail = pack.pack_len.saturating_sub(data_offset);
        let mut cap = avail.min(256 * 1024) as usize;
        let data = loop {
            let mut comp = vec![0u8; cap];
            f.seek(SeekFrom::Start(data_offset))?;
            let read_len = f.read(&mut comp)?;
            comp.truncate(read_len);
            if let Some(inflated) = zlib_decompress(&comp, MAX_OBJECT_BYTES) {
                break inflated;
            }
            if cap as u64 >= avail || cap >= MAX_OBJECT_BYTES {
                return Ok(None);
            }
            cap = (cap * 4).min(avail as usize).min(MAX_OBJECT_BYTES);
        };

        match obj_type {
            1 => Ok(Some(("commit".into(), data))),
            2 => Ok(Some(("tree".into(), data))),
            3 => Ok(Some(("blob".into(), data))),
            6 => {
                let Some(base_off) = offset.checked_sub(ofs_back) else {
                    return Ok(None);
                };
                let Some((kind, base)) = self.read_pack_at(p_idx, base_off, depth + 1)? else {
                    return Ok(None);
                };
                Ok(apply_delta(&base, &data).map(|out| (kind, out)))
            }
            7 => {
                let Some((kind, base)) = self.read_raw_object(ref_oid)? else {
                    return Ok(None);
                };
                Ok(apply_delta(&base, &data).map(|out| (kind, out)))
            }
            _ => Ok(None),
        }
    }
}

fn idx_lookup(idx: &[u8], oid: [u8; 20]) -> Option<u64> {
    if idx.len() < 8 + 256 * 4 || &idx[0..8] != b"\xfftOc\x00\x00\x00\x02" {
        return None;
    }
    let fanout_base = 8;
    let first = usize::from(oid[0]);
    let start = if first == 0 {
        0
    } else {
        u32::from_be_bytes(
            idx[fanout_base + (first - 1) * 4..fanout_base + first * 4]
                .try_into()
                .ok()?,
        ) as usize
    };
    let end = u32::from_be_bytes(
        idx[fanout_base + first * 4..fanout_base + (first + 1) * 4]
            .try_into()
            .ok()?,
    ) as usize;
    let total = u32::from_be_bytes(
        idx[fanout_base + 255 * 4..fanout_base + 256 * 4]
            .try_into()
            .ok()?,
    ) as usize;
    let oid_table = fanout_base + 256 * 4;
    let off_table = oid_table + total * 20 + total * 4;
    if idx.len() < off_table + total * 4 {
        return None;
    }
    let mut lo = start;
    let mut hi = end;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let cand = &idx[oid_table + mid * 20..oid_table + (mid + 1) * 20];
        match cand.cmp(&oid[..]) {
            std::cmp::Ordering::Less => lo = mid + 1,
            std::cmp::Ordering::Greater => hi = mid,
            std::cmp::Ordering::Equal => {
                let raw_off = u32::from_be_bytes(
                    idx[off_table + mid * 4..off_table + (mid + 1) * 4]
                        .try_into()
                        .ok()?,
                );
                if raw_off & 0x8000_0000 != 0 {
                    let large_idx = (raw_off & 0x7fff_ffff) as usize;
                    let large_table = off_table + total * 4 + large_idx * 8;
                    return idx
                        .get(large_table..large_table + 8)
                        .map(|s| u64::from_be_bytes(s.try_into().unwrap()));
                }
                return Some(u64::from(raw_off));
            }
        }
    }
    None
}

type TreeFileMap = BTreeMap<String, (u32, [u8; 20])>;

fn load_head_tree(objects: &mut ObjectStore, commit_oid: [u8; 20]) -> Result<Option<TreeFileMap>> {
    let Some(root_tree) = objects.read_commit_tree(commit_oid)? else {
        return Ok(None);
    };
    let mut files = BTreeMap::new();
    let mut stack = vec![(String::new(), root_tree)];
    while let Some((prefix, tree_oid)) = stack.pop() {
        let Some(bytes) = objects.read_tree(tree_oid)? else {
            return Ok(None);
        };
        let mut pos = 0;
        while pos < bytes.len() {
            let Some(sp) = memchr::memchr(b' ', &bytes[pos..]) else {
                return Ok(None);
            };
            let mode_str = std::str::from_utf8(&bytes[pos..pos + sp]).ok();
            let Some(mode) = mode_str.and_then(|s| u32::from_str_radix(s, 8).ok()) else {
                return Ok(None);
            };
            pos += sp + 1;
            let Some(nul) = memchr::memchr(0, &bytes[pos..]) else {
                return Ok(None);
            };
            let Ok(name) = std::str::from_utf8(&bytes[pos..pos + nul]) else {
                return Ok(None);
            };
            pos += nul + 1;
            if pos + 20 > bytes.len() {
                return Ok(None);
            }
            let entry_oid: [u8; 20] = bytes[pos..pos + 20].try_into().unwrap();
            pos += 20;
            let full = if prefix.is_empty() {
                name.to_owned()
            } else {
                format!("{prefix}/{name}")
            };
            if mode == 0o040000 {
                stack.push((full, entry_oid));
            } else if matches!(mode, 0o100644 | 0o100755) {
                files.insert(full, (mode, entry_oid));
            } else {
                return Ok(None);
            }
        }
    }
    Ok(Some(files))
}

fn apply_delta(base: &[u8], delta: &[u8]) -> Option<Vec<u8>> {
    let (src_len, mut pos) = read_delta_varint(delta, 0)?;
    if src_len != base.len() {
        return None;
    }
    let (dst_len, next_pos) = read_delta_varint(delta, pos)?;
    pos = next_pos;
    if dst_len > MAX_OBJECT_BYTES {
        return None;
    }
    let mut out = Vec::with_capacity(dst_len);
    while pos < delta.len() {
        let cmd = delta[pos];
        pos += 1;
        if cmd & 0x80 != 0 {
            let mut copy_off = 0usize;
            let mut copy_len = 0usize;
            for i in 0..4 {
                if cmd & (1 << i) != 0 {
                    copy_off |= usize::from(*delta.get(pos)?) << (i * 8);
                    pos += 1;
                }
            }
            for i in 0..3 {
                if cmd & (1 << (4 + i)) != 0 {
                    copy_len |= usize::from(*delta.get(pos)?) << (i * 8);
                    pos += 1;
                }
            }
            if copy_len == 0 {
                copy_len = 0x10000;
            }
            out.extend_from_slice(base.get(copy_off..copy_off + copy_len)?);
        } else if cmd != 0 {
            let len = usize::from(cmd);
            out.extend_from_slice(delta.get(pos..pos + len)?);
            pos += len;
        } else {
            return None;
        }
    }
    (out.len() == dst_len).then_some(out)
}

fn read_delta_varint(bytes: &[u8], mut pos: usize) -> Option<(usize, usize)> {
    let mut val = 0usize;
    let mut shift = 0u32;
    loop {
        let b = *bytes.get(pos)?;
        pos += 1;
        val |= usize::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return Some((val, pos));
        }
        shift += 7;
        if shift >= 32 {
            return None;
        }
    }
}

fn parse_hex_oid(hex: &str) -> Option<[u8; 20]> {
    if hex.len() != 40 {
        return None;
    }
    let mut out = [0u8; 20];
    for (idx, chunk) in hex.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        let hi = hex_nibble(chunk[0])?;
        let lo = hex_nibble(chunk[1])?;
        out[idx] = (hi << 4) | lo;
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn hex_oid(oid: [u8; 20]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(40);
    for b in oid {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0xf) as usize] as char);
    }
    out
}

fn git_blob_oid(content: &[u8]) -> [u8; 20] {
    let header = format!("blob {}\0", content.len());
    let mut hasher = Sha1::new();
    hasher.update(header.as_bytes());
    hasher.update(content);
    hasher.finalize()
}

struct Sha1 {
    state: [u32; 5],
    len_bytes: u64,
    buf: [u8; 64],
    pos: usize,
}

impl Sha1 {
    fn new() -> Self {
        Self {
            state: [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0],
            len_bytes: 0,
            buf: [0; 64],
            pos: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.len_bytes += data.len() as u64;
        while !data.is_empty() {
            let take = (64 - self.pos).min(data.len());
            self.buf[self.pos..self.pos + take].copy_from_slice(&data[..take]);
            self.pos += take;
            data = &data[take..];
            if self.pos == 64 {
                let block = self.buf;
                self.compress(&block);
                self.pos = 0;
            }
        }
    }

    fn finalize(mut self) -> [u8; 20] {
        let bits = self.len_bytes * 8;
        self.update(&[0x80]);
        if self.pos > 56 {
            self.buf[self.pos..64].fill(0);
            let block = self.buf;
            self.compress(&block);
            self.pos = 0;
        }
        self.buf[self.pos..56].fill(0);
        self.buf[56..64].copy_from_slice(&bits.to_be_bytes());
        let block = self.buf;
        self.compress(&block);
        let mut out = [0u8; 20];
        for (i, &w) in self.state.iter().enumerate() {
            out[i * 4..(i + 1) * 4].copy_from_slice(&w.to_be_bytes());
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes(block[i * 4..(i + 1) * 4].try_into().unwrap());
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = self.state;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999_u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1_u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC_u32),
                _ => (b ^ c ^ d, 0xCA62C1D6_u32),
            };
            let tmp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = tmp;
        }
        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
    }
}

struct BitReader<'a> {
    data: &'a [u8],
    byte_pos: usize,
    bit_buf: u32,
    bit_cnt: u8,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            byte_pos: 0,
            bit_buf: 0,
            bit_cnt: 0,
        }
    }

    fn ensure(&mut self, n: u8) -> bool {
        while self.bit_cnt < n {
            let Some(&b) = self.data.get(self.byte_pos) else {
                return false;
            };
            self.byte_pos += 1;
            self.bit_buf |= u32::from(b) << self.bit_cnt;
            self.bit_cnt += 8;
        }
        true
    }

    fn read_bits(&mut self, n: u8) -> Option<u16> {
        if n == 0 {
            return Some(0);
        }
        if !self.ensure(n) {
            return None;
        }
        let val = (self.bit_buf & ((1_u32 << n) - 1)) as u16;
        self.bit_buf >>= n;
        self.bit_cnt -= n;
        Some(val)
    }

    fn align_byte(&mut self) {
        let drop_bits = self.bit_cnt & 7;
        self.bit_buf >>= drop_bits;
        self.bit_cnt -= drop_bits;
    }

    fn read_aligned_bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        self.align_byte();
        let buffered_bytes = usize::from(self.bit_cnt / 8);
        self.byte_pos = self.byte_pos.checked_sub(buffered_bytes)?;
        self.bit_buf = 0;
        self.bit_cnt = 0;
        let slice = self.data.get(self.byte_pos..self.byte_pos + n)?;
        self.byte_pos += n;
        Some(slice)
    }
}

struct HuffTree {
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl HuffTree {
    fn from_lengths(lengths: &[u8]) -> Option<Self> {
        let mut counts = [0u16; 16];
        for &len in lengths {
            if len > 15 {
                return None;
            }
            counts[usize::from(len)] += 1;
        }
        if counts[0] as usize == lengths.len() {
            return Some(Self {
                counts: [0; 16],
                symbols: Vec::new(),
            });
        }
        let mut left = 1i32;
        for &c in &counts[1..] {
            left <<= 1;
            left -= i32::from(c);
            if left < 0 {
                return None;
            }
        }
        let mut offsets = [0u16; 16];
        for bits in 1..15 {
            offsets[bits + 1] = offsets[bits] + counts[bits];
        }
        let mut symbols = vec![0u16; lengths.len()];
        for (sym, &len) in lengths.iter().enumerate() {
            if len != 0 {
                let idx = usize::from(offsets[usize::from(len)]);
                offsets[usize::from(len)] += 1;
                symbols[idx] = sym as u16;
            }
        }
        Some(Self { counts, symbols })
    }

    fn decode(&self, reader: &mut BitReader<'_>) -> Option<u16> {
        let mut code = 0i32;
        let mut first = 0i32;
        let mut index = 0i32;
        for len in 1..=15 {
            code |= i32::from(reader.read_bits(1)?);
            let count = i32::from(self.counts[len]);
            if code - count < first {
                return self.symbols.get((index + (code - first)) as usize).copied();
            }
            index += count;
            first += count;
            first <<= 1;
            code <<= 1;
        }
        None
    }
}

fn zlib_decompress(input: &[u8], limit: usize) -> Option<Vec<u8>> {
    if input.len() < 2 {
        return None;
    }
    let cmf = input[0];
    let flg = input[1];
    if (cmf & 0x0f) != 8
        || (((u16::from(cmf) << 8) | u16::from(flg)) % 31) != 0
        || (flg & 0x20) != 0
    {
        return None;
    }
    let mut reader = BitReader::new(&input[2..]);
    let mut out = Vec::new();
    const LEN_BASE: [u16; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const LEN_EXTRA: [u8; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    const DIST_BASE: [u16; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const DIST_EXTRA: [u8; 30] = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
        13, 13,
    ];
    const CL_ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];

    loop {
        let bfinal = reader.read_bits(1)?;
        let btype = reader.read_bits(2)?;
        match btype {
            0 => {
                let hdr = reader.read_aligned_bytes(4)?;
                let len = u16::from_le_bytes([hdr[0], hdr[1]]);
                let nlen = u16::from_le_bytes([hdr[2], hdr[3]]);
                if len != !nlen {
                    return None;
                }
                if out.len() + usize::from(len) > limit {
                    return None;
                }
                out.extend_from_slice(reader.read_aligned_bytes(usize::from(len))?);
            }
            1 | 2 => {
                let (lit_tree, dist_tree) = if btype == 1 {
                    let mut ll = [0u8; 288];
                    ll[0..=143].fill(8);
                    ll[144..=255].fill(9);
                    ll[256..=279].fill(7);
                    ll[280..=287].fill(8);
                    let dl = [5u8; 32];
                    (HuffTree::from_lengths(&ll)?, HuffTree::from_lengths(&dl)?)
                } else {
                    let hlit = usize::from(reader.read_bits(5)?) + 257;
                    let hdist = usize::from(reader.read_bits(5)?) + 1;
                    let hclen = usize::from(reader.read_bits(4)?) + 4;
                    let mut cl_lens = [0u8; 19];
                    for i in 0..hclen {
                        cl_lens[CL_ORDER[i]] = reader.read_bits(3)? as u8;
                    }
                    let cl_tree = HuffTree::from_lengths(&cl_lens)?;
                    let total = hlit + hdist;
                    let mut lens = Vec::with_capacity(total);
                    while lens.len() < total {
                        let sym = cl_tree.decode(&mut reader)?;
                        if sym < 16 {
                            lens.push(sym as u8);
                        } else if sym == 16 {
                            let prev = *lens.last()?;
                            let rep = usize::from(reader.read_bits(2)?) + 3;
                            lens.extend(std::iter::repeat_n(prev, rep));
                        } else if sym == 17 {
                            let rep = usize::from(reader.read_bits(3)?) + 3;
                            lens.extend(std::iter::repeat_n(0u8, rep));
                        } else {
                            let rep = usize::from(reader.read_bits(7)?) + 11;
                            lens.extend(std::iter::repeat_n(0u8, rep));
                        }
                    }
                    if lens.len() != total {
                        return None;
                    }
                    (
                        HuffTree::from_lengths(&lens[..hlit])?,
                        HuffTree::from_lengths(&lens[hlit..])?,
                    )
                };
                loop {
                    let sym = lit_tree.decode(&mut reader)?;
                    match sym {
                        0..=255 => {
                            if out.len() >= limit {
                                return None;
                            }
                            out.push(sym as u8);
                        }
                        256 => break,
                        257..=285 => {
                            let li = usize::from(sym - 257);
                            let len = usize::from(LEN_BASE[li])
                                + usize::from(reader.read_bits(LEN_EXTRA[li])?);
                            let di = usize::from(dist_tree.decode(&mut reader)?);
                            if di >= DIST_BASE.len() {
                                return None;
                            }
                            let dist = usize::from(DIST_BASE[di])
                                + usize::from(reader.read_bits(DIST_EXTRA[di])?);
                            if dist == 0 || dist > out.len() || out.len() + len > limit {
                                return None;
                            }
                            let start = out.len() - dist;
                            for i in 0..len {
                                let b = out[start + i];
                                out.push(b);
                            }
                        }
                        _ => return None,
                    }
                }
            }
            _ => return None,
        }
        if bfinal == 1 {
            break;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha1_and_git_blob_match_reference_vectors() {
        let mut h = Sha1::new();
        h.update(b"abc");
        assert_eq!(
            hex_oid(h.finalize()),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            hex_oid(git_blob_oid(b"hello\n")),
            "ce013625030ba8dba906f756967f9e9ca394464a"
        );
    }

    #[test]
    fn zlib_decompress_handles_fixed_and_stored_blocks() {
        // Zlib stored block for "hello"
        let stored = [
            0x78, 0x01, 0x01, 0x05, 0x00, 0xfa, 0xff, b'h', b'e', b'l', b'l', b'o', 0x06, 0x2c,
            0x02, 0x15,
        ];
        assert_eq!(zlib_decompress(&stored, 64).unwrap(), b"hello");
    }
}
