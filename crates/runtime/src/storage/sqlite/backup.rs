use super::{APPLICATION_ID, Connection, OpenFlags, Result, SCHEMA_VERSION, error};
use rusqlite::backup::{Backup, StepResult};
use std::{
    io,
    path::Path,
    thread,
    time::{Duration, Instant},
};

/// Take a consistent snapshot without opening the source for migration or recovery.
pub async fn backup_database(
    source: impl AsRef<Path>,
    destination: impl AsRef<Path>,
) -> Result<()> {
    let source = source.as_ref().to_owned();
    let destination = destination.as_ref().to_owned();
    tokio::task::spawn_blocking(move || snapshot(&source, &destination))
        .await
        .map_err(|_| error("the database backup worker stopped"))?
}

#[cfg(unix)]
pub(super) fn require_standalone(path: &Path) -> Result<()> {
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        match Path::new(&name).symlink_metadata() {
            Err(reason) if reason.kind() == io::ErrorKind::NotFound => (),
            _ => {
                return Err(error(
                    "use a standalone snapshot path without SQLite sidecars",
                ));
            }
        }
    }
    Ok(())
}

pub(super) fn snapshot(source: &Path, destination: &Path) -> Result<()> {
    let parent = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    match destination.symlink_metadata() {
        Ok(_) => return Err(error("the backup destination already exists")),
        Err(reason) if reason.kind() == io::ErrorKind::NotFound => (),
        Err(_) => return Err(error("could not inspect the backup destination")),
    }

    #[cfg(unix)]
    require_standalone(destination)?;
    let source = Connection::open_with_flags(source, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let application =
        source.pragma_query_value(None, "application_id", |row| row.get::<_, i64>(0))?;
    let version = source.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))?;
    if application != APPLICATION_ID || !(1..=SCHEMA_VERSION).contains(&version) {
        return Err(error("unsupported SQLite session schema version"));
    }

    let staged = tempfile::NamedTempFile::new_in(parent)
        .map_err(|_| error("could not stage a backup in the destination directory"))?;
    let mut copy = Connection::open_with_flags(staged.path(), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    copy.execute_batch("PRAGMA synchronous=OFF; PRAGMA cache_size=-32768;")?;
    const COPY_TIMEOUT: Duration = Duration::from_secs(30);
    {
        let backup = Backup::new(&source, &mut copy)?;
        let deadline = Instant::now() + COPY_TIMEOUT;
        loop {
            if Instant::now() >= deadline {
                return Err(error(
                    "database backup timed out. Stop the service and retry.",
                ));
            }
            match backup.step(1024)? {
                StepResult::Done => break,
                StepResult::More => (),
                _ => thread::sleep(Duration::from_millis(20)),
            }
        }
    }
    // WAL contents were copied into the snapshot. Force a standalone file.
    let journal = copy.query_row("PRAGMA journal_mode=DELETE", [], |row| {
        row.get::<_, String>(0)
    })?;
    let check = copy.query_row("PRAGMA quick_check(1)", [], |row| row.get::<_, String>(0))?;
    if journal != "delete" || check != "ok" {
        return Err(error("the database backup did not pass verification"));
    }
    drop(copy);
    staged
        .as_file()
        .sync_all()
        .map_err(|_| error("could not flush the database backup"))?;
    staged.persist_noclobber(destination).map_err(|failure| {
        if failure.error.kind() == io::ErrorKind::AlreadyExists {
            error("the backup destination already exists")
        } else {
            error("could not publish the database backup")
        }
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::sqlite::Database;

    #[tokio::test]
    async fn captures_committed_wal_data_and_keeps_existing_destinations() {
        let scratch = crate::test_scratch();
        let source = scratch.path().join("source.sqlite");
        let destination = scratch.path().join("backup.sqlite");
        let database = Database::open(&source).await.unwrap();
        let _store = database.attach("from-wal", "main").await.unwrap();
        assert!(
            scratch
                .path()
                .join("source.sqlite-wal")
                .metadata()
                .unwrap()
                .len()
                > 32
        );

        backup_database(&source, &destination).await.unwrap();
        assert!(!scratch.path().join("backup.sqlite-wal").exists());
        let snapshot =
            Connection::open_with_flags(&destination, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let session: String = snapshot
            .query_row("SELECT name FROM sessions", [], |row| row.get(0))
            .unwrap();
        assert_eq!(session, "from-wal");
        drop(snapshot);

        let bytes = std::fs::read(&destination).unwrap();
        assert!(
            backup_database(&source, &destination)
                .await
                .unwrap_err()
                .to_string()
                .contains("already exists")
        );
        assert_eq!(std::fs::read(&destination).unwrap(), bytes);
        let foreign = scratch.path().join("foreign.sqlite");
        Connection::open(&foreign)
            .unwrap()
            .execute_batch("CREATE TABLE other(id);")
            .unwrap();
        let refused = scratch.path().join("refused.sqlite");
        assert!(backup_database(&foreign, &refused).await.is_err());
        assert!(!refused.exists());
    }
}
