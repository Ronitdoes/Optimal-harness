use super::{Error, Result, http, wait};
use optimal_core::tools::ValidatedCall;
use serde_json::Value;
use std::time::Duration;

pub(super) fn wait_params(call: &ValidatedCall) -> Result<wait::WaitParams> {
    let string = |name: &str| call.arguments().get(name).and_then(Value::as_str);
    let required = |name: &str| string(name).ok_or(Error::Invalid);
    let kind = required("kind")?;
    let timeout_ms = call
        .arguments()
        .get("timeout_ms")
        .map_or(Ok(30_000u64), |v| v.as_u64().ok_or(Error::Invalid))?;
    if !(100..=120_000).contains(&timeout_ms) {
        return Err(Error::Invalid);
    }
    let poll_interval_ms = call
        .arguments()
        .get("poll_interval_ms")
        .map_or(Ok(200u64), |v| v.as_u64().ok_or(Error::Invalid))?;
    if !(50..=5_000).contains(&poll_interval_ms) {
        return Err(Error::Invalid);
    }
    let session_id = string("session_id").map(str::to_owned);
    let target = match kind {
        "port" => {
            let port = call
                .arguments()
                .get("port")
                .and_then(Value::as_u64)
                .and_then(|p| u16::try_from(p).ok())
                .filter(|&p| p > 0)
                .ok_or(Error::Invalid)?;
            let host = string("host").unwrap_or("127.0.0.1").to_owned();
            wait::WaitTarget::Port { host, port }
        }
        "http" => {
            let url = required("url")?;
            http::HttpRequest::parse_url(url)?;
            let expected_status =
                call.arguments()
                    .get("expected_status")
                    .map_or(Ok(200u16), |v| {
                        v.as_u64()
                            .and_then(|n| u16::try_from(n).ok())
                            .filter(|n| (100..=599).contains(n))
                            .ok_or(Error::Invalid)
                    })?;
            wait::WaitTarget::Http {
                url: url.to_owned(),
                expected_status,
            }
        }
        "sleep" => {
            let duration_ms = call
                .arguments()
                .get("duration_ms")
                .and_then(Value::as_u64)
                .filter(|&ms| (1..=30_000).contains(&ms))
                .ok_or(Error::Invalid)?;
            wait::WaitTarget::Sleep { duration_ms }
        }
        _ => return Err(Error::Invalid),
    };
    Ok(wait::WaitParams {
        target,
        timeout_ms,
        poll_interval_ms,
        session_id,
    })
}

pub(super) fn http_params(call: &ValidatedCall) -> Result<(http::HttpRequest, Option<&str>)> {
    let string = |name: &str| call.arguments().get(name).and_then(Value::as_str);
    let required = |name: &str| string(name).ok_or(Error::Invalid);
    let number = |name: &str, default: usize| {
        call.arguments().get(name).map_or(Ok(default), |value| {
            value
                .as_u64()
                .and_then(|value| usize::try_from(value).ok())
                .ok_or(Error::Invalid)
        })
    };
    let method = http::HttpRequest::parse_method(string("method").unwrap_or("GET"))?;
    let url = http::HttpRequest::parse_url(required("url")?)?;
    let headers = http::HttpRequest::parse_headers(string("headers"))?;
    let body_file = string("body_file");
    let body = string("body").map(|inline| inline.as_bytes().to_vec());
    if body.is_some() && body_file.is_some() {
        return Err(Error::Invalid);
    }
    let timeout_secs = call
        .arguments()
        .get("timeout_seconds")
        .map_or(Ok(http::DEFAULT_TIMEOUT_SECONDS), |v| {
            v.as_u64().ok_or(Error::Invalid)
        })?;
    if !(1..=http::MAX_TIMEOUT_SECONDS).contains(&timeout_secs) {
        return Err(Error::Invalid);
    }
    let max_bytes = number("max_bytes", http::DEFAULT_MAX_BYTES)?;
    if !(64..=http::MAX_HTTP_BYTES).contains(&max_bytes) {
        return Err(Error::Invalid);
    }
    Ok((
        http::HttpRequest {
            method,
            url,
            headers,
            body,
            timeout: Duration::from_secs(timeout_secs),
            max_bytes,
        },
        body_file,
    ))
}
