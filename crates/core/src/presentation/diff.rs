use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::ops::Range;

pub const FILE_PAGE: usize = 32;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RunFileStatus {
    Created,
    Modified,
    Deleted,
    Renamed,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RunEditFile {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    pub added: usize,
    pub removed: usize,
    pub status: RunFileStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub binary: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub snapshot_omitted: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RunEditSummary {
    pub run_id: i64,
    pub files: Vec<RunEditFile>,
    pub total_added: usize,
    pub total_removed: usize,
    pub diff_artifact: String,
    #[serde(default)]
    pub undone: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
}

pub fn counts(patch: &str) -> Option<Counts> {
    scan(patch, |_| {}).ok().flatten()
}

fn escape_git_path(path: &str) -> String {
    if path.contains([' ', '"', '\\', '\t']) {
        let escaped = path.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{escaped}\"")
    } else {
        path.to_owned()
    }
}

/// Ensure a file patch starts with a `diff --git` header so `file_patches` splits multi-file runs.
pub fn format_git_patch_section(path: &str, status: RunFileStatus, patch: &str) -> String {
    if patch.starts_with("diff --git ") {
        return if patch.ends_with('\n') {
            patch.to_owned()
        } else {
            format!("{patch}\n")
        };
    }
    let a = escape_git_path(&format!("a/{path}"));
    let b = escape_git_path(&format!("b/{path}"));
    let header = format!("diff --git {a} {b}\n");
    let mode = match status {
        RunFileStatus::Created => "new file mode 100644\n",
        RunFileStatus::Deleted => "deleted file mode 100644\n",
        RunFileStatus::Modified | RunFileStatus::Renamed => "",
    };
    if patch.is_empty() || patch.ends_with('\n') {
        format!("{header}{mode}{patch}")
    } else {
        format!("{header}{mode}{patch}\n")
    }
}

pub fn format_rename_patch_section(
    old_path: &str,
    new_path: &str,
    similarity: u8,
    body_patch: &str,
) -> String {
    let a = escape_git_path(&format!("a/{old_path}"));
    let b = escape_git_path(&format!("b/{new_path}"));
    let mut out = format!(
        "diff --git {a} {b}\nsimilarity index {similarity}%\nrename from {old_path}\nrename to {new_path}\n"
    );
    if !body_patch.is_empty() {
        out.push_str(body_patch);
        if !body_patch.ends_with('\n') {
            out.push('\n');
        }
    }
    out
}

/// Generate a multi-hunk unified diff between optional `old` and `new` UTF-8 text buffers.
pub fn consolidated_unified_diff(
    old_path: Option<&str>,
    new_path: Option<&str>,
    old: Option<&str>,
    new: Option<&str>,
) -> String {
    use std::fmt::Write as _;

    if old == new {
        return String::new();
    }
    let old_lines: Vec<&str> = old.unwrap_or_default().split_inclusive('\n').collect();
    let new_lines: Vec<&str> = new.unwrap_or_default().split_inclusive('\n').collect();
    if old.is_none() && old_lines.is_empty() && new_lines.is_empty() {
        let p = new_path.unwrap_or("file");
        return format!("diff --git a/{p} b/{p}\nnew file mode 100644\nindex 0000000..e69de29\n");
    }
    if new.is_none() && old_lines.is_empty() && new_lines.is_empty() {
        let p = old_path.unwrap_or("file");
        return format!(
            "diff --git a/{p} b/{p}\ndeleted file mode 100644\nindex e69de29..0000000\n"
        );
    }

    let ops = diff_ops(&old_lines, &new_lines);
    let changed_indices: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter_map(|(ix, op)| (!matches!(op, DiffOp::Equal(_, _))).then_some(ix))
        .collect();
    if changed_indices.is_empty() {
        return String::new();
    }

    let before_hdr = old_path
        .map(|p| format!("a/{p}"))
        .unwrap_or_else(|| "/dev/null".into());
    let after_hdr = new_path
        .map(|p| format!("b/{p}"))
        .unwrap_or_else(|| "/dev/null".into());
    let mut patch = format!("--- {before_hdr}\n+++ {after_hdr}\n");

    const CONTEXT: usize = 3;
    let mut group_start_idx = 0usize;
    while group_start_idx < changed_indices.len() {
        let mut group_end_idx = group_start_idx;
        while group_end_idx + 1 < changed_indices.len()
            && changed_indices[group_end_idx + 1]
                <= changed_indices[group_end_idx] + 2 * CONTEXT + 1
        {
            group_end_idx += 1;
        }
        let op_start = changed_indices[group_start_idx].saturating_sub(CONTEXT);
        let op_end = (changed_indices[group_end_idx] + CONTEXT + 1).min(ops.len());
        let mut old_count = 0usize;
        let mut new_count = 0usize;
        let mut first_old: Option<usize> = None;
        let mut first_new: Option<usize> = None;
        for op in &ops[op_start..op_end] {
            match *op {
                DiffOp::Equal(o, n) => {
                    first_old.get_or_insert(o + 1);
                    first_new.get_or_insert(n + 1);
                    old_count += 1;
                    new_count += 1;
                }
                DiffOp::Delete(o, n) => {
                    first_old.get_or_insert(o + 1);
                    first_new.get_or_insert(n + usize::from(new.is_some()));
                    old_count += 1;
                }
                DiffOp::Insert(o, n) => {
                    first_old.get_or_insert(o + usize::from(old.is_some()));
                    first_new.get_or_insert(n + 1);
                    new_count += 1;
                }
            }
        }
        let old_start = if old_count == 0 {
            first_old.unwrap_or(0)
        } else {
            first_old.unwrap_or(1)
        };
        let new_start = if new_count == 0 {
            first_new.unwrap_or(0)
        } else {
            first_new.unwrap_or(1)
        };
        writeln!(
            patch,
            "@@ -{old_start},{old_count} +{new_start},{new_count} @@"
        )
        .expect("write hunk header");
        for op in &ops[op_start..op_end] {
            let (marker, line) = match *op {
                DiffOp::Equal(o, _) => (' ', old_lines[o]),
                DiffOp::Delete(o, _) => ('-', old_lines[o]),
                DiffOp::Insert(_, n) => ('+', new_lines[n]),
            };
            patch.push(marker);
            patch.push_str(line);
            if !line.ends_with('\n') {
                patch.push_str("\n\\ No newline at end of file\n");
            }
        }
        group_start_idx = group_end_idx + 1;
    }
    patch
}

#[derive(Clone, Copy)]
enum DiffOp {
    Equal(usize, usize),
    Delete(usize, usize),
    Insert(usize, usize),
}

fn diff_ops(old: &[&str], new: &[&str]) -> Vec<DiffOp> {
    let prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let old_mid = &old[prefix..old.len() - suffix];
    let new_mid = &new[prefix..new.len() - suffix];
    let mut ops = Vec::with_capacity(old.len() + new.len());
    for i in 0..prefix {
        ops.push(DiffOp::Equal(i, i));
    }

    let cells = (old_mid.len() + 1).saturating_mul(new_mid.len() + 1);
    if cells <= 2 * 1024 * 1024 {
        let cols = new_mid.len() + 1;
        let mut lcs = vec![0_u32; cells];
        for (r, &l) in old_mid.iter().enumerate().rev() {
            for (c, &rn) in new_mid.iter().enumerate().rev() {
                let idx = r * cols + c;
                lcs[idx] = if l == rn {
                    lcs[idx + cols + 1] + 1
                } else {
                    lcs[idx + cols].max(lcs[idx + 1])
                };
            }
        }
        let (mut r, mut c) = (0usize, 0usize);
        while r < old_mid.len() && c < new_mid.len() {
            let idx = r * cols + c;
            if old_mid[r] == new_mid[c] {
                ops.push(DiffOp::Equal(prefix + r, prefix + c));
                r += 1;
                c += 1;
            } else if lcs[idx + cols] >= lcs[idx + 1] {
                ops.push(DiffOp::Delete(prefix + r, prefix + c));
                r += 1;
            } else {
                ops.push(DiffOp::Insert(prefix + r, prefix + c));
                c += 1;
            }
        }
        while r < old_mid.len() {
            ops.push(DiffOp::Delete(prefix + r, prefix + c));
            r += 1;
        }
        while c < new_mid.len() {
            ops.push(DiffOp::Insert(prefix + r, prefix + c));
            c += 1;
        }
    } else {
        for r in 0..old_mid.len() {
            ops.push(DiffOp::Delete(prefix + r, prefix));
        }
        for c in 0..new_mid.len() {
            ops.push(DiffOp::Insert(old.len() - suffix, prefix + c));
        }
    }

    let old_tail = old.len() - suffix;
    let new_tail = new.len() - suffix;
    for k in 0..suffix {
        ops.push(DiffOp::Equal(old_tail + k, new_tail + k));
    }
    ops
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Edit,
    Staged,
    Unstaged,
}

impl Source {
    pub fn patch(self, result: &Value) -> Option<&str> {
        let field = match self {
            Self::Edit => "diff",
            Self::Staged => "staged",
            Self::Unstaged => "unstaged",
        };
        let mut patch = result["result"][field].as_str()?;
        if self != Self::Edit
            && legacy_git_cutoff(result)
            && let Some(last) = file_patches(patch).last()
            && scan(last, |_| {}).is_err()
        {
            patch = &patch[..patch.len() - last.len()];
        }
        (!patch.is_empty()).then_some(patch)
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct FileSummary {
    pub source: Source,
    pub index: usize,
    pub path: String,
    pub counts: Option<Counts>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Counts {
    pub added: usize,
    pub removed: usize,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Summary {
    pub files: Vec<FileSummary>,
    pub total: usize,
}

pub fn has_cards(result: &Value) -> bool {
    result["result"]["git_capture"].is_object()
        || legacy_git_cutoff(result)
        || result["patch_summary"]["total"].as_u64().unwrap_or(0) > 0
        || [Source::Edit, Source::Staged, Source::Unstaged]
            .into_iter()
            .any(|source| source.patch(result).is_some())
}

fn legacy_git_cutoff(result: &Value) -> bool {
    let details = &result["result"];
    details["truncated"] == true
        && !details["git_capture"].is_object()
        && (result["legacy_git_truncated"] == true
            || details["staged"].is_string()
            || details["unstaged"].is_string()
            || result["patch_summary"]["files"]
                .as_array()
                .is_some_and(|files| {
                    files
                        .iter()
                        .any(|file| matches!(file["source"].as_str(), Some("staged" | "unstaged")))
                }))
}

pub fn git_capture_notice(result: &Value) -> Option<String> {
    let capture = &result["result"]["git_capture"];
    let sections: Vec<_> = [
        ("status_truncated", "status"),
        ("staged_truncated", "staged diff"),
        ("unstaged_truncated", "unstaged diff"),
    ]
    .into_iter()
    .filter_map(|(field, label)| (capture[field] == true).then_some(label))
    .collect();
    if sections.is_empty() {
        return legacy_git_cutoff(result)
            .then(|| "This Git snapshot contains partial output. Run a new Git diff for the affected file.".into());
    }
    let kib = capture["limit_bytes"].as_u64()? / 1024;
    let sections = sections.join(", ");
    Some(if let Some(file) = capture["file"].as_str() {
        format!(
            "Git capture reached {kib} KiB for {file} ({sections}). Only complete output records are shown."
        )
    } else {
        format!(
            "Git capture reached {kib} KiB ({sections}). Only complete output records are shown. Request a Git diff for the affected file to narrow the capture."
        )
    })
}

pub fn summarize(result: &Value, limit: usize) -> Summary {
    if result["details_archived"] == true {
        return serde_json::from_value(result["patch_summary"].clone()).unwrap_or_default();
    }
    let mut summary = Summary::default();
    for source in [Source::Edit, Source::Staged, Source::Unstaged] {
        let Some(patch) = source.patch(result) else {
            continue;
        };
        for (index, patch) in file_patches(patch).enumerate() {
            summary.total += 1;
            if summary.files.len() < limit {
                let fallback = result["result"]["path"].as_str().unwrap_or("Patch");
                let path = if source == Source::Edit {
                    result["result"]["path"].as_str().map(str::to_owned)
                } else {
                    None
                };
                summary.files.push(FileSummary {
                    source,
                    index,
                    path: path
                        .or_else(|| file_path(patch))
                        .unwrap_or_else(|| fallback.to_owned()),
                    counts: scan(patch, |_| {}).ok().flatten(),
                });
            }
        }
    }
    summary
}

pub fn archive(result: &mut Value) {
    if result["details_archived"] == true {
        return;
    }
    let legacy_git_truncated = legacy_git_cutoff(result);
    let mut summary = summarize(result, FILE_PAGE);
    for file in &mut summary.files {
        if let Some((end, _)) = file.path.char_indices().nth(512) {
            file.path.truncate(end);
            file.path.push('…');
        }
    }
    let details = &result["result"];
    let have_diff = ["diff", "staged", "unstaged", "porcelain"]
        .iter()
        .any(|key| details.get(key).is_some());
    *result = json!({
        "status": result["status"],
        "result": {
            "path": details["path"], "edit": details["edit"],
            "truncated": details["truncated"], "git_capture": details["git_capture"],
        },
        "details_archived": true,
        "details_have_diff": have_diff,
    });
    if legacy_git_truncated {
        result["legacy_git_truncated"] = true.into();
    }
    if summary.total > 0 {
        result["patch_summary"] = json!(summary);
    }
}

/// Split at Git's file boundaries without changing any patch bytes.
pub fn file_patches(patch: &str) -> impl Iterator<Item = &str> {
    let mut offset = 0;
    let mut boundaries = patch.split_inclusive('\n').filter_map(move |line| {
        let start = offset;
        offset += line.len();
        (start > 0 && line.starts_with("diff --git ")).then_some(start)
    });
    let mut start = 0;
    std::iter::from_fn(move || {
        if start == patch.len() {
            return None;
        }
        let end = boundaries.next().unwrap_or(patch.len());
        let file = &patch[start..end];
        start = end;
        Some(file)
    })
}

#[cfg(test)]
#[test]
fn archived_git_capture_keeps_section_and_exact_file() {
    let mut result = json!({"result": {
        "staged": "", "unstaged": "", "truncated": true,
        "git_capture": {"limit_bytes": 262144, "staged_truncated": true, "file": "large.txt"},
    }});
    let before = git_capture_notice(&result).unwrap();
    assert!(before.contains("256 KiB for large.txt (staged diff)"));
    assert!(has_cards(&result));
    archive(&mut result);
    assert_eq!(
        git_capture_notice(&result).as_deref(),
        Some(before.as_str())
    );
    assert!(has_cards(&result));

    let mut legacy = json!({"result": {
        "truncated": true,
        "unstaged": "diff --git a/old b/old\n--- a/old\n+++ b/old\n@@ -1 +1 @@\n-old\n",
    }});
    assert!(Source::Unstaged.patch(&legacy).is_none());
    archive(&mut legacy);
    assert!(git_capture_notice(&legacy).is_some());
    assert!(has_cards(&legacy));
}

fn quoted_path(text: &str) -> Option<(String, &str)> {
    let mut bytes = text.strip_prefix('"')?.bytes();
    let mut decoded = Vec::new();
    loop {
        let byte = match bytes.next()? {
            b'"' => {
                let end = text.len() - bytes.len();
                return Some((String::from_utf8(decoded).ok()?, &text[end..]));
            }
            b'\\' => match bytes.next()? {
                b'\\' => b'\\',
                b'"' => b'"',
                b'a' => 7,
                b'b' => 8,
                b't' => b'\t',
                b'n' => b'\n',
                b'v' => 11,
                b'f' => 12,
                b'r' => b'\r',
                digit @ b'0'..=b'3' => {
                    let mut value = digit - b'0';
                    for _ in 0..2 {
                        let digit = bytes.next()?;
                        if !(b'0'..=b'7').contains(&digit) {
                            return None;
                        }
                        value = value * 8 + (digit - b'0');
                    }
                    value
                }
                _ => return None,
            },
            byte => byte,
        };
        decoded.push(byte);
    }
}

fn patch_path(text: &str, prefix: &str) -> Option<String> {
    if text.starts_with('"') {
        let (path, _) = quoted_path(text)?;
        return path.strip_prefix(prefix).map(str::to_owned);
    }
    let path = text.split('\t').next()?;
    path.strip_prefix(prefix).map(str::to_owned)
}

fn file_path(patch: &str) -> Option<String> {
    let mut old = None;
    let mut rename_to = None;
    let mut git = None;
    for line in patch.lines() {
        if line.starts_with("@@") {
            break;
        }
        if let Some(path) = line.strip_prefix("rename to ") {
            rename_to = Some(path.trim().to_owned());
        }
        if let Some(path) = line.strip_prefix("+++ ").and_then(|s| patch_path(s, "b/")) {
            return Some(path);
        }
        if let Some(line) = line.strip_prefix("--- ") {
            old = patch_path(line, "a/");
        }
        if let Some(line) = line.strip_prefix("diff --git ") {
            git = if line.starts_with('"') {
                quoted_path(line).and_then(|(_, tail)| patch_path(tail.strip_prefix(' ')?, "b/"))
            } else {
                line.strip_prefix("a/").and_then(|pair| {
                    pair.match_indices(" b/").find_map(|(split, _)| {
                        let new = &pair[split + 3..];
                        (pair[..split] == *new).then(|| new.to_owned())
                    })
                })
            };
        }
    }
    rename_to.or(old).or(git)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Metadata,
    Hunk,
    Added,
    Removed,
    Context,
}

#[derive(Clone, Debug)]
pub struct Line<'a> {
    pub kind: Kind,
    pub old: Option<usize>,
    pub new: Option<usize>,
    pub text: &'a str,
    pub changed: Option<Range<usize>>,
}

#[derive(Debug)]
pub struct InvalidPatch;

struct Position {
    number: usize,
    remaining: usize,
}

impl Position {
    fn parse(range: &str, prefix: char) -> Option<Self> {
        let range = range.strip_prefix(prefix)?;
        let (number, count) = range.split_once(',').unwrap_or((range, "1"));
        let number: usize = number.parse().ok()?;
        let remaining = count.parse().ok()?;
        number.checked_add(remaining)?;
        Some(Self { number, remaining })
    }

    fn advance(&mut self) -> Result<usize, InvalidPatch> {
        self.remaining = self.remaining.checked_sub(1).ok_or(InvalidPatch)?;
        let number = self.number;
        self.number += 1;
        Ok(number)
    }
}

fn scan<'a>(
    patch: &'a str,
    mut emit: impl FnMut(Line<'a>),
) -> Result<Option<Counts>, InvalidPatch> {
    let mut positions: Option<(Position, Position)> = None;
    let mut counts = Counts::default();
    let mut metadata = false;
    let mut binary = false;
    for text in patch.lines() {
        let mut row = Line {
            kind: Kind::Metadata,
            old: None,
            new: None,
            text,
            changed: None,
        };
        if text.starts_with("@@") && !binary {
            if positions
                .as_ref()
                .is_some_and(|(old, new)| old.remaining != 0 || new.remaining != 0)
            {
                return Err(InvalidPatch);
            }
            let mut parts = text.strip_prefix("@@ ").ok_or(InvalidPatch)?.split(' ');
            let old =
                Position::parse(parts.next().ok_or(InvalidPatch)?, '-').ok_or(InvalidPatch)?;
            let new =
                Position::parse(parts.next().ok_or(InvalidPatch)?, '+').ok_or(InvalidPatch)?;
            if parts.next() != Some("@@") {
                return Err(InvalidPatch);
            }
            positions = Some((old, new));
            row.kind = Kind::Hunk;
        } else if let Some((old, new)) = &mut positions {
            row.kind = match text.as_bytes().first() {
                Some(b'+') => {
                    row.new = Some(new.advance()?);
                    counts.added += 1;
                    Kind::Added
                }
                Some(b'-') => {
                    row.old = Some(old.advance()?);
                    counts.removed += 1;
                    Kind::Removed
                }
                Some(b' ') => {
                    row.old = Some(old.advance()?);
                    row.new = Some(new.advance()?);
                    Kind::Context
                }
                _ if text == "\\ No newline at end of file" => Kind::Metadata,
                _ => return Err(InvalidPatch),
            };
            if row.kind != Kind::Metadata {
                row.text = &text[1..];
            }
        } else {
            metadata |= [
                "diff --git ",
                "--- ",
                "+++ ",
                "rename from ",
                "rename to ",
                "similarity index ",
                "Binary files ",
                "GIT binary patch",
            ]
            .iter()
            .any(|prefix| text.starts_with(prefix));
            binary |= text.starts_with("Binary files ") || text == "GIT binary patch";
        }
        emit(row);
    }
    match positions {
        Some((old, new)) if old.remaining == 0 && new.remaining == 0 => Ok(Some(counts)),
        None if metadata => Ok(None),
        _ => Err(InvalidPatch),
    }
}

pub fn lines(patch: &str) -> Result<Vec<Line<'_>>, InvalidPatch> {
    let mut rows = Vec::new();
    scan(patch, |row| rows.push(row))?;
    let mut start = 0;
    while start < rows.len() {
        if !matches!(rows[start].kind, Kind::Added | Kind::Removed) {
            start += 1;
            continue;
        }
        let end = start
            + rows[start..]
                .iter()
                .take_while(|line| {
                    matches!(line.kind, Kind::Added | Kind::Removed)
                        || line.text == "\\ No newline at end of file"
                })
                .count();
        let removed: Vec<_> = (start..end)
            .filter(|&i| rows[i].kind == Kind::Removed)
            .collect();
        let added: Vec<_> = (start..end)
            .filter(|&i| rows[i].kind == Kind::Added)
            .collect();
        for (old, new) in removed.into_iter().zip(added) {
            let (before, after) = changed_ranges(rows[old].text, rows[new].text);
            rows[old].changed = (!before.is_empty()).then_some(before);
            rows[new].changed = (!after.is_empty()).then_some(after);
        }
        start = end;
    }
    Ok(rows)
}

fn changed_ranges(old: &str, new: &str) -> (Range<usize>, Range<usize>) {
    let prefix: usize = old
        .chars()
        .zip(new.chars())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len_utf8())
        .sum();
    let suffix: usize = old[prefix..]
        .chars()
        .rev()
        .zip(new[prefix..].chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len_utf8())
        .sum();
    (prefix..old.len() - suffix, prefix..new.len() - suffix)
}

#[derive(Clone, Debug)]
pub struct SideCell<'a> {
    pub line_number: Option<usize>,
    pub kind: Kind,
    pub text: &'a str,
    pub changed: Option<Range<usize>>,
}

#[derive(Clone, Debug)]
pub enum SideBySideRow<'a> {
    Metadata(&'a str),
    Hunk(&'a str),
    Pair {
        left: Option<SideCell<'a>>,
        right: Option<SideCell<'a>>,
    },
}

pub fn side_by_side_rows(patch: &str) -> Result<Vec<SideBySideRow<'_>>, InvalidPatch> {
    let rows = lines(patch)?;
    let mut out = Vec::new();
    let mut idx = 0usize;
    while idx < rows.len() {
        let row = &rows[idx];
        match row.kind {
            Kind::Metadata => {
                if row.text != "\\ No newline at end of file" {
                    out.push(SideBySideRow::Metadata(row.text));
                }
                idx += 1;
            }
            Kind::Hunk => {
                out.push(SideBySideRow::Hunk(row.text));
                idx += 1;
            }
            Kind::Context => {
                out.push(SideBySideRow::Pair {
                    left: Some(SideCell {
                        line_number: row.old,
                        kind: Kind::Context,
                        text: row.text,
                        changed: None,
                    }),
                    right: Some(SideCell {
                        line_number: row.new,
                        kind: Kind::Context,
                        text: row.text,
                        changed: None,
                    }),
                });
                idx += 1;
            }
            Kind::Removed | Kind::Added => {
                let start = idx;
                while idx < rows.len()
                    && (matches!(rows[idx].kind, Kind::Removed | Kind::Added)
                        || rows[idx].text == "\\ No newline at end of file")
                {
                    idx += 1;
                }
                let removed: Vec<&Line<'_>> = rows[start..idx]
                    .iter()
                    .filter(|l| l.kind == Kind::Removed)
                    .collect();
                let added: Vec<&Line<'_>> = rows[start..idx]
                    .iter()
                    .filter(|l| l.kind == Kind::Added)
                    .collect();
                let max_len = removed.len().max(added.len());
                for i in 0..max_len {
                    let left = removed.get(i).map(|l| SideCell {
                        line_number: l.old,
                        kind: Kind::Removed,
                        text: l.text,
                        changed: l.changed.clone(),
                    });
                    let right = added.get(i).map(|l| SideCell {
                        line_number: l.new,
                        kind: Kind::Added,
                        text: l.text,
                        changed: l.changed.clone(),
                    });
                    out.push(SideBySideRow::Pair { left, right });
                }
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const EDIT: &str = "--- a/test.rs\t\r\n+++ b/test.rs\t\r\n@@ -18,3 +30,4 @@ example\r\n context\r\n--- café 字 fin\r\n+++ café 🐈 fin\r\n+new row\r\n last\r\n@@ -82 +93 @@\r\n-finish;\r\n\\ No newline at end of file\r\n+finish!\r\n\\ No newline at end of file\r\n";

    #[test]
    fn rows_keep_both_numbers_and_pair_changed_unicode() {
        let rows = lines(EDIT).unwrap();
        let code: Vec<_> = rows
            .iter()
            .filter(|r| r.old.is_some() || r.new.is_some())
            .collect();
        assert_eq!(
            code.iter().map(|r| (r.old, r.new)).collect::<Vec<_>>(),
            [
                (Some(18), Some(30)),
                (Some(19), None),
                (None, Some(31)),
                (None, Some(32)),
                (Some(20), Some(33)),
                (Some(82), None),
                (None, Some(93)),
            ]
        );
        assert_eq!(code[1].text, "-- café 字 fin");
        assert_eq!(code[2].text, "++ café 🐈 fin");
        assert_eq!(code[3].changed, None);
        assert_eq!(&code[5].text[code[5].changed.clone().unwrap()], ";");
        assert_eq!(&code[6].text[code[6].changed.clone().unwrap()], "!");
        assert_eq!(changed_ranges("aé字!", "aé🐈!"), (3..6, 3..7));
        assert_eq!(changed_ranges("café", "café!"), (5..5, 5..6));
        assert_eq!(
            scan(EDIT, |_| {}).unwrap(),
            Some(Counts {
                added: 3,
                removed: 2
            })
        );
        assert_eq!(file_patches(EDIT).next(), Some(EDIT));
    }

    #[test]
    fn git_sections_keep_exact_bytes_paths_and_source() {
        let create = "diff --git a/new file b/new file\nnew file mode 100644\n--- /dev/null\n+++ b/new file\t\n@@ -0,0 +1 @@\n+new\n";
        let delete = "diff --git a/old b/old\ndeleted file mode 100644\n--- a/old\n+++ /dev/null\n@@ -1 +0,0 @@\n-old\n";
        let binary =
            "diff --git \"a/caf\\303\\251.png\" \"b/caf\\303\\251.png\"\nBinary files differ\n";
        let mode = "diff --git a/path b/with space b/path b/with space\nold mode 100644\nnew mode 100755\n";
        let staged = format!("{create}{delete}{binary}{mode}");
        assert!(file_patches(&staged).eq([create, delete, binary, mode]));
        let result = json!({"result": {"staged": staged, "unstaged": delete}});
        let summary = summarize(&result, FILE_PAGE);
        assert_eq!(summary.total, 5);
        assert_eq!(
            summary
                .files
                .iter()
                .map(|f| (f.source, f.path.as_str(), f.counts))
                .collect::<Vec<_>>(),
            [
                (
                    Source::Staged,
                    "new file",
                    Some(Counts {
                        added: 1,
                        removed: 0
                    })
                ),
                (
                    Source::Staged,
                    "old",
                    Some(Counts {
                        added: 0,
                        removed: 1
                    })
                ),
                (Source::Staged, "café.png", None),
                (Source::Staged, "path b/with space", None),
                (
                    Source::Unstaged,
                    "old",
                    Some(Counts {
                        added: 0,
                        removed: 1
                    })
                ),
            ]
        );
        assert!(
            lines(binary)
                .unwrap()
                .iter()
                .all(|row| row.kind == Kind::Metadata)
        );
        assert!(lines("@@ -1,2 +1,2 @@\n-a\n+b").is_err());
    }

    #[test]
    fn archive_projects_only_the_first_page_and_keeps_status_distinct() {
        let patch = "diff --git a/code b/code\n--- a/code\n+++ b/code\n@@ -1 +1 @@\n-a\n+b\n";
        let mut git = json!({"status": "success", "result": {
            "staged": patch.repeat(FILE_PAGE + 1), "porcelain": "M code", "truncated": true,
        }});
        archive(&mut git);
        assert!(has_cards(&git));
        let summary = summarize(&git, FILE_PAGE);
        assert_eq!(summary.total, FILE_PAGE + 1);
        assert_eq!(summary.files.len(), FILE_PAGE);
        assert_eq!(
            summary.files[0].counts,
            Some(Counts {
                added: 1,
                removed: 1
            })
        );
        assert_eq!(git["result"]["truncated"], true);
        assert!(Source::Staged.patch(&git).is_none());
        let projected = git.clone();
        archive(&mut git);
        assert_eq!(git, projected);
        let mut status = json!({"result": {"porcelain": "M code", "staged": ""}});
        assert!(!has_cards(&status));
        archive(&mut status);
        assert!(!has_cards(&status));
        assert_eq!(status["details_have_diff"], true);
    }

    #[test]
    fn consolidated_diff_and_side_by_side_pair_multi_hunk_and_renames() {
        let old = "line1\nline2\nline3\nline4\nline5\nline6\nline7\nline8\nline9\nline10\nline11\nline12\n";
        let new = "line1\nline2-edit\nline3\nline4\nline5\nline6\nline7\nline8\nline9\nline10\nline11-edit\nline12\n";
        let patch = consolidated_unified_diff(Some("a.rs"), Some("a.rs"), Some(old), Some(new));
        assert_eq!(patch.matches("@@ ").count(), 2);
        let sbs = side_by_side_rows(&patch).unwrap();
        assert!(sbs.iter().any(|row| matches!(
            row,
            SideBySideRow::Pair {
                left: Some(l),
                right: Some(r),
            } if l.kind == Kind::Removed && r.kind == Kind::Added
        )));

        let rename_only = format_rename_patch_section("old.rs", "dir/new.rs", 100, "");
        let parsed = summarize(&json!({ "result": { "diff": rename_only } }), FILE_PAGE);
        assert_eq!(parsed.files.len(), 1);
        assert_eq!(parsed.files[0].path, "dir/new.rs");
    }
}
