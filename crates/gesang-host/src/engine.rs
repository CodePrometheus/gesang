//! Thin HTTP/JSON and SSE bridge client for `/engine/v1/*`.

use std::{
    collections::HashMap,
    fmt::Write as _,
    num::{NonZeroU64, NonZeroUsize},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use gesang_api::{
    ApiProblem, ArtifactContentPage, CommandAuthorization, ConversationRef, ConversationState,
    ConversationView, CorrectionKind, EngineCommand, EngineHealth, EngineModelCatalog,
    EngineReceipt, EngineWake, GoalCommand, GoalPage, GoalSnapshot, HeldChange, LoopChange,
    LoopSettings, LoopSettingsPatch, LoopStanding, McpServerConfig, ModelChoices,
    ModelSettingsSnapshot, PersonalModelClaimRequest, PersonalModelClaimResponse,
    PublishedArtifact, RsiEvolveResult, RsiSummary, TranscriptPage,
};
use gesang_core::{
    CommandRequirements, Dispatch, EngineBridge, EnginePreparation, Error, ExecutionResponse,
    InstancePhase, InstancePurpose, RequiredAuthority, Result, Runtime, Store, Wake,
};
use jiff::Timestamp;
use reqwest::{Client as HttpClient, Method, Response, StatusCode, Url, header};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::{RwLock, watch};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{PersonalCredentialChange, PersonalCredentialClaims};

mod observation;
pub use observation::EngineEventStream;
use observation::{build_default_http_client, encode_path_segment};

/// Authenticated loopback or private HTTP endpoint for one engine writer instance.
#[derive(Clone)]
pub struct EngineEndpoint {
    /// Base URL of the engine process (for example `http://127.0.0.1:8080`).
    pub base_url: String,
    /// Per-instance bearer token sent on every `/engine/v1/*` request.
    pub launch_token: Zeroizing<String>,
}

impl std::fmt::Debug for EngineEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineEndpoint")
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

/// The checked bytes from one original publication.
#[derive(Debug)]
pub struct ArtifactDownload {
    /// Source metadata for the exact publication.
    pub metadata: PublishedArtifact,
    /// Complete, validated file bytes.
    pub bytes: Vec<u8>,
    /// Verified binary SHA-256.
    pub digest: [u8; 32],
}

/// Outcome of checking an original publication against the host's download policy.
#[derive(Debug)]
pub enum ArtifactRead {
    /// The publication does not belong to this goal or has not finished.
    Missing,
    /// The announced file exceeded the host's limit before any page was read.
    TooLarge,
    /// The complete file has been validated.
    Complete(ArtifactDownload),
}

/// Explicit host configuration for `/engine/v1/*` HTTP/SSE bridge operations.
#[derive(Clone, Debug)]
pub struct EngineConnectionPolicy {
    /// Whole-operation deadline for request/response calls (SSE streams stay open).
    pub operation_timeout: Duration,
    /// Idle duration after which a cached endpoint entry is retired.
    pub idle_timeout: Duration,
}

/// Host routing and per-instance bearer token lookup for an exact engine writer.
#[async_trait]
pub trait EngineConnector: Send + Sync {
    /// Independently verifies the runtime locator and returns its bearer-authenticated endpoint.
    async fn connect(&self, runtime: &Runtime) -> Result<EngineEndpoint>;
}

struct CachedEndpoint {
    runtime: Runtime,
    endpoint: EngineEndpoint,
    active: watch::Sender<bool>,
    last_used: Instant,
}

struct PreparingEndpoint {
    runtime: Runtime,
    task: Option<tokio::task::JoinHandle<Result<()>>>,
}

impl Drop for PreparingEndpoint {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

/// Shared HTTP/JSON and SSE bridge to `/engine/v1/*` with writer fencing and bounded downloads.
pub struct EngineAdapter {
    store: Store,
    connector: Arc<dyn EngineConnector>,
    policy: EngineConnectionPolicy,
    http: HttpClient,
    endpoints: Arc<Mutex<HashMap<Uuid, CachedEndpoint>>>,
    preparations: Mutex<HashMap<Uuid, PreparingEndpoint>>,
    accepting: Arc<AtomicBool>,
    calls: Arc<RwLock<()>>,
}

impl std::fmt::Debug for EngineAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineAdapter")
            .field("policy", &self.policy)
            .field("accepting", &self.accepting.load(Ordering::Acquire))
            .finish_non_exhaustive()
    }
}

impl Drop for EngineAdapter {
    fn drop(&mut self) {
        self.accepting.store(false, Ordering::Release);
        let endpoints = self
            .endpoints
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for cached in endpoints.values() {
            cached.active.send_replace(false);
        }
    }
}

