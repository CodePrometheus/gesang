//! Dynamic `1..N` multi-host hub routes, outbound node WebSocket tunnel, and unified SSE stream.

use std::{
    collections::{HashMap, VecDeque},
    convert::Infallible,
    num::NonZeroUsize,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    extract::{
        Path, Query, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode, Uri, header},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
    routing::{delete, get, post},
};
use gesang_api::{
    CreateNodeEnrollmentRequest, DecisionCardView, DecisionKind, DecisionSettlement,
    DecisionStatus, EnrollNodeRequest, EnrollNodeResponse, HubSseEvent, HubSseEventKind,
    NodeCommandAccepted, NodeEnrollmentResponse, NodeRecord, NodeStatus, NodeTunnelClientFrame,
    NodeTunnelServerFrame, PushNotificationKind, RemoteSessionMessageView, RemoteSessionStatus,
    RemoteSessionView, ResolveDecisionRequest, SendRemoteMessageRequest, SpawnRemoteSessionRequest,
};
use gesang_core::{
    AuthenticatedNode, CreateNodeCommandResult, DEFAULT_NODE_ENROLLMENT_TTL, Error as CoreError,
    OpenDecisionOutcome, Owner, SettleDecisionRequest, Store,
};
use jiff::{SignedDuration, Timestamp};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use uuid::Uuid;

use crate::{
    PushDispatcher,
    auth::{CallerAuthenticator, authenticate_headers},
    routes::ApiFailure,
    sse::SseReceiverStream,
};

const MAX_WS_FRAME_BYTES: usize = 1024 * 1024;
const WS_PING_INTERVAL: Duration = Duration::from_secs(30);
const WS_IDLE_TIMEOUT: Duration = Duration::from_secs(90);
const FETCH_MESSAGES_TIMEOUT: Duration = Duration::from_secs(10);
const NODE_CHANNEL_CAPACITY: usize = 128;

#[derive(Debug)]
struct OwnerHubBuffer {
    next_seq: u64,
    oldest_retained_seq: u64,
    events: VecDeque<(u64, HubSseEvent)>,
    sender: broadcast::Sender<(u64, HubSseEvent)>,
}

impl OwnerHubBuffer {
    fn new(capacity: usize) -> Self {
        let (sender, _) = broadcast::channel(capacity.max(16));
        Self {
            next_seq: 1,
            oldest_retained_seq: 1,
            events: VecDeque::with_capacity(capacity),
            sender,
        }
    }

    fn push(
        &mut self,
        boot_id: Uuid,
        capacity: usize,
        kind: HubSseEventKind,
        node_id: Option<Uuid>,
        data: Value,
    ) -> HubSseEvent {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        let event = HubSseEvent {
            id: format!("{boot_id}:{seq}"),
            kind,
            node_id,
            data,
        };
        if self.events.len() == capacity {
            self.events.pop_front();
            self.oldest_retained_seq = self
                .events
                .front()
                .map_or(self.next_seq, |(front_seq, _)| *front_seq);
        }
        self.events.push_back((seq, event.clone()));
        let _ = self.sender.send((seq, event.clone()));
        event
    }

    fn replay_since(&self, boot_id: Uuid, last_event_id: &str) -> HubReplayResult {
        let Some((cursor_boot, cursor_seq_raw)) = last_event_id.trim().split_once(':') else {
            return HubReplayResult::Reset;
        };
        if cursor_boot != boot_id.to_string() {
            return HubReplayResult::Reset;
        }
        let Ok(cursor_seq) = cursor_seq_raw.parse::<u64>() else {
            return HubReplayResult::Reset;
        };
        let latest_seq = self.next_seq.saturating_sub(1);
        if cursor_seq > latest_seq {
            return HubReplayResult::Reset;
        }
        if !self.events.is_empty() && cursor_seq.saturating_add(1) < self.oldest_retained_seq {
            return HubReplayResult::Reset;
        }
        if self.events.is_empty() && cursor_seq < latest_seq {
            return HubReplayResult::Reset;
        }
        let events = self
            .events
            .iter()
            .filter(|(seq, _)| *seq > cursor_seq)
            .cloned()
            .collect();
        HubReplayResult::Events(events)
    }
}

enum HubReplayResult {
    Events(Vec<(u64, HubSseEvent)>),
    Reset,
}

type HubSubscription = (
    bool,
    Vec<(u64, HubSseEvent)>,
    broadcast::Receiver<(u64, HubSseEvent)>,
);

/// Manages per-owner `<bootId>:<seq>` SSE replay buffers for `/v1/hub/events`.
#[derive(Clone, Debug)]
pub struct HubSseHub {
    boot_id: Uuid,
    capacity: usize,
    heartbeat_interval: Duration,
    buffers: Arc<Mutex<HashMap<Uuid, OwnerHubBuffer>>>,
    device_cancels: Arc<Mutex<HashMap<Uuid, Vec<watch::Sender<bool>>>>>,
    _default_shutdown_tx: Option<Arc<watch::Sender<bool>>>,
    shutdown_rx: watch::Receiver<bool>,
}

impl HubSseHub {
    /// Creates a new hub SSE broadcaster with explicit replay capacity and keepalive interval.
    #[must_use]
    pub fn new(
        replay_capacity: NonZeroUsize,
        heartbeat_interval: Duration,
        shutdown_rx: watch::Receiver<bool>,
    ) -> Self {
        Self {
            boot_id: Uuid::new_v4(),
            capacity: replay_capacity.get(),
            heartbeat_interval,
            buffers: Arc::new(Mutex::new(HashMap::new())),
            device_cancels: Arc::new(Mutex::new(HashMap::new())),
            _default_shutdown_tx: None,
            shutdown_rx,
        }
    }

