use super::codec;
use optimal_core::model::{AccessError, ModelError};
use reqwest::{
    Client, RequestBuilder, Response,
    header::{AUTHORIZATION, HeaderValue, RETRY_AFTER},
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub(super) const CHAT_ATTEMPTS: u32 = optimal_core::model::MAX_PROVIDER_REQUESTS;
const MAX_RETRY_DELAY: Duration = Duration::from_secs(25);
const MAX_ERROR_BYTES: usize = 16 * 1024;

#[derive(Clone)]
pub(super) struct GatewayClient {
    pub(super) client: Client,
    authorization: HeaderValue,
    pub(super) attempts: u32,
}

impl GatewayClient {
    pub(super) fn new(api_key: &str, https_only: bool, attempts: u32) -> Result<Self, ModelError> {
        use std::sync::LazyLock;
        static HTTPS_CLIENT: LazyLock<Option<Client>> = LazyLock::new(|| {
            Client::builder()
                .https_only(true)
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .connect_timeout(Duration::from_secs(10))
                .read_timeout(Duration::from_secs(90))
                .build()
                .ok()
        });
        static HTTP_CLIENT: LazyLock<Option<Client>> = LazyLock::new(|| {
            Client::builder()
                .https_only(false)
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .connect_timeout(Duration::from_secs(10))
                .read_timeout(Duration::from_secs(90))
                .no_proxy()
                .build()
                .ok()
        });
        if api_key.trim().is_empty() || api_key.trim() != api_key {
            return Err(ModelError::Request("invalid provider API key"));
        }
        let mut authorization = HeaderValue::from_str(&format!("Bearer {api_key}"))
            .map_err(|_| ModelError::Request("invalid provider API key"))?;
        authorization.set_sensitive(true);
        let client = if https_only {
            HTTPS_CLIENT.clone()
        } else {
            HTTP_CLIENT.clone()
        }
        .ok_or(ModelError::Transport)?;
        Ok(Self {
            client,
            authorization,
            attempts,
        })
    }

    pub(super) fn authorize(&self, request: RequestBuilder) -> RequestBuilder {
        request.header(AUTHORIZATION, self.authorization.clone())
    }
}

pub(super) fn retry_delay(error: &ModelError, attempt: u32, attempts: u32) -> Option<Duration> {
    if attempt >= attempts || attempt >= CHAT_ATTEMPTS {
        return None;
    }
    let delay =
        Duration::from_millis(500u64.saturating_mul(1u64 << attempt.saturating_sub(1).min(6)));
    match error {
        ModelError::Transport | ModelError::Interrupted => Some(delay),
        ModelError::Http {
            status,
            retry_after,
            ..
        } if optimal_core::model::transient_provider_status(*status) => {
            let delay = delay.max(retry_after.unwrap_or_default());
            (delay <= MAX_RETRY_DELAY).then_some(delay)
        }
        ModelError::Provider { code }
            if code.is_none_or(optimal_core::model::transient_provider_status) =>
        {
            Some(delay)
        }
        _ => None,
    }
}

pub(super) async fn chat_response(
    response: Response,
    gateway: bool,
    retry_allowed: &mut bool,
) -> Result<Response, ModelError> {
    if response.status().is_success() {
        return Ok(response);
    }
    let status = response.status().as_u16();
    let retry_after = retry_hint(response.headers(), gateway, status, retry_allowed);
    if matches!(status, 400 | 413 | 422)
        && matches!(
            response_error(response).await,
            Some(ModelError::ContextOverflow)
        )
    {
        return Err(ModelError::ContextOverflow);
    }
    Err(http_error(status, retry_after))
}

pub(super) async fn json_stream_error(
    response: Response,
    gateway: bool,
    retry_allowed: &mut bool,
) -> ModelError {
    let headers = response.headers().clone();
    let error = response_error(response)
        .await
        .unwrap_or(ModelError::Protocol("expected an SSE response"));
    if let ModelError::Provider { code: Some(status) } = error {
        return http_error(status, retry_hint(&headers, gateway, status, retry_allowed));
    }
    error
}

fn retry_hint(
    headers: &reqwest::header::HeaderMap,
    gateway: bool,
    status: u16,
    retry_allowed: &mut bool,
) -> Option<Duration> {
    let delays = headers.get_all(RETRY_AFTER);
    let mut hints = delays.iter();
    let hint = hints.next();
    let mut retry_after = hint
        .and_then(|value| value.to_str().ok())
        .and_then(parse_retry_after);
    if hints.next().is_some() || (hint.is_some() && retry_after.is_none()) {
        *retry_allowed = false;
        retry_after = None;
    }
    if gateway
        && status == 429
        && let Some(reset) = headers
            .get("x-ratelimit-reset")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse::<u64>().ok())
            .and_then(|millis| UNIX_EPOCH.checked_add(Duration::from_millis(millis)))
            .and_then(|reset| reset.duration_since(SystemTime::now()).ok())
    {
        retry_after = Some(retry_after.map_or(reset, |hint| hint.max(reset)));
    }
    retry_after
}

