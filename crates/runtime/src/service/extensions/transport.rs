use super::{
    mcp::{Endpoint, Server},
    *,
};
use anyhow::{Context, Result, bail, ensure};
use reqwest::{
    Client, StatusCode,
    header::{CONTENT_TYPE, HeaderValue},
};
use std::time::Duration;
use tokio::{
    fs::File,
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
};

const PROTOCOL: &str = "2025-06-18";
const MAX_FRAME_BYTES: usize = 512 * 1024;
const MAX_COMPUTER_FRAME_BYTES: usize = 8 * 1024 * 1024;
const MAX_MESSAGES: usize = 64;
const CLOSE_TIMEOUT: Duration = Duration::from_millis(500);

pub(super) enum Connection {
    Local {
        child: optimal_workspace::McpProcess,
        input: File,
        output: BufReader<File>,
        frame_limit: usize,
        directory: Option<tempfile::TempDir>,
    },
    Remote {
        client: Client,
        url: reqwest::Url,
        session: Option<HeaderValue>,
        version: Option<String>,
    },
}

impl Connection {
    async fn open(
        server: &Server,
        tracker: Option<&RunEditTracker>,
        cancel: &CancellationToken,
    ) -> Result<Self> {
        match &server.endpoint {
            Endpoint::Local { .. } | Endpoint::Bundled { .. } => {
                let tracker = tracker.cloned();
                let token = cancel.clone();
                let endpoint = server.endpoint.clone();
                let ((child, output, input), directory) = tokio::task::spawn_blocking(move || {
                    let (command, environment, tracker, directory) = match endpoint {
                        Endpoint::Bundled { profile } => {
                            let driver = bundled::prepare(&profile, tracker, &token)?;
                            (
                                driver.command,
                                driver.environment,
                                driver.tracker,
                                Some(driver.directory),
                            )
                        }
                        Endpoint::Local {
                            command,
                            environment,
                        } => (
                            command,
                            environment,
                            tracker.context("Missing project")?,
                            None,
                        ),
                        Endpoint::Remote { .. } => bail!("Expected local driver"),
                    };
                    let process = tracker.launch_mcp(
                        &command,
                        &environment,
                        directory.as_ref().map(|d| d.path()),
                        &token,
                    )?;
                    Ok::<_, anyhow::Error>((process, directory))
                })
                .await??;
                Ok(Self::Local {
                    child,
                    input: File::from_std(input),
                    output: BufReader::new(File::from_std(output)),
                    frame_limit: MAX_FRAME_BYTES,
                    directory,
                })
            }
            Endpoint::Remote { url, headers } => {
                let client = Client::builder()
                    .default_headers(headers.clone())
                    .redirect(reqwest::redirect::Policy::none())
                    .retry(reqwest::retry::never())
                    .build()?;
                Ok(Self::Remote {
                    client,
                    url: url.clone(),
                    session: None,
                    version: None,
                })
            }
        }
    }

    pub(super) async fn close(self) -> bool {
        match self {
            Self::Local {
                mut child,
                directory,
                ..
            } => tokio::task::spawn_blocking(move || {
                let stopped = child.stop();
                drop(child);
                let cleaned = directory.is_none_or(bundled::cleanup);
                stopped && cleaned
            })
            .await
            .unwrap_or(false),
            Self::Remote {
                client,
                url,
                session: Some(id),
                version,
            } => {
                let request = client.delete(url).header("Mcp-Session-Id", id).header(
                    "MCP-Protocol-Version",
                    version.as_deref().unwrap_or(PROTOCOL),
                );
                let _ = tokio::time::timeout(CLOSE_TIMEOUT, request.send()).await;
                true
            }
            _ => true,
        }
    }