    /// Immediately terminates all active hub SSE streams belonging to `device_id`.
    pub fn disconnect_device(&self, device_id: Uuid) {
        let senders = self
            .device_cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&device_id);
        if let Some(senders) = senders {
            for tx in senders {
                let _ = tx.send(true);
            }
        }
    }

    fn register_device_stream(&self, device_id: Option<Uuid>) -> watch::Receiver<bool> {
        let (tx, rx) = watch::channel(false);
        if let Some(device_id) = device_id {
            let mut guard = self
                .device_cancels
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let entry = guard.entry(device_id).or_default();
            entry.retain(|sender| !sender.is_closed());
            entry.push(tx);
        }
        rx
    }

    /// Retains a default shutdown sender so internal watch channels do not close prematurely.
    #[must_use]
    pub(crate) fn with_default_shutdown_tx(mut self, tx: Option<Arc<watch::Sender<bool>>>) -> Self {
        self._default_shutdown_tx = tx;
        self
    }

    /// Returns the opaque boot identifier prefixed to all emitted SSE event IDs.
    #[must_use]
    pub fn boot_id(&self) -> Uuid {
        self.boot_id
    }

    /// Records and broadcasts a hub event to subscribers owned by `owner_id`.
    pub fn publish(
        &self,
        owner_id: Uuid,
        kind: HubSseEventKind,
        node_id: Option<Uuid>,
        data: Value,
    ) -> HubSseEvent {
        let mut buffers = self
            .buffers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let buffer = buffers
            .entry(owner_id)
            .or_insert_with(|| OwnerHubBuffer::new(self.capacity));
        buffer.push(self.boot_id, self.capacity, kind, node_id, data)
    }

    fn subscribe(&self, owner_id: Uuid, last_event_id: Option<&str>) -> HubSubscription {
        let mut buffers = self
            .buffers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let buffer = buffers
            .entry(owner_id)
            .or_insert_with(|| OwnerHubBuffer::new(self.capacity));
        let rx = buffer.sender.subscribe();
        match last_event_id {
            Some(cursor) => match buffer.replay_since(self.boot_id, cursor) {
                HubReplayResult::Events(events) => (false, events, rx),
                HubReplayResult::Reset => (true, Vec::new(), rx),
            },
            None => (false, Vec::new(), rx),
        }
    }

    pub(crate) fn stream(
        &self,
        owner_id: Uuid,
        device_id: Option<Uuid>,
        last_event_id: Option<String>,
    ) -> Response {
        let (needs_reset, replay, mut broadcast_rx) =
            self.subscribe(owner_id, last_event_id.as_deref());
        let (tx, rx) = mpsc::channel(64);
        let mut shutdown_rx = self.shutdown_rx.clone();
        let mut device_cancel_rx = self.register_device_stream(device_id);
        let has_device_cancel = device_id.is_some();
        let boot_id = self.boot_id;

        tokio::spawn(async move {
            let mut last_seq = 0_u64;

            if needs_reset && !*device_cancel_rx.borrow() {
                let reset_event = Event::default().event("reset").json_data(json!({
                    "reason": "resync_required",
                    "bootId": boot_id,
                }));
                if let Ok(frame) = reset_event
                    && tx.send(Ok(frame)).await.is_err()
                {
                    return;
                }
            }

            if !*shutdown_rx.borrow() && !*device_cancel_rx.borrow() {
                for (seq, event) in replay {
                    last_seq = last_seq.max(seq);
                    if send_hub_event(&tx, &event).await.is_err() {
                        return;
                    }
                }
            }

            loop {
                if *shutdown_rx.borrow() || *device_cancel_rx.borrow() {
                    break;
                }
                tokio::select! {
                    biased;
                    _ = tx.closed() => break,
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    changed = device_cancel_rx.changed(), if has_device_cancel => {
                        if changed.is_err() || *device_cancel_rx.borrow() {
                            break;
                        }
                    }
                    msg = broadcast_rx.recv() => {
                        match msg {
                            Ok((seq, event)) => {
                                if seq > last_seq {
                                    last_seq = seq;
                                    if send_hub_event(&tx, &event).await.is_err() {
                                        break;
                                    }
                                }
                            }
                            Err(broadcast::error::RecvError::Lagged(_)) => {
                                let reset_event = Event::default().event("reset").json_data(json!({
                                    "reason": "lagged",
                                    "bootId": boot_id,
                                }));
                                if let Ok(frame) = reset_event {
                                    let _ = tx.send(Ok(frame)).await;
                                }
                                break;
                            }
                            Err(broadcast::error::RecvError::Closed) => break,
                        }
                    }
                }
            }
        });

        Sse::new(SseReceiverStream { rx })
            .keep_alive(
                KeepAlive::new()
                    .interval(self.heartbeat_interval)
                    .text("keepalive"),
            )
            .into_response()
    }
}

async fn send_hub_event(
    tx: &mpsc::Sender<Result<Event, Infallible>>,
    event: &HubSseEvent,
) -> Result<(), ()> {
    let mut sse = Event::default().event(event.kind.event_name());
    if event.kind != HubSseEventKind::Reset {
        sse = sse.id(event.id.clone());
    }
    let frame = sse.json_data(event).map_err(|_| ())?;
    tx.send(Ok(frame)).await.map_err(|_| ())
}

#[derive(Debug)]
pub(crate) struct ActiveNodeConnection {
    owner_id: Uuid,
    conn_id: Uuid,
    pub(crate) tx: mpsc::Sender<NodeTunnelServerFrame>,
    close_tx: watch::Sender<bool>,
    pending_fetches: Mutex<HashMap<Uuid, oneshot::Sender<Result<Value, String>>>>,
}

impl ActiveNodeConnection {
    fn close(&self) {
        let _ = self.close_tx.send(true);
        let mut pending = self
            .pending_fetches
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (_, waiter) in pending.drain() {
            let _ = waiter.send(Err("node disconnected".to_owned()));
        }
    }

    fn resolve_fetch(&self, command_id: Uuid, outcome: Result<Value, String>) -> bool {
        let waiter = self
            .pending_fetches
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&command_id);
        match waiter {
            Some(tx) => {
                let _ = tx.send(outcome);
                true
            }
            None => false,
        }
    }
}

/// Shared registry of active WebSocket tunnels for `1..N` dynamic nodes.
#[derive(Clone, Debug, Default)]
pub struct NodeConnectionRegistry {
    inner: Arc<Mutex<HashMap<Uuid, Arc<ActiveNodeConnection>>>>,
}

