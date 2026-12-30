//! Versioned HTTP/JSON and SSE contracts for the `/engine/v1/*` thin bridge.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use uuid::Uuid;

/// Protocol version implemented by `/engine/v1/*`.
pub const ENGINE_PROTOCOL_VERSION: u32 = 1;

/// Health response returned by `GET /engine/v1/health`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EngineHealth {
    /// Indicates whether the engine HTTP bridge is ready.
    pub ok: bool,
    /// Protocol version spoken by this engine instance.
    pub protocol_version: u32,
    /// Owner identifier bound to this engine instance.
    pub owner: String,
    /// Unique identifier generated on each engine process boot.
    pub boot_id: String,
}

/// Wake projection returned by `GET /engine/v1/wake`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EngineWake {
    /// Whether the engine currently has active background work.
    pub active: bool,
    /// Next wake deadline in exact Unix milliseconds, if scheduled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<i64>,
}

/// Host delegation reference embedded in a goal snapshot response.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GoalGrant {
    /// Stable delegation identifier.
    pub id: String,
    /// Monotonic delegation revision.
    pub version: u64,
}

/// Strict host delegation reference accepted in request payloads.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GoalGrantInput {
    /// Stable delegation identifier.
    pub id: String,
    /// Monotonic delegation revision (must be >= 1).
    pub version: u64,
}

impl GoalGrantInput {
    /// Converts into the response-tolerant representation.
    #[must_use]
    pub fn into_grant(self) -> GoalGrant {
        GoalGrant {
            id: self.id,
            version: self.version,
        }
    }
}

/// Immutable terminal goal source referenced by a continuation request.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GoalContinuation {
    /// Source terminal goal identifier.
    pub goal_id: String,
    /// Expected version of the source terminal goal.
    pub expected_version: u64,
}

/// Explicit model selection (`provider` and `modelId`).
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GoalModelRef {
    /// Provider identifier.
    pub provider: String,
    /// Model identifier within the provider.
    pub model_id: String,
}

/// Response-tolerant model reference.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ModelRef {
    /// Provider identifier.
    pub provider: String,
    /// Model identifier within the provider.
    pub model_id: String,
}

/// Owner command sent inside [`EngineCommand`] to `POST /engine/v1/commands`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", deny_unknown_fields)]
pub enum GoalCommand {
    /// Submit a new goal or continuation.
    #[serde(rename = "goal.submit", rename_all = "camelCase")]
    Submit {
        /// Natural-language objective text.
        objective: String,
        /// Explicit completion criteria (empty allows fast-path completion when eligible).
        completion_criteria: Vec<String>,
        /// Active task grant authorizing execution.
        grant: GoalGrantInput,
        /// Optional terminal goal to continue from.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        continuation: Option<GoalContinuation>,
        /// Optional explicit model override.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<GoalModelRef>,
        /// Force full reviewer verification even when completion criteria are empty.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        require_review: Option<bool>,
    },
    /// Deliver additional user input (or answer a waiting question) for an existing goal.
    #[serde(rename = "goal.input", rename_all = "camelCase")]
    Input {
        /// Target goal identifier.
        goal_id: String,
        /// Expected goal version for optimistic concurrency control.
        expected_version: u64,
        /// User message text.
        text: String,
        /// Persisted question identifier when replying to a wait prompt.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        question_id: Option<String>,
        /// Optional replacement task grant.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        grant: Option<GoalGrantInput>,
    },
    /// Request stopping an active goal at its expected version.
    #[serde(rename = "goal.stop", rename_all = "camelCase")]
    Stop {
        /// Target goal identifier.
        goal_id: String,
        /// Expected goal version for optimistic concurrency control.
        expected_version: u64,
    },
}

impl GoalCommand {
    /// Constructs a `goal.submit` command with default options.
    #[must_use]
    pub fn submit(objective: String, completion_criteria: Vec<String>, grant: GoalGrant) -> Self {
        Self::Submit {
            objective,
            completion_criteria,
            grant: GoalGrantInput {
                id: grant.id,
                version: grant.version,
            },
            continuation: None,
            model: None,
            require_review: None,
        }
    }

    /// Constructs a `goal.submit` command continuing from a terminal goal.
    #[must_use]
    pub fn continue_goal(
        objective: String,
        completion_criteria: Vec<String>,
        grant: GoalGrant,
        continuation: GoalContinuation,
    ) -> Self {
        Self::Submit {
            objective,
            completion_criteria,
            grant: GoalGrantInput {
                id: grant.id,
                version: grant.version,
            },
            continuation: Some(continuation),
            model: None,
            require_review: None,
        }
    }

