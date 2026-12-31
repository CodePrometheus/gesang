//! UniFFI client exports for dynamic `1..N` multi-host nodes, sessions, decisions, and hub SSE.

use std::sync::{Arc, Mutex as StdMutex};

use gesang_api::{
    DecisionCardView as ApiDecisionCardView, DecisionKind, DecisionOption, DecisionOptionStyle,
    DecisionSettlement, DecisionStatus, HubSseEvent, HubSseEventKind, NodeCommandAccepted, NodeOs,
    NodeRecord, NodeStatus, RemoteSessionMessageView as ApiRemoteSessionMessageView,
    RemoteSessionStatus, RemoteSessionView as ApiRemoteSessionView, ResolveDecisionRequest,
    SendRemoteMessageRequest, SessionAdapter, SpawnRemoteSessionRequest,
};
use reqwest::{Method, Response, StatusCode, header};
use tokio::sync::{Mutex, watch};

use crate::{
    Client, ClientError,
    transport::{check_response, checked_id, decode_response},
    unix_milliseconds,
};

const MAX_SSE_LINE_BYTES: usize = 1024 * 1024;
const MAX_SSE_DATA_BYTES: usize = 4 * 1024 * 1024;

/// Operating system reported by an enrolled host node.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum NodeOsView {
    /// Apple macOS host.
    Macos,
    /// Linux host.
    Linux,
}

impl From<NodeOs> for NodeOsView {
    fn from(value: NodeOs) -> Self {
        match value {
            NodeOs::Macos => Self::Macos,
            NodeOs::Linux => Self::Linux,
        }
    }
}

/// Live connectivity status of a registered host node.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum NodeStatusView {
    /// The node maintains a live outbound WebSocket tunnel.
    Online,
    /// No active WebSocket tunnel is attached for this node.
    Offline,
}

impl From<NodeStatus> for NodeStatusView {
    fn from(value: NodeStatus) -> Self {
        match value {
            NodeStatus::Online => Self::Online,
            NodeStatus::Offline => Self::Offline,
        }
    }
}

/// Public snapshot of an enrolled dynamic host node.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NodeView {
    /// Stable node identifier (UUID string).
    pub node_id: String,
    /// Platform owner identifier (UUID string).
    pub owner_id: String,
    /// Human-readable host name.
    pub name: String,
    /// Reported host OS.
    pub os: NodeOsView,
    /// Live connectivity status.
    pub status: NodeStatusView,
    /// Grouping labels assigned to the node.
    pub tags: Vec<String>,
    /// Capabilities advertised by the node connector.
    pub capabilities: Vec<String>,
    /// Connector software version string.
    pub version: String,
    /// Most recent heartbeat timestamp in Unix milliseconds.
    pub last_seen_at_ms: Option<i64>,
    /// Creation timestamp in Unix milliseconds.
    pub created_at_ms: i64,
    /// Number of active non-terminal sessions on this node.
    pub active_session_count: u64,
}

impl From<NodeRecord> for NodeView {
    fn from(value: NodeRecord) -> Self {
        Self {
            node_id: value.node_id.to_string(),
            owner_id: value.owner_id.to_string(),
            name: value.name,
            os: value.os.into(),
            status: value.status.into(),
            tags: value.tags,
            capabilities: value.capabilities,
            version: value.version,
            last_seen_at_ms: value.last_seen_at.map(unix_milliseconds),
            created_at_ms: unix_milliseconds(value.created_at),
            active_session_count: value.active_session_count,
        }
    }
}

/// Vendor-neutral adapter capability managing a remote agent session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum SessionAdapterView {
    /// Chat or workspace-level agent session.
    WorkspaceChat,
    /// Interactive terminal multiplexer agent session.
    TerminalSession,
    /// Standalone CLI or lifecycle-hook agent session.
    CliAgent,
    /// Remote cloud sandbox execution backend session.
    CloudSandbox,
}

impl From<SessionAdapter> for SessionAdapterView {
    fn from(value: SessionAdapter) -> Self {
        match value {
            SessionAdapter::WorkspaceChat => Self::WorkspaceChat,
            SessionAdapter::TerminalSession => Self::TerminalSession,
            SessionAdapter::CliAgent => Self::CliAgent,
            SessionAdapter::CloudSandbox => Self::CloudSandbox,
        }
    }
}

impl From<SessionAdapterView> for SessionAdapter {
    fn from(value: SessionAdapterView) -> Self {
        match value {
            SessionAdapterView::WorkspaceChat => Self::WorkspaceChat,
            SessionAdapterView::TerminalSession => Self::TerminalSession,
            SessionAdapterView::CliAgent => Self::CliAgent,
            SessionAdapterView::CloudSandbox => Self::CloudSandbox,
        }
    }
}

/// Execution lifecycle status reported for a remote session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum RemoteSessionStatusView {
    /// Session is actively running.
    Working,
    /// Session is blocked awaiting a decision card.
    NeedsDecision,
    /// Session is idle and ready for input.
    Idle,
    /// Session finished successfully.
    Done,
    /// Session terminated with an error.
    Failed,
}

impl RemoteSessionStatusView {
    fn as_str(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::NeedsDecision => "needs_decision",
            Self::Idle => "idle",
            Self::Done => "done",
            Self::Failed => "failed",
        }
    }
}

impl From<RemoteSessionStatus> for RemoteSessionStatusView {
    fn from(value: RemoteSessionStatus) -> Self {
        match value {
            RemoteSessionStatus::Working => Self::Working,
            RemoteSessionStatus::NeedsDecision => Self::NeedsDecision,
            RemoteSessionStatus::Idle => Self::Idle,
            RemoteSessionStatus::Done => Self::Done,
            RemoteSessionStatus::Failed => Self::Failed,
        }
    }
}

/// Presentation snapshot of one remote session across connected nodes.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct RemoteSessionView {
    /// Opaque node-scoped session identifier.
    pub session_id: String,
    /// Owning node identifier (UUID string).
    pub node_id: String,
    /// Display name of the owning node.
    pub node_name: String,
    /// Adapter managing the session.
    pub adapter: SessionAdapterView,
    /// Optional agent runtime identifier (e.g. `"claude"`, `"codex"`, `"gemini"`, `"orca"`).
    pub runtime: Option<String>,
    /// Human-readable session title.
    pub title: String,
    /// Workspace or repository label.
    pub workspace: String,
    /// Active git branch, if reported.
    pub branch: Option<String>,
    /// Current lifecycle status.
    pub status: RemoteSessionStatusView,
    /// Short preview of the latest message or activity.
    pub last_message_preview: Option<String>,
    /// Number of currently pending decision cards for this session.
    pub pending_decision_count: u64,
    /// Last update timestamp in Unix milliseconds.
    pub updated_at_ms: i64,
}

