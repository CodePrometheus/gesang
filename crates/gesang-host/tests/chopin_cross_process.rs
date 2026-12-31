//! Real Rust <-> Node cross-process integration test over `/engine/v1/*` and `/internal/v1/*`.
//!
//! Run with:
//! `GESANG_TEST_CHOPIN_DIR=/path/to/built/runtime cargo test -p gesang-host --test chopin_cross_process -- --ignored --nocapture`
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{
    collections::BTreeSet,
    num::{NonZeroU64, NonZeroUsize},
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use async_trait::async_trait;
use axum::body::Body;
use gesang_api::{
    CapabilityScope, CommandAuthorization, EngineSseEvent, GoalCommand, GoalGrant, GrantSelection,
    PermissionMode,
};
use gesang_core::{
    Activity, Admission, AgentBinding, Dispatch, ExecutionResponse, FencingCapability,
    InstanceIntent, InstanceObservation, InstancePhase, InstancePlan, InstanceProvider,
    InstancePurpose, IsolationLevel, Kernel, PayloadKey, PreparationProgress, PreviousWriter,
    RequiredCapabilities, Runtime, RuntimeCapabilities, RuntimePolicy, Store, VerifiedIdentity,
};
use gesang_host::{
    AuthError, AuthenticatedCaller, CallerAuthenticator, ControlKey, ControlPlane, ControlPolicy,
    EngineAdapter, EngineConnectionPolicy, EngineConnector, EngineEndpoint, ExecutionAction,
    GesangHost,
};
use jiff::SignedDuration;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt as _, BufReader},
    process::{Child, Command},
};
use tower::ServiceExt as _;
use uuid::Uuid;
use zeroize::Zeroizing;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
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

struct LiveEndpointConnector {
    endpoint: EngineEndpoint,
}

#[async_trait]
impl EngineConnector for LiveEndpointConnector {
    async fn connect(&self, _: &Runtime) -> gesang_core::Result<EngineEndpoint> {
        Ok(self.endpoint.clone())
    }
}

struct StaticLocatorProvider {
    locator: String,
    engine_owner: String,
}

#[async_trait]
impl InstanceProvider for StaticLocatorProvider {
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
            provider: "cross-process-fixture".into(),
            schema_version: 1,
            definition: json!({}),
        })
    }

    async fn allocate(&self, intent: &InstanceIntent) -> gesang_core::Result<Admission> {
        Ok(Admission {
            runtime_id: intent.id,
            locator: self.locator.clone(),
            engine_owner: self.engine_owner.clone(),
            previous_writer: PreviousWriter::Absent,
        })
    }

    async fn activate(&self, _: &InstanceIntent) -> gesang_core::Result<PreparationProgress> {
        Ok(PreparationProgress::ExecutionAvailable)
    }

    async fn observe(&self, _: &Runtime) -> gesang_core::Result<InstanceObservation> {
        Ok(InstanceObservation::Live(Activity::Unknown))
    }

    async fn retain_until(&self, _: &Runtime, _: jiff::Timestamp) -> gesang_core::Result<()> {
        Ok(())
    }

    async fn stop(&self, _: &Runtime) -> gesang_core::Result<()> {
        Ok(())
    }
}

const NODE_BOOTSTRAP: &str = r#"
import { randomBytes } from "node:crypto";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

const [runtimeDir, workRoot, controlUrl, agentId, epochRaw, owner, controlToken, launchToken, initFlag] = process.argv.slice(1);
const epoch = Number(epochRaw);

const toUrl = (rel) => pathToFileURL(join(runtimeDir, rel)).href;
const { openCloudRuntime } = await import(toUrl("apps/tui/dist/cloud.js"));
const { Vault } = await import(toUrl("apps/tui/dist/vault.js"));
const { initializeEncryptedStore } = await import(toUrl("packages/harness-pi/dist/index.js"));
const { createModels } = await import(toUrl("apps/tui/node_modules/@earendil-works/pi-ai/dist/index.js"));
const { fauxAssistantMessage, fauxProvider } = await import(toUrl("apps/tui/node_modules/@earendil-works/pi-ai/dist/providers/faux.js"));
const nativeModule = join(runtimeDir, "packages/harness-pi/native/chopin-storage.node");

