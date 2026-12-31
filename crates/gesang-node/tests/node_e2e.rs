//! Real end-to-end tests for `gesang-node` against an in-process `GesangHost` hub.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{
    collections::BTreeSet,
    fs,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use axum::{Json, Router, extract::State, http::StatusCode, routing::post};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use gesang_api::{
    DecisionCardView, DecisionStatus, NodeEnrollmentResponse, NodeOs, PushProvider,
    PushRegistration, PushTarget, RemoteSessionMessageView, RemoteSessionView,
};
use gesang_core::{
    Activity, Admission, AuthorizePkceRequest, DEFAULT_ACCESS_TOKEN_TTL, DEFAULT_AUTH_CODE_TTL,
    DEFAULT_INVITE_TTL, DEFAULT_REFRESH_TOKEN_TTL, Error as CoreError, ExchangeAuthCodeRequest,
    FencingCapability, InstanceIntent, InstanceObservation, InstancePlan, InstanceProvider,
    InstancePurpose, IsolationLevel, Kernel, Owner, PayloadKey, PreparationProgress,
    PreviousWriter, RequiredCapabilities, Runtime, RuntimeCapabilities, RuntimeClaim,
    RuntimePolicy, Store, VerifiedIdentity,
};
use gesang_host::{
    AuthError, AuthenticatedCaller, CallerAuthenticator, EngineAdapter, EngineConnectionPolicy,
    EngineConnector, EngineEndpoint, GesangHost, PushDispatcher, UnifiedPushPolicy,
    UnifiedPushSender,
};
use gesang_node::{
    AdapterMode, NodeError, RunNodeOptions, WorkspaceAllowlist, enroll_with_hub,
    load_hook_endpoint, merge_claude_hooks_settings, run_node_daemon,
};
use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::{net::TcpListener, sync::watch};
use uuid::Uuid;

#[derive(Debug)]
struct StaticAuth {
    token: String,
    owner: Owner,
}

#[async_trait]
impl CallerAuthenticator for StaticAuth {
    async fn authenticate(&self, bearer_token: &str) -> Result<AuthenticatedCaller, AuthError> {
        if bearer_token == self.token {
            Ok(AuthenticatedCaller::owner(self.owner.clone()))
        } else {
            Err(AuthError::Unauthorized)
        }
    }
}

#[derive(Debug)]
struct UnusedConnector;

#[async_trait]
impl EngineConnector for UnusedConnector {
    async fn connect(&self, _runtime: &Runtime) -> gesang_core::Result<EngineEndpoint> {
        Err(CoreError::RuntimeNotReady)
    }
}

#[derive(Debug)]
struct UnusedProvider;

#[async_trait]
impl InstanceProvider for UnusedProvider {
    fn capabilities(&self) -> RuntimeCapabilities {
        RuntimeCapabilities {
            isolation: IsolationLevel::ProcessNamespace,
            survives_controller_restart: false,
            fencing: BTreeSet::from([FencingCapability::ProcessTermination]),
            supports_scale_to_zero: false,
        }
    }

    async fn plan(&self, _claim: &RuntimeClaim) -> gesang_core::Result<InstancePlan> {
        Ok(InstancePlan {
            purpose: InstancePurpose::Execution,
            provider: "unused-fixture".into(),
            schema_version: 1,
            definition: json!({}),
        })
    }

    async fn allocate(&self, intent: &InstanceIntent) -> gesang_core::Result<Admission> {
        Ok(Admission {
            runtime_id: intent.id,
            locator: "http://127.0.0.1:0".into(),
            engine_owner: "unused".into(),
            previous_writer: PreviousWriter::Absent,
        })
    }

    async fn activate(&self, _intent: &InstanceIntent) -> gesang_core::Result<PreparationProgress> {
        Ok(PreparationProgress::ExecutionAvailable)
    }

    async fn observe(&self, _runtime: &Runtime) -> gesang_core::Result<InstanceObservation> {
        Ok(InstanceObservation::Live(Activity::Unknown))
    }

    async fn retain_until(&self, _runtime: &Runtime, _until: Timestamp) -> gesang_core::Result<()> {
        Ok(())
    }

    async fn stop(&self, _runtime: &Runtime) -> gesang_core::Result<()> {
        Ok(())
    }
}

