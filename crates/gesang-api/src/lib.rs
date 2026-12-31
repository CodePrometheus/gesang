//! Platform contracts shared by hosts and clients; execution contracts remain upstream.

pub mod autonomy;
pub mod engine;
pub mod lineage;
pub mod memory;
pub mod multi_host;
pub mod runtime;
pub mod timestamp;

pub use runtime::{
    CouncilLensSpec, DynamicMcpToolRule, McpCallRequest, McpCallResponse, McpCatalogOverrides,
    McpCatalogView, McpContentItem, McpToolSpec, NodeRuntimePolicy, SduiActionButton, SduiBadge,
    SduiBlock, SduiCardSpec, SduiChoiceOption, SduiKeyValue, UiBannerSpec, UiBootstrapConfig,
    UiBootstrapView, UiFeatureFlags, UiThemeModeOverrides, UiThemeOverrides,
    default_review_council_lenses, is_safe_sdui_action_path, is_valid_hex_color,
    validate_sdui_blocks, validate_ui_bootstrap_config,
};

pub use autonomy::{
    AutonomyJobKind, AutonomyJobRecord, AutonomyJobStatus, CreateQuickIdeaRequest,
    DispatchIdeaBatchRequest, DispatchIdeaBatchResponse, QuickIdeaCategory, QuickIdeaRecord,
    QuickIdeaSize, QuickIdeaStatus,
};

pub use lineage::{
    LineageAncestorStatus, LineageDocKind, LineageDocRecord, LineageDocStatus, LineageDriftAlert,
    LineageDriftReport, LineageRevisionDiff, LineageSectionConflict, LineageSectionDiffEntry,
    LineageSectionRead, LineageSectionSummary, LineageTocResponse, PatchLineageSectionRequest,
    PatchLineageSectionResponse, ProposeLineageFreezeResponse, SyncLineageParentRequest,
    UpsertLineageDocRequest,
};
pub use memory::{
    BatchGetMemoriesRequest, DistillMemoriesRequest, DistillMemoriesResponse, MemoryCategory,
    MemoryRecord, MemorySearchHit, MemorySnapshotMode, MemorySnapshotResponse, MemoryStatus,
    ProposeMemoryRequest, ProposeMemoryResponse,
};

pub use multi_host::{
    CreateNodeEnrollmentRequest, DecisionCardView, DecisionKind, DecisionOpenPayload,
    DecisionOption, DecisionOptionStyle, DecisionSettlement, DecisionStatus, EnrollNodeRequest,
    EnrollNodeResponse, HubSseEvent, HubSseEventKind, HubVersionResponse, NodeCommandAccepted,
    NodeEnrollmentResponse, NodeOs, NodeRecord, NodeStatus, NodeTunnelClientFrame,
    NodeTunnelServerFrame, NodeUpgradeDispatchResponse, NodeUpgradeRequest, PushNotificationKind,
    ReleaseArtifactEntry, ReleaseManifest, RemoteSessionMessageView, RemoteSessionStatus,
    RemoteSessionView, ResolveDecisionRequest, SendRemoteMessageRequest, SessionAdapter,
    SpawnRemoteSessionRequest, SyncSessionItem,
};

pub use engine::{
    ArtifactContentPage, ConversationRef, ConversationState, ConversationView, CorrectionKind,
    ENGINE_PROTOCOL_VERSION, EngineCommand, EngineConversationEntry, EngineConversationLive,
    EngineHealth, EngineModelCatalog, EngineReceipt, EngineResetEvent, EngineRsiUpdated,
    EngineSseEvent, EngineSseFrame, EngineWake, GoalArtifact, GoalCommand, GoalContinuation,
    GoalEvidence, GoalGrant, GoalGrantInput, GoalModelRef, GoalPage, GoalResult, GoalSnapshot,
    GoalStatus, GoalWaiting, HeldChange, LoopChange, LoopSettings, LoopSettingsPatch, LoopStanding,
    McpServerConfig, ModelChoice, ModelChoices, ModelCredentialInfo, ModelLoginWay,
    ModelProviderEntry, ModelRef, ModelSettingsSnapshot, PersonalModelClaimRequest,
    PersonalModelClaimResponse, PersonalModelsInfo, PublishedArtifact, RsiEvolveResult, RsiSummary,
    TranscriptEntry, TranscriptPage,
};

use std::collections::BTreeMap;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

