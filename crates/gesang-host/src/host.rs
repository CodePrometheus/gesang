//! Minimal, batteries-included public HTTP and SSE gateway builder.

use std::{
    collections::BTreeMap,
    num::{NonZeroU64, NonZeroUsize},
    sync::Arc,
    time::Duration,
};

use async_trait::async_trait;
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, OriginalUri, Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware,
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use gesang_api::{
    CapabilityScope, CommandReceipt, CommandSubmission, ConversationState, CorrectionKind,
    DevicePushRegistration, DeviceSummary, GoalArtifactsResponse, GoalPage, GoalSnapshot, Grant,
    GrantSelection, HeldChange, JsonFieldRule, JsonMatchCondition, LoopChange, LoopSettings,
    LoopSettingsPatch, LoopStanding, McpServerConfig, ModelChoices, ModelSettingsSnapshot,
    ModelSettingsUpdate, PublishedArtifact, PushRegistration, RsiCorrectionAnswerRequest,
    RsiDecisionRequest, RsiEvolveResult, RsiSummary, RsiUndoRequest, Schedule, ScheduleDefinition,
    ScheduleSpec, ServerConfiguration, SessionSnapshot, TranscriptPage, WebhookFilter,
    WebhookIngestResponse, WebhookIngestStatus, WebhookTrigger, WebhookTriggerDefinition,
};
use gesang_core::{
    CommandAdmissionCheck, CoordinationTransaction, Error, Kernel, Runtime, WebhookOutcome,
};
use gesang_services::Caller;
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::{Semaphore, watch};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    ArtifactDownloadPolicy, ArtifactRead, CommandGatewayPolicy, EngineAdapter, HubSseHub,
    PersonalCredentialChange, PersonalCredentialClaims, PushDispatcher, SseHub, UnifiedPushPolicy,
    auth::{AuthenticatedCaller, CallerAuthenticator, authenticate_headers},
    commands::{observe_command_scope, submit_command_scope},
    goals::{attachment, observe_goal_scope},
    multi_host::MultiHostState,
    openapi,
    push::validate_unified_push_endpoint,
    routes::{ApiFailure, no_store},
};

const DEFAULT_MAX_BODY_BYTES: usize = 1024 * 1024;
const DEFAULT_MAX_FILE_BYTES: usize = 32 * 1024 * 1024;
const DEFAULT_CONCURRENT_DOWNLOADS: usize = 16;
const DEFAULT_SSE_HEARTBEAT: Duration = Duration::from_secs(15);
const DEFAULT_SSE_REPLAY_CAPACITY: usize = 256;

/// Error returned when [`GesangHostBuilder::build`] receives an invalid configuration.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum HostBuildError {
    /// Download concurrency exceeds Tokio's semaphore capacity.
    #[error("download concurrency exceeds semaphore capacity")]
    DownloadConcurrencyExceeded,
    /// SSE heartbeat interval must be positive.
    #[error("SSE heartbeat interval must be positive")]
    InvalidHeartbeatInterval,
}

/// Fluent builder for assembling a complete public [`GesangHost`] router.
#[derive(Debug)]
pub struct GesangHostBuilder {
    kernel: Arc<Kernel>,
    engine: Arc<EngineAdapter>,
    authenticator: Arc<dyn CallerAuthenticator>,
    artifact_policy: ArtifactDownloadPolicy,
    max_body_bytes: NonZeroUsize,
    public_metadata: Option<ServerConfiguration>,
    command_policy: Option<Arc<dyn CommandGatewayPolicy>>,
    personal_credential_claims: Option<PersonalCredentialClaims>,
    sse_heartbeat_interval: Duration,
    sse_replay_capacity: NonZeroUsize,
    shutdown_rx: Option<watch::Receiver<bool>>,
    unified_push_policy: UnifiedPushPolicy,
    push_dispatcher: Option<PushDispatcher>,
    ui_build_id: String,
    releases_dir: Option<std::path::PathBuf>,
    web_bundle_dir: Option<std::path::PathBuf>,
}

impl GesangHostBuilder {
    /// Starts building a [`GesangHost`] from the core kernel, engine adapter, and authenticator.
    #[must_use]
    pub fn new(
        kernel: Arc<Kernel>,
        engine: Arc<EngineAdapter>,
        authenticator: Arc<dyn CallerAuthenticator>,
    ) -> Self {
        Self {
            kernel,
            engine,
            authenticator,
            artifact_policy: ArtifactDownloadPolicy {
                max_file_bytes: NonZeroUsize::new(DEFAULT_MAX_FILE_BYTES)
                    .unwrap_or(NonZeroUsize::MIN),
                concurrent_downloads: NonZeroUsize::new(DEFAULT_CONCURRENT_DOWNLOADS)
                    .unwrap_or(NonZeroUsize::MIN),
            },
            max_body_bytes: NonZeroUsize::new(DEFAULT_MAX_BODY_BYTES).unwrap_or(NonZeroUsize::MIN),
            public_metadata: None,
            command_policy: None,
            personal_credential_claims: None,
            sse_heartbeat_interval: DEFAULT_SSE_HEARTBEAT,
            sse_replay_capacity: NonZeroUsize::new(DEFAULT_SSE_REPLAY_CAPACITY)
                .unwrap_or(NonZeroUsize::MIN),
            shutdown_rx: None,
            unified_push_policy: UnifiedPushPolicy::default(),
            push_dispatcher: None,
            ui_build_id: "dev-unembedded".to_owned(),
            releases_dir: std::env::var("GESANG_RELEASES_DIR")
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .map(std::path::PathBuf::from),
            web_bundle_dir: std::env::var("GESANG_WEB_BUNDLE_DIR")
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .map(std::path::PathBuf::from),
        }
    }

    /// Sets the deterministic Web Console build identifier exposed by `GET /v1/version`.
    #[must_use]
    pub fn ui_build_id(mut self, ui_build_id: impl Into<String>) -> Self {
        self.ui_build_id = ui_build_id.into();
        self
    }

    /// Sets the directory hosting OTA release bundles and `manifest.json`.
    #[must_use]
    pub fn releases_dir(mut self, releases_dir: std::path::PathBuf) -> Self {
        self.releases_dir = Some(releases_dir);
        self
    }

