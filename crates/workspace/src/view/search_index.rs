use super::{
    Error, MAX_COPY_FILE, Relative, Result, WorkspaceInner, build_directory, paths,
    search::{IgnoreRules, SearchOptions},
};
use std::{
    collections::{HashMap, VecDeque},
    ffi::{OsStr, OsString},
    io,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr::null_mut,
    sync::{Arc, LazyLock, Mutex},
};
use windows_sys::Win32::{
    Foundation::{ERROR_IO_INCOMPLETE, INVALID_HANDLE_VALUE, STATUS_PENDING},
    Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY,
        FILE_NOTIFY_CHANGE_ATTRIBUTES, FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME,
        FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SECURITY, FILE_NOTIFY_CHANGE_SIZE,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, ReadDirectoryChangesW,
    },
    System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
};

const MAX_INDEXED_WORKSPACES: usize = 8;
const INDEX_CACHE_SHARE_PCT: usize = 50;
pub(super) const INDEX_TEXT_BUDGET: usize = 16 * 1024 * 1024;
pub(super) const TEXT_BINARY: u32 = u32::MAX - 1;
pub(super) const TEXT_UNCACHED: u32 = u32::MAX;
const WATCH_BUFFER_WORDS: usize = 16 * 1024;
const WATCH_FLAGS: u32 = FILE_NOTIFY_CHANGE_FILE_NAME
    | FILE_NOTIFY_CHANGE_DIR_NAME
    | FILE_NOTIFY_CHANGE_LAST_WRITE
    | FILE_NOTIFY_CHANGE_SIZE
    | FILE_NOTIFY_CHANGE_ATTRIBUTES
    | FILE_NOTIFY_CHANGE_SECURITY;

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(super) struct IndexKey {
    root_id: paths::Identity,
    scope: String,
    include_excluded: bool,
    include_lockfiles: bool,
}

impl IndexKey {
    pub(super) fn new(root_id: paths::Identity, scope: &Relative, options: SearchOptions) -> Self {
        Self {
            root_id,
            scope: scope.text().to_owned(),
            include_excluded: options.include_excluded,
            include_lockfiles: options.include_lockfiles,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct IndexedFile {
    pub(super) path_start: u32,
    pub(super) path_len: u32,
    pub(super) size: u64,
    pub(super) text_start: u32,
    pub(super) text_len: u32,
}

impl IndexedFile {
    pub(super) fn path<'a>(&self, arena: &'a str) -> &'a str {
        let start = self.path_start as usize;
        &arena[start..start + self.path_len as usize]
    }

    pub(super) fn text_bytes<'a>(&self, arena: &'a [u8]) -> Option<&'a [u8]> {
        if self.text_start >= TEXT_BINARY {
            return None;
        }
        let start = self.text_start as usize;
        arena.get(start..start + self.text_len as usize)
    }
}

pub(super) struct WalkMetadata {
    pub(super) path_arena: String,
    pub(super) files: Vec<IndexedFile>,
    pub(super) skipped_reparse_entries: usize,
    pub(super) excluded_skipped: usize,
    pub(super) lockfiles_skipped: usize,
    pub(super) skipped_large_file: bool,
    pub(super) has_dot_ignore: bool,
    pub(super) has_dotenv_example: bool,
    pub(super) nested_git_dirs: Vec<String>,
}

pub(super) struct CachedIndex {
    watcher: Mutex<DirWatcher>,
    pub(super) meta: WalkMetadata,
    pub(super) text_arena: Option<Vec<u8>>,
    pub(super) content_complete: bool,
    weight: usize,
}

impl CachedIndex {
    pub(super) fn is_fresh(&self) -> bool {
        self.watcher
            .lock()
            .is_ok_and(|mut watcher| watcher.poll_clean())
    }
}

pub(super) struct DirWatcher {
    handle: OwnedHandle,
    overlapped: Box<OVERLAPPED>,
    buffer: Box<[u32; WATCH_BUFFER_WORDS]>,
    armed: bool,
    dirty: bool,
}

unsafe impl Send for DirWatcher {}