impl EngineAdapter {
    /// Builds the thin HTTP/SSE adapter without hidden connection or retry limits.
    pub fn new(
        store: Store,
        connector: Arc<dyn EngineConnector>,
        policy: EngineConnectionPolicy,
    ) -> Result<Self> {
        if policy.operation_timeout.is_zero() || policy.idle_timeout.is_zero() {
            return Err(Error::InvalidCommand(
                "connection durations must be positive".into(),
            ));
        }
        let http = build_default_http_client(policy.operation_timeout)?;
        Ok(Self {
            store,
            connector,
            policy,
            http,
            endpoints: Arc::new(Mutex::new(HashMap::new())),
            preparations: Mutex::new(HashMap::new()),
            accepting: Arc::new(AtomicBool::new(true)),
            calls: Arc::new(RwLock::new(())),
        })
    }

    /// Retires idle cached endpoint entries.
    pub fn reap_idle(&self) -> Result<()> {
        self.endpoints
            .lock()
            .map_err(|_| pool_unavailable())?
            .retain(|_, cached| cached.last_used.elapsed() < self.policy.idle_timeout);
        Ok(())
    }

    /// Checks `/engine/v1/health` on the exact fenced writer.
    pub async fn health(&self, runtime: &Runtime) -> Result<EngineHealth> {
        self.get_json(runtime, "/engine/v1/health", &[]).await
    }

    /// Reads one authoritative goal snapshot from `/engine/v1/goals/{goalId}`.
    pub async fn goal(&self, runtime: &Runtime, goal_id: &str) -> Result<GoalSnapshot> {
        let path = format!("/engine/v1/goals/{}", encode_path_segment(goal_id));
        let snapshot: GoalSnapshot = self.get_json(runtime, &path, &[]).await?;
        self.store.verify_generation(runtime).await?;
        Ok(snapshot)
    }

