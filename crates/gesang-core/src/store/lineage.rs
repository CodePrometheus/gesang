//! SQLite persistence for owner-scoped lineage document DAGs with hard drift detection.

use std::collections::{HashMap, HashSet};

use gesang_api::{
    DecisionCardView, DecisionKind, DecisionOption, DecisionOptionStyle, DecisionStatus,
    LineageAncestorStatus, LineageDocKind, LineageDocRecord, LineageDocStatus, LineageDriftReport,
    ProposeLineageFreezeResponse, UpsertLineageDocRequest,
};
use jiff::Timestamp;
use serde_json::json;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    Error, Owner, Result, Store,
    store::database::{Row, query},
};

const MAX_SLUG_LEN: usize = 96;
const MAX_TITLE_CHARS: usize = 200;
const MAX_BODY_CHARS: usize = 65_536;
const MAX_LINEAGE_DEPTH: usize = 32;
const MAX_LINEAGE_DOCS_PER_OWNER: i64 = 500;
const MAX_PENDING_NODE_FREEZES: i64 = 50;
const LINEAGE_HUB_NODE_NAME: &str = "Lineage Hub";

#[derive(Clone, Debug)]
pub(crate) struct RawLineageDoc {
    pub(crate) doc_id: Uuid,
    owner_id: Uuid,
    parent_doc_id: Option<Uuid>,
    parent_pinned_revision: Option<i64>,
    kind: LineageDocKind,
    slug: String,
    title: String,
    body_markdown: String,
    status: LineageDocStatus,
    revision: i64,
    content_sha256: String,
    pub(crate) decision_id: Option<Uuid>,
    valid_at: Timestamp,
    invalid_at: Option<Timestamp>,
    created_at: Timestamp,
    updated_at: Timestamp,
    frozen_at: Option<Timestamp>,
}

