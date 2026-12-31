//! SQLite + FTS5 persistence for the owner-governed global memory hub.

use std::collections::HashSet;

use gesang_api::{
    DecisionCardView, DecisionKind, DecisionOption, DecisionOptionStyle, DecisionSettlement,
    DecisionStatus, MemoryCategory, MemoryRecord, MemorySearchHit, MemorySnapshotResponse,
    MemoryStatus, ProposeMemoryRequest, ProposeMemoryResponse,
};
use jiff::Timestamp;
use serde_json::json;
use uuid::Uuid;

use crate::{
    Error, Owner, Result, Store,
    store::database::{Row, query},
};

const MAX_TITLE_CHARS: usize = 200;
const MAX_BODY_CHARS: usize = 8_192;
const MAX_SCOPE_CHARS: usize = 100;
const MIN_SNAPSHOT_TOKENS: u64 = 128;
const MAX_SNAPSHOT_TOKENS: u64 = 8_000;
const MIN_COMPACT_CHARS: u64 = 512;
const MAX_COMPACT_CHARS: u64 = 6_000;
const MAX_COMPACT_EXCERPT_CHARS: usize = 150;
const MAX_BATCH_IDS: usize = 50;
const DEFAULT_SNAPSHOT_HEADER: &str = "# Decision-Maker Core Memory\n\n";
const MEMORY_HUB_NODE_NAME: &str = "Memory Hub";
const SUMMARY_MAX_CHARS: usize = 180;
const COMPACT_FOOTER_NONE_OMITTED: &str = "\nUse memory_search or memory_get(ids) for full details, and memory_propose to suggest new durable rules.\n";

/// Settled non-freeze decision row scanned by the automatic distillation engine.
#[derive(Clone, Debug)]
pub struct SettledDecisionForRsi {
    /// Decision identifier.
    pub decision_id: Uuid,
    /// Owning user identifier.
    pub owner_id: Uuid,
    /// Optional source node identifier.
    pub node_id: Option<Uuid>,
    /// Source session identifier.
    pub session_id: String,
    /// Decision kind (never `approval_freeze`).
    pub kind: DecisionKind,
    /// Decision title.
    pub title: String,
    /// Decision summary.
    pub summary: String,
    /// Structured detail payload.
    pub detail: serde_json::Value,
    /// Final settlement outcome.
    pub resolution: DecisionSettlement,
    /// Settlement timestamp in microseconds since Unix epoch.
    pub resolved_at_micros: i64,
}

impl Store {
    /// Proposes a `candidate` memory and atomically opens a pending `approval_freeze` decision.
    pub async fn propose_memory(
        &self,
        owner: &Owner,
        source_node_id: Option<Uuid>,
        req: &ProposeMemoryRequest,
    ) -> Result<ProposeMemoryResponse> {
        let title = req.title.trim();
        let body = req.body.trim();
        let scope = req
            .scope
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("global");

        if title.is_empty() || title.chars().count() > MAX_TITLE_CHARS {
            return Err(Error::InvalidCommand(
                "memory title must be between 1 and 200 characters".into(),
            ));
        }
        if body.is_empty() || body.chars().count() > MAX_BODY_CHARS {
            return Err(Error::InvalidCommand(
                "memory body must be between 1 and 8192 characters".into(),
            ));
        }
        if scope.chars().count() > MAX_SCOPE_CHARS {
            return Err(Error::InvalidCommand(
                "memory scope must not exceed 100 characters".into(),
            ));
        }

        let source_session_id = req
            .source_session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        let now = Timestamp::now();
        let now_micros = timestamp_micros(now);
        let memory_id = Uuid::new_v4();
        let decision_id = Uuid::new_v4();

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
            MEMORY_HUB_NODE_NAME.to_owned()
        };

        if let Some(supersedes_id) = req.supersedes_memory_id {
            let exists = query(
                tx.executor(),
                "SELECT 1 FROM gesang_memories WHERE owner_id = $1 AND memory_id = $2",
            )
            .bind(owner.id)
            .bind(supersedes_id)
            .fetch_optional()
            .await?;
            if exists.is_none() {
                return Err(Error::NotFound);
            }
        }

