//! SQLite persistence for Wave V1-4 autonomy jobs, quick ideas, and transcript scan cursors.

use gesang_api::{
    AutonomyJobKind, AutonomyJobRecord, AutonomyJobStatus, QuickIdeaCategory, QuickIdeaRecord,
    QuickIdeaSize, QuickIdeaStatus,
};
use jiff::Timestamp;
use uuid::Uuid;

use crate::{
    Error, Owner, Result, Store,
    store::database::{Row, query},
};

fn now_micros() -> i64 {
    Timestamp::now().as_nanosecond().div_euclid(1_000) as i64
}

fn from_micros(raw: i64) -> Timestamp {
    Timestamp::from_nanosecond((raw as i128) * 1_000).unwrap_or_else(|_| Timestamp::now())
}

fn map_job_row(row: Row) -> Result<AutonomyJobRecord> {
    let job_id_raw: String = row.try_get("job_id")?;
    let owner_id_raw: String = row.try_get("owner_id")?;
    let node_id_raw: Option<String> = row.try_get("node_id")?;
    let kind_raw: String = row.try_get("kind")?;
    let status_raw: String = row.try_get("status")?;
    Ok(AutonomyJobRecord {
        job_id: Uuid::parse_str(&job_id_raw).map_err(|_| Error::InvalidMetadata)?,
        owner_id: Uuid::parse_str(&owner_id_raw).map_err(|_| Error::InvalidMetadata)?,
        node_id: node_id_raw.and_then(|s| Uuid::parse_str(&s).ok()),
        kind: AutonomyJobKind::parse(&kind_raw).ok_or(Error::InvalidMetadata)?,
        status: AutonomyJobStatus::parse(&status_raw).ok_or(Error::InvalidMetadata)?,
        target_ref: row.try_get("target_ref")?,
        result_summary: row.try_get("result_summary")?,
        created_at: from_micros(row.try_get("created_at")?),
        updated_at: from_micros(row.try_get("updated_at")?),
    })
}

fn map_idea_row(row: Row) -> Result<QuickIdeaRecord> {
    let idea_id_raw: String = row.try_get("idea_id")?;
    let owner_id_raw: String = row.try_get("owner_id")?;
    let status_raw: String = row.try_get("status")?;
    let cat_raw: Option<String> = row.try_get("category")?;
    let size_raw: Option<String> = row.try_get("size_bucket")?;
    let lineage_raw: Option<String> = row.try_get("lineage_doc_id")?;
    Ok(QuickIdeaRecord {
        idea_id: Uuid::parse_str(&idea_id_raw).map_err(|_| Error::InvalidMetadata)?,
        owner_id: Uuid::parse_str(&owner_id_raw).map_err(|_| Error::InvalidMetadata)?,
        raw_text: row.try_get("raw_text")?,
        status: QuickIdeaStatus::parse(&status_raw).ok_or(Error::InvalidMetadata)?,
        repo_hint: row.try_get("repo_hint")?,
        category: cat_raw.and_then(|s| QuickIdeaCategory::parse(&s)),
        size_bucket: size_raw.and_then(|s| QuickIdeaSize::parse(&s)),
        batch_id: row.try_get("batch_id")?,
        lineage_doc_id: lineage_raw.and_then(|s| Uuid::parse_str(&s).ok()),
        session_id: row.try_get("session_id")?,
        proof_summary: row.try_get("proof_summary")?,
        created_at: from_micros(row.try_get("created_at")?),
        updated_at: from_micros(row.try_get("updated_at")?),
    })
}

impl Store {
    /// Persists a new queued autonomy job.
    pub async fn create_autonomy_job(
        &self,
        owner: &Owner,
        node_id: Option<Uuid>,
        kind: AutonomyJobKind,
        target_ref: Option<&str>,
        payload_json: &str,
    ) -> Result<AutonomyJobRecord> {
        let job_id = Uuid::new_v4();
        let now = now_micros();
        query(
            self.database.executor(),
            "INSERT INTO gesang_autonomy_jobs \
                (job_id, owner_id, node_id, kind, status, target_ref, payload_json, result_summary, created_at, updated_at) \
             VALUES ($1, $2, $3, $4, 'queued', $5, $6, NULL, $7, $7)",
        )
        .bind(job_id.to_string())
        .bind(owner.id.to_string())
        .bind(node_id.map(|id| id.to_string()))
        .bind(kind.as_str())
        .bind(target_ref)
        .bind(payload_json)
        .bind(now)
        .execute()
        .await?;
        Ok(AutonomyJobRecord {
            job_id,
            owner_id: owner.id,
            node_id,
            kind,
            status: AutonomyJobStatus::Queued,
            target_ref: target_ref.map(ToOwned::to_owned),
            result_summary: None,
            created_at: from_micros(now),
            updated_at: from_micros(now),
        })
    }

