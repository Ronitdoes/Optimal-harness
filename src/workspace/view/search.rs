use super::{
    Error, MAX_COPY, MAX_COPY_FILE, Relative, ReparsePolicy, Result, ViewEntry, WorkspaceInner,
    charge_copy, charge_entry, check_cancel, paths, runner, walk,
};
use globset::{GlobBuilder, GlobMatcher};
use regex::Regex;
use serde_json::{Value, json};
use std::{collections::BTreeMap, io, path::Path};
use tokio_util::sync::CancellationToken;

pub(super) fn internal(
    workspace: &WorkspaceInner,
    path: &Relative,
    pattern: &str,
    filenames: bool,
    cancel: &CancellationToken,
) -> Result<Value> {
    let pattern = Regex::new(pattern).map_err(|_| Error::InvalidSearchPattern)?;
    let mut search = Search {
        workspace,
        pattern,
        filenames,
        cancel,
        matches: Vec::new(),
        output_bytes: 0,
        remaining: MAX_COPY,
        skipped_large_file: false,
    };
    let mut rules = IgnoreRules::new(workspace);
    let mut entries = 0;
    let mut skipped_reparse_entries = 0;
    let result = match workspace.root.directory(path) {
        Ok(_guard) => walk(
            workspace,
            path,
            ReparsePolicy::Skip,
            &|| check_cancel(cancel),
            &mut |child, entry| {
                if matches!(entry, ViewEntry::OmittedReparse) {
                    skipped_reparse_entries += 1;
                    charge_entry(&mut entries, child)?;
                    return Ok(false);
                }
                if matches!(entry, ViewEntry::OmittedDirectory)
                    || rules.ignored(child, matches!(entry, ViewEntry::Directory))?
                {
                    return Ok(false);
                }
                charge_entry(&mut entries, child)?;
                if matches!(entry, ViewEntry::File(_)) {
                    search.file(child)?;
                }
                Ok(true)
            },
        ),
        // An explicit file is searched even if it matches an ignore rule, as in rg.
        Err(Error::NotADirectory) => search.file(path),
        Err(error) => Err(error),
    };
    let (reason, path) = match result {
        Ok(()) if search.skipped_large_file => (Some("file_size_limit"), None),
        Ok(()) if skipped_reparse_entries > 0 => (Some("reparse_points"), None),
        Ok(()) => (None, None),
        Err(Error::TreeLimit { path, .. }) => (Some("entry_limit"), Some(path)),
        Err(Error::CopyBytesLimit { path, .. }) => (Some("scan_byte_limit"), Some(path)),
        Err(Error::OutputLimit { .. }) => (Some("output_limit"), None),
        Err(error) => return Err(error),
    };
    let mut result = json!({ "matches": search.matches, "truncated": reason.is_some() });
    if let Some(reason) = reason {
        result["truncation_reason"] = json!(reason);
    }
    if let Some(path) = path {
        result["limit_path"] = json!(path);
    }
    if skipped_reparse_entries > 0 {
        result["skipped_reparse_entries"] = json!(skipped_reparse_entries);
    }
    Ok(result)
}

struct Search<'a> {
    workspace: &'a WorkspaceInner,
    pattern: Regex,
    filenames: bool,
    cancel: &'a CancellationToken,
    matches: Vec<String>,
    output_bytes: usize,
    remaining: u64,
    skipped_large_file: bool,
}

