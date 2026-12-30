//! Real SQLite and HTTP/SSE integration tests for the `/engine/v1/*` thin bridge, RSI, and UnifiedPush.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{
    collections::BTreeSet,
    num::NonZeroUsize,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use axum::{
    Json, Router,
    body::Body,
    extract::{Path as AxumPath, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use gesang_api::{
    CapabilityScope, CommandAuthorization, CommandSubmission, GoalCommand, GoalGrant, GrantPurpose,
    GrantSelection, PermissionMode, PushNotificationPayload, PushProvider, PushTarget,
};
use gesang_core::{
    Admission, AgentBinding, Error, FencingCapability, InstanceObservation, InstancePhase,
    InstancePlan, InstanceProvider, InstancePurpose, IsolationLevel, Kernel, PayloadKey,
    PreviousWriter, RegisteredPushTarget, RequiredCapabilities, Runtime, RuntimeCapabilities,
    RuntimePolicy, Store, VerifiedIdentity,
};
use gesang_host::{
    AuthError, AuthenticatedCaller, CallerAuthenticator, ControlKey, ControlPlane, ControlPolicy,
    EngineAdapter, EngineConnectionPolicy, EngineConnector, EngineEndpoint, ExecutionAction,
    GesangHost, PushSender, UnifiedPushPolicy, UnifiedPushSender,
};
use jiff::SignedDuration;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use tower::ServiceExt as _;
use uuid::Uuid;
use zeroize::Zeroizing;

struct TempDb {
    path: PathBuf,
}

impl TempDb {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("gesang-thin-bridge-{}.sqlite", Uuid::new_v4()));
        Self { path }
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        let _ = std::fs::remove_file(format!("{}-wal", self.path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", self.path.display()));
    }
}

struct MockEngineConnector {
    endpoint: EngineEndpoint,
}

#[async_trait]
impl EngineConnector for MockEngineConnector {
    async fn connect(&self, _: &Runtime) -> gesang_core::Result<EngineEndpoint> {
        Ok(self.endpoint.clone())
    }
}

struct DummyProvider {
    locator: String,
}

#[async_trait]
impl InstanceProvider for DummyProvider {
    fn capabilities(&self) -> RuntimeCapabilities {
        RuntimeCapabilities {
            isolation: IsolationLevel::ProcessNamespace,
            survives_controller_restart: false,
            fencing: BTreeSet::from([FencingCapability::ProcessTermination]),
            supports_scale_to_zero: false,
        }
    }

    async fn plan(&self, _: &gesang_core::RuntimeClaim) -> gesang_core::Result<InstancePlan> {
        Ok(InstancePlan {
            purpose: InstancePurpose::Execution,
            provider: "thin-bridge-fixture".into(),
            schema_version: 1,
            definition: json!({}),
        })
    }

    async fn allocate(
        &self,
        intent: &gesang_core::InstanceIntent,
    ) -> gesang_core::Result<Admission> {
        Ok(Admission {
            runtime_id: intent.id,
            locator: self.locator.clone(),
            engine_owner: "owner-1".into(),
            previous_writer: PreviousWriter::Absent,
        })
    }

    async fn activate(
        &self,
        _: &gesang_core::InstanceIntent,
    ) -> gesang_core::Result<gesang_core::PreparationProgress> {
        Ok(gesang_core::PreparationProgress::ExecutionAvailable)
    }

    async fn observe(&self, _: &Runtime) -> gesang_core::Result<InstanceObservation> {
        Ok(InstanceObservation::Live(gesang_core::Activity::Unknown))
    }

    async fn retain_until(&self, _: &Runtime, _: jiff::Timestamp) -> gesang_core::Result<()> {
        Ok(())
    }

    async fn stop(&self, _: &Runtime) -> gesang_core::Result<()> {
        Ok(())
    }
}

#[derive(Debug)]
struct StaticAuth {
    token: String,
    owner: gesang_core::Owner,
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

struct AllowPolicy;

#[async_trait]
impl ControlPolicy for AllowPolicy {
    async fn requirements(
        &self,
        _: &AgentBinding,
        _: &ExecutionAction,
    ) -> gesang_core::Result<Vec<CapabilityScope>> {
        Ok(Vec::new())
    }
}

#[derive(Clone)]
struct EngineState {
    token: String,
    owner: String,
    boot_id: String,
    seen_last_event_id: Arc<Mutex<Option<String>>>,
    seen_commands: Arc<Mutex<Vec<Value>>>,
    seen_rsi_actions: Arc<Mutex<Vec<String>>>,
    artifact_bytes: Vec<u8>,
    artifact_sha256: String,
    artifact_id: Uuid,
    return_503: Arc<Mutex<bool>>,
}

fn check_bearer(headers: &HeaderMap, expected: &str) -> Result<(), Box<Response>> {
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    if auth == Some(&format!("Bearer {expected}")) {
        Ok(())
    } else {
        Err(Box::new(
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({"code":"unauthorized","message":"invalid bearer token"})),
            )
                .into_response(),
        ))
    }
}

async fn spawn_engine_server(state: EngineState) -> (String, tokio::task::JoinHandle<()>) {
    let app = Router::new()
        .route(
            "/engine/v1/health",
            get(|State(s): State<EngineState>, h: HeaderMap| async move {
                if let Err(resp) = check_bearer(&h, &s.token) {
                    return *resp;
                }
                if *s.return_503.lock().unwrap() {
                    return (
                        StatusCode::SERVICE_UNAVAILABLE,
                        [(header::RETRY_AFTER, "7")],
                        Json(json!({"code":"unavailable","message":"busy"})),
                    )
                        .into_response();
                }
                Json(json!({
                    "ok": true,
                    "protocolVersion": 1,
                    "owner": s.owner,
                    "bootId": s.boot_id,
                    "futureField": "ignored"
                }))
                .into_response()
            }),
        )
        .route(
            "/engine/v1/commands",
            post(
                |State(s): State<EngineState>, h: HeaderMap, Json(body): Json<Value>| async move {
                    if let Err(resp) = check_bearer(&h, &s.token) {
                        return *resp;
                    }
                    let req_id = body["requestId"].as_str().unwrap_or_default().to_owned();
                    let mut seen = s.seen_commands.lock().unwrap();
                    if let Some(prev) = seen.iter().find(|v| v["requestId"] == req_id) {
                        if prev != &body {
                            return (
                                StatusCode::CONFLICT,
                                Json(json!({"code":"conflict","message":"divergent payload"})),
                            )
                                .into_response();
                        }
                    } else {
                        seen.push(body);
                    }
                    Json(json!({
                        "version": 1,
                        "requestId": req_id,
                        "goalId": req_id,
                        "acceptedVersion": 1
                    }))
                    .into_response()
                },
            ),
        )
        .route(
            "/engine/v1/goals/{goal_id}",
            get(
                |State(s): State<EngineState>,
                 h: HeaderMap,
                 AxumPath(goal_id): AxumPath<String>| async move {
                    if let Err(resp) = check_bearer(&h, &s.token) {
                        return *resp;
                    }
                    Json(json!({
                        "goalId": goal_id,
                        "conversationId": 1,
                        "version": 2,
                        "objective": "Verify thin bridge",
                        "completionCriteria": [],
                        "status": "completed",
                        "grant": { "id": "g-1", "version": 1, "futureGrant": true },
                        "createdAt": 1730000000000.0,
                        "updatedAt": 1730000001000.0,
                        "requireReview": true,
                        "futureField": 42
                    }))
                    .into_response()
                },
            ),
        )
        .route(
            "/engine/v1/goals/{goal_id}/artifacts",
            get(
                |State(s): State<EngineState>,
                 h: HeaderMap,
                 AxumPath(goal_id): AxumPath<String>| async move {
                    if let Err(resp) = check_bearer(&h, &s.token) {
                        return *resp;
                    }
                    Json(json!({
                        "artifacts": [{
                            "artifactId": s.artifact_id,
                            "goalId": goal_id,
                            "operationId": Uuid::new_v4(),
                            "name": "out.txt",
                            "sha256": s.artifact_sha256,
                            "sizeBytes": s.artifact_bytes.len()
                        }]
                    }))
                    .into_response()
                },
            ),
        )
        .route(
            "/engine/v1/goals/{goal_id}/artifacts/{artifact_id}",
            get(
                |State(s): State<EngineState>,
                 h: HeaderMap,
                 AxumPath((_g, _a)): AxumPath<(String, Uuid)>,
                 Query(q): Query<std::collections::HashMap<String, String>>| async move {
                    if let Err(resp) = check_bearer(&h, &s.token) {
                        return *resp;
                    }
                    let offset: usize = q.get("offset").and_then(|v| v.parse().ok()).unwrap_or(0);
                    let end = (offset + 4).min(s.artifact_bytes.len());
                    let data = URL_SAFE_NO_PAD.encode(&s.artifact_bytes[offset..end]);
                    let next_offset = (end < s.artifact_bytes.len()).then_some(end as u64);
                    Json(json!({
                        "offset": offset as u64,
                        "data": data,
                        "nextOffset": next_offset
                    }))
                    .into_response()
                },
            ),
        )
        .route(
            "/engine/v1/events",
            get(|State(s): State<EngineState>, h: HeaderMap| async move {
                if let Err(resp) = check_bearer(&h, &s.token) {
                    return *resp;
                }
                let cursor = h
                    .get("last-event-id")
                    .and_then(|v| v.to_str().ok())
                    .map(ToOwned::to_owned);
                *s.seen_last_event_id.lock().unwrap() = cursor.clone();
                let body = if cursor.as_deref() == Some("stale-boot:9") {
                    format!(
                        ": keepalive\n\nevent: reset\ndata: {{\"reason\":\"cursor_expired\",\"bootId\":\"{}\"}}\n\n",
                        s.boot_id
                    )
                } else {
                    format!(
                        ": keepalive\n\nid: {}:1\nevent: rsi.updated\ndata: {{\"version\":4}}\n\n",
                        s.boot_id
                    )
                };
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(Body::from(body))
                    .unwrap()
            }),
        )
        .route(
            "/engine/v1/rsi/summary",
            get(|State(s): State<EngineState>, h: HeaderMap| async move {
                if let Err(resp) = check_bearer(&h, &s.token) {
                    return *resp;
                }
                Json(json!({
                    "enabled": true,
                    "standing": {
                        "version": 3, "inUse": 1, "archived": 0, "kinds": 1,
                        "recurring": 1, "shelved": 0, "corrections": 1, "held": 1,
                        "spentUsd": 0.25, "weeklyBudgetUsd": 5.0
                    },
                    "settings": {
                        "weeklyBudgetUsd": 5.0,
                        "regularModel": "mock/reg",
                        "strongModel": null,
                        "holdForReview": true
                    },
                    "changes": [{"id":"c1","added":"2026-12-01","kind":"prompt","archived":false,"text":"Keep concise"}],
                    "corrections": [{"key":"k1","sessions":2,"examples":["ex1"]}],
                    "held": [{"id":"h1","failure":"audit","kind":"skill","text":"New rule","prediction":"better","reasons":["review"]}]
                }))
                .into_response()
            }),
        )
        .route(
            "/engine/v1/rsi/settings",
            put(|State(s): State<EngineState>, h: HeaderMap, Json(patch): Json<Value>| async move {
                if let Err(resp) = check_bearer(&h, &s.token) {
                    return *resp;
                }
                s.seen_rsi_actions.lock().unwrap().push(format!("settings:{patch}"));
                Json(json!({
                    "weeklyBudgetUsd": patch.get("weeklyBudgetUsd").cloned().unwrap_or(json!(5.0)),
                    "regularModel": "mock/reg",
                    "strongModel": null,
                    "holdForReview": patch.get("holdForReview").and_then(Value::as_bool).unwrap_or(true)
                }))
                .into_response()
            }),
        )
        .route(
            "/engine/v1/rsi/changes/{id}/undo",
            post(|State(s): State<EngineState>, h: HeaderMap, AxumPath(id): AxumPath<String>| async move {
                if let Err(resp) = check_bearer(&h, &s.token) {
                    return *resp;
                }
                s.seen_rsi_actions.lock().unwrap().push(format!("undo:{id}"));
                StatusCode::NO_CONTENT.into_response()
            }),
        )
        .route(
            "/engine/v1/rsi/corrections/{key}/answer",
            post(|State(s): State<EngineState>, h: HeaderMap, AxumPath(key): AxumPath<String>, Json(body): Json<Value>| async move {
                if let Err(resp) = check_bearer(&h, &s.token) {
                    return *resp;
                }
                s.seen_rsi_actions.lock().unwrap().push(format!("answer:{key}:{}", body["learn"]));
                StatusCode::NO_CONTENT.into_response()
            }),
        )
        .route(
            "/engine/v1/rsi/held/{id}/decide",
            post(|State(s): State<EngineState>, h: HeaderMap, AxumPath(id): AxumPath<String>, Json(body): Json<Value>| async move {
                if let Err(resp) = check_bearer(&h, &s.token) {
                    return *resp;
                }
                s.seen_rsi_actions.lock().unwrap().push(format!("decide:{id}:{}", body["approve"]));
                StatusCode::NO_CONTENT.into_response()
            }),
        )
        .route(
            "/engine/v1/rsi/evolve",
            post(|State(s): State<EngineState>, h: HeaderMap| async move {
                if let Err(resp) = check_bearer(&h, &s.token) {
                    return *resp;
                }
                s.seen_rsi_actions.lock().unwrap().push("evolve".into());
                (StatusCode::ACCEPTED, Json(json!({"started": true}))).into_response()
            }),
        )
        .with_state(state);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}"), handle)
}