impl Store {
    /// Creates or updates a lineage document by `(owner_id, slug)` with CAS and drift guards.
    ///
    /// When `from_node` is `true`, overwriting a frozen document or superseding a pending
    /// `approval_freeze` decision is rejected with [`Error::Forbidden`].
    ///
    /// Returns `(doc, created)`.
    pub async fn upsert_lineage_doc(
        &self,
        owner: &Owner,
        req: &UpsertLineageDocRequest,
        from_node: bool,
    ) -> Result<(LineageDocRecord, bool)> {
        let slug = req.slug.trim();
        let title = req.title.trim();
        let body = req.body_markdown.trim();
        if !is_valid_slug(slug) {
            return Err(Error::InvalidCommand(
                "lineage slug must match [a-z0-9][a-z0-9-_]{0,95}".into(),
            ));
        }
        if title.is_empty() || title.chars().count() > MAX_TITLE_CHARS {
            return Err(Error::InvalidCommand(
                "lineage title must be between 1 and 200 characters".into(),
            ));
        }
        if body.is_empty() || body.chars().count() > MAX_BODY_CHARS {
            return Err(Error::InvalidCommand(
                "lineage bodyMarkdown must be between 1 and 65536 characters".into(),
            ));
        }

        let content_sha256 = sha256_hex(body.as_bytes());
        let now = Timestamp::now();
        let now_micros = timestamp_micros(now);

        let mut tx = self.database.begin().await?;
        let all_docs = load_owner_docs(tx.executor(), owner.id).await?;
        let by_id: HashMap<Uuid, RawLineageDoc> =
            all_docs.iter().map(|d| (d.doc_id, d.clone())).collect();
        let existing = all_docs.iter().find(|d| d.slug == slug).cloned();

        let (doc, created) = if let Some(prev) = existing {
            if req.expected_revision != Some(prev.revision) {
                return Err(Error::VersionConflict);
            }
            if req.kind != prev.kind {
                return Err(Error::InvalidCommand(
                    "lineage document kind cannot be changed".into(),
                ));
            }
            if from_node && (prev.status == LineageDocStatus::Frozen || prev.decision_id.is_some())
            {
                return Err(Error::Forbidden);
            }
            let parent_changed = req.parent_doc_id != prev.parent_doc_id;
            let parent_pinned_revision = if parent_changed {
                validate_parent_for_attach(&by_id, Some(prev.doc_id), req.kind, req.parent_doc_id)?
            } else {
                prev.parent_pinned_revision
            };
            if let Some(prev_decision_id) = prev.decision_id {
                query(
                    tx.executor(),
                    "UPDATE gesang_decisions \
                     SET status = 'superseded', resolved_at = $1 \
                     WHERE owner_id = $2 AND decision_id = $3 AND status = 'pending'",
                )
                .bind(now_micros)
                .bind(owner.id)
                .bind(prev_decision_id)
                .execute()
                .await?;
            }
            let new_revision = prev.revision + 1;
            query(
                tx.executor(),
                "UPDATE gesang_lineage_docs \
                 SET parent_doc_id = $1, parent_pinned_revision = $2, title = $3, \
                     body_markdown = $4, status = 'draft', revision = $5, content_sha256 = $6, \
                     decision_id = NULL, valid_at = $7, updated_at = $7, frozen_at = NULL \
                 WHERE owner_id = $8 AND doc_id = $9",
            )
            .bind(req.parent_doc_id)
            .bind(parent_pinned_revision)
            .bind(title)
            .bind(body)
            .bind(new_revision)
            .bind(&content_sha256)
            .bind(now_micros)
            .bind(owner.id)
            .bind(prev.doc_id)
            .execute()
            .await?;

            (
                RawLineageDoc {
                    parent_doc_id: req.parent_doc_id,
                    parent_pinned_revision,
                    title: title.to_owned(),
                    body_markdown: body.to_owned(),
                    status: LineageDocStatus::Draft,
                    revision: new_revision,
                    content_sha256,
                    decision_id: None,
                    valid_at: now,
                    updated_at: now,
                    frozen_at: None,
                    ..prev
                },
                false,
            )
        } else {
            if all_docs.len() as i64 >= MAX_LINEAGE_DOCS_PER_OWNER {
                return Err(Error::RequestConflict);
            }
            let parent_pinned_revision =
                validate_parent_for_attach(&by_id, None, req.kind, req.parent_doc_id)?;
            let doc_id = Uuid::new_v4();
            query(
                tx.executor(),
                "INSERT INTO gesang_lineage_docs(\
                    doc_id, owner_id, parent_doc_id, parent_pinned_revision, kind, slug, \
                    title, body_markdown, status, revision, content_sha256, decision_id, \
                    valid_at, invalid_at, created_at, updated_at, frozen_at\
                 ) VALUES($1, $2, $3, $4, $5, $6, $7, $8, 'draft', 1, $9, NULL, $10, NULL, $10, $10, NULL)",
            )
            .bind(doc_id)
            .bind(owner.id)
            .bind(req.parent_doc_id)
            .bind(parent_pinned_revision)
            .bind(req.kind.as_str())
            .bind(slug)
            .bind(title)
            .bind(body)
            .bind(&content_sha256)
            .bind(now_micros)
            .execute()
            .await?;

            (
                RawLineageDoc {
                    doc_id,
                    owner_id: owner.id,
                    parent_doc_id: req.parent_doc_id,
                    parent_pinned_revision,
                    kind: req.kind,
                    slug: slug.to_owned(),
                    title: title.to_owned(),
                    body_markdown: body.to_owned(),
                    status: LineageDocStatus::Draft,
                    revision: 1,
                    content_sha256,
                    decision_id: None,
                    valid_at: now,
                    invalid_at: None,
                    created_at: now,
                    updated_at: now,
                    frozen_at: None,
                },
                true,
            )
        };

        let mut updated_map = by_id;
        updated_map.insert(doc.doc_id, doc.clone());
        let record = enrich_doc(&doc, &updated_map);
        query(
            tx.executor(),
            "INSERT OR REPLACE INTO gesang_lineage_revisions \
                (owner_id, doc_id, revision, body_markdown, content_sha256, summary, actor, created_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(owner.id)
        .bind(doc.doc_id)
        .bind(doc.revision)
        .bind(&doc.body_markdown)
        .bind(&doc.content_sha256)
        .bind(if created { "initial revision" } else { "updated document" })
        .bind(if from_node { "node" } else { "owner" })
        .bind(now_micros)
        .execute()
        .await?;
        tx.commit().await?;
        Ok((record, created))
    }

    /// Lists all lineage documents owned by `owner` in deterministic topological tree order.
    pub async fn list_lineage_tree(&self, owner: &Owner) -> Result<Vec<LineageDocRecord>> {
        let all_docs = load_owner_docs(self.database.executor(), owner.id).await?;
        let by_id: HashMap<Uuid, RawLineageDoc> =
            all_docs.iter().map(|d| (d.doc_id, d.clone())).collect();
        let mut children_map: HashMap<Option<Uuid>, Vec<&RawLineageDoc>> = HashMap::new();
        for doc in &all_docs {
            children_map.entry(doc.parent_doc_id).or_default().push(doc);
        }
        for group in children_map.values_mut() {
            group.sort_by(|a, b| (a.created_at, &a.slug).cmp(&(b.created_at, &b.slug)));
        }

        let mut ordered = Vec::with_capacity(all_docs.len());
        let mut visited = HashSet::new();
        let mut stack: Vec<&RawLineageDoc> = Vec::new();
        if let Some(roots) = children_map.get(&None) {
            for root in roots.iter().rev() {
                stack.push(*root);
            }
        }
        while let Some(doc) = stack.pop() {
            if !visited.insert(doc.doc_id) {
                continue;
            }
            ordered.push(enrich_doc(doc, &by_id));
            if let Some(children) = children_map.get(&Some(doc.doc_id)) {
                for child in children.iter().rev() {
                    stack.push(*child);
                }
            }
        }
        // Include any orphan rows deterministically just in case.
        for doc in &all_docs {
            if visited.insert(doc.doc_id) {
                ordered.push(enrich_doc(doc, &by_id));
            }
        }
        Ok(ordered)
    }

    /// Retrieves a single lineage document with live computed drift state.
    pub async fn get_lineage_doc(&self, owner: &Owner, doc_id: Uuid) -> Result<LineageDocRecord> {
        let all_docs = load_owner_docs(self.database.executor(), owner.id).await?;
        let by_id: HashMap<Uuid, RawLineageDoc> =
            all_docs.into_iter().map(|d| (d.doc_id, d)).collect();
        let doc = by_id.get(&doc_id).ok_or(Error::NotFound)?;
        Ok(enrich_doc(doc, &by_id))
    }

    /// Computes a full ancestor-chain drift report for `doc_id`.
    pub async fn check_lineage_drift(
        &self,
        owner: &Owner,
        doc_id: Uuid,
    ) -> Result<LineageDriftReport> {
        let all_docs = load_owner_docs(self.database.executor(), owner.id).await?;
        let by_id: HashMap<Uuid, RawLineageDoc> =
            all_docs.into_iter().map(|d| (d.doc_id, d)).collect();
        let doc = by_id.get(&doc_id).ok_or(Error::NotFound)?;
        Ok(compute_drift_report(doc, &by_id))
    }

    /// Re-pins `doc_id` to its parent's current frozen revision, resetting the doc to `draft`.
    ///
    /// When `from_node` is `true`, modifying a frozen document or superseding a pending
    /// `approval_freeze` decision is rejected with [`Error::Forbidden`].
    pub async fn sync_lineage_parent(
        &self,
        owner: &Owner,
        doc_id: Uuid,
        expected_revision: i64,
        from_node: bool,
    ) -> Result<LineageDocRecord> {
        let now = Timestamp::now();
        let now_micros = timestamp_micros(now);
        let mut tx = self.database.begin().await?;
        let all_docs = load_owner_docs(tx.executor(), owner.id).await?;
        let mut by_id: HashMap<Uuid, RawLineageDoc> =
            all_docs.into_iter().map(|d| (d.doc_id, d)).collect();
        let existing = by_id.get(&doc_id).cloned().ok_or(Error::NotFound)?;
        if existing.revision != expected_revision {
            return Err(Error::VersionConflict);
        }
        if from_node
            && (existing.status == LineageDocStatus::Frozen || existing.decision_id.is_some())
        {
            return Err(Error::Forbidden);
        }
        let parent_id = existing
            .parent_doc_id
            .ok_or_else(|| Error::InvalidCommand("root document has no parent to sync".into()))?;
        let parent_rev =
            validate_parent_for_attach(&by_id, Some(doc_id), existing.kind, Some(parent_id))?
                .ok_or(Error::RequestConflict)?;

        if let Some(prev_decision_id) = existing.decision_id {
            query(
                tx.executor(),
                "UPDATE gesang_decisions \
                 SET status = 'superseded', resolved_at = $1 \
                 WHERE owner_id = $2 AND decision_id = $3 AND status = 'pending'",
            )
            .bind(now_micros)
            .bind(owner.id)
            .bind(prev_decision_id)
            .execute()
            .await?;
        }
        let new_revision = existing.revision + 1;
        query(
            tx.executor(),
            "UPDATE gesang_lineage_docs \
             SET parent_pinned_revision = $1, revision = $2, status = 'draft', \
                 decision_id = NULL, valid_at = $3, updated_at = $3, frozen_at = NULL \
             WHERE owner_id = $4 AND doc_id = $5",
        )
        .bind(parent_rev)
        .bind(new_revision)
        .bind(now_micros)
        .bind(owner.id)
        .bind(doc_id)
        .execute()
        .await?;

        let updated = RawLineageDoc {
            parent_pinned_revision: Some(parent_rev),
            revision: new_revision,
            status: LineageDocStatus::Draft,
            decision_id: None,
            valid_at: now,
            updated_at: now,
            frozen_at: None,
            ..existing
        };
        by_id.insert(doc_id, updated.clone());
        let record = enrich_doc(&updated, &by_id);
        tx.commit().await?;
        Ok(record)
    }

    /// Proposes freezing `doc_id` by opening an `approval_freeze` decision card.
    ///
    /// Hard-blocks (`Error::RequestConflict`) when the document is already frozen or drifted.
    pub async fn propose_lineage_freeze(
        &self,
        owner: &Owner,
        source_node_id: Option<Uuid>,
        doc_id: Uuid,
    ) -> Result<ProposeLineageFreezeResponse> {
        let now = Timestamp::now();
        let now_micros = timestamp_micros(now);
        let mut tx = self.database.begin().await?;

        let node_name = if let Some(node_id) = source_node_id {
            let row = query(
                tx.executor(),
                "SELECT name FROM gesang_nodes \
                 WHERE owner_id = $1 AND node_id = $2 AND revoked_at IS NULL",
            )
            .bind(owner.id)
            .bind(node_id)
            .fetch_optional()
            .await?
            .ok_or(Error::Forbidden)?;
            let pending_count_row = query(
                tx.executor(),
                "SELECT COUNT(*) AS cnt FROM gesang_decisions \
                 WHERE owner_id = $1 AND node_id IS NOT NULL \
                   AND kind = 'approval_freeze' AND status = 'pending'",
            )
            .bind(owner.id)
            .fetch_one()
            .await?;
            let pending_count: i64 = pending_count_row.try_get("cnt")?;
            if pending_count >= MAX_PENDING_NODE_FREEZES {
                return Err(Error::RequestConflict);
            }
            row.try_get::<String, _>("name")?
        } else {
            LINEAGE_HUB_NODE_NAME.to_owned()
        };

        let all_docs = load_owner_docs(tx.executor(), owner.id).await?;
        let mut by_id: HashMap<Uuid, RawLineageDoc> =
            all_docs.into_iter().map(|d| (d.doc_id, d)).collect();
        let doc = by_id.get(&doc_id).cloned().ok_or(Error::NotFound)?;

        if doc.status == LineageDocStatus::Frozen {
            return Err(Error::RequestConflict);
        }
        if let Some(prev_decision_id) = doc.decision_id {
            let pending_exists = query(
                tx.executor(),
                "SELECT 1 FROM gesang_decisions \
                 WHERE owner_id = $1 AND decision_id = $2 AND status = 'pending'",
            )
            .bind(owner.id)
            .bind(prev_decision_id)
            .fetch_optional()
            .await?;
            if pending_exists.is_some() {
                return Err(Error::RequestConflict);
            }
        }
        let drift = compute_drift_report(&doc, &by_id);
        if drift.drifted {
            return Err(Error::RequestConflict);
        }

        let decision_id = Uuid::new_v4();
        let external_ref = format!("lineage-freeze:{doc_id}:r{}", doc.revision);
        let decision_session_id = format!("lineage:{}", doc.slug);
        let decision_title = format!("Freeze {}: {}", doc.kind.as_str(), doc.title);
        let summary = format!("[{}/r{}] {}", doc.kind.as_str(), doc.revision, doc.slug);
        let detail = json!({
            "docId": doc.doc_id,
            "slug": doc.slug,
            "kind": doc.kind.as_str(),
            "revision": doc.revision,
            "contentSha256": doc.content_sha256,
        });
        let detail_json = serde_json::to_string(&detail)?;
        let options = vec![
            DecisionOption {
                id: "approve".to_owned(),
                label: "Approve & freeze".to_owned(),
                style: DecisionOptionStyle::Primary,
            },
            DecisionOption {
                id: "reject".to_owned(),
                label: "Reject".to_owned(),
                style: DecisionOptionStyle::Destructive,
            },
        ];
        let options_json = serde_json::to_string(&options)?;

        query(
            tx.executor(),
            "INSERT INTO gesang_decisions(\
                decision_id, owner_id, node_id, session_id, external_ref, kind, status, \
                title, summary, detail_json, options_json, recommended_option_id, \
                allow_free_text, expires_at, created_at\
             ) VALUES($1, $2, $3, $4, $5, 'approval_freeze', 'pending', $6, $7, $8, $9, 'approve', 0, NULL, $10)",
        )
        .bind(decision_id)
        .bind(owner.id)
        .bind(source_node_id)
        .bind(&decision_session_id)
        .bind(&external_ref)
        .bind(&decision_title)
        .bind(&summary)
        .bind(&detail_json)
        .bind(&options_json)
        .bind(now_micros)
        .execute()
        .await?;

        query(
            tx.executor(),
            "UPDATE gesang_lineage_docs \
             SET decision_id = $1, updated_at = $2 \
             WHERE owner_id = $3 AND doc_id = $4",
        )
        .bind(decision_id)
        .bind(now_micros)
        .bind(owner.id)
        .bind(doc_id)
        .execute()
        .await?;

        let updated = RawLineageDoc {
            decision_id: Some(decision_id),
            updated_at: now,
            ..doc
        };
        by_id.insert(doc_id, updated.clone());
        let record = enrich_doc(&updated, &by_id);
        tx.commit().await?;

        let decision = DecisionCardView {
            decision_id,
            owner_id: owner.id,
            node_id: source_node_id.unwrap_or_else(Uuid::nil),
            node_name,
            session_id: decision_session_id,
            kind: DecisionKind::ApprovalFreeze,
            status: DecisionStatus::Pending,
            title: decision_title,
            summary,
            detail,
            options,
            recommended_option_id: Some("approve".to_owned()),
            allow_free_text: false,
            expires_at: None,
            created_at: now,
            resolved_at: None,
            resolution: None,
        };
        Ok(ProposeLineageFreezeResponse {
            doc: record,
            decision,
        })
    }

    /// Settles a pending lineage freeze decision bound to `decision_id`.
    ///
    /// Rejects approval (`Error::RequestConflict`) if the document drifted since proposal.
    pub async fn settle_lineage_from_decision(
        &self,
        owner: &Owner,
        decision_id: Uuid,
        approved: bool,
    ) -> Result<Option<LineageDocRecord>> {
        let now = Timestamp::now();
        let now_micros = timestamp_micros(now);
        let mut tx = self.database.begin().await?;
        let all_docs = load_owner_docs(tx.executor(), owner.id).await?;
        let mut by_id: HashMap<Uuid, RawLineageDoc> =
            all_docs.into_iter().map(|d| (d.doc_id, d)).collect();
        let Some(doc) = by_id
            .values()
            .find(|d| d.decision_id == Some(decision_id))
            .cloned()
        else {
            tx.commit().await?;
            return Ok(None);
        };

        let updated = if approved {
            let drift = compute_drift_report(&doc, &by_id);
            if drift.drifted {
                return Err(Error::RequestConflict);
            }
            query(
                tx.executor(),
                "UPDATE gesang_lineage_docs \
                 SET status = 'frozen', frozen_at = $1, valid_at = $1, updated_at = $1 \
                 WHERE owner_id = $2 AND doc_id = $3 AND decision_id = $4",
            )
            .bind(now_micros)
            .bind(owner.id)
            .bind(doc.doc_id)
            .bind(decision_id)
            .execute()
            .await?;
            RawLineageDoc {
                status: LineageDocStatus::Frozen,
                frozen_at: Some(now),
                valid_at: now,
                updated_at: now,
                ..doc
            }
        } else {
            query(
                tx.executor(),
                "UPDATE gesang_lineage_docs \
                 SET status = 'draft', decision_id = NULL, updated_at = $1 \
                 WHERE owner_id = $2 AND doc_id = $3 AND decision_id = $4",
            )
            .bind(now_micros)
            .bind(owner.id)
            .bind(doc.doc_id)
            .bind(decision_id)
            .execute()
            .await?;
            RawLineageDoc {
                status: LineageDocStatus::Draft,
                decision_id: None,
                updated_at: now,
                ..doc
            }
        };

        by_id.insert(updated.doc_id, updated.clone());
        let record = enrich_doc(&updated, &by_id);
        tx.commit().await?;
        Ok(Some(record))
    }
}

pub(crate) async fn load_owner_docs(
    executor: crate::store::database::Executor<'_>,
    owner_id: Uuid,
) -> Result<Vec<RawLineageDoc>> {
    let rows = query(
        executor,
        "SELECT doc_id, owner_id, parent_doc_id, parent_pinned_revision, kind, slug, \
                title, body_markdown, status, revision, content_sha256, decision_id, \
                valid_at, invalid_at, created_at, updated_at, frozen_at \
         FROM gesang_lineage_docs \
         WHERE owner_id = $1 \
         ORDER BY created_at ASC, slug ASC",
    )
    .bind(owner_id)
    .fetch_all()
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(read_raw_doc(&row)?);
    }
    Ok(out)
}

