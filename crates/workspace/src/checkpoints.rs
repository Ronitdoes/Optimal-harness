//! Harness-level workspace change tracking, snapshot policy, rename pairing, and transactional undo.

use super::{
    Error, Mutation, Result, Workspace, WorkspaceGrant, WorkspaceInner, WorkspacePrograms, files,
    paths::{MAX_FILE, Relative, Root},
};
use optimal_core::presentation::diff::{
    RunEditFile, RunFileStatus, consolidated_unified_diff, counts as patch_counts,
    format_git_patch_section, format_rename_patch_section,
};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet, VecDeque},
    fs::{self, File},
    io::{self, Read},
    path::PathBuf,
    time::UNIX_EPOCH,
};
use tokio_util::sync::CancellationToken;

pub(super) const MAX_TEXT_SNAPSHOT: usize = MAX_FILE;
pub(super) const MAX_BINARY_SNAPSHOT: usize = 256 * 1024;
const MAX_WALK_ENTRIES: usize = 16_384;
const RENAME_MIN_SIMILARITY_PCT: usize = 60;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum SnapshotData {
    Missing,
    Captured(Vec<u8>),
    Omitted { sha256: String, binary: bool },
}

impl SnapshotData {
    pub(super) fn sha256(&self) -> Option<String> {
        match self {
            Self::Missing => None,
            Self::Captured(bytes) => Some(sha256_hex(bytes)),
            Self::Omitted { sha256, .. } => Some(sha256.clone()),
        }
    }

    pub(super) fn captured(&self) -> Option<&[u8]> {
        match self {
            Self::Captured(bytes) => Some(bytes),
            Self::Missing | Self::Omitted { .. } => None,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct PreShellEntry {
    pub(super) len: u64,
    pub(super) modified_nanos: u128,
    pub(super) snapshot: SnapshotData,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UndoConflict {
    pub path: String,
    pub reason: String,
}

#[derive(Clone, Debug)]
pub struct CascadeRestoreEntry {
    pub path: String,
    pub expected_current_sha256: Option<String>,
    pub target_baseline: Option<Vec<u8>>,
    pub snapshot_omitted: bool,
}

pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub(super) fn is_sensitive_component(component: &str) -> bool {
    let lower = component.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        ".git"
            | ".agents"
            | ".codex"
            | ".aws"
            | ".ssh"
            | ".gnupg"
            | ".npmrc"
            | ".pypirc"
            | ".netrc"
            | "_netrc"
            | ".git-credentials"
            | ".env"
            | "id_ed25519"
            | "id_rsa"
            | "credentials.json"
            | ".secrets"
    ) || lower.starts_with(".env.")
        || lower.starts_with("id_rsa.")
        || lower.starts_with("id_ed25519.")
        || lower.ends_with(".pem")
        || lower.ends_with(".key")
        || lower.ends_with(".p12")
        || lower.ends_with(".pfx")
        || lower.starts_with(".optimal-stage-")
        || lower.starts_with(super::paths::RECOVERY_PREFIX)
}

pub(super) fn is_ignored_walk_dir(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        ".git" | ".hg" | ".svn" | "target" | "node_modules" | ".next" | ".venv" | "__pycache__"
    )
}

pub(super) fn is_binary_bytes(bytes: &[u8]) -> bool {
    bytes.contains(&0) || std::str::from_utf8(bytes).is_err()
}

pub(super) fn read_snapshot(root: &Root, path: &Relative) -> Result<SnapshotData> {
    let file = match root.file(path) {
        Ok((_parent, file)) => file,
        Err(Error::Io(err)) if err.kind() == io::ErrorKind::NotFound => {
            return Ok(SnapshotData::Missing);
        }
        Err(Error::Denied) => return Ok(SnapshotData::Missing),
        Err(err) => return Err(err),
    };
    read_snapshot_from_file(&file)
}

fn read_snapshot_from_file(mut file: &File) -> Result<SnapshotData> {
    let meta = file.metadata()?;
    let len = meta.len() as usize;
    if len > MAX_TEXT_SNAPSHOT {
        let mut hasher = Sha256::new();
        let mut head = [0_u8; 4096];
        let first = file.read(&mut head)?;
        let binary = is_binary_bytes(&head[..first]);
        hasher.update(&head[..first]);
        let mut buf = [0_u8; 64 * 1024];
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        return Ok(SnapshotData::Omitted {
            sha256: format!("{:x}", hasher.finalize()),
            binary,
        });
    }

    let mut bytes = Vec::with_capacity(len);
    file.read_to_end(&mut bytes)?;
    let binary = is_binary_bytes(&bytes);
    if binary && bytes.len() > MAX_BINARY_SNAPSHOT {
        return Ok(SnapshotData::Omitted {
            sha256: sha256_hex(&bytes),
            binary: true,
        });
    }
    Ok(SnapshotData::Captured(bytes))
}

fn file_stamp(meta: &fs::Metadata) -> u128 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos())
}

