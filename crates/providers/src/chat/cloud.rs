use super::{base_url, checked, client, endpoint};
use anyhow::{Context, Result, ensure};
use optimal_core::model::ModelError;
use reqwest::{RequestBuilder, Url};
use serde::Deserialize;
use serde_json::{Value, json};

pub(super) enum Cloud {
    Watsonx { project: String },
    Sap { resource_group: String },
}

#[derive(Deserialize)]
struct AccessToken {
    access_token: String,
}

#[derive(Deserialize)]
struct SapKey {
    url: String,
    clientid: String,
    clientsecret: String,
}

impl Cloud {
    pub(super) async fn connect(id: &str, key: &str) -> Result<(Self, String)> {
        let (cloud, url, form) = match id {
            "watsonx" => {
                let project = std::env::var("WATSONX_AI_PROJECT_ID")
                    .context("set WATSONX_AI_PROJECT_ID to a watsonx project")?;
                ensure!(
                    !project.trim().is_empty(),
                    "the watsonx project ID is empty"
                );
                (
                    Self::Watsonx { project },
                    Url::parse("https://iam.cloud.ibm.com/identity/token")?,
                    vec![
                        (
                            "grant_type",
                            "urn:ibm:params:oauth:grant-type:apikey".into(),
                        ),
                        ("apikey", key.into()),
                    ],
                )
            }
            "sap-ai-core" => {
                let key: SapKey = serde_json::from_str(key)
                    .map_err(|_| anyhow::anyhow!("SAP AI Core requires the JSON service key"))?;
                let mut url = base_url(id, &key.url)?;
                ensure!(
                    url.scheme() == "https",
                    "SAP AI Core authentication requires HTTPS"
                );
                if !url.path().ends_with("/oauth/token") {
                    url = endpoint(&url, &["oauth", "token"])?;
                }
                let resource_group =
                    std::env::var("AICORE_RESOURCE_GROUP").unwrap_or_else(|_| "default".into());
                (
                    Self::Sap { resource_group },
                    url,
                    vec![
                        ("grant_type", "client_credentials".into()),
                        ("client_id", key.clientid),
                        ("client_secret", key.clientsecret),
                    ],
                )
            }
            _ => unreachable!("only direct cloud adapters require a token exchange"),
        };
        let response = client(&url)?
            .post(url)
            .header("accept", "application/json")
            .form(&form)
            .send()
            .await?;
        let response = checked(response).await?;
        let token: AccessToken = super::super::read_json(response).await?;
        ensure!(
            !token.access_token.trim().is_empty(),
            "the cloud provider returned an empty token"
        );
        Ok((cloud, token.access_token))
    }

    pub(super) fn url(&self, base: &Url) -> Result<Url, ModelError> {
        match self {
            Self::Watsonx { .. } => {
                let mut url = endpoint(base, &["ml", "v1", "text", "chat_stream"])?;
                url.query_pairs_mut().append_pair("version", "2024-05-31");
                Ok(url)
            }
            Self::Sap { .. } if base.path().ends_with("/v2/completion") => Ok(base.clone()),
            Self::Sap { .. } if base.path().ends_with("/v2") => endpoint(base, &["completion"]),
            Self::Sap { .. } => endpoint(base, &["v2", "completion"]),
        }
    }

    pub(super) fn encode(&self, mut chat: Value) -> Value {
        match self {
            Self::Watsonx { project } => {
                chat["project_id"] = json!(project);
                chat["model_id"] = chat
                    .as_object_mut()
                    .unwrap()
                    .remove("model")
                    .unwrap_or_default();
                chat["stream_options"] = json!({"include_usage":true});
                chat
            }
            Self::Sap { .. } => {
                let chat = chat.as_object_mut().unwrap();
                let mut prompt = json!({"template":chat.remove("messages").unwrap_or_default()});
                if let Some(tools) = chat.remove("tools") {
                    prompt["tools"] = tools;
                }
                let model = chat.remove("model").unwrap_or_default();
                chat.remove("stream");
                chat.insert("stream_options".into(), json!({"include_usage":true}));
                json!({"config":{
                    "modules":{"prompt_templating":{"prompt":prompt,"model":{"name":model,"params":chat}}},
                    "stream":{"enabled":true}
                }})
            }
        }
    }

    pub(super) fn headers(&self, request: RequestBuilder) -> RequestBuilder {
        match self {
            Self::Sap { resource_group } => request.header("ai-resource-group", resource_group),
            Self::Watsonx { .. } => request,
        }
    }
}

pub(super) fn sap_frame(data: &str) -> Result<Option<String>, ModelError> {
    if data.trim() == "[DONE]" {
        return Ok(Some(data.into()));
    }
    let body: Value = serde_json::from_str(data)
        .map_err(|_| ModelError::Protocol("invalid SAP orchestration stream event"))?;
    if !body["error"].is_null()
        || body["intermediate_failures"]
            .as_array()
            .is_some_and(|failures| !failures.is_empty())
    {
        return Err(crate::codec::parse_error(&body["error"])
            .map_or(ModelError::Provider { code: None }, |error| {
                error.into_error()
            }));
    }
    Ok(body["final_result"].as_object().map(|frame| {
        let mut frame = frame.clone();
        frame.entry("choices").or_insert_with(|| json!([]));
        Value::Object(frame).to_string()
    }))
}
