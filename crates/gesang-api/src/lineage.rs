//! Wire contracts for lineage document DAGs and hard drift control.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{DecisionCardView, timestamp};

/// Document stage in an upstream-to-downstream lineage DAG.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LineageDocKind {
    /// Root problem framing or product idea.
    Idea,
    /// Formal specification derived from an idea or parent spec.
    Spec,
    /// Execution plan derived from a spec or idea.
    Plan,
    /// Implementation change record derived from a plan or spec.
    Pr,
}

impl LineageDocKind {
    /// Returns the canonical lowercase string persisted in SQLite.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idea => "idea",
            Self::Spec => "spec",
            Self::Plan => "plan",
            Self::Pr => "pr",
        }
    }

    /// Parses a persisted kind string into [`LineageDocKind`].
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "idea" => Some(Self::Idea),
            "spec" => Some(Self::Spec),
            "plan" => Some(Self::Plan),
            "pr" => Some(Self::Pr),
            _ => None,
        }
    }
}

/// Approval lifecycle state of a lineage document.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LineageDocStatus {
    /// Editable working document; cannot be used as a frozen parent for new children.
    Draft,
    /// Approved by the owner and locked at its current revision and SHA-256 hash.
    Frozen,
    /// Replaced by a newer document revision.
    Superseded,
    /// Retired from active lineage traversal.
    Archived,
}

impl LineageDocStatus {
    /// Returns the canonical lowercase string persisted in SQLite.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Frozen => "frozen",
            Self::Superseded => "superseded",
            Self::Archived => "archived",
        }
    }

    /// Parses a persisted status string into [`LineageDocStatus`].
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "draft" => Some(Self::Draft),
            "frozen" => Some(Self::Frozen),
            "superseded" => Some(Self::Superseded),
            "archived" => Some(Self::Archived),
            _ => None,
        }
    }
}

/// Persisted owner-scoped lineage document with live computed drift state.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LineageDocRecord {
    /// Stable document identifier.
    pub doc_id: Uuid,
    /// Owning user identifier.
    pub owner_id: Uuid,
    /// Optional upstream parent document identifier (`None` for root ideas).
    pub parent_doc_id: Option<Uuid>,
    /// Parent revision pinned when this document was created or last synced.
    pub parent_pinned_revision: Option<i64>,
    /// Document stage (`idea`, `spec`, `plan`, or `pr`).
    pub kind: LineageDocKind,
    /// Unique lowercase slug within the owner scope.
    pub slug: String,
    /// Human-readable title.
    pub title: String,
    /// Full markdown document body.
    pub body_markdown: String,
    /// Current lifecycle state.
    pub status: LineageDocStatus,
    /// Monotonic revision incremented on edits and parent syncs.
    pub revision: i64,
    /// Lowercase hex SHA-256 digest of `body_markdown`.
    pub content_sha256: String,
    /// Active pending `approval_freeze` decision card identifier, if any.
    pub decision_id: Option<Uuid>,
    /// Bi-temporal start timestamp indicating when this revision became effective.
    #[serde(serialize_with = "timestamp::serialize")]
    pub valid_at: Timestamp,
    /// Bi-temporal end timestamp when superseded or archived.
    #[serde(default, serialize_with = "timestamp::serialize_optional")]
    pub invalid_at: Option<Timestamp>,
    /// Creation timestamp.
    #[serde(serialize_with = "timestamp::serialize")]
    pub created_at: Timestamp,
    /// Last update timestamp.
    #[serde(serialize_with = "timestamp::serialize")]
    pub updated_at: Timestamp,
    /// Freeze timestamp, when currently frozen.
    #[serde(default, serialize_with = "timestamp::serialize_optional")]
    pub frozen_at: Option<Timestamp>,
    /// Live computed flag indicating whether any ancestor is unfrozen or revision-mismatched.
    #[serde(default)]
    pub drifted: bool,
    /// Human-readable drift explanations computed from the ancestor chain.
    #[serde(default)]
    pub drift_reasons: Vec<String>,
}

