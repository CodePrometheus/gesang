//! End-to-end integration tests for the owner-governed global memory hub (SQLite + FTS5 + ApprovalFreeze).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{
    collections::{BTreeMap, BTreeSet},
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use axum::{Json, Router, extract::State, http::StatusCode, routing::post};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use gesang_api::{
    DecisionCardView, DecisionKind, DecisionOpenPayload, DecisionSettlement, DecisionStatus,
    DistillMemoriesResponse, EnrollNodeResponse, MemoryCategory, MemoryRecord, MemorySearchHit,
    MemorySnapshotResponse, MemoryStatus, NodeEnrollmentResponse, NodeOs, ProposeMemoryResponse,
    PushProvider, PushRegistration, PushTarget,
};
use gesang_core::{
    Activity, Admission, DEFAULT_ACCESS_TOKEN_TTL, DEFAULT_AUTH_CODE_TTL, DEFAULT_INVITE_TTL,
    DEFAULT_REFRESH_TOKEN_TTL, Error as CoreError, FencingCapability, InstanceIntent,
    InstanceObservation, InstancePlan, InstanceProvider, InstancePurpose, IsolationLevel, Kernel,
    Owner, PayloadKey, PreparationProgress, PreviousWriter, RequiredCapabilities, Runtime,
    RuntimeCapabilities, RuntimeClaim, RuntimePolicy, Store, VerifiedIdentity,
};
use gesang_host::{
    AuthError, AuthenticatedCaller, CallerAuthenticator, EngineAdapter, EngineConnectionPolicy,
    EngineConnector, EngineEndpoint, GesangHost, PushDispatcher, UnifiedPushPolicy,
    UnifiedPushSender,
};
use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::{net::TcpListener, sync::watch};
use uuid::Uuid;

#[derive(Debug)]
struct StaticMultiOwnerAuth {
    tokens: BTreeMap<String, Owner>,
}