    /// Sets the writable directory used for zero-restart hot-swappable web bundles.
    #[must_use]
    pub fn web_bundle_dir(mut self, web_bundle_dir: std::path::PathBuf) -> Self {
        self.web_bundle_dir = Some(web_bundle_dir);
        self
    }

    /// Configures origin allowlist and loopback policy for UnifiedPush endpoint registration.
    #[must_use]
    pub fn unified_push_policy(mut self, policy: UnifiedPushPolicy) -> Self {
        self.unified_push_policy = policy;
        self
    }

    /// Attaches an asynchronous push dispatcher for attention and terminal goal transitions.
    #[must_use]
    pub fn push_dispatcher(mut self, dispatcher: PushDispatcher) -> Self {
        self.push_dispatcher = Some(dispatcher);
        self
    }

    /// Attaches a shutdown signal so active SSE streams close promptly on `SIGTERM`/`SIGINT`.
    #[must_use]
    pub fn shutdown(mut self, shutdown_rx: watch::Receiver<bool>) -> Self {
        self.shutdown_rx = Some(shutdown_rx);
        self
    }

    /// Sets per-file and concurrency limits for artifact downloads.
    #[must_use]
    pub fn artifact_policy(mut self, policy: ArtifactDownloadPolicy) -> Self {
        self.artifact_policy = policy;
        self
    }

    /// Sets the maximum accepted JSON request body size in bytes.
    #[must_use]
    pub fn max_body_bytes(mut self, bytes: NonZeroUsize) -> Self {
        self.max_body_bytes = bytes;
        self
    }

    /// Sets the public discovery metadata served at `/.well-known/gesang-configuration`.
    #[must_use]
    pub fn public_metadata(mut self, metadata: ServerConfiguration) -> Self {
        self.public_metadata = Some(metadata);
        self
    }

    /// Attaches a transactional command admission policy (for example [`gesang_services::ServiceAccess`]).
    #[must_use]
    pub fn command_policy(mut self, policy: Arc<dyn CommandGatewayPolicy>) -> Self {
        self.command_policy = Some(policy);
        self
    }

    /// Attaches the private in-memory handoff used by `PUT /v1/agents/{agent_id}/model-settings`.
    #[must_use]
    pub fn personal_credential_claims(mut self, claims: PersonalCredentialClaims) -> Self {
        self.personal_credential_claims = Some(claims);
        self
    }

    /// Sets the keep-alive interval for SSE event streams.
    #[must_use]
    pub fn sse_heartbeat_interval(mut self, interval: Duration) -> Self {
        self.sse_heartbeat_interval = interval;
        self
    }

    /// Sets the per-agent bounded replay capacity for `Last-Event-ID` resumption.
    #[must_use]
    pub fn sse_replay_capacity(mut self, capacity: NonZeroUsize) -> Self {
        self.sse_replay_capacity = capacity;
        self
    }

    /// Validates configuration and builds the [`GesangHost`].
    ///
    /// # Errors
    /// Returns [`HostBuildError`] if download concurrency or SSE heartbeat settings are invalid.
    pub fn build(self) -> Result<GesangHost, HostBuildError> {
        if self.artifact_policy.concurrent_downloads.get() > Semaphore::MAX_PERMITS {
            return Err(HostBuildError::DownloadConcurrencyExceeded);
        }
        if self.sse_heartbeat_interval.is_zero() {
            return Err(HostBuildError::InvalidHeartbeatInterval);
        }
        let (default_shutdown_tx, shutdown_rx) = match self.shutdown_rx.clone() {
            Some(rx) => (None, rx),
            None => {
                let (tx, rx) = watch::channel(false);
                (Some(Arc::new(tx)), rx)
            }
        };
        let mut sse_hub = SseHub::new(self.sse_replay_capacity, self.sse_heartbeat_interval);
        if let Some(shutdown_rx) = self.shutdown_rx {
            sse_hub = sse_hub.with_shutdown(shutdown_rx);
        }
        if let Some(dispatcher) = &self.push_dispatcher {
            sse_hub = sse_hub.with_push_dispatcher(dispatcher.clone());
        }
        let hub_sse = HubSseHub::new(
            self.sse_replay_capacity,
            self.sse_heartbeat_interval,
            shutdown_rx.clone(),
        )
        .with_default_shutdown_tx(default_shutdown_tx.clone());
        let multi_host = MultiHostState::new(
            self.kernel.store().clone(),
            self.authenticator.clone(),
            hub_sse.clone(),
            self.push_dispatcher,
            shutdown_rx,
            default_shutdown_tx,
            self.ui_build_id,
            self.releases_dir,
            self.web_bundle_dir,
        );
        let state = HostState {
            kernel: self.kernel,
            engine: self.engine,
            authenticator: self.authenticator,
            max_file_bytes: self.artifact_policy.max_file_bytes,
            downloads: Arc::new(Semaphore::new(
                self.artifact_policy.concurrent_downloads.get(),
            )),
            public_metadata: self.public_metadata,
            command_policy: self.command_policy,
            personal_credential_claims: self.personal_credential_claims,
            sse_hub,
            hub_sse,
            openapi: Arc::new(openapi::document()),
            unified_push_policy: self.unified_push_policy,
        };
        Ok(GesangHost {
            state,
            multi_host,
            max_body_bytes: self.max_body_bytes,
        })
    }
}

/// Assembled public HTTP and SSE gateway ready to mount into an Axum server.
#[derive(Clone, Debug)]
pub struct GesangHost {
    state: HostState,
    multi_host: MultiHostState,
    max_body_bytes: NonZeroUsize,
}

impl GesangHost {
    /// Returns a [`GesangHostBuilder`] with sensible defaults.
    #[must_use]
    pub fn builder(
        kernel: Arc<Kernel>,
        engine: Arc<EngineAdapter>,
        authenticator: Arc<dyn CallerAuthenticator>,
    ) -> GesangHostBuilder {
        GesangHostBuilder::new(kernel, engine, authenticator)
    }

    /// Returns the generated OpenAPI 3.1.0 specification.
    #[must_use]
    pub fn openapi(&self) -> &Value {
        &self.state.openapi
    }

    /// Returns the SSE hub used for `/v1/agents/{agent_id}/events`.
    #[must_use]
    pub fn sse_hub(&self) -> &SseHub {
        &self.state.sse_hub
    }

