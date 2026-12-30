use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

const LOCK_FILE: &str = "engine.lock";

pub(super) enum ProfileLease {
    Persistent { path: PathBuf, lock: File },
    Temporary(tempfile::TempDir),
}

impl Drop for ProfileLease {
    fn drop(&mut self) {
        if let Self::Persistent { lock, .. } = self {
            let _ = lock.unlock();
        }
    }
}

impl ProfileLease {
    pub(super) fn path(&self) -> &Path {
        match self {
            Self::Persistent { path, .. } => path,
            Self::Temporary(temp) => temp.path(),
        }
    }

    #[cfg(test)]
    pub(super) fn is_persistent(&self) -> bool {
        matches!(self, Self::Persistent { .. })
    }
}

pub(super) fn open_profile(preferred: Option<&Path>) -> io::Result<ProfileLease> {
    if let Some(dir) = preferred
        && let Some(lock) = try_acquire_lock(dir)?
    {
        return Ok(ProfileLease::Persistent {
            path: dir.to_path_buf(),
            lock,
        });
    }
    let temp = tempfile::Builder::new()
        .prefix("optimal-browser-")
        .tempdir()?;
    Ok(ProfileLease::Temporary(temp))
}

pub fn clear_profile_data(dir: &Path) -> io::Result<()> {
    let meta = match fs::symlink_metadata(dir) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "browser profile path must be a real directory",
        ));
    }
    let lock_path = dir.join(LOCK_FILE);
    let guard = match fs::symlink_metadata(&lock_path) {
        Ok(_) => {
            let file = File::options().read(true).write(true).open(&lock_path)?;
            file.try_lock().map_err(|_| {
                io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "browser profile is currently in use",
                )
            })?;
            Some(file)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    let result = (|| {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if path == lock_path {
                continue;
            }
            let kind = entry.file_type()?;
            if kind.is_dir() {
                fs::remove_dir_all(&path)?;
            } else {
                fs::remove_file(&path)?;
            }
        }
        Ok(())
    })();
    if let Some(file) = guard {
        let _ = file.unlock();
    }
    result
}

fn try_acquire_lock(dir: &Path) -> io::Result<Option<File>> {
    fs::create_dir_all(dir)?;
    let meta = fs::symlink_metadata(dir)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Ok(None);
    }
    let file = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join(LOCK_FILE))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(error)) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn none_profile_uses_temporary_directory() {
        let lease = open_profile(None).unwrap();
        assert!(!lease.is_persistent());
        assert!(lease.path().is_dir());
    }

    #[test]
    fn persistent_profile_locks_and_falls_back_when_contended() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("browser-profile");
        let first = open_profile(Some(&dir)).unwrap();
        assert!(first.is_persistent());
        assert_eq!(first.path(), dir);
        let marker = dir.join("Cookies");
        fs::write(&marker, b"session").unwrap();

        let second = open_profile(Some(&dir)).unwrap();
        assert!(!second.is_persistent());
        assert_ne!(second.path(), dir);

        let err = clear_profile_data(&dir).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
        assert!(marker.exists());

        drop(first);
        clear_profile_data(&dir).unwrap();
        assert!(!marker.exists());
        assert!(dir.is_dir());
    }

    #[test]
    fn clear_missing_profile_succeeds() {
        let root = tempfile::tempdir().unwrap();
        clear_profile_data(&root.path().join("missing")).unwrap();
    }
}
