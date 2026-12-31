//! One authenticated connection pool serves a single configured deployment.

use std::sync::Arc;

use gesang_api::{ApiProblem, Grant, GrantSelection, SessionSnapshot};
use reqwest::{Client as HttpClient, Method, StatusCode, Url, header};
use serde::{Serialize, de::DeserializeOwned};
use uuid::Uuid;

use crate::{ClientError, GrantView, Permission, ReceiptView, Scope, SessionView};

/// A deployment-scoped connection pool; dropping it does not stop cloud execution.
#[derive(uniffi::Object)]
pub struct Client {
    pub(crate) http: HttpClient,
    pub(crate) endpoint: Url,
    authorization: Option<header::HeaderValue>,
    pub(crate) allow_insecure_local: bool,
    pub(crate) goals: Arc<crate::goals::GoalCache>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client").finish_non_exhaustive()
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl Client {
    /// Register the configured Firebase installation after explicit device consent.
    pub async fn register_device_push(
        &self,
        device_id: String,
        project_id: String,
        installation_id: String,
    ) -> Result<(), ClientError> {
        let id = checked_id(&device_id, "deviceId")?;
        if project_id.is_empty() || installation_id.is_empty() {
            return Err(ClientError::InvalidInput {
                field: "pushTarget".into(),
            });
        }
        let request = gesang_api::PushRegistration {
            provider: gesang_api::PushProvider::Fcm,
            project_id,
            target: gesang_api::PushTarget::FirebaseInstallation {
                id: installation_id,
            },
        };
        let registered: gesang_api::DevicePushRegistration = self
            .send_json(
                Method::PUT,
                &["v1", "devices", &device_id, "push"],
                &request,
            )
            .await?;
        if registered.device_id != id
            || registered.status != gesang_api::PushRegistrationStatus::Registered
        {
            return Err(ClientError::InvalidResponse);
        }
        Ok(())
    }

    /// Register a UnifiedPush endpoint after explicit device consent.
    pub async fn register_unified_push(
        &self,
        device_id: String,
        endpoint: String,
    ) -> Result<(), ClientError> {
        let id = checked_id(&device_id, "deviceId")?;
        let request = unified_push_registration(&endpoint, self.allow_insecure_local)?;
        let registered: gesang_api::DevicePushRegistration = self
            .send_json(
                Method::PUT,
                &["v1", "devices", &device_id, "push"],
                &request,
            )
            .await?;
        if registered.device_id != id
            || registered.status != gesang_api::PushRegistrationStatus::Registered
        {
            return Err(ClientError::InvalidResponse);
        }
        Ok(())
    }

    /// Revoke the server destination once; a lost response must remain visibly uncertain.
    pub async fn revoke_device_push(&self, device_id: String) -> Result<(), ClientError> {
        checked_id(&device_id, "deviceId")?;
        let response = self
            .request(
                Method::DELETE,
                self.url(&["v1", "devices", &device_id, "push"])?,
            )
            .send()
            .await
            .map_err(|_| ClientError::ConnectionUnavailable)?;
        let response = check_response(response).await?;
        if response.status() != StatusCode::NO_CONTENT {
            return Err(ClientError::InvalidResponse);
        }
        Ok(())
    }

    #[uniffi::constructor]
    /// Connect to an HTTPS deployment; plaintext is restricted to explicit local development.
    pub fn new(
        endpoint: String,
        access_token: Option<String>,
        allow_insecure_local: bool,
    ) -> Result<Arc<Self>, ClientError> {
        let endpoint = validated_endpoint(&endpoint, allow_insecure_local)?;
        let roots =
            rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let tls = Arc::new(
            rustls::ClientConfig::builder_with_provider(Arc::new(
                rustls::crypto::ring::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .map_err(|_| ClientError::InvalidResponse)?
            .with_root_certificates(roots)
            .with_no_client_auth(),
        );
        let authorization = if let Some(token) = access_token {
            let mut value =
                header::HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| {
                    ClientError::InvalidInput {
                        field: "accessToken".into(),
                    }
                })?;
            value.set_sensitive(true);
            Some(value)
        } else {
            None
        };
        let http = HttpClient::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .tls_backend_preconfigured(tls.as_ref().clone())
            .build()
            .map_err(|_| ClientError::ConnectionUnavailable)?;
        Ok(Arc::new(Self {
            http,
            endpoint,
            authorization,
            allow_insecure_local,
            goals: Default::default(),
        }))
    }

    /// Fetch the authenticated owner and the server's current grant.
    pub async fn session(&self) -> Result<SessionView, ClientError> {
        let session: SessionSnapshot = self.get(&["v1", "self"]).await?;
        Ok(session.into())
    }

    /// Persist an explicit authority choice and return its acknowledged grant.
    pub async fn select_permission(
        &self,
        agent_id: String,
        permission: Permission,
        scopes: Vec<Scope>,
    ) -> Result<GrantView, ClientError> {
        checked_id(&agent_id, "agentId")?;
        let selection = GrantSelection {
            mode: permission.into(),
            scopes: scopes.into_iter().map(Into::into).collect(),
        };
        let grant: Grant = self
            .send_json(
                Method::PUT,
                &["v1", "agents", &agent_id, "grant"],
                &selection,
            )
            .await?;
        Ok(grant.into())
    }

    /// Revoke new admissions using a grant; in-flight effects remain independently observable.
    pub async fn revoke_grant(
        &self,
        agent_id: String,
        grant_id: String,
    ) -> Result<(), ClientError> {
        checked_id(&agent_id, "agentId")?;
        checked_id(&grant_id, "grantId")?;
        let response = self
            .request(
                Method::DELETE,
                self.url(&["v1", "agents", &agent_id, "grant", &grant_id])?,
            )
            .send()
            .await
            .map_err(|_| ClientError::ConnectionUnavailable)?;
        check_response(response).await?;
        Ok(())
    }

    /// Persist an independent Cloud RSI improvement grant isolated from normal task permission.
    pub async fn select_improvement_grant(
        &self,
        agent_id: String,
        permission: Permission,
        scopes: Vec<Scope>,
    ) -> Result<GrantView, ClientError> {
        checked_id(&agent_id, "agentId")?;
        let selection = GrantSelection {
            mode: permission.into(),
            scopes: scopes.into_iter().map(Into::into).collect(),
        };
        let grant: Grant = self
            .send_json(
                Method::PUT,
                &["v1", "agents", &agent_id, "improvement-grant"],
                &selection,
            )
            .await?;
        Ok(grant.into())
    }

    /// Revoke the independent Cloud RSI improvement grant without affecting task permission.
    pub async fn revoke_improvement_grant(
        &self,
        agent_id: String,
        grant_id: String,
    ) -> Result<(), ClientError> {
        checked_id(&agent_id, "agentId")?;
        checked_id(&grant_id, "grantId")?;
        let response = self
            .request(
                Method::DELETE,
                self.url(&["v1", "agents", &agent_id, "improvement-grant", &grant_id])?,
            )
            .send()
            .await
            .map_err(|_| ClientError::ConnectionUnavailable)?;
        check_response(response).await?;
        Ok(())
    }

    /// Query the original receipt without creating another execution request.
    pub async fn request_status(&self, request_id: String) -> Result<ReceiptView, ClientError> {
        checked_id(&request_id, "requestId")?;
        let receipt: gesang_api::CommandReceipt =
            self.get(&["v1", "requests", &request_id]).await?;
        receipt.try_into()
    }
}

impl Client {
    /// Fetch the authoritative OpenAPI 3.1 document from the server.
    pub async fn openapi(&self) -> Result<serde_json::Value, ClientError> {
        self.get(&["v1", "openapi.json"]).await
    }

    /// List available models and the deployment's default selection for `agent_id`.
    pub async fn models(&self, agent_id: &str) -> Result<gesang_api::ModelChoices, ClientError> {
        checked_id(agent_id, "agentId")?;
        self.get(&["v1", "agents", agent_id, "models"]).await
    }

    /// Read personal model settings and configured providers for `agent_id`.
    pub async fn model_settings(
        &self,
        agent_id: &str,
    ) -> Result<gesang_api::ModelSettingsSnapshot, ClientError> {
        checked_id(agent_id, "agentId")?;
        self.get(&["v1", "agents", agent_id, "model-settings"])
            .await
    }

    /// Update a personal model provider credential for `agent_id`.
    pub async fn update_model_settings(
        &self,
        agent_id: &str,
        update: &gesang_api::ModelSettingsUpdate,
    ) -> Result<(), ClientError> {
        checked_id(agent_id, "agentId")?;
        self.send_json_no_content(
            Method::PUT,
            &["v1", "agents", agent_id, "model-settings"],
            update,
        )
        .await
    }

    /// List durable 7x24 schedules for `agent_id`.
    pub async fn list_schedules(
        &self,
        agent_id: &str,
    ) -> Result<Vec<gesang_api::Schedule>, ClientError> {
        checked_id(agent_id, "agentId")?;
        self.get(&["v1", "agents", agent_id, "schedules"]).await
    }

    /// Create a durable 7x24 cron or interval schedule for `agent_id`.
    pub async fn create_schedule(
        &self,
        agent_id: &str,
        definition: &gesang_api::ScheduleDefinition,
    ) -> Result<gesang_api::Schedule, ClientError> {
        checked_id(agent_id, "agentId")?;
        self.send_json(
            Method::POST,
            &["v1", "agents", agent_id, "schedules"],
            definition,
        )
        .await
    }

    /// Delete a durable 7x24 schedule for `agent_id`.
    pub async fn delete_schedule(
        &self,
        agent_id: &str,
        schedule_id: &str,
    ) -> Result<(), ClientError> {
        checked_id(agent_id, "agentId")?;
        checked_id(schedule_id, "scheduleId")?;
        let response = self
            .request(
                Method::DELETE,
                self.url(&["v1", "agents", agent_id, "schedules", schedule_id])?,
            )
            .send()
            .await
            .map_err(|_| ClientError::ConnectionUnavailable)?;
        check_response(response).await?;
        Ok(())
    }

    /// List HMAC-SHA256 webhook triggers for `agent_id`.
    pub async fn list_webhooks(
        &self,
        agent_id: &str,
    ) -> Result<Vec<gesang_api::WebhookTrigger>, ClientError> {
        checked_id(agent_id, "agentId")?;
        self.get(&["v1", "agents", agent_id, "webhooks"]).await
    }

    /// Create an HMAC-SHA256 webhook trigger with pre-filtering for `agent_id`.
    pub async fn create_webhook(
        &self,
        agent_id: &str,
        definition: &gesang_api::WebhookTriggerDefinition,
    ) -> Result<gesang_api::WebhookTrigger, ClientError> {
        checked_id(agent_id, "agentId")?;
        self.send_json(
            Method::POST,
            &["v1", "agents", agent_id, "webhooks"],
            definition,
        )
        .await
    }

    /// Delete a webhook trigger for `agent_id`.
    pub async fn delete_webhook(
        &self,
        agent_id: &str,
        webhook_id: &str,
    ) -> Result<(), ClientError> {
        checked_id(agent_id, "agentId")?;
        checked_id(webhook_id, "webhookId")?;
        let response = self
            .request(
                Method::DELETE,
                self.url(&["v1", "agents", agent_id, "webhooks", webhook_id])?,
            )
            .send()
            .await
            .map_err(|_| ClientError::ConnectionUnavailable)?;
        check_response(response).await?;
        Ok(())
    }
}

impl Client {
    pub(crate) fn request(&self, method: Method, url: Url) -> reqwest::RequestBuilder {
        let request = self.http.request(method, url);
        match &self.authorization {
            Some(authorization) => request.header(header::AUTHORIZATION, authorization.clone()),
            None => request,
        }
    }

    pub(crate) fn url(&self, segments: &[&str]) -> Result<Url, ClientError> {
        let mut url = self.endpoint.clone();
        let mut path = url
            .path_segments_mut()
            .map_err(|_| ClientError::InvalidResponse)?;
        path.pop_if_empty();
        path.extend(segments);
        drop(path);
        Ok(url)
    }

    pub(crate) async fn get<T: DeserializeOwned>(
        &self,
        segments: &[&str],
    ) -> Result<T, ClientError> {
        let response = self
            .request(Method::GET, self.url(segments)?)
            .send()
            .await
            .map_err(|_| ClientError::ConnectionUnavailable)?;
        decode_response(response).await
    }

    pub(crate) async fn send_json<T: DeserializeOwned>(
        &self,
        method: Method,
        segments: &[&str],
        body: &impl Serialize,
    ) -> Result<T, ClientError> {
        let response = self
            .request(method, self.url(segments)?)
            .json(body)
            .send()
            .await
            .map_err(|_| ClientError::ConnectionUnavailable)?;
        decode_response(response).await
    }

    pub(crate) async fn send_json_no_content(
        &self,
        method: Method,
        segments: &[&str],
        body: &impl Serialize,
    ) -> Result<(), ClientError> {
        let response = self
            .request(method, self.url(segments)?)
            .json(body)
            .send()
            .await
            .map_err(|_| ClientError::ConnectionUnavailable)?;
        check_response(response).await?;
        Ok(())
    }
}

pub(crate) fn checked_id(value: &str, field: &str) -> Result<Uuid, ClientError> {
    Uuid::parse_str(value).map_err(|_| ClientError::InvalidInput {
        field: field.into(),
    })
}

pub(crate) async fn decode_response<T: DeserializeOwned>(
    response: reqwest::Response,
) -> Result<T, ClientError> {
    check_response(response)
        .await?
        .json()
        .await
        .map_err(|_| ClientError::InvalidResponse)
}

pub(crate) async fn check_response(
    response: reqwest::Response,
) -> Result<reqwest::Response, ClientError> {
    match response.status() {
        status if status.is_success() => Ok(response),
        StatusCode::UNAUTHORIZED => Err(ClientError::AuthenticationRequired),
        StatusCode::FORBIDDEN => Err(ClientError::PermissionDenied),
        StatusCode::NOT_FOUND => Err(ClientError::NotFound),
        StatusCode::CONFLICT => Err(ClientError::Conflict),
        StatusCode::PRECONDITION_REQUIRED => {
            let val: serde_json::Value = response
                .json()
                .await
                .map_err(|_| ClientError::InvalidResponse)?;
            let action_scope = val
                .get("actionScope")
                .and_then(|v| v.as_str())
                .unwrap_or("security_settings")
                .to_owned();
            Err(ClientError::StepUpRequired { action_scope })
        }
        _ => {
            let problem = response
                .json::<ApiProblem>()
                .await
                .map_err(|_| ClientError::InvalidResponse)?;
            Err(ClientError::Rejected { code: problem.code })
        }
    }
}

fn validated_endpoint(value: &str, allow_insecure_local: bool) -> Result<Url, ClientError> {
    let mut endpoint = Url::parse(value).map_err(|_| ClientError::InvalidAddress {
        reason: "Use a complete HTTPS address.".into(),
    })?;
    let local = is_local_host(endpoint.host_str());
    if endpoint.scheme() != "https"
        && !(allow_insecure_local && local && endpoint.scheme() == "http")
    {
        return Err(ClientError::InvalidAddress {
            reason: "HTTPS is required.".into(),
        });
    }
    if !endpoint.username().is_empty()
        || endpoint.password().is_some()
        || endpoint.query().is_some()
        || endpoint.fragment().is_some()
        || endpoint.host_str().is_none()
    {
        return Err(ClientError::InvalidAddress {
            reason: "Remove credentials, query parameters and fragments.".into(),
        });
    }
    if !endpoint.path().ends_with('/') {
        endpoint.set_path(&format!("{}/", endpoint.path()));
    }
    Ok(endpoint)
}

fn is_local_host(host: Option<&str>) -> bool {
    matches!(
        host,
        Some("localhost" | "127.0.0.1" | "[::1]" | "::1" | "10.0.2.2")
    )
}

fn unified_push_registration(
    endpoint: &str,
    allow_insecure_local: bool,
) -> Result<gesang_api::PushRegistration, ClientError> {
    let trimmed = endpoint.trim();
    if trimmed.is_empty() {
        return Err(ClientError::InvalidInput {
            field: "pushTarget".into(),
        });
    }
    let parsed = Url::parse(trimmed).map_err(|_| ClientError::InvalidInput {
        field: "pushTarget".into(),
    })?;
    let local = is_local_host(parsed.host_str());
    let scheme_ok =
        parsed.scheme() == "https" || (allow_insecure_local && local && parsed.scheme() == "http");
    if !scheme_ok
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.fragment().is_some()
    {
        return Err(ClientError::InvalidInput {
            field: "pushTarget".into(),
        });
    }
    Ok(gesang_api::PushRegistration {
        provider: gesang_api::PushProvider::UnifiedPush,
        project_id: String::new(),
        target: gesang_api::PushTarget::UnifiedPush {
            endpoint: trimmed.to_owned(),
        },
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_keeps_host_prefix_and_encodes_opaque_identifiers() {
        let client = Client::new("https://agent.example/service".into(), None, false).unwrap();
        assert_eq!(
            client.url(&["v1", "goals", "a/b ?"]).unwrap().as_str(),
            "https://agent.example/service/v1/goals/a%2Fb%20%3F"
        );
    }

    #[test]
    fn release_endpoint_rejects_plaintext_and_embedded_secrets() {
        for value in [
            "http://localhost",
            "https://u:p@agent.example",
            "https://agent.example?token=x",
            "https://agent.example/#token",
        ] {
            assert!(validated_endpoint(value, false).is_err(), "{value}");
        }
        assert!(validated_endpoint("http://10.0.2.2:8080", true).is_ok());
        assert!(validated_endpoint("http://agent.example", true).is_err());
    }

    #[test]
    fn tokens_cannot_inject_http_headers() {
        assert!(
            Client::new(
                "https://agent.example".into(),
                Some("bad\r\nvalue".into()),
                false
            )
            .is_err()
        );
    }

    #[test]
    fn unified_push_wire_payload_matches_v1_contract() {
        let payload = unified_push_registration("https://ntfy.example/upXYZ?up=1", false).unwrap();
        let json: serde_json::Value = serde_json::to_value(&payload).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "provider": "unified_push",
                "projectId": "",
                "target": {
                    "kind": "unified_push",
                    "endpoint": "https://ntfy.example/upXYZ?up=1"
                }
            })
        );
    }

    #[test]
    fn unified_push_endpoint_validation_enforces_transport_boundaries() {
        for invalid in [
            "",
            "   ",
            "not-a-url",
            "http://ntfy.example/topic",
            "https://user:pass@ntfy.example/topic",
            "https://ntfy.example/topic#secret",
        ] {
            assert!(
                unified_push_registration(invalid, false).is_err(),
                "expected rejection for {invalid}"
            );
            assert!(
                unified_push_registration(invalid, true).is_err(),
                "expected rejection in local mode for {invalid}"
            );
        }
        assert!(unified_push_registration("http://127.0.0.1:8085/up1", false).is_err());
        assert!(unified_push_registration("http://127.0.0.1:8085/up1?up=1", true).is_ok());
        assert!(unified_push_registration("http://10.0.2.2:8085/up1", true).is_ok());
    }

    #[tokio::test]
    async fn register_unified_push_sends_exact_put_request_and_checks_ack() {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let device_id = Uuid::new_v4();
        let endpoint = format!("http://{addr}/up-topic?up=1");
        let expected_path = format!("/v1/devices/{device_id}/push");

        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let n = socket.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    let headers = std::str::from_utf8(&raw[..pos]).unwrap();
                    let content_length = headers
                        .lines()
                        .find_map(|line| {
                            let (k, v) = line.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())?
                        })
                        .unwrap_or(0);
                    if raw.len() >= pos + 4 + content_length {
                        let body = raw[pos + 4..pos + 4 + content_length].to_vec();
                        let response_body = serde_json::json!({
                            "deviceId": device_id,
                            "status": "registered"
                        })
                        .to_string();
                        let response = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            response_body.len(),
                            response_body
                        );
                        socket.write_all(response.as_bytes()).await.unwrap();
                        return (headers.to_owned(), body);
                    }
                }
            }
            panic!("incomplete HTTP request");
        });

        let client = Client::new(format!("http://{addr}"), Some("tok-1".into()), true).unwrap();
        client
            .register_unified_push(device_id.to_string(), endpoint.clone())
            .await
            .unwrap();

        let (headers, body) = server.await.unwrap();
        let request_line = headers.lines().next().unwrap();
        assert_eq!(request_line, format!("PUT {expected_path} HTTP/1.1"));
        assert!(
            headers
                .lines()
                .any(|l| l.eq_ignore_ascii_case("authorization: Bearer tok-1"))
        );
        let sent_json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            sent_json,
            serde_json::json!({
                "provider": "unified_push",
                "projectId": "",
                "target": {
                    "kind": "unified_push",
                    "endpoint": endpoint
                }
            })
        );
    }

    #[tokio::test]
    async fn register_unified_push_rejects_mismatched_or_revoked_ack() {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let device_id = Uuid::new_v4();
        let wrong_id = Uuid::new_v4();

        let server = tokio::spawn(async move {
            for response_json in [
                serde_json::json!({ "deviceId": wrong_id, "status": "registered" }),
                serde_json::json!({ "deviceId": device_id, "status": "revoked" }),
            ] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let _ = socket.read(&mut buf).await.unwrap();
                let body = response_json.to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });

        let client = Client::new(format!("http://{addr}"), None, true).unwrap();
        let endpoint = format!("http://{addr}/up-topic");
        for _ in 0..2 {
            let err = client
                .register_unified_push(device_id.to_string(), endpoint.clone())
                .await
                .unwrap_err();
            assert!(matches!(err, ClientError::InvalidResponse));
        }
        server.await.unwrap();
    }

    #[tokio::test]
    async fn improvement_grant_session_select_and_revoke_round_trip() {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let owner_id = Uuid::new_v4();
        let agent_id = Uuid::new_v4();
        let grant_id = Uuid::new_v4();
        let expected_grant_path = format!("/v1/agents/{agent_id}/improvement-grant");
        let expected_revoke_path = format!("/v1/agents/{agent_id}/improvement-grant/{grant_id}");

        let grant_json = serde_json::json!({
            "id": grant_id,
            "agentId": agent_id,
            "purpose": "improvement",
            "version": 3,
            "mode": "full_access",
            "scopes": [],
            "revokedAt": null
        });
        let session_json = serde_json::json!({
            "ownerId": owner_id,
            "agent": {
                "id": agent_id,
                "ownerId": owner_id,
                "engine": "chopin",
                "createdAt": "2026-12-20T00:00:00Z"
            },
            "grant": null,
            "improvementGrant": grant_json
        });

        let server = tokio::spawn(async move {
            let mut requests = Vec::new();
            for (status, body) in [
                ("200 OK", session_json.to_string()),
                ("200 OK", grant_json.to_string()),
                ("204 No Content", String::new()),
            ] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let n = socket.read(&mut buf).await.unwrap();
                let raw = String::from_utf8_lossy(&buf[..n]).into_owned();
                requests.push(raw.lines().next().unwrap_or_default().to_owned());
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
            requests
        });

        let client = Client::new(format!("http://{addr}"), Some("tok-imp".into()), true).unwrap();
        let session = client.session().await.unwrap();
        assert_eq!(
            session.improvement_grant.as_ref().map(|g| g.id.as_str()),
            Some(grant_id.to_string().as_str())
        );
        let selected = client
            .select_improvement_grant(agent_id.to_string(), Permission::FullAccess, vec![])
            .await
            .unwrap();
        assert_eq!(selected.id, grant_id.to_string());
        assert_eq!(selected.version, 3);
        client
            .revoke_improvement_grant(agent_id.to_string(), grant_id.to_string())
            .await
            .unwrap();

        let requests = server.await.unwrap();
        assert_eq!(
            requests,
            vec![
                "GET /v1/self HTTP/1.1".to_owned(),
                format!("PUT {expected_grant_path} HTTP/1.1"),
                format!("DELETE {expected_revoke_path} HTTP/1.1"),
            ]
        );
    }
}
