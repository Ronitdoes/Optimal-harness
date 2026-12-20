use super::{Error, Result};
use optimal_core::tools::protected_dotenv;
use rustix::fs::{self, AtFlags, FileType, Mode, OFlags};
use sha2::{Digest, Sha256};
use std::{
    fs::{File, Metadata},
    io::Read,
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::{Component, Path},
    sync::Arc,
};

pub(super) const MAX_FILE: usize = 1024 * 1024;
pub(super) const MAX_ENTRIES: usize = 32768;

#[derive(Clone)]
pub(super) struct Root {
    pub(super) directory: Arc<File>,
    path: Arc<std::path::PathBuf>,
    pub(super) device: u64,
    pub(super) inode: u64,
    mount: u64,
}

fn flags(directory: bool) -> OFlags {
    let mut flags =
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY;
    if directory {
        flags |= OFlags::DIRECTORY;
    }
    flags
}

#[cfg(target_os = "linux")]
fn mount(file: &File) -> Result<u64> {
    use fs::StatxFlags;
    let info = fs::statx(file, "", AtFlags::EMPTY_PATH, StatxFlags::MNT_ID)?;
    if info.stx_mask & StatxFlags::MNT_ID.bits() == 0 || fs::fstatfs(file)?.f_type != 0xef53 {
        return Err(Error::Unsupported);
    }
    Ok(info.stx_mnt_id)
}

#[cfg(target_os = "macos")]
fn mount(file: &File) -> Result<u64> {
    let mut info = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: the descriptor is borrowed and fstatfs initializes the struct on success.
    if unsafe { libc::fstatfs(file.as_raw_fd(), info.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let info = unsafe { info.assume_init() };
    if !info
        .f_fstypename
        .iter()
        .map(|&c| c as u8)
        .take(5)
        .eq(*b"apfs\0")
        || info.f_flags & libc::MNT_LOCAL as u32 == 0
    {
        return Err(Error::Unsupported);
    }
    Ok(file.metadata()?.dev())
}

// Check the spelling returned for the opened object, including on case-folding volumes.
// A normalized alias must never bypass protected-name checks.
fn exact_name(file: &File, name: &str) -> Result<()> {
    #[cfg(target_os = "linux")]
    let path = std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))?;
    #[cfg(target_os = "macos")]
    let path = {
        use std::os::unix::ffi::OsStrExt;
        let mut buf = [0u8; libc::PATH_MAX as usize];
        // SAFETY: F_GETPATH takes a writable PATH_MAX buffer and does not retain it.
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, buf.as_mut_ptr()) } < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let end = buf.iter().position(|&b| b == 0).ok_or(Error::Denied)?;
        Path::new(std::ffi::OsStr::from_bytes(&buf[..end])).to_owned()
    };
    if path.file_name().and_then(|s| s.to_str()) != Some(name) {
        return Err(Error::Denied);
    }
    Ok(())
}

pub(super) fn safe_name(name: &str) -> bool {
    !matches!(name, "" | "." | "..")
        && !name.contains(['/', '\\'])
        && !name.chars().any(char::is_control)
        && !name.eq_ignore_ascii_case(".git")
        && ![".optimal-stage-", ".optimal-recovery-"]
            .iter()
            .any(|prefix| {
                name.get(..prefix.len())
                    .is_some_and(|s| s.eq_ignore_ascii_case(prefix))
            })
}

pub(super) fn external(path: &str) -> bool {
    path.starts_with('/') || path.starts_with("../") || path == ".."
}

pub(super) fn visible_target(path: &str) -> bool {
    let mut rest = path.strip_prefix('/').unwrap_or(path);
    while let Some(tail) = rest.strip_prefix("../") {
        rest = tail;
    }
    visible(rest)
}

pub(super) fn visible(path: &str) -> bool {
    path.split('/')
        .all(|name| safe_name(name) && !protected_dotenv(name))
}

impl Root {
    // The runtime canonicalizes a newly selected directory once. Reopening a stored
    // path walks from / without following replacement links in any component.
    pub(super) fn pin(path: &Path) -> Result<Self> {
        if !path.is_absolute() {
            return Err(Error::Denied);
        }
        let mut directory = File::from(fs::open("/", flags(true), Mode::empty())?);
        for component in path.components().skip(1) {
            let Component::Normal(name) = component else {
                return Err(Error::Denied);
            };
            directory = fs::openat(&directory, name, flags(true), Mode::empty())?.into();
        }
        let meta = directory.metadata()?;
        Ok(Self {
            path: Arc::new(path.to_owned()),
            mount: mount(&directory)?,
            device: meta.dev(),
            inode: meta.ino(),
            directory: Arc::new(directory),
        })
    }

    pub(super) fn verify(&self) -> Result<()> {
        let live = Self::pin(&self.path)?;
        if (live.device, live.inode, live.mount) != (self.device, self.inode, self.mount) {
            return Err(Error::Changed);
        }
        Ok(())
    }

