//! Privacy-preserving push notification delivery via UnifiedPush (`ntfy`) or optional FCM.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use gesang_api::{
    EngineSseEvent, GoalSnapshot, GoalStatus, PushNotificationKind, PushNotificationPayload,
    PushProvider, PushTarget,
};
use gesang_core::{Error as CoreError, Owner, RegisteredPushTarget, Runtime, Store};
use reqwest::{
    Client as HttpClient, StatusCode, Url,
    dns::{Addrs, Name, Resolve, Resolving},
    redirect::Policy as RedirectPolicy,
};
use serde_json::json;
use tokio::{
    sync::{Semaphore, watch},
    task::JoinHandle,
};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::EngineAdapter;

const MAX_DEDUP_ENTRIES: usize = 4096;
const MAX_CONCURRENT_PUSHES: usize = 32;
const PUSH_EVENT_NAMESPACE: Uuid = Uuid::from_u128(0x6ba7b810_9dad_11d1_80b4_00c04fd430c8);
const WATCHER_RECONNECT_DELAY: Duration = Duration::from_millis(250);

/// Background push dispatcher that deduplicates goal transitions and delivers opaque locators.
#[derive(Clone)]
pub struct PushDispatcher {
    store: Store,
    senders: Arc<Vec<Arc<dyn PushSender>>>,
    dedup: Arc<Mutex<DedupWindow>>,
    permits: Arc<Semaphore>,
}

impl std::fmt::Debug for PushDispatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PushDispatcher")
            .field("senders", &self.senders.len())
            .finish_non_exhaustive()
    }
}