    async fn exchange(&mut self, request: Value) -> Result<Value> {
        let id = &request["id"];
        match self {
            Self::Local {
                input,
                output,
                frame_limit,
                ..
            } => {
                write_line(input, &request).await?;
                if id.is_null() {
                    return Ok(Value::Null);
                }
                let mut reader = output.take(*frame_limit as u64 + 1);
                for _ in 0..MAX_MESSAGES {
                    let mut bytes = Vec::new();
                    reader.read_until(b'\n', &mut bytes).await?;
                    ensure!(
                        reader.limit() > 0 && bytes.last() == Some(&b'\n'),
                        "Incomplete MCP frame"
                    );
                    let msg: Value = serde_json::from_slice(&bytes)?;
                    if msg.get("method").is_some() && !msg["id"].is_null() {
                        let mut reply = json!({"jsonrpc":"2.0","id":msg["id"]});
                        if msg["method"] == "ping" {
                            reply["result"] = json!({})
                        } else {
                            reply["error"] = json!({"code":-32601,"message":"Method not supported"})
                        }
                        write_line(input, &reply).await?;
                    } else if let Some(response) = response(msg, id)? {
                        return Ok(response);
                    }
                }
                bail!("Too many notifications")
            }
            Self::Remote {
                client,
                url,
                session,
                version,
            } => {
                let mut post = client
                    .post(url.clone())
                    .header("Accept", "application/json, text/event-stream")
                    .json(&request);
                if let Some(session) = session.as_ref() {
                    post = post.header("Mcp-Session-Id", session.clone());
                }
                if let Some(version) = version.as_ref() {
                    post = post.header("MCP-Protocol-Version", version);
                }
                let res = post.send().await?;
                ensure!(res.status().is_success(), "MCP HTTP error");
                if id.is_null() {
                    ensure!(
                        res.status() == StatusCode::ACCEPTED
                            || res.status() == StatusCode::NO_CONTENT,
                        "Invalid notification response"
                    );
                    return Ok(Value::Null);
                }
                if request["method"] == "initialize"
                    && let Some(header) = res.headers().get("Mcp-Session-Id")
                {
                    ensure!((1..=1024).contains(&header.len()), "Invalid MCP session");
                    *session = Some(header.clone());
                }
                http_response(res, id).await
            }
        }
    }

    async fn initialize(&mut self) -> Result<()> {
        let response = self
            .exchange(json!({
                "jsonrpc":"2.0","id":1,"method":"initialize",
                "params":{"protocolVersion":PROTOCOL, "capabilities":{},
                    "clientInfo":{"name":"optimal","version":env!("CARGO_PKG_VERSION")}}
            }))
            .await?;
        let result = &response["result"];
        let protocol = result["protocolVersion"]
            .as_str()
            .context("No protocol version")?;
        ensure!(
            matches!(protocol, PROTOCOL | "2025-03-26" | "2024-11-05")
                && result["capabilities"]["tools"].is_object(),
            "Unsupported server"
        );
        if let Self::Remote { version, .. } = self {
            *version = Some(protocol.to_owned());
        }
        self.exchange(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .await?;
        Ok(())
    }
}

async fn write_line(input: &mut File, request: &Value) -> Result<()> {
    let mut line = serde_json::to_vec(request)?;
    ensure!(line.len() < MAX_FRAME_BYTES, "MCP request too large");
    line.push(b'\n');
    input.write_all(&line).await?;
    input.flush().await?;
    Ok(())
}

fn response(msg: Value, id: &Value) -> Result<Option<Value>> {
    ensure!(msg["jsonrpc"] == "2.0", "Invalid JSON-RPC version");
    if msg["method"].is_string() && msg.get("id").is_none() {
        return Ok(None);
    }
    ensure!(
        &msg["id"] == id
            && msg.get("method").is_none()
            && (msg["result"].is_object() ^ msg["error"].is_object()),
        "Unexpected MCP response"
    );
    Ok(Some(msg))
}

async fn http_response(mut res: reqwest::Response, id: &Value) -> Result<Value> {
    let mime = res
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|h| h.to_str().ok())
        .unwrap_or_default()
        .split(';')
        .next()
        .unwrap_or_default()
        .trim();
    let stream = mime.eq_ignore_ascii_case("text/event-stream");
    ensure!(
        stream || mime.eq_ignore_ascii_case("application/json"),
        "Unexpected MCP content type"
    );
    let mut bytes = Vec::new();
    let mut line_start = 0;
    let mut data = Vec::new();
    while let Some(chunk) = res.chunk().await? {
        ensure!(
            bytes.len() + chunk.len() <= MAX_FRAME_BYTES,
            "MCP response too large"
        );
        let start = bytes.len();
        bytes.extend_from_slice(&chunk);
        if !stream {
            continue;
        }
        for i in start..bytes.len() {
            if bytes[i] != b'\n' {
                continue;
            }
            let line = &bytes[line_start..i];
            line_start = i + 1;
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if let Some(payload) = line.strip_prefix(b"data:") {
                data.extend_from_slice(payload);
                data.push(b'\n');
            } else if line.is_empty() && !data.is_empty() {
                if let Some(message) = response(serde_json::from_slice(&data)?, id)? {
                    return Ok(message);
                }
                data.clear();
            }
        }
    }
    ensure!(!stream, "Incomplete event stream");
    response(serde_json::from_slice(&bytes)?, id)?.context("No response")
}

