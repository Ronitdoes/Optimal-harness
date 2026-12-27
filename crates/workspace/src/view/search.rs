use super::{
    DirIgnorePresence, Error, MAX_COPY_FILE, Relative, Result, SearchVisitor, SubprocessDeadline,
    VIEW_TIMEOUT, Walk, WorkspaceInner, build_directory, charge_copy, check_cancel, paths, runner,
    search_index, walk_search,
};
use globset::{GlobBuilder, GlobMatcher};
use regex::{Regex, RegexBuilder};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    ffi::OsString,
    io,
    path::Path,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
};
use tokio_util::sync::CancellationToken;

pub(crate) const DEFAULT_MAX_MATCHES: usize = 100;
pub(crate) const MAX_SEARCH_MATCHES: usize = 1000;
const MAX_SEARCH_ENTRIES: usize = 65_536;
const MAX_SEARCH_BYTES: u64 = 256 * 1024 * 1024;
const BATCH_SIZE: usize = 32;
const DEFAULT_IN_FLIGHT_FILES: usize = 2048;
const MAX_IN_FLIGHT_FILES: usize = 4096;
const MAX_IN_FLIGHT_BATCHES: usize = 128;
const DEFAULT_RG_MIN_FILES: usize = 64;
const INPROCESS_INDEX_MAX_FILES: usize = 8_192;
const EXTERNAL_STDOUT_LIMIT: usize = 256 * 1024;
const SMALL_FILE: u64 = 64 * 1024;
const GIT_SEARCH_ENV: &[(&str, &str)] = &[
    ("GIT_CONFIG_GLOBAL", "NUL"),
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_OPTIONAL_LOCKS", "0"),
    ("GIT_TERMINAL_PROMPT", "0"),
];
fn setting(name: &str, max: usize) -> Option<usize> {
    std::env::var(name)
        .ok()?
        .parse()
        .ok()
        .filter(|n| (1..=max).contains(n))
}
static READERS: OnceLock<Option<rayon::ThreadPool>> = OnceLock::new();

fn strip_bom(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}

#[derive(Clone, Copy)]
pub(crate) struct SearchOptions {
    pub(crate) max_matches: usize,
    pub(crate) include_excluded: bool,
    pub(crate) include_lockfiles: bool,
    pub(crate) case_sensitive: bool,
    pub(crate) include_hits: bool,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            max_matches: DEFAULT_MAX_MATCHES,
            include_excluded: false,
            include_lockfiles: false,
            case_sensitive: true,
            include_hits: false,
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

#[expect(
    clippy::large_enum_variant,
    reason = "Workers share one Arc<Pattern> per search. Boxing the literal adds another allocation."
)]
enum Pattern {
    Literal(memchr::memmem::Finder<'static>),
    Regex {
        line: Regex,
        prefilter: Option<Regex>,
    },
}

impl Pattern {
    fn is_match(&self, text: &str) -> bool {
        match self {
            Self::Literal(needle) => needle.find(text.as_bytes()).is_some(),
            Self::Regex { line, .. } => line.is_match(text),
        }
    }

    fn find(&self, text: &str) -> Option<(usize, usize)> {
        match self {
            Self::Literal(needle) => {
                let start = needle.find(text.as_bytes())?;
                Some((start, start + needle.needle().len()))
            }
            Self::Regex { line, .. } => line.find(text).map(|m| (m.start(), m.end())),
        }
    }

    fn candidate<'a>(&self, bytes: &'a [u8]) -> Option<&'a str> {
        if let Self::Literal(needle) = self {
            needle.find(bytes)?;
        }
        if memchr::memchr(0, bytes).is_some() {
            return None;
        }
        let text = strip_bom(std::str::from_utf8(bytes).ok()?);
        if let Self::Regex {
            prefilter: Some(pre),
            ..
        } = self
            && !pre.is_match(text)
        {
            return None;
        }
        Some(text)
    }
}

fn compile_patterns(pattern: &str, case_sensitive: bool) -> Result<Arc<Pattern>> {
    if case_sensitive
        && !pattern.is_empty()
        && !pattern.contains([
            '\\', '.', '^', '$', '|', '?', '*', '+', '(', ')', '[', ']', '{', '}',
        ])
    {
        return Ok(Arc::new(Pattern::Literal(
            memchr::memmem::Finder::new(pattern.as_bytes()).into_owned(),
        )));
    }
    static PATTERNS: optimal_core::cache::Cache<(String, bool), Pattern> =
        optimal_core::cache::Cache::new(50);
    let key = (pattern.to_owned(), case_sensitive);
    if let Some(cached) = PATTERNS.get(&key) {
        return Ok(cached);
    }
    let line = RegexBuilder::new(pattern)
        .case_insensitive(!case_sensitive)
        .build()
        .map_err(|err| Error::InvalidSearchPattern(err.to_string()))?;
    let prefilter =
        (!pattern.contains("\\A") && !pattern.contains("\\Z") && !pattern.contains("\\z"))
            .then(|| {
                RegexBuilder::new(pattern)
                    .case_insensitive(!case_sensitive)
                    .multi_line(true)
                    .crlf(true)
                    .build()
                    .ok()
            })
            .flatten();
    Ok(PATTERNS.insert(key, Pattern::Regex { line, prefilter }, 16 * 1024 * 1024))
}

fn excluded_root_json(gitignored: bool) -> Value {
    let note = if gitignored {
        "This path is inside an excluded or gitignored directory. Set include_excluded: true to search it."
    } else {
        "This path is inside an excluded build directory. Set include_excluded: true to search it."
    };
    json!({
        "matches": [],
        "truncated": true,
        "truncation_reason": "path_excluded",
        "coverage_complete": false,
        "excluded_directories_skipped": 1,
        "scope_note": note,
    })
}