fn read_raw_doc(row: &Row) -> Result<RawLineageDoc> {
    let kind_raw: String = row.try_get("kind")?;
    let kind = LineageDocKind::parse(&kind_raw).ok_or(Error::InvalidMetadata)?;
    let status_raw: String = row.try_get("status")?;
    let status = LineageDocStatus::parse(&status_raw).ok_or(Error::InvalidMetadata)?;
    Ok(RawLineageDoc {
        doc_id: row.try_get("doc_id")?,
        owner_id: row.try_get("owner_id")?,
        parent_doc_id: row.try_get("parent_doc_id")?,
        parent_pinned_revision: row.try_get("parent_pinned_revision")?,
        kind,
        slug: row.try_get("slug")?,
        title: row.try_get("title")?,
        body_markdown: row.try_get("body_markdown")?,
        status,
        revision: row.try_get("revision")?,
        content_sha256: row.try_get("content_sha256")?,
        decision_id: row.try_get("decision_id")?,
        valid_at: row.timestamp("valid_at")?,
        invalid_at: row.optional_timestamp("invalid_at")?,
        created_at: row.timestamp("created_at")?,
        updated_at: row.timestamp("updated_at")?,
        frozen_at: row.optional_timestamp("frozen_at")?,
    })
}

fn enrich_doc(doc: &RawLineageDoc, by_id: &HashMap<Uuid, RawLineageDoc>) -> LineageDocRecord {
    let drift = compute_drift_report(doc, by_id);
    LineageDocRecord {
        doc_id: doc.doc_id,
        owner_id: doc.owner_id,
        parent_doc_id: doc.parent_doc_id,
        parent_pinned_revision: doc.parent_pinned_revision,
        kind: doc.kind,
        slug: doc.slug.clone(),
        title: doc.title.clone(),
        body_markdown: doc.body_markdown.clone(),
        status: doc.status,
        revision: doc.revision,
        content_sha256: doc.content_sha256.clone(),
        decision_id: doc.decision_id,
        valid_at: doc.valid_at,
        invalid_at: doc.invalid_at,
        created_at: doc.created_at,
        updated_at: doc.updated_at,
        frozen_at: doc.frozen_at,
        drifted: drift.drifted,
        drift_reasons: drift.reasons,
    }
}

