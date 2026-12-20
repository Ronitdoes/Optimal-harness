use super::{Result, SessionConfig, backup, connect, error, journal};
#[cfg(unix)]
use rustix::fs::{RenameFlags, renameat_with};
#[cfg(unix)]
use std::{
    fs::{File, Permissions},
    os::unix::fs::PermissionsExt,
};
use std::{io, path::Path};

/// Restore a trusted, standalone Optimal snapshot into a new private profile.
/// This is a blocking operation for the offline desktop maintenance command.
/// Neither the original profile nor an existing destination is opened for writing.
pub fn restore_profile(source: &Path, destination: &Path) -> Result<()> {
    let name = destination
        .file_name()
        .ok_or_else(|| error("choose a new profile name"))?;
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent = parent
        .canonicalize()
        .map_err(|_| error("the profile parent must already exist"))?;
    #[cfg(unix)]
    let directory = File::open(&parent).map_err(|_| error("could not open the profile parent"))?;
    match destination.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        _ => return Err(error("restore requires a new profile directory")),
    }
    if !source
        .symlink_metadata()
        .is_ok_and(|metadata| metadata.is_file())
    {
        return Err(error("choose a regular Optimal backup file"));
    }
    backup::require_standalone(source)?;
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    builder.permissions(Permissions::from_mode(0o700));
    let staged = builder
        .prefix(".optimal-restore-")
        .tempdir_in(&parent)
        .map_err(|_| error("could not stage a private profile"))?;
    let path = staged.path().join("sessions.sqlite");
    backup::snapshot(source, &path)?;
    prepare_copy(&path)?;
    backup::require_standalone(&path)?;
    #[cfg(windows)]
    {
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .and_then(|file| file.sync_all())
            .map_err(|_| error("could not flush restored database"))?;
        // MoveFileW fails atomically if the destination already exists.
        use std::os::windows::ffi::OsStrExt;
        let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
        let src = wide(staged.path());
        let dst = wide(&parent.join(name));
        if dst[..dst.len() - 1].contains(&0)
            || unsafe {
                windows_sys::Win32::Storage::FileSystem::MoveFileW(src.as_ptr(), dst.as_ptr())
            } == 0
        {
            return Err(error(
                "could not publish the profile without replacing an existing path",
            ));
        }
        let _ = staged.keep();
        Ok(())
    }
    #[cfg(unix)]
    {
        File::open(&path)
            .and_then(|db| db.sync_all())
            .and_then(|_| File::open(staged.path())?.sync_all())
            .map_err(|_| error("could not flush the restored profile"))?;

        // The earlier existence check alone cannot protect a concurrent creator.
        renameat_with(
            &directory,
            staged.path().file_name().unwrap(),
            &directory,
            name,
            RenameFlags::NOREPLACE,
        )
        .map_err(|_| error("could not publish the profile without replacing an existing path"))?;
        let _ = staged.keep();
        directory
            .sync_all()
            .map_err(|_| error("profile restored but syncing its parent failed"))
    }
}

