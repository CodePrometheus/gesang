//! HTTP routes for lineage document DAGs and hard drift control.

use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use gesang_api::{
    HubSseEventKind, LineageDocRecord, LineageDriftReport, ProposeLineageFreezeResponse,
    PushNotificationKind, SyncLineageParentRequest, UpsertLineageDocRequest,
};
use gesang_core::Error as CoreError;
use uuid::Uuid;

use crate::{
    memory::authenticate_owner_or_node,
    multi_host::{MultiHostState, map_multi_host_error},
    routes::ApiFailure,
};

pub(crate) fn router(state: MultiHostState) -> Router {
    Router::new()
        .route(
            "/v1/lineage",
            get(list_lineage_tree).post(upsert_lineage_doc),
        )
        .route("/v1/lineage/{doc_id}", get(get_lineage_doc))
        .route("/v1/lineage/{doc_id}/drift", get(check_lineage_drift))
        .route(
            "/v1/lineage/{doc_id}/sync-parent",
            post(sync_lineage_parent),
        )
        .route(
            "/v1/lineage/{doc_id}/propose-freeze",
            post(propose_lineage_freeze),
        )
        .with_state(state)
}

async fn list_lineage_tree(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
) -> Result<Json<Vec<LineageDocRecord>>, ApiFailure> {
    let (owner, _) = authenticate_owner_or_node(&state, &headers).await?;
    let docs = state
        .store
        .list_lineage_tree(&owner)
        .await
        .map_err(map_multi_host_error)?;
    Ok(Json(docs))
}

async fn upsert_lineage_doc(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    Json(req): Json<UpsertLineageDocRequest>,
) -> Result<Response, ApiFailure> {
    let (owner, source_node_id) = authenticate_owner_or_node(&state, &headers).await?;
    let from_node = source_node_id.is_some();
    let (doc, created) = state
        .store
        .upsert_lineage_doc(&owner, &req, from_node)
        .await
        .map_err(map_multi_host_error)?;
    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((status, Json(doc)).into_response())
}

async fn get_lineage_doc(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    Path(doc_id): Path<Uuid>,
) -> Result<Json<LineageDocRecord>, ApiFailure> {
    let (owner, _) = authenticate_owner_or_node(&state, &headers).await?;
    let doc = state
        .store
        .get_lineage_doc(&owner, doc_id)
        .await
        .map_err(|error| match error {
            CoreError::NotFound => ApiFailure::not_found(),
            other => map_multi_host_error(other),
        })?;
    Ok(Json(doc))
}

async fn check_lineage_drift(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    Path(doc_id): Path<Uuid>,
) -> Result<Json<LineageDriftReport>, ApiFailure> {
    let (owner, _) = authenticate_owner_or_node(&state, &headers).await?;
    let report = state
        .store
        .check_lineage_drift(&owner, doc_id)
        .await
        .map_err(|error| match error {
            CoreError::NotFound => ApiFailure::not_found(),
            other => map_multi_host_error(other),
        })?;
    Ok(Json(report))
}

async fn sync_lineage_parent(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    Path(doc_id): Path<Uuid>,
    Json(req): Json<SyncLineageParentRequest>,
) -> Result<Json<LineageDocRecord>, ApiFailure> {
    let (owner, source_node_id) = authenticate_owner_or_node(&state, &headers).await?;
    let from_node = source_node_id.is_some();
    let doc = state
        .store
        .sync_lineage_parent(&owner, doc_id, req.expected_revision, from_node)
        .await
        .map_err(map_multi_host_error)?;
    Ok(Json(doc))
}

async fn propose_lineage_freeze(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    Path(doc_id): Path<Uuid>,
) -> Result<Response, ApiFailure> {
    let (owner, source_node_id) = authenticate_owner_or_node(&state, &headers).await?;
    let response: ProposeLineageFreezeResponse = state
        .store
        .propose_lineage_freeze(&owner, source_node_id, doc_id)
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
