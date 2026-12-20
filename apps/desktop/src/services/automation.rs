use super::connection::Host;
use anyhow::{Context, Result, bail, ensure};
use optimal_runtime::{
    protocol::desktop::Request,
    service,
    storage::sqlite::{Event as JournalEvent, backup_database},
};
#[cfg(any(windows, test))]
use optimal_runtime::{
    protocol::desktop::{SessionKey, Start},
    service::Endpoint,
};
#[cfg(any(windows, test))]
use ring::hmac;
#[cfg(any(windows, test))]
use serde::Deserialize;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
#[cfg(any(windows, test))]
use tokio::io::{AsyncReadExt, AsyncWriteExt};
#[cfg(any(windows, test))]
use tokio_util::sync::CancellationToken;

#[cfg(any(windows, test))]
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Workflow {
    pub name: String,
    pub key: SessionKey,
    pub prompt: String,
    pub minutes: u32,
    pub next: u64,
    pub status: String,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(any(windows, test))]
impl Workflow {
    pub fn new(name: String, key: SessionKey, prompt: String, minutes: u32) -> Result<Self> {
        ensure!(
            !name.trim().is_empty() && !prompt.trim().is_empty(),
            "Enter a workflow name and prompt."
        );
        ensure!(
            name.len() <= 120 && prompt.len() <= 96000,
            "Workflow name or prompt is too long."
        );
        Ok(Self {
            name,
            key,
            prompt,
            minutes,
            next: now() + u64::from(minutes) * 60,
            status: "Ready".into(),
        })
    }
    fn request(&self) -> Request {
        Request::Start {
            key: self.key.clone(),
            input: Start::Prompt {
                text: self.prompt.clone(),
            },
        }
    }
}

pub(crate) struct Automation {
    #[cfg(any(windows, test))]
    file: PathBuf,
    decision_log_path: PathBuf,
    decision_log: Arc<Mutex<Option<fs::File>>>,
    #[cfg(any(windows, test))]
    jobs: Mutex<Vec<Workflow>>,
    #[cfg(any(windows, test))]
    api: Mutex<Option<CancellationToken>>,
    working: AtomicUsize,
}

impl Automation {
    pub fn load(dir: &Path) -> Result<Self> {
        #[cfg(any(windows, test))]
        let file = dir.join("workflows.json");
        #[cfg(any(windows, test))]
        let jobs = match fs::read(&file) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e.into()),
        };
        Ok(Self {
            #[cfg(any(windows, test))]
            file,
            decision_log_path: dir.join("automation-decisions.jsonl"),
            decision_log: Arc::default(),
            #[cfg(any(windows, test))]
            jobs: Mutex::new(jobs),
            #[cfg(any(windows, test))]
            api: Mutex::default(),
            working: AtomicUsize::new(0),
        })
    }
}

#[cfg(any(windows, test))]
impl Automation {
    pub fn workflows(&self) -> Vec<Workflow> {
        self.jobs.lock().unwrap().clone()
    }
    pub fn enabled(&self) -> bool {
        self.api
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|token| !token.is_cancelled())
    }
    pub fn busy(&self) -> bool {
        self.enabled()
            || self.working.load(Ordering::Acquire) > 0
            || self.jobs.lock().unwrap().iter().any(|j| j.minutes > 0)
    }
    fn change<T>(&self, f: impl FnOnce(&mut Vec<Workflow>) -> T) -> Result<T> {
        let mut jobs = self.jobs.lock().unwrap();
        let mut updated = jobs.clone();
        let value = f(&mut updated);
        let mut file = tempfile::NamedTempFile::new_in(self.file.parent().unwrap())?;
        serde_json::to_writer(&mut file, &updated)?;
        file.as_file().sync_all()?;
        file.persist(&self.file)?;
        *jobs = updated;
        Ok(value)
    }
    pub fn save(&self, job: Workflow) -> Result<()> {
        self.change(|jobs| {
            jobs.retain(|j| j.name != job.name);
            jobs.push(job);
        })
    }
    pub fn remove(&self, name: &str) -> Result<()> {
        self.change(|jobs| jobs.retain(|j| j.name != name))
    }
    #[cfg(windows)]
    pub fn start(host: &Arc<Host>) {
        let weak = Arc::downgrade(host);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(2)).await;
                let Some(host) = weak.upgrade() else { break };
                let time = now();
                let due = |j: &Workflow| j.minutes != 0 && j.next <= time;
                if !host.automation.jobs.lock().unwrap().iter().any(due) {
                    continue;
                }
                // Claim a single occurrence before dispatch. Never replay an overdue backlog.
                let Ok(batch) = host.automation.change(|jobs| {
                    let mut batch = Vec::new();
                    for j in jobs.iter_mut().filter(|j| due(j)) {
                        j.next = time + u64::from(j.minutes) * 60;
                        batch.push(j.clone());
                    }
                    batch
                }) else {
                    continue;
                };
                for j in batch {
                    let status = match host.exchange(j.request()).await {
                        Ok(_) => format!("Started at {time}"),
                        Err(e) => e.to_string(),
                    };
                    let _ = host.automation.change(|jobs| {
                        if let Some(job) = jobs
                            .iter_mut()
                            .find(|s| s.name == j.name && s.next == j.next)
                        {
                            job.status = status;
                        }
                    });
                }
            }
        });
    }
    pub fn disable(&self) {
        if let Some(cancel) = self.api.lock().unwrap().take() {
            cancel.cancel();
        }
    }
}

