//! SQLite persistence for dynamic `1..N` multi-host nodes, sessions, decisions, and commands.

use std::collections::{HashMap, HashSet};

use gesang_api::{
    DecisionCardView, DecisionKind, DecisionOpenPayload, DecisionOption, DecisionSettlement,
    DecisionStatus, EnrollNodeRequest, NodeOs, NodeRecord, NodeStatus, RemoteSessionStatus,
    RemoteSessionView, SessionAdapter, SyncSessionItem,
};
use jiff::{SignedDuration, Timestamp};
use serde_json::Value;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    Error, Owner, Result, Store,
    store::{
        auth::{constant_time_eq, generate_secret, sha256_bytes},
        database::{Row, query},
    },
};

/// Default lifetime for a single-use node enrollment token (15 minutes).
pub const DEFAULT_NODE_ENROLLMENT_TTL: SignedDuration = SignedDuration::from_secs(15 * 60);

/// Maximum allowed lifetime for a single-use node enrollment token (24 hours).
pub const MAX_NODE_ENROLLMENT_TTL: SignedDuration = SignedDuration::from_secs(24 * 60 * 60);

/// Newly issued one-time node enrollment token (plaintext returned once).
#[derive(Clone)]
pub struct IssuedNodeEnrollment {
    /// Enrollment record identifier.
    pub enrollment_id: Uuid,
    /// Owning user identifier.
    pub owner_id: Uuid,
    /// Single-use plaintext token; only its SHA-256 hash is stored.
    pub enrollment_token: Zeroizing<String>,
    /// Suggested node display name.
    pub suggested_name: String,
    /// Default tags assigned at enrollment.
    pub tags: Vec<String>,
    /// Expiration timestamp.
    pub expires_at: Timestamp,
}

impl std::fmt::Debug for IssuedNodeEnrollment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IssuedNodeEnrollment")
            .field("enrollment_id", &self.enrollment_id)
            .field("owner_id", &self.owner_id)
            .field("suggested_name", &self.suggested_name)
            .field("tags", &self.tags)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// Credentials returned once after consuming a single-use node enrollment token.
#[derive(Clone)]
pub struct EnrolledNode {
    /// Stable node identifier.
    pub node_id: Uuid,
    /// Revocable per-node bearer token (stored hashed server-side).
    pub node_token: Zeroizing<String>,
    /// Owning user identifier.
    pub owner_id: Uuid,
    /// Recorded display name.
    pub name: String,
}

impl std::fmt::Debug for EnrolledNode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EnrolledNode")
            .field("node_id", &self.node_id)
            .field("owner_id", &self.owner_id)
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// Verified node identity returned by bearer authentication on `/v1/nodes/connect`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthenticatedNode {
    /// Stable node identifier.
    pub node_id: Uuid,
    /// Owning user identifier.
    pub owner: Owner,
    /// Node display name.
    pub name: String,
}

/// Result of opening (or deduplicating) a decision card from a node.
#[derive(Clone, Debug, PartialEq)]
pub enum OpenDecisionOutcome {
    /// A brand-new pending decision card was inserted.
    Created(DecisionCardView),
    /// An existing card with the same `(owner_id, node_id, external_ref)` was returned.
    Existing(DecisionCardView),
}

/// Session sync outcome carrying the previous status to detect transitions to terminal states.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionSyncTransition {
    /// Updated session view.
    pub session: RemoteSessionView,
    /// Previous status before this sync, if the session already existed.
    pub previous_status: Option<RemoteSessionStatus>,
}

/// Complete outcome of [`Store::sync_node_sessions`], including auto-canceled orphan decisions.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionSyncResult {
    /// Upserted sessions with their previous statuses.
    pub transitions: Vec<SessionSyncTransition>,
    /// Pending non-`approval_freeze` decisions canceled because their session disappeared
    /// from a `full_snapshot: true` sync.
    pub canceled_decisions: Vec<DecisionCardView>,
}

/// Input parameters for settling a pending decision card.
#[derive(Clone, Debug)]
pub struct SettleDecisionRequest<'a> {
    /// Target node scope, when known or required (always set for node callers).
    pub node_id: Option<Uuid>,
    /// Hub decision identifier, if known.
    pub decision_id: Option<Uuid>,
    /// Node-local external reference, used when `decision_id` is omitted.
    pub external_ref: Option<&'a str>,
    /// Target non-pending lifecycle status.
    pub status: DecisionStatus,
    /// Authoritative settlement outcome.
    pub resolution: &'a DecisionSettlement,
    /// When `true`, enforces the invariant that node tokens cannot settle `approval_freeze`.
    pub from_node: bool,
}

/// Durable command record tracked for mobile idempotency and node dispatch.
#[derive(Clone, Debug, PartialEq)]
pub struct NodeCommandRecord {
    /// Hub-assigned command identifier.
    pub command_id: Uuid,
    /// Owner identifier.
    pub owner_id: Uuid,
    /// Target node identifier.
    pub node_id: Uuid,
    /// Optional target session identifier.
    pub session_id: Option<String>,
    /// Caller-supplied idempotency key.
    pub request_id: Uuid,
    /// Command kind (`send_message`, `spawn_session`, `fetch_messages`, `resolve_decision`).
    pub kind: String,
    /// JSON command payload object.
    pub payload: Value,
    /// Current status (`pending`, `dispatched`, `completed`, `failed`).
    pub status: String,
    /// Optional result JSON object once completed.
    pub result: Option<Value>,
    /// Creation timestamp.
    pub created_at: Timestamp,
    /// Completion timestamp, if completed or failed.
    pub completed_at: Option<Timestamp>,
}

/// Outcome of an idempotent node command creation request.
#[derive(Clone, Debug, PartialEq)]
pub enum CreateNodeCommandResult {
    /// Newly inserted command record ready to dispatch.
    Created(NodeCommandRecord),
    /// Existing record returned for an identical `(owner_id, request_id, payload)`.
    Existing(NodeCommandRecord),
}

impl Store {
    /// Creates a single-use, time-bounded node enrollment token for `owner`.
    pub async fn create_node_enrollment(
        &self,
        owner: &Owner,
        suggested_name: &str,
        tags: Vec<String>,
        ttl: SignedDuration,
    ) -> Result<IssuedNodeEnrollment> {
        let name = suggested_name.trim();
        if name.is_empty() {
            return Err(Error::InvalidCommand("node name must not be empty".into()));
        }
        if ttl.as_millis() <= 0 || ttl > MAX_NODE_ENROLLMENT_TTL {
            return Err(Error::InvalidCommand(
                "enrollment ttl must be between 1s and 24h".into(),
            ));
        }
        let now = Timestamp::now();
        let expires_at = now
            .checked_add(ttl)
            .map_err(|_| Error::InvalidCommand("invalid enrollment ttl".into()))?;
        let token = generate_secret("gsne_")?;
        let token_hash = sha256_bytes(token.as_bytes());
        let enrollment_id = Uuid::new_v4();
        let normalized_tags = normalize_string_list(tags);
        let tags_json = serde_json::to_string(&normalized_tags)?;

        query(
            self.database.executor(),
            "INSERT INTO gesang_node_enrollments(\
                enrollment_id, owner_id, token_hash, suggested_name, tags_json, expires_at\
             ) VALUES($1, $2, $3, $4, $5, $6)",
        )
        .bind(enrollment_id)
        .bind(owner.id)
        .bind(token_hash.as_slice())
        .bind(name)
        .bind(tags_json)
        .bind_timestamp(expires_at)
        .execute()
        .await?;

        Ok(IssuedNodeEnrollment {
            enrollment_id,
            owner_id: owner.id,
            enrollment_token: token,
            suggested_name: name.to_owned(),
            tags: normalized_tags,
            expires_at,
        })
    }

