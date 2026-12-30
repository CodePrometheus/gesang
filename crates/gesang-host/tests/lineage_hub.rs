//! End-to-end integration tests for lineage document DAGs and hard drift control.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{
    collections::{BTreeMap, BTreeSet},
    net::SocketAddr,
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use async_trait::async_trait;
use axum::http::StatusCode;
use gesang_api::{
    DecisionKind, DecisionStatus, LineageDocKind, LineageDocRecord, LineageDocStatus,
    LineageDriftReport, ProposeLineageFreezeResponse,
};
use gesang_core::{
    Activity, Admission, Error as CoreError, FencingCapability, InstanceIntent,
    InstanceObservation, InstancePlan, InstanceProvider, InstancePurpose, IsolationLevel, Kernel,
    Owner, PayloadKey, PreparationProgress, PreviousWriter, RequiredCapabilities, Runtime,
    RuntimeCapabilities, RuntimeClaim, RuntimePolicy, Store, VerifiedIdentity,
};
use gesang_host::{
    AuthError, AuthenticatedCaller, CallerAuthenticator, EngineAdapter, EngineConnectionPolicy,
    EngineConnector, EngineEndpoint, GesangHost,
};
use jiff::{SignedDuration, Timestamp};
use serde_json::json;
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

async fn setup_hub() -> (PathBuf, SocketAddr, watch::Sender<bool>) {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let dir = std::env::temp_dir().join(format!("gesang-lineage-hub-{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open_sqlite(&dir.join("platform.sqlite"), PayloadKey::new([0x3c; 32]))
        .await
        .unwrap();

    let owner_a = store
        .bind_owner(&VerifiedIdentity {
            issuer: "https://issuer.test".to_owned(),
            subject: "lineage-owner-a".to_owned(),
        })
        .await
        .unwrap();
    let mut tokens = BTreeMap::new();
    tokens.insert("owner-a-token".to_owned(), owner_a);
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
        .shutdown(shutdown_rx)
        .build()
        .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = host.router();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (dir, addr, shutdown_tx)
}

#[tokio::test]
async fn lineage_dag_freeze_drift_sync_cas_and_cycle_rejection() {
    let (_dir, addr, _shutdown_tx) = setup_hub().await;
    let base = format!("http://{addr}");
    let http = reqwest::Client::new();

    // 1. Create root Idea (draft).
    let idea_resp = http
        .post(format!("{base}/v1/lineage"))
        .bearer_auth("owner-a-token")
        .json(&json!({
            "slug": "hub-v2-idea",
            "kind": "idea",
            "title": "Multi-Host Control Hub",
            "bodyMarkdown": "# Idea\nControl multiple hosts from one mobile app."
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(idea_resp.status(), StatusCode::CREATED);
    let idea: LineageDocRecord = idea_resp.json().await.unwrap();
    assert_eq!(idea.status, LineageDocStatus::Draft);
    assert_eq!(idea.revision, 1);
    assert_eq!(idea.content_sha256.len(), 64);

    // 2. Creating Spec under UNFROZEN Idea must return 409 Conflict.
    let unfrozen_child = http
        .post(format!("{base}/v1/lineage"))
        .bearer_auth("owner-a-token")
        .json(&json!({
            "slug": "hub-v2-spec",
            "kind": "spec",
            "title": "Control Plane Spec",
            "bodyMarkdown": "# Spec\nExact contracts.",
            "parentDocId": idea.doc_id
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(unfrozen_child.status(), StatusCode::CONFLICT);

    // 3. Propose freeze on Idea and approve as owner.
    let prop_idea: ProposeLineageFreezeResponse = http
        .post(format!("{base}/v1/lineage/{}/propose-freeze", idea.doc_id))
        .bearer_auth("owner-a-token")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(prop_idea.decision.kind, DecisionKind::ApprovalFreeze);
    assert_eq!(prop_idea.decision.status, DecisionStatus::Pending);

    let approve_idea = http
        .post(format!(
            "{base}/v1/decisions/{}/resolve",
            prop_idea.decision.decision_id
        ))
        .bearer_auth("owner-a-token")
        .json(&json!({ "requestId": Uuid::new_v4(), "optionId": "approve", "approved": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(approve_idea.status(), StatusCode::OK);

    let idea_frozen: LineageDocRecord = http
        .get(format!("{base}/v1/lineage/{}", idea.doc_id))
        .bearer_auth("owner-a-token")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(idea_frozen.status, LineageDocStatus::Frozen);
    assert!(idea_frozen.frozen_at.is_some());

    // 4. Create Spec under frozen Idea, freeze Spec, then create Plan under frozen Spec.
    let spec: LineageDocRecord = http
        .post(format!("{base}/v1/lineage"))
        .bearer_auth("owner-a-token")
        .json(&json!({
            "slug": "hub-v2-spec",
            "kind": "spec",
            "title": "Control Plane Spec",
            "bodyMarkdown": "# Spec\nExact contracts.",
            "parentDocId": idea.doc_id
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(spec.parent_pinned_revision, Some(1));
    assert!(!spec.drifted);

    let prop_spec: ProposeLineageFreezeResponse = http
        .post(format!("{base}/v1/lineage/{}/propose-freeze", spec.doc_id))
        .bearer_auth("owner-a-token")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    http.post(format!(
        "{base}/v1/decisions/{}/resolve",
        prop_spec.decision.decision_id
    ))
    .bearer_auth("owner-a-token")
    .json(&json!({ "requestId": Uuid::new_v4(), "optionId": "approve", "approved": true }))
    .send()
    .await
    .unwrap();

    let plan: LineageDocRecord = http
        .post(format!("{base}/v1/lineage"))
        .bearer_auth("owner-a-token")
        .json(&json!({
            "slug": "hub-v2-plan",
            "kind": "plan",
            "title": "Rollout Plan",
            "bodyMarkdown": "# Plan\nWave rollout.",
            "parentDocId": spec.doc_id
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(plan.kind, LineageDocKind::Plan);
    assert!(!plan.drifted);

    // 5. Reject cycle (Spec cannot attach under its own child Plan).
    let cycle_attempt = http
        .post(format!("{base}/v1/lineage"))
        .bearer_auth("owner-a-token")
        .json(&json!({
            "slug": "hub-v2-spec",
            "kind": "spec",
            "title": "Control Plane Spec",
            "bodyMarkdown": "# Spec\nCycle attempt.",
            "parentDocId": plan.doc_id,
            "expectedRevision": 1
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(cycle_attempt.status(), StatusCode::BAD_REQUEST);

    // 6. Reject stale CAS update on Idea.
    let stale_cas = http
        .post(format!("{base}/v1/lineage"))
        .bearer_auth("owner-a-token")
        .json(&json!({
            "slug": "hub-v2-idea",
            "kind": "idea",
            "title": "Updated Idea",
            "bodyMarkdown": "# Idea v2\nExpanded scope.",
            "expectedRevision": 99
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(stale_cas.status(), StatusCode::CONFLICT);

    // 7. Edit frozen Idea with valid CAS -> resets Idea to draft r2 and drifts downstream Spec & Plan.
    let idea_v2: LineageDocRecord = http
        .post(format!("{base}/v1/lineage"))
        .bearer_auth("owner-a-token")
        .json(&json!({
            "slug": "hub-v2-idea",
            "kind": "idea",
            "title": "Multi-Host Control Hub v2",
            "bodyMarkdown": "# Idea v2\nExpanded scope.",
            "expectedRevision": 1
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(idea_v2.status, LineageDocStatus::Draft);
    assert_eq!(idea_v2.revision, 2);

    let spec_drift: LineageDriftReport = http
        .get(format!("{base}/v1/lineage/{}/drift", spec.doc_id))
        .bearer_auth("owner-a-token")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(spec_drift.drifted);
    assert!(!spec_drift.reasons.is_empty());

    let plan_drift: LineageDriftReport = http
        .get(format!("{base}/v1/lineage/{}/drift", plan.doc_id))
        .bearer_auth("owner-a-token")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(plan_drift.drifted);

    // Tree endpoint returns topological order [idea, spec, plan] with drift flags set.
    let tree: Vec<LineageDocRecord> = http
        .get(format!("{base}/v1/lineage"))
        .bearer_auth("owner-a-token")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(tree.len(), 3);
    assert_eq!(tree[0].slug, "hub-v2-idea");
    assert_eq!(tree[1].slug, "hub-v2-spec");
    assert!(tree[1].drifted);
    assert_eq!(tree[2].slug, "hub-v2-plan");
    assert!(tree[2].drifted);

    // 8. propose-freeze on drifted Spec MUST return 409 Conflict.
    let blocked_freeze = http
        .post(format!("{base}/v1/lineage/{}/propose-freeze", spec.doc_id))
        .bearer_auth("owner-a-token")
        .send()
        .await
        .unwrap();
    assert_eq!(blocked_freeze.status(), StatusCode::CONFLICT);

    // 9. Re-freeze Idea v2 -> sync-parent on Spec -> propose-freeze succeeds -> approve freezes Spec!
    let prop_idea_v2: ProposeLineageFreezeResponse = http
        .post(format!("{base}/v1/lineage/{}/propose-freeze", idea.doc_id))
        .bearer_auth("owner-a-token")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    http.post(format!(
        "{base}/v1/decisions/{}/resolve",
        prop_idea_v2.decision.decision_id
    ))
    .bearer_auth("owner-a-token")
    .json(&json!({ "requestId": Uuid::new_v4(), "optionId": "approve", "approved": true }))
    .send()
    .await
    .unwrap();

    let synced_spec: LineageDocRecord = http
        .post(format!("{base}/v1/lineage/{}/sync-parent", spec.doc_id))
        .bearer_auth("owner-a-token")
        .json(&json!({ "expectedRevision": 1 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(synced_spec.parent_pinned_revision, Some(2));
    assert_eq!(synced_spec.revision, 2);
    assert!(!synced_spec.drifted);

    let prop_spec_v2: ProposeLineageFreezeResponse = http
        .post(format!("{base}/v1/lineage/{}/propose-freeze", spec.doc_id))
        .bearer_auth("owner-a-token")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let approve_spec_v2 = http
        .post(format!(
            "{base}/v1/decisions/{}/resolve",
            prop_spec_v2.decision.decision_id
        ))
        .bearer_auth("owner-a-token")
        .json(&json!({ "requestId": Uuid::new_v4(), "optionId": "approve", "approved": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(approve_spec_v2.status(), StatusCode::OK);

    let final_spec: LineageDocRecord = http
        .get(format!("{base}/v1/lineage/{}", spec.doc_id))
        .bearer_auth("owner-a-token")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(final_spec.status, LineageDocStatus::Frozen);
    assert!(!final_spec.drifted);
}

#[tokio::test]
async fn atomic_approval_freeze_rollback_duplicate_guard_and_stale_cleanup() {
    let (_dir, addr, _shutdown_tx) = setup_hub().await;
    let base = format!("http://{addr}");
    let http = reqwest::Client::new();

    // 1. Create and freeze root Idea r1.
    let idea: LineageDocRecord = http
        .post(format!("{base}/v1/lineage"))
        .bearer_auth("owner-a-token")
        .json(&json!({
            "slug": "atomic-idea",
            "kind": "idea",
            "title": "Atomic Idea",
            "bodyMarkdown": "# Idea v1"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let prop_idea: ProposeLineageFreezeResponse = http
        .post(format!("{base}/v1/lineage/{}/propose-freeze", idea.doc_id))
        .bearer_auth("owner-a-token")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    // Duplicate propose-freeze while pending MUST return 409 Conflict.
    let dup_freeze = http
        .post(format!("{base}/v1/lineage/{}/propose-freeze", idea.doc_id))
        .bearer_auth("owner-a-token")
        .send()
        .await
        .unwrap();
    assert_eq!(dup_freeze.status(), StatusCode::CONFLICT);

    // Editing a doc with a pending freeze card supersedes the old decision cleanly.
    let idea_v2: LineageDocRecord = http
        .post(format!("{base}/v1/lineage"))
        .bearer_auth("owner-a-token")
        .json(&json!({
            "slug": "atomic-idea",
            "kind": "idea",
            "title": "Atomic Idea v2",
            "bodyMarkdown": "# Idea v2",
            "expectedRevision": 1
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(idea_v2.revision, 2);

    let decisions_after_edit: Vec<gesang_api::DecisionCardView> = http
        .get(format!("{base}/v1/decisions"))
        .bearer_auth("owner-a-token")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let old_card = decisions_after_edit
        .iter()
        .find(|d| d.decision_id == prop_idea.decision.decision_id)
        .unwrap();
    assert_eq!(old_card.status, DecisionStatus::Superseded);

    // Freeze Idea v2 cleanly.
    let prop_idea_v2: ProposeLineageFreezeResponse = http
        .post(format!("{base}/v1/lineage/{}/propose-freeze", idea.doc_id))
        .bearer_auth("owner-a-token")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    http.post(format!(
        "{base}/v1/decisions/{}/resolve",
        prop_idea_v2.decision.decision_id
    ))
    .bearer_auth("owner-a-token")
    .json(&json!({ "requestId": Uuid::new_v4(), "optionId": "approve", "approved": true }))
    .send()
    .await
    .unwrap();

    // 2. Create draft Spec under frozen Idea v2 and propose freeze.
    let spec: LineageDocRecord = http
        .post(format!("{base}/v1/lineage"))
        .bearer_auth("owner-a-token")
        .json(&json!({
            "slug": "atomic-spec",
            "kind": "spec",
            "title": "Atomic Spec",
            "bodyMarkdown": "# Spec v1",
            "parentDocId": idea.doc_id
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let prop_spec: ProposeLineageFreezeResponse = http
        .post(format!("{base}/v1/lineage/{}/propose-freeze", spec.doc_id))
        .bearer_auth("owner-a-token")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    // Edit upstream Idea v2 -> Idea v3 (making Spec drifted while its freeze decision is pending).
    http.post(format!("{base}/v1/lineage"))
        .bearer_auth("owner-a-token")
        .json(&json!({
            "slug": "atomic-idea",
            "kind": "idea",
            "title": "Atomic Idea v3",
            "bodyMarkdown": "# Idea v3",
            "expectedRevision": 2
        }))
        .send()
        .await
        .unwrap();

    // Approving the stale Spec freeze MUST return 409 Conflict AND roll back so the decision stays pending!
    let approve_drifted = http
        .post(format!(
            "{base}/v1/decisions/{}/resolve",
            prop_spec.decision.decision_id
        ))
        .bearer_auth("owner-a-token")
        .json(&json!({ "requestId": Uuid::new_v4(), "optionId": "approve", "approved": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(approve_drifted.status(), StatusCode::CONFLICT);

    let pending_after_conflict: Vec<gesang_api::DecisionCardView> = http
        .get(format!("{base}/v1/decisions?status=pending"))
        .bearer_auth("owner-a-token")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        pending_after_conflict
            .iter()
            .any(|d| d.decision_id == prop_spec.decision.decision_id)
    );

    // Rejecting the pending Spec freeze succeeds cleanly.
    let reject_drifted = http
        .post(format!(
            "{base}/v1/decisions/{}/resolve",
            prop_spec.decision.decision_id
        ))
        .bearer_auth("owner-a-token")
        .json(&json!({ "requestId": Uuid::new_v4(), "optionId": "reject", "approved": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(reject_drifted.status(), StatusCode::OK);
}

#[tokio::test]
async fn gesang_client_memory_and_lineage_methods_end_to_end() {
    let (_dir, addr, _shutdown_tx) = setup_hub().await;
    let base = format!("http://{addr}");
    let http = reqwest::Client::new();

    // Seed an approved memory and a lineage doc through HTTP.
    let prop: gesang_api::ProposeMemoryResponse = http
        .post(format!("{base}/v1/memory/propose"))
        .bearer_auth("owner-a-token")
        .json(&json!({
            "category": "rule",
            "scope": "mobile",
            "title": "Zero local storage",
            "body": "Keep business state strictly on the Hub server."
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    http.post(format!(
        "{base}/v1/decisions/{}/resolve",
        prop.decision.decision_id
    ))
    .bearer_auth("owner-a-token")
    .json(&json!({ "requestId": Uuid::new_v4(), "optionId": "approve", "approved": true }))
    .send()
    .await
    .unwrap();

    let created_doc: LineageDocRecord = http
        .post(format!("{base}/v1/lineage"))
        .bearer_auth("owner-a-token")
        .json(&json!({
            "slug": "client-root-idea",
            "kind": "idea",
            "title": "Client Root Idea",
            "bodyMarkdown": "# Idea\nFetched through UniFFI client."
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let client = gesang_client::Client::new(base, Some("owner-a-token".to_owned()), true).unwrap();

    let memories = client
        .list_memories(
            Some(gesang_client::MemoryStatusView::Approved),
            Some(gesang_client::MemoryCategoryView::Rule),
        )
        .await
        .unwrap();
    assert_eq!(memories.len(), 1);
    assert_eq!(memories[0].memory_id, prop.memory.memory_id.to_string());
    assert!(memories[0].valid_at_ms.is_some());

    let hits = client
        .search_memories("storage".to_owned(), Some(10))
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].memory.memory_id, prop.memory.memory_id.to_string());

    let distilled = client.trigger_memory_distill(Some(5)).await.unwrap();
    assert_eq!(distilled.decisions_scanned, 0);
    assert_eq!(distilled.candidates_proposed, 0);

    let docs = client.list_lineage_docs().await.unwrap();
    assert_eq!(docs.len(), 1);
    assert_eq!(docs[0].doc_id, created_doc.doc_id.to_string());

    let single_doc = client
        .get_lineage_doc(created_doc.doc_id.to_string())
        .await
        .unwrap();
    assert_eq!(single_doc.slug, "client-root-idea");

    let revoked = client
        .revoke_memory(prop.memory.memory_id.to_string(), None)
        .await
        .unwrap();
    assert_eq!(revoked.status, gesang_client::MemoryStatusView::Revoked);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn node_token_cannot_overwrite_frozen_doc_or_supersede_pending_freeze_and_resolve_is_fail_closed()
 {
    let (_dir, addr, _shutdown_tx) = setup_hub().await;
    let base = format!("http://{addr}");
    let http = reqwest::Client::new();

    // Create and enroll a node to obtain a real node bearer token.
    let enrollment: serde_json::Value = http
        .post(format!("{base}/v1/nodes/enrollments"))
        .bearer_auth("owner-a-token")
        .json(&json!({ "name": "sec-test-node", "tags": ["test"] }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let enrolled: serde_json::Value = http
        .post(format!("{base}/v1/nodes/enroll"))
        .json(&json!({
            "enrollmentToken": enrollment["enrollmentToken"],
            "name": "sec-test-node",
            "os": "linux",
            "version": "0.1.0",
            "tags": ["test"],
            "capabilities": ["claude"]
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let node_token = enrolled["nodeToken"].as_str().unwrap().to_owned();

    // Node can create a new draft document.
    let doc: LineageDocRecord = http
        .post(format!("{base}/v1/lineage"))
        .bearer_auth(&node_token)
        .json(&json!({
            "slug": "sec-lineage-idea",
            "kind": "idea",
            "title": "Security Idea",
            "bodyMarkdown": "# Idea r1"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();

    // Node proposes freeze -> opens pending approval_freeze decision.
    let prop: ProposeLineageFreezeResponse = http
        .post(format!("{base}/v1/lineage/{}/propose-freeze", doc.doc_id))
        .bearer_auth(&node_token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();

    // SEC-01: Node CANNOT overwrite a doc that has a pending freeze decision.
    let node_supersede = http
        .post(format!("{base}/v1/lineage"))
        .bearer_auth(&node_token)
        .json(&json!({
            "slug": "sec-lineage-idea",
            "kind": "idea",
            "title": "Tampered",
            "bodyMarkdown": "# Tampered",
            "expectedRevision": 1
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(node_supersede.status(), StatusCode::FORBIDDEN);

    // SEC-08: Resolving approval_freeze without approved or optionId returns 400 and stays pending.
    let bad_resolve = http
        .post(format!(
            "{base}/v1/decisions/{}/resolve",
            prop.decision.decision_id
        ))
        .bearer_auth("owner-a-token")
        .json(&json!({ "requestId": Uuid::new_v4() }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_resolve.status(), StatusCode::BAD_REQUEST);

    // Owner approves properly -> doc is now frozen.
    let ok_resolve = http
        .post(format!(
            "{base}/v1/decisions/{}/resolve",
            prop.decision.decision_id
        ))
        .bearer_auth("owner-a-token")
        .json(&json!({
            "requestId": Uuid::new_v4(),
            "optionId": "approve",
            "approved": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_resolve.status(), StatusCode::OK);

    // SEC-01: Node CANNOT overwrite/unfreeze an already-frozen doc.
    let node_unfreeze = http
        .post(format!("{base}/v1/lineage"))
        .bearer_auth(&node_token)
        .json(&json!({
            "slug": "sec-lineage-idea",
            "kind": "idea",
            "title": "Unfrozen By Node",
            "bodyMarkdown": "# Tampered",
            "expectedRevision": 1
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(node_unfreeze.status(), StatusCode::FORBIDDEN);

    // Owner CAN edit the frozen doc (resets to draft r2).
    let owner_edit = http
        .post(format!("{base}/v1/lineage"))
        .bearer_auth("owner-a-token")
        .json(&json!({
            "slug": "sec-lineage-idea",
            "kind": "idea",
            "title": "Updated By Owner",
            "bodyMarkdown": "# Idea r2",
            "expectedRevision": 1
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(owner_edit.status(), StatusCode::OK);
}