    /// Updates status and optional summary for an autonomy job.
    pub async fn update_autonomy_job_status(
        &self,
        job_id: Uuid,
        status: AutonomyJobStatus,
        result_summary: Option<&str>,
    ) -> Result<()> {
        let now = now_micros();
        query(
            self.database.executor(),
            "UPDATE gesang_autonomy_jobs SET status = $1, result_summary = COALESCE($2, result_summary), updated_at = $3 WHERE job_id = $4",
        )
        .bind(status.as_str())
        .bind(result_summary)
        .bind(now)
        .bind(job_id.to_string())
        .execute()
        .await?;
        Ok(())
    }

    /// Fetches a single autonomy job owned by `owner`.
    pub async fn get_autonomy_job(
        &self,
        owner_id: Uuid,
        job_id: Uuid,
    ) -> Result<Option<AutonomyJobRecord>> {
        let row = query(
            self.database.executor(),
            "SELECT job_id, owner_id, node_id, kind, status, target_ref, payload_json, result_summary, created_at, updated_at \
             FROM gesang_autonomy_jobs WHERE owner_id = $1 AND job_id = $2",
        )
        .bind(owner_id.to_string())
        .bind(job_id.to_string())
        .fetch_optional()
        .await?;
        row.map(map_job_row).transpose()
    }

    /// Updates `session_id` on all ideas belonging to `batch_id`.
    pub async fn set_idea_batch_session(
        &self,
        owner_id: Uuid,
        batch_id: &str,
        session_id: &str,
    ) -> Result<()> {
        let now = now_micros();
        query(
            self.database.executor(),
            "UPDATE gesang_quick_ideas SET session_id = $1, updated_at = $2 WHERE owner_id = $3 AND batch_id = $4",
        )
        .bind(session_id)
        .bind(now)
        .bind(owner_id.to_string())
        .bind(batch_id)
        .execute()
        .await?;
        Ok(())
    }