    /// Returns the unified multi-host SSE hub used for `/v1/hub/events`.
    #[must_use]
    pub fn hub_sse(&self) -> &HubSseHub {
        &self.state.hub_sse
    }

    /// Builds a single Axum [`Router`] exposing all public HTTP, SSE, and OpenAPI routes.
    pub fn router(&self) -> Router {
        Router::new()
            .route(
                "/.well-known/gesang-configuration",
                get(server_configuration),
            )
            .route("/v1/openapi.json", get(openapi_spec))
            .route("/v1/self", get(session_snapshot))
            .route("/v1/agents/{agent_id}/grant", put(select_grant))
            .route(
                "/v1/agents/{agent_id}/grant/{grant_id}",
                delete(revoke_grant),
            )
            .route(
                "/v1/agents/{agent_id}/improvement-grant",
                put(select_improvement_grant),
            )
            .route(
                "/v1/agents/{agent_id}/improvement-grant/{grant_id}",
                delete(revoke_improvement_grant),
            )
            .route("/v1/agents/{agent_id}/commands", post(submit_command))
            .route("/v1/requests/{request_id}", get(get_receipt))
            .route("/v1/agents/{agent_id}/goals", get(list_goals))
            .route("/v1/agents/{agent_id}/goals/{goal_id}", get(get_goal))
            .route(
                "/v1/agents/{agent_id}/goals/{goal_id}/conversation",
                get(get_conversation),
            )
            .route(
                "/v1/agents/{agent_id}/conversations/{conversation_id}/entries",
                get(list_entries),
            )
            .route(
                "/v1/agents/{agent_id}/goals/{goal_id}/artifacts",
                get(list_artifacts),
            )
            .route(
                "/v1/agents/{agent_id}/goals/{goal_id}/artifacts/{artifact_id}",
                get(download_artifact),
            )
            .route("/v1/agents/{agent_id}/events", get(stream_events))
            .route("/v1/agents/{agent_id}/models", get(list_models))
            .route(
                "/v1/agents/{agent_id}/model-settings",
                get(get_model_settings).put(update_model_settings),
            )
            .route(
                "/v1/agents/{agent_id}/mcp/{name}",
                put(set_mcp_server).delete(delete_mcp_server),
            )
            .route("/v1/agents/{agent_id}/rsi/summary", get(rsi_summary))
            .route("/v1/agents/{agent_id}/rsi/evolve", post(rsi_evolve))
            .route("/v1/agents/{agent_id}/rsi/standing", get(rsi_standing))
            .route("/v1/agents/{agent_id}/rsi/changes", get(rsi_changes))
            .route("/v1/agents/{agent_id}/rsi/held", get(rsi_held))
            .route(
                "/v1/agents/{agent_id}/rsi/corrections",
                get(rsi_corrections),
            )
            .route("/v1/agents/{agent_id}/rsi/undo", post(rsi_undo))
            .route(
                "/v1/agents/{agent_id}/rsi/changes/{id}/undo",
                post(rsi_undo_by_id),
            )
            .route(
                "/v1/agents/{agent_id}/rsi/held/{id}/decide",
                post(rsi_decide),
            )
            .route(
                "/v1/agents/{agent_id}/rsi/corrections/{key}/answer",
                post(rsi_answer_correction),
            )
            .route(
                "/v1/agents/{agent_id}/rsi/settings",
                get(get_rsi_settings).put(rsi_settings),
            )
            .route("/v1/devices", get(list_devices))
            .route("/v1/devices/{device_id}", delete(revoke_device))
            .route(
                "/v1/devices/{device_id}/push",
                put(register_device_push).delete(revoke_device_push),
            )
            .route(
                "/v1/agents/{agent_id}/schedules",
                get(list_schedules).post(create_schedule),
            )
            .route(
                "/v1/agents/{agent_id}/schedules/{schedule_id}",
                delete(delete_schedule),
            )
            .route(
                "/v1/agents/{agent_id}/webhooks",
                get(list_webhooks).post(create_webhook),
            )
            .route(
                "/v1/agents/{agent_id}/webhooks/{webhook_id}",
                delete(delete_webhook),
            )
            .route("/v1/webhooks/{webhook_id}", post(ingest_webhook))
            .layer(DefaultBodyLimit::max(self.max_body_bytes.get()))
            .layer(middleware::map_response(no_store))
            .with_state(self.state.clone())
            .merge(
                self.multi_host
                    .clone()
                    .router()
                    .layer(DefaultBodyLimit::max(self.max_body_bytes.get()))
                    .layer(middleware::map_response(no_store)),
            )
            .layer(middleware::from_fn(global_cookie_csrf_guard))
    }
}

async fn global_cookie_csrf_guard(
    request: axum::extract::Request,
    next: middleware::Next,
) -> axum::response::Response {
    if !matches!(
        *request.method(),
        axum::http::Method::GET | axum::http::Method::HEAD | axum::http::Method::OPTIONS
    ) && !request.headers().contains_key(header::AUTHORIZATION)
        && crate::biometric_auth::extract_cookie_token(request.headers()).is_some()
        && let Err(failure) =
            crate::biometric_auth::check_csrf_for_cookie_request(request.headers())
    {
        return failure.into_response();
    }
    next.run(request).await
}

#[derive(Clone, Debug)]
struct HostState {
    kernel: Arc<Kernel>,
    engine: Arc<EngineAdapter>,
    authenticator: Arc<dyn CallerAuthenticator>,
    max_file_bytes: NonZeroUsize,
    downloads: Arc<Semaphore>,
    public_metadata: Option<ServerConfiguration>,
    command_policy: Option<Arc<dyn CommandGatewayPolicy>>,
    personal_credential_claims: Option<PersonalCredentialClaims>,
    sse_hub: SseHub,
    hub_sse: HubSseHub,
    openapi: Arc<Value>,
    unified_push_policy: UnifiedPushPolicy,
}

impl HostState {
    async fn authenticate(&self, headers: &HeaderMap) -> Result<AuthenticatedCaller, ApiFailure> {
        authenticate_headers(&*self.authenticator, headers).await
    }

