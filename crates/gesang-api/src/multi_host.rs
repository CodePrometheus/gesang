//! Wire contracts for dynamic `1..N` multi-host control and unified decision cards.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::timestamp;

/// Operating system reported by a connected host node.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NodeOs {
    /// Apple macOS host.
    Macos,
    /// Linux host.
    Linux,
}

impl NodeOs {
    /// Returns the canonical database/wire string representation.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Macos => "macos",
            Self::Linux => "linux",
        }
    }

    /// Parses the canonical database/wire string representation.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "macos" => Some(Self::Macos),
            "linux" => Some(Self::Linux),
            _ => None,
        }
    }
}

/// Live connectivity status of a registered host node.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NodeStatus {
    /// The node currently maintains an authenticated WebSocket tunnel.
    Online,
    /// No active tunnel is attached for this node.
    Offline,
}

impl NodeStatus {
    /// Returns the canonical database/wire string representation.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Online => "online",
            Self::Offline => "offline",
        }
    }

    /// Parses the canonical database/wire string representation.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "online" => Some(Self::Online),
            "offline" => Some(Self::Offline),
            _ => None,
        }
    }
}

/// Public representation of a dynamically enrolled host node.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NodeRecord {
    /// Stable node identifier.
    pub node_id: Uuid,
    /// Platform owner bound to this node.
    pub owner_id: Uuid,
    /// Human-readable host name.
    pub name: String,
    /// Operating system reported by the node.
    pub os: NodeOs,
    /// Live connectivity status.
    pub status: NodeStatus,
    /// Arbitrary grouping labels assigned to the node.
    pub tags: Vec<String>,
    /// Capabilities advertised by the node connector.
    pub capabilities: Vec<String>,
    /// Connector software version string.
    pub version: String,
    /// Most recent heartbeat or tunnel activity timestamp.
    #[serde(serialize_with = "timestamp::serialize_optional")]
    pub last_seen_at: Option<Timestamp>,
    /// Creation timestamp.
    #[serde(serialize_with = "timestamp::serialize")]
    pub created_at: Timestamp,
    /// Number of non-terminal sessions currently associated with this node.
    #[serde(default)]
    pub active_session_count: u64,
    /// Compile-time target triple reported by the node connector (e.g. `aarch64-apple-darwin`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_triple: Option<String>,
    /// Live OTA upgrade status reported by the node (`downloading`, `verifying`, `restarting`, `failed`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upgrade_status: Option<String>,
}

/// Owner request to create a single-use node enrollment token.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateNodeEnrollmentRequest {
    /// Suggested display name for the enrolling node.
    pub name: String,
    /// Optional tags applied when the node enrolls.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Optional TTL in seconds (bounded by server policy; defaults to 900 seconds).
    #[serde(default)]
    pub ttl_secs: Option<i64>,
}

/// Response returned when creating a single-use node enrollment token.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NodeEnrollmentResponse {
    /// Enrollment record identifier.
    pub enrollment_id: Uuid,
    /// Plaintext one-time enrollment token (returned only once).
    pub enrollment_token: String,
    /// Suggested node name.
    pub name: String,
    /// Tags bound to this enrollment.
    pub tags: Vec<String>,
    /// Expiration timestamp.
    #[serde(serialize_with = "timestamp::serialize")]
    pub expires_at: Timestamp,
}

impl std::fmt::Debug for NodeEnrollmentResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NodeEnrollmentResponse")
            .field("enrollment_id", &self.enrollment_id)
            .field("name", &self.name)
            .field("tags", &self.tags)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// Request sent by a node connector to exchange a one-time enrollment token.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EnrollNodeRequest {
    /// Single-use enrollment token issued by the owner.
    pub enrollment_token: String,
    /// Optional name override; defaults to the enrollment's suggested name.
    #[serde(default)]
    pub name: Option<String>,
    /// Operating system of the enrolling host.
    pub os: NodeOs,
    /// Connector software version string.
    #[serde(default)]
    pub version: String,
    /// Optional additional tags merged with enrollment tags.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Capabilities supported by this connector.
    #[serde(default)]
    pub capabilities: Vec<String>,
}