#[derive(Serialize)]
#[serde(untagged)]
enum Reply {
    Value(Value),
    Replay(Vec<JournalEvent<Box<serde_json::value::RawValue>>>),
}

#[cfg(any(windows, test))]
#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum Envelope {
    Result(Reply),
    Error(String),
}

impl Host {
    async fn exchange(&self, req: Request) -> Result<Value> {
        let reply = service::exchange(&mut self.service.local_client(), req).await?;
        Ok(serde_json::to_value(reply)?)
    }

    pub async fn execute(&self, body: Value, script: Option<&str>) -> Result<Value> {
        match self.dispatch(body, script).await? {
            Reply::Value(value) => Ok(value),
            Reply::Replay(events) => Ok(serde_json::to_value(events)?),
        }
    }

    #[cfg(any(windows, test))]
    async fn encoded_reply(&self, body: Value, id: &str) -> serde_json::Result<Vec<u8>> {
        let envelope = match self.dispatch(body, Some(id)).await {
            Ok(reply) => Envelope::Result(reply),
            Err(error) => Envelope::Error(error.to_string()),
        };
        serde_json::to_vec(&envelope)
    }

    async fn dispatch(&self, body: Value, script: Option<&str>) -> Result<Reply> {
        self.automation.working.fetch_add(1, Ordering::AcqRel);
        struct Guard<'a>(&'a AtomicUsize);
        impl Drop for Guard<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::AcqRel);
            }
        }
        let _guard = Guard(&self.automation.working);
        let parse_optional_i64 = |body: &Value, field: &str, default: i64| -> Result<i64> {
            match body.get(field) {
                None | Some(Value::Null) => Ok(default),
                Some(value) => value
                    .as_i64()
                    .with_context(|| format!("{field} must be an integer")),
            }
        };
        if body["type"] == "replay" {
            let session = body["session"].as_str().context("Missing session")?;
            let after = parse_optional_i64(&body, "after", 0)?;
            anyhow::ensure!(after >= 0, "the replay cursor must be nonnegative");
            return Ok(Reply::Replay(
                self.database.replay_raw(session, after).await?,
            ));
        }
        self.execute_value(body, script).await.map(Reply::Value)
    }

    async fn execute_value(&self, body: Value, script: Option<&str>) -> Result<Value> {
        let field = |key: &str| body[key].as_str().with_context(|| format!("Missing {key}"));
        let parse_optional_u64 = |body: &Value, field: &str, default: u64| -> Result<u64> {
            match body.get(field) {
                None | Some(Value::Null) => Ok(default),
                Some(value) => value
                    .as_u64()
                    .with_context(|| format!("{field} must be a nonnegative integer")),
            }
        };
        match field("type")? {
            #[cfg(feature = "bench")]
            "profile" => Ok(optimal_core::perf::snapshot()),
            #[cfg(any(windows, test))]
            "workflows" => Ok(serde_json::to_value(self.automation.workflows())?),
            #[cfg(any(windows, test))]
            "run_workflow" => {
                let name = field("name")?;
                let job = self
                    .automation
                    .workflows()
                    .into_iter()
                    .find(|j| j.name == name)
                    .context("Unknown workflow")?;
                self.exchange(job.request()).await
            }
            "providers" => Ok(serde_json::to_value(optimal_providers::list())?),
            "pending" => Ok(serde_json::to_value(self.database.pending().await?)?),
            "wait_run" => {
                let key = serde_json::from_value(body["key"].clone())?;
                let ms = parse_optional_u64(&body, "timeout_ms", 5000)?.min(5000);
                Ok(serde_json::to_value(
                    self.service
                        .wait_run(&key, Duration::from_millis(ms))
                        .await?,
                )?)
            }
            "backup" if script.is_none() => {
                backup_database(
                    self.directory.join("sessions.sqlite"),
                    field("destination")?,
                )
                .await?;
                Ok(json!({"backup":field("destination")?}))
            }
            "recover" if script.is_none() => {
                ensure!(
                    !self.service.desktop_activity().0,
                    "Finish active work before recovery."
                );
                self.database.recover().await?;
                Ok(json!("Session recovery complete"))
            }
            #[cfg(windows)]
            "clear_credential" if script.is_none() => {
                optimal_providers::credentials::clear_provider(field("provider")?)?;
                Ok(json!("Credential removed"))
            }
            "demo" => {
                let answer = crate::probes::demo::demo(
                    &mut optimal_core::session::MemorySessionStore::default(),
                )
                .await?;
                Ok(json!(answer))
            }
            "diagnostics" if script.is_none() => {
                let scratch = tempfile::tempdir()?;
                crate::probes::files::run(scratch.path())?;
                crate::probes::sqlite::run(scratch.path()).await?;
                tokio::time::timeout(Duration::from_secs(5), crate::probes::http::run()).await??;
                Ok(json!("File, SQLite, event and HTTP checks passed"))
            }
            _ => {
                let request: Request = serde_json::from_value(body)?;
                match &request {
                    Request::Shutdown
                    | Request::Handshake
                    | Request::Subscribe { .. }
                    | Request::SubscribeWindow { .. } => {
                        bail!("Use the desktop controls or replay for this action.")
                    }
                    #[cfg(all(windows, feature = "bench"))]
                    Request::Configure { configuration, .. }
                        if self.instance.starts_with("bench-")
                            && std::env::args().nth(1).as_deref() == Some("--automation-smoke")
                            && configuration.provider == "bench"
                            && !configuration.allow_shell
                            && !configuration.full_control => {}
                    Request::Configure { .. } | Request::DeleteSession { .. }
                        if script.is_some() =>
                    {
                        bail!("Manage sessions and permissions in Optimal.")
                    }
                    Request::Resolve { id, decision } => {
                        let entry = json!({"time":now(),"actor":script.unwrap_or("desktop"),"approval":id,"requested":decision});
                        let mut line = serde_json::to_vec(&entry)?;
                        line.push(b'\n');
                        let log_slot = self.automation.decision_log.clone();
                        let log_path = self.automation.decision_log_path.clone();
                        tokio::task::spawn_blocking(move || -> Result<()> {
                            let mut guard = log_slot.lock().unwrap();
                            if guard.is_none() {
                                let file = fs::OpenOptions::new()
                                    .append(true)
                                    .create(true)
                                    .open(&log_path)?;
                                *guard = Some(file);
                            }
                            let file = guard.as_mut().expect("opened decision log");
                            file.write_all(&line)?;
                            file.flush()?;
                            Ok(())
                        })
                        .await??;
                    }
                    _ => {}
                }
                self.exchange(request).await
            }
        }
    }

    #[cfg(any(windows, test))]
    pub fn enable(self: &Arc<Self>) -> Result<String> {
        let mut api = self.automation.api.lock().unwrap();
        ensure!(
            !api.as_ref().is_some_and(|t| !t.is_cancelled()),
            "Disable the current key first."
        );
        let name = format!("api-{}", self.instance);
        let mut listener = Endpoint::for_user(&name)?.bind()?;
        let mut bytes = zeroize::Zeroizing::new([0u8; 32]);
        getrandom::fill(&mut *bytes).map_err(|_| anyhow::anyhow!("Random key unavailable"))?;
        let key = Arc::new(hmac::Key::new(hmac::HMAC_SHA256, &*bytes));
        let id = Arc::new(format!(
            "{:02x?}",
            &ring::digest::digest(&ring::digest::SHA256, &*bytes).as_ref()[..8]
        ));
        let cancel = CancellationToken::new();
        *api = Some(cancel.clone());
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            let limit = Arc::new(tokio::sync::Semaphore::new(16));
            loop {
                let peer =
                    tokio::select! {_ = cancel.cancelled()=>break, peer=listener.accept()=>peer};
                let Ok(mut pipe) = peer else {
                    cancel.cancel();
                    break;
                };
                let Ok(permit) = limit.clone().try_acquire_owned() else {
                    continue;
                };
                let Some(host) = weak.upgrade() else { break };
                let (key, id, cancel) = (key.clone(), id.clone(), cancel.clone());
                tokio::spawn(async move {
                    let _permit = permit;
                    let start = tokio::select! {
                        _=cancel.cancelled()=>return,
                        start=tokio::time::timeout(Duration::from_secs(5),authenticate(&mut pipe,&key))=>start,
                    };
                    let Ok(Ok((challenge, persistent, first_body))) = start else {
                        return;
                    };
                    if cancel.is_cancelled() {
                        return;
                    }
                    if !persistent {
                        let Ok(encoded) = host.encoded_reply(first_body, &id).await else {
                            return;
                        };
                        let _ = tokio::time::timeout(Duration::from_secs(10), async {
                            pipe.write_all(&encoded).await?;
                            pipe.write_all(b"\n").await?;
                            pipe.flush().await
                        })
                        .await;
                        return;
                    }
                    let mut next_body = Some(first_body);
                    let mut seq = 1u64;
                    loop {
                        let body = match next_body.take() {
                            Some(body) => body,
                            None => {
                                let frame = tokio::select! {
                                    _=cancel.cancelled()=>return,
                                    frame=tokio::time::timeout(Duration::from_secs(60),read_persistent(&mut pipe,&key,&challenge,seq))=>frame,
                                };
                                seq = seq.saturating_add(1);
                                match frame {
                                    Ok(Ok(Some(body))) => body,
                                    _ => return,
                                }
                            }
                        };
                        if cancel.is_cancelled() {
                            return;
                        }
                        let Ok(encoded) = host.encoded_reply(body, &id).await else {
                            return;
                        };
                        let written = tokio::time::timeout(Duration::from_secs(10), async {
                            let len = u32::try_from(encoded.len()).context("Response too large")?;
                            pipe.write_u32(len).await?;
                            pipe.write_all(&encoded).await?;
                            pipe.flush().await?;
                            Ok::<_, anyhow::Error>(())
                        })
                        .await;
                        if !matches!(written, Ok(Ok(()))) {
                            return;
                        }
                    }
                });
            }
        });
        Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
    }
}

