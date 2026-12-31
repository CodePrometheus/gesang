//! Self-hosted OTA release mirror, version discovery, and remote node upgrade dispatch.

use std::path::{Path, PathBuf};

use axum::{
    Json, Router,
    body::Body,
    extract::{Path as AxumPath, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse as _, Response},
    routing::{get, post},
};
use gesang_api::{
    HubSseEventKind, HubVersionResponse, NodeOs, NodeTunnelServerFrame,
    NodeUpgradeDispatchResponse, NodeUpgradeRequest, ReleaseArtifactEntry, ReleaseManifest,
};
use gesang_core::Error as CoreError;
use uuid::Uuid;

use crate::{multi_host::MultiHostState, routes::ApiFailure};

const HUB_PROTOCOL_VERSION: u32 = 1;
const SHA256_HEADER: &str = "x-gesang-sha256";

pub(crate) fn router(state: MultiHostState) -> Router {
    Router::new()
        .route("/v1/version", get(get_version))
        .route("/v1/releases/manifest", get(get_manifest))
        .route(
            "/v1/releases/download/{artifact_name}",
            get(download_artifact),
        )
        .route("/v1/nodes/upgrade-all", post(upgrade_all_nodes))
        .route("/v1/nodes/{node_id}/upgrade", post(upgrade_single_node))
        .with_state(state)
}

