//! HTTP routes for the owner-governed global memory hub.

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use gesang_api::{
    BatchGetMemoriesRequest, DistillMemoriesRequest, DistillMemoriesResponse, HubSseEventKind,
    MemoryCategory, MemoryRecord, MemorySnapshotMode, MemorySnapshotResponse, MemoryStatus,
    NodeTunnelServerFrame, ProposeMemoryRequest, ProposeMemoryResponse, PushNotificationKind,
};
use gesang_core::{Error as CoreError, Owner};
use serde::Deserialize;
use uuid::Uuid;

use crate::{
    multi_host::{MultiHostState, extract_bearer_token, map_multi_host_error},
    routes::ApiFailure,
    rsi_memory::distill_for_owner,
};

const DEFAULT_SNAPSHOT_TOKENS: u64 = 3_000;
const DEFAULT_COMPACT_CHARS: u64 = 4_000;
const DEFAULT_SEARCH_LIMIT: u64 = 20;

pub(crate) fn router(state: MultiHostState) -> Router {
    Router::new()
        .route("/v1/memory", get(list_memories))
        .route("/v1/memory/snapshot", get(memory_snapshot))
        .route("/v1/memory/batch", post(batch_get_memories))
        .route("/v1/memory/search", get(search_memories))
        .route("/v1/memory/propose", post(propose_memory))
        .route("/v1/memory/distill", post(distill_memories))
        .route("/v1/memory/{memory_id}/revoke", post(revoke_memory))
        .with_state(state)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SnapshotQuery {
    #[serde(default)]
    mode: Option<String>,
    #[serde(default = "default_snapshot_tokens")]
    max_tokens: u64,
    #[serde(default = "default_compact_chars")]
    max_chars: u64,
}

fn default_snapshot_tokens() -> u64 {
    DEFAULT_SNAPSHOT_TOKENS
}

fn default_compact_chars() -> u64 {
    DEFAULT_COMPACT_CHARS
}

#[derive(Debug, Deserialize)]
struct SearchQuery {
    q: String,
    #[serde(default = "default_search_limit")]
    limit: u64,
}

fn default_search_limit() -> u64 {
    DEFAULT_SEARCH_LIMIT
}

#[derive(Debug, Deserialize)]
struct ListQuery {
    status: Option<String>,
    category: Option<String>,
}

pub(crate) async fn authenticate_owner_or_node(
    state: &MultiHostState,
    headers: &HeaderMap,
) -> Result<(Owner, Option<Uuid>), ApiFailure> {
    if let Ok(owner) = state.authenticate_owner(headers).await {
        return Ok((owner, None));
    }
    let token = extract_bearer_token(headers)?;
    let node = state
        .store
        .authenticate_node(token)
        .await
        .map_err(|_| ApiFailure::unauthorized())?;
    Ok((node.owner, Some(node.node_id)))
}

async fn memory_snapshot(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    Query(query): Query<SnapshotQuery>,
) -> Result<Json<MemorySnapshotResponse>, ApiFailure> {
    let (owner, _) = authenticate_owner_or_node(&state, &headers).await?;
    let mode = match query.mode.as_deref() {
        Some(raw) if !raw.trim().is_empty() => {
            MemorySnapshotMode::parse(raw.trim()).ok_or_else(ApiFailure::invalid)?
        }
        _ => MemorySnapshotMode::Full,
    };
    let snapshot = match mode {
        MemorySnapshotMode::Full => state
            .store
            .memory_snapshot(&owner, query.max_tokens)
            .await
            .map_err(map_multi_host_error)?,
        MemorySnapshotMode::Compact => state
            .store
            .memory_snapshot_compact(&owner, query.max_chars)
            .await
            .map_err(map_multi_host_error)?,
    };
    Ok(Json(snapshot))
}

async fn batch_get_memories(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    Json(req): Json<BatchGetMemoriesRequest>,
) -> Result<Json<Vec<MemoryRecord>>, ApiFailure> {
    let (owner, _) = authenticate_owner_or_node(&state, &headers).await?;
    let records = state
        .store
        .get_memories_by_ids(&owner, &req.ids)
        .await
        .map_err(map_multi_host_error)?;
    Ok(Json(records))
}

async fn distill_memories(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    req: Option<Json<DistillMemoriesRequest>>,
) -> Result<Json<DistillMemoriesResponse>, ApiFailure> {
    let owner = state.authenticate_owner_write(&headers).await?;
    let body = req.map(|Json(v)| v).unwrap_or_default();
    let result = distill_for_owner(
        &state.store,
        &state.hub_sse,
        state.push_dispatcher.as_ref(),
        &owner,
        &body,
        "manual",
    )
    .await
    .map_err(map_multi_host_error)?;
    Ok(Json(result))
}

async fn search_memories(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    Query(query): Query<SearchQuery>,
) -> Result<Response, ApiFailure> {
    let (owner, _) = authenticate_owner_or_node(&state, &headers).await?;
    let hits = state
        .store
        .search_memories(&owner, &query.q, query.limit)
        .await
        .map_err(map_multi_host_error)?;
    let mut resp = Json(hits).into_response();
    crate::lineage::attach_drift_header(&state, owner.id, &headers, &mut resp).await;
    Ok(resp)
}

async fn propose_memory(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    Json(req): Json<ProposeMemoryRequest>,
) -> Result<Response, ApiFailure> {
    let (owner, source_node_id) = authenticate_owner_or_node(&state, &headers).await?;
    let response: ProposeMemoryResponse = state
        .store
        .propose_memory(&owner, source_node_id, &req)
        .await
        .map_err(map_multi_host_error)?;

    if let Ok(data) = serde_json::to_value(&response.decision) {
        state.hub_sse.publish(
            owner.id,
            HubSseEventKind::DecisionCreated,
            source_node_id,
            data,
        );
    }
    if let Some(dispatcher) = &state.push_dispatcher {
        dispatcher.dispatch_hub_event(
            &owner,
            PushNotificationKind::DecisionRequired,
            response.decision.node_id,
            Some(response.decision.decision_id),
            Some(response.decision.session_id.clone()),
            None,
        );
    }

    Ok((StatusCode::CREATED, Json(response)).into_response())
}

async fn list_memories(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    Query(query): Query<ListQuery>,
) -> Result<Json<Vec<MemoryRecord>>, ApiFailure> {
    let owner = state.authenticate_owner(&headers).await?;
    let status = match query.status.as_deref() {
        Some(raw) if !raw.trim().is_empty() => {
            Some(MemoryStatus::parse(raw.trim()).ok_or_else(ApiFailure::invalid)?)
        }
        _ => None,
    };
    let category = match query.category.as_deref() {
        Some(raw) if !raw.trim().is_empty() => {
            Some(MemoryCategory::parse(raw.trim()).ok_or_else(ApiFailure::invalid)?)
        }
        _ => None,
    };
    let memories = state
        .store
        .list_memories(&owner, status, category)
        .await
        .map_err(map_multi_host_error)?;
    Ok(Json(memories))
}

async fn revoke_memory(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    Path(memory_id): Path<Uuid>,
) -> axum::response::Response {
    use axum::response::IntoResponse as _;
    let owner = match state.authenticate_owner_write(&headers).await {
        Ok(o) => o,
        Err(e) => return e.into_response(),
    };
    let scope = format!("memory_approve:{memory_id}");
    if let Some(resp) =
        crate::biometric_auth::enforce_step_up(&state.store, owner.id, &headers, &scope).await
    {
        return resp;
    }
    let record = match state.store.revoke_memory(&owner, memory_id).await {
        Ok(r) => r,
        Err(CoreError::NotFound) => return ApiFailure::not_found().into_response(),
        Err(other) => return map_multi_host_error(other).into_response(),
    };
    if let Ok(snapshot) = state
        .store
        .memory_snapshot_compact(&owner, DEFAULT_COMPACT_CHARS)
        .await
    {
        state.registry.broadcast_to_owner(
            owner.id,
            NodeTunnelServerFrame::MemorySnapshot {
                revision: snapshot.revision,
                rendered_prefix: snapshot.rendered_prefix,
            },
        );
    }
    Json(record).into_response()
}