impl From<ApiRemoteSessionView> for RemoteSessionView {
    fn from(value: ApiRemoteSessionView) -> Self {
        Self {
            session_id: value.session_id,
            node_id: value.node_id.to_string(),
            node_name: value.node_name,
            adapter: value.adapter.into(),
            runtime: value.runtime,
            title: value.title,
            workspace: value.workspace,
            branch: value.branch,
            status: value.status.into(),
            last_message_preview: value.last_message_preview,
            pending_decision_count: value.pending_decision_count,
            updated_at_ms: unix_milliseconds(value.updated_at),
        }
    }
}

/// Single transcript message entry fetched from a remote session.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct RemoteSessionMessageView {
    /// Stable message identifier within the session.
    pub id: String,
    /// Speaker role (for example `user`, `assistant`, `tool`, `system`).
    pub role: String,
    /// Plaintext or markdown content.
    pub text: String,
    /// Optional timestamp in Unix milliseconds.
    pub created_at_ms: Option<i64>,
}

impl From<ApiRemoteSessionMessageView> for RemoteSessionMessageView {
    fn from(value: ApiRemoteSessionMessageView) -> Self {
        Self {
            id: value.id,
            role: value.role,
            text: value.text,
            created_at_ms: value.created_at.map(unix_milliseconds),
        }
    }
}

/// Acknowledgement returned when a remote node command is accepted (`202`).
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NodeCommandAcceptedView {
    /// Durable hub command identifier (UUID string).
    pub command_id: String,
    /// Caller-supplied idempotency identifier (UUID string).
    pub request_id: String,
    /// Target node identifier (UUID string).
    pub node_id: String,
    /// Target session identifier, when applicable.
    pub session_id: Option<String>,
    /// Current command status (`pending`, `dispatched`, `completed`, `failed`).
    pub status: String,
}

impl From<NodeCommandAccepted> for NodeCommandAcceptedView {
    fn from(value: NodeCommandAccepted) -> Self {
        Self {
            command_id: value.command_id.to_string(),
            request_id: value.request_id.to_string(),
            node_id: value.node_id.to_string(),
            session_id: value.session_id,
            status: value.status,
        }
    }
}

/// Kind of unified decision card presented to the owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum DecisionKindView {
    /// Tool execution permission prompt.
    ToolPermission,
    /// Structured multiple-choice question.
    Choice,
    /// Open-ended text prompt.
    Freeform,
    /// Human-only approval gate settled directly by the Hub.
    ApprovalFreeze,
}

impl From<DecisionKind> for DecisionKindView {
    fn from(value: DecisionKind) -> Self {
        match value {
            DecisionKind::ToolPermission => Self::ToolPermission,
            DecisionKind::Choice => Self::Choice,
            DecisionKind::Freeform => Self::Freeform,
            DecisionKind::ApprovalFreeze => Self::ApprovalFreeze,
        }
    }
}

/// Lifecycle state of a unified decision card.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum DecisionStatusView {
    /// Awaiting a decision.
    Pending,
    /// Resolved authoritatively.
    Resolved,
    /// Expired before a decision arrived.
    Expired,
    /// Superseded by another actor.
    Superseded,
    /// Canceled before resolution.
    Canceled,
}

impl DecisionStatusView {
    fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Resolved => "resolved",
            Self::Expired => "expired",
            Self::Superseded => "superseded",
            Self::Canceled => "canceled",
        }
    }
}

impl From<DecisionStatus> for DecisionStatusView {
    fn from(value: DecisionStatus) -> Self {
        match value {
            DecisionStatus::Pending => Self::Pending,
            DecisionStatus::Resolved => Self::Resolved,
            DecisionStatus::Expired => Self::Expired,
            DecisionStatus::Superseded => Self::Superseded,
            DecisionStatus::Canceled => Self::Canceled,
        }
    }
}

/// Visual emphasis hint for a decision option button.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum DecisionOptionStyleView {
    /// Default affirmative action.
    Primary,
    /// Neutral alternative action.
    Secondary,
    /// Denial or destructive action.
    Destructive,
}

impl From<DecisionOptionStyle> for DecisionOptionStyleView {
    fn from(value: DecisionOptionStyle) -> Self {
        match value {
            DecisionOptionStyle::Primary => Self::Primary,
            DecisionOptionStyle::Secondary => Self::Secondary,
            DecisionOptionStyle::Destructive => Self::Destructive,
        }
    }
}

/// Single selectable option inside a [`DecisionCardView`].
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct DecisionOptionView {
    /// Stable option identifier returned during resolution.
    pub id: String,
    /// Human-readable button label.
    pub label: String,
    /// Visual emphasis hint.
    pub style: DecisionOptionStyleView,
}

impl From<DecisionOption> for DecisionOptionView {
    fn from(value: DecisionOption) -> Self {
        Self {
            id: value.id,
            label: value.label,
            style: value.style.into(),
        }
    }
}

/// Authoritative settlement outcome recorded when a decision leaves `pending`.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct DecisionSettlementView {
    /// Authoritative winner (`mobile`, `owner`, `terminal`, `timeout`, or `canceled`).
    pub winner: String,
    /// Selected option identifier, if any.
    pub option_id: Option<String>,
    /// Free-text response supplied by the winning actor, if any.
    pub free_text: Option<String>,
    /// Explicit approval boolean, if applicable.
    pub approved: Option<bool>,
    /// Optional human-readable reason.
    pub reason: Option<String>,
}

impl From<DecisionSettlement> for DecisionSettlementView {
    fn from(value: DecisionSettlement) -> Self {
        Self {
            winner: value.winner,
            option_id: value.option_id,
            free_text: value.free_text,
            approved: value.approved,
            reason: value.reason,
        }
    }
}

/// Unified decision card presented in the mobile inbox.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct DecisionCardView {
    /// Stable hub-assigned decision identifier (UUID string).
    pub decision_id: String,
    /// Platform owner identifier (UUID string).
    pub owner_id: String,
    /// Owning node identifier (UUID string).
    pub node_id: String,
    /// Display name of the owning node.
    pub node_name: String,
    /// Node-scoped session identifier.
    pub session_id: String,
    /// Decision card kind.
    pub kind: DecisionKindView,
    /// Lifecycle status.
    pub status: DecisionStatusView,
    /// Short card title.
    pub title: String,
    /// Concise summary of what requires approval.
    pub summary: String,
    /// Compact JSON representation of the structured `detail` object.
    pub detail_json: String,
    /// Extracted command preview when present in `detail.command` or `detail.toolInput.command`.
    pub command_preview: Option<String>,
    /// Selectable options for the owner.
    pub options: Vec<DecisionOptionView>,
    /// Optional recommended option identifier.
    pub recommended_option_id: Option<String>,
    /// Whether free-text replies are accepted.
    pub allow_free_text: bool,
    /// Optional expiration timestamp in Unix milliseconds.
    pub expires_at_ms: Option<i64>,
    /// Creation timestamp in Unix milliseconds.
    pub created_at_ms: i64,
    /// Optional resolution timestamp in Unix milliseconds.
    pub resolved_at_ms: Option<i64>,
    /// Recorded settlement payload, if settled.
    pub resolution: Option<DecisionSettlementView>,
}