const volume = join(workRoot, "volume");
const home = join(workRoot, "home");
const keyPath = join(workRoot, "service.key");
await mkdir(volume, { recursive: true });
await mkdir(home, { recursive: true });

let key;
if (initFlag === "init") {
  key = randomBytes(32);
  await writeFile(keyPath, key);
  const vault = await Vault.initialize(volume, home, key, async () => {});
  await initializeEncryptedStore({ ...vault.store, queueCapacity: 8, nativeModule, verifyCreation: async () => {} });
  vault.store.key.fill(0);
  await vault.close();
} else {
  key = Buffer.from(await readFile(keyPath));
}

const faux = fauxProvider({ models: [{ id: "worker" }] });
faux.setResponses([fauxAssistantMessage("Cross-process reply.")]);
const models = createModels({ authContext: { env: async () => undefined, fileExists: async () => false } });
models.setProvider(faux.provider);

const runtime = await openCloudRuntime(
  {
    version: 1,
    purpose: "execution",
    keySource: "provided",
    volume,
    home,
    control: { url: controlUrl, agentId, epoch, owner },
    jobs: {
      transport: { url: controlUrl, scopeId: agentId },
      domain: agentId,
      cwd: workRoot,
      policyRevision: "cross-process-test",
      inheritEnv: false,
      policy: { pollAfterMs: 50, outputPageBytes: 4096, scanPageSize: 16, output: { maxBytes: 4096, maxLines: 100 } },
    },
    storage: { queueCapacity: 8, nativeModule },
    server: { hostname: "127.0.0.1", port: 0 },
    defaultModel: { provider: faux.provider.id, modelId: "worker" },
    reviewModel: { provider: faux.provider.id, modelId: "worker" },
    allowClientMcp: false,
    rsi: { enabled: true, intervalMs: 60_000, initialDelayMs: 600_000, busyRetryMs: 50 },
    goalRetryAfterMs: 500,
    vaultSyncMs: 60_000,
  },
  { controlToken, jobToken: controlToken, launchToken, serviceKey: Buffer.from(key) },
  {
    models: async () => models,
    review: async () => ({ kind: "wait", reason: "awaiting owner review" }),
    rsi: { run: async () => {} },
    report: (err) => console.error("cloud-report:", err),
  },
);

process.stdout.write(JSON.stringify({ port: runtime.server.port, bootId: runtime.engineHttp.bootId }) + "\n");

let closing = false;
const stop = async () => {
  if (closing) return;
  closing = true;
  await runtime.close();
  key.fill(0);
  process.exit(0);
};
process.on("SIGTERM", () => { void stop(); });
process.on("SIGINT", () => { void stop(); });
"#;

struct CloudSpawnConfig<'a> {
    runtime_dir: &'a Path,
    work_root: &'a Path,
    control_url: &'a str,
    agent_id: Uuid,
    epoch: i64,
    owner: &'a str,
    control_token: &'a str,
    launch_token: &'a str,
    init: bool,
}