    async fn runtime_for(
        &self,
        headers: &HeaderMap,
        agent_id: Uuid,
        scope: CapabilityScope,
        hidden_forbidden: bool,
    ) -> Result<Runtime, ApiFailure> {
        let caller = self.authenticate(headers).await?;
        if !caller.scopes.allows(&scope) {
            return Err(if hidden_forbidden {
                ApiFailure::not_found()
            } else {
                ApiFailure::forbidden()
            });
        }
        Ok(self
            .kernel
            .ensure_owner_runtime(&caller.owner, agent_id)
            .await?)
    }
}

struct CheckedAdmission<'a> {
    policy: &'a dyn CommandGatewayPolicy,
    caller: Caller,
    scope: CapabilityScope,
}

#[async_trait]
impl CommandAdmissionCheck for CheckedAdmission<'_> {
    async fn authorize(&self, tx: &mut CoordinationTransaction<'_, '_>) -> gesang_core::Result<()> {
        self.policy.authorize(tx, &self.caller, &self.scope).await
    }
}

async fn server_configuration(
    State(state): State<HostState>,
) -> Result<Json<ServerConfiguration>, ApiFailure> {
    state
        .public_metadata
        .clone()
        .map(Json)
        .ok_or_else(ApiFailure::not_found)
}

async fn openapi_spec(State(state): State<HostState>) -> Json<Value> {
    Json((*state.openapi).clone())
}

async fn session_snapshot(
    State(state): State<HostState>,
    headers: HeaderMap,
) -> Result<Json<SessionSnapshot>, ApiFailure> {
    let caller = state.authenticate(&headers).await?;
    Ok(Json(state.kernel.store().session(&caller.owner).await?))
}

async fn select_grant(
    State(state): State<HostState>,
    headers: HeaderMap,
    Path(agent_id): Path<Uuid>,
    Json(selection): Json<GrantSelection>,
) -> Result<Json<Grant>, ApiFailure> {
    let caller = state.authenticate(&headers).await?;
    Ok(Json(
        state
            .kernel
            .store()
            .select_grant(&caller.owner, agent_id, &selection)
            .await?,
    ))
}

