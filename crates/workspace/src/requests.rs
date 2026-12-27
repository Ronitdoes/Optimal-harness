use super::{Error, Result, http, wait};
use optimal_core::tools::ValidatedCall;
use serde_json::Value;
use std::time::Duration;

const DEFAULT_WAIT_TIMEOUT_MS: u64 = 30_000;
const MIN_WAIT_TIMEOUT_MS: u64 = 100;
const MAX_WAIT_TIMEOUT_MS: u64 = 600_000;

pub(super) fn wait_params(call: &ValidatedCall) -> Result<wait::WaitParams> {
    let string = |name: &str| call.arguments().get(name).and_then(Value::as_str);
    let kind = string("kind").ok_or(Error::InvalidDetail(
        "kind must be port, http, sleep, process_exit, or log_match.",
    ))?;
    let timeout_ms =
        call.arguments()
            .get("timeout_ms")
            .map_or(Ok(DEFAULT_WAIT_TIMEOUT_MS), |v| {
                v.as_u64().ok_or(Error::InvalidDetail(
                    "timeout_ms must be an integer between 100 and 600000.",
                ))
            })?;
    if !(MIN_WAIT_TIMEOUT_MS..=MAX_WAIT_TIMEOUT_MS).contains(&timeout_ms) {
        return Err(Error::InvalidDetail(
            "timeout_ms must be an integer between 100 and 600000.",
        ));
    }
    let poll_interval_ms = call
        .arguments()
        .get("poll_interval_ms")
        .map_or(Ok(200u64), |v| {
            v.as_u64().ok_or(Error::InvalidDetail(
                "poll_interval_ms must be an integer between 50 and 5000.",
            ))
        })?;
    if !(50..=5_000).contains(&poll_interval_ms) {
        return Err(Error::InvalidDetail(
            "poll_interval_ms must be an integer between 50 and 5000.",
        ));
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
                .ok_or(Error::InvalidDetail(
                    "port must be an integer between 1 and 65535.",
                ))?;
            let host = string("host").unwrap_or("127.0.0.1").to_owned();
            wait::WaitTarget::Port { host, port }
        }
        "http" => {
            let url = string("url").ok_or(Error::InvalidDetail("kind=http requires url."))?;
            http::HttpRequest::parse_url(url)?;
            let expected_status =
                call.arguments()
                    .get("expected_status")
                    .map_or(Ok(200u16), |v| {
                        v.as_u64()
                            .and_then(|n| u16::try_from(n).ok())
                            .filter(|n| (100..=599).contains(n))
                            .ok_or(Error::InvalidDetail(
                                "expected_status must be an integer between 100 and 599.",
                            ))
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
                .ok_or(Error::InvalidDetail(
                    "duration_ms must be an integer between 1 and 30000.",
                ))?;
            wait::WaitTarget::Sleep { duration_ms }
        }
        "process_exit" => {
            let session_id = string("session_id").ok_or(Error::InvalidDetail(
                "kind=process_exit requires session_id.",
            ))?;
            wait::WaitTarget::ProcessExit {
                session_id: session_id.to_owned(),
            }
        }
        "log_match" => {
            let session_id = string("session_id")
                .ok_or(Error::InvalidDetail("kind=log_match requires session_id."))?;
            let pattern = string("pattern")
                .ok_or(Error::InvalidDetail("kind=log_match requires pattern."))?;
            if pattern.is_empty() || pattern.len() > 2048 || pattern.contains('\0') {
                return Err(Error::InvalidDetail(
                    "pattern must be 1–2048 bytes and contain no NUL characters.",
                ));
            }
            let stream = string("stream").unwrap_or("combined");
            if !matches!(stream, "stdout" | "stderr" | "combined") {
                return Err(Error::InvalidDetail(
                    "stream must be stdout, stderr, or combined.",
                ));
            }
            wait::WaitTarget::LogMatch {
                session_id: session_id.to_owned(),
                pattern: pattern.to_owned(),
                stream: stream.to_owned(),
            }
        }
        _ => {
            return Err(Error::InvalidDetail(
                "kind must be port, http, sleep, process_exit, or log_match.",
            ));
        }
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
    let number = |name: &str, default: usize| {
        call.arguments().get(name).map_or(Ok(default), |value| {
            value
                .as_u64()
                .and_then(|value| usize::try_from(value).ok())
                .ok_or(Error::Invalid)
        })
    };
    let method = http::HttpRequest::parse_method(string("method").unwrap_or("GET"))?;
    let url = http::HttpRequest::parse_url(
        string("url").ok_or(Error::InvalidDetail("url is required."))?,
    )?;
    let headers = http::HttpRequest::parse_headers_value(call.arguments().get("headers"))?;
    let body_file = string("body_file");
    let body = string("body").map(|inline| inline.as_bytes().to_vec());
    if body.is_some() && body_file.is_some() {
        return Err(Error::InvalidDetail(
            "Specify either body or body_file, not both.",
        ));
    }
    let timeout_secs =
        call.arguments()
            .get("timeout_seconds")
            .map_or(Ok(http::DEFAULT_TIMEOUT_SECONDS), |v| {
                v.as_u64().ok_or(Error::InvalidDetail(
                    "timeout_seconds must be an integer between 1 and 120.",
                ))
            })?;
    if !(1..=http::MAX_TIMEOUT_SECONDS).contains(&timeout_secs) {
        return Err(Error::InvalidDetail(
            "timeout_seconds must be an integer between 1 and 120.",
        ));
    }
    let max_bytes = number("max_bytes", http::DEFAULT_MAX_BYTES)
        .map_err(|_| Error::InvalidDetail("max_bytes must be an integer between 64 and 262144."))?;
    if !(64..=http::MAX_HTTP_BYTES).contains(&max_bytes) {
        return Err(Error::InvalidDetail(
            "max_bytes must be an integer between 64 and 262144.",
        ));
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