pub(crate) fn compute_drift_report(
    doc: &RawLineageDoc,
    by_id: &HashMap<Uuid, RawLineageDoc>,
) -> LineageDriftReport {
    let mut reasons = Vec::new();
    let mut ancestors = Vec::new();
    let mut visited = HashSet::new();
    visited.insert(doc.doc_id);

    let mut current_child = doc;
    let mut depth = 0_usize;
    while let Some(parent_id) = current_child.parent_doc_id {
        depth += 1;
        if depth > MAX_LINEAGE_DEPTH || !visited.insert(parent_id) {
            reasons.push("ancestor chain contains a cycle or exceeds max depth".to_owned());
            break;
        }
        let Some(parent) = by_id.get(&parent_id) else {
            reasons.push(format!("missing parent document {parent_id}"));
            break;
        };
        let pinned = current_child.parent_pinned_revision;
        ancestors.push(LineageAncestorStatus {
            doc_id: parent.doc_id,
            slug: parent.slug.clone(),
            kind: parent.kind,
            status: parent.status,
            revision: parent.revision,
            pinned_revision: pinned,
        });
        if parent.status != LineageDocStatus::Frozen {
            reasons.push(format!(
                "ancestor '{}' ({}) is {} instead of frozen",
                parent.slug,
                parent.kind.as_str(),
                parent.status.as_str()
            ));
        }
        if pinned != Some(parent.revision) {
            reasons.push(format!(
                "'{}' pins parent '{}' at r{}, but current revision is r{}",
                current_child.slug,
                parent.slug,
                pinned.unwrap_or(0),
                parent.revision
            ));
        }
        current_child = parent;
    }

    LineageDriftReport {
        doc_id: doc.doc_id,
        slug: doc.slug.clone(),
        revision: doc.revision,
        status: doc.status,
        drifted: !reasons.is_empty(),
        reasons,
        ancestors,
    }
}

