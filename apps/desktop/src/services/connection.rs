use super::automation::Automation;
use anyhow::{Context, Result};
use optimal_runtime::{
    service::{
        Service,
        startup_log::{Event, StartupLog},
    },
    storage::sqlite::Database,
};
use std::{path::PathBuf, sync::Arc};

#[cfg(windows)]
fn profile_directory() -> Result<PathBuf> {
    Ok(
        PathBuf::from(std::env::var_os("LOCALAPPDATA").context("Local AppData unavailable")?)
            .join("Optimal"),
    )
}

#[cfg(target_os = "macos")]
fn profile_directory() -> Result<PathBuf> {
    Ok(std::env::home_dir()
        .filter(|path| path.is_absolute())
        .context("Home directory unavailable")?
        .join("Library/Application Support/Optimal"))
}

#[cfg(target_os = "linux")]
fn profile_directory() -> Result<PathBuf> {
    linux_profile(
        std::env::var_os("XDG_DATA_HOME").map(PathBuf::from),
        std::env::home_dir(),
    )
}

#[cfg(target_os = "linux")]
fn linux_profile(data: Option<PathBuf>, home: Option<PathBuf>) -> Result<PathBuf> {
    let base = data
        .filter(|path| path.is_absolute())
        .or_else(|| {
            home.filter(|path| path.is_absolute())
                .map(|home| home.join(".local/share"))
        })
        .context("Set XDG_DATA_HOME or provide a home directory")?;
    Ok(base.join("optimal"))
}

#[cfg(unix)]
fn prepare_profile(path: &std::path::Path) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?;
    check_profile(path)
}

#[cfg(unix)]
fn check_profile(path: &std::path::Path) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path)?;
    // SAFETY: geteuid takes no arguments and has no preconditions.
    let uid = unsafe { libc::geteuid() };
    anyhow::ensure!(
        meta.is_dir() && meta.uid() == uid && meta.mode() & 0o077 == 0,
        "Use a private directory owned by your user (mode 0700) for Optimal data: {}",
        path.display()
    );
    Ok(())
}

#[cfg(unix)]
pub(crate) fn maintain_profile(args: &[std::ffi::OsString]) -> Result<()> {
    use optimal_runtime::storage::sqlite::{backup_database, restore_profile};
    use std::path::Path;

    let (operation, file, profile) = match args {
        [op, file] if op == "--backup-conversations" => (op, file, profile_directory()?),
        [op, file, flag, profile] if flag == "--data-dir" => (op, file, PathBuf::from(profile)),
        _ => anyhow::bail!(
            "Use --backup-conversations FILE [--data-dir PROFILE] or --restore-conversations FILE --data-dir NEW_PROFILE"
        ),
    };
    let file = Path::new(file);
    if operation == "--backup-conversations" {
        check_profile(&profile)?;
        let source = profile.join("sessions.sqlite");
        anyhow::ensure!(
            source.symlink_metadata().is_ok_and(|m| m.is_file()),
            "The selected profile has no regular sessions.sqlite file"
        );
        crate::desktop_runtime()?.block_on(backup_database(source, file))?;
        println!(
            "Saved a private conversation snapshot to {}",
            file.display()
        );
    } else {
        anyhow::ensure!(
            operation == "--restore-conversations",
            "Unknown maintenance operation"
        );
        restore_profile(file, &profile)?;
        println!(
            "Restored conversations to {}. Projects are read-only. Unfinished runs were interrupted.",
            profile.display()
        );
    }
    Ok(())
}

#[derive(Clone)]
pub struct Connection(pub(crate) Arc<Host>);

pub(crate) struct Host {
    pub service: Service,
    pub database: Database,
    pub directory: PathBuf,
    pub automation: Automation,
    #[cfg(any(windows, test))]
    pub instance: String,
    _lock: StartupLog,
}

impl Connection {
    pub async fn new(instance: String, state: Option<PathBuf>, demo: bool) -> Result<Self> {
        #[cfg(not(any(windows, test)))]
        let _ = instance;
        let directory = match state {
            Some(path) => path,
            None if demo => {
                anyhow::bail!("Use --data-dir with a separate test directory for smoke tests.")
            }
            None => profile_directory()?,
        };
        #[cfg(unix)]
        prepare_profile(&directory)?;
        #[cfg(windows)]
        std::fs::create_dir_all(&directory)?;
        let directory = directory.canonicalize()?;
        let log = StartupLog::open(&directory)
            .context("Optimal is already running or the data directory is unavailable.")?;
        let _ = log.record(Event::OpeningDatabase);
        // Load any managed user catalog overlay and optional OPTIMAL_PROVIDERS_FILE
        // off the UI thread alongside database startup.
        let user_catalog = (!demo).then_some(directory.join("providers.json"));
        let catalog = (!demo).then(|| {
            let path = user_catalog.expect("checked !demo");
            tokio::task::spawn_blocking(move || {
                let _ = optimal_providers::set_user_catalog_path(path);
                optimal_providers::configuration_error()
            })
        });
        let database = Database::open(directory.join("sessions.sqlite"))
            .await
            .inspect_err(|_| {
                let _ = log.record(Event::DatabaseOpenFailed);
            })?;
        let _ = log.record(Event::RecoveringSessions);
        let service = Service::new(database.clone(), demo)
            .await
            .inspect_err(|_| {
                let _ = log.record(Event::SessionRecoveryFailed);
            })?;
        if let Some(catalog) = catalog {
            // Invalid configuration remains visible through provider settings.
            let _ = catalog.await?;
        }
        let automation = Automation::load(&directory)?;
        let _ = log.record(Event::Ready);
        let host = Arc::new(Host {
            service,
            database,
            directory,
            automation,
            #[cfg(any(windows, test))]
            instance,
            _lock: log,
        });
        #[cfg(windows)]
        Automation::start(&host);
        Ok(Self(host))
    }

    pub async fn open(&self) -> Result<tokio::io::DuplexStream> {
        Ok(self.0.service.local_client())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use optimal_runtime::{
        protocol::desktop::{Frame, Request},
        service::exchange,
    };

    #[cfg(target_os = "linux")]
    #[test]
    fn xdg_paths_must_be_absolute() {
        assert_eq!(
            linux_profile(Some("/data".into()), None).unwrap(),
            PathBuf::from("/data/optimal")
        );
        for data in [None, Some("".into()), Some("relative".into())] {
            assert_eq!(
                linux_profile(data, Some("/home/test".into())).unwrap(),
                PathBuf::from("/home/test/.local/share/optimal")
            );
        }
        assert!(linux_profile(None, None).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn private_profile_rejects_shared_and_symlink_directories() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("profile");
        prepare_profile(&data).unwrap();
        let alias = root.path().join("alias");
        symlink(&data, &alias).unwrap();
        assert!(prepare_profile(&alias).is_err());
        std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(prepare_profile(&data).is_err());
    }

    #[tokio::test]
    async fn one_owner_private_service_and_restart() {
        let dir = tempfile::tempdir().unwrap();
        let open = || Connection::new("test".into(), Some(dir.path().join("profile")), true);
        let connection = open().await.unwrap();
        assert!(open().await.is_err());
        for _ in 0..2 {
            let mut stream = connection.open().await.unwrap();
            assert!(matches!(
                exchange(&mut stream, Request::List).await.unwrap(),
                Frame::Sessions { .. }
            ));
        }
        drop(connection);
        open().await.unwrap();
    }
}
