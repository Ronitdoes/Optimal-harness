//! Bounded local diagnostics for service startup.

use crate::protocol::desktop::VERSION;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub const FILE_NAME: &str = "service.log";
const PREVIOUS: &str = "service.log.1";
const LIMIT: u64 = 256 * 1024;

pub struct StartupLog {
    directory: PathBuf,
    _lock: File,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    OpeningDatabase,
    DatabaseOpenFailed,
    RecoveringSessions,
    SessionRecoveryFailed,
    BindingEndpoint,
    Ready,
    EndpointFailed,
    Stopped,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    unix_seconds: u64,
    build: String,
    ipc_version: u16,
    event: Event,
}

impl StartupLog {
    pub fn open(directory: &Path) -> io::Result<Self> {
        let lock = log_lock(directory)?;
        lock.try_lock().map_err(io::Error::from)?;
        // Replace legacy stderr logs before appending shareable diagnostic records.
        for name in [FILE_NAME, PREVIOUS] {
            let path = directory.join(name);
            discard_legacy(&path)?;
        }
        Ok(Self {
            directory: directory.into(),
            _lock: lock,
        })
    }

    pub fn is_active(directory: &Path) -> bool {
        log_lock(directory)
            .is_ok_and(|lock| matches!(lock.try_lock(), Err(std::fs::TryLockError::WouldBlock)))
    }

    pub fn record(&self, event: Event) -> io::Result<()> {
        let mut record = serde_json::to_vec(&Record {
            unix_seconds: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            build: env!("CARGO_PKG_VERSION").into(),
            ipc_version: VERSION,
            event,
        })?;
        record.push(b'\n');
        let current = self.directory.join(FILE_NAME);
        if len(&current)? + record.len() as u64 > LIMIT {
            remove_if_present(&self.directory.join(PREVIOUS))?;
            fs::rename(&current, self.directory.join(PREVIOUS))?;
        }
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(current)?
            .write_all(&record)
    }
}

fn log_lock(directory: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join("service.log.lock"))
}

fn discard_legacy(path: &Path) -> io::Result<()> {
    let size = len(path)?;
    if size == 0 {
        return Ok(());
    }
    if size > LIMIT {
        return fs::remove_file(path);
    }
    let mut contents = Vec::with_capacity(size as usize + 1);
    File::open(path)?
        .take(LIMIT + 1)
        .read_to_end(&mut contents)?;
    if contents.len() as u64 > LIMIT
        || !contents.ends_with(b"\n")
        || contents[..contents.len() - 1]
            .split(|&byte| byte == b'\n')
            .any(|line| serde_json::from_slice::<Record>(line).is_err())
    {
        fs::remove_file(path)?;
    }
    Ok(())
}

fn len(path: &Path) -> io::Result<u64> {
    match path.metadata() {
        Ok(metadata) => Ok(metadata.len()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(error) => Err(error),
    }
}

fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_caps_both_files_and_emits_only_typed_fields() {
        let scratch = crate::test_scratch();
        let root = scratch.path();
        fs::write(root.join(PREVIOUS), vec![b'x'; LIMIT as usize + 1]).unwrap();
        fs::write(root.join(FILE_NAME), b"old raw stderr with a local path").unwrap();
        let log = StartupLog::open(root).unwrap();
        assert!(StartupLog::open(root).is_err());
        assert!(StartupLog::is_active(root));
        assert!(!root.join(PREVIOUS).exists());
        assert!(!root.join(FILE_NAME).exists());
        let line = format!(
            "{{\"unix_seconds\":0,\"build\":\"{}\",\"ipc_version\":{VERSION},\"event\":\"ready\"}}\n",
            env!("CARGO_PKG_VERSION")
        );
        let filler = line.repeat(LIMIT as usize / line.len());
        fs::write(root.join(FILE_NAME), &filler).unwrap();
        while !root.join(PREVIOUS).exists() {
            log.record(Event::SessionRecoveryFailed).unwrap();
        }
        assert!(len(&root.join(PREVIOUS)).unwrap() <= LIMIT);
        let line = fs::read_to_string(root.join(FILE_NAME)).unwrap();
        let record: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(record.as_object().unwrap().len(), 4);
        assert_eq!(record["event"], "session_recovery_failed");
        assert_eq!(record["ipc_version"], VERSION);
        assert_eq!(record["build"], env!("CARGO_PKG_VERSION"));
        assert!(len(&root.join(FILE_NAME)).unwrap() <= LIMIT);
        drop(log);
        assert!(!StartupLog::is_active(root));
        assert!(StartupLog::open(root).is_ok());
    }
}
