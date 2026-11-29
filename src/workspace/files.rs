use super::{
    Error, Result, check_cancel,
    paths::{self, CreatedParents, MAX_FILE, Relative, Root},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fmt::Write as _,
    fs::{self, File},
    io::{self, Write},
    path::Path,
};
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::Foundation::{ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION};

const READ_OUTPUT: usize = 8192;
const READ_MAX_LINES: usize = 400;
const PATCH_OUTPUT: usize = 32 * 1024;

struct Base {
    text: String,
    revision: String,
}

impl Base {
    fn read(root: &Root, path: &Relative) -> Result<Self> {
        let (_parent, file) = root.file(path)?;
        let bytes = paths::read(&file, MAX_FILE)?;
        let stamp = paths::info(&file)?.ftLastWriteTime;
        let mut hash = Sha256::new();
        hash.update(paths::identity(&file)?.bytes());
        hash.update(stamp.dwHighDateTime.to_le_bytes());
        hash.update(stamp.dwLowDateTime.to_le_bytes());
        hash.update(&bytes);
        Ok(Self {
            revision: format!("{:x}", hash.finalize()),
            text: text(bytes)?,
        })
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
    if start == 0 || count == 0 {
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
        let remaining = line.get(byte_offset..).ok_or(Error::Invalid)?;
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
        if remaining.len() < READ_OUTPUT - size {
            let whole = entry(remaining);
            let bytes = whole.to_string().len() + 1;
            if size + bytes <= READ_OUTPUT {
                size += bytes;
                lines.push(whole);
                continue;
            }
        }
        next_line = Some(index + 1);
        if lines.is_empty() {
            // JSON escaping can increase the page size, so size the actual result entry.
            let mut end = remaining.floor_char_boundary(remaining.len().min(READ_OUTPUT));
            while entry(&remaining[..end]).to_string().len() + 1 > READ_OUTPUT {
                end = remaining.floor_char_boundary(end / 2);
            }
            lines.push(entry(&remaining[..end]));
            next_byte_offset = Some(byte_offset + end);
        }
        break;
    }
    if offset > 0 && lines.is_empty() {
        return Err(Error::Invalid);
    }
    let mut result = json!({
        "path": path.text(),
        "revision": base.revision,
        "bom": text.len() != base.text.len(),
        "lines": lines,
        "truncated": next_line.is_some(),
        "next_line": next_line,
    });
    if let Some(offset) = next_byte_offset {
        result["next_byte_offset"] = json!(offset);
    }
    Ok(result)
}

pub(super) fn create(
    root: &Root,
    path: &Relative,
    contents: &str,
    cancel: &CancellationToken,
) -> Result<Value> {
    let proposed = diff(path.text(), None, contents)?;
    check_cancel(cancel)?;
    let (mut parents, target) = root.create_target(path, cancel)?;
    let stage = StagedFile::new(&parents, target.parent().ok_or(Error::Denied)?, contents)?;
    check_cancel(cancel)?;
    stage.publish(&target, &mut parents)?;
    Ok(json!({ "path": path.text(), "edit": "applied", "diff": proposed }))
}

pub(super) struct StagedFile {
    file: File,
}

impl StagedFile {
    pub(super) fn new(parents: &CreatedParents, parent: &Path, content: &str) -> Result<Self> {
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
        stage.file.write_all(content.as_bytes())?;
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
    if base.revision != revision {
        return Err(Error::Conflict);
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
            let start = source.find(&old).ok_or(Error::Conflict)?;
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
        // Phase 0 could not replace a file while denying other writers and renames.
        // Recheck the observed base, but never use that check as permission to replace.
        check_base(root, &self.path, &self.base.revision)?;
        let changed = !self.diff.is_empty();
        let mut result = json!({
            "path": self.path.text(),
            "edit": if changed { "unapplied" } else { "unchanged" },
            "diff": self.diff,
        });
        if changed {
            result["apply_guidance"] = json!(
                "Review the diff and apply it with your editor. With shell access, first test the latest proposal in this run using execute_command with use_preview set to true."
            );
        }
        Ok((result, changed.then_some(self)))
    }

    pub(super) fn apply_in_copy(&self, root: &Root, copy: &Path) -> Result<()> {
        check_base(root, &self.path, &self.base.revision)?;
        let target = self.path.join(copy);
        let observed = File::open(&target).map_err(|error| conflict_if_changed(error.into()))?;
        if paths::read(&observed, MAX_FILE)? != self.base.text.as_bytes() {
            return Err(Error::Conflict);
        }
        drop(observed);
        fs::write(target, &self.content)?;
        Ok(())
    }
}

pub(super) fn check_base(root: &Root, path: &Relative, revision: &str) -> Result<()> {
    let current = Base::read(root, path).map_err(conflict_if_changed)?;
    if current.revision == revision {
        Ok(())
    } else {
        Err(Error::Conflict)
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
        Error::Io(ref io)
            if io.kind() == io::ErrorKind::NotFound
                || io.raw_os_error().is_some_and(|code| {
                    matches!(code as u32, ERROR_LOCK_VIOLATION | ERROR_SHARING_VIOLATION)
                }) =>
        {
            Error::Conflict
        }
        Error::Text | Error::ReadFileLimit { .. } => Error::Conflict,
        error => error,
    }
}

fn diff(path: &str, base: Option<&str>, proposed: &str) -> Result<String> {
    if proposed.contains('\0') {
        return Err(Error::Text);
    }
    if proposed.len() > MAX_FILE {
        return Err(Error::EditSizeLimit {
            path: path.into(),
            limit: MAX_FILE,
        });
    }
    if base == Some(proposed) {
        return Ok(String::new());
    }
    let old: Vec<_> = base.unwrap_or_default().split_inclusive('\n').collect();
    let new: Vec<_> = proposed.split_inclusive('\n').collect();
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
    let mut patch = format!("--- {before_path}\n+++ b/{path}\t\n");
    if old.is_empty() && new.is_empty() {
        // A header-only diff would not describe the creation of an empty file.
        return Ok(format!(
            "diff --git a/{path} b/{path}\nnew file mode 100644\n"
        ));
    }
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
