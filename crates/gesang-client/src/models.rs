//! Foreign-language model catalog and write-only personal API key management.

use gesang_api::{
    ModelChoice, ModelChoices, ModelCredentialInfo, ModelRef, ModelSettingsSnapshot,
    ModelSettingsUpdate,
};
use zeroize::Zeroizing;

use crate::{Client, ClientError};

/// Provider and model identifier pair used for selection and goal submission.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct ModelSelectionView {
    /// Stable provider identifier.
    pub provider: String,
    /// Model identifier within that provider.
    pub model_id: String,
}

impl From<ModelRef> for ModelSelectionView {
    fn from(value: ModelRef) -> Self {
        Self {
            provider: value.provider,
            model_id: value.model_id,
        }
    }
}

/// One model advertised by the execution runtime catalog.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct ModelChoiceView {
    /// Provider identifier.
    pub provider: String,
    /// Model identifier within that provider.
    pub model_id: String,
    /// Display name.
    pub name: String,
    /// Context window token count.
    pub context_window: f64,
    /// Whether image inputs are supported.
    pub images: bool,
    /// Supported reasoning levels.
    pub thinking_levels: Vec<String>,
}

impl From<ModelChoice> for ModelChoiceView {
    fn from(value: ModelChoice) -> Self {
        Self {
            provider: value.provider,
            model_id: value.model_id,
            name: value.name,
            context_window: value.context_window,
            images: value.images,
            thinking_levels: value.thinking_levels,
        }
    }
}

/// Model catalog response returned by `GET /v1/agents/{agent_id}/models`.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct ModelCatalogView {
    /// Models currently exposed by the deployment.
    pub models: Vec<ModelChoiceView>,
    /// Server-selected default model, if any.
    pub current: Option<ModelSelectionView>,
}

impl From<ModelChoices> for ModelCatalogView {
    fn from(value: ModelChoices) -> Self {
        Self {
            models: value.models.into_iter().map(Into::into).collect(),
            current: value.current.map(Into::into),
        }
    }
}

/// Metadata-only indicator that a provider credential is configured (never contains key bytes).
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct ModelCredentialView {
    /// Provider identifier.
    pub provider: String,
    /// Credential kind (`api_key` or `oauth`).
    pub kind: String,
}

impl From<ModelCredentialInfo> for ModelCredentialView {
    fn from(value: ModelCredentialInfo) -> Self {
        Self {
            provider: value.provider,
            kind: value.kind,
        }
    }
}

/// Masked personal model settings returned by `GET /v1/agents/{agent_id}/model-settings`.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct ModelSettingsView {
    /// Configured provider credential descriptors (never contains plaintext secrets).
    pub credentials: Vec<ModelCredentialView>,
    /// Available models.
    pub models: Vec<ModelChoiceView>,
    /// Current default execution model, if reported.
    pub execution: Option<ModelSelectionView>,
    /// Current default review model, if reported.
    pub review: Option<ModelSelectionView>,
}