impl std::fmt::Debug for EnrollNodeRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EnrollNodeRequest")
            .field("name", &self.name)
            .field("os", &self.os)
            .field("version", &self.version)
            .field("tags", &self.tags)
            .field("capabilities", &self.capabilities)
            .finish_non_exhaustive()
    }
}

/// Response returned after successfully consuming a one-time node enrollment token.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EnrollNodeResponse {
    /// Newly assigned stable node identifier.
    pub node_id: Uuid,
    /// Revocable per-node bearer token (stored hashed server-side; returned only once).
    pub node_token: String,
    /// Owning user identifier.
    pub owner_id: Uuid,
    /// Recorded display name.
    pub name: String,
}

impl std::fmt::Debug for EnrollNodeResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EnrollNodeResponse")
            .field("node_id", &self.node_id)
            .field("owner_id", &self.owner_id)
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// Vendor-neutral adapter capability that owns a remote agent session.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SessionAdapter {
    /// Chat or workspace-level agent session.
    #[serde(rename = "workspace_chat", alias = "orca_chat")]
    WorkspaceChat,
    /// Interactive terminal multiplexer agent session.
    #[serde(rename = "terminal_session", alias = "orca_terminal")]
    TerminalSession,
    /// Standalone CLI or lifecycle-hook agent session.
    #[serde(rename = "cli_agent", alias = "claude_linux")]
    CliAgent,
    /// Remote cloud sandbox execution backend session.
    #[serde(rename = "cloud_sandbox", alias = "cloud_chopin")]
    CloudSandbox,
}

impl SessionAdapter {
    /// Returns the canonical database/wire string representation.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WorkspaceChat => "workspace_chat",
            Self::TerminalSession => "terminal_session",
            Self::CliAgent => "cli_agent",
            Self::CloudSandbox => "cloud_sandbox",
        }
    }

    /// Parses canonical or legacy `v0.1.0` database/wire string representations.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "workspace_chat" | "orca_chat" => Some(Self::WorkspaceChat),
            "terminal_session" | "orca_terminal" => Some(Self::TerminalSession),
            "cli_agent" | "claude_linux" => Some(Self::CliAgent),
            "cloud_sandbox" | "cloud_chopin" => Some(Self::CloudSandbox),
            _ => None,
        }
    }
}

/// Execution lifecycle status reported for a remote session.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RemoteSessionStatus {
    /// Session is actively running.
    Working,
    /// Session is blocked on a pending decision card.
    NeedsDecision,
    /// Session is idle and ready for input.
    Idle,
    /// Session finished successfully.
    Done,
    /// Session terminated with an error.
    Failed,
}

impl RemoteSessionStatus {
    /// Returns the canonical database/wire string representation.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::NeedsDecision => "needs_decision",
            Self::Idle => "idle",
            Self::Done => "done",
            Self::Failed => "failed",
        }
    }

    /// Parses the canonical database/wire string representation.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "working" => Some(Self::Working),
            "needs_decision" => Some(Self::NeedsDecision),
            "idle" => Some(Self::Idle),
            "done" => Some(Self::Done),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }

    /// Returns `true` for terminal states (`done` or `failed`).
    #[must_use]
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Done | Self::Failed)
    }
}

/// Snapshot of one remote session synchronized from a connected host node.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RemoteSessionView {
    /// Opaque node-scoped session identifier.
    pub session_id: String,
    /// Node owning this session.
    pub node_id: Uuid,
    /// Display name of the owning node.
    pub node_name: String,
    /// Adapter managing the session.
    pub adapter: SessionAdapter,
    /// Optional agent runtime identifier (e.g. `"claude"`, `"codex"`, `"gemini"`, `"orca"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
    /// Human-readable session title.
    pub title: String,
    /// Workspace or repository label.
    pub workspace: String,
    /// Active git branch, if reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Current session status.
    pub status: RemoteSessionStatus,
    /// Short preview of the latest message or activity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_message_preview: Option<String>,
    /// Number of currently pending decision cards for this session.
    #[serde(default)]
    pub pending_decision_count: u64,
    /// Last update timestamp.
    #[serde(serialize_with = "timestamp::serialize")]
    pub updated_at: Timestamp,
}