    /// Validates command invariants before submission or persistence.
    pub fn validate(&self) -> Result<(), &'static str> {
        match self {
            Self::Submit {
                objective,
                completion_criteria,
                grant,
                continuation,
                model,
                require_review: _,
            } => {
                if objective.trim().is_empty() {
                    return Err("objective must contain text");
                }
                if completion_criteria.iter().any(|c| c.trim().is_empty()) {
                    return Err("completion criteria must contain text");
                }
                if grant.id.trim().is_empty() || grant.version == 0 {
                    return Err("grant must have a non-empty id and positive version");
                }
                if let Some(cont) = continuation
                    && (cont.goal_id.trim().is_empty() || cont.expected_version == 0)
                {
                    return Err("continuation must have a non-empty goalId and positive version");
                }
                if let Some(m) = model
                    && (m.provider.trim().is_empty() || m.model_id.trim().is_empty())
                {
                    return Err("model reference must have non-empty provider and modelId");
                }
                Ok(())
            }
            Self::Input {
                goal_id,
                expected_version,
                text,
                question_id,
                grant,
            } => {
                if goal_id.trim().is_empty() || *expected_version == 0 {
                    return Err("input must have a non-empty goalId and positive expectedVersion");
                }
                if text.trim().is_empty() {
                    return Err("input text must contain text");
                }
                if let Some(q) = question_id
                    && q.trim().is_empty()
                {
                    return Err("questionId must not be empty");
                }
                if let Some(g) = grant
                    && (g.id.trim().is_empty() || g.version == 0)
                {
                    return Err("grant must have a non-empty id and positive version");
                }
                Ok(())
            }
            Self::Stop {
                goal_id,
                expected_version,
            } => {
                if goal_id.trim().is_empty() || *expected_version == 0 {
                    return Err("stop must have a non-empty goalId and positive expectedVersion");
                }
                Ok(())
            }
        }
    }
}

/// Versioned request envelope accepted by `POST /engine/v1/commands`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EngineCommand {
    /// Contract version (must be `1`).
    pub version: u32,
    /// Caller-generated stable idempotency key.
    pub request_id: String,
    /// Command payload.
    pub command: GoalCommand,
}

impl EngineCommand {
    /// Creates a version-1 [`EngineCommand`] envelope.
    #[must_use]
    pub fn new(request_id: String, command: GoalCommand) -> Self {
        Self {
            version: ENGINE_PROTOCOL_VERSION,
            request_id,
            command,
        }
    }

    /// Validates version, request ID, and inner command invariants.
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.version != ENGINE_PROTOCOL_VERSION {
            return Err("unsupported engine command version");
        }
        if self.request_id.trim().is_empty() {
            return Err("requestId must not be empty");
        }
        self.command.validate()
    }
}

/// Durable admission receipt returned by `POST /engine/v1/commands` and `GET /engine/v1/requests/{id}`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EngineReceipt {
    /// Contract version.
    pub version: u32,
    /// Original request identifier.
    pub request_id: String,
    /// Goal identifier bound to this request.
    pub goal_id: String,
    /// Goal version at durable admission.
    pub accepted_version: u64,
}

/// Execution-owned goal lifecycle status.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GoalStatus {
    /// Admitted but not yet executing.
    Accepted,
    /// Actively executing.
    Running,
    /// Waiting on owner input.
    WaitingUser,
    /// Waiting on delegated authorization.
    WaitingAuthorization,
    /// Waiting on a persisted timer or wake deadline.
    WaitingTime,
    /// Waiting on a dependency or runtime result.
    WaitingDependency,
    /// Stop requested; awaiting coordination boundary.
    Stopping,
    /// Completed and verified (or fast-path completed when eligible).
    Completed,
    /// Stopped cleanly.
    Stopped,
    /// Terminal failure.
    Failed,
}

/// Persisted wait metadata attached to a paused goal.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GoalWaiting {
    /// Human-readable reason for waiting.
    pub reason: String,
    /// Optional question identifier expected on reply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question_id: Option<String>,
    /// Optional wake deadline in Unix milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<f64>,
}

/// Verified workspace artifact reference embedded in goal evidence.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GoalArtifact {
    /// Workspace-relative artifact path.
    pub path: String,
    /// Hex-encoded SHA-256 digest.
    pub sha256: String,
}