/// Request payload for `POST /v1/lineage`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpsertLineageDocRequest {
    /// Owner-unique slug matching `[a-z0-9][a-z0-9-_]{0,95}`.
    pub slug: String,
    /// Document stage (`idea`, `spec`, `plan`, or `pr`).
    pub kind: LineageDocKind,
    /// Concise title (`1..=200` characters).
    pub title: String,
    /// Full markdown body (`1..=65536` characters).
    pub body_markdown: String,
    /// Upstream parent document ID (must be `None` for `idea`).
    #[serde(default)]
    pub parent_doc_id: Option<Uuid>,
    /// Expected current revision when updating an existing slug (CAS guard).
    #[serde(default)]
    pub expected_revision: Option<i64>,
}

/// Request payload for `POST /v1/lineage/{doc_id}/sync-parent`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SyncLineageParentRequest {
    /// Expected current revision of the document being synced (CAS guard).
    pub expected_revision: i64,
}

/// One ancestor entry reported by [`LineageDriftReport`].
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LineageAncestorStatus {
    /// Ancestor document identifier.
    pub doc_id: Uuid,
    /// Ancestor slug.
    pub slug: String,
    /// Ancestor stage.
    pub kind: LineageDocKind,
    /// Ancestor current status.
    pub status: LineageDocStatus,
    /// Ancestor current revision.
    pub revision: i64,
    /// Revision pinned by the immediate downstream child link.
    pub pinned_revision: Option<i64>,
}

/// Detailed drift inspection report returned by `GET /v1/lineage/{doc_id}/drift`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LineageDriftReport {
    /// Inspected document identifier.
    pub doc_id: Uuid,
    /// Inspected document slug.
    pub slug: String,
    /// Inspected document revision.
    pub revision: i64,
    /// Inspected document lifecycle state.
    pub status: LineageDocStatus,
    /// Whether this document is currently drifted from any ancestor.
    pub drifted: bool,
    /// Human-readable drift explanations (empty when aligned).
    pub reasons: Vec<String>,
    /// Ordered ancestor chain from immediate parent up to root.
    pub ancestors: Vec<LineageAncestorStatus>,
}

/// Response returned by `POST /v1/lineage/{doc_id}/propose-freeze`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProposeLineageFreezeResponse {
    /// Document referencing the newly opened `approval_freeze` decision.
    pub doc: LineageDocRecord,
    /// Pending `approval_freeze` decision card for owner confirmation.
    pub decision: DecisionCardView,
}

/// Summary metadata for one Markdown section inside a lineage document table of contents.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LineageSectionSummary {
    /// Deterministic URL-safe slug (e.g. `preamble`, `architecture`, `auth-2`).
    pub section_slug: String,
    /// Heading depth (`0` for synthetic preamble, `1..=4` for `#..####`).
    pub heading_level: u8,
    /// Display title extracted from the heading line.
    pub title: String,
    /// Ancestor heading breadcrumb including this section's title.
    pub heading_path: Vec<String>,
    /// 1-based inclusive starting line number.
    pub start_line: u32,
    /// 1-based inclusive ending line number of the section's own prose.
    pub end_line: u32,
    /// 1-based inclusive ending line number including nested child sections.
    pub subtree_end_line: u32,
    /// Approximate token count (`ceil(chars / 3.5)`) for progressive disclosure.
    pub estimated_tokens: u32,
    /// Approximate token count including nested child sections.
    pub subtree_estimated_tokens: u32,
    /// SHA-256 hex digest of the normalized section slice.
    pub content_sha256: String,
}

/// Response returned by `GET /v1/lineage/{doc_id}/toc`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LineageTocResponse {
    /// Document identifier.
    pub doc_id: Uuid,
    /// Document slug.
    pub slug: String,
    /// Document title.
    pub title: String,
    /// Lineage stage.
    pub kind: LineageDocKind,
    /// Lifecycle status.
    pub status: LineageDocStatus,
    /// Document revision represented by this table of contents.
    pub revision: i64,
    /// Upstream parent document identifier, if any.
    pub parent_doc_id: Option<Uuid>,
    /// Pinned upstream parent revision, if any.
    pub parent_revision: Option<i64>,
    /// Total estimated tokens for the entire document.
    pub total_estimated_tokens: u32,
    /// Ordered list of sections.
    pub sections: Vec<LineageSectionSummary>,
}

