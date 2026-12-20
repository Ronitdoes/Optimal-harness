use super::{
    OperationResult, authenticate, base_url, catalog_route, checked, client, endpoint, provider,
    provider_key, read_bytes, read_json,
};
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, SecondsFormat, TimeDelta, Utc};
use reqwest::multipart::Form;
use serde_json::{Map, Value, json};
use std::time::SystemTime;

pub(super) async fn connect(
    id: &str,
    key: &str,
    mut options: Map<String, Value>,
) -> Result<OperationResult> {
    let definition = provider(id)?;
    let model = definition
        .models
        .get(key)
        .filter(|model| model.kind == "realtime")
        .context("unknown realtime model")?;
    let route =
        catalog_route(id, model).context("this realtime route is unavailable in OPTIMAL")?;
    let base = base_url(id, route.base_url.as_deref().unwrap())?;
    let api_key = provider_key(id)
        .await?
        .context("connect the realtime provider with an API key")?;
    let http = client(&base)?;
    let mut session = options.remove("session").unwrap_or_else(|| json!({}));
    ensure!(session.is_object(), "session options must be a JSON object");
    session["model"] = json!(model.id);
    let sdp = options.remove("sdp");
    ensure!(
        options.is_empty(),
        "realtime accepts session and sdp options"
    );
    let output = match (id, route.protocol.as_str(), sdp) {
        ("openai", "live", Some(Value::String(sdp))) => {
            ensure!(!sdp.trim().is_empty(), "an SDP offer is required");
            let body = json!({"session":session,"transport":{"type":"webrtc","sdp":sdp}});
            let request = http
                .post(endpoint(&base, &["live", "sessions"])?)
                .json(&body);
            let result: Value = read_json(checked(send(request, &api_key).await?).await?).await?;
            json!({"transport":"webrtc","sdp":result["transport"]["sdp"].as_str().context("provider returned no SDP answer")?})
        }
        ("openai", "realtime", Some(Value::String(sdp))) => {
            ensure!(!sdp.trim().is_empty(), "an SDP offer is required");
            let form = Form::new()
                .text("sdp", sdp)
                .text("session", session.to_string());
            let request = http
                .post(endpoint(&base, &["realtime", "calls"])?)
                .multipart(form);
            let response = checked(send(request, &api_key).await?).await?;
            let sdp = String::from_utf8(read_bytes(response, 1024 * 1024).await?)?;
            ensure!(!sdp.trim().is_empty(), "provider returned no SDP answer");
            json!({"transport":"webrtc","sdp":sdp})
        }
        ("openai" | "xai", "realtime", None) => {
            let body = if id == "openai" {
                json!({"expires_after":{"anchor":"created_at","seconds":60},"session":session})
            } else {
                json!({"expires_after":{"seconds":60}})
            };
            let request = http
                .post(endpoint(&base, &["realtime", "client_secrets"])?)
                .json(&body);
            let result: Value = read_json(checked(send(request, &api_key).await?).await?).await?;
            let mut url = endpoint(&base, &["realtime"])?;
            url.set_scheme("wss")
                .map_err(|_| anyhow::anyhow!("invalid realtime endpoint"))?;
            url.query_pairs_mut().append_pair("model", &model.id);
            json!({
                "transport":"websocket",
                "url":url.as_str(),
                "token":result["value"].as_str().context("provider returned no ephemeral token")?,
                "expires_at":result["expires_at"].as_u64().context("provider returned no expiration")?,
            })
        }
        ("google", "bidi-generate-content", None) => {
            let now = DateTime::<Utc>::from(SystemTime::now());
            let expires = now + TimeDelta::minutes(1);
            session["model"] = json!(format!("models/{}", model.id.trim_start_matches("models/")));
            let body = json!({
                "uses": 1,
                "expireTime": (now + TimeDelta::minutes(30)).to_rfc3339_opts(SecondsFormat::Millis, true),
                "newSessionExpireTime": expires.to_rfc3339_opts(SecondsFormat::Millis, true),
                "bidiGenerateContentSetup": session,
            });
            let request = http.post(endpoint(&base, &["auth_tokens"])?).json(&body);
            let response = authenticate(request, "x-goog-api-key", Some(&api_key))?
                .send()
                .await
                .map_err(|_| optimal_core::model::ModelError::Transport)?;
            let result: Value = read_json(checked(response).await?).await?;
            json!({
                "transport": "websocket",
                "url": "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContentConstrained",
                "token": result["name"].as_str().context("provider returned no ephemeral token")?,
                "expires_at": expires.timestamp(),
            })
        }
        _ => {
            anyhow::bail!("this realtime route requires a WebRTC SDP offer or does not support SDP")
        }
    };
    Ok(OperationResult::Data { data: output })
}

async fn send(request: reqwest::RequestBuilder, api_key: &str) -> Result<reqwest::Response> {
    Ok(authenticate(request, "authorization", Some(api_key))?
        .send()
        .await
        .map_err(|_| optimal_core::model::ModelError::Transport)?)
}