#[derive(Default)]
struct DedupWindow {
    order: VecDeque<(Uuid, String, u64, GoalStatusKey)>,
    seen: HashSet<(Uuid, String, u64, GoalStatusKey)>,
    hub_order: VecDeque<HubDedupKey>,
    hub_seen: HashSet<HubDedupKey>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct HubDedupKey {
    kind: PushNotificationKind,
    node_id: Uuid,
    decision_id: Option<Uuid>,
    session_id: Option<String>,
    transition_nonce: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum GoalStatusKey {
    WaitingUser,
    WaitingAuthorization,
    Completed,
    Failed,
}

impl GoalStatusKey {
    fn from_status(status: GoalStatus) -> Option<Self> {
        match status {
            GoalStatus::WaitingUser => Some(Self::WaitingUser),
            GoalStatus::WaitingAuthorization => Some(Self::WaitingAuthorization),
            GoalStatus::Completed => Some(Self::Completed),
            GoalStatus::Failed => Some(Self::Failed),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::WaitingUser => "waiting_user",
            Self::WaitingAuthorization => "waiting_authorization",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }
}

impl DedupWindow {
    fn insert_once(&mut self, key: (Uuid, String, u64, GoalStatusKey)) -> bool {
        if self.seen.contains(&key) {
            return false;
        }
        if self.order.len() == MAX_DEDUP_ENTRIES
            && let Some(oldest) = self.order.pop_front()
        {
            self.seen.remove(&oldest);
        }
        self.order.push_back(key.clone());
        self.seen.insert(key)
    }

    fn insert_hub_once(&mut self, key: HubDedupKey) -> bool {
        if self.hub_seen.contains(&key) {
            return false;
        }
        if self.hub_order.len() == MAX_DEDUP_ENTRIES
            && let Some(oldest) = self.hub_order.pop_front()
        {
            self.hub_seen.remove(&oldest);
        }
        self.hub_order.push_back(key.clone());
        self.hub_seen.insert(key)
    }
}

impl PushDispatcher {
    /// Creates a dispatcher backed by `store` and the configured push sender adapters.
    #[must_use]
    pub fn new(store: Store, senders: Vec<Arc<dyn PushSender>>) -> Self {
        Self {
            store,
            senders: Arc::new(senders),
            dedup: Arc::new(Mutex::new(DedupWindow::default())),
            permits: Arc::new(Semaphore::new(MAX_CONCURRENT_PUSHES)),
        }
    }

    /// Asynchronously dispatches an opaque locator payload when a goal enters an attention or terminal state.
    ///
    /// Deduplicates by `(agent_id, goal_id, version, status)` and never blocks the caller on push errors.
    pub fn dispatch_goal_update(&self, owner: &Owner, agent_id: Uuid, snapshot: &GoalSnapshot) {
        let Some(status_key) = GoalStatusKey::from_status(snapshot.status) else {
            return;
        };
        let dedup_key = (
            agent_id,
            snapshot.goal_id.clone(),
            snapshot.version,
            status_key,
        );
        let is_new = self
            .dedup
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert_once(dedup_key);
        if !is_new {
            return;
        }
        let event_seed = format!(
            "{agent_id}:{}:{}:{}",
            snapshot.goal_id,
            snapshot.version,
            status_key.as_str()
        );
        let event_id = Uuid::new_v5(&PUSH_EVENT_NAMESPACE, event_seed.as_bytes());
        let payload = PushNotificationPayload::v1(event_id, agent_id, snapshot.goal_id.clone());
        let Ok(permit) = self.permits.clone().try_acquire_owned() else {
            return;
        };
        let store = self.store.clone();
        let senders = self.senders.clone();
        let owner = owner.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let Ok(targets) = store.active_push_targets(&owner).await else {
                return;
            };
            for target in targets {
                for sender in senders.iter() {
                    if sender.provider() == target.provider {
                        let _ = sender.send(&target, &payload).await;
                    }
                }
            }
        });
    }

    /// Asynchronously dispatches an opaque locator payload for a multi-host hub event.
    ///
    /// Deduplicates within a bounded window using `transition_nonce` for repeatable session
    /// transitions (e.g., turn 1 `done` vs turn 2 `done`) and never includes prose, commands,
    /// or credentials.
    pub fn dispatch_hub_event(
        &self,
        owner: &Owner,
        kind: PushNotificationKind,
        node_id: Uuid,
        decision_id: Option<Uuid>,
        session_id: Option<String>,
        transition_nonce: Option<i64>,
    ) {
        let dedup_key = HubDedupKey {
            kind,
            node_id,
            decision_id,
            session_id: session_id.clone(),
            transition_nonce,
        };
        let is_new = self
            .dedup
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert_hub_once(dedup_key);
        if !is_new {
            return;
        }
        let event_seed = format!(
            "hub:{}:{node_id}:{}:{}:{}",
            kind.as_str(),
            decision_id.map(|id| id.to_string()).unwrap_or_default(),
            session_id.as_deref().unwrap_or_default(),
            transition_nonce.map(|n| n.to_string()).unwrap_or_default(),
        );
        let event_id = Uuid::new_v5(&PUSH_EVENT_NAMESPACE, event_seed.as_bytes());
        let payload =
            PushNotificationPayload::hub(event_id, kind, node_id, decision_id, session_id);
        let Ok(permit) = self.permits.clone().try_acquire_owned() else {
            return;
        };
        let store = self.store.clone();
        let senders = self.senders.clone();
        let owner = owner.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let Ok(targets) = store.active_push_targets(&owner).await else {
                return;
            };
            for target in targets {
                for sender in senders.iter() {
                    if sender.provider() == target.provider {
                        let _ = sender.send(&target, &payload).await;
                    }
                }
            }
        });
    }

    /// Spawns a background supervisor observing `/engine/v1/events` for every ready execution runtime.
    ///
    /// This delivers push notifications for attention and terminal goal transitions even when no
    /// client holds an open SSE stream to `/v1/agents/{agent_id}/events`. All per-runtime watcher
    /// tasks exit promptly when `shutdown_rx` becomes `true` or closes.
    #[must_use]
    pub fn spawn_runtime_watcher(
        self,
        engine: Arc<EngineAdapter>,
        mut shutdown_rx: watch::Receiver<bool>,
        poll_interval: Duration,
    ) -> JoinHandle<()> {
        type WatcherKey = (Uuid, Uuid, i64);
        type WatcherHandle = (watch::Sender<bool>, JoinHandle<()>);

        tokio::spawn(async move {
            let mut watchers: HashMap<WatcherKey, WatcherHandle> = HashMap::new();

            loop {
                if *shutdown_rx.borrow() {
                    break;
                }

                // Prune watchers whose tasks have already exited.
                watchers.retain(|_, (_, handle)| !handle.is_finished());

                if let Ok(runtimes) = self.store.ready_execution_runtimes().await {
                    let mut active_keys = HashSet::with_capacity(runtimes.len());
                    for (owner, runtime) in runtimes {
                        let key = (runtime.agent_id, runtime.id, runtime.generation);
                        active_keys.insert(key);
                        if let std::collections::hash_map::Entry::Vacant(entry) =
                            watchers.entry(key)
                        {
                            let (cancel_tx, cancel_rx) = watch::channel(false);
                            let dispatcher = self.clone();
                            let engine = engine.clone();
                            let global_shutdown = shutdown_rx.clone();
                            let handle = tokio::spawn(async move {
                                watch_runtime_events(
                                    dispatcher,
                                    engine,
                                    owner,
                                    runtime,
                                    global_shutdown,
                                    cancel_rx,
                                )
                                .await;
                            });
                            entry.insert((cancel_tx, handle));
                        }
                    }

                    let stale_keys: Vec<_> = watchers
                        .keys()
                        .copied()
                        .filter(|key| !active_keys.contains(key))
                        .collect();
                    for key in stale_keys {
                        if let Some((cancel_tx, handle)) = watchers.remove(&key) {
                            let _ = cancel_tx.send(true);
                            let _ = handle.await;
                        }
                    }
                }

                tokio::select! {
                    biased;
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    () = tokio::time::sleep(poll_interval) => {}
                }
            }

            let pending: Vec<_> = watchers
                .drain()
                .map(|(_, (tx, handle))| {
                    let _ = tx.send(true);
                    handle
                })
                .collect();
            for handle in pending {
                let _ = handle.await;
            }
        })
    }
}