pub(super) fn internal(
    workspace: &WorkspaceInner,
    path: &Relative,
    pattern: &str,
    filenames: bool,
    options: SearchOptions,
    cancel: &CancellationToken,
) -> Result<Value> {
    let compiled = compile_patterns(pattern, options.case_sensitive).map_err(|err| match err {
        Error::InvalidSearchPattern(detail) if filenames => Error::InvalidSearchPattern(format!(
            "{detail} To match Markdown filenames, use \\.md$ in filename mode."
        )),
        other => other,
    })?;
    if !options.include_excluded && !path.external() && path.parts().any(build_directory) {
        return Ok(json!({
            "matches": [],
            "truncated": true,
            "truncation_reason": "path_excluded",
            "coverage_complete": false,
            "excluded_directories_skipped": 1,
            "scope_note": "This path is inside an excluded build directory. Set include_excluded: true to search it."
        }));
    }
    let force_inprocess =
        std::env::var_os("OPTIMAL_FORCE_INPROCESS_SEARCH").is_some_and(|v| v == "1");
    let min_files =
        setting("OPTIMAL_RG_MIN_FILES", MAX_SEARCH_ENTRIES).unwrap_or(DEFAULT_RG_MIN_FILES);
    let mut prescan_ran = false;
    if !path.external() && !options.include_excluded {
        let index_key = search_index::IndexKey::new(workspace.root.identity, path, options);
        if let Some(cached) = search_index::get(&index_key) {
            if filenames {
                return run_indexed_filename(workspace, &cached.meta, &compiled, options, cancel);
            }
            if cached.content_complete
                && let Some(text_arena) = cached.text_arena.as_deref()
            {
                return run_indexed_content(
                    workspace,
                    &cached.meta,
                    text_arena,
                    &compiled,
                    options,
                    cancel,
                );
            }
            if !force_inprocess
                && !filenames
                && cached.meta.files.len() >= min_files
                && cached.meta.files.len() <= INPROCESS_INDEX_MAX_FILES
                && cached
                    .meta
                    .files
                    .iter()
                    .filter(|f| f.size <= SMALL_FILE)
                    .map(|f| f.size)
                    .sum::<u64>()
                    <= search_index::INDEX_TEXT_BUDGET as u64
            {
                let prescan = search_index::FastWalkResult {
                    files: cached
                        .meta
                        .files
                        .iter()
                        .map(|f| search_index::FastWalkFile {
                            rel: f.path(&cached.meta.path_arena).to_owned(),
                            size: f.size,
                        })
                        .collect(),
                    entries: cached.meta.files.len(),
                    skipped_reparse_entries: cached.meta.skipped_reparse_entries,
                    excluded_skipped: cached.meta.excluded_skipped,
                    lockfiles_skipped: cached.meta.lockfiles_skipped,
                    skipped_large_file: cached.meta.skipped_large_file,
                    has_dot_ignore: cached.meta.has_dot_ignore,
                    has_dotenv_example: cached.meta.has_dotenv_example,
                    nested_git_dirs: cached.meta.nested_git_dirs.clone(),
                    entry_limit_hit: false,
                };
                let watcher = search_index::DirWatcher::start(workspace.root.path());
                return run_and_index_content(
                    workspace, prescan, watcher, index_key, &compiled, options, cancel,
                );
            }
            if !force_inprocess
                && cached.meta.files.len() > INPROCESS_INDEX_MAX_FILES
                && cached.meta.files.len() >= min_files
                && (workspace.programs.ripgrep.is_some()
                    || (workspace.programs.git.is_some()
                        && matches!(*compiled, Pattern::Literal(_))))
                && let Ok(guard) = workspace.root.directory(path)
                && let Some(result) = try_external_search_with_meta(
                    workspace,
                    path,
                    &guard,
                    pattern,
                    &compiled,
                    options,
                    cancel,
                    &cached.meta,
                )?
            {
                return Ok(result);
            }
        }
        if let Ok(guard) = workspace.root.directory(path) {
            let mut root_ignored = false;
            if path.text() != "." {
                let mut rules = IgnoreRules::new(workspace);
                let mut prefix = String::new();
                for part in path.parts() {
                    if !prefix.is_empty() {
                        prefix.push('/');
                    }
                    prefix.push_str(part);
                    let anc = Relative::parse(&prefix)?;
                    if rules.ignored(&anc, true)? {
                        root_ignored = true;
                        break;
                    }
                }
            }
            if root_ignored {
                return Ok(excluded_root_json(true));
            }
            let watcher = search_index::DirWatcher::start(workspace.root.path());
            let prescan = search_index::fast_walk_prescan(
                workspace,
                path,
                &guard,
                options,
                MAX_SEARCH_ENTRIES,
                &|| check_cancel(cancel),
            )?;
            prescan_ran = true;
            if !prescan.entry_limit_hit {
                if filenames {
                    let meta = prescan.into_metadata();
                    let result =
                        run_indexed_filename(workspace, &meta, &compiled, options, cancel)?;
                    if let Some(watcher) = watcher {
                        search_index::insert(index_key, watcher, meta, None, false);
                    }
                    return Ok(result);
                }
                let total_bytes: u64 = prescan
                    .files
                    .iter()
                    .filter(|f| f.size <= SMALL_FILE)
                    .map(|f| f.size)
                    .sum();
                let use_inprocess_index = (force_inprocess || prescan.files.len() < min_files)
                    && total_bytes <= search_index::INDEX_TEXT_BUDGET as u64
                    && !prescan.files.is_empty();
                if use_inprocess_index {
                    return run_and_index_content(
                        workspace, prescan, watcher, index_key, &compiled, options, cancel,
                    );
                }
                let meta = prescan.into_metadata();
                if !force_inprocess
                    && meta.files.len() >= min_files
                    && (workspace.programs.ripgrep.is_some()
                        || (workspace.programs.git.is_some()
                            && matches!(*compiled, Pattern::Literal(_))))
                    && let Some(result) = try_external_search_with_meta(
                        workspace, path, &guard, pattern, &compiled, options, cancel, &meta,
                    )?
                {
                    if let Some(watcher) = watcher {
                        search_index::insert(index_key, watcher, meta, None, false);
                    }
                    return Ok(result);
                }
            }
        }
    }
    if !prescan_ran
        && !filenames
        && !path.external()
        && !options.include_excluded
        && !force_inprocess
        && (workspace.programs.ripgrep.is_some()
            || (workspace.programs.git.is_some() && matches!(*compiled, Pattern::Literal(_))))
        && let Some(result) = try_external_search(
            workspace, path, pattern, &compiled, options, cancel, min_files,
        )?
    {
        return Ok(result);
    }
    let max_depth =
        setting("OPTIMAL_SEARCH_DEPTH", MAX_IN_FLIGHT_FILES).unwrap_or(DEFAULT_IN_FLIGHT_FILES);
    let batch_size = max_depth.min(BATCH_SIZE);
    let max_in_flight_batches = (max_depth / batch_size).clamp(1, MAX_IN_FLIGHT_BATCHES);
    let mut search = Search::new(
        workspace.root.clone(),
        compiled,
        options.max_matches,
        batch_size,
        max_in_flight_batches,
        cancel,
    );
    let mut rules = IgnoreRules::new(workspace);
    let mut entries = 0usize;
    let mut skipped_reparse_entries = 0usize;
    let mut excluded_skipped = 0usize;
    let mut lockfiles_skipped = 0usize;
    let result = match workspace.root.directory(path) {
        Ok(guard) => {
            let mut root_ignored = false;
            if !options.include_excluded && path.text() != "." && !path.external() {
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
                return Ok(excluded_root_json(true));
            } else {
                rules.seed_ancestors(path)?;
                let mut visitor = SearchWalkState {
                    workspace,
                    search: &mut search,
                    rules: &mut rules,
                    options,
                    filenames,
                    entries: &mut entries,
                    skipped_reparse_entries: &mut skipped_reparse_entries,
                    excluded_skipped: &mut excluded_skipped,
                    lockfiles_skipped: &mut lockfiles_skipped,
                };
                let walk_result = walk_search(
                    workspace,
                    path,
                    guard,
                    options.include_excluded,
                    &|| check_cancel(cancel),
                    &mut visitor,
                );
                match walk_result {
                    Ok(_) => visitor.search.flush(),
                    Err(err) => Err(err),
                }
            }
        }
        Err(Error::NotADirectory) => {
            let (_parent, file, size) = workspace.root.file_with_size(path)?;
            if filenames {
                if search.pattern.is_match(path.text()) {
                    search.push(path.text().into())?;
                }
                Ok(())
            } else {
                search.file(path, (file, size))
            }
        }
        Err(error) => Err(error),
    };
    finish_search_json(
        result,
        std::mem::take(&mut search.matches),
        search.hit_match_limit,
        search.skipped_large_file,
        skipped_reparse_entries,
        excluded_skipped,
        lockfiles_skipped,
        options,
    )
}

fn content_hit(item: &str) -> Option<(&str, usize, &str)> {
    let bytes = item.as_bytes();
    let mut start = 0;
    while let Some(relative) = item[start..].find(':') {
        let colon = start + relative;
        let digits_start = colon + 1;
        let mut end = digits_start;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
        if end > digits_start
            && bytes.get(end) == Some(&b':')
            && let Ok(line) = item[digits_start..end].parse::<usize>()
        {
            return Some((&item[..colon], line, &item[end + 1..]));
        }
        start = colon + 1;
    }
    None
}

fn search_hits(matches: &[String]) -> Vec<Value> {
    matches
        .iter()
        .map(|item| match content_hit(item) {
            Some((path, line, text)) => json!({
                "path": path,
                "line": line,
                "text": text,
            }),
            None => json!({ "path": item }),
        })
        .collect()
}

fn format_match_line<'a>(pattern: &Pattern, line: &'a str) -> std::borrow::Cow<'a, str> {
    const MAX_LINE: usize = 600;
    const WINDOW: usize = 300;
    if line.len() <= MAX_LINE {
        return std::borrow::Cow::Borrowed(line);
    }
    let Some((match_start, match_end)) = pattern.find(line) else {
        let end = line.floor_char_boundary(WINDOW);
        return std::borrow::Cow::Owned(format!(
            "[truncated line, byte 0..{end}/{}] {}…",
            line.len(),
            &line[..end]
        ));
    };
    let match_len = match_end.saturating_sub(match_start);
    let pad = WINDOW.saturating_sub(match_len) / 2;
    let start = line.floor_char_boundary(match_start.saturating_sub(pad));
    let end = line.ceil_char_boundary(match_end.saturating_add(pad).min(line.len()));
    let end = if end.saturating_sub(start) > MAX_LINE {
        line.floor_char_boundary(start.saturating_add(MAX_LINE))
    } else {
        end
    };
    let prefix = if start > 0 { "…" } else { "" };
    let suffix = if end < line.len() { "…" } else { "" };
    std::borrow::Cow::Owned(format!(
        "[truncated line, byte {start}..{end}/{}] {prefix}{}{suffix}",
        line.len(),
        &line[start..end]
    ))
}

#[allow(clippy::too_many_arguments)]
fn finish_search_json(
    result: Result<()>,
    matches: Vec<String>,
    hit_match_limit: bool,
    skipped_large_file: bool,
    skipped_reparse_entries: usize,
    excluded_skipped: usize,
    lockfiles_skipped: usize,
    options: SearchOptions,
) -> Result<Value> {
    let (reason, limit_path) = match result {
        Ok(()) if hit_match_limit => (Some("match_limit"), None),
        Ok(()) if skipped_large_file => (Some("file_size_limit"), None),
        Ok(()) if skipped_reparse_entries > 0 => (Some("reparse_points"), None),
        Ok(()) => (None, None),
        Err(Error::TreeLimit { path, .. }) => (Some("entry_limit"), Some(path)),
        Err(Error::CopyBytesLimit { path, .. }) => (Some("scan_byte_limit"), Some(path)),
        Err(Error::OutputLimit { .. }) => (Some("output_limit"), None),
        Err(error) => return Err(error),
    };
    let mut result = json!({ "matches": matches, "truncated": reason.is_some() });
    if options.include_hits {
        result["hits"] = json!(search_hits(&matches));
    }
    if let Some(reason) = reason {
        result["truncation_reason"] = json!(reason);
    }
    if hit_match_limit {
        result["max_matches"] = json!(options.max_matches);
    }
    if let Some(path) = limit_path {
        result["limit_path"] = json!(path);
    }
    if skipped_reparse_entries > 0 {
        result["skipped_reparse_entries"] = json!(skipped_reparse_entries);
    }
    let skipped_excluded = excluded_skipped > 0 && !options.include_excluded;
    let skipped_lockfiles = lockfiles_skipped > 0 && !options.include_lockfiles;
    result["coverage_complete"] =
        json!(reason.is_none() && !skipped_excluded && !skipped_lockfiles);
    if skipped_excluded {
        result["excluded_directories_skipped"] = json!(excluded_skipped);
    }
    if skipped_lockfiles {
        result["lockfiles_skipped"] = json!(lockfiles_skipped);
    }
    if skipped_large_file {
        result["skipped_large_file"] = json!(true);
    }
    let match_count = matches.len();
    let note = match (skipped_excluded, skipped_lockfiles) {
        (true, true) => Some(format!(
            "{match_count} match(es); {excluded_skipped} excluded or gitignored path(s) and {lockfiles_skipped} lockfile(s) skipped. Re-run with include_excluded: true for excluded/gitignored paths, include_lockfiles: true for lockfiles, or both to search all skipped items."
        )),
        (true, false) => Some(format!(
            "{match_count} match(es); {excluded_skipped} excluded or gitignored path(s) skipped. Re-run with include_excluded: true to search them."
        )),
        (false, true) => Some(format!(
            "{match_count} match(es); {lockfiles_skipped} lockfile(s) skipped. Re-run with include_lockfiles: true to search them."
        )),
        (false, false) => None,
    };
    if let Some(note) = note {
        result["scope_note"] = json!(note);
    }
    Ok(result)
}

