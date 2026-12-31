use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

const LOCK_FILE: &str = "engine.lock";
const COOKIE_KEY_FILE: &str = "optimal-cookie-key";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CookieKey {
    Keychain,
    Mock,
}

impl CookieKey {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Keychain => "keychain",
            Self::Mock => "mock",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "keychain" => Some(Self::Keychain),
            "mock" => Some(Self::Mock),
            _ => None,
        }
    }
}

pub struct Profile {
    pub root: PathBuf,
    pub cache: PathBuf,
    pub persistent: bool,
    lock: Option<File>,
}

impl Profile {
    pub fn open(preferred: Option<&Path>, allow_persistent: bool, key: Option<CookieKey>) -> Self {
        if allow_persistent
            && let Some(dir) = preferred
            && let Some(lock) = try_acquire_lock(dir)
            && cookie_key_compatible(dir, key)
        {
            return Self {
                cache: dir.join("Default"),
                root: dir.to_path_buf(),
                persistent: true,
                lock: Some(lock),
            };
        }
        let base = preferred
            .and_then(|dir| dir.parent())
            .map(|parent| parent.join("browser-profile-throwaway"))
            .unwrap_or_else(|| std::env::temp_dir().join("optimal-browser-throwaway"));
        let root = base.join(format!("pid-{}", std::process::id()));
        let _ = fs::create_dir_all(&root);
        let lock = try_acquire_lock(&root);
        Self {
            cache: root.join("Default"),
            root,
            persistent: false,
            lock,
        }
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        if let Some(lock) = self.lock.take() {
            let _ = lock.unlock();
        }
        if !self.persistent {
            let _ = fs::remove_dir_all(&self.root);
        }
    }
}

fn try_acquire_lock(dir: &Path) -> Option<File> {
    fs::create_dir_all(dir).ok()?;
    let meta = fs::symlink_metadata(dir).ok()?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return None;
    }
    let file = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join(LOCK_FILE))
        .ok()?;
    file.try_lock().ok()?;
    Some(file)
}

fn cookie_key_compatible(dir: &Path, requested: Option<CookieKey>) -> bool {
    let Some(requested) = requested else {
        return true;
    };
    let marker = dir.join(COOKIE_KEY_FILE);
    match fs::read_to_string(&marker)
        .ok()
        .and_then(|raw| CookieKey::parse(raw.trim()))
    {
        Some(existing) => existing == requested,
        None => {
            if requested == CookieKey::Mock && has_cookie_db(dir) {
                return false;
            }
            fs::write(&marker, requested.as_str()).is_ok()
        }
    }
}

fn has_cookie_db(dir: &Path) -> bool {
    [
        dir.join("Default/Cookies"),
        dir.join("Default/Network/Cookies"),
    ]
    .into_iter()
    .any(|path| path.is_file())
}

pub fn remove_dir_if_unlocked(dir: &Path) -> io::Result<()> {
    let lock = try_acquire_lock(dir).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::WouldBlock,
            "browser profile is currently in use",
        )
    })?;
    let result = fs::remove_dir_all(dir);
    let _ = lock.unlock();
    drop(lock);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "optimal-engine-profile-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn opens_persistent_profile_and_falls_back_when_locked() {
        let dir = scratch_dir("lock");
        let first = Profile::open(Some(&dir), true, None);
        assert!(first.persistent);
        assert_eq!(first.root, dir);

        let second = Profile::open(Some(&dir), true, None);
        assert!(!second.persistent);
        assert_ne!(second.root, dir);
        let throwaway_path = second.root.clone();
        drop(second);
        assert!(!throwaway_path.exists());

        drop(first);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn refuses_mock_key_on_existing_keychain_profile() {
        let dir = scratch_dir("key");
        let first = Profile::open(Some(&dir), true, Some(CookieKey::Keychain));
        assert!(first.persistent);
        drop(first);

        let mismatch = Profile::open(Some(&dir), true, Some(CookieKey::Mock));
        assert!(!mismatch.persistent);
        drop(mismatch);

        let matching = Profile::open(Some(&dir), true, Some(CookieKey::Keychain));
        assert!(matching.persistent);
        drop(matching);
        let _ = fs::remove_dir_all(&dir);
    }
}