impl NodeConnectionRegistry {
    fn insert(
        &self,
        node_id: Uuid,
        conn: Arc<ActiveNodeConnection>,
    ) -> Option<Arc<ActiveNodeConnection>> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(node_id, conn)
    }

    fn remove_if_matching(
        &self,
        node_id: Uuid,
        conn_id: Uuid,
    ) -> Option<Arc<ActiveNodeConnection>> {
        let mut map = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if map.get(&node_id).is_some_and(|c| c.conn_id == conn_id) {
            map.remove(&node_id)
        } else {
            None
        }
    }

    pub(crate) fn get_for_owner(
        &self,
        owner_id: Uuid,
        node_id: Uuid,
    ) -> Option<Arc<ActiveNodeConnection>> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&node_id)
            .filter(|conn| conn.owner_id == owner_id)
            .cloned()
    }

    fn is_online(&self, node_id: Uuid) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(&node_id)
    }

    pub(crate) fn broadcast_to_owner(&self, owner_id: Uuid, frame: NodeTunnelServerFrame) {
        let targets: Vec<Arc<ActiveNodeConnection>> = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .filter(|conn| conn.owner_id == owner_id)
            .cloned()
            .collect();
        for conn in targets {
            let _ = conn.tx.try_send(frame.clone());
        }
    }

    fn disconnect(&self, owner_id: Uuid, node_id: Uuid) {
        let removed = {
            let mut map = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if map.get(&node_id).is_some_and(|c| c.owner_id == owner_id) {
                map.remove(&node_id)
            } else {
                None
            }
        };
        if let Some(conn) = removed {
            conn.close();
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct MultiHostState {
    pub(crate) store: Store,
    authenticator: Arc<dyn CallerAuthenticator>,
    pub(crate) hub_sse: HubSseHub,
    pub(crate) registry: NodeConnectionRegistry,
    pub(crate) push_dispatcher: Option<PushDispatcher>,
    pub(crate) active_ui_build_id: Arc<std::sync::RwLock<String>>,
    pub(crate) releases_dir: Option<std::path::PathBuf>,
    pub(crate) web_bundle_dir: Option<std::path::PathBuf>,
    _default_shutdown_tx: Option<Arc<watch::Sender<bool>>>,
    shutdown_rx: watch::Receiver<bool>,
}

impl MultiHostState {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        store: Store,
        authenticator: Arc<dyn CallerAuthenticator>,
        hub_sse: HubSseHub,
        push_dispatcher: Option<PushDispatcher>,
        shutdown_rx: watch::Receiver<bool>,
        default_shutdown_tx: Option<Arc<watch::Sender<bool>>>,
        ui_build_id: String,
        releases_dir: Option<std::path::PathBuf>,
        web_bundle_dir: Option<std::path::PathBuf>,
    ) -> Self {
        let initial_build_id = web_bundle_dir
            .as_deref()
            .and_then(crate::runtime::read_hot_bundle_build_id)
            .unwrap_or(ui_build_id);
        Self {
            store,
            authenticator,
            hub_sse,
            registry: NodeConnectionRegistry::default(),
            push_dispatcher,
            active_ui_build_id: Arc::new(std::sync::RwLock::new(initial_build_id)),
            releases_dir,
            web_bundle_dir,
            _default_shutdown_tx: default_shutdown_tx,
            shutdown_rx,
        }
    }

    pub(crate) fn router(self) -> Router {
        let memory_router = crate::memory::router(self.clone());
        let lineage_router = crate::lineage::router(self.clone());
        let releases_router = crate::releases::router(self.clone());
        let biometric_router = crate::biometric_auth::router(self.clone());
        let autonomy_router = crate::autonomy::router(self.clone());
        let runtime_router = crate::runtime::router(self.clone());
        Router::new()
            .route("/v1/nodes/enrollments", post(create_enrollment))
            .route("/v1/nodes/enroll", post(enroll_node))
            .route("/v1/nodes/connect", get(connect_node_ws))
            .route("/v1/nodes", get(list_nodes))
            .route("/v1/nodes/{node_id}", delete(revoke_node))
            .route("/v1/nodes/sessions", get(list_sessions))
            .route("/v1/nodes/{node_id}/sessions", post(spawn_session))
            .route(
                "/v1/nodes/{node_id}/sessions/{session_id}/messages",
                get(fetch_session_messages).post(send_session_message),
            )
            .route("/v1/decisions", get(list_decisions))
            .route(
                "/v1/decisions/{decision_id}/resolve",
                post(resolve_decision),
            )
            .route("/v1/hub/events", get(stream_hub_events))
            .with_state(self)
            .merge(memory_router)
            .merge(lineage_router)
            .merge(releases_router)
            .merge(biometric_router)
            .merge(autonomy_router)
            .merge(runtime_router)
    }

    pub(crate) async fn authenticate_owner(
        &self,
        headers: &HeaderMap,
    ) -> Result<Owner, ApiFailure> {
        if let Ok(caller) = authenticate_headers(&*self.authenticator, headers).await {
            return Ok(caller.owner);
        }
        if let Some(cookie_token) = crate::biometric_auth::extract_cookie_token(headers)
            && let Ok(Some(session)) = self.store.authenticate_device_token(&cookie_token).await
        {
            return Ok(session.owner);
        }
        Err(ApiFailure::unauthorized())
    }

    pub(crate) async fn authenticate_owner_caller(
        &self,
        headers: &HeaderMap,
    ) -> Result<crate::auth::AuthenticatedCaller, ApiFailure> {
        if let Ok(caller) = authenticate_headers(&*self.authenticator, headers).await {
            return Ok(caller);
        }
        if let Some(cookie_token) = crate::biometric_auth::extract_cookie_token(headers)
            && let Ok(Some(session)) = self.store.authenticate_device_token(&cookie_token).await
        {
            return Ok(crate::auth::AuthenticatedCaller::owner(session.owner)
                .with_device_id(session.device_id));
        }
        Err(ApiFailure::unauthorized())
    }

    pub(crate) async fn authenticate_owner_write(
        &self,
        headers: &HeaderMap,
    ) -> Result<Owner, ApiFailure> {
        let has_bearer = headers.contains_key(axum::http::header::AUTHORIZATION);
        if has_bearer {
            let caller = authenticate_headers(&*self.authenticator, headers).await?;
            if !caller.scopes.allows_owner_write() {
                return Err(ApiFailure::forbidden());
            }
            return Ok(caller.owner);
        }
        if let Some(cookie_token) = crate::biometric_auth::extract_cookie_token(headers) {
            crate::biometric_auth::check_csrf_for_cookie_request(headers)?;
            if let Ok(Some(session)) = self.store.authenticate_device_token(&cookie_token).await {
                return Ok(session.owner);
            }
            if let Ok(caller) = self.authenticator.authenticate(&cookie_token).await {
                if !caller.scopes.allows_owner_write() {
                    return Err(ApiFailure::forbidden());
                }
                return Ok(caller.owner);
            }
        }
        Err(ApiFailure::unauthorized())
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionListQuery {
    node_id: Option<Uuid>,
    tag: Option<String>,
    status: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MessagesQuery {
    #[serde(default = "default_messages_limit")]
    limit: u64,
}

fn default_messages_limit() -> u64 {
    30
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DecisionListQuery {
    status: Option<String>,
    node_id: Option<Uuid>,
}

async fn create_enrollment(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    Json(req): Json<CreateNodeEnrollmentRequest>,
) -> Result<Response, ApiFailure> {
    let owner = state.authenticate_owner_write(&headers).await?;
    let ttl = match req.ttl_secs {
        Some(secs) => SignedDuration::from_secs(secs),
        None => DEFAULT_NODE_ENROLLMENT_TTL,
    };
    let issued = state
        .store
        .create_node_enrollment(&owner, &req.name, req.tags, ttl)
        .await
        .map_err(map_multi_host_error)?;
    let body = NodeEnrollmentResponse {
        enrollment_id: issued.enrollment_id,
        enrollment_token: issued.enrollment_token.to_string(),
        name: issued.suggested_name,
        tags: issued.tags,
        expires_at: issued.expires_at,
    };
    Ok((StatusCode::CREATED, Json(body)).into_response())
}

async fn enroll_node(
    State(state): State<MultiHostState>,
    Json(req): Json<EnrollNodeRequest>,
) -> Result<Response, ApiFailure> {
    let enrolled = state
        .store
        .enroll_node(&req)
        .await
        .map_err(map_multi_host_error)?;
    if let Ok(record) = state
        .store
        .get_node(
            &Owner {
                id: enrolled.owner_id,
            },
            enrolled.node_id,
        )
        .await
        && let Ok(data) = serde_json::to_value(&record)
    {
        state.hub_sse.publish(
            enrolled.owner_id,
            HubSseEventKind::NodeUpdated,
            Some(record.node_id),
            data,
        );
    }
    let body = EnrollNodeResponse {
        node_id: enrolled.node_id,
        node_token: enrolled.node_token.to_string(),
        owner_id: enrolled.owner_id,
        name: enrolled.name,
    };
    Ok((StatusCode::CREATED, Json(body)).into_response())
}

async fn list_nodes(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
) -> Result<Json<Vec<NodeRecord>>, ApiFailure> {
    let owner = state.authenticate_owner(&headers).await?;
    let mut nodes = state.store.list_nodes(&owner).await?;
    for node in &mut nodes {
        node.status = if state.registry.is_online(node.node_id) {
            NodeStatus::Online
        } else {
            NodeStatus::Offline
        };
    }
    Ok(Json(nodes))
}

async fn revoke_node(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    Path(node_id): Path<Uuid>,
) -> Response {
    let owner = match state.authenticate_owner_write(&headers).await {
        Ok(o) => o,
        Err(e) => return e.into_response(),
    };
    let scope = format!("node_revoke:{node_id}");
    if let Some(resp) =
        crate::biometric_auth::enforce_step_up(&state.store, owner.id, &headers, &scope).await
    {
        return resp;
    }
    if let Err(e) = state.store.revoke_node(&owner, node_id).await {
        return ApiFailure::from(e).into_response();
    }
    state.registry.disconnect(owner.id, node_id);
    state.hub_sse.publish(
        owner.id,
        HubSseEventKind::NodeUpdated,
        Some(node_id),
        json!({
            "nodeId": node_id,
            "status": "offline",
            "revoked": true,
        }),
    );
    StatusCode::NO_CONTENT.into_response()
}

async fn list_sessions(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    Query(query): Query<SessionListQuery>,
) -> Result<Json<Vec<RemoteSessionView>>, ApiFailure> {
    let owner = state.authenticate_owner(&headers).await?;
    let status = match query.status.as_deref() {
        Some(raw) if !raw.trim().is_empty() => {
            Some(RemoteSessionStatus::parse(raw.trim()).ok_or_else(ApiFailure::invalid)?)
        }
        _ => None,
    };
    let sessions = state
        .store
        .list_remote_sessions(&owner, query.node_id, query.tag.as_deref(), status)
        .await?;
    Ok(Json(sessions))
}

async fn fetch_session_messages(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    Path((node_id, session_id)): Path<(Uuid, String)>,
    Query(query): Query<MessagesQuery>,
) -> Result<Json<Vec<RemoteSessionMessageView>>, ApiFailure> {
    let owner = state.authenticate_owner(&headers).await?;
    // Verify ownership of the node before checking live connectivity.
    let _ = state.store.get_node(&owner, node_id).await?;
    let conn = state
        .registry
        .get_for_owner(owner.id, node_id)
        .ok_or_else(ApiFailure::unavailable)?;

    let command_id = Uuid::new_v4();
    let (resp_tx, resp_rx) = oneshot::channel();
    conn.pending_fetches
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(command_id, resp_tx);

    let frame = NodeTunnelServerFrame::CommandDispatch {
        command_id,
        kind: "fetch_messages".to_owned(),
        session_id: Some(session_id),
        payload: json!({ "limit": query.limit.clamp(1, 200) }),
    };
    if conn.tx.send(frame).await.is_err() {
        conn.pending_fetches
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&command_id);
        return Err(ApiFailure::unavailable());
    }

    let result = tokio::time::timeout(FETCH_MESSAGES_TIMEOUT, resp_rx)
        .await
        .map_err(|_| {
            conn.pending_fetches
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&command_id);
            ApiFailure::unavailable()
        })?
        .map_err(|_| ApiFailure::unavailable())?
        .map_err(|_| ApiFailure::unavailable())?;

    let messages: Vec<RemoteSessionMessageView> = if result.is_array() {
        serde_json::from_value(result).map_err(|_| ApiFailure::unavailable())?
    } else if let Some(array) = result.get("messages").cloned() {
        serde_json::from_value(array).map_err(|_| ApiFailure::unavailable())?
    } else {
        Vec::new()
    };
    Ok(Json(messages))
}

async fn send_session_message(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    Path((node_id, session_id)): Path<(Uuid, String)>,
    Json(req): Json<SendRemoteMessageRequest>,
) -> Result<Response, ApiFailure> {
    let owner = state.authenticate_owner_write(&headers).await?;
    let payload = json!({ "text": req.text });
    let result = state
        .store
        .create_or_get_node_command(
            &owner,
            node_id,
            Some(&session_id),
            req.request_id,
            "send_message",
            &payload,
        )
        .await
        .map_err(map_multi_host_error)?;

    let (mut record, is_new) = match result {
        CreateNodeCommandResult::Created(rec) => (rec, true),
        CreateNodeCommandResult::Existing(rec) => (rec, false),
    };
    if is_new
        && let Some(conn) = state.registry.get_for_owner(owner.id, node_id)
        && conn
            .tx
            .send(NodeTunnelServerFrame::CommandDispatch {
                command_id: record.command_id,
                kind: record.kind.clone(),
                session_id: record.session_id.clone(),
                payload: record.payload.clone(),
            })
            .await
            .is_ok()
    {
        let _ = state
            .store
            .mark_node_command_dispatched(&owner, record.command_id)
            .await;
        record.status = "dispatched".to_owned();
    }

    let accepted = NodeCommandAccepted {
        command_id: record.command_id,
        request_id: record.request_id,
        node_id: record.node_id,
        session_id: record.session_id,
        status: record.status,
    };
    if is_new && let Ok(data) = serde_json::to_value(&accepted) {
        state.hub_sse.publish(
            owner.id,
            HubSseEventKind::CommandUpdated,
            Some(node_id),
            data,
        );
    }
    Ok((StatusCode::ACCEPTED, Json(accepted)).into_response())
}

async fn spawn_session(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    Path(node_id): Path<Uuid>,
    Json(req): Json<SpawnRemoteSessionRequest>,
) -> Result<Response, ApiFailure> {
    let owner = state.authenticate_owner_write(&headers).await?;
    let payload = json!({
        "adapter": req.adapter.as_str(),
        "runtime": req.runtime,
        "workspace": req.workspace,
        "prompt": req.prompt,
        "title": req.title,
    });
    let result = state
        .store
        .create_or_get_node_command(
            &owner,
            node_id,
            None,
            req.request_id,
            "spawn_session",
            &payload,
        )
        .await
        .map_err(map_multi_host_error)?;

    let (mut record, is_new) = match result {
        CreateNodeCommandResult::Created(rec) => (rec, true),
        CreateNodeCommandResult::Existing(rec) => (rec, false),
    };
    if is_new
        && let Some(conn) = state.registry.get_for_owner(owner.id, node_id)
        && conn
            .tx
            .send(NodeTunnelServerFrame::CommandDispatch {
                command_id: record.command_id,
                kind: record.kind.clone(),
                session_id: None,
                payload: record.payload.clone(),
            })
            .await
            .is_ok()
    {
        let _ = state
            .store
            .mark_node_command_dispatched(&owner, record.command_id)
            .await;
        record.status = "dispatched".to_owned();
    }

    let accepted = NodeCommandAccepted {
        command_id: record.command_id,
        request_id: record.request_id,
        node_id: record.node_id,
        session_id: None,
        status: record.status,
    };
    if is_new && let Ok(data) = serde_json::to_value(&accepted) {
        state.hub_sse.publish(
            owner.id,
            HubSseEventKind::CommandUpdated,
            Some(node_id),
            data,
        );
    }
    Ok((StatusCode::ACCEPTED, Json(accepted)).into_response())
}

async fn list_decisions(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    Query(query): Query<DecisionListQuery>,
) -> Result<Json<Vec<DecisionCardView>>, ApiFailure> {
    let owner = state.authenticate_owner(&headers).await?;
    let status = match query.status.as_deref() {
        Some(raw) if !raw.trim().is_empty() => {
            Some(DecisionStatus::parse(raw.trim()).ok_or_else(ApiFailure::invalid)?)
        }
        _ => None,
    };
    let cards = state
        .store
        .list_decisions(&owner, status, query.node_id)
        .await?;
    Ok(Json(cards))
}

async fn resolve_decision(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    Path(decision_id): Path<Uuid>,
    Json(req): Json<ResolveDecisionRequest>,
) -> Result<Response, ApiFailure> {
    let owner = state.authenticate_owner_write(&headers).await?;
    let (card, external_ref) = state
        .store
        .get_decision_with_ref(&owner, decision_id)
        .await?;

    if card.status != DecisionStatus::Pending {
        return Ok((StatusCode::OK, Json(card)).into_response());
    }

    if card.kind == DecisionKind::Choice && external_ref.starts_with("council:") {
        let choice_label = req
            .option_id
            .as_deref()
            .and_then(|oid| card.options.iter().find(|o| o.id == oid))
            .map(|o| o.label.clone())
            .or_else(|| req.free_text.clone())
            .unwrap_or_else(|| "Confirmed".to_owned());
        let resolution = DecisionSettlement {
            winner: "owner".to_owned(),
            option_id: req.option_id.clone(),
            free_text: req.free_text.clone(),
            approved: Some(true),
            reason: req.reason.clone(),
        };
        let settled = state
            .store
            .settle_decision(
                &owner,
                gesang_core::SettleDecisionRequest {
                    node_id: Some(card.node_id),
                    decision_id: Some(decision_id),
                    external_ref: Some(external_ref.as_str()),
                    status: DecisionStatus::Resolved,
                    resolution: &resolution,
                    from_node: false,
                },
            )
            .await
            .map_err(map_multi_host_error)?;
        crate::autonomy::record_council_decision_in_doc(
            &state,
            &owner,
            &external_ref,
            &card.summary,
            &choice_label,
        )
        .await;
        if let Ok(data) = serde_json::to_value(&settled) {
            state.hub_sse.publish(
                owner.id,
                HubSseEventKind::DecisionUpdated,
                Some(settled.node_id),
                data,
            );
        }
        return Ok((StatusCode::OK, Json(settled)).into_response());
    }

    if card.kind == DecisionKind::ApprovalFreeze {
        let scope = format!("lineage_freeze:{decision_id}");
        if let Some(resp) =
            crate::biometric_auth::enforce_step_up(&state.store, owner.id, &headers, &scope).await
        {
            return Ok(resp);
        }
    }

    if let Some(option_id) = req.option_id.as_deref()
        && !card.options.is_empty()
        && !card.options.iter().any(|opt| opt.id == option_id)
    {
        return Err(ApiFailure::invalid());
    }
    if req
        .free_text
        .as_deref()
        .is_some_and(|text| !text.trim().is_empty())
        && !card.allow_free_text
    {
        return Err(ApiFailure::invalid());
    }

    let payload = json!({
        "decisionId": decision_id,
        "externalRef": external_ref,
        "optionId": req.option_id,
        "freeText": req.free_text,
        "approved": req.approved,
        "reason": req.reason,
    });

    if card.kind == DecisionKind::ApprovalFreeze {
        let has_node = card.node_id != Uuid::nil();
        let node_cmd = if has_node {
            let cmd_res = state
                .store
                .create_or_get_node_command(
                    &owner,
                    card.node_id,
                    Some(&card.session_id),
                    req.request_id,
                    "resolve_decision",
                    &payload,
                )
                .await
                .map_err(map_multi_host_error)?;
            Some(match cmd_res {
                CreateNodeCommandResult::Created(rec) => (rec, true),
                CreateNodeCommandResult::Existing(rec) => (rec, false),
            })
        } else {
            None
        };
        let approved = match (req.approved, req.option_id.as_deref()) {
            (Some(true), Some("reject")) | (Some(false), Some("approve")) => {
                return Err(ApiFailure::invalid());
            }
            (Some(flag), _) => flag,
            (None, Some("approve")) => true,
            (None, Some("reject")) => false,
            _ => return Err(ApiFailure::invalid()),
        };
        let resolution = DecisionSettlement {
            winner: "owner".to_owned(),
            option_id: req.option_id.clone(),
            free_text: req.free_text.clone(),
            approved: Some(approved),
            reason: req.reason.clone(),
        };
        let (settled, memory_was_approved) = state
            .store
            .settle_approval_freeze_decision(&owner, decision_id, &resolution, approved)
            .await
            .map_err(map_multi_host_error)?;
        if memory_was_approved
            && let Ok(snapshot) = state.store.memory_snapshot_compact(&owner, 4_000).await
        {
            state.registry.broadcast_to_owner(
                owner.id,
                NodeTunnelServerFrame::MemorySnapshot {
                    revision: snapshot.revision,
                    rendered_prefix: snapshot.rendered_prefix,
                },
            );
        }
        if let Ok(data) = serde_json::to_value(&settled) {
            state.hub_sse.publish(
                owner.id,
                HubSseEventKind::DecisionUpdated,
                has_node.then_some(settled.node_id),
                data,
            );
        }
        if let Some((record, true)) = node_cmd
            && let Some(conn) = state.registry.get_for_owner(owner.id, card.node_id)
            && conn
                .tx
                .send(NodeTunnelServerFrame::DecisionResolve {
                    decision_id,
                    external_ref,
                    request_id: req.request_id,
                    option_id: req.option_id,
                    free_text: req.free_text,
                    approved: Some(approved),
                    reason: req.reason,
                })
                .await
                .is_ok()
        {
            let _ = state
                .store
                .mark_node_command_dispatched(&owner, record.command_id)
                .await;
        }
        return Ok((StatusCode::OK, Json(settled)).into_response());
    }

    let cmd_res = state
        .store
        .create_or_get_node_command(
            &owner,
            card.node_id,
            Some(&card.session_id),
            req.request_id,
            "resolve_decision",
            &payload,
        )
        .await
        .map_err(map_multi_host_error)?;

    let (mut record, is_new) = match cmd_res {
        CreateNodeCommandResult::Created(rec) => (rec, true),
        CreateNodeCommandResult::Existing(rec) => (rec, false),
    };

    if is_new
        && let Some(conn) = state.registry.get_for_owner(owner.id, card.node_id)
        && conn
            .tx
            .send(NodeTunnelServerFrame::DecisionResolve {
                decision_id,
                external_ref,
                request_id: req.request_id,
                option_id: req.option_id,
                free_text: req.free_text,
                approved: req.approved,
                reason: req.reason,
            })
            .await
            .is_ok()
    {
        let _ = state
            .store
            .mark_node_command_dispatched(&owner, record.command_id)
            .await;
        record.status = "dispatched".to_owned();
    }

    let accepted = NodeCommandAccepted {
        command_id: record.command_id,
        request_id: record.request_id,
        node_id: record.node_id,
        session_id: record.session_id,
        status: record.status,
    };
    Ok((StatusCode::ACCEPTED, Json(accepted)).into_response())
}

async fn stream_hub_events(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
) -> Result<Response, ApiFailure> {
    let caller = state.authenticate_owner_caller(&headers).await?;
    let last_event_id = headers
        .get("last-event-id")
        .and_then(|value| value.to_str().ok())
        .map(ToOwned::to_owned);
    Ok(state
        .hub_sse
        .stream(caller.owner.id, caller.device_id, last_event_id))
}

async fn connect_node_ws(
    State(state): State<MultiHostState>,
    uri: Uri,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiFailure> {
    if has_query_token(uri.query()) {
        return Err(ApiFailure::unauthorized());
    }
    let token = extract_bearer_token(&headers)?;
    let node = state
        .store
        .authenticate_node(token)
        .await
        .map_err(|_| ApiFailure::unauthorized())?;

    let ws = ws
        .max_frame_size(MAX_WS_FRAME_BYTES)
        .max_message_size(MAX_WS_FRAME_BYTES);
    Ok(ws
        .on_upgrade(move |socket| handle_node_socket(state, node, socket))
        .into_response())
}

async fn handle_node_socket(state: MultiHostState, node: AuthenticatedNode, mut socket: WebSocket) {
    let conn_id = Uuid::new_v4();
    let (tx, mut rx) = mpsc::channel::<NodeTunnelServerFrame>(NODE_CHANNEL_CAPACITY);
    let (close_tx, mut close_rx) = watch::channel(false);
    let conn = Arc::new(ActiveNodeConnection {
        owner_id: node.owner.id,
        conn_id,
        tx,
        close_tx,
        pending_fetches: Mutex::new(HashMap::new()),
    });

    if let Some(previous) = state.registry.insert(node.node_id, conn.clone()) {
        previous.close();
    }
    if let Ok(record) = state.store.set_node_online(&node.owner, node.node_id).await
        && let Ok(data) = serde_json::to_value(&record)
    {
        state.hub_sse.publish(
            node.owner.id,
            HubSseEventKind::NodeUpdated,
            Some(node.node_id),
            data,
        );
    }

    if let Ok(snapshot) = state
        .store
        .memory_snapshot_compact(&node.owner, 4_000)
        .await
    {
        let _ = conn.tx.try_send(NodeTunnelServerFrame::MemorySnapshot {
            revision: snapshot.revision,
            rendered_prefix: snapshot.rendered_prefix,
        });
    }
    if let Ok(Some(policy)) = state.store.get_node_runtime_policy_if_set().await {
        let _ = conn
            .tx
            .try_send(NodeTunnelServerFrame::PolicySnapshot { policy });
    }
    replay_pending_commands(&state, &node, &conn).await;
    if let Ok(jobs) = state
        .store
        .list_queued_autonomy_jobs(node.owner.id, node.node_id)
        .await
    {
        for (job, payload_str) in jobs {
            if let Ok(payload) = serde_json::from_str::<serde_json::Value>(&payload_str) {
                let _ = conn.tx.try_send(NodeTunnelServerFrame::RunAutonomyJob {
                    job_id: job.job_id,
                    kind: job.kind.as_str().to_owned(),
                    payload,
                });
            }
        }
    }

    let mut shutdown_rx = state.shutdown_rx.clone();
    let mut ping_interval = tokio::time::interval(WS_PING_INTERVAL);
    ping_interval.tick().await; // consume immediate first tick
    let mut last_activity = Instant::now();

    loop {
        if *shutdown_rx.borrow() || *close_rx.borrow() {
            let _ = socket.send(Message::Close(None)).await;
            break;
        }
        tokio::select! {
            biased;
            changed = close_rx.changed() => {
                if changed.is_err() || *close_rx.borrow() {
                    let _ = socket.send(Message::Close(None)).await;
                    break;
                }
            }
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    let _ = socket.send(Message::Close(None)).await;
                    break;
                }
            }
            outbound = rx.recv() => {
                let Some(frame) = outbound else {
                    break;
                };
                if let Ok(text) = serde_json::to_string(&frame)
                    && socket.send(Message::Text(text.into())).await.is_err()
                {
                    break;
                }
            }
            _ = ping_interval.tick() => {
                if last_activity.elapsed() > WS_IDLE_TIMEOUT {
                    let _ = socket.send(Message::Close(None)).await;
                    break;
                }
                let ping = NodeTunnelServerFrame::Ping { ts: Timestamp::now() };
                if let Ok(text) = serde_json::to_string(&ping)
                    && socket.send(Message::Text(text.into())).await.is_err()
                {
                    break;
                }
            }
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        last_activity = Instant::now();
                        if !handle_client_frame(&state, &node, &conn, &text).await {
                            break;
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        last_activity = Instant::now();
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {
                        last_activity = Instant::now();
                    }
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                    Some(Ok(Message::Binary(_))) => {
                        // Control frames are JSON text only.
                        let _ = socket.send(Message::Close(None)).await;
                        break;
                    }
                }
            }
        }
    }

    conn.close();
    if state
        .registry
        .remove_if_matching(node.node_id, conn_id)
        .is_some()
        && let Ok(Some(record)) = state
            .store
            .set_node_offline(&node.owner, node.node_id)
            .await
        && let Ok(data) = serde_json::to_value(&record)
    {
        state.hub_sse.publish(
            node.owner.id,
            HubSseEventKind::NodeUpdated,
            Some(node.node_id),
            data,
        );
    }
}

async fn replay_pending_commands(
    state: &MultiHostState,
    node: &AuthenticatedNode,
    conn: &ActiveNodeConnection,
) {
    let Ok(pending) = state
        .store
        .list_pending_node_commands(&node.owner, node.node_id, 100)
        .await
    else {
        return;
    };
    for cmd in pending {
        if cmd.kind == "resolve_decision" {
            let Some(decision_id) = cmd
                .payload
                .get("decisionId")
                .and_then(Value::as_str)
                .and_then(|raw| Uuid::parse_str(raw).ok())
            else {
                continue;
            };
            let Ok((card, external_ref)) = state
                .store
                .get_decision_with_ref(&node.owner, decision_id)
                .await
            else {
                continue;
            };
            if card.status != DecisionStatus::Pending {
                let _ = state
                    .store
                    .complete_node_command(
                        &node.owner,
                        node.node_id,
                        cmd.command_id,
                        "completed",
                        None,
                    )
                    .await;
                continue;
            }
            let frame = NodeTunnelServerFrame::DecisionResolve {
                decision_id,
                external_ref,
                request_id: cmd.request_id,
                option_id: cmd
                    .payload
                    .get("optionId")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
                free_text: cmd
                    .payload
                    .get("freeText")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
                approved: cmd.payload.get("approved").and_then(Value::as_bool),
                reason: cmd
                    .payload
                    .get("reason")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
            };
            if conn.tx.send(frame).await.is_ok() {
                let _ = state
                    .store
                    .mark_node_command_dispatched(&node.owner, cmd.command_id)
                    .await;
            }
        } else {
            let frame = NodeTunnelServerFrame::CommandDispatch {
                command_id: cmd.command_id,
                kind: cmd.kind,
                session_id: cmd.session_id,
                payload: cmd.payload,
            };
            if conn.tx.send(frame).await.is_ok() {
                let _ = state
                    .store
                    .mark_node_command_dispatched(&node.owner, cmd.command_id)
                    .await;
            }
        }
    }
}

async fn handle_client_frame(
    state: &MultiHostState,
    node: &AuthenticatedNode,
    conn: &ActiveNodeConnection,
    raw: &str,
) -> bool {
    let Ok(frame) = serde_json::from_str::<NodeTunnelClientFrame>(raw) else {
        return true;
    };
    match frame {
        NodeTunnelClientFrame::Hello {
            version,
            os,
            tags,
            capabilities,
            target_triple,
        } => {
            if target_triple.is_some() {
                let _ = state
                    .store
                    .set_node_target_triple(&node.owner, node.node_id, target_triple.as_deref())
                    .await;
            }
            let _ = state
                .store
                .set_node_upgrade_status(&node.owner, node.node_id, None)
                .await;
            match state
                .store
                .update_node_hello(&node.owner, node.node_id, &version, os, tags, capabilities)
                .await
            {
                Ok(record) => {
                    if let Ok(data) = serde_json::to_value(&record) {
                        state.hub_sse.publish(
                            node.owner.id,
                            HubSseEventKind::NodeUpdated,
                            Some(node.node_id),
                            data,
                        );
                    }
                }
                Err(CoreError::Forbidden) => return false,
                Err(_) => {}
            }
        }
        NodeTunnelClientFrame::UpgradeStatus {
            status,
            version,
            detail,
        } => {
            let _ = state
                .store
                .set_node_upgrade_status(&node.owner, node.node_id, Some(&status))
                .await;
            state.hub_sse.publish(
                node.owner.id,
                HubSseEventKind::NodeUpdated,
                Some(node.node_id),
                json!({
                    "nodeId": node.node_id,
                    "upgradeStatus": status,
                    "targetVersion": version,
                    "detail": detail,
                }),
            );
        }
        NodeTunnelClientFrame::AutonomyJobProgress { job_id, summary } => {
            let _ = state
                .store
                .update_autonomy_job_status(
                    job_id,
                    gesang_api::AutonomyJobStatus::Running,
                    Some(&summary),
                )
                .await;
        }
        NodeTunnelClientFrame::AutonomyJobCompleted {
            job_id,
            status,
            summary,
            result,
        } => {
            let parsed = gesang_api::AutonomyJobStatus::parse(&status)
                .unwrap_or(gesang_api::AutonomyJobStatus::Completed);
            let _ = state
                .store
                .update_autonomy_job_status(job_id, parsed, Some(&summary))
                .await;
            crate::autonomy::persist_autonomy_job_result(
                state,
                &node.owner,
                node.node_id,
                job_id,
                result,
            )
            .await;
        }
        NodeTunnelClientFrame::DecisionsReconcile {
            prefixes,
            active_external_refs,
        } => {
            if let Ok(cleared) = state
                .store
                .reconcile_node_decisions(
                    &node.owner,
                    node.node_id,
                    &prefixes,
                    &active_external_refs,
                )
                .await
            {
                for card in cleared {
                    if let Ok(data) = serde_json::to_value(&card) {
                        state.hub_sse.publish(
                            node.owner.id,
                            HubSseEventKind::DecisionUpdated,
                            Some(node.node_id),
                            data,
                        );
                    }
                }
            }
        }
        NodeTunnelClientFrame::Heartbeat { .. } => {
            match state
                .store
                .touch_node_heartbeat(&node.owner, node.node_id)
                .await
            {
                Ok(()) => {
                    let _ = conn.tx.try_send(NodeTunnelServerFrame::Pong {
                        ts: Timestamp::now(),
                    });
                }
                Err(CoreError::Forbidden) => return false,
                Err(_) => {}
            }
        }
        NodeTunnelClientFrame::SessionsSync {
            sessions,
            full_snapshot,
        } => match state
            .store
            .sync_node_sessions(&node.owner, node.node_id, &sessions, full_snapshot)
            .await
        {
            Ok(sync_result) => {
                for canceled in sync_result.canceled_decisions {
                    if let Ok(data) = serde_json::to_value(&canceled) {
                        state.hub_sse.publish(
                            node.owner.id,
                            HubSseEventKind::DecisionUpdated,
                            Some(node.node_id),
                            data,
                        );
                    }
                }
                for transition in sync_result.transitions {
                    if let Ok(data) = serde_json::to_value(&transition.session) {
                        state.hub_sse.publish(
                            node.owner.id,
                            HubSseEventKind::SessionUpdated,
                            Some(node.node_id),
                            data,
                        );
                    }
                    let changed_to_terminal = transition
                        .previous_status
                        .is_some_and(|prev| !prev.is_terminal())
                        && transition.session.status.is_terminal();
                    if changed_to_terminal && let Some(dispatcher) = &state.push_dispatcher {
                        let kind = match transition.session.status {
                            RemoteSessionStatus::Done => PushNotificationKind::SessionCompleted,
                            RemoteSessionStatus::Failed => PushNotificationKind::SessionFailed,
                            _ => continue,
                        };
                        let transition_nonce = transition
                            .session
                            .updated_at
                            .as_nanosecond()
                            .div_euclid(1_000)
                            as i64;
                        dispatcher.dispatch_hub_event(
                            &node.owner,
                            kind,
                            node.node_id,
                            None,
                            Some(transition.session.session_id),
                            Some(transition_nonce),
                        );
                    }
                }
            }
            Err(CoreError::Forbidden) => return false,
            Err(_) => {}
        },
        NodeTunnelClientFrame::DecisionOpen { decision } => match state
            .store
            .open_decision(&node.owner, node.node_id, &decision)
            .await
        {
            Ok(OpenDecisionOutcome::Created(card)) => {
                if let Ok(data) = serde_json::to_value(&card) {
                    state.hub_sse.publish(
                        node.owner.id,
                        HubSseEventKind::DecisionCreated,
                        Some(node.node_id),
                        data,
                    );
                }
                if let Some(dispatcher) = &state.push_dispatcher {
                    dispatcher.dispatch_hub_event(
                        &node.owner,
                        PushNotificationKind::DecisionRequired,
                        node.node_id,
                        Some(card.decision_id),
                        Some(card.session_id),
                        None,
                    );
                }
            }
            Ok(OpenDecisionOutcome::Existing(_)) => {}
            Err(CoreError::Forbidden) => return false,
            Err(_) => {}
        },
        NodeTunnelClientFrame::DecisionSettled {
            decision_id,
            external_ref,
            status,
            resolution,
        } => match state
            .store
            .settle_decision(
                &node.owner,
                SettleDecisionRequest {
                    node_id: Some(node.node_id),
                    decision_id,
                    external_ref: Some(&external_ref),
                    status,
                    resolution: &resolution,
                    from_node: true,
                },
            )
            .await
        {
            Ok(card) => {
                if let Ok(data) = serde_json::to_value(&card) {
                    state.hub_sse.publish(
                        node.owner.id,
                        HubSseEventKind::DecisionUpdated,
                        Some(node.node_id),
                        data,
                    );
                }
            }
            Err(CoreError::Forbidden) => {
                if state
                    .store
                    .touch_node_heartbeat(&node.owner, node.node_id)
                    .await
                    .is_err()
                {
                    return false;
                }
            }
            Err(_) => {}
        },
        NodeTunnelClientFrame::CommandResult {
            command_id,
            status,
            result,
            error,
        } => {
            let fetch_outcome = if status == "completed" {
                Ok(result.clone().unwrap_or(Value::Array(Vec::new())))
            } else {
                Err(error.clone().unwrap_or_else(|| "command failed".to_owned()))
            };
            if conn.resolve_fetch(command_id, fetch_outcome) {
                return true;
            }
            if let Ok(Some(record)) = state
                .store
                .complete_node_command(
                    &node.owner,
                    node.node_id,
                    command_id,
                    &status,
                    result.as_ref(),
                )
                .await
            {
                state.hub_sse.publish(
                    node.owner.id,
                    HubSseEventKind::CommandUpdated,
                    Some(node.node_id),
                    json!({
                        "commandId": record.command_id,
                        "requestId": record.request_id,
                        "nodeId": record.node_id,
                        "sessionId": record.session_id,
                        "status": record.status,
                    }),
                );
            }
        }
    }
    true
}

fn has_query_token(query: Option<&str>) -> bool {
    let Some(query) = query else {
        return false;
    };
    query.split('&').any(|pair| {
        let key = pair.split('=').next().unwrap_or_default();
        matches!(
            key.to_ascii_lowercase().as_str(),
            "token" | "access_token" | "node_token" | "authorization" | "bearer"
        )
    })
}

pub(crate) fn extract_bearer_token(headers: &HeaderMap) -> Result<&str, ApiFailure> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let value = values.next().ok_or_else(ApiFailure::unauthorized)?;
    if values.next().is_some() {
        return Err(ApiFailure::unauthorized());
    }
    let (scheme, token) = value
        .to_str()
        .map_err(|_| ApiFailure::unauthorized())?
        .split_once(' ')
        .ok_or_else(ApiFailure::unauthorized)?;
    if !scheme.eq_ignore_ascii_case("Bearer") || token.trim().is_empty() {
        return Err(ApiFailure::unauthorized());
    }
    Ok(token.trim())
}

pub(crate) fn map_multi_host_error(error: CoreError) -> ApiFailure {
    match error {
        CoreError::InvalidCommand(_) => ApiFailure::invalid(),
        CoreError::Forbidden => ApiFailure::forbidden(),
        CoreError::NotFound => ApiFailure::not_found(),
        CoreError::RequestConflict | CoreError::VersionConflict => ApiFailure::conflict(),
        _ => ApiFailure::unavailable(),
    }
}