impl DirWatcher {
    pub(super) fn start(path: &Path) -> Option<Self> {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let raw = unsafe {
            CreateFileW(
                wide.as_ptr(),
                FILE_LIST_DIRECTORY,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                null_mut(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
                null_mut(),
            )
        };
        if raw == INVALID_HANDLE_VALUE || raw.is_null() {
            return None;
        }
        let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut watcher = Self {
            handle,
            overlapped: Box::new(OVERLAPPED::default()),
            buffer: Box::new([0u32; WATCH_BUFFER_WORDS]),
            armed: false,
            dirty: false,
        };
        if !watcher.arm() {
            return None;
        }
        Some(watcher)
    }

    fn arm(&mut self) -> bool {
        *self.overlapped = OVERLAPPED::default();
        let mut returned = 0u32;
        let ok = unsafe {
            ReadDirectoryChangesW(
                self.handle.as_raw_handle(),
                self.buffer.as_mut_ptr().cast(),
                (self.buffer.len() * size_of::<u32>()) as u32,
                1,
                WATCH_FLAGS,
                &mut returned,
                self.overlapped.as_mut(),
                None,
            )
        };
        if ok == 0 {
            self.armed = false;
            self.dirty = true;
            return false;
        }
        self.armed = true;
        true
    }

    pub(super) fn poll_clean(&mut self) -> bool {
        if self.dirty || !self.armed {
            return false;
        }
        if self.overlapped.Internal == STATUS_PENDING as usize {
            return true;
        }
        let mut bytes = 0u32;
        let ok = unsafe {
            GetOverlappedResult(
                self.handle.as_raw_handle(),
                self.overlapped.as_ref(),
                &mut bytes,
                0,
            )
        };
        self.armed = false;
        if ok == 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_IO_INCOMPLETE as i32) {
                self.armed = true;
                return true;
            }
            self.dirty = true;
            return false;
        }
        self.dirty = true;
        false
    }
}

impl Drop for DirWatcher {
    fn drop(&mut self) {
        if self.armed {
            unsafe {
                CancelIoEx(self.handle.as_raw_handle(), self.overlapped.as_ref());
            }
            let mut bytes = 0u32;
            unsafe {
                GetOverlappedResult(
                    self.handle.as_raw_handle(),
                    self.overlapped.as_ref(),
                    &mut bytes,
                    1,
                );
            }
            self.armed = false;
        }
    }
}

static INDEX_BUDGET: LazyLock<usize> = LazyLock::new(|| {
    std::env::var("OPTIMAL_CACHE_MIB")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(64)
        .min(1024)
        * 1024
        * 1024
        * INDEX_CACHE_SHARE_PCT
        / 100
});

type IndexEntries = VecDeque<(IndexKey, Arc<CachedIndex>)>;

static INDEXES: LazyLock<Mutex<IndexEntries>> = LazyLock::new(|| Mutex::new(VecDeque::new()));

pub(super) fn get(key: &IndexKey) -> Option<Arc<CachedIndex>> {
    let mut entries = INDEXES.lock().ok()?;
    let pos = entries.iter().position(|(k, _)| k == key)?;
    let (_, entry) = entries.remove(pos)?;
    if entry.is_fresh() {
        entries.push_front((key.clone(), entry.clone()));
        optimal_core::perf::CACHE_HITS.add(1);
        Some(entry)
    } else {
        None
    }
}

pub(super) fn insert(
    key: IndexKey,
    watcher: DirWatcher,
    meta: WalkMetadata,
    text_arena: Option<Vec<u8>>,
    content_complete: bool,
) -> Option<Arc<CachedIndex>> {
    let mut watcher = watcher;
    if !watcher.poll_clean() {
        return None;
    }
    let weight = meta.path_arena.len()
        + meta.files.len() * size_of::<IndexedFile>()
        + text_arena.as_ref().map_or(0, Vec::len)
        + meta.nested_git_dirs.iter().map(String::len).sum::<usize>()
        + 4096;
    let capacity = *INDEX_BUDGET;
    if weight > capacity || capacity == 0 {
        return None;
    }
    let entry = Arc::new(CachedIndex {
        watcher: Mutex::new(watcher),
        meta,
        text_arena,
        content_complete,
        weight,
    });
    if let Ok(mut entries) = INDEXES.lock() {
        entries.retain(|(k, _)| k != &key);
        let mut used: usize = entries.iter().map(|(_, item)| item.weight).sum();
        while used + weight > capacity || entries.len() >= MAX_INDEXED_WORKSPACES {
            let Some((_, old)) = entries.pop_back() else {
                break;
            };
            used -= old.weight;
        }
        entries.push_front((key, entry.clone()));
    }
    Some(entry)
}

