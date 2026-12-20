use super::{
    Error, MAX_FILE, Result, Root, Workspace,
    changes::{self, Change},
    fs, page,
    publish::{Snapshot, Update, hash, lease},
};
use optimal_core::{presentation::diff::consolidated_unified_diff, tools::ValidatedCall};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

pub struct EditRecord {
    pub path: String,
    pub root: String,
    pub before: Option<Vec<u8>>,
    pub after: Option<Vec<u8>>,
    pub mode: u32,
}

#[derive(Default, Clone)]
pub struct RunEditTracker(Arc<Mutex<Vec<EditRecord>>>);

impl RunEditTracker {
    pub fn take(&self) -> Vec<EditRecord> {
        std::mem::take(&mut *self.0.lock().expect("edit records"))
    }
}

pub(super) fn is_edit(name: &str) -> bool {
    matches!(
        name,
        "write_file" | "edit_file" | "propose_edit" | "delete_file"
    )
}

pub(super) fn preview(call: &ValidatedCall) -> bool {
    let args = call.arguments();
    match call.name() {
        "propose_edit" => true,
        "delete_file" => args.get("preview") == Some(&Value::Bool(true)),
        "write_file" => args.get("propose") == Some(&Value::Bool(true)),
        _ => false,
    }
}

fn identity(root: &Root) -> String {
    format!("{}:{}", root.device, root.inode)
}

pub(super) fn execute(
    root: &Root,
    tracker: &RunEditTracker,
    call: &ValidatedCall,
    cancel: &CancellationToken,
) -> Result<Value> {
    let args = call.arguments();
    let field = |name: &str| args.get(name).and_then(Value::as_str).ok_or(Error::Invalid);
    let path = field("path")?;
    if !fs::visible(path) {
        return Err(Error::Denied);
    }
    let _lease = lease(root)?;
    let mut records = tracker.0.lock().map_err(|_| Error::Busy)?;
    let current = Snapshot::load(root, path)?;
    let before = current.as_ref();
    let old = before.map(|s| s.text.as_str());
    let mut mode = before.map_or(0o600, |s| s.mode);
    let restore = args.get("restore_deleted") == Some(&Value::Bool(true));
    let proposed = preview(call);
    let after = if call.name() == "write_file" && !args.contains_key("revision") {
        if before.is_some() {
            return Err(Error::Exists);
        }
        if args.contains_key("propose") {
            return Err(Error::Invalid);
        }
        if restore {
            if args.contains_key("content") {
                return Err(Error::Invalid);
            }
            let last = records
                .iter()
                .rev()
                .find(|r| r.path == path)
                .filter(|r| r.after.is_none())
                .ok_or(Error::Invalid)?;
            mode = last.mode;
            Some(page::text(last.before.clone().ok_or(Error::Invalid)?)?)
        } else {
            Some(field("content")?.to_owned())
        }
    } else {
        let base = before.ok_or(Error::Stale)?;
        if field("revision")? != base.revision {
            return Err(Error::Stale);
        }
        if restore {
            return Err(Error::Invalid);
        }
        match call.name() {
            "delete_file" => None,
            "write_file" => Some(changes::apply(
                &base.text,
                Change::Replace(field("content")?),
            )?),
            "edit_file" | "propose_edit" => Some(changes::apply(
                &base.text,
                Change::Edit {
                    old: field("old_text")?,
                    new: field("new_text")?,
                },
            )?),
            _ => return Err(Error::Denied),
        }
    };
    if let Some(text) = &after {
        if text.len() > MAX_FILE {
            return Err(Error::Limit);
        }
        if text.contains('\0') {
            return Err(Error::Text);
        }
    }
    let mut result = json!({"path":path, "revision":before.map(|s|&s.revision)});
    if old == after.as_deref() {
        result["edit"] = "unchanged".into();
        return Ok(result);
    }
    if after.is_none() {
        let text = old.ok_or(Error::Stale)?;
        result["deleted"] = false.into();
        result["bytes"] = text.len().into();
        result["sha256"] = hash(text.as_bytes()).into();
    }
    let patch = consolidated_unified_diff(
        old.map(|_| path),
        after.as_ref().map(|_| path),
        old,
        after.as_deref(),
    );
    if patch.len() > 65536 {
        return Err(Error::Limit);
    }
    result["diff"] = patch.into();
    if proposed {
        result["edit"] = "unapplied".into();
        return Ok(result);
    }
    if records
        .iter()
        .map(|r| r.before.as_ref().map_or(0, Vec::len) + r.after.as_ref().map_or(0, Vec::len))
        .sum::<usize>()
        + old.map_or(0, str::len)
        + after.as_ref().map_or(0, String::len)
        > 32 * MAX_FILE
    {
        return Err(Error::Limit);
    }
    if let Some(last) = records.iter().rev().find(|r| r.path == path)
        && last.after.as_deref() != old.map(str::as_bytes)
    {
        return Err(Error::Changed);
    }
    let published = Update {
        path,
        before,
        after: after.as_deref(),
        mode,
    }
    .publish(root, cancel)?;
    result["edit"] = "applied".into();
    result["recovery"] = published.recovery.into();
    if let Some(now) = published.current {
        result["revision"] = now.revision.into();
        if restore {
            result["restored"] = true.into();
        }
    } else {
        result["deleted"] = true.into();
        result["content"] = json!(old);
    }
    records.push(EditRecord {
        path: path.into(),
        root: identity(root),
        before: old.map(|s| s.as_bytes().to_vec()),
        after: after.map(String::into_bytes),
        mode,
    });
    Ok(result)
}

