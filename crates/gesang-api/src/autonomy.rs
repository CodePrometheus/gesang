//! Contracts for the Wave V1-4 autonomy flywheel: async jobs, review council, quick ideas,
//! batch dispatch, and nightly transcript distillation.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::timestamp;

/// Kind of asynchronous autonomy job executed on a connected `gesang-node`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AutonomyJobKind {
    /// Multi-lens review council on a Lineage `spec` or `plan`.
    ReviewCouncil,
    /// Classification and sizing of a raw one-line Quick Idea.
    IdeaTriage,
    /// Batched execution of up to 5 small ideas or 1 large isolated worktree idea.
    IdeaBatchExecute,
    /// Incremental nightly scan of local agent transcripts for candidate rules/ideas.
    TranscriptDistill,
}

impl AutonomyJobKind {
    /// Returns the lowercase wire/database representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReviewCouncil => "review_council",
            Self::IdeaTriage => "idea_triage",
            Self::IdeaBatchExecute => "idea_batch_execute",
            Self::TranscriptDistill => "transcript_distill",
        }
    }

    /// Parses a job kind string.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "review_council" => Some(Self::ReviewCouncil),
            "idea_triage" => Some(Self::IdeaTriage),
            "idea_batch_execute" => Some(Self::IdeaBatchExecute),
            "transcript_distill" => Some(Self::TranscriptDistill),
            _ => None,
        }
    }
}

/// Lifecycle state of an asynchronous autonomy job.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AutonomyJobStatus {
    /// Persisted and waiting for node pickup.
    Queued,
    /// Currently running on a node.
    Running,
    /// Finished successfully.
    Completed,
    /// Failed with a human-readable summary.
    Failed,
    /// Emitted human decision cards awaiting owner confirmation.
    AwaitingDecision,
}

impl AutonomyJobStatus {
    /// Returns the lowercase database representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::AwaitingDecision => "awaiting_decision",
        }
    }

    /// Parses a job status string.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "queued" => Some(Self::Queued),
            "running" => Some(Self::Running),
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            "awaiting_decision" => Some(Self::AwaitingDecision),
            _ => None,
        }
    }
}

/// Public record representing an autonomy job.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AutonomyJobRecord {
    /// Job identifier.
    pub job_id: Uuid,
    /// Owning user identifier.
    pub owner_id: Uuid,
    /// Assigned node identifier, if dispatched.
    pub node_id: Option<Uuid>,
    /// Autonomy job kind.
    pub kind: AutonomyJobKind,
    /// Current lifecycle state.
    pub status: AutonomyJobStatus,
    /// Optional target document or batch identifier.
    pub target_ref: Option<String>,
    /// Human-readable outcome or progress summary.
    pub result_summary: Option<String>,
    /// Creation timestamp.
    #[serde(serialize_with = "timestamp::serialize")]
    pub created_at: Timestamp,
    /// Last update timestamp.
    #[serde(serialize_with = "timestamp::serialize")]
    pub updated_at: Timestamp,
}

/// Triage category of a Quick Idea.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum QuickIdeaCategory {
    /// Bug fix.
    Bug,
    /// New capability or enhancement.
    Feature,
    /// Code or architecture cleanup.
    Refactor,
    /// Documentation update.
    Docs,
}

impl QuickIdeaCategory {
    /// Returns the lowercase wire/database representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Bug => "bug",
            Self::Feature => "feature",
            Self::Refactor => "refactor",
            Self::Docs => "docs",
        }
    }

    /// Parses a category string.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "bug" => Some(Self::Bug),
            "feature" => Some(Self::Feature),
            "refactor" => Some(Self::Refactor),
            "docs" => Some(Self::Docs),
            _ => None,
        }
    }
}

/// Triage sizing bucket controlling batch vs isolated worktree dispatch.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum QuickIdeaSize {
    /// Eligible for batching (up to 5 small ideas per repo in one session).
    Small,
    /// Gets its own isolated worktree session linked to a `spec -> plan` chain.
    Large,
}