fn validate_parent_for_attach(
    by_id: &HashMap<Uuid, RawLineageDoc>,
    self_id: Option<Uuid>,
    kind: LineageDocKind,
    parent_doc_id: Option<Uuid>,
) -> Result<Option<i64>> {
    let Some(parent_id) = parent_doc_id else {
        if kind != LineageDocKind::Idea {
            return Err(Error::InvalidCommand(
                "only idea documents may omit parentDocId".into(),
            ));
        }
        return Ok(None);
    };
    if kind == LineageDocKind::Idea {
        return Err(Error::InvalidCommand(
            "idea documents must not specify parentDocId".into(),
        ));
    }
    if self_id == Some(parent_id) {
        return Err(Error::InvalidCommand(
            "lineage document cannot be its own parent".into(),
        ));
    }
    let parent = by_id.get(&parent_id).ok_or(Error::NotFound)?;
    let allowed = match kind {
        LineageDocKind::Idea => false,
        LineageDocKind::Spec => matches!(parent.kind, LineageDocKind::Idea | LineageDocKind::Spec),
        LineageDocKind::Plan => matches!(parent.kind, LineageDocKind::Spec | LineageDocKind::Idea),
        LineageDocKind::Pr => matches!(parent.kind, LineageDocKind::Plan | LineageDocKind::Spec),
    };
    if !allowed {
        return Err(Error::InvalidCommand(format!(
            "{} cannot attach under {}",
            kind.as_str(),
            parent.kind.as_str()
        )));
    }
    if let Some(self_uuid) = self_id {
        let mut cursor = Some(parent_id);
        let mut depth = 0_usize;
        while let Some(id) = cursor {
            depth += 1;
            if id == self_uuid {
                return Err(Error::InvalidCommand(
                    "lineage parent change would introduce a cycle".into(),
                ));
            }
            if depth > MAX_LINEAGE_DEPTH {
                return Err(Error::InvalidCommand(
                    "lineage hierarchy exceeds maximum depth".into(),
                ));
            }
            cursor = by_id.get(&id).and_then(|d| d.parent_doc_id);
        }
    }
    if parent.status != LineageDocStatus::Frozen {
        return Err(Error::RequestConflict);
    }
    if compute_drift_report(parent, by_id).drifted {
        return Err(Error::RequestConflict);
    }
    Ok(Some(parent.revision))
}