/// Evidence item backing goal completion.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum GoalEvidence {
    /// Assistant answer entry supporting a criterion.
    Assistant {
        /// Zero-based criterion index.
        criterion: u64,
        /// Source durable conversation entry identifier.
        #[serde(rename = "entryId")]
        entry_id: u64,
    },
    /// Tool result entry supporting a criterion, optionally referencing an artifact.
    Tool {
        /// Zero-based criterion index.
        criterion: u64,
        /// Source durable conversation entry identifier.
        #[serde(rename = "entryId")]
        entry_id: u64,
        /// Optional verified artifact reference.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        artifact: Option<GoalArtifact>,
    },
}

impl GoalEvidence {
    /// Returns the zero-based criterion index.
    #[must_use]
    pub fn criterion(&self) -> u64 {
        match self {
            Self::Assistant { criterion, .. } | Self::Tool { criterion, .. } => *criterion,
        }
    }

    /// Returns the source conversation entry identifier.
    #[must_use]
    pub fn entry_id(&self) -> u64 {
        match self {
            Self::Assistant { entry_id, .. } | Self::Tool { entry_id, .. } => *entry_id,
        }
    }

    /// Returns the optional artifact reference on tool evidence.
    #[must_use]
    pub fn artifact(&self) -> Option<&GoalArtifact> {
        match self {
            Self::Assistant { .. } => None,
            Self::Tool { artifact, .. } => artifact.as_ref(),
        }
    }
}

/// Verified completion result attached to a completed goal.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GoalResult {
    /// Bounded completion summary.
    pub summary: String,
    /// Evidence entries proving completion.
    pub evidence: Vec<GoalEvidence>,
    /// Verification timestamp in Unix milliseconds.
    pub verified_at: f64,
}

/// Authoritative snapshot of one goal returned by `/engine/v1/goals/*`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GoalSnapshot {
    /// Stable goal identifier.
    pub goal_id: String,
    /// Backing conversation identifier.
    pub conversation_id: u64,
    /// Monotonic goal state version.
    pub version: u64,
    /// Original goal objective.
    pub objective: String,
    /// Explicit completion criteria.
    pub completion_criteria: Vec<String>,
    /// Current lifecycle status.
    pub status: GoalStatus,
    /// Delegation reference bound to this goal.
    pub grant: GoalGrant,
    /// Creation time in Unix milliseconds.
    pub created_at: f64,
    /// Last update time in Unix milliseconds.
    pub updated_at: f64,
    /// Current wait metadata when paused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting: Option<GoalWaiting>,
    /// Verified result when completed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<GoalResult>,
    /// Whether full reviewer verification was explicitly required.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_review: Option<bool>,
}

/// One cursor-paginated page of goal snapshots.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GoalPage {
    /// Goals returned on this page.
    pub goals: Vec<GoalSnapshot>,
    /// Opaque base64url cursor for the next page, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

/// Metadata for an immutable published goal artifact.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PublishedArtifact {
    /// Unique artifact identifier.
    pub artifact_id: Uuid,
    /// Owning goal identifier.
    pub goal_id: String,
    /// Originating execution operation identifier.
    pub operation_id: Uuid,
    /// Original file name.
    pub name: String,
    /// Lowercase hex-encoded SHA-256 digest.
    pub sha256: String,
    /// Exact artifact byte length.
    pub size_bytes: u64,
}

/// One base64url-encoded content page from `/engine/v1/goals/{goalId}/artifacts/{artifactId}`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactContentPage {
    /// Starting byte offset of this chunk.
    pub offset: u64,
    /// Base64url-encoded bytes (no padding).
    pub data: String,
    /// Offset of the next chunk, or `null` at EOF.
    pub next_offset: Option<u64>,
}

/// One durable transcript entry (`EntryRecord`) from `/engine/v1/conversations/{id}/entries`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptEntry {
    /// Monotonic entry identifier.
    pub id: u64,
    /// Owning conversation identifier.
    pub conversation_id: u64,
    /// Entry kind string.
    pub kind: String,
    /// Optional ordered model message payloads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<Vec<Value>>,
    /// Optional structured extension data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// One cursor-paginated page of durable transcript entries.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptPage {
    /// Returned transcript entries.
    pub entries: Vec<TranscriptEntry>,
    /// Opaque base64url cursor for the next page, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