/// A stable logical agent, independent of its current runtime instance.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Agent {
    /// Platform-wide logical identity.
    pub id: Uuid,
    /// Explicitly mapped owner, never inferred from an email address.
    pub owner_id: Uuid,
    /// Execution adapter identifier.
    pub engine: String,
    /// Time the logical agent was registered.
    #[serde(serialize_with = "timestamp::serialize")]
    pub created_at: Timestamp,
}

/// The owner's explicitly selected task permission policy.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    /// Automatically admit the owner's available actions within host policy.
    FullAccess,
    /// Automatically admit only explicitly selected capabilities and resources.
    Scoped,
    /// Require a bound decision for actions requiring confirmation.
    Ask,
}

/// One exact capability and resource pair; neither field implies wildcard matching.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CapabilityScope {
    /// Host-defined capability identifier.
    pub capability: String,
    /// Host-verified resource identity.
    pub resource: String,
}

/// Separately revocable execution domains within the same owner's agent.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GrantPurpose {
    /// User-submitted goals and their execution actions.
    #[default]
    Task,
    /// Independently budgeted recursive improvement work.
    Improvement,
}

/// A revocable execution delegation, separate from the device's login session.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Grant {
    /// Stable delegation identity.
    pub id: Uuid,
    /// The only logical agent allowed to use this delegation.
    pub agent_id: Uuid,
    /// Execution domain; a delegation never substitutes for another purpose.
    #[serde(default)]
    pub purpose: GrantPurpose,
    /// Monotonic revision checked again before action admission.
    pub version: i64,
    /// Explicit owner policy.
    pub mode: PermissionMode,
    /// Exact permitted scopes for a scoped policy.
    pub scopes: Vec<CapabilityScope>,
    /// Revocation time; an existing side effect is not undone by revocation.
    #[serde(serialize_with = "timestamp::serialize_optional")]
    pub revoked_at: Option<Timestamp>,
}

/// An immutable request for at-least-once delivery to the execution authority.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CommandSubmission<C = Value> {
    /// Caller-generated identifier reused after every uncertain response.
    pub request_id: Uuid,
    /// Owner control and execution delegation have separate admission requirements.
    pub authorization: CommandAuthorization,
    /// Typed upstream command encoded without changing its execution semantics.
    pub command: C,
}

/// Authentication for control is independent of permission to start execution actions.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum CommandAuthorization {
    /// The authenticated owner may stop or provide input even after task revocation.
    Owner,
    /// Starting execution requires a current delegation scoped to the agent.
    Grant {
        /// Stable delegation identity.
        id: Uuid,
        /// Exact delegation revision.
        version: i64,
    },
}

/// Delivery state; no variant claims that the goal itself has finished.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryState {
    /// Persisted by the platform, without a durable execution acknowledgement yet.
    Pending,
    /// The execution authority acknowledged durable acceptance.
    Accepted,
    /// The command was definitively rejected without uncertain delivery.
    Rejected,
}

/// A queryable result for the original request identifier.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CommandReceipt {
    /// Original caller-generated identifier.
    pub request_id: Uuid,
    /// Logical agent that owns this command.
    pub agent_id: Uuid,
    /// Current delivery acknowledgement state.
    pub state: DeliveryState,
    /// Original upstream acceptance receipt, present only after acceptance.
    pub engine_receipt: Option<Value>,
    /// Definitive rejection reason, excluding private command content.
    pub problem: Option<ApiProblem>,
}

/// A stable machine-readable error with an English diagnostic.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ApiProblem {
    /// Contract-defined error identifier.
    pub code: String,
    /// Diagnostic safe for display without credentials or command content.
    pub message: String,
}

/// The authenticated person's current logical agent and task delegation.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SessionSnapshot {
    /// Host-mapped owner identity.
    pub owner_id: Uuid,
    /// Same logical agent used by all authenticated clients in this deployment.
    pub agent: Agent,
    /// Absent until the owner explicitly selects a task policy.
    pub grant: Option<Grant>,
    /// Absent until the owner explicitly selects an improvement policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub improvement_grant: Option<Grant>,
}

/// Explicit permission selection; the host revokes the previous grant atomically.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GrantSelection {
    /// Owner-selected policy, with no implicit full-access default.
    pub mode: PermissionMode,
    /// Exact permitted scopes for a scoped policy.
    pub scopes: Vec<CapabilityScope>,
}

