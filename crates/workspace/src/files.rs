use super::{
    Error, Result, check_cancel,
    paths::{self, CreatedParents, MAX_FILE, Relative, Root},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fmt::Write as _,
    fs::File,
    io::{self, Seek, SeekFrom, Write},
    path::Path,
};
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::Foundation::{ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION};

// Budget the serialized line entries, including JSON escaping and separators.
pub(super) const READ_LINES_JSON_BYTES: usize = 64 * 1024;
pub(super) const READ_MAX_LINES: usize = 2000;
const PATCH_OUTPUT: usize = 32 * 1024;

struct Base {
    text: String,
    revision: String,
    identity: paths::Identity,
}

fn revision_for_bytes(
    stamp: windows_sys::Win32::Foundation::FILETIME,
    id: paths::Identity,
    bytes: &[u8],
) -> String {
    let mut hash = Sha256::new();
    hash.update(id.bytes());
    hash.update(stamp.dwHighDateTime.to_le_bytes());
    hash.update(stamp.dwLowDateTime.to_le_bytes());
    hash.update(bytes);
    format!("{:x}", hash.finalize())
}

fn identity_and_stamp(
    file: &File,
) -> Result<(paths::Identity, windows_sys::Win32::Foundation::FILETIME)> {
    let stamp = paths::info(file)?.ftLastWriteTime;
    let id = paths::identity(file)?;
    Ok((id, stamp))
}

impl Base {
    fn read(root: &Root, path: &Relative) -> Result<Self> {
        let (_parent, target) = root.read_target(path)?;
        // The validated handle denies writes and deletion. Use its original
        // metadata for both the read and the revision, without another stat.
        let (file, info) =
            paths::open_file_with_access(&target, windows_sys::Win32::Foundation::GENERIC_READ)?;
        let size = (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow);
        let bytes = paths::read_sized(&file, size, MAX_FILE)?;
        Self::from_bytes(paths::identity(&file)?, info.ftLastWriteTime, bytes)
    }

    fn from_file(file: &File) -> Result<Self> {
        let (identity, stamp) = identity_and_stamp(file)?;
        Self::from_file_with_identity(file, identity, stamp)
    }

    fn from_file_with_identity(
        file: &File,
        identity: paths::Identity,
        stamp: windows_sys::Win32::Foundation::FILETIME,
    ) -> Result<Self> {
        let bytes = paths::read(file, MAX_FILE)?;
        Self::from_bytes(identity, stamp, bytes)
    }

    fn from_bytes(
        identity: paths::Identity,
        stamp: windows_sys::Win32::Foundation::FILETIME,
        bytes: Vec<u8>,
    ) -> Result<Self> {
        let revision = revision_for_bytes(stamp, identity, &bytes);
        Ok(Self {
            revision,
            text: text(bytes)?,
            identity,
        })
    }
}

fn json_byte_len(byte: u8) -> usize {
    match byte {
        b'"' | b'\\' | b'\x08' | b'\x0c' | b'\n' | b'\r' | b'\t' => 2,
        0..=0x1f => 6,
        _ => 1,
    }
}

fn decimal_digits(mut value: usize) -> usize {
    let mut digits = 1usize;
    while value >= 10 {
        value /= 10;
        digits += 1;
    }
    digits
}

fn json_line_entry_len(number: usize, byte_offset: usize, text: &str) -> usize {
    // Matches `serde_json::to_string(&json!({"number": number, "text": text, ...})).len() + 1`
    // compact JSON format (`{"number":1,"text":"..."}` plus optional `,"byte_offset":N`).
    let base = "{\"number\":,\"text\":\"\"}".len()
        + decimal_digits(number)
        + text.bytes().map(json_byte_len).sum::<usize>()
        + 1;
    if byte_offset > 0 {
        base + ",\"byte_offset\":".len() + decimal_digits(byte_offset)
    } else {
        base
    }
}

fn text(bytes: Vec<u8>) -> Result<String> {
    let text = String::from_utf8(bytes).map_err(|_| Error::Text)?;
    if text.contains('\0') {
        return Err(Error::Text);
    }
    Ok(text)
}

