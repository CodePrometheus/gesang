//! Contracts for the owner-governed global memory hub (`SQLite + FTS5 + ApprovalFreeze`).

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{DecisionCardView, timestamp};

/// Lifecycle state of a memory record.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MemoryStatus {
    /// Proposed by an owner or node; awaits mobile `approval_freeze` confirmation.
    Candidate,
    /// Explicitly approved by the owner and eligible for snapshot prefix injection and search.
    Approved,
    /// Replaced by a newer approved memory via `supersedes_memory_id`.
    Superseded,
    /// Rejected during approval or revoked by the owner.
    Revoked,
}

impl MemoryStatus {
    /// Returns the canonical lowercase string persisted in SQLite.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Candidate => "candidate",
            Self::Approved => "approved",
            Self::Superseded => "superseded",
            Self::Revoked => "revoked",
        }
    }

    /// Parses a persisted status string into [`MemoryStatus`].
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "candidate" => Some(Self::Candidate),
            "approved" => Some(Self::Approved),
            "superseded" => Some(Self::Superseded),
            "revoked" => Some(Self::Revoked),
            _ => None,
        }
    }
}

/// Classification of a durable global memory entry.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MemoryCategory {
    /// Hard operational rule or constraint.
    Rule,
    /// Owner preference for style, tools, or defaults.
    Preference,
    /// Known pitfall or lesson learned from a past failure.
    Pitfall,
    /// Durable architecture or product decision.
    Decision,
}

impl MemoryCategory {
    /// Returns the canonical lowercase string persisted in SQLite.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rule => "rule",
            Self::Preference => "preference",
            Self::Pitfall => "pitfall",
            Self::Decision => "decision",
        }
    }

    /// Parses a persisted category string into [`MemoryCategory`].
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "rule" => Some(Self::Rule),
            "preference" => Some(Self::Preference),
            "pitfall" => Some(Self::Pitfall),
            "decision" => Some(Self::Decision),
            _ => None,
        }
    }
}

/// Persisted owner-scoped memory entry.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MemoryRecord {
    /// Stable memory identifier.
    pub memory_id: Uuid,
    /// Owning user identifier.
    pub owner_id: Uuid,
    /// Memory classification.
    pub category: MemoryCategory,
    /// Scope tag (defaults to `"global"`).
    pub scope: String,
    /// Short human-readable title.
    pub title: String,
    /// Full memory content.
    pub body: String,
    /// Current approval lifecycle state.
    pub status: MemoryStatus,
    /// Monotonic revision incremented on lifecycle transitions.
    pub revision: i64,
    /// Node that proposed this memory, if proposed via a node credential.
    pub source_node_id: Option<Uuid>,
    /// Optional source session identifier.
    pub source_session_id: Option<String>,
    /// Older memory that becomes `superseded` when this memory is approved.
    pub supersedes_memory_id: Option<Uuid>,
    /// Associated `approval_freeze` decision card identifier, if created.
    pub decision_id: Option<Uuid>,
    /// Creation timestamp.
    #[serde(serialize_with = "timestamp::serialize")]
    pub created_at: Timestamp,
    /// Last update timestamp.
    #[serde(serialize_with = "timestamp::serialize")]
    pub updated_at: Timestamp,
    /// Approval timestamp, when approved.
    #[serde(serialize_with = "timestamp::serialize_optional")]
    pub approved_at: Option<Timestamp>,
    /// Revocation or rejection timestamp, when revoked.
    #[serde(serialize_with = "timestamp::serialize_optional")]
    pub revoked_at: Option<Timestamp>,
    /// Bi-temporal start timestamp indicating when this memory became effective.
    #[serde(default, serialize_with = "timestamp::serialize_optional")]
    pub valid_at: Option<Timestamp>,
    /// Bi-temporal end timestamp indicating when this memory stopped being effective.
    #[serde(default, serialize_with = "timestamp::serialize_optional")]
    pub invalid_at: Option<Timestamp>,
}