async fn spawn_cloud(cfg: CloudSpawnConfig<'_>) -> (Child, u16, String) {
    let mut child = Command::new("node")
        .args([
            "--input-type=module",
            "-e",
            NODE_BOOTSTRAP,
            &cfg.runtime_dir.to_string_lossy(),
            &cfg.work_root.to_string_lossy(),
            cfg.control_url,
            &cfg.agent_id.to_string(),
            &cfg.epoch.to_string(),
            cfg.owner,
            cfg.control_token,
            cfg.launch_token,
            if cfg.init { "init" } else { "reopen" },
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn node runtime");

    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let stderr_task = tokio::spawn(async move {
        use tokio::io::AsyncReadExt as _;
        let mut buf = Vec::new();
        let mut stderr = stderr;
        let _ = stderr.read_to_end(&mut buf).await;
        String::from_utf8_lossy(&buf).into_owned()
    });
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    let read_res = tokio::time::timeout(Duration::from_secs(20), reader.read_line(&mut line)).await;
    if read_res.is_err() || line.trim().is_empty() {
        let _ = child.kill().await;
        let err_out = stderr_task.await.unwrap_or_default();
        panic!(
            "cloud runtime failed to start (read={read_res:?}, line={line:?}, stderr={err_out})"
        );
    }
    read_res
        .unwrap()
        .expect("failed reading cloud runtime stdout");
    let info: Value = serde_json::from_str(line.trim()).unwrap_or_else(|err| {
        panic!("invalid startup line `{line}`: {err}");
    });
    let port = info["port"].as_u64().unwrap() as u16;
    let boot_id = info["bootId"].as_str().unwrap().to_owned();
    (child, port, boot_id)
}

async fn stop_cloud(mut child: Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        let _ = std::process::Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status();
    }
    let _ = tokio::time::timeout(Duration::from_secs(10), child.wait()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires GESANG_TEST_CHOPIN_DIR pointing to a built execution runtime checkout"]
async fn rust_host_and_node_cloud_thin_bridge_cross_process_e2e() {
    let runtime_dir = PathBuf::from(
        std::env::var("GESANG_TEST_CHOPIN_DIR").expect("GESANG_TEST_CHOPIN_DIR is required"),
    );
    let _ = rustls::crypto::ring::default_provider().install_default();
    let tmp = TempDir::new("gesang-xproc");
    let db_path = tmp.path.join("platform.sqlite");
    let cloud_root = tmp.path.join("cloud");
    std::fs::create_dir_all(&cloud_root).unwrap();

    let store = Store::open_sqlite(&db_path, PayloadKey::new([21_u8; 32]))
        .await
        .unwrap();
    let owner = store
        .bind_owner(&VerifiedIdentity {
            issuer: "local".into(),
            subject: "xproc-owner".into(),
        })
        .await
        .unwrap();
    let agent = store
        .ensure_agent(&owner, "chopin", "xproc-owner")
        .await
        .unwrap();
    store
        .bind_placement(&owner, agent.id, &[format!("ws:{}", agent.id)], "xproc-vol")
        .await
        .unwrap();

    let control_key = Arc::new(ControlKey::new([31_u8; 32]));
    let control_router = ControlPlane::new(
        store.clone(),
        control_key.clone(),
        Arc::new(AllowPolicy),
        SignedDuration::from_secs(5),
    )
    .unwrap()
    .router(NonZeroUsize::new(256 * 1024).unwrap());

    let control_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let control_addr = control_listener.local_addr().unwrap();
    let control_url = format!("http://{control_addr}/");
    let control_server = tokio::spawn(async move {
        axum::serve(control_listener, control_router).await.unwrap();
    });

    // Provision runtime in SQLite and spawn first Node cloud process.
    let claim = store
        .claim_runtime(agent.id, Uuid::new_v4(), SignedDuration::from_secs(60))
        .await
        .unwrap();
    let planned = store
        .begin_instance(
            &claim,
            &InstancePlan {
                purpose: InstancePurpose::Execution,
                provider: "cross-process-fixture".into(),
                schema_version: 1,
                definition: json!({}),
            },
        )
        .await
        .unwrap();
    let launch_token = format!("launch-{}", Uuid::new_v4());
    let temp_runtime = Runtime {
        id: planned.id,
        agent_id: agent.id,
        generation: claim.generation,
        locator: "http://127.0.0.1:1".into(),
        engine_owner: "xproc-owner".into(),
    };
    let control_token = control_key.issue(&temp_runtime).unwrap();

    let (child1, port1, boot_id1) = spawn_cloud(CloudSpawnConfig {
        runtime_dir: &runtime_dir,
        work_root: &cloud_root,
        control_url: &control_url,
        agent_id: agent.id,
        epoch: claim.generation,
        owner: "xproc-owner",
        control_token: control_token.expose(),
        launch_token: &launch_token,
        init: true,
    })
    .await;
    let base_url1 = format!("http://127.0.0.1:{port1}");

    let intent = store
        .admit_instance(
            &planned,
            &Admission {
                runtime_id: planned.id,
                locator: base_url1.clone(),
                engine_owner: "xproc-owner".into(),
                previous_writer: PreviousWriter::Absent,
            },
        )
        .await
        .unwrap();
    let intent = store
        .transition_instance(&intent, InstancePhase::Unlocking)
        .await
        .unwrap();
    let intent = store
        .transition_instance(&intent, InstancePhase::Ready)
        .await
        .unwrap();
    let runtime1 = intent.runtime.clone().unwrap();

    // 1. Verify missing/wrong bearer token returns 401 on real Node process.
    let raw_http = reqwest::Client::new();
    assert_eq!(
        raw_http
            .get(format!("{base_url1}/engine/v1/health"))
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        raw_http
            .get(format!("{base_url1}/engine/v1/health"))
            .bearer_auth("wrong-token")
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::UNAUTHORIZED
    );

    let adapter1 = Arc::new(
        EngineAdapter::new(
            store.clone(),
            Arc::new(LiveEndpointConnector {
                endpoint: EngineEndpoint {
                    base_url: base_url1.clone(),
                    launch_token: Zeroizing::new(launch_token.clone()),
                },
            }),
            EngineConnectionPolicy {
                operation_timeout: Duration::from_secs(10),
                idle_timeout: Duration::from_secs(30),
            },
        )
        .unwrap(),
    );

    // 2. Verify /engine/v1/health and /engine/v1/resume via Rust adapter.
    let health1 = adapter1.health(&runtime1).await.unwrap();
    assert!(health1.ok);
    assert_eq!(health1.protocol_version, 1);
    assert_eq!(health1.boot_id, boot_id1);
    gesang_core::EngineBridge::resume(&*adapter1, &runtime1)
        .await
        .unwrap();

    // 3. Create an active Task grant and verify RSI summary & omitted-grant action="rsi" lifecycle
    //    while foreground is idle so denials prove real authority enforcement, not busy state.
    let task_grant = store
        .select_grant(
            &owner,
            agent.id,
            &GrantSelection {
                mode: PermissionMode::FullAccess,
                scopes: Vec::new(),
            },
        )
        .await
        .unwrap();
    let kernel1 = Arc::new(
        Kernel::new(
            store.clone(),
            Arc::new(StaticLocatorProvider {
                locator: base_url1.clone(),
                engine_owner: "xproc-owner".into(),
            }),
            adapter1.clone(),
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
        kernel1,
        adapter1.clone(),
        Arc::new(StaticAuth {
            token: "owner-tok".into(),
            owner: owner.clone(),
        }),
    )
    .build()
    .unwrap()
    .router();

    let summary = adapter1.rsi_summary(&runtime1).await.unwrap();
    assert!(summary.enabled);

    // (a) With only Task grant active (no Improvement grant), evolve MUST be denied by authority.
    let denied1 = adapter1.trigger_rsi_evolve(&runtime1).await.unwrap();
    assert!(!denied1.started);
    assert_ne!(denied1.reason.as_deref(), Some("foreground_busy"));
    assert_ne!(denied1.reason.as_deref(), Some("already_running"));

    // (b) Grant Improvement via PUT /v1/agents/{agent_id}/improvement-grant -> evolve starts.
    let imp_resp = host_router
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("PUT")
                .uri(format!("/v1/agents/{}/improvement-grant", agent.id))
                .header(axum::http::header::AUTHORIZATION, "Bearer owner-tok")
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"mode":"full_access","scopes":[]}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(imp_resp.status(), axum::http::StatusCode::OK);
    let imp_grant: Value = serde_json::from_slice(
        &axum::body::to_bytes(imp_resp.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    let imp_grant_id = imp_grant["id"].as_str().unwrap().to_owned();

    let allowed = adapter1.trigger_rsi_evolve(&runtime1).await.unwrap();
    assert!(allowed.started, "expected evolve to start: {allowed:?}");

    // (c) Revoke Improvement via DELETE -> evolve denied again immediately by authority.
    let rev_resp = host_router
        .oneshot(
            axum::http::Request::builder()
                .method("DELETE")
                .uri(format!(
                    "/v1/agents/{}/improvement-grant/{imp_grant_id}",
                    agent.id
                ))
                .header(axum::http::header::AUTHORIZATION, "Bearer owner-tok")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(rev_resp.status(), axum::http::StatusCode::NO_CONTENT);
    let denied2 = adapter1.trigger_rsi_evolve(&runtime1).await.unwrap();
    assert!(!denied2.started);
    assert_ne!(denied2.reason.as_deref(), Some("foreground_busy"));
    assert_ne!(denied2.reason.as_deref(), Some("already_running"));

    // 4. Open a live SSE stream, submit a real goal under the Task grant, verify live delivery,
    //    persistence via GET /engine/v1/goals, and replay via Last-Event-ID: <bootId1>:0.
    let mut live_stream = adapter1
        .observe_events(&runtime1, None, None, None)
        .await
        .unwrap();
    let req_id = Uuid::new_v4();
    let dispatch = Dispatch {
        runtime: runtime1.clone(),
        request_id: req_id,
        authorization: CommandAuthorization::Grant {
            id: task_grant.id,
            version: task_grant.version,
        },
        command: serde_json::to_value(GoalCommand::submit(
            "Say hello cross-process".into(),
            vec![],
            GoalGrant {
                id: task_grant.id.to_string(),
                version: task_grant.version as u64,
            },
        ))
        .unwrap(),
    };
    let exec_resp = gesang_core::EngineBridge::execute(&*adapter1, &dispatch)
        .await
        .unwrap();
    assert!(matches!(exec_resp, ExecutionResponse::Accepted(_)));

    let live_event = tokio::time::timeout(Duration::from_secs(5), live_stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(
        live_event
            .id
            .as_deref()
            .is_some_and(|id| id.starts_with(&format!("{boot_id1}:")))
    );
    drop(live_stream);

    let page = adapter1
        .goals(&runtime1, NonZeroU64::new(10).unwrap(), None)
        .await
        .unwrap();
    assert!(page.goals.iter().any(|g| g.goal_id == req_id.to_string()));

    let mut replay_stream = adapter1
        .observe_events(&runtime1, Some(&format!("{boot_id1}:0")), None, None)
        .await
        .unwrap();
    let replayed = tokio::time::timeout(Duration::from_secs(5), replay_stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(
        replayed
            .id
            .as_deref()
            .is_some_and(|id| id.starts_with(&format!("{boot_id1}:")))
    );
    drop(replay_stream);

    // 6. Real process restart over the SAME encrypted SQLite volume -> new bootId & SSE reset!
    stop_cloud(child1).await;

    let (child2, port2, boot_id2) = spawn_cloud(CloudSpawnConfig {
        runtime_dir: &runtime_dir,
        work_root: &cloud_root,
        control_url: &control_url,
        agent_id: agent.id,
        epoch: claim.generation,
        owner: "xproc-owner",
        control_token: control_token.expose(),
        launch_token: &launch_token,
        init: false,
    })
    .await;
    assert_ne!(boot_id1, boot_id2);
    let base_url2 = format!("http://127.0.0.1:{port2}");

    let adapter2 = Arc::new(
        EngineAdapter::new(
            store.clone(),
            Arc::new(LiveEndpointConnector {
                endpoint: EngineEndpoint {
                    base_url: base_url2,
                    launch_token: Zeroizing::new(launch_token),
                },
            }),
            EngineConnectionPolicy {
                operation_timeout: Duration::from_secs(10),
                idle_timeout: Duration::from_secs(30),
            },
        )
        .unwrap(),
    );

    let mut reset_stream = adapter2
        .observe_events(&runtime1, Some(&format!("{boot_id1}:1")), None, None)
        .await
        .unwrap();
    let reset_frame = tokio::time::timeout(Duration::from_secs(5), reset_stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(reset_frame.id, None);
    match reset_frame.event {
        EngineSseEvent::Reset(reset) => assert_eq!(reset.boot_id, boot_id2),
        other => panic!("expected reset event after restart, got {other:?}"),
    }

    // Persisted goal survives process restart.
    let goals_after = adapter2
        .goals(&runtime1, NonZeroU64::new(10).unwrap(), None)
        .await
        .unwrap();
    assert!(
        goals_after
            .goals
            .iter()
            .any(|g| g.goal_id == req_id.to_string())
    );

    stop_cloud(child2).await;
    control_server.abort();
}
