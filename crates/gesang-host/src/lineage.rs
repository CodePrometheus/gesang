//! HTTP routes for lineage document DAGs, section-level read/patch, and mid-task drift leases.

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use gesang_api::{
    HubSseEventKind, LineageDocRecord, LineageDriftAlert, LineageDriftReport, LineageRevisionDiff,
    LineageSectionRead, LineageTocResponse, NodeTunnelServerFrame, PatchLineageSectionRequest,
    ProposeLineageFreezeResponse, PushNotificationKind, SyncLineageParentRequest,
    UpsertLineageDocRequest,
};
use gesang_core::{Error as CoreError, SectionPatchOutcome};
use serde::Deserialize;
use uuid::Uuid;

use crate::{
    memory::authenticate_owner_or_node,
    multi_host::{MultiHostState, map_multi_host_error},
    routes::ApiFailure,
};

pub(crate) const SESSION_KEY_HEADER: &str = "x-gesang-session-key";
pub(crate) const DRIFT_ALERTS_HEADER: &str = "x-gesang-drift-alerts";

pub(crate) fn router(state: MultiHostState) -> Router {
    Router::new()
        .route(
            "/v1/lineage",
            get(list_lineage_tree).post(upsert_lineage_doc),
        )
        .route("/v1/lineage/{doc_id}", get(get_lineage_doc))
        .route("/v1/lineage/{doc_id}/toc", get(get_lineage_toc))
        .route(
            "/v1/lineage/{doc_id}/sections/{section_slug}",
            get(get_lineage_section).patch(patch_lineage_section),
        )
        .route("/v1/lineage/{doc_id}/diff", get(diff_lineage_doc))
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

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RevisionQuery {
    #[serde(default)]
    revision: Option<i64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SectionQuery {
    #[serde(default = "default_true")]
    include_children: bool,
    #[serde(default)]
    revision: Option<i64>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DiffQuery {
    from_revision: i64,
    #[serde(default)]
    to_revision: Option<i64>,
    #[serde(default = "default_true")]
    acknowledge: bool,
}

pub(crate) fn extract_session_key(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(SESSION_KEY_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub(crate) async fn attach_drift_header(
    state: &MultiHostState,
    owner_id: Uuid,
    req_headers: &HeaderMap,
    resp: &mut Response,
) {
    let Some(session_key) = extract_session_key(req_headers) else {
        return;
    };
    let Ok(alerts) = state
        .store
        .active_lineage_drifts(owner_id, session_key)
        .await
    else {
        return;
    };
    if alerts.is_empty() {
        return;
    }
    if let Ok(json_bytes) = serde_json::to_vec(&alerts) {
        let encoded = URL_SAFE_NO_PAD.encode(json_bytes);
        if let Ok(hv) = HeaderValue::from_str(&encoded) {
            resp.headers_mut().insert(DRIFT_ALERTS_HEADER, hv);
        }
    }
}

async fn check_unacked_drift_block(
    state: &MultiHostState,
    owner_id: Uuid,
    req_headers: &HeaderMap,
) -> Option<Response> {
    let session_key = extract_session_key(req_headers)?;
    let alerts = state
        .store
        .active_lineage_drifts(owner_id, session_key)
        .await
        .ok()?;
    if alerts.is_empty() {
        return None;
    }
    let mut resp = (
        StatusCode::CONFLICT,
        Json(serde_json::json!({
            "code": "drift_ack_required",
            "message": "Unacknowledged upstream lineage drift detected. Call lineage_diff first before saving or patching.",
            "driftAlerts": alerts,
        })),
    )
        .into_response();
    if let Ok(json_bytes) = serde_json::to_vec(&alerts) {
        let encoded = URL_SAFE_NO_PAD.encode(json_bytes);
        if let Ok(hv) = HeaderValue::from_str(&encoded) {
            resp.headers_mut().insert(DRIFT_ALERTS_HEADER, hv);
        }
    }
    Some(resp)
}

async fn broadcast_drift_for_updated_doc(
    state: &MultiHostState,
    owner_id: Uuid,
    doc: &LineageDocRecord,
) {
    let Ok(session_keys) = state
        .store
        .stale_lease_session_keys_for_doc(owner_id, doc.doc_id, doc.revision)
        .await
    else {
        return;
    };
    for session_key in session_keys {
        let Ok(alerts) = state
            .store
            .active_lineage_drifts(owner_id, &session_key)
            .await
        else {
            continue;
        };
        if !alerts.is_empty() {
            state.registry.broadcast_to_owner(
                owner_id,
                NodeTunnelServerFrame::LineageDrift {
                    session_key,
                    alerts,
                },
            );
        }
    }
}

async fn list_lineage_tree(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
) -> Result<Response, ApiFailure> {
    let (owner, _) = authenticate_owner_or_node(&state, &headers).await?;
    let docs = state
        .store
        .list_lineage_tree(&owner)
        .await
        .map_err(map_multi_host_error)?;
    let mut resp = Json(docs).into_response();
    attach_drift_header(&state, owner.id, &headers, &mut resp).await;
    Ok(resp)
}

async fn upsert_lineage_doc(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    Json(req): Json<UpsertLineageDocRequest>,
) -> Result<Response, ApiFailure> {
    let (owner, source_node_id) = authenticate_owner_or_node(&state, &headers).await?;
    let from_node = source_node_id.is_some();
    if from_node && let Some(blocked) = check_unacked_drift_block(&state, owner.id, &headers).await
    {
        return Ok(blocked);
    }
    let (doc, created) = state
        .store
        .upsert_lineage_doc(&owner, &req, from_node)
        .await
        .map_err(map_multi_host_error)?;
    if !created {
        broadcast_drift_for_updated_doc(&state, owner.id, &doc).await;
    }
    if let Some(session_key) = extract_session_key(&headers) {
        let _ = state
            .store
            .record_lineage_lease(
                owner.id,
                session_key,
                doc.doc_id,
                doc.revision,
                doc.parent_doc_id,
                doc.parent_pinned_revision,
            )
            .await;
    }
    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    let mut resp = (status, Json(doc)).into_response();
    attach_drift_header(&state, owner.id, &headers, &mut resp).await;
    Ok(resp)
}

async fn get_lineage_doc(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    Path(doc_id): Path<Uuid>,
) -> Result<Response, ApiFailure> {
    let (owner, _) = authenticate_owner_or_node(&state, &headers).await?;
    let doc = state
        .store
        .get_lineage_doc(&owner, doc_id)
        .await
        .map_err(|error| match error {
            CoreError::NotFound => ApiFailure::not_found(),
            other => map_multi_host_error(other),
        })?;
    if let Some(session_key) = extract_session_key(&headers) {
        let _ = state
            .store
            .record_lineage_lease(
                owner.id,
                session_key,
                doc.doc_id,
                doc.revision,
                doc.parent_doc_id,
                doc.parent_pinned_revision,
            )
            .await;
    }
    let mut resp = Json(doc).into_response();
    attach_drift_header(&state, owner.id, &headers, &mut resp).await;
    Ok(resp)
}

async fn get_lineage_toc(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    Path(doc_id): Path<Uuid>,
    Query(query): Query<RevisionQuery>,
) -> Result<Response, ApiFailure> {
    let (owner, _) = authenticate_owner_or_node(&state, &headers).await?;
    let toc: LineageTocResponse = state
        .store
        .lineage_toc(&owner, doc_id, query.revision)
        .await
        .map_err(|error| match error {
            CoreError::NotFound => ApiFailure::not_found(),
            other => map_multi_host_error(other),
        })?;
    if query.revision.is_none()
        && let Some(session_key) = extract_session_key(&headers)
    {
        let _ = state
            .store
            .record_lineage_lease(
                owner.id,
                session_key,
                toc.doc_id,
                toc.revision,
                toc.parent_doc_id,
                toc.parent_revision,
            )
            .await;
    }
    let mut resp = Json(toc).into_response();
    attach_drift_header(&state, owner.id, &headers, &mut resp).await;
    Ok(resp)
}

async fn get_lineage_section(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    Path((doc_id, section_slug)): Path<(Uuid, String)>,
    Query(query): Query<SectionQuery>,
) -> Result<Response, ApiFailure> {
    let (owner, _) = authenticate_owner_or_node(&state, &headers).await?;
    let read: LineageSectionRead = state
        .store
        .lineage_read_section(
            &owner,
            doc_id,
            &section_slug,
            query.include_children,
            query.revision,
        )
        .await
        .map_err(|error| match error {
            CoreError::NotFound => ApiFailure::not_found(),
            other => map_multi_host_error(other),
        })?;
    if query.revision.is_none()
        && let Some(session_key) = extract_session_key(&headers)
    {
        let _ = state
            .store
            .record_lineage_lease(
                owner.id,
                session_key,
                read.doc_id,
                read.doc_revision,
                read.parent_doc_id,
                read.parent_revision,
            )
            .await;
    }
    let mut resp = Json(read).into_response();
    attach_drift_header(&state, owner.id, &headers, &mut resp).await;
    Ok(resp)
}

async fn diff_lineage_doc(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    Path(doc_id): Path<Uuid>,
    Query(query): Query<DiffQuery>,
) -> Result<Response, ApiFailure> {
    let (owner, _) = authenticate_owner_or_node(&state, &headers).await?;
    let diff: LineageRevisionDiff = state
        .store
        .lineage_diff_revisions(&owner, doc_id, query.from_revision, query.to_revision)
        .await
        .map_err(|error| match error {
            CoreError::NotFound => ApiFailure::not_found(),
            other => map_multi_host_error(other),
        })?;
    if query.acknowledge
        && let Some(session_key) = extract_session_key(&headers)
    {
        let parent_info = state
            .store
            .get_lineage_doc(&owner, doc_id)
            .await
            .ok()
            .map(|d| (d.parent_doc_id, d.parent_pinned_revision));
        let (pid, prev) = parent_info.unwrap_or((None, None));
        let _ = state
            .store
            .record_lineage_lease(owner.id, session_key, doc_id, diff.to_revision, pid, prev)
            .await;
    }
    let mut resp = Json(diff).into_response();
    attach_drift_header(&state, owner.id, &headers, &mut resp).await;
    Ok(resp)
}

async fn patch_lineage_section(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    Path((doc_id, section_slug)): Path<(Uuid, String)>,
    Json(req): Json<PatchLineageSectionRequest>,
) -> Result<Response, ApiFailure> {
    let (owner, source_node_id) = authenticate_owner_or_node(&state, &headers).await?;
    let from_node = source_node_id.is_some();
    if from_node && let Some(blocked) = check_unacked_drift_block(&state, owner.id, &headers).await
    {
        return Ok(blocked);
    }
    let actor = if from_node { "node" } else { "owner" };
    let outcome = state
        .store
        .lineage_patch_section(
            &owner,
            doc_id,
            &section_slug,
            req.expected_revision,
            &req.content,
            req.summary.as_deref(),
            req.include_children,
            actor,
            from_node,
        )
        .await
        .map_err(|error| match error {
            CoreError::NotFound => ApiFailure::not_found(),
            other => map_multi_host_error(other),
        })?;
    match outcome {
        SectionPatchOutcome::Applied(payload) => {
            if let Some(session_key) = extract_session_key(&headers) {
                let _ = state
                    .store
                    .record_lineage_lease(
                        owner.id,
                        session_key,
                        payload.doc.doc_id,
                        payload.doc.revision,
                        payload.doc.parent_doc_id,
                        payload.doc.parent_pinned_revision,
                    )
                    .await;
            }
            broadcast_drift_for_updated_doc(&state, owner.id, &payload.doc).await;
            let mut resp = (StatusCode::OK, Json(payload)).into_response();
            attach_drift_header(&state, owner.id, &headers, &mut resp).await;
            Ok(resp)
        }
        SectionPatchOutcome::Conflict(conflict) => {
            let mut resp = (StatusCode::CONFLICT, Json(conflict)).into_response();
            attach_drift_header(&state, owner.id, &headers, &mut resp).await;
            Ok(resp)
        }
    }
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
    if source_node_id.is_some()
        && let Some(blocked) = check_unacked_drift_block(&state, owner.id, &headers).await
    {
        return Ok(blocked);
    }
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

// Keep LineageDriftAlert imported cleanly even if unused in a future lint check.
#[allow(dead_code)]
fn _keep_alert_type(_: &LineageDriftAlert) {}