/// Single transcript message entry returned for a remote session.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RemoteSessionMessageView {
    /// Stable message identifier within the session.
    pub id: String,
    /// Speaker role (for example `user`, `assistant`, `tool`, `system`).
    pub role: String,
    /// Plaintext or markdown content.
    pub text: String,
    /// Optional timestamp for the entry.
    #[serde(default, serialize_with = "timestamp::serialize_optional")]
    pub created_at: Option<Timestamp>,
}

/// Idempotent owner request to send a message to a remote session.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SendRemoteMessageRequest {
    /// Caller-generated idempotency identifier.
    pub request_id: Uuid,
    /// Message text to deliver to the remote session.
    pub text: String,
}

/// Idempotent owner request to spawn a new remote session on an online node.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SpawnRemoteSessionRequest {
    /// Caller-generated idempotency identifier.
    pub request_id: Uuid,
    /// Adapter kind to launch.
    pub adapter: SessionAdapter,
    /// Optional preferred agent runtime identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
    /// Target workspace name or path allowed by the node.
    pub workspace: String,
    /// Initial prompt text.
    pub prompt: String,
    /// Optional human-readable title.
    #[serde(default)]
    pub title: Option<String>,
}

/// Acknowledgement returned when a remote node command is durably accepted (`202`).
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NodeCommandAccepted {
    /// Durable hub command identifier.
    pub command_id: Uuid,
    /// Caller-supplied idempotency identifier.
    pub request_id: Uuid,
    /// Target node identifier.
    pub node_id: Uuid,
    /// Target session identifier, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Current command status (`pending`, `dispatched`, `completed`, `failed`).
    pub status: String,
}

/// Kind of unified decision card presented to the owner.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DecisionKind {
    /// Tool execution permission prompt.
    ToolPermission,
    /// Structured multiple-choice question.
    Choice,
    /// Open-ended text prompt.
    Freeform,
    /// Human-only approval gate that node tokens may never resolve.
    ApprovalFreeze,
}

impl DecisionKind {
    /// Returns the canonical database/wire string representation.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ToolPermission => "tool_permission",
            Self::Choice => "choice",
            Self::Freeform => "freeform",
            Self::ApprovalFreeze => "approval_freeze",
        }
    }

    /// Parses the canonical database/wire string representation.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "tool_permission" => Some(Self::ToolPermission),
            "choice" => Some(Self::Choice),
            "freeform" => Some(Self::Freeform),
            "approval_freeze" => Some(Self::ApprovalFreeze),
            _ => None,
        }
    }
}

/// Lifecycle state of a unified decision card.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DecisionStatus {
    /// Awaiting a decision.
    Pending,
    /// Resolved authoritatively.
    Resolved,
    /// Expired before a decision arrived.
    Expired,
    /// Superseded by another actor (for example answered directly in terminal).
    Superseded,
    /// Canceled before resolution.
    Canceled,
}

impl DecisionStatus {
    /// Returns the canonical database/wire string representation.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Resolved => "resolved",
            Self::Expired => "expired",
            Self::Superseded => "superseded",
            Self::Canceled => "canceled",
        }
    }

    /// Parses the canonical database/wire string representation.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "pending" => Some(Self::Pending),
            "resolved" => Some(Self::Resolved),
            "expired" => Some(Self::Expired),
            "superseded" => Some(Self::Superseded),
            "canceled" => Some(Self::Canceled),
            _ => None,
        }
    }
}

/// Visual emphasis hint for a decision option button.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DecisionOptionStyle {
    /// Default affirmative action.
    Primary,
    /// Neutral alternative action.
    Secondary,
    /// Denial or destructive action.
    Destructive,
}

/// Single selectable option inside a [`DecisionCardView`].
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DecisionOption {
    /// Stable option identifier returned during resolution.
    pub id: String,
    /// Human-readable button label.
    pub label: String,
    /// Visual style hint.
    pub style: DecisionOptionStyle,
}

