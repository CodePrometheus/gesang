//! Full multi-process end-to-end test driving real `gesang` and spawned execution runtime processes.
//!
//! Run with:
//! `GESANG_TEST_CHOPIN_DIR=/path/to/built/runtime cargo test -p gesang-cli --test cloud_e2e -- --ignored --nocapture`
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{
    fs,
    io::{BufRead as _, BufReader},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};

use axum::{Router, http::header, response::Response, routing::post};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::StatusCode;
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

async fn pkce_login(
    http: &reqwest::Client,
    base_url: &str,
    invite_code: &str,
    device_name: &str,
) -> String {
    let verifier = format!(
        "pkce-verifier-{}-0123456789abcdef0123456789",
        Uuid::new_v4()
    );
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let redirect_uri = "dev.gesang.app:/oauth/callback";
    let auth_resp = http
        .post(format!("{base_url}/oauth/authorize"))
        .form(&[
            ("response_type", "code"),
            ("client_id", "gesang-cli"),
            ("redirect_uri", redirect_uri),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
            ("scope", "offline_access"),
            ("invite_code", invite_code),
            ("device_name", device_name),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(auth_resp.status(), StatusCode::SEE_OTHER);
    let location = auth_resp
        .headers()
        .get(reqwest::header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap();
    let parsed = reqwest::Url::parse(location).unwrap();
    let code = parsed
        .query_pairs()
        .find(|(k, _)| k == "code")
        .map(|(_, v)| v.into_owned())
        .expect("missing authorization code in redirect");

    let token_resp = http
        .post(format!("{base_url}/oauth/token"))
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("client_id", "gesang-cli"),
            ("redirect_uri", redirect_uri),
            ("code_verifier", verifier.as_str()),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(token_resp.status(), StatusCode::OK);
    let token_json: Value = token_resp.json().await.unwrap();
    token_json["access_token"].as_str().unwrap().to_owned()
}

fn find_child_pids(parent_pid: u32) -> Vec<u32> {
    let out = Command::new("pgrep")
        .args(["-P", &parent_pid.to_string()])
        .output();
    let Ok(out) = out else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| line.trim().parse::<u32>().ok())
        .collect()
}

fn is_pid_alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .status()
        .is_ok_and(|s| s.success())
}

struct ServerGuard(Option<Child>);

impl Drop for ServerGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            send_sigterm(&child);
            let _ = child.wait();
        }
    }
}

fn send_sigterm(child: &Child) {
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args(["-TERM", &child.id().to_string()])
            .status();
    }
}

