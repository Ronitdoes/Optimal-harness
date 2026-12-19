use super::{Error, Result, paths};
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
        let mut headers = HeaderMap::new();
        let Some(raw) = raw else {
            return Ok(headers);
        };
        let obj: Map<String, Value> = serde_json::from_str(raw).map_err(|_| Error::Invalid)?;
        for (name, val) in obj {
            let text = val.as_str().ok_or(Error::Invalid)?;
            let key = HeaderName::from_bytes(name.as_bytes()).map_err(|_| Error::Invalid)?;
            let value = HeaderValue::from_str(text).map_err(|_| Error::Invalid)?;
            headers.insert(key, value);
        }
        Ok(headers)
    }

    pub(super) fn parse_url(raw: &str) -> Result<Url> {
        let url = Url::parse(raw).map_err(|_| Error::Invalid)?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(Error::Invalid);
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
            _ => Err(Error::Invalid),
        }
    }

    pub(super) fn read_body_file(root: &paths::Root, path: &paths::Relative) -> Result<Vec<u8>> {
        let (_parent, file) = root.file(path).map_err(|error| match error {
            Error::Io(io) if io.kind() == std::io::ErrorKind::NotFound => Error::BodyFileNotFound,
            other => other,
        })?;
        paths::read(&file, paths::MAX_FILE)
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
        res = builder.send() => res.map_err(|err| {
            if err.is_timeout() {
                Error::HttpFailed(format!("timed out after {}s ({err})", req.timeout.as_secs()))
            } else {
                Error::HttpFailed(err.to_string())
            }
        })?,
    };

    let status_code = response.status().as_u16();
    let mut resp_headers = Map::new();
    for (name, value) in response.headers() {
        if let Ok(text) = value.to_str() {
            resp_headers.insert(name.as_str().to_owned(), Value::String(text.to_owned()));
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