impl From<ApiDecisionCardView> for DecisionCardView {
    fn from(value: ApiDecisionCardView) -> Self {
        let command_preview = value
            .detail
            .get("command")
            .and_then(serde_json::Value::as_str)
            .or_else(|| {
                value
                    .detail
                    .get("toolInput")
                    .and_then(|ti| ti.get("command"))
                    .and_then(serde_json::Value::as_str)
            })
            .map(ToOwned::to_owned);
        let detail_json = serde_json::to_string(&value.detail).unwrap_or_else(|_| "{}".to_owned());
        Self {
            decision_id: value.decision_id.to_string(),
            owner_id: value.owner_id.to_string(),
            node_id: value.node_id.to_string(),
            node_name: value.node_name,
            session_id: value.session_id,
            kind: value.kind.into(),
            status: value.status.into(),
            title: value.title,
            summary: value.summary,
            detail_json,
            command_preview,
            options: value.options.into_iter().map(Into::into).collect(),
            recommended_option_id: value.recommended_option_id,
            allow_free_text: value.allow_free_text,
            expires_at_ms: value.expires_at.map(unix_milliseconds),
            created_at_ms: unix_milliseconds(value.created_at),
            resolved_at_ms: value.resolved_at.map(unix_milliseconds),
            resolution: value.resolution.map(Into::into),
        }
    }
}

/// Outcome returned by `POST /v1/decisions/{decision_id}/resolve`.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
#[allow(clippy::large_enum_variant)] // UniFFI record payloads cannot be boxed directly in enum variants.
pub enum DecisionResolveOutcome {
    /// Decision is already settled (HTTP `200 OK`), such as `approval_freeze` or replay.
    Settled {
        /// Settled decision card snapshot.
        card: DecisionCardView,
    },
    /// Resolution command was accepted and dispatched (HTTP `202 Accepted`).
    Dispatched {
        /// Command acceptance receipt.
        command: NodeCommandAcceptedView,
    },
}

/// Event classification emitted on `/v1/hub/events`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum HubEventKindView {
    /// Node connectivity, metadata, or revocation update.
    NodeUpdated,
    /// Remote session snapshot update.
    SessionUpdated,
    /// New pending decision card created.
    DecisionCreated,
    /// Decision card status or settlement changed.
    DecisionUpdated,
    /// Remote command status changed.
    CommandUpdated,
    /// Dynamic MCP catalog changed on the Hub.
    McpCatalogUpdated,
    /// Server-driven UI bootstrap configuration changed.
    UiConfigUpdated,
    /// New hot-swapped Web Console bundle is live on the Hub.
    UiReloadAvailable,
    /// Cursor gap or server restart; client must re-fetch REST snapshots.
    Reset,
}

impl From<HubSseEventKind> for HubEventKindView {
    fn from(value: HubSseEventKind) -> Self {
        match value {
            HubSseEventKind::NodeUpdated => Self::NodeUpdated,
            HubSseEventKind::SessionUpdated => Self::SessionUpdated,
            HubSseEventKind::DecisionCreated => Self::DecisionCreated,
            HubSseEventKind::DecisionUpdated => Self::DecisionUpdated,
            HubSseEventKind::CommandUpdated => Self::CommandUpdated,
            HubSseEventKind::McpCatalogUpdated => Self::McpCatalogUpdated,
            HubSseEventKind::UiConfigUpdated => Self::UiConfigUpdated,
            HubSseEventKind::UiReloadAvailable => Self::UiReloadAvailable,
            HubSseEventKind::Reset => Self::Reset,
        }
    }
}

/// Generic authenticated Hub JSON response used by server-driven UI actions and bootstrap.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct HubJsonResponse {
    /// HTTP status code (`200`, `304`, `428`, etc.).
    pub status_code: u16,
    /// Optional `ETag` response header.
    pub etag: Option<String>,
    /// Raw JSON response body (empty string on `304 Not Modified`).
    pub body_json: String,
}

/// Result summary returned by [`Client::download_release_artifact_incremental`].
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct IncrementalDownloadReport {
    /// True when reconstructed from a Zstd `ref_prefix` binary delta patch.
    pub used_delta: bool,
    /// Actual bytes downloaded over the network.
    pub bytes_downloaded: u64,
    /// Final verified artifact size on disk in bytes.
    pub final_bytes: u64,
}

/// Single event frame received from `/v1/hub/events`.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct HubEventView {
    /// Opaque `<bootId>:<seq>` cursor, absent on `Reset`.
    pub id: Option<String>,
    /// Event kind.
    pub kind: HubEventKindView,
    /// Associated node identifier (UUID string), if applicable.
    pub node_id: Option<String>,
    /// Raw JSON data payload for this event.
    pub data_json: String,
}

#[derive(Debug)]
struct HubEventStreamState {
    response: Option<Response>,
    pending: Vec<u8>,
    event_name: Option<String>,
    event_id: Option<String>,
    data: Vec<u8>,
    finished: bool,
}

/// Streaming SSE observer backed by `/v1/hub/events` with `Last-Event-ID` tracking.
#[derive(uniffi::Object)]
pub struct HubObservation {
    inner: Mutex<HubEventStreamState>,
    last_event_id: StdMutex<Option<String>>,
    cancel: watch::Sender<bool>,
}

impl std::fmt::Debug for HubObservation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HubObservation").finish_non_exhaustive()
    }
}

/// Compact Quick Idea view exposed to native mobile clients.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct QuickIdeaView {
    /// Idea identifier.
    pub idea_id: String,
    /// Original one-line idea or bug text.
    pub raw_text: String,
    /// Human-readable status string (`inbox`, `triaging`, `queued_small`, `dispatched`, `done`, `archived`).
    pub status: String,
    /// Optional target repository hint.
    pub repo_hint: Option<String>,
    /// Optional classified category.
    pub category: Option<String>,
    /// Optional classified size bucket (`small` or `large`).
    pub size_bucket: Option<String>,
    /// Optional human-readable verification proof summary.
    pub proof_summary: Option<String>,
}

impl From<gesang_api::QuickIdeaRecord> for QuickIdeaView {
    fn from(value: gesang_api::QuickIdeaRecord) -> Self {
        Self {
            idea_id: value.idea_id.to_string(),
            raw_text: value.raw_text,
            status: value.status.as_str().to_owned(),
            repo_hint: value.repo_hint,
            category: value.category.map(|c| c.as_str().to_owned()),
            size_bucket: value.size_bucket.map(|s| s.as_str().to_owned()),
            proof_summary: value.proof_summary,
        }
    }
}

/// Result of a standalone native password sign-in (`POST /v1/auth/password`).
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct PasswordLoginSession {
    /// Owner identifier bound to the session.
    pub owner_id: String,
    /// Issued bearer token for native clients.
    pub access_token: String,
}