async fn watch_runtime_events(
    dispatcher: PushDispatcher,
    engine: Arc<EngineAdapter>,
    owner: Owner,
    runtime: Runtime,
    mut shutdown_rx: watch::Receiver<bool>,
    mut cancel_rx: watch::Receiver<bool>,
) {
    let mut last_event_id: Option<String> = None;

    while !*shutdown_rx.borrow() && !*cancel_rx.borrow() {
        let connect_result = tokio::select! {
            biased;
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    return;
                }
                continue;
            }
            changed = cancel_rx.changed() => {
                if changed.is_err() || *cancel_rx.borrow() {
                    return;
                }
                continue;
            }
            result = engine.observe_events(&runtime, last_event_id.as_deref(), None, None) => result,
        };

        let mut stream = match connect_result {
            Ok(stream) => stream,
            Err(CoreError::StaleGeneration | CoreError::RuntimeNotReady) => return,
            Err(_) => {
                if wait_for_reconnect(&mut shutdown_rx, &mut cancel_rx).await {
                    return;
                }
                continue;
            }
        };

        loop {
            let next_frame = tokio::select! {
                biased;
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        return;
                    }
                    continue;
                }
                changed = cancel_rx.changed() => {
                    if changed.is_err() || *cancel_rx.borrow() {
                        return;
                    }
                    continue;
                }
                frame = stream.next() => frame,
            };

            match next_frame {
                Ok(Some(frame)) => {
                    if matches!(frame.event, EngineSseEvent::Reset(_)) {
                        last_event_id = None;
                    } else if let Some(id) = frame.id {
                        last_event_id = Some(id);
                    }
                    if let EngineSseEvent::GoalUpdated(snapshot) = &frame.event {
                        dispatcher.dispatch_goal_update(&owner, runtime.agent_id, snapshot);
                    }
                }
                Ok(None) | Err(_) => break,
            }
        }

        if wait_for_reconnect(&mut shutdown_rx, &mut cancel_rx).await {
            return;
        }
    }
}

async fn wait_for_reconnect(
    shutdown_rx: &mut watch::Receiver<bool>,
    cancel_rx: &mut watch::Receiver<bool>,
) -> bool {
    tokio::select! {
        biased;
        changed = shutdown_rx.changed() => changed.is_err() || *shutdown_rx.borrow(),
        changed = cancel_rx.changed() => changed.is_err() || *cancel_rx.borrow(),
        () = tokio::time::sleep(WATCHER_RECONNECT_DELAY) => false,
    }
}

