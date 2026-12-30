//! Loopback-only HTTP hook server authenticated via constant-time `X-Gesang-Hook-Token`.

use std::{net::SocketAddr, path::Path, sync::Arc};

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::post,
};
use serde_json::{Value, json};
use tokio::{net::TcpListener, sync::Notify};
use zeroize::Zeroizing;

use crate::{
    claude::ClaudeAdapter,
    credentials::{HookEndpoint, constant_time_eq, generate_hex_token, save_hook_endpoint},
    error::{NodeError, Result},
};

const MAX_HOOK_BODY_BYTES: usize = 2 * 1024 * 1024;
const HOOK_TOKEN_HEADER: &str = "x-gesang-hook-token";

#[derive(Clone)]
struct HookServerState {
    token: Zeroizing<String>,
    claude: Option<Arc<ClaudeAdapter>>,
    orca_refresh: Arc<Notify>,
}

/// Running loopback hook server bound strictly to `127.0.0.1`.
#[derive(Debug)]
pub struct HookServer {
    /// Bound `127.0.0.1:<port>` address.
    pub addr: SocketAddr,
    /// Random secret token required on `X-Gesang-Hook-Token`.
    pub token: Zeroizing<String>,
}

/// Starts the loopback hook server on `127.0.0.1:<port>` and writes `<state_dir>/hook-endpoint.json`.
pub async fn start_hook_server(
    state_dir: &Path,
    port: u16,
    claude: Option<Arc<ClaudeAdapter>>,
    orca_refresh: Arc<Notify>,
) -> Result<HookServer> {
    let token = generate_hex_token()?;
    let listener = TcpListener::bind(("127.0.0.1", port))
        .await
        .map_err(|source| NodeError::Io {
            path: state_dir.to_path_buf(),
            source,
        })?;
    let addr = listener.local_addr().map_err(|source| NodeError::Io {
        path: state_dir.to_path_buf(),
        source,
    })?;
    save_hook_endpoint(
        state_dir,
        &HookEndpoint {
            port: addr.port(),
            token: token.clone(),
        },
    )?;

    let state = HookServerState {
        token: token.clone(),
        claude,
        orca_refresh,
    };
    let app = Router::new()
        .route("/hook/claude/lifecycle", post(claude_lifecycle))
        .route("/hook/claude/permission-request", post(claude_permission))
        .route("/hook/orca/status", post(orca_status))
        .layer(DefaultBodyLimit::max(MAX_HOOK_BODY_BYTES))
        .with_state(state);

    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    Ok(HookServer { addr, token })
}

fn verify_hook_token(headers: &HeaderMap, expected: &str) -> bool {
    let Some(supplied) = headers.get(HOOK_TOKEN_HEADER).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    constant_time_eq(supplied.as_bytes(), expected.as_bytes())
}

async fn claude_lifecycle(
    State(state): State<HookServerState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if !verify_hook_token(&headers, &state.token) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "unauthorized" })),
        );
    }
    let response = match &state.claude {
        Some(claude) => claude.handle_lifecycle(body).await,
        None => json!({}),
    };
    (StatusCode::OK, Json(response))
}

async fn claude_permission(
    State(state): State<HookServerState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if !verify_hook_token(&headers, &state.token) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "unauthorized" })),
        );
    }
    let response = match &state.claude {
        Some(claude) => claude.handle_permission_request(body).await,
        None => json!({}),
    };
    (StatusCode::OK, Json(response))
}

async fn orca_status(
    State(state): State<HookServerState>,
    headers: HeaderMap,
    Json(_body): Json<Value>,
) -> impl IntoResponse {
    if !verify_hook_token(&headers, &state.token) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "unauthorized" })),
        );
    }
    state.orca_refresh.notify_one();
    (StatusCode::OK, Json(json!({ "ok": true })))
}
