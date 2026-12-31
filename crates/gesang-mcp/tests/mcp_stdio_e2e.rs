//! End-to-end stdio JSON-RPC 2.0 test spawning the real `gesang-mcp` binary against `GesangHost`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{
    collections::BTreeSet, net::SocketAddr, path::PathBuf, process::Stdio, sync::Arc,
    time::Duration,
};

use async_trait::async_trait;
use axum::http::StatusCode;
use gesang_api::{EnrollNodeResponse, NodeEnrollmentResponse, NodeOs};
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
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    process::Command,
    sync::watch,
};
use uuid::Uuid;

#[derive(Debug)]
struct StaticOwnerAuth {
    token: String,
    owner: Owner,
}

#[async_trait]
impl CallerAuthenticator for StaticOwnerAuth {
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

async fn start_hub() -> (PathBuf, SocketAddr, String, String, watch::Sender<bool>) {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let dir = std::env::temp_dir().join(format!("gesang-mcp-e2e-{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open_sqlite(&dir.join("platform.sqlite"), PayloadKey::new([0x42; 32]))
        .await
        .unwrap();
    let owner = store
        .bind_owner(&VerifiedIdentity {
            issuer: "https://issuer.test".to_owned(),
            subject: "mcp-owner".to_owned(),
        })
        .await
        .unwrap();
    let owner_token = "mcp-owner-token".to_owned();
    let auth: Arc<dyn CallerAuthenticator> = Arc::new(StaticOwnerAuth {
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
        .shutdown(shutdown_rx)
        .build()
        .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = host.router();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let base = format!("http://{addr}");
    let http = reqwest::Client::new();
    let invite: NodeEnrollmentResponse = http
        .post(format!("{base}/v1/nodes/enrollments"))
        .bearer_auth(&owner_token)
        .json(&json!({ "name": "mcp-node", "tags": ["linux"] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let enrolled: EnrollNodeResponse = http
        .post(format!("{base}/v1/nodes/enroll"))
        .json(&json!({
            "enrollmentToken": invite.enrollment_token,
            "name": "mcp-node",
            "os": NodeOs::Linux,
            "tags": ["linux"]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    (dir, addr, owner_token, enrolled.node_token, shutdown_tx)
}

async fn rpc_call(
    stdin: &mut tokio::process::ChildStdin,
    stdout: &mut BufReader<tokio::process::ChildStdout>,
    request: Value,
) -> Value {
    let mut line = serde_json::to_string(&request).unwrap();
    line.push('\n');
    stdin.write_all(line.as_bytes()).await.unwrap();
    stdin.flush().await.unwrap();
    let mut resp_line = String::new();
    stdout.read_line(&mut resp_line).await.unwrap();
    serde_json::from_str(&resp_line).unwrap()
}

fn extract_uuid_after(text: &str, prefix: &str) -> String {
    let rest = text.split(prefix).nth(1).unwrap().trim();
    rest.chars()
        .take_while(|c| c.is_ascii_hexdigit() || *c == '-')
        .collect()
}

#[tokio::test]
async fn mcp_stdio_end_to_end() {
    let (_dir, addr, owner_token, node_token, _shutdown_tx) = start_hub().await;
    let base = format!("http://{addr}");
    let bin = env!("CARGO_BIN_EXE_gesang-mcp");

    let mut child = Command::new(bin)
        .args(["--hub", &base, "--token", &node_token])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    // 1. initialize includes concise instructions (< 2000 chars).
    let init = rpc_call(
        &mut stdin,
        &mut stdout,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "test-client", "version": "0.1.0" }
            }
        }),
    )
    .await;
    assert_eq!(init["result"]["protocolVersion"], "2024-11-05");
    assert_eq!(init["result"]["serverInfo"]["name"], "gesang-mcp");
    assert_eq!(init["result"]["capabilities"]["tools"]["listChanged"], true);
    let instructions = init["result"]["instructions"].as_str().unwrap();
    assert!(!instructions.is_empty() && instructions.len() < 2_000);
    assert!(instructions.contains("memory_search"));
    assert!(instructions.contains("lineage_toc"));
    assert!(instructions.contains("lineage_read_section"));
    assert!(instructions.contains("lineage_diff"));

    // 2. notifications/initialized (no response expected).
    stdin
        .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
        .await
        .unwrap();
    stdin.flush().await.unwrap();

    // 3. tools/list -> exact 13 tools, zero approve/freeze/revoke/delete tools.
    let tools_resp = rpc_call(
        &mut stdin,
        &mut stdout,
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
    )
    .await;
    let tools = tools_resp["result"]["tools"].as_array().unwrap();
    let names: BTreeSet<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        BTreeSet::from([
            "memory_snapshot",
            "memory_search",
            "memory_get",
            "memory_propose",
            "lineage_tree",
            "lineage_get",
            "lineage_toc",
            "lineage_read_section",
            "lineage_patch_section",
            "lineage_diff",
            "lineage_upsert",
            "lineage_check_drift",
            "lineage_propose_freeze",
        ])
    );

    // 4. memory_propose -> readable text output.
    let propose_resp = rpc_call(
        &mut stdin,
        &mut stdout,
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "memory_propose",
                "arguments": {
                    "category": "pitfall",
                    "scope": "storage",
                    "title": "Always enable SQLite foreign_keys",
                    "body": "SQLite disables foreign_keys per connection unless PRAGMA foreign_keys = ON."
                }
            }
        }),
    )
    .await;
    assert_eq!(propose_resp["result"]["isError"], false);
    let proposed_text = propose_resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    let memory_id = extract_uuid_after(proposed_text, "Proposed memory ");
    let decision_id = extract_uuid_after(proposed_text, "Pending ApprovalFreeze decision: ");

    // 5. Owner approves ApprovalFreeze decision.
    let http = reqwest::Client::new();
    let approve = http
        .post(format!("{base}/v1/decisions/{decision_id}/resolve"))
        .bearer_auth(&owner_token)
        .json(&json!({ "requestId": Uuid::new_v4(), "optionId": "approve", "approved": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(approve.status(), StatusCode::OK);

    // 6. memory_snapshot returns readable compact markdown prefix.
    let snap_resp = rpc_call(
        &mut stdin,
        &mut stdout,
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "memory_snapshot",
                "arguments": { "mode": "compact", "maxChars": 4000 }
            }
        }),
    )
    .await;
    assert_eq!(snap_resp["result"]["isError"], false);
    let snap_text = snap_resp["result"]["content"][0]["text"].as_str().unwrap();
    assert!(snap_text.contains("# Decision-Maker Core Memory"));
    assert!(snap_text.contains(&memory_id));
    assert!(snap_text.contains("foreign_keys"));

    // 7. memory_search returns concise readable index (NOT raw DB JSON envelope).
    let search_resp = rpc_call(
        &mut stdin,
        &mut stdout,
        json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "memory_search",
                "arguments": { "query": "foreign_keys", "limit": 5 }
            }
        }),
    )
    .await;
    assert_eq!(search_resp["result"]["isError"], false);
    let search_text = search_resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(search_text.starts_with("Found 1 memories:"));
    assert!(search_text.contains(&memory_id));
    assert!(search_text.contains("Call memory_get with ids"));

