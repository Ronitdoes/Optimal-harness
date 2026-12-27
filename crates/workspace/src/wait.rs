use super::{Error, Result, processes::ProcessRegistry};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio_util::sync::CancellationToken;

pub(super) enum WaitTarget {
    Port {
        host: String,
        port: u16,
    },
    Http {
        url: String,
        expected_status: u16,
    },
    Sleep {
        duration_ms: u64,
    },
    ProcessExit {
        session_id: String,
    },
    LogMatch {
        session_id: String,
        pattern: String,
        stream: String,
    },
}

pub(super) struct WaitParams {
    pub(super) target: WaitTarget,
    pub(super) timeout_ms: u64,
    pub(super) poll_interval_ms: u64,
    pub(super) session_id: Option<String>,
}

fn session_exited_result(
    kind: &'static str,
    session_id: &str,
    code: Option<u32>,
    tail: String,
    started: Instant,
) -> Value {
    let mut result = json!({
        "kind": kind,
        "session_id": session_id,
        "exited": true,
        "exit_code": code,
        "logs": tail,
        "elapsed_ms": u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    });
    if kind == "sleep" {
        result["waited"] = json!(false);
    } else {
        result["ready"] = json!(false);
    }
    result
}

pub(super) async fn execute(
    processes: &ProcessRegistry,
    params: WaitParams,
    cancel: &CancellationToken,
) -> Result<Value> {
    let started = Instant::now();
    if let WaitTarget::Sleep { duration_ms } = params.target {
        let deadline = started + Duration::from_millis(duration_ms);
        let poll = Duration::from_millis(params.poll_interval_ms.clamp(10, 250));
        loop {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            if let Some(session_id) = &params.session_id
                && let Some((code, tail)) = processes.snapshot_exit(session_id)?
            {
                return Ok(session_exited_result(
                    "sleep", session_id, code, tail, started,
                ));
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(json!({
                    "kind": "sleep",
                    "waited": true,
                    "elapsed_ms": u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                }));
            }
            let remaining = deadline.saturating_duration_since(now);
            let step = if params.session_id.is_some() {
                remaining.min(poll)
            } else {
                remaining
            };
            tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(Error::Cancelled),
                () = tokio::time::sleep(step) => {}
            }
        }
    }

    let deadline = started + Duration::from_millis(params.timeout_ms);
    let poll = Duration::from_millis(params.poll_interval_ms);
    let regex = match &params.target {
        WaitTarget::LogMatch { pattern, .. } => Some(
            regex::RegexBuilder::new(pattern)
                .size_limit(2 * 1024 * 1024)
                .build()
                .map_err(|err| Error::InvalidSearchPattern(err.to_string()))?,
        ),
        _ => None,
    };
    let client = if matches!(params.target, WaitTarget::Http { .. }) {
        Some(
            reqwest::Client::builder()
                .timeout(Duration::from_millis(params.poll_interval_ms.max(2000)))
                .build()
                .map_err(|error| Error::scope(None, error.to_string()))?,
        )
    } else {
        None
    };

    let mut attempts = 0u64;
    let mut last_error;

    loop {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if let Some(session_id) = &params.session_id
            && !matches!(
                params.target,
                WaitTarget::ProcessExit { .. } | WaitTarget::LogMatch { .. }
            )
            && let Some((code, tail)) = processes.snapshot_exit(session_id)?
        {
            let kind = match &params.target {
                WaitTarget::Port { .. } => "port",
                WaitTarget::Http { .. } => "http",
                WaitTarget::Sleep { .. } => "sleep",
                WaitTarget::ProcessExit { .. } => "process_exit",
                WaitTarget::LogMatch { .. } => "log_match",
            };
            return Ok(session_exited_result(kind, session_id, code, tail, started));
        }

        attempts += 1;
        let step_timeout = Duration::from_millis(1500).min(
            deadline
                .saturating_duration_since(Instant::now())
                .max(Duration::from_millis(50)),
        );
        match &params.target {
            WaitTarget::ProcessExit { session_id } => {
                if let Some((code, tail)) = processes.snapshot_exit(session_id)? {
                    return Ok(json!({
                        "kind": "process_exit",
                        "session_id": session_id,
                        "exited": true,
                        "exit_code": code,
                        "logs": tail,
                        "attempts": attempts,
                        "elapsed_ms": u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                    }));
                }
                last_error = Some(format!("session '{session_id}' is still running"));
            }
            WaitTarget::LogMatch {
                session_id, stream, ..
            } => {
                let (exited, matches, tail) = processes.snapshot_log_match(
                    session_id,
                    stream,
                    regex.as_ref().expect("compiled regex"),
                )?;
                if !matches.is_empty() {
                    return Ok(json!({
                        "kind": "log_match",
                        "session_id": session_id,
                        "matched": true,
                        "matches": matches,
                        "exited": exited.is_some(),
                        "exit_code": exited.flatten(),
                        "attempts": attempts,
                        "elapsed_ms": u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                    }));
                }
                if let Some(code) = exited {
                    return Ok(json!({
                        "kind": "log_match",
                        "session_id": session_id,
                        "matched": false,
                        "exited": true,
                        "exit_code": code,
                        "logs": tail,
                        "attempts": attempts,
                        "elapsed_ms": u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                    }));
                }
                last_error = Some(format!("pattern not yet seen in session '{session_id}'"));
            }
            WaitTarget::Port { host, port } => {
                let probe = tokio::select! {
                    biased;
                    () = cancel.cancelled() => return Err(Error::Cancelled),
                    res = tokio::time::timeout(step_timeout, TcpStream::connect((host.as_str(), *port))) => res,
                };
                match probe {
                    Ok(Ok(_stream)) => {
                        return Ok(json!({
                            "kind": "port",
                            "host": host,
                            "port": port,
                            "ready": true,
                            "attempts": attempts,
                            "elapsed_ms": u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                        }));
                    }
                    Ok(Err(err)) if err.kind() == std::io::ErrorKind::ConnectionRefused => {
                        last_error = Some(format!("connection refused ({err})"));
                    }
                    Ok(Err(err)) => last_error = Some(err.to_string()),
                    Err(_) => last_error = Some("connection timed out".into()),
                }
            }
            WaitTarget::Http {
                url,
                expected_status,
            } => {
                let req = client.as_ref().expect("http client").get(url);
                let probe = tokio::select! {
                    biased;
                    () = cancel.cancelled() => return Err(Error::Cancelled),
                    res = tokio::time::timeout(step_timeout, req.send()) => res,
                };
                match probe {
                    Ok(Ok(resp)) if resp.status().as_u16() == *expected_status => {
                        return Ok(json!({
                            "kind": "http",
                            "url": url,
                            "status_code": resp.status().as_u16(),
                            "ready": true,
                            "attempts": attempts,
                            "elapsed_ms": u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                        }));
                    }
                    Ok(Ok(resp)) => {
                        last_error = Some(format!(
                            "expected HTTP status {expected_status}, got {}",
                            resp.status().as_u16()
                        ));
                    }
                    Ok(Err(err)) => last_error = Some(err.to_string()),
                    Err(_) => last_error = Some("HTTP request timed out".into()),
                }
            }
            WaitTarget::Sleep { .. } => unreachable!(),
        }

        let now = Instant::now();
        if now >= deadline {
            let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            let detail = last_error.unwrap_or_else(|| "timed out".into());
            let prefix = match &params.target {
                WaitTarget::ProcessExit { .. } => "Timed out waiting for process exit",
                WaitTarget::LogMatch { .. } => "Timed out waiting for log match",
                _ => "Timed out waiting for readiness",
            };
            return Err(Error::WaitTimeout(format!(
                "{prefix}: {detail} (attempts={attempts}, elapsed_ms={elapsed_ms})"
            )));
        }
        let sleep_for = poll.min(deadline.saturating_duration_since(now));
        tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(Error::Cancelled),
            () = tokio::time::sleep(sleep_for) => {}
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::runner::ShellInvocation;

    #[tokio::test]
    async fn sleep_exits_early_when_watched_session_has_exited() {
        let dir = tempfile::tempdir().unwrap();
        let registry = ProcessRegistry::new();
        let started = registry
            .start(
                None,
                dir.path(),
                ".",
                ShellInvocation::Cmd {
                    command: "echo bye & exit /b 7",
                    unicode: false,
                },
                false,
            )
            .unwrap();
        let id = started["session_id"].as_str().unwrap().to_owned();
        let deadline = Instant::now() + Duration::from_secs(5);
        while registry.has_running() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(!registry.has_running());
        let before = Instant::now();
        let result = execute(
            &registry,
            WaitParams {
                target: WaitTarget::Sleep { duration_ms: 5000 },
                timeout_ms: 5000,
                poll_interval_ms: 25,
                session_id: Some(id.clone()),
            },
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert!(before.elapsed() < Duration::from_millis(1000));
        assert_eq!(result["kind"], "sleep");
        assert_eq!(result["session_id"], id);
        assert_eq!(result["exited"], true);
        assert_eq!(result["exit_code"], 7);
        assert_eq!(result["waited"], false);
        assert!(result["logs"].as_str().unwrap_or_default().contains("bye"));
    }

    #[tokio::test]
    async fn waits_for_process_exit_and_log_match() {
        let dir = tempfile::tempdir().unwrap();
        let registry = ProcessRegistry::new();
        let started = registry
            .start(
                None,
                dir.path(),
                ".",
                ShellInvocation::Cmd {
                    command: "echo READY-TOKEN & ping -n 2 127.0.0.1 >nul & exit /b 3",
                    unicode: false,
                },
                false,
            )
            .unwrap();
        let id = started["session_id"].as_str().unwrap().to_owned();
        let matched = execute(
            &registry,
            WaitParams {
                target: WaitTarget::LogMatch {
                    session_id: id.clone(),
                    pattern: "READY-TOKEN".into(),
                    stream: "stdout".into(),
                },
                timeout_ms: 5000,
                poll_interval_ms: 50,
                session_id: None,
            },
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(matched["matched"], true);
        assert!(
            matched["matches"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v.as_str().unwrap_or("").contains("READY-TOKEN"))
        );
        let exited = execute(
            &registry,
            WaitParams {
                target: WaitTarget::ProcessExit {
                    session_id: id.clone(),
                },
                timeout_ms: 5000,
                poll_interval_ms: 50,
                session_id: None,
            },
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(exited["exited"], true);
        assert_eq!(exited["exit_code"], 3);
    }
}
