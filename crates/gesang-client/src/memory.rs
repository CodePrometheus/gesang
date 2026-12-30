//! UniFFI client exports for the owner-governed global memory hub and lineage document DAG.

use gesang_api::{
    DistillMemoriesRequest, DistillMemoriesResponse, LineageDocKind, LineageDocRecord,
    LineageDocStatus, MemoryCategory, MemoryRecord, MemorySearchHit, MemoryStatus,
};
use reqwest::Method;

use crate::{
    Client, ClientError,
    transport::{checked_id, decode_response},
    unix_milliseconds,
};

/// Classification of a durable global memory entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum MemoryCategoryView {
    /// Hard operational rule or constraint.
    Rule,
    /// Owner preference for style, tools, or defaults.
    Preference,
    /// Known pitfall or lesson learned from a past failure.
    Pitfall,
    /// Durable architecture or product decision.
    Decision,
}

impl From<MemoryCategory> for MemoryCategoryView {
    fn from(value: MemoryCategory) -> Self {
        match value {
            MemoryCategory::Rule => Self::Rule,
            MemoryCategory::Preference => Self::Preference,
            MemoryCategory::Pitfall => Self::Pitfall,
            MemoryCategory::Decision => Self::Decision,
        }
    }
}

impl MemoryCategoryView {
    fn as_str(self) -> &'static str {
        match self {
            Self::Rule => "rule",
            Self::Preference => "preference",
            Self::Pitfall => "pitfall",
            Self::Decision => "decision",
        }
    }
}

/// Lifecycle state of a memory record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum MemoryStatusView {
    /// Proposed; awaits owner `approval_freeze` confirmation.
    Candidate,
    /// Approved by the owner and active in snapshots and search.
    Approved,
    /// Replaced by a newer approved memory.
    Superseded,
    /// Rejected or revoked by the owner.
    Revoked,
}

impl From<MemoryStatus> for MemoryStatusView {
    fn from(value: MemoryStatus) -> Self {
        match value {
            MemoryStatus::Candidate => Self::Candidate,
            MemoryStatus::Approved => Self::Approved,
            MemoryStatus::Superseded => Self::Superseded,
            MemoryStatus::Revoked => Self::Revoked,
        }
    }
}

impl MemoryStatusView {
    fn as_str(self) -> &'static str {
        match self {
            Self::Candidate => "candidate",
            Self::Approved => "approved",
            Self::Superseded => "superseded",
            Self::Revoked => "revoked",
        }
    }
}

/// Document stage in an upstream-to-downstream lineage DAG.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum LineageDocKindView {
    /// Root problem framing or idea.
    Idea,
    /// Specification derived from an idea or parent spec.
    Spec,
    /// Execution plan derived from a spec or idea.
    Plan,
    /// Implementation change record derived from a plan or spec.
    Pr,
}

impl From<LineageDocKind> for LineageDocKindView {
    fn from(value: LineageDocKind) -> Self {
        match value {
            LineageDocKind::Idea => Self::Idea,
            LineageDocKind::Spec => Self::Spec,
            LineageDocKind::Plan => Self::Plan,
            LineageDocKind::Pr => Self::Pr,
        }
    }
}

/// Approval lifecycle state of a lineage document.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum LineageDocStatusView {
    /// Editable working draft.
    Draft,
    /// Approved and locked at its current revision and SHA-256 hash.
    Frozen,
    /// Replaced by a newer revision.
    Superseded,
    /// Retired from active traversal.
    Archived,
}

impl From<LineageDocStatus> for LineageDocStatusView {
    fn from(value: LineageDocStatus) -> Self {
        match value {
            LineageDocStatus::Draft => Self::Draft,
            LineageDocStatus::Frozen => Self::Frozen,
            LineageDocStatus::Superseded => Self::Superseded,
            LineageDocStatus::Archived => Self::Archived,
        }
    }
}

