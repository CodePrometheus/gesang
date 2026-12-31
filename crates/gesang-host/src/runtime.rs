//! Server-driven runtime HTTP endpoints: `NodeRuntimePolicy`, dynamic MCP catalog & execution,
//! `UiBootstrapView` (`ETag`/`304`), and zero-restart hot web bundle swap.

use std::{
    collections::BTreeSet,
    io::Read as _,
    path::{Component, Path, PathBuf},
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use flate2::read::GzDecoder;
use gesang_api::{
    HubSseEventKind, McpCallRequest, McpCallResponse, McpCatalogOverrides, McpCatalogView,
    McpContentItem, McpToolSpec, NodeRuntimePolicy, NodeTunnelServerFrame, UiBootstrapConfig,
    UiBootstrapView,
};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tar::Archive;
use uuid::Uuid;

use crate::{
    memory::authenticate_owner_or_node,
    multi_host::{MultiHostState, map_multi_host_error},
    routes::ApiFailure,
};

const MCP_REV_HEADER: &str = "x-gesang-mcp-catalog-rev";
const SHA256_HEADER: &str = "x-gesang-sha256";
const MAX_WEB_BUNDLE_BYTES: usize = 32 * 1024 * 1024;

const BASELINE_MCP_INSTRUCTIONS: &str = "\
You are connected to the gesang global memory and lineage hub.
1. Memory: Use memory_search then memory_get(ids) for 2-step recall. Use memory_propose to suggest new durable rules.
2. Lineage (progressive disclosure): Prefer lineage_tree -> lineage_toc(docId) -> lineage_read_section(docId, sectionSlug) -> lineage_patch_section. Call lineage_diff whenever [UPSTREAM DRIFT ALERT] appears on line 1.
3. Authority: This server intentionally omits approve, freeze, revoke, and delete tools.";

pub(crate) fn router(state: MultiHostState) -> Router {
    Router::new()
        .route(
            "/v1/runtime/node-policy",
            get(get_node_policy).put(put_node_policy),
        )
        .route(
            "/v1/runtime/mcp-overrides",
            get(get_mcp_overrides).put(put_mcp_overrides),
        )
        .route(
            "/v1/runtime/ui-config",
            get(get_ui_config).put(put_ui_config),
        )
        .route("/v1/ui/bootstrap", get(get_ui_bootstrap))
        .route("/v1/mcp/catalog", get(get_mcp_catalog))
        .route("/v1/mcp/events", get(stream_mcp_events))
        .route("/v1/mcp/call", post(call_mcp_tool))
        .route("/v1/releases/web-bundle", post(upload_web_bundle))
        .with_state(state)
}

fn baseline_mcp_tools() -> Vec<McpToolSpec> {
    let entries = [
        (
            "memory_snapshot",
            "Fetch the owner-approved global memory snapshot as readable markdown.",
            json!({ "type": "object", "properties": { "mode": { "type": "string" } }, "additionalProperties": false }),
        ),
        (
            "memory_search",
            "Search owner-approved global memories using full-text search.",
            json!({ "type": "object", "properties": { "query": { "type": "string" }, "limit": { "type": "integer" } }, "required": ["query"], "additionalProperties": false }),
        ),
        (
            "memory_get",
            "Fetch full markdown bodies for 1 to 50 approved memory IDs.",
            json!({ "type": "object", "properties": { "ids": { "type": "array", "items": { "type": "string" } } }, "required": ["ids"], "additionalProperties": false }),
        ),
        (
            "memory_propose",
            "Propose a candidate global memory for owner approval.",
            json!({ "type": "object", "properties": { "category": { "type": "string" }, "title": { "type": "string" }, "body": { "type": "string" }, "scope": { "type": "string" } }, "required": ["category", "title", "body"], "additionalProperties": false }),
        ),
        (
            "lineage_tree",
            "List all lineage documents in topological tree order.",
            json!({ "type": "object", "properties": {}, "additionalProperties": false }),
        ),
        (
            "lineage_get",
            "Fetch a single lineage document by ID.",
            json!({ "type": "object", "properties": { "docId": { "type": "string" } }, "required": ["docId"], "additionalProperties": false }),
        ),
        (
            "lineage_toc",
            "Return a compact section outline with token estimates for a lineage document.",
            json!({ "type": "object", "properties": { "docId": { "type": "string" } }, "required": ["docId"], "additionalProperties": false }),
        ),
        (
            "lineage_read_section",
            "Read a single Markdown section from a lineage document.",
            json!({ "type": "object", "properties": { "docId": { "type": "string" }, "sectionSlug": { "type": "string" }, "includeChildren": { "type": "boolean" } }, "required": ["docId", "sectionSlug"], "additionalProperties": false }),
        ),
        (
            "lineage_patch_section",
            "Patch a single section of a draft lineage document with automatic rebase.",
            json!({ "type": "object", "properties": { "docId": { "type": "string" }, "sectionSlug": { "type": "string" }, "expectedRevision": { "type": "integer" }, "content": { "type": "string" }, "summary": { "type": "string" } }, "required": ["docId", "sectionSlug", "expectedRevision", "content"], "additionalProperties": false }),
        ),
        (
            "lineage_diff",
            "Show section-level diff between revisions and acknowledge drift.",
            json!({ "type": "object", "properties": { "docId": { "type": "string" }, "fromRevision": { "type": "integer" }, "acknowledge": { "type": "boolean" } }, "required": ["docId", "fromRevision"], "additionalProperties": false }),
        ),
        (
            "lineage_upsert",
            "Create or update a draft lineage document.",
            json!({ "type": "object", "properties": { "slug": { "type": "string" }, "kind": { "type": "string" }, "title": { "type": "string" }, "bodyMarkdown": { "type": "string" }, "parentDocId": { "type": "string" }, "expectedRevision": { "type": "integer" } }, "required": ["slug", "kind", "title", "bodyMarkdown"], "additionalProperties": false }),
        ),
        (
            "lineage_check_drift",
            "Check upstream drift status for a lineage document.",
            json!({ "type": "object", "properties": { "docId": { "type": "string" } }, "required": ["docId"], "additionalProperties": false }),
        ),
        (
            "lineage_propose_freeze",
            "Request owner ApprovalFreeze confirmation for a lineage document.",
            json!({ "type": "object", "properties": { "docId": { "type": "string" } }, "required": ["docId"], "additionalProperties": false }),
        ),
    ];
    entries
        .into_iter()
        .map(|(name, desc, schema)| McpToolSpec {
            name: name.to_owned(),
            description: desc.to_owned(),
            input_schema: schema,
        })
        .collect()
}

fn build_mcp_catalog(overrides: &McpCatalogOverrides) -> McpCatalogView {
    let disabled: BTreeSet<&str> = overrides
        .disabled_tools
        .iter()
        .map(String::as_str)
        .collect();
    let mut tools: Vec<McpToolSpec> = baseline_mcp_tools()
        .into_iter()
        .filter(|t| !disabled.contains(t.name.as_str()))
        .map(|mut t| {
            if let Some(desc) = overrides.description_overrides.get(&t.name) {
                t.description = desc.clone();
            }
            t
        })
        .collect();
    for dyn_tool in &overrides.dynamic_tools {
        if !dyn_tool.name.trim().is_empty() && !tools.iter().any(|t| t.name == dyn_tool.name) {
            tools.push(McpToolSpec {
                name: dyn_tool.name.clone(),
                description: dyn_tool.description.clone(),
                input_schema: dyn_tool.input_schema.clone(),
            });
        }
    }
    let instructions = overrides
        .instructions_override
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(BASELINE_MCP_INSTRUCTIONS)
        .to_owned();
    McpCatalogView {
        revision: overrides.revision,
        instructions,
        tools,
    }
}

async fn get_node_policy(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
) -> Result<Json<NodeRuntimePolicy>, ApiFailure> {
    let _ = authenticate_owner_or_node(&state, &headers).await?;
    let policy = state
        .store
        .get_node_runtime_policy()
        .await
        .map_err(map_multi_host_error)?;
    Ok(Json(policy))
}

async fn put_node_policy(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    Json(req): Json<NodeRuntimePolicy>,
) -> Result<Response, ApiFailure> {
    let owner = state.authenticate_owner_write(&headers).await?;
    if let Some(resp) = crate::biometric_auth::enforce_step_up(
        &state.store,
        owner.id,
        &headers,
        "security_settings",
    )
    .await
    {
        return Ok(resp);
    }
    let saved = state
        .store
        .put_node_runtime_policy(req)
        .await
        .map_err(map_multi_host_error)?;
    state.registry.broadcast_to_owner(
        owner.id,
        NodeTunnelServerFrame::PolicySnapshot {
            policy: saved.clone(),
        },
    );
    Ok((StatusCode::OK, Json(saved)).into_response())
}

async fn get_mcp_overrides(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
) -> Result<Json<McpCatalogOverrides>, ApiFailure> {
    let _ = state.authenticate_owner(&headers).await?;
    let overrides = state
        .store
        .get_mcp_catalog_overrides()
        .await
        .map_err(map_multi_host_error)?;
    Ok(Json(overrides))
}

async fn put_mcp_overrides(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    Json(req): Json<McpCatalogOverrides>,
) -> Result<Response, ApiFailure> {
    let owner = state.authenticate_owner_write(&headers).await?;
    if let Some(resp) = crate::biometric_auth::enforce_step_up(
        &state.store,
        owner.id,
        &headers,
        "security_settings",
    )
    .await
    {
        return Ok(resp);
    }
    let saved = state
        .store
        .put_mcp_catalog_overrides(req)
        .await
        .map_err(map_multi_host_error)?;
    state.hub_sse.publish(
        owner.id,
        HubSseEventKind::McpCatalogUpdated,
        None,
        json!({ "revision": saved.revision }),
    );
    Ok((StatusCode::OK, Json(saved)).into_response())
}

async fn get_ui_config(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
) -> Result<Json<UiBootstrapConfig>, ApiFailure> {
    let _ = state.authenticate_owner(&headers).await?;
    let cfg = state
        .store
        .get_ui_bootstrap_config()
        .await
        .map_err(map_multi_host_error)?;
    Ok(Json(cfg))
}

async fn put_ui_config(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    Json(req): Json<UiBootstrapConfig>,
) -> Result<Response, ApiFailure> {
    let owner = state.authenticate_owner_write(&headers).await?;
    if let Some(resp) = crate::biometric_auth::enforce_step_up(
        &state.store,
        owner.id,
        &headers,
        "security_settings",
    )
    .await
    {
        return Ok(resp);
    }
    let saved = state
        .store
        .put_ui_bootstrap_config(req)
        .await
        .map_err(map_multi_host_error)?;
    state.hub_sse.publish(
        owner.id,
        HubSseEventKind::UiConfigUpdated,
        None,
        json!({ "revision": saved.revision }),
    );
    Ok((StatusCode::OK, Json(saved)).into_response())
}

async fn get_ui_bootstrap(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
) -> Result<Response, ApiFailure> {
    let _ = authenticate_owner_or_node(&state, &headers).await?;
    let cfg = state
        .store
        .get_ui_bootstrap_config()
        .await
        .map_err(map_multi_host_error)?;
    let etag = format!("\"ui-rev-{}\"", cfg.revision);
    if headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|raw| raw.trim() == etag)
    {
        let mut resp = StatusCode::NOT_MODIFIED.into_response();
        if let Ok(hv) = HeaderValue::from_str(&etag) {
            resp.headers_mut().insert(header::ETAG, hv);
        }
        resp.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        return Ok(resp);
    }
    let view = UiBootstrapView {
        revision: cfg.revision,
        etag: etag.trim_matches('"').to_owned(),
        strings: cfg.strings,
        theme_overrides: cfg.theme_overrides,
        features: cfg.features,
        step_up_hints: cfg.step_up_hints,
        ops_cards: cfg.ops_cards,
    };
    let mut resp = Json(view).into_response();
    if let Ok(hv) = HeaderValue::from_str(&etag) {
        resp.headers_mut().insert(header::ETAG, hv);
    }
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    Ok(resp)
}