/// One-time challenge returned by the hub for Android Keystore P-256 signing.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct AndroidBiometricChallenge {
    /// Challenge identifier to pass back to verification.
    pub challenge_id: String,
    /// Base64-encoded random 32-byte challenge nonce.
    pub challenge_b64: String,
}

/// Verification result for an Android Keystore P-256 challenge signature.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct AndroidBiometricVerifyOutcome {
    /// Owner identifier bound to the session when `purpose == "login"`.
    pub owner_id: Option<String>,
    /// Fresh bearer token when `purpose == "login"`.
    pub access_token: Option<String>,
    /// Single-use high-risk step-up receipt when `purpose == "reauth"`.
    pub step_up_receipt: Option<String>,
    /// Bound high-risk action scope echoed by the hub.
    pub action_scope: Option<String>,
}

/// Signs in natively with the standalone Argon2id master password and receives a device bearer token.
#[uniffi::export(async_runtime = "tokio")]
pub async fn login_with_password(
    endpoint: String,
    password: String,
    device_name: String,
) -> Result<PasswordLoginSession, ClientError> {
    let base = endpoint.trim().trim_end_matches('/');
    let url = format!("{base}/v1/auth/password");
    let client = reqwest::Client::new();
    let response = client
        .post(&url)
        .json(&serde_json::json!({
            "password": password,
            "issueBearer": true,
            "deviceName": device_name,
        }))
        .send()
        .await
        .map_err(|_| ClientError::ConnectionUnavailable)?;
    let response = check_response(response).await?;
    let val: serde_json::Value = response
        .json()
        .await
        .map_err(|_| ClientError::InvalidResponse)?;
    Ok(PasswordLoginSession {
        owner_id: val
            .get("ownerId")
            .and_then(|v| v.as_str())
            .ok_or(ClientError::InvalidResponse)?
            .to_owned(),
        access_token: val
            .get("accessToken")
            .and_then(|v| v.as_str())
            .ok_or(ClientError::InvalidResponse)?
            .to_owned(),
    })
}

/// Requests an unauthenticated Android Keystore P-256 login challenge before creating a `Client`.
#[uniffi::export(async_runtime = "tokio")]
pub async fn request_android_login_challenge(
    endpoint: String,
    key_id: String,
) -> Result<AndroidBiometricChallenge, ClientError> {
    let base = endpoint.trim().trim_end_matches('/');
    let url = format!("{base}/v1/auth/android-keys/challenge");
    let client = reqwest::Client::new();
    let response = client
        .post(&url)
        .json(&serde_json::json!({
            "keyId": key_id,
            "purpose": "login",
        }))
        .send()
        .await
        .map_err(|_| ClientError::ConnectionUnavailable)?;
    let response = check_response(response).await?;
    let val: serde_json::Value = response
        .json()
        .await
        .map_err(|_| ClientError::InvalidResponse)?;
    Ok(AndroidBiometricChallenge {
        challenge_id: val
            .get("challengeId")
            .and_then(|v| v.as_str())
            .ok_or(ClientError::InvalidResponse)?
            .to_owned(),
        challenge_b64: val
            .get("challengeB64")
            .and_then(|v| v.as_str())
            .ok_or(ClientError::InvalidResponse)?
            .to_owned(),
    })
}

/// Verifies an Android Keystore ECDSA P-256 signature for biometric login or high-risk step-up.
#[uniffi::export(async_runtime = "tokio")]
pub async fn verify_android_biometric_challenge(
    endpoint: String,
    challenge_id: String,
    key_id: String,
    purpose: String,
    signature_der_b64: String,
) -> Result<AndroidBiometricVerifyOutcome, ClientError> {
    let base = endpoint.trim().trim_end_matches('/');
    let url = format!("{base}/v1/auth/android-keys/verify");
    let client = reqwest::Client::new();
    let response = client
        .post(&url)
        .json(&serde_json::json!({
            "challengeId": challenge_id,
            "keyId": key_id,
            "purpose": purpose,
            "signatureDerB64": signature_der_b64,
        }))
        .send()
        .await
        .map_err(|_| ClientError::ConnectionUnavailable)?;
    let response = check_response(response).await?;
    let val: serde_json::Value = response
        .json()
        .await
        .map_err(|_| ClientError::InvalidResponse)?;
    Ok(AndroidBiometricVerifyOutcome {
        owner_id: val
            .get("ownerId")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned),
        access_token: val
            .get("accessToken")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned),
        step_up_receipt: val
            .get("stepUpReceipt")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned),
        action_scope: val
            .get("actionScope")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned),
    })
}

/// Version metadata and OTA update discovery payload exposed to native clients.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct HubVersionView {
    /// Running hub server crate version.
    pub server_version: String,
    /// Wire protocol version supported by the hub.
    pub protocol_version: u32,
    /// Deterministic Web Console build identifier.
    pub ui_build_id: String,
    /// Latest node connector version advertised by the hub, if present.
    pub latest_node_version: Option<String>,
    /// Latest Android APK `versionCode` advertised by the hub, if present.
    pub android_latest_version_code: Option<u32>,
    /// Latest Android APK `versionName` advertised by the hub, if present.
    pub android_latest_version_name: Option<String>,
    /// Expected lowercase hex SHA-256 digest of the Android APK artifact.
    pub android_apk_sha256: Option<String>,
    /// Hub-relative download path for the Android APK artifact.
    pub android_apk_download_path: Option<String>,
    /// Optional human-readable release notes summary.
    pub release_notes: Option<String>,
}