        let decision_session_id = source_session_id
            .clone()
            .unwrap_or_else(|| "memory-hub".to_owned());
        let external_ref = format!("memory-propose:{memory_id}");
        let decision_title = format!("Freeze memory: {title}");
        let summary = format!(
            "[{}/{}] {}",
            req.category.as_str(),
            scope,
            truncate_chars(body, SUMMARY_MAX_CHARS)
        );
        let detail = json!({
            "memoryId": memory_id,
            "category": req.category.as_str(),
            "scope": scope,
            "title": title,
            "body": body,
            "supersedesMemoryId": req.supersedes_memory_id,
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
            "INSERT INTO gesang_memories(\
                memory_id, owner_id, category, scope, title, body, status, revision, \
                source_node_id, source_session_id, supersedes_memory_id, decision_id, \
                created_at, updated_at, valid_at, invalid_at\
             ) VALUES($1, $2, $3, $4, $5, $6, 'candidate', 1, $7, $8, $9, $10, $11, $11, NULL, NULL)",
        )
        .bind(memory_id)
        .bind(owner.id)
        .bind(req.category.as_str())
        .bind(scope)
        .bind(title)
        .bind(body)
        .bind(source_node_id)
        .bind(source_session_id.as_deref())
        .bind(req.supersedes_memory_id)
        .bind(decision_id)
        .bind(now_micros)
        .execute()
        .await?;

        tx.commit().await?;

        let memory = MemoryRecord {
            memory_id,
            owner_id: owner.id,
            category: req.category,
            scope: scope.to_owned(),
            title: title.to_owned(),
            body: body.to_owned(),
            status: MemoryStatus::Candidate,
            revision: 1,
            source_node_id,
            source_session_id,
            supersedes_memory_id: req.supersedes_memory_id,
            decision_id: Some(decision_id),
            created_at: now,
            updated_at: now,
            approved_at: None,
            revoked_at: None,
            valid_at: None,
            invalid_at: None,
        };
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
        Ok(ProposeMemoryResponse { memory, decision })
    }

    /// Settles a `candidate` memory bound to an `approval_freeze` decision.
    pub async fn settle_memory_from_decision(
        &self,
        owner: &Owner,
        decision_id: Uuid,
        approved: bool,
    ) -> Result<Option<MemoryRecord>> {
        let now = Timestamp::now();
        let now_micros = timestamp_micros(now);
        let mut tx = self.database.begin().await?;

        let row = query(
            tx.executor(),
            "SELECT memory_id, owner_id, category, scope, title, body, status, revision, \
                    source_node_id, source_session_id, supersedes_memory_id, decision_id, \
                    created_at, updated_at, approved_at, revoked_at, valid_at, invalid_at \
             FROM gesang_memories \
             WHERE owner_id = $1 AND decision_id = $2 AND status = 'candidate'",
        )
        .bind(owner.id)
        .bind(decision_id)
        .fetch_optional()
        .await?;

        let Some(row) = row else {
            tx.commit().await?;
            return Ok(None);
        };
        let mut record = read_memory_record(&row)?;

        if approved {
            query(
                tx.executor(),
                "UPDATE gesang_memories \
                 SET status = 'approved', approved_at = $1, valid_at = $1, updated_at = $1, revision = revision + 1 \
                 WHERE owner_id = $2 AND memory_id = $3 AND status = 'candidate'",
            )
            .bind(now_micros)
            .bind(owner.id)
            .bind(record.memory_id)
            .execute()
            .await?;

            if let Some(older_id) = record.supersedes_memory_id {
                query(
                    tx.executor(),
                    "UPDATE gesang_memories \
                     SET status = 'superseded', invalid_at = $1, updated_at = $1, revision = revision + 1 \
                     WHERE owner_id = $2 AND memory_id = $3 AND status = 'approved'",
                )
                .bind(now_micros)
                .bind(owner.id)
                .bind(older_id)
                .execute()
                .await?;
            }

            record.status = MemoryStatus::Approved;
            record.approved_at = Some(now);
            record.valid_at = Some(now);
        } else {
            query(
                tx.executor(),
                "UPDATE gesang_memories \
                 SET status = 'revoked', revoked_at = $1, invalid_at = $1, updated_at = $1, revision = revision + 1 \
                 WHERE owner_id = $2 AND memory_id = $3 AND status = 'candidate'",
            )
            .bind(now_micros)
            .bind(owner.id)
            .bind(record.memory_id)
            .execute()
            .await?;

            record.status = MemoryStatus::Revoked;
            record.revoked_at = Some(now);
            record.invalid_at = Some(now);
        }

        record.updated_at = now;
        record.revision += 1;
        tx.commit().await?;
        Ok(Some(record))
    }