fn prepare_copy(path: &Path) -> Result<()> {
    // Migrate only the copy using the same schema path as desktop startup.
    let mut db = connect(path, false)?;
    let tx = db.transaction()?;
    journal::interrupt_restored_runs(&tx)?;
    tx.execute_batch(
        "UPDATE desktop_sessions SET config=json_set(config,
            '$.allow_write',json('false'), '$.allow_shell',json('false'), '$.full_control',json('false'));",
    )?;
    {
        let mut query = tx.prepare("SELECT config FROM desktop_sessions")?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let _: SessionConfig = serde_json::from_str(
                row.get_ref(0)?
                    .as_str()
                    .map_err(|_| error("invalid session settings"))?,
            )?;
        }
    }
    // Check the history relationships before publication.
    tx.prepare(
        "SELECT s.name,b.head,e.sequence,r.run_id
         FROM sessions s JOIN branches b ON b.session_id=s.id
         LEFT JOIN events e ON e.id=b.head LEFT JOIN run_baselines r ON r.run_id=e.run_id",
    )?;
    if tx.prepare("PRAGMA foreign_key_check")?.exists([])? {
        return Err(error("the restored history contains broken references"));
    }
    tx.commit()?;
    let mode: String = db.query_row("PRAGMA journal_mode=DELETE", [], |row| row.get(0))?;
    let integrity: String = db.query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
    if mode != "delete" || integrity != "ok" {
        return Err(error("the migrated database did not pass verification"));
    }
    db.close().map_err(|(_, err)| err)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::sqlite::{APPLICATION_ID, Database, SCHEMA_VERSION};
    use rusqlite::Connection;
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::{MetadataExt, symlink};

    fn legacy(path: &Path) {
        let db = Connection::open(path).unwrap();
        db.execute_batch(include_str!("migrations/schema_v11.sql"))
            .unwrap();
        db.pragma_update(None, "application_id", APPLICATION_ID)
            .unwrap();
        db.pragma_update(None, "user_version", 11).unwrap();
        db.execute_batch(r#"
            INSERT INTO sessions(id,name,next_sequence) VALUES (1,'original',2);
            INSERT INTO branches(id,session_id,name) VALUES (1,1,'main');
            INSERT INTO runs VALUES (1,1,'{}','completed');
            INSERT INTO events(id,session_id,run_id,sequence,kind,payload)
              VALUES (1,1,1,1,'message','{"role":"user","content":[{"type":"text","text":"saved"}]}');
            UPDATE branches SET head=1;
            INSERT INTO desktop_sessions VALUES (1,'{"workspace":"/original","model":"optimal/demo",
                "allow_write":true,"allow_shell":true,"full_control":true,"protected":["secret.txt"]}');
        "#).unwrap();
    }

    #[tokio::test]
    async fn migrates_only_the_copy_and_resets_grants() {
        let scratch = crate::test_scratch();
        let source = scratch.path().join("before upgrade.sqlite");
        let profile = scratch.path().join("Restored ✓");
        legacy(&source);
        let bytes = fs::read(&source).unwrap();
        restore_profile(&source, &profile).unwrap();
        let path = profile.join("sessions.sqlite");
        #[cfg(unix)]
        assert_eq!(profile.metadata().unwrap().mode() & 0o777, 0o700);
        #[cfg(unix)]
        assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
        assert_eq!(fs::read_dir(&profile).unwrap().count(), 1);
        let db = Database::open_existing(&path).await.unwrap();
        let entries = db.navigation().await.unwrap();
        let config = entries[0].config.as_ref().unwrap();
        assert!(!config.allow_write && !config.allow_shell && !config.full_control);
        assert_eq!(config.workspace, "/original");
        assert_eq!(config.protected, ["secret.txt"]);
        assert_eq!(
            db.replay("original", 0).await.unwrap()[0].payload["content"][0]["text"],
            "saved"
        );
        let version: i64 = Connection::open(&path)
            .unwrap()
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        assert_eq!(fs::read(&source).unwrap(), bytes);
    }

    #[test]
    fn invalid_sources_never_publish_or_leave_a_staging_directory() {
        let scratch = crate::test_scratch();
        let file = scratch.path().join("source");
        let profile = scratch.path().join("copy");
        legacy(&file);
        let reject = || {
            assert!(restore_profile(&file, &profile).is_err());
            assert!(!profile.exists());
            assert!(!fs::read_dir(scratch.path()).unwrap().any(|entry| {
                entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".optimal-restore-")
            }));
        };
        let wal = scratch.path().join("source-wal");
        fs::write(&wal, b"unrelated").unwrap();
        reject();
        assert_eq!(fs::read(&wal).unwrap(), b"unrelated");
        fs::remove_file(wal).unwrap();
        Connection::open(&file)
            .unwrap()
            .execute_batch("PRAGMA user_version=999")
            .unwrap();
        reject();
        Connection::open(&file)
            .unwrap()
            .execute_batch(
                "PRAGMA user_version=11; PRAGMA foreign_keys=OFF; UPDATE branches SET head=999;",
            )
            .unwrap();
        reject();
        fs::write(&file, b"broken").unwrap();
        reject();
    }

    #[test]
    fn restore_never_replaces_a_profile_even_when_two_creators_race() {
        let scratch = crate::test_scratch();
        let file = scratch.path().join("source");
        let profile = scratch.path().join("copy");
        legacy(&file);
        #[cfg(unix)]
        {
            let alias = scratch.path().join("alias");
            symlink(&file, &alias).unwrap();
            assert!(restore_profile(&alias, &profile).is_err());
            symlink(&profile, scratch.path().join("link")).unwrap();
            assert!(restore_profile(&file, &scratch.path().join("link")).is_err());
        }
        std::thread::scope(|s| {
            let a = s.spawn(|| restore_profile(&file, &profile));
            let b = s.spawn(|| restore_profile(&file, &profile));
            assert_ne!(a.join().unwrap().is_ok(), b.join().unwrap().is_ok());
        });
        let path = profile.join("sessions.sqlite");
        let bytes = fs::read(&path).unwrap();
        assert!(restore_profile(&file, &profile).is_err());
        assert_eq!(fs::read(path).unwrap(), bytes);
    }
}