    /// Resolves the goal bound to a conversation via `/engine/v1/goals/by-conversation/{id}`.
    pub async fn goal_for_conversation(
        &self,
        runtime: &Runtime,
        conversation_id: u64,
    ) -> Result<Option<GoalSnapshot>> {
        let path = format!("/engine/v1/goals/by-conversation/{conversation_id}");
        match self.get_json::<GoalSnapshot>(runtime, &path, &[]).await {
            Ok(snapshot) => {
                self.store.verify_generation(runtime).await?;
                Ok(Some(snapshot))
            }
            Err(Error::NotFound) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Lists immutable publications via `/engine/v1/goals/{goalId}/artifacts`.
    pub async fn goal_artifacts(
        &self,
        runtime: &Runtime,
        goal_id: &str,
    ) -> Result<Vec<PublishedArtifact>> {
        #[derive(serde::Deserialize)]
        struct ArtifactsEnvelope {
            artifacts: Vec<PublishedArtifact>,
        }
        let path = format!(
            "/engine/v1/goals/{}/artifacts",
            encode_path_segment(goal_id)
        );
        let response: ArtifactsEnvelope = self.get_json(runtime, &path, &[]).await?;
        self.store.verify_generation(runtime).await?;
        Ok(response.artifacts)
    }

    /// Downloads and SHA-256-verifies every chunk of a published artifact within `max_file_bytes`.
    pub async fn goal_artifact(
        &self,
        runtime: &Runtime,
        goal_id: &str,
        artifact_id: Uuid,
        max_file_bytes: NonZeroUsize,
    ) -> Result<ArtifactRead> {
        let read = async {
            let Some(metadata) = self
                .goal_artifacts(runtime, goal_id)
                .await?
                .into_iter()
                .find(|entry| entry.artifact_id == artifact_id)
            else {
                return Ok(ArtifactRead::Missing);
            };
            let Ok(size) = usize::try_from(metadata.size_bytes) else {
                return Ok(ArtifactRead::TooLarge);
            };
            if size > max_file_bytes.get() {
                return Ok(ArtifactRead::TooLarge);
            }
            let mut bytes = Vec::new();
            bytes
                .try_reserve_exact(size)
                .map_err(|_| Error::InvalidCommand("artifact exceeds available memory".into()))?;
            let mut offset = 0_u64;
            let mut digest = Sha256::new();
            let page_path = format!(
                "/engine/v1/goals/{}/artifacts/{}",
                encode_path_segment(goal_id),
                artifact_id
            );
            loop {
                let offset_str = offset.to_string();
                let page: ArtifactContentPage = match self
                    .get_json(runtime, &page_path, &[("offset", &offset_str)])
                    .await
                {
                    Ok(page) => page,
                    Err(Error::NotFound) => return Ok(ArtifactRead::Missing),
                    Err(err) => return Err(err),
                };
                let remaining = size - bytes.len();
                if page.data.len() > base64::encoded_len(remaining, false).unwrap_or(usize::MAX) {
                    return Err(Error::Uncertain(
                        "artifact page exceeds announced size".into(),
                    ));
                }
                let decoded = URL_SAFE_NO_PAD
                    .decode(&page.data)
                    .map_err(|_| Error::Uncertain("artifact page base64url invalid".into()))?;
                let end = offset
                    .checked_add(decoded.len() as u64)
                    .ok_or_else(|| Error::Uncertain("artifact offset overflow".into()))?;
                if end > metadata.size_bytes
                    || page.next_offset != (end < metadata.size_bytes).then_some(end)
                    || (decoded.is_empty() && metadata.size_bytes != 0)
                {
                    return Err(Error::Uncertain("artifact pagination inconsistent".into()));
                }
                digest.update(&decoded);
                bytes.extend_from_slice(&decoded);
                let Some(next) = page.next_offset else {
                    break;
                };
                offset = next;
            }
            let digest = digest.finalize();
            let mut sha256 = String::with_capacity(digest.len() * 2);
            for byte in digest.as_slice() {
                let _ = write!(sha256, "{byte:02x}");
            }
            if sha256 != metadata.sha256 {
                return Err(Error::Uncertain(
                    "artifact SHA-256 verification failed".into(),
                ));
            }
            self.store.verify_generation(runtime).await?;
            Ok(ArtifactRead::Complete(ArtifactDownload {
                metadata,
                bytes,
                digest: digest.into(),
            }))
        };
        tokio::time::timeout(self.policy.operation_timeout, read)
            .await
            .map_err(|_| Error::Uncertain("artifact download deadline exceeded".into()))?
    }

    /// Reads one cursor-paginated page from `/engine/v1/goals`.
    pub async fn goals(
        &self,
        runtime: &Runtime,
        limit: NonZeroU64,
        cursor: Option<&str>,
    ) -> Result<GoalPage> {
        let limit_str = limit.get().to_string();
        let mut query = vec![("limit", limit_str.as_str())];
        if let Some(cursor) = cursor {
            query.push(("cursor", cursor));
        }
        let page: GoalPage = self.get_json(runtime, "/engine/v1/goals", &query).await?;
        self.store.verify_generation(runtime).await?;
        Ok(page)
    }

    /// Reads one page of durable conversation entries from `/engine/v1/conversations/{id}/entries`.
    pub async fn entries(
        &self,
        runtime: &Runtime,
        conversation_id: u64,
        limit: NonZeroU64,
        cursor: Option<&str>,
        at_or_before: Option<u64>,
    ) -> Result<TranscriptPage> {
        let path = format!("/engine/v1/conversations/{conversation_id}/entries");
        let limit_str = limit.get().to_string();
        let at_str = at_or_before.map(|v| v.to_string());
        let mut query = vec![("limit", limit_str.as_str())];
        if let Some(cursor) = cursor {
            query.push(("cursor", cursor));
        }
        if let Some(at) = at_str.as_deref() {
            query.push(("atOrBefore", at));
        }
        let page: TranscriptPage = self.get_json(runtime, &path, &query).await?;
        self.store.verify_generation(runtime).await?;
        Ok(page)
    }

    /// Builds a bounded [`ConversationState`] view from `/engine/v1/conversations/{id}/entries`.
    pub async fn conversation(
        &self,
        runtime: &Runtime,
        conversation_id: u64,
    ) -> Result<ConversationState> {
        let limit = NonZeroU64::new(100).unwrap_or(NonZeroU64::MIN);
        let page = self
            .entries(runtime, conversation_id, limit, None, None)
            .await?;
        let before = page.entries.first().map(|entry| entry.id);
        Ok(ConversationState {
            view: ConversationView {
                conversation: ConversationRef {
                    id: conversation_id,
                },
                entries: page.entries,
                docs: Default::default(),
                before,
            },
            mode: "read".into(),
            name: String::new(),
            submissions: Default::default(),
            running: None,
        })
    }

    /// Opens a live SSE stream on `/engine/v1/events`, forwarding `Last-Event-ID` verbatim.
    pub async fn observe_events(
        &self,
        runtime: &Runtime,
        last_event_id: Option<&str>,
        goal_id: Option<&str>,
        conversation_id: Option<u64>,
    ) -> Result<EngineEventStream> {
        let _admitted = self.calls.read().await;
        if !self.accepting.load(Ordering::Acquire) {
            return Err(Error::Uncertain("engine adapter is draining".into()));
        }
        self.store.verify_execution(runtime).await?;
        let (endpoint, active) = self.endpoint_and_watch(runtime).await?;
        let conv_str = conversation_id.map(|id| id.to_string());
        let mut query = Vec::new();
        if let Some(goal_id) = goal_id {
            query.push(("goalId", goal_id));
        }
        if let Some(conv) = conv_str.as_deref() {
            query.push(("conversationId", conv));
        }
        let url = build_url(&endpoint.base_url, "/engine/v1/events", &query)?;
        let mut request = self
            .http
            .request(Method::GET, url)
            .bearer_auth(endpoint.launch_token.as_str())
            .header(header::ACCEPT, "text/event-stream");
        if let Some(cursor) = last_event_id {
            request = request.header("Last-Event-ID", cursor);
        }
        let response = tokio::time::timeout(self.policy.operation_timeout, request.send())
            .await
            .map_err(|_| Error::Uncertain("engine SSE open deadline exceeded".into()))?
            .map_err(|_| Error::Uncertain("engine SSE connection failed".into()))?;
        let response = check_http_status(response).await?;
        self.store.verify_execution(runtime).await?;
        Ok(EngineEventStream::new(
            self.store.clone(),
            runtime.clone(),
            active,
            response,
        ))
    }

    /// Reads `/engine/v1/models/catalog`.
    pub async fn model_catalog(&self, runtime: &Runtime) -> Result<EngineModelCatalog> {
        let catalog: EngineModelCatalog = self
            .get_json(runtime, "/engine/v1/models/catalog", &[])
            .await?;
        self.store.verify_generation(runtime).await?;
        Ok(catalog)
    }

    /// Reads available models formatted as [`ModelChoices`].
    pub async fn models(&self, runtime: &Runtime) -> Result<ModelChoices> {
        let catalog = self.model_catalog(runtime).await?;
        Ok(ModelChoices {
            models: catalog.models,
            current: None,
        })
    }

    /// Reads personal model availability and providers formatted as [`ModelSettingsSnapshot`].
    pub async fn model_settings(&self, runtime: &Runtime) -> Result<ModelSettingsSnapshot> {
        let catalog = self.model_catalog(runtime).await?;
        let credentials = catalog
            .personal_models
            .providers
            .into_iter()
            .map(|provider| gesang_api::ModelCredentialInfo {
                provider,
                kind: "api_key".into(),
            })
            .collect();
        Ok(ModelSettingsSnapshot {
            providers: Vec::new(),
            credentials,
            models: catalog.models,
            execution: None,
            review: None,
        })
    }

    /// Stages a single-use personal credential claim and triggers `POST /engine/v1/models/personal/claim`.
    pub async fn apply_personal_credential_change(
        &self,
        runtime: &Runtime,
        claims: &PersonalCredentialClaims,
        change: PersonalCredentialChange,
    ) -> Result<()> {
        let claim = claims.stage(runtime.clone(), self.policy.operation_timeout, change)?;
        let body = PersonalModelClaimRequest {
            operation_id: claim.id.to_string(),
        };
        let result: Result<PersonalModelClaimResponse> = self
            .post_json(runtime, "/engine/v1/models/personal/claim", &body)
            .await;
        drop(claim);
        let response = result?;
        if response.status != "applied" && response.status != "unchanged" {
            return Err(Error::Uncertain(
                "unexpected personal model claim status".into(),
            ));
        }
        Ok(())
    }

    /// Installs or replaces a user-scoped MCP server via `PUT /engine/v1/mcp/{name}`.
    pub async fn set_mcp_server(
        &self,
        runtime: &Runtime,
        name: &str,
        config: &McpServerConfig,
    ) -> Result<()> {
        let path = format!("/engine/v1/mcp/{}", encode_path_segment(name));
        self.send_no_content(runtime, Method::PUT, &path, Some(config))
            .await?;
        self.store.verify_generation(runtime).await
    }

    /// Removes a user-scoped MCP server via `DELETE /engine/v1/mcp/{name}`.
    pub async fn remove_mcp_server(&self, runtime: &Runtime, name: &str) -> Result<()> {
        let path = format!("/engine/v1/mcp/{}", encode_path_segment(name));
        self.send_no_content::<Value>(runtime, Method::DELETE, &path, None)
            .await?;
        self.store.verify_generation(runtime).await
    }

    /// Reads the combined cloud RSI state from `GET /engine/v1/rsi/summary`.
    pub async fn rsi_summary(&self, runtime: &Runtime) -> Result<RsiSummary> {
        let summary: RsiSummary = self
            .get_json(runtime, "/engine/v1/rsi/summary", &[])
            .await?;
        self.store.verify_generation(runtime).await?;
        Ok(summary)
    }

    /// Reads the cloud RSI standing summary.
    pub async fn loop_standing(&self, runtime: &Runtime) -> Result<LoopStanding> {
        self.rsi_summary(runtime)
            .await?
            .standing
            .ok_or(Error::NotFound)
    }

    /// Reads adopted and archived RSI changes.
    pub async fn loop_changes(&self, runtime: &Runtime) -> Result<Vec<LoopChange>> {
        Ok(self.rsi_summary(runtime).await?.changes)
    }

    /// Reads recurring corrections awaiting owner policy.
    pub async fn loop_corrections(&self, runtime: &Runtime) -> Result<Vec<CorrectionKind>> {
        Ok(self.rsi_summary(runtime).await?.corrections)
    }

    /// Reads held RSI candidates awaiting owner approval.
    pub async fn loop_held(&self, runtime: &Runtime) -> Result<Vec<HeldChange>> {
        Ok(self.rsi_summary(runtime).await?.held)
    }

    /// Reads current cloud RSI settings.
    pub async fn loop_settings(&self, runtime: &Runtime) -> Result<LoopSettings> {
        self.rsi_summary(runtime)
            .await?
            .settings
            .ok_or(Error::NotFound)
    }

    /// Updates cloud RSI settings via `PUT /engine/v1/rsi/settings`.
    pub async fn set_loop_settings(
        &self,
        runtime: &Runtime,
        patch: &LoopSettingsPatch,
    ) -> Result<LoopSettings> {
        let updated: LoopSettings = self
            .send_json(runtime, Method::PUT, "/engine/v1/rsi/settings", Some(patch))
            .await?;
        self.store.verify_generation(runtime).await?;
        Ok(updated)
    }

    /// Archives an adopted RSI change via `POST /engine/v1/rsi/changes/{id}/undo`.
    pub async fn undo_loop_change(&self, runtime: &Runtime, id: &str) -> Result<()> {
        let path = format!("/engine/v1/rsi/changes/{}/undo", encode_path_segment(id));
        self.send_no_content::<Value>(runtime, Method::POST, &path, None)
            .await?;
        self.store.verify_generation(runtime).await
    }

    /// Answers a recurring correction prompt via `POST /engine/v1/rsi/corrections/{key}/answer`.
    pub async fn answer_loop_correction(
        &self,
        runtime: &Runtime,
        key: &str,
        learn: bool,
    ) -> Result<()> {
        let path = format!(
            "/engine/v1/rsi/corrections/{}/answer",
            encode_path_segment(key)
        );
        self.send_no_content(
            runtime,
            Method::POST,
            &path,
            Some(&json!({ "learn": learn })),
        )
        .await?;
        self.store.verify_generation(runtime).await
    }

    /// Decides a held RSI candidate via `POST /engine/v1/rsi/held/{id}/decide`.
    pub async fn decide_loop_change(
        &self,
        runtime: &Runtime,
        id: &str,
        approve: bool,
    ) -> Result<()> {
        let path = format!("/engine/v1/rsi/held/{}/decide", encode_path_segment(id));
        self.send_no_content(
            runtime,
            Method::POST,
            &path,
            Some(&json!({ "approve": approve })),
        )
        .await?;
        self.store.verify_generation(runtime).await
    }

    /// Requests one cloud RSI evolution round via `POST /engine/v1/rsi/evolve` (`202 Accepted`).
    pub async fn trigger_rsi_evolve(&self, runtime: &Runtime) -> Result<RsiEvolveResult> {
        let result: RsiEvolveResult = self
            .send_json::<Value, RsiEvolveResult>(
                runtime,
                Method::POST,
                "/engine/v1/rsi/evolve",
                None,
            )
            .await?;
        self.store.verify_generation(runtime).await?;
        Ok(result)
    }

    /// Removes one exact writer's cached endpoint, cancels its preparation task, and stops SSE streams.
    pub async fn retire(&self, runtime: &Runtime) -> Result<()> {
        let task = {
            let mut preparations = self.preparations.lock().map_err(|_| pool_unavailable())?;
            if preparations
                .get(&runtime.agent_id)
                .is_some_and(|preparing| preparing.runtime == *runtime)
            {
                preparations
                    .remove(&runtime.agent_id)
                    .and_then(|mut preparing| preparing.task.take())
            } else {
                None
            }
        };
        if let Some(task) = task {
            task.abort();
            let _cancelled = task.await;
        }
        let mut endpoints = self.endpoints.lock().map_err(|_| pool_unavailable())?;
        if endpoints
            .get(&runtime.agent_id)
            .is_some_and(|cached| cached.runtime == *runtime)
            && let Some(removed) = endpoints.remove(&runtime.agent_id)
        {
            removed.active.send_replace(false);
        }
        Ok(())
    }

    /// Stops new calls, cancels preparations, waits for in-flight HTTP calls, and closes SSE streams.
    pub async fn shutdown(&self) -> Result<()> {
        self.accepting.store(false, Ordering::Release);
        let preparations = {
            let mut preparations = self.preparations.lock().map_err(|_| pool_unavailable())?;
            preparations
                .drain()
                .map(|(_, mut preparing)| preparing.task.take())
                .collect::<Vec<_>>()
        };
        for task in preparations.into_iter().flatten() {
            task.abort();
            let _cancelled = task.await;
        }
        let _drained = self.calls.write().await;
        let mut endpoints = self.endpoints.lock().map_err(|_| pool_unavailable())?;
        for cached in endpoints.values() {
            cached.active.send_replace(false);
        }
        endpoints.clear();
        Ok(())
    }

    async fn endpoint_and_watch(
        &self,
        runtime: &Runtime,
    ) -> Result<(EngineEndpoint, watch::Receiver<bool>)> {
        self.reap_idle()?;
        if let Some(existing) = {
            let mut endpoints = self.endpoints.lock().map_err(|_| pool_unavailable())?;
            if let Some(cached) = endpoints.get_mut(&runtime.agent_id)
                && cached.runtime == *runtime
                && *cached.active.borrow()
            {
                cached.last_used = Instant::now();
                Some((cached.endpoint.clone(), cached.active.subscribe()))
            } else {
                None
            }
        } {
            return Ok(existing);
        }
        let endpoint = self.connector.connect(runtime).await?;
        if endpoint.launch_token.trim().is_empty() {
            return Err(Error::Forbidden);
        }
        let mut endpoints = self.endpoints.lock().map_err(|_| pool_unavailable())?;
        if let Some(previous) = endpoints.remove(&runtime.agent_id) {
            previous.active.send_replace(false);
        }
        let (tx, rx) = watch::channel(true);
        endpoints.insert(
            runtime.agent_id,
            CachedEndpoint {
                runtime: runtime.clone(),
                endpoint: endpoint.clone(),
                active: tx,
                last_used: Instant::now(),
            },
        );
        Ok((endpoint, rx))
    }

    async fn raw_request<B: Serialize>(
        &self,
        runtime: &Runtime,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&B>,
    ) -> Result<Response> {
        let operation = async {
            let _admitted = self.calls.read().await;
            if !self.accepting.load(Ordering::Acquire) {
                return Err(Error::Uncertain("engine adapter is draining".into()));
            }
            self.store.verify_generation(runtime).await?;
            let (endpoint, _) = self.endpoint_and_watch(runtime).await?;
            self.store.verify_generation(runtime).await?;
            let url = build_url(&endpoint.base_url, path, query)?;
            let mut request = self
                .http
                .request(method, url)
                .bearer_auth(endpoint.launch_token.as_str());
            if let Some(payload) = body {
                request = request.json(payload);
            }
            request
                .send()
                .await
                .map_err(|_| Error::Uncertain("engine HTTP request failed".into()))
        };
        tokio::time::timeout(self.policy.operation_timeout, operation)
            .await
            .map_err(|_| Error::Uncertain("engine operation deadline exceeded".into()))?
    }

    async fn get_json<T: DeserializeOwned>(
        &self,
        runtime: &Runtime,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<T> {
        let response = self
            .raw_request::<Value>(runtime, Method::GET, path, query, None)
            .await?;
        let response = check_http_status(response).await?;
        response
            .json::<T>()
            .await
            .map_err(|_| Error::Uncertain("engine returned an unreadable JSON response".into()))
    }

    async fn post_json<B: Serialize, T: DeserializeOwned>(
        &self,
        runtime: &Runtime,
        path: &str,
        body: &B,
    ) -> Result<T> {
        self.send_json(runtime, Method::POST, path, Some(body))
            .await
    }

    async fn send_json<B: Serialize, T: DeserializeOwned>(
        &self,
        runtime: &Runtime,
        method: Method,
        path: &str,
        body: Option<&B>,
    ) -> Result<T> {
        let response = self.raw_request(runtime, method, path, &[], body).await?;
        let response = check_http_status(response).await?;
        response
            .json::<T>()
            .await
            .map_err(|_| Error::Uncertain("engine returned an unreadable JSON response".into()))
    }

    async fn send_no_content<B: Serialize>(
        &self,
        runtime: &Runtime,
        method: Method,
        path: &str,
        body: Option<&B>,
    ) -> Result<()> {
        let response = self.raw_request(runtime, method, path, &[], body).await?;
        let _ = check_http_status(response).await?;
        Ok(())
    }
}

fn build_url(base: &str, path: &str, query: &[(&str, &str)]) -> Result<Url> {
    let mut url = Url::parse(base)
        .map_err(|_| Error::InvalidCommand("invalid engine endpoint URL".into()))?;
    url.set_path(path);
    if !query.is_empty() {
        let mut pairs = url.query_pairs_mut();
        for (key, value) in query {
            pairs.append_pair(key, value);
        }
    }
    Ok(url)
}

async fn check_http_status(response: Response) -> Result<Response> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let retry_after = response
        .headers()
        .get(header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let problem = response.json::<ApiProblem>().await.ok();
    Err(map_http_error(status, problem, retry_after.as_deref()))
}

fn map_http_error(
    status: StatusCode,
    problem: Option<ApiProblem>,
    retry_after: Option<&str>,
) -> Error {
    match status {
        StatusCode::BAD_REQUEST => {
            let msg = problem.map_or_else(|| "invalid engine request".to_owned(), |p| p.message);
            Error::InvalidCommand(msg)
        }
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Error::Forbidden,
        StatusCode::NOT_FOUND => Error::NotFound,
        StatusCode::CONFLICT => Error::RequestConflict,
        StatusCode::SERVICE_UNAVAILABLE => {
            let suffix = retry_after
                .map(|v| format!(" (retry-after: {v}s)"))
                .unwrap_or_default();
            Error::Uncertain(format!("engine unavailable{suffix}"))
        }
        _ => Error::Uncertain(format!("engine returned HTTP {}", status.as_u16())),
    }
}

fn pool_unavailable() -> Error {
    Error::Uncertain("engine endpoint coordination is unavailable".into())
}

fn parse_command(value: &Value) -> Result<GoalCommand> {
    let command: GoalCommand = serde_json::from_value(value.clone())
        .map_err(|_| Error::InvalidCommand("execution command could not be decoded".into()))?;
    command
        .validate()
        .map_err(|msg| Error::InvalidCommand(msg.into()))?;
    Ok(command)
}

fn authorize_command(command: &GoalCommand, authorization: &CommandAuthorization) -> Result<()> {
    match (authorization, command) {
        (
            CommandAuthorization::Owner,
            GoalCommand::Input { grant: None, .. } | GoalCommand::Stop { .. },
        ) => Ok(()),
        (
            CommandAuthorization::Grant { id, version },
            GoalCommand::Submit { grant, .. }
            | GoalCommand::Input {
                grant: Some(grant), ..
            },
        ) if *version > 0 && grant.version == *version as u64 && grant.id == id.to_string() => {
            Ok(())
        }
        _ => Err(Error::Forbidden),
    }
}

#[async_trait]
impl EngineBridge for EngineAdapter {
    async fn prepare(&self, runtime: &Runtime) -> Result<EnginePreparation> {
        if !self.accepting.load(Ordering::Acquire) {
            return Err(Error::Uncertain("engine adapter is draining".into()));
        }
        if self.store.instance_phase(runtime).await?
            != (InstancePurpose::Execution, InstancePhase::Unlocking)
        {
            return Err(Error::RuntimeNotReady);
        }
        let completed = {
            let mut preparations = self.preparations.lock().map_err(|_| pool_unavailable())?;
            if !self.accepting.load(Ordering::Acquire) {
                return Err(Error::Uncertain("engine adapter is draining".into()));
            }
            if preparations
                .get(&runtime.agent_id)
                .is_some_and(|preparing| preparing.runtime != *runtime)
            {
                preparations.remove(&runtime.agent_id);
            }
            if let Some(preparing) = preparations.get(&runtime.agent_id) {
                if preparing
                    .task
                    .as_ref()
                    .is_some_and(tokio::task::JoinHandle::is_finished)
                {
                    preparations
                        .remove(&runtime.agent_id)
                        .and_then(|mut preparing| preparing.task.take())
                } else {
                    None
                }
            } else {
                let store = self.store.clone();
                let connector = self.connector.clone();
                let http = self.http.clone();
                let endpoints = self.endpoints.clone();
                let timeout = self.policy.operation_timeout;
                let accepting = self.accepting.clone();
                let calls = self.calls.clone();
                let rt = runtime.clone();
                let task = tokio::spawn(prepare_endpoint(
                    store, connector, http, endpoints, rt, timeout, accepting, calls,
                ));
                preparations.insert(
                    runtime.agent_id,
                    PreparingEndpoint {
                        runtime: runtime.clone(),
                        task: Some(task),
                    },
                );
                None
            }
        };
        let Some(completed) = completed else {
            return Ok(EnginePreparation::Pending);
        };
        completed
            .await
            .map_err(|_| Error::Uncertain("engine preparation was interrupted".into()))??;
        self.store.verify_writer(runtime).await?;
        Ok(EnginePreparation::Ready)
    }

    fn requirements(&self, value: &Value) -> Result<CommandRequirements> {
        let authority = match parse_command(value)? {
            GoalCommand::Submit { .. } | GoalCommand::Input { grant: Some(_), .. } => {
                RequiredAuthority::TaskGrant
            }
            GoalCommand::Input { grant: None, .. } | GoalCommand::Stop { .. } => {
                RequiredAuthority::OwnerControl
            }
        };
        Ok(CommandRequirements {
            authority,
            scopes: vec![],
        })
    }

    fn authorize_command(
        &self,
        value: &Value,
        authorization: &CommandAuthorization,
    ) -> Result<CommandRequirements> {
        authorize_command(&parse_command(value)?, authorization)?;
        self.requirements(value)
    }

    async fn request(&self, runtime: &Runtime, request_id: Uuid) -> Result<Option<Value>> {
        let expected_id = request_id.to_string();
        let path = format!("/engine/v1/requests/{}", encode_path_segment(&expected_id));
        let receipt = match self.get_json::<EngineReceipt>(runtime, &path, &[]).await {
            Ok(receipt) => Some(receipt),
            Err(Error::NotFound) => None,
            Err(err) => return Err(err),
        };
        if receipt
            .as_ref()
            .is_some_and(|receipt| receipt.request_id != expected_id)
        {
            return Err(Error::Uncertain(
                "engine receipt names a different request".into(),
            ));
        }
        receipt
            .map(serde_json::to_value)
            .transpose()
            .map_err(Error::from)
    }

    async fn execute(&self, dispatch: &Dispatch) -> Result<ExecutionResponse> {
        let command = parse_command(&dispatch.command)?;
        authorize_command(&command, &dispatch.authorization)?;
        let envelope = EngineCommand::new(dispatch.request_id.to_string(), command);
        let response = self
            .raw_request(
                &dispatch.runtime,
                Method::POST,
                "/engine/v1/commands",
                &[],
                Some(&envelope),
            )
            .await?;
        let status = response.status();
        if status.is_success() {
            let receipt: EngineReceipt = response
                .json()
                .await
                .map_err(|_| Error::Uncertain("engine returned an invalid receipt".into()))?;
            if receipt.request_id != dispatch.request_id.to_string() {
                return Err(Error::Uncertain(
                    "engine receipt names a different request".into(),
                ));
            }
            return Ok(ExecutionResponse::Accepted(serde_json::to_value(receipt)?));
        }
        let retry_after = response
            .headers()
            .get(header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let problem = response.json::<ApiProblem>().await.ok();
        match status {
            StatusCode::BAD_REQUEST | StatusCode::FORBIDDEN | StatusCode::CONFLICT => {
                Ok(ExecutionResponse::Rejected(problem.unwrap_or_else(|| {
                    ApiProblem {
                        code: match status {
                            StatusCode::BAD_REQUEST => "invalid_command",
                            StatusCode::FORBIDDEN => "forbidden",
                            _ => "conflict",
                        }
                        .into(),
                        message: "Execution service rejected this command".into(),
                    }
                })))
            }
            _ => Err(map_http_error(status, problem, retry_after.as_deref())),
        }
    }

    async fn wake(&self, runtime: &Runtime) -> Result<Wake> {
        let wake: EngineWake = self.get_json(runtime, "/engine/v1/wake", &[]).await?;
        let at = wake
            .at
            .map(|ms| {
                Timestamp::from_millisecond(ms)
                    .map_err(|_| Error::Uncertain("engine wake timestamp is out of range".into()))
            })
            .transpose()?;
        Ok(Wake {
            active: wake.active,
            at,
        })
    }

    async fn resume(&self, runtime: &Runtime) -> Result<()> {
        self.send_no_content::<Value>(runtime, Method::POST, "/engine/v1/resume", None)
            .await
    }

    async fn snapshot(&self, runtime: &Runtime, goal_id: &str) -> Result<Value> {
        let snapshot = self.goal(runtime, goal_id).await?;
        Ok(serde_json::to_value(snapshot)?)
    }
}

#[allow(clippy::too_many_arguments)]
async fn prepare_endpoint(
    store: Store,
    connector: Arc<dyn EngineConnector>,
    http: HttpClient,
    endpoints: Arc<Mutex<HashMap<Uuid, CachedEndpoint>>>,
    runtime: Runtime,
    timeout: Duration,
    accepting: Arc<AtomicBool>,
    calls: Arc<RwLock<()>>,
) -> Result<()> {
    tokio::time::timeout(timeout, async {
        let _admitted = calls.read().await;
        if !accepting.load(Ordering::Acquire) {
            return Err(Error::Uncertain("engine adapter is draining".into()));
        }
        store.verify_writer(&runtime).await?;
        let endpoint = connector.connect(&runtime).await?;
        if endpoint.launch_token.trim().is_empty() {
            return Err(Error::Forbidden);
        }
        store.verify_writer(&runtime).await?;
        let url = build_url(&endpoint.base_url, "/engine/v1/health", &[])?;
        let response = http
            .request(Method::GET, url)
            .bearer_auth(endpoint.launch_token.as_str())
            .send()
            .await
            .map_err(|_| Error::Uncertain("engine HTTP health check failed".into()))?;
        let response = check_http_status(response).await?;
        let health: EngineHealth = response
            .json()
            .await
            .map_err(|_| Error::Uncertain("engine returned an unreadable health reply".into()))?;
        if !health.ok || health.owner != runtime.engine_owner {
            return Err(Error::Forbidden);
        }
        store.verify_writer(&runtime).await?;
        let mut map = endpoints.lock().map_err(|_| pool_unavailable())?;
        if let Some(previous) = map.remove(&runtime.agent_id) {
            previous.active.send_replace(false);
        }
        let (tx, _) = watch::channel(true);
        map.insert(
            runtime.agent_id,
            CachedEndpoint {
                runtime,
                endpoint,
                active: tx,
                last_used: Instant::now(),
            },
        );
        Ok(())
    })
    .await
    .map_err(|_| Error::Uncertain("engine preparation deadline exceeded".into()))?
}