#[cfg(any(windows, test))]
const PERSISTENT_FLAG: u32 = 1 << 31;

#[cfg(any(windows, test))]
async fn authenticate(
    pipe: &mut (impl AsyncReadExt + AsyncWriteExt + Unpin),
    key: &hmac::Key,
) -> Result<([u8; 32], bool, Value)> {
    let mut challenge = [0u8; 32];
    getrandom::fill(&mut challenge).map_err(|_| anyhow::anyhow!("Challenge unavailable"))?;
    pipe.write_all(&challenge).await?;
    pipe.flush().await?;
    let header = pipe.read_u32().await?;
    let persistent = (header & PERSISTENT_FLAG) != 0;
    let len = (header & !PERSISTENT_FLAG) as usize;
    ensure!((1..=1024 * 1024).contains(&len), "Invalid packet size");
    let mut signature = [0u8; 32];
    pipe.read_exact(&mut signature).await?;
    let mut signed = Vec::with_capacity(32 + usize::from(persistent) * 8 + len);
    signed.extend_from_slice(&challenge);
    if persistent {
        signed.extend_from_slice(&0u64.to_be_bytes());
    }
    let body_start = signed.len();
    signed.resize(body_start + len, 0);
    pipe.read_exact(&mut signed[body_start..]).await?;
    hmac::verify(key, &signed, &signature).map_err(|_| anyhow::anyhow!("Invalid signature"))?;
    Ok((
        challenge,
        persistent,
        serde_json::from_slice(&signed[body_start..])?,
    ))
}