impl From<ModelSettingsSnapshot> for ModelSettingsView {
    fn from(value: ModelSettingsSnapshot) -> Self {
        Self {
            credentials: value.credentials.into_iter().map(Into::into).collect(),
            models: value.models.into_iter().map(Into::into).collect(),
            execution: value.execution.map(Into::into),
            review: value.review.map(Into::into),
        }
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl Client {
    /// Fetch the model catalog exposed for `agent_id`.
    pub async fn model_catalog(&self, agent_id: String) -> Result<ModelCatalogView, ClientError> {
        let choices = self.models(&agent_id).await?;
        Ok(choices.into())
    }

    /// Fetch masked personal model settings (never returns plaintext API keys).
    pub async fn model_settings_view(
        &self,
        agent_id: String,
    ) -> Result<ModelSettingsView, ClientError> {
        let snapshot = self.model_settings(&agent_id).await?;
        Ok(snapshot.into())
    }

    /// Save a write-only API key for `provider`; the secret is zeroized and never logged or echoed.
    pub async fn set_model_api_key(
        &self,
        agent_id: String,
        provider: String,
        api_key: String,
    ) -> Result<(), ClientError> {
        let provider = provider.trim().to_owned();
        let key = Zeroizing::new(api_key.trim().to_owned());
        if provider.is_empty() {
            return Err(ClientError::InvalidInput {
                field: "provider".into(),
            });
        }
        if key.is_empty() {
            return Err(ClientError::InvalidInput {
                field: "apiKey".into(),
            });
        }
        let update = ModelSettingsUpdate::Set {
            provider,
            key: key.as_str().to_owned(),
        };
        self.update_model_settings(&agent_id, &update).await
    }

    /// Remove a saved personal API key for `provider`.
    pub async fn remove_model_api_key(
        &self,
        agent_id: String,
        provider: String,
    ) -> Result<(), ClientError> {
        let provider = provider.trim().to_owned();
        if provider.is_empty() {
            return Err(ClientError::InvalidInput {
                field: "provider".into(),
            });
        }
        let update = ModelSettingsUpdate::Remove { provider };
        self.update_model_settings(&agent_id, &update).await
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };
    use uuid::Uuid;

    #[tokio::test]
    async fn model_catalog_masked_settings_and_write_only_key_updates_round_trip() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let agent_id = Uuid::new_v4();
        let secret = "sk-must-never-echo-12345";

        let models_body = serde_json::json!({
            "models": [{
                "provider": "openai",
                "modelId": "gpt-test",
                "name": "GPT Test",
                "contextWindow": 128000.0,
                "images": false,
                "thinkingLevels": []
            }],
            "current": { "provider": "openai", "modelId": "gpt-test" }
        })
        .to_string();
        let settings_body = serde_json::json!({
            "providers": [],
            "credentials": [{ "provider": "openai", "type": "api_key" }],
            "models": [],
            "execution": { "provider": "openai", "modelId": "gpt-test" },
            "review": null
        })
        .to_string();

        let server = tokio::spawn(async move {
            let mut seen = Vec::new();
            for (status, body) in [
                ("200 OK", models_body),
                ("200 OK", settings_body),
                ("204 No Content", String::new()),
                ("204 No Content", String::new()),
            ] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut raw_bytes = Vec::new();
                let mut chunk = [0u8; 4096];
                let mut expected_total: Option<usize> = None;
                loop {
                    let n = socket.read(&mut chunk).await.unwrap();
                    if n == 0 {
                        break;
                    }
                    raw_bytes.extend_from_slice(&chunk[..n]);
                    if let Some(header_end) = raw_bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                        let body_start = header_end + 4;
                        if expected_total.is_none() {
                            let headers = String::from_utf8_lossy(&raw_bytes[..header_end]);
                            let content_len = headers
                                .lines()
                                .find_map(|line| {
                                    let (k, v) = line.split_once(':')?;
                                    if k.trim().eq_ignore_ascii_case("content-length") {
                                        v.trim().parse::<usize>().ok()
                                    } else {
                                        None
                                    }
                                })
                                .unwrap_or(0);
                            expected_total = Some(body_start + content_len);
                        }
                        if expected_total.is_some_and(|total| raw_bytes.len() >= total) {
                            break;
                        }
                    }
                }
                let raw = String::from_utf8_lossy(&raw_bytes).into_owned();
                let first_line = raw.lines().next().unwrap_or_default().to_owned();
                let req_body = raw.split("\r\n\r\n").nth(1).unwrap_or_default().to_owned();
                seen.push((first_line, req_body));
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(resp.as_bytes()).await.unwrap();
            }
            seen
        });

        let client = Client::new(format!("http://{addr}"), Some("tok".into()), true).unwrap();
        let catalog = client.model_catalog(agent_id.to_string()).await.unwrap();
        assert_eq!(catalog.models.len(), 1);
        assert_eq!(catalog.current.unwrap().model_id, "gpt-test");

        let settings = client
            .model_settings_view(agent_id.to_string())
            .await
            .unwrap();
        assert_eq!(settings.credentials.len(), 1);
        assert_eq!(settings.credentials[0].provider, "openai");
        assert!(!format!("{settings:?}").contains(secret));

        client
            .set_model_api_key(agent_id.to_string(), "openai".into(), secret.into())
            .await
            .unwrap();
        client
            .remove_model_api_key(agent_id.to_string(), "openai".into())
            .await
            .unwrap();

        let err = client
            .set_model_api_key(agent_id.to_string(), "openai".into(), "   ".into())
            .await
            .unwrap_err();
        assert!(matches!(err, ClientError::InvalidInput { ref field } if field == "apiKey"));
        assert!(!format!("{err:?}").contains(secret));

        let seen = server.await.unwrap();
        assert_eq!(
            seen[0].0,
            format!("GET /v1/agents/{agent_id}/models HTTP/1.1")
        );
        assert_eq!(
            seen[1].0,
            format!("GET /v1/agents/{agent_id}/model-settings HTTP/1.1")
        );
        assert_eq!(
            seen[2].0,
            format!("PUT /v1/agents/{agent_id}/model-settings HTTP/1.1")
        );
        let set_payload: serde_json::Value = serde_json::from_str(&seen[2].1).unwrap();
        assert_eq!(
            set_payload,
            serde_json::json!({ "action": "set", "provider": "openai", "key": secret })
        );
        assert_eq!(
            seen[3].0,
            format!("PUT /v1/agents/{agent_id}/model-settings HTTP/1.1")
        );
        let rem_payload: serde_json::Value = serde_json::from_str(&seen[3].1).unwrap();
        assert_eq!(
            rem_payload,
            serde_json::json!({ "action": "remove", "provider": "openai" })
        );
    }
}