pub(super) enum Exchange<'a> {
    Once,
    List,
    Observe(&'a mut Option<Box<Connection>>),
    Act(Box<Connection>),
    Native(&'a mut Option<Box<Connection>>, u64, bool),
}

pub(super) fn cleanup_error() -> ToolOutcome {
    failed(
        ToolFailureCode::CleanupUnconfirmed,
        "MCP cleanup unconfirmed. Inspect the workspace before continuing.",
    )
}

pub(super) async fn request(
    server: &Server,
    tracker: Option<&RunEditTracker>,
    method: &str,
    params: Value,
    cancel: &CancellationToken,
    exchange: Exchange<'_>,
) -> Result<Value, ToolOutcome> {
    let deadline = tokio::time::Instant::now() + server.timeout;
    let interrupted = || ToolOutcome::Interrupted { result: None };
    let timeout = || failed(ToolFailureCode::CommandTimeout, "MCP request timed out.");
    let open_connection = async {
        let token = cancel.child_token();
        let open = Connection::open(server, tracker, &token);
        tokio::pin!(open);
        let opened = tokio::select! {
            biased;
            _ = cancel.cancelled() => {token.cancel();open.await},
            _ = tokio::time::sleep_until(deadline) => {token.cancel();open.await},
            result = &mut open => result,
        };
        opened.map_err(|_| {
            if cancel.is_cancelled() {
                interrupted()
            } else if token.is_cancelled() {
                timeout()
            } else if matches!(server.endpoint, Endpoint::Bundled { .. }) {
                failed(
                    ToolFailureCode::ProgramUnavailable,
                    "Could not start built-in computer use. Check that Optimal can write and run its driver in the profile folder.",
                )
            } else {
                failed(
                    ToolFailureCode::ProgramUnavailable,
                    "Cannot open MCP server. Check the profile configuration and executable.",
                )
            }
        })
    };
    let mut mutating =
        method == "tools/call" && !matches!(exchange, Exchange::Observe(_) | Exchange::List);
    let (mut connection, retain, id, continuing) = match exchange {
        Exchange::Act(connection) => (connection, None, 3, true),
        Exchange::Observe(slot) => (Box::new(open_connection.await?), Some(slot), 2, false),
        Exchange::Once | Exchange::List => (Box::new(open_connection.await?), None, 2, false),
        Exchange::Native(slot, id, action) => {
            mutating = action;
            match slot.take() {
                Some(connection) => (connection, Some(slot), id, true),
                None => (Box::new(open_connection.await?), Some(slot), id, false),
            }
        }
    };
    let mut sent = false;
    let operation = async {
        if !continuing {
            connection.initialize().await?;
        }
        if retain.is_some()
            && let Connection::Local { frame_limit, .. } = connection.as_mut()
        {
            *frame_limit = MAX_COMPUTER_FRAME_BYTES;
        }
        sent = true;
        connection
            .exchange(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .await
    };
    let result = tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(interrupted()),
        _ = tokio::time::sleep_until(deadline) => Err(timeout()),
        result = operation => result.map_err(|_| failed(ToolFailureCode::ScopeUnavailable,"MCP connection, initialization or response failed. Check the server configuration and protocol.")),
    };
    if sent && result.is_err() {
        let _ = tokio::time::timeout(
            CLOSE_TIMEOUT,
            connection.exchange(json!({
                "jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":id}
            })),
        )
        .await;
    }
    if let Some(slot) = retain
        && result
            .as_ref()
            .is_ok_and(|message| message["result"].is_object())
    {
        *slot = Some(connection);
    } else if !connection.close().await {
        return Err(cleanup_error());
    }
    match result {
        Err(_) if sent && mutating => Err(ToolOutcome::OutcomeUnknown),
        Err(error) => Err(error),
        Ok(mut message) if message["result"].is_object() => Ok(message["result"].take()),
        Ok(_) if sent && mutating => Err(ToolOutcome::OutcomeUnknown),
        Ok(_) => Err(failed(
            ToolFailureCode::InvalidArgument,
            "MCP server returned a JSON-RPC error.",
        )),
    }
}