struct PrescanState<'a> {
    rules: IgnoreRules<'a>,
    options: SearchOptions,
    entries: usize,
    files: usize,
    skipped_reparse_entries: usize,
    excluded_skipped: usize,
    lockfiles_skipped: usize,
    skipped_large_file: bool,
    has_dot_ignore: bool,
    has_dotenv_example: bool,
    nested_git_dirs: Vec<String>,
    entry_limit_hit: bool,
}

impl SearchVisitor for PrescanState<'_> {
    fn enter_directory(
        &mut self,
        path: &Relative,
        directory: &Arc<paths::Directory>,
        presence: DirIgnorePresence,
    ) -> Result<()> {
        if presence.ignore {
            self.has_dot_ignore = true;
        }
        self.rules.enter_directory(path, directory, presence)
    }

    fn leave_directory(&mut self) {
        self.rules.leave_directory();
    }

    fn omitted_reparse(&mut self, _child: &Relative) -> Result<Walk> {
        self.skipped_reparse_entries += 1;
        self.entries += 1;
        if self.entries > MAX_SEARCH_ENTRIES {
            self.entry_limit_hit = true;
            return Ok(Walk::Stop);
        }
        Ok(Walk::Skip)
    }

    fn directory(&mut self, child: &Relative, omitted: bool) -> Result<Walk> {
        if omitted {
            self.excluded_skipped += 1;
            if child
                .parts()
                .next_back()
                .is_some_and(|name| !build_directory(name))
            {
                self.nested_git_dirs.push(child.text().to_owned());
            }
            return Ok(Walk::Skip);
        }
        if self.rules.is_child_ignored(child, true) {
            self.excluded_skipped += 1;
            return Ok(Walk::Skip);
        }
        self.entries += 1;
        if self.entries > MAX_SEARCH_ENTRIES {
            self.entry_limit_hit = true;
            return Ok(Walk::Stop);
        }
        Ok(Walk::Descend)
    }

    fn file(
        &mut self,
        child: Relative,
        _name: OsString,
        size: u64,
        _directory: &Arc<paths::Directory>,
    ) -> Result<Walk> {
        if self.rules.is_child_ignored(&child, false) {
            self.excluded_skipped += 1;
            return Ok(Walk::Skip);
        }
        self.entries += 1;
        if self.entries > MAX_SEARCH_ENTRIES {
            self.entry_limit_hit = true;
            return Ok(Walk::Stop);
        }
        if !self.options.include_lockfiles && is_lockfile(&child) {
            self.lockfiles_skipped += 1;
            return Ok(Walk::Skip);
        }
        if size > MAX_COPY_FILE {
            self.skipped_large_file = true;
            return Ok(Walk::Descend);
        }
        if child
            .parts()
            .next_back()
            .is_some_and(|name| name.eq_ignore_ascii_case(".env.example"))
        {
            self.has_dotenv_example = true;
        }
        self.files += 1;
        Ok(Walk::Descend)
    }
}

fn rg_regex_compatible(pattern: &str) -> bool {
    !pattern.contains('\0')
        && !pattern.contains("(?")
        && !pattern.contains("\\A")
        && !pattern.contains("\\Z")
        && !pattern.contains("\\z")
        && !pattern.contains("\\r")
        && !pattern.contains("\\n")
}

fn append_dotenv_negative_pathspecs(args: &mut Vec<OsString>) {
    let exclude = ":(exclude,icase,glob)**/.env";
    args.push(OsString::from(exclude));
    let public = "example";
    for (i, letter) in public.char_indices() {
        args.push(OsString::from(format!("{exclude}.{}", "?".repeat(i))));
        args.push(OsString::from(format!(
            "{exclude}.{}[!{letter}]*",
            &public[..i]
        )));
    }
    args.push(OsString::from(format!("{exclude}.{public}?*")));
}

#[cfg(test)]
pub(in crate::windows) fn external_search_for_test(
    workspace: &WorkspaceInner,
    path: &Relative,
    pattern: &str,
    options: SearchOptions,
) -> Result<Option<Value>> {
    let compiled = compile_patterns(pattern, options.case_sensitive)?;
    try_external_search(
        workspace,
        path,
        pattern,
        &compiled,
        options,
        &CancellationToken::new(),
        1,
    )
}

fn run_indexed_filename(
    workspace: &WorkspaceInner,
    meta: &search_index::WalkMetadata,
    pattern: &Arc<Pattern>,
    options: SearchOptions,
    cancel: &CancellationToken,
) -> Result<Value> {
    let mut search = Search::new(
        workspace.root.clone(),
        pattern.clone(),
        options.max_matches,
        BATCH_SIZE,
        1,
        cancel,
    );
    search.skipped_large_file = meta.skipped_large_file;
    let mut parents = HashMap::new();
    for file in &meta.files {
        check_cancel(cancel)?;
        let rel_text = file.path(&meta.path_arena);
        if pattern.is_match(rel_text) {
            let rel = Relative::parse(rel_text)?;
            let _ = search_index::open_verified_cached_parent(&workspace.root, &mut parents, &rel)?;
            search.push(rel_text.to_owned())?;
            if search.hit_match_limit {
                break;
            }
        }
    }
    finish_search_json(
        Ok(()),
        std::mem::take(&mut search.matches),
        search.hit_match_limit,
        search.skipped_large_file,
        meta.skipped_reparse_entries,
        meta.excluded_skipped,
        meta.lockfiles_skipped,
        options,
    )
}

fn run_indexed_content(
    workspace: &WorkspaceInner,
    meta: &search_index::WalkMetadata,
    text_arena: &[u8],
    pattern: &Arc<Pattern>,
    options: SearchOptions,
    cancel: &CancellationToken,
) -> Result<Value> {
    let mut search = Search::new(
        workspace.root.clone(),
        pattern.clone(),
        options.max_matches,
        BATCH_SIZE,
        1,
        cancel,
    );
    search.skipped_large_file = meta.skipped_large_file;
    let mut parents = HashMap::new();
    for file in &meta.files {
        check_cancel(cancel)?;
        let rel_text = file.path(&meta.path_arena);
        if let Some(bytes) = file.text_bytes(text_arena) {
            charge_copy(file.size, rel_text, &mut search.remaining)?;
            let Some(text) = pattern.candidate(bytes) else {
                continue;
            };
            let mut verified = false;
            for (line_idx, line) in strip_bom(text).lines().enumerate() {
                check_cancel(cancel)?;
                if pattern.is_match(line) {
                    if !verified {
                        let rel = Relative::parse(rel_text)?;
                        let _ = search_index::open_verified_cached_parent(
                            &workspace.root,
                            &mut parents,
                            &rel,
                        )?;
                        verified = true;
                    }
                    let line = format_match_line(pattern, line);
                    search.push(format!("{rel_text}:{}:{line}", line_idx + 1))?;
                    if search.hit_match_limit {
                        break;
                    }
                }
            }
            if search.hit_match_limit {
                break;
            }
        } else if file.text_start != search_index::TEXT_BINARY {
            let rel = Relative::parse(rel_text)?;
            let opened =
                search_index::open_verified_cached_parent(&workspace.root, &mut parents, &rel)?;
            search.file(&rel, opened)?;
            if search.hit_match_limit {
                break;
            }
        }
    }
    finish_search_json(
        Ok(()),
        std::mem::take(&mut search.matches),
        search.hit_match_limit,
        search.skipped_large_file,
        meta.skipped_reparse_entries,
        meta.excluded_skipped,
        meta.lockfiles_skipped,
        options,
    )
}