pub(super) fn read(
    root: &Root,
    path: &Relative,
    start: usize,
    count: usize,
    offset: usize,
) -> Result<Value> {
    if start == 0 {
        return Err(Error::InvalidStartLine);
    }
    if count == 0 {
        return Err(Error::Invalid);
    }
    if count > READ_MAX_LINES {
        return Err(Error::ReadLineLimit {
            limit: READ_MAX_LINES,
        });
    }
    let base = Base::read(root, path)?;
    let text = base.text.strip_prefix('\u{feff}').unwrap_or(&base.text);
    let mut lines = Vec::new();
    let mut size = 0;
    let mut next_line = None;
    let mut next_byte_offset = None;
    for (index, line) in text.lines().enumerate().skip(start - 1) {
        let byte_offset = if index == start - 1 { offset } else { 0 };
        let remaining = line.get(byte_offset..).ok_or(Error::InvalidByteOffset)?;
        let entry = |text: &str| {
            let mut value = json!({ "number": index + 1, "text": text });
            if byte_offset > 0 {
                value["byte_offset"] = json!(byte_offset);
            }
            value
        };
        if lines.len() == count {
            next_line = Some(index + 1);
            break;
        }
        if remaining.len() < READ_LINES_JSON_BYTES - size {
            let bytes = json_line_entry_len(index + 1, byte_offset, remaining);
            if size + bytes <= READ_LINES_JSON_BYTES {
                size += bytes;
                lines.push(entry(remaining));
                continue;
            }
        }
        next_line = Some(index + 1);
        if lines.is_empty() {
            let mut budget =
                READ_LINES_JSON_BYTES - json_line_entry_len(index + 1, byte_offset, "");
            let bytes = remaining
                .bytes()
                .take_while(|&byte| {
                    let cost = json_byte_len(byte);
                    if cost > budget {
                        return false;
                    }
                    budget -= cost;
                    true
                })
                .count();
            let end = remaining.floor_char_boundary(bytes);
            lines.push(entry(&remaining[..end]));
            next_byte_offset = Some(byte_offset + end);
        }
        break;
    }
    if lines.is_empty() {
        if start > 1 {
            return Err(Error::StartLineOutOfRange(start));
        }
        if offset > 0 {
            return Err(Error::InvalidByteOffset);
        }
    }
    let mut result = json!({
        "path": path.text(),
        "revision": base.revision,
        "bom": text.len() != base.text.len(),
        "lines": lines,
        "fully_read": start == 1 && offset == 0 && next_line.is_none(),
        "truncated": next_line.is_some(),
        "next_line": next_line,
    });
    if let Some(offset) = next_byte_offset {
        result["next_byte_offset"] = json!(offset);
    }
    Ok(result)
}

pub(super) fn file_revision(root: &Root, path: &Relative) -> Option<String> {
    Base::read(root, path).ok().map(|base| base.revision)
}

pub(super) fn create(
    root: &Root,
    path: &Relative,
    contents: &str,
    cancel: &CancellationToken,
) -> Result<Value> {
    let proposed = diff(path.text(), None, contents)?;
    let revision = publish_new(root, path, contents, cancel)?;
    Ok(json!({
        "path": path.text(),
        "edit": "applied",
        "diff": proposed,
        "bytes": contents.len(),
        "revision": revision,
    }))
}

fn publish_new(
    root: &Root,
    path: &Relative,
    contents: &str,
    cancel: &CancellationToken,
) -> Result<String> {
    check_cancel(cancel)?;
    let (mut parents, target) = root.create_target(path, cancel)?;
    let stage = StagedFile::new(&parents, target.parent().ok_or(Error::Denied)?, contents)?;
    check_cancel(cancel)?;
    let identity = paths::identity(&stage.file)?;
    stage
        .publish(&target, &mut parents)
        .map_err(|error| match error {
            Error::Conflict => Error::DestinationExists,
            other => other,
        })?;

    let published = Base::from_file(&parents.open_published(&target)?)?;
    if published.identity != identity || published.text != contents {
        return Err(Error::Conflict);
    }
    Ok(published.revision)
}

pub(super) struct DeletedFile {
    path: Relative,
    contents: String,
}