/// Conversation identity wrapper inside [`ConversationView`].
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ConversationRef {
    /// Conversation identifier.
    pub id: u64,
}

/// Bounded conversation view exposed by `/v1/agents/{id}/goals/{goal_id}/conversation`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ConversationView {
    /// Conversation identity.
    pub conversation: ConversationRef,
    /// Materialized transcript entries.
    pub entries: Vec<TranscriptEntry>,
    /// Optional document map (such as `pi.live`).
    #[serde(default)]
    pub docs: BTreeMap<String, Value>,
    /// Optional boundary entry ID for older history pages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<u64>,
}

/// Conversation snapshot served by `/v1/agents/{id}/goals/{goal_id}/conversation`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ConversationState {
    /// Bounded transcript and live state view.
    pub view: ConversationView,
    /// Conversation mode (`read` or `full`).
    #[serde(default = "default_mode")]
    pub mode: String,
    /// Conversation display name.
    #[serde(default)]
    pub name: String,
    /// Submission status map.
    #[serde(default)]
    pub submissions: BTreeMap<String, Value>,
    /// Active shell command metadata, if any.
    #[serde(default)]
    pub running: Option<Value>,
}

fn default_mode() -> String {
    "read".into()
}

/// Payload for SSE event `conversation.live`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EngineConversationLive {
    /// Conversation identifier.
    pub conversation_id: u64,
    /// Current `pi.live` document value.
    pub live: Value,
}

/// Payload for SSE event `conversation.entry`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EngineConversationEntry {
    /// Conversation identifier.
    pub conversation_id: u64,
    /// Newly appended transcript entry.
    pub entry: TranscriptEntry,
}

/// Payload for SSE event `rsi.updated`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EngineRsiUpdated {
    /// Updated RSI layer version.
    pub version: u64,
}

/// Payload for SSE event `reset`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EngineResetEvent {
    /// Reason cursor replay could not continue (for example `cursor_expired`).
    pub reason: String,
    /// Current engine boot identifier.
    pub boot_id: String,
}

/// Decoded event frame from `GET /engine/v1/events`.
#[derive(Clone, Debug, PartialEq)]
pub struct EngineSseFrame {
    /// Monotonic `<bootId>:<seq>` cursor, absent on `reset` frames.
    pub id: Option<String>,
    /// Typed event payload.
    pub event: EngineSseEvent,
}

/// Typed event variants emitted by `GET /engine/v1/events`.
#[derive(Clone, Debug, PartialEq)]
pub enum EngineSseEvent {
    /// Updated authoritative goal snapshot (`event: goal.updated`).
    GoalUpdated(Box<GoalSnapshot>),
    /// Updated `pi.live` state (`event: conversation.live`).
    ConversationLive(EngineConversationLive),
    /// Newly committed transcript entry (`event: conversation.entry`).
    ConversationEntry(EngineConversationEntry),
    /// Cloud RSI state change (`event: rsi.updated`).
    RsiUpdated(EngineRsiUpdated),
    /// Cursor expired or engine restarted (`event: reset`).
    Reset(EngineResetEvent),
}

impl EngineSseEvent {
    /// Returns the wire SSE `event:` name.
    #[must_use]
    pub fn event_name(&self) -> &'static str {
        match self {
            Self::GoalUpdated(_) => "goal.updated",
            Self::ConversationLive(_) => "conversation.live",
            Self::ConversationEntry(_) => "conversation.entry",
            Self::RsiUpdated(_) => "rsi.updated",
            Self::Reset(_) => "reset",
        }
    }
}

/// Standing summary for the owner's cloud RSI loop.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LoopStanding {
    /// Active layer version number.
    pub version: u64,
    /// Number of active adopted changes.
    pub in_use: u64,
    /// Number of archived changes.
    pub archived: u64,
    /// Known correction kinds.
    pub kinds: u64,
    /// Recurring correction kinds.
    pub recurring: u64,
    /// Shelved kinds.
    pub shelved: u64,
    /// Pending correction prompts.
    pub corrections: u64,
    /// Held candidate count.
    pub held: u64,
    /// Total USD spent in the current window.
    pub spent_usd: f64,
    /// Configured weekly budget in USD, if any.
    #[serde(default)]
    pub weekly_budget_usd: Option<f64>,
}