/// Persisted owner-scoped memory entry exposed to native clients.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct MemoryRecordView {
    /// Stable memory identifier (UUID string).
    pub memory_id: String,
    /// Classification of the memory.
    pub category: MemoryCategoryView,
    /// Scope tag (for example `global`).
    pub scope: String,
    /// Short human-readable title.
    pub title: String,
    /// Full memory body text.
    pub body: String,
    /// Current lifecycle state.
    pub status: MemoryStatusView,
    /// Monotonic revision number.
    pub revision: i64,
    /// Older memory superseded by this entry, if any.
    pub supersedes_memory_id: Option<String>,
    /// Creation timestamp in Unix milliseconds.
    pub created_at_ms: i64,
    /// Approval timestamp in Unix milliseconds, if approved.
    pub approved_at_ms: Option<i64>,
    /// Bi-temporal validity start timestamp in Unix milliseconds, if effective.
    pub valid_at_ms: Option<i64>,
}

impl From<MemoryRecord> for MemoryRecordView {
    fn from(value: MemoryRecord) -> Self {
        Self {
            memory_id: value.memory_id.to_string(),
            category: value.category.into(),
            scope: value.scope,
            title: value.title,
            body: value.body,
            status: value.status.into(),
            revision: value.revision,
            supersedes_memory_id: value.supersedes_memory_id.map(|id| id.to_string()),
            created_at_ms: unix_milliseconds(value.created_at),
            approved_at_ms: value.approved_at.map(unix_milliseconds),
            valid_at_ms: value.valid_at.map(unix_milliseconds),
        }
    }
}

/// Ranked FTS5 search hit over approved memories.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct MemorySearchHitView {
    /// Matched approved memory record.
    pub memory: MemoryRecordView,
    /// Highlighted snippet returned by SQLite FTS5.
    pub snippet: String,
}

impl From<MemorySearchHit> for MemorySearchHitView {
    fn from(value: MemorySearchHit) -> Self {
        Self {
            memory: value.memory.into(),
            snippet: value.snippet,
        }
    }
}

/// Summary returned after triggering automatic decision distillation on the Hub.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct DistillMemoriesView {
    /// Number of settled non-freeze decisions scanned.
    pub decisions_scanned: u64,
    /// Number of candidate memories proposed.
    pub candidates_proposed: u64,
    /// Number of patterns skipped due to duplicate detection.
    pub skipped_duplicates: u64,
    /// Remaining weekly candidate budget after this run.
    pub weekly_remaining: u64,
}

impl From<DistillMemoriesResponse> for DistillMemoriesView {
    fn from(value: DistillMemoriesResponse) -> Self {
        Self {
            decisions_scanned: value.decisions_scanned,
            candidates_proposed: value.candidates_proposed,
            skipped_duplicates: value.skipped_duplicates,
            weekly_remaining: value.weekly_remaining,
        }
    }
}

/// Persisted owner-scoped lineage document with live computed drift state.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct LineageDocView {
    /// Stable document identifier (UUID string).
    pub doc_id: String,
    /// Optional upstream parent document identifier.
    pub parent_doc_id: Option<String>,
    /// Parent revision pinned when created or last synced.
    pub parent_pinned_revision: Option<i64>,
    /// Document stage (`idea`, `spec`, `plan`, or `pr`).
    pub kind: LineageDocKindView,
    /// Unique lowercase slug within the owner scope.
    pub slug: String,
    /// Human-readable title.
    pub title: String,
    /// Full markdown document body.
    pub body_markdown: String,
    /// Current lifecycle status.
    pub status: LineageDocStatusView,
    /// Monotonic revision number.
    pub revision: i64,
    /// Lowercase hex SHA-256 digest of `body_markdown`.
    pub content_sha256: String,
    /// Whether any ancestor is unfrozen or revision-mismatched.
    pub drifted: bool,
    /// Human-readable drift explanations computed from the ancestor chain.
    pub drift_reasons: Vec<String>,
    /// Last update timestamp in Unix milliseconds.
    pub updated_at_ms: i64,
    /// Freeze timestamp in Unix milliseconds, if currently frozen.
    pub frozen_at_ms: Option<i64>,
}