fn write_mock_models(home: &Path, mock_base_url: &str) {
    fs::create_dir_all(home).unwrap();
    let models = json!({
        "providers": {
            "local-mock": {
                "baseUrl": mock_base_url,
                "apiKey": "local-test-key",
                "api": "openai-completions",
                "models": [
                    { "id": "worker", "name": "Worker", "reasoning": false, "input": ["text"], "cost": { "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0 }, "contextWindow": 8192, "maxTokens": 1024 }
                ]
            }
        }
    });
    fs::write(
        home.join("models.json"),
        serde_json::to_vec_pretty(&models).unwrap(),
    )
    .unwrap();
}

async fn spawn_mock_llm() -> (String, tokio::task::JoinHandle<()>) {
    let app = Router::new().route(
        "/v1/chat/completions",
        post(|| async {
            let sse = concat!(
                "data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,\"model\":\"worker\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Hello from local mock.\"},\"finish_reason\":null}]}\n\n",
                "data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,\"model\":\"worker\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                "data: [DONE]\n\n"
            );
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/event-stream")
                .body(axum::body::Body::from(sse))
                .unwrap()
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}/v1"), handle)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires GESANG_TEST_CHOPIN_DIR pointing to a built execution runtime checkout"]
async fn full_multiprocess_server_and_cloud_isolation_e2e() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let runtime_dir = PathBuf::from(
        std::env::var("GESANG_TEST_CHOPIN_DIR").expect("GESANG_TEST_CHOPIN_DIR is required"),
    );
    let chopin_entry = runtime_dir.join("apps/tui/dist/bin.js");
    let native_module = runtime_dir.join("packages/harness-pi/native/chopin-storage.node");
    assert!(chopin_entry.is_file(), "missing {}", chopin_entry.display());
    assert!(
        native_module.is_file(),
        "missing {}",
        native_module.display()
    );

    let (mock_llm_url, mock_llm_handle) = spawn_mock_llm().await;

    let tmp = TempDir::new("gesang-cloud-e2e");
    let data_dir = tmp.path.join("data");
    let config_path = data_dir.join("gesang.toml");

    // 1. Real `gesang init` with default process driver.
    let init_out = run_gesang(&[
        "init",
        "--data-dir",
        data_dir.to_str().unwrap(),
        "--driver",
        "process",
        "--node-bin",
        "node",
        "--chopin-entry",
        chopin_entry.to_str().unwrap(),
        "--native-module",
        native_module.to_str().unwrap(),
    ]);
    assert!(
        init_out.status.success(),
        "init failed: {}",
        String::from_utf8_lossy(&init_out.stderr)
    );

    // Configure loopback mock model provider (zero paid LLM calls).
    let mut cfg_text = fs::read_to_string(&config_path).unwrap();
    cfg_text.push_str(
        "\n[runtime.process.default_model]\nprovider = \"local-mock\"\nmodel_id = \"worker\"\n\n[runtime.process.review_model]\nprovider = \"local-mock\"\nmodel_id = \"worker\"\n",
    );
    fs::write(&config_path, cfg_text).unwrap();

    // 2. Real `gesang invite issue --subject alice` and `--subject bob`.
    let alice_inv_out = run_gesang(&[
        "invite",
        "issue",
        "--config",
        config_path.to_str().unwrap(),
        "--subject",
        "alice",
        "--json",
    ]);
    assert!(
        alice_inv_out.status.success(),
        "alice invite failed: {}",
        String::from_utf8_lossy(&alice_inv_out.stderr)
    );
    let alice_inv: Value = serde_json::from_slice(&alice_inv_out.stdout).unwrap();
    let alice_owner = alice_inv["ownerId"].as_str().unwrap().to_owned();
    let alice_agent = alice_inv["agentId"].as_str().unwrap().to_owned();
    let alice_code = alice_inv["code"].as_str().unwrap().to_owned();

    let bob_inv_out = run_gesang(&[
        "invite",
        "issue",
        "--config",
        config_path.to_str().unwrap(),
        "--subject",
        "bob",
        "--json",
    ]);
    assert!(
        bob_inv_out.status.success(),
        "bob invite failed: {}",
        String::from_utf8_lossy(&bob_inv_out.stderr)
    );
    let bob_inv: Value = serde_json::from_slice(&bob_inv_out.stdout).unwrap();
    let bob_owner = bob_inv["ownerId"].as_str().unwrap().to_owned();
    let bob_agent = bob_inv["agentId"].as_str().unwrap().to_owned();
    let bob_code = bob_inv["code"].as_str().unwrap().to_owned();

    assert_ne!(alice_owner, bob_owner);
    assert_ne!(alice_agent, bob_agent);

    write_mock_models(
        &data_dir
            .join("workspaces")
            .join(&alice_owner)
            .join(&alice_agent)
            .join("home"),
        &mock_llm_url,
    );
    write_mock_models(
        &data_dir
            .join("workspaces")
            .join(&bob_owner)
            .join(&bob_agent)
            .join("home"),
        &mock_llm_url,
    );

    // Start real `gesang serve` (public API + internal ControlPlane + job broker + PushDispatcher).
    let mut server_guard = ServerGuard(Some(
        Command::new(gesang_bin())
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
            .expect("failed to spawn gesang serve"),
    ));
    let server = server_guard.0.as_mut().unwrap();
    let server_pid = server.id();

    let mut stdout_reader = BufReader::new(server.stdout.take().unwrap());
    let stderr = server.stderr.take().unwrap();
    let stderr_buf = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let stderr_clone = stderr_buf.clone();
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            eprintln!("[gesang serve stderr] {line}");
            let mut buf = stderr_clone.lock().unwrap();
            buf.push_str(&line);
            buf.push('\n');
        }
    });
    let mut ready_line = String::new();
    stdout_reader.read_line(&mut ready_line).unwrap();
    let base_url = ready_line
        .trim()
        .strip_prefix("listening on ")
        .unwrap_or_else(|| {
            panic!(
                "unexpected serve startup line `{ready_line}`; stderr={}",
                stderr_buf.lock().unwrap()
            )
        })
        .to_owned();

    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap();

    // OAuth2 PKCE S256 login for alice and bob.
    let alice_token = pkce_login(&http, &base_url, &alice_code, "alice-phone").await;
    let bob_token = pkce_login(&http, &base_url, &bob_code, "bob-phone").await;

    let alice_self: Value = http
        .get(format!("{base_url}/v1/self"))
        .bearer_auth(&alice_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(alice_self["agent"]["id"], alice_agent);
    let bob_self: Value = http
        .get(format!("{base_url}/v1/self"))
        .bearer_auth(&bob_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(bob_self["agent"]["id"], bob_agent);

    // 3. Grant Task permission for alice and submit a goal -> triggers real init + cloud spawn!
    let grant_resp = http
        .put(format!("{base_url}/v1/agents/{alice_agent}/grant"))
        .bearer_auth(&alice_token)
        .json(&json!({ "mode": "full_access", "scopes": [] }))
        .send()
        .await
        .unwrap();
    assert_eq!(grant_resp.status(), StatusCode::OK);
    let task_grant: Value = grant_resp.json().await.unwrap();
    let task_grant_id = task_grant["id"].as_str().unwrap();
    let task_grant_ver = task_grant["version"].as_i64().unwrap();

    let req_id = Uuid::new_v4();
    let cmd_body = json!({
        "requestId": req_id,
        "authorization": {
            "kind": "grant",
            "id": task_grant_id,
            "version": task_grant_ver
        },
        "command": {
            "kind": "goal.submit",
            "objective": "Say hello from multi-process e2e",
            "completionCriteria": [],
            "grant": {
                "id": task_grant_id,
                "version": task_grant_ver
            }
        }
    });
    let cmd_resp = http
        .post(format!("{base_url}/v1/agents/{alice_agent}/commands"))
        .bearer_auth(&alice_token)
        .json(&cmd_body)
        .send()
        .await
        .unwrap();
    assert_eq!(cmd_resp.status(), StatusCode::ACCEPTED);

    // Wait for automatic custody init + cloud spawn + unlock + resume + goal acceptance.
    let mut accepted = false;
    let mut last_receipt: Option<Value> = None;
    for _ in 0..80 {
        let receipt_resp = http
            .get(format!("{base_url}/v1/requests/{req_id}"))
            .bearer_auth(&alice_token)
            .send()
            .await
            .unwrap();
        if receipt_resp.status() == StatusCode::OK {
            let receipt: Value = receipt_resp.json().await.unwrap();
            if receipt["state"] == "accepted" {
                accepted = true;
                break;
            }
            if receipt["state"] == "rejected" {
                panic!("goal command rejected unexpectedly: {receipt:?}");
            }
            last_receipt = Some(receipt);
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    if !accepted {
        send_sigterm(server);
        let _ = server.wait();
    }
    assert!(
        accepted,
        "goal command was not accepted; last_receipt={last_receipt:?}; stderr={}",
        stderr_buf.lock().unwrap()
    );

    // Verify a real child cloud process is running under gesang serve.
    let child_pids = find_child_pids(server_pid);
    assert!(
        !child_pids.is_empty(),
        "expected spawned execution runtime child process under pid {server_pid}"
    );

    // Open an active SSE stream for alice, submit a second goal, and verify a real live SSE event arrives.
    let mut sse_resp = http
        .get(format!("{base_url}/v1/agents/{alice_agent}/events"))
        .bearer_auth(&alice_token)
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);

    let req_id_2 = Uuid::new_v4();
    let cmd_body_2 = json!({
        "requestId": req_id_2,
        "authorization": {
            "kind": "grant",
            "id": task_grant_id,
            "version": task_grant_ver
        },
        "command": {
            "kind": "goal.submit",
            "objective": "Trigger live SSE event",
            "completionCriteria": [],
            "grant": {
                "id": task_grant_id,
                "version": task_grant_ver
            }
        }
    });
    let cmd_resp_2 = http
        .post(format!("{base_url}/v1/agents/{alice_agent}/commands"))
        .bearer_auth(&alice_token)
        .json(&cmd_body_2)
        .send()
        .await
        .unwrap();
    assert_eq!(cmd_resp_2.status(), StatusCode::ACCEPTED);

    let first_chunk = tokio::time::timeout(Duration::from_secs(10), sse_resp.chunk())
        .await
        .expect("timed out waiting for live SSE stream chunk")
        .unwrap()
        .expect("SSE stream ended prematurely");
    let first_text = String::from_utf8_lossy(&first_chunk);
    assert!(
        first_text.contains("event:") && first_text.contains("data:"),
        "expected SSE event frame, got: {first_text:?}"
    );

    let evolve_while_idle = |token: String, agent: String| {
        let http = http.clone();
        let base_url = base_url.clone();
        async move {
            let mut last = json!({});
            for _ in 0..80 {
                last = http
                    .post(format!("{base_url}/v1/agents/{agent}/rsi/evolve"))
                    .bearer_auth(&token)
                    .send()
                    .await
                    .unwrap()
                    .json()
                    .await
                    .unwrap();
                if !matches!(
                    last["reason"].as_str(),
                    Some("foreground_busy" | "already_running")
                ) {
                    return last;
                }
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
            last
        }
    };

    // 4. Option A RSI grant lifecycle on real spawned cloud process.
    let evolve_denied_1 = evolve_while_idle(alice_token.clone(), alice_agent.clone()).await;
    assert_eq!(evolve_denied_1["started"], false);
    assert_eq!(
        evolve_denied_1["reason"].as_str(),
        Some("Execution is not authorized"),
        "expected authority denial without Improvement grant: {evolve_denied_1:?}"
    );

    let imp_resp = http
        .put(format!(
            "{base_url}/v1/agents/{alice_agent}/improvement-grant"
        ))
        .bearer_auth(&alice_token)
        .json(&json!({ "mode": "full_access", "scopes": [] }))
        .send()
        .await
        .unwrap();
    assert_eq!(imp_resp.status(), StatusCode::OK);
    let imp_grant: Value = imp_resp.json().await.unwrap();
    let imp_grant_id = imp_grant["id"].as_str().unwrap();

    let evolve_allowed = evolve_while_idle(alice_token.clone(), alice_agent.clone()).await;
    assert_ne!(
        evolve_allowed["reason"].as_str(),
        Some("Execution is not authorized"),
        "expected Improvement grant to pass ControlPlane authority: {evolve_allowed:?}"
    );

    let rev_resp = http
        .delete(format!(
            "{base_url}/v1/agents/{alice_agent}/improvement-grant/{imp_grant_id}"
        ))
        .bearer_auth(&alice_token)
        .send()
        .await
        .unwrap();
    assert_eq!(rev_resp.status(), StatusCode::NO_CONTENT);

    let evolve_denied_2 = evolve_while_idle(alice_token.clone(), alice_agent.clone()).await;
    assert_eq!(evolve_denied_2["started"], false);
    assert_eq!(
        evolve_denied_2["reason"].as_str(),
        Some("Execution is not authorized"),
        "expected authority denial after revoking Improvement grant: {evolve_denied_2:?}"
    );

    // 5. Cross-user isolation in both directions.
    for (caller_tok, target_agent) in [(&bob_token, &alice_agent), (&alice_token, &bob_agent)] {
        for (method, path) in [
            ("GET", format!("/v1/agents/{target_agent}/goals?limit=10")),
            ("GET", format!("/v1/agents/{target_agent}/events")),
            ("GET", format!("/v1/agents/{target_agent}/rsi/summary")),
            ("POST", format!("/v1/agents/{target_agent}/rsi/evolve")),
            ("PUT", format!("/v1/agents/{target_agent}/grant")),
            (
                "PUT",
                format!("/v1/agents/{target_agent}/improvement-grant"),
            ),
            ("POST", format!("/v1/agents/{target_agent}/commands")),
        ] {
            let builder = match method {
                "GET" => http.get(format!("{base_url}{path}")),
                "POST" if path.ends_with("/commands") => {
                    let fake_req = Uuid::new_v4();
                    let fake_grant = Uuid::new_v4();
                    http.post(format!("{base_url}{path}")).json(&json!({
                        "requestId": fake_req,
                        "authorization": { "kind": "grant", "id": fake_grant, "version": 1 },
                        "command": {
                            "kind": "goal.submit",
                            "objective": "cross-user probe",
                            "completionCriteria": [],
                            "grant": { "id": fake_grant, "version": 1 }
                        }
                    }))
                }
                "POST" => http.post(format!("{base_url}{path}")).json(&json!({})),
                "PUT" => http
                    .put(format!("{base_url}{path}"))
                    .json(&json!({ "mode": "full_access", "scopes": [] })),
                _ => unreachable!(),
            };
            let status = builder
                .bearer_auth(caller_tok)
                .send()
                .await
                .unwrap()
                .status();
            assert!(
                matches!(status, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
                "cross-user request unexpectedly got {status} on {method} {path}"
            );
        }
    }

    // 6. Real SIGTERM with active SSE stream -> clean server exit + zero orphan child processes.
    let live_children = find_child_pids(server_pid);
    let mut server = server_guard.0.take().unwrap();
    send_sigterm(&server);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = server.try_wait().unwrap() {
            assert!(
                status.success(),
                "expected clean SIGTERM exit, got {status}"
            );
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "gesang serve hung on SIGTERM with active SSE + cloud child"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    for pid in live_children {
        assert!(
            !is_pid_alive(pid),
            "orphan child process {pid} survived gesang serve SIGTERM"
        );
    }
    assert!(
        find_child_pids(server_pid).is_empty(),
        "unexpected remaining child processes after shutdown"
    );

    mock_llm_handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires GESANG_TEST_CHOPIN_DIR pointing to a built execution runtime checkout"]
async fn command_tool_executes_via_http_worker_transport_e2e() {
    use axum::{
        Json, extract::Path as AxumPath, http::HeaderMap, response::IntoResponse as _, routing::put,
    };
    use chopin_job_broker::{
        ExitStatus, ProcessIdentity, Stream, WorkerEvent, WorkerLookup, WorkerObservation,
        WorkerStart, WorkerState,
    };
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    let _ = rustls::crypto::ring::default_provider().install_default();
    let runtime_dir = PathBuf::from(
        std::env::var("GESANG_TEST_CHOPIN_DIR").expect("GESANG_TEST_CHOPIN_DIR is required"),
    );
    let chopin_entry = runtime_dir.join("apps/tui/dist/bin.js");
    let native_module = runtime_dir.join("packages/harness-pi/native/chopin-storage.node");
    assert!(chopin_entry.is_file());
    assert!(native_module.is_file());

    // 1. Real loopback HTTP Worker implementing PUT/GET/DELETE /{scope}/{operation} + WorkerEvent callbacks.
    let worker_id = Uuid::new_v4();
    let worker_token = "local-worker-bearer-secret".to_owned();
    let worker_hits = Arc::new(AtomicUsize::new(0));
    let worker_state: Arc<Mutex<std::collections::HashMap<(Uuid, Uuid), WorkerObservation>>> =
        Arc::new(Mutex::new(std::collections::HashMap::new()));

    let worker_app = Router::new().route(
        "/{scope}/{operation}",
        put({
            let worker_token = worker_token.clone();
            let worker_hits = worker_hits.clone();
            let worker_state = worker_state.clone();
            move |headers: HeaderMap,
                  AxumPath((scope, operation)): AxumPath<(Uuid, Uuid)>,
                  Json(start): Json<WorkerStart>| {
                let worker_token = worker_token.clone();
                let worker_hits = worker_hits.clone();
                let worker_state = worker_state.clone();
                async move {
                    let expected_auth = format!("Bearer {worker_token}");
                    if headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        != Some(expected_auth.as_str())
                    {
                        return (
                            StatusCode::UNAUTHORIZED,
                            Json(json!({ "code": "unauthorized" })),
                        )
                            .into_response();
                    }
                    worker_hits.fetch_add(1, Ordering::SeqCst);
                    let id = chopin_job_broker::JobId { scope, operation };
                    let obs = WorkerObservation {
                        id,
                        worker: worker_id,
                        state: WorkerState::Accepted,
                    };
                    worker_state
                        .lock()
                        .unwrap()
                        .insert((scope, operation), obs.clone());

                    let callback_url = start.callback.url.clone();
                    let callback_cred = start.callback.credential.expose().to_owned();
                    let process = ProcessIdentity {
                        domain: start.request.domain,
                        boot: Uuid::new_v4(),
                        init_pid: 4242,
                        start_ticks: 100,
                        namespace_inode: 200,
                    };
                    let worker_state_cb = worker_state.clone();
                    tokio::spawn(async move {
                        let cb_http = reqwest::Client::new();
                        let events = vec![
                            WorkerEvent::Attached {
                                process: process.clone(),
                            },
                            WorkerEvent::Release,
                            WorkerEvent::Started,
                            WorkerEvent::Output {
                                sequence: 1,
                                stream: Stream::Stdout,
                                data: URL_SAFE_NO_PAD.encode(b"WORKER_OK_42\n"),
                            },
                            WorkerEvent::Exited {
                                exit: ExitStatus::Code(0),
                            },
                            WorkerEvent::OutputComplete { sequence: 1 },
                            WorkerEvent::Drained {
                                process: process.clone(),
                                sequence: 1,
                            },
                        ];
                        for ev in events {
                            let _ = cb_http
                                .post(&callback_url)
                                .bearer_auth(&callback_cred)
                                .json(&ev)
                                .send()
                                .await;
                        }
                        worker_state_cb.lock().unwrap().insert(
                            (scope, operation),
                            WorkerObservation {
                                id,
                                worker: worker_id,
                                state: WorkerState::Drained {
                                    process,
                                    exit: ExitStatus::Code(0),
                                    sequence: 1,
                                },
                            },
                        );
                    });

                    (StatusCode::OK, Json(obs)).into_response()
                }
            }
        })
        .get({
            let worker_state = worker_state.clone();
            move |AxumPath((scope, operation)): AxumPath<(Uuid, Uuid)>| {
                let worker_state = worker_state.clone();
                async move {
                    let id = chopin_job_broker::JobId { scope, operation };
                    let lookup = match worker_state
                        .lock()
                        .unwrap()
                        .get(&(scope, operation))
                        .cloned()
                    {
                        Some(observation) => WorkerLookup::Found { observation },
                        None => WorkerLookup::Absent {
                            id,
                            worker: worker_id,
                        },
                    };
                    Json(lookup)
                }
            }
        })
        .delete({
            let worker_state = worker_state.clone();
            move |AxumPath((scope, operation)): AxumPath<(Uuid, Uuid)>| {
                let worker_state = worker_state.clone();
                async move {
                    let id = chopin_job_broker::JobId { scope, operation };
                    let obs = worker_state
                        .lock()
                        .unwrap()
                        .get(&(scope, operation))
                        .cloned()
                        .unwrap_or(WorkerObservation {
                            id,
                            worker: worker_id,
                            state: WorkerState::Accepted,
                        });
                    Json(obs)
                }
            }
        }),
    );
    let worker_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let worker_addr = worker_listener.local_addr().unwrap();
    let worker_handle = tokio::spawn(async move {
        axum::serve(worker_listener, worker_app).await.unwrap();
    });

    // 2. Loopback mock LLM: turn 1 invokes `command`, turn 2 checks tool output contains WORKER_OK_42.
    let saw_worker_output = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let saw_worker_output_srv = saw_worker_output.clone();
    let llm_app = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(req): Json<Value>| {
            let saw_worker_output = saw_worker_output_srv.clone();
            async move {
                let raw_req = req.to_string();
                let sse = if raw_req.contains("WORKER_OK_42") {
                    saw_worker_output.store(true, Ordering::SeqCst);
                    concat!(
                        "data: {\"id\":\"c2\",\"object\":\"chat.completion.chunk\",\"created\":1700000001,\"model\":\"worker\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Tool returned WORKER_OK_42.\"},\"finish_reason\":null}]}\n\n",
                        "data: {\"id\":\"c2\",\"object\":\"chat.completion.chunk\",\"created\":1700000001,\"model\":\"worker\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                        "data: [DONE]\n\n"
                    )
                } else {
                    concat!(
                        "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,\"model\":\"worker\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"tool_calls\":[{\"index\":0,\"id\":\"call_cmd_1\",\"type\":\"function\",\"function\":{\"name\":\"command\",\"arguments\":\"{\\\"argv\\\":[\\\"echo\\\",\\\"hi\\\"]}\"}}]},\"finish_reason\":null}]}\n\n",
                        "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,\"model\":\"worker\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
                        "data: [DONE]\n\n"
                    )
                };
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(axum::body::Body::from(sse))
                    .unwrap()
            }
        }),
    );
    let llm_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let llm_addr = llm_listener.local_addr().unwrap();
    let llm_url = format!("http://{llm_addr}/v1");
    let llm_handle = tokio::spawn(async move {
        axum::serve(llm_listener, llm_app).await.unwrap();
    });

    // 3. Init gesang, verify doctor warns when [runtime.worker] is omitted, then configure it.
    let tmp = TempDir::new("gesang-worker-e2e");
    let data_dir = tmp.path.join("data");
    let config_path = data_dir.join("gesang.toml");
    let worker_tok_path = data_dir.join("keys/worker.token");

    assert!(
        run_gesang(&[
            "init",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--driver",
            "process",
            "--node-bin",
            "node",
            "--chopin-entry",
            chopin_entry.to_str().unwrap(),
            "--native-module",
            native_module.to_str().unwrap(),
        ])
        .status
        .success()
    );

    let warn_doc = run_gesang(&[
        "doctor",
        "--config",
        config_path.to_str().unwrap(),
        "--json",
    ]);
    assert!(warn_doc.status.success());
    let warn_checks: Vec<Value> = serde_json::from_slice(&warn_doc.stdout).unwrap();
    assert!(
        warn_checks
            .iter()
            .any(|c| c["name"] == "command_worker" && c["status"] == "warn")
    );

    fs::write(&worker_tok_path, &worker_token).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&worker_tok_path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let mut cfg_text = fs::read_to_string(&config_path).unwrap();
    cfg_text.push_str(&format!(
        "\n[runtime.worker]\nurl = \"http://{worker_addr}/\"\nworker_id = \"{worker_id}\"\nbearer_token_file = \"{}\"\nallow_insecure_local = true\n\n[runtime.process.default_model]\nprovider = \"local-mock\"\nmodel_id = \"worker\"\n\n[runtime.process.review_model]\nprovider = \"local-mock\"\nmodel_id = \"worker\"\n",
        worker_tok_path.display()
    ));
    fs::write(&config_path, cfg_text).unwrap();

    let pass_doc = run_gesang(&[
        "doctor",
        "--config",
        config_path.to_str().unwrap(),
        "--json",
    ]);
    assert!(pass_doc.status.success());
    let pass_checks: Vec<Value> = serde_json::from_slice(&pass_doc.stdout).unwrap();
    assert!(
        pass_checks
            .iter()
            .any(|c| c["name"] == "command_worker" && c["status"] == "pass")
    );

    let inv_out = run_gesang(&[
        "invite",
        "issue",
        "--config",
        config_path.to_str().unwrap(),
        "--subject",
        "alice",
        "--json",
    ]);
    assert!(inv_out.status.success());
    let inv: Value = serde_json::from_slice(&inv_out.stdout).unwrap();
    let owner_id = inv["ownerId"].as_str().unwrap();
    let agent_id = inv["agentId"].as_str().unwrap();
    let invite_code = inv["code"].as_str().unwrap();

    write_mock_models(
        &data_dir
            .join("workspaces")
            .join(owner_id)
            .join(agent_id)
            .join("home"),
        &llm_url,
    );

    let mut server_guard = ServerGuard(Some(
        Command::new(gesang_bin())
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
            .unwrap(),
    ));
    let server = server_guard.0.as_mut().unwrap();
    let mut ready_line = String::new();
    BufReader::new(server.stdout.take().unwrap())
        .read_line(&mut ready_line)
        .unwrap();
    let stderr = server.stderr.take().unwrap();
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            eprintln!("[worker-e2e stderr] {line}");
        }
    });
    let base_url = ready_line
        .trim()
        .strip_prefix("listening on ")
        .unwrap()
        .to_owned();

    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap();
    let token = pkce_login(&http, &base_url, invite_code, "worker-phone").await;

    let grant: Value = http
        .put(format!("{base_url}/v1/agents/{agent_id}/grant"))
        .bearer_auth(&token)
        .json(&json!({ "mode": "full_access", "scopes": [] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let req_id = Uuid::new_v4();
    let cmd_resp = http
        .post(format!("{base_url}/v1/agents/{agent_id}/commands"))
        .bearer_auth(&token)
        .json(&json!({
            "requestId": req_id,
            "authorization": { "kind": "grant", "id": grant["id"], "version": grant["version"] },
            "command": {
                "kind": "goal.submit",
                "objective": "Run command tool via HTTP worker",
                "completionCriteria": [],
                "grant": { "id": grant["id"], "version": grant["version"] }
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(cmd_resp.status(), StatusCode::ACCEPTED);

    // Wait for real command execution -> HTTP worker -> callback output -> LLM turn 2.
    for _ in 0..100 {
        if worker_hits.load(Ordering::SeqCst) > 0 && saw_worker_output.load(Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(
        worker_hits.load(Ordering::SeqCst) > 0,
        "chopin cloud never dispatched command job to loopback HTTP worker"
    );
    assert!(
        saw_worker_output.load(Ordering::SeqCst),
        "loopback mock LLM turn 2 never received WORKER_OK_42 output from HTTP worker"
    );

    let mut srv = server_guard.0.take().unwrap();
    send_sigterm(&srv);
    assert!(srv.wait().unwrap().success());
    worker_handle.abort();
    llm_handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires GESANG_TEST_CHOPIN_DIR pointing to a built execution runtime checkout"]
async fn personal_model_api_key_claim_and_removal_e2e() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let runtime_dir = PathBuf::from(
        std::env::var("GESANG_TEST_CHOPIN_DIR").expect("GESANG_TEST_CHOPIN_DIR is required"),
    );
    let chopin_entry = runtime_dir.join("apps/tui/dist/bin.js");
    let native_module = runtime_dir.join("packages/harness-pi/native/chopin-storage.node");
    assert!(chopin_entry.is_file());
    assert!(native_module.is_file());

    let (mock_llm_url, mock_llm_handle) = spawn_mock_llm().await;
    let tmp = TempDir::new("gesang-personal-models-e2e");
    let data_dir = tmp.path.join("data");
    let config_path = data_dir.join("gesang.toml");

    assert!(
        run_gesang(&[
            "init",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--driver",
            "process",
            "--node-bin",
            "node",
            "--chopin-entry",
            chopin_entry.to_str().unwrap(),
            "--native-module",
            native_module.to_str().unwrap(),
        ])
        .status
        .success()
    );

    let mut cfg_text = fs::read_to_string(&config_path).unwrap();
    cfg_text = cfg_text.replace("personal_models = false", "personal_models = true");
    cfg_text.push_str(
        "\n[runtime.process.default_model]\nprovider = \"local-mock\"\nmodel_id = \"worker\"\n\n[runtime.process.review_model]\nprovider = \"local-mock\"\nmodel_id = \"worker\"\n",
    );
    fs::write(&config_path, cfg_text).unwrap();

    let inv_out = run_gesang(&[
        "invite",
        "issue",
        "--config",
        config_path.to_str().unwrap(),
        "--subject",
        "alice",
        "--json",
    ]);
    assert!(inv_out.status.success());
    let inv: Value = serde_json::from_slice(&inv_out.stdout).unwrap();
    let owner_id = inv["ownerId"].as_str().unwrap();
    let agent_id = inv["agentId"].as_str().unwrap();
    let invite_code = inv["code"].as_str().unwrap();

    write_mock_models(
        &data_dir
            .join("workspaces")
            .join(owner_id)
            .join(agent_id)
            .join("home"),
        &mock_llm_url,
    );

    let mut server_guard = ServerGuard(Some(
        Command::new(gesang_bin())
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
            .unwrap(),
    ));
    let server = server_guard.0.as_mut().unwrap();
    let mut ready_line = String::new();
    BufReader::new(server.stdout.take().unwrap())
        .read_line(&mut ready_line)
        .unwrap();
    let stderr = server.stderr.take().unwrap();
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            eprintln!("[personal-models stderr] {line}");
        }
    });
    let base_url = ready_line
        .trim()
        .strip_prefix("listening on ")
        .unwrap()
        .to_owned();

    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap();
    let token = pkce_login(&http, &base_url, invite_code, "models-phone").await;

    let grant: Value = http
        .put(format!("{base_url}/v1/agents/{agent_id}/grant"))
        .bearer_auth(&token)
        .json(&json!({ "mode": "full_access", "scopes": [] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!grant["id"].as_str().unwrap().is_empty());

    // Wait for spawned cloud runtime to become ready via GET /v1/agents/{id}/model-settings.
    let mut ready = false;
    for _ in 0..80 {
        let resp = http
            .get(format!("{base_url}/v1/agents/{agent_id}/model-settings"))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap();
        if resp.status() == StatusCode::OK {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(ready, "cloud runtime never became ready for model-settings");

    let secret = "sk-personal-secret-999";
    let set_resp = http
        .put(format!("{base_url}/v1/agents/{agent_id}/model-settings"))
        .bearer_auth(&token)
        .json(&json!({
            "action": "set",
            "provider": "local-mock",
            "key": secret
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(set_resp.status(), StatusCode::NO_CONTENT);

    let after_set_raw = http
        .get(format!("{base_url}/v1/agents/{agent_id}/model-settings"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        !after_set_raw.contains(secret),
        "plaintext API key leaked in GET model-settings: {after_set_raw}"
    );
    let after_set: Value = serde_json::from_str(&after_set_raw).unwrap();
    assert!(
        after_set["credentials"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["provider"] == "local-mock"),
        "expected local-mock in configured credentials: {after_set:?}"
    );

    let rem_resp = http
        .put(format!("{base_url}/v1/agents/{agent_id}/model-settings"))
        .bearer_auth(&token)
        .json(&json!({
            "action": "remove",
            "provider": "local-mock"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(rem_resp.status(), StatusCode::NO_CONTENT);

    let after_rem: Value = http
        .get(format!("{base_url}/v1/agents/{agent_id}/model-settings"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        !after_rem["credentials"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["provider"] == "local-mock"),
        "expected local-mock removed from credentials: {after_rem:?}"
    );

    let mut srv = server_guard.0.take().unwrap();
    send_sigterm(&srv);
    assert!(srv.wait().unwrap().success());
    mock_llm_handle.abort();
}