fn run_and_index_content(
    workspace: &WorkspaceInner,
    prescan: search_index::FastWalkResult,
    watcher: Option<search_index::DirWatcher>,
    index_key: search_index::IndexKey,
    pattern: &Arc<Pattern>,
    options: SearchOptions,
    cancel: &CancellationToken,
) -> Result<Value> {
    use rayon::prelude::*;

    let workers = setting("OPTIMAL_SEARCH_WORKERS", 32).unwrap_or(16);
    let pool = READERS.get_or_init(|| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(workers)
            .build()
            .ok()
    });
    let (skipped_reparse_entries, excluded_skipped, lockfiles_skipped) = (
        prescan.skipped_reparse_entries,
        prescan.excluded_skipped,
        prescan.lockfiles_skipped,
    );
    let mut meta = prescan.into_metadata();
    let count = meta.files.len();
    let mut parent_dirs: HashMap<&str, Arc<paths::Directory>> = HashMap::new();
    let mut file_parents: Vec<(Arc<paths::Directory>, OsString)> = Vec::with_capacity(count);
    for file in &meta.files {
        let rel_text = file.path(&meta.path_arena);
        let (parent_key, name) = rel_text.rsplit_once('/').unwrap_or((".", rel_text));
        let dir = if let Some(cached) = parent_dirs.get(parent_key) {
            cached.clone()
        } else {
            let opened = Arc::new(workspace.root.directory(&Relative::parse(parent_key)?)?);
            parent_dirs.insert(parent_key, opened.clone());
            opened
        };
        file_parents.push((dir, OsString::from(name)));
    }
    let can_cache_text = watcher.is_some();
    struct ScanSlot {
        size: u64,
        cached_bytes: Option<Vec<u8>>,
        binary_or_non_utf8: bool,
        fallback: bool,
        hits: Vec<(usize, String)>,
        error: Option<Error>,
    }
    let scan_one = |buf: &mut Vec<u8>, idx: usize| -> ScanSlot {
        if cancel.is_cancelled() {
            return ScanSlot {
                size: 0,
                cached_bytes: None,
                binary_or_non_utf8: false,
                fallback: false,
                hits: Vec::new(),
                error: Some(Error::Cancelled),
            };
        }
        let file_meta = &meta.files[idx];
        let (dir, name) = &file_parents[idx];
        if file_meta.size > SMALL_FILE {
            return ScanSlot {
                size: file_meta.size,
                cached_bytes: None,
                binary_or_non_utf8: false,
                fallback: true,
                hits: Vec::new(),
                error: None,
            };
        }
        let (file, actual_size) = match dir.open_child_file_shared(&workspace.root, name, false) {
            Ok(opened) => opened,
            Err(err) => {
                return ScanSlot {
                    size: 0,
                    cached_bytes: None,
                    binary_or_non_utf8: false,
                    fallback: false,
                    hits: Vec::new(),
                    error: Some(err),
                };
            }
        };
        if actual_size > SMALL_FILE {
            return ScanSlot {
                size: actual_size,
                cached_bytes: None,
                binary_or_non_utf8: false,
                fallback: true,
                hits: Vec::new(),
                error: None,
            };
        }
        if actual_size == 0 {
            return ScanSlot {
                size: 0,
                cached_bytes: can_cache_text.then(Vec::new),
                binary_or_non_utf8: false,
                fallback: false,
                hits: Vec::new(),
                error: None,
            };
        }
        match paths::read_exact_into(&file, actual_size as usize, actual_size as usize, buf) {
            Ok(true) => {}
            Ok(false) => {
                return ScanSlot {
                    size: actual_size,
                    cached_bytes: None,
                    binary_or_non_utf8: false,
                    fallback: true,
                    hits: Vec::new(),
                    error: None,
                };
            }
            Err(err) => {
                return ScanSlot {
                    size: actual_size,
                    cached_bytes: None,
                    binary_or_non_utf8: false,
                    fallback: false,
                    hits: Vec::new(),
                    error: Some(err),
                };
            }
        }
        let is_binary = memchr::memchr(0, buf).is_some();
        let text_opt = if is_binary {
            None
        } else {
            std::str::from_utf8(buf).ok()
        };
        let Some(text) = text_opt else {
            return ScanSlot {
                size: actual_size,
                cached_bytes: None,
                binary_or_non_utf8: true,
                fallback: false,
                hits: Vec::new(),
                error: None,
            };
        };
        let mut hits = Vec::new();
        if pattern.candidate(buf).is_some() {
            let mut verified = false;
            for (line_idx, line) in strip_bom(text).lines().enumerate() {
                if cancel.is_cancelled() {
                    return ScanSlot {
                        size: actual_size,
                        cached_bytes: None,
                        binary_or_non_utf8: false,
                        fallback: false,
                        hits: Vec::new(),
                        error: Some(Error::Cancelled),
                    };
                }
                if pattern.is_match(line) {
                    if !verified {
                        if let Err(err) = dir.verify_child_name(&file, name) {
                            return ScanSlot {
                                size: actual_size,
                                cached_bytes: None,
                                binary_or_non_utf8: false,
                                fallback: false,
                                hits: Vec::new(),
                                error: Some(err),
                            };
                        }
                        verified = true;
                    }
                    let line = format_match_line(pattern, line);
                    hits.push((line_idx + 1, line.into_owned()));
                    if hits.len() > options.max_matches {
                        break;
                    }
                }
            }
        }
        ScanSlot {
            size: actual_size,
            cached_bytes: can_cache_text.then(|| buf.clone()),
            binary_or_non_utf8: false,
            fallback: false,
            hits,
            error: None,
        }
    };
    let slots: Vec<ScanSlot> = match pool {
        Some(pool) if count > 1 => pool.install(|| {
            (0..count)
                .into_par_iter()
                .map_init(Vec::new, |buf, idx| scan_one(buf, idx))
                .collect()
        }),
        _ => {
            let mut buf = Vec::new();
            (0..count).map(|idx| scan_one(&mut buf, idx)).collect()
        }
    };

    let mut search = Search::new(
        workspace.root.clone(),
        pattern.clone(),
        options.max_matches,
        BATCH_SIZE,
        1,
        cancel,
    );
    search.skipped_large_file = meta.skipped_large_file;
    let mut text_arena = can_cache_text.then(|| {
        Vec::with_capacity(
            meta.files
                .iter()
                .filter(|f| f.size <= SMALL_FILE)
                .map(|f| f.size as usize)
                .sum::<usize>()
                .min(search_index::INDEX_TEXT_BUDGET),
        )
    });
    let mut content_complete = can_cache_text;
    let mut parents = HashMap::new();
    let mut outcome = Ok(());
    for (idx, slot) in slots.into_iter().enumerate() {
        let rel_text = meta.files[idx].path(&meta.path_arena).to_owned();
        if let Some(err) = slot.error {
            if !search.hit_match_limit {
                outcome = Err(err);
                content_complete = false;
                break;
            }
            content_complete = false;
            continue;
        }
        if slot.fallback {
            content_complete = false;
            if !search.hit_match_limit {
                let rel = Relative::parse(&rel_text)?;
                let opened =
                    search_index::open_verified_cached_parent(&workspace.root, &mut parents, &rel)?;
                if let Err(err) = search.file(&rel, opened) {
                    outcome = Err(err);
                    break;
                }
            }
            continue;
        }
        if slot.binary_or_non_utf8 {
            meta.files[idx].text_start = search_index::TEXT_BINARY;
            meta.files[idx].text_len = 0;
        } else if let Some(bytes) = slot.cached_bytes
            && let Some(arena) = text_arena.as_mut()
        {
            if arena.len() + bytes.len() <= search_index::INDEX_TEXT_BUDGET
                && let (Ok(start), Ok(len)) =
                    (u32::try_from(arena.len()), u32::try_from(bytes.len()))
            {
                arena.extend_from_slice(&bytes);
                meta.files[idx].text_start = start;
                meta.files[idx].text_len = len;
            } else {
                content_complete = false;
            }
        }
        if !search.hit_match_limit {
            if let Err(err) = charge_copy(slot.size, &rel_text, &mut search.remaining) {
                outcome = Err(err);
                break;
            }
            for (line_no, line) in slot.hits {
                if let Err(err) = search.push(format!("{rel_text}:{line_no}:{line}")) {
                    outcome = Err(err);
                    break;
                }
                if search.hit_match_limit {
                    break;
                }
            }
            if outcome.is_err() {
                break;
            }
        }
    }
    if outcome.is_ok()
        && let Some(watcher) = watcher
    {
        search_index::insert(
            index_key,
            watcher,
            meta,
            content_complete.then_some(text_arena).flatten(),
            content_complete,
        );
    }
    finish_search_json(
        outcome,
        std::mem::take(&mut search.matches),
        search.hit_match_limit,
        search.skipped_large_file,
        skipped_reparse_entries,
        excluded_skipped,
        lockfiles_skipped,
        options,
    )
}

