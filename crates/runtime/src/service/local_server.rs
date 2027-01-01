use super::*;
use crate::protocol::desktop::{LocalServerState, LocalServerStatus};
use serde::Deserialize;
use std::{
    fs::OpenOptions,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};

const DEFAULT_ENDPOINT: &str = "http://127.0.0.1:8080/v1";
const START_TIMEOUT: Duration = Duration::from_secs(45);
const POLL_INTERVAL: Duration = Duration::from_millis(250);
const CONFIG_FILE: &str = "llamacpp.json";

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Default)]
pub(super) struct LocalServerInner {
    child: Option<Child>,
    endpoint: Option<String>,
    loops: Option<u8>,
    starting: bool,
    last_error: Option<String>,
}

impl LocalServerInner {
    pub(super) fn stop_sync(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.starting = false;
    }

    fn reap_exited(&mut self) -> Option<String> {
        let exited = self.child.as_mut()?.try_wait().ok().flatten();
        if let Some(status) = exited {
            self.child = None;
            self.starting = false;
            return Some(format!("llama-server exited with status {status}"));
        }
        None
    }
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct LocalServerConfig {
    pub(super) binary: PathBuf,
    pub(super) model: PathBuf,
    #[serde(default = "default_alias")]
    pub(super) alias: String,
    #[serde(default = "default_host")]
    pub(super) host: String,
    #[serde(default = "default_port")]
    pub(super) port: u16,
    #[serde(default = "default_ngl")]
    pub(super) ngl: i32,
    #[serde(default = "default_ctx_size")]
    pub(super) ctx_size: u32,
    #[serde(default = "default_parallel")]
    pub(super) parallel: u32,
    #[serde(default = "default_true")]
    pub(super) flash_attn: bool,
    #[serde(default = "default_true")]
    pub(super) no_context_shift: bool,
    #[serde(default = "default_true")]
    pub(super) jinja: bool,
    #[serde(default = "default_true")]
    pub(super) reasoning: bool,
    #[serde(default)]
    pub(super) temp: Option<f32>,
    #[serde(default)]
    pub(super) top_p: Option<f32>,
    #[serde(default)]
    pub(super) top_k: Option<u32>,
    #[serde(default)]
    pub(super) min_p: Option<f32>,
    #[serde(default)]
    pub(super) repeat_penalty: Option<f32>,
    #[serde(default)]
    pub(super) loops: Option<u8>,
    #[serde(default)]
    pub(super) kv_cache_mode: Option<String>,
    #[serde(default)]
    pub(super) extra_args: Vec<String>,
}

fn default_alias() -> String {
    "local".into()
}

fn default_host() -> String {
    "127.0.0.1".into()
}

fn default_port() -> u16 {
    8080
}

fn default_ngl() -> i32 {
    999
}

fn default_ctx_size() -> u32 {
    32768
}

fn default_parallel() -> u32 {
    1
}

fn default_true() -> bool {
    true
}

impl LocalServerConfig {
    pub(super) fn endpoint(&self) -> Result<String> {
        ensure!(
            matches!(self.host.as_str(), "127.0.0.1" | "localhost" | "::1"),
            "llama.cpp server host must be a loopback address"
        );
        ensure!(self.port > 0, "llama.cpp server port must be positive");
        let host = if self.host == "::1" {
            "[::1]"
        } else {
            self.host.as_str()
        };
        Ok(format!("http://{host}:{}/v1", self.port))
    }