/// Public metadata used for native authorization with a system browser and PKCE.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ServerConfiguration {
    /// Platform contract version supported by this deployment.
    pub api_version: u32,
    /// Trusted identity issuer verified independently by the server.
    pub issuer: String,
    /// Browser authorization endpoint.
    pub authorization_endpoint: String,
    /// Standard authorization-code and refresh-token endpoint.
    pub token_endpoint: String,
    /// Public native client registration; this value is not a secret.
    pub client_id: String,
    /// Registered application callback URI.
    pub redirect_uri: String,
    /// Scopes required by this deployment's public client registration.
    pub scopes: Vec<String>,
}

/// Supported native push provider for an explicitly configured deployment.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PushProvider {
    /// UnifiedPush distributor endpoint (default for self-hosted deployments).
    UnifiedPush,
    /// Android cloud messaging, using the deployment's matching project credentials.
    Fcm,
}

/// A typed provider destination, distinct from a user identity or sending credential.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PushTarget {
    /// A UnifiedPush / ntfy endpoint URL registered by the device connector.
    UnifiedPush {
        /// HTTPS or loopback HTTP distributor endpoint URL.
        endpoint: String,
    },
    /// A current installation identifier obtained from the configured native provider.
    FirebaseInstallation {
        /// Installation identifier; do not log or expose it in a notification payload.
        id: String,
    },
}

/// Registers a destination for the authenticated device; ownership comes from its session.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PushRegistration {
    /// Delivery adapter configured by the deployment.
    pub provider: PushProvider,
    /// Empty or omitted for `unified_push`; Firebase project ID for `fcm`.
    #[serde(default)]
    pub project_id: String,
    /// Exact typed destination, never a provider sending credential.
    pub target: PushTarget,
}

/// Durable registration state, independent of permission prompts or delivery success.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PushRegistrationStatus {
    /// The server accepted this device's destination into persistent registration state.
    Registered,
    /// The server revoked the registration and will not schedule further delivery to it.
    Revoked,
}

/// Server acknowledgement of device registration, not proof that a notification was delivered.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DevicePushRegistration {
    /// Authenticated installation's platform device identity.
    pub device_id: Uuid,
    /// Actual persisted registration status.
    pub status: PushRegistrationStatus,
}

/// Published attachment metadata for one goal.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GoalArtifactsResponse<T = Value> {
    /// Immutable publications belonging to the goal.
    pub artifacts: Vec<T>,
}

/// Explicit owner update for a personal model provider credential.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ModelSettingsUpdate {
    /// Install or replace the owner's credential for a provider.
    Set {
        /// Provider identifier from the model settings catalog.
        provider: String,
        /// Provider credential secret; never echoed in logs or errors.
        key: String,
    },
    /// Remove the owner's stored credential for a provider.
    Remove {
        /// Provider identifier from the model settings catalog.
        provider: String,
    },
}

impl std::fmt::Debug for ModelSettingsUpdate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Set { provider, .. } => f
                .debug_struct("ModelSettingsUpdate::Set")
                .field("provider", provider)
                .finish_non_exhaustive(),
            Self::Remove { provider } => f
                .debug_struct("ModelSettingsUpdate::Remove")
                .field("provider", provider)
                .finish(),
        }
    }
}

/// Request to archive a previously adopted improvement change.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RsiUndoRequest {
    /// Source change identifier to undo.
    pub id: String,
}

/// Owner decision on a held improvement candidate.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RsiDecisionRequest {
    /// Whether to permit evaluation of the held candidate.
    pub approve: bool,
}

/// Owner policy decision for a recurring correction kind.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RsiCorrectionAnswerRequest {
    /// Whether the execution service may learn from this correction kind.
    pub learn: bool,
}

/// Target stream event kind for an agent's Server-Sent Events subscription.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentEventKind {
    /// Initial snapshot or full resynchronization payload.
    Snapshot,
    /// Incremental state change from the execution observer.
    Update,
    /// Cursor fell outside the server replay window; client should reload snapshots.
    ResyncRequired,
    /// Authoritative goal snapshot update from `/engine/v1/events`.
    #[serde(rename = "goal.updated")]
    GoalUpdated,
    /// Live generation/tool state update from `/engine/v1/events`.
    #[serde(rename = "conversation.live")]
    ConversationLive,
    /// Newly appended transcript entry from `/engine/v1/events`.
    #[serde(rename = "conversation.entry")]
    ConversationEntry,
    /// Cloud RSI state change from `/engine/v1/events`.
    #[serde(rename = "rsi.updated")]
    RsiUpdated,
    /// Engine cursor expired or restarted; client must refresh REST snapshots.
    Reset,
}

