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
    if parts.is_empty() {
        err.to_string()
    } else if prefix.is_empty() {
        format!("{err}: {}", parts.join(": "))
    } else {
        format!("{prefix}: {}", parts.join(": "))
    }
}

pub(super) async fn execute(req: HttpRequest, cancel: &CancellationToken) -> Result<Value> {
    let started = Instant::now();
    let client = reqwest::Client::builder()
        .timeout(req.timeout)
        .build()
        .map_err(|error| Error::HttpFailed(error.to_string()))?;

    let mut builder = client.request(req.method, req.url).headers(req.headers);
    if let Some(body) = req.body {
        builder = builder.body(body);
    }

    let mut response = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(Error::Cancelled),
        res = builder.send() => res.map_err(|err| Error::HttpFailed(format_reqwest_error(&err, req.timeout)))?,
    };

    let status_code = response.status().as_u16();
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
            () = cancel.cancelled() => return Err(Error::Cancelled),
            res = response.chunk() => res.map_err(|err| Error::HttpFailed(err.to_string()))?,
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
    Ok(json!({
        "status_code": status_code,
        "headers": resp_headers,
        "body": body,
        "bytes": bytes.len(),
        "truncated": truncated,
        "elapsed_ms": u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    }))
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
}