impl From<gesang_api::HubVersionResponse> for HubVersionView {
    fn from(value: gesang_api::HubVersionResponse) -> Self {
        Self {
            server_version: value.server_version,
            protocol_version: value.protocol_version,
            ui_build_id: value.ui_build_id,
            latest_node_version: value.latest_node_version,
            android_latest_version_code: value.android_latest_version_code,
            android_latest_version_name: value.android_latest_version_name,
            android_apk_sha256: value.android_apk_sha256,
            android_apk_download_path: value.android_apk_download_path,
            release_notes: value.release_notes,
        }
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl Client {
    /// Registers an Android hardware Keystore ECDSA P-256 SPKI public key for the active owner.
    pub async fn register_android_biometric_key(
        &self,
        device_name: String,
        public_key_spki_b64: String,
    ) -> Result<String, ClientError> {
        let response = self
            .request(
                Method::POST,
                self.url(&["v1", "auth", "android-keys", "register"])?,
            )
            .json(&serde_json::json!({
                "deviceName": device_name,
                "publicKeySpkiB64": public_key_spki_b64,
            }))
            .send()
            .await
            .map_err(|_| ClientError::ConnectionUnavailable)?;
        let response = check_response(response).await?;
        let val: serde_json::Value = response
            .json()
            .await
            .map_err(|_| ClientError::InvalidResponse)?;
        val.get("keyId")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned)
            .ok_or(ClientError::InvalidResponse)
    }

    /// Requests a one-time challenge for Android Keystore P-256 biometric login or step-up.
    pub async fn request_android_biometric_challenge(
        &self,
        key_id: String,
        purpose: String,
        action_scope: Option<String>,
    ) -> Result<AndroidBiometricChallenge, ClientError> {
        let response = self
            .request(
                Method::POST,
                self.url(&["v1", "auth", "android-keys", "challenge"])?,
            )
            .json(&serde_json::json!({
                "keyId": key_id,
                "purpose": purpose,
                "actionScope": action_scope,
            }))
            .send()
            .await
            .map_err(|_| ClientError::ConnectionUnavailable)?;
        let response = check_response(response).await?;
        let val: serde_json::Value = response
            .json()
            .await
            .map_err(|_| ClientError::InvalidResponse)?;
        Ok(AndroidBiometricChallenge {
            challenge_id: val
                .get("challengeId")
                .and_then(|v| v.as_str())
                .ok_or(ClientError::InvalidResponse)?
                .to_owned(),
            challenge_b64: val
                .get("challengeB64")
                .and_then(|v| v.as_str())
                .ok_or(ClientError::InvalidResponse)?
                .to_owned(),
        })
    }

    /// Queries `GET /v1/version` for server, Web Console, node, and Android OTA metadata.
    pub async fn check_hub_version(&self) -> Result<HubVersionView, ClientError> {
        let ver: gesang_api::HubVersionResponse = self.get(&["v1", "version"]).await?;
        Ok(ver.into())
    }

    /// Downloads a hosted release artifact, verifies lowercase hex SHA-256 in constant time,
    /// and writes the verified bytes to `dest_path`.
    pub async fn download_release_artifact(
        &self,
        artifact_name: String,
        expected_sha256: String,
        dest_path: String,
    ) -> Result<(), ClientError> {
        let _ = self
            .download_release_artifact_incremental(artifact_name, expected_sha256, None, dest_path)
            .await?;
        Ok(())
    }

    /// Downloads a release artifact using Zstd `ref_prefix` binary delta when `base_apk_path` is
    /// provided and the Hub returns a patch, falling back cleanly to a resumable full download.
    pub async fn download_release_artifact_incremental(
        &self,
        artifact_name: String,
        expected_sha256: String,
        base_file_path: Option<String>,
        dest_path: String,
    ) -> Result<IncrementalDownloadReport, ClientError> {
        use sha2::{Digest as _, Sha256};
        use std::fmt::Write as _;
        use std::io::Read as _;

        if artifact_name.is_empty()
            || artifact_name.contains("..")
            || !artifact_name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
        {
            return Err(ClientError::InvalidResponse);
        }

        let hex_digest = |data: &[u8]| -> String {
            let d = Sha256::digest(data);
            let mut out = String::with_capacity(64);
            for b in d {
                let _ = write!(out, "{b:02x}");
            }
            out
        };
        let ct_eq = |a_str: &str, b_str: &str| -> bool {
            let a = a_str.as_bytes();
            let b = b_str.as_bytes();
            let mut diff = u8::from(a.len() != b.len());
            for (x, y) in a.iter().zip(b.iter()) {
                diff |= x ^ y;
            }
            diff == 0
        };
        let expected_norm = expected_sha256.trim().to_ascii_lowercase();

        // Attempt Zstd delta patch when a readable base file is supplied.
        if let Some(base_path) = base_file_path
            && let Ok(old_bytes) = std::fs::read(&base_path)
        {
            let base_sha = hex_digest(&old_bytes);
            if ct_eq(&base_sha, &expected_norm) {
                std::fs::write(&dest_path, &old_bytes).map_err(|_| ClientError::InvalidInput {
                    field: "destPath".to_owned(),
                })?;
                return Ok(IncrementalDownloadReport {
                    used_delta: true,
                    bytes_downloaded: 0,
                    final_bytes: old_bytes.len() as u64,
                });
            }
            let mut delta_url = self.url(&["v1", "releases", "delta", &artifact_name])?;
            delta_url
                .query_pairs_mut()
                .append_pair("base_sha256", &base_sha);
            if let Ok(resp) = self.request(Method::GET, delta_url).send().await
                && resp.status() == reqwest::StatusCode::OK
                && let Ok(patch_bytes) = resp.bytes().await
                && !patch_bytes.is_empty()
                && let Ok(mut decoder) = zstd::stream::read::Decoder::with_ref_prefix(
                    std::io::BufReader::new(patch_bytes.as_ref()),
                    &old_bytes,
                )
            {
                let _ = decoder.window_log_max(27);
                let mut reconstructed = Vec::new();
                if decoder.read_to_end(&mut reconstructed).is_ok() {
                    let actual_hex = hex_digest(&reconstructed);
                    if ct_eq(&actual_hex, &expected_norm) {
                        std::fs::write(&dest_path, &reconstructed).map_err(|_| {
                            ClientError::InvalidInput {
                                field: "destPath".to_owned(),
                            }
                        })?;
                        return Ok(IncrementalDownloadReport {
                            used_delta: true,
                            bytes_downloaded: patch_bytes.len() as u64,
                            final_bytes: reconstructed.len() as u64,
                        });
                    }
                }
            }
        }

        // Fallback: full download with SHA-256 verification.
        let response = self
            .request(
                Method::GET,
                self.url(&["v1", "releases", "download", &artifact_name])?,
            )
            .send()
            .await
            .map_err(|_| ClientError::ConnectionUnavailable)?;
        let response = check_response(response).await?;
        let bytes = response
            .bytes()
            .await
            .map_err(|_| ClientError::InvalidResponse)?;
        let actual_hex = hex_digest(&bytes);
        if !ct_eq(&actual_hex, &expected_norm) {
            return Err(ClientError::InvalidResponse);
        }
        std::fs::write(&dest_path, &bytes).map_err(|_| ClientError::InvalidInput {
            field: "destPath".to_owned(),
        })?;
        Ok(IncrementalDownloadReport {
            used_delta: false,
            bytes_downloaded: bytes.len() as u64,
            final_bytes: bytes.len() as u64,
        })
    }

    /// Calls a same-origin Hub JSON endpoint (`/v1/...`) with strict path validation.
    pub async fn call_hub_json(
        &self,
        method: String,
        path: String,
        body_json: Option<String>,
        step_up_receipt: Option<String>,
    ) -> Result<HubJsonResponse, ClientError> {
        let trimmed = path.trim();
        if !trimmed.starts_with("/v1/")
            || trimmed.contains("..")
            || trimmed.contains("://")
            || trimmed.contains('\\')
        {
            return Err(ClientError::InvalidInput {
                field: "path".to_owned(),
            });
        }
        let parsed_method = match method.trim().to_ascii_uppercase().as_str() {
            "GET" => Method::GET,
            "POST" => Method::POST,
            "PUT" => Method::PUT,
            "PATCH" => Method::PATCH,
            "DELETE" => Method::DELETE,
            _ => {
                return Err(ClientError::InvalidInput {
                    field: "method".to_owned(),
                });
            }
        };
        let (path_only, query_opt) = match trimmed.split_once('?') {
            Some((p, q)) => (p, Some(q)),
            None => (trimmed, None),
        };
        let segments: Vec<&str> = path_only
            .trim_start_matches('/')
            .split('/')
            .filter(|s| !s.is_empty())
            .collect();
        let mut url = self.url(&segments)?;
        url.set_query(query_opt);
        let mut req = self.request(parsed_method, url);
        if let Some(receipt) = step_up_receipt.filter(|r| !r.trim().is_empty()) {
            req = req.header("X-Gesang-Step-Up", receipt);
        }
        if let Some(body) = body_json {
            req = req
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body);
        }
        let resp = req
            .send()
            .await
            .map_err(|_| ClientError::ConnectionUnavailable)?;
        let status_code = resp.status().as_u16();
        let etag = resp
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .map(ToOwned::to_owned);
        let body_json = resp.text().await.unwrap_or_default();
        Ok(HubJsonResponse {
            status_code,
            etag,
            body_json,
        })
    }