/// Errors returned by a [`PushSender`].
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum PushError {
    /// Target destination kind does not match the sender implementation.
    #[error("push target does not match sender provider")]
    UnsupportedTarget,
    /// Target URL failed SSRF or origin allowlist validation.
    #[error("push destination URL is invalid or rejected")]
    InvalidEndpoint,
    /// Upstream push service rejected the request.
    #[error("push delivery failed with status {status}")]
    Rejected {
        /// HTTP status code returned by the push distributor.
        status: u16,
    },
    /// Network or transport failure while reaching the push distributor.
    #[error("push distributor is unreachable")]
    Transport,
}

/// Policy controlling which UnifiedPush endpoint URLs are accepted.
#[derive(Clone, Debug, Default)]
pub struct UnifiedPushPolicy {
    /// Explicit allowed origins (scheme + host + optional port, e.g. `https://ntfy.example.com`).
    /// When non-empty, endpoints must match one of these origins.
    pub allowed_origins: Vec<String>,
    /// Explicitly allow loopback `http://127.0.0.1` / `localhost` / `[::1]` (dev/test only).
    pub allow_insecure_local: bool,
}

/// Abstract push delivery adapter constrained structurally to opaque locator payloads.
#[async_trait]
pub trait PushSender: std::fmt::Debug + Send + Sync {
    /// Returns the provider handled by this sender.
    fn provider(&self) -> PushProvider;

    /// Delivers an opaque locator-only payload to a single registered device target.
    async fn send(
        &self,
        target: &RegisteredPushTarget,
        payload: &PushNotificationPayload,
    ) -> Result<(), PushError>;
}

/// Default self-hosted push sender targeting `ntfy` / UnifiedPush endpoints.
#[derive(Clone, Debug)]
pub struct UnifiedPushSender {
    http: HttpClient,
    default_endpoint: Option<Url>,
    policy: UnifiedPushPolicy,
}

impl UnifiedPushSender {
    /// Creates a UnifiedPush sender with explicit SSRF/origin validation policy.
    ///
    /// Attaches an SSRF-guarded DNS resolver to pin validated socket addresses at connect time,
    /// disabling redirects and eliminating DNS-rebinding TOCTOU windows.
    pub fn new(
        _http: HttpClient,
        default_endpoint: Option<String>,
        policy: UnifiedPushPolicy,
    ) -> Result<Self, PushError> {
        let default_endpoint = default_endpoint
            .map(|raw| validate_unified_push_endpoint(&raw, &policy))
            .transpose()?;
        let resolver = Arc::new(SsrfGuardedResolver {
            allow_insecure_local: policy.allow_insecure_local,
        });
        let http = HttpClient::builder()
            .dns_resolver(resolver)
            .redirect(RedirectPolicy::none())
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|_| PushError::Transport)?;
        Ok(Self {
            http,
            default_endpoint,
            policy,
        })
    }
}

/// DNS resolver that rejects private, loopback, link-local, metadata, and special IPv6 ranges
/// before `reqwest` opens a TCP connection, preventing DNS rebinding SSRF.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SsrfGuardedResolver {
    /// When `true`, loopback addresses are permitted for local development and tests.
    pub(crate) allow_insecure_local: bool,
}

impl SsrfGuardedResolver {
    fn validate_addrs(&self, addrs: Vec<SocketAddr>) -> Result<Vec<SocketAddr>, io::Error> {
        if addrs.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "dns lookup returned no addresses",
            ));
        }
        for addr in &addrs {
            let ip = addr.ip();
            if self.allow_insecure_local && ip.is_loopback() {
                continue;
            }
            if is_blocked_ip(ip) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "blocked destination ip address",
                ));
            }
        }
        Ok(addrs)
    }
}

impl Resolve for SsrfGuardedResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let resolver = *self;
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let addrs: Vec<SocketAddr> =
                tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            let validated = resolver.validate_addrs(addrs)?;
            let iter: Addrs = Box::new(validated.into_iter());
            Ok(iter)
        })
    }
}

