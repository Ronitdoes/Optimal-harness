use super::{
    Error, MAX_COPY_FILE, Relative, ReparsePolicy, Result, ViewEntry, WorkspaceInner, charge_copy,
    check_cancel, paths, runner, walk_with_exclusions,
};
use globset::{GlobBuilder, GlobMatcher};
use regex::{Regex, RegexBuilder};
use serde_json::{Value, json};
use std::{collections::BTreeMap, io, path::Path};
use tokio_util::sync::CancellationToken;

pub(crate) const DEFAULT_MAX_MATCHES: usize = 100;
pub(crate) const MAX_SEARCH_MATCHES: usize = 1000;
const MAX_SEARCH_ENTRIES: usize = 65_536;
const MAX_SEARCH_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Clone, Copy)]
pub(crate) struct SearchOptions {
    pub(crate) max_matches: usize,
    pub(crate) include_excluded: bool,
    pub(crate) include_lockfiles: bool,
    pub(crate) case_sensitive: bool,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            max_matches: DEFAULT_MAX_MATCHES,
            include_excluded: false,
            include_lockfiles: false,
            case_sensitive: true,
        }
    }
}

fn is_lockfile(path: &Relative) -> bool {
    let name = path.text().rsplit('/').next().unwrap_or(path.text());
    matches!(
        name,
        "Cargo.lock" | "package-lock.json" | "pnpm-lock.yaml" | "yarn.lock" | "bun.lockb"
    )
}

pub(super) fn internal(
    workspace: &WorkspaceInner,
    path: &Relative,
    pattern: &str,
    filenames: bool,
    options: SearchOptions,
    cancel: &CancellationToken,
) -> Result<Value> {
    let pattern = RegexBuilder::new(pattern)
        .case_insensitive(!options.case_sensitive)
        .build()
        .map_err(|_| Error::InvalidSearchPattern)?;
    let mut search = Search {
        workspace,
        pattern,
        filenames,
        max_matches: options.max_matches,
        cancel,
        matches: Vec::new(),
        output_bytes: 0,
        remaining: MAX_SEARCH_BYTES,
        skipped_large_file: false,
        hit_match_limit: false,
    };
    let mut rules = IgnoreRules::new(workspace);
    let mut entries = 0usize;
    let mut skipped_reparse_entries = 0usize;
    let mut excluded_skipped = 0usize;
    let mut lockfiles_skipped = 0usize;
    let result = match workspace.root.directory(path) {
        Ok(_guard) => {
            let mut root_ignored = false;
            if !options.include_excluded && path.text() != "." {
                let mut prefix = String::new();
                for part in path.parts() {
                    if !prefix.is_empty() {
                        prefix.push('/');
                    }
                    prefix.push_str(part);
                    let anc = Relative::parse(&prefix)?;
                    if rules.ignored(&anc, true)? {
                        root_ignored = true;
                        excluded_skipped += 1;
                        break;
                    }
                }
            }
            if root_ignored {
                Ok(())
            } else {
                walk_with_exclusions(
                    workspace,
                    path,
                    ReparsePolicy::Skip,
                    options.include_excluded,
                    &|| check_cancel(cancel),
                    &mut |child, entry| {
                        if search.hit_match_limit {
                            return Ok(false);
                        }
                        if matches!(entry, ViewEntry::OmittedReparse) {
                            skipped_reparse_entries += 1;
                            entries += 1;
                            if entries > MAX_SEARCH_ENTRIES {
                                return Err(Error::TreeLimit {
                                    path: child.text().into(),
                                    limit: MAX_SEARCH_ENTRIES,
                                });
                            }
                            return Ok(false);
                        }
                        if matches!(entry, ViewEntry::OmittedDirectory)
                            || (!options.include_excluded
                                && rules.ignored(child, matches!(entry, ViewEntry::Directory))?)
                        {
                            excluded_skipped += 1;
                            return Ok(false);
                        }
                        entries += 1;
                        if entries > MAX_SEARCH_ENTRIES {
                            return Err(Error::TreeLimit {
                                path: child.text().into(),
                                limit: MAX_SEARCH_ENTRIES,
                            });
                        }
                        if matches!(entry, ViewEntry::File(_)) {
                            if !options.include_lockfiles
                                && !options.include_excluded
                                && is_lockfile(child)
                            {
                                lockfiles_skipped += 1;
                                return Ok(true);
                            }
                            search.file(child)?;
                        }
                        Ok(!search.hit_match_limit)
                    },
                )
            }
        }
        // An explicit file is searched even if it matches an ignore rule, as in rg.
        Err(Error::NotADirectory) => search.file(path),
        Err(error) => Err(error),
    };
    let (reason, limit_path) = match result {
        Ok(()) if search.hit_match_limit => (Some("match_limit"), None),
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
    if search.hit_match_limit {
        result["max_matches"] = json!(options.max_matches);
    }
    if let Some(path) = limit_path {
        result["limit_path"] = json!(path);
    }
    if skipped_reparse_entries > 0 {
        result["skipped_reparse_entries"] = json!(skipped_reparse_entries);
    }
    if search.matches.is_empty() {
        let skipped_excluded = excluded_skipped > 0 && !options.include_excluded;
        let skipped_lockfiles = lockfiles_skipped > 0 && !options.include_lockfiles;
        if skipped_excluded {
            result["excluded_directories_skipped"] = json!(excluded_skipped);
        }
        if skipped_lockfiles {
            result["lockfiles_skipped"] = json!(lockfiles_skipped);
        }
        let note = match (skipped_excluded, skipped_lockfiles) {
            (true, true) => Some(
                "Excluded or gitignored paths and lockfiles were skipped. Set include_excluded: true or include_lockfiles: true to search them.",
            ),
            (true, false) => Some(
                "Excluded or gitignored paths were skipped. Set include_excluded: true to search them.",
            ),
            (false, true) => {
                Some("Lockfiles were skipped. Set include_lockfiles: true to search them.")
            }
            (false, false) => None,
        };
        if let Some(note) = note {
            result["scope_note"] = json!(note);
        }
    }
    Ok(result)
}

struct Search<'a> {
    workspace: &'a WorkspaceInner,
    pattern: Regex,
    filenames: bool,
    max_matches: usize,
    cancel: &'a CancellationToken,
    matches: Vec<String>,
    output_bytes: usize,
    remaining: u64,
    skipped_large_file: bool,
    hit_match_limit: bool,
}

impl Search<'_> {
    fn file(&mut self, path: &Relative) -> Result<()> {
        if self.hit_match_limit {
            return Ok(());
        }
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
        if memchr::memchr(0, &bytes).is_some() {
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
                if self.hit_match_limit {
                    break;
                }
            }
        }
        Ok(())
    }

    fn push(&mut self, item: String) -> Result<()> {
        if self.matches.len() >= self.max_matches {
            self.hit_match_limit = true;
            return Ok(());
        }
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

pub(crate) struct IgnoreRules<'a> {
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
    pub(crate) fn new(workspace: &'a WorkspaceInner) -> Self {
        Self {
            workspace,
            directories: BTreeMap::new(),
        }
    }

    pub(crate) fn ignored(&mut self, path: &Relative, is_dir: bool) -> Result<bool> {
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
