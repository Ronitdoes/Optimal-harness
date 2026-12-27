#[cfg(windows)]
use super::paths;
use super::{Error, Result};
use reqwest::{
    Method, Url,
    header::{HeaderMap, HeaderName, HeaderValue},
};
use serde_json::{Map, Value, json};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

pub(super) const DEFAULT_TIMEOUT_SECONDS: u64 = 30;
pub(super) const MAX_TIMEOUT_SECONDS: u64 = 120;
pub(super) const DEFAULT_MAX_BYTES: usize = 48 * 1024;
pub(super) const MAX_HTTP_BYTES: usize = 256 * 1024;

pub(super) struct HttpRequest {
    pub(super) method: Method,
    pub(super) url: Url,
    pub(super) headers: HeaderMap,
    pub(super) body: Option<Vec<u8>>,
    pub(super) timeout: Duration,
    pub(super) max_bytes: usize,
}

impl HttpRequest {
    pub(super) fn parse_headers(raw: Option<&str>) -> Result<HeaderMap> {
        let Some(raw) = raw else {
            return Ok(HeaderMap::new());
        };
        let obj: Map<String, Value> = serde_json::from_str(raw).map_err(|_| {
            Error::InvalidDetail("headers must be a JSON object with string values.")
        })?;
        Self::parse_header_map(obj)
    }

    pub(super) fn parse_headers_value(raw: Option<&Value>) -> Result<HeaderMap> {
        match raw {
            None => Ok(HeaderMap::new()),
            Some(Value::String(text)) => Self::parse_headers(Some(text)),
            Some(Value::Object(obj)) => Self::parse_header_map(obj.clone()),
            Some(_) => Err(Error::InvalidDetail(
                "headers must be a JSON object or a JSON object string with string values.",
            )),
        }
    }

    fn parse_header_map(obj: Map<String, Value>) -> Result<HeaderMap> {
        let mut headers = HeaderMap::new();
        for (name, val) in obj {
            let text = val.as_str().ok_or(Error::InvalidDetail(
                "headers must be a JSON object with string values.",
            ))?;
            let key = HeaderName::from_bytes(name.as_bytes()).map_err(|_| {
                Error::InvalidDetail("headers must contain valid HTTP header names and values.")
            })?;
            let value = if !text.is_ascii() {
                return Err(Error::InvalidDetail(
                    "HTTP header values must contain visible ASCII characters only.",
                ));
            } else {
                HeaderValue::from_str(text).map_err(|_| {
                    Error::InvalidDetail("headers must contain valid HTTP header names and values.")
                })?
            };
            headers.insert(key, value);
        }
        Ok(headers)
    }

    pub(super) fn parse_url(raw: &str) -> Result<Url> {
        let url = Url::parse(raw)
            .map_err(|_| Error::InvalidDetail("url must be a valid http:// or https:// URL."))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(Error::InvalidDetail(
                "url must be a valid http:// or https:// URL.",
            ));
        }
        Ok(url)
    }

    pub(super) fn parse_method(raw: &str) -> Result<Method> {
        match raw.to_ascii_uppercase().as_str() {
            "GET" => Ok(Method::GET),
            "POST" => Ok(Method::POST),
            "PUT" => Ok(Method::PUT),
            "PATCH" => Ok(Method::PATCH),
            "DELETE" => Ok(Method::DELETE),
            "HEAD" => Ok(Method::HEAD),
            _ => Err(Error::InvalidDetail(
                "method must be GET, POST, PUT, PATCH, DELETE, or HEAD.",
            )),
        }
    }

    #[cfg(windows)]
    pub(super) fn read_body_file(root: &paths::Root, path: &paths::Relative) -> Result<Vec<u8>> {
        let (_parent, file) = root.file(path).map_err(|error| match error {
            Error::Io(io) if io.kind() == std::io::ErrorKind::NotFound => Error::BodyFileNotFound,
            other => other,
        })?;
        paths::read(&file, paths::MAX_FILE)
    }
}