impl Search<'_> {
    fn file(&mut self, path: &Relative) -> Result<()> {
        let (_parent, file) = self.workspace.root.file(path)?;
        if self.filenames {
            return if self.pattern.is_match(path.text()) {
                self.push(path.text().into())
            } else {
                Ok(())
            };
        }
        let size = file.metadata()?.len();
        if size > MAX_COPY_FILE {
            self.skipped_large_file = true;
            return Ok(());
        }
        charge_copy(size, path.text(), &mut self.remaining)?;
        let bytes = paths::read(&file, size as usize)?;
        if bytes.contains(&0) {
            return Ok(());
        }
        let Ok(text) = std::str::from_utf8(&bytes) else {
            return Ok(());
        };
        for (index, line) in text.lines().enumerate() {
            check_cancel(self.cancel)?;
            if self.pattern.is_match(line) {
                let line = if line.len() > 600 {
                    "[matching line exceeds the output width]"
                } else {
                    line
                };
                self.push(format!("{}:{}:{line}", path.text(), index + 1))?;
            }
        }
        Ok(())
    }

    fn push(&mut self, item: String) -> Result<()> {
        self.output_bytes += serde_json::to_string(&item)
            .expect("serializable match")
            .len()
            + 1;
        if self.output_bytes > runner::OUTPUT_LIMIT {
            return Err(Error::OutputLimit {
                operation: "Search",
                limit: runner::OUTPUT_LIMIT,
            });
        }
        self.matches.push(item);
        Ok(())
    }
}

pub(in crate::workspace) struct IgnoreRules<'a> {
    workspace: &'a WorkspaceInner,
    directories: BTreeMap<String, Vec<Rule>>,
}

struct Rule {
    pattern: GlobMatcher,
    basename: bool,
    directories_only: bool,
    negate: bool,
}

impl<'a> IgnoreRules<'a> {
    pub(in crate::workspace) fn new(workspace: &'a WorkspaceInner) -> Self {
        Self {
            workspace,
            directories: BTreeMap::new(),
        }
    }

    pub(in crate::workspace) fn ignored(&mut self, path: &Relative, is_dir: bool) -> Result<bool> {
        let text = path.text();
        let basename = text.rsplit('/').next().unwrap_or(text);
        let mut ignored = false;
        for boundary in [0]
            .into_iter()
            .chain(text.match_indices('/').map(|(index, _)| index + 1))
        {
            let directory = text[..boundary].trim_end_matches('/');
            if !self.directories.contains_key(directory) {
                self.directories
                    .insert(directory.into(), read_rules(self.workspace, directory)?);
            }
            for rule in &self.directories[directory] {
                let candidate = if rule.basename {
                    basename
                } else {
                    &text[boundary..]
                };
                if (!rule.directories_only || is_dir) && rule.pattern.is_match(Path::new(candidate))
                {
                    ignored = !rule.negate;
                }
            }
        }
        Ok(ignored)
    }
}

fn read_rules(workspace: &WorkspaceInner, directory: &str) -> Result<Vec<Rule>> {
    let mut rules = Vec::new();
    for name in [".gitignore", ".ignore"] {
        let path = if directory.is_empty() {
            name.into()
        } else {
            format!("{directory}/{name}")
        };
        let path = Relative::parse(&path)?;
        if !workspace.allows(&path) {
            continue;
        }
        let file = match workspace.root.file(&path) {
            Ok((_parent, file)) => file,
            Err(Error::Io(error)) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(Error::Denied) => continue,
            Err(error) => return Err(error),
        };
        let bytes = paths::read(&file, 64 * 1024)?;
        if let Ok(text) = std::str::from_utf8(&bytes) {
            rules.extend(
                text.trim_start_matches('\u{feff}')
                    .lines()
                    .filter_map(parse_rule),
            );
        }
    }
    Ok(rules)
}

fn parse_rule(mut line: &str) -> Option<Rule> {
    while let Some(prefix) = line.strip_suffix(' ') {
        if prefix
            .bytes()
            .rev()
            .take_while(|&byte| byte == b'\\')
            .count()
            % 2
            != 0
        {
            break;
        }
        line = prefix;
    }
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let negate = line.starts_with('!');
    let line = line.strip_prefix('!').unwrap_or(line);
    let directories_only = line.ends_with('/');
    let line = line.strip_suffix('/').unwrap_or(line);
    let basename = !line.contains('/');
    let line = line.strip_prefix('/').unwrap_or(line);
    let pattern = GlobBuilder::new(line)
        .literal_separator(true)
        .backslash_escape(true)
        .build()
        .ok()?
        .compile_matcher();
    Some(Rule {
        pattern,
        basename,
        directories_only,
        negate,
    })
}
