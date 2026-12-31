use chrono::{DateTime, Utc};
use optimal_core::model::ModelError;
use reqwest::{RequestBuilder, Url, header::HeaderValue};
use ring::hmac;
use sha2::{Digest, Sha256};
use std::{fmt::Write, time::SystemTime};

struct Credentials {
    access: String,
    secret: String,
    token: Option<String>,
}

impl Credentials {
    fn new(access: String, secret: String, token: Option<String>) -> Self {
        Self {
            access,
            secret,
            token: token.map(|token| token.trim().to_owned()),
        }
    }
}

fn credentials() -> Option<Credentials> {
    let access = super::super::read_key("AWS_ACCESS_KEY_ID")?;
    let secret = super::super::read_key("AWS_SECRET_ACCESS_KEY")?;
    Some(Credentials::new(
        access,
        secret,
        super::super::read_key("AWS_SESSION_TOKEN"),
    ))
}

pub(crate) fn aws_environment_configured() -> bool {
    credentials().is_some()
}

pub(super) fn body_hash(body: &[u8]) -> String {
    optimal_core::hex_lower(Sha256::digest(body).as_slice())
}

pub(super) fn authenticate(
    mut request: RequestBuilder,
    url: &Url,
    body_hash: &str,
) -> Result<RequestBuilder, ModelError> {
    let credentials = credentials().ok_or(ModelError::Request(
        "AWS environment credentials are missing",
    ))?;
    let now = DateTime::<Utc>::from(SystemTime::now());
    let date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let host = url
        .host_str()
        .ok_or(ModelError::Request("invalid Bedrock endpoint"))?;
    let (service, region) = if let Some(suffix) = host.strip_prefix("bedrock-runtime.") {
        ("bedrock", suffix.strip_suffix(".amazonaws.com"))
    } else if let Some(suffix) = host.strip_prefix("bedrock-mantle.") {
        ("bedrock-mantle", suffix.strip_suffix(".api.aws"))
    } else {
        return Err(ModelError::Request("invalid Bedrock signing endpoint"));
    };
    let region = region
        .filter(|region| !region.is_empty())
        .ok_or(ModelError::Request("invalid Bedrock region"))?;
    if url.query().is_some() {
        return Err(ModelError::Request("unexpected Bedrock endpoint query"));
    }
    let signed = signature(
        host,
        url.path(),
        body_hash,
        &date,
        service,
        region,
        &credentials,
    );
    let mut authorization = HeaderValue::from_str(&signed)
        .map_err(|_| ModelError::Request("invalid AWS access key ID"))?;
    authorization.set_sensitive(true);
    request = request
        .header("authorization", authorization)
        .header("x-amz-date", date)
        .header("x-amz-content-sha256", body_hash);
    if let Some(token) = &credentials.token {
        let mut value = HeaderValue::from_str(token)
            .map_err(|_| ModelError::Request("invalid AWS session token"))?;
        value.set_sensitive(true);
        request = request.header("x-amz-security-token", value);
    }
    Ok(request)
}

fn signature(
    host: &str,
    path: &str,
    body_hash: &str,
    date: &str,
    service: &str,
    region: &str,
    credentials: &Credentials,
) -> String {
    let day = &date[..8];
    let scope = format!("{day}/{region}/{service}/aws4_request");
    let mut headers = format!("host:{host}\nx-amz-content-sha256:{body_hash}\nx-amz-date:{date}\n");
    let mut names = "host;x-amz-content-sha256;x-amz-date".to_owned();
    if let Some(token) = &credentials.token {
        let _ = writeln!(headers, "x-amz-security-token:{token}");
        names.push_str(";x-amz-security-token");
    }
    let mut uri = String::new();
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.' | b'~') {
            uri.push(char::from(byte));
        } else {
            let _ = write!(uri, "%{byte:02X}");
        }
    }
    let canonical = format!("POST\n{uri}\n\n{headers}\n{names}\n{body_hash}");
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{date}\n{scope}\n{}",
        optimal_core::hex_lower(Sha256::digest(canonical).as_slice())
    );
    let key = sign(format!("AWS4{}", credentials.secret).as_bytes(), day);
    let key = sign(key.as_ref(), region);
    let key = sign(key.as_ref(), service);
    let key = sign(key.as_ref(), "aws4_request");
    let mut signature = String::new();
    for byte in sign(key.as_ref(), &to_sign).as_ref() {
        let _ = write!(signature, "{byte:02x}");
    }
    format!(
        "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={names}, Signature={signature}",
        credentials.access
    )
}

fn sign(key: &[u8], input: &str) -> hmac::Tag {
    hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), input.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signs_the_encoded_model_path_and_session_token() {
        let credentials = Credentials::new(
            "FIXTURE".into(),
            "fixture-secret".into(),
            Some(" \tfixture-session\r\n".into()),
        );
        assert_eq!(credentials.token.as_deref(), Some("fixture-session"));
        let signed = signature(
            "bedrock-runtime.us-east-1.amazonaws.com",
            "/model/arn%3Aaws%3Abedrock%3Amodel%2Ftest/converse-stream",
            &body_hash(b"{}"),
            "20261105T040506Z",
            "bedrock",
            "us-east-1",
            &credentials,
        );
        assert_eq!(
            signed,
            "AWS4-HMAC-SHA256 Credential=FIXTURE/20261105/us-east-1/bedrock/aws4_request, SignedHeaders=host;x-amz-content-sha256;x-amz-date;x-amz-security-token, Signature=1f843b9bf86ff5636def23b000c86e75049d8fdb287b2fba7ddd8b319c765f0a"
        );
    }
}