impl DeletedFile {
    pub(super) fn restore(
        &self,
        root: &Root,
        path: &Relative,
        cancel: &CancellationToken,
    ) -> Result<Value> {
        if self.path.text() != path.text() {
            return Err(Error::Invalid);
        }
        let revision = publish_new(root, path, &self.contents, cancel)?;
        Ok(json!({
            "path": path.text(),
            "edit": "applied",
            "restored": true,
            "revision": revision,
            "revision_note": "Restoring recreates the file on disk with a new identity and revision; use this returned revision for subsequent edits or deletes."
        }))
    }
}

pub(super) fn delete(
    root: &Root,
    path: &Relative,
    revision: &str,
    preview: bool,
    cancel: &CancellationToken,
) -> Result<(Value, Option<DeletedFile>)> {
    check_cancel(cancel)?;
    let (parent, target) = root.target(path)?;
    let file = if preview {
        paths::open_file(&target)?
    } else {
        paths::open_deletable_file(&target)?
    };
    if !preview {
        root.check_recovery(&Root::recovery_name(&file)?)?;
    }
    let base = Base::from_file(&file)?;
    if base.revision != revision {
        return Err(Error::RevisionMismatch);
    }
    let mut result = json!({
        "path": path.text(),
        "revision": base.revision,
        "bytes": base.text.len(),
        "sha256": format!("{:x}", Sha256::digest(base.text.as_bytes())),
        "deleted": false,
    });
    if preview {
        return Ok((result, None));
    }
    check_cancel(cancel)?;
    let pending = root.finish_delete(&parent, &target, file)?;
    result["deleted"] = json!(true);
    result["pending_handles"] = json!(pending);
    result["content"] = json!(&base.text);
    result["restore_guidance"] = json!(
        "To restore the latest deletion in this run, call write_file with the same path and restore_deleted set to true once the name is absent."
    );
    Ok((
        result,
        Some(DeletedFile {
            path: path.clone(),
            contents: base.text,
        }),
    ))
}

pub(super) struct StagedFile {
    file: File,
}

impl StagedFile {
    pub(super) fn new(parents: &CreatedParents, parent: &Path, content: &str) -> Result<Self> {
        Self::new_bytes(parents, parent, content.as_bytes())
    }

    pub(super) fn new_bytes(
        parents: &CreatedParents,
        parent: &Path,
        content: &[u8],
    ) -> Result<Self> {
        // Use the builder for unique names, and use only the held directory handle for I/O.
        let stage = tempfile::Builder::new()
            .prefix(".optimal-stage-")
            .disable_cleanup(true)
            .make_in(parent, |path| {
                parents.stage(path.file_name().expect("stage name"))
            })?;
        let mut stage = Self {
            file: stage.into_parts().0,
        };
        stage.file.write_all(content)?;
        stage.file.sync_all()?;
        Ok(stage)
    }

    pub(super) fn publish(self, target: &Path, parents: &mut CreatedParents) -> Result<()> {
        parents.publish(&self.file, target.file_name().ok_or(Error::Denied)?)
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        paths::remove_name_on_close(&self.file);
    }
}

#[derive(Clone, Copy)]
pub(super) enum Change<'a> {
    Replace(&'a str),
    Edit { old: &'a str, new: &'a str },
}

pub(super) fn preview(
    root: &Root,
    path: &Relative,
    revision: &str,
    change: Change<'_>,
    cancel: &CancellationToken,
) -> Result<(Value, Option<Proposal>)> {
    prepare_preview(root, path, revision, change)?.confirm(root, cancel)
}

pub(super) fn prepare_preview(
    root: &Root,
    path: &Relative,
    revision: &str,
    change: Change<'_>,
) -> Result<Proposal> {
    let base = Base::read(root, path).map_err(conflict_if_changed)?;
    prepare(path, revision, change, base)
}

