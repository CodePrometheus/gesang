//! Real multi-process `execv` hot-upgrade E2E test for `gesang-node`.

#![allow(clippy::expect_used, clippy::unwrap_used)]

#[cfg(unix)]
#[tokio::test]
async fn real_multiprocess_execv_hot_upgrade_preserves_pid_and_reconnects_with_new_version() {
    use std::{
        collections::BTreeSet,
        os::unix::fs::PermissionsExt as _,
        path::PathBuf,
        process::Stdio,
        sync::Arc,
        time::{Duration, Instant},
    };

    use async_trait::async_trait;
    use axum::{Router, routing::get};
    use gesang_api::{
        CreateNodeEnrollmentRequest, NodeEnrollmentResponse, NodeRecord,
        NodeUpgradeDispatchResponse, ReleaseArtifactEntry, ReleaseManifest,
    };
    use gesang_core::{
        Activity, Admission, Error as CoreError, FencingCapability, InstanceIntent,
        InstanceObservation, InstancePlan, InstanceProvider, InstancePurpose, IsolationLevel,
        Kernel, Owner, PayloadKey, PreparationProgress, PreviousWriter, RequiredCapabilities,
        Runtime, RuntimeCapabilities, RuntimeClaim, RuntimePolicy, Store, VerifiedIdentity,
    };
    use gesang_host::{
        AuthError, AuthenticatedCaller, CallerAuthenticator, EngineAdapter, EngineConnectionPolicy,
        EngineConnector, EngineEndpoint, GesangHost,
    };
    use gesang_node::{compute_sha256_hex, current_target_triple};
    use jiff::{SignedDuration, Timestamp};
    use serde_json::json;
    use tokio::{net::TcpListener, process::Command};
    use uuid::Uuid;

    #[derive(Debug)]
    struct StaticAuth {
        owner: Owner,
    }

    #[async_trait]
    impl CallerAuthenticator for StaticAuth {
        async fn authenticate(&self, bearer_token: &str) -> Result<AuthenticatedCaller, AuthError> {
            if bearer_token == "owner-upgrade-test" {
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
        async fn activate(
            &self,
            _intent: &InstanceIntent,
        ) -> gesang_core::Result<PreparationProgress> {
            Ok(PreparationProgress::ExecutionAvailable)
        }
        async fn observe(&self, _runtime: &Runtime) -> gesang_core::Result<InstanceObservation> {
            Ok(InstanceObservation::Live(Activity::Unknown))
        }
        async fn retain_until(
            &self,
            _runtime: &Runtime,
            _until: Timestamp,
        ) -> gesang_core::Result<()> {
            Ok(())
        }
        async fn stop(&self, _runtime: &Runtime) -> gesang_core::Result<()> {
            Ok(())
        }
    }

    let base = std::env::temp_dir().join(format!("gesang-upgrade-e2e-{}", Uuid::new_v4()));
    let state_dir = base.join("node-state");
    let releases_dir = base.join("releases");
    let bin_dir = base.join("bin");
    std::fs::create_dir_all(&state_dir).unwrap();
    std::fs::create_dir_all(&releases_dir).unwrap();
    std::fs::create_dir_all(&bin_dir).unwrap();

    // Locate the freshly compiled `gesang-node` binary.
    let node_bin_src = PathBuf::from(env!("CARGO_BIN_EXE_gesang-node"));
    let running_bin = bin_dir.join("gesang-node");
    std::fs::copy(&node_bin_src, &running_bin).unwrap();
    let mut perms = std::fs::metadata(&running_bin).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&running_bin, perms).unwrap();

    // Prepare a real upgraded executable artifact that reports version `9.9.9-upgrade-test`
    // in its WebSocket `hello` frame while preserving the exact same process PID via `execv`.
    let upgraded_artifact_name = "gesang-node-upgraded";
    let upgraded_artifact_path = releases_dir.join(upgraded_artifact_name);
    let upgraded_script = "#!/bin/sh\nexec python3 -c '\nimport os, sys, json, base64, socket, time\n\
state_dir = sys.argv[sys.argv.index(\"--state-dir\") + 1]\n\
creds = json.load(open(os.path.join(state_dir, \"credentials.json\")))\n\
hub = creds[\"hubUrl\"].replace(\"http://\", \"\")\n\
token = creds[\"nodeToken\"]\n\
node_os = creds[\"os\"]\n\
host, port = hub.split(\":\")\n\
sock = socket.create_connection((host, int(port)), timeout=5)\n\
key = base64.b64encode(os.urandom(16)).decode()\n\
req = \"GET /v1/nodes/connect HTTP/1.1\\r\\nHost: \" + hub + \"\\r\\nUpgrade: websocket\\r\\nConnection: Upgrade\\r\\nSec-WebSocket-Key: \" + key + \"\\r\\nSec-WebSocket-Version: 13\\r\\nAuthorization: Bearer \" + token + \"\\r\\n\\r\\n\"\n\
sock.sendall(req.encode())\n\
sock.recv(4096)\n\
payload = json.dumps({\"type\": \"hello\", \"version\": \"9.9.9-upgrade-test\", \"os\": node_os}).encode()\n\
mask = os.urandom(4)\n\
hdr = bytearray([0x81, 0x80 | len(payload)]) + mask\n\
masked = bytes(b ^ mask[i % 4] for i, b in enumerate(payload))\n\
sock.sendall(bytes(hdr) + masked)\n\
sock.recv(4096)\n\
time.sleep(5)\n\
' \"$@\"\n";
    std::fs::write(&upgraded_artifact_path, upgraded_script.as_bytes()).unwrap();
    let mut uperms = std::fs::metadata(&upgraded_artifact_path)
        .unwrap()
        .permissions();
    uperms.set_mode(0o755);
    std::fs::set_permissions(&upgraded_artifact_path, uperms).unwrap();
    let artifact_sha = compute_sha256_hex(upgraded_script.as_bytes());

    let manifest = ReleaseManifest {
        version: "9.9.9-upgrade-test".to_owned(),
        release_notes: Some("E2E execv hot-upgrade verification".to_owned()),
        android_version_code: None,
        artifacts: vec![ReleaseArtifactEntry {
            name: upgraded_artifact_name.to_owned(),
            target: Some(current_target_triple().to_owned()),
            version: "9.9.9-upgrade-test".to_owned(),
            sha256: artifact_sha,
            size_bytes: upgraded_script.len() as u64,
        }],
    };
    std::fs::write(
        releases_dir.join("manifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();

    // Start real in-process GesangHost with our release mirror.
    let db_path = base.join("hub.sqlite");
    let store = Store::open_sqlite(&db_path, PayloadKey::new([9u8; 32]))
        .await
        .unwrap();
    let identity = VerifiedIdentity {
        issuer: "https://gesang.test".to_owned(),
        subject: "owner-1".to_owned(),
    };
    let owner = store.bind_owner(&identity).await.unwrap();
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
    let auth = Arc::new(StaticAuth { owner });
    let host = GesangHost::builder(kernel, engine, auth)
        .ui_build_id("e2e-build-0001")
        .releases_dir(releases_dir)
        .build()
        .unwrap();
    let app: Router = host.router().route("/healthz", get(|| async { "ok" }));
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hub_url = format!("http://{addr}");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    // Issue enrollment token and enroll the child node.
    let http = reqwest::Client::new();
    let enroll_resp: NodeEnrollmentResponse = http
        .post(format!("{hub_url}/v1/nodes/enrollments"))
        .header("Authorization", "Bearer owner-upgrade-test")
        .json(&CreateNodeEnrollmentRequest {
            name: "upgrade-test-node".to_owned(),
            tags: vec!["e2e".to_owned()],
            ttl_secs: Some(300),
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let enroll_status = Command::new(&running_bin)
        .args([
            "enroll",
            "--hub",
            &hub_url,
            "--token",
            &enroll_resp.enrollment_token,
            "--os",
            if cfg!(target_os = "macos") {
                "macos"
            } else {
                "linux"
            },
            "--state-dir",
            state_dir.to_str().unwrap(),
        ])
        .status()
        .await
        .unwrap();
    assert!(enroll_status.success());

    // Spawn real child process `gesang-node run` and record its PID.
    let mut child = Command::new(&running_bin)
        .args([
            "run",
            "--state-dir",
            state_dir.to_str().unwrap(),
            "--adapter",
            "claude",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let original_pid = child.id().expect("child PID");

    // Wait for initial connection.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut node_id = None;
    while Instant::now() < deadline {
        let nodes: Vec<NodeRecord> = http
            .get(format!("{hub_url}/v1/nodes"))
            .header("Authorization", "Bearer owner-upgrade-test")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if let Some(n) = nodes.first()
            && n.status == gesang_api::NodeStatus::Online
        {
            node_id = Some(n.node_id);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let node_id = node_id.expect("node should come online");

    // Trigger remote hot upgrade via Hub REST API.
    let dispatch: NodeUpgradeDispatchResponse = http
        .post(format!("{hub_url}/v1/nodes/{node_id}/upgrade"))
        .header("Authorization", "Bearer owner-upgrade-test")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(dispatch.dispatched_node_ids, vec![node_id]);

    // Verify the EXACT SAME PID stayed alive, execv'd into the new artifact, and reconnected
    // reporting version `9.9.9-upgrade-test` within 5 seconds!
    let upgrade_deadline = Instant::now() + Duration::from_secs(5);
    let mut upgraded_ok = false;
    while Instant::now() < upgrade_deadline {
        let nodes: Vec<NodeRecord> = http
            .get(format!("{hub_url}/v1/nodes"))
            .header("Authorization", "Bearer owner-upgrade-test")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if let Some(n) = nodes.iter().find(|n| n.node_id == node_id)
            && n.version == "9.9.9-upgrade-test"
        {
            upgraded_ok = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    assert_eq!(
        child.try_wait().unwrap(),
        None,
        "child PID {original_pid} must stay alive across execv hot upgrade"
    );
    assert!(
        upgraded_ok,
        "node did not reconnect reporting version 9.9.9-upgrade-test within 5s"
    );
    let _ = child.kill().await;
}
