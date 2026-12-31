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

/// Persists structured `AutonomyJobCompleted.result` payloads into SQLite, Lineage, and Inbox.
pub(crate) async fn persist_autonomy_job_result(
    state: &MultiHostState,
    owner: &gesang_core::Owner,
    node_id: Uuid,
    job_id: Uuid,
    result: Option<serde_json::Value>,
) {
    let Ok(Some(job)) = state.store.get_autonomy_job(owner.id, job_id).await else {
        return;
    };
    let Some(res) = result else {
        return;
    };
    match job.kind {
        AutonomyJobKind::IdeaTriage => {
            let Some(idea_id_raw) = res.get("ideaId").and_then(serde_json::Value::as_str) else {
                return;
            };
            let Ok(idea_id) = Uuid::parse_str(idea_id_raw) else {
                return;
            };
            let raw_text = res
                .get("rawText")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("Quick idea");
            let Some(triage) = res.get("triage") else {
                return;
            };
            let category = triage
                .get("category")
                .and_then(serde_json::Value::as_str)
                .and_then(gesang_api::QuickIdeaCategory::parse)
                .unwrap_or(gesang_api::QuickIdeaCategory::Feature);
            let size_bucket = triage
                .get("sizeBucket")
                .and_then(serde_json::Value::as_str)
                .and_then(gesang_api::QuickIdeaSize::parse)
                .unwrap_or(gesang_api::QuickIdeaSize::Small);
            let repo_hint = triage.get("repoHint").and_then(serde_json::Value::as_str);
            let title = triage
                .get("title")
                .and_then(serde_json::Value::as_str)
                .unwrap_or(raw_text);
            let proposed_plan = triage
                .get("proposedPlan")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("Queue for triage.");

            let slug = format!("idea-{}", &idea_id.to_string()[..8]);
            let body = format!("# {title}\n\n{raw_text}\n\n## Proposed Plan\n{proposed_plan}\n");
            let lineage_doc_id = state
                .store
                .upsert_lineage_doc(
                    owner,
                    &gesang_api::UpsertLineageDocRequest {
                        slug,
                        kind: gesang_api::LineageDocKind::Idea,
                        title: title.chars().take(190).collect(),
                        body_markdown: body,
                        parent_doc_id: None,
                        expected_revision: None,
                    },
                    false,
                )
                .await
                .ok()
                .map(|(doc, _)| doc.doc_id);
            let _ = state
                .store
                .apply_idea_triage(
                    owner.id,
                    idea_id,
                    category,
                    size_bucket,
                    repo_hint,
                    lineage_doc_id,
                )
                .await;
        }
        AutonomyJobKind::ReviewCouncil => {
            let Some(doc_id_raw) = res.get("docId").and_then(serde_json::Value::as_str) else {
                return;
            };
            let Ok(doc_id) = Uuid::parse_str(doc_id_raw) else {
                return;
            };
            let Some(synthesis) = res.get("synthesis") else {
                return;
            };
            if let Ok(doc) = state.store.get_lineage_doc(owner, doc_id).await
                && doc.status == gesang_api::LineageDocStatus::Draft
                && let Some(polished) = synthesis
                    .get("polishedMarkdown")
                    .and_then(serde_json::Value::as_str)
            {
                let _ = state
                    .store
                    .upsert_lineage_doc(
                        owner,
                        &gesang_api::UpsertLineageDocRequest {
                            slug: doc.slug.clone(),
                            kind: doc.kind,
                            title: doc.title.clone(),
                            body_markdown: polished.to_owned(),
                            parent_doc_id: doc.parent_doc_id,
                            expected_revision: Some(doc.revision),
                        },
                        false,
                    )
                    .await;
            }
            if let Some(decisions) = synthesis
                .get("decisions")
                .and_then(serde_json::Value::as_array)
            {
                for (idx, card) in decisions.iter().take(3).enumerate() {
                    let summary = card
                        .get("summary")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("Review Council choice");
                    let context = card
                        .get("context")
                        .and_then(serde_json::Value::as_str)
                        .map(ToOwned::to_owned);
                    let recommended = card
                        .get("recommendedOptionId")
                        .and_then(serde_json::Value::as_str)
                        .map(ToOwned::to_owned);
                    let options: Vec<gesang_api::DecisionOption> = card
                        .get("options")
                        .and_then(serde_json::Value::as_array)
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|o| {
                                    let id = o.get("optionId")?.as_str()?;
                                    let label = o.get("label")?.as_str()?;
                                    let _ = o.get("description");
                                    let style = if recommended.as_deref() == Some(id) {
                                        gesang_api::DecisionOptionStyle::Primary
                                    } else {
                                        gesang_api::DecisionOptionStyle::Secondary
                                    };
                                    Some(gesang_api::DecisionOption {
                                        id: id.to_owned(),
                                        label: label.to_owned(),
                                        style,
                                    })
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let payload = gesang_api::DecisionOpenPayload {
                        external_ref: format!("council:{doc_id}:{idx}"),
                        kind: gesang_api::DecisionKind::Choice,
                        session_id: format!("council-{doc_id}"),
                        title: format!("Review Council · {summary}"),
                        summary: summary.to_owned(),
                        detail: json!({
                            "lineageDocId": doc_id,
                            "question": summary,
                            "context": context,
                        }),
                        options,
                        recommended_option_id: recommended,
                        allow_free_text: true,
                        expires_at: None,
                    };
                    if let Ok(outcome) = state.store.open_decision(owner, node_id, &payload).await {
                        let card = match outcome {
                            gesang_core::OpenDecisionOutcome::Created(c) => Some(c),
                            gesang_core::OpenDecisionOutcome::Existing(_) => None,
                        };
                        if let Some(c) = card
                            && let Ok(data) = serde_json::to_value(&c)
                        {
                            state.hub_sse.publish(
                                owner.id,
                                gesang_api::HubSseEventKind::DecisionCreated,
                                Some(node_id),
                                data,
                            );
                        }
                    }
                }
            }
        }
        AutonomyJobKind::IdeaBatchExecute => {
            if let (Some(batch_id), Some(session_id)) = (
                res.get("batchId").and_then(serde_json::Value::as_str),
                res.get("sessionId").and_then(serde_json::Value::as_str),
            ) {
                let _ = state
                    .store
                    .set_idea_batch_session(owner.id, batch_id, session_id)
                    .await;
            }
        }
        AutonomyJobKind::TranscriptDistill => {
            if let Some(cursors) = res.get("cursors").and_then(serde_json::Value::as_object) {
                for (k, v) in cursors {
                    if let Some(offset) = v.as_i64() {
                        let _ = state.store.set_node_scan_cursor(node_id, k, offset).await;
                    }
                }
            }
            if let Some(findings) = res.get("findings") {
                if let Some(rules) = findings
                    .get("candidateRules")
                    .and_then(serde_json::Value::as_array)
                {
                    for rule in rules.iter().take(5) {
                        let title = rule
                            .get("title")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("Candidate rule");
                        let body = rule
                            .get("body")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or(title);
                        let req = gesang_api::ProposeMemoryRequest {
                            category: gesang_api::MemoryCategory::Rule,
                            scope: Some("global".to_owned()),
                            title: title.chars().take(190).collect(),
                            body: body.chars().take(8_000).collect(),
                            source_session_id: Some("transcript-distill".to_owned()),
                            supersedes_memory_id: None,
                        };
                        if let Ok(prop) =
                            state.store.propose_memory(owner, Some(node_id), &req).await
                            && let Ok(data) = serde_json::to_value(&prop.decision)
                        {
                            state.hub_sse.publish(
                                owner.id,
                                gesang_api::HubSseEventKind::DecisionCreated,
                                Some(node_id),
                                data,
                            );
                        }
                    }
                }
                if let Some(clues) = findings
                    .get("techDebtClues")
                    .and_then(serde_json::Value::as_array)
                {
                    let existing = state
                        .store
                        .list_quick_ideas(owner)
                        .await
                        .unwrap_or_default();
                    for clue in clues.iter().take(5) {
                        let raw = clue
                            .get("rawText")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or_default()
                            .trim();
                        if !raw.is_empty() && !existing.iter().any(|i| i.raw_text == raw) {
                            let _ = state.store.create_quick_idea(owner, raw, None).await;
                        }
                    }
                }
            }
        }
    }
}

/// Appends the owner's settled Review Council choice to the target Lineage document draft.
pub(crate) async fn record_council_decision_in_doc(
    state: &MultiHostState,
    owner: &gesang_core::Owner,
    external_ref: &str,
    summary: &str,
    choice_label: &str,
) {
    let mut parts = external_ref.split(':');
    if parts.next() != Some("council") {
        return;
    }
    let Some(doc_id) = parts.next().and_then(|s| Uuid::parse_str(s).ok()) else {
        return;
    };
    let Ok(doc) = state.store.get_lineage_doc(owner, doc_id).await else {
        return;
    };
    if doc.status != gesang_api::LineageDocStatus::Draft {
        return;
    }
    let mut body = doc.body_markdown.trim_end().to_owned();
    if !body.contains("## Confirmed Decisions") {
        body.push_str("\n\n## Confirmed Decisions\n");
    }
    body.push_str(&format!("\n- **{summary}**: {choice_label}\n"));
    let _ = state
        .store
        .upsert_lineage_doc(
            owner,
            &gesang_api::UpsertLineageDocRequest {
                slug: doc.slug,
                kind: doc.kind,
                title: doc.title,
                body_markdown: body,
                parent_doc_id: doc.parent_doc_id,
                expected_revision: Some(doc.revision),
            },
            false,
        )
        .await;
}