    /// Atomically consumes a one-time enrollment token and creates a new registered node.
    pub async fn enroll_node(&self, req: &EnrollNodeRequest) -> Result<EnrolledNode> {
        let raw_token = req.enrollment_token.trim();
        if raw_token.is_empty() {
            return Err(Error::Forbidden);
        }
        let supplied_hash = sha256_bytes(raw_token.as_bytes());
        let now = Timestamp::now();
        let now_micros = timestamp_micros(now);

        // Read-only pre-check to avoid taking a SQLite write lock on invalid tokens.
        let precheck = query(
            self.database.executor(),
            "SELECT enrollment_id FROM gesang_node_enrollments \
             WHERE token_hash = $1 AND consumed_at IS NULL AND expires_at > $2",
        )
        .bind(supplied_hash.as_slice())
        .bind(now_micros)
        .fetch_optional()
        .await?;
        if precheck.is_none() {
            return Err(Error::Forbidden);
        }

        let mut tx = self.database.begin().await?;
        let row = query(
            tx.executor(),
            "SELECT enrollment_id, owner_id, token_hash, suggested_name, tags_json, expires_at, consumed_at \
             FROM gesang_node_enrollments WHERE token_hash = $1",
        )
        .bind(supplied_hash.as_slice())
        .fetch_optional()
        .await?
        .ok_or(Error::Forbidden)?;

        let stored_hash: Vec<u8> = row.try_get("token_hash")?;
        if !constant_time_eq(&stored_hash, &supplied_hash) {
            return Err(Error::Forbidden);
        }
        let consumed_at: Option<i64> = row.try_get("consumed_at")?;
        let expires_at: i64 = row.try_get("expires_at")?;
        if consumed_at.is_some() || expires_at <= now_micros {
            return Err(Error::Forbidden);
        }
        let enrollment_id: Uuid = row.try_get("enrollment_id")?;
        let updated = query(
            tx.executor(),
            "UPDATE gesang_node_enrollments SET consumed_at = $1 \
             WHERE enrollment_id = $2 AND consumed_at IS NULL AND expires_at > $1",
        )
        .bind(now_micros)
        .bind(enrollment_id)
        .execute()
        .await?;
        if updated != 1 {
            return Err(Error::Forbidden);
        }

        let owner_id: Uuid = row.try_get("owner_id")?;
        let suggested_name: String = row.try_get("suggested_name")?;
        let tags_raw: String = row.try_get("tags_json")?;
        let mut tags: Vec<String> = serde_json::from_str(&tags_raw)?;
        tags.extend(req.tags.iter().cloned());
        let merged_tags = normalize_string_list(tags);
        let capabilities = normalize_string_list(req.capabilities.clone());
        let name = req
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&suggested_name)
            .to_owned();

        let node_id = Uuid::new_v4();
        let node_token = generate_secret("gsnt_")?;
        let node_token_hash = sha256_bytes(node_token.as_bytes());
        let tags_json = serde_json::to_string(&merged_tags)?;
        let caps_json = serde_json::to_string(&capabilities)?;

        query(
            tx.executor(),
            "INSERT INTO gesang_nodes(\
                node_id, owner_id, name, os, token_hash, tags_json, capabilities_json, \
                version, status, last_seen_at, created_at\
             ) VALUES($1, $2, $3, $4, $5, $6, $7, $8, 'offline', $9, $9)",
        )
        .bind(node_id)
        .bind(owner_id)
        .bind(&name)
        .bind(req.os.as_str())
        .bind(node_token_hash.as_slice())
        .bind(tags_json)
        .bind(caps_json)
        .bind(req.version.trim())
        .bind(now_micros)
        .execute()
        .await?;