/// Authoritative settlement outcome recorded when a decision leaves `pending`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DecisionSettlement {
    /// Authoritative winner (`mobile`, `terminal`, `timeout`, or `canceled`).
    pub winner: String,
    /// Selected option identifier, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub option_id: Option<String>,
    /// Free-text response supplied by the winning actor, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free_text: Option<String>,
    /// Explicit approval boolean, if applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved: Option<bool>,
    /// Optional human-readable reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Unified decision card presented across mobile and CLI clients.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DecisionCardView {
    /// Stable hub-assigned decision identifier.
    pub decision_id: Uuid,
    /// Platform owner bound to this decision.
    pub owner_id: Uuid,
    /// Node that opened the decision.
    pub node_id: Uuid,
    /// Display name of the owning node.
    pub node_name: String,
    /// Node-scoped session identifier.
    pub session_id: String,
    /// Decision card kind.
    pub kind: DecisionKind,
    /// Lifecycle status.
    pub status: DecisionStatus,
    /// Short card title.
    pub title: String,
    /// Concise summary of what requires approval.
    pub summary: String,
    /// Structured JSON detail object (for example tool name, command, cwd).
    pub detail: Value,
    /// Selectable options for the owner.
    pub options: Vec<DecisionOption>,
    /// Optional recommended option identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended_option_id: Option<String>,
    /// Whether free-text replies are accepted.
    #[serde(default)]
    pub allow_free_text: bool,
    /// Expiration timestamp, if bounded.
    #[serde(default, serialize_with = "timestamp::serialize_optional")]
    pub expires_at: Option<Timestamp>,
    /// Creation timestamp.
    #[serde(serialize_with = "timestamp::serialize")]
    pub created_at: Timestamp,
    /// Resolution timestamp, if settled.
    #[serde(default, serialize_with = "timestamp::serialize_optional")]
    pub resolved_at: Option<Timestamp>,
    /// Recorded settlement payload, if settled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<DecisionSettlement>,
}

/// Idempotent owner request to resolve a pending decision card.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResolveDecisionRequest {
    /// Caller-generated idempotency identifier.
    pub request_id: Uuid,
    /// Selected option identifier, when choosing an option.
    #[serde(default)]
    pub option_id: Option<String>,
    /// Optional free-text response.
    #[serde(default)]
    pub free_text: Option<String>,
    /// Optional explicit boolean approval.
    #[serde(default)]
    pub approved: Option<bool>,
    /// Optional human-readable reason.
    #[serde(default)]
    pub reason: Option<String>,
}

/// Session snapshot entry carried in `sessions.sync` WebSocket frames.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SyncSessionItem {
    /// Node-scoped session identifier.
    pub session_id: String,
    /// Adapter kind.
    pub adapter: SessionAdapter,
    /// Optional agent runtime identifier reported by the node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
    /// Session title.
    pub title: String,
    /// Workspace label.
    pub workspace: String,
    /// Active git branch, if reported.
    #[serde(default)]
    pub branch: Option<String>,
    /// Current status.
    pub status: RemoteSessionStatus,
    /// Short preview of the latest message.
    #[serde(default)]
    pub last_message_preview: Option<String>,
    /// Arbitrary adapter metadata JSON object.
    #[serde(default)]
    pub metadata: Option<Value>,
}

/// Payload sent by a node to open or deduplicate a pending decision card.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DecisionOpenPayload {
    /// Node-local idempotency key for this decision.
    pub external_ref: String,
    /// Owning session identifier on the node.
    pub session_id: String,
    /// Decision kind.
    pub kind: DecisionKind,
    /// Card title.
    pub title: String,
    /// Concise summary.
    pub summary: String,
    /// Structured JSON detail object.
    #[serde(default)]
    pub detail: Value,
    /// Selectable options.
    #[serde(default)]
    pub options: Vec<DecisionOption>,
    /// Optional recommended option identifier.
    #[serde(default)]
    pub recommended_option_id: Option<String>,
    /// Whether free-text responses are allowed.
    #[serde(default)]
    pub allow_free_text: bool,
    /// Optional expiration timestamp.
    #[serde(default)]
    pub expires_at: Option<Timestamp>,
}

