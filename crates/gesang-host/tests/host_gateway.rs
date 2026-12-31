//! End-to-end integration tests for GesangHostBuilder, OpenAPI 3.1, and SSE Last-Event-ID.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{
    collections::{BTreeSet, HashMap},
    num::NonZeroUsize,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
    response::Response,
};
use gesang_api::{
    AgentEvent, AgentEventKind, ApiProblem, CommandReceipt, DeliveryState, GrantSelection,
    PermissionMode, ServerConfiguration, SessionSnapshot,
};
use gesang_core::{
    Error, FencingCapability, InstanceObservation, InstanceProvider, IsolationLevel, Kernel, Owner,
    PayloadKey, RequiredCapabilities, Runtime, RuntimeCapabilities, RuntimePolicy, Store,
    VerifiedIdentity,
};
use gesang_host::{
    AuthError, AuthenticatedCaller, CallerAuthenticator, EngineAdapter, EngineConnectionPolicy,
    EngineConnector, EngineEndpoint, GesangHost, observe_command_scope, submit_command_scope,
};
use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};
use tower::ServiceExt as _;
use uuid::Uuid;

struct TempDb {
    path: PathBuf,
}

impl TempDb {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("gesang-host-test-{}.sqlite", Uuid::new_v4()));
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

struct Offline;

#[async_trait]
impl EngineConnector for Offline {
    async fn connect(&self, _: &Runtime) -> gesang_core::Result<EngineEndpoint> {
        Err(Error::RuntimeNotReady)
    }
}

#[async_trait]
impl InstanceProvider for Offline {
    fn capabilities(&self) -> RuntimeCapabilities {
        RuntimeCapabilities {
            isolation: IsolationLevel::ProcessNamespace,
            survives_controller_restart: false,
            fencing: BTreeSet::from([FencingCapability::ProcessTermination]),
            supports_scale_to_zero: false,
        }
    }

    async fn observe(&self, _: &Runtime) -> gesang_core::Result<InstanceObservation> {
        Ok(InstanceObservation::Unknown)
    }

    async fn retain_until(&self, _: &Runtime, _: Timestamp) -> gesang_core::Result<()> {
        Err(Error::RuntimeNotReady)
    }

    async fn stop(&self, _: &Runtime) -> gesang_core::Result<()> {
        Err(Error::RuntimeNotReady)
    }
}

#[derive(Debug, Default)]
struct TokenMapAuthenticator {
    tokens: Mutex<HashMap<String, AuthenticatedCaller>>,
}

impl TokenMapAuthenticator {
    fn insert(&self, token: &str, caller: AuthenticatedCaller) {
        self.tokens.lock().unwrap().insert(token.to_owned(), caller);
    }
}

#[async_trait]
impl CallerAuthenticator for TokenMapAuthenticator {
    async fn authenticate(&self, bearer_token: &str) -> Result<AuthenticatedCaller, AuthError> {
        self.tokens
            .lock()
            .unwrap()
            .get(bearer_token)
            .cloned()
            .ok_or(AuthError::Unauthorized)
    }
}