    /// Lists queued autonomy jobs for replay when a node connects.
    pub async fn list_queued_autonomy_jobs(
        &self,
        owner_id: Uuid,
        node_id: Uuid,
    ) -> Result<Vec<(AutonomyJobRecord, String)>> {
        let rows = query(
            self.database.executor(),
            "SELECT job_id, owner_id, node_id, kind, status, target_ref, payload_json, result_summary, created_at, updated_at \
             FROM gesang_autonomy_jobs \
             WHERE owner_id = $1 AND status = 'queued' AND (node_id IS NULL OR node_id = $2) \
             ORDER BY created_at ASC LIMIT 20",
        )
        .bind(owner_id.to_string())
        .bind(node_id.to_string())
        .fetch_all()
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let payload: String = row.try_get("payload_json")?;
            out.push((map_job_row(row)?, payload));
        }
        Ok(out)
    }

    /// Lists recent autonomy jobs for `owner`.
    pub async fn list_autonomy_jobs(&self, owner: &Owner) -> Result<Vec<AutonomyJobRecord>> {
        let rows = query(
            self.database.executor(),
            "SELECT job_id, owner_id, node_id, kind, status, target_ref, result_summary, created_at, updated_at \
             FROM gesang_autonomy_jobs WHERE owner_id = $1 ORDER BY created_at DESC LIMIT 100",
        )
        .bind(owner.id.to_string())
        .fetch_all()
        .await?;
        rows.into_iter().map(map_job_row).collect()
    }

    /// Creates a new one-line Quick Idea in the inbox.
    pub async fn create_quick_idea(
        &self,
        owner: &Owner,
        raw_text: &str,
        repo_hint: Option<&str>,
    ) -> Result<QuickIdeaRecord> {
        let trimmed = raw_text.trim();
        if trimmed.is_empty() || trimmed.chars().count() > 1_000 {
            return Err(Error::InvalidCommand(
                "idea text must be between 1 and 1000 characters".into(),
            ));
        }
        let idea_id = Uuid::new_v4();
        let now = now_micros();
        query(
            self.database.executor(),
            "INSERT INTO gesang_quick_ideas \
                (idea_id, owner_id, raw_text, status, repo_hint, category, size_bucket, batch_id, lineage_doc_id, session_id, proof_summary, created_at, updated_at) \
             VALUES ($1, $2, $3, 'inbox', $4, NULL, NULL, NULL, NULL, NULL, NULL, $5, $5)",
        )
        .bind(idea_id.to_string())
        .bind(owner.id.to_string())
        .bind(trimmed)
        .bind(repo_hint)
        .bind(now)
        .execute()
        .await?;
        Ok(QuickIdeaRecord {
            idea_id,
            owner_id: owner.id,
            raw_text: trimmed.to_owned(),
            status: QuickIdeaStatus::Inbox,
            repo_hint: repo_hint.map(ToOwned::to_owned),
            category: None,
            size_bucket: None,
            batch_id: None,
            lineage_doc_id: None,
            session_id: None,
            proof_summary: None,
            created_at: from_micros(now),
            updated_at: from_micros(now),
        })
    }

    /// Lists Quick Ideas owned by `owner`.
    pub async fn list_quick_ideas(&self, owner: &Owner) -> Result<Vec<QuickIdeaRecord>> {
        let rows = query(
            self.database.executor(),
            "SELECT idea_id, owner_id, raw_text, status, repo_hint, category, size_bucket, batch_id, lineage_doc_id, session_id, proof_summary, created_at, updated_at \
             FROM gesang_quick_ideas WHERE owner_id = $1 ORDER BY created_at DESC LIMIT 200",
        )
        .bind(owner.id.to_string())
        .fetch_all()
        .await?;
        rows.into_iter().map(map_idea_row).collect()
    }

    /// Records triage classification for a Quick Idea.
    pub async fn apply_idea_triage(
        &self,
        owner_id: Uuid,
        idea_id: Uuid,
        category: QuickIdeaCategory,
        size_bucket: QuickIdeaSize,
        repo_hint: Option<&str>,
        lineage_doc_id: Option<Uuid>,
    ) -> Result<()> {
        let next_status = match size_bucket {
            QuickIdeaSize::Small => QuickIdeaStatus::QueuedSmall,
            QuickIdeaSize::Large => QuickIdeaStatus::Inbox,
        };
        let now = now_micros();
        query(
            self.database.executor(),
            "UPDATE gesang_quick_ideas \
             SET status = $1, category = $2, size_bucket = $3, repo_hint = COALESCE($4, repo_hint), \
                 lineage_doc_id = COALESCE($5, lineage_doc_id), updated_at = $6 \
             WHERE owner_id = $7 AND idea_id = $8",
        )
        .bind(next_status.as_str())
        .bind(category.as_str())
        .bind(size_bucket.as_str())
        .bind(repo_hint)
        .bind(lineage_doc_id.map(|id| id.to_string()))
        .bind(now)
        .bind(owner_id.to_string())
        .bind(idea_id.to_string())
        .execute()
        .await?;
        Ok(())
    }

    /// Marks dispatched ideas with a batch identifier and optional session ID.
    pub async fn mark_ideas_dispatched(
        &self,
        owner_id: Uuid,
        idea_ids: &[Uuid],
        batch_id: &str,
        session_id: Option<&str>,
    ) -> Result<()> {
        let now = now_micros();
        for id in idea_ids {
            query(
                self.database.executor(),
                "UPDATE gesang_quick_ideas \
                 SET status = 'dispatched', batch_id = $1, session_id = COALESCE($2, session_id), updated_at = $3 \
                 WHERE owner_id = $4 AND idea_id = $5",
            )
            .bind(batch_id)
            .bind(session_id)
            .bind(now)
            .bind(owner_id.to_string())
            .bind(id.to_string())
            .execute()
            .await?;
        }
        Ok(())
    }

    /// Marks a batch of ideas complete with human-readable verification proof.
    pub async fn complete_idea_batch(
        &self,
        owner_id: Uuid,
        batch_id: &str,
        proof_summary: &str,
    ) -> Result<()> {
        let now = now_micros();
        query(
            self.database.executor(),
            "UPDATE gesang_quick_ideas \
             SET status = 'done', proof_summary = $1, updated_at = $2 \
             WHERE owner_id = $3 AND batch_id = $4",
        )
        .bind(proof_summary)
        .bind(now)
        .bind(owner_id.to_string())
        .bind(batch_id)
        .execute()
        .await?;
        Ok(())
    }

    /// Returns the stored transcript scan byte offset for `(node_id, source_key)`.
    pub async fn get_node_scan_cursor(&self, node_id: Uuid, source_key: &str) -> Result<i64> {
        let row = query(
            self.database.executor(),
            "SELECT byte_offset FROM gesang_node_scan_cursors WHERE node_id = $1 AND source_key = $2",
        )
        .bind(node_id.to_string())
        .bind(source_key)
        .fetch_optional()
        .await?;
        match row {
            Some(r) => Ok(r.try_get("byte_offset")?),
            None => Ok(0),
        }
    }

    /// Upserts the stored transcript scan byte offset for `(node_id, source_key)`.
    pub async fn set_node_scan_cursor(
        &self,
        node_id: Uuid,
        source_key: &str,
        byte_offset: i64,
    ) -> Result<()> {
        let now = now_micros();
        query(
            self.database.executor(),
            "INSERT INTO gesang_node_scan_cursors (node_id, source_key, byte_offset, updated_at) \
             VALUES ($1, $2, $3, $4) \
             ON CONFLICT(node_id, source_key) DO UPDATE SET byte_offset = excluded.byte_offset, updated_at = excluded.updated_at",
        )
        .bind(node_id.to_string())
        .bind(source_key)
        .bind(byte_offset)
        .bind(now)
        .execute()
        .await?;
        Ok(())
    }
}
