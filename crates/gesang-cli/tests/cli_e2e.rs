//! End-to-end tests invoking the compiled `gesang` binary.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{
    fs,
    io::{BufRead as _, BufReader},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Json, Router,
    body::Body,
    extract::{Path as AxumPath, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::new_v4()));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn gesang_bin() -> &'static str {
    env!("CARGO_BIN_EXE_gesang")
}

fn run_gesang(args: &[&str]) -> std::process::Output {
    Command::new(gesang_bin())
        .args(args)
        .output()
        .expect("failed to execute gesang binary")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn full_server_and_cli_lifecycle_e2e() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let tmp = TempDir::new("gesang-cli-e2e");
    let data_dir = tmp.path().join("data");
    let web_dir = tmp.path().join("web");
    let client_cfg = tmp.path().join("client.toml");
    fs::create_dir_all(&web_dir).unwrap();
    fs::write(
        web_dir.join("index.html"),
        "<!doctype html><html><body>Gesang PWA</body></html>",
    )
    .unwrap();
    fs::write(
        web_dir.join("manifest.webmanifest"),
        r#"{"name":"gesang","short_name":"gesang"}"#,
    )
    .unwrap();

    // 1. gesang init
    let init_out = run_gesang(&[
        "init",
        "--data-dir",
        data_dir.to_str().unwrap(),
        "--driver",
        "local",
    ]);
    assert!(
        init_out.status.success(),
        "init failed: {}",
        String::from_utf8_lossy(&init_out.stderr)
    );
    let config_path = data_dir.join("gesang.toml");
    let token_path = data_dir.join("keys/owner.token");
    assert!(config_path.is_file());
    assert!(token_path.is_file());

    // 2. gesang doctor --json
    let doctor_out = run_gesang(&[
        "doctor",
        "--config",
        config_path.to_str().unwrap(),
        "--json",
    ]);
    assert!(
        doctor_out.status.success(),
        "doctor failed: {}",
        String::from_utf8_lossy(&doctor_out.stderr)
    );
    let checks: Vec<Value> = serde_json::from_slice(&doctor_out.stdout).unwrap();
    assert!(
        checks
            .iter()
            .any(|c| c["name"] == "database" && c["status"] == "pass")
    );
    assert!(
        checks
            .iter()
            .any(|c| c["name"] == "runtime_capabilities" && c["status"] == "pass")
    );

    // 3. Start gesang serve in background on 127.0.0.1:0
    let mut child = Command::new(gesang_bin())
        .args([
            "serve",
            "--config",
            config_path.to_str().unwrap(),
            "--bind",
            "127.0.0.1:0",
            "--web-dir",
            web_dir.to_str().unwrap(),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn gesang serve");

    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let mut first_line = String::new();
    reader.read_line(&mut first_line).unwrap();
    let endpoint = first_line
        .trim()
        .strip_prefix("listening on ")
        .expect("expected listening address line")
        .to_owned();

    // 4. gesang login
    let login_out = run_gesang(&[
        "--client-config",
        client_cfg.to_str().unwrap(),
        "login",
        "--endpoint",
        &endpoint,
        "--profile",
        "e2e",
        "--token-file",
        token_path.to_str().unwrap(),
    ]);
    assert!(
        login_out.status.success(),
        "login failed: {}",
        String::from_utf8_lossy(&login_out.stderr)
    );
    let saved_cfg = fs::read_to_string(&client_cfg).unwrap();
    let raw_token = fs::read_to_string(&token_path).unwrap();
    assert!(
        !saved_cfg.contains(raw_token.trim()),
        "client config must not store plaintext bearer token"
    );

    // 5. Real HTTP verification: discovery, OpenAPI 3.1, static PWA, SPA fallback, traversal block
    let http = reqwest::Client::new();
    let well_known: Value = http
        .get(format!("{endpoint}/.well-known/gesang-configuration"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(well_known["apiVersion"], 1);

    let openapi: Value = http
        .get(format!("{endpoint}/v1/openapi.json"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(openapi["openapi"], "3.1.0");
    assert!(openapi["paths"]["/v1/self"].is_object());

    let pwa_resp = http.get(format!("{endpoint}/")).send().await.unwrap();
    assert_eq!(pwa_resp.status(), StatusCode::OK);
    assert_eq!(
        pwa_resp.headers().get(header::CACHE_CONTROL).unwrap(),
        "no-store"
    );
    assert!(pwa_resp.text().await.unwrap().contains("Gesang PWA"));

    let spa_resp = http
        .get(format!("{endpoint}/goals/123"))
        .send()
        .await
        .unwrap();
    assert_eq!(spa_resp.status(), StatusCode::OK);
    assert!(spa_resp.text().await.unwrap().contains("Gesang PWA"));

    let traversal_resp = http
        .get(format!("{endpoint}/../Cargo.toml"))
        .send()
        .await
        .unwrap();
    assert_eq!(traversal_resp.status(), StatusCode::NOT_FOUND);

    // 6. Schedule add / list / rm
    let sched_add = run_gesang(&[
        "--client-config",
        client_cfg.to_str().unwrap(),
        "schedule",
        "add",
        "--name",
        "nightly",
        "--every-ms",
        "60000",
        "--prompt",
        "Run audit",
        "--json",
    ]);
    assert!(
        sched_add.status.success(),
        "schedule add failed: {}",
        String::from_utf8_lossy(&sched_add.stderr)
    );
    let sched_json: Value = serde_json::from_slice(&sched_add.stdout).unwrap();
    let sched_id = sched_json["id"].as_str().unwrap().to_owned();

    let sched_list = run_gesang(&[
        "--client-config",
        client_cfg.to_str().unwrap(),
        "schedule",
        "list",
        "--json",
    ]);
    assert!(sched_list.status.success());
    let scheds: Vec<Value> = serde_json::from_slice(&sched_list.stdout).unwrap();
    assert_eq!(scheds.len(), 1);
    assert_eq!(scheds[0]["id"], sched_id);

    let sched_rm = run_gesang(&[
        "--client-config",
        client_cfg.to_str().unwrap(),
        "schedule",
        "rm",
        &sched_id,
    ]);
    assert!(sched_rm.status.success());

    // 7. Webhook add / list / rm
    let hook_add = run_gesang(&[
        "--client-config",
        client_cfg.to_str().unwrap(),
        "webhook",
        "add",
        "--name",
        "ci-hook",
        "--secret",
        "super-secret-value",
        "--header",
        "X-Event=workflow_run",
        "--json-eq",
        "action=completed",
        "--json-exists",
        "repository",
        "--prompt",
        "Inspect CI",
        "--json",
    ]);
    assert!(
        hook_add.status.success(),
        "webhook add failed: {}",
        String::from_utf8_lossy(&hook_add.stderr)
    );
    let hook_json: Value = serde_json::from_slice(&hook_add.stdout).unwrap();
    let hook_id = hook_json["id"].as_str().unwrap().to_owned();

    let hook_list = run_gesang(&[
        "--client-config",
        client_cfg.to_str().unwrap(),
        "webhook",
        "list",
        "--json",
    ]);
    assert!(hook_list.status.success());
    let hooks: Vec<Value> = serde_json::from_slice(&hook_list.stdout).unwrap();
    assert_eq!(hooks.len(), 1);

    let hook_rm = run_gesang(&[
        "--client-config",
        client_cfg.to_str().unwrap(),
        "webhook",
        "rm",
        &hook_id,
    ]);
    assert!(hook_rm.status.success());

    // 8. gesang run (idempotent requestId persisted in SQLite)
    let run_out = run_gesang(&[
        "--client-config",
        client_cfg.to_str().unwrap(),
        "run",
        "Verify workspace health",
        "--json",
    ]);
    assert!(
        run_out.status.success(),
        "run failed: {}",
        String::from_utf8_lossy(&run_out.stderr)
    );
    let run_json: Value = serde_json::from_slice(&run_out.stdout).unwrap();
    assert!(Uuid::parse_str(run_json["requestId"].as_str().unwrap()).is_ok());
    assert_eq!(run_json["state"], "pending");

    // 9. Verify real SSE endpoint responds 200 text/event-stream
    let agent_id = run_json["agentId"].as_str().unwrap();
    let sse_resp = http
        .get(format!("{endpoint}/v1/agents/{agent_id}/events"))
        .bearer_auth(raw_token.trim())
        .timeout(Duration::from_secs(2))
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);
    assert!(
        sse_resp
            .headers()
            .get(header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap()
            .contains("text/event-stream")
    );
    drop(sse_resp);

    // 10. Graceful shutdown via SIGTERM
    #[cfg(unix)]
    {
        let pid = child.id().to_string();
        let kill_status = Command::new("kill").args(["-TERM", &pid]).status().unwrap();
        assert!(kill_status.success());
    }
    #[cfg(not(unix))]
    {
        let _ = child.kill();
    }
    let exit_status = child.wait().unwrap();
    assert!(
        exit_status.success(),
        "gesang serve did not exit cleanly on SIGTERM: {exit_status:?}"
    );
}

#[derive(Clone)]
struct MockServerState {
    agent_id: Uuid,
    owner_id: Uuid,
    artifact_id: Uuid,
    seen_last_event_id: Arc<Mutex<Option<String>>>,
    artifact_bytes: Vec<u8>,
    artifact_sha256: String,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_ps_attach_logs_pull_evolve_against_openapi_server() {
    let tmp = TempDir::new("gesang-cli-remote");
    let client_cfg = tmp.path().join("client.toml");
    let token_file = tmp.path().join("owner.token");
    let pull_dir = tmp.path().join("pulled");
    fs::write(&token_file, "e2e-test-bearer-token\n").unwrap();

    let artifact_bytes = b"verified artifact payload\n".to_vec();
    let digest = Sha256::digest(&artifact_bytes);
    let mut artifact_sha256 = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut artifact_sha256, "{byte:02x}");
    }

    let artifact_id = Uuid::new_v4();
    let state = MockServerState {
        agent_id: Uuid::new_v4(),
        owner_id: Uuid::new_v4(),
        artifact_id,
        seen_last_event_id: Arc::new(Mutex::new(None)),
        artifact_bytes,
        artifact_sha256,
    };

    let router = Router::new()
        .route(
            "/.well-known/gesang-configuration",
            get(|| async {
                Json(json!({
                    "apiVersion": 1,
                    "issuer": "http://127.0.0.1",
                    "authorizationEndpoint": "http://127.0.0.1/auth",
                    "tokenEndpoint": "http://127.0.0.1/token",
                    "clientId": "gesang-cli",
                    "redirectUri": "dev.gesang.app:/oauth/callback",
                    "scopes": ["offline_access"]
                }))
            }),
        )
        .route(
            "/v1/self",
            get(|State(s): State<MockServerState>| async move {
                Json(json!({
                    "ownerId": s.owner_id,
                    "agent": {
                        "id": s.agent_id,
                        "ownerId": s.owner_id,
                        "engine": "chopin",
                        "createdAt": "2026-12-09T00:00:00Z"
                    },
                    "grant": {
                        "id": Uuid::new_v4(),
                        "agentId": s.agent_id,
                        "purpose": "task",
                        "version": 1,
                        "mode": "full_access",
                        "scopes": [],
                        "revokedAt": null
                    }
                }))
            }),
        )
        .route(
            "/v1/agents/{agent_id}/goals",
            get(|| async {
                Json(json!({
                    "goals": [{
                        "goalId": "goal-1",
                        "conversationId": 1,
                        "version": 2,
                        "status": "completed",
                        "objective": "Run diagnostics",
                        "completionCriteria": [],
                        "grant": { "id": Uuid::new_v4().to_string(), "version": 1 },
                        "createdAt": 1733700000000.0,
                        "updatedAt": 1733700000000.0,
                        "result": {
                            "summary": "All green",
                            "evidence": [],
                            "verifiedAt": 1733700000000.0
                        }
                    }],
                    "cursor": null
                }))
            }),
        )
        .route(
            "/v1/agents/{agent_id}/events",
            get(
                |State(s): State<MockServerState>, headers: HeaderMap| async move {
                    if let Some(id) = headers.get("last-event-id").and_then(|v| v.to_str().ok()) {
                        *s.seen_last_event_id.lock().unwrap() = Some(id.to_owned());
                    }
                    let event = json!({
                        "id": 9,
                        "kind": "snapshot",
                        "goalId": "goal-1",
                        "state": { "status": "completed" }
                    });
                    let body = format!("id: 9\ndata: {event}\n\n");
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "text/event-stream")
                        .body(Body::from(body))
                        .unwrap()
                },
            ),
        )
        .route(
            "/v1/agents/{agent_id}/goals/{goal_id}/conversation",
            get(|| async {
                Json(json!({
                    "view": {
                        "conversation": { "id": 1 },
                        "entries": [],
                        "docs": {}
                    },
                    "mode": "read",
                    "name": "Goal 1",
                    "submissions": {},
                    "running": null
                }))
            }),
        )
        .route(
            "/v1/agents/{agent_id}/goals/{goal_id}/artifacts",
            get(|State(s): State<MockServerState>| async move {
                Json(json!({
                    "artifacts": [{
                        "artifactId": s.artifact_id,
                        "goalId": "goal-1",
                        "operationId": Uuid::new_v4(),
                        "name": "summary.txt",
                        "sha256": s.artifact_sha256,
                        "sizeBytes": s.artifact_bytes.len()
                    }]
                }))
            }),
        )
        .route(
            "/v1/agents/{agent_id}/goals/{goal_id}/artifacts/{artifact_id}",
            get(
                |State(s): State<MockServerState>,
                 AxumPath((_, _, _)): AxumPath<(Uuid, String, String)>| async move {
                    (StatusCode::OK, s.artifact_bytes).into_response()
                },
            ),
        )
        .route(
            "/v1/agents/{agent_id}/rsi/standing",
            get(|| async {
                Json(json!({
                    "version": 3,
                    "inUse": 1,
                    "archived": 0,
                    "kinds": 2,
                    "recurring": 1,
                    "shelved": 0,
                    "corrections": 1,
                    "held": 0,
                    "spentUsd": 0.12
                }))
            }),
        )
        .route(
            "/v1/agents/{agent_id}/rsi/changes",
            get(|| async { Json(json!([])) }),
        )
        .route(
            "/v1/agents/{agent_id}/rsi/corrections",
            get(|| async { Json(json!([])) }),
        )
        .route(
            "/v1/agents/{agent_id}/rsi/held",
            get(|| async { Json(json!([])) }),
        )
        .route(
            "/v1/agents/{agent_id}/rsi/settings",
            get(|| async {
                Json(json!({
                    "weeklyBudgetUsd": 5.0,
                    "regularModel": null,
                    "strongModel": null,
                    "holdForReview": true
                }))
            }),
        )
        .route(
            "/v1/agents/{agent_id}/rsi/undo",
            post(|| async { StatusCode::NO_CONTENT }),
        )
        .with_state(state.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_handle = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let endpoint = format!("http://{addr}");

    // 1. login
    let login = run_gesang(&[
        "--client-config",
        client_cfg.to_str().unwrap(),
        "login",
        "--endpoint",
        &endpoint,
        "--profile",
        "mock",
        "--token-file",
        token_file.to_str().unwrap(),
    ]);
    assert!(login.status.success());

    // 2. ps
    let ps = run_gesang(&[
        "--client-config",
        client_cfg.to_str().unwrap(),
        "ps",
        "--json",
    ]);
    assert!(
        ps.status.success(),
        "ps failed: {}",
        String::from_utf8_lossy(&ps.stderr)
    );
    let ps_json: Value = serde_json::from_slice(&ps.stdout).unwrap();
    assert_eq!(ps_json[0]["goalId"], "goal-1");

    // 3. attach with --last-event-id
    let attach = run_gesang(&[
        "--client-config",
        client_cfg.to_str().unwrap(),
        "attach",
        "goal-1",
        "--last-event-id",
        "5",
        "--json",
    ]);
    assert!(attach.status.success());
    assert_eq!(
        state.seen_last_event_id.lock().unwrap().as_deref(),
        Some("5")
    );

    // 4. logs
    let logs = run_gesang(&[
        "--client-config",
        client_cfg.to_str().unwrap(),
        "logs",
        "goal-1",
        "--json",
    ]);
    assert!(
        logs.status.success(),
        "logs failed: {}",
        String::from_utf8_lossy(&logs.stderr)
    );

    // 5. pull (with SHA-256 verification)
    let artifact_id_str = artifact_id.to_string();
    let pull = run_gesang(&[
        "--client-config",
        client_cfg.to_str().unwrap(),
        "pull",
        "goal-1",
        &artifact_id_str,
        "--out",
        pull_dir.to_str().unwrap(),
        "--json",
    ]);
    assert!(
        pull.status.success(),
        "pull failed: {}",
        String::from_utf8_lossy(&pull.stderr)
    );
    assert_eq!(
        fs::read(pull_dir.join("summary.txt")).unwrap(),
        b"verified artifact payload\n"
    );

    // 6. evolve status
    let evolve = run_gesang(&[
        "--client-config",
        client_cfg.to_str().unwrap(),
        "evolve",
        "status",
        "--json",
    ]);
    assert!(
        evolve.status.success(),
        "evolve status failed: {}",
        String::from_utf8_lossy(&evolve.stderr)
    );
    let evolve_json: Value = serde_json::from_slice(&evolve.stdout).unwrap();
    assert_eq!(evolve_json["version"], 3);

    server_handle.abort();
}