#[async_trait]
impl PushSender for UnifiedPushSender {
    fn provider(&self) -> PushProvider {
        PushProvider::UnifiedPush
    }

    async fn send(
        &self,
        target: &RegisteredPushTarget,
        payload: &PushNotificationPayload,
    ) -> Result<(), PushError> {
        if payload.version != 1 {
            return Err(PushError::Rejected {
                status: StatusCode::BAD_REQUEST.as_u16(),
            });
        }
        let endpoint_raw = match &target.target {
            PushTarget::UnifiedPush { endpoint } => endpoint.as_str(),
            PushTarget::FirebaseInstallation { .. } => return Err(PushError::UnsupportedTarget),
        };
        let url = if endpoint_raw.trim().is_empty() {
            self.default_endpoint
                .clone()
                .ok_or(PushError::InvalidEndpoint)?
        } else {
            validate_unified_push_endpoint(endpoint_raw, &self.policy)?
        };
        let response = self
            .http
            .post(url)
            .json(payload)
            .send()
            .await
            .map_err(|_| PushError::Transport)?;
        let status = response.status();
        if status.is_success() {
            Ok(())
        } else {
            Err(PushError::Rejected {
                status: status.as_u16(),
            })
        }
    }
}

/// Optional Firebase Cloud Messaging (FCM) sender for GMS-enabled deployments.
#[derive(Clone)]
pub struct FcmPushSender {
    http: HttpClient,
    endpoint: Url,
    project_id: String,
    access_token: Zeroizing<String>,
}

impl std::fmt::Debug for FcmPushSender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FcmPushSender")
            .field("endpoint", &self.endpoint)
            .field("project_id", &self.project_id)
            .finish_non_exhaustive()
    }
}

impl FcmPushSender {
    /// Creates an FCM sender targeting an explicit HTTPS endpoint (or loopback HTTP for tests).
    pub fn new(
        http: HttpClient,
        endpoint: &str,
        project_id: String,
        access_token: Zeroizing<String>,
        allow_insecure_local: bool,
    ) -> Result<Self, PushError> {
        let policy = UnifiedPushPolicy {
            allowed_origins: Vec::new(),
            allow_insecure_local,
        };
        let endpoint = validate_unified_push_endpoint(endpoint, &policy)?;
        if project_id.trim().is_empty() || access_token.trim().is_empty() {
            return Err(PushError::InvalidEndpoint);
        }
        Ok(Self {
            http,
            endpoint,
            project_id,
            access_token,
        })
    }

    /// Formats the data-only FCM request body containing strictly opaque locators.
    #[must_use]
    pub fn format_fcm_body(
        installation_id: &str,
        payload: &PushNotificationPayload,
    ) -> serde_json::Value {
        let mut data = serde_json::Map::new();
        data.insert(
            "version".to_owned(),
            serde_json::Value::String(payload.version.to_string()),
        );
        data.insert(
            "eventId".to_owned(),
            serde_json::Value::String(payload.event_id.to_string()),
        );
        if let Some(agent_id) = payload.agent_id {
            data.insert(
                "agentId".to_owned(),
                serde_json::Value::String(agent_id.to_string()),
            );
        }
        if let Some(goal_id) = &payload.goal_id {
            data.insert(
                "goalId".to_owned(),
                serde_json::Value::String(goal_id.clone()),
            );
        }
        if let Some(kind) = payload.kind {
            data.insert(
                "kind".to_owned(),
                serde_json::Value::String(kind.as_str().to_owned()),
            );
        }
        if let Some(node_id) = payload.node_id {
            data.insert(
                "nodeId".to_owned(),
                serde_json::Value::String(node_id.to_string()),
            );
        }
        if let Some(decision_id) = payload.decision_id {
            data.insert(
                "decisionId".to_owned(),
                serde_json::Value::String(decision_id.to_string()),
            );
        }
        if let Some(session_id) = &payload.session_id {
            data.insert(
                "sessionId".to_owned(),
                serde_json::Value::String(session_id.clone()),
            );
        }
        json!({
            "message": {
                "token": installation_id,
                "data": data,
            }
        })
    }
}

