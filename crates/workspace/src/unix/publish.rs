use super::{Error, MAX_FILE, Result, Root, fs, page, revision};
use rustix::fs::{self as sys, FlockOperation, Mode, OFlags, RenameFlags};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs::{File, Metadata},
    io::{self, Read, Write},
    os::unix::fs::MetadataExt,
};
use tokio_util::sync::CancellationToken;

pub(super) fn hash(bytes: &[u8]) -> String {
    optimal_core::hex_lower(Sha256::digest(bytes).as_slice())
}

fn lock(file: &File, operation: FlockOperation) -> Result<()> {
    sys::flock(file, operation).map_err(|_| Error::Busy)
}

pub(super) fn lease(root: &Root) -> Result<File> {
    directory_lock(root, FlockOperation::NonBlockingLockExclusive)
}

pub(super) fn file_lease(root: &Root) -> Result<File> {
    directory_lock(root, FlockOperation::NonBlockingLockShared)
}

pub(super) fn wait<T>(cancel: &CancellationToken, acquire: impl FnMut() -> Result<T>) -> Result<T> {
    crate::contention::wait(
        cancel,
        Error::Cancelled,
        |err| matches!(err, Error::Busy),
        acquire,
    )
}

fn directory_lock(root: &Root, operation: FlockOperation) -> Result<File> {
    root.verify()?;
    let file = File::from(sys::openat(
        &*root.directory,
        ".",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    lock(&file, operation)?;
    Ok(file)
}

fn checked_mode(file: &File, meta: &Metadata) -> Result<u32> {
    let mode = meta.mode() & 0o7777;
    if meta.uid() != rustix::process::geteuid().as_raw()
        || mode & 0o7000 != 0
        || mode & 0o600 != 0o600
        || sys::flistxattr_query(file)? != 0
    {
        return Err(Error::Metadata);
    }
    Ok(mode)
}

#[derive(Clone)]
pub(super) struct Snapshot {
    pub text: String,
    pub revision: String,
    pub inode: u64,
    pub mode: u32,
    gid: u32,
}

pub(super) struct RawSnapshot {
    pub bytes: Vec<u8>,
    pub revision: String,
    pub inode: u64,
    pub mode: u32,
    gid: u32,
}

impl RawSnapshot {
    pub(super) fn load(root: &Root, path: &str) -> Result<Option<Self>> {
        if !fs::visible(path) {
            return Err(Error::Denied);
        }
        let file = match root.open(path, false, false) {
            Ok(file) => file,
            Err(Error::Io(err)) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err),
        };
        let meta = file.metadata()?;
        let mode = checked_mode(&file, &meta)?;
        let (bytes, current) = root.read(path, false, MAX_FILE)?;
        if current.ino() != meta.ino() || current.mode() != meta.mode() {
            return Err(Error::Changed);
        }
        Ok(Some(Self {
            revision: revision(&current, &bytes),
            bytes,
            inode: meta.ino(),
            mode,
            gid: meta.gid(),
        }))
    }
}

impl Snapshot {
    pub(super) fn load(root: &Root, path: &str) -> Result<Option<Self>> {
        let Some(raw) = RawSnapshot::load(root, path)? else {
            return Ok(None);
        };
        Ok(Some(Self {
            revision: raw.revision,
            text: page::text(raw.bytes)?,
            inode: raw.inode,
            mode: raw.mode,
            gid: raw.gid,
        }))
    }
}

fn create(dir: &File, name: &str, bytes: &[u8], mode: u32) -> Result<File> {
    let mut file = File::from(sys::openat(
        dir,
        name,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::from_raw_mode(0o600),
    )?);
    file.write_all(bytes)?;
    sys::fchmod(&file, Mode::from_raw_mode(mode as _))?;
    file.sync_all()?;
    Ok(file)
}

fn move_new(from: &File, source: &str, to: &File, target: &str) -> Result<()> {
    sys::renameat_with(from, source, to, target, RenameFlags::NOREPLACE).map_err(|err| {
        if err == rustix::io::Errno::EXIST {
            Error::Exists
        } else {
            err.into()
        }
    })
}

fn same_dir(a: &File, b: &File) -> Result<()> {
    let (a, b) = (a.metadata()?, b.metadata()?);
    if (a.dev(), a.ino()) != (b.dev(), b.ino()) {
        return Err(Error::Changed);
    }
    Ok(())
}

fn check_moved(dir: &File, before: &Snapshot) -> Result<()> {
    let file = File::from(sys::openat(
        dir,
        "original",
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
    )?);
    let meta = file.metadata()?;
    if !meta.is_file()
        || meta.ino() != before.inode
        || meta.nlink() != 1
        || checked_mode(&file, &meta)? != before.mode
    {
        return Err(Error::Changed);
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE as u64 + 1).read_to_end(&mut bytes)?;
    if bytes != before.text.as_bytes() {
        return Err(Error::Changed);
    }
    Ok(())
}

pub(super) struct Update<'a> {
    pub path: &'a str,
    pub before: Option<&'a Snapshot>,
    pub after: Option<&'a str>,
    pub mode: u32,
}

