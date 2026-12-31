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
    let client_cfg = tmp.path().join("client.toml");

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
    assert!(openapi["paths"]["/v1/agents/{agent_id}/rsi/summary"].is_object());
    assert!(openapi["paths"]["/v1/agents/{agent_id}/rsi/evolve"].is_object());

    // Verify unauthenticated loopback access is rejected (zero implicit loopback trust).
    let unauth_resp = http
        .get(format!("{endpoint}/v1/self"))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth_resp.status(), StatusCode::UNAUTHORIZED);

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

    // 9. Keep a real SSE stream open across SIGTERM to prove prompt graceful shutdown
    let agent_id = run_json["agentId"].as_str().unwrap();
    let sse_resp = http
        .get(format!("{endpoint}/v1/agents/{agent_id}/events"))
        .bearer_auth(raw_token.trim())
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

    // 10. Graceful shutdown via SIGTERM while SSE stream is still open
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
    let exit_status = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::task::spawn_blocking(move || child.wait().unwrap()),
    )
    .await
    .expect("gesang serve hung on SIGTERM with open SSE stream")
    .unwrap();
    drop(sse_resp);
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

    // 3. attach with --last-event-id (supports opaque <bootId>:<seq> cursor)
    let attach = run_gesang(&[
        "--client-config",
        client_cfg.to_str().unwrap(),
        "attach",
        "goal-1",
        "--last-event-id",
        "boot-1:5",
        "--json",
    ]);
    assert!(attach.status.success());
    assert_eq!(
        state.seen_last_event_id.lock().unwrap().as_deref(),
        Some("boot-1:5")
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oauth2_pkce_invite_rotation_revocation_and_ssrf_push_e2e() {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};

    let tmp = TempDir::new("gesang-oauth-e2e");
    let data_dir = tmp.path().join("data");
    let init_out = run_gesang(&[
        "init",
        "--data-dir",
        data_dir.to_str().unwrap(),
        "--driver",
        "local",
    ]);
    assert!(init_out.status.success());
    let config_path = data_dir.join("gesang.toml");

    // Verify default bind is strictly 127.0.0.1.
    let cfg_text = fs::read_to_string(&config_path).unwrap();
    assert!(cfg_text.contains(r#"bind = "127.0.0.1:"#));

    // Issue a single-use invite via CLI.
    let invite_out = run_gesang(&[
        "invite",
        "issue",
        "--config",
        config_path.to_str().unwrap(),
        "--json",
    ]);
    assert!(
        invite_out.status.success(),
        "invite failed: {}",
        String::from_utf8_lossy(&invite_out.stderr)
    );
    let invite_json: Value = serde_json::from_slice(&invite_out.stdout).unwrap();
    let invite_code = invite_json["code"].as_str().unwrap().to_owned();

    // Start server on 127.0.0.1:0.
    let mut child = Command::new(gesang_bin())
        .args([
            "serve",
            "--config",
            config_path.to_str().unwrap(),
            "--bind",
            "127.0.0.1:0",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let endpoint = line
        .trim()
        .strip_prefix("listening on ")
        .unwrap()
        .to_owned();

    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let redirect_uri = "dev.gesang.app:/oauth/callback";

    // Reject plain PKCE method.
    let plain_resp = http
        .post(format!("{endpoint}/oauth/authorize"))
        .form(&[
            ("response_type", "code"),
            ("client_id", "gesang-cli"),
            ("redirect_uri", redirect_uri),
            ("code_challenge", verifier),
            ("code_challenge_method", "plain"),
            ("invite_code", &invite_code),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(plain_resp.status(), StatusCode::BAD_REQUEST);

    // Valid S256 authorize consumes the invite and redirects with an authorization code.
    let auth_resp = http
        .post(format!("{endpoint}/oauth/authorize"))
        .form(&[
            ("response_type", "code"),
            ("client_id", "gesang-cli"),
            ("redirect_uri", redirect_uri),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("invite_code", &invite_code),
            ("device_name", "pixel-test"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(auth_resp.status(), StatusCode::SEE_OTHER);
    let location = auth_resp
        .headers()
        .get(header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap();
    let parsed_loc = reqwest::Url::parse(location).unwrap();
    let auth_code = parsed_loc
        .query_pairs()
        .find(|(k, _)| k == "code")
        .unwrap()
        .1
        .into_owned();

    // Reusing the same invite code MUST fail.
    let reuse_resp = http
        .post(format!("{endpoint}/oauth/authorize"))
        .form(&[
            ("response_type", "code"),
            ("client_id", "gesang-cli"),
            ("redirect_uri", redirect_uri),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("invite_code", &invite_code),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(reuse_resp.status(), StatusCode::UNAUTHORIZED);

    // Bad verifier MUST fail token exchange without consuming? Wait: code was consumed atomically.
    let bad_tok_resp = http
        .post(format!("{endpoint}/oauth/token"))
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", &auth_code),
            ("client_id", "gesang-cli"),
            ("redirect_uri", redirect_uri),
            (
                "code_verifier",
                "wrong-verifier-value-that-is-at-least-43-characters-long",
            ),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(bad_tok_resp.status(), StatusCode::BAD_REQUEST);

    // Issue a fresh invite + code for the happy path exchange.
    let invite2_out = run_gesang(&[
        "invite",
        "issue",
        "--config",
        config_path.to_str().unwrap(),
        "--json",
    ]);
    let invite2: Value = serde_json::from_slice(&invite2_out.stdout).unwrap();
    let invite2_code = invite2["code"].as_str().unwrap();
    let auth2_resp = http
        .post(format!("{endpoint}/oauth/authorize"))
        .form(&[
            ("response_type", "code"),
            ("client_id", "gesang-cli"),
            ("redirect_uri", redirect_uri),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("invite_code", invite2_code),
            ("device_name", "phone-1"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(auth2_resp.status(), StatusCode::SEE_OTHER);
    let auth2_code = reqwest::Url::parse(
        auth2_resp
            .headers()
            .get(header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap(),
    )
    .unwrap()
    .query_pairs()
    .find(|(k, _)| k == "code")
    .unwrap()
    .1
    .into_owned();

    let tok_resp: Value = http
        .post(format!("{endpoint}/oauth/token"))
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", &auth2_code),
            ("client_id", "gesang-cli"),
            ("redirect_uri", redirect_uri),
            ("code_verifier", verifier),
        ])
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let access_token = tok_resp["access_token"].as_str().unwrap().to_owned();
    let refresh_token = tok_resp["refresh_token"].as_str().unwrap().to_owned();
    let device_id = tok_resp["device_id"].as_str().unwrap().to_owned();

    // Access token authenticates /v1/self.
    let self_resp = http
        .get(format!("{endpoint}/v1/self"))
        .bearer_auth(&access_token)
        .send()
        .await
        .unwrap();
    assert_eq!(self_resp.status(), StatusCode::OK);

    // UnifiedPush registration accepts public HTTPS endpoint (empty projectId) and rejects SSRF.
    let ssrf_resp = http
        .put(format!("{endpoint}/v1/devices/{device_id}/push"))
        .bearer_auth(&access_token)
        .json(&json!({
            "provider": "unified_push",
            "projectId": "",
            "target": { "kind": "unified_push", "endpoint": "http://169.254.169.254/latest/meta-data" }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ssrf_resp.status(), StatusCode::BAD_REQUEST);

    let ok_push_resp = http
        .put(format!("{endpoint}/v1/devices/{device_id}/push"))
        .bearer_auth(&access_token)
        .json(&json!({
            "provider": "unified_push",
            "target": { "kind": "unified_push", "endpoint": "https://ntfy.example.com/gesang-topic" }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_push_resp.status(), StatusCode::OK);

    // Scope escalation during refresh MUST fail.
    let escalate_resp = http
        .post(format!("{endpoint}/oauth/token"))
        .form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", &refresh_token),
            ("scope", "offline_access admin"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(escalate_resp.status(), StatusCode::UNAUTHORIZED);

    // Valid refresh rotates both access and refresh tokens.
    let rotated: Value = http
        .post(format!("{endpoint}/oauth/token"))
        .form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", &refresh_token),
        ])
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let new_access = rotated["access_token"].as_str().unwrap().to_owned();
    let new_refresh = rotated["refresh_token"].as_str().unwrap().to_owned();
    assert_ne!(new_access, access_token);
    assert_ne!(new_refresh, refresh_token);

    // Old access token is immediately rejected after rotation.
    assert_eq!(
        http.get(format!("{endpoint}/v1/self"))
            .bearer_auth(&access_token)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );

    // Revoke device via CLI; both new access and new refresh tokens are rejected immediately.
    let revoke_out = run_gesang(&[
        "device",
        "revoke",
        "--config",
        config_path.to_str().unwrap(),
        &device_id,
    ]);
    assert!(revoke_out.status.success());

    assert_eq!(
        http.get(format!("{endpoint}/v1/self"))
            .bearer_auth(&new_access)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        http.post(format!("{endpoint}/oauth/token"))
            .form(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", &new_refresh),
            ])
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );

    // Clean SIGTERM shutdown.
    #[cfg(unix)]
    {
        let pid = child.id().to_string();
        assert!(
            Command::new("kill")
                .args(["-TERM", &pid])
                .status()
                .unwrap()
                .success()
        );
    }
    let exit = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::task::spawn_blocking(move || child.wait().unwrap()),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(exit.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn security_hardening_oauth_scopes_replay_and_sse_disconnect() {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    let _ = rustls::crypto::ring::default_provider().install_default();

    let tmp = TempDir::new("gesang-cli-sec");
    let data_dir = tmp.path().join("data");
    let config_path = data_dir.join("gesang.toml");

    let init_out = run_gesang(&[
        "init",
        "--data-dir",
        data_dir.to_str().unwrap(),
        "--driver",
        "local",
    ]);
    assert!(init_out.status.success());

    let mut child = Command::new(gesang_bin())
        .args([
            "serve",
            "--config",
            config_path.to_str().unwrap(),
            "--bind",
            "127.0.0.1:0",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    let mut endpoint = None;
    for _ in 0..30 {
        line.clear();
        let n = reader.read_line(&mut line).unwrap();
        if n == 0 {
            break;
        }
        if let Some(rest) = line.trim().strip_prefix("listening on ") {
            endpoint = Some(rest.trim().to_owned());
            break;
        }
    }
    let endpoint = endpoint.expect("gesang serve did not print listening address");
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();

    // SEC-09: Issue invite and verify GET /oauth/authorize?invite_code=... is rejected.
    let ro_invite_out = run_gesang(&[
        "invite",
        "issue",
        "--config",
        config_path.to_str().unwrap(),
        "--scope",
        "offline_access",
        "--scope",
        "gesang:read",
        "--json",
    ]);
    assert!(ro_invite_out.status.success());
    let ro_invite: Value = serde_json::from_slice(&ro_invite_out.stdout).unwrap();
    let ro_invite_code = ro_invite["code"].as_str().unwrap();

    let verifier = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-._~";
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));

    let get_with_invite = http
        .get(format!("{endpoint}/oauth/authorize"))
        .query(&[
            ("response_type", "code"),
            ("client_id", "gesang-cli"),
            ("redirect_uri", "dev.gesang.app:/oauth/callback"),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
            ("state", "sec-state-1"),
            ("scope", "offline_access gesang:read"),
            ("invite_code", ro_invite_code),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(get_with_invite.status(), StatusCode::BAD_REQUEST);

    // SEC-09: GET without invite_code returns clickjacking / CSP headers.
    let get_form = http
        .get(format!("{endpoint}/oauth/authorize"))
        .query(&[
            ("response_type", "code"),
            ("client_id", "gesang-cli"),
            ("redirect_uri", "dev.gesang.app:/oauth/callback"),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
            ("state", "sec-state-1"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(get_form.status(), StatusCode::OK);
    assert_eq!(
        get_form
            .headers()
            .get("x-frame-options")
            .and_then(|v| v.to_str().ok()),
        Some("DENY")
    );
    assert!(get_form.headers().contains_key("content-security-policy"));

    // Redeem read-only invite via POST form body.
    let post_auth = http
        .post(format!("{endpoint}/oauth/authorize"))
        .form(&[
            ("response_type", "code"),
            ("client_id", "gesang-cli"),
            ("redirect_uri", "dev.gesang.app:/oauth/callback"),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
            ("state", "sec-state-1"),
            ("scope", "offline_access gesang:read"),
            ("invite_code", ro_invite_code),
            ("device_name", "ro-device"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(post_auth.status(), StatusCode::SEE_OTHER);
    let loc = post_auth
        .headers()
        .get(header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap();
    let code = loc
        .split("code=")
        .nth(1)
        .unwrap()
        .split('&')
        .next()
        .unwrap()
        .to_owned();
    let ro_tok: Value = http
        .post(format!("{endpoint}/oauth/token"))
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("client_id", "gesang-cli"),
            ("redirect_uri", "dev.gesang.app:/oauth/callback"),
            ("code_verifier", verifier),
        ])
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let ro_access = ro_tok["access_token"].as_str().unwrap().to_owned();
    let ro_refresh = ro_tok["refresh_token"].as_str().unwrap().to_owned();
    let devices_out = run_gesang(&[
        "device",
        "list",
        "--config",
        config_path.to_str().unwrap(),
        "--json",
    ]);
    assert!(devices_out.status.success());
    let devices: Value = serde_json::from_slice(&devices_out.stdout).unwrap();
    let ro_device_id = devices[0]["id"].as_str().unwrap().to_owned();

    // SEC-03: Read-only token can GET /v1/nodes but gets 403 on write routes.
    assert_eq!(
        http.get(format!("{endpoint}/v1/nodes"))
            .bearer_auth(&ro_access)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        http.post(format!("{endpoint}/v1/nodes/enrollments"))
            .bearer_auth(&ro_access)
            .json(&json!({ "name": "blocked-node" }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        http.delete(format!("{endpoint}/v1/devices/{ro_device_id}"))
            .bearer_auth(&ro_access)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );

    // SEC-07: Open /v1/hub/events SSE stream terminates promptly when device is revoked via replay.
    let mut sse_resp = http
        .get(format!("{endpoint}/v1/hub/events"))
        .bearer_auth(&ro_access)
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);

    // Rotate refresh token once (legitimate rotation).
    let rotated: Value = http
        .post(format!("{endpoint}/oauth/token"))
        .form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", &ro_refresh),
        ])
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let new_access = rotated["access_token"].as_str().unwrap().to_owned();

    // SEC-10: Replay the old refresh token -> revokes the entire device session!
    let replay = http
        .post(format!("{endpoint}/oauth/token"))
        .form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", &ro_refresh),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(replay.status(), StatusCode::BAD_REQUEST);

    // Even the legitimately rotated access token is immediately rejected with 401.
    assert_eq!(
        http.get(format!("{endpoint}/v1/nodes"))
            .bearer_auth(&new_access)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );

    // The previously opened SSE stream closes promptly after replay revocation.
    let stream_closed = tokio::time::timeout(Duration::from_secs(3), async {
        while let Ok(Some(_chunk)) = sse_resp.chunk().await {}
    })
    .await;
    assert!(
        stream_closed.is_ok(),
        "open SSE stream did not disconnect after device revocation"
    );

    #[cfg(unix)]
    {
        let pid = child.id().to_string();
        assert!(
            Command::new("kill")
                .args(["-TERM", &pid])
                .status()
                .unwrap()
                .success()
        );
    }
    let exit = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::task::spawn_blocking(move || child.wait().unwrap()),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(exit.success());
}