impl AgentEventKind {
    /// Returns the SSE `event:` wire name for this kind.
    #[must_use]
    pub fn event_name(self) -> &'static str {
        match self {
            Self::Snapshot => "snapshot",
            Self::Update => "update",
            Self::ResyncRequired => "resync_required",
            Self::GoalUpdated => "goal.updated",
            Self::ConversationLive => "conversation.live",
            Self::ConversationEntry => "conversation.entry",
            Self::RsiUpdated => "rsi.updated",
            Self::Reset => "reset",
        }
    }
}

/// Typed envelope carried in each SSE `data` frame on `/v1/agents/{agent_id}/events`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AgentEvent {
    /// Monotonic per-agent numeric sequence used by platform-generated events.
    #[serde(default)]
    pub id: u64,
    /// Opaque `<bootId>:<seq>` cursor propagated from `/engine/v1/events`, if present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<String>,
    /// Event classification.
    pub kind: AgentEventKind,
    /// Target goal identifier, when observing a goal.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub goal_id: Option<String>,
    /// Target conversation identifier, when observing a conversation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<u64>,
    /// Connection-local observer revision, if applicable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
    /// Producer-merged state snapshot (present on `snapshot` events).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<Value>,
    /// Changed JSON paths grouped by member (present on `update` events).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changed_paths: Option<Value>,
    /// Retired member names (present on `update` events).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retired_members: Vec<String>,
    /// Forwarded `/engine/v1/events` payload when `kind` is an engine thin-bridge event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// Public summary of a registered client device token (never includes secret hashes).
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DeviceSummary {
    /// Stable device identifier.
    pub id: Uuid,
    /// Owner identifier bound to this device.
    pub owner_id: Uuid,
    /// Human-readable device label.
    pub name: String,
    /// OAuth scopes granted to this device.
    pub scopes: Vec<String>,
    /// Time the device was authorized.
    #[serde(serialize_with = "timestamp::serialize")]
    pub created_at: Timestamp,
    /// Most recent time the device used an access or refresh token.
    #[serde(serialize_with = "timestamp::serialize_optional")]
    pub last_used_at: Option<Timestamp>,
    /// Revocation timestamp, if revoked.
    #[serde(serialize_with = "timestamp::serialize_optional")]
    pub revoked_at: Option<Timestamp>,
}

/// OAuth2 token response returned by `POST /oauth/token`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct OAuthTokenResponse {
    /// Short-lived bearer access token.
    pub access_token: String,
    /// Token type (`Bearer`).
    pub token_type: String,
    /// Access token lifetime in seconds.
    pub expires_in: u64,
    /// Rotating refresh token.
    pub refresh_token: String,
    /// Space-delimited granted scopes.
    pub scope: String,
    /// Stable platform device identifier.
    pub device_id: Uuid,
}

impl std::fmt::Debug for OAuthTokenResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuthTokenResponse")
            .field("token_type", &self.token_type)
            .field("expires_in", &self.expires_in)
            .field("scope", &self.scope)
            .field("device_id", &self.device_id)
            .finish_non_exhaustive()
    }
}

/// Opaque privacy-preserving push payload containing only locators, never message content.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PushNotificationPayload {
    /// Payload schema version (always `1`).
    pub version: u32,
    /// Unique event identifier for deduplication and deep-linking.
    pub event_id: Uuid,
    /// Logical agent identifier (present for single-agent goal pushes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<Uuid>,
    /// Target goal identifier (present for single-agent goal pushes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_id: Option<String>,
    /// Multi-host notification classification (present for hub pushes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<PushNotificationKind>,
    /// Multi-host node identifier (present for hub pushes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<Uuid>,
    /// Decision identifier when `kind` is `decision_required`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_id: Option<Uuid>,
    /// Node-scoped session identifier for multi-host pushes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

impl PushNotificationPayload {
    /// Constructs a version-1 opaque locator payload for a cloud agent goal transition.
    #[must_use]
    pub fn v1(event_id: Uuid, agent_id: Uuid, goal_id: String) -> Self {
        Self {
            version: 1,
            event_id,
            agent_id: Some(agent_id),
            goal_id: Some(goal_id),
            kind: None,
            node_id: None,
            decision_id: None,
            session_id: None,
        }
    }

    /// Constructs a version-1 opaque locator payload for a multi-host hub notification.
    ///
    /// Carries only identifiers and classification, never message prose, commands, or secrets.
    #[must_use]
    pub fn hub(
        event_id: Uuid,
        kind: PushNotificationKind,
        node_id: Uuid,
        decision_id: Option<Uuid>,
        session_id: Option<String>,
    ) -> Self {
        Self {
            version: 1,
            event_id,
            agent_id: None,
            goal_id: None,
            kind: Some(kind),
            node_id: Some(node_id),
            decision_id,
            session_id,
        }
    }
}