#[cfg(any(windows, test))]
async fn read_persistent(
    pipe: &mut (impl AsyncReadExt + Unpin),
    key: &hmac::Key,
    challenge: &[u8; 32],
    seq: u64,
) -> Result<Option<Value>> {
    let header = match pipe.read_u32().await {
        Ok(header) => header,
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    ensure!(header & PERSISTENT_FLAG == 0, "Invalid persistent frame");
    let len = header as usize;
    ensure!((1..=1024 * 1024).contains(&len), "Invalid packet size");
    let mut signature = [0u8; 32];
    pipe.read_exact(&mut signature).await?;
    let mut signed = Vec::with_capacity(40 + len);
    signed.extend_from_slice(challenge);
    signed.extend_from_slice(&seq.to_be_bytes());
    signed.resize(40 + len, 0);
    pipe.read_exact(&mut signed[40..]).await?;
    hmac::verify(key, &signed, &signature).map_err(|_| anyhow::anyhow!("Invalid signature"))?;
    Ok(Some(serde_json::from_slice(&signed[40..])?))
}

#[cfg(all(windows, feature = "bench"))]
pub async fn benchmark() -> Result<()> {
    use super::connection::Connection;
    if std::env::var_os("OPTIMAL_PROFILE").is_some() {
        optimal_core::perf::enable();
    }
    let name = format!("bench-{}", std::process::id());
    let dir = tempfile::tempdir()?;
    let host = Connection::new(name.clone(), Some(dir.path().to_owned()), false)
        .await?
        .0;
    let key = host.enable()?;
    let pipe = Endpoint::for_user(&format!("api-{name}"))?;
    println!(
        "{}",
        json!({"pipe":pipe.pipe_name(),"key":key,"wait_run":true,"persistent":true})
    );
    std::io::stdout().flush()?;
    tokio::task::spawn_blocking(|| std::io::stdin().read_line(&mut String::new())).await??;
    host.automation.disable();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::connection::Connection;
    use super::*;

    #[tokio::test]
    async fn offline_chat_without_workspace_survives_restart() {
        let dir = tempfile::tempdir().unwrap();
        let open = || Connection::new("offline".into(), Some(dir.path().join("profile")), true);
        let host = open().await.unwrap().0;
        let config = json!({"type":"configure","session":"preview","configuration":{
            "workspace":"","model":"optimal/demo","allow_write":false,
            "allow_shell":false,"protected":[]
        }});
        #[cfg(unix)]
        {
            let mut unsupported = config.clone();
            unsupported["configuration"]["workspace"] = json!(dir.path());
            unsupported["configuration"]["allow_shell"] = json!(true);
            assert!(host.execute(unsupported, None).await.is_err());
        }
        host.execute(config, None).await.unwrap();
        let key = json!({"session":"preview","branch":"main"});
        host.execute(
            json!({"type":"start","key":key,
            "input":{"mode":"prompt","text":"Check the service connection."}}),
            None,
        )
        .await
        .unwrap();
        let status = host
            .execute(json!({"type":"wait_run","key":key}), None)
            .await
            .unwrap();
        assert_eq!(status["active"], false);
        assert_eq!(status["pending"], json!([]));
        let query = json!({"type":"replay","session":"preview"});
        let events = host.execute(query.clone(), None).await.unwrap();
        assert!(events.to_string().contains("The service is connected."));
        drop(host);
        let reopened = open().await.unwrap().0;
        assert_eq!(reopened.execute(query, None).await.unwrap(), events);
        let backup = dir.path().join("backup.sqlite");
        reopened
            .execute(json!({"type":"backup","destination":backup}), None)
            .await
            .unwrap();
        let copy = optimal_runtime::storage::sqlite::Database::open_existing(&backup)
            .await
            .unwrap();
        assert!(!copy.replay("preview", 0).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn authenticated_request_and_revocation() {
        let dir = tempfile::tempdir().unwrap();
        let name = format!("auth-{}", std::process::id());
        let host = Connection::new(name.clone(), Some(dir.path().join("profile")), true)
            .await
            .unwrap()
            .0;
        assert!(!host.automation.busy());
        let key = host.enable().unwrap();
        let endpoint = Endpoint::for_user(&format!("api-{name}")).unwrap();
        let bytes: Vec<_> = (0..64)
            .step_by(2)
            .map(|i| u8::from_str_radix(&key[i..i + 2], 16).unwrap())
            .collect();
        for valid in [true, false] {
            let mut client = endpoint.connect().await.unwrap();
            let mut nonce = [0; 32];
            client.read_exact(&mut nonce).await.unwrap();
            let body = br#"{"type":"list"}"#;
            let mut data = nonce.to_vec();
            data.extend_from_slice(body);
            let key = hmac::Key::new(hmac::HMAC_SHA256, if valid { &bytes } else { &[0; 32] });
            client.write_u32(body.len() as u32).await.unwrap();
            client
                .write_all(hmac::sign(&key, &data).as_ref())
                .await
                .unwrap();
            client.write_all(body).await.unwrap();
            let mut answer = String::new();
            let _ =
                tokio::time::timeout(Duration::from_secs(3), client.read_to_string(&mut answer))
                    .await
                    .unwrap();
            if valid {
                assert!(answer.contains("sessions"), "{answer}");
            } else {
                assert!(answer.is_empty());
            }
        }
        assert!(host.automation.busy());
        host.automation.disable();
        assert!(!host.automation.enabled());
    }

    #[tokio::test]
    async fn persistent_pipe_reuses_connection_and_rejects_replayed_sequence() {
        let dir = tempfile::tempdir().unwrap();
        let name = format!("persist-{}", std::process::id());
        let host = Connection::new(name.clone(), Some(dir.path().join("profile")), true)
            .await
            .unwrap()
            .0;
        let key_hex = host.enable().unwrap();
        let endpoint = Endpoint::for_user(&format!("api-{name}")).unwrap();
        let key_bytes: Vec<_> = (0..64)
            .step_by(2)
            .map(|i| u8::from_str_radix(&key_hex[i..i + 2], 16).unwrap())
            .collect();
        let key = hmac::Key::new(hmac::HMAC_SHA256, &key_bytes);

        let mut client = endpoint.connect().await.unwrap();
        let mut nonce = [0u8; 32];
        client.read_exact(&mut nonce).await.unwrap();

        let body = br#"{"type":"list"}"#;
        let send_seq = |seq: u64, first: bool| {
            let mut signed = Vec::with_capacity(40 + body.len());
            signed.extend_from_slice(&nonce);
            signed.extend_from_slice(&seq.to_be_bytes());
            signed.extend_from_slice(body);
            let sig = hmac::sign(&key, &signed);
            let header = if first {
                PERSISTENT_FLAG | body.len() as u32
            } else {
                body.len() as u32
            };
            (header, sig)
        };

        for (seq, first) in [(0, true), (1, false)] {
            let (header, sig) = send_seq(seq, first);
            client.write_u32(header).await.unwrap();
            client.write_all(sig.as_ref()).await.unwrap();
            client.write_all(body).await.unwrap();
            client.flush().await.unwrap();
            let resp_len = client.read_u32().await.unwrap() as usize;
            let mut resp = vec![0u8; resp_len];
            client.read_exact(&mut resp).await.unwrap();
            assert!(String::from_utf8_lossy(&resp).contains("sessions"));
        }

        // Replaying sequence 1 when server expects sequence 2 must terminate the pipe.
        let (header, sig) = send_seq(1, false);
        client.write_u32(header).await.unwrap();
        client.write_all(sig.as_ref()).await.unwrap();
        client.write_all(body).await.unwrap();
        client.flush().await.unwrap();
        let mut trailing = [0u8; 1];
        let closed = tokio::time::timeout(Duration::from_secs(3), client.read(&mut trailing))
            .await
            .unwrap();
        assert!(matches!(closed, Ok(0) | Err(_)), "{closed:?}");
        host.automation.disable();
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn wait_run_observes_manual_approval_and_completion() {
        let dir = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let host = Connection::new("wait-test".into(), Some(dir.path().to_owned()), true)
            .await
            .unwrap()
            .0;
        let key = json!({"session":"wait","branch":"main"});
        let wait = json!({"type":"wait_run","key":key});
        assert!(host.execute(wait.clone(), None).await.is_err());
        let config = json!({"type":"configure","session":"wait","configuration":{
            "workspace":repo.path(),"model":"optimal/demo","allow_write":true,
            "allow_shell":false,"protected":[]
        }});
        host.execute(config, None).await.unwrap();
        host.execute(
            json!({"type":"start","key":key,
            "input":{"mode":"prompt","text":"Write the demo file"}}),
            None,
        )
        .await
        .unwrap();
        let status = host.execute(wait.clone(), Some("test")).await.unwrap();
        assert_eq!(status["active"], true);
        assert_eq!(status["pending"].as_array().unwrap().len(), 1);
        assert!(!repo.path().join("optimal-demo.txt").exists());
        let id = &status["pending"][0]["id"];
        host.execute(
            json!({"type":"resolve","id":id,"decision":"allow"}),
            Some("test"),
        )
        .await
        .unwrap();
        let status = host.execute(wait.clone(), Some("test")).await.unwrap();
        assert_eq!(status["active"], false);
        assert_eq!(status["pending"], json!([]));
        assert!(repo.path().join("optimal-demo.txt").is_file());
        assert_eq!(host.execute(wait, None).await.unwrap(), status);

        let events = host.database.replay("wait", 0).await.unwrap();
        assert!(!events.is_empty());
        for after in [0, events[0].sequence, events.last().unwrap().sequence] {
            let body = json!({"type":"replay","session":"wait","after":after});
            let expected =
                serde_json::to_value(host.database.replay("wait", after).await.unwrap()).unwrap();
            let encoded = host.encoded_reply(body.clone(), "test").await.unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&encoded).unwrap(),
                json!({"result":expected})
            );
            assert_eq!(host.execute(body, None).await.unwrap(), expected);
        }
        let invalid = json!({"type":"replay","session":"wait","after":-1});
        let encoded = host.encoded_reply(invalid, "test").await.unwrap();
        assert!(serde_json::from_slice::<Value>(&encoded).unwrap()["error"].is_string());
        for bad in [
            json!({"type":"replay","session":"wait","after":"not-a-number"}),
            json!({"type":"replay","session":"wait","after":1.5}),
            json!({"type":"wait_run","key":key,"timeout_ms":"fast"}),
            json!({"type":"wait_run","key":key,"timeout_ms":-5}),
        ] {
            let encoded = host.encoded_reply(bad, "test").await.unwrap();
            assert!(serde_json::from_slice::<Value>(&encoded).unwrap()["error"].is_string());
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn scheduled_prompt_uses_existing_session_and_can_be_backed_up() {
        let dir = tempfile::tempdir().unwrap();
        let host = Connection::new("schedule-test".into(), Some(dir.path().to_owned()), true)
            .await
            .unwrap()
            .0;
        let config = json!({"type":"configure","session":"schedule","configuration":{
            "workspace":"","model":"optimal/demo","allow_write":false,"allow_shell":false,"protected":[]
        }});
        assert!(host.execute(config.clone(), Some("test")).await.is_err());
        host.execute(config, None).await.unwrap();
        let key = SessionKey {
            session: "schedule".into(),
            branch: "main".into(),
        };
        let mut job = Workflow::new("scheduled".into(), key, "Test".into(), 60).unwrap();
        job.next = 0;
        host.automation.save(job).unwrap();
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let events = host.database.replay("schedule", 0).await.unwrap();
                if events.iter().any(|e| e.kind == "message") && !host.service.desktop_activity().0
                {
                    assert_eq!(events.iter().filter(|e| e.kind == "run_started").count(), 1);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap();
        assert!(host.automation.workflows()[0].next > now());
        let dest = dir.path().join("snapshot.sqlite");
        let backup = json!({"type":"backup","destination":dest});
        host.execute(backup.clone(), None).await.unwrap();
        assert!(host.execute(backup, None).await.is_err());
        let copy = optimal_runtime::storage::sqlite::Database::open_existing(&dest)
            .await
            .unwrap();
        assert!(!copy.replay("schedule", 0).await.unwrap().is_empty());
        let answer = host.execute(json!({"type":"demo"}), None).await.unwrap();
        assert!(answer.as_str().unwrap().contains("27"));
        host.execute(json!({"type":"diagnostics"}), None)
            .await
            .unwrap();
    }

    #[test]
    fn only_scheduled_workflows_keep_the_app_alive() {
        let dir = tempfile::tempdir().unwrap();
        let jobs = Automation::load(dir.path()).unwrap();
        let key = SessionKey {
            session: "example".into(),
            branch: "main".into(),
        };
        let mut job = Workflow::new("daily".into(), key, "Test".into(), 0).unwrap();
        jobs.save(job.clone()).unwrap();
        assert!(!jobs.busy());
        job.minutes = 1440;
        jobs.save(job).unwrap();
        let jobs = Automation::load(dir.path()).unwrap();
        assert!(jobs.busy());
        assert_eq!(jobs.workflows().len(), 1);
        jobs.remove("daily").unwrap();
        assert!(!jobs.busy());
    }
}