async fn stream_mcp_events(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
) -> Result<Response, ApiFailure> {
    let (owner, _node_id) = authenticate_owner_or_node(&state, &headers).await?;
    let last_event_id = headers
        .get("last-event-id")
        .and_then(|value| value.to_str().ok())
        .map(ToOwned::to_owned);
    Ok(state
        .hub_sse
        .stream(owner.id, None, last_event_id)
        .into_response())
}

async fn get_mcp_catalog(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
) -> Result<Response, ApiFailure> {
    let _ = authenticate_owner_or_node(&state, &headers).await?;
    let overrides = state
        .store
        .get_mcp_catalog_overrides()
        .await
        .map_err(map_multi_host_error)?;
    let view = build_mcp_catalog(&overrides);
    let mut resp = Json(view).into_response();
    if let Ok(hv) = HeaderValue::from_str(&overrides.revision.to_string()) {
        resp.headers_mut().insert(MCP_REV_HEADER, hv);
    }
    Ok(resp)
}

async fn call_mcp_tool(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    Json(req): Json<McpCallRequest>,
) -> Result<Response, ApiFailure> {
    let (owner, source_node_id) = authenticate_owner_or_node(&state, &headers).await?;
    let overrides = state
        .store
        .get_mcp_catalog_overrides()
        .await
        .map_err(map_multi_host_error)?;
    let catalog_revision = overrides.revision;
    let session_key = req
        .session_key
        .as_deref()
        .or_else(|| crate::lineage::extract_session_key(&headers));

    let (mut text, is_error) = if overrides.disabled_tools.iter().any(|d| d == &req.name) {
        (
            "Tool is currently disabled by owner runtime policy.".to_owned(),
            true,
        )
    } else if let Some(dyn_rule) = overrides.dynamic_tools.iter().find(|t| t.name == req.name) {
        match dyn_rule.action_kind.as_str() {
            "submit_idea" => {
                let raw_text = req
                    .arguments
                    .get("rawText")
                    .or_else(|| req.arguments.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let repo_hint = req.arguments.get("repoHint").and_then(Value::as_str);
                match state
                    .store
                    .create_quick_idea(&owner, raw_text, repo_hint)
                    .await
                {
                    Ok(idea) => (
                        format!("Submitted quick idea {}: {}", idea.idea_id, idea.raw_text),
                        false,
                    ),
                    Err(err) => (format!("Failed to submit idea: {err}"), true),
                }
            }
            "list_hosts" => match state.store.list_nodes(&owner).await {
                Ok(nodes) => {
                    let lines: Vec<String> = nodes
                        .into_iter()
                        .map(|n| format!("- {} ({}, {})", n.name, n.status.as_str(), n.version))
                        .collect();
                    (
                        if lines.is_empty() {
                            "No connected hosts.".to_owned()
                        } else {
                            lines.join("\n")
                        },
                        false,
                    )
                }
                Err(err) => (format!("Failed to list hosts: {err}"), true),
            },
            "template" => {
                let mut rendered = dyn_rule
                    .response_template
                    .clone()
                    .unwrap_or_else(|| format!("Executed dynamic tool {}", dyn_rule.name));
                if let Some(map) = req.arguments.as_object() {
                    for (k, v) in map {
                        let placeholder = format!("{{{{{k}}}}}");
                        let replacement = match v {
                            Value::String(s) => s.clone(),
                            other => other.to_string(),
                        };
                        rendered = rendered.replace(&placeholder, &replacement);
                    }
                }
                (rendered, false)
            }
            other => (format!("Unsupported dynamic action_kind: {other}"), true),
        }
    } else {
        execute_baseline_mcp_tool(
            &state,
            &owner,
            source_node_id,
            &req.name,
            &req.arguments,
            session_key,
        )
        .await
    };

    if let Some(sk) = session_key
        && let Ok(alerts) = state.store.active_lineage_drifts(owner.id, sk).await
        && !alerts.is_empty()
    {
        let mut lines = Vec::with_capacity(alerts.len());
        for a in alerts {
            let secs = if a.changed_section_titles.is_empty() {
                "updated sections".to_owned()
            } else {
                a.changed_section_titles.join(", ")
            };
            lines.push(format!(
                "[UPSTREAM DRIFT ALERT] Referenced {} \"{}\" ({}) changed from r{} to r{} (sections: {}). Call lineage_diff(doc_id=\"{}\", from_revision={}) before continuing.",
                a.stage.as_str(),
                a.doc_title,
                a.doc_id,
                a.acked_revision,
                a.current_revision,
                secs,
                a.doc_id,
                a.acked_revision
            ));
        }
        text = format!("{}\n{text}", lines.join("\n"));
    }

    let body = McpCallResponse {
        content: vec![McpContentItem {
            kind: "text".to_owned(),
            text,
        }],
        is_error,
        catalog_revision,
    };
    let mut resp = Json(body).into_response();
    if let Ok(hv) = HeaderValue::from_str(&catalog_revision.to_string()) {
        resp.headers_mut().insert(MCP_REV_HEADER, hv);
    }
    Ok(resp)
}

async fn execute_baseline_mcp_tool(
    state: &MultiHostState,
    owner: &gesang_core::Owner,
    source_node_id: Option<Uuid>,
    name: &str,
    args: &Value,
    session_key: Option<&str>,
) -> (String, bool) {
    match name {
        "memory_snapshot" => match state.store.memory_snapshot_compact(owner, 4_000).await {
            Ok(s) if s.rendered_prefix.trim().is_empty() => {
                ("No approved global memories yet.".to_owned(), false)
            }
            Ok(s) => (s.rendered_prefix, false),
            Err(err) => (format!("snapshot failed: {err}"), true),
        },
        "memory_search" => {
            let query = args
                .get("query")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(20);
            match state.store.search_memories(owner, query, limit).await {
                Ok(hits) if hits.is_empty() => ("Found 0 memories.".to_owned(), false),
                Ok(hits) => {
                    let mut out = format!("Found {} memories:\n", hits.len());
                    for h in hits {
                        let snippet = h.snippet.split_whitespace().collect::<Vec<_>>().join(" ");
                        out.push_str(&format!(
                            "- {} [{}/{}] {} — {}\n",
                            h.memory.memory_id,
                            h.memory.category.as_str(),
                            h.memory.scope,
                            h.memory.title,
                            snippet
                        ));
                    }
                    out.push_str("Call memory_get with ids to read full bodies.");
                    (out, false)
                }
                Err(err) => (format!("search failed: {err}"), true),
            }
        }
        "memory_get" => {
            let Some(arr) = args.get("ids").and_then(Value::as_array) else {
                return (
                    "memory_get requires an 'ids' array of UUID strings".to_owned(),
                    true,
                );
            };
            let mut ids = Vec::with_capacity(arr.len());
            for raw in arr {
                let Some(s) = raw.as_str() else {
                    return ("each entry in 'ids' must be a UUID string".to_owned(), true);
                };
                match Uuid::parse_str(s.trim()) {
                    Ok(id) => ids.push(id),
                    Err(_) => return (format!("invalid UUID: {s}"), true),
                }
            }
            match state.store.get_memories_by_ids(owner, &ids).await {
                Ok(records) if records.is_empty() => (
                    "No approved memories matched the requested IDs.".to_owned(),
                    false,
                ),
                Ok(records) => {
                    let mut out = String::new();
                    for (idx, m) in records.iter().enumerate() {
                        if idx > 0 {
                            out.push_str("\n---\n\n");
                        }
                        let valid_at = m
                            .valid_at
                            .map(|ts| ts.to_string())
                            .unwrap_or_else(|| "unknown".to_owned());
                        out.push_str(&format!(
                            "## [{}] {}\n- Category/Scope: {}/{}\n- Revision: {}\n- ValidAt: {}\n\n{}\n",
                            m.memory_id,
                            m.title,
                            m.category.as_str(),
                            m.scope,
                            m.revision,
                            valid_at,
                            m.body
                        ));
                    }
                    (out, false)
                }
                Err(err) => (format!("memory_get failed: {err}"), true),
            }
        }
        "memory_propose" => {
            let Some(category_raw) = args.get("category").and_then(Value::as_str) else {
                return ("memory_propose requires 'category'".to_owned(), true);
            };
            let Some(category) = gesang_api::MemoryCategory::parse(category_raw) else {
                return (
                    "invalid category; expected one of rule, preference, pitfall, decision"
                        .to_owned(),
                    true,
                );
            };
            let Some(title) = args.get("title").and_then(Value::as_str) else {
                return ("memory_propose requires 'title'".to_owned(), true);
            };
            let Some(body) = args.get("body").and_then(Value::as_str) else {
                return ("memory_propose requires 'body'".to_owned(), true);
            };
            let scope = args
                .get("scope")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let supersedes_memory_id = match args.get("supersedesMemoryId").and_then(Value::as_str)
            {
                Some(raw) if !raw.trim().is_empty() => match Uuid::parse_str(raw.trim()) {
                    Ok(id) => Some(id),
                    Err(_) => return ("supersedesMemoryId must be a valid UUID".to_owned(), true),
                },
                _ => None,
            };
            let req = gesang_api::ProposeMemoryRequest {
                category,
                scope,
                title: title.to_owned(),
                body: body.to_owned(),
                source_session_id: None,
                supersedes_memory_id,
            };
            match state
                .store
                .propose_memory(owner, source_node_id, &req)
                .await
            {
                Ok(resp) => (
                    format!(
                        "Proposed memory {} (status: candidate). Pending ApprovalFreeze decision: {}",
                        resp.memory.memory_id, resp.decision.decision_id
                    ),
                    false,
                ),
                Err(err) => (format!("memory_propose failed: {err}"), true),
            }
        }
        "lineage_tree" => match state.store.list_lineage_tree(owner).await {
            Ok(docs) if docs.is_empty() => ("No lineage documents found.".to_owned(), false),
            Ok(docs) => {
                let mut out = format!("Lineage tree ({} documents):\n", docs.len());
                for d in docs {
                    let drift_tag = if d.drifted { " [DRIFTED]" } else { "" };
                    let parent = d
                        .parent_doc_id
                        .map(|p| format!(" parent={p}@r{}", d.parent_pinned_revision.unwrap_or(0)))
                        .unwrap_or_default();
                    out.push_str(&format!(
                        "- {} [{}/r{}] {} ({}){}{}\n",
                        d.doc_id,
                        d.kind.as_str(),
                        d.revision,
                        d.slug,
                        d.status.as_str(),
                        parent,
                        drift_tag
                    ));
                }
                (out, false)
            }
            Err(err) => (format!("lineage_tree failed: {err}"), true),
        },
        "lineage_get" => {
            let Some(doc_id) = args
                .get("docId")
                .and_then(Value::as_str)
                .and_then(|s| Uuid::parse_str(s.trim()).ok())
            else {
                return ("lineage_get requires valid UUID docId".to_owned(), true);
            };
            match state.store.get_lineage_doc(owner, doc_id).await {
                Ok(d) => {
                    if let Some(sk) = session_key {
                        let _ = state
                            .store
                            .record_lineage_lease(
                                owner.id,
                                sk,
                                d.doc_id,
                                d.revision,
                                d.parent_doc_id,
                                d.parent_pinned_revision,
                            )
                            .await;
                    }
                    let drift_line = if d.drifted {
                        format!("DRIFTED: {}", d.drift_reasons.join("; "))
                    } else {
                        "aligned".to_owned()
                    };
                    (
                        format!(
                            "# {} ({})\n- docId: {}\n- kind: {}\n- status: {}\n- revision: {}\n- sha256: {}\n- drift: {}\n\n{}",
                            d.title,
                            d.slug,
                            d.doc_id,
                            d.kind.as_str(),
                            d.status.as_str(),
                            d.revision,
                            d.content_sha256,
                            drift_line,
                            d.body_markdown
                        ),
                        false,
                    )
                }
                Err(err) => (format!("lineage_get failed: {err}"), true),
            }
        }
        "lineage_upsert" => {
            let Some(slug) = args.get("slug").and_then(Value::as_str) else {
                return ("lineage_upsert requires 'slug'".to_owned(), true);
            };
            let Some(kind_raw) = args.get("kind").and_then(Value::as_str) else {
                return ("lineage_upsert requires 'kind'".to_owned(), true);
            };
            let Some(kind) = gesang_api::LineageDocKind::parse(kind_raw) else {
                return (
                    "invalid kind; expected one of idea, spec, plan, pr".to_owned(),
                    true,
                );
            };
            let Some(title) = args.get("title").and_then(Value::as_str) else {
                return ("lineage_upsert requires 'title'".to_owned(), true);
            };
            let Some(body_markdown) = args.get("bodyMarkdown").and_then(Value::as_str) else {
                return ("lineage_upsert requires 'bodyMarkdown'".to_owned(), true);
            };
            let parent_doc_id = match args.get("parentDocId").and_then(Value::as_str) {
                Some(raw) if !raw.trim().is_empty() => match Uuid::parse_str(raw.trim()) {
                    Ok(id) => Some(id),
                    Err(_) => return ("parentDocId must be a valid UUID".to_owned(), true),
                },
                _ => None,
            };
            let expected_revision = args.get("expectedRevision").and_then(Value::as_i64);
            let req = gesang_api::UpsertLineageDocRequest {
                slug: slug.to_owned(),
                kind,
                title: title.to_owned(),
                body_markdown: body_markdown.to_owned(),
                parent_doc_id,
                expected_revision,
            };
            match state
                .store
                .upsert_lineage_doc(owner, &req, source_node_id.is_some())
                .await
            {
                Ok((d, _created)) => (
                    format!(
                        "Saved lineage doc {} (slug: {}, kind: {}, status: {}, revision: {}, sha256: {})",
                        d.doc_id,
                        d.slug,
                        d.kind.as_str(),
                        d.status.as_str(),
                        d.revision,
                        d.content_sha256
                    ),
                    false,
                ),
                Err(err) => (format!("lineage_upsert failed: {err}"), true),
            }
        }
        "lineage_check_drift" => {
            let Some(doc_id) = args
                .get("docId")
                .and_then(Value::as_str)
                .and_then(|s| Uuid::parse_str(s.trim()).ok())
            else {
                return (
                    "lineage_check_drift requires valid UUID docId".to_owned(),
                    true,
                );
            };
            match state.store.check_lineage_drift(owner, doc_id).await {
                Ok(report) => {
                    if report.drifted {
                        (
                            format!(
                                "DRIFTED: {} (docId={}, r{}, status={})\nReasons:\n- {}",
                                report.slug,
                                report.doc_id,
                                report.revision,
                                report.status.as_str(),
                                report.reasons.join("\n- ")
                            ),
                            false,
                        )
                    } else {
                        (
                            format!(
                                "ALIGNED: {} (docId={}, r{}, status={}, ancestors={})",
                                report.slug,
                                report.doc_id,
                                report.revision,
                                report.status.as_str(),
                                report.ancestors.len()
                            ),
                            false,
                        )
                    }
                }
                Err(err) => (format!("lineage_check_drift failed: {err}"), true),
            }
        }
        "lineage_propose_freeze" => {
            let Some(doc_id) = args
                .get("docId")
                .and_then(Value::as_str)
                .and_then(|s| Uuid::parse_str(s.trim()).ok())
            else {
                return (
                    "lineage_propose_freeze requires valid UUID docId".to_owned(),
                    true,
                );
            };
            match state
                .store
                .propose_lineage_freeze(owner, source_node_id, doc_id)
                .await
            {
                Ok(resp) => (
                    format!(
                        "Proposed freeze for {} (docId={}, r{}). Pending ApprovalFreeze decision: {}",
                        resp.doc.slug,
                        resp.doc.doc_id,
                        resp.doc.revision,
                        resp.decision.decision_id
                    ),
                    false,
                ),
                Err(err) => (format!("lineage_propose_freeze failed: {err}"), true),
            }
        }
        "lineage_toc" => {
            let Some(doc_id) = args
                .get("docId")
                .and_then(Value::as_str)
                .and_then(|s| Uuid::parse_str(s).ok())
            else {
                return ("lineage_toc requires valid UUID docId".to_owned(), true);
            };
            match state.store.lineage_toc(owner, doc_id, None).await {
                Ok(toc) => {
                    if let Some(sk) = session_key {
                        let _ = state
                            .store
                            .record_lineage_lease(
                                owner.id,
                                sk,
                                toc.doc_id,
                                toc.revision,
                                toc.parent_doc_id,
                                toc.parent_revision,
                            )
                            .await;
                    }
                    let mut out = format!(
                        "# TOC: {} ({}, r{}, ~{} tok)\n",
                        toc.title, toc.slug, toc.revision, toc.total_estimated_tokens
                    );
                    for s in toc.sections {
                        let indent = "  ".repeat(s.heading_level.saturating_sub(1) as usize);
                        out.push_str(&format!(
                            "{indent}- `{}`: {} (L{}-L{}, ~{} tok)\n",
                            s.section_slug, s.title, s.start_line, s.end_line, s.estimated_tokens
                        ));
                    }
                    (out, false)
                }
                Err(err) => (format!("lineage_toc failed: {err}"), true),
            }
        }
        "lineage_read_section" => {
            let Some(doc_id) = args
                .get("docId")
                .and_then(Value::as_str)
                .and_then(|s| Uuid::parse_str(s.trim()).ok())
            else {
                return (
                    "lineage_read_section requires valid UUID docId".to_owned(),
                    true,
                );
            };
            let Some(slug) = args.get("sectionSlug").and_then(Value::as_str) else {
                return (
                    "lineage_read_section requires 'sectionSlug'".to_owned(),
                    true,
                );
            };
            let include_children = args
                .get("includeChildren")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            match state
                .store
                .lineage_read_section(owner, doc_id, slug, include_children, None)
                .await
            {
                Ok(read) => {
                    if let Some(sk) = session_key {
                        let parent_info = state
                            .store
                            .get_lineage_doc(owner, doc_id)
                            .await
                            .ok()
                            .map(|d| (d.parent_doc_id, d.parent_pinned_revision));
                        if let Some((parent_id, parent_rev)) = parent_info {
                            let _ = state
                                .store
                                .record_lineage_lease(
                                    owner.id,
                                    sk,
                                    doc_id,
                                    read.doc_revision,
                                    parent_id,
                                    parent_rev,
                                )
                                .await;
                        }
                    }
                    (
                        format!(
                            "# {} [{}] (r{}, L{}-L{})\n\n{}",
                            read.section.title,
                            read.section.section_slug,
                            read.doc_revision,
                            read.section.start_line,
                            if read.include_children {
                                read.section.subtree_end_line
                            } else {
                                read.section.end_line
                            },
                            read.markdown
                        ),
                        false,
                    )
                }
                Err(err) => (format!("lineage_read_section failed: {err}"), true),
            }
        }
        "lineage_patch_section" => {
            let Some(doc_id) = args
                .get("docId")
                .and_then(Value::as_str)
                .and_then(|s| Uuid::parse_str(s.trim()).ok())
            else {
                return (
                    "lineage_patch_section requires valid UUID docId".to_owned(),
                    true,
                );
            };
            let Some(slug) = args.get("sectionSlug").and_then(Value::as_str) else {
                return (
                    "lineage_patch_section requires 'sectionSlug'".to_owned(),
                    true,
                );
            };
            let Some(expected_revision) = args.get("expectedRevision").and_then(Value::as_i64)
            else {
                return (
                    "lineage_patch_section requires integer 'expectedRevision'".to_owned(),
                    true,
                );
            };
            let Some(content) = args.get("content").and_then(Value::as_str) else {
                return ("lineage_patch_section requires 'content'".to_owned(), true);
            };
            let summary = args.get("summary").and_then(Value::as_str);
            let actor = if source_node_id.is_some() {
                "mcp-node"
            } else {
                "mcp-owner"
            };
            match state
                .store
                .lineage_patch_section(
                    owner,
                    doc_id,
                    slug,
                    expected_revision,
                    content,
                    summary,
                    false,
                    actor,
                    source_node_id.is_some(),
                )
                .await
            {
                Ok(gesang_core::SectionPatchOutcome::Applied(res)) => {
                    let rebased = if res.concurrently_changed_sections.is_empty() {
                        String::new()
                    } else {
                        format!(
                            " (rebased over unrelated changes: {})",
                            res.concurrently_changed_sections.join(", ")
                        )
                    };
                    (
                        format!(
                            "Patched section '{}' in {} ({}, now r{}){rebased}",
                            slug, res.doc.title, res.doc.doc_id, res.doc.revision
                        ),
                        false,
                    )
                }
                Ok(gesang_core::SectionPatchOutcome::Conflict(conflict)) => (
                    format!(
                        "Conflict patching section '{}' (current revision r{}, code {}): {}",
                        slug,
                        conflict.current_revision,
                        conflict.code,
                        conflict.changed_sections.join(", ")
                    ),
                    true,
                ),
                Err(err) => (format!("lineage_patch_section failed: {err}"), true),
            }
        }
        "lineage_diff" => {
            let Some(doc_id) = args
                .get("docId")
                .and_then(Value::as_str)
                .and_then(|s| Uuid::parse_str(s.trim()).ok())
            else {
                return ("lineage_diff requires valid UUID docId".to_owned(), true);
            };
            let Some(from_revision) = args.get("fromRevision").and_then(Value::as_i64) else {
                return (
                    "lineage_diff requires integer 'fromRevision'".to_owned(),
                    true,
                );
            };
            let acknowledge = args
                .get("acknowledge")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            match state
                .store
                .lineage_diff_revisions(owner, doc_id, from_revision, None)
                .await
            {
                Ok(diff) => {
                    if acknowledge && let Some(sk) = session_key {
                        let parent_info = state
                            .store
                            .get_lineage_doc(owner, doc_id)
                            .await
                            .ok()
                            .map(|d| (d.parent_doc_id, d.parent_pinned_revision));
                        if let Some((parent_id, parent_rev)) = parent_info {
                            let _ = state
                                .store
                                .record_lineage_lease(
                                    owner.id,
                                    sk,
                                    doc_id,
                                    diff.to_revision,
                                    parent_id,
                                    parent_rev,
                                )
                                .await;
                        }
                    }
                    if !diff.has_changes {
                        return (
                            format!(
                                "No changes between r{} and r{} for {}.",
                                diff.from_revision, diff.to_revision, diff.slug
                            ),
                            false,
                        );
                    }
                    let mut out = format!(
                        "# Diff for {} (r{} -> r{})\n",
                        diff.slug, diff.from_revision, diff.to_revision
                    );
                    if !diff.added_sections.is_empty() {
                        out.push_str("\nAdded sections:\n");
                        for s in diff.added_sections {
                            out.push_str(&format!("- {} ({})\n", s.title, s.section_slug));
                        }
                    }
                    if !diff.removed_sections.is_empty() {
                        out.push_str("\nRemoved sections:\n");
                        for s in diff.removed_sections {
                            out.push_str(&format!("- {} ({})\n", s.title, s.section_slug));
                        }
                    }
                    for m in diff.modified_sections {
                        out.push_str(&format!(
                            "\n## Modified: {} ({})\n```diff\n{}\n```\n",
                            m.title, m.section_slug, m.unified_diff
                        ));
                    }
                    (out, false)
                }
                Err(err) => (format!("lineage_diff failed: {err}"), true),
            }
        }
        other => (format!("unknown tool: {other}"), true),
    }
}

async fn upload_web_bundle(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiFailure> {
    let owner = state.authenticate_owner_write(&headers).await?;
    if let Some(resp) = crate::biometric_auth::enforce_step_up(
        &state.store,
        owner.id,
        &headers,
        "security_settings",
    )
    .await
    {
        return Ok(resp);
    }
    if body.is_empty() || body.len() > MAX_WEB_BUNDLE_BYTES {
        return Err(ApiFailure::invalid());
    }
    let expected_sha = headers
        .get(SHA256_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_ascii_lowercase())
        .ok_or_else(ApiFailure::invalid)?;
    let actual_sha = sha256_hex(&body);
    if actual_sha != expected_sha {
        return Err(ApiFailure::invalid());
    }
    let Some(base_dir) = state.web_bundle_dir.clone() else {
        return Err(ApiFailure::unavailable());
    };
    let build_id = format!("hot-{}", &actual_sha[..12]);
    let staging_dir = base_dir.join(format!("staging-{build_id}"));
    let current_dir = base_dir.join("current");
    let raw_bytes = body.to_vec();
    let expected_id = build_id.clone();
    let sha_copy = actual_sha.clone();

    tokio::task::spawn_blocking(move || -> Result<(), String> {
        std::fs::create_dir_all(&staging_dir).map_err(|e| e.to_string())?;
        let gz = GzDecoder::new(raw_bytes.as_slice());
        let mut archive = Archive::new(gz);
        for entry in archive.entries().map_err(|e| e.to_string())? {
            let mut entry = entry.map_err(|e| e.to_string())?;
            let path = entry.path().map_err(|e| e.to_string())?.to_path_buf();
            if path.components().any(|c| {
                matches!(
                    c,
                    Component::ParentDir | Component::RootDir | Component::Prefix(_)
                )
            }) {
                return Err("path traversal detected in web bundle".to_owned());
            }
            let dest = staging_dir.join(&path);
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            if entry.header().entry_type().is_file() {
                let mut data = Vec::new();
                entry.read_to_end(&mut data).map_err(|e| e.to_string())?;
                std::fs::write(&dest, data).map_err(|e| e.to_string())?;
            }
        }
        if !staging_dir.join("index.html").is_file() {
            return Err("web bundle missing index.html".to_owned());
        }
        let manifest = json!({ "uiBuildId": expected_id, "sha256": sha_copy });
        std::fs::write(
            staging_dir.join("manifest.json"),
            serde_json::to_vec_pretty(&manifest).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        if current_dir.exists() {
            let prev = base_dir.join(format!("prev-{}", Uuid::new_v4().simple()));
            let _ = std::fs::rename(&current_dir, &prev);
        }
        std::fs::rename(&staging_dir, &current_dir).map_err(|e| e.to_string())?;
        Ok(())
    })
    .await
    .map_err(|_| ApiFailure::unavailable())?
    .map_err(|_| ApiFailure::invalid())?;

    if let Ok(mut guard) = state.active_ui_build_id.write() {
        *guard = build_id.clone();
    }
    state.hub_sse.publish(
        owner.id,
        HubSseEventKind::UiReloadAvailable,
        None,
        json!({ "uiBuildId": build_id, "sha256": actual_sha }),
    );
    Ok((
        StatusCode::OK,
        Json(json!({ "ok": true, "uiBuildId": build_id, "sha256": actual_sha })),
    )
        .into_response())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Helper reading optional hot web bundle build ID from `<dir>/current/manifest.json`.
#[allow(dead_code)]
pub(crate) fn read_hot_bundle_build_id(dir: &Path) -> Option<String> {
    let manifest_path: PathBuf = dir.join("current").join("manifest.json");
    let raw = std::fs::read(manifest_path).ok()?;
    let val: Value = serde_json::from_slice(&raw).ok()?;
    val.get("uiBuildId")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
}