    // Resolve leading parent components before opening anything. Never normalize
    // through an untrusted link or let a caller walk out of a pinned directory.
    pub(super) fn target(&self, path: &str) -> Result<(Self, String)> {
        if !external(path) {
            return Ok((self.clone(), path.to_owned()));
        }
        self.verify()?;
        let mut absolute = self.path.as_ref().clone();
        let mut leading = true;
        for component in Path::new(path).components() {
            match component {
                Component::RootDir => absolute = "/".into(),
                Component::ParentDir if leading => {
                    if !absolute.pop() {
                        return Err(Error::Denied);
                    }
                }
                Component::Normal(part) => {
                    leading = false;
                    let name = part.to_str().ok_or(Error::Denied)?;
                    if !safe_name(name) {
                        return Err(Error::Denied);
                    }
                    absolute.push(part);
                }
                _ => return Err(Error::Denied),
            }
        }
        if let Ok(local) = absolute.strip_prefix(&*self.path) {
            let relative = local.to_str().ok_or(Error::Denied)?;
            return Ok((
                self.clone(),
                if relative.is_empty() { "." } else { relative }.to_owned(),
            ));
        }
        let Some(parent) = absolute.parent() else {
            return Ok((Self::pin(&absolute)?, ".".to_owned()));
        };
        let name = absolute
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or(Error::Denied)?;
        if !parent.components().all(|c| match c {
            Component::Normal(n) => n.to_str().is_some_and(visible),
            Component::RootDir => true,
            _ => false,
        }) {
            return Err(Error::Denied);
        }
        if parent.parent().is_none()
            && visible(name)
            && let Ok(directory) = Self::pin(&absolute)
        {
            return Ok((directory, ".".to_owned()));
        }
        Ok((Self::pin(parent)?, name.to_owned()))
    }

    // Repository metadata and working files must come from the same pinned tree.
    pub(super) fn directory_root(&self, path: &str) -> Result<Self> {
        let (base, local) = self.target(path)?;
        if local == "." {
            return Ok(base);
        }
        let directory = base.open(&local, true, false)?;
        let meta = directory.metadata()?;
        Ok(Self {
            path: Arc::new(base.path.join(local)),
            mount: mount(&directory)?,
            device: meta.dev(),
            inode: meta.ino(),
            directory: Arc::new(directory),
        })
    }

    pub(super) fn display_path(&self, path: &str) -> Result<String> {
        let (base, local) = self.target(path)?;
        if base.path == self.path {
            return Ok(local);
        }
        base.path
            .join(local)
            .into_os_string()
            .into_string()
            .map_err(|_| Error::Denied)
    }

    pub(super) fn open(&self, path: &str, directory: bool, git: bool) -> Result<File> {
        if !git && external(path) {
            let (base, local) = self.target(path)?;
            return base.open(&local, directory, false);
        }
        if path == "." && directory {
            return Ok(self.directory.try_clone()?);
        }
        if path.len() > 4096 || path.split('/').count() > 64 {
            return Err(Error::Limit);
        }
        let mut file = self.directory.try_clone()?;
        let mut parts = path.split('/').enumerate().peekable();
        while let Some((index, name)) = parts.next() {
            let dir = parts.peek().is_some() || directory;
            let metadata_root = git && index == 0 && name == ".git" && dir;
            if (!metadata_root && !safe_name(name)) || ((git || dir) && protected_dotenv(name)) {
                return Err(Error::Denied);
            }
            // Check before opening so ordinary scans don't open devices or FIFOs.
            let before = fs::statat(&file, name, AtFlags::SYMLINK_NOFOLLOW)?;
            let kind = FileType::from_raw_mode(before.st_mode);
            if (dir && kind != FileType::Directory)
                || (!dir && (kind != FileType::RegularFile || before.st_nlink != 1))
            {
                return Err(Error::Denied);
            }
            file = fs::openat(&file, name, flags(dir), Mode::empty())?.into();
            let meta = file.metadata()?;
            if meta.dev() != self.device
                || meta.ino() != before.st_ino as u64
                || (!dir && (!meta.is_file() || meta.nlink() != 1))
                || mount(&file)? != self.mount
            {
                return Err(Error::Denied);
            }
            exact_name(&file, name)?;
        }
        Ok(file)
    }

    pub(super) fn read(&self, path: &str, git: bool, limit: usize) -> Result<(Vec<u8>, Metadata)> {
        let file = self.open(path, false, git)?;
        let before = file.metadata()?;
        if before.len() > limit as u64 {
            return Err(Error::Limit);
        }
        let mut bytes = Vec::new();
        (&file).take(limit as u64 + 1).read_to_end(&mut bytes)?;
        let after = file.metadata()?;
        if bytes.len() as u64 != before.len()
            || after.nlink() != 1
            || before.ctime() != after.ctime()
            || before.ctime_nsec() != after.ctime_nsec()
            || before.len() != after.len()
        {
            return Err(Error::Changed);
        }
        Ok((bytes, after))
    }
}

pub(super) fn revision(meta: &Metadata, bytes: &[u8]) -> String {
    let mut hash = Sha256::new();
    hash.update(meta.dev().to_be_bytes());
    hash.update(meta.ino().to_be_bytes());
    hash.update(meta.ctime().to_be_bytes());
    hash.update(meta.ctime_nsec().to_be_bytes());
    hash.update(bytes);
    format!("{:x}", hash.finalize())
}

pub(super) fn names(directory: &File, remaining: &mut usize) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::Dir::read_from(directory)? {
        let entry = entry?;
        let name = entry.file_name().to_str().map_err(|_| Error::Denied)?;
        if matches!(name, "." | "..") {
            continue;
        }
        *remaining = remaining.checked_sub(1).ok_or(Error::Limit)?;
        names.push(name.to_owned());
    }
    names.sort_unstable();
    Ok(names)
}