fn http_error(status: u16, retry_after: Option<Duration>) -> ModelError {
    let kind = match status {
        401 => AccessError::Unauthorized,
        402 => AccessError::InsufficientCredits,
        403 => AccessError::Forbidden,
        429 => AccessError::RateLimited,
        500..=599 => AccessError::Unavailable,
        _ => AccessError::Other,
    };
    ModelError::Http {
        status,
        kind,
        retry_after,
    }
}

fn parse_retry_after(value: &str) -> Option<Duration> {
    let value = value.trim();
    if let Some(duration) = value
        .parse::<f64>()
        .ok()
        .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
    {
        return Some(duration);
    }
    let deadline = chrono::DateTime::parse_from_rfc2822(value).ok()?;
    let now = chrono::DateTime::<chrono::Utc>::from(SystemTime::now());
    Some(
        deadline
            .signed_duration_since(now)
            .to_std()
            .unwrap_or_default(),
    )
}

pub(super) async fn response_error(mut response: Response) -> Option<ModelError> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if body.len() + chunk.len() > MAX_ERROR_BYTES {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    let value: serde_json::Value = serde_json::from_slice(&body).ok()?;
    let error = codec::parse_error(&value)?.into_error();
    (matches!(
        error,
        ModelError::ContextOverflow | ModelError::Provider { code: Some(_) }
    ) || value.get("error").is_some_and(|value| !value.is_null()))
    .then_some(error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_after_parses_delays_and_http_dates() {
        assert_eq!(parse_retry_after("5"), Some(Duration::from_secs(5)));
        assert_eq!(
            parse_retry_after("Sun, 06 Nov 1994 08:49:37 GMT"),
            Some(Duration::ZERO)
        );
        assert_eq!(parse_retry_after("invalid"), None);
    }

    #[test]
    fn retry_delays_cover_five_retries_and_honor_provider_hints() {
        let delays = (1..=CHAT_ATTEMPTS)
            .map(|attempt| retry_delay(&ModelError::Transport, attempt, CHAT_ATTEMPTS))
            .collect::<Vec<_>>();
        assert_eq!(
            delays,
            [500, 1000, 2000, 4000, 8000]
                .map(|ms| Some(Duration::from_millis(ms)))
                .into_iter()
                .chain([None])
                .collect::<Vec<_>>()
        );
        let unavailable = |seconds| ModelError::Http {
            status: 503,
            kind: AccessError::Unavailable,
            retry_after: Some(Duration::from_secs(seconds)),
        };
        assert_eq!(
            retry_delay(&unavailable(0), 2, CHAT_ATTEMPTS),
            Some(Duration::from_secs(1))
        );
        assert_eq!(
            retry_delay(&unavailable(12), 2, CHAT_ATTEMPTS),
            Some(Duration::from_secs(12))
        );
        assert_eq!(retry_delay(&unavailable(26), 1, CHAT_ATTEMPTS), None);
        assert_eq!(
            retry_delay(&ModelError::Provider { code: Some(503) }, 1, CHAT_ATTEMPTS),
            Some(Duration::from_millis(500))
        );
        assert_eq!(
            retry_delay(&ModelError::Provider { code: None }, 1, CHAT_ATTEMPTS),
            Some(Duration::from_millis(500))
        );
        assert_eq!(
            retry_delay(&ModelError::Provider { code: Some(401) }, 1, CHAT_ATTEMPTS),
            None
        );
        assert_eq!(
            retry_delay(&ModelError::Protocol("bad response"), 1, CHAT_ATTEMPTS),
            None
        );
    }

    #[test]
    fn retry_credentials_are_redacted() {
        let key = "sanitized-fixture-key";
        let transport = GatewayClient::new(key, true, 3).unwrap();
        assert!(!format!("{:?}", transport.authorization).contains(key));
    }
}