#[async_trait]
impl CallerAuthenticator for StaticMultiOwnerAuth {
    async fn authenticate(&self, bearer_token: &str) -> Result<AuthenticatedCaller, AuthError> {
        self.tokens
            .get(bearer_token)
            .cloned()
            .map(AuthenticatedCaller::owner)
            .ok_or(AuthError::Unauthorized)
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

async fn setup_push_receiver() -> (SocketAddr, Arc<Mutex<Vec<Value>>>) {
    let received: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let state = received.clone();
    let app = Router::new()
        .route(
            "/push",
            post(
                |State(log): State<Arc<Mutex<Vec<Value>>>>, Json(body): Json<Value>| async move {
                    log.lock().unwrap().push(body);
                    StatusCode::OK
                },
            ),
        )
        .with_state(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, received)
}

async fn setup_hub() -> (
    PathBuf,
    SocketAddr,
    Store,
    Owner,
    Arc<Mutex<Vec<Value>>>,
    watch::Sender<bool>,
) {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let dir = std::env::temp_dir().join(format!("gesang-memory-hub-{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open_sqlite(&dir.join("platform.sqlite"), PayloadKey::new([0x5a; 32]))
        .await
        .unwrap();

    let owner_a = store
        .bind_owner(&VerifiedIdentity {
            issuer: "https://issuer.test".to_owned(),
            subject: "owner-a".to_owned(),
        })
        .await
        .unwrap();
    let owner_b = store
        .bind_owner(&VerifiedIdentity {
            issuer: "https://issuer.test".to_owned(),
            subject: "owner-b".to_owned(),
        })
        .await
        .unwrap();

    let (push_addr, received_pushes) = setup_push_receiver().await;
    let invite = store
        .issue_invite(&owner_a, vec!["offline_access".into()], DEFAULT_INVITE_TTL)
        .await
        .unwrap();
    let verifier = "v".repeat(48);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let (code, _) = store
        .authorize_with_invite(&gesang_core::AuthorizePkceRequest {
            invite_code: invite.code.to_string(),
            client_id: "gesang-android".into(),
            redirect_uri: "dev.gesang.app:/oauth/callback".into(),
            code_challenge: challenge,
            code_challenge_method: "S256".into(),
            requested_scopes: vec![],
            device_name: "pixel-a".into(),
            ttl: DEFAULT_AUTH_CODE_TTL,
        })
        .await
        .unwrap();
    let issued = store
        .exchange_auth_code(&gesang_core::ExchangeAuthCodeRequest {
            code: code.to_string(),
            client_id: "gesang-android".into(),
            redirect_uri: "dev.gesang.app:/oauth/callback".into(),
            code_verifier: verifier,
            access_ttl: DEFAULT_ACCESS_TOKEN_TTL,
            refresh_ttl: DEFAULT_REFRESH_TOKEN_TTL,
        })
        .await
        .unwrap();
    store
        .register_device_push(
            &owner_a,
            issued.device_id,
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
    let push_sender =
        UnifiedPushSender::new(reqwest::Client::new(), None, push_policy.clone()).unwrap();
    let push_dispatcher = PushDispatcher::new(store.clone(), vec![Arc::new(push_sender)]);

    let mut tokens = BTreeMap::new();
    tokens.insert("owner-a-token".to_owned(), owner_a.clone());
    tokens.insert("owner-b-token".to_owned(), owner_b);
    let auth: Arc<dyn CallerAuthenticator> = Arc::new(StaticMultiOwnerAuth { tokens });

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
            store.clone(),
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
        .push_dispatcher(push_dispatcher)
        .shutdown(shutdown_rx)
        .build()
        .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = host.router();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (dir, addr, store, owner_a, received_pushes, shutdown_tx)
}

#[tokio::test]
async fn memory_hub_lifecycle_fts5_supersede_revoke_and_isolation() {
    let (_dir, hub_addr, _store, _owner_a, received_pushes, _shutdown_tx) = setup_hub().await;
    let base = format!("http://{hub_addr}");
    let http = reqwest::Client::new();

    // Enroll a node for Owner A.
    let invite_resp: NodeEnrollmentResponse = http
        .post(format!("{base}/v1/nodes/enrollments"))
        .bearer_auth("owner-a-token")
        .json(&json!({ "name": "linux-dev", "tags": ["linux"] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let enrolled: EnrollNodeResponse = http
        .post(format!("{base}/v1/nodes/enroll"))
        .json(&json!({
            "enrollmentToken": invite_resp.enrollment_token,
            "name": "linux-dev",
            "os": NodeOs::Linux,
            "tags": ["linux"]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let node_token = enrolled.node_token;

    // 1. Node proposes a memory -> candidate (NOT in snapshot/search), ApprovalFreeze created + opaque push sent.
    let prop_resp = http
        .post(format!("{base}/v1/memory/propose"))
        .bearer_auth(&node_token)
        .json(&json!({
            "category": "rule",
            "scope": "infra",
            "title": "Use pd-balanced in us-west1",
            "body": "Always select pd-balanced persistent disks in us-west1 for C++ build workers."
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(prop_resp.status(), StatusCode::CREATED);
    let proposed: ProposeMemoryResponse = prop_resp.json().await.unwrap();
    assert_eq!(proposed.memory.status, MemoryStatus::Candidate);
    assert_eq!(proposed.memory.source_node_id, Some(enrolled.node_id));
    assert_eq!(proposed.decision.kind, DecisionKind::ApprovalFreeze);
    assert_eq!(proposed.decision.status, DecisionStatus::Pending);

    // Wait briefly for async push delivery and verify opaque locator contains no body prose.
    tokio::time::sleep(Duration::from_millis(200)).await;
    {
        let pushes = received_pushes.lock().unwrap();
        assert_eq!(pushes.len(), 1);
        let payload_str = pushes[0].to_string();
        assert!(payload_str.contains("decision_required"));
        assert!(payload_str.contains(&proposed.decision.decision_id.to_string()));
        assert!(!payload_str.contains("pd-balanced"));
        assert!(!payload_str.contains("C++"));
    }

    // Candidate memory must NOT appear in snapshot or FTS5 search yet.
    let snap_before: MemorySnapshotResponse = http
        .get(format!("{base}/v1/memory/snapshot?maxTokens=3000"))
        .bearer_auth(&node_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(snap_before.memories.is_empty());
    assert_eq!(snap_before.revision, 0);

    let search_before: Vec<MemorySearchHit> = http
        .get(format!("{base}/v1/memory/search"))
        .bearer_auth(&node_token)
        .query(&[("q", "pd-balanced")])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(search_before.is_empty());

    // 2. Node token MUST be rejected on owner-only resolve, list, and revoke endpoints.
    let node_resolve = http
        .post(format!(
            "{base}/v1/decisions/{}/resolve",
            proposed.decision.decision_id
        ))
        .bearer_auth(&node_token)
        .json(&json!({ "requestId": Uuid::new_v4(), "optionId": "approve", "approved": true }))
        .send()
        .await
        .unwrap();
    assert!(matches!(
        node_resolve.status(),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
    ));

    let node_list = http
        .get(format!("{base}/v1/memory"))
        .bearer_auth(&node_token)
        .send()
        .await
        .unwrap();
    assert!(matches!(
        node_list.status(),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
    ));

    let node_revoke = http
        .post(format!(
            "{base}/v1/memory/{}/revoke",
            proposed.memory.memory_id
        ))
        .bearer_auth(&node_token)
        .send()
        .await
        .unwrap();
    assert!(matches!(
        node_revoke.status(),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
    ));

    // 3. Owner approves ApprovalFreeze -> memory becomes approved.
    let approve_resp = http
        .post(format!(
            "{base}/v1/decisions/{}/resolve",
            proposed.decision.decision_id
        ))
        .bearer_auth("owner-a-token")
        .json(&json!({ "requestId": Uuid::new_v4(), "optionId": "approve", "approved": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(approve_resp.status(), StatusCode::OK);
    let settled_card: DecisionCardView = approve_resp.json().await.unwrap();
    assert_eq!(settled_card.status, DecisionStatus::Resolved);

    // Search matches hyphenated and punctuation queries (pd-balanced, us-west1, C++).
    for query_text in ["pd-balanced", "us-west1", "C++"] {
        let hits: Vec<MemorySearchHit> = http
            .get(format!("{base}/v1/memory/search"))
            .bearer_auth(&node_token)
            .query(&[("q", query_text)])
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(hits.len(), 1, "expected 1 hit for query {query_text}");
        assert_eq!(hits[0].memory.memory_id, proposed.memory.memory_id);
        assert_eq!(hits[0].memory.category, MemoryCategory::Rule);
    }

    // 4. Owner-originated proposal (no source_node_id, nullable node_id FK) that supersedes memory 1.
    let body_two = "x".repeat(420);
    let prop_two_resp = http
        .post(format!("{base}/v1/memory/propose"))
        .bearer_auth("owner-a-token")
        .json(&json!({
            "category": "decision",
            "title": "Keep deterministic append-only prefix",
            "body": body_two,
            "supersedesMemoryId": proposed.memory.memory_id
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(prop_two_resp.status(), StatusCode::CREATED);
    let prop_two: ProposeMemoryResponse = prop_two_resp.json().await.unwrap();
    assert_eq!(prop_two.memory.source_node_id, None);
    assert_eq!(prop_two.decision.node_id, Uuid::nil());
    assert_eq!(prop_two.decision.node_name, "Memory Hub");

    // Add a third independent memory so we can verify append-only prefix order + truncation.
    let prop_three_resp = http
        .post(format!("{base}/v1/memory/propose"))
        .bearer_auth("owner-a-token")
        .json(&json!({
            "category": "preference",
            "title": "Short concise replies",
            "body": "Prefer crisp English technical documentation."
        }))
        .send()
        .await
        .unwrap();
    let prop_three: ProposeMemoryResponse = prop_three_resp.json().await.unwrap();

    // Approve memory 2 (supersedes memory 1) and memory 3.
    let r2 = http
        .post(format!(
            "{base}/v1/decisions/{}/resolve",
            prop_two.decision.decision_id
        ))
        .bearer_auth("owner-a-token")
        .json(&json!({ "requestId": Uuid::new_v4(), "optionId": "approve" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::OK);

    let r3 = http
        .post(format!(
            "{base}/v1/decisions/{}/resolve",
            prop_three.decision.decision_id
        ))
        .bearer_auth("owner-a-token")
        .json(&json!({ "requestId": Uuid::new_v4(), "optionId": "approve" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r3.status(), StatusCode::OK);

    let all_a: Vec<MemoryRecord> = http
        .get(format!("{base}/v1/memory"))
        .bearer_auth("owner-a-token")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mem1 = all_a
        .iter()
        .find(|m| m.memory_id == proposed.memory.memory_id)
        .unwrap();
    assert_eq!(mem1.status, MemoryStatus::Superseded);

    // Deterministic order check across two approved memories (memory 2 then memory 3).
    let snap_full: MemorySnapshotResponse = http
        .get(format!("{base}/v1/memory/snapshot?maxTokens=3000"))
        .bearer_auth(&node_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap_full.memories.len(), 2);
    assert!(!snap_full.truncated);
    assert_eq!(snap_full.memories[0].memory_id, prop_two.memory.memory_id);
    assert_eq!(snap_full.memories[1].memory_id, prop_three.memory.memory_id);
    let pos2 = snap_full
        .rendered_prefix
        .find("Keep deterministic append-only prefix")
        .unwrap();
    let pos3 = snap_full
        .rendered_prefix
        .find("Short concise replies")
        .unwrap();
    assert!(pos2 < pos3);

    // Tight maxTokens truncates deterministically after the first memory.
    let snap_tight: MemorySnapshotResponse = http
        .get(format!("{base}/v1/memory/snapshot?maxTokens=180"))
        .bearer_auth(&node_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap_tight.memories.len(), 1);
    assert!(snap_tight.truncated);
    assert_eq!(snap_tight.memories[0].memory_id, prop_two.memory.memory_id);

    // 5. Owner isolation: Owner B sees empty snapshot, empty search, and 404 on Owner A revoke.
    let snap_b: MemorySnapshotResponse = http
        .get(format!("{base}/v1/memory/snapshot?maxTokens=3000"))
        .bearer_auth("owner-b-token")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(snap_b.memories.is_empty());
    let search_b: Vec<MemorySearchHit> = http
        .get(format!("{base}/v1/memory/search"))
        .bearer_auth("owner-b-token")
        .query(&[("q", "deterministic")])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(search_b.is_empty());
    let revoke_b = http
        .post(format!(
            "{base}/v1/memory/{}/revoke",
            prop_three.memory.memory_id
        ))
        .bearer_auth("owner-b-token")
        .send()
        .await
        .unwrap();
    assert_eq!(revoke_b.status(), StatusCode::NOT_FOUND);

    // 6. Owner A revokes memory 3 -> immediately gone from snapshot and search.
    let revoke_a = http
        .post(format!(
            "{base}/v1/memory/{}/revoke",
            prop_three.memory.memory_id
        ))
        .bearer_auth("owner-a-token")
        .send()
        .await
        .unwrap();
    assert_eq!(revoke_a.status(), StatusCode::OK);
    let snap_after_revoke: MemorySnapshotResponse = http
        .get(format!("{base}/v1/memory/snapshot?maxTokens=3000"))
        .bearer_auth(&node_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap_after_revoke.memories.len(), 1);
    let search_revoked: Vec<MemorySearchHit> = http
        .get(format!("{base}/v1/memory/search"))
        .bearer_auth(&node_token)
        .query(&[("q", "concise")])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(search_revoked.is_empty());
}

#[tokio::test]
async fn memory_compact_snapshot_batch_get_and_bitemporal_validity() {
    let (_dir, hub_addr, _store, _owner_a, _pushes, _shutdown_tx) = setup_hub().await;
    let base = format!("http://{hub_addr}");
    let http = reqwest::Client::new();

    // Approve 6 memories (rules + preferences + long bodies) to test compact budget + elision banner.
    let mut approved_ids = Vec::new();
    for i in 0..6 {
        let category = if i < 2 { "rule" } else { "preference" };
        let body = format!("Entry {i} details: {}", "alpha beta gamma ".repeat(12));
        let prop: ProposeMemoryResponse = http
            .post(format!("{base}/v1/memory/propose"))
            .bearer_auth("owner-a-token")
            .json(&json!({
                "category": category,
                "scope": "global",
                "title": format!("Compact Item {i}"),
                "body": body,
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(prop.memory.valid_at.is_none());
        http.post(format!(
            "{base}/v1/decisions/{}/resolve",
            prop.decision.decision_id
        ))
        .bearer_auth("owner-a-token")
        .json(&json!({ "requestId": Uuid::new_v4(), "optionId": "approve", "approved": true }))
        .send()
        .await
        .unwrap();
        approved_ids.push(prop.memory.memory_id);
    }

    // Compact snapshot with tight char budget (700) must include rules first and append elision banner.
    let compact: MemorySnapshotResponse = http
        .get(format!(
            "{base}/v1/memory/snapshot?mode=compact&maxChars=700"
        ))
        .bearer_auth("owner-a-token")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(compact.rendered_chars <= 700);
    assert!(compact.truncated);
    assert!(compact.omitted_count >= 1);
    assert!(
        compact
            .rendered_prefix
            .contains("more approved memories not shown")
    );
    assert!(
        compact
            .rendered_prefix
            .contains(&approved_ids[0].to_string())
    );
    assert_eq!(compact.memories[0].category, MemoryCategory::Rule);

    // Batch get retrieves full bodies + bi-temporal valid_at populated.
    let batch: Vec<MemoryRecord> = http
        .post(format!("{base}/v1/memory/batch"))
        .bearer_auth("owner-a-token")
        .json(&json!({ "ids": [approved_ids[0], approved_ids[1]] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(batch.len(), 2);
    assert!(batch[0].valid_at.is_some());
    assert!(batch[0].invalid_at.is_none());

    // Revoking sets invalid_at.
    let revoked: MemoryRecord = http
        .post(format!("{base}/v1/memory/{}/revoke", approved_ids[0]))
        .bearer_auth("owner-a-token")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(revoked.invalid_at.is_some());
}

#[tokio::test]
async fn rsi_distillation_idempotency_dedup_supersede_and_weekly_cap() {
    let (_dir, hub_addr, store, owner_a, _pushes, _shutdown_tx) = setup_hub().await;
    let base = format!("http://{hub_addr}");
    let http = reqwest::Client::new();

    // Enroll a node so we can record settled tool_permission decisions.
    let inv: NodeEnrollmentResponse = http
        .post(format!("{base}/v1/nodes/enrollments"))
        .bearer_auth("owner-a-token")
        .json(&json!({ "name": "rsi-node", "tags": ["linux"] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let enrolled: EnrollNodeResponse = http
        .post(format!("{base}/v1/nodes/enroll"))
        .json(&json!({
            "enrollmentToken": inv.enrollment_token,
            "name": "rsi-node",
            "os": NodeOs::Linux,
            "tags": ["linux"]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    // Record 2 repeated denials for `rm -rf` command pattern.
    for i in 0..2 {
        let opened = store
            .open_decision(
                &owner_a,
                enrolled.node_id,
                &DecisionOpenPayload {
                    external_ref: format!("deny-{i}"),
                    session_id: "sess-rsi".to_owned(),
                    kind: DecisionKind::ToolPermission,
                    title: "Run destructive delete".to_owned(),
                    summary: "rm -rf build".to_owned(),
                    detail: json!({ "command": "rm -rf build" }),
                    options: vec![],
                    recommended_option_id: None,
                    allow_free_text: true,
                    expires_at: None,
                },
            )
            .await
            .unwrap();
        let card = match opened {
            gesang_core::OpenDecisionOutcome::Created(c)
            | gesang_core::OpenDecisionOutcome::Existing(c) => c,
        };
        store
            .settle_decision(
                &owner_a,
                gesang_core::SettleDecisionRequest {
                    node_id: None,
                    decision_id: Some(card.decision_id),
                    external_ref: None,
                    status: DecisionStatus::Resolved,
                    resolution: &DecisionSettlement {
                        winner: "owner".to_owned(),
                        option_id: Some("deny".to_owned()),
                        free_text: Some("Never run destructive rm commands".to_owned()),
                        approved: Some(false),
                        reason: None,
                    },
                    from_node: false,
                },
            )
            .await
            .unwrap();
    }

    // Node token must be forbidden from calling /v1/memory/distill.
    let node_distill = http
        .post(format!("{base}/v1/memory/distill"))
        .bearer_auth(&enrolled.node_token)
        .send()
        .await
        .unwrap();
    assert!(matches!(
        node_distill.status(),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
    ));

    // First distill run proposes 1 candidate rule and advances watermark.
    let run1: DistillMemoriesResponse = http
        .post(format!("{base}/v1/memory/distill"))
        .bearer_auth("owner-a-token")
        .json(&json!({ "maxCandidates": 5 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(run1.decisions_scanned, 2);
    assert_eq!(run1.candidates_proposed, 1);
    assert_eq!(run1.weekly_remaining, 9);
    assert_eq!(run1.proposed[0].memory.category, MemoryCategory::Rule);

    // Second distill run with no new decisions is strictly idempotent.
    let run2: DistillMemoriesResponse = http
        .post(format!("{base}/v1/memory/distill"))
        .bearer_auth("owner-a-token")
        .json(&json!({ "maxCandidates": 5 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(run2.decisions_scanned, 0);
    assert_eq!(run2.candidates_proposed, 0);
    assert_eq!(run2.weekly_remaining, 9);
}