/// Frames sent from a connected node connector to the hub over `/v1/nodes/connect`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum NodeTunnelClientFrame {
    /// Initial capability announcement sent after WebSocket upgrade.
    #[serde(rename = "hello")]
    Hello {
        /// Connector version string.
        version: String,
        /// Operating system.
        os: NodeOs,
        /// Tags reported by the node.
        #[serde(default)]
        tags: Vec<String>,
        /// Capabilities supported by the node.
        #[serde(default)]
        capabilities: Vec<String>,
        /// Optional compile-time target triple (e.g., `aarch64-apple-darwin`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_triple: Option<String>,
    },
    /// Periodic liveness heartbeat from the node.
    #[serde(rename = "heartbeat")]
    Heartbeat {
        /// Node-reported timestamp.
        ts: Timestamp,
        /// Count of active sessions on the node.
        #[serde(default)]
        active_sessions: u64,
    },
    /// Full or incremental session snapshot from the node.
    #[serde(rename = "sessions.sync")]
    SessionsSync {
        /// Sessions to upsert for this node.
        sessions: Vec<SyncSessionItem>,
        /// When `true`, omits any previously synced sessions not listed here.
        #[serde(default)]
        full_snapshot: bool,
    },
    /// Requests opening (or deduplicating) a decision card.
    #[serde(rename = "decision.open")]
    DecisionOpen {
        /// Decision card specification.
        #[serde(flatten)]
        decision: Box<DecisionOpenPayload>,
    },
    /// Authoritative settlement for a previously opened decision card.
    #[serde(rename = "decision.settled")]
    DecisionSettled {
        /// Hub decision identifier, if known to the node.
        #[serde(default)]
        decision_id: Option<Uuid>,
        /// Node-local decision reference.
        external_ref: String,
        /// Resulting lifecycle status (`resolved`, `expired`, `superseded`, `canceled`).
        status: DecisionStatus,
        /// Authoritative settlement details.
        resolution: DecisionSettlement,
    },
    /// Outcome or response payload for a previously dispatched hub command.
    #[serde(rename = "command.result")]
    CommandResult {
        /// Hub command identifier.
        command_id: Uuid,
        /// Resulting status (`completed` or `failed`).
        status: String,
        /// Optional structured result payload.
        #[serde(default)]
        result: Option<Value>,
        /// Optional error message safe for display.
        #[serde(default)]
        error: Option<String>,
    },
    /// Real-time progress report during an in-place OTA node upgrade.
    #[serde(rename = "upgrade.status")]
    UpgradeStatus {
        /// Stage status (`downloading`, `verifying`, `restarting`, `failed`).
        status: String,
        /// Target version being installed.
        version: String,
        /// Optional safe diagnostic detail.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    /// Progress update for a running autonomy flywheel job.
    #[serde(rename = "autonomy.progress")]
    AutonomyJobProgress {
        /// Autonomy job identifier.
        job_id: Uuid,
        /// Human-readable progress summary.
        summary: String,
    },
    /// Completion report for an autonomy flywheel job.
    #[serde(rename = "autonomy.completed")]
    AutonomyJobCompleted {
        /// Autonomy job identifier.
        job_id: Uuid,
        /// Resulting status (`completed`, `failed`, or `awaiting_decision`).
        status: String,
        /// Human-readable outcome summary.
        summary: String,
        /// Optional structured result payload.
        #[serde(default)]
        result: Option<Value>,
    },
    /// Reconciles pending node-originated decisions matching `prefixes` against `active_external_refs`.
    #[serde(rename = "decisions.reconcile")]
    DecisionsReconcile {
        /// External reference prefixes covered by the authoritative poll (e.g. `orca-item:`).
        #[serde(default)]
        prefixes: Vec<String>,
        /// External references that remain open on the node right now.
        #[serde(default)]
        active_external_refs: Vec<String>,
    },
}