    pub(super) fn build_args(&self, loops_override: Option<u8>) -> Result<Vec<String>> {
        ensure!(
            !self.alias.trim().is_empty() && !self.alias.chars().any(char::is_control),
            "invalid llama.cpp model alias"
        );
        ensure!(
            matches!(self.host.as_str(), "127.0.0.1" | "localhost" | "::1"),
            "llama.cpp server host must be a loopback address"
        );
        ensure!(self.port > 0, "llama.cpp server port must be positive");
        ensure!(self.ctx_size > 0, "ctx_size must be positive");
        ensure!(self.parallel > 0, "parallel must be positive");
        let loops = loops_override.or(self.loops);
        if let Some(count) = loops {
            ensure!(
                (1..=4).contains(&count),
                "loop count must be between 1 and 4"
            );
        }
        let mut args = vec![
            "-m".into(),
            self.model.to_string_lossy().into_owned(),
            "--alias".into(),
            self.alias.clone(),
            "--host".into(),
            self.host.clone(),
            "--port".into(),
            self.port.to_string(),
            "-ngl".into(),
            self.ngl.to_string(),
            "--ctx-size".into(),
            self.ctx_size.to_string(),
            "--parallel".into(),
            self.parallel.to_string(),
        ];
        if self.flash_attn {
            args.extend(["--flash-attn".into(), "on".into()]);
        }
        if self.no_context_shift {
            args.push("--no-context-shift".into());
        }
        if self.jinja {
            args.push("--jinja".into());
        }
        if self.reasoning {
            args.extend(["--reasoning".into(), "on".into()]);
        }
        if let Some(temp) = self.temp {
            args.extend(["--temp".into(), temp.to_string()]);
        }
        if let Some(top_p) = self.top_p {
            args.extend(["--top-p".into(), top_p.to_string()]);
        }
        if let Some(top_k) = self.top_k {
            args.extend(["--top-k".into(), top_k.to_string()]);
        }
        if let Some(min_p) = self.min_p {
            args.extend(["--min-p".into(), min_p.to_string()]);
        }
        if let Some(penalty) = self.repeat_penalty {
            args.extend(["--repeat-penalty".into(), penalty.to_string()]);
        }
        if let Some(count) = loops {
            let mode = self.kv_cache_mode.as_deref().unwrap_or("per_loop");
            ensure!(
                matches!(mode, "per_loop" | "last_loop"),
                "kv_cache_mode must be per_loop or last_loop"
            );
            args.extend([
                "--override-kv".into(),
                format!("dory2.num_loops=int:{count},dory2.recurrent_kv_cache_mode=str:{mode}"),
            ]);
        }
        args.extend(self.extra_args.iter().cloned());
        Ok(args)
    }
}

fn config_path(database: &Database) -> Option<PathBuf> {
    Some(database.path().parent()?.join(CONFIG_FILE))
}

fn load_config(database: &Database) -> Result<Option<LocalServerConfig>> {
    let Some(path) = config_path(database) else {
        return Ok(None);
    };
    if !path.exists() {
        return Ok(None);
    }
    let bytes =
        std::fs::read(&path).with_context(|| format!("could not read {}", path.display()))?;
    let config: LocalServerConfig = serde_json::from_slice(&bytes)
        .with_context(|| format!("invalid {} configuration", path.display()))?;
    let _ = config.endpoint()?;
    Ok(Some(config))
}

fn resolved_endpoint(database: &Database) -> (String, bool, Option<u8>) {
    if let Ok(Some(config)) = load_config(database)
        && let Ok(endpoint) = config.endpoint()
    {
        return (endpoint, true, config.loops);
    }
    let endpoint = optimal_providers::local_provider_endpoint("llamacpp")
        .unwrap_or_else(|| DEFAULT_ENDPOINT.into());
    (endpoint, false, None)
}

fn open_log(dir: &Path, name: &str) -> Result<Stdio> {
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(dir.join(name))
        .with_context(|| format!("could not open {name}"))?;
    Ok(Stdio::from(file))
}

impl Service {
    pub(super) async fn local_server_status(&self) -> LocalServerStatus {
        let (default_endpoint, configured, configured_loops) = resolved_endpoint(&self.database);
        if self.demo {
            return LocalServerStatus {
                state: LocalServerState::Stopped,
                endpoint: default_endpoint,
                managed: false,
                configured: false,
                loops: None,
                error: None,
            };
        }
        let (managed, starting, endpoint, loops, mut error) = {
            let mut inner = self.local_server.lock().expect("local server state");
            let exited = inner.reap_exited();
            if exited.is_some() {
                inner.last_error = exited;
            }
            (
                inner.child.is_some(),
                inner.starting,
                inner.endpoint.clone().unwrap_or(default_endpoint),
                inner.loops.or(configured_loops),
                inner.last_error.clone(),
            )
        };
        let reachable = optimal_providers::probe_local_endpoint(&endpoint).await;
        let state = if starting && !reachable {
            LocalServerState::Starting
        } else if reachable {
            error = None;
            LocalServerState::Running
        } else {
            LocalServerState::Stopped
        };
        LocalServerStatus {
            state,
            endpoint,
            managed,
            configured,
            loops,
            error,
        }
    }