    /// Lists memories owned by `owner`, filtered optionally by `status` and `category`.
    pub async fn list_memories(
        &self,
        owner: &Owner,
        status: Option<MemoryStatus>,
        category: Option<MemoryCategory>,
    ) -> Result<Vec<MemoryRecord>> {
        let rows = query(
            self.database.executor(),
            "SELECT memory_id, owner_id, category, scope, title, body, status, revision, \
                    source_node_id, source_session_id, supersedes_memory_id, decision_id, \
                    created_at, updated_at, approved_at, revoked_at, valid_at, invalid_at \
             FROM gesang_memories \
             WHERE owner_id = $1 \
             ORDER BY created_at DESC, memory_id ASC",
        )
        .bind(owner.id)
        .fetch_all()
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let record = read_memory_record(&row)?;
            if let Some(expected_status) = status
                && record.status != expected_status
            {
                continue;
            }
            if let Some(expected_category) = category
                && record.category != expected_category
            {
                continue;
            }
            out.push(record);
        }
        Ok(out)
    }

    /// Returns approved memories owned by `owner` matching `ids` (capped at 50 IDs).
    pub async fn get_memories_by_ids(
        &self,
        owner: &Owner,
        ids: &[Uuid],
    ) -> Result<Vec<MemoryRecord>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut seen = HashSet::new();
        let bounded: Vec<Uuid> = ids
            .iter()
            .copied()
            .filter(|id| seen.insert(*id))
            .take(MAX_BATCH_IDS)
            .collect();
        if bounded.is_empty() {
            return Ok(Vec::new());
        }

        let mut out = Vec::with_capacity(bounded.len());
        for id in bounded {
            if let Some(row) = query(
                self.database.executor(),
                "SELECT memory_id, owner_id, category, scope, title, body, status, revision, \
                        source_node_id, source_session_id, supersedes_memory_id, decision_id, \
                        created_at, updated_at, approved_at, revoked_at, valid_at, invalid_at \
                 FROM gesang_memories \
                 WHERE owner_id = $1 AND status = 'approved' AND memory_id = $2",
            )
            .bind(owner.id)
            .bind(id)
            .fetch_optional()
            .await?
            {
                out.push(read_memory_record(&row)?);
            }
        }
        out.sort_by_key(|a| (a.created_at, a.memory_id));
        Ok(out)
    }

    /// Builds a deterministic append-only prefix snapshot of approved memories within `max_tokens`.
    pub async fn memory_snapshot(
        &self,
        owner: &Owner,
        max_tokens: u64,
    ) -> Result<MemorySnapshotResponse> {
        let budget = max_tokens.clamp(MIN_SNAPSHOT_TOKENS, MAX_SNAPSHOT_TOKENS);
        let rows = query(
            self.database.executor(),
            "SELECT memory_id, owner_id, category, scope, title, body, status, revision, \
                    source_node_id, source_session_id, supersedes_memory_id, decision_id, \
                    created_at, updated_at, approved_at, revoked_at, valid_at, invalid_at \
             FROM gesang_memories \
             WHERE owner_id = $1 AND status = 'approved' \
             ORDER BY created_at ASC, memory_id ASC",
        )
        .bind(owner.id)
        .fetch_all()
        .await?;

        let total = rows.len() as u64;
        let mut rendered = String::from(DEFAULT_SNAPSHOT_HEADER);
        let mut memories = Vec::with_capacity(rows.len());
        let mut truncated = false;
        let mut max_revision = 0_i64;

        for row in rows {
            let record = read_memory_record(&row)?;
            let line = format!(
                "- [{}/{}] {}: {}\n",
                record.category.as_str(),
                record.scope,
                record.title,
                record.body
            );
            let candidate_tokens = estimate_tokens(&(rendered.len() + line.len()))
                .max(estimate_tokens_str(&rendered) + estimate_tokens_str(&line));
            if !memories.is_empty() && candidate_tokens > budget {
                truncated = true;
                break;
            }
            rendered.push_str(&line);
            max_revision = max_revision.max(record.revision);
            memories.push(record);
        }

        let omitted_count = total.saturating_sub(memories.len() as u64);
        let rendered_chars = rendered.chars().count() as u64;
        let estimated_tokens = estimate_tokens_str(&rendered);
        Ok(MemorySnapshotResponse {
            revision: max_revision,
            estimated_tokens,
            max_tokens: budget,
            truncated,
            omitted_count,
            rendered_chars,
            memories,
            rendered_prefix: rendered,
        })
    }

    /// Builds a compact single-line progressive index strictly bounded by `max_chars` (`512..=6000`).
    ///
    /// Orders `rule` first, then `decision`, `pitfall`, `preference` (ascending `(created_at, memory_id)`
    /// within each category). Never cuts mid-item and appends an explicit elision banner when any
    /// approved memories are omitted.
    pub async fn memory_snapshot_compact(
        &self,
        owner: &Owner,
        max_chars: u64,
    ) -> Result<MemorySnapshotResponse> {
        let budget = max_chars.clamp(MIN_COMPACT_CHARS, MAX_COMPACT_CHARS) as usize;
        let rows = query(
            self.database.executor(),
            "SELECT memory_id, owner_id, category, scope, title, body, status, revision, \
                    source_node_id, source_session_id, supersedes_memory_id, decision_id, \
                    created_at, updated_at, approved_at, revoked_at, valid_at, invalid_at \
             FROM gesang_memories \
             WHERE owner_id = $1 AND status = 'approved' \
             ORDER BY created_at ASC, memory_id ASC",
        )
        .bind(owner.id)
        .fetch_all()
        .await?;

        let mut all_memories = Vec::with_capacity(rows.len());
        let mut max_revision = 0_i64;
        for row in rows {
            let record = read_memory_record(&row)?;
            max_revision = max_revision.max(record.revision);
            all_memories.push(record);
        }

        if all_memories.is_empty() {
            return Ok(MemorySnapshotResponse {
                revision: 0,
                estimated_tokens: 0,
                max_tokens: (budget as u64).div_ceil(3),
                truncated: false,
                omitted_count: 0,
                rendered_chars: 0,
                memories: Vec::new(),
                rendered_prefix: String::new(),
            });
        }

        // Priority order: rule -> decision -> pitfall -> preference (stable within each tier).
        all_memories.sort_by_key(|m| (category_priority(m.category), m.created_at, m.memory_id));

        let total = all_memories.len();
        let header = format!("# Decision-Maker Core Memory (r{max_revision})\n");
        let worst_elision = compact_elision_footer(total as u64);
        let max_footer_reserve = worst_elision
            .chars()
            .count()
            .max(COMPACT_FOOTER_NONE_OMITTED.chars().count());

        let mut rendered = header;
        let mut included = Vec::with_capacity(total);
        for record in all_memories {
            let excerpt = collapse_and_truncate(&record.body, MAX_COMPACT_EXCERPT_CHARS);
            let title = collapse_and_truncate(&record.title, MAX_TITLE_CHARS);
            let line = format!(
                "- [{}] ({}/{}) {}: {}\n",
                record.memory_id,
                record.category.as_str(),
                record.scope,
                title,
                excerpt
            );
            let projected_chars =
                rendered.chars().count() + line.chars().count() + max_footer_reserve;
            if projected_chars > budget {
                break;
            }
            rendered.push_str(&line);
            included.push(record);
        }

        let omitted_count = total.saturating_sub(included.len()) as u64;
        let truncated = omitted_count > 0;
        if truncated {
            rendered.push_str(&compact_elision_footer(omitted_count));
        } else {
            rendered.push_str(COMPACT_FOOTER_NONE_OMITTED);
        }

        let rendered_chars = rendered.chars().count() as u64;
        let estimated_tokens = estimate_tokens_str(&rendered);
        Ok(MemorySnapshotResponse {
            revision: max_revision,
            estimated_tokens,
            max_tokens: (budget as u64).div_ceil(3),
            truncated,
            omitted_count,
            rendered_chars,
            memories: included,
            rendered_prefix: rendered,
        })
    }

    /// Searches approved memories owned by `owner` using SQLite FTS5 with safe query tokenization.
    pub async fn search_memories(
        &self,
        owner: &Owner,
        raw_query: &str,
        limit: u64,
    ) -> Result<Vec<MemorySearchHit>> {
        let Some(match_query) = sanitize_fts_query(raw_query) else {
            return Ok(Vec::new());
        };
        let bounded = limit.clamp(1, 100) as i64;
        let rows = query(
            self.database.executor(),
            "SELECT m.memory_id, m.owner_id, m.category, m.scope, m.title, m.body, m.status, \
                    m.revision, m.source_node_id, m.source_session_id, m.supersedes_memory_id, \
                    m.decision_id, m.created_at, m.updated_at, m.approved_at, m.revoked_at, \
                    m.valid_at, m.invalid_at, \
                    bm25(gesang_memories_fts) AS rank, \
                    snippet(gesang_memories_fts, 1, '[', ']', '...', 12) AS snippet \
             FROM gesang_memories_fts \
             JOIN gesang_memories m ON m.rowid = gesang_memories_fts.rowid \
             WHERE gesang_memories_fts MATCH $1 \
               AND m.owner_id = $2 \
               AND m.status = 'approved' \
             ORDER BY rank ASC \
             LIMIT $3",
        )
        .bind(&match_query)
        .bind(owner.id)
        .bind(bounded)
        .fetch_all()
        .await?;

        let mut hits = Vec::with_capacity(rows.len());
        for row in rows {
            let memory = read_memory_record(&row)?;
            let rank: f64 = row.try_get("rank")?;
            let snippet: String = row.try_get("snippet")?;
            hits.push(MemorySearchHit {
                memory,
                rank,
                snippet,
            });
        }
        Ok(hits)
    }

    /// Immediately revokes an owner's memory record so it disappears from snapshot and search.
    pub async fn revoke_memory(&self, owner: &Owner, memory_id: Uuid) -> Result<MemoryRecord> {
        let now = Timestamp::now();
        let now_micros = timestamp_micros(now);
        let mut tx = self.database.begin().await?;
        let existing = query(
            tx.executor(),
            "SELECT memory_id, owner_id, category, scope, title, body, status, revision, \
                    source_node_id, source_session_id, supersedes_memory_id, decision_id, \
                    created_at, updated_at, approved_at, revoked_at, valid_at, invalid_at \
             FROM gesang_memories \
             WHERE owner_id = $1 AND memory_id = $2",
        )
        .bind(owner.id)
        .bind(memory_id)
        .fetch_optional()
        .await?
        .ok_or(Error::NotFound)?;

        let mut record = read_memory_record(&existing)?;
        if record.status == MemoryStatus::Revoked {
            tx.commit().await?;
            return Ok(record);
        }

        query(
            tx.executor(),
            "UPDATE gesang_memories \
             SET status = 'revoked', revoked_at = $1, invalid_at = $1, updated_at = $1, revision = revision + 1 \
             WHERE owner_id = $2 AND memory_id = $3",
        )
        .bind(now_micros)
        .bind(owner.id)
        .bind(memory_id)
        .execute()
        .await?;

        tx.commit().await?;
        record.status = MemoryStatus::Revoked;
        record.revoked_at = Some(now);
        record.invalid_at = Some(now);
        record.updated_at = now;
        record.revision += 1;
        Ok(record)
    }

    /// Lists distinct owners that have settled non-freeze decisions at or after `since_micros`.
    pub async fn list_owners_with_recent_decisions(&self, since_micros: i64) -> Result<Vec<Owner>> {
        let rows = query(
            self.database.executor(),
            "SELECT DISTINCT owner_id FROM gesang_decisions \
             WHERE kind != 'approval_freeze' \
               AND status = 'resolved' \
               AND resolved_at IS NOT NULL \
               AND resolved_at >= $1",
        )
        .bind(since_micros)
        .fetch_all()
        .await?;
        let mut owners = Vec::with_capacity(rows.len());
        for row in rows {
            owners.push(Owner {
                id: row.try_get("owner_id")?,
            });
        }
        Ok(owners)
    }

    /// Returns the most recent distillation watermark recorded for `owner`, if any.
    pub async fn last_rsi_watermark(&self, owner: &Owner) -> Result<Option<i64>> {
        let row = query(
            self.database.executor(),
            "SELECT watermark_micros FROM gesang_rsi_runs \
             WHERE owner_id = $1 \
             ORDER BY created_at DESC \
             LIMIT 1",
        )
        .bind(owner.id)
        .fetch_optional()
        .await?;
        match row {
            Some(r) => Ok(Some(r.try_get("watermark_micros")?)),
            None => Ok(None),
        }
    }

    /// Counts how many distillation candidates were proposed for `owner` since `since_micros`.
    pub async fn weekly_rsi_candidates_used(
        &self,
        owner: &Owner,
        since_micros: i64,
    ) -> Result<u64> {
        let row = query(
            self.database.executor(),
            "SELECT COALESCE(SUM(candidates_proposed), 0) AS total \
             FROM gesang_rsi_runs \
             WHERE owner_id = $1 AND created_at >= $2",
        )
        .bind(owner.id)
        .bind(since_micros)
        .fetch_one()
        .await?;
        let total: i64 = row.try_get("total")?;
        Ok(total.max(0) as u64)
    }

    /// Lists settled non-freeze decisions for `owner` with `resolved_at > since_micros`.
    pub async fn list_settled_decisions_since(
        &self,
        owner: &Owner,
        since_micros: i64,
    ) -> Result<Vec<SettledDecisionForRsi>> {
        let rows = query(
            self.database.executor(),
            "SELECT decision_id, owner_id, node_id, session_id, kind, title, summary, \
                    detail_json, resolution_json, resolved_at \
             FROM gesang_decisions \
             WHERE owner_id = $1 \
               AND kind != 'approval_freeze' \
               AND status = 'resolved' \
               AND resolved_at IS NOT NULL \
               AND resolved_at > $2 \
             ORDER BY resolved_at ASC, decision_id ASC",
        )
        .bind(owner.id)
        .bind(since_micros)
        .fetch_all()
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let kind_raw: String = row.try_get("kind")?;
            let Some(kind) = DecisionKind::parse(&kind_raw) else {
                continue;
            };
            let detail_raw: String = row.try_get("detail_json")?;
            let resolution_raw: Option<String> = row.try_get("resolution_json")?;
            let Some(res_str) = resolution_raw else {
                continue;
            };
            let Ok(resolution) = serde_json::from_str::<DecisionSettlement>(&res_str) else {
                continue;
            };
            out.push(SettledDecisionForRsi {
                decision_id: row.try_get("decision_id")?,
                owner_id: row.try_get("owner_id")?,
                node_id: row.try_get("node_id")?,
                session_id: row.try_get("session_id")?,
                kind,
                title: row.try_get("title")?,
                summary: row.try_get("summary")?,
                detail: serde_json::from_str(&detail_raw).unwrap_or_else(|_| json!({})),
                resolution,
                resolved_at_micros: row.try_get("resolved_at")?,
            });
        }
        Ok(out)
    }

    /// Persists an audit row in `gesang_rsi_runs` and returns its generated `run_id`.
    pub async fn record_rsi_run(
        &self,
        owner: &Owner,
        watermark_micros: i64,
        decisions_scanned: u64,
        candidates_proposed: u64,
        skipped_duplicates: u64,
        trigger_kind: &str,
    ) -> Result<Uuid> {
        let run_id = Uuid::new_v4();
        let now_micros = timestamp_micros(Timestamp::now());
        query(
            self.database.executor(),
            "INSERT INTO gesang_rsi_runs(\
                run_id, owner_id, watermark_micros, decisions_scanned, \
                candidates_proposed, skipped_duplicates, trigger_kind, created_at\
             ) VALUES($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(run_id)
        .bind(owner.id)
        .bind(watermark_micros)
        .bind(decisions_scanned as i64)
        .bind(candidates_proposed as i64)
        .bind(skipped_duplicates as i64)
        .bind(trigger_kind)
        .bind(now_micros)
        .execute()
        .await?;
        Ok(run_id)
    }
}