async fn revoke_grant(
    State(state): State<HostState>,
    headers: HeaderMap,
    Path((agent_id, grant_id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiFailure> {
    let caller = state.authenticate(&headers).await?;
    state
        .kernel
        .store()
        .revoke_grant_for(
            &caller.owner,
            agent_id,
            grant_id,
            gesang_api::GrantPurpose::Task,
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn select_improvement_grant(
    State(state): State<HostState>,
    headers: HeaderMap,
    Path(agent_id): Path<Uuid>,
    Json(selection): Json<GrantSelection>,
) -> Result<Json<Grant>, ApiFailure> {
    let caller = state.authenticate(&headers).await?;
    Ok(Json(
        state
            .kernel
            .store()
            .select_grant_for(
                &caller.owner,
                agent_id,
                gesang_api::GrantPurpose::Improvement,
                &selection,
            )
            .await?,
    ))
}

async fn revoke_improvement_grant(
    State(state): State<HostState>,
    headers: HeaderMap,
    Path((agent_id, grant_id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiFailure> {
    let caller = state.authenticate(&headers).await?;
    state
        .kernel
        .store()
        .revoke_grant_for(
            &caller.owner,
            agent_id,
            grant_id,
            gesang_api::GrantPurpose::Improvement,
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn submit_command(
    State(state): State<HostState>,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
    Path(agent_id): Path<Uuid>,
    Json(request): Json<CommandSubmission>,
) -> Result<Response, ApiFailure> {
    let scope = submit_command_scope(agent_id);
    let caller = state.authenticate(&headers).await?;
    if !caller.scopes.allows(&scope) {
        return Err(ApiFailure::forbidden());
    }
    let receipt = match (state.command_policy.as_ref(), caller.service_caller) {
        (Some(policy), Some(service_caller)) => {
            let admission = CheckedAdmission {
                policy: &**policy,
                caller: service_caller,
                scope,
            };
            state
                .kernel
                .submit_checked(&caller.owner, agent_id, &request, &admission)
                .await
        }
        _ => state.kernel.submit(&caller.owner, agent_id, &request).await,
    }
    .map_err(|error| match error {
        Error::InvalidCommand(_) => ApiFailure::invalid(),
        _ => error.into(),
    })?;

    let (version_root, _) = uri
        .path()
        .rsplit_once("/agents/")
        .ok_or_else(ApiFailure::unavailable)?;
    let location =
        HeaderValue::from_str(&format!("{version_root}/requests/{}", receipt.request_id))
            .map_err(|_| ApiFailure::unavailable())?;
    let status = match receipt.state {
        gesang_api::DeliveryState::Pending => StatusCode::ACCEPTED,
        gesang_api::DeliveryState::Accepted | gesang_api::DeliveryState::Rejected => StatusCode::OK,
    };
    Ok((status, [(header::LOCATION, location)], Json(receipt)).into_response())
}

async fn get_receipt(
    State(state): State<HostState>,
    headers: HeaderMap,
    Path(request_id): Path<Uuid>,
) -> Result<Json<CommandReceipt>, ApiFailure> {
    let caller = state.authenticate(&headers).await?;
    let receipt = state
        .kernel
        .store()
        .receipt(&caller.owner, request_id)
        .await?;
    if !caller
        .scopes
        .allows(&observe_command_scope(receipt.agent_id))
    {
        return Err(ApiFailure::not_found());
    }
    Ok(Json(receipt))
}

#[derive(Deserialize)]
struct PageQuery {
    limit: NonZeroU64,
    cursor: Option<String>,
}

async fn list_goals(
    State(state): State<HostState>,
    headers: HeaderMap,
    Path(agent_id): Path<Uuid>,
    Query(query): Query<PageQuery>,
) -> Result<Json<GoalPage>, ApiFailure> {
    let runtime = state
        .runtime_for(&headers, agent_id, observe_goal_scope(agent_id), true)
        .await?;
    Ok(Json(
        state
            .engine
            .goals(&runtime, query.limit, query.cursor.as_deref())
            .await
            .map_err(|error| match error {
                Error::InvalidCommand(_) => ApiFailure::invalid(),
                _ => error.into(),
            })?,
    ))
}

async fn get_goal(
    State(state): State<HostState>,
    headers: HeaderMap,
    Path((agent_id, goal_id)): Path<(Uuid, String)>,
) -> Result<Json<GoalSnapshot>, ApiFailure> {
    let runtime = state
        .runtime_for(&headers, agent_id, observe_goal_scope(agent_id), true)
        .await?;
    Ok(Json(state.engine.goal(&runtime, &goal_id).await?))
}

async fn get_conversation(
    State(state): State<HostState>,
    headers: HeaderMap,
    Path((agent_id, goal_id)): Path<(Uuid, String)>,
) -> Result<Json<ConversationState>, ApiFailure> {
    let runtime = state
        .runtime_for(&headers, agent_id, observe_goal_scope(agent_id), true)
        .await?;
    let goal = state.engine.goal(&runtime, &goal_id).await?;
    Ok(Json(
        state
            .engine
            .conversation(&runtime, goal.conversation_id)
            .await?,
    ))
}

async fn list_artifacts(
    State(state): State<HostState>,
    headers: HeaderMap,
    Path((agent_id, goal_id)): Path<(Uuid, String)>,
) -> Result<Json<GoalArtifactsResponse<PublishedArtifact>>, ApiFailure> {
    let runtime = state
        .runtime_for(&headers, agent_id, observe_goal_scope(agent_id), true)
        .await?;
    Ok(Json(GoalArtifactsResponse {
        artifacts: state.engine.goal_artifacts(&runtime, &goal_id).await?,
    }))
}

async fn download_artifact(
    State(state): State<HostState>,
    headers: HeaderMap,
    Path((agent_id, goal_id, artifact_id)): Path<(Uuid, String, Uuid)>,
) -> Result<Response, ApiFailure> {
    let runtime = state
        .runtime_for(&headers, agent_id, observe_goal_scope(agent_id), true)
        .await?;
    let slot = state
        .downloads
        .clone()
        .try_acquire_owned()
        .map_err(|_| ApiFailure::unavailable())?;
    let file = match state
        .engine
        .goal_artifact(&runtime, &goal_id, artifact_id, state.max_file_bytes)
        .await?
    {
        ArtifactRead::Complete(file) => file,
        ArtifactRead::Missing => return Err(ApiFailure::not_found()),
        ArtifactRead::TooLarge => return Err(ApiFailure::artifact_too_large()),
    };
    attachment(file, slot)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EventsQuery {
    goal_id: Option<String>,
    conversation_id: Option<u64>,
}

fn is_valid_last_event_id(raw: &str) -> bool {
    if raw.is_empty() || raw.contains('\0') {
        return false;
    }
    if raw.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    raw.rsplit_once(':').is_some_and(|(boot_id, seq)| {
        !boot_id.is_empty() && !seq.is_empty() && seq.bytes().all(|b| b.is_ascii_digit())
    })
}

async fn stream_events(
    State(state): State<HostState>,
    headers: HeaderMap,
    Path(agent_id): Path<Uuid>,
    Query(query): Query<EventsQuery>,
) -> Result<Response, ApiFailure> {
    let last_event_id = headers
        .get("last-event-id")
        .map(|value| {
            value
                .to_str()
                .ok()
                .map(str::trim)
                .filter(|raw| is_valid_last_event_id(raw))
                .map(ToOwned::to_owned)
                .ok_or_else(ApiFailure::invalid)
        })
        .transpose()?;
    let caller = state.authenticate(&headers).await?;
    let runtime = if query.goal_id.is_some() || query.conversation_id.is_some() {
        Some(
            state
                .runtime_for(&headers, agent_id, observe_goal_scope(agent_id), true)
                .await?,
        )
    } else {
        if !caller.scopes.allows(&observe_goal_scope(agent_id)) {
            return Err(ApiFailure::not_found());
        }
        state.kernel.store().agent(&caller.owner, agent_id).await?;
        state.kernel.store().runtime(agent_id).await.ok()
    };
    let sse = state
        .sse_hub
        .stream(
            state.engine.clone(),
            caller.owner,
            caller.device_id,
            runtime,
            agent_id,
            last_event_id,
            query.goal_id,
            query.conversation_id,
        )
        .await?;
    Ok(sse.into_response())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EntriesQuery {
    limit: NonZeroU64,
    cursor: Option<String>,
    at_or_before: Option<u64>,
}

async fn list_entries(
    State(state): State<HostState>,
    headers: HeaderMap,
    Path((agent_id, conversation_id)): Path<(Uuid, u64)>,
    Query(query): Query<EntriesQuery>,
) -> Result<Json<TranscriptPage>, ApiFailure> {
    let runtime = state
        .runtime_for(&headers, agent_id, observe_goal_scope(agent_id), true)
        .await?;
    Ok(Json(
        state
            .engine
            .entries(
                &runtime,
                conversation_id,
                query.limit,
                query.cursor.as_deref(),
                query.at_or_before,
            )
            .await?,
    ))
}

async fn set_mcp_server(
    State(state): State<HostState>,
    headers: HeaderMap,
    Path((agent_id, name)): Path<(Uuid, String)>,
    Json(config): Json<McpServerConfig>,
) -> Result<StatusCode, ApiFailure> {
    if name.trim().is_empty() || config.url.trim().is_empty() {
        return Err(ApiFailure::invalid());
    }
    let runtime = state
        .runtime_for(&headers, agent_id, submit_command_scope(agent_id), false)
        .await?;
    state
        .engine
        .set_mcp_server(&runtime, &name, &config)
        .await
        .map_err(|error| match error {
            Error::InvalidCommand(_) => ApiFailure::invalid(),
            _ => error.into(),
        })?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_mcp_server(
    State(state): State<HostState>,
    headers: HeaderMap,
    Path((agent_id, name)): Path<(Uuid, String)>,
) -> Result<StatusCode, ApiFailure> {
    if name.trim().is_empty() {
        return Err(ApiFailure::invalid());
    }
    let runtime = state
        .runtime_for(&headers, agent_id, submit_command_scope(agent_id), false)
        .await?;
    state.engine.remove_mcp_server(&runtime, &name).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn rsi_summary(
    State(state): State<HostState>,
    headers: HeaderMap,
    Path(agent_id): Path<Uuid>,
) -> Result<Json<RsiSummary>, ApiFailure> {
    let runtime = state
        .runtime_for(&headers, agent_id, observe_goal_scope(agent_id), true)
        .await?;
    Ok(Json(state.engine.rsi_summary(&runtime).await?))
}

async fn rsi_evolve(
    State(state): State<HostState>,
    headers: HeaderMap,
    Path(agent_id): Path<Uuid>,
) -> Result<(StatusCode, Json<RsiEvolveResult>), ApiFailure> {
    let runtime = state
        .runtime_for(&headers, agent_id, submit_command_scope(agent_id), false)
        .await?;
    let result = state.engine.trigger_rsi_evolve(&runtime).await?;
    Ok((StatusCode::ACCEPTED, Json(result)))
}

async fn rsi_undo_by_id(
    State(state): State<HostState>,
    headers: HeaderMap,
    Path((agent_id, id)): Path<(Uuid, String)>,
) -> Result<StatusCode, ApiFailure> {
    if id.trim().is_empty() {
        return Err(ApiFailure::invalid());
    }
    let runtime = state
        .runtime_for(&headers, agent_id, submit_command_scope(agent_id), false)
        .await?;
    state.engine.undo_loop_change(&runtime, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_devices(
    State(state): State<HostState>,
    headers: HeaderMap,
) -> Result<Json<Vec<DeviceSummary>>, ApiFailure> {
    let caller = state.authenticate(&headers).await?;
    Ok(Json(
        state
            .kernel
            .store()
            .list_devices(Some(&caller.owner))
            .await?,
    ))
}

async fn revoke_device(
    State(state): State<HostState>,
    headers: HeaderMap,
    Path(device_id): Path<Uuid>,
) -> Result<StatusCode, ApiFailure> {
    let caller = state.authenticate(&headers).await?;
    if !caller.scopes.allows_owner_write() {
        return Err(ApiFailure::forbidden());
    }
    state
        .kernel
        .store()
        .revoke_device(Some(&caller.owner), device_id)
        .await?;
    state.sse_hub.disconnect_device(device_id);
    state.hub_sse.disconnect_device(device_id);
    Ok(StatusCode::NO_CONTENT)
}

async fn register_device_push(
    State(state): State<HostState>,
    headers: HeaderMap,
    Path(device_id): Path<Uuid>,
    Json(registration): Json<PushRegistration>,
) -> Result<Json<DevicePushRegistration>, ApiFailure> {
    let caller = state.authenticate(&headers).await?;
    if !caller.scopes.allows_owner_write() {
        return Err(ApiFailure::forbidden());
    }
    if let gesang_api::PushTarget::UnifiedPush { endpoint } = &registration.target {
        validate_unified_push_endpoint(endpoint, &state.unified_push_policy)
            .map_err(|_| ApiFailure::invalid())?;
    }
    Ok(Json(
        state
            .kernel
            .store()
            .register_device_push(&caller.owner, device_id, &registration)
            .await
            .map_err(|error| match error {
                Error::InvalidCommand(_) => ApiFailure::invalid(),
                _ => error.into(),
            })?,
    ))
}

async fn revoke_device_push(
    State(state): State<HostState>,
    headers: HeaderMap,
    Path(device_id): Path<Uuid>,
) -> Result<StatusCode, ApiFailure> {
    let caller = state.authenticate(&headers).await?;
    if !caller.scopes.allows_owner_write() {
        return Err(ApiFailure::forbidden());
    }
    state
        .kernel
        .store()
        .revoke_device_push(&caller.owner, device_id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_models(
    State(state): State<HostState>,
    headers: HeaderMap,
    Path(agent_id): Path<Uuid>,
) -> Result<Json<ModelChoices>, ApiFailure> {
    let runtime = state
        .runtime_for(&headers, agent_id, observe_goal_scope(agent_id), true)
        .await?;
    Ok(Json(state.engine.models(&runtime).await?))
}

async fn get_model_settings(
    State(state): State<HostState>,
    headers: HeaderMap,
    Path(agent_id): Path<Uuid>,
) -> Result<Json<ModelSettingsSnapshot>, ApiFailure> {
    let runtime = state
        .runtime_for(&headers, agent_id, observe_goal_scope(agent_id), true)
        .await?;
    Ok(Json(state.engine.model_settings(&runtime).await?))
}

async fn update_model_settings(
    State(state): State<HostState>,
    headers: HeaderMap,
    Path(agent_id): Path<Uuid>,
    Json(update): Json<ModelSettingsUpdate>,
) -> Result<StatusCode, ApiFailure> {
    let runtime = state
        .runtime_for(&headers, agent_id, submit_command_scope(agent_id), false)
        .await?;
    let claims = state
        .personal_credential_claims
        .as_ref()
        .ok_or_else(ApiFailure::unavailable)?;
    let change = match update {
        ModelSettingsUpdate::Set { provider, key } => {
            if provider.trim().is_empty() || key.trim().is_empty() {
                return Err(ApiFailure::invalid());
            }
            PersonalCredentialChange::Set {
                provider,
                key: Zeroizing::new(key),
            }
        }
        ModelSettingsUpdate::Remove { provider } => {
            if provider.trim().is_empty() {
                return Err(ApiFailure::invalid());
            }
            PersonalCredentialChange::Remove { provider }
        }
    };
    state
        .engine
        .apply_personal_credential_change(&runtime, claims, change)
        .await
        .map_err(|error| match error {
            Error::InvalidCommand(_) => ApiFailure::invalid(),
            _ => error.into(),
        })?;
    Ok(StatusCode::NO_CONTENT)
}

async fn rsi_standing(
    State(state): State<HostState>,
    headers: HeaderMap,
    Path(agent_id): Path<Uuid>,
) -> Result<Json<LoopStanding>, ApiFailure> {
    let runtime = state
        .runtime_for(&headers, agent_id, observe_goal_scope(agent_id), true)
        .await?;
    Ok(Json(state.engine.loop_standing(&runtime).await?))
}

async fn rsi_changes(
    State(state): State<HostState>,
    headers: HeaderMap,
    Path(agent_id): Path<Uuid>,
) -> Result<Json<Vec<LoopChange>>, ApiFailure> {
    let runtime = state
        .runtime_for(&headers, agent_id, observe_goal_scope(agent_id), true)
        .await?;
    Ok(Json(state.engine.loop_changes(&runtime).await?))
}

async fn rsi_held(
    State(state): State<HostState>,
    headers: HeaderMap,
    Path(agent_id): Path<Uuid>,
) -> Result<Json<Vec<HeldChange>>, ApiFailure> {
    let runtime = state
        .runtime_for(&headers, agent_id, observe_goal_scope(agent_id), true)
        .await?;
    Ok(Json(state.engine.loop_held(&runtime).await?))
}

async fn rsi_corrections(
    State(state): State<HostState>,
    headers: HeaderMap,
    Path(agent_id): Path<Uuid>,
) -> Result<Json<Vec<CorrectionKind>>, ApiFailure> {
    let runtime = state
        .runtime_for(&headers, agent_id, observe_goal_scope(agent_id), true)
        .await?;
    Ok(Json(state.engine.loop_corrections(&runtime).await?))
}

async fn rsi_undo(
    State(state): State<HostState>,
    headers: HeaderMap,
    Path(agent_id): Path<Uuid>,
    Json(request): Json<RsiUndoRequest>,
) -> Result<StatusCode, ApiFailure> {
    if request.id.trim().is_empty() {
        return Err(ApiFailure::invalid());
    }
    let runtime = state
        .runtime_for(&headers, agent_id, submit_command_scope(agent_id), false)
        .await?;
    state.engine.undo_loop_change(&runtime, &request.id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn rsi_decide(
    State(state): State<HostState>,
    headers: HeaderMap,
    Path((agent_id, id)): Path<(Uuid, String)>,
    Json(request): Json<RsiDecisionRequest>,
) -> Result<StatusCode, ApiFailure> {
    if id.trim().is_empty() {
        return Err(ApiFailure::invalid());
    }
    let runtime = state
        .runtime_for(&headers, agent_id, submit_command_scope(agent_id), false)
        .await?;
    state
        .engine
        .decide_loop_change(&runtime, &id, request.approve)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn rsi_answer_correction(
    State(state): State<HostState>,
    headers: HeaderMap,
    Path((agent_id, key)): Path<(Uuid, String)>,
    Json(request): Json<RsiCorrectionAnswerRequest>,
) -> Result<StatusCode, ApiFailure> {
    if key.trim().is_empty() {
        return Err(ApiFailure::invalid());
    }
    let runtime = state
        .runtime_for(&headers, agent_id, submit_command_scope(agent_id), false)
        .await?;
    state
        .engine
        .answer_loop_correction(&runtime, &key, request.learn)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn get_rsi_settings(
    State(state): State<HostState>,
    headers: HeaderMap,
    Path(agent_id): Path<Uuid>,
) -> Result<Json<LoopSettings>, ApiFailure> {
    let runtime = state
        .runtime_for(&headers, agent_id, observe_goal_scope(agent_id), true)
        .await?;
    Ok(Json(state.engine.loop_settings(&runtime).await?))
}

async fn rsi_settings(
    State(state): State<HostState>,
    headers: HeaderMap,
    Path(agent_id): Path<Uuid>,
    Json(patch): Json<LoopSettingsPatch>,
) -> Result<Json<LoopSettings>, ApiFailure> {
    if let Some(Some(budget)) = patch.weekly_budget_usd
        && (!budget.is_finite() || budget < 0.0)
    {
        return Err(ApiFailure::invalid());
    }
    if let Some(Some(ref model)) = patch.regular_model
        && model.trim().is_empty()
    {
        return Err(ApiFailure::invalid());
    }
    if let Some(Some(ref model)) = patch.strong_model
        && model.trim().is_empty()
    {
        return Err(ApiFailure::invalid());
    }
    let runtime = state
        .runtime_for(&headers, agent_id, submit_command_scope(agent_id), false)
        .await?;
    Ok(Json(
        state.engine.set_loop_settings(&runtime, &patch).await?,
    ))
}

async fn list_schedules(
    State(state): State<HostState>,
    headers: HeaderMap,
    Path(agent_id): Path<Uuid>,
) -> Result<Json<Vec<Schedule>>, ApiFailure> {
    let caller = state.authenticate(&headers).await?;
    if !caller.scopes.allows(&observe_goal_scope(agent_id)) {
        return Err(ApiFailure::not_found());
    }
    let schedules = state
        .kernel
        .store()
        .list_schedules(&caller.owner, agent_id)
        .await?;
    Ok(Json(schedules.into_iter().map(schedule_to_api).collect()))
}

async fn create_schedule(
    State(state): State<HostState>,
    headers: HeaderMap,
    Path(agent_id): Path<Uuid>,
    Json(definition): Json<ScheduleDefinition>,
) -> Result<(StatusCode, Json<Schedule>), ApiFailure> {
    let caller = state.authenticate(&headers).await?;
    if !caller.scopes.allows(&submit_command_scope(agent_id)) {
        return Err(ApiFailure::forbidden());
    }
    let core_def = gesang_core::ScheduleDefinition {
        name: definition.name,
        spec: match definition.spec {
            ScheduleSpec::Cron { expression } => gesang_core::ScheduleSpec::Cron { expression },
            ScheduleSpec::EveryMs { interval_ms } => {
                gesang_core::ScheduleSpec::EveryMs { interval_ms }
            }
        },
        authorization: definition.authorization,
        payload: definition.payload,
        enabled: definition.enabled,
    };
    let created = state
        .kernel
        .create_schedule(&caller.owner, agent_id, &core_def)
        .await
        .map_err(|error| match error {
            Error::InvalidCommand(_) => ApiFailure::invalid(),
            _ => error.into(),
        })?;
    Ok((StatusCode::CREATED, Json(schedule_to_api(created))))
}

async fn delete_schedule(
    State(state): State<HostState>,
    headers: HeaderMap,
    Path((agent_id, schedule_id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiFailure> {
    let caller = state.authenticate(&headers).await?;
    if !caller.scopes.allows(&submit_command_scope(agent_id)) {
        return Err(ApiFailure::forbidden());
    }
    state
        .kernel
        .store()
        .delete_schedule(&caller.owner, agent_id, schedule_id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_webhooks(
    State(state): State<HostState>,
    headers: HeaderMap,
    Path(agent_id): Path<Uuid>,
) -> Result<Json<Vec<WebhookTrigger>>, ApiFailure> {
    let caller = state.authenticate(&headers).await?;
    if !caller.scopes.allows(&observe_goal_scope(agent_id)) {
        return Err(ApiFailure::not_found());
    }
    let triggers = state
        .kernel
        .store()
        .list_webhook_triggers(&caller.owner, agent_id)
        .await?;
    Ok(Json(triggers.into_iter().map(webhook_to_api).collect()))
}

async fn create_webhook(
    State(state): State<HostState>,
    headers: HeaderMap,
    Path(agent_id): Path<Uuid>,
    Json(definition): Json<WebhookTriggerDefinition>,
) -> Result<(StatusCode, Json<WebhookTrigger>), ApiFailure> {
    let caller = state.authenticate(&headers).await?;
    if !caller.scopes.allows(&submit_command_scope(agent_id)) {
        return Err(ApiFailure::forbidden());
    }
    let core_def = gesang_core::WebhookTriggerDefinition {
        name: definition.name,
        secret: definition.secret,
        filter: filter_to_core(definition.filter),
        authorization: definition.authorization,
        payload: definition.payload,
        enabled: definition.enabled,
    };
    let created = state
        .kernel
        .create_webhook_trigger(&caller.owner, agent_id, &core_def)
        .await
        .map_err(|error| match error {
            Error::InvalidCommand(_) => ApiFailure::invalid(),
            _ => error.into(),
        })?;
    Ok((StatusCode::CREATED, Json(webhook_to_api(created))))
}

async fn delete_webhook(
    State(state): State<HostState>,
    headers: HeaderMap,
    Path((agent_id, webhook_id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiFailure> {
    let caller = state.authenticate(&headers).await?;
    if !caller.scopes.allows(&submit_command_scope(agent_id)) {
        return Err(ApiFailure::forbidden());
    }
    state
        .kernel
        .store()
        .delete_webhook_trigger(&caller.owner, agent_id, webhook_id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn ingest_webhook(
    State(state): State<HostState>,
    headers: HeaderMap,
    Path(webhook_id): Path<Uuid>,
    body: Bytes,
) -> Result<(StatusCode, Json<WebhookIngestResponse>), ApiFailure> {
    let delivery_id = first_header(
        &headers,
        &["x-gesang-delivery", "x-github-delivery", "x-delivery-id"],
    )
    .ok_or_else(ApiFailure::invalid)?;
    let signature = first_header(&headers, &["x-gesang-signature-256", "x-hub-signature-256"])
        .ok_or_else(ApiFailure::forbidden)?;

    let mut header_map = BTreeMap::new();
    for (name, value) in &headers {
        if let Ok(text) = value.to_str() {
            header_map.insert(name.as_str().to_owned(), text.to_owned());
        }
    }

    let outcome = state
        .kernel
        .store()
        .ingest_webhook(webhook_id, &delivery_id, &signature, &header_map, &body)
        .await
        .map_err(|error| match error {
            Error::InvalidCommand(_) => ApiFailure::invalid(),
            _ => error.into(),
        })?;

    let response = match outcome {
        WebhookOutcome::Accepted(receipt) => WebhookIngestResponse {
            status: WebhookIngestStatus::Accepted,
            delivery_id,
            receipt: Some(receipt),
        },
        WebhookOutcome::Filtered => WebhookIngestResponse {
            status: WebhookIngestStatus::Filtered,
            delivery_id,
            receipt: None,
        },
        WebhookOutcome::Disabled => WebhookIngestResponse {
            status: WebhookIngestStatus::Disabled,
            delivery_id,
            receipt: None,
        },
    };
    Ok((StatusCode::ACCEPTED, Json(response)))
}

fn first_header(headers: &HeaderMap, candidates: &[&str]) -> Option<String> {
    for name in candidates {
        if let Some(value) = headers.get(*name)
            && let Ok(text) = value.to_str()
            && !text.trim().is_empty()
        {
            return Some(text.to_owned());
        }
    }
    None
}

fn schedule_to_api(value: gesang_core::Schedule) -> Schedule {
    Schedule {
        id: value.id,
        agent_id: value.agent_id,
        owner_id: value.owner_id,
        name: value.name,
        spec: match value.spec {
            gesang_core::ScheduleSpec::Cron { expression } => ScheduleSpec::Cron { expression },
            gesang_core::ScheduleSpec::EveryMs { interval_ms } => {
                ScheduleSpec::EveryMs { interval_ms }
            }
        },
        authorization: value.authorization,
        payload: value.payload,
        enabled: value.enabled,
        next_fire_at: value.next_fire_at,
        last_fired_at: value.last_fired_at,
        last_request_id: value.last_request_id,
        fire_count: value.fire_count,
        created_at: value.created_at,
        updated_at: value.updated_at,
    }
}

fn filter_to_core(value: WebhookFilter) -> gesang_core::WebhookFilter {
    gesang_core::WebhookFilter {
        headers: value.headers,
        json_rules: value
            .json_rules
            .into_iter()
            .map(|rule| gesang_core::JsonFieldRule {
                path: rule.path,
                condition: match rule.condition {
                    JsonMatchCondition::Exists => gesang_core::JsonMatchCondition::Exists,
                    JsonMatchCondition::Equals { value } => {
                        gesang_core::JsonMatchCondition::Equals { value }
                    }
                    JsonMatchCondition::In { values } => {
                        gesang_core::JsonMatchCondition::In { values }
                    }
                },
            })
            .collect(),
    }
}

fn webhook_to_api(value: gesang_core::WebhookTrigger) -> WebhookTrigger {
    WebhookTrigger {
        id: value.id,
        agent_id: value.agent_id,
        owner_id: value.owner_id,
        name: value.name,
        filter: WebhookFilter {
            headers: value.filter.headers,
            json_rules: value
                .filter
                .json_rules
                .into_iter()
                .map(|rule| JsonFieldRule {
                    path: rule.path,
                    condition: match rule.condition {
                        gesang_core::JsonMatchCondition::Exists => JsonMatchCondition::Exists,
                        gesang_core::JsonMatchCondition::Equals { value } => {
                            JsonMatchCondition::Equals { value }
                        }
                        gesang_core::JsonMatchCondition::In { values } => {
                            JsonMatchCondition::In { values }
                        }
                    },
                })
                .collect(),
        },
        authorization: value.authorization,
        payload: value.payload,
        enabled: value.enabled,
        created_at: value.created_at,
        updated_at: value.updated_at,
    }
}