impl From<LineageDocRecord> for LineageDocView {
    fn from(value: LineageDocRecord) -> Self {
        Self {
            doc_id: value.doc_id.to_string(),
            parent_doc_id: value.parent_doc_id.map(|id| id.to_string()),
            parent_pinned_revision: value.parent_pinned_revision,
            kind: value.kind.into(),
            slug: value.slug,
            title: value.title,
            body_markdown: value.body_markdown,
            status: value.status.into(),
            revision: value.revision,
            content_sha256: value.content_sha256,
            drifted: value.drifted,
            drift_reasons: value.drift_reasons,
            updated_at_ms: unix_milliseconds(value.updated_at),
            frozen_at_ms: value.frozen_at.map(unix_milliseconds),
        }
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl Client {
    /// Lists global memories owned by the authenticated owner.
    pub async fn list_memories(
        &self,
        status: Option<MemoryStatusView>,
        category: Option<MemoryCategoryView>,
    ) -> Result<Vec<MemoryRecordView>, ClientError> {
        let mut url = self.url(&["v1", "memory"])?;
        {
            let mut pairs = url.query_pairs_mut();
            if let Some(s) = status {
                pairs.append_pair("status", s.as_str());
            }
            if let Some(c) = category {
                pairs.append_pair("category", c.as_str());
            }
        }
        let response = self
            .request(Method::GET, url)
            .send()
            .await
            .map_err(|_| ClientError::ConnectionUnavailable)?;
        let records: Vec<MemoryRecord> = decode_response(response).await?;
        Ok(records.into_iter().map(Into::into).collect())
    }

    /// Searches approved memories via the Hub SQLite FTS5 index.
    pub async fn search_memories(
        &self,
        query: String,
        limit: Option<u32>,
    ) -> Result<Vec<MemorySearchHitView>, ClientError> {
        let mut url = self.url(&["v1", "memory", "search"])?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair("q", &query);
            if let Some(l) = limit {
                pairs.append_pair("limit", &l.to_string());
            }
        }
        let response = self
            .request(Method::GET, url)
            .send()
            .await
            .map_err(|_| ClientError::ConnectionUnavailable)?;
        let hits: Vec<MemorySearchHit> = decode_response(response).await?;
        Ok(hits.into_iter().map(Into::into).collect())
    }

    /// Immediately revokes an owner's memory entry.
    pub async fn revoke_memory(
        &self,
        memory_id: String,
        step_up_receipt: Option<String>,
    ) -> Result<MemoryRecordView, ClientError> {
        let id = checked_id(&memory_id, "memoryId")?;
        let id_str = id.to_string();
        let url = self.url(&["v1", "memory", &id_str, "revoke"])?;
        let mut req = self.request(Method::POST, url);
        if let Some(receipt) = step_up_receipt.filter(|s| !s.is_empty()) {
            req = req.header("X-Gesang-Step-Up", receipt);
        }
        let response = req
            .send()
            .await
            .map_err(|_| ClientError::ConnectionUnavailable)?;
        let record: MemoryRecord = decode_response(response).await?;
        Ok(record.into())
    }

    /// Triggers manual cross-node decision distillation into candidate memories.
    pub async fn trigger_memory_distill(
        &self,
        max_candidates: Option<u32>,
    ) -> Result<DistillMemoriesView, ClientError> {
        let req = DistillMemoriesRequest {
            max_candidates: max_candidates.map(u64::from),
            lookback_hours: None,
        };
        let summary: DistillMemoriesResponse = self
            .send_json(Method::POST, &["v1", "memory", "distill"], &req)
            .await?;
        Ok(summary.into())
    }

    /// Lists all lineage documents in topological tree order with live drift flags.
    pub async fn list_lineage_docs(&self) -> Result<Vec<LineageDocView>, ClientError> {
        let docs: Vec<LineageDocRecord> = self.get(&["v1", "lineage"]).await?;
        Ok(docs.into_iter().map(Into::into).collect())
    }

    /// Retrieves a single lineage document with its full markdown body and drift state.
    pub async fn get_lineage_doc(&self, doc_id: String) -> Result<LineageDocView, ClientError> {
        let id = checked_id(&doc_id, "docId")?;
        let id_str = id.to_string();
        let doc: LineageDocRecord = self.get(&["v1", "lineage", &id_str]).await?;
        Ok(doc.into())
    }
}