fn read_memory_record(row: &Row) -> Result<MemoryRecord> {
    let category_raw: String = row.try_get("category")?;
    let category = MemoryCategory::parse(&category_raw).ok_or(Error::InvalidMetadata)?;
    let status_raw: String = row.try_get("status")?;
    let status = MemoryStatus::parse(&status_raw).ok_or(Error::InvalidMetadata)?;
    Ok(MemoryRecord {
        memory_id: row.try_get("memory_id")?,
        owner_id: row.try_get("owner_id")?,
        category,
        scope: row.try_get("scope")?,
        title: row.try_get("title")?,
        body: row.try_get("body")?,
        status,
        revision: row.try_get("revision")?,
        source_node_id: row.try_get("source_node_id")?,
        source_session_id: row.try_get("source_session_id")?,
        supersedes_memory_id: row.try_get("supersedes_memory_id")?,
        decision_id: row.try_get("decision_id")?,
        created_at: row.timestamp("created_at")?,
        updated_at: row.timestamp("updated_at")?,
        approved_at: row.optional_timestamp("approved_at")?,
        revoked_at: row.optional_timestamp("revoked_at")?,
        valid_at: row.optional_timestamp("valid_at")?,
        invalid_at: row.optional_timestamp("invalid_at")?,
    })
}