#[async_trait]
impl PushSender for FcmPushSender {
    fn provider(&self) -> PushProvider {
        PushProvider::Fcm
    }

    async fn send(
        &self,
        target: &RegisteredPushTarget,
        payload: &PushNotificationPayload,
    ) -> Result<(), PushError> {
        let installation_id = match &target.target {
            PushTarget::FirebaseInstallation { id } => id.as_str(),
            PushTarget::UnifiedPush { .. } => return Err(PushError::UnsupportedTarget),
        };
        if target.project_id != self.project_id {
            return Err(PushError::Rejected {
                status: StatusCode::FORBIDDEN.as_u16(),
            });
        }
        let body = Self::format_fcm_body(installation_id, payload);
        let response = self
            .http
            .post(self.endpoint.clone())
            .bearer_auth(self.access_token.as_str())
            .json(&body)
            .send()
            .await
            .map_err(|_| PushError::Transport)?;
        let status = response.status();
        if status.is_success() {
            Ok(())
        } else {
            Err(PushError::Rejected {
                status: status.as_u16(),
            })
        }
    }
}

/// Validates a UnifiedPush endpoint URL against scheme, SSRF, and optional origin allowlist rules.
pub fn validate_unified_push_endpoint(
    raw: &str,
    policy: &UnifiedPushPolicy,
) -> Result<Url, PushError> {
    let url = Url::parse(raw.trim()).map_err(|_| PushError::InvalidEndpoint)?;
    if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
        return Err(PushError::InvalidEndpoint);
    }
    let host = url.host_str().ok_or(PushError::InvalidEndpoint)?;
    let lower_host = host.to_ascii_lowercase();
    let is_loopback_host = matches!(
        lower_host.as_str(),
        "127.0.0.1" | "localhost" | "[::1]" | "::1"
    );

    match url.scheme() {
        "https" => {}
        "http" if policy.allow_insecure_local && is_loopback_host => {}
        _ => return Err(PushError::InvalidEndpoint),
    }

    if !policy.allowed_origins.is_empty() {
        let origin = url.origin().ascii_serialization();
        let allowed = policy.allowed_origins.iter().any(|entry| {
            Url::parse(entry.trim())
                .ok()
                .is_some_and(|allowed_url| allowed_url.origin().ascii_serialization() == origin)
        });
        if !allowed {
            return Err(PushError::InvalidEndpoint);
        }
        return Ok(url);
    }

    if policy.allow_insecure_local && is_loopback_host {
        return Ok(url);
    }

    if is_blocked_ssrf_host(&lower_host) {
        return Err(PushError::InvalidEndpoint);
    }
    Ok(url)
}

fn is_blocked_ssrf_host(lower_host: &str) -> bool {
    if lower_host == "localhost"
        || lower_host.ends_with(".localhost")
        || lower_host.ends_with(".local")
        || lower_host.ends_with(".internal")
        || lower_host == "metadata.google.internal"
    {
        return true;
    }
    let stripped = lower_host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(lower_host);
    if let Ok(ip) = stripped.parse::<IpAddr>() {
        return is_blocked_ip(ip);
    }
    false
}

fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_blocked_v4(mapped);
            }
            let segs = v6.segments();
            let is_nat64 = segs[0] == 0x0064
                && segs[1] == 0xff9b
                && segs[2] == 0
                && segs[3] == 0
                && segs[4] == 0
                && segs[5] == 0;
            let is_teredo = segs[0] == 0x2001 && segs[1] == 0x0000;
            let is_6to4 = segs[0] == 0x2002;
            let is_discard = segs[0] == 0x0100 && segs[1] == 0 && segs[2] == 0 && segs[3] == 0;
            let is_documentation = segs[0] == 0x2001 && segs[1] == 0x0db8;
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || is_ipv6_unique_local(v6)
                || is_ipv6_link_local(v6)
                || is_nat64
                || is_teredo
                || is_6to4
                || is_discard
                || is_documentation
        }
    }
}

fn is_blocked_v4(v4: Ipv4Addr) -> bool {
    let octets = v4.octets();
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_broadcast()
        || v4.is_multicast()
        || v4.is_unspecified()
        || (octets[0] == 100 && (64..=127).contains(&octets[1]))
        || octets[0] == 0
}