        tx.commit().await?;
        Ok(EnrolledNode {
            node_id,
            node_token,
            owner_id,
            name,
        })
    }

    /// Authenticates a per-node bearer token using constant-time SHA-256 comparison.
    pub async fn authenticate_node(&self, raw_token: &str) -> Result<AuthenticatedNode> {
        let token = raw_token.trim();
        if token.is_empty() {
            return Err(Error::Forbidden);
        }
        let supplied_hash = sha256_bytes(token.as_bytes());
        let row = query(
            self.database.executor(),
            "SELECT node_id, owner_id, name, token_hash, revoked_at \
             FROM gesang_nodes WHERE token_hash = $1",
        )
        .bind(supplied_hash.as_slice())
        .fetch_optional()
        .await?
        .ok_or(Error::Forbidden)?;

        let stored_hash: Vec<u8> = row.try_get("token_hash")?;
        if !constant_time_eq(&stored_hash, &supplied_hash) {
            return Err(Error::Forbidden);
        }
        let revoked_at: Option<i64> = row.try_get("revoked_at")?;
        if revoked_at.is_some() {
            return Err(Error::Forbidden);
        }
        Ok(AuthenticatedNode {
            node_id: row.try_get("node_id")?,
            owner: Owner {
                id: row.try_get("owner_id")?,
            },
            name: row.try_get("name")?,
        })
    }

    /// Lists all non-revoked nodes belonging to `owner` with live active session counts.
    pub async fn list_nodes(&self, owner: &Owner) -> Result<Vec<NodeRecord>> {
        let rows = query(
            self.database.executor(),
            "SELECT n.node_id, n.owner_id, n.name, n.os, n.tags_json, n.capabilities_json, \
                    n.version, n.status, n.last_seen_at, n.created_at, \
                    n.target_triple, n.upgrade_status, \
                    (SELECT COUNT(*) FROM gesang_remote_sessions s \
                     WHERE s.owner_id = n.owner_id AND s.node_id = n.node_id \
                       AND s.status NOT IN ('done', 'failed')) AS active_session_count \
             FROM gesang_nodes n \
             WHERE n.owner_id = $1 AND n.revoked_at IS NULL \
             ORDER BY n.created_at ASC",
        )
        .bind(owner.id)
        .fetch_all()
        .await?;
        let mut nodes = Vec::with_capacity(rows.len());
        for row in rows {
            nodes.push(read_node_record(&row)?);
        }
        Ok(nodes)
    }

    /// Fetches a single non-revoked node scoped to `owner`.
    pub async fn get_node(&self, owner: &Owner, node_id: Uuid) -> Result<NodeRecord> {
        let row = query(
            self.database.executor(),
            "SELECT n.node_id, n.owner_id, n.name, n.os, n.tags_json, n.capabilities_json, \
                    n.version, n.status, n.last_seen_at, n.created_at, \
                    n.target_triple, n.upgrade_status, \
                    (SELECT COUNT(*) FROM gesang_remote_sessions s \
                     WHERE s.owner_id = n.owner_id AND s.node_id = n.node_id \
                       AND s.status NOT IN ('done', 'failed')) AS active_session_count \
             FROM gesang_nodes n \
             WHERE n.owner_id = $1 AND n.node_id = $2 AND n.revoked_at IS NULL",
        )
        .bind(owner.id)
        .bind(node_id)
        .fetch_optional()
        .await?
        .ok_or(Error::NotFound)?;
        read_node_record(&row)
    }

    /// Records the compile-time target triple advertised by a node during `hello`.
    pub async fn set_node_target_triple(
        &self,
        owner: &Owner,
        node_id: Uuid,
        target_triple: Option<&str>,
    ) -> Result<()> {
        let cleaned = target_triple.map(str::trim).filter(|s| !s.is_empty());
        query(
            self.database.executor(),
            "UPDATE gesang_nodes SET target_triple = $1 \
             WHERE owner_id = $2 AND node_id = $3 AND revoked_at IS NULL",
        )
        .bind(cleaned)
        .bind(owner.id)
        .bind(node_id)
        .execute()
        .await?;
        Ok(())
    }

    /// Updates the live OTA upgrade status reported by a node (`None` clears it on reconnect).
    pub async fn set_node_upgrade_status(
        &self,
        owner: &Owner,
        node_id: Uuid,
        upgrade_status: Option<&str>,
    ) -> Result<()> {
        let cleaned = upgrade_status.map(str::trim).filter(|s| !s.is_empty());
        query(
            self.database.executor(),
            "UPDATE gesang_nodes SET upgrade_status = $1 \
             WHERE owner_id = $2 AND node_id = $3 AND revoked_at IS NULL",
        )
        .bind(cleaned)
        .bind(owner.id)
        .bind(node_id)
        .execute()
        .await?;
        Ok(())
    }

    /// Revokes a node belonging to `owner` and marks it offline immediately.
    pub async fn revoke_node(&self, owner: &Owner, node_id: Uuid) -> Result<()> {
        let now = timestamp_micros(Timestamp::now());
        let rows = query(
            self.database.executor(),
            "UPDATE gesang_nodes SET revoked_at = $1, status = 'offline' \
             WHERE owner_id = $2 AND node_id = $3 AND revoked_at IS NULL",
        )
        .bind(now)
        .bind(owner.id)
        .bind(node_id)
        .execute()
        .await?;
        if rows == 0 {
            return Err(Error::NotFound);
        }
        Ok(())
    }

    /// Marks a non-revoked node `online` and updates `last_seen_at`.
    pub async fn set_node_online(&self, owner: &Owner, node_id: Uuid) -> Result<NodeRecord> {
        let now = timestamp_micros(Timestamp::now());
        let rows = query(
            self.database.executor(),
            "UPDATE gesang_nodes SET status = 'online', last_seen_at = $1 \
             WHERE owner_id = $2 AND node_id = $3 AND revoked_at IS NULL",
        )
        .bind(now)
        .bind(owner.id)
        .bind(node_id)
        .execute()
        .await?;
        if rows == 0 {
            return Err(Error::Forbidden);
        }
        self.get_node(owner, node_id).await
    }

    /// Marks a node `offline` (no-op if already revoked).
    pub async fn set_node_offline(
        &self,
        owner: &Owner,
        node_id: Uuid,
    ) -> Result<Option<NodeRecord>> {
        let now = timestamp_micros(Timestamp::now());
        let rows = query(
            self.database.executor(),
            "UPDATE gesang_nodes SET status = 'offline', last_seen_at = $1 \
             WHERE owner_id = $2 AND node_id = $3 AND revoked_at IS NULL",
        )
        .bind(now)
        .bind(owner.id)
        .bind(node_id)
        .execute()
        .await?;
        if rows == 0 {
            return Ok(None);
        }
        Ok(Some(self.get_node(owner, node_id).await?))
    }

    /// Updates a node's metadata reported in a `hello` tunnel frame.
    pub async fn update_node_hello(
        &self,
        owner: &Owner,
        node_id: Uuid,
        version: &str,
        os: NodeOs,
        tags: Vec<String>,
        capabilities: Vec<String>,
    ) -> Result<NodeRecord> {
        let now = timestamp_micros(Timestamp::now());
        let tags_json = serde_json::to_string(&normalize_string_list(tags))?;
        let caps_json = serde_json::to_string(&normalize_string_list(capabilities))?;
        let rows = query(
            self.database.executor(),
            "UPDATE gesang_nodes \
             SET version = $1, os = $2, tags_json = $3, capabilities_json = $4, \
                 status = 'online', last_seen_at = $5 \
             WHERE owner_id = $6 AND node_id = $7 AND revoked_at IS NULL",
        )
        .bind(version.trim())
        .bind(os.as_str())
        .bind(tags_json)
        .bind(caps_json)
        .bind(now)
        .bind(owner.id)
        .bind(node_id)
        .execute()
        .await?;
        if rows == 0 {
            return Err(Error::Forbidden);
        }
        self.get_node(owner, node_id).await
    }

    /// Updates `last_seen_at` for an online node after a heartbeat frame.
    pub async fn touch_node_heartbeat(&self, owner: &Owner, node_id: Uuid) -> Result<()> {
        let now = timestamp_micros(Timestamp::now());
        let rows = query(
            self.database.executor(),
            "UPDATE gesang_nodes SET last_seen_at = $1, status = 'online' \
             WHERE owner_id = $2 AND node_id = $3 AND revoked_at IS NULL",
        )
        .bind(now)
        .bind(owner.id)
        .bind(node_id)
        .execute()
        .await?;
        if rows == 0 {
            return Err(Error::Forbidden);
        }
        Ok(())
    }

    /// Upserts a batch of remote sessions for `(owner, node_id)` and returns status transitions
    /// plus any non-`approval_freeze` pending decisions canceled due to vanished sessions.
    pub async fn sync_node_sessions(
        &self,
        owner: &Owner,
        node_id: Uuid,
        items: &[SyncSessionItem],
        full_snapshot: bool,
    ) -> Result<SessionSyncResult> {
        let now = Timestamp::now();
        let now_micros = timestamp_micros(now);
        let mut tx = self.database.begin().await?;

        let node_row = query(
            tx.executor(),
            "SELECT name FROM gesang_nodes \
             WHERE owner_id = $1 AND node_id = $2 AND revoked_at IS NULL",
        )
        .bind(owner.id)
        .bind(node_id)
        .fetch_optional()
        .await?
        .ok_or(Error::Forbidden)?;
        let node_name: String = node_row.try_get("name")?;

        let existing_rows = query(
            tx.executor(),
            "SELECT session_id, status FROM gesang_remote_sessions \
             WHERE owner_id = $1 AND node_id = $2",
        )
        .bind(owner.id)
        .bind(node_id)
        .fetch_all()
        .await?;
        let mut existing_statuses: HashMap<String, RemoteSessionStatus> =
            HashMap::with_capacity(existing_rows.len());
        for row in existing_rows {
            let sid: String = row.try_get("session_id")?;
            let status_raw: String = row.try_get("status")?;
            if let Some(status) = RemoteSessionStatus::parse(&status_raw) {
                existing_statuses.insert(sid, status);
            }
        }

        let mut seen_ids = HashSet::with_capacity(items.len());
        let mut transitions = Vec::with_capacity(items.len());

        for item in items {
            let session_id = item.session_id.trim();
            if session_id.is_empty() {
                return Err(Error::InvalidCommand("session_id must not be empty".into()));
            }
            seen_ids.insert(session_id.to_owned());
            let prev_status = existing_statuses.get(session_id).copied();
            let metadata_json = match &item.metadata {
                Some(Value::Object(map)) => serde_json::to_string(map)?,
                Some(_) => {
                    return Err(Error::InvalidCommand(
                        "session metadata must be a JSON object".into(),
                    ));
                }
                None => "{}".to_owned(),
            };

            let runtime_norm = item
                .runtime
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            query(
                tx.executor(),
                "INSERT INTO gesang_remote_sessions(\
                    owner_id, node_id, session_id, adapter, runtime, title, workspace, branch, \
                    status, last_message_preview, metadata_json, updated_at\
                 ) VALUES($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12) \
                 ON CONFLICT(owner_id, node_id, session_id) DO UPDATE SET \
                    adapter = excluded.adapter, \
                    runtime = excluded.runtime, \
                    title = excluded.title, \
                    workspace = excluded.workspace, \
                    branch = excluded.branch, \
                    status = excluded.status, \
                    last_message_preview = excluded.last_message_preview, \
                    metadata_json = excluded.metadata_json, \
                    updated_at = excluded.updated_at",
            )
            .bind(owner.id)
            .bind(node_id)
            .bind(session_id)
            .bind(item.adapter.as_str())
            .bind(runtime_norm.as_deref().unwrap_or(""))
            .bind(&item.title)
            .bind(&item.workspace)
            .bind(item.branch.as_deref())
            .bind(item.status.as_str())
            .bind(item.last_message_preview.as_deref())
            .bind(metadata_json)
            .bind(now_micros)
            .execute()
            .await?;

            let pending_count_row = query(
                tx.executor(),
                "SELECT COUNT(*) AS cnt FROM gesang_decisions \
                 WHERE owner_id = $1 AND node_id = $2 AND session_id = $3 AND status = 'pending'",
            )
            .bind(owner.id)
            .bind(node_id)
            .bind(session_id)
            .fetch_one()
            .await?;
            let pending_cnt: i64 = pending_count_row.try_get("cnt")?;

            transitions.push(SessionSyncTransition {
                session: RemoteSessionView {
                    session_id: session_id.to_owned(),
                    node_id,
                    node_name: node_name.clone(),
                    adapter: item.adapter,
                    runtime: runtime_norm,
                    title: item.title.clone(),
                    workspace: item.workspace.clone(),
                    branch: item.branch.clone(),
                    status: item.status,
                    last_message_preview: item.last_message_preview.clone(),
                    pending_decision_count: pending_cnt.max(0) as u64,
                    updated_at: now,
                },
                previous_status: prev_status,
            });
        }

        let mut canceled_decisions = Vec::new();
        if full_snapshot {
            let cancel_resolution = DecisionSettlement {
                winner: "session_closed".to_owned(),
                option_id: None,
                free_text: None,
                approved: None,
                reason: Some("session disappeared from full snapshot".to_owned()),
            };
            let cancel_json = serde_json::to_string(&cancel_resolution)?;
            for prev_id in existing_statuses.keys() {
                if !seen_ids.contains(prev_id) {
                    let orphan_rows = query(
                        tx.executor(),
                        "SELECT d.decision_id, d.owner_id, d.node_id, n.name AS node_name, d.session_id, \
                                d.kind, d.status, d.title, d.summary, d.detail_json, d.options_json, \
                                d.recommended_option_id, d.allow_free_text, d.resolution_json, \
                                d.expires_at, d.created_at, d.resolved_at \
                         FROM gesang_decisions d \
                         JOIN gesang_nodes n ON n.node_id = d.node_id AND n.owner_id = d.owner_id \
                         WHERE d.owner_id = $1 AND d.node_id = $2 AND d.session_id = $3 \
                           AND d.status = 'pending' AND d.kind != 'approval_freeze'",
                    )
                    .bind(owner.id)
                    .bind(node_id)
                    .bind(prev_id)
                    .fetch_all()
                    .await?;
                    if !orphan_rows.is_empty() {
                        query(
                            tx.executor(),
                            "UPDATE gesang_decisions \
                             SET status = 'canceled', resolution_json = $1, resolved_at = $2 \
                             WHERE owner_id = $3 AND node_id = $4 AND session_id = $5 \
                               AND status = 'pending' AND kind != 'approval_freeze'",
                        )
                        .bind(&cancel_json)
                        .bind(now_micros)
                        .bind(owner.id)
                        .bind(node_id)
                        .bind(prev_id)
                        .execute()
                        .await?;
                        for row in orphan_rows {
                            let mut card = read_decision_card(&row)?;
                            card.status = DecisionStatus::Canceled;
                            card.resolution = Some(cancel_resolution.clone());
                            card.resolved_at = Some(now);
                            canceled_decisions.push(card);
                        }
                    }

                    query(
                        tx.executor(),
                        "DELETE FROM gesang_remote_sessions \
                         WHERE owner_id = $1 AND node_id = $2 AND session_id = $3",
                    )
                    .bind(owner.id)
                    .bind(node_id)
                    .bind(prev_id)
                    .execute()
                    .await?;
                }
            }
        }

        tx.commit().await?;
        Ok(SessionSyncResult {
            transitions,
            canceled_decisions,
        })
    }

    /// Lists remote sessions belonging to `owner`, filtered by optional `node_id`, `tag`, and `status`.
    pub async fn list_remote_sessions(
        &self,
        owner: &Owner,
        node_id: Option<Uuid>,
        tag: Option<&str>,
        status: Option<RemoteSessionStatus>,
    ) -> Result<Vec<RemoteSessionView>> {
        let rows = query(
            self.database.executor(),
            "SELECT s.session_id, s.node_id, n.name AS node_name, n.tags_json, s.adapter, \
                    s.runtime, s.title, s.workspace, s.branch, s.status, s.last_message_preview, \
                    s.updated_at, \
                    (SELECT COUNT(*) FROM gesang_decisions d \
                     WHERE d.owner_id = s.owner_id AND d.node_id = s.node_id \
                       AND d.session_id = s.session_id AND d.status = 'pending') AS pending_decision_count \
             FROM gesang_remote_sessions s \
             JOIN gesang_nodes n ON n.node_id = s.node_id AND n.owner_id = s.owner_id \
             WHERE s.owner_id = $1 AND n.revoked_at IS NULL \
             ORDER BY s.updated_at DESC",
        )
        .bind(owner.id)
        .fetch_all()
        .await?;

        let tag_filter = tag.map(str::trim).filter(|s| !s.is_empty());
        let mut sessions = Vec::with_capacity(rows.len());
        for row in rows {
            let row_node_id: Uuid = row.try_get("node_id")?;
            if let Some(target_node) = node_id
                && row_node_id != target_node
            {
                continue;
            }
            let status_raw: String = row.try_get("status")?;
            let Some(row_status) = RemoteSessionStatus::parse(&status_raw) else {
                continue;
            };
            if let Some(target_status) = status
                && row_status != target_status
            {
                continue;
            }
            if let Some(required_tag) = tag_filter {
                let tags_raw: String = row.try_get("tags_json")?;
                let tags: Vec<String> = serde_json::from_str(&tags_raw)?;
                if !tags.iter().any(|t| t == required_tag) {
                    continue;
                }
            }
            let adapter_raw: String = row.try_get("adapter")?;
            let Some(adapter) = SessionAdapter::parse(&adapter_raw) else {
                continue;
            };
            let pending_cnt: i64 = row.try_get("pending_decision_count")?;
            let runtime_raw: String = row.try_get("runtime").unwrap_or_default();
            let runtime = (!runtime_raw.trim().is_empty()).then_some(runtime_raw);
            sessions.push(RemoteSessionView {
                session_id: row.try_get("session_id")?,
                node_id: row_node_id,
                node_name: row.try_get("node_name")?,
                adapter,
                runtime,
                title: row.try_get("title")?,
                workspace: row.try_get("workspace")?,
                branch: row.try_get("branch")?,
                status: row_status,
                last_message_preview: row.try_get("last_message_preview")?,
                pending_decision_count: pending_cnt.max(0) as u64,
                updated_at: row.timestamp("updated_at")?,
            });
        }
        Ok(sessions)
    }

    /// Opens a decision card idempotently on `(owner_id, node_id, external_ref)`.
    pub async fn open_decision(
        &self,
        owner: &Owner,
        node_id: Uuid,
        payload: &DecisionOpenPayload,
    ) -> Result<OpenDecisionOutcome> {
        let external_ref = payload.external_ref.trim();
        let session_id = payload.session_id.trim();
        if external_ref.is_empty() || session_id.is_empty() {
            return Err(Error::InvalidCommand(
                "external_ref and session_id must not be empty".into(),
            ));
        }
        let detail_json = match &payload.detail {
            Value::Object(_) => serde_json::to_string(&payload.detail)?,
            Value::Null => "{}".to_owned(),
            _ => {
                return Err(Error::InvalidCommand(
                    "decision detail must be a JSON object".into(),
                ));
            }
        };
        let options_json = serde_json::to_string(&payload.options)?;
        let now = Timestamp::now();
        let now_micros = timestamp_micros(now);
        let expires_micros = payload.expires_at.map(timestamp_micros);

        let mut tx = self.database.begin().await?;
        let node_row = query(
            tx.executor(),
            "SELECT name FROM gesang_nodes \
             WHERE owner_id = $1 AND node_id = $2 AND revoked_at IS NULL",
        )
        .bind(owner.id)
        .bind(node_id)
        .fetch_optional()
        .await?
        .ok_or(Error::Forbidden)?;
        let node_name: String = node_row.try_get("name")?;

        if let Some(existing_row) = query(
            tx.executor(),
            "SELECT d.decision_id, d.owner_id, d.node_id, n.name AS node_name, d.session_id, \
                    d.kind, d.status, d.title, d.summary, d.detail_json, d.options_json, \
                    d.recommended_option_id, d.allow_free_text, d.resolution_json, \
                    d.expires_at, d.created_at, d.resolved_at \
             FROM gesang_decisions d \
             JOIN gesang_nodes n ON n.node_id = d.node_id AND n.owner_id = d.owner_id \
             WHERE d.owner_id = $1 AND d.node_id = $2 AND d.external_ref = $3",
        )
        .bind(owner.id)
        .bind(node_id)
        .bind(external_ref)
        .fetch_optional()
        .await?
        {
            let existing = read_decision_card(&existing_row)?;
            if existing.status == DecisionStatus::Pending {
                query(
                    tx.executor(),
                    "UPDATE gesang_decisions \
                     SET kind = $1, title = $2, summary = $3, detail_json = $4, \
                         options_json = $5, recommended_option_id = $6 \
                     WHERE decision_id = $7 AND owner_id = $8 AND status = 'pending'",
                )
                .bind(payload.kind.as_str())
                .bind(&payload.title)
                .bind(&payload.summary)
                .bind(&detail_json)
                .bind(&options_json)
                .bind(payload.recommended_option_id.as_deref())
                .bind(existing.decision_id)
                .bind(owner.id)
                .execute()
                .await?;
                let detail = if matches!(payload.detail, Value::Object(_)) {
                    payload.detail.clone()
                } else {
                    Value::Object(serde_json::Map::new())
                };
                let refreshed = DecisionCardView {
                    kind: payload.kind,
                    title: payload.title.clone(),
                    summary: payload.summary.clone(),
                    detail,
                    options: payload.options.clone(),
                    recommended_option_id: payload.recommended_option_id.clone(),
                    ..existing
                };
                tx.commit().await?;
                return Ok(OpenDecisionOutcome::Existing(refreshed));
            }
            tx.commit().await?;
            return Ok(OpenDecisionOutcome::Existing(existing));
        }

        let decision_id = Uuid::new_v4();
        query(
            tx.executor(),
            "INSERT INTO gesang_decisions(\
                decision_id, owner_id, node_id, session_id, external_ref, kind, status, \
                title, summary, detail_json, options_json, recommended_option_id, \
                allow_free_text, expires_at, created_at\
             ) VALUES($1, $2, $3, $4, $5, $6, 'pending', $7, $8, $9, $10, $11, $12, $13, $14)",
        )
        .bind(decision_id)
        .bind(owner.id)
        .bind(node_id)
        .bind(session_id)
        .bind(external_ref)
        .bind(payload.kind.as_str())
        .bind(&payload.title)
        .bind(&payload.summary)
        .bind(detail_json)
        .bind(options_json)
        .bind(payload.recommended_option_id.as_deref())
        .bind(i64::from(payload.allow_free_text))
        .bind(expires_micros)
        .bind(now_micros)
        .execute()
        .await?;

        tx.commit().await?;
        let detail = if matches!(payload.detail, Value::Object(_)) {
            payload.detail.clone()
        } else {
            Value::Object(serde_json::Map::new())
        };
        Ok(OpenDecisionOutcome::Created(DecisionCardView {
            decision_id,
            owner_id: owner.id,
            node_id,
            node_name,
            session_id: session_id.to_owned(),
            kind: payload.kind,
            status: DecisionStatus::Pending,
            title: payload.title.clone(),
            summary: payload.summary.clone(),
            detail,
            options: payload.options.clone(),
            recommended_option_id: payload.recommended_option_id.clone(),
            allow_free_text: payload.allow_free_text,
            expires_at: payload.expires_at,
            created_at: now,
            resolved_at: None,
            resolution: None,
        }))
    }

    /// Lists decision cards scoped to `owner`, filtered by optional `status` and `node_id`.
    pub async fn list_decisions(
        &self,
        owner: &Owner,
        status: Option<DecisionStatus>,
        node_id: Option<Uuid>,
    ) -> Result<Vec<DecisionCardView>> {
        let rows = query(
            self.database.executor(),
            "SELECT d.decision_id, d.owner_id, d.node_id, COALESCE(n.name, 'Memory Hub') AS node_name, d.session_id, \
                    d.kind, d.status, d.title, d.summary, d.detail_json, d.options_json, \
                    d.recommended_option_id, d.allow_free_text, d.resolution_json, \
                    d.expires_at, d.created_at, d.resolved_at \
             FROM gesang_decisions d \
             LEFT JOIN gesang_nodes n ON n.node_id = d.node_id AND n.owner_id = d.owner_id \
             WHERE d.owner_id = $1 AND (d.node_id IS NULL OR n.revoked_at IS NULL) \
             ORDER BY d.created_at DESC",
        )
        .bind(owner.id)
        .fetch_all()
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let card = read_decision_card(&row)?;
            if let Some(target_status) = status
                && card.status != target_status
            {
                continue;
            }
            if let Some(target_node) = node_id
                && card.node_id != target_node
            {
                continue;
            }
            out.push(card);
        }
        Ok(out)
    }

    /// Fetches a decision card and its node-local `external_ref`, scoped strictly to `owner`.
    pub async fn get_decision_with_ref(
        &self,
        owner: &Owner,
        decision_id: Uuid,
    ) -> Result<(DecisionCardView, String)> {
        let row = query(
            self.database.executor(),
            "SELECT d.decision_id, d.owner_id, d.node_id, COALESCE(n.name, 'Memory Hub') AS node_name, d.session_id, \
                    d.external_ref, d.kind, d.status, d.title, d.summary, d.detail_json, \
                    d.options_json, d.recommended_option_id, d.allow_free_text, \
                    d.resolution_json, d.expires_at, d.created_at, d.resolved_at \
             FROM gesang_decisions d \
             LEFT JOIN gesang_nodes n ON n.node_id = d.node_id AND n.owner_id = d.owner_id \
             WHERE d.owner_id = $1 AND d.decision_id = $2",
        )
        .bind(owner.id)
        .bind(decision_id)
        .fetch_optional()
        .await?
        .ok_or(Error::NotFound)?;
        let external_ref: String = row.try_get("external_ref")?;
        let card = read_decision_card(&row)?;
        Ok((card, external_ref))
    }

    /// Settles a pending decision card.
    ///
    /// Enforces two invariants:
    /// 1. Node tokens (`from_node = true`) may NEVER settle `approval_freeze` decisions.
    /// 2. Only `pending` decisions transition; repeat settlement preserves the winning outcome.
    pub async fn settle_decision(
        &self,
        owner: &Owner,
        req: SettleDecisionRequest<'_>,
    ) -> Result<DecisionCardView> {
        let SettleDecisionRequest {
            node_id,
            decision_id,
            external_ref,
            status,
            resolution,
            from_node,
        } = req;
        if status == DecisionStatus::Pending {
            return Err(Error::InvalidCommand(
                "settlement status must be non-pending".into(),
            ));
        }
        let now = Timestamp::now();
        let now_micros = timestamp_micros(now);
        let resolution_json = serde_json::to_string(resolution)?;

        let mut tx = self.database.begin().await?;
        let existing_row = if let Some(id) = decision_id {
            query(
                tx.executor(),
                "SELECT d.decision_id, d.owner_id, d.node_id, COALESCE(n.name, 'Memory Hub') AS node_name, d.session_id, \
                        d.kind, d.status, d.title, d.summary, d.detail_json, d.options_json, \
                        d.recommended_option_id, d.allow_free_text, d.resolution_json, \
                        d.expires_at, d.created_at, d.resolved_at \
                 FROM gesang_decisions d \
                 LEFT JOIN gesang_nodes n ON n.node_id = d.node_id AND n.owner_id = d.owner_id \
                 WHERE d.owner_id = $1 AND d.decision_id = $2",
            )
            .bind(owner.id)
            .bind(id)
            .fetch_optional()
            .await?
        } else if let (Some(nid), Some(eref)) = (node_id, external_ref) {
            query(
                tx.executor(),
                "SELECT d.decision_id, d.owner_id, d.node_id, COALESCE(n.name, 'Memory Hub') AS node_name, d.session_id, \
                        d.kind, d.status, d.title, d.summary, d.detail_json, d.options_json, \
                        d.recommended_option_id, d.allow_free_text, d.resolution_json, \
                        d.expires_at, d.created_at, d.resolved_at \
                 FROM gesang_decisions d \
                 LEFT JOIN gesang_nodes n ON n.node_id = d.node_id AND n.owner_id = d.owner_id \
                 WHERE d.owner_id = $1 AND d.node_id = $2 AND d.external_ref = $3",
            )
            .bind(owner.id)
            .bind(nid)
            .bind(eref)
            .fetch_optional()
            .await?
        } else {
            return Err(Error::InvalidCommand(
                "decision_id or (node_id, external_ref) is required".into(),
            ));
        }
        .ok_or(Error::NotFound)?;

        let mut card = read_decision_card(&existing_row)?;
        if let Some(expected_node) = node_id
            && card.node_id != expected_node
        {
            return Err(Error::Forbidden);
        }
        if from_node && card.kind == DecisionKind::ApprovalFreeze {
            return Err(Error::Forbidden);
        }
        if card.status != DecisionStatus::Pending {
            tx.commit().await?;
            return Ok(card);
        }

        let updated = query(
            tx.executor(),
            "UPDATE gesang_decisions \
             SET status = $1, resolution_json = $2, resolved_at = $3 \
             WHERE owner_id = $4 AND decision_id = $5 AND status = 'pending'",
        )
        .bind(status.as_str())
        .bind(resolution_json)
        .bind(now_micros)
        .bind(owner.id)
        .bind(card.decision_id)
        .execute()
        .await?;
        tx.commit().await?;

        if updated == 1 {
            card.status = status;
            card.resolution = Some(resolution.clone());
            card.resolved_at = Some(now);
        }
        Ok(card)
    }

    /// Auto-clears stale `pending` decisions on `node_id` whose `external_ref` matches any prefix
    /// in `prefixes` and is absent from `active_external_refs`.
    pub async fn reconcile_node_decisions(
        &self,
        owner: &Owner,
        node_id: Uuid,
        prefixes: &[String],
        active_external_refs: &[String],
    ) -> Result<Vec<DecisionCardView>> {
        if prefixes.is_empty() {
            return Ok(Vec::new());
        }
        let pending = self
            .list_decisions(owner, Some(DecisionStatus::Pending), Some(node_id))
            .await?;
        let active_set: std::collections::HashSet<&str> =
            active_external_refs.iter().map(String::as_str).collect();
        let mut cleared = Vec::new();
        let resolution = DecisionSettlement {
            winner: "external".to_owned(),
            option_id: None,
            free_text: None,
            approved: None,
            reason: Some("Settled in Orca".to_owned()),
        };
        for card in pending {
            let (_, ext_ref) = match self.get_decision_with_ref(owner, card.decision_id).await {
                Ok(pair) => pair,
                Err(_) => continue,
            };
            if prefixes.iter().any(|p| ext_ref.starts_with(p))
                && !active_set.contains(ext_ref.as_str())
                && let Ok(updated) = self
                    .settle_decision(
                        owner,
                        SettleDecisionRequest {
                            node_id: Some(node_id),
                            decision_id: Some(card.decision_id),
                            external_ref: Some(ext_ref.as_str()),
                            status: DecisionStatus::Canceled,
                            resolution: &resolution,
                            from_node: true,
                        },
                    )
                    .await
            {
                cleared.push(updated);
            }
        }
        Ok(cleared)
    }

    /// Atomically settles an owner `approval_freeze` decision together with any linked
    /// memory candidate or lineage document in a single SQLite transaction.
    ///
    /// Returns `(settled_decision, memory_was_approved)`. If a linked lineage document has
    /// drifted and `approved` is `true`, the entire transaction rolls back and returns
    /// [`Error::RequestConflict`] leaving the decision `pending`.
    pub async fn settle_approval_freeze_decision(
        &self,
        owner: &Owner,
        decision_id: Uuid,
        resolution: &DecisionSettlement,
        approved: bool,
    ) -> Result<(DecisionCardView, bool)> {
        let now = Timestamp::now();
        let now_micros = timestamp_micros(now);
        let resolution_json = serde_json::to_string(resolution)?;

        let mut tx = self.database.begin().await?;
        let existing_row = query(
            tx.executor(),
            "SELECT d.decision_id, d.owner_id, d.node_id, COALESCE(n.name, 'Memory Hub') AS node_name, d.session_id, \
                    d.kind, d.status, d.title, d.summary, d.detail_json, d.options_json, \
                    d.recommended_option_id, d.allow_free_text, d.resolution_json, \
                    d.expires_at, d.created_at, d.resolved_at \
             FROM gesang_decisions d \
             LEFT JOIN gesang_nodes n ON n.node_id = d.node_id AND n.owner_id = d.owner_id \
             WHERE d.owner_id = $1 AND d.decision_id = $2",
        )
        .bind(owner.id)
        .bind(decision_id)
        .fetch_optional()
        .await?
        .ok_or(Error::NotFound)?;

        let mut card = read_decision_card(&existing_row)?;
        if card.kind != DecisionKind::ApprovalFreeze {
            return Err(Error::InvalidCommand(
                "decision is not an approval_freeze decision".into(),
            ));
        }
        if card.status != DecisionStatus::Pending {
            tx.commit().await?;
            return Ok((card, false));
        }

        // Check linked lineage document drift BEFORE mutating gesang_decisions so any conflict
        // leaves the decision card untouched in `pending`.
        let all_docs = crate::store::lineage::load_owner_docs(tx.executor(), owner.id).await?;
        let docs_by_id: HashMap<Uuid, _> = all_docs.iter().map(|d| (d.doc_id, d.clone())).collect();
        let linked_doc = all_docs
            .iter()
            .find(|d| d.decision_id == Some(decision_id))
            .cloned();
        if let Some(doc) = &linked_doc
            && approved
        {
            let drift = crate::store::lineage::compute_drift_report(doc, &docs_by_id);
            if drift.drifted {
                return Err(Error::RequestConflict);
            }
        }

        // Settle the decision row.
        let updated = query(
            tx.executor(),
            "UPDATE gesang_decisions \
             SET status = 'resolved', resolution_json = $1, resolved_at = $2 \
             WHERE owner_id = $3 AND decision_id = $4 AND status = 'pending'",
        )
        .bind(&resolution_json)
        .bind(now_micros)
        .bind(owner.id)
        .bind(decision_id)
        .execute()
        .await?;

        let mut memory_was_approved = false;
        if updated == 1 {
            card.status = DecisionStatus::Resolved;
            card.resolution = Some(resolution.clone());
            card.resolved_at = Some(now);

            // Settle linked memory candidate if present.
            if let Some(mem_row) = query(
                tx.executor(),
                "SELECT memory_id, supersedes_memory_id FROM gesang_memories \
                 WHERE owner_id = $1 AND decision_id = $2 AND status = 'candidate'",
            )
            .bind(owner.id)
            .bind(decision_id)
            .fetch_optional()
            .await?
            {
                let memory_id: Uuid = mem_row.try_get("memory_id")?;
                let supersedes_id: Option<Uuid> = mem_row.try_get("supersedes_memory_id")?;
                if approved {
                    query(
                        tx.executor(),
                        "UPDATE gesang_memories \
                         SET status = 'approved', approved_at = $1, valid_at = $1, updated_at = $1, revision = revision + 1 \
                         WHERE owner_id = $2 AND memory_id = $3 AND status = 'candidate'",
                    )
                    .bind(now_micros)
                    .bind(owner.id)
                    .bind(memory_id)
                    .execute()
                    .await?;
                    if let Some(older_id) = supersedes_id {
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
                    memory_was_approved = true;
                } else {
                    query(
                        tx.executor(),
                        "UPDATE gesang_memories \
                         SET status = 'revoked', revoked_at = $1, invalid_at = $1, updated_at = $1, revision = revision + 1 \
                         WHERE owner_id = $2 AND memory_id = $3 AND status = 'candidate'",
                    )
                    .bind(now_micros)
                    .bind(owner.id)
                    .bind(memory_id)
                    .execute()
                    .await?;
                }
            }

            // Settle linked lineage document if present.
            if let Some(doc) = linked_doc {
                if approved {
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
                }
            }
        }

        tx.commit().await?;
        Ok((card, memory_was_approved))
    }

    /// Creates a durable remote node command idempotently by `(owner_id, request_id)`.
    ///
    /// Returns [`CreateNodeCommandResult::Existing`] when an identical request is replayed,
    /// and [`Error::RequestConflict`] when `request_id` is reused with different parameters.
    pub async fn create_or_get_node_command(
        &self,
        owner: &Owner,
        node_id: Uuid,
        session_id: Option<&str>,
        request_id: Uuid,
        kind: &str,
        payload: &Value,
    ) -> Result<CreateNodeCommandResult> {
        let Value::Object(_) = payload else {
            return Err(Error::InvalidCommand(
                "command payload must be a JSON object".into(),
            ));
        };
        let payload_json = serde_json::to_string(payload)?;
        let now = Timestamp::now();
        let now_micros = timestamp_micros(now);

        let mut tx = self.database.begin().await?;
        // Ensure target node belongs to this owner and is not revoked.
        let exists = query(
            tx.executor(),
            "SELECT 1 FROM gesang_nodes \
             WHERE owner_id = $1 AND node_id = $2 AND revoked_at IS NULL",
        )
        .bind(owner.id)
        .bind(node_id)
        .fetch_optional()
        .await?;
        if exists.is_none() {
            return Err(Error::NotFound);
        }

        if let Some(existing) = query(
            tx.executor(),
            "SELECT command_id, owner_id, node_id, session_id, request_id, kind, \
                    payload_json, status, result_json, created_at, completed_at \
             FROM gesang_node_commands WHERE owner_id = $1 AND request_id = $2",
        )
        .bind(owner.id)
        .bind(request_id)
        .fetch_optional()
        .await?
        {
            let record = read_node_command(&existing)?;
            let same_node = record.node_id == node_id;
            let same_session = record.session_id.as_deref() == session_id;
            let same_kind = record.kind == kind;
            let same_payload = record.payload == *payload;
            tx.commit().await?;
            if same_node && same_session && same_kind && same_payload {
                return Ok(CreateNodeCommandResult::Existing(record));
            }
            return Err(Error::RequestConflict);
        }

        let command_id = Uuid::new_v4();
        query(
            tx.executor(),
            "INSERT INTO gesang_node_commands(\
                command_id, owner_id, node_id, session_id, request_id, kind, \
                payload_json, status, created_at\
             ) VALUES($1, $2, $3, $4, $5, $6, $7, 'pending', $8)",
        )
        .bind(command_id)
        .bind(owner.id)
        .bind(node_id)
        .bind(session_id)
        .bind(request_id)
        .bind(kind)
        .bind(payload_json)
        .bind(now_micros)
        .execute()
        .await?;

        tx.commit().await?;
        Ok(CreateNodeCommandResult::Created(NodeCommandRecord {
            command_id,
            owner_id: owner.id,
            node_id,
            session_id: session_id.map(ToOwned::to_owned),
            request_id,
            kind: kind.to_owned(),
            payload: payload.clone(),
            status: "pending".to_owned(),
            result: None,
            created_at: now,
            completed_at: None,
        }))
    }

    /// Transitions a command from `pending` to `dispatched`.
    pub async fn mark_node_command_dispatched(
        &self,
        owner: &Owner,
        command_id: Uuid,
    ) -> Result<()> {
        query(
            self.database.executor(),
            "UPDATE gesang_node_commands SET status = 'dispatched' \
             WHERE owner_id = $1 AND command_id = $2 AND status = 'pending'",
        )
        .bind(owner.id)
        .bind(command_id)
        .execute()
        .await?;
        Ok(())
    }

    /// Records the final outcome reported by a node for `command_id`.
    pub async fn complete_node_command(
        &self,
        owner: &Owner,
        node_id: Uuid,
        command_id: Uuid,
        status: &str,
        result: Option<&Value>,
    ) -> Result<Option<NodeCommandRecord>> {
        let normalized = match status {
            "completed" | "failed" => status,
            _ => {
                return Err(Error::InvalidCommand(
                    "command result status must be completed or failed".into(),
                ));
            }
        };
        let now = timestamp_micros(Timestamp::now());
        let result_json = result.map(serde_json::to_string).transpose()?;
        let rows = query(
            self.database.executor(),
            "UPDATE gesang_node_commands \
             SET status = $1, result_json = $2, completed_at = $3 \
             WHERE owner_id = $4 AND node_id = $5 AND command_id = $6 \
               AND status IN ('pending', 'dispatched')",
        )
        .bind(normalized)
        .bind(result_json)
        .bind(now)
        .bind(owner.id)
        .bind(node_id)
        .bind(command_id)
        .execute()
        .await?;
        if rows == 0 {
            return Ok(None);
        }
        self.get_node_command(owner, command_id).await
    }

    /// Fetches a node command record scoped strictly to `owner`.
    pub async fn get_node_command(
        &self,
        owner: &Owner,
        command_id: Uuid,
    ) -> Result<Option<NodeCommandRecord>> {
        let row = query(
            self.database.executor(),
            "SELECT command_id, owner_id, node_id, session_id, request_id, kind, \
                    payload_json, status, result_json, created_at, completed_at \
             FROM gesang_node_commands WHERE owner_id = $1 AND command_id = $2",
        )
        .bind(owner.id)
        .bind(command_id)
        .fetch_optional()
        .await?;
        row.as_ref().map(read_node_command).transpose()
    }

    /// Lists queued `pending` commands for `(owner, node_id)` in FIFO creation order.
    pub async fn list_pending_node_commands(
        &self,
        owner: &Owner,
        node_id: Uuid,
        limit: i64,
    ) -> Result<Vec<NodeCommandRecord>> {
        let bounded = limit.clamp(1, 500);
        let rows = query(
            self.database.executor(),
            "SELECT command_id, owner_id, node_id, session_id, request_id, kind, \
                    payload_json, status, result_json, created_at, completed_at \
             FROM gesang_node_commands \
             WHERE owner_id = $1 AND node_id = $2 AND status = 'pending' \
             ORDER BY created_at ASC \
             LIMIT $3",
        )
        .bind(owner.id)
        .bind(node_id)
        .bind(bounded)
        .fetch_all()
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(read_node_command(&row)?);
        }
        Ok(out)
    }
}