fn category_priority(category: MemoryCategory) -> u8 {
    match category {
        MemoryCategory::Rule => 0,
        MemoryCategory::Decision => 1,
        MemoryCategory::Pitfall => 2,
        MemoryCategory::Preference => 3,
    }
}

fn compact_elision_footer(omitted_count: u64) -> String {
    format!(
        "\n({omitted_count} more approved memories not shown; call memory_search or memory_get(ids) via gesang-mcp when relevant.)\n"
    )
}

fn collapse_and_truncate(text: &str, max_chars: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&collapsed, max_chars)
}

const MAX_FTS_QUERY_BYTES: usize = 512;
const MAX_FTS_TERMS: usize = 16;
const MAX_PENDING_NODE_FREEZES: i64 = 50;

/// Converts arbitrary user input (including `C++`, `pd-balanced`, `us-west1`, `foo:bar`)
/// into safe quoted FTS5 prefix terms joined by `AND` (bounded to 512 bytes and 16 terms).
fn sanitize_fts_query(raw: &str) -> Option<String> {
    let bounded = if raw.len() > MAX_FTS_QUERY_BYTES {
        let mut end = MAX_FTS_QUERY_BYTES;
        while !raw.is_char_boundary(end) {
            end -= 1;
        }
        &raw[..end]
    } else {
        raw
    };
    let mut terms = Vec::new();
    for part in bounded.split_whitespace() {
        if terms.len() >= MAX_FTS_TERMS {
            break;
        }
        let cleaned: String = part
            .chars()
            .filter(|ch| !ch.is_control() && *ch != '"' && *ch != '\0')
            .collect();
        let trimmed = cleaned.trim_matches(|ch: char| ch == '*' || ch == '^');
        if trimmed.is_empty() {
            continue;
        }
        terms.push(format!("\"{trimmed}\"*"));
    }
    if terms.is_empty() {
        None
    } else {
        Some(terms.join(" AND "))
    }
}

fn estimate_tokens_str(text: &str) -> u64 {
    (text.chars().count() as u64).div_ceil(3)
}

fn estimate_tokens(char_upper_bound: &usize) -> u64 {
    (*char_upper_bound as u64).div_ceil(3)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{collected}...")
    } else {
        collected
    }
}

fn timestamp_micros(ts: Timestamp) -> i64 {
    ts.as_nanosecond().div_euclid(1_000) as i64
}

#[cfg(test)]
mod tests {
    use super::sanitize_fts_query;

    #[test]
    fn sanitize_fts_query_handles_punctuation_and_empty_input() {
        assert_eq!(sanitize_fts_query("   \t\n "), None);
        assert_eq!(
            sanitize_fts_query("pd-balanced us-west1 C++ foo:bar \"quoted\""),
            Some(
                "\"pd-balanced\"* AND \"us-west1\"* AND \"C++\"* AND \"foo:bar\"* AND \"quoted\"*"
                    .to_owned()
            )
        );
        assert_eq!(sanitize_fts_query("***"), None);
    }
}