pub(super) fn invalidate_root(root_id: paths::Identity) {
    if let Ok(mut entries) = INDEXES.lock() {
        entries.retain(|(k, _)| k.root_id != root_id);
    }
}

#[derive(Clone)]
pub(in crate::windows) struct AgentsWatch {
    handle: Arc<Mutex<Option<(paths::Identity, DirWatcher)>>>,
}

impl AgentsWatch {
    pub(in crate::windows) fn new() -> Self {
        Self {
            handle: Arc::new(Mutex::new(None)),
        }
    }

    pub(in crate::windows) fn poll_clean(&self, root_id: paths::Identity) -> bool {
        let Ok(mut slot) = self.handle.lock() else {
            return false;
        };
        let Some((id, watcher)) = slot.as_mut() else {
            return false;
        };
        if *id != root_id {
            return false;
        }
        if watcher.poll_clean() {
            true
        } else {
            *slot = None;
            false
        }
    }

    pub(in crate::windows) fn start(&self, root_id: paths::Identity, root_path: &Path) {
        if let Some(watcher) = DirWatcher::start(root_path)
            && let Ok(mut slot) = self.handle.lock()
        {
            *slot = Some((root_id, watcher));
        }
    }
}

pub(super) struct FastWalkFile {
    pub(super) rel: String,
    pub(super) size: u64,
}

pub(super) struct FastWalkResult {
    pub(super) files: Vec<FastWalkFile>,
    pub(super) entries: usize,
    pub(super) skipped_reparse_entries: usize,
    pub(super) excluded_skipped: usize,
    pub(super) lockfiles_skipped: usize,
    pub(super) skipped_large_file: bool,
    pub(super) has_dot_ignore: bool,
    pub(super) has_dotenv_example: bool,
    pub(super) nested_git_dirs: Vec<String>,
    pub(super) entry_limit_hit: bool,
}

impl FastWalkResult {
    pub(super) fn into_metadata(self) -> WalkMetadata {
        let total_path_bytes: usize = self.files.iter().map(|f| f.rel.len()).sum();
        let mut path_arena = String::with_capacity(total_path_bytes);
        let mut files = Vec::with_capacity(self.files.len());
        for f in self.files {
            if let (Ok(start), Ok(len)) =
                (u32::try_from(path_arena.len()), u32::try_from(f.rel.len()))
            {
                path_arena.push_str(&f.rel);
                files.push(IndexedFile {
                    path_start: start,
                    path_len: len,
                    size: f.size,
                    text_start: TEXT_UNCACHED,
                    text_len: 0,
                });
            }
        }
        WalkMetadata {
            path_arena,
            files,
            skipped_reparse_entries: self.skipped_reparse_entries,
            excluded_skipped: self.excluded_skipped,
            lockfiles_skipped: self.lockfiles_skipped,
            skipped_large_file: self.skipped_large_file,
            has_dot_ignore: self.has_dot_ignore,
            has_dotenv_example: self.has_dotenv_example,
            nested_git_dirs: self.nested_git_dirs,
        }
    }
}