/// One adopted or archived RSI change.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LoopChange {
    /// Stable change identifier.
    pub id: String,
    /// Source timestamp string.
    pub added: String,
    /// Extensible change kind.
    pub kind: String,
    /// Whether this change has been archived.
    pub archived: bool,
    /// Human-readable description of the change.
    pub text: String,
}

/// One recurring correction kind awaiting owner policy.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CorrectionKind {
    /// Stable correction kind key.
    pub key: String,
    /// Number of sessions exhibiting this correction.
    pub sessions: u64,
    /// Example excerpts supplied by the engine.
    pub examples: Vec<String>,
}

/// One held RSI candidate awaiting owner approval.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HeldChange {
    /// Stable candidate identifier.
    pub id: String,
    /// Failure or audit trigger.
    pub failure: String,
    /// Candidate kind.
    pub kind: String,
    /// Optional target skill name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill: Option<String>,
    /// Proposed change text.
    pub text: String,
    /// Expected improvement prediction.
    pub prediction: String,
    /// Audit reasons requiring review.
    pub reasons: Vec<String>,
}

/// Current RSI loop configuration.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LoopSettings {
    /// Weekly evaluation budget in USD (`null` disables automatic runs).
    pub weekly_budget_usd: Option<f64>,
    /// Regular model reference (`provider/model`).
    pub regular_model: Option<String>,
    /// Strong model reference (`provider/model`).
    pub strong_model: Option<String>,
    /// Require explicit owner approval before evaluating held candidates.
    pub hold_for_review: bool,
}

/// Partial nullable patch accepted by `PUT /engine/v1/rsi/settings`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LoopSettingsPatch {
    /// Set, clear (`null`), or leave unchanged (omitted).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_double_option"
    )]
    pub weekly_budget_usd: Option<Option<f64>>,
    /// Set, clear (`null`), or leave unchanged (omitted).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_double_option"
    )]
    pub regular_model: Option<Option<String>>,
    /// Set, clear (`null`), or leave unchanged (omitted).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_double_option"
    )]
    pub strong_model: Option<Option<String>>,
    /// Toggle manual review gate when provided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold_for_review: Option<bool>,
}

fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Deserialize::deserialize(deserializer).map(Some)
}

/// Aggregate response returned by `GET /engine/v1/rsi/summary`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RsiSummary {
    /// Whether cloud RSI is enabled on this engine instance.
    pub enabled: bool,
    /// Standing summary when enabled.
    pub standing: Option<LoopStanding>,
    /// Current settings when enabled.
    pub settings: Option<LoopSettings>,
    /// Adopted and archived changes.
    pub changes: Vec<LoopChange>,
    /// Pending correction prompts.
    pub corrections: Vec<CorrectionKind>,
    /// Held candidates awaiting decision.
    pub held: Vec<HeldChange>,
}

/// Response returned by `POST /engine/v1/rsi/evolve` (`202 Accepted`).
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RsiEvolveResult {
    /// Whether an evolution round was started.
    pub started: bool,
    /// Machine-readable reason when `started` is `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// One model entry returned by `/engine/v1/models/catalog`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ModelChoice {
    /// Provider identifier.
    pub provider: String,
    /// Model identifier within the provider.
    pub model_id: String,
    /// Human-readable model name.
    pub name: String,
    /// Context window token count.
    pub context_window: f64,
    /// Whether image inputs are supported.
    pub images: bool,
    /// Supported thinking/reasoning levels.
    pub thinking_levels: Vec<String>,
}

/// Personal model support descriptor in `/engine/v1/models/catalog`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PersonalModelsInfo {
    /// Whether personal model credentials are enabled.
    pub enabled: bool,
    /// Provider identifiers currently holding a personal credential.
    pub providers: Vec<String>,
}

/// Catalog response returned by `GET /engine/v1/models/catalog`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EngineModelCatalog {
    /// Available models.
    pub models: Vec<ModelChoice>,
    /// Personal model availability and configured providers.
    pub personal_models: PersonalModelsInfo,
}

/// Model choices response exposed on `GET /v1/agents/{id}/models`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ModelChoices {
    /// Available models.
    pub models: Vec<ModelChoice>,
    /// Currently selected default model, if any.
    pub current: Option<ModelRef>,
}

/// One configured provider login method.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ModelLoginWay {
    /// Credential kind (`api_key` or `oauth`).
    #[serde(rename = "type")]
    pub kind: String,
    /// Display name.
    pub name: String,
    /// Whether backed by a subscription.
    pub subscription: bool,
}