fn read_node_record(row: &Row) -> Result<NodeRecord> {
    let os_raw: String = row.try_get("os")?;
    let os = NodeOs::parse(&os_raw).ok_or(Error::InvalidMetadata)?;
    let status_raw: String = row.try_get("status")?;
    let status = NodeStatus::parse(&status_raw).ok_or(Error::InvalidMetadata)?;
    let tags_raw: String = row.try_get("tags_json")?;
    let caps_raw: String = row.try_get("capabilities_json")?;
    let active_count: i64 = row.try_get("active_session_count")?;
    Ok(NodeRecord {
        node_id: row.try_get("node_id")?,
        owner_id: row.try_get("owner_id")?,
        name: row.try_get("name")?,
        os,
        status,
        tags: serde_json::from_str(&tags_raw)?,
        capabilities: serde_json::from_str(&caps_raw)?,
        version: row.try_get("version")?,
        last_seen_at: row.optional_timestamp("last_seen_at")?,
        created_at: row.timestamp("created_at")?,
        active_session_count: active_count.max(0) as u64,
        target_triple: row.try_get("target_triple").ok().flatten(),
        upgrade_status: row.try_get("upgrade_status").ok().flatten(),
    })
}

fn read_decision_card(row: &Row) -> Result<DecisionCardView> {
    let kind_raw: String = row.try_get("kind")?;
    let kind = DecisionKind::parse(&kind_raw).ok_or(Error::InvalidMetadata)?;
    let status_raw: String = row.try_get("status")?;
    let status = DecisionStatus::parse(&status_raw).ok_or(Error::InvalidMetadata)?;
    let detail_raw: String = row.try_get("detail_json")?;
    let options_raw: String = row.try_get("options_json")?;
    let resolution_raw: Option<String> = row.try_get("resolution_json")?;
    let allow_free_text_raw: i64 = row.try_get("allow_free_text")?;
    let options: Vec<DecisionOption> = serde_json::from_str(&options_raw)?;
    let resolution: Option<DecisionSettlement> = resolution_raw
        .as_deref()
        .map(serde_json::from_str)
        .transpose()?;
    let node_id: Option<Uuid> = row.try_get("node_id")?;
    Ok(DecisionCardView {
        decision_id: row.try_get("decision_id")?,
        owner_id: row.try_get("owner_id")?,
        node_id: node_id.unwrap_or_else(Uuid::nil),
        node_name: row.try_get("node_name")?,
        session_id: row.try_get("session_id")?,
        kind,
        status,
        title: row.try_get("title")?,
        summary: row.try_get("summary")?,
        detail: serde_json::from_str(&detail_raw)?,
        options,
        recommended_option_id: row.try_get("recommended_option_id")?,
        allow_free_text: allow_free_text_raw != 0,
        expires_at: row.optional_timestamp("expires_at")?,
        created_at: row.timestamp("created_at")?,
        resolved_at: row.optional_timestamp("resolved_at")?,
        resolution,
    })
}

fn read_node_command(row: &Row) -> Result<NodeCommandRecord> {
    let payload_raw: String = row.try_get("payload_json")?;
    let result_raw: Option<String> = row.try_get("result_json")?;
    Ok(NodeCommandRecord {
        command_id: row.try_get("command_id")?,
        owner_id: row.try_get("owner_id")?,
        node_id: row.try_get("node_id")?,
        session_id: row.try_get("session_id")?,
        request_id: row.try_get("request_id")?,
        kind: row.try_get("kind")?,
        payload: serde_json::from_str(&payload_raw)?,
        status: row.try_get("status")?,
        result: result_raw
            .as_deref()
            .map(serde_json::from_str)
            .transpose()?,
        created_at: row.timestamp("created_at")?,
        completed_at: row.optional_timestamp("completed_at")?,
    })
}

fn normalize_string_list(values: Vec<String>) -> Vec<String> {
    let mut out = Vec::with_capacity(values.len());
    for raw in values {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && !out.iter().any(|existing| existing == trimmed) {
            out.push(trimmed.to_owned());
        }
    }
    out
}

fn timestamp_micros(ts: Timestamp) -> i64 {
    ts.as_nanosecond().div_euclid(1_000) as i64
}