pub(super) struct Published {
    pub current: Option<Snapshot>,
    pub recovery: String,
}

impl Update<'_> {
    pub(super) fn publish(&self, root: &Root, token: &CancellationToken) -> Result<Published> {
        self.install(root, token, || {})
    }

    pub(super) fn publish_raw(
        root: &Root,
        path: &str,
        before: Option<&RawSnapshot>,
        after: Option<&[u8]>,
        mode: u32,
        token: &CancellationToken,
    ) -> Result<Published> {
        if !fs::visible(path) || (before.is_none() && after.is_none()) {
            return Err(Error::Denied);
        }
        if after.is_some_and(|bytes| bytes.len() > MAX_FILE) {
            return Err(Error::Invalid);
        }
        if mode & !0o777 != 0 || mode & 0o600 != 0o600 {
            return Err(Error::Metadata);
        }
        if token.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let (parent, name) = path.rsplit_once('/').unwrap_or((".", path));
        let dir = root.open(parent, true, false)?;
        let _guard = if let Some(old) = before {
            let file = root.open(path, false, false)?;
            wait(token, || {
                lock(&file, FlockOperation::NonBlockingLockExclusive)
            })?;
            if file.metadata()?.ino() != old.inode {
                return Err(Error::Stale);
            }
            Some(file)
        } else {
            None
        };
        let verify = || -> Result<()> {
            root.verify()?;
            same_dir(&dir, &root.open(parent, true, false)?)
        };
        let check = || -> Result<()> {
            verify()?;
            let live = RawSnapshot::load(root, path)?;
            if live.as_ref().map(|s| &s.revision) != before.map(|s| &s.revision) {
                return Err(if before.is_none() {
                    Error::Exists
                } else {
                    Error::Stale
                });
            }
            Ok(())
        };
        check()?;
        let base = &*root.directory;
        let pending = format!(".optimal-stage-{}", hash(path.as_bytes()));
        let mut nonce = [0u8; 16];
        getrandom::fill(&mut nonce).map_err(|_| Error::Busy)?;
        let id = u128::from_ne_bytes(nonce);
        let recovery = format!(".optimal-recovery-{id:032x}");
        let unresolved = || Error::Recovery(pending.clone());
        crate::contention::wait(
            token,
            Error::Cancelled,
            |err| matches!(err, Error::Recovery(_)),
            || match sys::mkdirat(base, pending.as_str(), Mode::from_raw_mode(0o700)) {
                Ok(()) => Ok(()),
                Err(rustix::io::Errno::EXIST) => Err(unresolved()),
                Err(err) => Err(err.into()),
            },
        )?;
        let stage = File::from(
            sys::openat(
                base,
                pending.as_str(),
                OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::RDONLY,
                Mode::empty(),
            )
            .map_err(|_| unresolved())?,
        );
        let archive = || -> Result<()> {
            move_new(base, &pending, base, &recovery).map_err(|_| unresolved())?;
            base.sync_all()
                .map_err(|_| Error::Recovery(recovery.clone()))
        };
        let prepare = || -> Result<Option<File>> {
            let meta = stage.metadata()?;
            if meta.uid() != rustix::process::geteuid().as_raw()
                || meta.mode() & 0o077 != 0
                || meta.dev() != root.device
            {
                return Err(Error::Denied);
            }
            create(&stage, ".gitignore", b"*\n", 0o600)?;
            let record = json!({"path":path, "before":before.map(|s| hash(&s.bytes)),
                "after":after.map(hash), "mode":before.map(|s| s.mode)});
            create(&stage, "record.json", record.to_string().as_bytes(), 0o600)?;
            if let Some(old) = before {
                create(&stage, "baseline", &old.bytes, 0o600)?;
            }
            let next = after
                .map(|bytes| create(&stage, "next", bytes, mode))
                .transpose()?;
            if let Some(file) = &next {
                let meta = file.metadata()?;
                if before.is_some_and(|old| old.gid != meta.gid())
                    || checked_mode(file, &meta)? != mode
                {
                    return Err(Error::Metadata);
                }
            }
            stage.sync_all()?;
            base.sync_all()?;
            check()?;
            if token.is_cancelled() {
                return Err(Error::Cancelled);
            }
            Ok(next)
        };
        let next = match prepare() {
            Ok(next) => next,
            Err(err) => {
                archive()?;
                return Err(err);
            }
        };
        if before.is_some()
            && let Err(err) = move_new(&dir, name, &stage, "original")
        {
            archive()?;
            return Err(err);
        }
        let commit = || -> Result<()> {
            verify()?;
            if let Some(old) = before {
                stage.sync_all()?;
                dir.sync_all()?;
                let file = File::from(sys::openat(
                    &stage,
                    "original",
                    OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
                    Mode::empty(),
                )?);
                let meta = file.metadata()?;
                if !meta.is_file()
                    || meta.ino() != old.inode
                    || meta.nlink() != 1
                    || checked_mode(&file, &meta)? != old.mode
                {
                    return Err(Error::Changed);
                }
                let mut bytes = Vec::new();
                file.take(MAX_FILE as u64 + 1).read_to_end(&mut bytes)?;
                if bytes != old.bytes {
                    return Err(Error::Changed);
                }
            }
            if let Some(next) = &next {
                let meta = sys::statat(&stage, "next", sys::AtFlags::SYMLINK_NOFOLLOW)?;
                if meta.st_ino as u64 != next.metadata()?.ino() || meta.st_nlink != 1 {
                    return Err(Error::Changed);
                }
                move_new(&stage, "next", &dir, name)?;
            }
            Ok(())
        };
        if let Err(err) = commit() {
            if before.is_some() {
                move_new(&stage, "original", &dir, name).map_err(|_| unresolved())?;
                dir.sync_all().map_err(|_| unresolved())?;
            }
            archive()?;
            return Err(err);
        }
        let finish = || -> Result<Option<Snapshot>> {
            dir.sync_all()?;
            verify()?;
            let live = RawSnapshot::load(root, path)?;
            if live.as_ref().map(|s| s.bytes.as_slice()) != after
                || live.as_ref().map(|s| s.inode)
                    != next
                        .as_ref()
                        .map(|f| f.metadata().map(|m| m.ino()))
                        .transpose()?
            {
                return Err(Error::Changed);
            }
            create(&stage, "committed", b"ok\n", 0o600)?;
            stage.sync_all()?;
            Ok(live.map(|raw| Snapshot {
                revision: raw.revision,
                text: String::from_utf8(raw.bytes).unwrap_or_default(),
                inode: raw.inode,
                mode: raw.mode,
                gid: raw.gid,
            }))
        };
        let current = finish().map_err(|_| unresolved())?;
        archive()?;
        Ok(Published { current, recovery })
    }

    pub(super) fn install(
        &self,
        root: &Root,
        token: &CancellationToken,
        after_move: impl FnOnce(),
    ) -> Result<Published> {
        let Self {
            path,
            before,
            after,
            mode,
        } = *self;
        if !fs::visible(path) || (before.is_none() && after.is_none()) {
            return Err(Error::Denied);
        }
        if after.is_some_and(|s| s.len() > MAX_FILE || s.contains('\0')) {
            return Err(Error::Invalid);
        }
        if mode & !0o777 != 0 || mode & 0o600 != 0o600 {
            return Err(Error::Metadata);
        }
        if token.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let (parent, name) = path.rsplit_once('/').unwrap_or((".", path));
        let dir = root.open(parent, true, false)?;
        let _guard = if let Some(old) = before {
            let file = root.open(path, false, false)?;
            wait(token, || {
                lock(&file, FlockOperation::NonBlockingLockExclusive)
            })?;
            if file.metadata()?.ino() != old.inode {
                return Err(Error::Stale);
            }
            Some(file)
        } else {
            None
        };
        let verify = || -> Result<()> {
            root.verify()?;
            same_dir(&dir, &root.open(parent, true, false)?)
        };
        let check = || -> Result<()> {
            verify()?;
            let live = Snapshot::load(root, path)?;
            if live.as_ref().map(|s| &s.revision) != before.map(|s| &s.revision) {
                return Err(if before.is_none() {
                    Error::Exists
                } else {
                    Error::Stale
                });
            }
            Ok(())
        };
        check()?;
        let base = &*root.directory;
        let pending = format!(".optimal-stage-{}", hash(path.as_bytes()));
        let mut nonce = [0u8; 16];
        getrandom::fill(&mut nonce).map_err(|_| Error::Busy)?;
        let id = u128::from_ne_bytes(nonce);
        let recovery = format!(".optimal-recovery-{id:032x}");
        let unresolved = || Error::Recovery(pending.clone());
        crate::contention::wait(
            token,
            Error::Cancelled,
            |err| matches!(err, Error::Recovery(_)),
            || match sys::mkdirat(base, pending.as_str(), Mode::from_raw_mode(0o700)) {
                Ok(()) => Ok(()),
                Err(rustix::io::Errno::EXIST) => Err(unresolved()),
                Err(err) => Err(err.into()),
            },
        )?;
        let stage = File::from(
            sys::openat(
                base,
                pending.as_str(),
                OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::RDONLY,
                Mode::empty(),
            )
            .map_err(|_| unresolved())?,
        );
        let archive = || -> Result<()> {
            move_new(base, &pending, base, &recovery).map_err(|_| unresolved())?;
            base.sync_all()
                .map_err(|_| Error::Recovery(recovery.clone()))
        };
        let prepare = || -> Result<Option<File>> {
            let meta = stage.metadata()?;
            if meta.uid() != rustix::process::geteuid().as_raw()
                || meta.mode() & 0o077 != 0
                || meta.dev() != root.device
            {
                return Err(Error::Denied);
            }
            create(&stage, ".gitignore", b"*\n", 0o600)?;
            let record = json!({"path":path, "before":before.map(|s| hash(s.text.as_bytes())),
                "after":after.map(|s| hash(s.as_bytes())), "mode":before.map(|s| s.mode)});
            create(&stage, "record.json", record.to_string().as_bytes(), 0o600)?;
            if let Some(old) = before {
                create(&stage, "baseline", old.text.as_bytes(), 0o600)?;
            }
            let next = after
                .map(|text| create(&stage, "next", text.as_bytes(), mode))
                .transpose()?;
            if let Some(file) = &next {
                let meta = file.metadata()?;
                if before.is_some_and(|old| old.gid != meta.gid())
                    || checked_mode(file, &meta)? != mode
                {
                    return Err(Error::Metadata);
                }
            }
            stage.sync_all()?;
            base.sync_all()?;
            check()?;
            if token.is_cancelled() {
                return Err(Error::Cancelled);
            }
            Ok(next)
        };
        let next = match prepare() {
            Ok(next) => next,
            Err(err) => {
                archive()?;
                return Err(err);
            }
        };
        if before.is_some()
            && let Err(err) = move_new(&dir, name, &stage, "original")
        {
            archive()?;
            return Err(err);
        }
        after_move();
        let commit = || -> Result<()> {
            verify()?;
            if let Some(old) = before {
                stage.sync_all()?;
                dir.sync_all()?;
                check_moved(&stage, old)?;
            }
            if let Some(next) = &next {
                let meta = sys::statat(&stage, "next", sys::AtFlags::SYMLINK_NOFOLLOW)?;
                if meta.st_ino as u64 != next.metadata()?.ino() || meta.st_nlink != 1 {
                    return Err(Error::Changed);
                }
                move_new(&stage, "next", &dir, name)?;
            }
            Ok(())
        };
        if let Err(err) = commit() {
            if before.is_some() {
                move_new(&stage, "original", &dir, name).map_err(|_| unresolved())?;
                dir.sync_all().map_err(|_| unresolved())?;
            }
            archive()?;
            return Err(err);
        }
        let finish = || -> Result<Option<Snapshot>> {
            dir.sync_all()?;
            verify()?;
            let live = Snapshot::load(root, path)?;
            if live.as_ref().map(|s| s.text.as_str()) != after
                || live.as_ref().map(|s| s.inode)
                    != next
                        .as_ref()
                        .map(|f| f.metadata().map(|m| m.ino()))
                        .transpose()?
            {
                return Err(Error::Changed);
            }
            create(&stage, "committed", b"ok\n", 0o600)?;
            stage.sync_all()?;
            Ok(live)
        };
        let current = finish().map_err(|_| unresolved())?;
        archive()?;
        Ok(Published { current, recovery })
    }
}