async fn setup_hub() -> (
    PathBuf,
    SocketAddr,
    String,
    Arc<Mutex<Vec<Value>>>,
    watch::Sender<bool>,
) {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let dir = std::env::temp_dir().join(format!("gesang-node-e2e-{}", Uuid::new_v4().simple()));
    fs::create_dir_all(&dir).unwrap();
    let store = Store::open_sqlite(&dir.join("platform.sqlite"), PayloadKey::new([3_u8; 32]))
        .await
        .unwrap();
    let owner = store
        .bind_owner(&VerifiedIdentity {
            issuer: "urn:gesang:test".into(),
            subject: "node-e2e".into(),
        })
        .await
        .unwrap();

    // Register a real loopback UnifiedPush receiver.
    let pushes: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let push_app = Router::new()
        .route(
            "/push",
            post(
                |State(log): State<Arc<Mutex<Vec<Value>>>>, Json(body): Json<Value>| async move {
                    log.lock().unwrap().push(body);
                    StatusCode::OK
                },
            ),
        )
        .with_state(pushes.clone());
    let push_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let push_addr = push_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(push_listener, push_app).await;
    });

    let invite = store
        .issue_invite(&owner, vec!["offline_access".into()], DEFAULT_INVITE_TTL)
        .await
        .unwrap();
    let verifier = "b".repeat(48);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let (code, _) = store
        .authorize_with_invite(&AuthorizePkceRequest {
            invite_code: invite.code.to_string(),
            client_id: "gesang-e2e".into(),
            redirect_uri: "dev.gesang.app:/oauth/callback".into(),
            code_challenge: challenge,
            code_challenge_method: "S256".into(),
            requested_scopes: vec![],
            device_name: "e2e-phone".into(),
            ttl: DEFAULT_AUTH_CODE_TTL,
        })
        .await
        .unwrap();
    let tokens = store
        .exchange_auth_code(&ExchangeAuthCodeRequest {
            code: code.to_string(),
            client_id: "gesang-e2e".into(),
            redirect_uri: "dev.gesang.app:/oauth/callback".into(),
            code_verifier: verifier,
            access_ttl: DEFAULT_ACCESS_TOKEN_TTL,
            refresh_ttl: DEFAULT_REFRESH_TOKEN_TTL,
        })
        .await
        .unwrap();
    store
        .register_device_push(
            &owner,
            tokens.device_id,
            &PushRegistration {
                provider: PushProvider::UnifiedPush,
                project_id: String::new(),
                target: PushTarget::UnifiedPush {
                    endpoint: format!("http://{push_addr}/push"),
                },
            },
        )
        .await
        .unwrap();

    let push_policy = UnifiedPushPolicy {
        allowed_origins: vec![],
        allow_insecure_local: true,
    };
    let sender = UnifiedPushSender::new(reqwest::Client::new(), None, push_policy.clone()).unwrap();
    let dispatcher = PushDispatcher::new(store.clone(), vec![Arc::new(sender)]);
    let owner_token = "e2e-owner-token".to_owned();
    let auth = Arc::new(StaticAuth {
        token: owner_token.clone(),
        owner,
    });
    let engine = Arc::new(
        EngineAdapter::new(
            store.clone(),
            Arc::new(UnusedConnector),
            EngineConnectionPolicy {
                operation_timeout: Duration::from_secs(5),
                idle_timeout: Duration::from_secs(30),
            },
        )
        .unwrap(),
    );
    let kernel = Arc::new(
        Kernel::new(
            store,
            Arc::new(UnusedProvider),
            engine.clone(),
            RuntimePolicy {
                lease: SignedDuration::from_secs(60),
                delivery_lease: SignedDuration::from_secs(10),
                retry_delay: SignedDuration::from_secs(1),
                recovery_interval: SignedDuration::from_secs(5),
                required_capabilities: RequiredCapabilities::default(),
            },
        )
        .unwrap(),
    );
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let host = GesangHost::builder(kernel, engine, auth)
        .unified_push_policy(push_policy)
        .push_dispatcher(dispatcher)
        .shutdown(shutdown_rx.clone())
        .build()
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = host.router();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router)
            .with_graceful_shutdown(async move {
                let mut rx = shutdown_rx;
                let _ = rx.changed().await;
            })
            .await;
    });
    (dir, addr, owner_token, pushes, shutdown_tx)
}

#[cfg(unix)]
fn write_fake_orca_script(dir: &Path, log_path: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let script_path = dir.join("fake-orca.sh");
    let script = format!(
        r#"#!/bin/sh
echo "$*" >> "{log}"
case "$1 $2" in
  "agent list")
    echo '[{{"sessionId":"orca-chat-1","kind":"chat","title":"Review PR","workspace":"gesang","status":"working"}}]'
    ;;
  "agent read")
    echo '[{{"id":"m1","role":"assistant","text":"Tests are green"}}]'
    ;;
  "agent send")
    echo '{{"ok":true}}'
    ;;
  "bot item")
    echo '[]'
    ;;
  *)
    echo '{{}}'
    ;;
esac
"#,
        log = log_path.display()
    );
    fs::write(&script_path, script).unwrap();
    let mut perms = fs::metadata(&script_path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script_path, perms).unwrap();
    script_path
}

