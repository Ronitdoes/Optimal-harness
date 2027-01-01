use super::*;

#[cfg(feature = "desktop")]
#[derive(serde::Serialize)]
pub struct RunStatus {
    active: bool,
    state: Option<RunState>,
    pending: Vec<crate::storage::sqlite::PendingApproval>,
}

impl Service {
    #[cfg(feature = "desktop")]
    pub async fn wait_run(&self, key: &SessionKey, timeout: Duration) -> Result<RunStatus> {
        let mut changes = self.changes.subscribe();
        let deadline = time::Instant::now() + timeout;
        loop {
            let (active, state, children) = {
                let live = self.live.lock().expect("service live state");
                let branch = live
                    .branches
                    .get(key)
                    .context("No run for this branch in this process")?;
                let children = branch
                    .activity
                    .subagents
                    .iter()
                    .flat_map(|child| child.approvals.iter().map(|approval| approval.id))
                    .collect::<Vec<_>>();
                (branch.activity.active, branch.activity.state, children)
            };
            let mut pending = Vec::new();
            if active && (state == Some(RunState::AwaitingApproval) || !children.is_empty()) {
                pending = self.database.pending().await?;
                pending.retain_mut(|p| {
                    if children.contains(&p.id) {
                        p.branch.clone_from(&key.branch);
                    }
                    p.session == key.session && p.branch == key.branch
                });
            }
            if !active
                || !pending.is_empty()
                || state == Some(RunState::WaitingForUser)
                || time::Instant::now() >= deadline
            {
                return Ok(RunStatus {
                    active,
                    state,
                    pending,
                });
            }
            let _ = time::timeout_at(deadline, changes.changed()).await;
        }
    }

    pub async fn new(database: Database, demo: bool) -> Result<Self> {
        if !database.is_fresh() {
            database.recover().await?;
        }
        Ok(Self {
            interactive: false,
            #[cfg(feature = "workspace")]
            control_display: Arc::default(),
            database,
            demo,
            live: Arc::default(),
            changes: tokio::sync::watch::channel(()).0,
            session_changes: Arc::default(),
            runs: TaskTracker::new(),
            run_slots: Arc::new(Semaphore::new(MAX_ACTIVE_RUNS)),
            stop_requested: CancellationToken::new(),
            local_server: Arc::default(),
        })
    }

    #[cfg(feature = "desktop")]
    pub fn local_client(&self) -> tokio::io::DuplexStream {
        let (client, peer) = tokio::io::duplex(64 * 1024);
        let service = self.clone();
        tokio::spawn(async move {
            let _ = service.connection(peer).await;
        });
        client
    }

    #[cfg(feature = "desktop")]
    pub fn desktop_activity(&self) -> (bool, bool) {
        let live = self.live.lock().expect("service live state");
        let pending = live.branches.values().any(|b| {
            b.activity.state == Some(RunState::AwaitingApproval)
                || b.activity
                    .subagents
                    .iter()
                    .any(|child| !child.approvals.is_empty())
        });
        let busy = live
            .branches
            .values()
            .any(|b| b.controls.is_some() || b.activity.active);
        let busy = busy || live.process_registries.values().any(|r| r.has_running());
        (busy || pending, pending)
    }

    #[cfg(feature = "desktop")]
    pub fn stop_background(&self) {
        let registries: Vec<_> = self
            .live
            .lock()
            .expect("service live state")
            .process_registries
            .values()
            .cloned()
            .collect();
        for registry in registries {
            registry.shutdown_all();
        }
        self.stop_managed_local_server();
    }

    pub async fn serve(&self, endpoint: Endpoint, shutdown: CancellationToken) -> Result<()> {
        self.serve_with_ready(endpoint, shutdown, || {}).await
    }

    pub async fn serve_with_ready(
        &self,
        endpoint: Endpoint,
        shutdown: CancellationToken,
        ready: impl FnOnce(),
    ) -> Result<()> {
        let mut listener = endpoint.bind()?;
        ready();
        let limit = Arc::new(Semaphore::new(64));
        let mut peers = JoinSet::new();
        let result = loop {
            tokio::select! {
                () = shutdown.cancelled() => break Ok(()),
                () = self.stop_requested.cancelled() => break Ok(()),
                Some(_) = peers.join_next(), if !peers.is_empty() => (),
                incoming = listener.accept() => {
                    let peer = match incoming {
                        Ok(peer) => peer,
                        Err(error) => break Err(error.into()),
                    };
                    let Ok(permit) = limit.clone().try_acquire_owned() else { continue };
                    let service = self.clone();
                    peers.spawn(async move {
                        let _permit = permit;
                        let _ = service.connection(peer).await;
                    });
                }
            }
        };
        peers.shutdown().await;
        {
            let mut live = self.live.lock().expect("service live state");
            live.stopping = true;
            for branch in live.branches.values() {
                if let Some(controls) = &branch.controls {
                    if branch.activity.state == Some(RunState::WaitingForUser) {
                        controls.input.suspend.cancel();
                    } else {
                        controls.cancellation.cancel();
                    }
                }
            }
        }
        self.runs.close();
        self.runs.wait().await;
        #[cfg(feature = "workspace")]
        {
            let browsers: Vec<_> = self
                .live
                .lock()
                .expect("service live state")
                .branches
                .values_mut()
                .filter_map(|branch| branch.browser_owner.take())
                .collect();
            for browser in browsers {
                browser.finish().await;
            }
        }
        result
    }

    pub(super) async fn connection<S>(&self, mut stream: S) -> io::Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let mut negotiated = false;
        let request = loop {
            let read = time::timeout(Duration::from_secs(6), wire::read::<Request>(&mut stream))
                .await
                .map_err(|_| {
                    io::Error::new(io::ErrorKind::TimedOut, "IPC request did not arrive")
                })?;
            match read.and_then(wire::version) {
                Ok(Request::Handshake) if !negotiated => {
                    wire::write(
                        &mut stream,
                        Frame::Protocol {
                            revision: wire::REVISION,
                        },
                    )
                    .await?;
                    negotiated = true;
                }
                Ok(Request::Handshake) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "duplicate IPC handshake",
                    ));
                }
                Ok(request) => break request,
                Err(error) if error.kind() != io::ErrorKind::InvalidData => return Err(error),
                Err(error) => {
                    return wire::write(
                        &mut stream,
                        Frame::Error {
                            message: error.to_string(),
                        },
                    )
                    .await;
                }
            }
        };
        let request = match request {
            Request::Shutdown => {
                let answer = self.prepare_shutdown().await;
                let stopping = answer.is_ok();
                let reply = wire::write(
                    &mut stream,
                    answer.unwrap_or_else(|error| Frame::Error {
                        message: error.to_string(),
                    }),
                )
                .await;
                if stopping {
                    self.stop_requested.cancel();
                }
                return reply;
            }
            Request::Subscribe { key, after } => {
                return self.feed(&mut stream, key, after, None).await;
            }
            Request::SubscribeWindow {
                key,
                after,
                around,
                limit,
            } => {
                return self
                    .feed(&mut stream, key, after.unwrap_or(-1), Some((around, limit)))
                    .await;
            }
            request => request,
        };
        let answer = self
            .request(request)
            .await
            .unwrap_or_else(|error| Frame::Error {
                message: error.to_string(),
            });
        if matches!(answer, Frame::Decision { .. } | Frame::Accepted) {
            self.changes.send_replace(());
        }
        wire::write(&mut stream, answer).await
    }
}