fn format_reqwest_error(err: &reqwest::Error, timeout: Duration) -> String {
    if err.is_timeout() {
        return format!("timed out after {}s ({err})", timeout.as_secs());
    }
    let mut parts = Vec::new();
    let prefix = if err.is_connect() {
        "connection failed"
    } else if err.is_request() {
        "request failed"
    } else {
        ""
    };
    let mut current: Option<&(dyn std::error::Error + 'static)> = std::error::Error::source(err);
    let mut depth = 0usize;
    while let Some(source) = current {
        if depth >= 6 {
            break;
        }
        let text = source.to_string();
        if !text.is_empty() && !parts.iter().any(|existing: &String| existing == &text) {
            parts.push(text);
        }
        current = source.source();
        depth += 1;
    }
    let message = if parts.is_empty() {
        err.to_string()
    } else if prefix.is_empty() {
        format!("{err}: {}", parts.join(": "))
    } else {
        format!("{prefix}: {}", parts.join(": "))
    };
    let lower = message.to_ascii_lowercase();
    if lower.contains("tls")
        || lower.contains("invalid content-type")
        || lower.contains("invalid peer certificate")
        || lower.contains("received corrupt message")
    {
        format!("{message} (if the server speaks plain HTTP, use http:// instead of https://)")
    } else {
        message
    }
}

pub(super) async fn execute(req: HttpRequest, cancel: &CancellationToken) -> Result<Value> {
    let started = Instant::now();
    let initial_url = req.url.clone();
    let mutating = !matches!(req.method, Method::GET | Method::HEAD);
    let cancelled = || {
        if mutating {
            Error::HttpOutcomeUnknown
        } else {
            Error::Cancelled
        }
    };
    let redirects = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let captured_redirects = redirects.clone();
    let redirect_policy = reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= 10 {
            return attempt.error("too many redirects");
        }
        if let Ok(mut list) = captured_redirects.lock() {
            list.push(json!({
                "status_code": attempt.status().as_u16(),
                "url": attempt.url().as_str(),
            }));
        }
        attempt.follow()
    });
    let client = reqwest::Client::builder()
        .timeout(req.timeout)
        .redirect(redirect_policy);
    let client = if mutating {
        client.retry(reqwest::retry::never())
    } else {
        client
    };
    let client = client
        .build()
        .map_err(|error| Error::HttpFailed(error.to_string()))?;

    let mut builder = client.request(req.method, req.url).headers(req.headers);
    if let Some(body) = req.body {
        builder = builder.body(body);
    }

    let request = builder
        .build()
        .map_err(|error| Error::HttpFailed(error.to_string()))?;
    let mut dispatched = false;
    let mut response = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(if dispatched { cancelled() } else { Error::Cancelled }),
        res = async {
            dispatched = true;
            client.execute(request).await
        } => res.map_err(|err| {
            let initial_connect = err.is_connect() && redirects.lock().is_ok_and(|chain| chain.is_empty());
            if mutating && !initial_connect {
                Error::HttpOutcomeUnknown
            } else {
                Error::HttpFailed(format_reqwest_error(&err, req.timeout))
            }
        })?,
    };

    let status_code = response.status().as_u16();
    let final_url = response.url().clone();
    let content_length = response.content_length();
    let mut resp_headers = Map::new();
    for (name, value) in response.headers() {
        if let Ok(text) = value.to_str() {
            let entry = resp_headers.entry(name.as_str().to_owned());
            match entry {
                serde_json::map::Entry::Vacant(slot) => {
                    slot.insert(Value::String(text.to_owned()));
                }
                serde_json::map::Entry::Occupied(mut slot) => {
                    let prev = std::mem::replace(slot.get_mut(), Value::Null);
                    let mut values = match prev {
                        Value::Array(items) => items,
                        other => vec![other],
                    };
                    values.push(Value::String(text.to_owned()));
                    *slot.get_mut() = Value::Array(values);
                }
            }
        }
    }

    let mut bytes = Vec::new();
    let mut truncated = false;
    loop {
        let chunk = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(cancelled()),
            res = response.chunk() => res.map_err(|err| {
                if mutating { Error::HttpOutcomeUnknown } else { Error::HttpFailed(err.to_string()) }
            })?,
        };
        let Some(chunk) = chunk else {
            break;
        };
        let remaining = req.max_bytes.saturating_sub(bytes.len());
        if chunk.len() > remaining {
            bytes.extend_from_slice(&chunk[..remaining]);
            truncated = true;
            break;
        }
        bytes.extend_from_slice(&chunk);
    }

    let body = String::from_utf8_lossy(&bytes).into_owned();
    let mut result = json!({
        "status_code": status_code,
        "headers": resp_headers,
        "body": body,
        "bytes": bytes.len(),
        "truncated": truncated,
        "elapsed_ms": u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    });
    if let Ok(list) = redirects.lock()
        && !list.is_empty()
    {
        result["final_url"] = json!(final_url.as_str());
        result["redirects"] = json!(*list);
    } else if final_url != initial_url {
        result["final_url"] = json!(final_url.as_str());
    }
    if truncated && let Some(total) = content_length {
        result["content_length"] = json!(total);
        result["omitted_bytes"] = json!(total.saturating_sub(bytes.len() as u64));
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn accepts_header_objects_json_strings_and_rejects_other_shapes() {
        let object = json!({"X-Test": "1"});
        let headers = HttpRequest::parse_headers_value(Some(&object)).unwrap();
        assert_eq!(headers.get("x-test").unwrap(), "1");
        let text = Value::String("{\"X-Other\":\"2\"}".into());
        let headers = HttpRequest::parse_headers_value(Some(&text)).unwrap();
        assert_eq!(headers.get("x-other").unwrap(), "2");
        assert!(HttpRequest::parse_headers_value(Some(&json!(["bad"]))).is_err());
        assert!(HttpRequest::parse_headers_value(Some(&json!({"X-Test": 1}))).is_err());
    }

    fn fixture_request(listener: &TcpListener, method: Method) -> HttpRequest {
        HttpRequest {
            method,
            url: Url::parse(&format!(
                "http://{}/fixture",
                listener.local_addr().unwrap()
            ))
            .unwrap(),
            headers: HeaderMap::new(),
            body: None,
            timeout: Duration::from_secs(5),
            max_bytes: 1024,
        }
    }

    fn failure(error: Error) -> optimal_core::tools::ToolOutcome {
        #[cfg(windows)]
        return error.tool_failure();
        #[cfg(unix)]
        error.outcome()
    }

    #[tokio::test]
    async fn http_lost_mutation_receipts_are_unknown_without_resending() {
        use optimal_core::tools::{ToolFailureCode, ToolOutcome};
        for (method, truncate) in [
            (Method::POST, false),
            (Method::PATCH, true),
            (Method::GET, false),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let request = fixture_request(&listener, method.clone());
            listener.set_nonblocking(true).unwrap();
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            let server = async {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut header = Vec::new();
                while !header.ends_with(b"\r\n\r\n") {
                    header.push(stream.read_u8().await.unwrap());
                    assert!(header.len() < 8192);
                }
                assert!(header.starts_with(method.as_str().as_bytes()));
                if truncate {
                    stream
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nx")
                        .await
                        .unwrap();
                }
            };
            let cancel = CancellationToken::new();
            let (result, ()) = tokio::time::timeout(Duration::from_secs(6), async {
                tokio::join!(execute(request, &cancel), server)
            })
            .await
            .unwrap();
            let recorded = failure(result.unwrap_err());
            let mut context = std::task::Context::from_waker(std::task::Waker::noop());
            assert!(listener.poll_accept(&mut context).is_pending());
            if method == Method::GET {
                assert!(matches!(
                    recorded,
                    ToolOutcome::Failed {
                        code: Some(ToolFailureCode::HttpFailed),
                        ..
                    }
                ));
            } else {
                assert_eq!(recorded, ToolOutcome::OutcomeUnknown);
            }
        }
    }

    #[tokio::test]
    async fn http_timeout_after_the_server_reads_a_write_is_unknown() {
        use tokio::io::AsyncReadExt;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut request = fixture_request(&listener, Method::PUT);
        request.timeout = Duration::from_secs(1);
        listener.set_nonblocking(true).unwrap();
        let listener = tokio::net::TcpListener::from_std(listener).unwrap();
        let server = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut method = [0; 3];
            socket.read_exact(&mut method).await.unwrap();
            assert_eq!(&method, b"PUT");
            socket
        };
        let cancel = CancellationToken::new();
        let (result, _socket) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(execute(request, &cancel), server)
        })
        .await
        .unwrap();
        assert_eq!(
            failure(result.unwrap_err()),
            optimal_core::tools::ToolOutcome::OutcomeUnknown
        );
    }

    #[tokio::test]
    async fn http_cancellation_before_and_after_mutating_dispatch_are_distinct() {
        use optimal_core::tools::ToolOutcome;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        let error = execute(fixture_request(&listener, Method::DELETE), &cancelled)
            .await
            .unwrap_err();
        assert!(matches!(error, Error::Cancelled));
        listener.set_nonblocking(true).unwrap();
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        let request = fixture_request(&listener, Method::DELETE);
        let listener = tokio::net::TcpListener::from_std(listener).unwrap();
        let token = CancellationToken::new();
        let send = execute(request, &token);
        let server = async {
            use tokio::io::AsyncReadExt;
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut method = [0; 6];
            socket.read_exact(&mut method).await.unwrap();
            assert_eq!(&method, b"DELETE");
            token.cancel();
            socket
        };
        let (result, _socket) =
            tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(send, server) })
                .await
                .unwrap();
        assert_eq!(failure(result.unwrap_err()), ToolOutcome::OutcomeUnknown);
    }

    #[tokio::test]
    async fn preserves_repeated_response_headers_and_single_string_headers() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nSet-Cookie: a=1\r\nSet-Cookie: b=2\r\nConnection: close\r\n\r\nok",
                )
                .unwrap();
        });
        let value = execute(
            HttpRequest {
                method: Method::GET,
                url: Url::parse(&format!("http://{addr}/")).unwrap(),
                headers: HeaderMap::new(),
                body: None,
                timeout: Duration::from_secs(5),
                max_bytes: 1024,
            },
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        server.join().unwrap();
        assert_eq!(value["headers"]["content-length"], "2");
        assert_eq!(value["headers"]["set-cookie"], json!(["a=1", "b=2"]));
    }

    #[tokio::test]
    async fn connection_refused_error_includes_underlying_cause() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let err = execute(
            HttpRequest {
                method: Method::GET,
                url: Url::parse(&format!("http://{addr}/")).unwrap(),
                headers: HeaderMap::new(),
                body: None,
                timeout: Duration::from_secs(5),
                max_bytes: 1024,
            },
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
        let message = err.to_string().to_ascii_lowercase();
        assert!(
            message.contains("connection failed") || message.contains("refused"),
            "expected underlying cause in error: {message}"
        );
    }

    #[test]
    fn non_ascii_header_values_are_rejected() {
        let err = HttpRequest::parse_headers(Some(r#"{"X-Test":"héllo"}"#))
            .unwrap_err()
            .to_string();
        assert!(err.contains("ASCII"), "{err}");
    }

    #[tokio::test]
    async fn reports_redirect_chain_and_omitted_bytes_on_truncation() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut s1, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = s1.read(&mut buf);
            s1.write_all(
                b"HTTP/1.1 302 Found\r\nLocation: /final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .unwrap();
            let (mut s2, _) = listener.accept().unwrap();
            let _ = s2.read(&mut buf);
            let body = "a".repeat(200);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            s2.write_all(resp.as_bytes()).unwrap();
        });
        let value = execute(
            HttpRequest {
                method: Method::GET,
                url: Url::parse(&format!("http://{addr}/start")).unwrap(),
                headers: HeaderMap::new(),
                body: None,
                timeout: Duration::from_secs(5),
                max_bytes: 64,
            },
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        server.join().unwrap();
        assert_eq!(value["status_code"], 200);
        assert_eq!(value["truncated"], true);
        assert_eq!(value["bytes"], 64);
        assert_eq!(value["content_length"], 200);
        assert_eq!(value["omitted_bytes"], 136);
        assert_eq!(value["final_url"], format!("http://{addr}/final"));
        assert_eq!(value["redirects"][0]["status_code"], 302);
    }
}