    /// Fetches `/v1/ui/bootstrap` with optional `If-None-Match` ETag revalidation.
    pub async fn fetch_ui_bootstrap(
        &self,
        if_none_match: Option<String>,
    ) -> Result<HubJsonResponse, ClientError> {
        let mut req = self.request(Method::GET, self.url(&["v1", "ui", "bootstrap"])?);
        if let Some(tag) = if_none_match.filter(|t| !t.trim().is_empty()) {
            req = req.header(reqwest::header::IF_NONE_MATCH, tag);
        }
        let resp = req
            .send()
            .await
            .map_err(|_| ClientError::ConnectionUnavailable)?;
        let status_code = resp.status().as_u16();
        let etag = resp
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .map(ToOwned::to_owned);
        let body_json = if status_code == 304 {
            String::new()
        } else {
            resp.text().await.unwrap_or_default()
        };
        Ok(HubJsonResponse {
            status_code,
            etag,
            body_json,
        })
    }

    /// Lists all enrolled non-revoked host nodes for the authenticated owner.
    pub async fn list_nodes(&self) -> Result<Vec<NodeView>, ClientError> {
        let nodes: Vec<NodeRecord> = self.get(&["v1", "nodes"]).await?;
        Ok(nodes.into_iter().map(Into::into).collect())
    }

    /// Immediately revokes a host node and disconnects any active WebSocket tunnel.
    pub async fn revoke_node(
        &self,
        node_id: String,
        step_up_receipt: Option<String>,
    ) -> Result<(), ClientError> {
        checked_id(&node_id, "nodeId")?;
        let mut req = self.request(Method::DELETE, self.url(&["v1", "nodes", &node_id])?);
        if let Some(receipt) = step_up_receipt.filter(|s| !s.is_empty()) {
            req = req.header("X-Gesang-Step-Up", receipt);
        }
        let response = req
            .send()
            .await
            .map_err(|_| ClientError::ConnectionUnavailable)?;
        let response = check_response(response).await?;
        if response.status() != StatusCode::NO_CONTENT {
            return Err(ClientError::InvalidResponse);
        }
        Ok(())
    }

    /// Submits a one-line Quick Idea straight to the hub for automatic node triage.
    pub async fn submit_quick_idea(
        &self,
        raw_text: String,
        repo_hint: Option<String>,
    ) -> Result<QuickIdeaView, ClientError> {
        let req = gesang_api::CreateQuickIdeaRequest {
            raw_text,
            repo_hint,
            preferred_node_id: None,
        };
        let record: gesang_api::QuickIdeaRecord =
            self.send_json(Method::POST, &["v1", "ideas"], &req).await?;
        Ok(record.into())
    }

    /// Lists Quick Ideas owned by the current authenticated owner.
    pub async fn list_quick_ideas(&self) -> Result<Vec<QuickIdeaView>, ClientError> {
        let records: Vec<gesang_api::QuickIdeaRecord> = self.get(&["v1", "ideas"]).await?;
        Ok(records.into_iter().map(Into::into).collect())
    }

    /// Lists remote sessions across all connected nodes with optional filters.
    pub async fn list_remote_sessions(
        &self,
        node_id: Option<String>,
        tag: Option<String>,
        status: Option<RemoteSessionStatusView>,
    ) -> Result<Vec<RemoteSessionView>, ClientError> {
        let mut url = self.url(&["v1", "nodes", "sessions"])?;
        {
            let mut pairs = url.query_pairs_mut();
            if let Some(ref raw) = node_id {
                checked_id(raw, "nodeId")?;
                pairs.append_pair("nodeId", raw);
            }
            if let Some(ref tag) = tag
                && !tag.trim().is_empty()
            {
                pairs.append_pair("tag", tag.trim());
            }
            if let Some(status) = status {
                pairs.append_pair("status", status.as_str());
            }
        }
        let response = self
            .request(Method::GET, url)
            .send()
            .await
            .map_err(|_| ClientError::ConnectionUnavailable)?;
        let sessions: Vec<ApiRemoteSessionView> = decode_response(response).await?;
        Ok(sessions.into_iter().map(Into::into).collect())
    }

    /// Fetches recent transcript entries for one remote session.
    pub async fn fetch_remote_messages(
        &self,
        node_id: String,
        session_id: String,
        limit: u64,
    ) -> Result<Vec<RemoteSessionMessageView>, ClientError> {
        checked_id(&node_id, "nodeId")?;
        if session_id.trim().is_empty() {
            return Err(ClientError::InvalidInput {
                field: "sessionId".into(),
            });
        }
        if limit == 0 {
            return Err(ClientError::InvalidInput {
                field: "limit".into(),
            });
        }
        let mut url = self.url(&["v1", "nodes", &node_id, "sessions", &session_id, "messages"])?;
        url.query_pairs_mut()
            .append_pair("limit", &limit.to_string());
        let response = self
            .request(Method::GET, url)
            .send()
            .await
            .map_err(|_| ClientError::ConnectionUnavailable)?;
        let messages: Vec<ApiRemoteSessionMessageView> = decode_response(response).await?;
        Ok(messages.into_iter().map(Into::into).collect())
    }

    /// Sends an idempotent message command to a remote session (`202 Accepted`).
    pub async fn send_remote_message(
        &self,
        node_id: String,
        session_id: String,
        request_id: String,
        text: String,
    ) -> Result<NodeCommandAcceptedView, ClientError> {
        checked_id(&node_id, "nodeId")?;
        if session_id.trim().is_empty() {
            return Err(ClientError::InvalidInput {
                field: "sessionId".into(),
            });
        }
        let request_uuid = checked_id(&request_id, "requestId")?;
        if text.trim().is_empty() {
            return Err(ClientError::InvalidInput {
                field: "text".into(),
            });
        }
        let body = SendRemoteMessageRequest {
            request_id: request_uuid,
            text,
        };
        let url = self.url(&["v1", "nodes", &node_id, "sessions", &session_id, "messages"])?;
        let response = self
            .request(Method::POST, url)
            .json(&body)
            .send()
            .await
            .map_err(|_| ClientError::ConnectionUnavailable)?;
        let response = check_response(response).await?;
        if response.status() != StatusCode::ACCEPTED && response.status() != StatusCode::OK {
            return Err(ClientError::InvalidResponse);
        }
        let accepted: NodeCommandAccepted = response
            .json()
            .await
            .map_err(|_| ClientError::InvalidResponse)?;
        Ok(accepted.into())
    }