pub struct CascadeRestoreEntry {
    pub path: String,
    pub expected_current_sha256: Option<String>,
    pub target_baseline: Option<Vec<u8>>,
    pub snapshot_omitted: bool,
    pub root: String,
    pub mode: u32,
}

pub struct UndoConflict {
    pub path: String,
    pub reason: String,
}

impl Workspace {
    pub fn undo(
        &self,
        entries: Vec<CascadeRestoreEntry>,
        preview: bool,
    ) -> anyhow::Result<Vec<UndoConflict>> {
        anyhow::ensure!(self.tracker.is_some(), "This workspace is read-only.");
        let root = &self.root;
        let _lease = lease(root)?;
        let mut changes = Vec::new();
        let mut conflicts = Vec::new();
        for entry in entries {
            let path = entry.path;
            let current = Snapshot::load(root, &path);
            if entry.snapshot_omitted
                || entry.root != identity(root)
                || entry.mode & !0o777 != 0
                || entry.mode & 0o600 != 0o600
                || current
                    .as_ref()
                    .is_ok_and(|s| s.as_ref().is_some_and(|v| v.mode != entry.mode))
                || current.is_err()
                || current
                    .as_ref()
                    .ok()
                    .and_then(|s| s.as_ref())
                    .map(|s| hash(s.text.as_bytes()))
                    != entry.expected_current_sha256
            {
                conflicts.push(UndoConflict {
                    path,
                    reason: "The project, file or backup changed or is unavailable.".into(),
                });
                continue;
            }
            let before = current?;
            let after = entry.target_baseline.map(page::text).transpose()?;
            if before.as_ref().map(|s| s.text.as_str()) != after.as_deref() {
                changes.push((path, before, after, entry.mode));
            }
        }
        if preview || !conflicts.is_empty() {
            return Ok(conflicts);
        }
        let token = CancellationToken::new();
        let mut applied = Vec::new();
        for (path, before, after, mode) in &changes {
            let update = Update {
                path,
                before: before.as_ref(),
                after: after.as_deref(),
                mode: *mode,
            };
            match update.publish(root, &token) {
                Ok(done) => applied.push((path, done.current, before.as_ref())),
                Err(err) => {
                    let mut failed = Vec::new();
                    for (path, current, original) in applied.into_iter().rev() {
                        let rollback = Update {
                            path,
                            before: current.as_ref(),
                            after: original.map(|s| s.text.as_str()),
                            mode: original.map_or(0o600, |s| s.mode),
                        };
                        if let Err(problem) = rollback.publish(root, &token) {
                            failed.push(format!("{path} ({problem})"));
                        }
                    }
                    if !failed.is_empty() {
                        anyhow::bail!(
                            "Undo stopped at {path} ({err}). Review recovery records for {}",
                            failed.join(", ")
                        );
                    }
                    return Err(err.into());
                }
            }
        }
        Ok(conflicts)
    }
}

/// Summarize exactly the published snapshots. A subsequent user save must
/// conflict with undo, even when it happened before the model finished.
pub fn summarize(
    run_id: i64,
    workspace: String,
    status: &str,
    records: Vec<EditRecord>,
) -> anyhow::Result<(optimal_core::presentation::diff::RunEditSummary, String)> {
    use optimal_core::presentation::diff::{
        RunEditFile, RunEditSummary, RunFileStatus, counts, format_git_patch_section,
    };
    let mut summary = RunEditSummary {
        run_id,
        workspace: Some(workspace),
        status: Some(status.to_owned()),
        files: Vec::new(),
        total_added: 0,
        total_removed: 0,
        undone: false,
        diff_artifact: String::new(),
    };
    let mut patch = String::new();
    for record in records {
        if record.before == record.after {
            continue;
        }
        let path = record.path;
        let before = record
            .before
            .as_deref()
            .map(std::str::from_utf8)
            .transpose()?;
        let after = record
            .after
            .as_deref()
            .map(std::str::from_utf8)
            .transpose()?;
        let status = match (before, after) {
            (None, _) => RunFileStatus::Created,
            (_, None) => RunFileStatus::Deleted,
            _ => RunFileStatus::Modified,
        };
        let body = consolidated_unified_diff(
            before.map(|_| path.as_str()),
            after.map(|_| path.as_str()),
            before,
            after,
        );
        let section = format_git_patch_section(&path, status, &body);
        let count = counts(&section).unwrap_or_default();
        summary.total_added += count.added;
        summary.total_removed += count.removed;
        patch.push_str(&section);
        summary.files.push(RunEditFile {
            path,
            status,
            old_path: None,
            added: count.added,
            removed: count.removed,
            pre_sha256: record.before.as_deref().map(hash),
            post_sha256: record.after.as_deref().map(hash),
            binary: false,
            snapshot_omitted: false,
        });
    }
    Ok((summary, patch))
}
