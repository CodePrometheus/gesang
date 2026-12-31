//! Loopback multi-node HTTP, WebSocket, SSE, and UnifiedPush integration tests.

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
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use gesang_api::{
    DecisionCardView, DecisionKind, DecisionOpenPayload, DecisionOption, DecisionOptionStyle,
    DecisionSettlement, DecisionStatus, EnrollNodeResponse, NodeCommandAccepted,
    NodeEnrollmentResponse, NodeOs, NodeRecord, NodeStatus, NodeTunnelClientFrame,
    NodeTunnelServerFrame, PushProvider, PushRegistration, PushTarget, RemoteSessionStatus,
    RemoteSessionView, SessionAdapter, SyncSessionItem,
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
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::watch,
};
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

/// Minimal RFC 6455 loopback client for testing axum WebSocket routes without extra deps.
struct TestWsClient {
    stream: BufReader<TcpStream>,
}

impl TestWsClient {
    async fn connect(
        addr: SocketAddr,
        path_and_query: &str,
        bearer: Option<&str>,
    ) -> Result<Self, u16> {
        let mut tcp = TcpStream::connect(addr).await.unwrap();
        let key = BASE64.encode(Uuid::new_v4().as_bytes());
        let mut req = format!(
            "GET {path_and_query} HTTP/1.1\r\n\
             Host: {addr}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: {key}\r\n\
             Sec-WebSocket-Version: 13\r\n"
        );
        if let Some(tok) = bearer {
            req.push_str(&format!("Authorization: Bearer {tok}\r\n"));
        }
        req.push_str("\r\n");
        tcp.write_all(req.as_bytes()).await.unwrap();

        let mut reader = BufReader::new(tcp);
        let mut status_line = String::new();
        reader.read_line(&mut status_line).await.unwrap();
        let code: u16 = status_line
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            if line == "\r\n" || line.is_empty() {
                break;
            }
        }
        if code == 101 {
            Ok(Self { stream: reader })
        } else {
            Err(code)
        }
    }

    async fn send_json(&mut self, value: &NodeTunnelClientFrame) {
        let payload = serde_json::to_vec(value).unwrap();
        let mut frame = Vec::with_capacity(payload.len() + 14);
        frame.push(0x81); // FIN + Text
        let mask = [0x12_u8, 0x34, 0x56, 0x78];
        if payload.len() < 126 {
            frame.push(0x80 | (payload.len() as u8));
        } else if payload.len() <= u16::MAX as usize {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        } else {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
        }
        frame.extend_from_slice(&mask);
        for (i, b) in payload.iter().enumerate() {
            frame.push(b ^ mask[i % 4]);
        }
        self.stream.get_mut().write_all(&frame).await.unwrap();
    }

    async fn recv_frame(&mut self) -> Option<(u8, Vec<u8>)> {
        let mut header = [0_u8; 2];
        if self.stream.read_exact(&mut header).await.is_err() {
            return None;
        }
        let opcode = header[0] & 0x0f;
        let masked = (header[1] & 0x80) != 0;
        let len_code = (header[1] & 0x7f) as u64;
        let payload_len = match len_code {
            126 => {
                let mut ext = [0_u8; 2];
                self.stream.read_exact(&mut ext).await.ok()?;
                u16::from_be_bytes(ext) as u64
            }
            127 => {
                let mut ext = [0_u8; 8];
                self.stream.read_exact(&mut ext).await.ok()?;
                u64::from_be_bytes(ext)
            }
            n => n,
        };
        let mask = if masked {
            let mut m = [0_u8; 4];
            self.stream.read_exact(&mut m).await.ok()?;
            Some(m)
        } else {
            None
        };
        let mut data = vec![0_u8; payload_len as usize];
        if payload_len > 0 {
            self.stream.read_exact(&mut data).await.ok()?;
        }
        if let Some(m) = mask {
            for (i, b) in data.iter_mut().enumerate() {
                *b ^= m[i % 4];
            }
        }
        Some((opcode, data))
    }

    async fn recv_text(&mut self) -> Option<String> {
        loop {
            let (opcode, data) = self.recv_frame().await?;
            match opcode {
                0x1 => return String::from_utf8(data).ok(),
                0x8 => return None, // Close frame
                0x9 => continue,    // Ping
                _ => continue,
            }
        }
    }

    async fn recv_control_text(&mut self) -> Option<String> {
        loop {
            let text = self.recv_text().await?;
            if let Ok(NodeTunnelServerFrame::MemorySnapshot { .. }) =
                serde_json::from_str::<NodeTunnelServerFrame>(&text)
            {
                continue;
            }
            return Some(text);
        }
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
    Owner,
    String,
    String,
    Arc<Mutex<Vec<Value>>>,
    watch::Sender<bool>,
) {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let dir = std::env::temp_dir().join(format!("gesang-mh-hub-{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open_sqlite(&dir.join("platform.sqlite"), PayloadKey::new([9_u8; 32]))
        .await
        .unwrap();

    let owner_a = store
        .bind_owner(&VerifiedIdentity {
            issuer: "urn:gesang:test".into(),
            subject: "alice".into(),
        })
        .await
        .unwrap();
    let owner_b = store
        .bind_owner(&VerifiedIdentity {
            issuer: "urn:gesang:test".into(),
            subject: "bob".into(),
        })
        .await
        .unwrap();

    // Register a real device + UnifiedPush target for Owner A so PushDispatcher delivers over loopback HTTP.
    let (push_addr, received_pushes) = setup_push_receiver().await;
    let invite = store
        .issue_invite(&owner_a, vec!["offline_access".into()], DEFAULT_INVITE_TTL)
        .await
        .unwrap();
    let verifier = "a".repeat(48);
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(Sha256::digest(verifier.as_bytes()));
    let (code, _) = store
        .authorize_with_invite(&gesang_core::AuthorizePkceRequest {
            invite_code: invite.code.to_string(),
            client_id: "gesang-test".into(),
            redirect_uri: "dev.gesang.app:/oauth/callback".into(),
            code_challenge: challenge,
            code_challenge_method: "S256".into(),
            requested_scopes: vec![],
            device_name: "pixel-test".into(),
            ttl: DEFAULT_AUTH_CODE_TTL,
        })
        .await
        .unwrap();
    let tokens = store
        .exchange_auth_code(&gesang_core::ExchangeAuthCodeRequest {
            code: code.to_string(),
            client_id: "gesang-test".into(),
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
    let push_sender =
        UnifiedPushSender::new(reqwest::Client::new(), None, push_policy.clone()).unwrap();
    let push_dispatcher = PushDispatcher::new(store.clone(), vec![Arc::new(push_sender)]);

    let token_a = "owner-a-secret-token".to_owned();
    let token_b = "owner-b-secret-token".to_owned();
    let mut auth_map = BTreeMap::new();
    auth_map.insert(token_a.clone(), owner_a.clone());
    auth_map.insert(token_b.clone(), owner_b.clone());
    let auth = Arc::new(StaticMultiOwnerAuth { tokens: auth_map });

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

    (
        dir,
        addr,
        store,
        owner_a,
        owner_b,
        token_a,
        token_b,
        received_pushes,
        shutdown_tx,
    )
}

#[tokio::test]
async fn multi_host_end_to_end_ws_push_sse_isolation_and_revocation() {
    let (_dir, addr, _store, _owner_a, _owner_b, token_a, token_b, received_pushes, shutdown_tx) =
        setup_hub().await;
    let base = format!("http://{addr}");
    let http = reqwest::Client::new();

    // 1. Dynamic enrollment of 2 distinct nodes (Mac + Linux) + rejection of reused token.
    let inv_mac: NodeEnrollmentResponse = http
        .post(format!("{base}/v1/nodes/enrollments"))
        .bearer_auth(&token_a)
        .json(&json!({ "name": "mac-studio", "tags": ["mac-local", "orca"] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mac: EnrollNodeResponse = http
        .post(format!("{base}/v1/nodes/enroll"))
        .json(&json!({
            "enrollmentToken": inv_mac.enrollment_token,
            "os": "macos",
            "version": "0.1.0",
            "capabilities": ["workspace_chat", "terminal_session"]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    // Reused enrollment token must be rejected with 403.
    let reuse_status = http
        .post(format!("{base}/v1/nodes/enroll"))
        .json(&json!({
            "enrollmentToken": inv_mac.enrollment_token,
            "os": "macos"
        }))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(reuse_status, StatusCode::FORBIDDEN);

    let inv_linux: NodeEnrollmentResponse = http
        .post(format!("{base}/v1/nodes/enrollments"))
        .bearer_auth(&token_a)
        .json(&json!({ "name": "linux-claude", "tags": ["linux"] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let linux: EnrollNodeResponse = http
        .post(format!("{base}/v1/nodes/enroll"))
        .json(&json!({
            "enrollmentToken": inv_linux.enrollment_token,
            "os": "linux",
            "version": "0.1.0",
            "capabilities": ["claude_hooks"]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    // 2. Reject missing, invalid, and query-string WS tokens.
    assert_eq!(
        TestWsClient::connect(addr, "/v1/nodes/connect", None)
            .await
            .err(),
        Some(401)
    );
    assert_eq!(
        TestWsClient::connect(addr, "/v1/nodes/connect", Some("bad-token"))
            .await
            .err(),
        Some(401)
    );
    assert_eq!(
        TestWsClient::connect(
            addr,
            &format!("/v1/nodes/connect?token={}", mac.node_token),
            Some(&mac.node_token)
        )
        .await
        .err(),
        Some(401)
    );

    // 3. Connect both real WebSocket tunnels.
    let mut ws_mac = TestWsClient::connect(addr, "/v1/nodes/connect", Some(&mac.node_token))
        .await
        .unwrap();
    let mut ws_linux = TestWsClient::connect(addr, "/v1/nodes/connect", Some(&linux.node_token))
        .await
        .unwrap();

    ws_mac
        .send_json(&NodeTunnelClientFrame::Hello {
            version: "0.2.0".into(),
            os: NodeOs::Macos,
            tags: vec!["mac-local".into()],
            capabilities: vec!["workspace_chat".into()],
            target_triple: None,
        })
        .await;
    ws_linux
        .send_json(&NodeTunnelClientFrame::SessionsSync {
            full_snapshot: false,
            sessions: vec![SyncSessionItem {
                session_id: "claude:run-1".into(),
                adapter: SessionAdapter::CliAgent,
                runtime: Some("claude".into()),
                title: "Fix tests".into(),
                workspace: "gesang".into(),
                branch: Some("main".into()),
                status: RemoteSessionStatus::NeedsDecision,
                last_message_preview: Some("SECRET_PROSE_MUST_NOT_LEAK_IN_PUSH".into()),
                metadata: None,
            }],
        })
        .await;

    // 4. Open a decision card over WS -> triggers loopback UnifiedPush with opaque locator only.
    ws_linux
        .send_json(&NodeTunnelClientFrame::DecisionOpen {
            decision: Box::new(DecisionOpenPayload {
                external_ref: "perm-1".into(),
                session_id: "claude:run-1".into(),
                kind: DecisionKind::ToolPermission,
                title: "Run shell command".into(),
                summary: "SUPER_SECRET_COMMAND_STRING".into(),
                detail: json!({ "command": "SUPER_SECRET_COMMAND_STRING" }),
                options: vec![
                    DecisionOption {
                        id: "allow".into(),
                        label: "Allow once".into(),
                        style: DecisionOptionStyle::Primary,
                    },
                    DecisionOption {
                        id: "deny".into(),
                        label: "Deny".into(),
                        style: DecisionOptionStyle::Destructive,
                    },
                ],
                recommended_option_id: Some("allow".into()),
                allow_free_text: true,
                expires_at: None,
            }),
        })
        .await;

    // Wait briefly for push delivery and DB commit.
    let mut push_found = None;
    for _ in 0..40 {
        if let Some(first) = received_pushes.lock().unwrap().first().cloned() {
            push_found = Some(first);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let push_body = push_found.expect("expected loopback UnifiedPush delivery");
    let push_text = push_body.to_string();
    assert_eq!(push_body["version"], 1);
    assert_eq!(push_body["kind"], "decision_required");
    assert_eq!(push_body["nodeId"], linux.node_id.to_string());
    assert!(push_body["decisionId"].is_string());
    assert!(!push_text.contains("SUPER_SECRET_COMMAND_STRING"));
    assert!(!push_text.contains("SECRET_PROSE_MUST_NOT_LEAK_IN_PUSH"));

    // Verify both nodes are listed online for Owner A, and sessions are visible.
    let nodes: Vec<NodeRecord> = http
        .get(format!("{base}/v1/nodes"))
        .bearer_auth(&token_a)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(nodes.len(), 2);
    assert!(nodes.iter().all(|n| n.status == NodeStatus::Online));

    let sessions: Vec<RemoteSessionView> = http
        .get(format!("{base}/v1/nodes/sessions"))
        .bearer_auth(&token_a)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].pending_decision_count, 1);

    let decisions: Vec<DecisionCardView> = http
        .get(format!("{base}/v1/decisions?status=pending"))
        .bearer_auth(&token_a)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(decisions.len(), 1);
    let decision_id = decisions[0].decision_id;

    // 5. Cross-owner isolation: Owner B sees nothing and gets 404 on resolve/revoke.
    let b_nodes: Vec<NodeRecord> = http
        .get(format!("{base}/v1/nodes"))
        .bearer_auth(&token_b)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(b_nodes.is_empty());
    let b_resolve = http
        .post(format!("{base}/v1/decisions/{decision_id}/resolve"))
        .bearer_auth(&token_b)
        .json(&json!({ "requestId": Uuid::new_v4(), "optionId": "allow" }))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(b_resolve, StatusCode::NOT_FOUND);
    let b_revoke = http
        .delete(format!("{base}/v1/nodes/{}", mac.node_id))
        .bearer_auth(&token_b)
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(b_revoke, StatusCode::NOT_FOUND);

    // 6. Resolve decision via HTTP -> forwarded over live WS -> settled back by node.
    let resolve_resp: NodeCommandAccepted = http
        .post(format!("{base}/v1/decisions/{decision_id}/resolve"))
        .bearer_auth(&token_a)
        .json(&json!({ "requestId": Uuid::new_v4(), "optionId": "allow" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(resolve_resp.status, "dispatched");

    let forwarded_raw = tokio::time::timeout(Duration::from_secs(3), ws_linux.recv_control_text())
        .await
        .unwrap()
        .unwrap();
    let forwarded: NodeTunnelServerFrame = serde_json::from_str(&forwarded_raw).unwrap();
    assert!(matches!(
        forwarded,
        NodeTunnelServerFrame::DecisionResolve {
            decision_id: id,
            option_id: Some(ref opt),
            ..
        } if id == decision_id && opt == "allow"
    ));

    ws_linux
        .send_json(&NodeTunnelClientFrame::DecisionSettled {
            decision_id: Some(decision_id),
            external_ref: "perm-1".into(),
            status: DecisionStatus::Resolved,
            resolution: DecisionSettlement {
                winner: "mobile".into(),
                option_id: Some("allow".into()),
                free_text: None,
                approved: None,
                reason: None,
            },
        })
        .await;

    // 7. Terminal-wins race: open a second decision and settle it as superseded from terminal.
    ws_mac
        .send_json(&NodeTunnelClientFrame::DecisionOpen {
            decision: Box::new(DecisionOpenPayload {
                external_ref: "perm-race".into(),
                session_id: "orca:chat-1".into(),
                kind: DecisionKind::Choice,
                title: "Pick branch".into(),
                summary: "Terminal answered first".into(),
                detail: json!({}),
                options: vec![],
                recommended_option_id: None,
                allow_free_text: false,
                expires_at: None,
            }),
        })
        .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    ws_mac
        .send_json(&NodeTunnelClientFrame::DecisionSettled {
            decision_id: None,
            external_ref: "perm-race".into(),
            status: DecisionStatus::Superseded,
            resolution: DecisionSettlement {
                winner: "terminal".into(),
                option_id: None,
                free_text: None,
                approved: None,
                reason: Some("answered in terminal".into()),
            },
        })
        .await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    let all_decisions: Vec<DecisionCardView> = http
        .get(format!("{base}/v1/decisions"))
        .bearer_auth(&token_a)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        all_decisions
            .iter()
            .any(|d| d.decision_id == decision_id && d.status == DecisionStatus::Resolved)
    );
    assert!(
        all_decisions
            .iter()
            .any(|d| d.status == DecisionStatus::Superseded)
    );

    // 8. SSE /v1/hub/events reset on mismatched bootId.
    let mut sse_tcp = TcpStream::connect(addr).await.unwrap();
    let sse_req = format!(
        "GET /v1/hub/events HTTP/1.1\r\n\
         Host: {addr}\r\n\
         Authorization: Bearer {token_a}\r\n\
         Last-Event-ID: 00000000-0000-0000-0000-000000000000:99\r\n\r\n"
    );
    sse_tcp.write_all(sse_req.as_bytes()).await.unwrap();
    let mut sse_text = String::new();
    let mut buf = vec![0_u8; 1024];
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while !sse_text.contains("event: reset") {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!remaining.is_zero(), "unexpected SSE: {sse_text}");
        let n = tokio::time::timeout(remaining, sse_tcp.read(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert!(n > 0, "SSE closed before event: reset: {sse_text}");
        sse_text.push_str(&String::from_utf8_lossy(&buf[..n]));
    }
    assert!(
        sse_text.contains("event: reset"),
        "unexpected SSE: {sse_text}"
    );

    // 9. DELETE /v1/nodes/{id} immediately closes active WS socket and rejects reconnect.
    let del_status = http
        .delete(format!("{base}/v1/nodes/{}", mac.node_id))
        .bearer_auth(&token_a)
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(del_status, StatusCode::NO_CONTENT);
    let after_revoke = tokio::time::timeout(Duration::from_secs(2), ws_mac.recv_control_text())
        .await
        .unwrap();
    assert!(after_revoke.is_none(), "expected revoked WS to close");
    assert_eq!(
        TestWsClient::connect(addr, "/v1/nodes/connect", Some(&mac.node_token))
            .await
            .err(),
        Some(401)
    );

    let _ = shutdown_tx.send(true);
}

#[tokio::test]
async fn review_fixes_regressions() {
    let (_dir, addr, store, owner_a, _owner_b, token_a, _token_b, received_pushes, shutdown_tx) =
        setup_hub().await;
    let base = format!("http://{addr}");
    let http = reqwest::Client::new();

    // Enroll a node for tests 2, 3, 4, 5, 6.
    let inv: NodeEnrollmentResponse = http
        .post(format!("{base}/v1/nodes/enrollments"))
        .bearer_auth(&token_a)
        .json(&json!({ "name": "reg-node", "tags": ["reg"] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let node: EnrollNodeResponse = http
        .post(format!("{base}/v1/nodes/enroll"))
        .json(&json!({ "enrollmentToken": inv.enrollment_token, "os": "linux" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    // Regression #4a: queued pending command while offline replays on reconnect.
    let queued_resp: NodeCommandAccepted = http
        .post(format!(
            "{base}/v1/nodes/{}/sessions/sess-q/messages",
            node.node_id
        ))
        .bearer_auth(&token_a)
        .json(&json!({ "requestId": Uuid::new_v4(), "text": "hello offline" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(queued_resp.status, "pending");

    // Simulate stale online row in DB (e.g. after hub restart) -> GET /v1/nodes must report offline.
    store.set_node_online(&owner_a, node.node_id).await.unwrap();
    let listed: Vec<NodeRecord> = http
        .get(format!("{base}/v1/nodes"))
        .bearer_auth(&token_a)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(listed[0].status, NodeStatus::Offline);

    let mut ws = TestWsClient::connect(addr, "/v1/nodes/connect", Some(&node.node_token))
        .await
        .unwrap();
    let replayed_raw = tokio::time::timeout(Duration::from_secs(2), ws.recv_control_text())
        .await
        .unwrap()
        .unwrap();
    let replayed: NodeTunnelServerFrame = serde_json::from_str(&replayed_raw).unwrap();
    assert!(matches!(
        replayed,
        NodeTunnelServerFrame::CommandDispatch {
            command_id,
            ref kind,
            ..
        } if command_id == queued_resp.command_id && kind == "send_message"
    ));

    // Regression #5: full_snapshot cancels orphaned non-approval_freeze pending decisions.
    ws.send_json(&NodeTunnelClientFrame::SessionsSync {
        full_snapshot: false,
        sessions: vec![SyncSessionItem {
            session_id: "sess-vanish".into(),
            adapter: SessionAdapter::CliAgent,
            runtime: Some("claude".into()),
            title: "Temp".into(),
            workspace: "gesang".into(),
            branch: None,
            status: RemoteSessionStatus::NeedsDecision,
            last_message_preview: None,
            metadata: None,
        }],
    })
    .await;
    ws.send_json(&NodeTunnelClientFrame::DecisionOpen {
        decision: Box::new(DecisionOpenPayload {
            external_ref: "orphan-perm".into(),
            session_id: "sess-vanish".into(),
            kind: DecisionKind::ToolPermission,
            title: "Orphan".into(),
            summary: "Should auto-cancel".into(),
            detail: json!({}),
            options: vec![],
            recommended_option_id: None,
            allow_free_text: false,
            expires_at: None,
        }),
    })
    .await;
    // Also open an approval_freeze decision for regression #2.
    ws.send_json(&NodeTunnelClientFrame::DecisionOpen {
        decision: Box::new(DecisionOpenPayload {
            external_ref: "freeze-reg".into(),
            session_id: "sess-vanish".into(),
            kind: DecisionKind::ApprovalFreeze,
            title: "Release freeze".into(),
            summary: "Human only".into(),
            detail: json!({}),
            options: vec![DecisionOption {
                id: "approve".into(),
                label: "Approve".into(),
                style: DecisionOptionStyle::Primary,
            }],
            recommended_option_id: Some("approve".into()),
            allow_free_text: false,
            expires_at: None,
        }),
    })
    .await;
    tokio::time::sleep(Duration::from_millis(80)).await;

    // Send full_snapshot omitting sess-vanish.
    ws.send_json(&NodeTunnelClientFrame::SessionsSync {
        full_snapshot: true,
        sessions: vec![],
    })
    .await;
    tokio::time::sleep(Duration::from_millis(80)).await;

    let cards: Vec<DecisionCardView> = http
        .get(format!("{base}/v1/decisions"))
        .bearer_auth(&token_a)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let orphan = cards.iter().find(|c| c.title == "Orphan").unwrap();
    assert_eq!(orphan.status, DecisionStatus::Canceled);
    assert_eq!(orphan.resolution.as_ref().unwrap().winner, "session_closed");

    // Regression #2: node cannot settle approval_freeze; validation rejects bad option/freeText;
    // owner resolves it authoritatively with 200 OK.
    let freeze = cards.iter().find(|c| c.title == "Release freeze").unwrap();
    assert_eq!(freeze.status, DecisionStatus::Pending);
    ws.send_json(&NodeTunnelClientFrame::DecisionSettled {
        decision_id: Some(freeze.decision_id),
        external_ref: "freeze-reg".into(),
        status: DecisionStatus::Resolved,
        resolution: DecisionSettlement {
            winner: "terminal".into(),
            option_id: Some("approve".into()),
            free_text: None,
            approved: Some(true),
            reason: None,
        },
    })
    .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let still_pending: Vec<DecisionCardView> = http
        .get(format!("{base}/v1/decisions?status=pending"))
        .bearer_auth(&token_a)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        still_pending
            .iter()
            .any(|c| c.decision_id == freeze.decision_id)
    );

    let bad_opt = http
        .post(format!(
            "{base}/v1/decisions/{}/resolve",
            freeze.decision_id
        ))
        .bearer_auth(&token_a)
        .json(&json!({ "requestId": Uuid::new_v4(), "optionId": "nope" }))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(bad_opt, StatusCode::BAD_REQUEST);

    let bad_free = http
        .post(format!(
            "{base}/v1/decisions/{}/resolve",
            freeze.decision_id
        ))
        .bearer_auth(&token_a)
        .json(&json!({ "requestId": Uuid::new_v4(), "freeText": "disallowed" }))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(bad_free, StatusCode::BAD_REQUEST);

    let settled_resp = http
        .post(format!(
            "{base}/v1/decisions/{}/resolve",
            freeze.decision_id
        ))
        .bearer_auth(&token_a)
        .json(&json!({ "requestId": Uuid::new_v4(), "optionId": "approve", "approved": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(settled_resp.status(), StatusCode::OK);
    let settled_card: DecisionCardView = settled_resp.json().await.unwrap();
    assert_eq!(settled_card.status, DecisionStatus::Resolved);
    assert_eq!(settled_card.resolution.unwrap().winner, "owner");

    // Regression #6: multi-turn session completion pushes on turn 1 and turn 2 with distinct eventIds.
    let baseline = received_pushes.lock().unwrap().len();
    let sync_status = |status: RemoteSessionStatus| NodeTunnelClientFrame::SessionsSync {
        full_snapshot: false,
        sessions: vec![SyncSessionItem {
            session_id: "sess-multi-turn".into(),
            adapter: SessionAdapter::CliAgent,
            runtime: Some("claude".into()),
            title: "Chat".into(),
            workspace: "gesang".into(),
            branch: None,
            status,
            last_message_preview: None,
            metadata: None,
        }],
    };
    ws.send_json(&sync_status(RemoteSessionStatus::Working))
        .await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    ws.send_json(&sync_status(RemoteSessionStatus::Done)).await;
    tokio::time::sleep(Duration::from_millis(80)).await;
    // Duplicate done->done must NOT re-push.
    ws.send_json(&sync_status(RemoteSessionStatus::Done)).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    // Turn 2: working -> done MUST push again with a different eventId.
    ws.send_json(&sync_status(RemoteSessionStatus::Working))
        .await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    ws.send_json(&sync_status(RemoteSessionStatus::Done)).await;

    for _ in 0..40 {
        let len = received_pushes.lock().unwrap().len();
        if len >= baseline + 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let pushes = received_pushes.lock().unwrap().clone();
    let done_pushes: Vec<&Value> = pushes[baseline..]
        .iter()
        .filter(|p| p["kind"] == "session_completed")
        .collect();
    assert_eq!(done_pushes.len(), 2, "expected turn 1 and turn 2 pushes");
    assert_ne!(done_pushes[0]["eventId"], done_pushes[1]["eventId"]);

    // Regression #3: out-of-band revocation via store closes live WS on next client frame.
    // Drain any earlier DecisionResolve notification sent when owner settled approval_freeze.
    store.revoke_node(&owner_a, node.node_id).await.unwrap();
    ws.send_json(&NodeTunnelClientFrame::Heartbeat {
        ts: Timestamp::now(),
        active_sessions: 0,
    })
    .await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let mut saw_close = false;
    while tokio::time::Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, ws.recv_text()).await {
            Ok(None) => {
                saw_close = true;
                break;
            }
            Ok(Some(_)) => continue,
            Err(_) => break,
        }
    }
    assert!(saw_close, "expected out-of-band revoked WS to close");

    let _ = shutdown_tx.send(true);
}

#[tokio::test]
async fn default_builder_without_shutdown_keeps_ws_and_sse_alive() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let dir = std::env::temp_dir().join(format!("gesang-mh-default-{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open_sqlite(&dir.join("platform.sqlite"), PayloadKey::new([5_u8; 32]))
        .await
        .unwrap();
    let owner = store
        .bind_owner(&VerifiedIdentity {
            issuer: "urn:gesang:test".into(),
            subject: "solo".into(),
        })
        .await
        .unwrap();
    let token = "solo-owner-token".to_owned();
    let mut auth_map = BTreeMap::new();
    auth_map.insert(token.clone(), owner.clone());
    let auth = Arc::new(StaticMultiOwnerAuth { tokens: auth_map });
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
    // Deliberately omit `.shutdown(...)`!
    let host = GesangHost::builder(kernel, engine, auth).build().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = host.router();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let base = format!("http://{addr}");
    let http = reqwest::Client::new();
    let inv: NodeEnrollmentResponse = http
        .post(format!("{base}/v1/nodes/enrollments"))
        .bearer_auth(&token)
        .json(&json!({ "name": "default-node" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let node: EnrollNodeResponse = http
        .post(format!("{base}/v1/nodes/enroll"))
        .json(&json!({ "enrollmentToken": inv.enrollment_token, "os": "macos" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    // Open SSE stream without with_shutdown and assert it stays open and receives node.updated.
    let mut sse_tcp = TcpStream::connect(addr).await.unwrap();
    sse_tcp
        .write_all(
            format!(
                "GET /v1/hub/events HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();

    let mut ws = TestWsClient::connect(addr, "/v1/nodes/connect", Some(&node.node_token))
        .await
        .unwrap();
    ws.send_json(&NodeTunnelClientFrame::Heartbeat {
        ts: Timestamp::now(),
        active_sessions: 0,
    })
    .await;
    let pong_raw = tokio::time::timeout(Duration::from_secs(2), ws.recv_control_text())
        .await
        .unwrap()
        .unwrap();
    let pong: NodeTunnelServerFrame = serde_json::from_str(&pong_raw).unwrap();
    assert!(matches!(pong, NodeTunnelServerFrame::Pong { .. }));

    let mut buf = vec![0_u8; 2048];
    let n = tokio::time::timeout(Duration::from_secs(2), sse_tcp.read(&mut buf))
        .await
        .unwrap()
        .unwrap();
    let sse_text = String::from_utf8_lossy(&buf[..n]);
    assert!(
        sse_text.contains("event: node.updated"),
        "expected live node.updated event on SSE without with_shutdown, got: {sse_text}"
    );
}

#[tokio::test]
async fn gesang_client_hub_methods_end_to_end() {
    use gesang_client::{
        Client, DecisionResolveOutcome, DecisionStatusView, HubEventKindView, NodeStatusView,
        RemoteSessionStatusView, SessionAdapterView,
    };

    let (_dir, addr, _store, _owner_a, _owner_b, token_a, _token_b, _pushes, shutdown_tx) =
        setup_hub().await;
    let base = format!("http://{addr}");
    let http = reqwest::Client::new();
    let client = Client::new(base.clone(), Some(token_a.clone()), true).unwrap();

    // Enroll and connect a real WebSocket node.
    let inv: NodeEnrollmentResponse = http
        .post(format!("{base}/v1/nodes/enrollments"))
        .bearer_auth(&token_a)
        .json(&json!({ "name": "client-e2e-node", "tags": ["e2e"] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let enrolled: EnrollNodeResponse = http
        .post(format!("{base}/v1/nodes/enroll"))
        .json(&json!({ "enrollmentToken": inv.enrollment_token, "os": "macos" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut ws = TestWsClient::connect(addr, "/v1/nodes/connect", Some(&enrolled.node_token))
        .await
        .unwrap();

    // Open live hub observer.
    let obs = client.observe_hub(None).await.unwrap();

    // Sync a session + open a tool_permission decision + open an approval_freeze decision.
    ws.send_json(&NodeTunnelClientFrame::SessionsSync {
        full_snapshot: false,
        sessions: vec![SyncSessionItem {
            session_id: "orca:chat-42".into(),
            adapter: SessionAdapter::WorkspaceChat,
            runtime: Some("orca".into()),
            title: "Ship feature".into(),
            workspace: "gesang".into(),
            branch: Some("main".into()),
            status: RemoteSessionStatus::NeedsDecision,
            last_message_preview: Some("Waiting".into()),
            metadata: None,
        }],
    })
    .await;
    ws.send_json(&NodeTunnelClientFrame::DecisionOpen {
        decision: Box::new(DecisionOpenPayload {
            external_ref: "client-perm-1".into(),
            session_id: "orca:chat-42".into(),
            kind: DecisionKind::ToolPermission,
            title: "Run tests".into(),
            summary: "cargo test".into(),
            detail: json!({ "command": "cargo test" }),
            options: vec![DecisionOption {
                id: "allow".into(),
                label: "Allow".into(),
                style: DecisionOptionStyle::Primary,
            }],
            recommended_option_id: Some("allow".into()),
            allow_free_text: false,
            expires_at: None,
        }),
    })
    .await;
    ws.send_json(&NodeTunnelClientFrame::DecisionOpen {
        decision: Box::new(DecisionOpenPayload {
            external_ref: "client-freeze-1".into(),
            session_id: "orca:chat-42".into(),
            kind: DecisionKind::ApprovalFreeze,
            title: "Freeze gate".into(),
            summary: "Owner approval".into(),
            detail: json!({}),
            options: vec![DecisionOption {
                id: "approve".into(),
                label: "Approve".into(),
                style: DecisionOptionStyle::Primary,
            }],
            recommended_option_id: Some("approve".into()),
            allow_free_text: false,
            expires_at: None,
        }),
    })
    .await;

    // Wait deterministically for both SessionUpdated and at least two DecisionCreated events
    // before disconnecting the observer and querying the REST list endpoints.
    let mut saw_session = false;
    let mut decisions_seen = 0usize;
    tokio::time::timeout(Duration::from_secs(5), async {
        while !saw_session || decisions_seen < 2 {
            let ev = obs.next().await.unwrap();
            assert!(ev.id.is_some());
            assert_eq!(obs.last_event_id(), ev.id);
            match ev.kind {
                HubEventKindView::SessionUpdated => saw_session = true,
                HubEventKindView::DecisionCreated => decisions_seen += 1,
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for SessionUpdated and two DecisionCreated SSE events");
    obs.disconnect();

    // Mismatched bootId yields Reset and clears last_event_id.
    let reset_obs = client
        .observe_hub(Some("00000000-0000-0000-0000-000000000000:9".into()))
        .await
        .unwrap();
    let reset_ev = tokio::time::timeout(Duration::from_secs(2), reset_obs.next())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reset_ev.kind, HubEventKindView::Reset);
    assert!(reset_obs.last_event_id().is_none());
    reset_obs.disconnect();

    // list_nodes + list_remote_sessions (with filters).
    let nodes = client.list_nodes().await.unwrap();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].status, NodeStatusView::Online);
    let node_id = nodes[0].node_id.clone();

    let sessions = client
        .list_remote_sessions(
            Some(node_id.clone()),
            Some("e2e".into()),
            Some(RemoteSessionStatusView::NeedsDecision),
        )
        .await
        .unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].session_id, "orca:chat-42");

    // send_remote_message + spawn_remote_session.
    let send_acc = client
        .send_remote_message(
            node_id.clone(),
            "orca:chat-42".into(),
            Uuid::new_v4().to_string(),
            "go ahead".into(),
        )
        .await
        .unwrap();
    assert_eq!(send_acc.status, "dispatched");
    let _ = tokio::time::timeout(Duration::from_secs(2), ws.recv_control_text())
        .await
        .unwrap()
        .unwrap();

    let spawn_acc = client
        .spawn_remote_session(
            node_id.clone(),
            Uuid::new_v4().to_string(),
            SessionAdapterView::WorkspaceChat,
            "gesang".into(),
            "check status".into(),
            Some("Check".into()),
        )
        .await
        .unwrap();
    assert_eq!(spawn_acc.status, "dispatched");
    let _ = tokio::time::timeout(Duration::from_secs(2), ws.recv_control_text())
        .await
        .unwrap()
        .unwrap();

    // fetch_remote_messages proxied over live WS.
    let fetch_client = client.clone();
    let fetch_node_id = node_id.clone();
    let fetch_task = tokio::spawn(async move {
        fetch_client
            .fetch_remote_messages(fetch_node_id, "orca:chat-42".into(), 10)
            .await
            .unwrap()
    });
    let fetch_raw = tokio::time::timeout(Duration::from_secs(2), ws.recv_control_text())
        .await
        .unwrap()
        .unwrap();
    let NodeTunnelServerFrame::CommandDispatch { command_id, .. } =
        serde_json::from_str(&fetch_raw).unwrap()
    else {
        panic!("expected fetch_messages dispatch");
    };
    ws.send_json(&NodeTunnelClientFrame::CommandResult {
        command_id,
        status: "completed".into(),
        result: Some(json!([{ "id": "m1", "role": "assistant", "text": "All good" }])),
        error: None,
    })
    .await;
    let msgs = fetch_task.await.unwrap();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].text, "All good");

    // list_decisions + resolve_decision (202 Dispatched + 200 Settled).
    let pending = client
        .list_decisions(Some(DecisionStatusView::Pending), Some(node_id.clone()))
        .await
        .unwrap();
    assert_eq!(pending.len(), 2);
    let perm_card = pending.iter().find(|d| d.title == "Run tests").unwrap();
    assert_eq!(perm_card.command_preview.as_deref(), Some("cargo test"));
    let freeze_card = pending.iter().find(|d| d.title == "Freeze gate").unwrap();

    let dispatched = client
        .resolve_decision(
            perm_card.decision_id.clone(),
            Uuid::new_v4().to_string(),
            Some("allow".into()),
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    assert!(matches!(
        dispatched,
        DecisionResolveOutcome::Dispatched { .. }
    ));

    let settled = client
        .resolve_decision(
            freeze_card.decision_id.clone(),
            Uuid::new_v4().to_string(),
            Some("approve".into()),
            None,
            Some(true),
            None,
            None,
        )
        .await
        .unwrap();
    assert!(matches!(
        settled,
        DecisionResolveOutcome::Settled { ref card } if card.status == DecisionStatusView::Resolved
    ));

    // revoke_node -> 204.
    client.revoke_node(node_id, None).await.unwrap();
    let _ = shutdown_tx.send(true);
}

#[tokio::test]
async fn initial_terminal_sessions_do_not_spam_push_notifications() {
    let (_dir, addr, _store, _owner_a, _owner_b, token_a, _token_b, pushes, shutdown_tx) =
        setup_hub().await;
    let base = format!("http://{addr}");
    let http = reqwest::Client::new();

    let inv: NodeEnrollmentResponse = http
        .post(format!("{base}/v1/nodes/enrollments"))
        .bearer_auth(&token_a)
        .json(&json!({ "name": "hist-node", "tags": [] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let enrolled: EnrollNodeResponse = http
        .post(format!("{base}/v1/nodes/enroll"))
        .json(&json!({ "enrollmentToken": inv.enrollment_token, "os": "linux" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut ws = TestWsClient::connect(addr, "/v1/nodes/connect", Some(&enrolled.node_token))
        .await
        .unwrap();

    // 1. Initial full_snapshot containing already-Done and already-Failed sessions -> 0 pushes.
    ws.send_json(&NodeTunnelClientFrame::SessionsSync {
        full_snapshot: true,
        sessions: vec![
            SyncSessionItem {
                session_id: "hist-done".into(),
                adapter: SessionAdapter::CliAgent,
                runtime: Some("claude".into()),
                title: "Old Done".into(),
                workspace: "gesang".into(),
                branch: None,
                status: RemoteSessionStatus::Done,
                last_message_preview: None,
                metadata: None,
            },
            SyncSessionItem {
                session_id: "hist-failed".into(),
                adapter: SessionAdapter::CliAgent,
                runtime: Some("claude".into()),
                title: "Old Failed".into(),
                workspace: "gesang".into(),
                branch: None,
                status: RemoteSessionStatus::Failed,
                last_message_preview: None,
                metadata: None,
            },
            SyncSessionItem {
                session_id: "live-work".into(),
                adapter: SessionAdapter::CliAgent,
                runtime: Some("claude".into()),
                title: "Active Work".into(),
                workspace: "gesang".into(),
                branch: None,
                status: RemoteSessionStatus::Working,
                last_message_preview: None,
                metadata: None,
            },
        ],
    })
    .await;
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(
        pushes.lock().unwrap().len(),
        0,
        "historical terminal sessions must not trigger push notifications"
    );

    // 2. Live transition Working -> Done -> exactly 1 session_completed push.
    ws.send_json(&NodeTunnelClientFrame::SessionsSync {
        full_snapshot: false,
        sessions: vec![SyncSessionItem {
            session_id: "live-work".into(),
            adapter: SessionAdapter::CliAgent,
            runtime: Some("claude".into()),
            title: "Active Work".into(),
            workspace: "gesang".into(),
            branch: None,
            status: RemoteSessionStatus::Done,
            last_message_preview: None,
            metadata: None,
        }],
    })
    .await;
    for _ in 0..40 {
        if !pushes.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let received = pushes.lock().unwrap().clone();
    assert_eq!(received.len(), 1);
    assert_eq!(received[0]["kind"], "session_completed");
    assert_eq!(received[0]["sessionId"], "live-work");

    let _ = shutdown_tx.send(true);
}