async fn setup_runtime(store: &Store, owner: &gesang_core::Owner, locator: &str) -> Runtime {
    let agent = store
        .ensure_agent(owner, "chopin", "owner-1")
        .await
        .unwrap();
    let resources = [format!("ws:{}", agent.id)];
    store
        .bind_placement(owner, agent.id, &resources, "fixture-vol")
        .await
        .unwrap();
    let claim = store
        .claim_runtime(agent.id, Uuid::new_v4(), SignedDuration::from_secs(60))
        .await
        .unwrap();
    let planned = store
        .begin_instance(
            &claim,
            &InstancePlan {
                purpose: InstancePurpose::Execution,
                provider: "thin-bridge-fixture".into(),
                schema_version: 1,
                definition: json!({}),
            },
        )
        .await
        .unwrap();
    let intent = store
        .admit_instance(
            &planned,
            &Admission {
                runtime_id: planned.id,
                locator: locator.into(),
                engine_owner: "owner-1".into(),
                previous_writer: PreviousWriter::Absent,
            },
        )
        .await
        .unwrap();
    let intent = store
        .transition_instance(&intent, InstancePhase::Unlocking)
        .await
        .unwrap();
    let _ = store
        .transition_instance(&intent, InstancePhase::Ready)
        .await
        .unwrap();
    store.runtime(agent.id).await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn thin_bridge_contract_auth_sse_replay_reset_artifacts_and_rsi() {
    let db = TempDb::new();
    let store = Store::open_sqlite(&db.path, PayloadKey::new([7_u8; 32]))
        .await
        .unwrap();
    let owner = store
        .bind_owner(&VerifiedIdentity {
            issuer: "local".into(),
            subject: "owner-1".into(),
        })
        .await
        .unwrap();

    let artifact_bytes = b"hello verified artifact".to_vec();
    let digest = Sha256::digest(&artifact_bytes);
    let mut sha256 = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut sha256, "{b:02x}");
    }
    let state = EngineState {
        token: "launch-secret".into(),
        owner: "owner-1".into(),
        boot_id: "boot-alpha".into(),
        seen_last_event_id: Arc::new(Mutex::new(None)),
        seen_commands: Arc::new(Mutex::new(Vec::new())),
        seen_rsi_actions: Arc::new(Mutex::new(Vec::new())),
        artifact_bytes: artifact_bytes.clone(),
        artifact_sha256: sha256,
        artifact_id: Uuid::new_v4(),
        return_503: Arc::new(Mutex::new(false)),
    };
    let (base_url, handle) = spawn_engine_server(state.clone()).await;
    let runtime = setup_runtime(&store, &owner, &base_url).await;

    // Wrong bearer token must be rejected even on loopback.
    let bad_adapter = EngineAdapter::new(
        store.clone(),
        Arc::new(MockEngineConnector {
            endpoint: EngineEndpoint {
                base_url: base_url.clone(),
                launch_token: Zeroizing::new("wrong-token".into()),
            },
        }),
        EngineConnectionPolicy {
            operation_timeout: Duration::from_secs(5),
            idle_timeout: Duration::from_secs(30),
        },
    )
    .unwrap();
    assert!(matches!(
        bad_adapter.health(&runtime).await,
        Err(Error::Forbidden)
    ));

    let adapter = Arc::new(
        EngineAdapter::new(
            store.clone(),
            Arc::new(MockEngineConnector {
                endpoint: EngineEndpoint {
                    base_url: base_url.clone(),
                    launch_token: Zeroizing::new("launch-secret".into()),
                },
            }),
            EngineConnectionPolicy {
                operation_timeout: Duration::from_secs(5),
                idle_timeout: Duration::from_secs(30),
            },
        )
        .unwrap(),
    );

    // Health ignores future fields.
    let health = adapter.health(&runtime).await.unwrap();
    assert!(health.ok);
    assert_eq!(health.boot_id, "boot-alpha");

    // 503 preserves Retry-After detail.
    *state.return_503.lock().unwrap() = true;
    let err = adapter.health(&runtime).await.unwrap_err();
    assert!(
        err.to_string().contains("7s"),
        "expected retry-after: {err}"
    );
    *state.return_503.lock().unwrap() = false;

    // Goal snapshot tolerates unknown fields and preserves requireReview.
    let snap = adapter.goal(&runtime, "g-1").await.unwrap();
    assert_eq!(snap.require_review, Some(true));

    // Bounded chunked artifact download verifies SHA-256.
    let read = adapter
        .goal_artifact(
            &runtime,
            "g-1",
            state.artifact_id,
            NonZeroUsize::new(1024).unwrap(),
        )
        .await
        .unwrap();
    match read {
        gesang_host::ArtifactRead::Complete(file) => assert_eq!(file.bytes, artifact_bytes),
        other => panic!("unexpected artifact read: {other:?}"),
    }

    // SSE forwards Last-Event-ID and preserves <bootId>:<seq> and reset without id.
    let mut live_stream = adapter
        .observe_events(&runtime, Some("boot-alpha:0"), None, None)
        .await
        .unwrap();
    let frame = live_stream.next().await.unwrap().unwrap();
    assert_eq!(frame.id.as_deref(), Some("boot-alpha:1"));
    assert_eq!(
        state.seen_last_event_id.lock().unwrap().as_deref(),
        Some("boot-alpha:0")
    );

    let mut reset_stream = adapter
        .observe_events(&runtime, Some("stale-boot:9"), None, None)
        .await
        .unwrap();
    let reset = reset_stream.next().await.unwrap().unwrap();
    assert_eq!(reset.id, None);
    assert!(matches!(reset.event, gesang_api::EngineSseEvent::Reset(_)));

    // Execute idempotent command replay and 409 conflict.
    let req_id = Uuid::new_v4();
    let grant = store
        .select_grant(
            &owner,
            runtime.agent_id,
            &GrantSelection {
                mode: PermissionMode::FullAccess,
                scopes: Vec::new(),
            },
        )
        .await
        .unwrap();
    let cmd = GoalCommand::submit(
        "Say hi".into(),
        vec![],
        GoalGrant {
            id: grant.id.to_string(),
            version: grant.version as u64,
        },
    );
    let dispatch = gesang_core::Dispatch {
        runtime: runtime.clone(),
        request_id: req_id,
        authorization: CommandAuthorization::Grant {
            id: grant.id,
            version: grant.version,
        },
        command: serde_json::to_value(&cmd).unwrap(),
    };
    let accepted = gesang_core::EngineBridge::execute(&*adapter, &dispatch)
        .await
        .unwrap();
    assert!(matches!(
        accepted,
        gesang_core::ExecutionResponse::Accepted(_)
    ));
    let replay = gesang_core::EngineBridge::execute(&*adapter, &dispatch)
        .await
        .unwrap();
    assert!(matches!(
        replay,
        gesang_core::ExecutionResponse::Accepted(_)
    ));
    let mut divergent = dispatch.clone();
    divergent.command = serde_json::to_value(GoalCommand::submit(
        "Different objective".into(),
        vec![],
        GoalGrant {
            id: grant.id.to_string(),
            version: grant.version as u64,
        },
    ))
    .unwrap();
    let conflict = gesang_core::EngineBridge::execute(&*adapter, &divergent)
        .await
        .unwrap();
    assert!(matches!(
        conflict,
        gesang_core::ExecutionResponse::Rejected(problem) if problem.code == "conflict"
    ));

    // Full host RSI HTTP routes work end-to-end through the real Kernel lifecycle.
    let db2 = TempDb::new();
    let store2 = Store::open_sqlite(&db2.path, PayloadKey::new([8_u8; 32]))
        .await
        .unwrap();
    let owner2 = store2
        .bind_owner(&VerifiedIdentity {
            issuer: "local".into(),
            subject: "owner-1".into(),
        })
        .await
        .unwrap();
    let agent2 = store2
        .ensure_agent(&owner2, "chopin", "owner-1")
        .await
        .unwrap();
    store2
        .bind_placement(&owner2, agent2.id, &[format!("ws:{}", agent2.id)], "vol")
        .await
        .unwrap();
    let adapter2 = Arc::new(
        EngineAdapter::new(
            store2.clone(),
            Arc::new(MockEngineConnector {
                endpoint: EngineEndpoint {
                    base_url: base_url.clone(),
                    launch_token: Zeroizing::new("launch-secret".into()),
                },
            }),
            EngineConnectionPolicy {
                operation_timeout: Duration::from_secs(5),
                idle_timeout: Duration::from_secs(30),
            },
        )
        .unwrap(),
    );
    let kernel = Arc::new(
        Kernel::new(
            store2,
            Arc::new(DummyProvider {
                locator: base_url.clone(),
            }),
            adapter2.clone(),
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
    let host = GesangHost::builder(
        kernel.clone(),
        adapter2,
        Arc::new(StaticAuth {
            token: "owner-tok".into(),
            owner: owner2.clone(),
        }),
    )
    .shutdown(shutdown_rx)
    .build()
    .unwrap();
    let router = host.router();
    let agent_id = agent2.id;

    let mut ready = None;
    for _ in 0..40 {
        match kernel.ensure_owner_runtime(&owner2, agent_id).await {
            Ok(rt) => {
                ready = Some(rt);
                break;
            }
            Err(Error::RuntimeNotReady) => {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err(err) => panic!("unexpected runtime error: {err:?}"),
        }
    }
    assert!(ready.is_some(), "runtime did not become ready in time");

    let sum_resp = router
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .uri(format!("/v1/agents/{agent_id}/rsi/summary"))
                .header(header::AUTHORIZATION, "Bearer owner-tok")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(sum_resp.status(), StatusCode::OK);
    let sum_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(sum_resp.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(sum_json["enabled"], true);
    assert_eq!(sum_json["standing"]["version"], 3);

    for (method, uri, body, expected_status) in [
        (
            "PUT",
            format!("/v1/agents/{agent_id}/rsi/settings"),
            json!({"weeklyBudgetUsd": null, "holdForReview": false}).to_string(),
            StatusCode::OK,
        ),
        (
            "POST",
            format!("/v1/agents/{agent_id}/rsi/undo"),
            json!({"id":"c1"}).to_string(),
            StatusCode::NO_CONTENT,
        ),
        (
            "POST",
            format!("/v1/agents/{agent_id}/rsi/corrections/k1/answer"),
            json!({"learn":true}).to_string(),
            StatusCode::NO_CONTENT,
        ),
        (
            "POST",
            format!("/v1/agents/{agent_id}/rsi/held/h1/decide"),
            json!({"approve":true}).to_string(),
            StatusCode::NO_CONTENT,
        ),
        (
            "POST",
            format!("/v1/agents/{agent_id}/rsi/evolve"),
            String::new(),
            StatusCode::ACCEPTED,
        ),
    ] {
        let mut builder = axum::http::Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, "Bearer owner-tok");
        if !body.is_empty() {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
        }
        let resp = router
            .clone()
            .oneshot(builder.body(Body::from(body)).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), expected_status);
    }

    let actions = state.seen_rsi_actions.lock().unwrap().clone();
    assert!(actions.iter().any(|a| a.starts_with("settings:")));
    assert!(actions.contains(&"undo:c1".to_owned()));
    assert!(actions.contains(&"answer:k1:true".to_owned()));
    assert!(actions.contains(&"decide:h1:true".to_owned()));
    assert!(actions.contains(&"evolve".to_owned()));

    // Check unknown fields in CommandSubmission are rejected.
    let bad_cmd: Result<CommandSubmission, _> = serde_json::from_value(json!({
        "requestId": Uuid::new_v4(),
        "authorization": {"kind":"owner"},
        "command": {},
        "unexpected": true
    }));
    assert!(bad_cmd.is_err());

    let _ = shutdown_tx.send(true);
    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rsi_authority_enforces_improvement_grant_isolation() {
    let db = TempDb::new();
    let store = Store::open_sqlite(&db.path, PayloadKey::new([9_u8; 32]))
        .await
        .unwrap();
    let owner = store
        .bind_owner(&VerifiedIdentity {
            issuer: "local".into(),
            subject: "owner-1".into(),
        })
        .await
        .unwrap();
    let runtime = setup_runtime(&store, &owner, "http://127.0.0.1:9999").await;
    let key = Arc::new(ControlKey::new([3_u8; 32]));
    let control_token = key.issue(&runtime).unwrap();
    let router = ControlPlane::new(
        store.clone(),
        key,
        Arc::new(AllowPolicy),
        SignedDuration::from_secs(5),
    )
    .unwrap()
    .router(NonZeroUsize::new(64 * 1024).unwrap());

    let task_grant = store
        .select_grant_for(
            &owner,
            runtime.agent_id,
            GrantPurpose::Task,
            &GrantSelection {
                mode: PermissionMode::FullAccess,
                scopes: Vec::new(),
            },
        )
        .await
        .unwrap();
    let improvement_grant = store
        .select_grant_for(
            &owner,
            runtime.agent_id,
            GrantPurpose::Improvement,
            &GrantSelection {
                mode: PermissionMode::FullAccess,
                scopes: Vec::new(),
            },
        )
        .await
        .unwrap();

    let check = |grant: Option<(Uuid, i64)>| {
        let router = router.clone();
        let token = control_token.expose().to_owned();
        let runtime = runtime.clone();
        async move {
            let body = json!({
                "agentId": runtime.agent_id,
                "epoch": runtime.generation,
                "owner": runtime.engine_owner,
                "grant": grant.map(|(id, version)| json!({"id": id, "version": version})),
                "action": "rsi"
            });
            let resp = router
                .oneshot(
                    axum::http::Request::builder()
                        .method("POST")
                        .uri("/internal/v1/authority")
                        .header(header::AUTHORIZATION, format!("Bearer {token}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(body.to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            let decision: Value = serde_json::from_slice(
                &axum::body::to_bytes(resp.into_body(), usize::MAX)
                    .await
                    .unwrap(),
            )
            .unwrap();
            decision["allowed"].as_bool().unwrap()
        }
    };

    // Task grant MUST be denied for action="rsi".
    assert!(!check(Some((task_grant.id, task_grant.version))).await);
    // Under Option A, omitted grant resolves the active Improvement grant and MUST be allowed.
    assert!(check(None).await);
    // Explicit valid Improvement grant MUST be allowed.
    assert!(check(Some((improvement_grant.id, improvement_grant.version))).await);
    // Revoked Improvement grant MUST be denied immediately for both omitted and explicit grant.
    store
        .revoke_grant(&owner, runtime.agent_id, improvement_grant.id)
        .await
        .unwrap();
    assert!(!check(None).await);
    assert!(!check(Some((improvement_grant.id, improvement_grant.version))).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unified_push_delivers_exact_opaque_locator_payload() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let received: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let app = Router::new().route(
        "/topic-1",
        post({
            let received = received.clone();
            move |Json(body): Json<Value>| {
                let received = received.clone();
                async move {
                    received.lock().unwrap().push(body);
                    StatusCode::OK
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let sender = UnifiedPushSender::new(
        reqwest::Client::new(),
        None,
        UnifiedPushPolicy {
            allowed_origins: Vec::new(),
            allow_insecure_local: true,
        },
    )
    .unwrap();
    let event_id = Uuid::new_v4();
    let agent_id = Uuid::new_v4();
    let target = RegisteredPushTarget {
        device_id: Uuid::new_v4(),
        owner_id: Uuid::new_v4(),
        provider: PushProvider::UnifiedPush,
        project_id: String::new(),
        target: PushTarget::UnifiedPush {
            endpoint: format!("http://{addr}/topic-1"),
        },
    };
    let payload = PushNotificationPayload::v1(event_id, agent_id, "goal-42".into());
    sender.send(&target, &payload).await.unwrap();

    let captured = received.lock().unwrap();
    assert_eq!(captured.len(), 1);
    let obj = captured[0].as_object().unwrap();
    assert_eq!(obj.len(), 4);
    assert_eq!(obj["version"], 1);
    assert_eq!(obj["eventId"], event_id.to_string());
    assert_eq!(obj["agentId"], agent_id.to_string());
    assert_eq!(obj["goalId"], "goal-42");

    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn improvement_grant_routes_and_omitted_grant_rsi_authority_are_isolated() {
    let db = TempDb::new();
    let store = Store::open_sqlite(&db.path, PayloadKey::new([11_u8; 32]))
        .await
        .unwrap();
    let owner = store
        .bind_owner(&VerifiedIdentity {
            issuer: "local".into(),
            subject: "owner-1".into(),
        })
        .await
        .unwrap();
    let runtime = setup_runtime(&store, &owner, "http://127.0.0.1:9998").await;
    let key = Arc::new(ControlKey::new([5_u8; 32]));
    let control_token = key.issue(&runtime).unwrap();
    let control_router = ControlPlane::new(
        store.clone(),
        key,
        Arc::new(AllowPolicy),
        SignedDuration::from_secs(5),
    )
    .unwrap()
    .router(NonZeroUsize::new(64 * 1024).unwrap());

    let adapter = Arc::new(
        EngineAdapter::new(
            store.clone(),
            Arc::new(MockEngineConnector {
                endpoint: EngineEndpoint {
                    base_url: "http://127.0.0.1:9998".into(),
                    launch_token: Zeroizing::new("tok".into()),
                },
            }),
            EngineConnectionPolicy {
                operation_timeout: Duration::from_secs(5),
                idle_timeout: Duration::from_secs(30),
            },
        )
        .unwrap(),
    );
    let kernel = Arc::new(
        Kernel::new(
            store.clone(),
            Arc::new(DummyProvider {
                locator: "http://127.0.0.1:9998".into(),
            }),
            adapter.clone(),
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
    let host_router = GesangHost::builder(
        kernel,
        adapter,
        Arc::new(StaticAuth {
            token: "owner-tok".into(),
            owner: owner.clone(),
        }),
    )
    .build()
    .unwrap()
    .router();

    let agent_id = runtime.agent_id;
    let check_omitted_rsi = || {
        let router = control_router.clone();
        let token = control_token.expose().to_owned();
        let runtime = runtime.clone();
        async move {
            let body = json!({
                "agentId": runtime.agent_id,
                "epoch": runtime.generation,
                "owner": runtime.engine_owner,
                "action": "rsi"
            });
            let resp = router
                .oneshot(
                    axum::http::Request::builder()
                        .method("POST")
                        .uri("/internal/v1/authority")
                        .header(header::AUTHORIZATION, format!("Bearer {token}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(body.to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            let decision: Value = serde_json::from_slice(
                &axum::body::to_bytes(resp.into_body(), usize::MAX)
                    .await
                    .unwrap(),
            )
            .unwrap();
            decision["allowed"].as_bool().unwrap()
        }
    };

    // (a) No Improvement grant -> denied.
    assert!(!check_omitted_rsi().await);

    // (b) Only Task grant present -> still denied (never falls back to Task).
    let task_resp = host_router
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("PUT")
                .uri(format!("/v1/agents/{agent_id}/grant"))
                .header(header::AUTHORIZATION, "Bearer owner-tok")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"mode":"full_access","scopes":[]}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(task_resp.status(), StatusCode::OK);
    let task_grant: Value = serde_json::from_slice(
        &axum::body::to_bytes(task_resp.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    let task_grant_id = task_grant["id"].as_str().unwrap().to_owned();
    assert!(!check_omitted_rsi().await);

    // Cannot revoke a Task grant via the improvement-grant endpoint.
    let bad_revoke = host_router
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("DELETE")
                .uri(format!(
                    "/v1/agents/{agent_id}/improvement-grant/{task_grant_id}"
                ))
                .header(header::AUTHORIZATION, "Bearer owner-tok")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_revoke.status(), StatusCode::NOT_FOUND);

    // (c) Grant Improvement via PUT /v1/agents/{agent_id}/improvement-grant -> allowed.
    let imp_resp = host_router
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("PUT")
                .uri(format!("/v1/agents/{agent_id}/improvement-grant"))
                .header(header::AUTHORIZATION, "Bearer owner-tok")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"mode":"full_access","scopes":[]}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(imp_resp.status(), StatusCode::OK);
    let imp_grant: Value = serde_json::from_slice(
        &axum::body::to_bytes(imp_resp.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(imp_grant["purpose"], "improvement");
    let imp_grant_id = imp_grant["id"].as_str().unwrap().to_owned();
    assert!(check_omitted_rsi().await);

    // GET /v1/self exposes both grant and improvementGrant.
    let self_resp = host_router
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .uri("/v1/self")
                .header(header::AUTHORIZATION, "Bearer owner-tok")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let self_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(self_resp.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(self_json["grant"]["id"], task_grant_id);
    assert_eq!(self_json["improvementGrant"]["id"], imp_grant_id);

    // Cannot revoke an Improvement grant via the task grant endpoint.
    let bad_task_revoke = host_router
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("DELETE")
                .uri(format!("/v1/agents/{agent_id}/grant/{imp_grant_id}"))
                .header(header::AUTHORIZATION, "Bearer owner-tok")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_task_revoke.status(), StatusCode::NOT_FOUND);

    // (d) Revoke Improvement via DELETE -> immediately denied, Task grant remains active.
    let revoke_imp = host_router
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("DELETE")
                .uri(format!(
                    "/v1/agents/{agent_id}/improvement-grant/{imp_grant_id}"
                ))
                .header(header::AUTHORIZATION, "Bearer owner-tok")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(revoke_imp.status(), StatusCode::NO_CONTENT);
    assert!(!check_omitted_rsi().await);

    let self_after = host_router
        .oneshot(
            axum::http::Request::builder()
                .uri("/v1/self")
                .header(header::AUTHORIZATION, "Bearer owner-tok")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let self_after_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(self_after.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(self_after_json["grant"]["id"], task_grant_id);
    assert!(self_after_json.get("improvementGrant").is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn goal_transitions_dispatch_deduplicated_push_without_blocking_on_failures() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let db = TempDb::new();
    let store = Store::open_sqlite(&db.path, PayloadKey::new([13_u8; 32]))
        .await
        .unwrap();
    let owner = store
        .bind_owner(&VerifiedIdentity {
            issuer: "local".into(),
            subject: "owner-push".into(),
        })
        .await
        .unwrap();
    let agent = store
        .ensure_agent(&owner, "chopin", "owner-push")
        .await
        .unwrap();

    // Register a real device and UnifiedPush target in SQLite.
    let invite = store
        .issue_invite(
            &owner,
            vec!["offline_access".into()],
            SignedDuration::from_secs(60),
        )
        .await
        .unwrap();
    let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    let challenge = gesang_core::compute_pkce_s256(verifier);
    let (auth_code, _) = store
        .authorize_with_invite(&gesang_core::AuthorizePkceRequest {
            invite_code: invite.code.as_str().to_owned(),
            client_id: "gesang-cli".into(),
            redirect_uri: "dev.gesang.app:/oauth/callback".into(),
            code_challenge: challenge,
            code_challenge_method: "S256".into(),
            requested_scopes: vec!["offline_access".into()],
            device_name: "pixel".into(),
            ttl: SignedDuration::from_secs(60),
        })
        .await
        .unwrap();
    let tokens = store
        .exchange_auth_code(&gesang_core::ExchangeAuthCodeRequest {
            code: auth_code.as_str().to_owned(),
            client_id: "gesang-cli".into(),
            redirect_uri: "dev.gesang.app:/oauth/callback".into(),
            code_verifier: verifier.into(),
            access_ttl: SignedDuration::from_secs(60),
            refresh_ttl: SignedDuration::from_secs(3600),
        })
        .await
        .unwrap();

    let received: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let fail_mode = Arc::new(Mutex::new(false));
    let push_app = Router::new().route(
        "/hook",
        post({
            let received = received.clone();
            let fail_mode = fail_mode.clone();
            move |Json(body): Json<Value>| {
                let received = received.clone();
                let fail_mode = fail_mode.clone();
                async move {
                    if *fail_mode.lock().unwrap() {
                        return StatusCode::INTERNAL_SERVER_ERROR;
                    }
                    received.lock().unwrap().push(body);
                    StatusCode::OK
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let push_handle = tokio::spawn(async move {
        axum::serve(listener, push_app).await.unwrap();
    });

    store
        .register_device_push(
            &owner,
            tokens.device_id,
            &gesang_api::PushRegistration {
                provider: PushProvider::UnifiedPush,
                project_id: String::new(),
                target: PushTarget::UnifiedPush {
                    endpoint: format!("http://{addr}/hook"),
                },
            },
        )
        .await
        .unwrap();

    let sender = Arc::new(
        UnifiedPushSender::new(
            reqwest::Client::new(),
            None,
            UnifiedPushPolicy {
                allowed_origins: Vec::new(),
                allow_insecure_local: true,
            },
        )
        .unwrap(),
    );
    let dispatcher = gesang_host::PushDispatcher::new(store.clone(), vec![sender]);

    let make_snap =
        |goal_id: &str, version: u64, status: gesang_api::GoalStatus| gesang_api::GoalSnapshot {
            goal_id: goal_id.into(),
            conversation_id: 1,
            version,
            objective: "SECRET PROMPT TEXT MUST NEVER APPEAR".into(),
            completion_criteria: vec!["SECRET CRITERIA".into()],
            status,
            grant: gesang_api::GoalGrant {
                id: "g1".into(),
                version: 1,
            },
            created_at: 1000.0,
            updated_at: 2000.0,
            waiting: Some(gesang_api::GoalWaiting {
                reason: "SECRET WAIT REASON".into(),
                question_id: None,
                until: None,
            }),
            result: Some(gesang_api::GoalResult {
                summary: "SECRET ASSISTANT OUTPUT".into(),
                evidence: Vec::new(),
                verified_at: 2000.0,
            }),
            require_review: None,
        };

    // Running does NOT push.
    dispatcher.dispatch_goal_update(
        &owner,
        agent.id,
        &make_snap("g-1", 1, gesang_api::GoalStatus::Running),
    );
    // WaitingUser pushes once; duplicate (goalId, version, status) is deduplicated.
    dispatcher.dispatch_goal_update(
        &owner,
        agent.id,
        &make_snap("g-1", 2, gesang_api::GoalStatus::WaitingUser),
    );
    dispatcher.dispatch_goal_update(
        &owner,
        agent.id,
        &make_snap("g-1", 2, gesang_api::GoalStatus::WaitingUser),
    );
    // Completed and Failed push once each.
    dispatcher.dispatch_goal_update(
        &owner,
        agent.id,
        &make_snap("g-1", 3, gesang_api::GoalStatus::Completed),
    );
    dispatcher.dispatch_goal_update(
        &owner,
        agent.id,
        &make_snap("g-2", 1, gesang_api::GoalStatus::Failed),
    );

    for _ in 0..80 {
        if received.lock().unwrap().len() >= 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    tokio::time::sleep(Duration::from_millis(40)).await;

    // 500 failure does NOT panic or block caller.
    *fail_mode.lock().unwrap() = true;
    dispatcher.dispatch_goal_update(
        &owner,
        agent.id,
        &make_snap("g-3", 1, gesang_api::GoalStatus::Failed),
    );
    tokio::time::sleep(Duration::from_millis(60)).await;

    let captured = received.lock().unwrap().clone();
    assert_eq!(captured.len(), 3, "expected exactly 3 deduplicated pushes");
    for item in &captured {
        let obj = item.as_object().unwrap();
        assert_eq!(obj.len(), 4);
        assert_eq!(obj["version"], 1);
        assert!(Uuid::parse_str(obj["eventId"].as_str().unwrap()).is_ok());
        assert_eq!(obj["agentId"], agent.id.to_string());
        let raw = item.to_string();
        assert!(!raw.contains("SECRET"));
    }

    push_handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn background_watcher_dispatches_pushes_with_zero_client_sse_and_shuts_down_cleanly() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let _ = rustls::crypto::ring::default_provider().install_default();

    let db = TempDb::new();
    let store = Store::open_sqlite(&db.path, PayloadKey::new([41_u8; 32]))
        .await
        .unwrap();
    let owner = store
        .bind_owner(&VerifiedIdentity {
            issuer: "local".into(),
            subject: "watch-owner".into(),
        })
        .await
        .unwrap();

    // Register a real device push target via built-in OAuth PKCE flow.
    let invite = store
        .issue_invite(
            &owner,
            vec!["offline_access".into()],
            SignedDuration::from_secs(60),
        )
        .await
        .unwrap();
    let verifier = "watcher-pkce-verifier-0123456789abcdef0123456789";
    let challenge = gesang_core::compute_pkce_s256(verifier);
    let (auth_code, _) = store
        .authorize_with_invite(&gesang_core::AuthorizePkceRequest {
            invite_code: invite.code.as_str().to_owned(),
            client_id: "gesang-cli".into(),
            redirect_uri: "dev.gesang.app:/oauth/callback".into(),
            code_challenge: challenge,
            code_challenge_method: "S256".into(),
            requested_scopes: vec!["offline_access".into()],
            device_name: "phone-doze".into(),
            ttl: SignedDuration::from_secs(60),
        })
        .await
        .unwrap();
    let tokens = store
        .exchange_auth_code(&gesang_core::ExchangeAuthCodeRequest {
            code: auth_code.as_str().to_owned(),
            client_id: "gesang-cli".into(),
            redirect_uri: "dev.gesang.app:/oauth/callback".into(),
            code_verifier: verifier.into(),
            access_ttl: SignedDuration::from_secs(60),
            refresh_ttl: SignedDuration::from_secs(3600),
        })
        .await
        .unwrap();

    // Real local UnifiedPush receiver.
    let received: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let push_app = Router::new().route(
        "/hook",
        post({
            let received = received.clone();
            move |Json(body): Json<Value>| {
                let received = received.clone();
                async move {
                    received.lock().unwrap().push(body);
                    StatusCode::OK
                }
            }
        }),
    );
    let push_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let push_addr = push_listener.local_addr().unwrap();
    let push_handle = tokio::spawn(async move {
        axum::serve(push_listener, push_app).await.unwrap();
    });

    store
        .register_device_push(
            &owner,
            tokens.device_id,
            &gesang_api::PushRegistration {
                provider: PushProvider::UnifiedPush,
                project_id: String::new(),
                target: PushTarget::UnifiedPush {
                    endpoint: format!("http://{push_addr}/hook"),
                },
            },
        )
        .await
        .unwrap();

    // Real local /engine/v1/events SSE server testing reconnect + Last-Event-ID + dedup + reset.
    let launch_token = "watch-launch-token".to_owned();
    let conn_count = Arc::new(AtomicUsize::new(0));
    let seen_last_event_ids: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(Vec::new()));
    let make_goal = |status: &str, version: u64| {
        json!({
            "goalId": "goal-bg-1",
            "conversationId": 1,
            "version": version,
            "objective": "SECRET PROMPT MUST NOT LEAK",
            "completionCriteria": ["SECRET CRITERIA"],
            "status": status,
            "grant": { "id": "g1", "version": 1 },
            "createdAt": 1000.0,
            "updatedAt": 2000.0,
            "waiting": { "reason": "SECRET REASON" },
            "result": { "summary": "SECRET SUMMARY", "evidence": [], "verifiedAt": 2000.0 }
        })
    };
    let engine_app = Router::new().route(
        "/engine/v1/events",
        get({
            let launch_token = launch_token.clone();
            let conn_count = conn_count.clone();
            let seen_last_event_ids = seen_last_event_ids.clone();
            move |headers: axum::http::HeaderMap| {
                let launch_token = launch_token.clone();
                let conn_count = conn_count.clone();
                let seen_last_event_ids = seen_last_event_ids.clone();
                async move {
                    if check_bearer(&headers, &launch_token).is_err() {
                        return (StatusCode::UNAUTHORIZED, Body::empty()).into_response();
                    }
                    let last_id = headers
                        .get("last-event-id")
                        .and_then(|v| v.to_str().ok())
                        .map(ToOwned::to_owned);
                    seen_last_event_ids.lock().unwrap().push(last_id);
                    let attempt = conn_count.fetch_add(1, Ordering::SeqCst);
                    let body = match attempt {
                        // First stream: Running (ignored), WaitingUser v2, then close to trigger reconnect.
                        0 => format!(
                            "id: boot-1:1\nevent: goal.updated\ndata: {}\n\n\
                             id: boot-1:2\nevent: goal.updated\ndata: {}\n\n",
                            make_goal("running", 1),
                            make_goal("waiting_user", 2),
                        ),
                        // Second stream: replay WaitingUser v2 (deduped), emit Completed v3, emit reset, then close.
                        1 => format!(
                            "id: boot-1:2\nevent: goal.updated\ndata: {}\n\n\
                             id: boot-1:3\nevent: goal.updated\ndata: {}\n\n\
                             event: reset\ndata: {{\"reason\":\"restarted\",\"bootId\":\"boot-2\"}}\n\n",
                            make_goal("waiting_user", 2),
                            make_goal("completed", 3),
                        ),
                        // Third stream after reset: keep open until cancelled by shutdown_tx.
                        _ => {
                            struct PendingBytes;
                            impl futures_core::Stream for PendingBytes {
                                type Item = Result<axum::body::Bytes, std::io::Error>;
                                fn poll_next(
                                    self: std::pin::Pin<&mut Self>,
                                    _: &mut std::task::Context<'_>,
                                ) -> std::task::Poll<Option<Self::Item>> {
                                    std::task::Poll::Pending
                                }
                            }
                            return Response::builder()
                                .status(StatusCode::OK)
                                .header(header::CONTENT_TYPE, "text/event-stream")
                                .body(Body::from_stream(PendingBytes))
                                .unwrap();
                        }
                    };
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "text/event-stream")
                        .body(Body::from(body))
                        .unwrap()
                }
            }
        }),
    );
    let engine_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let engine_addr = engine_listener.local_addr().unwrap();
    let engine_base = format!("http://{engine_addr}");
    let engine_handle = tokio::spawn(async move {
        axum::serve(engine_listener, engine_app).await.unwrap();
    });

    let runtime = setup_runtime(&store, &owner, &engine_base).await;
    let adapter = Arc::new(
        EngineAdapter::new(
            store.clone(),
            Arc::new(MockEngineConnector {
                endpoint: EngineEndpoint {
                    base_url: engine_base,
                    launch_token: Zeroizing::new(launch_token),
                },
            }),
            EngineConnectionPolicy {
                operation_timeout: Duration::from_secs(5),
                idle_timeout: Duration::from_secs(30),
            },
        )
        .unwrap(),
    );
    let sender = Arc::new(
        UnifiedPushSender::new(
            reqwest::Client::new(),
            None,
            UnifiedPushPolicy {
                allowed_origins: Vec::new(),
                allow_insecure_local: true,
            },
        )
        .unwrap(),
    );
    let dispatcher = gesang_host::PushDispatcher::new(store, vec![sender]);
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);

    // No client SSE connection is opened anywhere in this test.
    let watcher_handle =
        dispatcher.spawn_runtime_watcher(adapter, shutdown_rx, Duration::from_millis(40));

    for _ in 0..100 {
        if received.lock().unwrap().len() >= 2 && seen_last_event_ids.lock().unwrap().len() >= 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    tokio::time::sleep(Duration::from_millis(50)).await;

    let captured = received.lock().unwrap().clone();
    assert_eq!(
        captured.len(),
        2,
        "expected exactly 2 deduplicated pushes (WaitingUser + Completed): {captured:?}"
    );
    for item in &captured {
        let obj = item.as_object().unwrap();
        assert_eq!(obj.len(), 4);
        assert_eq!(obj["version"], 1);
        assert!(Uuid::parse_str(obj["eventId"].as_str().unwrap()).is_ok());
        assert_eq!(obj["agentId"], runtime.agent_id.to_string());
        assert_eq!(obj["goalId"], "goal-bg-1");
        assert!(!item.to_string().contains("SECRET"));
    }
    assert_ne!(captured[0]["eventId"], captured[1]["eventId"]);

    let ids = seen_last_event_ids.lock().unwrap().clone();
    assert!(
        ids.len() >= 3,
        "expected at least 3 SSE connections: {ids:?}"
    );
    assert_eq!(ids[0], None);
    assert_eq!(ids[1].as_deref(), Some("boot-1:2"));
    assert_eq!(ids[2], None, "reset event must clear Last-Event-ID cursor");

    // Graceful shutdown must terminate the watcher and open SSE stream promptly.
    shutdown_tx.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(2), watcher_handle)
        .await
        .expect("background push watcher failed to exit on shutdown")
        .expect("watcher task panicked");

    engine_handle.abort();
    push_handle.abort();
}