fn prepare(path: &Relative, revision: &str, change: Change<'_>, base: Base) -> Result<Proposal> {
    if base.revision != revision {
        return Err(Error::RevisionMismatch);
    }
    let (bom, source) = match base.text.strip_prefix('\u{feff}') {
        Some(source) => ("\u{feff}", source),
        None => ("", base.text.as_str()),
    };
    let changed = match change {
        Change::Replace(contents) => line_endings(
            contents.strip_prefix('\u{feff}').unwrap_or(contents),
            source,
        ),
        Change::Edit { old, new } => {
            if old.is_empty() {
                return Err(Error::Invalid);
            }
            let old = line_endings(old.strip_prefix('\u{feff}').unwrap_or(old), source);
            if old.is_empty() {
                return Err(Error::Invalid);
            }
            let start = source.find(&old).ok_or(Error::EditTextNotFound)?;
            let after_first = start + old.chars().next().expect("old text is nonempty").len_utf8();
            if source[after_first..].contains(&old) {
                return Err(Error::AmbiguousEdit);
            }
            let end = start + old.len();
            let style = if old.contains('\n') { &old } else { source };
            let new = line_endings(new, style);
            format!("{}{new}{}", &source[..start], &source[end..])
        }
    };
    let changed = format!("{bom}{changed}");
    let diff = diff(path.text(), Some(&base.text), &changed)?;
    Ok(Proposal {
        path: path.clone(),
        base,
        content: changed,
        diff,
    })
}

pub(super) fn apply_with_options(
    root: &Root,
    path: &Relative,
    revision: &str,
    change: Change<'_>,
    batched_backup_flush: bool,
    baseline_out: Option<&mut Vec<u8>>,
    cancel: &CancellationToken,
) -> Result<Value> {
    apply_with_impl(
        root,
        path,
        revision,
        change,
        !batched_backup_flush,
        baseline_out,
        cancel,
        write_contents,
    )
}

#[cfg(test)]
pub(super) fn apply_with(
    root: &Root,
    path: &Relative,
    revision: &str,
    change: Change<'_>,
    cancel: &CancellationToken,
    write: impl FnMut(&mut File, &[u8]) -> io::Result<()>,
) -> Result<Value> {
    apply_with_impl(root, path, revision, change, true, None, cancel, write)
}

#[expect(clippy::too_many_arguments)]
fn apply_with_impl(
    root: &Root,
    path: &Relative,
    revision: &str,
    change: Change<'_>,
    sync_backup: bool,
    baseline_out: Option<&mut Vec<u8>>,
    cancel: &CancellationToken,
    write: impl FnMut(&mut File, &[u8]) -> io::Result<()>,
) -> Result<Value> {
    match StagedEdit::prepare(root, path, revision, change, sync_backup, cancel)? {
        PreparedEdit::Unchanged { value, baseline } => {
            if let Some(slot) = baseline_out {
                *slot = baseline;
            }
            Ok(value)
        }
        PreparedEdit::Ready(staged) => {
            if let Some(slot) = baseline_out {
                *slot = staged.edit.base.text.as_bytes().to_vec();
            }
            staged.commit(root, write)
        }
    }
}

pub(super) enum PreparedEdit {
    Unchanged { value: Value, baseline: Vec<u8> },
    Ready(StagedEdit),
}

pub(super) struct StagedEdit {
    parent: super::paths::Directory,
    target: File,
    backup: File,
    name: String,
    edit: Proposal,
}

