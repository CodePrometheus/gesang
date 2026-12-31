//! Loopback-only HTTP hook server authenticated via constant-time `X-Gesang-Hook-Token`.

use std::{
    net::SocketAddr,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::post,
};
use serde_json::{Value, json};
use tokio::{
    net::TcpListener,
    sync::{Notify, watch},
};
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
    in_flight: Arc<AtomicUsize>,
}

struct InFlightGuard(Arc<AtomicUsize>);

impl InFlightGuard {
    fn enter(counter: &Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::AcqRel);
        Self(Arc::clone(counter))
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Running loopback hook server bound strictly to `127.0.0.1`.
#[derive(Debug)]
pub struct HookServer {
    /// Bound `127.0.0.1:<port>` address.
    pub addr: SocketAddr,
    /// Random secret token required on `X-Gesang-Hook-Token`.
    pub token: Zeroizing<String>,
    in_flight: Arc<AtomicUsize>,
    shutdown_tx: watch::Sender<bool>,
}

impl HookServer {
    /// Signals shutdown and waits up to `timeout` for in-flight hook requests to finish.
    pub async fn drain_and_stop(&self, timeout: Duration) {
        let _ = self.shutdown_tx.send(true);
        let deadline = tokio::time::Instant::now() + timeout;
        while self.in_flight.load(Ordering::Acquire) > 0 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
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

    let in_flight = Arc::new(AtomicUsize::new(0));
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    let state = HookServerState {
        token: token.clone(),
        claude,
        orca_refresh,
        in_flight: Arc::clone(&in_flight),
    };
    let app = Router::new()
        .route("/hook/claude/lifecycle", post(claude_lifecycle))
        .route("/hook/claude/permission-request", post(claude_permission))
        .route("/hook/orca/status", post(orca_status))
        .layer(DefaultBodyLimit::max(MAX_HOOK_BODY_BYTES))
        .with_state(state);

    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = shutdown_rx.changed().await;
            })
            .await;
    });

    Ok(HookServer {
        addr,
        token,
        in_flight,
        shutdown_tx,
    })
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
    let _guard = InFlightGuard::enter(&state.in_flight);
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
    let _guard = InFlightGuard::enter(&state.in_flight);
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