pub(super) fn fast_walk_prescan(
    workspace: &WorkspaceInner,
    path: &Relative,
    root_dir: &paths::Directory,
    options: SearchOptions,
    max_entries: usize,
    check: &impl Fn() -> Result<()>,
) -> Result<FastWalkResult> {
    let mut rules = IgnoreRules::new(workspace);
    if !options.include_excluded {
        rules.load_and_seed_ancestors(path)?;
    }
    let mut result = FastWalkResult {
        files: Vec::new(),
        entries: 0,
        skipped_reparse_entries: 0,
        excluded_skipped: 0,
        lockfiles_skipped: 0,
        skipped_large_file: false,
        has_dot_ignore: false,
        has_dotenv_example: false,
        nested_git_dirs: Vec::new(),
        entry_limit_hit: false,
    };
    let prefix = if path.text() == "." {
        String::new()
    } else {
        path.text().to_owned()
    };
    let mut probe_wide = Vec::<u16>::with_capacity(512);
    let mut pattern_wide = Vec::<u16>::with_capacity(512);
    walk_dir_fast(
        workspace,
        &root_dir.path,
        &prefix,
        options,
        max_entries,
        &mut rules,
        &mut result,
        &mut probe_wide,
        &mut pattern_wide,
        check,
    )?;
    result.files.sort_unstable_by(|a, b| a.rel.cmp(&b.rel));
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
fn walk_dir_fast(
    workspace: &WorkspaceInner,
    fs_dir: &Path,
    rel_prefix: &str,
    options: SearchOptions,
    max_entries: usize,
    rules: &mut IgnoreRules<'_>,
    out: &mut FastWalkResult,
    probe_wide: &mut Vec<u16>,
    pattern_wide: &mut Vec<u16>,
    check: &impl Fn() -> Result<()>,
) -> Result<bool> {
    use windows_sys::Win32::Storage::FileSystem::{
        FIND_FIRST_EX_LARGE_FETCH, FindClose, FindExInfoBasic, FindExSearchNameMatch,
        FindFirstFileExW, FindNextFileW, GetFileAttributesW, WIN32_FIND_DATAW,
    };

    struct FindGuard(windows_sys::Win32::Foundation::HANDLE);
    impl Drop for FindGuard {
        fn drop(&mut self) {
            unsafe {
                FindClose(self.0);
            }
        }
    }

    pattern_wide.clear();
    pattern_wide.extend(fs_dir.as_os_str().encode_wide());
    if !pattern_wide.ends_with(&[b'\\' as u16]) {
        pattern_wide.push(b'\\' as u16);
    }
    let dir_wide_len = pattern_wide.len();
    pattern_wide.push(b'*' as u16);
    pattern_wide.push(0);

    let mut data = WIN32_FIND_DATAW::default();
    let handle = unsafe {
        FindFirstFileExW(
            pattern_wide.as_ptr(),
            FindExInfoBasic,
            (&raw mut data).cast(),
            FindExSearchNameMatch,
            null_mut(),
            FIND_FIRST_EX_LARGE_FETCH,
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error().into());
    }
    let _guard = FindGuard(handle);

    struct Subdir {
        rel: String,
        fs_path: std::path::PathBuf,
    }
    struct FileItem {
        rel: String,
        size: u64,
        has_dotenv_example: bool,
    }

    let mut subdirs = Vec::new();
    let mut files = Vec::new();
    let mut has_gitignore = false;
    let mut has_ignore = false;
    let mut child_buf = String::with_capacity(rel_prefix.len() + 64);

    loop {
        check()?;
        let name_len = data
            .cFileName
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(data.cFileName.len());
        let name_wide = &data.cFileName[..name_len];
        let is_dot = name_wide == [b'.' as u16] || name_wide == [b'.' as u16, b'.' as u16];
        if !is_dot {
            let name_os = OsString::from_wide(name_wide);
            let name_str = name_os
                .to_str()
                .filter(|name| paths::safe_component(name))
                .ok_or_else(|| {
                    Error::scope(None, "directory entry name is outside allowed scope")
                })?;
            let allowed = !super::super::checkpoints::is_internal_component(name_str)
                && !optimal_core::tools::protected_dotenv(name_str);
            if allowed {
                let attrs = data.dwFileAttributes;
                let is_reparse = attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0;
                let is_dir = attrs & FILE_ATTRIBUTE_DIRECTORY != 0;
                if is_reparse {
                    out.skipped_reparse_entries += 1;
                    out.entries += 1;
                    if out.entries > max_entries {
                        out.entry_limit_hit = true;
                        return Ok(false);
                    }
                } else if is_dir {
                    let omitted = if options.include_excluded {
                        false
                    } else if build_directory(name_str) {
                        true
                    } else {
                        probe_wide.clear();
                        probe_wide.extend_from_slice(&pattern_wide[..dir_wide_len]);
                        probe_wide.extend_from_slice(name_wide);
                        probe_wide.extend_from_slice(&[
                            b'\\' as u16,
                            b'.' as u16,
                            b'g' as u16,
                            b'i' as u16,
                            b't' as u16,
                            0,
                        ]);
                        let attr = unsafe { GetFileAttributesW(probe_wide.as_ptr()) };
                        attr != u32::MAX
                    };
                    child_buf.clear();
                    if !rel_prefix.is_empty() {
                        child_buf.push_str(rel_prefix);
                        child_buf.push('/');
                    }
                    child_buf.push_str(name_str);
                    if omitted {
                        out.excluded_skipped += 1;
                        if !build_directory(name_str) {
                            out.nested_git_dirs.push(child_buf.clone());
                        }
                    } else {
                        subdirs.push(Subdir {
                            rel: child_buf.clone(),
                            fs_path: fs_dir.join(name_os),
                        });
                    }
                } else {
                    if name_str.eq_ignore_ascii_case(".gitignore") {
                        has_gitignore = true;
                    } else if name_str.eq_ignore_ascii_case(".ignore") {
                        has_ignore = true;
                        out.has_dot_ignore = true;
                    }
                    child_buf.clear();
                    if !rel_prefix.is_empty() {
                        child_buf.push_str(rel_prefix);
                        child_buf.push('/');
                    }
                    child_buf.push_str(name_str);
                    let size = (u64::from(data.nFileSizeHigh) << 32) | u64::from(data.nFileSizeLow);
                    files.push(FileItem {
                        rel: child_buf.clone(),
                        size,
                        has_dotenv_example: name_str.eq_ignore_ascii_case(".env.example"),
                    });
                }
            }
        }
        if unsafe { FindNextFileW(handle, (&raw mut data).cast()) } == 0 {
            break;
        }
    }
    drop(_guard);

    if !options.include_excluded {
        let dir_rel = if rel_prefix.is_empty() {
            Relative::parse(".")?
        } else {
            Relative::parse(rel_prefix)?
        };
        let presence = super::DirIgnorePresence {
            gitignore: has_gitignore,
            ignore: has_ignore,
        };
        if has_gitignore || has_ignore {
            let dir_guard = workspace.root.directory(&dir_rel)?;
            rules.enter_directory(&dir_rel, &Arc::new(dir_guard), presence)?;
        } else {
            rules.enter_empty_directory(rel_prefix);
        }
    }

    let mut keep_going = true;
    for file in files {
        if !options.include_excluded && rules.is_path_ignored(&file.rel, false) {
            out.excluded_skipped += 1;
            continue;
        }
        out.entries += 1;
        if out.entries > max_entries {
            out.entry_limit_hit = true;
            keep_going = false;
            break;
        }
        if !options.include_lockfiles && !options.include_excluded && is_lockfile_str(&file.rel) {
            out.lockfiles_skipped += 1;
            continue;
        }
        if file.size > MAX_COPY_FILE {
            out.skipped_large_file = true;
            continue;
        }
        if file.has_dotenv_example {
            out.has_dotenv_example = true;
        }
        out.files.push(FastWalkFile {
            rel: file.rel,
            size: file.size,
        });
    }

    if keep_going {
        for sub in subdirs {
            if !options.include_excluded && rules.is_path_ignored(&sub.rel, true) {
                out.excluded_skipped += 1;
                continue;
            }
            out.entries += 1;
            if out.entries > max_entries {
                out.entry_limit_hit = true;
                keep_going = false;
                break;
            }
            if !walk_dir_fast(
                workspace,
                &sub.fs_path,
                &sub.rel,
                options,
                max_entries,
                rules,
                out,
                probe_wide,
                pattern_wide,
                check,
            )? {
                keep_going = false;
                break;
            }
        }
    }

    if !options.include_excluded {
        rules.leave_directory();
    }
    Ok(keep_going)
}

pub(super) fn is_lockfile_str(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    matches!(
        name,
        "Cargo.lock" | "package-lock.json" | "pnpm-lock.yaml" | "yarn.lock" | "bun.lockb"
    )
}

pub(super) fn open_verified_cached_parent(
    root: &paths::Root,
    parents: &mut HashMap<String, Arc<paths::Directory>>,
    rel: &Relative,
) -> Result<(std::fs::File, u64)> {
    let text = rel.text();
    let (parent_key, name) = text.rsplit_once('/').unwrap_or((".", text));
    let dir = if let Some(cached) = parents.get(parent_key) {
        cached.clone()
    } else {
        let parent_rel = Relative::parse(parent_key)?;
        let opened = Arc::new(root.directory(&parent_rel)?);
        if parents.len() < 128 {
            parents.insert(parent_key.to_owned(), opened.clone());
        }
        opened
    };
    dir.open_child_file(root, OsStr::new(name), true)
}

#[allow(dead_code)]
pub(super) fn evict_root(root_id: paths::Identity) {
    invalidate_root(root_id);
}