impl StagedEdit {
    pub(super) fn prepare(
        root: &Root,
        path: &Relative,
        revision: &str,
        change: Change<'_>,
        sync_backup: bool,
        cancel: &CancellationToken,
    ) -> Result<PreparedEdit> {
        check_cancel(cancel)?;
        let (parent, target) = root.editable_file(path)?;
        let (identity, stamp) = identity_and_stamp(&target)?;
        let name = Root::recovery_name_for_identity(identity);
        root.check_recovery(&name)?;
        let edit = prepare(
            path,
            revision,
            change,
            Base::from_file_with_identity(&target, identity, stamp).map_err(conflict_if_changed)?,
        )?;
        check_cancel(cancel)?;
        if edit.diff.is_empty() {
            let value = json!({
                "path": path.text(),
                "edit": "unchanged",
                "diff": "",
                "bytes": edit.content.len(),
                "revision": edit.base.revision,
            });
            return Ok(PreparedEdit::Unchanged {
                value,
                baseline: edit.base.text.into_bytes(),
            });
        }

        let record = json!({
            "version": 1,
            "path": path.text(),
            "identity": edit.base.identity.bytes(),
            "revision": edit.base.revision,
            "original_sha256": format!("{:x}", Sha256::digest(edit.base.text.as_bytes())),
            "proposed_sha256": format!("{:x}", Sha256::digest(edit.content.as_bytes())),
            "original": &edit.base.text,
        });
        let mut backup = root.create_recovery(&name)?;
        let prepare_write = (|| -> Result<()> {
            // JSON emits many small fragments, especially for escaped source text.
            // Write one complete record before the existing durability barrier.
            backup.write_all(&serde_json::to_vec(&record).map_err(io::Error::other)?)?;
            if sync_backup {
                backup.sync_all()?;
            }
            check_cancel(cancel)?;
            root.verify_edit_target(&parent, path, &target)
        })();
        if let Err(error) = prepare_write {
            paths::set_delete_on_close(&backup).map_err(|_| Error::RecoveryRequired(name))?;
            return Err(error);
        }
        Ok(PreparedEdit::Ready(Self {
            parent,
            target,
            backup,
            name,
            edit,
        }))
    }

    pub(super) fn backup_handle(&self) -> &File {
        &self.backup
    }

    pub(super) fn base_bytes(&self) -> &[u8] {
        self.edit.base.text.as_bytes()
    }

    pub(super) fn abort_unsynced(self) -> Result<()> {
        paths::set_delete_on_close(&self.backup).map_err(|_| Error::RecoveryRequired(self.name))?;
        Ok(())
    }

    pub(super) fn commit_default(self, root: &Root) -> Result<Value> {
        self.commit(root, write_contents)
    }

    pub(super) fn commit(
        mut self,
        root: &Root,
        mut write: impl FnMut(&mut File, &[u8]) -> io::Result<()>,
    ) -> Result<Value> {
        // Once the first write begins, finish the commit or rollback even if cancelled.
        if let Err(error) = write(&mut self.target, self.edit.content.as_bytes()) {
            if write(&mut self.target, self.edit.base.text.as_bytes()).is_err()
                || root
                    .verify_edit_target(&self.parent, &self.edit.path, &self.target)
                    .is_err()
            {
                return Err(Error::RecoveryRequired(self.name));
            }
            paths::set_delete_on_close(&self.backup)
                .map_err(|_| Error::RecoveryRequired(self.name))?;
            return Err(error.into());
        }
        if root
            .verify_edit_target(&self.parent, &self.edit.path, &self.target)
            .is_err()
        {
            let _ = write(&mut self.target, self.edit.base.text.as_bytes());
            return Err(Error::RecoveryRequired(self.name));
        }
        paths::set_delete_on_close(&self.backup)
            .map_err(|_| Error::RecoveryRequired(self.name.clone()))?;
        let mut result = json!({
            "path": self.edit.path.text(),
            "edit": "applied",
            "diff": self.edit.diff,
            "bytes": self.edit.content.len(),
        });
        if let Ok(info) = paths::info(&self.target) {
            let updated_revision = revision_for_bytes(
                info.ftLastWriteTime,
                self.edit.base.identity,
                self.edit.content.as_bytes(),
            );
            result["revision"] = json!(updated_revision);
        }
        Ok(result)
    }
}

pub(super) fn apply_batched_writes(root: &Root, staged: Vec<StagedEdit>) -> Vec<Result<Value>> {
    if staged.len() > 1 {
        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(staged.len());
            for item in &staged {
                handles.push(scope.spawn(move || item.backup_handle().sync_all()));
            }
            for handle in handles {
                let _ = handle.join();
            }
        });
    } else if let Some(first) = staged.first() {
        let _ = first.backup_handle().sync_all();
    }
    if staged.len() > 1 {
        std::thread::scope(|scope| {
            let handles: Vec<_> = staged
                .into_iter()
                .map(|item| scope.spawn(move || item.commit(root, write_contents)))
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or(Err(Error::Conflict)))
                .collect()
        })
    } else {
        staged
            .into_iter()
            .map(|item| item.commit(root, write_contents))
            .collect()
    }
}