#[allow(clippy::too_many_arguments)]
fn try_external_search_with_meta(
    workspace: &WorkspaceInner,
    path: &Relative,
    guard: &paths::Directory,
    pattern: &str,
    compiled: &Arc<Pattern>,
    options: SearchOptions,
    cancel: &CancellationToken,
    meta: &search_index::WalkMetadata,
) -> Result<Option<Value>> {
    let is_literal = matches!(**compiled, Pattern::Literal(_));
    let use_rg =
        workspace.programs.ripgrep.is_some() && (is_literal || rg_regex_compatible(pattern));
    let use_git = !use_rg && workspace.programs.git.is_some() && is_literal;
    if !use_rg && !use_git {
        return Ok(None);
    }
    if use_rg && meta.has_dotenv_example {
        return Ok(None);
    }
    if !use_rg && meta.has_dot_ignore {
        return Ok(None);
    }
    let work = guard.command_path();
    let workers = setting("OPTIMAL_SEARCH_WORKERS", 32).unwrap_or(16);
    let base_prefix = if path.text() == "." { "" } else { path.text() };
    let mut extra_storage: Vec<(&str, String)> = Vec::new();
    let (program, args): (&Path, Vec<OsString>) = if use_rg {
        let rg = workspace.programs.ripgrep.as_deref().expect("checked rg");
        let mut args: Vec<OsString> = [
            "--no-config",
            "--no-follow",
            "--hidden",
            "--no-ignore-parent",
            "--no-heading",
            "--crlf",
            "--files-with-matches",
            "--null",
            "--max-filesize",
            "32M",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        args.push(OsString::from("--threads"));
        args.push(OsString::from(workers.to_string()));
        args.push(OsString::from(if options.case_sensitive {
            "--case-sensitive"
        } else {
            "--ignore-case"
        }));
        if is_literal {
            args.push(OsString::from("--fixed-strings"));
        }
        args.push(OsString::from("--iglob=!.env"));
        args.push(OsString::from("--iglob=!.env.*"));
        for dir in [
            "target",
            "node_modules",
            ".next",
            ".venv",
            "__pycache__",
            ".git",
        ] {
            args.push(OsString::from(format!("--iglob=!{dir}")));
        }
        if !options.include_lockfiles {
            for lock in [
                "Cargo.lock",
                "package-lock.json",
                "pnpm-lock.yaml",
                "yarn.lock",
                "bun.lockb",
            ] {
                args.push(OsString::from(format!("--glob=!{lock}")));
            }
        }
        for nested in &meta.nested_git_dirs {
            let sub = if base_prefix.is_empty() {
                nested.as_str()
            } else if let Some(rest) = nested.strip_prefix(base_prefix) {
                rest.strip_prefix('/').unwrap_or(rest)
            } else {
                continue;
            };
            if !sub.is_empty() && !sub.contains(['*', '?', '[', '{', '!']) {
                args.push(OsString::from(format!("--glob=!{sub}")));
                args.push(OsString::from(format!("--glob=!{sub}/**")));
            }
        }
        args.push(OsString::from("-e"));
        args.push(OsString::from(pattern));
        args.push(OsString::from("--"));
        args.push(OsString::from("."));
        (rg, args)
    } else {
        for &(k, v) in GIT_SEARCH_ENV {
            extra_storage.push((k, v.to_owned()));
        }
        if let Some(parent) = work.parent()
            && let Some(parent_str) = parent.to_str()
        {
            extra_storage.push(("GIT_CEILING_DIRECTORIES", parent_str.to_owned()));
        }
        let git = workspace.programs.git.as_deref().expect("checked git");
        let mut args: Vec<OsString> = [
            "grep",
            "--no-index",
            "--no-color",
            "--files-with-matches",
            "-z",
            "-I",
            "--exclude-standard",
            "--fixed-strings",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        args.push(OsString::from(format!("--threads={workers}")));
        if !options.case_sensitive {
            args.push(OsString::from("-i"));
        }
        args.push(OsString::from("-e"));
        args.push(OsString::from(pattern));
        args.push(OsString::from("--"));
        args.push(OsString::from("."));
        append_dotenv_negative_pathspecs(&mut args);
        for dir in [
            "target",
            "node_modules",
            ".next",
            ".venv",
            "__pycache__",
            ".git",
        ] {
            args.push(OsString::from(format!(":(exclude,icase,glob)**/{dir}")));
            args.push(OsString::from(format!(":(exclude,icase,glob)**/{dir}/**")));
        }
        if !options.include_lockfiles {
            for lock in [
                "Cargo.lock",
                "package-lock.json",
                "pnpm-lock.yaml",
                "yarn.lock",
                "bun.lockb",
            ] {
                args.push(OsString::from(format!(":(exclude,glob)**/{lock}")));
            }
        }
        for nested in &meta.nested_git_dirs {
            let sub = if base_prefix.is_empty() {
                nested.as_str()
            } else if let Some(rest) = nested.strip_prefix(base_prefix) {
                rest.strip_prefix('/').unwrap_or(rest)
            } else {
                continue;
            };
            if !sub.is_empty() {
                args.push(OsString::from(format!(":(exclude,literal){sub}")));
            }
        }
        (git, args)
    };
    let extra_refs: Vec<(&str, &str)> = extra_storage
        .iter()
        .map(|(k, v)| (*k, v.as_str()))
        .collect();
    let deadline = SubprocessDeadline::new(cancel, VIEW_TIMEOUT);
    let Some(stdout) = runner::host_argv_search(
        &work,
        program,
        &args,
        &extra_refs,
        deadline,
        EXTERNAL_STDOUT_LIMIT,
        options.max_matches,
    )?
    else {
        return Ok(None);
    };
    let mut rules = IgnoreRules::new(workspace);
    let mut candidates = Vec::new();
    for raw in stdout.split(|&b| b == 0) {
        if raw.is_empty() {
            continue;
        }
        let Ok(text) = std::str::from_utf8(raw) else {
            return Ok(None);
        };
        let norm = text.replace('\\', "/");
        let norm = norm.strip_prefix("./").unwrap_or(&norm);
        if norm.is_empty() {
            continue;
        }
        let joined = if base_prefix.is_empty() {
            norm.to_owned()
        } else {
            format!("{base_prefix}/{norm}")
        };
        let Ok(rel) = Relative::parse(&joined) else {
            return Ok(None);
        };
        if !workspace.allows(&rel) {
            continue;
        }
        if !options.include_lockfiles && is_lockfile(&rel) {
            continue;
        }
        if rel.parts().any(build_directory) {
            continue;
        }
        if meta.nested_git_dirs.iter().any(|dir| {
            rel.text() == dir
                || rel
                    .text()
                    .strip_prefix(dir.as_str())
                    .is_some_and(|r| r.starts_with('/'))
        }) {
            continue;
        }
        if rules.ignored(&rel, false)? {
            continue;
        }
        candidates.push(rel);
    }
    candidates.sort_by(|a, b| a.text().cmp(b.text()));
    let mut search = Search::new(
        workspace.root.clone(),
        compiled.clone(),
        options.max_matches,
        BATCH_SIZE,
        1,
        cancel,
    );
    search.skipped_large_file = meta.skipped_large_file;
    let mut parents = HashMap::new();
    for rel in candidates {
        check_cancel(cancel)?;
        let opened =
            search_index::open_verified_cached_parent(&workspace.root, &mut parents, &rel)?;
        search.file(&rel, opened)?;
        if search.hit_match_limit {
            break;
        }
    }
    finish_search_json(
        Ok(()),
        std::mem::take(&mut search.matches),
        search.hit_match_limit,
        search.skipped_large_file,
        meta.skipped_reparse_entries,
        meta.excluded_skipped,
        meta.lockfiles_skipped,
        options,
    )
    .map(Some)
}

fn try_external_search(
    workspace: &WorkspaceInner,
    path: &Relative,
    pattern: &str,
    compiled: &Arc<Pattern>,
    options: SearchOptions,
    cancel: &CancellationToken,
    min_files: usize,
) -> Result<Option<Value>> {
    let is_literal = matches!(**compiled, Pattern::Literal(_));
    let use_rg =
        workspace.programs.ripgrep.is_some() && (is_literal || rg_regex_compatible(pattern));
    let use_git = !use_rg && workspace.programs.git.is_some() && is_literal;
    if !use_rg && !use_git {
        return Ok(None);
    }
    let guard = match workspace.root.directory(path) {
        Ok(guard) => guard,
        Err(Error::NotADirectory) => return Ok(None),
        Err(error) => return Err(error),
    };
    let work = guard.command_path();
    let mut rules = IgnoreRules::new(workspace);
    if path.text() != "." {
        let mut prefix = String::new();
        for part in path.parts() {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(part);
            let anc = Relative::parse(&prefix)?;
            if rules.ignored(&anc, true)? {
                return Ok(Some(excluded_root_json(true)));
            }
        }
    }
    rules.seed_ancestors(path)?;
    let mut prescan = PrescanState {
        rules,
        options,
        entries: 0,
        files: 0,
        skipped_reparse_entries: 0,
        excluded_skipped: 0,
        lockfiles_skipped: 0,
        skipped_large_file: false,
        has_dot_ignore: false,
        has_dotenv_example: false,
        nested_git_dirs: Vec::new(),
        entry_limit_hit: false,
    };
    walk_search(
        workspace,
        path,
        guard,
        false,
        &|| check_cancel(cancel),
        &mut prescan,
    )?;
    if prescan.entry_limit_hit || prescan.files < min_files {
        return Ok(None);
    }
    if use_rg && prescan.has_dotenv_example {
        return Ok(None);
    }
    if !use_rg && prescan.has_dot_ignore {
        return Ok(None);
    }
    let workers = setting("OPTIMAL_SEARCH_WORKERS", 32).unwrap_or(16);
    let base_prefix = if path.text() == "." { "" } else { path.text() };
    let mut extra_storage: Vec<(&str, String)> = Vec::new();
    let (program, args): (&Path, Vec<OsString>) = if use_rg {
        let rg = workspace.programs.ripgrep.as_deref().expect("checked rg");
        let mut args: Vec<OsString> = [
            "--no-config",
            "--no-follow",
            "--hidden",
            "--no-ignore-parent",
            "--no-heading",
            "--crlf",
            "--files-with-matches",
            "--null",
            "--max-filesize",
            "32M",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        args.push(OsString::from("--threads"));
        args.push(OsString::from(workers.to_string()));
        args.push(OsString::from(if options.case_sensitive {
            "--case-sensitive"
        } else {
            "--ignore-case"
        }));
        if is_literal {
            args.push(OsString::from("--fixed-strings"));
        }
        args.push(OsString::from("--iglob=!.env"));
        args.push(OsString::from("--iglob=!.env.*"));
        for dir in [
            "target",
            "node_modules",
            ".next",
            ".venv",
            "__pycache__",
            ".git",
        ] {
            args.push(OsString::from(format!("--iglob=!{dir}")));
        }
        if !options.include_lockfiles {
            for lock in [
                "Cargo.lock",
                "package-lock.json",
                "pnpm-lock.yaml",
                "yarn.lock",
                "bun.lockb",
            ] {
                args.push(OsString::from(format!("--glob=!{lock}")));
            }
        }
        for nested in &prescan.nested_git_dirs {
            let sub = if base_prefix.is_empty() {
                nested.as_str()
            } else if let Some(rest) = nested.strip_prefix(base_prefix) {
                rest.strip_prefix('/').unwrap_or(rest)
            } else {
                continue;
            };
            if !sub.is_empty() && !sub.contains(['*', '?', '[', '{', '!']) {
                args.push(OsString::from(format!("--glob=!{sub}")));
                args.push(OsString::from(format!("--glob=!{sub}/**")));
            }
        }
        args.push(OsString::from("-e"));
        args.push(OsString::from(pattern));
        args.push(OsString::from("--"));
        args.push(OsString::from("."));
        (rg, args)
    } else {
        for &(k, v) in GIT_SEARCH_ENV {
            extra_storage.push((k, v.to_owned()));
        }
        if let Some(parent) = work.parent()
            && let Some(parent_str) = parent.to_str()
        {
            extra_storage.push(("GIT_CEILING_DIRECTORIES", parent_str.to_owned()));
        }
        let git = workspace.programs.git.as_deref().expect("checked git");
        let mut args: Vec<OsString> = [
            "grep",
            "--no-index",
            "--no-color",
            "--files-with-matches",
            "-z",
            "-I",
            "--exclude-standard",
            "--fixed-strings",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        args.push(OsString::from(format!("--threads={workers}")));
        if !options.case_sensitive {
            args.push(OsString::from("-i"));
        }
        args.push(OsString::from("-e"));
        args.push(OsString::from(pattern));
        args.push(OsString::from("--"));
        args.push(OsString::from("."));
        append_dotenv_negative_pathspecs(&mut args);
        for dir in [
            "target",
            "node_modules",
            ".next",
            ".venv",
            "__pycache__",
            ".git",
        ] {
            args.push(OsString::from(format!(":(exclude,icase,glob)**/{dir}")));
            args.push(OsString::from(format!(":(exclude,icase,glob)**/{dir}/**")));
        }
        if !options.include_lockfiles {
            for lock in [
                "Cargo.lock",
                "package-lock.json",
                "pnpm-lock.yaml",
                "yarn.lock",
                "bun.lockb",
            ] {
                args.push(OsString::from(format!(":(exclude,glob)**/{lock}")));
            }
        }
        for nested in &prescan.nested_git_dirs {
            let sub = if base_prefix.is_empty() {
                nested.as_str()
            } else if let Some(rest) = nested.strip_prefix(base_prefix) {
                rest.strip_prefix('/').unwrap_or(rest)
            } else {
                continue;
            };
            if !sub.is_empty() {
                args.push(OsString::from(format!(":(exclude,literal){sub}")));
            }
        }
        (git, args)
    };
    let extra_refs: Vec<(&str, &str)> = extra_storage
        .iter()
        .map(|(k, v)| (*k, v.as_str()))
        .collect();
    let deadline = SubprocessDeadline::new(cancel, VIEW_TIMEOUT);
    let Some(stdout) = runner::host_argv_search(
        &work,
        program,
        &args,
        &extra_refs,
        deadline,
        EXTERNAL_STDOUT_LIMIT,
        options.max_matches,
    )?
    else {
        return Ok(None);
    };
    let mut candidates = Vec::new();
    for raw in stdout.split(|&b| b == 0) {
        if raw.is_empty() {
            continue;
        }
        let Ok(text) = std::str::from_utf8(raw) else {
            return Ok(None);
        };
        let norm = text.replace('\\', "/");
        let norm = norm.strip_prefix("./").unwrap_or(&norm);
        if norm.is_empty() {
            continue;
        }
        let joined = if base_prefix.is_empty() {
            norm.to_owned()
        } else {
            format!("{base_prefix}/{norm}")
        };
        let Ok(rel) = Relative::parse(&joined) else {
            return Ok(None);
        };
        if !workspace.allows(&rel) {
            continue;
        }
        if !options.include_lockfiles && is_lockfile(&rel) {
            continue;
        }
        if rel.parts().any(build_directory) {
            continue;
        }
        if prescan.nested_git_dirs.iter().any(|dir| {
            rel.text() == dir
                || rel
                    .text()
                    .strip_prefix(dir.as_str())
                    .is_some_and(|r| r.starts_with('/'))
        }) {
            continue;
        }
        if prescan.rules.ignored(&rel, false)? {
            continue;
        }
        candidates.push(rel);
    }
    candidates.sort_by(|a, b| a.text().cmp(b.text()));
    let mut search = Search::new(
        workspace.root.clone(),
        compiled.clone(),
        options.max_matches,
        BATCH_SIZE,
        1,
        cancel,
    );
    search.skipped_large_file = prescan.skipped_large_file;
    let mut parents = HashMap::new();
    for rel in candidates {
        check_cancel(cancel)?;
        let opened =
            search_index::open_verified_cached_parent(&workspace.root, &mut parents, &rel)?;
        search.file(&rel, opened)?;
        if search.hit_match_limit {
            break;
        }
    }
    finish_search_json(
        Ok(()),
        std::mem::take(&mut search.matches),
        search.hit_match_limit,
        search.skipped_large_file,
        prescan.skipped_reparse_entries,
        prescan.excluded_skipped,
        prescan.lockfiles_skipped,
        options,
    )
    .map(Some)
}

struct SearchWalkState<'a, 'b> {
    workspace: &'a WorkspaceInner,
    search: &'a mut Search<'b>,
    rules: &'a mut IgnoreRules<'a>,
    options: SearchOptions,
    filenames: bool,
    entries: &'a mut usize,
    skipped_reparse_entries: &'a mut usize,
    excluded_skipped: &'a mut usize,
    lockfiles_skipped: &'a mut usize,
}

impl SearchWalkState<'_, '_> {
    fn account_entry(&mut self, child: &Relative) -> Result<Walk> {
        if *self.entries >= MAX_SEARCH_ENTRIES {
            self.search.flush()?;
            if self.search.hit_match_limit {
                return Ok(Walk::Stop);
            }
        }
        *self.entries += 1;
        if *self.entries > MAX_SEARCH_ENTRIES {
            return Err(Error::TreeLimit {
                path: child.text().into(),
                limit: MAX_SEARCH_ENTRIES,
            });
        }
        Ok(Walk::Descend)
    }
}

impl SearchVisitor for SearchWalkState<'_, '_> {
    fn enter_directory(
        &mut self,
        path: &Relative,
        directory: &Arc<paths::Directory>,
        presence: DirIgnorePresence,
    ) -> Result<()> {
        if !self.options.include_excluded {
            self.rules.enter_directory(path, directory, presence)?;
        }
        Ok(())
    }

    fn leave_directory(&mut self) {
        if !self.options.include_excluded {
            self.rules.leave_directory();
        }
    }

    fn omitted_reparse(&mut self, child: &Relative) -> Result<Walk> {
        if *self.entries >= MAX_SEARCH_ENTRIES {
            self.search.flush()?;
            if self.search.hit_match_limit {
                return Ok(Walk::Stop);
            }
        }
        *self.skipped_reparse_entries += 1;
        *self.entries += 1;
        if *self.entries > MAX_SEARCH_ENTRIES {
            return Err(Error::TreeLimit {
                path: child.text().into(),
                limit: MAX_SEARCH_ENTRIES,
            });
        }
        Ok(Walk::Skip)
    }

    fn directory(&mut self, child: &Relative, omitted: bool) -> Result<Walk> {
        if self.search.hit_match_limit {
            return Ok(Walk::Stop);
        }
        if omitted || (!self.options.include_excluded && self.rules.is_child_ignored(child, true)) {
            *self.excluded_skipped += 1;
            return Ok(Walk::Skip);
        }
        self.account_entry(child)
    }

    fn file(
        &mut self,
        child: Relative,
        name: OsString,
        size: u64,
        directory: &Arc<paths::Directory>,
    ) -> Result<Walk> {
        if self.search.hit_match_limit {
            return Ok(Walk::Stop);
        }
        if !self.options.include_excluded && self.rules.is_child_ignored(&child, false) {
            *self.excluded_skipped += 1;
            return Ok(Walk::Skip);
        }
        if matches!(self.account_entry(&child)?, Walk::Stop) {
            return Ok(Walk::Stop);
        }
        if !self.options.include_lockfiles && is_lockfile(&child) {
            *self.lockfiles_skipped += 1;
            return Ok(Walk::Skip);
        }
        if self.filenames {
            if self.search.pattern.is_match(child.text()) {
                let _file = directory.open_child_file(&self.workspace.root, &name, true)?;
                self.search.push(child.text().into())?;
            }
        } else {
            self.search.queue_content(child, name, size, directory)?;
        }
        Ok(if self.search.hit_match_limit {
            Walk::Stop
        } else {
            Walk::Descend
        })
    }
}

struct WorkerItem {
    directory: Arc<paths::Directory>,
    name: OsString,
    size: u64,
}

enum BatchEvent {
    SkippedLarge,
    Fallback(Arc<paths::Directory>, OsString),
}

struct WorkerHit {
    index: usize,
    line_no: usize,
    line: String,
}

struct BatchOutcome {
    batch_id: usize,
    sizes: [u64; BATCH_SIZE],
    events: Vec<(usize, BatchEvent)>,
    hits: Vec<WorkerHit>,
    error: Option<(usize, Error)>,
}

fn scan_batch(
    batch_id: usize,
    root: &paths::Root,
    items: Vec<WorkerItem>,
    pattern: &Pattern,
    max_matches: usize,
    stop: &AtomicBool,
    cancel: &CancellationToken,
) -> BatchOutcome {
    thread_local! {
        static BUFFER: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    }
    let mut outcome = BatchOutcome {
        batch_id,
        sizes: [0; BATCH_SIZE],
        events: Vec::new(),
        hits: Vec::new(),
        error: None,
    };
    BUFFER.with_borrow_mut(|bytes| {
        for (index, item) in items.into_iter().enumerate() {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            if cancel.is_cancelled() {
                outcome.error = Some((index, Error::Cancelled));
                break;
            }
            if item.size > MAX_COPY_FILE {
                outcome.events.push((index, BatchEvent::SkippedLarge));
                continue;
            }
            let (file, actual_size) = match item.directory.open_child_file(root, &item.name, false)
            {
                Ok(opened) => opened,
                Err(err) => {
                    outcome.error = Some((index, err));
                    break;
                }
            };
            if actual_size > MAX_COPY_FILE {
                outcome.events.push((index, BatchEvent::SkippedLarge));
                continue;
            }
            if actual_size > SMALL_FILE {
                outcome
                    .events
                    .push((index, BatchEvent::Fallback(item.directory, item.name)));
                continue;
            }
            outcome.sizes[index] = actual_size;
            if actual_size == 0 {
                continue;
            }
            match paths::read_exact_into(&file, actual_size as usize, actual_size as usize, bytes) {
                Ok(true) => {}
                Ok(false) => {
                    outcome
                        .events
                        .push((index, BatchEvent::Fallback(item.directory, item.name)));
                    continue;
                }
                Err(err) => {
                    outcome.error = Some((index, err));
                    break;
                }
            }
            let Some(text) = pattern.candidate(bytes) else {
                continue;
            };
            let mut verified = false;
            for (line_idx, line) in strip_bom(text).lines().enumerate() {
                if cancel.is_cancelled() {
                    outcome.error = Some((index, Error::Cancelled));
                    return;
                }
                if pattern.is_match(line) {
                    if !verified {
                        if let Err(err) = item.directory.verify_child_name(&file, &item.name) {
                            outcome.error = Some((index, err));
                            return;
                        }
                        verified = true;
                    }
                    let line = format_match_line(pattern, line);
                    outcome.hits.push(WorkerHit {
                        index,
                        line_no: line_idx + 1,
                        line: line.into_owned(),
                    });
                    if outcome.hits.len() > max_matches {
                        return;
                    }
                }
            }
        }
    });
    outcome
}

struct Search<'a> {
    root: Arc<paths::Root>,
    staged_rels: Vec<Relative>,
    staged_items: Vec<WorkerItem>,
    next_batch_id: usize,
    next_commit_id: usize,
    in_flight: VecDeque<Vec<Relative>>,
    completed: VecDeque<Option<BatchOutcome>>,
    outstanding_workers: usize,
    tx: Option<mpsc::Sender<BatchOutcome>>,
    rx: mpsc::Receiver<BatchOutcome>,
    stop: Arc<AtomicBool>,
    batch_size: usize,
    max_in_flight_batches: usize,
    pattern: Arc<Pattern>,
    max_matches: usize,
    cancel: &'a CancellationToken,
    matches: Vec<String>,
    output_bytes: usize,
    remaining: u64,
    skipped_large_file: bool,
    hit_match_limit: bool,
}

impl Drop for Search<'_> {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.tx.take();
        while self.outstanding_workers > 0 {
            if self.rx.recv().is_err() {
                break;
            }
            self.outstanding_workers -= 1;
        }
    }
}

impl<'a> Search<'a> {
    fn new(
        root: Arc<paths::Root>,
        pattern: Arc<Pattern>,
        max_matches: usize,
        batch_size: usize,
        max_in_flight_batches: usize,
        cancel: &'a CancellationToken,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            root,
            staged_rels: Vec::with_capacity(batch_size),
            staged_items: Vec::with_capacity(batch_size),
            next_batch_id: 0,
            next_commit_id: 0,
            in_flight: VecDeque::with_capacity(max_in_flight_batches),
            completed: VecDeque::with_capacity(max_in_flight_batches),
            outstanding_workers: 0,
            tx: Some(tx),
            rx,
            stop: Arc::new(AtomicBool::new(false)),
            batch_size,
            max_in_flight_batches,
            pattern,
            max_matches,
            cancel,
            matches: Vec::new(),
            output_bytes: 0,
            remaining: MAX_SEARCH_BYTES,
            skipped_large_file: false,
            hit_match_limit: false,
        }
    }

    fn queue_content(
        &mut self,
        child: Relative,
        name: OsString,
        size: u64,
        pin: &Arc<paths::Directory>,
    ) -> Result<()> {
        let pool = READERS.get_or_init(|| {
            rayon::ThreadPoolBuilder::new()
                .num_threads(setting("OPTIMAL_SEARCH_WORKERS", 32).unwrap_or(16))
                .build()
                .ok()
        });
        let safety_floor = (self.max_in_flight_batches * self.batch_size) as u64 * SMALL_FILE;
        if size > SMALL_FILE || self.remaining < safety_floor || pool.is_none() {
            self.flush()?;
            if !self.hit_match_limit {
                if size > MAX_COPY_FILE {
                    self.skipped_large_file = true;
                } else {
                    self.file(&child, pin.open_child_file(&self.root, &name, false)?)?;
                }
            }
            return Ok(());
        }
        self.staged_rels.push(child);
        self.staged_items.push(WorkerItem {
            directory: pin.clone(),
            name,
            size,
        });
        let cap = if self.next_batch_id < 16 {
            1
        } else if self.next_batch_id < 32 {
            8.min(self.batch_size)
        } else {
            self.batch_size
        };
        if self.staged_items.len() >= cap {
            self.dispatch_staged(pool.as_ref().expect("checked pool"))?;
            self.drain_ready()?;
            while !self.hit_match_limit && self.in_flight.len() >= self.max_in_flight_batches {
                self.recv_one()?;
            }
        }
        Ok(())
    }

    fn dispatch_staged(&mut self, pool: &rayon::ThreadPool) -> Result<()> {
        if self.staged_items.is_empty() || self.hit_match_limit {
            self.staged_rels.clear();
            self.staged_items.clear();
            return Ok(());
        }
        let batch_id = self.next_batch_id;
        self.next_batch_id += 1;
        let rels = std::mem::replace(&mut self.staged_rels, Vec::with_capacity(self.batch_size));
        let items = std::mem::replace(&mut self.staged_items, Vec::with_capacity(self.batch_size));
        self.in_flight.push_back(rels);
        self.completed.push_back(None);
        self.outstanding_workers += 1;
        let root = self.root.clone();
        let pattern = self.pattern.clone();
        let max_matches = self.max_matches;
        let stop = self.stop.clone();
        let cancel = self.cancel.clone();
        let tx = self.tx.as_ref().expect("search sender alive").clone();
        pool.spawn(move || {
            let outcome = scan_batch(
                batch_id,
                &root,
                items,
                &pattern,
                max_matches,
                &stop,
                &cancel,
            );
            let _ = tx.send(outcome);
        });
        Ok(())
    }

    fn store_completed(&mut self, outcome: BatchOutcome) {
        if let Some(index) = outcome.batch_id.checked_sub(self.next_commit_id)
            && index < self.completed.len()
        {
            self.completed[index] = Some(outcome);
        }
    }

    fn drain_ready(&mut self) -> Result<()> {
        while let Ok(outcome) = self.rx.try_recv() {
            self.outstanding_workers -= 1;
            self.store_completed(outcome);
        }
        self.commit_completed()
    }

    fn recv_one(&mut self) -> Result<()> {
        let outcome = self
            .rx
            .recv()
            .map_err(|_| io::Error::other("search worker stopped"))?;
        self.outstanding_workers -= 1;
        self.store_completed(outcome);
        self.commit_completed()
    }

    fn commit_completed(&mut self) -> Result<()> {
        while matches!(self.completed.front(), Some(Some(_))) {
            let mut outcome = self
                .completed
                .pop_front()
                .flatten()
                .expect("checked completed outcome");
            let rels = self.in_flight.pop_front().expect("in-flight search batch");
            self.next_commit_id += 1;
            if self.hit_match_limit {
                continue;
            }
            check_cancel(self.cancel)?;
            let mut event_cursor = 0usize;
            let mut hit_cursor = 0usize;
            for (index, rel) in rels.iter().enumerate() {
                if let Some((err_idx, _)) = outcome.error.as_ref()
                    && *err_idx == index
                {
                    let (_, err) = outcome.error.take().expect("checked error");
                    return Err(err);
                }
                if event_cursor < outcome.events.len() && outcome.events[event_cursor].0 == index {
                    let event = std::mem::replace(
                        &mut outcome.events[event_cursor].1,
                        BatchEvent::SkippedLarge,
                    );
                    event_cursor += 1;
                    match event {
                        BatchEvent::SkippedLarge => {
                            self.skipped_large_file = true;
                            continue;
                        }
                        BatchEvent::Fallback(dir, name) => {
                            self.file(rel, dir.open_child_file(&self.root, &name, false)?)?;
                            if self.hit_match_limit {
                                self.stop.store(true, Ordering::Relaxed);
                                break;
                            }
                            continue;
                        }
                    }
                }
                charge_copy(outcome.sizes[index], rel.text(), &mut self.remaining)?;
                while hit_cursor < outcome.hits.len() && outcome.hits[hit_cursor].index == index {
                    let hit = &outcome.hits[hit_cursor];
                    hit_cursor += 1;
                    self.push(format!("{}:{}:{}", rel.text(), hit.line_no, hit.line))?;
                    if self.hit_match_limit {
                        self.stop.store(true, Ordering::Relaxed);
                        break;
                    }
                }
                if self.hit_match_limit {
                    break;
                }
            }
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        if !self.staged_items.is_empty()
            && !self.hit_match_limit
            && let Some(pool) = READERS.get().and_then(Option::as_ref)
        {
            self.dispatch_staged(pool)?;
        }
        while !self.hit_match_limit && !self.in_flight.is_empty() {
            self.recv_one()?;
        }
        Ok(())
    }

    fn file(&mut self, path: &Relative, (file, size): (std::fs::File, u64)) -> Result<()> {
        if size > MAX_COPY_FILE {
            self.skipped_large_file = true;
            return Ok(());
        }
        charge_copy(size, path.text(), &mut self.remaining)?;
        let bytes = paths::read_sized(&file, size, MAX_COPY_FILE as usize)?;
        self.scan(path, &bytes)
    }

    fn scan(&mut self, path: &Relative, bytes: &[u8]) -> Result<()> {
        let Some(text) = self.pattern.candidate(bytes) else {
            return Ok(());
        };
        for (index, line) in strip_bom(text).lines().enumerate() {
            check_cancel(self.cancel)?;
            if self.pattern.is_match(line) {
                let line = format_match_line(&self.pattern, line);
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
        self.output_bytes += json_string_len(&item) + 1;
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

fn json_string_len(value: &str) -> usize {
    value
        .bytes()
        .map(|byte| match byte {
            b'"' | b'\\' | b'\x08' | b'\x0c' | b'\n' | b'\r' | b'\t' => 2,
            0..=0x1f => 6,
            _ => 1,
        })
        .sum::<usize>()
        + 2
}

pub(crate) struct IgnoreRules<'a> {
    workspace: &'a WorkspaceInner,
    directories: HashMap<String, Arc<Vec<Rule>>>,
    active_stack: Vec<(usize, Arc<Vec<Rule>>)>,
    depth_frames: Vec<usize>,
}

#[derive(Clone)]
struct Rule {
    pattern: GlobMatcher,
    basename: bool,
    directories_only: bool,
    negate: bool,
}

impl<'a> IgnoreRules<'a> {
    pub(super) fn note_no_rules(&mut self, path: &Relative) {
        let key = if path.text() == "." { "" } else { path.text() };
        self.directories.entry(key.into()).or_default();
    }

    pub(crate) fn new(workspace: &'a WorkspaceInner) -> Self {
        Self {
            workspace,
            directories: HashMap::new(),
            active_stack: Vec::new(),
            depth_frames: Vec::new(),
        }
    }

    pub(super) fn load_and_seed_ancestors(&mut self, path: &Relative) -> Result<()> {
        if path.text() == "." {
            return Ok(());
        }
        let root_rules = Arc::new(read_rules(self.workspace, "")?);
        if !root_rules.is_empty() {
            self.active_stack.push((0, root_rules.clone()));
        }
        self.directories.insert(String::new(), root_rules);
        let mut prefix = String::new();
        let parts: Vec<_> = path.parts().collect();
        for part in parts.iter().take(parts.len().saturating_sub(1)) {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(part);
            let rules = Arc::new(read_rules(self.workspace, &prefix)?);
            if !rules.is_empty() {
                self.active_stack.push((prefix.len() + 1, rules.clone()));
            }
            self.directories.insert(prefix.clone(), rules);
        }
        Ok(())
    }

    pub(super) fn seed_ancestors(&mut self, path: &Relative) -> Result<()> {
        if path.text() == "." {
            return Ok(());
        }
        if let Some(root_rules) = self.directories.get("").cloned()
            && !root_rules.is_empty()
        {
            self.active_stack.push((0, root_rules));
        }
        let mut prefix = String::new();
        let parts: Vec<_> = path.parts().collect();
        for part in parts.iter().take(parts.len().saturating_sub(1)) {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(part);
            if let Some(rules) = self.directories.get(&prefix).cloned()
                && !rules.is_empty()
            {
                self.active_stack.push((prefix.len() + 1, rules));
            }
        }
        Ok(())
    }

    pub(super) fn enter_directory(
        &mut self,
        path: &Relative,
        directory: &Arc<paths::Directory>,
        presence: DirIgnorePresence,
    ) -> Result<()> {
        self.depth_frames.push(self.active_stack.len());
        let dir_key = if path.text() == "." { "" } else { path.text() };
        let rules = if let Some(cached) = self.directories.get(dir_key) {
            cached.clone()
        } else {
            let loaded = Arc::new(read_rules_in_dir(
                self.workspace,
                directory,
                dir_key,
                presence,
            )?);
            self.directories.insert(dir_key.into(), loaded.clone());
            loaded
        };
        if !rules.is_empty() {
            let boundary = if dir_key.is_empty() {
                0
            } else {
                dir_key.len() + 1
            };
            self.active_stack.push((boundary, rules));
        }
        Ok(())
    }

    pub(super) fn enter_empty_directory(&mut self, dir_key: &str) {
        self.depth_frames.push(self.active_stack.len());
        self.directories.entry(dir_key.into()).or_default();
    }

    pub(super) fn leave_directory(&mut self) {
        if let Some(prev_len) = self.depth_frames.pop() {
            self.active_stack.truncate(prev_len);
        }
    }

    pub(super) fn is_path_ignored(&self, text: &str, is_dir: bool) -> bool {
        if self.active_stack.is_empty() {
            return false;
        }
        let basename = text.rsplit('/').next().unwrap_or(text);
        let mut ignored = false;
        for (boundary, rules) in &self.active_stack {
            for rule in rules.iter() {
                let candidate = if rule.basename {
                    basename
                } else {
                    &text[*boundary..]
                };
                if (!rule.directories_only || is_dir) && rule.pattern.is_match(Path::new(candidate))
                {
                    ignored = !rule.negate;
                }
            }
        }
        ignored
    }

    fn is_child_ignored(&self, path: &Relative, is_dir: bool) -> bool {
        self.is_path_ignored(path.text(), is_dir)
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
                let loaded = Arc::new(read_rules(self.workspace, directory)?);
                self.directories.insert(directory.into(), loaded);
            }
            for rule in self.directories[directory].iter() {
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

fn read_rules_in_dir(
    workspace: &WorkspaceInner,
    directory: &paths::Directory,
    dir_key: &str,
    presence: DirIgnorePresence,
) -> Result<Vec<Rule>> {
    if !presence.gitignore && !presence.ignore {
        return Ok(Vec::new());
    }
    let mut rules = Vec::new();
    for (present, name) in [
        (presence.gitignore, ".gitignore"),
        (presence.ignore, ".ignore"),
    ] {
        if !present {
            continue;
        }
        let rel = if dir_key.is_empty() {
            Relative::parse(name)?
        } else {
            workspace.scoped(&format!("{dir_key}/{name}"))?
        };
        if !workspace.allows(&rel) {
            continue;
        }
        let (file, size) = match directory.open_child_file(&workspace.root, name.as_ref(), false) {
            Ok(opened) => opened,
            Err(Error::Io(error)) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(Error::Denied | Error::IsADirectory) => continue,
            Err(error) => return Err(error),
        };
        parse_rules_file(workspace, &file, Some(size), &mut rules)?;
    }
    Ok(rules)
}

fn parse_rules_file(
    workspace: &WorkspaceInner,
    file: &std::fs::File,
    size: Option<u64>,
    rules: &mut Vec<Rule>,
) -> Result<()> {
    let bytes = match size {
        Some(len) => {
            let mut buf = Vec::new();
            let exact = paths::read_exact_into(file, len as usize, 64 * 1024, &mut buf)?;
            if exact {
                buf
            } else {
                paths::read(file, 64 * 1024)?
            }
        }
        None => paths::read(file, 64 * 1024)?,
    };
    if let Ok(text) = std::str::from_utf8(&bytes) {
        use sha2::{Digest, Sha256};
        static RULES: optimal_core::cache::Cache<([u8; 24], [u8; 32]), Vec<Rule>> =
            optimal_core::cache::Cache::new(25);
        let key = (
            workspace.root.identity.bytes(),
            Sha256::digest(&bytes).into(),
        );
        let compiled = RULES.get(&key).unwrap_or_else(|| {
            let parsed: Vec<_> = text
                .trim_start_matches('\u{feff}')
                .lines()
                .filter_map(parse_rule)
                .collect();
            let weight = bytes.len() * 128 + parsed.len() * 65536 + 1024;
            RULES.insert(key, parsed, weight)
        });
        rules.extend(compiled.iter().cloned());
    }
    Ok(())
}

fn read_rules(workspace: &WorkspaceInner, directory: &str) -> Result<Vec<Rule>> {
    let mut rules = Vec::new();
    for name in [".gitignore", ".ignore"] {
        let path = if directory.is_empty() {
            name.into()
        } else {
            format!("{directory}/{name}")
        };
        let path = workspace.scoped(&path)?;
        if !workspace.allows(&path) {
            continue;
        }
        let file = match workspace.root.file(&path) {
            Ok((_parent, file)) => file,
            Err(Error::Io(error)) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(Error::Denied) => continue,
            Err(error) => return Err(error),
        };
        parse_rules_file(workspace, &file, None, &mut rules)?;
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