/// Response returned by `GET /v1/lineage/{doc_id}/sections/{section_slug}`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LineageSectionRead {
    /// Document identifier.
    pub doc_id: Uuid,
    /// Document slug.
    pub slug: String,
    /// Document revision read.
    pub doc_revision: i64,
    /// Upstream parent document identifier, if any.
    pub parent_doc_id: Option<Uuid>,
    /// Pinned upstream parent revision, if any.
    pub parent_revision: Option<i64>,
    /// Section summary metadata.
    pub section: LineageSectionSummary,
    /// Whether nested child sections are included in `markdown`.
    pub include_children: bool,
    /// Extracted Markdown slice for this section.
    pub markdown: String,
}

/// Modified section diff entry comparing two revisions of a lineage document.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LineageSectionDiffEntry {
    /// Deterministic section slug.
    pub section_slug: String,
    /// Section heading title.
    pub title: String,
    /// Heading depth (`0..=4`).
    pub heading_level: u8,
    /// Concise line-by-line unified diff snippet.
    pub unified_diff: String,
}

/// Response returned by `GET /v1/lineage/{doc_id}/diff`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LineageRevisionDiff {
    /// Document identifier.
    pub doc_id: Uuid,
    /// Document slug.
    pub slug: String,
    /// Source revision number.
    pub from_revision: i64,
    /// Target revision number.
    pub to_revision: i64,
    /// Newly added sections in `to_revision`.
    pub added_sections: Vec<LineageSectionSummary>,
    /// Sections removed since `from_revision`.
    pub removed_sections: Vec<LineageSectionSummary>,
    /// Sections present in both revisions whose content changed.
    pub modified_sections: Vec<LineageSectionDiffEntry>,
    /// Whether any section was added, removed, or modified.
    pub has_changes: bool,
}

/// Request payload for `PATCH /v1/lineage/{doc_id}/sections/{section_slug}`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PatchLineageSectionRequest {
    /// Revision the caller based its edit on.
    pub expected_revision: i64,
    /// Replacement Markdown for the targeted section (replacing its own body).
    pub content: String,
    /// Optional concise human-readable edit summary.
    #[serde(default)]
    pub summary: Option<String>,
    /// When `true`, replaces the section and its nested children. Defaults to `false`.
    #[serde(default)]
    pub include_children: bool,
}

/// Success response returned by `PATCH /v1/lineage/{doc_id}/sections/{section_slug}`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PatchLineageSectionResponse {
    /// Updated lineage document record.
    pub doc: LineageDocRecord,
    /// Section slugs concurrently edited by someone else since `expected_revision` when auto-rebased.
    #[serde(default)]
    pub concurrently_changed_sections: Vec<String>,
}

/// Structured conflict payload returned with HTTP `409` on overlapping section edits.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LineageSectionConflict {
    /// Stable conflict error code.
    pub code: String,
    /// Current revision stored on the hub.
    pub current_revision: i64,
    /// Section titles or slugs modified between `expected_revision` and `current_revision`.
    pub changed_sections: Vec<String>,
    /// Unified diff showing what changed inside the targeted section.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_section_diff: Option<String>,
}

/// Mid-task upstream drift alert attached to MCP responses and WebSocket pushes.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LineageDriftAlert {
    /// Identifier of the drifted lineage document.
    pub doc_id: Uuid,
    /// Human-readable title of the drifted document.
    pub doc_title: String,
    /// Lineage stage (`idea`, `spec`, `plan`, `pr`).
    pub stage: LineageDocKind,
    /// Revision last acknowledged by the session.
    pub acked_revision: i64,
    /// Latest revision stored on the hub.
    pub current_revision: i64,
    /// Titles of sections modified between `acked_revision` and `current_revision`.
    #[serde(default)]
    pub changed_section_titles: Vec<String>,
}