    /// Spawns a new remote session on an enrolled node (`202 Accepted`).
    pub async fn spawn_remote_session(
        &self,
        node_id: String,
        request_id: String,
        adapter: SessionAdapterView,
        workspace: String,
        prompt: String,
        title: Option<String>,
    ) -> Result<NodeCommandAcceptedView, ClientError> {
        checked_id(&node_id, "nodeId")?;
        let request_uuid = checked_id(&request_id, "requestId")?;
        if workspace.trim().is_empty() {
            return Err(ClientError::InvalidInput {
                field: "workspace".into(),
            });
        }
        if prompt.trim().is_empty() {
            return Err(ClientError::InvalidInput {
                field: "prompt".into(),
            });
        }
        let body = SpawnRemoteSessionRequest {
            request_id: request_uuid,
            adapter: adapter.into(),
            runtime: None,
            workspace,
            prompt,
            title,
        };
        let url = self.url(&["v1", "nodes", &node_id, "sessions"])?;
        let response = self
            .request(Method::POST, url)
            .json(&body)
            .send()
            .await
            .map_err(|_| ClientError::ConnectionUnavailable)?;
        let response = check_response(response).await?;
        if response.status() != StatusCode::ACCEPTED && response.status() != StatusCode::OK {
            return Err(ClientError::InvalidResponse);
        }
        let accepted: NodeCommandAccepted = response
            .json()
            .await
            .map_err(|_| ClientError::InvalidResponse)?;
        Ok(accepted.into())
    }

    /// Lists unified decision cards across all nodes with optional filters.
    pub async fn list_decisions(
        &self,
        status: Option<DecisionStatusView>,
        node_id: Option<String>,
    ) -> Result<Vec<DecisionCardView>, ClientError> {
        let mut url = self.url(&["v1", "decisions"])?;
        {
            let mut pairs = url.query_pairs_mut();
            if let Some(status) = status {
                pairs.append_pair("status", status.as_str());
            }
            if let Some(ref raw) = node_id {
                checked_id(raw, "nodeId")?;
                pairs.append_pair("nodeId", raw);
            }
        }
        let response = self
            .request(Method::GET, url)
            .send()
            .await
            .map_err(|_| ClientError::ConnectionUnavailable)?;
        let cards: Vec<ApiDecisionCardView> = decode_response(response).await?;
        Ok(cards.into_iter().map(Into::into).collect())
    }

    /// Resolves a decision card, handling both `200 OK` (settled) and `202 Accepted` (dispatched).
    #[allow(clippy::too_many_arguments)]
    pub async fn resolve_decision(
        &self,
        decision_id: String,
        request_id: String,
        option_id: Option<String>,
        free_text: Option<String>,
        approved: Option<bool>,
        reason: Option<String>,
        step_up_receipt: Option<String>,
    ) -> Result<DecisionResolveOutcome, ClientError> {
        checked_id(&decision_id, "decisionId")?;
        let request_uuid = checked_id(&request_id, "requestId")?;
        let body = ResolveDecisionRequest {
            request_id: request_uuid,
            option_id,
            free_text,
            approved,
            reason,
        };
        let url = self.url(&["v1", "decisions", &decision_id, "resolve"])?;
        let mut req = self.request(Method::POST, url).json(&body);
        if let Some(receipt) = step_up_receipt.filter(|s| !s.is_empty()) {
            req = req.header("X-Gesang-Step-Up", receipt);
        }
        let response = req
            .send()
            .await
            .map_err(|_| ClientError::ConnectionUnavailable)?;
        let response = check_response(response).await?;
        match response.status() {
            StatusCode::OK => {
                let card: ApiDecisionCardView = response
                    .json()
                    .await
                    .map_err(|_| ClientError::InvalidResponse)?;
                Ok(DecisionResolveOutcome::Settled { card: card.into() })
            }
            StatusCode::ACCEPTED => {
                let command: NodeCommandAccepted = response
                    .json()
                    .await
                    .map_err(|_| ClientError::InvalidResponse)?;
                Ok(DecisionResolveOutcome::Dispatched {
                    command: command.into(),
                })
            }
            _ => Err(ClientError::InvalidResponse),
        }
    }

