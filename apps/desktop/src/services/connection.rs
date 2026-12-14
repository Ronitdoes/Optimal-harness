use anyhow::{Context, Result, bail};
use optimal_runtime::protocol::desktop::{self as wire, Frame, Request};
use optimal_runtime::service::{
    self, Client, Endpoint,
    managed_process::ManagedProcess,
    startup_log::{FILE_NAME, StartupLog},
};
use std::{ffi::OsString, fs, io, path::PathBuf, sync::Arc, time::Duration};
use tokio::{sync::Mutex, time};

enum Peer {
    Ready(Client),
    Outdated,
    Missing,
}

#[derive(Clone)]
pub struct Connection {
    endpoint: Endpoint,
    instance: String,
    launch: Option<Arc<Mutex<Option<ManagedProcess>>>>,
    state_directory: Option<PathBuf>,
    demo: bool,
}

impl Connection {
    pub fn new(
        instance: String,
        managed: bool,
        state_directory: Option<PathBuf>,
        demo: bool,
    ) -> Result<Self> {
        Ok(Self {
            endpoint: Endpoint::for_user(&instance)?,
            instance,
            launch: managed.then(|| Arc::new(Mutex::new(None))),
            state_directory,
            demo,
        })
    }

    pub async fn open(&self) -> Result<Client> {
        let Some(launch) = &self.launch else {
            match self.probe().await? {
                Peer::Ready(client) => return Ok(client),
                Peer::Outdated => return Err(self.outdated()),
                Peer::Missing => (),
            }
            bail!(
                "The Optimal service is unavailable. Start it with --instance {} and click Refresh.",
                self.instance
            );
        };
        let mut child = launch.lock().await;
        let state = self.state_dir()?;
        match self.probe().await? {
            Peer::Ready(client) => return Ok(client),
            Peer::Outdated => {
                if child.is_none() && !StartupLog::is_active(&state) {
                    return Err(self.outdated());
                }
                service::stop(&self.endpoint).await.map_err(|error| {
                    anyhow::anyhow!("Could not replace the outdated Optimal service. {error}")
                })?;
                *child = None;
            }
            Peer::Missing => (),
        }
        if child
            .as_ref()
            .map(ManagedProcess::try_wait)
            .transpose()?
            .flatten()
            .is_some()
        {
            *child = None;
        }
        if child.is_none() && !StartupLog::is_active(&state) {
            *child = Some(self.spawn()?);
        }
        self.wait_for_service(&mut child, Duration::from_secs(8))
            .await
    }

    async fn probe(&self) -> Result<Peer> {
        let mut client = match service::connect(&self.endpoint).await {
            Ok(client) => client,
            Err(error) if missing(&error) || error.raw_os_error() == Some(231) => {
                return Ok(Peer::Missing);
            }
            Err(error) => return Err(error).context("Could not connect to the Optimal service"),
        };
        let frame = time::timeout(Duration::from_secs(3), async {
            wire::write(&mut client, Request::Handshake).await?;
            wire::version(wire::read::<Frame>(&mut client).await?)
        })
        .await
        .context("The Optimal service did not answer its compatibility check")??;
        match frame {
            Frame::Protocol { revision } if revision == wire::REVISION => Ok(Peer::Ready(client)),
            Frame::Protocol { revision } if revision < wire::REVISION => Ok(Peer::Outdated),
            Frame::Protocol { .. } => {
                bail!("Update the Optimal desktop to match the running service.")
            }
            // The previous service cannot decode the new request and returns this legacy error.
            Frame::Error { message } if message == "invalid IPC packet" => Ok(Peer::Outdated),
            _ => bail!("Unexpected reply from the Optimal service compatibility check."),
        }
    }

    fn outdated(&self) -> anyhow::Error {
        anyhow::anyhow!(
            "The running Optimal service is outdated. Restart instance {} with the updated optimal.exe, then click Refresh.",
            self.instance
        )
    }

    async fn wait_for_service(
        &self,
        child: &mut Option<ManagedProcess>,
        timeout: Duration,
    ) -> Result<Client> {
        let state = self.state_dir()?;
        let log = state.join(FILE_NAME);
        let deadline = time::Instant::now() + timeout;
        loop {
            time::sleep(Duration::from_millis(100)).await;
            match self.probe().await? {
                Peer::Ready(client) => return Ok(client),
                Peer::Outdated => bail!(
                    "The desktop and its sibling optimal.exe have different revisions. Repair the installation or build both binaries."
                ),
                Peer::Missing => (),
            }
            let exited = child
                .as_ref()
                .map(ManagedProcess::try_wait)
                .transpose()?
                .flatten();
            if let Some(status) = exited {
                *child = None;
                if !StartupLog::is_active(&state) {
                    bail!(
                        "The Optimal service exited during startup ({status}). Check {} and click Refresh.",
                        log.display()
                    );
                }
            }
            if time::Instant::now() >= deadline {
                bail!(
                    "The Optimal service is still starting. Check {} for progress and click Refresh to reconnect.",
                    log.display()
                );
            }
        }
    }