    pub(super) async fn local_server_start(
        &self,
        loops_override: Option<u8>,
    ) -> Result<LocalServerStatus> {
        ensure!(
            !self.demo,
            "local server controls are unavailable in offline mode"
        );
        if let Some(count) = loops_override {
            ensure!(
                (1..=4).contains(&count),
                "loop count must be between 1 and 4"
            );
        }
        let (probe_endpoint, configured, configured_loops) = resolved_endpoint(&self.database);
        let already_managed = {
            let mut inner = self.local_server.lock().expect("local server state");
            let _ = inner.reap_exited();
            if inner.starting {
                bail!("llama.cpp server is already starting");
            }
            inner.child.is_some()
        };
        if optimal_providers::probe_local_endpoint(&probe_endpoint).await {
            return Ok(LocalServerStatus {
                state: LocalServerState::Running,
                endpoint: probe_endpoint,
                managed: already_managed,
                configured,
                loops: loops_override.or(configured_loops),
                error: None,
            });
        }
        let config = load_config(&self.database)?.with_context(|| {
            format!(
                "Configure {} with binary and model paths to start llama-server.",
                config_path(&self.database)
                    .map_or_else(|| CONFIG_FILE.into(), |path| path.display().to_string())
            )
        })?;
        ensure!(
            config.binary.is_file(),
            "llama-server binary not found: {}",
            config.binary.display()
        );
        ensure!(
            config.model.is_file(),
            "model file not found: {}",
            config.model.display()
        );
        let endpoint = config.endpoint()?;
        let args = config.build_args(loops_override)?;
        let selected_loops = loops_override.or(config.loops);
        let profile_dir = self
            .database
            .path()
            .parent()
            .context("profile directory unavailable")?;
        let stdout = open_log(profile_dir, "llamacpp.log")?;
        let stderr = open_log(profile_dir, "llamacpp.err")?;
        let mut command = Command::new(&config.binary);
        command
            .args(&args)
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(stderr);
        if let Some(parent) = config.binary.parent() {
            command.current_dir(parent);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let child = command
            .spawn()
            .with_context(|| format!("could not launch {}", config.binary.display()))?;
        {
            let mut inner = self.local_server.lock().expect("local server state");
            inner.child = Some(child);
            inner.endpoint = Some(endpoint.clone());
            inner.loops = selected_loops;
            inner.starting = true;
            inner.last_error = None;
        }
        let deadline = time::Instant::now() + START_TIMEOUT;
        loop {
            if self.stop_requested.is_cancelled() {
                self.stop_managed_local_server();
                bail!("service is shutting down");
            }
            {
                let mut inner = self.local_server.lock().expect("local server state");
                if let Some(message) = inner.reap_exited() {
                    inner.last_error = Some(message.clone());
                    bail!("{message}; inspect llamacpp.err in your profile directory");
                }
                if inner.child.is_none() {
                    bail!("llama.cpp server start was stopped");
                }
            }
            if optimal_providers::probe_local_endpoint(&endpoint).await {
                let mut inner = self.local_server.lock().expect("local server state");
                inner.starting = false;
                inner.last_error = None;
                return Ok(LocalServerStatus {
                    state: LocalServerState::Running,
                    endpoint,
                    managed: true,
                    configured: true,
                    loops: selected_loops,
                    error: None,
                });
            }
            if time::Instant::now() >= deadline {
                let mut inner = self.local_server.lock().expect("local server state");
                inner.stop_sync();
                let message =
                    "timed out waiting for llama-server to listen; inspect llamacpp.err".to_owned();
                inner.last_error = Some(message.clone());
                bail!("{message}");
            }
            time::sleep(POLL_INTERVAL).await;
        }
    }

    pub(super) async fn local_server_stop(&self) -> Result<LocalServerStatus> {
        let (default_endpoint, configured, configured_loops) = resolved_endpoint(&self.database);
        let child = {
            let mut inner = self.local_server.lock().expect("local server state");
            let _ = inner.reap_exited();
            inner.starting = false;
            inner.child.take()
        };
        if let Some(mut child) = child {
            tokio::task::spawn_blocking(move || {
                let _ = child.kill();
                let _ = child.wait();
            })
            .await?;
            let mut inner = self.local_server.lock().expect("local server state");
            inner.last_error = None;
            return Ok(LocalServerStatus {
                state: LocalServerState::Stopped,
                endpoint: inner.endpoint.clone().unwrap_or(default_endpoint),
                managed: false,
                configured,
                loops: inner.loops.or(configured_loops),
                error: None,
            });
        }
        if optimal_providers::probe_local_endpoint(&default_endpoint).await {
            bail!(
                "llama-server at {default_endpoint} was started outside Optimal; stop it there instead."
            );
        }
        Ok(LocalServerStatus {
            state: LocalServerState::Stopped,
            endpoint: default_endpoint,
            managed: false,
            configured,
            loops: configured_loops,
            error: None,
        })
    }

    pub(super) fn stop_managed_local_server(&self) {
        self.local_server
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .stop_sync();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_rejects_non_loopback_hosts_and_invalid_loops() {
        let base = |host: &str, loops: Option<u8>| LocalServerConfig {
            binary: PathBuf::from("llama-server"),
            model: PathBuf::from("model.gguf"),
            alias: "dory".into(),
            host: host.into(),
            port: 8080,
            ngl: 999,
            ctx_size: 32768,
            parallel: 1,
            flash_attn: true,
            no_context_shift: true,
            jinja: true,
            reasoning: true,
            temp: Some(1.0),
            top_p: Some(0.95),
            top_k: Some(0),
            min_p: Some(0.0),
            repeat_penalty: Some(1.0),
            loops,
            kv_cache_mode: Some("per_loop".into()),
            extra_args: Vec::new(),
        };

        assert!(base("0.0.0.0", Some(2)).endpoint().is_err());
        assert!(base("192.168.1.10", Some(2)).build_args(None).is_err());
        assert!(base("127.0.0.1", Some(0)).build_args(None).is_err());
        assert!(base("127.0.0.1", Some(5)).build_args(None).is_err());

        let args = base("127.0.0.1", Some(2)).build_args(Some(4)).unwrap();
        assert_eq!(
            base("127.0.0.1", Some(2)).endpoint().unwrap(),
            DEFAULT_ENDPOINT
        );
        assert!(args.windows(2).any(|pair| {
            pair[0] == "--override-kv"
                && pair[1] == "dory2.num_loops=int:4,dory2.recurrent_kv_cache_mode=str:per_loop"
        }));
    }
}