fn is_valid_slug(slug: &str) -> bool {
    let bytes = slug.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_SLUG_LEN {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-' || *b == b'_')
}

fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn timestamp_micros(ts: Timestamp) -> i64 {
    ts.as_nanosecond().div_euclid(1_000) as i64
}

/// Outcome of patching a single section of a lineage document.
#[derive(Clone, Debug)]
pub enum SectionPatchOutcome {
    /// Patch applied cleanly (either exact revision or safe non-overlapping rebase).
    Applied(Box<gesang_api::PatchLineageSectionResponse>),
    /// Overlapping edit or deletion detected on the target section.
    Conflict(gesang_api::LineageSectionConflict),
}

impl Store {
    async fn load_revision_body(
        &self,
        owner_id: Uuid,
        doc: &RawLineageDoc,
        revision: i64,
    ) -> Result<String> {
        if revision == doc.revision {
            return Ok(doc.body_markdown.clone());
        }
        let row = query(
            self.database.executor(),
            "SELECT body_markdown FROM gesang_lineage_revisions \
             WHERE owner_id = $1 AND doc_id = $2 AND revision = $3",
        )
        .bind(owner_id)
        .bind(doc.doc_id)
        .bind(revision)
        .fetch_optional()
        .await?;
        if let Some(r) = row {
            Ok(r.try_get("body_markdown")?)
        } else {
            Err(Error::NotFound)
        }
    }

    /// Returns a compact section table of contents for `doc_id` without full body text.
    pub async fn lineage_toc(
        &self,
        owner: &Owner,
        doc_id: Uuid,
        revision: Option<i64>,
    ) -> Result<gesang_api::LineageTocResponse> {
        let all_docs = load_owner_docs(self.database.executor(), owner.id).await?;
        let doc = all_docs
            .iter()
            .find(|d| d.doc_id == doc_id)
            .ok_or(Error::NotFound)?;
        let target_rev = revision.unwrap_or(doc.revision);
        let body = self.load_revision_body(owner.id, doc, target_rev).await?;
        let sections = crate::store::lineage_sections::parse_markdown_sections(&body);
        let total_estimated_tokens = crate::store::lineage_sections::estimate_tokens(&body);
        Ok(gesang_api::LineageTocResponse {
            doc_id: doc.doc_id,
            slug: doc.slug.clone(),
            title: doc.title.clone(),
            kind: doc.kind,
            status: doc.status,
            revision: target_rev,
            parent_doc_id: doc.parent_doc_id,
            parent_revision: doc.parent_pinned_revision,
            total_estimated_tokens,
            sections,
        })
    }

    /// Reads a single section slice of `doc_id` by deterministic `section_slug`.
    pub async fn lineage_read_section(
        &self,
        owner: &Owner,
        doc_id: Uuid,
        section_slug: &str,
        include_children: bool,
        revision: Option<i64>,
    ) -> Result<gesang_api::LineageSectionRead> {
        let all_docs = load_owner_docs(self.database.executor(), owner.id).await?;
        let doc = all_docs
            .iter()
            .find(|d| d.doc_id == doc_id)
            .ok_or(Error::NotFound)?;
        let target_rev = revision.unwrap_or(doc.revision);
        let body = self.load_revision_body(owner.id, doc, target_rev).await?;
        let sections = crate::store::lineage_sections::parse_markdown_sections(&body);
        let section = sections
            .into_iter()
            .find(|s| s.section_slug == section_slug)
            .ok_or(Error::NotFound)?;
        let markdown =
            crate::store::lineage_sections::slice_section(&body, &section, include_children);
        Ok(gesang_api::LineageSectionRead {
            doc_id: doc.doc_id,
            slug: doc.slug.clone(),
            doc_revision: target_rev,
            parent_doc_id: doc.parent_doc_id,
            parent_revision: doc.parent_pinned_revision,
            section,
            include_children,
            markdown,
        })
    }

    /// Computes a section-level diff between two revisions of `doc_id`.
    pub async fn lineage_diff_revisions(
        &self,
        owner: &Owner,
        doc_id: Uuid,
        from_revision: i64,
        to_revision: Option<i64>,
    ) -> Result<gesang_api::LineageRevisionDiff> {
        let all_docs = load_owner_docs(self.database.executor(), owner.id).await?;
        let doc = all_docs
            .iter()
            .find(|d| d.doc_id == doc_id)
            .ok_or(Error::NotFound)?;
        let target_rev = to_revision.unwrap_or(doc.revision);
        let from_body = self
            .load_revision_body(owner.id, doc, from_revision)
            .await?;
        let to_body = self.load_revision_body(owner.id, doc, target_rev).await?;
        Ok(crate::store::lineage_sections::diff_markdown_revisions(
            doc.doc_id,
            &doc.slug,
            from_revision,
            &from_body,
            target_rev,
            &to_body,
        ))
    }

    /// Patches a single section of `doc_id` with smart non-overlapping rebase vs `409` conflict.
    #[allow(clippy::too_many_arguments)]
    pub async fn lineage_patch_section(
        &self,
        owner: &Owner,
        doc_id: Uuid,
        section_slug: &str,
        expected_revision: i64,
        new_section_markdown: &str,
        summary: Option<&str>,
        include_children: bool,
        actor: &str,
        from_node: bool,
    ) -> Result<SectionPatchOutcome> {
        if new_section_markdown.trim().is_empty() {
            return Err(Error::InvalidCommand(
                "section content must not be empty".into(),
            ));
        }
        let now = Timestamp::now();
        let now_micros = timestamp_micros(now);
        let mut tx = self.database.begin().await?;
        let all_docs = load_owner_docs(tx.executor(), owner.id).await?;
        let by_id: HashMap<Uuid, RawLineageDoc> =
            all_docs.iter().map(|d| (d.doc_id, d.clone())).collect();
        let prev = all_docs
            .iter()
            .find(|d| d.doc_id == doc_id)
            .cloned()
            .ok_or(Error::NotFound)?;
        if from_node && (prev.status == LineageDocStatus::Frozen || prev.decision_id.is_some()) {
            return Err(Error::Forbidden);
        }

        let current_sections =
            crate::store::lineage_sections::parse_markdown_sections(&prev.body_markdown);
        let mut concurrently_changed_sections = Vec::new();

        let target_section = if prev.revision == expected_revision {
            match current_sections
                .iter()
                .find(|s| s.section_slug == section_slug)
            {
                Some(sec) => sec.clone(),
                None => return Err(Error::NotFound),
            }
        } else {
            let expected_row = query(
                tx.executor(),
                "SELECT body_markdown FROM gesang_lineage_revisions \
                 WHERE owner_id = $1 AND doc_id = $2 AND revision = $3",
            )
            .bind(owner.id)
            .bind(doc_id)
            .bind(expected_revision)
            .fetch_optional()
            .await?;
            let Some(expected_row) = expected_row else {
                return Ok(SectionPatchOutcome::Conflict(
                    gesang_api::LineageSectionConflict {
                        code: "revision_conflict".to_owned(),
                        current_revision: prev.revision,
                        changed_sections: current_sections
                            .iter()
                            .map(|s| s.section_slug.clone())
                            .collect(),
                        target_section_diff: None,
                    },
                ));
            };
            let expected_body: String = expected_row.try_get("body_markdown")?;
            let expected_sections =
                crate::store::lineage_sections::parse_markdown_sections(&expected_body);
            let exp_sec = expected_sections
                .iter()
                .find(|s| s.section_slug == section_slug);
            let cur_sec = current_sections
                .iter()
                .find(|s| s.section_slug == section_slug);

            let diff = crate::store::lineage_sections::diff_markdown_revisions(
                doc_id,
                &prev.slug,
                expected_revision,
                &expected_body,
                prev.revision,
                &prev.body_markdown,
            );
            let changed_slugs: Vec<String> = diff
                .added_sections
                .iter()
                .chain(diff.removed_sections.iter())
                .map(|s| s.section_slug.clone())
                .chain(
                    diff.modified_sections
                        .iter()
                        .map(|s| s.section_slug.clone()),
                )
                .collect();

            match (exp_sec, cur_sec) {
                (Some(e), Some(c)) if e.content_sha256 == c.content_sha256 => {
                    concurrently_changed_sections = changed_slugs;
                    c.clone()
                }
                _ => {
                    let target_diff = diff
                        .modified_sections
                        .iter()
                        .find(|m| m.section_slug == section_slug)
                        .map(|m| m.unified_diff.clone());
                    return Ok(SectionPatchOutcome::Conflict(
                        gesang_api::LineageSectionConflict {
                            code: "section_conflict".to_owned(),
                            current_revision: prev.revision,
                            changed_sections: changed_slugs,
                            target_section_diff: target_diff,
                        },
                    ));
                }
            }
        };

        let new_body = crate::store::lineage_sections::splice_section(
            &prev.body_markdown,
            &target_section,
            include_children,
            new_section_markdown,
        );
        if new_body.chars().count() > MAX_BODY_CHARS {
            return Err(Error::InvalidCommand(
                "patched lineage body exceeds 65536 characters".into(),
            ));
        }
        let new_sha = sha256_hex(new_body.as_bytes());
        let new_revision = prev.revision + 1;

        query(
            tx.executor(),
            "UPDATE gesang_lineage_docs \
             SET body_markdown = $1, status = 'draft', revision = $2, content_sha256 = $3, \
                 decision_id = NULL, valid_at = $4, updated_at = $4, frozen_at = NULL \
             WHERE owner_id = $5 AND doc_id = $6",
        )
        .bind(&new_body)
        .bind(new_revision)
        .bind(&new_sha)
        .bind(now_micros)
        .bind(owner.id)
        .bind(doc_id)
        .execute()
        .await?;

        query(
            tx.executor(),
            "INSERT OR REPLACE INTO gesang_lineage_revisions \
                (owner_id, doc_id, revision, body_markdown, content_sha256, summary, actor, created_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(owner.id)
        .bind(doc_id)
        .bind(new_revision)
        .bind(&new_body)
        .bind(&new_sha)
        .bind(summary.unwrap_or("patched section"))
        .bind(actor)
        .bind(now_micros)
        .execute()
        .await?;

        let updated = RawLineageDoc {
            body_markdown: new_body,
            status: LineageDocStatus::Draft,
            revision: new_revision,
            content_sha256: new_sha,
            decision_id: None,
            valid_at: now,
            updated_at: now,
            frozen_at: None,
            ..prev
        };
        let mut updated_map = by_id;
        updated_map.insert(updated.doc_id, updated.clone());
        let record = enrich_doc(&updated, &updated_map);
        tx.commit().await?;
        Ok(SectionPatchOutcome::Applied(Box::new(
            gesang_api::PatchLineageSectionResponse {
                doc: record,
                concurrently_changed_sections,
            },
        )))
    }

    /// Upserts a session's read lease on `doc_id` (and records its parent revision if linked).
    pub async fn record_lineage_lease(
        &self,
        owner_id: Uuid,
        session_key: &str,
        doc_id: Uuid,
        acked_revision: i64,
        parent_doc_id: Option<Uuid>,
        parent_revision_at_read: Option<i64>,
    ) -> Result<()> {
        if session_key.trim().is_empty() {
            return Ok(());
        }
        let now_micros = timestamp_micros(Timestamp::now());
        query(
            self.database.executor(),
            "INSERT INTO gesang_lineage_session_leases \
                (owner_id, session_key, doc_id, acked_revision, parent_doc_id, parent_revision_at_read, updated_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7) \
             ON CONFLICT(owner_id, session_key, doc_id) DO UPDATE SET \
                acked_revision = excluded.acked_revision, \
                parent_doc_id = excluded.parent_doc_id, \
                parent_revision_at_read = excluded.parent_revision_at_read, \
                updated_at = excluded.updated_at",
        )
        .bind(owner_id)
        .bind(session_key)
        .bind(doc_id)
        .bind(acked_revision)
        .bind(parent_doc_id)
        .bind(parent_revision_at_read)
        .bind(now_micros)
        .execute()
        .await?;
        Ok(())
    }

    /// Computes active drift alerts for all lineage documents (and parents) leased by `session_key`.
    pub async fn active_lineage_drifts(
        &self,
        owner_id: Uuid,
        session_key: &str,
    ) -> Result<Vec<gesang_api::LineageDriftAlert>> {
        if session_key.trim().is_empty() {
            return Ok(Vec::new());
        }
        let rows = query(
            self.database.executor(),
            "SELECT doc_id, acked_revision, parent_doc_id, parent_revision_at_read \
             FROM gesang_lineage_session_leases \
             WHERE owner_id = $1 AND session_key = $2",
        )
        .bind(owner_id)
        .bind(session_key)
        .fetch_all()
        .await?;
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let all_docs = load_owner_docs(self.database.executor(), owner_id).await?;
        let by_id: HashMap<Uuid, &RawLineageDoc> = all_docs.iter().map(|d| (d.doc_id, d)).collect();
        let mut alerts = Vec::new();
        let mut seen = HashSet::new();

        let mut push_alert = |doc: &RawLineageDoc, acked_rev: i64, from_body: &str| {
            if !seen.insert(doc.doc_id) {
                return;
            }
            let diff = crate::store::lineage_sections::diff_markdown_revisions(
                doc.doc_id,
                &doc.slug,
                acked_rev,
                from_body,
                doc.revision,
                &doc.body_markdown,
            );
            let mut changed_titles: Vec<String> = diff
                .added_sections
                .iter()
                .chain(diff.removed_sections.iter())
                .map(|s| s.title.clone())
                .chain(diff.modified_sections.iter().map(|s| s.title.clone()))
                .collect();
            changed_titles.dedup();
            alerts.push(gesang_api::LineageDriftAlert {
                doc_id: doc.doc_id,
                doc_title: doc.title.clone(),
                stage: doc.kind,
                acked_revision: acked_rev,
                current_revision: doc.revision,
                changed_section_titles: changed_titles,
            });
        };

        for row in rows {
            let doc_id: Uuid = row.try_get("doc_id")?;
            let acked_rev: i64 = row.try_get("acked_revision")?;
            if let Some(doc) = by_id.get(&doc_id)
                && doc.revision > acked_rev
            {
                let from_body = self
                    .load_revision_body(owner_id, doc, acked_rev)
                    .await
                    .unwrap_or_default();
                push_alert(doc, acked_rev, &from_body);
            }
            let parent_doc_id: Option<Uuid> = row.try_get("parent_doc_id")?;
            let parent_rev: Option<i64> = row.try_get("parent_revision_at_read")?;
            if let (Some(pid), Some(prev_rev)) = (parent_doc_id, parent_rev)
                && let Some(parent) = by_id.get(&pid)
                && parent.revision > prev_rev
            {
                let from_body = self
                    .load_revision_body(owner_id, parent, prev_rev)
                    .await
                    .unwrap_or_default();
                push_alert(parent, prev_rev, &from_body);
            }
        }
        Ok(alerts)
    }

    /// Returns distinct active session keys that hold a stale lease on `doc_id` (or its children).
    pub async fn stale_lease_session_keys_for_doc(
        &self,
        owner_id: Uuid,
        doc_id: Uuid,
        current_revision: i64,
    ) -> Result<Vec<String>> {
        let rows = query(
            self.database.executor(),
            "SELECT DISTINCT session_key FROM gesang_lineage_session_leases \
             WHERE owner_id = $1 AND ((doc_id = $2 AND acked_revision < $3) OR (parent_doc_id = $2 AND parent_revision_at_read < $3))",
        )
        .bind(owner_id)
        .bind(doc_id)
        .bind(current_revision)
        .fetch_all()
        .await?;
        rows.into_iter()
            .map(|r| r.try_get("session_key").map_err(Into::into))
            .collect()
    }
}