fn walk_manifest_files(
    workspace: &WorkspaceInner,
    cancel: &CancellationToken,
    mut visit: impl FnMut(&str, &Relative, &fs::DirEntry),
) -> Result<()> {
    let mut ignore_rules = super::view::IgnoreRules::new(workspace);
    let mut queue = VecDeque::from([PathBuf::from(workspace.root.display_name())]);
    let mut seen_entries = 0usize;

    while let Some(dir) = queue.pop_front() {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<_> = entries.flatten().collect();
        children.sort_by_key(|e| e.file_name());
        for entry in children {
            seen_entries += 1;
            if seen_entries > MAX_WALK_ENTRIES {
                return Ok(());
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_symlink() {
                continue;
            }
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if is_sensitive_component(name_str) {
                continue;
            }
            let path = entry.path();
            if kind.is_dir() {
                if is_ignored_walk_dir(name_str) {
                    continue;
                }
                let Ok(Some(rel_str)) = workspace.root.relative_name(&path) else {
                    continue;
                };
                let Ok(rel) = workspace.scoped(&rel_str) else {
                    continue;
                };
                if !ignore_rules.ignored(&rel, true).unwrap_or(false) {
                    queue.push_back(path);
                }
                continue;
            }
            if !kind.is_file() {
                continue;
            }
            let Ok(Some(rel_str)) = workspace.root.relative_name(&path) else {
                continue;
            };
            let Ok(rel) = workspace.scoped(&rel_str) else {
                continue;
            };
            if ignore_rules.ignored(&rel, false).unwrap_or(false) {
                continue;
            }
            visit(&rel_str, &rel, &entry);
        }
    }
    Ok(())
}

/// Capture an index (plus policy-bounded baselines) of non-ignored workspace files before a
/// shell command executes so mutations can be tracked across both Git and non-Git workspaces.
pub(super) fn capture_workspace_manifest(
    workspace: &WorkspaceInner,
    cancel: &CancellationToken,
) -> Result<BTreeMap<String, PreShellEntry>> {
    use rayon::prelude::*;
    let mut candidates = Vec::new();
    walk_manifest_files(workspace, cancel, |rel_str, rel, entry| {
        if let Ok(meta) = entry.metadata() {
            candidates.push((
                rel_str.to_owned(),
                rel.clone(),
                meta.len(),
                file_stamp(&meta),
            ));
        }
    })?;
    let manifest: BTreeMap<String, PreShellEntry> = candidates
        .into_par_iter()
        .filter_map(|(rel_str, rel, len, modified_nanos)| {
            let snapshot = read_snapshot(&workspace.root, &rel).ok()?;
            Some((
                rel_str,
                PreShellEntry {
                    len,
                    modified_nanos,
                    snapshot,
                },
            ))
        })
        .collect();
    Ok(manifest)
}

/// Inspect the post-shell workspace against `pre_manifest` and return any baseline changes not
/// already present in `already_tracked`.
pub(super) fn collect_manifest_baselines(
    workspace: &WorkspaceInner,
    pre_manifest: &BTreeMap<String, PreShellEntry>,
    already_tracked: &BTreeSet<String>,
    cancel: &CancellationToken,
) -> Result<BTreeMap<String, Option<Vec<u8>>>> {
    let mut post_files = BTreeMap::new();
    walk_manifest_files(workspace, cancel, |rel_str, _rel, entry| {
        if already_tracked.contains(rel_str) {
            return;
        }
        if let Ok(meta) = entry.metadata() {
            post_files.insert(rel_str.to_owned(), (meta.len(), file_stamp(&meta)));
        }
    })?;

    let mut discovered = BTreeMap::new();
    for (path, (post_len, post_stamp)) in &post_files {
        match pre_manifest.get(path) {
            None => {
                if workspace.scoped(path).is_ok() {
                    discovered.insert(path.clone(), None);
                }
            }
            Some(pre) => {
                if (pre.len != *post_len || pre.modified_nanos != *post_stamp)
                    && let Ok(rel) = workspace.scoped(path)
                    && let Ok(now_snap) = read_snapshot(&workspace.root, &rel)
                    && now_snap.sha256() != pre.snapshot.sha256()
                {
                    discovered.insert(path.clone(), pre.snapshot.captured().map(<[u8]>::to_vec));
                }
            }
        }
    }
    for (path, pre) in pre_manifest {
        if already_tracked.contains(path) || post_files.contains_key(path) {
            continue;
        }
        if workspace.scoped(path).is_ok() {
            discovered.insert(path.clone(), pre.snapshot.captured().map(<[u8]>::to_vec));
        }
    }
    Ok(discovered)
}

pub(super) struct ConsolidatedTurn {
    pub(super) files: Vec<RunEditFile>,
    pub(super) total_added: usize,
    pub(super) total_removed: usize,
    pub(super) combined_diff: String,
}

struct ChangedEntry {
    path: String,
    baseline: SnapshotData,
    current: SnapshotData,
    baseline_bytes: Option<Vec<u8>>,
}

fn line_similarity_pct(a: &[u8], b: &[u8]) -> u8 {
    if a == b {
        return 100;
    }
    let Ok(a_str) = std::str::from_utf8(a) else {
        return 0;
    };
    let Ok(b_str) = std::str::from_utf8(b) else {
        return 0;
    };
    let a_lines: HashSet<&str> = a_str
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let b_lines: HashSet<&str> = b_str
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if a_lines.is_empty() && b_lines.is_empty() {
        return 100;
    }
    let union = a_lines.union(&b_lines).count();
    if union == 0 {
        return 0;
    }
    let inter = a_lines.intersection(&b_lines).count();
    ((inter * 100) / union) as u8
}

/// Consolidate raw per-path `(baseline, current)` pairs into clean per-file diff sections,
/// pairing exact/similar deleted+created pairs into `RunFileStatus::Renamed`.
pub(super) fn consolidate_turn(
    workspace: &WorkspaceInner,
    all_baselines: BTreeMap<String, Option<Vec<u8>>>,
) -> Result<Option<ConsolidatedTurn>> {
    let mut changed = Vec::new();
    for (path, raw_baseline) in all_baselines {
        let Ok(rel) = workspace.scoped(&path) else {
            continue;
        };
        let baseline = match raw_baseline {
            None => SnapshotData::Missing,
            Some(bytes) => {
                let binary = is_binary_bytes(&bytes);
                if binary && bytes.len() > MAX_BINARY_SNAPSHOT {
                    SnapshotData::Omitted {
                        sha256: sha256_hex(&bytes),
                        binary: true,
                    }
                } else {
                    SnapshotData::Captured(bytes)
                }
            }
        };
        let current = read_snapshot(&workspace.root, &rel)?;
        if baseline.sha256() == current.sha256() {
            continue;
        }
        let baseline_bytes = baseline.captured().map(<[u8]>::to_vec);
        changed.push(ChangedEntry {
            path,
            baseline,
            current,
            baseline_bytes,
        });
    }
    if changed.is_empty() {
        return Ok(None);
    }

    let mut deleted_indices = Vec::new();
    let mut created_indices = Vec::new();
    for (idx, item) in changed.iter().enumerate() {
        match (&item.baseline, &item.current) {
            (SnapshotData::Missing, SnapshotData::Captured(_) | SnapshotData::Omitted { .. }) => {
                created_indices.push(idx);
            }
            (SnapshotData::Captured(_) | SnapshotData::Omitted { .. }, SnapshotData::Missing) => {
                deleted_indices.push(idx);
            }
            _ => {}
        }
    }

    let mut paired_deleted: HashSet<usize> = HashSet::new();
    let mut paired_created: HashSet<usize> = HashSet::new();
    let mut renames: Vec<(usize, usize, u8)> = Vec::new();
    for &del_idx in &deleted_indices {
        let del_sha = changed[del_idx].baseline.sha256();
        let mut best: Option<(usize, u8)> = None;
        for &cre_idx in &created_indices {
            if paired_created.contains(&cre_idx) {
                continue;
            }
            if del_sha.is_some() && del_sha == changed[cre_idx].current.sha256() {
                best = Some((cre_idx, 100));
                break;
            }
            if let (Some(a), Some(b)) = (
                changed[del_idx].baseline.captured(),
                changed[cre_idx].current.captured(),
            ) {
                let sim = line_similarity_pct(a, b);
                if sim as usize >= RENAME_MIN_SIMILARITY_PCT
                    && best.is_none_or(|(_, best_sim)| sim > best_sim)
                {
                    best = Some((cre_idx, sim));
                }
            }
        }
        if let Some((cre_idx, sim)) = best {
            paired_deleted.insert(del_idx);
            paired_created.insert(cre_idx);
            renames.push((del_idx, cre_idx, sim));
        }
    }

    let mut files = Vec::new();
    let mut total_added = 0usize;
    let mut total_removed = 0usize;
    let mut combined_diff = String::new();

    for (del_idx, cre_idx, sim) in renames {
        let old = &changed[del_idx];
        let new = &changed[cre_idx];
        let base_bytes = old.baseline_bytes.as_deref();
        let cur_bytes = new.current.captured();
        let base_text = base_bytes
            .and_then(|b| std::str::from_utf8(b).ok())
            .filter(|s| !s.contains('\0'));
        let cur_text = cur_bytes
            .and_then(|b| std::str::from_utf8(b).ok())
            .filter(|s| !s.contains('\0'));
        let binary = matches!(
            (&old.baseline, &new.current),
            (SnapshotData::Omitted { binary: true, .. }, _)
                | (_, SnapshotData::Omitted { binary: true, .. })
        ) || base_bytes.is_some_and(is_binary_bytes)
            || cur_bytes.is_some_and(is_binary_bytes);
        let snapshot_omitted = matches!(old.baseline, SnapshotData::Omitted { .. })
            || matches!(new.current, SnapshotData::Omitted { .. });
        let body_patch = if let (Some(old_t), Some(new_t)) = (base_text, cur_text) {
            if old_t == new_t {
                String::new()
            } else {
                consolidated_unified_diff(
                    Some(&old.path),
                    Some(&new.path),
                    Some(old_t),
                    Some(new_t),
                )
            }
        } else {
            String::new()
        };
        let section = format_rename_patch_section(&old.path, &new.path, sim, &body_patch);
        let counts = patch_counts(&section).unwrap_or_default();
        total_added += counts.added;
        total_removed += counts.removed;
        combined_diff.push_str(&section);
        files.push(RunEditFile {
            path: new.path.clone(),
            old_path: Some(old.path.clone()),
            added: counts.added,
            removed: counts.removed,
            status: RunFileStatus::Renamed,
            pre_sha256: old.baseline.sha256(),
            post_sha256: new.current.sha256(),
            binary,
            snapshot_omitted,
        });
    }

    for (idx, item) in changed.iter().enumerate() {
        if paired_deleted.contains(&idx) || paired_created.contains(&idx) {
            continue;
        }
        let status = match (&item.baseline, &item.current) {
            (SnapshotData::Missing, _) => RunFileStatus::Created,
            (_, SnapshotData::Missing) => RunFileStatus::Deleted,
            _ => RunFileStatus::Modified,
        };
        let base_bytes = item.baseline.captured();
        let cur_bytes = item.current.captured();
        let binary = matches!(
            (&item.baseline, &item.current),
            (SnapshotData::Omitted { binary: true, .. }, _)
                | (_, SnapshotData::Omitted { binary: true, .. })
        ) || base_bytes.is_some_and(is_binary_bytes)
            || cur_bytes.is_some_and(is_binary_bytes);
        let snapshot_omitted = matches!(item.baseline, SnapshotData::Omitted { .. })
            || matches!(item.current, SnapshotData::Omitted { .. });
        let base_text = base_bytes
            .and_then(|b| std::str::from_utf8(b).ok())
            .filter(|s| !s.contains('\0'));
        let cur_text = cur_bytes
            .and_then(|b| std::str::from_utf8(b).ok())
            .filter(|s| !s.contains('\0'));
        let (section, added, removed) = if !binary
            && (status == RunFileStatus::Created && cur_text.is_some()
                || status == RunFileStatus::Deleted && base_text.is_some()
                || status == RunFileStatus::Modified && base_text.is_some() && cur_text.is_some())
        {
            let old_p = base_text.map(|_| item.path.as_str());
            let new_p = cur_text.map(|_| item.path.as_str());
            let patch = consolidated_unified_diff(old_p, new_p, base_text, cur_text);
            let section = format_git_patch_section(&item.path, status, &patch);
            let counts = patch_counts(&section).unwrap_or_default();
            (section, counts.added, counts.removed)
        } else if snapshot_omitted && !binary {
            let section = format!(
                "diff --git a/{p} b/{p}\nLarge text file changed (snapshot omitted)\n",
                p = item.path
            );
            (section, 0, 0)
        } else {
            let section = format!(
                "diff --git a/{p} b/{p}\nBinary files differ\n",
                p = item.path
            );
            (section, 0, 0)
        };
        total_added += added;
        total_removed += removed;
        combined_diff.push_str(&section);
        files.push(RunEditFile {
            path: item.path.clone(),
            old_path: None,
            added,
            removed,
            status,
            pre_sha256: item.baseline.sha256(),
            post_sha256: item.current.sha256(),
            binary,
            snapshot_omitted,
        });
    }

    if files.is_empty() {
        Ok(None)
    } else {
        Ok(Some(ConsolidatedTurn {
            files,
            total_added,
            total_removed,
            combined_diff,
        }))
    }
}

pub async fn preview_undo_conflicts(
    root_path: PathBuf,
    grant: WorkspaceGrant,
    entries: Vec<CascadeRestoreEntry>,
) -> anyhow::Result<Vec<UndoConflict>> {
    tokio::task::spawn_blocking(move || {
        let workspace = Workspace::open(&root_path, grant, WorkspacePrograms::default())?.0;
        Ok(collect_undo_conflicts(&workspace, &entries))
    })
    .await?
}

fn collect_undo_conflicts(
    workspace: &WorkspaceInner,
    entries: &[CascadeRestoreEntry],
) -> Vec<UndoConflict> {
    let mut conflicts = Vec::new();
    for entry in entries {
        if entry.snapshot_omitted {
            conflicts.push(UndoConflict {
                path: entry.path.clone(),
                reason: "Pre-turn snapshot was omitted by safety/size policy.".into(),
            });
            continue;
        }
        let Ok(rel) = workspace.scoped(&entry.path) else {
            conflicts.push(UndoConflict {
                path: entry.path.clone(),
                reason: "Path is outside the workspace grant or protected by policy.".into(),
            });
            continue;
        };
        match read_snapshot(&workspace.root, &rel) {
            Ok(current) => {
                let current_sha = current.sha256();
                if current_sha != entry.expected_current_sha256 {
                    let reason = match (&entry.expected_current_sha256, &current_sha) {
                        (Some(_), None) => "File was deleted outside the agent.".to_owned(),
                        (None, Some(_)) => {
                            "File was created externally after the checkpoint.".to_owned()
                        }
                        (Some(_), Some(_)) => {
                            "File was modified externally after the checkpoint.".to_owned()
                        }
                        (None, None) => unreachable!(),
                    };
                    conflicts.push(UndoConflict {
                        path: entry.path.clone(),
                        reason,
                    });
                }
            }
            Err(error) => {
                conflicts.push(UndoConflict {
                    path: entry.path.clone(),
                    reason: format!("Unable to inspect file: {error}"),
                });
            }
        }
    }
    conflicts
}

/// Apply multi-file rollback transactionally: verify all conflicts before writing, capture
/// in-memory backups of every touched path, and automatically restore already-written files in
/// reverse order if any OS/locking error occurs mid-flight.
pub async fn execute_cascade_undo(
    root_path: PathBuf,
    grant: WorkspaceGrant,
    entries: Vec<CascadeRestoreEntry>,
) -> anyhow::Result<()> {
    tokio::task::spawn_blocking(move || {
        let workspace = Workspace::open(&root_path, grant, WorkspacePrograms::default())?.0;
        let mut mutation = Mutation::default();
        mutation.acquire(&workspace.root)?;
        let cancel = CancellationToken::new();

        let conflicts = collect_undo_conflicts(&workspace, &entries);
        if let Some(first) = conflicts.first() {
            if conflicts.len() == 1 {
                anyhow::bail!("Cannot undo '{}': {}", first.path, first.reason);
            }
            anyhow::bail!(
                "Cannot undo {} files due to external changes (first: '{}': {}).",
                conflicts.len(),
                first.path,
                first.reason
            );
        }

        let mut prepared = Vec::with_capacity(entries.len());
        let mut pre_undo_backups = Vec::with_capacity(entries.len());
        for entry in entries {
            let rel = workspace.scoped(&entry.path)?;
            let current = match read_snapshot(&workspace.root, &rel)? {
                SnapshotData::Missing => None,
                SnapshotData::Captured(bytes) => Some(bytes),
                SnapshotData::Omitted { .. } => {
                    anyhow::bail!(
                        "Cannot undo '{}': current file exceeds rollback recovery limit.",
                        entry.path
                    );
                }
            };
            pre_undo_backups.push((rel.clone(), entry.path.clone(), current));
            prepared.push((rel, entry.path, entry.target_baseline));
        }

        for (applied_count, (rel, display_path, baseline)) in prepared.iter().enumerate() {
            let outcome = match baseline {
                Some(bytes) => files::restore_bytes(&workspace.root, rel, bytes, &cancel),
                None => files::remove_file(&workspace.root, rel, &cancel),
            };
            if let Err(apply_err) = outcome {
                let mut recovery_failures = Vec::new();
                for (prev_rel, prev_path, prev_bytes) in pre_undo_backups[..applied_count].iter().rev() {
                    let rec = match prev_bytes {
                        Some(bytes) => files::restore_bytes(&workspace.root, prev_rel, bytes, &cancel),
                        None => files::remove_file(&workspace.root, prev_rel, &cancel),
                    };
                    if let Err(err) = rec {
                        recovery_failures.push(format!("{prev_path}: {err}"));
                    }
                }
                if recovery_failures.is_empty() {
                    anyhow::bail!(
                        "Undo failed on '{display_path}' ({apply_err}); all prior changes in this rollback were safely reverted."
                    );
                }
                anyhow::bail!(
                    "Undo failed on '{display_path}' ({apply_err}); partial recovery failed on: {}",
                    recovery_failures.join("; ")
                );
            }
        }
        Ok(())
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::WorkspaceGrant;
    use tempfile::tempdir;

    #[test]
    fn non_git_manifest_tracks_create_modify_delete_and_rename() {
        let temp = tempdir().unwrap();
        let root = temp.path();
        fs::write(root.join(".gitignore"), "ignored_dir/\n*.log\n").unwrap();
        fs::create_dir_all(root.join("ignored_dir")).unwrap();
        fs::write(root.join("ignored_dir/build.txt"), "pre\n").unwrap();
        fs::write(root.join("keep.txt"), "user pre-existing\n").unwrap();
        fs::write(root.join("move_me.rs"), "pub fn renamed() -> i32 { 1 }\n").unwrap();
        fs::write(root.join("drop_me.txt"), "bye\n").unwrap();
        fs::write(root.join(".env"), "SECRET=123\n").unwrap();

        let workspace = Workspace::open(
            root,
            WorkspaceGrant::default(),
            WorkspacePrograms::default(),
        )
        .unwrap();
        let cancel = CancellationToken::new();
        let pre = capture_workspace_manifest(&workspace.0, &cancel).unwrap();
        assert!(pre.contains_key("keep.txt"));
        assert!(!pre.contains_key(".env"));
        assert!(!pre.contains_key("ignored_dir/build.txt"));

        fs::write(root.join("keep.txt"), "user pre-existing\nagent edit\n").unwrap();
        fs::remove_file(root.join("drop_me.txt")).unwrap();
        fs::rename(root.join("move_me.rs"), root.join("moved.rs")).unwrap();
        fs::write(root.join("added.md"), "# Created\n").unwrap();
        fs::write(root.join("ignored_dir/new_artifact.txt"), "noise\n").unwrap();
        fs::write(root.join("debug.log"), "trace\n").unwrap();
        fs::write(root.join(".env"), "SECRET=456\n").unwrap();

        let baselines =
            collect_manifest_baselines(&workspace.0, &pre, &BTreeSet::new(), &cancel).unwrap();
        assert!(!baselines.contains_key(".env"));
        assert!(!baselines.contains_key("ignored_dir/new_artifact.txt"));
        assert!(!baselines.contains_key("debug.log"));
        assert!(baselines.contains_key("keep.txt"));
        assert!(baselines.contains_key("drop_me.txt"));
        assert!(baselines.contains_key("move_me.rs"));
        assert!(baselines.contains_key("moved.rs"));
        assert!(baselines.contains_key("added.md"));

        let consolidated = consolidate_turn(&workspace.0, baselines).unwrap().unwrap();
        let renamed = consolidated
            .files
            .iter()
            .find(|f| f.path == "moved.rs")
            .unwrap();
        assert_eq!(renamed.status, RunFileStatus::Renamed);
        assert_eq!(renamed.old_path.as_deref(), Some("move_me.rs"));
    }

    #[tokio::test]
    async fn transactional_cascade_undo_detects_conflicts_and_restores_preexisting_work() {
        let temp = tempdir().unwrap();
        let root = temp.path();
        fs::write(root.join("a.txt"), "user uncommitted\n").unwrap();
        let pre_sha = sha256_hex(b"user uncommitted\n");

        // Turn 1 edited a.txt; Turn 2 edited a.txt again and created b.txt.
        fs::write(root.join("a.txt"), "turn 2 state\n").unwrap();
        fs::write(root.join("b.txt"), "created in turn 2\n").unwrap();
        let a_post_sha = sha256_hex(b"turn 2 state\n");
        let b_post_sha = sha256_hex(b"created in turn 2\n");

        // External conflict detection blocks undo without mutating workspace.
        fs::write(root.join("a.txt"), "external user edit\n").unwrap();
        let conflicts = preview_undo_conflicts(
            root.to_path_buf(),
            WorkspaceGrant::default(),
            vec![
                CascadeRestoreEntry {
                    path: "a.txt".into(),
                    expected_current_sha256: Some(a_post_sha.clone()),
                    target_baseline: Some(b"user uncommitted\n".to_vec()),
                    snapshot_omitted: false,
                },
                CascadeRestoreEntry {
                    path: "b.txt".into(),
                    expected_current_sha256: Some(b_post_sha.clone()),
                    target_baseline: None,
                    snapshot_omitted: false,
                },
            ],
        )
        .await
        .unwrap();
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].path, "a.txt");

        // Restore expected disk state and verify clean cascade revert.
        fs::write(root.join("a.txt"), "turn 2 state\n").unwrap();
        execute_cascade_undo(
            root.to_path_buf(),
            WorkspaceGrant::default(),
            vec![
                CascadeRestoreEntry {
                    path: "a.txt".into(),
                    expected_current_sha256: Some(a_post_sha),
                    target_baseline: Some(b"user uncommitted\n".to_vec()),
                    snapshot_omitted: false,
                },
                CascadeRestoreEntry {
                    path: "b.txt".into(),
                    expected_current_sha256: Some(b_post_sha),
                    target_baseline: None,
                    snapshot_omitted: false,
                },
            ],
        )
        .await
        .unwrap();

        assert_eq!(sha256_hex(&fs::read(root.join("a.txt")).unwrap()), pre_sha);
        assert!(!root.join("b.txt").exists());
    }
}