/// Recurrence specification for a durable 7x24 agent schedule.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum ScheduleSpec {
    /// Standard 5-field UTC cron expression (`minute hour day-of-month month day-of-week`).
    Cron {
        /// Five whitespace-separated cron fields evaluated in UTC.
        expression: String,
    },
    /// Fixed interval in positive milliseconds.
    EveryMs {
        /// Positive interval between consecutive fires in milliseconds.
        #[serde(rename = "intervalMs")]
        interval_ms: i64,
    },
}

/// Persisted 7x24 recurring schedule bound to one agent.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Schedule {
    /// Stable schedule identifier.
    pub id: Uuid,
    /// Target agent woken and commanded when the schedule fires.
    pub agent_id: Uuid,
    /// Authenticated platform owner that owns this schedule.
    pub owner_id: Uuid,
    /// Stable unique name within the agent scope.
    pub name: String,
    /// Cron or fixed-interval recurrence specification.
    pub spec: ScheduleSpec,
    /// Authorization attached to each scheduled command submission.
    pub authorization: CommandAuthorization,
    /// Validated command payload submitted on each fire.
    pub payload: Value,
    /// Whether this schedule is currently active.
    pub enabled: bool,
    /// Next UTC timestamp at which the schedule is due.
    #[serde(serialize_with = "timestamp::serialize")]
    pub next_fire_at: Timestamp,
    /// Most recent fire timestamp, if the schedule has fired at least once.
    #[serde(serialize_with = "timestamp::serialize_optional")]
    pub last_fired_at: Option<Timestamp>,
    /// Deterministic request identifier of the most recent scheduled fire.
    pub last_request_id: Option<Uuid>,
    /// Number of completed fire transitions.
    pub fire_count: i64,
    /// Creation timestamp.
    #[serde(serialize_with = "timestamp::serialize")]
    pub created_at: Timestamp,
    /// Last update timestamp.
    #[serde(serialize_with = "timestamp::serialize")]
    pub updated_at: Timestamp,
}

/// Input specification to create a durable 7x24 schedule.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScheduleDefinition {
    /// Stable unique name within the agent scope.
    pub name: String,
    /// Cron or fixed-interval recurrence specification.
    pub spec: ScheduleSpec,
    /// Authorization attached to each scheduled command submission.
    pub authorization: CommandAuthorization,
    /// Command payload submitted when due.
    pub payload: Value,
    /// Whether the schedule starts enabled.
    #[serde(default = "default_true")]
    pub enabled: bool,
}

/// Predicate condition for [`JsonFieldRule`].
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "op", rename_all = "camelCase", deny_unknown_fields)]
pub enum JsonMatchCondition {
    /// Field must exist at the resolved path.
    Exists,
    /// Resolved field value must equal `value` exactly.
    Equals {
        /// Expected JSON value.
        value: Value,
    },
    /// Resolved field value must match at least one element in `values`.
    In {
        /// Allowed JSON values.
        values: Vec<Value>,
    },
}

/// Single predicate over a dot-separated JSON path.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JsonFieldRule {
    /// Dot-separated path into the JSON payload (supports numeric array indices).
    pub path: String,
    /// Condition that the resolved JSON value must satisfy.
    pub condition: JsonMatchCondition,
}

/// Declarative pre-filter evaluated in the control plane before waking a workspace.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WebhookFilter {
    /// Required HTTP headers (header names matched case-insensitively; values exact).
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// Required JSON payload field predicates (all must match).
    #[serde(default)]
    pub json_rules: Vec<JsonFieldRule>,
}

/// Persisted webhook trigger metadata (the HMAC signing secret is never returned).
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WebhookTrigger {
    /// Stable webhook trigger identifier.
    pub id: Uuid,
    /// Target agent woken and commanded on matching deliveries.
    pub agent_id: Uuid,
    /// Authenticated platform owner that owns this trigger.
    pub owner_id: Uuid,
    /// Stable unique name within the agent scope.
    pub name: String,
    /// Declarative pre-filter evaluated before waking the workspace.
    pub filter: WebhookFilter,
    /// Authorization attached to each admitted command submission.
    pub authorization: CommandAuthorization,
    /// Validated command payload submitted on match.
    pub payload: Value,
    /// Whether this trigger accepts incoming deliveries.
    pub enabled: bool,
    /// Creation timestamp.
    #[serde(serialize_with = "timestamp::serialize")]
    pub created_at: Timestamp,
    /// Last update timestamp.
    #[serde(serialize_with = "timestamp::serialize")]
    pub updated_at: Timestamp,
}