/// Frames sent from the hub to a connected node connector over `/v1/nodes/connect`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum NodeTunnelServerFrame {
    /// Forwards an owner's decision resolution to the owning node.
    #[serde(rename = "decision.resolve")]
    DecisionResolve {
        /// Hub decision identifier.
        decision_id: Uuid,
        /// Node-local decision reference.
        external_ref: String,
        /// Idempotent command request identifier.
        request_id: Uuid,
        /// Selected option identifier, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        option_id: Option<String>,
        /// Free-text response, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        free_text: Option<String>,
        /// Explicit approval boolean, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        approved: Option<bool>,
        /// Optional human-readable reason.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Dispatches a control command to the owning node.
    #[serde(rename = "command.dispatch")]
    CommandDispatch {
        /// Hub command identifier.
        command_id: Uuid,
        /// Command kind (`send_message`, `spawn_session`, or `fetch_messages`).
        kind: String,
        /// Target session identifier, when applicable.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        /// Command payload JSON object.
        payload: Value,
    },
    /// Keepalive ping sent by the hub.
    #[serde(rename = "ping")]
    Ping {
        /// Timestamp emitted by the hub.
        ts: Timestamp,
    },
    /// Keepalive pong sent by the hub.
    #[serde(rename = "pong")]
    Pong {
        /// Timestamp echoed by the hub.
        ts: Timestamp,
    },
    /// Pushes the latest compact global memory index for zero-latency `SessionStart` injection.
    #[serde(rename = "memory.snapshot")]
    MemorySnapshot {
        /// Maximum approved memory revision represented by `rendered_prefix`.
        revision: i64,
        /// Compact progressive markdown index ready for hook context injection.
        rendered_prefix: String,
    },
    /// Requests the node to download, verify SHA-256, atomically swap, and `execv` restart.
    #[serde(rename = "upgrade.node")]
    UpgradeNode {
        /// Target semantic version string.
        target_version: String,
        /// Hub-relative download path under `/v1/releases/download/...`.
        download_path: String,
        /// Expected lowercase hex SHA-256 digest of the artifact.
        sha256: String,
    },
    /// Broadcasts a mid-task upstream lineage drift alert for immediate hook injection.
    #[serde(rename = "lineage.drift")]
    LineageDrift {
        /// Session key impacted by the drift, if known (or empty for all active sessions).
        #[serde(default)]
        session_key: String,
        /// Drift alerts describing each changed document.
        alerts: Vec<crate::LineageDriftAlert>,
    },
    /// Dispatches an asynchronous autonomy flywheel job to an online node.
    #[serde(rename = "autonomy.run")]
    RunAutonomyJob {
        /// Autonomy job identifier.
        job_id: Uuid,
        /// Autonomy job kind (`review_council`, `idea_triage`, `idea_batch_execute`, `transcript_distill`).
        kind: String,
        /// Structured job payload JSON.
        payload: Value,
    },
    /// Pushes live server-driven runtime behavior policy to the connected node.
    #[serde(rename = "policy.snapshot")]
    PolicySnapshot {
        /// Clamped policy snapshot with monotonic revision and SHA-256.
        policy: crate::NodeRuntimePolicy,
    },
}

/// Kind of event emitted on the unified multi-host SSE stream `/v1/hub/events`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HubSseEventKind {
    /// Node connectivity, metadata, or revocation update.
    #[serde(rename = "node.updated")]
    NodeUpdated,
    /// Remote session snapshot update.
    #[serde(rename = "session.updated")]
    SessionUpdated,
    /// New pending decision card created.
    #[serde(rename = "decision.created")]
    DecisionCreated,
    /// Decision card status or settlement changed.
    #[serde(rename = "decision.updated")]
    DecisionUpdated,
    /// Remote command status changed.
    #[serde(rename = "command.updated")]
    CommandUpdated,
    /// Cursor gap or server restart; client must re-fetch REST snapshots.
    Reset,
    /// Sent when dynamic MCP catalog overrides are updated.
    #[serde(rename = "mcp.catalog_updated")]
    McpCatalogUpdated,
    /// Sent when `/v1/ui/bootstrap` configuration is updated.
    #[serde(rename = "ui.config_updated")]
    UiConfigUpdated,
    /// Sent when a hot web bundle has been swapped in and reload is available.
    #[serde(rename = "ui.reload_available")]
    UiReloadAvailable,
}

