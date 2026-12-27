use super::{
    Error, MAX_FILE, Result, Root, Workspace,
    changes::{self, Change},
    fs, page,
    publish::{Snapshot, Update, file_lease, hash, lease, wait},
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
pub struct RunEditTracker(Arc<Mutex<Vec<EditRecord>>>, pub(super) Option<Root>);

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
    if call.name() == "batch_file_ops" {
        return batch(root, tracker, call, cancel);
    }
    let args = call.arguments();
    let field = |name: &str| args.get(name).and_then(Value::as_str).ok_or(Error::Invalid);
    let project = root;
    let label = project.display_path(field("path")?)?;
    let (target, local) = project.target(&label)?;
    let root = &target;
    let path = local.as_str();
    if !fs::visible(path) {
        return Err(Error::Denied);
    }
    let proposed = preview(call);
    let _leases = wait(cancel, || {
        if proposed {
            return Ok(None);
        }
        let acquire = if call.name() == "delete_directory" {
            lease
        } else {
            file_lease
        };
        let outer = if (project.device, project.inode) != (root.device, root.inode) {
            Some(acquire(project)?)
        } else {
            None
        };
        Ok(Some((outer, acquire(root)?)))
    })?;
    if call.name() == "delete_directory" {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let (parent, name) = path.rsplit_once('/').unwrap_or((".", path));
        let dir = root.open(parent, true, false)?;
        let child = root.open(path, true, false)?;
        let meta = child.metadata()?;
        use std::os::unix::fs::MetadataExt;
        if (meta.dev(), meta.ino()) == (project.device, project.inode) {
            return Err(Error::Denied);
        }
        rustix::fs::unlinkat(&dir, name, rustix::fs::AtFlags::REMOVEDIR)?;
        return Ok(json!({"edit":"applied","path":label,"deleted":true}));
    }
    if call.name() == "delete_file" {
        let mut records = tracker.0.lock().map_err(|_| Error::Busy)?;
        let current = super::publish::RawSnapshot::load(root, path)?.ok_or(Error::Stale)?;
        if field("revision")? != current.revision {
            return Err(Error::Stale);
        }
        let text = std::str::from_utf8(&current.bytes)
            .ok()
            .filter(|s| !s.contains('\0'));
        let mut result = json!({
            "path": label,
            "revision": current.revision,
            "deleted": false,
            "bytes": current.bytes.len(),
            "sha256": hash(&current.bytes),
        });
        if let Some(old_text) = text {
            let patch = consolidated_unified_diff(Some(path), None, Some(old_text), None);
            if patch.len() > 65536 {
                return Err(Error::Limit);
            }
            result["diff"] = patch.into();
        } else {
            result["binary"] = json!(true);
        }
        if proposed {
            result["edit"] = "unapplied".into();
            return Ok(result);
        }
        if records
            .iter()
            .map(|r| r.before.as_ref().map_or(0, Vec::len) + r.after.as_ref().map_or(0, Vec::len))
            .sum::<usize>()
            + current.bytes.len()
            > 32 * MAX_FILE
        {
            return Err(Error::Limit);
        }
        if let Some(last) = records.iter().rev().find(|r| r.path == label)
            && last.after.as_deref() != Some(current.bytes.as_slice())
        {
            return Err(Error::Changed);
        }
        let published =
            Update::publish_raw(root, path, Some(&current), None, current.mode, cancel)?;
        result["edit"] = "applied".into();
        result["recovery"] = published.recovery.into();
        result["deleted"] = true.into();
        if let Some(old_text) = text {
            result["content"] = json!(old_text);
        }
        records.push(EditRecord {
            path: label,
            root: identity(root),
            before: Some(current.bytes),
            after: None,
            mode: current.mode,
        });
        return Ok(result);
    }
    let mut records = tracker.0.lock().map_err(|_| Error::Busy)?;
    let restore = args.get("restore_deleted") == Some(&Value::Bool(true));
    if call.name() == "write_file" && restore && !args.contains_key("revision") {
        let propose_flag = args.get("propose") == Some(&Value::Bool(true));
        if args.get("content").and_then(Value::as_str).is_some()
            || args.contains_key("revision")
            || propose_flag
        {
            return Err(Error::InvalidDetail(
                "restore_deleted cannot be combined with content, revision, or propose.",
            ));
        }
        if super::publish::RawSnapshot::load(root, path)?.is_some() {
            return Err(Error::Exists);
        }
        let last = records
            .iter()
            .rev()
            .find(|r| r.path == label)
            .filter(|r| r.after.is_none())
            .ok_or(Error::InvalidDetail(
                "No file deletion is available to restore in this run.",
            ))?;
        let restored_bytes = last.before.clone().ok_or(Error::InvalidDetail(
            "No file deletion bytes are available to restore in this run.",
        ))?;
        let mode = last.mode;
        let published = Update::publish_raw(root, path, None, Some(&restored_bytes), mode, cancel)?;
        let revision = published
            .current
            .as_ref()
            .map(|c| c.revision.clone())
            .unwrap_or_default();
        let result = json!({
            "path": label,
            "edit": "applied",
            "restored": true,
            "revision": revision,
            "recovery": published.recovery,
        });
        records.push(EditRecord {
            path: label,
            root: identity(root),
            before: None,
            after: Some(restored_bytes),
            mode,
        });
        return Ok(result);
    }
    let current = Snapshot::load(root, path)?;
    let before = current.as_ref();
    let old = before.map(|s| s.text.as_str());
    let mode = before.map_or(0o600, |s| s.mode);
    let propose_flag = args.get("propose") == Some(&Value::Bool(true));
    let after = if call.name() == "write_file" && !args.contains_key("revision") {
        if propose_flag {
            return Err(Error::InvalidDetail(
                "propose requires a revision from read_file.",
            ));
        }
        if before.is_some() {
            return Err(Error::Exists);
        }
        Some(
            field("content")
                .map_err(|_| {
                    Error::InvalidDetail(
                        "write_file requires content unless restore_deleted is true.",
                    )
                })?
                .to_owned(),
        )
    } else {
        let base = before.ok_or(Error::Stale)?;
        if field("revision")? != base.revision {
            return Err(Error::Stale);
        }
        if restore {
            return Err(Error::InvalidDetail(
                "restore_deleted cannot be combined with content, revision, or propose.",
            ));
        }
        match call.name() {
            "delete_file" => None,
            "write_file" => Some(changes::apply(
                &base.text,
                Change::Replace(field("content").map_err(|_| {
                    Error::InvalidDetail(
                        "write_file requires content unless restore_deleted is true.",
                    )
                })?),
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
    let mut result = json!({"path":label, "revision":before.map(|s|&s.revision)});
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
    if let Some(last) = records.iter().rev().find(|r| r.path == label)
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
        path: label,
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
        let mut leases = std::collections::HashMap::new();
        for entry in entries {
            let label = entry.path;
            let (target, path) = root.target(&label)?;
            if fs::external(&label) {
                leases
                    .entry(identity(&target))
                    .or_insert_with(|| lease(&target));
                if leases[&identity(&target)].is_err() {
                    return Err(Error::Busy.into());
                }
            }
            let root = &target;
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
                    path: label,
                    reason: "The project, file or backup changed or is unavailable.".into(),
                });
                continue;
            }
            let before = current?;
            let after = entry.target_baseline.map(page::text).transpose()?;
            if before.as_ref().map(|s| s.text.as_str()) != after.as_deref() {
                changes.push((target, path, before, after, entry.mode));
            }
        }
        if preview || !conflicts.is_empty() {
            return Ok(conflicts);
        }
        let token = CancellationToken::new();
        let mut applied = Vec::new();
        for (root, path, before, after, mode) in &changes {
            let update = Update {
                path,
                before: before.as_ref(),
                after: after.as_deref(),
                mode: *mode,
            };
            match update.publish(root, &token) {
                Ok(done) => applied.push((root, path, done.current, before.as_ref())),
                Err(err) => {
                    let mut failed = Vec::new();
                    for (root, path, current, original) in applied.into_iter().rev() {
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

fn batch(
    root: &Root,
    tracker: &RunEditTracker,
    call: &ValidatedCall,
    cancel: &CancellationToken,
) -> Result<Value> {
    use optimal_core::model::ToolCall;
    let items = call
        .arguments()
        .get("operations")
        .and_then(Value::as_array)
        .ok_or(Error::Invalid)?;
    if items.is_empty() || items.len() > 64 {
        return Err(Error::InvalidDetail(
            "operations must contain between 1 and 64 items.",
        ));
    }
    let tools = crate::definitions::enabled(true, false);
    let mut calls = Vec::with_capacity(items.len());
    let mut seen_paths = std::collections::BTreeSet::new();
    let mut errors = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let position = index + 1;
        let Some(mut args) = item.as_object().cloned() else {
            errors.push(format!("batch_file_ops item {position} must be an object."));
            continue;
        };
        let Some(item_path) = args.get("path").and_then(Value::as_str).map(str::to_owned) else {
            errors.push(format!("batch_file_ops item {position} requires path."));
            continue;
        };
        let key = item_path.replace('\\', "/");
        if !seen_paths.insert(key) {
            errors.push(format!(
                "batch_file_ops item {position} duplicates path '{item_path}'; edit each path once and re-read between edits."
            ));
            continue;
        }
        let name = match args.remove("action").as_ref().and_then(Value::as_str) {
            Some("write") => "write_file",
            Some("edit") => "edit_file",
            Some("delete") => "delete_file",
            _ => {
                errors.push(format!(
                    "batch_file_ops item {position} action must be write, edit, or delete."
                ));
                continue;
            }
        };
        let def = tools
            .iter()
            .find(|d| d.name == name)
            .ok_or(Error::Invalid)?;
        let op = match def.validate(&ToolCall {
            id: "batch".into(),
            name: name.into(),
            arguments: Value::Object(args).to_string(),
        }) {
            Ok(op) => op,
            Err(error) => {
                errors.push(format!("batch_file_ops item {position} ({name}) {error}"));
                continue;
            }
        };
        if op.targets_dotenv() {
            errors.push(format!(
                "batch_file_ops item {position} ({name}) targets a protected .env file."
            ));
            continue;
        }
        calls.push(op);
    }
    if !errors.is_empty() {
        return Err(Error::InvalidDetailOwned(errors.join(" ")));
    }
    let mut applied_count = 0usize;
    let mut unchanged_count = 0usize;
    let mut failed_count = 0usize;
    let mut results = Vec::new();
    for op in calls {
        let result = match execute(root, tracker, &op, cancel) {
            Ok(mut value) => {
                value["status"] = value["edit"].clone();
                if value["edit"] == "applied" {
                    applied_count += 1;
                } else {
                    unchanged_count += 1;
                }
                value
            }
            Err(err) => {
                failed_count += 1;
                json!({"status":"failed","path":op.arguments().get("path"),"message":err.to_string()})
            }
        };
        results.push(result);
    }
    let status = match (applied_count, unchanged_count, failed_count) {
        (0, _, f) if f > 0 => "failed",
        (a, u, f) if (a > 0 || u > 0) && f > 0 => "partial",
        (0, _, 0) => "unchanged",
        _ => "applied",
    };
    Ok(json!({
        "status": status,
        "applied_count": applied_count,
        "unchanged_count": unchanged_count,
        "failed_count": failed_count,
        "results": results,
        "edit": if applied_count > 0 { "applied" } else { "unchanged" },
    }))
}
