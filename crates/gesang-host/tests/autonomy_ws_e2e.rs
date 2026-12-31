//! Full-stack WebSocket E2E test covering `GesangHost` <-> `gesang-node` binary round-trips for:
//! 1. Quick Idea capture -> `idea_triage` WS -> `status == "queued_small"` + `lineageDocId`.
//! 2. Review Council -> `review_council` WS -> draft revision >= 2 + <= 3 `Choice` cards -> resolve settles 200 OK and appends `## Confirmed Decisions`.
//! 3. Transcript distill -> `transcript_distill` WS -> redacted `ApprovalFreeze` candidate memory card -> idempotent second scan emits 0 duplicates.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::{collections::BTreeSet, io::Write, sync::Arc, time::Duration};

use async_trait::async_trait;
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
use uuid::Uuid;

#[derive(Debug)]
struct StaticAuth {
    owner: Owner,
}

#[async_trait]
impl CallerAuthenticator for StaticAuth {
    async fn authenticate(&self, bearer_token: &str) -> Result<AuthenticatedCaller, AuthError> {
        if bearer_token == "owner-ws-e2e" {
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

#[tokio::test]
async fn real_hub_and_node_ws_autonomy_flywheel_end_to_end() {
    let dir = std::env::temp_dir().join(format!("gesang-autonomy-ws-{}", Uuid::new_v4()));
    let state_dir = dir.join("node-state");
    let transcript_dir = dir.join("transcripts");
    std::fs::create_dir_all(&state_dir).unwrap();
    std::fs::create_dir_all(&transcript_dir).unwrap();

    // Sample JSONL transcript with both a secret and an owner rule correction.
    let jsonl = transcript_dir.join("daytime.jsonl");
    let mut f = std::fs::File::create(&jsonl).unwrap();
    writeln!(
        f,
        "{}",
        json!({
            "role": "user",
            "content": "Always run xtask check and never leak sk-liveSECRETVALUE1234567890."
        })
    )
    .unwrap();
    drop(f);

    let store = Store::open_sqlite(&dir.join("platform.sqlite"), PayloadKey::new([77u8; 32]))
        .await
        .unwrap();
    let owner = store
        .bind_owner(&VerifiedIdentity {
            issuer: "https://issuer.example".into(),
            subject: "autonomy-ws-owner".into(),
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

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://{addr}");
    let app = host.router();
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let http = reqwest::Client::new();
    // Enroll node via HTTP.
    let enroll: Value = http
        .post(format!("{base_url}/v1/nodes/enrollments"))
        .bearer_auth("owner-ws-e2e")
        .json(&json!({ "name": "e2e-node", "ttlSecs": 300 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let enroll_token = enroll["enrollmentToken"].as_str().unwrap();

    let node_bin =
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/debug/gesang-node");

    let enroll_status = tokio::process::Command::new(&node_bin)
        .args([
            "enroll",
            "--hub",
            &base_url,
            "--token",
            enroll_token,
            "--name",
            "e2e-node",
            "--os",
            "macos",
            "--state-dir",
            state_dir.to_str().unwrap(),
        ])
        .status()
        .await
        .unwrap();
    assert!(enroll_status.success());

    // Start real `gesang-node run` daemon connected over WS.
    let mut node_proc = tokio::process::Command::new(&node_bin)
        .args([
            "run",
            "--state-dir",
            state_dir.to_str().unwrap(),
            "--adapter",
            "claude",
        ])
        .env("GESANG_COUNCIL_DISABLE_CLI", "1")
        .env("GESANG_TRANSCRIPT_DIRS", transcript_dir.to_str().unwrap())
        .env("HOME", state_dir.to_str().unwrap())
        .spawn()
        .unwrap();

    // Wait for node tunnel to connect.
    let mut online = false;
    for _ in 0..40 {
        let nodes: Vec<Value> = http
            .get(format!("{base_url}/v1/nodes"))
            .bearer_auth("owner-ws-e2e")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if nodes.iter().any(|n| n["status"] == "online") {
            online = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(online, "gesang-node did not come online over WebSocket");

    // 1. POST /v1/ideas -> WS idea_triage -> queued_small + lineageDocId.
    let created: Value = http
        .post(format!("{base_url}/v1/ideas"))
        .bearer_auth("owner-ws-e2e")
        .json(&json!({ "rawText": "Fix button alignment in settings", "repoHint": "gesang" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let idea_id = created["ideaId"].as_str().unwrap();

    let mut triaged_doc_id = None;
    for _ in 0..40 {
        let ideas: Vec<Value> = http
            .get(format!("{base_url}/v1/ideas"))
            .bearer_auth("owner-ws-e2e")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if let Some(item) = ideas.iter().find(|i| i["ideaId"] == idea_id)
            && item["status"] == "queued_small"
            && let Some(doc_id) = item["lineageDocId"].as_str()
        {
            triaged_doc_id = Some(doc_id.to_owned());
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let doc_id = triaged_doc_id.expect("idea_triage did not persist queued_small + lineageDocId");

    // 2. POST /v1/lineage/{doc_id}/review-council -> revision >= 2 + <= 3 Choice cards -> resolve settles 200 OK.
    let rc_resp = http
        .post(format!("{base_url}/v1/lineage/{doc_id}/review-council"))
        .bearer_auth("owner-ws-e2e")
        .send()
        .await
        .unwrap();
    assert_eq!(rc_resp.status(), reqwest::StatusCode::ACCEPTED);

    let mut council_decision_id = None;
    for _ in 0..40 {
        let decisions: Vec<Value> = http
            .get(format!("{base_url}/v1/decisions?status=pending"))
            .bearer_auth("owner-ws-e2e")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let council_cards: Vec<&Value> =
            decisions.iter().filter(|d| d["kind"] == "choice").collect();
        if !council_cards.is_empty() {
            assert!(council_cards.len() <= 3);
            council_decision_id = Some(council_cards[0]["decisionId"].as_str().unwrap().to_owned());
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let decision_id =
        council_decision_id.expect("review council did not open Choice decision cards");

    let resolve_resp = http
        .post(format!("{base_url}/v1/decisions/{decision_id}/resolve"))
        .bearer_auth("owner-ws-e2e")
        .json(&json!({
            "requestId": Uuid::new_v4(),
            "optionId": "fail_closed",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resolve_resp.status(), reqwest::StatusCode::OK);

    let updated_doc: Value = http
        .get(format!("{base_url}/v1/lineage/{doc_id}"))
        .bearer_auth("owner-ws-e2e")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(updated_doc["revision"].as_i64().unwrap() >= 2);
    assert!(
        updated_doc["bodyMarkdown"]
            .as_str()
            .unwrap()
            .contains("## Confirmed Decisions")
    );

    // 3. POST /v1/memory/distill-transcripts -> redacted ApprovalFreeze card -> 2nd run adds 0 duplicates.
    let d1 = http
        .post(format!("{base_url}/v1/memory/distill-transcripts"))
        .bearer_auth("owner-ws-e2e")
        .send()
        .await
        .unwrap();
    assert_eq!(d1.status(), reqwest::StatusCode::ACCEPTED);

    let mut freeze_count = 0usize;
    for _ in 0..40 {
        let decisions: Vec<Value> = http
            .get(format!("{base_url}/v1/decisions?status=pending"))
            .bearer_auth("owner-ws-e2e")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let freezes: Vec<&Value> = decisions
            .iter()
            .filter(|d| d["kind"] == "approval_freeze")
            .collect();
        if !freezes.is_empty() {
            freeze_count = freezes.len();
            let serialized = serde_json::to_string(&freezes[0]).unwrap();
            assert!(!serialized.contains("sk-liveSECRETVALUE1234567890"));
            assert!(serialized.contains("[REDACTED]"));
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(freeze_count, 1);

    // Second distill pass must produce 0 duplicates thanks to scan_cursors.json.
    let d2 = http
        .post(format!("{base_url}/v1/memory/distill-transcripts"))
        .bearer_auth("owner-ws-e2e")
        .send()
        .await
        .unwrap();
    assert_eq!(d2.status(), reqwest::StatusCode::ACCEPTED);
    tokio::time::sleep(Duration::from_millis(500)).await;

    let decisions_after: Vec<Value> = http
        .get(format!("{base_url}/v1/decisions?status=pending"))
        .bearer_auth("owner-ws-e2e")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let freezes_after = decisions_after
        .iter()
        .filter(|d| d["kind"] == "approval_freeze")
        .count();
    assert_eq!(
        freezes_after, 1,
        "second transcript scan emitted duplicates"
    );

    let _ = node_proc.kill().await;
    server_task.abort();
}