    /// Opens an SSE observer for `/v1/hub/events` with optional `Last-Event-ID` resumption.
    pub async fn observe_hub(
        self: &Arc<Self>,
        last_event_id: Option<String>,
    ) -> Result<Arc<HubObservation>, ClientError> {
        let mut request = self
            .request(Method::GET, self.url(&["v1", "hub", "events"])?)
            .header(header::ACCEPT, "text/event-stream");
        if let Some(ref cursor) = last_event_id
            && !cursor.trim().is_empty()
        {
            request = request.header("Last-Event-ID", cursor.trim());
        }
        let response = request
            .send()
            .await
            .map_err(|_| ClientError::ConnectionUnavailable)?;
        let response = check_response(response).await?;
        let content_type = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        if !content_type.starts_with("text/event-stream") {
            return Err(ClientError::InvalidResponse);
        }
        Ok(Arc::new(HubObservation {
            inner: Mutex::new(HubEventStreamState {
                response: Some(response),
                pending: Vec::new(),
                event_name: None,
                event_id: None,
                data: Vec::new(),
                finished: false,
            }),
            last_event_id: StdMutex::new(last_event_id),
            cancel: watch::channel(false).0,
        }))
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl HubObservation {
    /// Returns the most recent `<bootId>:<seq>` cursor, cleared on `Reset`.
    pub fn last_event_id(&self) -> Option<String> {
        self.last_event_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Reads the next hub event frame, returning `ClientError::ObservationClosed` on EOF/cancel.
    pub async fn next(&self) -> Result<HubEventView, ClientError> {
        let mut cancel = self.cancel.subscribe();
        let mut state = self.inner.lock().await;
        if *cancel.borrow() || state.finished {
            return Err(ClientError::ObservationClosed);
        }

        loop {
            if let Some(event) = drain_next_event(&mut state)? {
                let mut cursor = self
                    .last_event_id
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if event.kind == HubEventKindView::Reset {
                    *cursor = None;
                } else if let Some(ref id) = event.id {
                    *cursor = Some(id.clone());
                }
                return Ok(event);
            }

            let response = state
                .response
                .as_mut()
                .ok_or(ClientError::ObservationClosed)?;
            let chunk = tokio::select! {
                _ = cancel.changed() => {
                    state.finished = true;
                    state.response = None;
                    return Err(ClientError::ObservationClosed);
                }
                result = response.chunk() => result.map_err(|_| ClientError::ConnectionUnavailable)?,
            };
            match chunk {
                Some(bytes) => {
                    state.pending.extend_from_slice(&bytes);
                }
                None => {
                    state.finished = true;
                    state.response = None;
                    if let Some(event) = flush_event(&mut state)? {
                        return Ok(event);
                    }
                    return Err(ClientError::ObservationClosed);
                }
            }
        }
    }

    /// Cancels the stream promptly without waiting for another network frame.
    pub fn disconnect(&self) {
        let _ = self.cancel.send(true);
    }
}

fn drain_next_event(state: &mut HubEventStreamState) -> Result<Option<HubEventView>, ClientError> {
    while let Some(newline_pos) = state.pending.iter().position(|byte| *byte == b'\n') {
        let mut line = state.pending.drain(..=newline_pos).collect::<Vec<u8>>();
        if line.len() > MAX_SSE_LINE_BYTES {
            return Err(ClientError::InvalidResponse);
        }
        if line.last() == Some(&b'\n') {
            line.pop();
        }
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        if line.is_empty() {
            if let Some(event) = flush_event(state)? {
                return Ok(Some(event));
            }
            continue;
        }
        if line.first() == Some(&b':') {
            continue;
        }
        let line_str = std::str::from_utf8(&line).map_err(|_| ClientError::InvalidResponse)?;
        let (field, raw_value) = match line_str.split_once(':') {
            Some((k, v)) => (k, v.strip_prefix(' ').unwrap_or(v)),
            None => (line_str, ""),
        };
        match field {
            "event" => state.event_name = Some(raw_value.to_owned()),
            "id" => state.event_id = Some(raw_value.to_owned()),
            "data" => {
                if !state.data.is_empty() {
                    state.data.push(b'\n');
                }
                if state.data.len() + raw_value.len() > MAX_SSE_DATA_BYTES {
                    return Err(ClientError::InvalidResponse);
                }
                state.data.extend_from_slice(raw_value.as_bytes());
            }
            _ => {}
        }
    }
    Ok(None)
}

fn flush_event(state: &mut HubEventStreamState) -> Result<Option<HubEventView>, ClientError> {
    if state.data.is_empty() && state.event_name.is_none() {
        return Ok(None);
    }
    let event_name = state.event_name.take();
    let event_id = state.event_id.take();
    let data_bytes = std::mem::take(&mut state.data);
    let data_str = String::from_utf8(data_bytes).map_err(|_| ClientError::InvalidResponse)?;

    if event_name.as_deref() == Some("reset") {
        return Ok(Some(HubEventView {
            id: None,
            kind: HubEventKindView::Reset,
            node_id: None,
            data_json: data_str,
        }));
    }

    if let Ok(parsed) = serde_json::from_str::<HubSseEvent>(&data_str) {
        let data_json = serde_json::to_string(&parsed.data).unwrap_or_else(|_| "{}".to_owned());
        return Ok(Some(HubEventView {
            id: event_id.or(Some(parsed.id)),
            kind: parsed.kind.into(),
            node_id: parsed.node_id.map(|id| id.to_string()),
            data_json,
        }));
    }

    let kind = match event_name.as_deref() {
        Some("node.updated") => HubEventKindView::NodeUpdated,
        Some("session.updated") => HubEventKindView::SessionUpdated,
        Some("decision.created") => HubEventKindView::DecisionCreated,
        Some("decision.updated") => HubEventKindView::DecisionUpdated,
        Some("command.updated") => HubEventKindView::CommandUpdated,
        _ => return Ok(None),
    };
    Ok(Some(HubEventView {
        id: event_id,
        kind,
        node_id: None,
        data_json: data_str,
    }))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn empty_state() -> HubEventStreamState {
        HubEventStreamState {
            response: None,
            pending: Vec::new(),
            event_name: None,
            event_id: None,
            data: Vec::new(),
            finished: false,
        }
    }

    #[test]
    fn sse_parser_handles_keepalive_split_utf8_and_reset() {
        let mut state = empty_state();
        let node_id = uuid::Uuid::new_v4();
        let payload = format!(
            ": keepalive\r\nevent: node.updated\r\nid: boot-1:7\r\ndata: {{\"id\":\"boot-1:7\",\"kind\":\"node.updated\",\"nodeId\":\"{node_id}\",\"data\":{{\"name\":\"node-🚀\"}}}}\r\n\r\n"
        );
        let bytes = payload.as_bytes();
        // Split right through the 4-byte UTF-8 rocket emoji!
        let split_at = bytes.iter().position(|b| *b == 0xF0).unwrap() + 2;
        state.pending.extend_from_slice(&bytes[..split_at]);
        assert!(drain_next_event(&mut state).unwrap().is_none());
        state.pending.extend_from_slice(&bytes[split_at..]);
        let ev = drain_next_event(&mut state).unwrap().unwrap();
        assert_eq!(ev.id.as_deref(), Some("boot-1:7"));
        assert_eq!(ev.kind, HubEventKindView::NodeUpdated);
        assert_eq!(ev.node_id.as_deref(), Some(node_id.to_string().as_str()));
        assert!(ev.data_json.contains("node-🚀"));

        // Reset event clears id.
        state
            .pending
            .extend_from_slice(b"event: reset\ndata: {\"reason\":\"lagged\"}\n\n");
        let reset = drain_next_event(&mut state).unwrap().unwrap();
        assert_eq!(reset.kind, HubEventKindView::Reset);
        assert!(reset.id.is_none());
        assert!(reset.data_json.contains("lagged"));
    }

    #[tokio::test]
    async fn client_validates_inputs_and_encodes_session_id() {
        let client = Client::new("http://127.0.0.1:9".into(), Some("tok".into()), true).unwrap();
        let node_id = uuid::Uuid::new_v4().to_string();
        let req_id = uuid::Uuid::new_v4().to_string();

        assert!(matches!(
            client
                .fetch_remote_messages("not-a-uuid".into(), "s1".into(), 10)
                .await,
            Err(ClientError::InvalidInput { .. })
        ));
        assert!(matches!(
            client
                .send_remote_message(node_id.clone(), "s1".into(), req_id.clone(), "   ".into())
                .await,
            Err(ClientError::InvalidInput { .. })
        ));
        assert!(matches!(
            client
                .spawn_remote_session(
                    node_id.clone(),
                    req_id,
                    SessionAdapterView::CliAgent,
                    " ".into(),
                    "hi".into(),
                    None,
                )
                .await,
            Err(ClientError::InvalidInput { .. })
        ));

        let url = client
            .url(&[
                "v1",
                "nodes",
                &node_id,
                "sessions",
                "orca:chat/with space",
                "messages",
            ])
            .unwrap();
        assert!(url.as_str().contains("orca:chat%2Fwith%20space"));
    }
}