/// Request payload for `POST /v1/memory/propose`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProposeMemoryRequest {
    /// Memory classification.
    pub category: MemoryCategory,
    /// Optional scope tag; defaults to `"global"` when omitted or blank.
    #[serde(default)]
    pub scope: Option<String>,
    /// Concise memory title (maximum 200 characters).
    pub title: String,
    /// Full memory body (maximum 8,192 characters).
    pub body: String,
    /// Optional source session identifier for audit context.
    #[serde(default)]
    pub source_session_id: Option<String>,
    /// Optional older memory owned by the same owner to supersede upon approval.
    #[serde(default)]
    pub supersedes_memory_id: Option<Uuid>,
}

/// Response returned by `POST /v1/memory/propose`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProposeMemoryResponse {
    /// Newly created `candidate` memory record.
    pub memory: MemoryRecord,
    /// Associated pending `approval_freeze` decision card.
    pub decision: DecisionCardView,
}

/// Rendering mode for `GET /v1/memory/snapshot`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MemorySnapshotMode {
    /// Full append-only markdown bodies constrained by `maxTokens`.
    #[default]
    Full,
    /// Compact single-line progressive index constrained by `maxChars`.
    Compact,
}

impl MemorySnapshotMode {
    /// Parses a query string mode value (`"full"` or `"compact"`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "full" => Some(Self::Full),
            "compact" => Some(Self::Compact),
            _ => None,
        }
    }
}

/// Request payload for `POST /v1/memory/batch`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BatchGetMemoriesRequest {
    /// Memory identifiers to retrieve (maximum 50 per request).
    pub ids: Vec<Uuid>,
}

/// Deterministic append-only prefix snapshot of approved memories.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MemorySnapshotResponse {
    /// Maximum revision across included approved memories (`0` when empty).
    pub revision: i64,
    /// Conservative token estimate of `rendered_prefix`.
    pub estimated_tokens: u64,
    /// Effective token budget applied to this snapshot.
    pub max_tokens: u64,
    /// Whether additional approved memories were omitted due to budget limits.
    pub truncated: bool,
    /// Number of approved memories omitted from `rendered_prefix`.
    #[serde(default)]
    pub omitted_count: u64,
    /// Character count of `rendered_prefix`.
    #[serde(default)]
    pub rendered_chars: u64,
    /// Approved memories included in `rendered_prefix` in deterministic order.
    pub memories: Vec<MemoryRecord>,
    /// Pre-rendered markdown prefix suitable for prompt-cache injection.
    pub rendered_prefix: String,
}

/// Request payload for `POST /v1/memory/distill`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DistillMemoriesRequest {
    /// Optional cap on candidates proposed in this run (clamped to `1..=10`).
    #[serde(default)]
    pub max_candidates: Option<u64>,
    /// Optional lookback window in hours when no prior watermark exists.
    #[serde(default)]
    pub lookback_hours: Option<u64>,
}

/// Summary returned by `POST /v1/memory/distill`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DistillMemoriesResponse {
    /// Durable run identifier recorded in `gesang_rsi_runs`.
    pub run_id: Uuid,
    /// Number of settled non-freeze decisions scanned after the previous watermark.
    pub decisions_scanned: u64,
    /// Number of candidate memories proposed in this run.
    pub candidates_proposed: u64,
    /// Number of detected patterns skipped due to existing approved or candidate duplicates.
    pub skipped_duplicates: u64,
    /// Remaining weekly automatic candidate budget after this run.
    pub weekly_remaining: u64,
    /// New watermark timestamp in microseconds since Unix epoch.
    pub watermark_micros: i64,
    /// Newly proposed candidate memories and their `approval_freeze` decisions.
    pub proposed: Vec<ProposeMemoryResponse>,
}

/// Ranked FTS5 search match over approved memories.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MemorySearchHit {
    /// Matched approved memory record.
    pub memory: MemoryRecord,
    /// SQLite FTS5 `bm25(...)` relevance score (lower is better).
    pub rank: f64,
    /// Highlighted snippet produced by FTS5 `snippet(...)`.
    pub snippet: String,
}