    fn state_dir(&self) -> Result<PathBuf> {
        self.state_directory.clone().map_or_else(
            || {
                std::env::var_os("LOCALAPPDATA")
                    .map(|path| PathBuf::from(path).join("Optimal"))
                    .context("Windows Local AppData is unavailable")
            },
            Ok,
        )
    }

    fn spawn(&self) -> Result<ManagedProcess> {
        let executable = std::env::current_exe()?.with_file_name("optimal.exe");
        if !executable.is_file() {
            bail!(
                "The desktop needs optimal.exe in the same directory. Repair the installation or build both binaries, then click Refresh."
            );
        }
        let state = self.state_dir()?;
        fs::create_dir_all(&state).context("Could not create the Optimal state directory")?;
        let mut args = vec![
            OsString::from("serve"),
            state.join("sessions.sqlite").into_os_string(),
            OsString::from("--instance"),
            OsString::from(&self.instance),
            OsString::from("--managed-startup-log"),
        ];
        if self.demo {
            args.push(OsString::from("--demo"));
        }
        ManagedProcess::spawn(&executable, &args).context("Could not launch the Optimal service")
    }
}

fn missing(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn missing_named_instance_explains_how_to_connect() {
        let scratch = tempfile::tempdir().unwrap();
        let name = scratch.path().file_name().unwrap().to_string_lossy();
        let name = name.trim_start_matches('.');
        let connection = Connection::new(name.into(), false, None, false).unwrap();
        let Err(error) = connection.open().await else {
            panic!("expected a missing pipe");
        };
        let error = error.to_string();
        assert!(error.contains(&format!("--instance {name}")));
        assert!(error.contains("Refresh"));
    }

    #[tokio::test]
    async fn old_named_service_reports_how_to_upgrade() {
        let scratch = tempfile::tempdir().unwrap();
        let name = scratch.path().file_name().unwrap().to_string_lossy();
        let name = name.trim_start_matches('.');
        let connection = Connection::new(name.into(), false, None, false).unwrap();
        let mut listener = connection.endpoint.bind().unwrap();
        let server = tokio::spawn(async move {
            let mut peer = listener.accept().await.unwrap();
            let packet = wire::read::<serde_json::Value>(&mut peer).await.unwrap();
            assert_eq!(packet.body["type"], "handshake");
            wire::write(
                &mut peer,
                Frame::Error {
                    message: "invalid IPC packet".into(),
                },
            )
            .await
            .unwrap();
        });
        let Err(error) = connection.open().await else {
            panic!("the legacy service should fail the compatibility check");
        };
        assert!(
            error
                .to_string()
                .contains(&format!("Restart instance {name}"))
        );
        assert!(error.to_string().contains("updated optimal.exe"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn slow_service_reports_starting_and_refresh_connects() {
        let scratch = tempfile::tempdir().unwrap();
        let state = scratch.path().to_owned();
        let name = state.file_name().unwrap().to_string_lossy();
        let connection = Connection::new(
            name.trim_start_matches('.').into(),
            true,
            Some(state.clone()),
            true,
        )
        .unwrap();
        let _starting = StartupLog::open(&state).unwrap();
        let Err(error) = connection
            .wait_for_service(&mut None, Duration::from_millis(1))
            .await
        else {
            panic!("the service is not listening yet");
        };
        assert!(error.to_string().contains("still starting"));
        assert!(error.to_string().contains(FILE_NAME));

        let database =
            optimal_runtime::storage::sqlite::Database::open(state.join("sessions.sqlite"))
                .await
                .unwrap();
        let service = service::Service::new(database, true).await.unwrap();
        let endpoint = connection.endpoint.clone();
        let stop = tokio_util::sync::CancellationToken::new();
        let shutdown = stop.clone();
        let task = tokio::spawn(async move { service.serve(endpoint, shutdown).await });
        let mut client = connection.open().await.unwrap();
        let reply = service::exchange(
            &mut client,
            optimal_runtime::protocol::desktop::Request::List,
        )
        .await
        .unwrap();
        assert!(matches!(
            reply,
            optimal_runtime::protocol::desktop::Frame::Sessions { .. }
        ));
        stop.cancel();
        task.await.unwrap().unwrap();
    }
}