fn load_manifest(releases_dir: Option<&Path>) -> ReleaseManifest {
    let Some(dir) = releases_dir else {
        return ReleaseManifest::default();
    };
    let path = dir.join("manifest.json");
    let Ok(bytes) = std::fs::read(path) else {
        return ReleaseManifest::default();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

fn is_safe_artifact_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains("..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
}

async fn is_authenticated_owner_or_node(state: &MultiHostState, headers: &HeaderMap) -> bool {
    if state.authenticate_owner(headers).await.is_ok() {
        return true;
    }
    if let Some(auth_val) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        && let Some(token) = auth_val.strip_prefix("Bearer ")
        && state.store.authenticate_node(token.trim()).await.is_ok()
    {
        return true;
    }
    false
}

async fn get_version(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
) -> Json<HubVersionResponse> {
    let base = HubVersionResponse {
        server_version: env!("CARGO_PKG_VERSION").to_owned(),
        protocol_version: HUB_PROTOCOL_VERSION,
        ui_build_id: state.ui_build_id.clone(),
        latest_node_version: None,
        android_latest_version_code: None,
        android_latest_version_name: None,
        android_apk_sha256: None,
        android_apk_download_path: None,
        release_notes: None,
    };

    if !is_authenticated_owner_or_node(&state, &headers).await {
        return Json(base);
    }

    let manifest = load_manifest(state.releases_dir.as_deref());
    let latest_node_version = (!manifest.version.trim().is_empty())
        .then(|| manifest.version.clone())
        .or_else(|| {
            manifest
                .artifacts
                .iter()
                .find(|a| {
                    a.target
                        .as_deref()
                        .is_some_and(|t| t != "android-nogms-apk")
                })
                .map(|a| a.version.clone())
        });
    let apk_entry = manifest
        .artifacts
        .iter()
        .find(|a| a.target.as_deref() == Some("android-nogms-apk"));

    Json(HubVersionResponse {
        latest_node_version,
        android_latest_version_code: manifest.android_version_code,
        android_latest_version_name: apk_entry.map(|a| a.version.clone()),
        android_apk_sha256: apk_entry.map(|a| a.sha256.clone()),
        android_apk_download_path: apk_entry.map(|a| format!("/v1/releases/download/{}", a.name)),
        release_notes: manifest.release_notes,
        ..base
    })
}

async fn get_manifest(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
) -> Result<Json<ReleaseManifest>, ApiFailure> {
    if !is_authenticated_owner_or_node(&state, &headers).await {
        return Err(ApiFailure::unauthorized());
    }
    Ok(Json(load_manifest(state.releases_dir.as_deref())))
}

async fn download_artifact(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    AxumPath(artifact_name): AxumPath<String>,
) -> Result<Response, ApiFailure> {
    if !is_authenticated_owner_or_node(&state, &headers).await {
        return Err(ApiFailure::unauthorized());
    }
    if !is_safe_artifact_name(&artifact_name) {
        return Err(ApiFailure::from(CoreError::InvalidCommand(
            "invalid artifact name".into(),
        )));
    }
    let Some(releases_dir) = state.releases_dir.as_deref() else {
        return Err(ApiFailure::from(CoreError::NotFound));
    };
    let manifest = load_manifest(Some(releases_dir));
    let Some(entry) = manifest.artifacts.iter().find(|a| a.name == artifact_name) else {
        return Err(ApiFailure::from(CoreError::NotFound));
    };

    let full_path: PathBuf = releases_dir.join(&artifact_name);
    let canonical_dir = std::fs::canonicalize(releases_dir).map_err(|_| CoreError::NotFound)?;
    let canonical_file = std::fs::canonicalize(&full_path).map_err(|_| CoreError::NotFound)?;
    if !canonical_file.starts_with(&canonical_dir) {
        return Err(ApiFailure::from(CoreError::Forbidden));
    }
    let bytes = tokio::fs::read(&canonical_file)
        .await
        .map_err(|_| CoreError::NotFound)?;

    let mut resp = Response::new(Body::from(bytes.clone()));
    *resp.status_mut() = StatusCode::OK;
    let resp_headers = resp.headers_mut();
    let content_type = if artifact_name.ends_with(".apk") {
        "application/vnd.android.package-archive"
    } else if artifact_name.ends_with(".tar.gz") || artifact_name.ends_with(".tgz") {
        "application/gzip"
    } else {
        "application/octet-stream"
    };
    resp_headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    if let Ok(len_val) = HeaderValue::from_str(&bytes.len().to_string()) {
        resp_headers.insert(header::CONTENT_LENGTH, len_val);
    }
    if let Ok(sha_val) = HeaderValue::from_str(&entry.sha256) {
        resp_headers.insert(header::HeaderName::from_static(SHA256_HEADER), sha_val);
    }
    resp_headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    Ok(resp)
}

fn match_artifact_for_node<'a>(
    manifest: &'a ReleaseManifest,
    target_triple: Option<&str>,
    os: NodeOs,
) -> Option<&'a ReleaseArtifactEntry> {
    if let Some(triple) = target_triple.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(exact) = manifest
            .artifacts
            .iter()
            .find(|a| a.target.as_deref() == Some(triple))
        {
            return Some(exact);
        }
        // Match musl/gnu Linux smoothly.
        if let Some(arch) = triple.split('-').next()
            && triple.contains("linux")
            && let Some(linux_match) = manifest.artifacts.iter().find(|a| {
                a.target.as_deref().is_some_and(|t| {
                    t.starts_with(arch)
                        && t.contains("linux")
                        && (t.contains("musl") || t.contains("gnu"))
                })
            })
        {
            return Some(linux_match);
        }
    }
    let os_hint = match os {
        NodeOs::Macos => "apple-darwin",
        NodeOs::Linux => "linux",
    };
    manifest
        .artifacts
        .iter()
        .find(|a| a.target.as_deref().is_some_and(|t| t.contains(os_hint)))
}