/// One provider entry in model settings.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ModelProviderEntry {
    /// Provider identifier.
    pub id: String,
    /// Provider display name.
    pub name: String,
    /// Supported sign-in methods.
    pub ways: Vec<ModelLoginWay>,
    /// Hosts contacted by this provider.
    pub hosts: Vec<String>,
}

/// One stored provider credential descriptor (never includes secret material).
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ModelCredentialInfo {
    /// Provider identifier.
    pub provider: String,
    /// Credential kind (`api_key` or `oauth`).
    #[serde(rename = "type")]
    pub kind: String,
}

/// Snapshot of model connections exposed on `GET /v1/agents/{id}/model-settings`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ModelSettingsSnapshot {
    /// Known providers.
    pub providers: Vec<ModelProviderEntry>,
    /// Configured credentials (metadata only).
    pub credentials: Vec<ModelCredentialInfo>,
    /// Available models.
    pub models: Vec<ModelChoice>,
    /// Active execution model.
    pub execution: Option<ModelRef>,
    /// Active review model.
    pub review: Option<ModelRef>,
}

/// Request sent to `POST /engine/v1/models/personal/claim`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PersonalModelClaimRequest {
    /// Single-use staged credential operation identifier.
    pub operation_id: String,
}

/// Response returned by `POST /engine/v1/models/personal/claim`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PersonalModelClaimResponse {
    /// Outcome status (`applied` or `unchanged`).
    pub status: String,
}

/// Request body sent to `PUT /engine/v1/mcp/{name}`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct McpServerConfig {
    /// MCP server HTTP endpoint URL.
    pub url: String,
    /// Optional request headers forwarded to the MCP server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<BTreeMap<String, String>>,
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn engine_command_rejects_unknown_fields_and_supports_require_review() {
        let valid = json!({
            "version": 1,
            "requestId": "req-1",
            "command": {
                "kind": "goal.submit",
                "objective": "Ship feature",
                "completionCriteria": [],
                "grant": { "id": "g-1", "version": 1 },
                "requireReview": true
            }
        });
        let cmd: EngineCommand = serde_json::from_value(valid).unwrap();
        assert!(cmd.validate().is_ok());
        assert!(matches!(
            cmd.command,
            GoalCommand::Submit {
                require_review: Some(true),
                ..
            }
        ));

        let unknown = json!({
            "version": 1,
            "requestId": "req-1",
            "extra": true,
            "command": {
                "kind": "goal.stop",
                "goalId": "g-1",
                "expectedVersion": 1
            }
        });
        assert!(serde_json::from_value::<EngineCommand>(unknown).is_err());

        let unknown_nested = json!({
            "version": 1,
            "requestId": "req-1",
            "command": {
                "kind": "goal.submit",
                "objective": "Hi",
                "completionCriteria": [],
                "grant": { "id": "g-1", "version": 1, "bogus": 1 }
            }
        });
        assert!(serde_json::from_value::<EngineCommand>(unknown_nested).is_err());
    }

    #[test]
    fn engine_responses_ignore_unknown_fields() {
        let health: EngineHealth = serde_json::from_value(json!({
            "ok": true,
            "protocolVersion": 1,
            "owner": "owner-1",
            "bootId": "boot-1",
            "futureField": "ignored"
        }))
        .unwrap();
        assert!(health.ok);

        let snap: GoalSnapshot = serde_json::from_value(json!({
            "goalId": "g-1",
            "conversationId": 1,
            "version": 2,
            "objective": "Hello",
            "completionCriteria": [],
            "status": "completed",
            "grant": { "id": "grant-1", "version": 1, "futureGrantField": true },
            "createdAt": 1000,
            "updatedAt": 2000,
            "requireReview": false,
            "futureSnapshotField": 42
        }))
        .unwrap();
        assert_eq!(snap.require_review, Some(false));
    }

    #[test]
    fn loop_settings_patch_distinguishes_omitted_and_null_and_rejects_unknown_fields() {
        let patch: LoopSettingsPatch = serde_json::from_value(json!({
            "weeklyBudgetUsd": null,
            "holdForReview": true
        }))
        .unwrap();
        assert_eq!(patch.weekly_budget_usd, Some(None));
        assert_eq!(patch.regular_model, None);
        assert_eq!(patch.hold_for_review, Some(true));

        assert!(serde_json::from_value::<LoopSettingsPatch>(json!({"unknown": 1})).is_err());
    }
}