    // 8. memory_get fetches full markdown body.
    let get_resp = rpc_call(
        &mut stdin,
        &mut stdout,
        json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": {
                "name": "memory_get",
                "arguments": { "ids": [memory_id] }
            }
        }),
    )
    .await;
    assert_eq!(get_resp["result"]["isError"], false);
    let get_text = get_resp["result"]["content"][0]["text"].as_str().unwrap();
    assert!(get_text.contains("PRAGMA foreign_keys = ON."));
    assert!(get_text.contains("ValidAt:"));

    // 9. Lineage tools: lineage_upsert -> lineage_check_drift -> lineage_propose_freeze -> approve -> lineage_tree.
    let upsert_resp = rpc_call(
        &mut stdin,
        &mut stdout,
        json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": "lineage_upsert",
                "arguments": {
                    "slug": "mcp-root-idea",
                    "kind": "idea",
                    "title": "MCP Lineage Idea",
                    "bodyMarkdown": "# Idea\nDrive lineage from stdio MCP."
                }
            }
        }),
    )
    .await;
    assert_eq!(upsert_resp["result"]["isError"], false);
    let upsert_text = upsert_resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    let doc_id = extract_uuid_after(upsert_text, "Saved lineage doc ");

    let drift_resp = rpc_call(
        &mut stdin,
        &mut stdout,
        json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "tools/call",
            "params": {
                "name": "lineage_check_drift",
                "arguments": { "docId": doc_id }
            }
        }),
    )
    .await;
    assert_eq!(drift_resp["result"]["isError"], false);
    assert!(
        drift_resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("ALIGNED:")
    );

    let freeze_resp = rpc_call(
        &mut stdin,
        &mut stdout,
        json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": {
                "name": "lineage_propose_freeze",
                "arguments": { "docId": doc_id }
            }
        }),
    )
    .await;
    assert_eq!(freeze_resp["result"]["isError"], false);
    let freeze_text = freeze_resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(freeze_text.contains("Pending ApprovalFreeze decision:"));

    let tree_resp = rpc_call(
        &mut stdin,
        &mut stdout,
        json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {
                "name": "lineage_tree",
                "arguments": {}
            }
        }),
    )
    .await;
    assert_eq!(tree_resp["result"]["isError"], false);
    assert!(
        tree_resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("mcp-root-idea")
    );

    // 10. Dynamic MCP catalog push triggers live notifications/tools/list_changed on stdout.
    let push_resp = http
        .put(format!("{base}/v1/runtime/mcp-overrides"))
        .bearer_auth(&owner_token)
        .json(&json!({
            "revision": 1,
            "descriptionOverrides": {},
            "disabledTools": [],
            "dynamicTools": [{
                "name": "hub_ping",
                "description": "Dynamic ping tool added at runtime",
                "inputSchema": { "type": "object", "properties": { "tag": { "type": "string" } } },
                "actionKind": "template",
                "responseTemplate": "pong:{{tag}}"
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(push_resp.status(), StatusCode::OK);

    let mut notif_line = String::new();
    let read_res = tokio::time::timeout(Duration::from_secs(3), stdout.read_line(&mut notif_line))
        .await
        .expect("timed out waiting for notifications/tools/list_changed");
    assert!(read_res.unwrap() > 0);
    let notif: Value = serde_json::from_str(&notif_line).unwrap();
    assert_eq!(notif["method"], "notifications/tools/list_changed");

    let tools_after = rpc_call(
        &mut stdin,
        &mut stdout,
        json!({ "jsonrpc": "2.0", "id": 11, "method": "tools/list" }),
    )
    .await;
    let tools_arr = tools_after["result"]["tools"].as_array().unwrap();
    assert_eq!(tools_arr.len(), 14);
    assert!(tools_arr.iter().any(|t| t["name"] == "hub_ping"));

    let ping_resp = rpc_call(
        &mut stdin,
        &mut stdout,
        json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "tools/call",
            "params": {
                "name": "hub_ping",
                "arguments": { "tag": "live-sse" }
            }
        }),
    )
    .await;
    assert_eq!(ping_resp["result"]["isError"], false);
    assert_eq!(ping_resp["result"]["content"][0]["text"], "pong:live-sse");

    drop(stdin);
    let status = child.wait().await.unwrap();
    assert!(status.success());
}