impl HubSseEventKind {
    /// Returns the SSE `event:` wire name for this kind.
    #[must_use]
    pub fn event_name(self) -> &'static str {
        match self {
            Self::NodeUpdated => "node.updated",
            Self::SessionUpdated => "session.updated",
            Self::DecisionCreated => "decision.created",
            Self::DecisionUpdated => "decision.updated",
            Self::CommandUpdated => "command.updated",
            Self::Reset => "reset",
            Self::McpCatalogUpdated => "mcp.catalog_updated",
            Self::UiConfigUpdated => "ui.config_updated",
            Self::UiReloadAvailable => "ui.reload_available",
        }
    }
}

/// Typed event envelope carried on `/v1/hub/events`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HubSseEvent {
    /// Opaque `<bootId>:<seq>` cursor assigned by the hub.
    pub id: String,
    /// Event kind.
    pub kind: HubSseEventKind,
    /// Associated node identifier, if applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<Uuid>,
    /// Associated JSON payload for this event.
    pub data: Value,
}

/// Kind tag carried in opaque multi-host push notification locators.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum PushNotificationKind {
    /// A new decision card requires owner attention.
    DecisionRequired,
    /// A remote session finished successfully.
    SessionCompleted,
    /// A remote session terminated with a failure.
    SessionFailed,
}

impl PushNotificationKind {
    /// Returns the canonical wire string representation.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DecisionRequired => "decision_required",
            Self::SessionCompleted => "session_completed",
            Self::SessionFailed => "session_failed",
        }
    }
}

/// Version metadata and OTA update discovery payload returned by `GET /v1/version`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HubVersionResponse {
    /// Running hub server crate version.
    pub server_version: String,
    /// Wire protocol version supported by this hub.
    pub protocol_version: u32,
    /// Deterministic build hash for the served Web Console assets.
    pub ui_build_id: String,
    /// Latest node connector version advertised by the hub release mirror, if present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_node_version: Option<String>,
    /// Latest Android APK `versionCode` advertised by the hub release mirror.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub android_latest_version_code: Option<u32>,
    /// Latest Android APK `versionName` advertised by the hub release mirror.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub android_latest_version_name: Option<String>,
    /// Expected lowercase hex SHA-256 digest for the Android APK artifact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub android_apk_sha256: Option<String>,
    /// Hub-relative download path for the Android APK artifact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub android_apk_download_path: Option<String>,
    /// Optional human-readable release notes summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_notes: Option<String>,
}

/// Single downloadable release artifact hosted by the hub release mirror.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseArtifactEntry {
    /// Filename stored under `<releases_dir>/` (restricted to `[A-Za-z0-9._-]+`).
    pub name: String,
    /// Optional platform target (`aarch64-apple-darwin`, `x86_64-unknown-linux-musl`, `android-nogms-apk`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// Semantic version of this artifact.
    pub version: String,
    /// Lowercase hex SHA-256 digest of the artifact file.
    pub sha256: String,
    /// File size in bytes.
    #[serde(default)]
    pub size_bytes: u64,
}

/// Manifest describing release artifacts hosted under `<releases_dir>/manifest.json`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseManifest {
    /// Release version string.
    #[serde(default)]
    pub version: String,
    /// Optional human-readable release notes summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_notes: Option<String>,
    /// Optional Android `versionCode` corresponding to the `android-nogms-apk` artifact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub android_version_code: Option<u32>,
    /// Hosted artifacts available for verified download.
    #[serde(default)]
    pub artifacts: Vec<ReleaseArtifactEntry>,
}

/// Owner request to trigger an in-place OTA upgrade on one or all connected nodes.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NodeUpgradeRequest {
    /// Optional target version override; defaults to the manifest version.
    #[serde(default)]
    pub target_version: Option<String>,
}

/// Outcome of dispatching an OTA upgrade command to one or more online nodes.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NodeUpgradeDispatchResponse {
    /// Node identifiers that received an `upgrade.node` WebSocket command.
    pub dispatched_node_ids: Vec<Uuid>,
    /// Version dispatched to those nodes.
    pub target_version: String,
}