impl QuickIdeaSize {
    /// Returns the lowercase wire/database representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Small => "small",
            Self::Large => "large",
        }
    }

    /// Parses a size bucket string.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "small" => Some(Self::Small),
            "large" => Some(Self::Large),
            _ => None,
        }
    }
}

/// Lifecycle state of a Quick Idea.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum QuickIdeaStatus {
    /// Captured and awaiting triage.
    Inbox,
    /// Currently being triaged by a connected node.
    Triaging,
    /// Sized as small and waiting to be grouped into a batch (up to 5).
    QueuedSmall,
    /// Dispatched to a coding session or batch worktree.
    Dispatched,
    /// Completed with human-readable verification proof.
    Done,
    /// Dismissed or superseded.
    Archived,
}

impl QuickIdeaStatus {
    /// Returns the lowercase database representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Inbox => "inbox",
            Self::Triaging => "triaging",
            Self::QueuedSmall => "queued_small",
            Self::Dispatched => "dispatched",
            Self::Done => "done",
            Self::Archived => "archived",
        }
    }

    /// Parses a status string.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "inbox" => Some(Self::Inbox),
            "triaging" => Some(Self::Triaging),
            "queued_small" => Some(Self::QueuedSmall),
            "dispatched" => Some(Self::Dispatched),
            "done" => Some(Self::Done),
            "archived" => Some(Self::Archived),
            _ => None,
        }
    }
}

/// Public record representing a Quick Idea captured from Web, Android, or CLI.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct QuickIdeaRecord {
    /// Idea identifier.
    pub idea_id: Uuid,
    /// Owning user identifier.
    pub owner_id: Uuid,
    /// Original one-line idea text.
    pub raw_text: String,
    /// Current lifecycle state.
    pub status: QuickIdeaStatus,
    /// Optional target repository hint.
    pub repo_hint: Option<String>,
    /// Classified category, when triaged.
    pub category: Option<QuickIdeaCategory>,
    /// Classified size bucket, when triaged.
    pub size_bucket: Option<QuickIdeaSize>,
    /// Batch identifier when grouped with other small tasks.
    pub batch_id: Option<String>,
    /// Linked Lineage document identifier, if created.
    pub lineage_doc_id: Option<Uuid>,
    /// Remote session identifier executing this idea or batch.
    pub session_id: Option<String>,
    /// Human-readable verification proof recorded on completion.
    pub proof_summary: Option<String>,
    /// Creation timestamp.
    #[serde(serialize_with = "timestamp::serialize")]
    pub created_at: Timestamp,
    /// Last update timestamp.
    #[serde(serialize_with = "timestamp::serialize")]
    pub updated_at: Timestamp,
}

/// Request payload for `POST /v1/ideas`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateQuickIdeaRequest {
    /// Concise one-line idea or bug description.
    pub raw_text: String,
    /// Optional repository hint.
    #[serde(default)]
    pub repo_hint: Option<String>,
    /// Optional preferred online node identifier for triage.
    #[serde(default)]
    pub preferred_node_id: Option<Uuid>,
}

/// Request payload for `POST /v1/ideas/dispatch-batch`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DispatchIdeaBatchRequest {
    /// Optional repository hint filter.
    #[serde(default)]
    pub repo_hint: Option<String>,
    /// Optional explicit idea IDs to dispatch.
    #[serde(default)]
    pub idea_ids: Vec<Uuid>,
    /// Maximum small tasks per batch (capped at 5).
    #[serde(default = "default_batch_size")]
    pub max_batch_size: usize,
}

fn default_batch_size() -> usize {
    5
}

/// Result of dispatching a small-task batch or isolated large idea.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DispatchIdeaBatchResponse {
    /// Generated batch identifier.
    pub batch_id: String,
    /// Enqueued autonomy job identifier.
    pub job_id: Uuid,
    /// Ideas included in this dispatch.
    pub dispatched_ideas: Vec<QuickIdeaRecord>,
    /// Whether this dispatch used a shared small-task batch (`false` for isolated large worktree).
    pub batched: bool,
}