/// Input specification to create a durable webhook trigger.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WebhookTriggerDefinition {
    /// Stable unique name within the agent scope.
    pub name: String,
    /// Non-empty shared secret used to verify incoming HMAC-SHA256 signatures.
    pub secret: String,
    /// Declarative pre-filter evaluated before waking the workspace.
    #[serde(default)]
    pub filter: WebhookFilter,
    /// Authorization attached to each admitted command submission.
    pub authorization: CommandAuthorization,
    /// Command payload submitted when a delivery passes signature and pre-filter checks.
    pub payload: Value,
    /// Whether the trigger starts enabled.
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl std::fmt::Debug for WebhookTriggerDefinition {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebhookTriggerDefinition")
            .field("name", &self.name)
            .field("filter", &self.filter)
            .field("authorization", &self.authorization)
            .field("enabled", &self.enabled)
            .finish_non_exhaustive()
    }
}

/// Outcome of ingesting an external webhook delivery in the control plane.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WebhookIngestStatus {
    /// Signature and pre-filter passed; command was enqueued (or deduplicated).
    Accepted,
    /// Signature was valid, but pre-filter dropped the event as noise without waking.
    Filtered,
    /// Trigger exists but is disabled; delivery was ignored without waking.
    Disabled,
}

/// Public response returned by `POST /v1/webhooks/{webhook_id}`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WebhookIngestResponse {
    /// Control-plane ingestion outcome.
    pub status: WebhookIngestStatus,
    /// Delivery identifier used for idempotent deduplication.
    pub delivery_id: String,
    /// Enqueued command receipt when `status` is `accepted`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receipt: Option<CommandReceipt>,
}

fn default_true() -> bool {
    true
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn additive_response_fields_remain_compatible() {
        let problem: ApiProblem = serde_json::from_value(
            json!({"code":"forbidden","message":"Permission denied","futureField":true}),
        )
        .unwrap();
        assert_eq!(problem.code, "forbidden");
    }

    #[test]
    fn unknown_request_fields_are_rejected_before_admission() {
        assert!(
            serde_json::from_value::<GrantSelection>(
                json!({"mode":"full_access","scopes":[],"ownerId":"someone-else"})
            )
            .is_err()
        );
    }

    #[test]
    fn existing_timestamp_fields_round_trip_with_original_precision() {
        for (input, expected) in [
            ("1970-01-01T00:00:00Z", "1970-01-01T00:00:00Z"),
            ("2026-11-20T16:00:00.120+08:00", "2026-11-20T08:00:00.120Z"),
            (
                "2026-11-20T16:00:00.120300+08:00",
                "2026-11-20T08:00:00.120300Z",
            ),
            (
                "1969-12-31T23:59:59.999999999Z",
                "1969-12-31T23:59:59.999999999Z",
            ),
        ] {
            let agent: Agent = serde_json::from_value(json!({
                "id": Uuid::nil(), "ownerId": Uuid::nil(), "engine": "fixture", "createdAt": input
            }))
            .unwrap();
            let mut grant: Grant = serde_json::from_value(json!({
                "id": Uuid::nil(), "agentId": Uuid::nil(), "version": 1,
                "mode": "ask", "scopes": [], "revokedAt": input
            }))
            .unwrap();
            assert_eq!(agent.created_at, grant.revoked_at.unwrap());
            assert_eq!(serde_json::to_value(agent).unwrap()["createdAt"], expected);
            assert_eq!(serde_json::to_value(&grant).unwrap()["revokedAt"], expected);
            grant.revoked_at = None;
            assert!(serde_json::to_value(&grant).unwrap()["revokedAt"].is_null());
        }
    }

    #[cfg(feature = "schema")]
    #[test]
    fn timestamp_schema_retains_string_format_and_nullability() {
        let agent = schemars::schema_for!(Agent);
        let grant = schemars::schema_for!(Grant);
        let created = &agent.as_value()["properties"]["createdAt"];
        let revoked = &grant.as_value()["properties"]["revokedAt"];
        assert_eq!(created["type"], "string");
        assert_eq!(created["format"], "date-time");
        assert_eq!(revoked["type"], json!(["string", "null"]));
        assert_eq!(revoked["format"], "date-time");
    }
}
