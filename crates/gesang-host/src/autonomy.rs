//! HTTP routes for the Wave V1-4 autonomy flywheel: Quick Ideas, batch/worktree dispatch,
//! Review Council submission, and nightly transcript distillation triggers.

use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use gesang_api::{
    AutonomyJobKind, AutonomyJobRecord, CreateQuickIdeaRequest, DispatchIdeaBatchRequest,
    DispatchIdeaBatchResponse, NodeTunnelServerFrame, QuickIdeaRecord, QuickIdeaSize,
    QuickIdeaStatus,
};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use crate::{
    memory::authenticate_owner_or_node,
    multi_host::{MultiHostState, map_multi_host_error},
    routes::ApiFailure,
};

pub(crate) fn router(state: MultiHostState) -> Router {
    Router::new()
        .route("/v1/ideas", get(list_ideas).post(create_idea))
        .route("/v1/ideas/dispatch-batch", post(dispatch_idea_batch))
        .route(
            "/v1/ideas/batches/{batch_id}/complete",
            post(complete_idea_batch),
        )
        .route(
            "/v1/lineage/{doc_id}/review-council",
            post(trigger_review_council),
        )
        .route(
            "/v1/lineage/documents/{doc_id}/review-council",
            post(trigger_review_council),
        )
        .route(
            "/v1/memory/distill-transcripts",
            post(trigger_transcript_distill),
        )
        .route("/v1/autonomy/jobs", get(list_jobs))
        .with_state(state)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CompleteBatchRequest {
    proof_summary: String,
}

async fn list_ideas(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
) -> Result<Json<Vec<QuickIdeaRecord>>, ApiFailure> {
    let (owner, _) = authenticate_owner_or_node(&state, &headers).await?;
    let ideas = state
        .store
        .list_quick_ideas(&owner)
        .await
        .map_err(map_multi_host_error)?;
    Ok(Json(ideas))
}

async fn create_idea(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    Json(req): Json<CreateQuickIdeaRequest>,
) -> Result<Response, ApiFailure> {
    let (owner, _) = authenticate_owner_or_node(&state, &headers).await?;
    let idea = state
        .store
        .create_quick_idea(&owner, &req.raw_text, req.repo_hint.as_deref())
        .await
        .map_err(map_multi_host_error)?;
    let payload = json!({
        "ideaId": idea.idea_id,
        "rawText": idea.raw_text,
        "repoHint": idea.repo_hint,
    });
    let payload_str = serde_json::to_string(&payload).map_err(|_| ApiFailure::unavailable())?;
    let job = state
        .store
        .create_autonomy_job(
            &owner,
            req.preferred_node_id,
            AutonomyJobKind::IdeaTriage,
            Some(&idea.idea_id.to_string()),
            &payload_str,
        )
        .await
        .map_err(map_multi_host_error)?;
    state.registry.broadcast_to_owner(
        owner.id,
        NodeTunnelServerFrame::RunAutonomyJob {
            job_id: job.job_id,
            kind: job.kind.as_str().to_owned(),
            payload,
        },
    );
    Ok((StatusCode::CREATED, Json(idea)).into_response())
}

async fn dispatch_idea_batch(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    Json(req): Json<DispatchIdeaBatchRequest>,
) -> Result<Json<DispatchIdeaBatchResponse>, ApiFailure> {
    let (owner, _) = authenticate_owner_or_node(&state, &headers).await?;
    let all = state
        .store
        .list_quick_ideas(&owner)
        .await
        .map_err(map_multi_host_error)?;
    let cap = req.max_batch_size.clamp(1, 5);
    let selected: Vec<QuickIdeaRecord> = if !req.idea_ids.is_empty() {
        all.into_iter()
            .filter(|i| req.idea_ids.contains(&i.idea_id))
            .take(cap)
            .collect()
    } else {
        all.into_iter()
            .filter(|i| {
                matches!(
                    i.status,
                    QuickIdeaStatus::QueuedSmall | QuickIdeaStatus::Inbox
                ) && (req.repo_hint.is_none() || i.repo_hint == req.repo_hint)
                    && i.size_bucket != Some(QuickIdeaSize::Large)
            })
            .take(cap)
            .collect()
    };
    if selected.is_empty() {
        return Err(ApiFailure::invalid());
    }
    let batched = !(selected.len() == 1 && selected[0].size_bucket == Some(QuickIdeaSize::Large));
    let batch_id = format!("batch-{}", &Uuid::new_v4().to_string()[..8]);
    let idea_ids: Vec<Uuid> = selected.iter().map(|i| i.idea_id).collect();
    state
        .store
        .mark_ideas_dispatched(owner.id, &idea_ids, &batch_id, None)
        .await
        .map_err(map_multi_host_error)?;

    let payload = json!({
        "batchId": batch_id,
        "batched": batched,
        "repoHint": req.repo_hint.or_else(|| selected[0].repo_hint.clone()),
        "ideas": selected,
    });
    let payload_str = serde_json::to_string(&payload).map_err(|_| ApiFailure::unavailable())?;
    let job = state
        .store
        .create_autonomy_job(
            &owner,
            None,
            AutonomyJobKind::IdeaBatchExecute,
            Some(&batch_id),
            &payload_str,
        )
        .await
        .map_err(map_multi_host_error)?;
    state.registry.broadcast_to_owner(
        owner.id,
        NodeTunnelServerFrame::RunAutonomyJob {
            job_id: job.job_id,
            kind: job.kind.as_str().to_owned(),
            payload,
        },
    );

    let updated: Vec<QuickIdeaRecord> = selected
        .into_iter()
        .map(|mut i| {
            i.status = QuickIdeaStatus::Dispatched;
            i.batch_id = Some(batch_id.clone());
            i
        })
        .collect();
    Ok(Json(DispatchIdeaBatchResponse {
        batch_id,
        job_id: job.job_id,
        dispatched_ideas: updated,
        batched,
    }))
}

async fn complete_idea_batch(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    Path(batch_id): Path<String>,
    Json(req): Json<CompleteBatchRequest>,
) -> Result<Json<serde_json::Value>, ApiFailure> {
    let (owner, _) = authenticate_owner_or_node(&state, &headers).await?;
    state
        .store
        .complete_idea_batch(owner.id, &batch_id, req.proof_summary.trim())
        .await
        .map_err(map_multi_host_error)?;
    Ok(Json(json!({ "ok": true, "batchId": batch_id })))
}

async fn trigger_review_council(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    Path(doc_id): Path<Uuid>,
) -> Result<Response, ApiFailure> {
    let (owner, _) = authenticate_owner_or_node(&state, &headers).await?;
    let doc = state
        .store
        .get_lineage_doc(&owner, doc_id)
        .await
        .map_err(map_multi_host_error)?;
    let payload = json!({
        "docId": doc.doc_id,
        "slug": doc.slug,
        "title": doc.title,
        "revision": doc.revision,
        "bodyMarkdown": doc.body_markdown,
    });
    let payload_str = serde_json::to_string(&payload).map_err(|_| ApiFailure::unavailable())?;
    let job = state
        .store
        .create_autonomy_job(
            &owner,
            None,
            AutonomyJobKind::ReviewCouncil,
            Some(&doc.doc_id.to_string()),
            &payload_str,
        )
        .await
        .map_err(map_multi_host_error)?;
    state.registry.broadcast_to_owner(
        owner.id,
        NodeTunnelServerFrame::RunAutonomyJob {
            job_id: job.job_id,
            kind: job.kind.as_str().to_owned(),
            payload,
        },
    );
    Ok((StatusCode::ACCEPTED, Json(job)).into_response())
}

async fn trigger_transcript_distill(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
) -> Result<Response, ApiFailure> {
    let (owner, _) = authenticate_owner_or_node(&state, &headers).await?;
    let payload = json!({ "source": "manual" });
    let payload_str = serde_json::to_string(&payload).map_err(|_| ApiFailure::unavailable())?;
    let job = state
        .store
        .create_autonomy_job(
            &owner,
            None,
            AutonomyJobKind::TranscriptDistill,
            Some("transcripts"),
            &payload_str,
        )
        .await
        .map_err(map_multi_host_error)?;
    state.registry.broadcast_to_owner(
        owner.id,
        NodeTunnelServerFrame::RunAutonomyJob {
            job_id: job.job_id,
            kind: job.kind.as_str().to_owned(),
            payload,
        },
    );
    Ok((StatusCode::ACCEPTED, Json(job)).into_response())
}

async fn list_jobs(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
) -> Result<Json<Vec<AutonomyJobRecord>>, ApiFailure> {
    let (owner, _) = authenticate_owner_or_node(&state, &headers).await?;
    let jobs = state
        .store
        .list_autonomy_jobs(&owner)
        .await
        .map_err(map_multi_host_error)?;
    Ok(Json(jobs))
}
