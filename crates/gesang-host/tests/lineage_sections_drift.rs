//! Integration tests for Clade section-level lineage read/patch, non-overlapping rebase,
//! same-section `409` conflict diff, and mid-task upstream drift leases.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::{collections::BTreeSet, sync::Arc, time::Duration};

use async_trait::async_trait;
use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use gesang_api::{LineageDocKind, UpsertLineageDocRequest};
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
use serde_json::{Value, json};
use tower::ServiceExt as _;
use uuid::Uuid;

#[derive(Debug)]
struct StaticAuth {
    owner: Owner,
}

#[async_trait]
impl CallerAuthenticator for StaticAuth {
    async fn authenticate(&self, bearer_token: &str) -> Result<AuthenticatedCaller, AuthError> {
        if bearer_token == "owner-lineage-test" {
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
            provider: "unused".into(),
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

async fn setup_app() -> (Router, Store, Owner) {
    let dir = std::env::temp_dir().join(format!("gesang-lineage-sec-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open_sqlite(&dir.join("platform.sqlite"), PayloadKey::new([41u8; 32]))
        .await
        .unwrap();
    let owner = store
        .bind_owner(&VerifiedIdentity {
            issuer: "https://issuer.example".into(),
            subject: "lineage-sec-owner".into(),
        })
        .await
        .unwrap();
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
    let host = GesangHost::builder(
        kernel,
        engine,
        Arc::new(StaticAuth {
            owner: owner.clone(),
        }),
    )
    .build()
    .unwrap();
    (host.router(), store, owner)
}

async fn send_json(
    app: &Router,
    method: Method,
    uri: &str,
    token: &str,
    session_key: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Option<String>, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    if let Some(sk) = session_key {
        builder = builder.header("x-gesang-session-key", sk);
    }
    let req = if let Some(b) = body {
        builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(b.to_string()))
            .unwrap()
    } else {
        builder.body(Body::empty()).unwrap()
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let drift_hdr = resp
        .headers()
        .get("x-gesang-drift-alerts")
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let val = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, drift_hdr, val)
}

#[tokio::test]
async fn section_toc_rebase_conflict_and_mid_task_drift_leases() {
    let (app, store, owner) = setup_app().await;

    // Enroll a node token so we can test node-scoped write gates.
    let (st, _, enroll_val) = send_json(
        &app,
        Method::POST,
        "/v1/nodes/enrollments",
        "owner-lineage-test",
        None,
        Some(json!({ "name": "dev-mac", "ttlSecs": 300 })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let enrollment_token = enroll_val["enrollmentToken"].as_str().unwrap().to_owned();
    let (st, _, reg_val) = send_json(
        &app,
        Method::POST,
        "/v1/nodes/enroll",
        "unused",
        None,
        Some(json!({
            "enrollmentToken": enrollment_token,
            "name": "dev-mac",
            "os": "macos",
            "version": "0.1.0"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let node_token = reg_val["nodeToken"].as_str().unwrap().to_owned();

    // 1. Create a spec with a fenced bash comment (must NOT split sections).
    let spec_body = "# Section A\nInitial A\n```bash\n# comment inside code block\necho ok\n```\n\n# Section B\nInitial B\n";
    let (spec_doc, _) = store
        .upsert_lineage_doc(
            &owner,
            &UpsertLineageDocRequest {
                slug: "auth-spec".into(),
                kind: LineageDocKind::Idea,
                title: "Auth Spec".into(),
                body_markdown: spec_body.into(),
                parent_doc_id: None,
                expected_revision: None,
            },
            false,
        )
        .await
        .unwrap();
    let spec_id = spec_doc.doc_id;

    // 2. TOC has exact 2 sections (code block comment did not split).
    let (st, _, toc) = send_json(
        &app,
        Method::GET,
        &format!("/v1/lineage/{spec_id}/toc"),
        &node_token,
        Some("sess-1"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let sections = toc["sections"].as_array().unwrap();
    assert_eq!(sections.len(), 2);
    assert_eq!(sections[0]["sectionSlug"], "section-a");
    assert_eq!(sections[1]["sectionSlug"], "section-b");

    // 3. Read section A includes the bash comment.
    let (st, _, sec_a) = send_json(
        &app,
        Method::GET,
        &format!("/v1/lineage/{spec_id}/sections/section-a?includeChildren=false"),
        &node_token,
        Some("sess-1"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        sec_a["markdown"]
            .as_str()
            .unwrap()
            .contains("# comment inside code block")
    );

    // 4. Owner edits Section A (r1 -> r2). Node sess-1 still has lease at r1!
    let (st, _, _) = send_json(
        &app,
        Method::PATCH,
        &format!("/v1/lineage/{spec_id}/sections/section-a"),
        "owner-lineage-test",
        None,
        Some(json!({
            "expectedRevision": 1,
            "content": "# Section A\nOwner updated A",
            "summary": "owner edit A"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 5. Node's very next memory search carries x-gesang-drift-alerts header!
    let (st, drift_hdr, _) = send_json(
        &app,
        Method::GET,
        "/v1/memory/search?q=test",
        &node_token,
        Some("sess-1"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(drift_hdr.is_some(), "expected X-Gesang-Drift-Alerts header");

    // 6. Node write is blocked with 409 drift_ack_required until it calls lineage_diff!
    let (st, _, blocked) = send_json(
        &app,
        Method::PATCH,
        &format!("/v1/lineage/{spec_id}/sections/section-b"),
        &node_token,
        Some("sess-1"),
        Some(json!({
            "expectedRevision": 1,
            "content": "# Section B\nAgent updated B"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(blocked["code"], "drift_ack_required");

    // 7. Node calls lineage_diff -> acknowledges r2!
    let (st, _, diff) = send_json(
        &app,
        Method::GET,
        &format!("/v1/lineage/{spec_id}/diff?fromRevision=1&acknowledge=true"),
        &node_token,
        Some("sess-1"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(diff["hasChanges"], true);
    assert_eq!(diff["modifiedSections"][0]["sectionSlug"], "section-a");

    // 8. Now node patch on UNRELATED Section B with expectedRevision=1 auto-rebases cleanly (200 OK)!
    let (st, _, patched) = send_json(
        &app,
        Method::PATCH,
        &format!("/v1/lineage/{spec_id}/sections/section-b"),
        &node_token,
        Some("sess-1"),
        Some(json!({
            "expectedRevision": 1,
            "content": "# Section B\nAgent updated B"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(patched["doc"]["revision"], 3);
    assert_eq!(
        patched["concurrentlyChangedSections"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // 9. Patching the SAME Section A with stale expectedRevision=1 returns 409 section_conflict with diff!
    let (st, _, conflict) = send_json(
        &app,
        Method::PATCH,
        &format!("/v1/lineage/{spec_id}/sections/section-a"),
        &node_token,
        Some("sess-1"),
        Some(json!({
            "expectedRevision": 1,
            "content": "# Section A\nStale conflicting edit"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(conflict["code"], "section_conflict");
    assert!(
        conflict["targetSectionDiff"]
            .as_str()
            .unwrap()
            .contains("+Owner updated A")
    );
}