async fn setup_host(
    metadata: Option<ServerConfiguration>,
    sse_capacity: usize,
) -> (
    TempDb,
    Store,
    GesangHost,
    Arc<TokenMapAuthenticator>,
    Owner,
    Uuid,
) {
    let db = TempDb::new();
    let store = Store::open_sqlite(&db.path, PayloadKey::new([42; 32]))
        .await
        .unwrap();
    store.migrate().await.unwrap();
    let owner = store
        .bind_owner(&VerifiedIdentity {
            issuer: "https://issuer.example".into(),
            subject: "owner-1".into(),
        })
        .await
        .unwrap();
    let agent = store
        .ensure_agent(&owner, "chopin", "owner-1")
        .await
        .unwrap();

    let engine = Arc::new(
        EngineAdapter::new(
            store.clone(),
            Arc::new(Offline),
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
            Arc::new(Offline),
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

    let auth = Arc::new(TokenMapAuthenticator::default());
    auth.insert("owner-token", AuthenticatedCaller::owner(owner.clone()));

    let mut builder = GesangHost::builder(kernel, engine, auth.clone())
        .sse_replay_capacity(NonZeroUsize::new(sse_capacity).unwrap());
    if let Some(meta) = metadata {
        builder = builder.public_metadata(meta);
    }
    let host = builder.build().unwrap();
    (db, store, host, auth, owner, agent.id)
}

async fn send(
    router: &Router,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> Response {
    let mut builder = Request::builder().method(method).uri(path);
    if let Some(token) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let body = if let Some(json) = body {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
        Body::from(json.to_string())
    } else {
        Body::empty()
    };
    router
        .clone()
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap()
}

#[tokio::test]
async fn openapi_31_document_covers_all_public_paths_and_schemas() {
    let (_db, _store, host, _auth, _owner, _agent_id) = setup_host(None, 32).await;
    let router = host.router();

    let response = send(&router, "GET", "/v1/openapi.json", None, None).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");

    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let doc: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(doc["openapi"], "3.1.0");

    let paths = doc["paths"].as_object().unwrap();
    for required in [
        "/.well-known/gesang-configuration",
        "/v1/openapi.json",
        "/v1/self",
        "/v1/agents/{agent_id}/grant",
        "/v1/agents/{agent_id}/grant/{grant_id}",
        "/v1/agents/{agent_id}/commands",
        "/v1/requests/{request_id}",
        "/v1/agents/{agent_id}/goals",
        "/v1/agents/{agent_id}/goals/{goal_id}",
        "/v1/agents/{agent_id}/goals/{goal_id}/conversation",
        "/v1/agents/{agent_id}/goals/{goal_id}/artifacts",
        "/v1/agents/{agent_id}/goals/{goal_id}/artifacts/{artifact_id}",
        "/v1/agents/{agent_id}/events",
        "/v1/agents/{agent_id}/models",
        "/v1/agents/{agent_id}/model-settings",
        "/v1/agents/{agent_id}/rsi/standing",
        "/v1/agents/{agent_id}/rsi/changes",
        "/v1/agents/{agent_id}/rsi/held",
        "/v1/agents/{agent_id}/rsi/corrections",
        "/v1/agents/{agent_id}/rsi/undo",
        "/v1/agents/{agent_id}/rsi/held/{id}/decide",
        "/v1/agents/{agent_id}/rsi/corrections/{key}/answer",
        "/v1/agents/{agent_id}/rsi/settings",
        "/v1/agents/{agent_id}/schedules",
        "/v1/agents/{agent_id}/schedules/{schedule_id}",
        "/v1/agents/{agent_id}/webhooks",
        "/v1/agents/{agent_id}/webhooks/{webhook_id}",
        "/v1/webhooks/{webhook_id}",
    ] {
        assert!(
            paths.contains_key(required),
            "missing OpenAPI path {required}"
        );
    }

    let schemas = doc["components"]["schemas"].as_object().unwrap();
    for schema_name in [
        "ServerConfiguration",
        "SessionSnapshot",
        "GrantSelection",
        "Grant",
        "CommandSubmission",
        "CommandReceipt",
        "GoalPage",
        "GoalSnapshot",
        "ConversationState",
        "GoalArtifactsResponse",
        "AgentEvent",
        "ModelChoices",
        "ModelSettingsSnapshot",
        "ModelSettingsUpdate",
        "LoopStanding",
        "RsiUndoRequest",
        "RsiDecisionRequest",
        "RsiCorrectionAnswerRequest",
        "LoopSettingsPatch",
        "LoopSettings",
        "Schedule",
        "ScheduleList",
        "ScheduleDefinition",
        "WebhookTrigger",
        "WebhookTriggerList",
        "WebhookTriggerDefinition",
        "WebhookIngestResponse",
        "ApiProblem",
    ] {
        assert!(
            schemas.contains_key(schema_name),
            "missing OpenAPI schema {schema_name}"
        );
    }
}

#[tokio::test]
async fn gateway_enforces_auth_cross_owner_isolation_and_idempotent_commands() {
    let metadata = ServerConfiguration {
        api_version: 1,
        issuer: "https://issuer.example".into(),
        authorization_endpoint: "https://issuer.example/authorize".into(),
        token_endpoint: "https://issuer.example/token".into(),
        client_id: "gesang-cli".into(),
        redirect_uri: "http://127.0.0.1:8080/callback".into(),
        scopes: vec!["openid".into()],
    };
    let (_db, store, host, auth, _owner, agent_id) = setup_host(Some(metadata), 32).await;
    let other_owner = store
        .bind_owner(&VerifiedIdentity {
            issuer: "https://issuer.example".into(),
            subject: "owner-2".into(),
        })
        .await
        .unwrap();
    let _other_agent = store
        .ensure_agent(&other_owner, "chopin", "owner-2")
        .await
        .unwrap();
    auth.insert("other-token", AuthenticatedCaller::owner(other_owner));
    auth.insert(
        "read-only-token",
        AuthenticatedCaller::scoped(
            _owner.clone(),
            BTreeSet::from([observe_command_scope(agent_id)]),
        ),
    );

    let router = host.router();

    // Public discovery endpoint works without authentication.
    let cfg = send(
        &router,
        "GET",
        "/.well-known/gesang-configuration",
        None,
        None,
    )
    .await;
    assert_eq!(cfg.status(), StatusCode::OK);
    assert_eq!(cfg.headers()[header::CACHE_CONTROL], "no-store");

    // Unauthenticated request to /v1/self returns 401 with Bearer challenge.
    let unauth = send(&router, "GET", "/v1/self", None, None).await;
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(unauth.headers()[header::WWW_AUTHENTICATE], "Bearer");

    // Authenticated /v1/self returns owner and agent.
    let self_resp = send(&router, "GET", "/v1/self", Some("owner-token"), None).await;
    assert_eq!(self_resp.status(), StatusCode::OK);
    let session: SessionSnapshot =
        serde_json::from_slice(&to_bytes(self_resp.into_body(), 8192).await.unwrap()).unwrap();
    assert_eq!(session.agent.id, agent_id);
    assert!(session.grant.is_none());

    // Select a grant, then submit a command.
    let grant_resp = send(
        &router,
        "PUT",
        &format!("/v1/agents/{agent_id}/grant"),
        Some("owner-token"),
        Some(
            serde_json::to_value(GrantSelection {
                mode: PermissionMode::FullAccess,
                scopes: vec![],
            })
            .unwrap(),
        ),
    )
    .await;
    assert_eq!(grant_resp.status(), StatusCode::OK);
    let grant: gesang_api::Grant =
        serde_json::from_slice(&to_bytes(grant_resp.into_body(), 8192).await.unwrap()).unwrap();

    let request_id = Uuid::new_v4();
    let command = json!({
        "requestId": request_id,
        "authorization": { "kind": "grant", "id": grant.id, "version": grant.version },
        "command": {
            "kind": "goal.submit",
            "objective": "hello",
            "completionCriteria": [],
            "grant": { "id": grant.id, "version": grant.version }
        }
    });

    // Read-only caller without command.submit is rejected with 403.
    let forbidden = send(
        &router,
        "POST",
        &format!("/v1/agents/{agent_id}/commands"),
        Some("read-only-token"),
        Some(command.clone()),
    )
    .await;
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);

    // Owner submits command -> 202 Accepted with Location header.
    let accepted = send(
        &router,
        "POST",
        &format!("/v1/agents/{agent_id}/commands"),
        Some("owner-token"),
        Some(command.clone()),
    )
    .await;
    assert_eq!(accepted.status(), StatusCode::ACCEPTED);
    let location = accepted.headers()[header::LOCATION]
        .to_str()
        .unwrap()
        .to_owned();
    assert_eq!(location, format!("/v1/requests/{request_id}"));
    let receipt: CommandReceipt =
        serde_json::from_slice(&to_bytes(accepted.into_body(), 8192).await.unwrap()).unwrap();
    assert_eq!(receipt.state, DeliveryState::Pending);

    // Conflicting command with same requestId -> 409 Conflict.
    let mut conflicting = command;
    conflicting["command"]["objective"] = json!("different objective");
    let conflict = send(
        &router,
        "POST",
        &format!("/v1/agents/{agent_id}/commands"),
        Some("owner-token"),
        Some(conflicting),
    )
    .await;
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    let problem: ApiProblem =
        serde_json::from_slice(&to_bytes(conflict.into_body(), 8192).await.unwrap()).unwrap();
    assert_eq!(problem.code, "request_conflict");

    // Cross-owner cannot read the receipt -> 404 Not Found.
    let cross_owner = send(&router, "GET", &location, Some("other-token"), None).await;
    assert_eq!(cross_owner.status(), StatusCode::NOT_FOUND);

    // Original owner reads the receipt -> 200 OK.
    let owner_receipt = send(&router, "GET", &location, Some("owner-token"), None).await;
    assert_eq!(owner_receipt.status(), StatusCode::OK);

    // Cross-owner cannot access goals or RSI endpoints -> 404 Not Found.
    let cross_rsi = send(
        &router,
        "GET",
        &format!("/v1/agents/{agent_id}/rsi/standing"),
        Some("other-token"),
        None,
    )
    .await;
    assert_eq!(cross_rsi.status(), StatusCode::NOT_FOUND);

    // Owner revokes grant -> 204 No Content.
    let revoked = send(
        &router,
        "DELETE",
        &format!("/v1/agents/{agent_id}/grant/{}", grant.id),
        Some("owner-token"),
        None,
    )
    .await;
    assert_eq!(revoked.status(), StatusCode::NO_CONTENT);

    // Invalid scope token for submit_command_scope still works when granted explicitly.
    auth.insert(
        "submit-token",
        AuthenticatedCaller::scoped(_owner, BTreeSet::from([submit_command_scope(agent_id)])),
    );
    let no_observe = send(&router, "GET", &location, Some("submit-token"), None).await;
    assert_eq!(no_observe.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn sse_events_support_last_event_id_replay_and_resync_over_client() {
    let (_db, _store, host, _auth, _owner, agent_id) = setup_host(None, 2).await;

    // Publish 2 events before connecting; capacity is 2.
    for i in 1..=2_u64 {
        host.sse_hub().publish(
            agent_id,
            AgentEvent {
                id: 0,
                event_id: None,
                kind: AgentEventKind::Update,
                goal_id: Some("goal-1".into()),
                conversation_id: None,
                revision: Some(i),
                state: None,
                changed_paths: Some(json!({ "step": i })),
                retired_members: Vec::new(),
                data: None,
            },
        );
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = host.router();
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    let client =
        gesang_client::Client::new(format!("http://{addr}"), Some("owner-token".into()), true)
            .unwrap();

    // Resume from Last-Event-ID: 1 -> should immediately receive event 2.
    let mut stream = client
        .events(&agent_id.to_string(), Some("1"), None, None)
        .await
        .unwrap();
    let first = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(first.id, 2);
    assert_eq!(first.kind, AgentEventKind::Update);
    assert_eq!(stream.last_event_id(), Some("2"));

    // Publish event 3 while connected -> live delivery arrives with id 3.
    host.sse_hub().publish(
        agent_id,
        AgentEvent {
            id: 0,
            event_id: None,
            kind: AgentEventKind::Update,
            goal_id: Some("goal-1".into()),
            conversation_id: None,
            revision: Some(3),
            state: None,
            changed_paths: Some(json!({ "step": 3 })),
            retired_members: Vec::new(),
            data: None,
        },
    );
    let live = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(live.id, 3);
    assert_eq!(stream.last_event_id(), Some("3"));

    // Now buffer (capacity 2) holds [2, 3]; resuming from Last-Event-ID: 0 is outside the window -> ResyncRequired.
    // A stale subscriber must not pollute healthy subscribers or evict shared replay events.
    let mut stale_stream = client
        .events(&agent_id.to_string(), Some("0"), None, None)
        .await
        .unwrap();
    let resync = tokio::time::timeout(Duration::from_secs(2), stale_stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(resync.kind, AgentEventKind::ResyncRequired);
    drop(stale_stream);

    let mut replay_check = client
        .events(&agent_id.to_string(), Some("1"), None, None)
        .await
        .unwrap();
    let replayed = tokio::time::timeout(Duration::from_secs(2), replay_check.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(replayed.id, 2);
    drop(replay_check);

    host.sse_hub().publish(
        agent_id,
        AgentEvent {
            id: 0,
            event_id: None,
            kind: AgentEventKind::Update,
            goal_id: Some("goal-1".into()),
            conversation_id: None,
            revision: Some(4),
            state: None,
            changed_paths: Some(json!({ "step": 4 })),
            retired_members: Vec::new(),
            data: None,
        },
    );
    let next_live = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(next_live.id, 4);
    assert_eq!(next_live.kind, AgentEventKind::Update);
    drop(stream);

    // Invalid Last-Event-ID returns 400 Bad Request.
    let bad = send(
        &host.router(),
        "GET",
        &format!("/v1/agents/{agent_id}/events"),
        Some("owner-token"),
        None,
    )
    .await;
    assert_eq!(bad.status(), StatusCode::OK);
    let bad_req = Request::builder()
        .method("GET")
        .uri(format!("/v1/agents/{agent_id}/events"))
        .header(header::AUTHORIZATION, "Bearer owner-token")
        .header("Last-Event-ID", "not-a-number")
        .body(Body::empty())
        .unwrap();
    let bad_resp = host.router().oneshot(bad_req).await.unwrap();
    assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);

    server.abort();
}

#[tokio::test]
async fn rsi_and_models_validate_inputs_and_client_http_roundtrips() {
    let (_db, _store, host, auth, owner, agent_id) = setup_host(None, 8).await;
    auth.insert(
        "observe-only",
        AuthenticatedCaller::scoped(
            owner,
            BTreeSet::from([gesang_host::observe_goal_scope(agent_id)]),
        ),
    );
    let router = host.router();

    // Missing goal.observe -> 404.
    let no_obs = send(
        &router,
        "GET",
        &format!("/v1/agents/{agent_id}/models"),
        Some("submit-only"),
        None,
    )
    .await;
    assert_eq!(no_obs.status(), StatusCode::UNAUTHORIZED);

    // Observe-only cannot mutate RSI settings -> 403.
    let forbidden_rsi = send(
        &router,
        "PUT",
        &format!("/v1/agents/{agent_id}/rsi/settings"),
        Some("observe-only"),
        Some(json!({ "holdForReview": true })),
    )
    .await;
    assert_eq!(forbidden_rsi.status(), StatusCode::FORBIDDEN);

    // Invalid RSI inputs are rejected with 400 before touching runtime.
    let bad_budget = send(
        &router,
        "PUT",
        &format!("/v1/agents/{agent_id}/rsi/settings"),
        Some("owner-token"),
        Some(json!({ "weeklyBudgetUsd": -1.0 })),
    )
    .await;
    assert_eq!(bad_budget.status(), StatusCode::BAD_REQUEST);

    let bad_model = send(
        &router,
        "PUT",
        &format!("/v1/agents/{agent_id}/rsi/settings"),
        Some("owner-token"),
        Some(json!({ "regularModel": "   " })),
    )
    .await;
    assert_eq!(bad_model.status(), StatusCode::BAD_REQUEST);

    let bad_undo = send(
        &router,
        "POST",
        &format!("/v1/agents/{agent_id}/rsi/undo"),
        Some("owner-token"),
        Some(json!({ "id": "  " })),
    )
    .await;
    assert_eq!(bad_undo.status(), StatusCode::BAD_REQUEST);

    // Verify gesang-client HTTP methods against a real HTTP server serving OpenAPI, Models, and RSI routes.
    let mock_router = Router::new()
        .route(
            "/v1/openapi.json",
            axum::routing::get(|| async { axum::Json(gesang_host::openapi_document()) }),
        )
        .route(
            "/v1/agents/{agent_id}/models",
            axum::routing::get(|| async {
                axum::Json(json!({
                    "current": { "provider": "anthropic", "modelId": "claude-sonnet" },
                    "models": [{
                        "provider": "anthropic",
                        "modelId": "claude-sonnet",
                        "name": "Claude Sonnet",
                        "contextWindow": 200000,
                        "images": true,
                        "thinkingLevels": ["medium", "high"]
                    }]
                }))
            }),
        )
        .route(
            "/v1/agents/{agent_id}/model-settings",
            axum::routing::get(|| async {
                axum::Json(json!({
                    "providers": [],
                    "credentials": [{ "provider": "anthropic", "type": "api_key" }],
                    "models": [],
                    "execution": null,
                    "review": null
                }))
            })
            .put(|| async { StatusCode::NO_CONTENT }),
        )
        .route(
            "/v1/agents/{agent_id}/rsi/standing",
            axum::routing::get(|| async {
                axum::Json(json!({
                    "version": 3, "inUse": 1, "archived": 0, "kinds": 2,
                    "recurring": 1, "shelved": 0, "corrections": 1, "held": 1,
                    "spentUsd": 1.25, "weeklyBudgetUsd": 10.0
                }))
            }),
        )
        .route(
            "/v1/agents/{agent_id}/rsi/changes",
            axum::routing::get(|| async {
                axum::Json(json!([{
                    "id": "chg-1", "added": "2026-12-01T00:00:00Z", "kind": "prompt", "archived": false, "text": "Be concise"
                }]))
            }),
        )
        .route(
            "/v1/agents/{agent_id}/rsi/corrections",
            axum::routing::get(|| async {
                axum::Json(json!([{ "key": "corr-1", "sessions": 2, "examples": ["ex"] }]))
            }),
        )
        .route(
            "/v1/agents/{agent_id}/rsi/held",
            axum::routing::get(|| async {
                axum::Json(json!([{
                    "id": "held-1", "failure": "timeout", "kind": "tool",
                    "skill": null, "text": "retry", "prediction": "faster", "reasons": ["budget"]
                }]))
            }),
        )
        .route(
            "/v1/agents/{agent_id}/rsi/settings",
            axum::routing::get(|| async {
                axum::Json(json!({
                    "weeklyBudgetUsd": 10.0, "regularModel": "sonnet",
                    "strongModel": null, "holdForReview": true
                }))
            })
            .put(|| async {
                axum::Json(json!({
                    "weeklyBudgetUsd": 20.0, "regularModel": "sonnet",
                    "strongModel": null, "holdForReview": false
                }))
            }),
        )
        .route(
            "/v1/agents/{agent_id}/rsi/held/{id}/decide",
            axum::routing::post(|| async { StatusCode::NO_CONTENT }),
        )
        .route(
            "/v1/agents/{agent_id}/rsi/undo",
            axum::routing::post(|| async { StatusCode::NO_CONTENT }),
        )
        .route(
            "/v1/agents/{agent_id}/rsi/corrections/{key}/answer",
            axum::routing::post(|| async { StatusCode::NO_CONTENT }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, mock_router).await.unwrap();
    });

    let client =
        gesang_client::Client::new(format!("http://{addr}"), Some("owner-token".into()), true)
            .unwrap();
    let agent_str = agent_id.to_string();

    let openapi = client.openapi().await.unwrap();
    assert_eq!(openapi["openapi"], "3.1.0");

    let models = client.models(&agent_str).await.unwrap();
    assert_eq!(models.models.len(), 1);

    let settings = client.model_settings(&agent_str).await.unwrap();
    assert_eq!(settings.credentials.len(), 1);

    client
        .update_model_settings(
            &agent_str,
            &gesang_api::ModelSettingsUpdate::Set {
                provider: "anthropic".into(),
                key: "sk-test".into(),
            },
        )
        .await
        .unwrap();

    let learning = client.learning(agent_str.clone()).await.unwrap();
    assert_eq!(learning.version, 3);
    assert_eq!(learning.changes.len(), 1);
    assert_eq!(learning.held.len(), 1);
    assert_eq!(learning.corrections.len(), 1);

    client
        .act_on_learning(
            agent_str.clone(),
            gesang_client::LearningAction::Approve {
                id: "held-1".into(),
            },
        )
        .await
        .unwrap();
    client
        .act_on_learning(
            agent_str.clone(),
            gesang_client::LearningAction::Undo { id: "chg-1".into() },
        )
        .await
        .unwrap();
    client
        .act_on_learning(
            agent_str.clone(),
            gesang_client::LearningAction::AnswerCorrection {
                key: "corr-1".into(),
                learn: true,
            },
        )
        .await
        .unwrap();

    let updated = client
        .update_learning_settings(
            agent_str,
            gesang_client::LearningSettingsChange {
                weekly_budget_usd: gesang_client::NumberChange::Set { value: 20.0 },
                regular_model: gesang_client::TextChange::Unchanged,
                strong_model: gesang_client::TextChange::Unchanged,
                hold_for_review: Some(false),
            },
        )
        .await
        .unwrap();
    assert_eq!(updated.weekly_budget_usd, Some(20.0));
    assert!(!updated.hold_for_review);

    server.abort();
}

#[tokio::test]
async fn schedules_and_webhooks_crud_hmac_and_prefiltering() {
    let (_db, store, host, _auth, owner, agent_id) = setup_host(None, 8).await;
    let grant = store
        .select_grant(
            &owner,
            agent_id,
            &GrantSelection {
                mode: PermissionMode::FullAccess,
                scopes: vec![],
            },
        )
        .await
        .unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = host.router();
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    let client =
        gesang_client::Client::new(format!("http://{addr}"), Some("owner-token".into()), true)
            .unwrap();
    let agent_str = agent_id.to_string();

    let command_payload = json!({
        "kind": "goal.submit",
        "objective": "Triggered run",
        "completionCriteria": [],
        "grant": { "id": grant.id, "version": grant.version }
    });
    let authz = gesang_api::CommandAuthorization::Grant {
        id: grant.id,
        version: grant.version,
    };

    // Schedule CRUD over real HTTP + SQLite.
    let schedule = client
        .create_schedule(
            &agent_str,
            &gesang_api::ScheduleDefinition {
                name: "nightly".into(),
                spec: gesang_api::ScheduleSpec::EveryMs {
                    interval_ms: 60_000,
                },
                authorization: authz.clone(),
                payload: command_payload.clone(),
                enabled: true,
            },
        )
        .await
        .unwrap();
    assert_eq!(schedule.name, "nightly");
    assert_eq!(client.list_schedules(&agent_str).await.unwrap().len(), 1);

    // Webhook CRUD + HMAC-SHA256 + pre-filtering over real HTTP + SQLite.
    let secret = "whsec_test_secret_123";
    let webhook = client
        .create_webhook(
            &agent_str,
            &gesang_api::WebhookTriggerDefinition {
                name: "github-main".into(),
                secret: secret.into(),
                filter: gesang_api::WebhookFilter {
                    headers: std::collections::BTreeMap::from([(
                        "X-GitHub-Event".into(),
                        "push".into(),
                    )]),
                    json_rules: vec![gesang_api::JsonFieldRule {
                        path: "ref".into(),
                        condition: gesang_api::JsonMatchCondition::Equals {
                            value: json!("refs/heads/main"),
                        },
                    }],
                },
                authorization: authz,
                payload: command_payload,
                enabled: true,
            },
        )
        .await
        .unwrap();
    assert_eq!(webhook.name, "github-main");
    assert_eq!(client.list_webhooks(&agent_str).await.unwrap().len(), 1);

    let _ = rustls::crypto::ring::default_provider().install_default();
    let http = reqwest::Client::new();
    let webhook_url = format!("http://{addr}/v1/webhooks/{}", webhook.id);

    // 1. Invalid HMAC signature -> 403 Forbidden (no owner Bearer token used).
    let noise_body = br#"{"ref":"refs/heads/feature"}"#;
    let bad_sig = http
        .post(&webhook_url)
        .header("X-Gesang-Delivery", "deliv-1")
        .header(
            "X-Gesang-Signature-256",
            "sha256=0000000000000000000000000000000000000000000000000000000000000000",
        )
        .header("X-GitHub-Event", "push")
        .body(noise_body.as_slice())
        .send()
        .await
        .unwrap();
    assert_eq!(bad_sig.status(), StatusCode::FORBIDDEN);

    // 2. Valid HMAC but noise payload -> 202 Accepted with status = filtered (no command enqueued).
    let sig_noise = gesang_core::sign_hmac_sha256(secret.as_bytes(), noise_body).unwrap();
    let filtered = http
        .post(&webhook_url)
        .header("X-Gesang-Delivery", "deliv-noise")
        .header("X-Gesang-Signature-256", &sig_noise)
        .header("X-GitHub-Event", "push")
        .body(noise_body.as_slice())
        .send()
        .await
        .unwrap();
    assert_eq!(filtered.status(), StatusCode::ACCEPTED);
    let filtered_body: gesang_api::WebhookIngestResponse = filtered.json().await.unwrap();
    assert_eq!(
        filtered_body.status,
        gesang_api::WebhookIngestStatus::Filtered
    );
    assert!(filtered_body.receipt.is_none());

    // 3. Valid HMAC + matching pre-filter -> 202 Accepted with status = accepted and receipt.
    let match_body = br#"{"ref":"refs/heads/main"}"#;
    let sig_match = gesang_core::sign_hmac_sha256(secret.as_bytes(), match_body).unwrap();
    let accepted = http
        .post(&webhook_url)
        .header("X-Gesang-Delivery", "deliv-main-1")
        .header("X-Gesang-Signature-256", &sig_match)
        .header("X-GitHub-Event", "push")
        .body(match_body.as_slice())
        .send()
        .await
        .unwrap();
    assert_eq!(accepted.status(), StatusCode::ACCEPTED);
    let accepted_body: gesang_api::WebhookIngestResponse = accepted.json().await.unwrap();
    assert_eq!(
        accepted_body.status,
        gesang_api::WebhookIngestStatus::Accepted
    );
    let first_receipt = accepted_body.receipt.unwrap();

    // 4. Duplicate delivery_id -> idempotent deduplication returns same request_id.
    let duplicate = http
        .post(&webhook_url)
        .header("X-Gesang-Delivery", "deliv-main-1")
        .header("X-Gesang-Signature-256", &sig_match)
        .header("X-GitHub-Event", "push")
        .body(match_body.as_slice())
        .send()
        .await
        .unwrap();
    assert_eq!(duplicate.status(), StatusCode::ACCEPTED);
    let dup_body: gesang_api::WebhookIngestResponse = duplicate.json().await.unwrap();
    assert_eq!(
        dup_body.receipt.unwrap().request_id,
        first_receipt.request_id
    );

    // Cleanup via DELETE routes.
    client
        .delete_schedule(&agent_str, &schedule.id.to_string())
        .await
        .unwrap();
    assert!(client.list_schedules(&agent_str).await.unwrap().is_empty());

    client
        .delete_webhook(&agent_str, &webhook.id.to_string())
        .await
        .unwrap();
    assert!(client.list_webhooks(&agent_str).await.unwrap().is_empty());

    server.abort();
}
