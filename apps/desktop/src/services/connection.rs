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

#[derive(Clone)]
pub struct Connection(pub(crate) Arc<Host>);

pub(crate) struct Host {
    pub service: Service,
    pub database: Database,
    pub directory: PathBuf,
    pub automation: Automation,
    pub instance: String,
    _lock: StartupLog,
}

impl Connection {
    pub async fn new(instance: String, state: Option<PathBuf>, demo: bool) -> Result<Self> {
        let directory = match state {
            Some(path) => path,
            None if demo => {
                anyhow::bail!("Use --data-dir with a separate test directory for smoke tests.")
            }
            None => PathBuf::from(
                std::env::var_os("LOCALAPPDATA").context("Local AppData unavailable")?,
            )
            .join("Optimal"),
        };
        std::fs::create_dir_all(&directory)?;
        let directory = directory.canonicalize()?;
        let log = StartupLog::open(&directory).context("Optimal is already running or the data directory is unavailable. Check the system tray.")?;
        let _ = log.record(Event::OpeningDatabase);
        // Custom catalogs are needed for provider validation and credential
        // filtering. Decode them alongside database startup, off the UI thread.
        let catalog = (!demo && std::env::var_os("OPTIMAL_PROVIDERS_FILE").is_some())
            .then(|| tokio::task::spawn_blocking(optimal_providers::configuration_error));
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
            instance,
            _lock: log,
        });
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

    #[tokio::test]
    async fn one_owner_private_service_and_restart() {
        let dir = tempfile::tempdir().unwrap();
        let open = || Connection::new("test".into(), Some(dir.path().into()), true);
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