#[tokio::test]
async fn enroll_orca_sync_send_fetch_status_refresh_and_revocation() {
    let (dir, addr, owner_token, _pushes, shutdown_tx) = setup_hub().await;
    let base = format!("http://{addr}");
    let http = reqwest::Client::new();

    let state_dir = dir.join("node-state");
    let workspace_root = dir.join("ws");
    fs::create_dir_all(&workspace_root).unwrap();

    #[cfg(unix)]
    let orca_log = dir.join("orca-calls.log");
    #[cfg(unix)]
    let fake_orca = write_fake_orca_script(&dir, &orca_log);

    // 1. Issue enrollment token and enroll node.
    let inv: NodeEnrollmentResponse = http
        .post(format!("{base}/v1/nodes/enrollments"))
        .bearer_auth(&owner_token)
        .json(&json!({ "name": "mac-test", "tags": ["orca"] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let creds = enroll_with_hub(
        &base,
        &inv.enrollment_token,
        None,
        NodeOs::Macos,
        vec!["orca".into()],
        &state_dir,
    )
    .await
    .unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(state_dir.join("credentials.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    // 2. Start daemon with fake Orca adapter.
    let (node_shutdown_tx, node_shutdown_rx) = watch::channel(false);
    let node_task = tokio::spawn(run_node_daemon(
        creds.clone(),
        RunNodeOptions {
            state_dir: state_dir.clone(),
            adapter: AdapterMode::Orca,
            workspace_roots: vec![workspace_root],
            #[cfg(unix)]
            orca_bin: fake_orca.to_string_lossy().into_owned(),
            #[cfg(not(unix))]
            orca_bin: "orca".into(),
            claude_bin: "claude".into(),
            hook_port: 0,
            permission_timeout: Some(Duration::from_millis(200)),
            orca_poll_interval: Some(Duration::from_secs(60)),
        },
        node_shutdown_rx,
    ));

    // Wait for session sync to land in Hub.
    let mut sessions: Vec<RemoteSessionView> = Vec::new();
    for _ in 0..40 {
        sessions = http
            .get(format!("{base}/v1/nodes/sessions"))
            .bearer_auth(&owner_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if !sessions.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].session_id, "orca-chat-1");

    // 3. Proxy fetch_messages through live WS tunnel to fake orca.
    let msgs: Vec<RemoteSessionMessageView> = http
        .get(format!(
            "{base}/v1/nodes/{}/sessions/orca-chat-1/messages?limit=10",
            creds.node_id
        ))
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].text, "Tests are green");

    // 4. Send message via mobile route -> delivered to fake orca.
    let send_status = http
        .post(format!(
            "{base}/v1/nodes/{}/sessions/orca-chat-1/messages",
            creds.node_id
        ))
        .bearer_auth(&owner_token)
        .json(&json!({ "requestId": Uuid::new_v4(), "text": "ship it" }))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(send_status, StatusCode::ACCEPTED);
    tokio::time::sleep(Duration::from_millis(120)).await;
    #[cfg(unix)]
    {
        let log = fs::read_to_string(&orca_log).unwrap();
        assert!(log.contains("agent send --json -- orca-chat-1 ship it"));
    }

    // 5. Trigger /hook/orca/status with valid X-Gesang-Hook-Token (reject invalid token).
    let ep = load_hook_endpoint(&state_dir).unwrap();
    let bad_hook = http
        .post(format!("http://127.0.0.1:{}/hook/orca/status", ep.port))
        .header("X-Gesang-Hook-Token", "wrong")
        .json(&json!({ "state": "blocked" }))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(bad_hook, StatusCode::UNAUTHORIZED);
    let ok_hook = http
        .post(format!("http://127.0.0.1:{}/hook/orca/status", ep.port))
        .header("X-Gesang-Hook-Token", ep.token.as_str())
        .json(&json!({ "state": "blocked" }))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(ok_hook, StatusCode::OK);

    // 6. Revoke node via Hub -> daemon reconnect hits 401 and exits cleanly with NodeError::Unauthorized.
    let del_status = http
        .delete(format!("{base}/v1/nodes/{}", creds.node_id))
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(del_status, StatusCode::NO_CONTENT);
    let exit_res = tokio::time::timeout(Duration::from_secs(5), node_task)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(exit_res, Err(NodeError::Unauthorized(401 | 403))));

    let _ = node_shutdown_tx.send(true);
    let _ = shutdown_tx.send(true);
}

#[tokio::test]
async fn claude_local_permission_bridge_race_timeout_and_guardrails() {
    let (dir, addr, owner_token, pushes, shutdown_tx) = setup_hub().await;
    let base = format!("http://{addr}");
    let http = reqwest::Client::new();

    let state_dir = dir.join("claude-state");
    let workspace_root = dir.join("ws");
    fs::create_dir_all(&workspace_root).unwrap();

    let inv: NodeEnrollmentResponse = http
        .post(format!("{base}/v1/nodes/enrollments"))
        .bearer_auth(&owner_token)
        .json(&json!({ "name": "linux-test", "tags": ["claude"] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let creds = enroll_with_hub(
        &base,
        &inv.enrollment_token,
        None,
        NodeOs::Linux,
        vec!["claude".into()],
        &state_dir,
    )
    .await
    .unwrap();

    let (node_shutdown_tx, node_shutdown_rx) = watch::channel(false);
    let _node_task = tokio::spawn(run_node_daemon(
        creds.clone(),
        RunNodeOptions {
            state_dir: state_dir.clone(),
            adapter: AdapterMode::Claude,
            workspace_roots: vec![workspace_root],
            orca_bin: "orca".into(),
            claude_bin: "claude".into(),
            hook_port: 0,
            permission_timeout: Some(Duration::from_millis(2_000)),
            orca_poll_interval: None,
        },
        node_shutdown_rx,
    ));

    // Wait for hook-endpoint.json to be written.
    let ep = loop {
        if let Ok(ep) = load_hook_endpoint(&state_dir) {
            break ep;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    tokio::time::sleep(Duration::from_millis(120)).await;
    let hook_base = format!("http://127.0.0.1:{}", ep.port);

    // Guardrail 1: ExitPlanMode returns {} immediately with zero Hub cards.
    let plan_resp: Value = http
        .post(format!("{hook_base}/hook/claude/permission-request"))
        .header("X-Gesang-Hook-Token", ep.token.as_str())
        .json(&json!({
            "session_id": "s1",
            "tool_name": "ExitPlanMode",
            "tool_input": {}
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(plan_resp, json!({}));

    // Guardrail 2: background subagent (agent_id present) returns {} immediately.
    let sub_resp: Value = http
        .post(format!("{hook_base}/hook/claude/permission-request"))
        .header("X-Gesang-Hook-Token", ep.token.as_str())
        .json(&json!({
            "session_id": "s1",
            "agent_id": "sub-agent-9",
            "tool_name": "Bash",
            "tool_input": { "command": "ls" }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sub_resp, json!({}));

    // Scenario A: Mobile wins!
    http.post(format!("{hook_base}/hook/claude/lifecycle"))
        .header("X-Gesang-Hook-Token", ep.token.as_str())
        .json(&json!({
            "hook_event_name": "PreToolUse",
            "session_id": "s-mobile",
            "tool_use_id": "tu-1",
            "tool_name": "Bash",
            "prompt_id": "p1",
            "tool_input": { "command": "cargo test" }
        }))
        .send()
        .await
        .unwrap();

    let hook_http = http.clone();
    let hook_token = ep.token.as_str().to_owned();
    let hook_url = format!("{hook_base}/hook/claude/permission-request");
    let perm_task = tokio::spawn(async move {
        hook_http
            .post(hook_url)
            .header("X-Gesang-Hook-Token", hook_token)
            .json(&json!({
                "session_id": "s-mobile",
                "tool_name": "Bash",
                "prompt_id": "p1",
                "tool_input": { "command": "cargo test" }
            }))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    });

    // Wait for Hub decision card + loopback UnifiedPush.
    let mut pending: Vec<DecisionCardView> = Vec::new();
    for _ in 0..40 {
        pending = http
            .get(format!("{base}/v1/decisions?status=pending"))
            .bearer_auth(&owner_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if !pending.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(pending.len(), 1);
    let decision_id = pending[0].decision_id;
    assert!(!pushes.lock().unwrap().is_empty());

    // Mobile resolves with allow.
    http.post(format!("{base}/v1/decisions/{decision_id}/resolve"))
        .bearer_auth(&owner_token)
        .json(&json!({ "requestId": Uuid::new_v4(), "optionId": "allow" }))
        .send()
        .await
        .unwrap();
    let perm_out = perm_task.await.unwrap();
    assert_eq!(
        perm_out["hookSpecificOutput"]["decision"]["behavior"],
        "allow"
    );

    // PostToolUse settles decision as resolved (winner: mobile).
    http.post(format!("{hook_base}/hook/claude/lifecycle"))
        .header("X-Gesang-Hook-Token", ep.token.as_str())
        .json(&json!({
            "hook_event_name": "PostToolUse",
            "session_id": "s-mobile",
            "tool_use_id": "tu-1",
            "tool_name": "Bash"
        }))
        .send()
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;

    // Scenario B: Terminal wins (PostToolUse fires before mobile answers).
    http.post(format!("{hook_base}/hook/claude/lifecycle"))
        .header("X-Gesang-Hook-Token", ep.token.as_str())
        .json(&json!({
            "hook_event_name": "PreToolUse",
            "session_id": "s-term",
            "tool_use_id": "tu-2",
            "tool_name": "Bash",
            "prompt_id": "p2",
            "tool_input": { "command": "echo hi" }
        }))
        .send()
        .await
        .unwrap();
    let hook_http2 = http.clone();
    let hook_token2 = ep.token.as_str().to_owned();
    let hook_url2 = format!("{hook_base}/hook/claude/permission-request");
    let perm_term_task = tokio::spawn(async move {
        hook_http2
            .post(hook_url2)
            .header("X-Gesang-Hook-Token", hook_token2)
            .json(&json!({
                "session_id": "s-term",
                "tool_name": "Bash",
                "prompt_id": "p2",
                "tool_input": { "command": "echo hi" }
            }))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    });
    tokio::time::sleep(Duration::from_millis(60)).await;
    http.post(format!("{hook_base}/hook/claude/lifecycle"))
        .header("X-Gesang-Hook-Token", ep.token.as_str())
        .json(&json!({
            "hook_event_name": "PostToolUse",
            "session_id": "s-term",
            "tool_use_id": "tu-2",
            "tool_name": "Bash"
        }))
        .send()
        .await
        .unwrap();
    let term_out = perm_term_task.await.unwrap();
    assert_eq!(term_out, json!({}));
    tokio::time::sleep(Duration::from_millis(80)).await;

    let all: Vec<DecisionCardView> = http
        .get(format!("{base}/v1/decisions"))
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        all.iter()
            .any(|d| d.decision_id == decision_id && d.status == DecisionStatus::Resolved)
    );
    assert!(all.iter().any(|d| d.status == DecisionStatus::Superseded));

    // Scenario C: Timeout fallback returns {} cleanly.
    http.post(format!("{hook_base}/hook/claude/lifecycle"))
        .header("X-Gesang-Hook-Token", ep.token.as_str())
        .json(&json!({
            "hook_event_name": "PreToolUse",
            "session_id": "s-timeout",
            "tool_use_id": "tu-3",
            "tool_name": "Bash",
            "prompt_id": "p3",
            "tool_input": { "command": "sleep 1" }
        }))
        .send()
        .await
        .unwrap();
    let timeout_out: Value = http
        .post(format!("{hook_base}/hook/claude/permission-request"))
        .header("X-Gesang-Hook-Token", ep.token.as_str())
        .json(&json!({
            "session_id": "s-timeout",
            "tool_name": "Bash",
            "prompt_id": "p3",
            "tool_input": { "command": "sleep 1" }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(timeout_out, json!({}));

    let _ = node_shutdown_tx.send(true);
    let _ = shutdown_tx.send(true);
}

#[test]
fn workspace_allowlist_rejects_traversal_and_outside_paths() {
    let base = std::env::temp_dir().join(format!("gesang-allow-{}", Uuid::new_v4().simple()));
    let allowed = base.join("allowed");
    let sub = allowed.join("repo-a");
    let outside = base.join("outside");
    fs::create_dir_all(&sub).unwrap();
    fs::create_dir_all(&outside).unwrap();

    let list = WorkspaceAllowlist::from_roots(std::slice::from_ref(&allowed)).unwrap();
    assert!(list.resolve("repo-a").is_ok());
    assert!(list.resolve("../outside").is_err());
    assert!(list.resolve(&outside.to_string_lossy()).is_err());
    assert!(list.resolve("repo-a/../../outside").is_err());
}

#[test]
fn claude_hooks_merge_preserves_existing_and_is_idempotent() {
    let state_dir = PathBuf::from("state with spaces");
    let initial = json!({
        "theme": "dark",
        "hooks": {
            "PreToolUse": [{ "hooks": [{ "type": "command", "command": "my-custom-hook" }] }]
        }
    });
    let merged_once = merge_claude_hooks_settings(initial, &state_dir);
    let merged_twice = merge_claude_hooks_settings(merged_once.clone(), &state_dir);
    assert_eq!(merged_once, merged_twice);
    assert_eq!(merged_twice["theme"], "dark");
    assert_eq!(
        merged_twice["hooks"]["PreToolUse"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let perm_entry = &merged_twice["hooks"]["PermissionRequest"][0]["hooks"][0];
    assert_eq!(perm_entry["timeout"], 3600);
    assert!(
        perm_entry["command"]
            .as_str()
            .unwrap()
            .contains("'state with spaces'")
    );
}

#[cfg(unix)]
fn write_real_envelope_orca_script(dir: &Path, log_path: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let script_path = dir.join("real-orca.sh");
    let script = format!(
        r#"#!/bin/sh
echo "$*" >> "{log}"
case "$1 $2 $3" in
  "agent list --json")
    echo '{{"id":"req-1","ok":true,"result":{{"agents":[{{"orcaSessionId":"orca-env-1","kind":"chat","title":"Envelope chat","workspace":"gesang","status":"working","lastAssistantMessage":"Ready to ship"}}]}}}}'
    ;;
  "agent read --limit=10")
    echo '{{"id":"req-2","ok":true,"result":{{"entries":[{{"kind":"message","role":"assistant","text":"Hello from envelope"}},{{"kind":"tool","name":"Bash","state":"completed"}}]}}}}'
    ;;
  "agent send --json")
    sleep 0.3
    echo '{{"id":"req-3","ok":true,"result":{{"sent":true}}}}'
    ;;
  "agent launch --agent="*)
    echo '{{"id":"req-4","ok":true,"result":{{"launched":true}}}}'
    ;;
  "bot item list")
    echo '{{"id":"req-5","ok":true,"result":{{"items":[{{"number":7,"version":2,"status":"needs-you","title":"Pick release channel","question":{{"prompt":"Which channel?","options":[{{"id":"stable","label":"Stable"}},{{"id":"beta","label":"Beta"}}]}}}}]}}}}'
    ;;
  "bot item set")
    echo '{{"id":"req-6","ok":true,"result":{{"updated":true}}}}'
    ;;
  *)
    echo '{{"id":"req-0","ok":true,"result":{{}}}}'
    ;;
esac
"#,
        log = log_path.display()
    );
    fs::write(&script_path, script).unwrap();
    let mut perms = fs::metadata(&script_path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script_path, perms).unwrap();
    script_path
}

#[cfg(unix)]
#[tokio::test]
async fn real_orca_envelopes_both_mode_routing_nonblocking_ws_and_ask_user_question() {
    let (dir, addr, owner_token, _pushes, shutdown_tx) = setup_hub().await;
    let base = format!("http://{addr}");
    let http = reqwest::Client::new();

    let state_dir = dir.join("both-state");
    let workspace_root = dir.join("ws");
    let repo_dir = workspace_root.join("gesang");
    fs::create_dir_all(&repo_dir).unwrap();
    let orca_log = dir.join("real-orca-calls.log");
    let fake_orca = write_real_envelope_orca_script(&dir, &orca_log);

    // Create a fake claude transcript inside the allowlisted workspace root so ClaudeAdapter owns claude-sess-1.
    let transcript_path = workspace_root.join("claude-sess-1.jsonl");
    fs::write(
        &transcript_path,
        r#"{"id":"c1","role":"assistant","text":"Hello from Claude transcript"}
"#,
    )
    .unwrap();

    let inv: NodeEnrollmentResponse = http
        .post(format!("{base}/v1/nodes/enrollments"))
        .bearer_auth(&owner_token)
        .json(&json!({ "name": "both-node", "tags": ["both"] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let creds = enroll_with_hub(
        &base,
        &inv.enrollment_token,
        None,
        NodeOs::Macos,
        vec!["both".into()],
        &state_dir,
    )
    .await
    .unwrap();

    let (node_shutdown_tx, node_shutdown_rx) = watch::channel(false);
    let _node_task = tokio::spawn(run_node_daemon(
        creds.clone(),
        RunNodeOptions {
            state_dir: state_dir.clone(),
            adapter: AdapterMode::Both,
            workspace_roots: vec![workspace_root.clone()],
            orca_bin: fake_orca.to_string_lossy().into_owned(),
            claude_bin: "claude".into(),
            hook_port: 0,
            permission_timeout: Some(Duration::from_secs(5)),
            orca_poll_interval: Some(Duration::from_secs(60)),
        },
        node_shutdown_rx,
    ));

    let ep = loop {
        if let Ok(ep) = load_hook_endpoint(&state_dir) {
            break ep;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let hook_base = format!("http://127.0.0.1:{}", ep.port);

    // Wait for initial Orca envelope sync and bot item decision card.
    let mut sessions: Vec<RemoteSessionView> = Vec::new();
    for _ in 0..40 {
        sessions = http
            .get(format!("{base}/v1/nodes/sessions"))
            .bearer_auth(&owner_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if sessions.iter().any(|s| s.session_id == "orca-env-1") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let orca_sess = sessions
        .iter()
        .find(|s| s.session_id == "orca-env-1")
        .unwrap();
    assert_eq!(
        orca_sess.last_message_preview.as_deref(),
        Some("Ready to ship")
    );

    // Register a live Claude session and trigger an Orca status refresh (full_snapshot: true).
    // AdapterMode::Both MUST merge Claude sessions so claude-sess-1 is NOT wiped.
    http.post(format!("{hook_base}/hook/claude/lifecycle"))
        .header("X-Gesang-Hook-Token", ep.token.as_str())
        .json(&json!({
            "hook_event_name": "SessionStart",
            "session_id": "claude-sess-1",
            "cwd": repo_dir.to_string_lossy(),
            "transcript_path": transcript_path.to_string_lossy(),
        }))
        .send()
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    http.post(format!("{hook_base}/hook/orca/status"))
        .header("X-Gesang-Hook-Token", ep.token.as_str())
        .json(&json!({ "state": "working" }))
        .send()
        .await
        .unwrap();
    let mut merged_sessions: Vec<RemoteSessionView> = Vec::new();
    for _ in 0..60 {
        merged_sessions = http
            .get(format!("{base}/v1/nodes/sessions"))
            .bearer_auth(&owner_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if merged_sessions.iter().any(|s| s.session_id == "orca-env-1")
            && merged_sessions
                .iter()
                .any(|s| s.session_id == "claude-sess-1")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(merged_sessions.iter().any(|s| s.session_id == "orca-env-1"));
    assert!(
        merged_sessions
            .iter()
            .any(|s| s.session_id == "claude-sess-1")
    );

    // Ownership routing: fetch_messages routes to Claude transcript vs Orca result.entries.
    let orca_msgs: Vec<RemoteSessionMessageView> = http
        .get(format!(
            "{base}/v1/nodes/{}/sessions/orca-env-1/messages?limit=10",
            creds.node_id
        ))
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(orca_msgs.len(), 2);
    assert_eq!(orca_msgs[0].text, "Hello from envelope");
    assert_eq!(orca_msgs[1].text, "[tool: Bash (completed)]");

    let claude_msgs: Vec<RemoteSessionMessageView> = http
        .get(format!(
            "{base}/v1/nodes/{}/sessions/claude-sess-1/messages?limit=10",
            creds.node_id
        ))
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(claude_msgs.len(), 1);
    assert_eq!(claude_msgs[0].text, "Hello from Claude transcript");

    // Verify orca spawn_session uses `--agent ... --worktree path:...`.
    let spawn_status = http
        .post(format!("{base}/v1/nodes/{}/sessions", creds.node_id))
        .bearer_auth(&owner_token)
        .json(&json!({
            "requestId": Uuid::new_v4(),
            "adapter": "workspace_chat",
            "workspace": "gesang",
            "prompt": "hello launch"
        }))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(spawn_status, StatusCode::ACCEPTED);
    tokio::time::sleep(Duration::from_millis(120)).await;
    let log_after_spawn = fs::read_to_string(&orca_log).unwrap();
    let expected_wt = format!(
        "--worktree=path:{}",
        fs::canonicalize(&repo_dir).unwrap().display()
    );
    assert!(
        log_after_spawn.contains("agent launch --agent=claude"),
        "log: {log_after_spawn}"
    );
    assert!(
        log_after_spawn.contains(&expected_wt),
        "expected {expected_wt} in log: {log_after_spawn}"
    );

    // Resolve Orca bot item decision (approved: false) -> MUST use --status in-progress
    // and emit DecisionSettled so Hub settles card to resolved!
    let bot_decisions: Vec<DecisionCardView> = http
        .get(format!("{base}/v1/decisions?status=pending"))
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bot_card = bot_decisions
        .iter()
        .find(|d| d.title == "Pick release channel")
        .unwrap();
    assert_eq!(bot_card.options.len(), 2);
    http.post(format!(
        "{base}/v1/decisions/{}/resolve",
        bot_card.decision_id
    ))
    .bearer_auth(&owner_token)
    .json(&json!({
        "requestId": Uuid::new_v4(),
        "approved": false,
        "reason": "hold release"
    }))
    .send()
    .await
    .unwrap();
    for _ in 0..40 {
        let all: Vec<DecisionCardView> = http
            .get(format!("{base}/v1/decisions"))
            .bearer_auth(&owner_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if all
            .iter()
            .any(|d| d.decision_id == bot_card.decision_id && d.status == DecisionStatus::Resolved)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let log_after_bot = fs::read_to_string(&orca_log).unwrap();
    assert!(log_after_bot.contains("--status=in-progress"));
    assert!(log_after_bot.contains("Rejected via mobile:"));

    // Non-blocking WS loop + real AskUserQuestion schema (`questions[0].options[].label` + `updatedInput.answers`).
    let ask_input = json!({
        "questions": [{
            "question": "Which branch?",
            "header": "Branch",
            "options": [
                { "label": "main", "description": "Default" },
                { "label": "dev", "description": "Development" }
            ],
            "multiSelect": false
        }]
    });
    http.post(format!("{hook_base}/hook/claude/lifecycle"))
        .header("X-Gesang-Hook-Token", ep.token.as_str())
        .json(&json!({
            "hook_event_name": "PreToolUse",
            "session_id": "claude-sess-1",
            "tool_use_id": "ask-1",
            "tool_name": "AskUserQuestion",
            "prompt_id": "pa1",
            "tool_input": ask_input,
        }))
        .send()
        .await
        .unwrap();

    let hook_http = http.clone();
    let hook_tok = ep.token.as_str().to_owned();
    let hook_url = format!("{hook_base}/hook/claude/permission-request");
    let ask_input_clone = ask_input.clone();
    let ask_task = tokio::spawn(async move {
        hook_http
            .post(hook_url)
            .header("X-Gesang-Hook-Token", hook_tok)
            .json(&json!({
                "session_id": "claude-sess-1",
                "tool_name": "AskUserQuestion",
                "prompt_id": "pa1",
                "tool_input": ask_input_clone,
            }))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    });

    let mut ask_card = None;
    for _ in 0..40 {
        let pending: Vec<DecisionCardView> = http
            .get(format!("{base}/v1/decisions?status=pending"))
            .bearer_auth(&owner_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if let Some(c) = pending.into_iter().find(|d| d.summary == "Which branch?") {
            ask_card = Some(c);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let ask_card = ask_card.expect("expected AskUserQuestion card");
    assert_eq!(ask_card.options[0].label, "main");
    assert_eq!(ask_card.options[1].label, "dev");

    // Fire a slow (300ms) Orca send_message command right before resolving AskUserQuestion.
    let start = tokio::time::Instant::now();
    http.post(format!(
        "{base}/v1/nodes/{}/sessions/orca-env-1/messages",
        creds.node_id
    ))
    .bearer_auth(&owner_token)
    .json(&json!({ "requestId": Uuid::new_v4(), "text": "slow-command" }))
    .send()
    .await
    .unwrap();
    http.post(format!(
        "{base}/v1/decisions/{}/resolve",
        ask_card.decision_id
    ))
    .bearer_auth(&owner_token)
    .json(&json!({
        "requestId": Uuid::new_v4(),
        "optionId": ask_card.options[1].id,
    }))
    .send()
    .await
    .unwrap();
    let ask_out = ask_task.await.unwrap();
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_millis(250),
        "DecisionResolve stalled behind slow send_message: {elapsed:?}"
    );
    assert_eq!(
        ask_out["hookSpecificOutput"]["decision"]["updatedInput"]["answers"]["Which branch?"],
        "dev"
    );
    assert_eq!(
        ask_out["hookSpecificOutput"]["decision"]["updatedInput"]["questions"],
        ask_input["questions"]
    );

    let _ = node_shutdown_tx.send(true);
    let _ = shutdown_tx.send(true);
}

#[cfg(unix)]
#[tokio::test]
async fn orca_adapter_matches_pane_key_to_terminal_handle_for_read_and_send() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("gesang-orca-term-{}", Uuid::new_v4().simple()));
    fs::create_dir_all(&dir).unwrap();
    let log_path = dir.join("orca-term.log");
    let script_path = dir.join("fake-orca-term.sh");
    let script = format!(
        r#"#!/bin/sh
echo "$*" >> "{log}"
case "$1 $2" in
  "agent list")
    echo '{{"ok":true,"result":{{"agents":[{{"orcaSessionId":"term-agent-1","kind":"terminal","paneKey":"tab1:leaf2","title":"Shell Agent","workspace":"gesang","status":"working"}}]}}}}'
    ;;
  "terminal list")
    echo '{{"ok":true,"result":{{"terminals":[{{"handle":"term_abc123","tabId":"tab1","leafId":"leaf2","worktreeId":"wt1","connected":true,"writable":true}}]}}}}'
    ;;
  "terminal read")
    echo '{{"ok":true,"result":{{"screen":"prompt$ ready"}}}}'
    ;;
  "terminal send")
    echo '{{"ok":true,"result":{{"sent":true}}}}'
    ;;
  *)
    echo '{{"ok":true,"result":{{}}}}'
    ;;
esac
"#,
        log = log_path.display()
    );
    fs::write(&script_path, script).unwrap();
    let mut perms = fs::metadata(&script_path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script_path, perms).unwrap();

    let (tx, _rx) = tokio::sync::mpsc::channel(16);
    let allowlist = WorkspaceAllowlist::from_roots(std::slice::from_ref(&dir)).unwrap();
    let adapter =
        gesang_node::OrcaAdapter::new(script_path.to_string_lossy().into_owned(), allowlist, tx);

    let sessions = adapter.poll_sessions().await.unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(
        sessions[0].adapter,
        gesang_api::SessionAdapter::TerminalSession
    );

    let msgs = adapter.fetch_messages("term-agent-1", 10).await.unwrap();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].text, "prompt$ ready");

    adapter
        .send_message("term-agent-1", "ls -la")
        .await
        .unwrap();
    let calls = fs::read_to_string(&log_path).unwrap();
    assert!(calls.contains("terminal read --terminal=term_abc123 --screen --json"));
    assert!(calls.contains("terminal send --terminal=term_abc123 --text=ls -la --enter --json"));
}

#[cfg(unix)]
#[tokio::test]
async fn orca_adapter_enumerates_multiple_bots_without_item_number_collision() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("gesang-orca-bots-{}", Uuid::new_v4().simple()));
    fs::create_dir_all(&dir).unwrap();
    let log_path = dir.join("orca-bots.log");
    let script_path = dir.join("fake-orca-bots.sh");
    let script = format!(
        r#"#!/bin/sh
echo "$*" >> "{log}"
case "$1 $2 $3" in
  "bot list --json")
    echo '{{"ok":true,"result":{{"bots":[{{"id":"b1","name":"botA","paused":false}},{{"id":"b2","name":"botB","paused":false}},{{"id":"b3","name":"pausedBot","paused":true}}]}}}}'
    ;;
  "bot item list")
    echo '{{"ok":true,"result":{{"items":[{{"number":1,"version":3,"status":"needs-you","title":"Approve step","summary":"Confirm action"}}]}}}}'
    ;;
  "bot item set")
    echo '{{"ok":true,"result":{{"updated":true}}}}'
    ;;
  *)
    echo '{{"ok":true,"result":{{}}}}'
    ;;
esac
"#,
        log = log_path.display()
    );
    fs::write(&script_path, script).unwrap();
    let mut perms = fs::metadata(&script_path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script_path, perms).unwrap();

    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    let allowlist = WorkspaceAllowlist::from_roots(std::slice::from_ref(&dir)).unwrap();
    let adapter =
        gesang_node::OrcaAdapter::new(script_path.to_string_lossy().into_owned(), allowlist, tx);

    adapter.poll_bot_items().await;
    let mut opened = Vec::new();
    while let Ok(frame) = rx.try_recv() {
        if let gesang_api::NodeTunnelClientFrame::DecisionOpen { decision } = frame {
            opened.push(*decision);
        }
    }
    assert_eq!(opened.len(), 2);
    assert_eq!(opened[0].external_ref, "orca-item:botA:1:3");
    assert_eq!(opened[0].title, "[botA] Approve step");
    assert_eq!(opened[1].external_ref, "orca-item:botB:1:3");
    assert_eq!(opened[1].title, "[botB] Approve step");

    let res = adapter
        .resolve_decision(
            Some(Uuid::new_v4()),
            "orca-item:botB:1:3",
            &gesang_node::PendingResolution {
                option_id: None,
                free_text: Some("go ahead".to_owned()),
                approved: Some(true),
                reason: None,
            },
        )
        .await
        .expect("should match botB item");
    assert!(res.is_ok());

    let calls = fs::read_to_string(&log_path).unwrap();
    assert!(!calls.contains("--bot pausedBot"));
    assert!(calls.contains("bot item list --bot botA --status needs-you --json"));
    assert!(calls.contains("bot item list --bot botB --status needs-you --json"));
    assert!(calls.contains("bot item set 1 --bot=botB --expected-version=3 --status=in-progress"));
}

#[tokio::test]
async fn claude_session_start_injects_approved_hub_memory_and_fails_open() {
    let (dir, addr, owner_token, _pushes, shutdown_tx) = setup_hub().await;
    let base = format!("http://{addr}");
    let http = reqwest::Client::new();

    let inv: NodeEnrollmentResponse = http
        .post(format!("{base}/v1/nodes/enrollments"))
        .bearer_auth(&owner_token)
        .json(&json!({ "name": "mem-node", "tags": ["linux"] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let state_dir = dir.join("mem-node-state");
    let creds = enroll_with_hub(
        &base,
        &inv.enrollment_token,
        None,
        NodeOs::Linux,
        vec!["linux".into()],
        &state_dir,
    )
    .await
    .unwrap();

    let (tx, _rx) = tokio::sync::mpsc::channel(16);
    let allowlist = WorkspaceAllowlist::from_roots(std::slice::from_ref(&dir)).unwrap();
    let adapter =
        gesang_node::ClaudeAdapter::new("claude".to_owned(), allowlist.clone(), tx.clone())
            .with_hub_memory(base.clone(), creds.node_token.clone());

    // 1. With 0 approved memories, SessionStart fails open to {}.
    let empty_hook = adapter
        .handle_lifecycle(json!({
            "hook_event_name": "SessionStart",
            "session_id": "sess-mem-1",
            "cwd": dir.to_string_lossy()
        }))
        .await;
    assert_eq!(empty_hook, json!({}));

    // 2. Propose and approve a memory as owner.
    let proposed: gesang_api::ProposeMemoryResponse = http
        .post(format!("{base}/v1/memory/propose"))
        .bearer_auth(creds.node_token.as_str())
        .json(&json!({
            "category": "rule",
            "scope": "global",
            "title": "Keep commits signed off",
            "body": "Always pass -s on git commit for DCO sign-off."
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    http.post(format!(
        "{base}/v1/decisions/{}/resolve",
        proposed.decision.decision_id
    ))
    .bearer_auth(&owner_token)
    .json(&json!({ "requestId": Uuid::new_v4(), "optionId": "approve", "approved": true }))
    .send()
    .await
    .unwrap();

    // 3. A fresh cold SessionStart fetches the approved memory via HTTP and injects additionalContext.
    let fresh_adapter =
        gesang_node::ClaudeAdapter::new("claude".to_owned(), allowlist.clone(), tx.clone())
            .with_hub_memory(base.clone(), creds.node_token.clone());
    let injected = fresh_adapter
        .handle_lifecycle(json!({
            "hook_event_name": "SessionStart",
            "session_id": "sess-mem-2",
            "cwd": dir.to_string_lossy()
        }))
        .await;
    assert_eq!(
        injected["hookSpecificOutput"]["hookEventName"],
        "SessionStart"
    );
    let ctx = injected["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(ctx.contains("Keep commits signed off"));
    assert!(ctx.contains("DCO sign-off"));

    // 4. Non-existent Hub endpoint fails open with explicit degraded notice (never silent {}).
    let offline_adapter =
        gesang_node::ClaudeAdapter::new("claude".to_owned(), allowlist.clone(), tx.clone())
            .with_hub_memory("http://127.0.0.1:1".to_owned(), creds.node_token.clone());
    let offline_hook = offline_adapter
        .handle_lifecycle(json!({
            "hook_event_name": "SessionStart",
            "session_id": "sess-mem-3",
            "cwd": dir.to_string_lossy()
        }))
        .await;
    let degraded_msg = offline_hook["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(degraded_msg.contains("memory hub unreachable"));

    // 5. Degraded cache with previous snapshot preserves last index with explicit warning banner.
    offline_adapter.update_memory_snapshot(42, "# Cached r42\n- rule: keep calm\n".to_owned());
    offline_adapter.mark_memory_degraded("websocket disconnected");
    let cached_degraded = offline_adapter
        .handle_lifecycle(json!({
            "hook_event_name": "SessionStart",
            "session_id": "sess-mem-4",
            "cwd": dir.to_string_lossy()
        }))
        .await;
    let cached_msg = cached_degraded["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(cached_msg.contains("memory hub offline; using cached r42 index"));
    assert!(cached_msg.contains("keep calm"));

    // 6. Synced WS-pushed RAM cache serves SessionStart without HTTP call.
    offline_adapter.update_memory_snapshot(43, "# Synced r43\n- rule: fast path\n".to_owned());
    let synced_fast = offline_adapter
        .handle_lifecycle(json!({
            "hook_event_name": "SessionStart",
            "session_id": "sess-mem-5",
            "cwd": dir.to_string_lossy()
        }))
        .await;
    assert_eq!(
        synced_fast["hookSpecificOutput"]["additionalContext"],
        "# Synced r43\n- rule: fast path\n"
    );

    // 7. install-claude-hooks writes SessionStart matcher startup|compact idempotently.
    let hooks_once = merge_claude_hooks_settings(json!({}), &state_dir);
    let hooks_twice = merge_claude_hooks_settings(hooks_once.clone(), &state_dir);
    assert_eq!(
        hooks_once["hooks"]["SessionStart"][0]["matcher"],
        "startup|compact"
    );
    assert_eq!(hooks_once, hooks_twice);

    let _ = shutdown_tx.send(true);
}

#[test]
fn service_generators_produce_valid_systemd_unit_and_launchd_plist() {
    let exe = PathBuf::from("/usr/local/bin/gesang-node");
    let state_dir = PathBuf::from("/var/lib/gesang node");
    let roots = vec![PathBuf::from("/srv/workspaces")];

    let unit = gesang_node::generate_systemd_unit(&exe, &state_dir, "claude", &roots).unwrap();
    assert!(unit.contains("[Unit]"));
    assert!(unit.contains("Restart=always"));
    assert!(unit.contains("RestartSec=3"));
    assert!(unit.contains("NoNewPrivileges=true"));
    assert!(unit.contains("PrivateTmp=true"));
    assert!(unit.contains("\"/var/lib/gesang node\""));
    assert!(unit.contains("--workspace-root /srv/workspaces"));

    let plist = gesang_node::generate_launchd_plist(&exe, &state_dir, "orca", &roots).unwrap();
    assert!(plist.contains("<string>dev.gesang.node</string>"));
    assert!(plist.contains("<string>/usr/bin/caffeinate</string>"));
    assert!(plist.contains("<string>-dimsu</string>"));
    assert!(plist.contains("<key>KeepAlive</key>"));
    assert!(plist.contains("<key>RunAtLoad</key>"));
    assert!(plist.contains("<string>/var/lib/gesang node</string>"));

    // SEC-14: Control characters / newlines in paths or args MUST be rejected.
    let bad_root = vec![PathBuf::from("/srv/ok\nExecStartPre=/bin/sh")];
    assert!(gesang_node::generate_systemd_unit(&exe, &state_dir, "claude", &bad_root).is_err());
    assert!(gesang_node::generate_launchd_plist(&exe, &state_dir, "orca", &bad_root).is_err());
}

#[tokio::test]
async fn claude_adapter_blocks_cli_flag_injection_in_session_id_and_separates_prompt_with_double_dash()
 {
    let dir = std::env::temp_dir().join(format!("gesang-sec02-{}", Uuid::new_v4().simple()));
    fs::create_dir_all(&dir).unwrap();
    let args_log = dir.join("claude-args.log");
    let fake_claude = dir.join("fake-claude.sh");
    fs::write(
        &fake_claude,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\nexit 0\n",
            args_log.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&fake_claude, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let allowlist =
        gesang_node::WorkspaceAllowlist::from_roots(std::slice::from_ref(&dir)).unwrap();
    let (tx, _rx) = tokio::sync::mpsc::channel(16);
    let adapter =
        gesang_node::ClaudeAdapter::new(fake_claude.to_string_lossy().into_owned(), allowlist, tx);

    // Leading '-' in session_id MUST be rejected before spawning claude.
    let injected_id = adapter
        .send_message("--dangerously-skip-permissions", "hello")
        .await;
    assert!(injected_id.is_err());

    // Prompt starting with '--' MUST appear strictly AFTER '--' end-of-options marker.
    adapter
        .spawn_session(
            &dir.to_string_lossy(),
            "--dangerously-skip-permissions",
            false,
        )
        .await
        .unwrap();
    let logged = fs::read_to_string(&args_log).unwrap();
    let lines: Vec<&str> = logged.lines().collect();
    let dash_pos = lines
        .iter()
        .position(|&l| l == "--")
        .expect("expected '--' separator before prompt");
    assert_eq!(
        lines.get(dash_pos + 1).copied(),
        Some("--dangerously-skip-permissions")
    );
}
