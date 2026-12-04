//! GitHub device authorization using OPTIMAL's GitHub OAuth application.

use super::{checked, client, endpoint, read_json};
use anyhow::{Context, Result, ensure};
use reqwest::{Client, Url};
use serde::Deserialize;
use serde_json::json;
use std::time::Duration;
use tokio::time::Instant;
use zeroize::Zeroizing;

const COPILOT: &str = "github-copilot";

pub struct DeviceAuthorization {
    pub verification_url: Url,
    pub user_code: String,
    device_code: Zeroizing<String>,
    client_id: String,
    client: Client,
    token_url: Url,
    interval: Duration,
    expires: Instant,
}

#[derive(Deserialize)]
struct StartResponse {
    verification_uri: String,
    user_code: String,
    device_code: String,
    interval: u64,
    expires_in: u64,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: Option<String>,
    error: Option<String>,
    interval: Option<u64>,
}

pub async fn start() -> Result<DeviceAuthorization> {
    let client_id = std::env::var("OPTIMAL_GITHUB_OAUTH_CLIENT_ID").context(
        "set OPTIMAL_GITHUB_OAUTH_CLIENT_ID to a GitHub OAuth app with device flow enabled",
    )?;
    ensure!(
        !client_id.trim().is_empty(),
        "the GitHub OAuth application ID is empty"
    );
    let base = Url::parse("https://github.com")?;
    let client = client(&base)?;
    let response = client
        .post(endpoint(&base, &["login", "device", "code"])?)
        .header("accept", "application/json")
        .json(&json!({"client_id":client_id,"scope":"read:user"}))
        .send()
        .await?;
    let device: StartResponse = read_json(checked(response).await?).await?;
    let verification_url = Url::parse(&device.verification_uri)?;
    ensure!(
        verification_url.origin() == base.origin()
            && verification_url.username().is_empty()
            && verification_url.password().is_none(),
        "GitHub returned an invalid verification URL"
    );
    ensure!(
        !device.user_code.is_empty() && !device.device_code.is_empty() && device.expires_in > 0,
        "GitHub returned an invalid device code"
    );
    Ok(DeviceAuthorization {
        verification_url,
        user_code: device.user_code,
        device_code: Zeroizing::new(device.device_code),
        client_id,
        client,
        token_url: endpoint(&base, &["login", "oauth", "access_token"])?,
        interval: Duration::from_secs(device.interval.clamp(1, 60)),
        expires: Instant::now() + Duration::from_secs(device.expires_in.min(1800)),
    })
}

impl DeviceAuthorization {
    pub async fn finish(mut self) -> Result<()> {
        loop {
            let next = Instant::now() + self.interval;
            ensure!(next < self.expires, "the GitHub device code expired");
            tokio::time::sleep_until(next).await;
            let response = self
                .client
                .post(self.token_url.clone())
                .header("accept", "application/json")
                .json(&json!({
                    "client_id":self.client_id,"device_code":&*self.device_code,
                    "grant_type":"urn:ietf:params:oauth:grant-type:device_code"
                }))
                .send()
                .await?;
            let token: TokenResponse = read_json(checked(response).await?).await?;
            if let Some(access_token) = token.access_token {
                let access_token = Zeroizing::new(access_token);
                let response = super::authenticate(
                    self.client
                        .get("https://api.github.com/copilot_internal/user")
                        .header("accept", "application/json")
                        .header("user-agent", concat!("OPTIMAL/", env!("CARGO_PKG_VERSION")))
                        .header("x-github-api-version", "2025-04-01"),
                    "authorization",
                    Some(&access_token),
                )?
                .send()
                .await;
                if let Ok(response) = response
                    && response.status().is_success()
                    && let Ok(user) = read_json::<serde_json::Value>(response).await
                {
                    ensure!(
                        user["chat_enabled"].as_bool() != Some(false),
                        "this GitHub account does not have Copilot chat access"
                    );
                }
                crate::credentials::store_provider(COPILOT, &access_token)?;
                return Ok(());
            }
            match token.error.as_deref() {
                Some("authorization_pending") => (),
                Some("slow_down") => {
                    self.interval = self
                        .interval
                        .saturating_add(Duration::from_secs(5))
                        .max(Duration::from_secs(token.interval.unwrap_or(0).min(60)))
                }
                Some("access_denied") => anyhow::bail!("GitHub device authorization was denied"),
                Some("expired_token") => anyhow::bail!("the GitHub device code expired"),
                _ => anyhow::bail!("GitHub device authorization failed"),
            }
        }
    }
}
