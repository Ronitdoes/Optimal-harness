use anyhow::{Context, Result, bail};
use optimal::service::{self, Client, Endpoint};
use std::{
    ffi::OsString,
    fs::{self, OpenOptions},
    io,
    os::windows::process::CommandExt,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::Arc,
    time::Duration,
};
use tokio::{sync::Mutex, time};

#[derive(Clone)]
pub struct Connection {
    endpoint: Endpoint,
    instance: String,
    launch: Option<Arc<Mutex<Option<Child>>>>,
    state_directory: Option<PathBuf>,
}

impl Connection {
    pub fn new(instance: String, managed: bool, state_directory: Option<PathBuf>) -> Result<Self> {
        Ok(Self {
            endpoint: Endpoint::for_user(&instance)?,
            instance,
            launch: managed.then(|| Arc::new(Mutex::new(None))),
            state_directory,
        })
    }

    pub async fn open(&self) -> Result<Client> {
        match service::connect(&self.endpoint).await {
            Ok(client) => return Ok(client),
            Err(error) if missing(&error) => (),
            Err(error) => return Err(error).context("Could not connect to the Optimal service"),
        }
        let Some(launch) = &self.launch else {
            bail!(
                "The Optimal service is unavailable. Start it with --instance {} and click Refresh.",
                self.instance
            );
        };
        let mut child = launch.lock().await;
        match service::connect(&self.endpoint).await {
            Ok(client) => return Ok(client),
            Err(error) if missing(&error) => (),
            Err(error) => return Err(error).context("Could not connect to the Optimal service"),
        }
        if child
            .as_mut()
            .map(Child::try_wait)
            .transpose()?
            .flatten()
            .is_some()
        {
            *child = None;
        }
        if child.is_none() {
            *child = Some(self.spawn()?);
        }
        let deadline = time::Instant::now() + Duration::from_secs(8);
        loop {
            time::sleep(Duration::from_millis(100)).await;
            match service::connect(&self.endpoint).await {
                Ok(client) => return Ok(client),
                Err(error) if missing(&error) || error.raw_os_error() == Some(231) => (),
                Err(error) => {
                    return Err(error).context("Could not connect to the Optimal service");
                }
            }
            if child
                .as_mut()
                .map(Child::try_wait)
                .transpose()?
                .flatten()
                .is_some()
                || time::Instant::now() >= deadline
            {
                bail!(
                    "The Optimal service did not start. Check {} and click Refresh.",
                    self.state_dir()?.join("service.log").display()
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

    fn spawn(&self) -> Result<Child> {
        let executable = std::env::current_exe()?.with_file_name("optimal.exe");
        if !executable.is_file() {
            bail!(
                "The desktop needs optimal.exe beside it. Build both binaries with the desktop feature and click Refresh."
            );
        }
        let state = self.state_dir()?;
        fs::create_dir_all(&state).context("Could not create the Optimal state directory")?;
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(state.join("service.log"))
            .context("Could not open the Optimal service log")?;
        let args = [
            OsString::from("serve"),
            state.join("sessions.sqlite").into_os_string(),
            OsString::from("--instance"),
            OsString::from(&self.instance),
        ];
        Command::new(executable)
            .args(args)
            .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .context("Could not launch the Optimal service")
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
        let connection = Connection::new(name.into(), false, None).unwrap();
        let Err(error) = connection.open().await else {
            panic!("expected a missing pipe");
        };
        let error = error.to_string();
        assert!(error.contains(&format!("--instance {name}")));
        assert!(error.contains("Refresh"));
    }
}