pub(super) fn restore_bytes(
    root: &Root,
    path: &Relative,
    bytes: &[u8],
    cancel: &CancellationToken,
) -> Result<()> {
    check_cancel(cancel)?;
    match root.editable_file(path) {
        Ok((parent, mut target)) => {
            let name = Root::recovery_name(&target)?;
            root.check_recovery(&name)?;
            root.verify_edit_target(&parent, path, &target)?;
            write_contents(&mut target, bytes)?;
            root.verify_edit_target(&parent, path, &target)?;
            Ok(())
        }
        Err(Error::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
            let (mut parents, target) = root.create_target(path, cancel)?;
            let stage =
                StagedFile::new_bytes(&parents, target.parent().ok_or(Error::Denied)?, bytes)?;
            check_cancel(cancel)?;
            stage.publish(&target, &mut parents)
        }
        Err(error) => Err(error),
    }
}

pub(super) fn remove_file(root: &Root, path: &Relative, cancel: &CancellationToken) -> Result<()> {
    check_cancel(cancel)?;
    let (parent, target) = root.target(path)?;
    match paths::open_deletable_file(&target) {
        Ok(file) => {
            root.check_recovery(&Root::recovery_name(&file)?)?;
            root.finish_delete(&parent, &target, file)?;
            Ok(())
        }
        Err(Error::Io(error)) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn write_contents(file: &mut File, contents: &[u8]) -> io::Result<()> {
    file.seek(SeekFrom::Start(0))?;
    file.write_all(contents)?;
    file.set_len(contents.len() as u64)?;
    file.sync_all()
}

pub(super) struct Proposal {
    pub(super) path: Relative,
    base: Base,
    content: String,
    diff: String,
}

impl Proposal {
    pub(super) fn confirm(
        self,
        root: &Root,
        cancel: &CancellationToken,
    ) -> Result<(Value, Option<Self>)> {
        check_cancel(cancel)?;
        check_base(root, &self.path, &self.base.revision)?;
        let changed = !self.diff.is_empty();
        let mut result = json!({
            "path": self.path.text(),
            "edit": if changed { "unapplied" } else { "unchanged" },
            "diff": self.diff,
        });
        if changed {
            result["apply_guidance"] = json!(
                "Review the diff, then use edit_file or write_file with the current revision to apply it."
            );
        }
        Ok((result, changed.then_some(self)))
    }
}

pub(super) fn check_base(root: &Root, path: &Relative, revision: &str) -> Result<()> {
    let current = Base::read(root, path).map_err(conflict_if_changed)?;
    if current.revision == revision {
        Ok(())
    } else {
        Err(Error::RevisionMismatch)
    }
}

fn line_endings(input: &str, style: &str) -> String {
    let mut crlf = false;
    let mut lf = false;
    for (index, _) in style.match_indices('\n') {
        if index > 0 && style.as_bytes()[index - 1] == b'\r' {
            crlf = true;
        } else {
            lf = true;
        }
    }
    match (crlf, lf) {
        (true, false) => input.replace("\r\n", "\n").replace('\n', "\r\n"),
        (false, true) => input.replace("\r\n", "\n"),
        _ => input.to_owned(),
    }
}

fn conflict_if_changed(error: Error) -> Error {
    match error {
        Error::Io(ref io) if io.kind() == io::ErrorKind::NotFound => Error::RevisionMismatch,
        Error::Io(ref io)
            if io.raw_os_error().is_some_and(|code| {
                matches!(code as u32, ERROR_LOCK_VIOLATION | ERROR_SHARING_VIOLATION)
            }) =>
        {
            Error::Conflict
        }
        Error::Text | Error::ReadFileLimit { .. } => Error::RevisionMismatch,
        error => error,
    }
}

fn diff(path: &str, base: Option<&str>, proposed: &str) -> Result<String> {
    diff_optional(path, base, Some(proposed))
}

pub(super) fn diff_optional(
    path: &str,
    base: Option<&str>,
    proposed: Option<&str>,
) -> Result<String> {
    if let Some(proposed) = proposed {
        if proposed.contains('\0') {
            return Err(Error::Text);
        }
        if proposed.len() > MAX_FILE {
            return Err(Error::EditSizeLimit {
                path: path.into(),
                limit: MAX_FILE,
            });
        }
    }
    if base == proposed {
        return Ok(String::new());
    }
    let old: Vec<_> = base.unwrap_or_default().split_inclusive('\n').collect();
    let new: Vec<_> = proposed.unwrap_or_default().split_inclusive('\n').collect();
    if base.is_none() && old.is_empty() && new.is_empty() {
        // Git represents empty-file creation with an index entry and no hunk.
        return Ok(format!(
            "diff --git a/{path} b/{path}\nnew file mode 100644\nindex 0000000..e69de29\n"
        ));
    }
    if proposed.is_none() && old.is_empty() && new.is_empty() {
        return Ok(format!(
            "diff --git a/{path} b/{path}\ndeleted file mode 100644\nindex e69de29..0000000\n"
        ));
    }
    let prefix = old
        .iter()
        .zip(&new)
        .take_while(|(left, right)| left == right)
        .count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(left, right)| left == right)
        .count();
    let start = prefix.saturating_sub(3);
    let context = suffix.min(3);
    let old_end = old.len() - suffix;
    let new_end = new.len() - suffix;
    let before_path = base
        .map(|_| format!("a/{path}\t"))
        .unwrap_or_else(|| "/dev/null".into());
    let after_path = proposed
        .map(|_| format!("b/{path}\t"))
        .unwrap_or_else(|| "/dev/null".into());
    let mut patch = format!("--- {before_path}\n+++ {after_path}\n");
    let old_count = old_end + context - start;
    let new_count = new_end + context - start;
    let old_line = start + usize::from(old_count != 0);
    let new_line = start + usize::from(new_count != 0);
    writeln!(
        patch,
        "@@ -{old_line},{old_count} +{new_line},{new_count} @@"
    )
    .expect("write string");
    let patch_limit = || Error::PatchLimit { path: path.into() };
    let changes =
        changed_lines(&old[prefix..old_end], &new[prefix..new_end]).ok_or_else(patch_limit)?;
    let unchanged = |line| (' ', line);
    let lines = old[start..prefix]
        .iter()
        .copied()
        .map(unchanged)
        .chain(changes)
        .chain(
            old[old_end..old_end + context]
                .iter()
                .copied()
                .map(unchanged),
        );
    for (marker, line) in lines {
        if patch.len() + line.len() + 32 > PATCH_OUTPUT {
            return Err(patch_limit());
        }
        patch.push(marker);
        patch.push_str(line);
        if !line.ends_with('\n') {
            patch.push_str("\n\\ No newline at end of file\n");
        }
    }
    if json!(&patch).to_string().len() > PATCH_OUTPUT {
        return Err(patch_limit());
    }
    Ok(patch)
}

fn changed_lines<'a>(old: &[&'a str], new: &[&'a str]) -> Option<Vec<(char, &'a str)>> {
    if old.len() + new.len() > PATCH_OUTPUT / 2 {
        return None;
    }
    let columns = new.len() + 1;
    let cells = (old.len() + 1) * columns;
    if cells > 1024 * 1024 {
        return None;
    }
    // Keep shared interior lines as context as well as the shared prefix and suffix.
    let mut common = vec![0_u16; cells];
    for (row, &left) in old.iter().enumerate().rev() {
        for (column, &right) in new.iter().enumerate().rev() {
            let index = row * columns + column;
            common[index] = if left == right {
                common[index + columns + 1] + 1
            } else {
                common[index + columns].max(common[index + 1])
            };
        }
    }
    let mut changes = Vec::with_capacity(old.len() + new.len());
    let (mut row, mut column) = (0, 0);
    while row < old.len() && column < new.len() {
        let index = row * columns + column;
        if old[row] == new[column] {
            changes.push((' ', old[row]));
            row += 1;
            column += 1;
        } else if common[index + columns] >= common[index + 1] {
            changes.push(('-', old[row]));
            row += 1;
        } else {
            changes.push(('+', new[column]));
            column += 1;
        }
    }
    changes.extend(old[row..].iter().map(|&line| ('-', line)));
    changes.extend(new[column..].iter().map(|&line| ('+', line)));
    Some(changes)
}