async fn upgrade_single_node(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    AxumPath(node_id): AxumPath<Uuid>,
    body: Option<Json<NodeUpgradeRequest>>,
) -> Response {
    let owner = match state.authenticate_owner(&headers).await {
        Ok(o) => o,
        Err(e) => return e.into_response(),
    };
    let scope = format!("node_upgrade:{node_id}");
    if let Some(resp) =
        crate::biometric_auth::enforce_step_up(&state.store, owner.id, &headers, &scope).await
    {
        return resp;
    }
    let node = match state.store.get_node(&owner, node_id).await {
        Ok(n) => n,
        Err(e) => return ApiFailure::from(e).into_response(),
    };
    let manifest = load_manifest(state.releases_dir.as_deref());
    let Some(artifact) = match_artifact_for_node(&manifest, node.target_triple.as_deref(), node.os)
    else {
        return ApiFailure::from(CoreError::NotFound).into_response();
    };
    let target_version = body
        .and_then(|b| b.0.target_version)
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| artifact.version.clone());

    let Some(conn) = state.registry.get_for_owner(owner.id, node.node_id) else {
        return ApiFailure::conflict().into_response();
    };
    let frame = NodeTunnelServerFrame::UpgradeNode {
        target_version: target_version.clone(),
        download_path: format!("/v1/releases/download/{}", artifact.name),
        sha256: artifact.sha256.clone(),
    };
    if conn.tx.try_send(frame).is_err() {
        return ApiFailure::conflict().into_response();
    }
    let _ = state
        .store
        .set_node_upgrade_status(&owner, node.node_id, Some("dispatched"))
        .await;
    state.hub_sse.publish(
        owner.id,
        HubSseEventKind::NodeUpdated,
        Some(node.node_id),
        serde_json::json!({
            "nodeId": node.node_id,
            "upgradeStatus": "dispatched",
            "targetVersion": target_version,
        }),
    );

    (
        StatusCode::ACCEPTED,
        Json(NodeUpgradeDispatchResponse {
            dispatched_node_ids: vec![node.node_id],
            target_version,
        }),
    )
        .into_response()
}

async fn upgrade_all_nodes(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    body: Option<Json<NodeUpgradeRequest>>,
) -> Response {
    let owner = match state.authenticate_owner(&headers).await {
        Ok(o) => o,
        Err(e) => return e.into_response(),
    };
    if let Some(resp) =
        crate::biometric_auth::enforce_step_up(&state.store, owner.id, &headers, "node_upgrade:all")
            .await
    {
        return resp;
    }
    let nodes = match state.store.list_nodes(&owner).await {
        Ok(n) => n,
        Err(e) => return ApiFailure::from(e).into_response(),
    };
    let manifest = load_manifest(state.releases_dir.as_deref());
    let requested_version = body
        .and_then(|b| b.0.target_version)
        .filter(|v| !v.trim().is_empty());
    let mut dispatched_node_ids = Vec::new();
    let mut resolved_version = requested_version
        .clone()
        .unwrap_or_else(|| manifest.version.clone());

    for node in nodes {
        let Some(artifact) =
            match_artifact_for_node(&manifest, node.target_triple.as_deref(), node.os)
        else {
            continue;
        };
        let target_version = requested_version
            .clone()
            .unwrap_or_else(|| artifact.version.clone());
        if node.version == target_version {
            continue;
        }
        let Some(conn) = state.registry.get_for_owner(owner.id, node.node_id) else {
            continue;
        };
        let frame = NodeTunnelServerFrame::UpgradeNode {
            target_version: target_version.clone(),
            download_path: format!("/v1/releases/download/{}", artifact.name),
            sha256: artifact.sha256.clone(),
        };
        if conn.tx.try_send(frame).is_ok() {
            resolved_version = target_version.clone();
            dispatched_node_ids.push(node.node_id);
            let _ = state
                .store
                .set_node_upgrade_status(&owner, node.node_id, Some("dispatched"))
                .await;
            state.hub_sse.publish(
                owner.id,
                HubSseEventKind::NodeUpdated,
                Some(node.node_id),
                serde_json::json!({
                    "nodeId": node.node_id,
                    "upgradeStatus": "dispatched",
                    "targetVersion": target_version,
                }),
            );
        }
    }

    (
        StatusCode::ACCEPTED,
        Json(NodeUpgradeDispatchResponse {
            dispatched_node_ids,
            target_version: resolved_version,
        }),
    )
        .into_response()
}