fn is_ipv6_unique_local(v6: Ipv6Addr) -> bool {
    (v6.segments()[0] & 0xfe00) == 0xfc00
}

fn is_ipv6_link_local(v6: Ipv6Addr) -> bool {
    (v6.segments()[0] & 0xffc0) == 0xfe80
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn fcm_payload_contains_only_opaque_locators() {
        let event_id = Uuid::new_v4();
        let agent_id = Uuid::new_v4();
        let payload = PushNotificationPayload::v1(event_id, agent_id, "goal-9".into());
        let body = FcmPushSender::format_fcm_body("inst-123", &payload);
        let data = body["message"]["data"].as_object().unwrap();
        assert_eq!(data.len(), 4);
        assert_eq!(data["version"], "1");
        assert_eq!(data["eventId"], event_id.to_string());
        assert_eq!(data["agentId"], agent_id.to_string());
        assert_eq!(data["goalId"], "goal-9");
    }

    #[test]
    fn unified_push_ssrf_and_allowlist_rules_are_enforced() {
        let strict = UnifiedPushPolicy::default();
        assert!(validate_unified_push_endpoint("https://ntfy.example.com/topic", &strict).is_ok());
        for bad in [
            "http://ntfy.example.com/topic",
            "http://127.0.0.1:8090/topic",
            "https://127.0.0.1/topic",
            "https://169.254.169.254/latest/meta-data",
            "https://10.0.0.5/topic",
            "https://172.16.0.1/topic",
            "https://192.168.1.1/topic",
            "https://100.64.0.1/topic",
            "https://[::1]/topic",
            "https://[fe80::1]/topic",
            "https://[fc00::1]/topic",
            "https://metadata.google.internal/computeMetadata",
            "https://service.internal/topic",
            "https://user:pass@ntfy.example.com/topic",
            "https://ntfy.example.com/topic#frag",
            "ftp://ntfy.example.com/topic",
        ] {
            assert!(
                validate_unified_push_endpoint(bad, &strict).is_err(),
                "expected SSRF/policy rejection for {bad}"
            );
        }

        let allowlisted = UnifiedPushPolicy {
            allowed_origins: vec!["https://ntfy.selfhost.example".into()],
            allow_insecure_local: false,
        };
        assert!(
            validate_unified_push_endpoint("https://ntfy.selfhost.example/abc", &allowlisted)
                .is_ok()
        );
        assert!(validate_unified_push_endpoint("https://other.example/abc", &allowlisted).is_err());

        let local_dev = UnifiedPushPolicy {
            allowed_origins: Vec::new(),
            allow_insecure_local: true,
        };
        assert!(validate_unified_push_endpoint("http://127.0.0.1:8090/topic", &local_dev).is_ok());
        assert!(
            validate_unified_push_endpoint("http://ntfy.example.com/topic", &local_dev).is_err()
        );
    }

    #[test]
    fn ssrf_guarded_resolver_filters_blocked_and_special_ips() {
        let strict = SsrfGuardedResolver {
            allow_insecure_local: false,
        };
        let local_dev = SsrfGuardedResolver {
            allow_insecure_local: true,
        };

        for ip_str in [
            "127.0.0.1:443",
            "10.0.0.1:443",
            "169.254.169.254:80",
            "[::1]:443",
            "[64:ff9b::127.0.0.1]:443",
            "[2001::1]:443",
            "[2002:7f00:1::]:443",
            "[100::1]:443",
            "[2001:db8::1]:443",
        ] {
            let addr: SocketAddr = ip_str.parse().unwrap();
            assert!(
                strict.validate_addrs(vec![addr]).is_err(),
                "expected strict resolver to reject {ip_str}"
            );
        }

        let loopback: SocketAddr = "127.0.0.1:8080".parse().unwrap();
        assert!(local_dev.validate_addrs(vec![loopback]).is_ok());

        let public_ip: SocketAddr = "93.184.216.34:443".parse().unwrap();
        assert!(strict.validate_addrs(vec![public_ip]).is_ok());
        assert!(strict.validate_addrs(vec![public_ip, loopback]).is_err());
    }
}
