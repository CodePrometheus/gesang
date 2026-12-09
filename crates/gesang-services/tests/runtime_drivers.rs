//! Real unit and local HTTP Kubernetes mock integration tests for runtime drivers.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{
    collections::{BTreeMap, BTreeSet},
    net::SocketAddr,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use async_trait::async_trait;
use gesang_api::Agent;
use gesang_core::{
    Activity, CommandRequirements, Dispatch, EngineBridge, EnginePreparation, Error,
    ExecutionResponse, FencingCapability, InstanceIntent, InstanceObservation, InstanceProvider,
    IsolationLevel, Kernel, PayloadKey, PreparationProgress, PreviousWriter, RequiredAuthority,
    RequiredCapabilities, Result, Runtime, RuntimeClaim, RuntimePolicy, RuntimeRetirement, Store,
    VerifiedIdentity, Wake,
};
use gesang_services::{
    KubernetesRuntimeClass, KubernetesRuntimeConfig, KubernetesRuntimeProvider, LocalExecutor,
    LocalInstanceSpec, LocalInstanceState, LocalRuntimeConfig, LocalRuntimeProvider,
};
use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
};
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Shared Kernel & Engine test helpers
// ---------------------------------------------------------------------------

struct StubEngine {
    wake_active: AtomicBool,
}

impl StubEngine {
    fn new(wake_active: bool) -> Self {
        Self {
            wake_active: AtomicBool::new(wake_active),
        }
    }
}

#[async_trait]
impl EngineBridge for StubEngine {
    async fn prepare(&self, _runtime: &Runtime) -> Result<EnginePreparation> {
        Ok(EnginePreparation::Ready)
    }

    fn requirements(&self, _command: &Value) -> Result<CommandRequirements> {
        Ok(CommandRequirements {
            authority: RequiredAuthority::OwnerControl,
            scopes: Vec::new(),
        })
    }

    async fn request(&self, _runtime: &Runtime, _request_id: Uuid) -> Result<Option<Value>> {
        Ok(None)
    }

    async fn execute(&self, _dispatch: &Dispatch) -> Result<ExecutionResponse> {
        Ok(ExecutionResponse::Accepted(json!({"ok": true})))
    }

    async fn wake(&self, _runtime: &Runtime) -> Result<Wake> {
        Ok(Wake {
            active: self.wake_active.load(Ordering::SeqCst),
            at: None,
        })
    }

    async fn resume(&self, _runtime: &Runtime) -> Result<()> {
        Ok(())
    }

    async fn snapshot(&self, _runtime: &Runtime, _goal_id: &str) -> Result<Value> {
        Ok(json!({}))
    }
}

fn default_policy(required_capabilities: RequiredCapabilities) -> RuntimePolicy {
    RuntimePolicy {
        lease: SignedDuration::from_mins(5),
        delivery_lease: SignedDuration::from_mins(1),
        retry_delay: SignedDuration::from_secs(5),
        recovery_interval: SignedDuration::from_secs(30),
        required_capabilities,
    }
}

async fn open_sqlite_kernel(
    provider: Arc<dyn InstanceProvider>,
    engine: Arc<dyn EngineBridge>,
    policy: RuntimePolicy,
) -> (Kernel, Store, Uuid, PathBuf) {
    let db_path = std::env::temp_dir().join(format!("gesang-drivers-{}.db", Uuid::new_v4()));
    let store = Store::open_sqlite(&db_path, PayloadKey::new([7; 32]))
        .await
        .unwrap();
    store.migrate().await.unwrap();
    let owner = store
        .bind_owner(&VerifiedIdentity {
            issuer: "runtime-drivers-test".into(),
            subject: "user-1".into(),
        })
        .await
        .unwrap();
    let agent = store
        .ensure_agent(&owner, "agent-1", "engine-owner-1")
        .await
        .unwrap();
    let kernel = Kernel::new(store.clone(), provider, engine, policy).unwrap();
    (kernel, store, agent.id, db_path)
}

fn sample_claim(agent_id: Uuid, generation: i64, previous: Option<Runtime>) -> RuntimeClaim {
    RuntimeClaim {
        agent: Agent {
            id: agent_id,
            owner_id: Uuid::new_v4(),
            engine: "agent-1".into(),
            created_at: Timestamp::now(),
        },
        engine_owner: "engine-owner-1".into(),
        placement: Some(format!("pvc-agent-{agent_id}")),
        workspace_keys: vec![format!("ws-{agent_id}")],
        controller_id: Uuid::new_v4(),
        generation,
        expires_at: Timestamp::now() + SignedDuration::from_mins(5),
        previous,
    }
}

// ---------------------------------------------------------------------------
// Fake LocalExecutor for deterministic LocalRuntimeProvider testing
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct FakeLocalExecutor {
    instances: Mutex<BTreeMap<Uuid, (LocalInstanceSpec, LocalInstanceState)>>,
    volumes: Mutex<BTreeSet<String>>,
    retentions: Mutex<BTreeMap<Uuid, Timestamp>>,
    create_calls: AtomicUsize,
    stop_calls: AtomicUsize,
    fail_observe: AtomicBool,
}

impl FakeLocalExecutor {
    fn set_state(&self, runtime_id: Uuid, state: LocalInstanceState) {
        if let Some(entry) = self.instances.lock().unwrap().get_mut(&runtime_id) {
            entry.1 = state;
        }
    }
}

#[async_trait]
impl LocalExecutor for FakeLocalExecutor {
    async fn create(&self, spec: &LocalInstanceSpec) -> Result<()> {
        self.create_calls.fetch_add(1, Ordering::SeqCst);
        self.volumes
            .lock()
            .unwrap()
            .insert(spec.volume_name.clone());
        self.instances
            .lock()
            .unwrap()
            .insert(spec.runtime_id, (spec.clone(), LocalInstanceState::Created));
        Ok(())
    }

    async fn start(&self, runtime: &Runtime) -> Result<()> {
        let mut guard = self.instances.lock().unwrap();
        let entry = guard.get_mut(&runtime.id).ok_or(Error::RuntimeNotReady)?;
        entry.1 = LocalInstanceState::Running(Activity::Waiting);
        Ok(())
    }

    async fn observe_state(&self, runtime: &Runtime) -> Result<LocalInstanceState> {
        if self.fail_observe.load(Ordering::SeqCst) {
            return Err(Error::Uncertain("simulated observe failure".into()));
        }
        Ok(self
            .instances
            .lock()
            .unwrap()
            .get(&runtime.id)
            .map_or(LocalInstanceState::Stopped, |(_, state)| *state))
    }

    async fn retain_until(&self, runtime: &Runtime, until: Timestamp) -> Result<()> {
        let guard = self.instances.lock().unwrap();
        if !guard.contains_key(&runtime.id) {
            return Err(Error::RuntimeNotReady);
        }
        drop(guard);
        self.retentions.lock().unwrap().insert(runtime.id, until);
        Ok(())
    }

    async fn stop(&self, runtime: &Runtime) -> Result<()> {
        self.stop_calls.fetch_add(1, Ordering::SeqCst);
        if let Some(entry) = self.instances.lock().unwrap().get_mut(&runtime.id) {
            entry.1 = LocalInstanceState::Stopped;
        }
        // Persistent volume in `self.volumes` is intentionally preserved.
        Ok(())
    }

    async fn list_agent_instances(&self, agent_id: Uuid) -> Result<Vec<Runtime>> {
        let guard = self.instances.lock().unwrap();
        Ok(guard
            .values()
            .filter(|(spec, _)| spec.agent_id == agent_id)
            .map(|(spec, _)| Runtime {
                id: spec.runtime_id,
                agent_id: spec.agent_id,
                generation: spec.generation,
                locator: spec.locator.clone(),
                engine_owner: spec.engine_owner.clone(),
            })
            .collect())
    }
}

fn local_config() -> LocalRuntimeConfig {
    LocalRuntimeConfig {
        image: "ghcr.io/example/gesang-worker:v1".into(),
        command: vec!["/usr/local/bin/worker".into(), "--serve".into()],
        workspace_root: std::env::temp_dir().join("gesang-local-test"),
        service_port: 8080,
    }
}

#[tokio::test]
async fn local_provider_lifecycle_preserves_volume_and_fences_prior_writers() {
    let executor = Arc::new(FakeLocalExecutor::default());
    let provider = LocalRuntimeProvider::new(local_config(), executor.clone()).unwrap();

    let caps = provider.capabilities();
    assert_eq!(caps.isolation, IsolationLevel::ProcessNamespace);
    assert!(caps.survives_controller_restart);
    assert_eq!(
        caps.fencing,
        BTreeSet::from([FencingCapability::ProcessTermination])
    );
    assert!(caps.supports_scale_to_zero);

    let agent_id = Uuid::new_v4();
    let claim1 = sample_claim(agent_id, 1, None);
    let plan1 = provider.plan(&claim1).await.unwrap();
    let runtime1_id = Uuid::new_v4();
    let mut intent1 = InstanceIntent {
        id: runtime1_id,
        claim: claim1.clone(),
        plan: plan1,
        phase: gesang_core::InstancePhase::Allocating,
        revision: 1,
        runtime: None,
        migration_head: None,
        problem: None,
    };

    let admission1 = provider.allocate(&intent1).await.unwrap();
    assert_eq!(admission1.previous_writer, PreviousWriter::Absent);
    let runtime1 = Runtime {
        id: runtime1_id,
        agent_id,
        generation: 1,
        locator: admission1.locator.clone(),
        engine_owner: admission1.engine_owner.clone(),
    };
    intent1.runtime = Some(runtime1.clone());

    assert!(matches!(
        provider.activate(&intent1).await.unwrap(),
        PreparationProgress::ExecutionAvailable
    ));
    assert_eq!(
        provider.observe(&runtime1).await.unwrap(),
        InstanceObservation::Live(Activity::Waiting)
    );

    let retain_deadline = Timestamp::now() + SignedDuration::from_mins(10);
    provider
        .retain_until(&runtime1, retain_deadline)
        .await
        .unwrap();
    assert_eq!(
        executor.retentions.lock().unwrap().get(&runtime1_id),
        Some(&retain_deadline)
    );

    // Fencing check: while runtime1 is still Running, generation 2 must be rejected.
    let claim2 = sample_claim(agent_id, 2, Some(runtime1.clone()));
    let plan2 = provider.plan(&claim2).await.unwrap();
    let runtime2_id = Uuid::new_v4();
    let intent2 = InstanceIntent {
        id: runtime2_id,
        claim: claim2,
        plan: plan2,
        phase: gesang_core::InstancePhase::Allocating,
        revision: 1,
        runtime: None,
        migration_head: None,
        problem: None,
    };
    assert!(matches!(
        provider.allocate(&intent2).await,
        Err(Error::FencingRequired)
    ));
    assert_eq!(executor.create_calls.load(Ordering::SeqCst), 1);

    // Observation failure must also fail closed (never treated as stopped).
    executor.fail_observe.store(true, Ordering::SeqCst);
    assert_eq!(
        provider.observe(&runtime1).await.unwrap(),
        InstanceObservation::Unknown
    );
    assert!(matches!(
        provider.allocate(&intent2).await,
        Err(Error::FencingRequired)
    ));
    executor.fail_observe.store(false, Ordering::SeqCst);

    // Stop runtime1 -> volume is preserved -> generation 2 can allocate and reuse the same volume.
    provider.stop(&runtime1).await.unwrap();
    assert_eq!(
        provider.observe(&runtime1).await.unwrap(),
        InstanceObservation::Stopped
    );
    assert!(matches!(
        provider.activate(&intent1).await.unwrap(),
        PreparationProgress::Stopped(_)
    ));

    let admission2 = provider.allocate(&intent2).await.unwrap();
    assert_eq!(
        admission2.previous_writer,
        PreviousWriter::Terminated(runtime1_id)
    );
    assert_eq!(executor.volumes.lock().unwrap().len(), 1);

    // Retire generation 2.
    let retirement = RuntimeRetirement {
        id: Uuid::new_v4(),
        binding: gesang_core::AgentBinding {
            agent: intent2.claim.agent.clone(),
            engine_owner: "engine-owner-1".into(),
            placement: intent2.claim.placement.clone(),
            workspace_keys: intent2.claim.workspace_keys.clone(),
        },
        generation: 2,
        previous: Some(Runtime {
            id: runtime2_id,
            agent_id,
            generation: 2,
            locator: admission2.locator,
            engine_owner: admission2.engine_owner,
        }),
        claimant: Uuid::new_v4(),
        expires_at: Timestamp::now() + SignedDuration::from_mins(5),
    };
    provider.retire(&retirement).await.unwrap();
    assert_eq!(
        executor
            .instances
            .lock()
            .unwrap()
            .get(&runtime2_id)
            .unwrap()
            .1,
        LocalInstanceState::Stopped
    );
    executor.set_state(runtime2_id, LocalInstanceState::Stopped);
}

#[tokio::test]
async fn local_provider_integrates_with_kernel_admission_and_idle_reclaim() {
    let executor = Arc::new(FakeLocalExecutor::default());
    let provider = Arc::new(LocalRuntimeProvider::new(local_config(), executor.clone()).unwrap());
    let engine = Arc::new(StubEngine::new(false));
    let policy = default_policy(RequiredCapabilities::default());

    let (kernel, store, agent_id, db_path) =
        open_sqlite_kernel(provider.clone(), engine.clone(), policy).await;
    let kernel = kernel
        .with_idle_reclaim_after(SignedDuration::from_secs(30))
        .unwrap();

    let runtime = kernel.ensure_runtime(agent_id).await.unwrap();
    assert_eq!(
        provider.observe(&runtime).await.unwrap(),
        InstanceObservation::Live(Activity::Waiting)
    );

    // Report inactive wake and settle any pending recovery wake, then backdate idle_since.
    store
        .report_wake(
            &runtime,
            &Wake {
                active: false,
                at: None,
            },
            SignedDuration::from_secs(5),
        )
        .await
        .unwrap();
    let _ = kernel.wake_one().await.unwrap();
    let past = Timestamp::now() - SignedDuration::from_secs(120);
    let past_us = (past.as_nanosecond().div_euclid(1_000)) as i64;
    sqlx::query("UPDATE gesang_agents SET idle_since = ? WHERE id = ?")
        .bind(past_us)
        .bind(agent_id)
        .execute(store.sqlite_pool().unwrap())
        .await
        .unwrap();

    assert!(kernel.reclaim_idle_one().await.unwrap());
    assert_eq!(executor.stop_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        provider.observe(&runtime).await.unwrap(),
        InstanceObservation::Stopped
    );

    // Next wake re-allocates a fresh generation against the preserved volume.
    let resumed = kernel.ensure_runtime(agent_id).await.unwrap();
    assert_ne!(resumed.id, runtime.id);
    assert_eq!(resumed.generation, runtime.generation + 1);
    assert_eq!(executor.volumes.lock().unwrap().len(), 1);

    let _ = std::fs::remove_file(db_path);
}

// ---------------------------------------------------------------------------
// Lightweight local HTTP Kubernetes Mock API (tokio::net::TcpListener)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct K8sMockState {
    pods: Mutex<BTreeMap<String, Value>>,
    pvcs: Mutex<BTreeMap<String, Value>>,
    volume_attachments: Mutex<Vec<Value>>,
    requests: Mutex<Vec<(String, String)>>,
    force_pod_get_500: AtomicBool,
    new_pod_phase: Mutex<String>,
}

impl K8sMockState {
    fn new(initial_phase: &str) -> Self {
        Self {
            new_pod_phase: Mutex::new(initial_phase.to_owned()),
            ..Self::default()
        }
    }
}

async fn start_k8s_mock(state: Arc<K8sMockState>) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let state = state.clone();
            tokio::spawn(async move {
                handle_k8s_connection(stream, state).await;
            });
        }
    });
    addr
}

async fn handle_k8s_connection(mut stream: tokio::net::TcpStream, state: Arc<K8sMockState>) {
    let mut reader = BufReader::new(&mut stream);
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).await.unwrap_or(0) == 0 {
        return;
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_owned();
    let target = parts.next().unwrap_or("").to_owned();

    let mut content_length = 0usize;
    let mut authorized = false;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
            return;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, value)) = trimmed.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().unwrap_or(0);
            } else if name.eq_ignore_ascii_case("authorization")
                && value.trim() == "Bearer mock-k8s-token"
            {
                authorized = true;
            }
        }
    }

    let mut body = vec![0u8; content_length];
    if content_length > 0 {
        let _ = reader.read_exact(&mut body).await;
    }

    let (status, response_body) = if !authorized {
        (
            401,
            json!({"kind": "Status", "status": "Failure", "code": 401}),
        )
    } else {
        route_k8s_request(&state, &method, &target, &body)
    };

    let payload = serde_json::to_vec(&response_body).unwrap();
    let reason = match status {
        200 => "OK",
        201 => "Created",
        401 => "Unauthorized",
        404 => "Not Found",
        409 => "Conflict",
        500 => "Internal Server Error",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    );
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(&payload).await;
}

fn route_k8s_request(
    state: &K8sMockState,
    method: &str,
    target: &str,
    body: &[u8],
) -> (u16, Value) {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    state
        .requests
        .lock()
        .unwrap()
        .push((method.to_owned(), path.to_owned()));

    if path.starts_with("/api/v1/namespaces/") && path.contains("/pods") {
        let after_pods = path.split("/pods").nth(1).unwrap_or("");
        if after_pods.is_empty() {
            match method {
                "GET" => {
                    let agent_filter = query.split('&').find_map(|kv| {
                        let (k, v) = kv.split_once('=')?;
                        if k == "labelSelector" {
                            v.split_once("gesang.dev%2Fagent-id%3D")
                                .or_else(|| v.split_once("gesang.dev/agent-id="))
                                .map(|(_, id)| id.to_owned())
                        } else {
                            None
                        }
                    });
                    let pods = state.pods.lock().unwrap();
                    let items: Vec<Value> = pods
                        .values()
                        .filter(|pod| {
                            agent_filter.as_ref().is_none_or(|expected| {
                                pod["metadata"]["labels"]["gesang.dev/agent-id"].as_str()
                                    == Some(expected.as_str())
                            })
                        })
                        .cloned()
                        .collect();
                    return (
                        200,
                        json!({"apiVersion": "v1", "kind": "PodList", "items": items}),
                    );
                }
                "POST" => {
                    let mut pod: Value = serde_json::from_slice(body).unwrap();
                    let name = pod["metadata"]["name"].as_str().unwrap().to_owned();
                    let phase = state.new_pod_phase.lock().unwrap().clone();
                    pod["status"] = json!({"phase": phase});
                    let mut pods = state.pods.lock().unwrap();
                    if pods.contains_key(&name) {
                        return (409, json!({"kind": "Status", "code": 409}));
                    }
                    pods.insert(name, pod.clone());
                    return (201, pod);
                }
                _ => {}
            }
        } else if let Some(name) = after_pods.strip_prefix('/') {
            match method {
                "GET" => {
                    if state.force_pod_get_500.load(Ordering::SeqCst) {
                        return (500, json!({"kind": "Status", "code": 500}));
                    }
                    return match state.pods.lock().unwrap().get(name) {
                        Some(pod) => (200, pod.clone()),
                        None => (404, json!({"kind": "Status", "code": 404})),
                    };
                }
                "PATCH" => {
                    let patch: Value = serde_json::from_slice(body).unwrap();
                    let mut pods = state.pods.lock().unwrap();
                    let Some(pod) = pods.get_mut(name) else {
                        return (404, json!({"kind": "Status", "code": 404}));
                    };
                    if let Some(annotations) = patch["metadata"]["annotations"].as_object() {
                        if pod["metadata"]["annotations"].is_null() {
                            pod["metadata"]["annotations"] = json!({});
                        }
                        if let Some(dst) = pod["metadata"]["annotations"].as_object_mut() {
                            for (k, v) in annotations {
                                dst.insert(k.clone(), v.clone());
                            }
                        }
                    }
                    return (200, pod.clone());
                }
                "DELETE" => {
                    let mut pods = state.pods.lock().unwrap();
                    return match pods.remove(name) {
                        Some(pod) => (200, pod),
                        None => (404, json!({"kind": "Status", "code": 404})),
                    };
                }
                _ => {}
            }
        }
    }

    if path.starts_with("/api/v1/namespaces/") && path.contains("/persistentvolumeclaims") {
        let after_pvc = path.split("/persistentvolumeclaims").nth(1).unwrap_or("");
        if after_pvc.is_empty() && method == "POST" {
            let pvc: Value = serde_json::from_slice(body).unwrap();
            let name = pvc["metadata"]["name"].as_str().unwrap().to_owned();
            let mut pvcs = state.pvcs.lock().unwrap();
            if pvcs.contains_key(&name) {
                return (409, json!({"kind": "Status", "code": 409}));
            }
            pvcs.insert(name, pvc.clone());
            return (201, pvc);
        } else if let Some(name) = after_pvc.strip_prefix('/')
            && method == "GET"
        {
            return match state.pvcs.lock().unwrap().get(name) {
                Some(pvc) => (200, pvc.clone()),
                None => (404, json!({"kind": "Status", "code": 404})),
            };
        }
    }

    if path == "/apis/storage.k8s.io/v1/volumeattachments" && method == "GET" {
        let items = state.volume_attachments.lock().unwrap().clone();
        return (
            200,
            json!({
                "apiVersion": "storage.k8s.io/v1",
                "kind": "VolumeAttachmentList",
                "items": items
            }),
        );
    }

    (404, json!({"kind": "Status", "code": 404}))
}

fn k8s_config(addr: SocketAddr, runtime_class: KubernetesRuntimeClass) -> KubernetesRuntimeConfig {
    KubernetesRuntimeConfig {
        api_server: format!("http://{addr}"),
        namespace: "gesang-agents".into(),
        bearer_token: "mock-k8s-token".into(),
        ca_pem: None,
        runtime_class,
        image: "ghcr.io/example/gesang-worker:v1".into(),
        command: vec!["/usr/local/bin/worker".into()],
        storage_class_name: Some("fast-rwo-pod".into()),
        pvc_size: "10Gi".into(),
        service_port: 8080,
        request_timeout_ms: 5_000,
    }
}

#[test]
fn kubernetes_runtime_classes_declare_exact_capabilities() {
    let native = KubernetesRuntimeClass::NativeLinux {
        runtime_class: None,
        user_namespaces: true,
    }
    .capabilities();
    assert_eq!(native.isolation, IsolationLevel::ProcessNamespace);
    assert!(native.survives_controller_restart);
    assert!(native.supports_scale_to_zero);
    assert_eq!(
        native.fencing,
        BTreeSet::from([
            FencingCapability::ProcessTermination,
            FencingCapability::StorageRevocation,
        ])
    );

    let gvisor = KubernetesRuntimeClass::GVisor {
        runtime_class: "gvisor".into(),
    }
    .capabilities();
    assert_eq!(gvisor.isolation, IsolationLevel::UserSpaceKernel);
    assert!(!gvisor.survives_controller_restart);
    assert!(gvisor.supports_scale_to_zero);

    for micro_vm in [
        KubernetesRuntimeClass::KataMicroVm {
            runtime_class: "kata-clh".into(),
        },
        KubernetesRuntimeClass::NitroSandbox {
            runtime_class: "nitro".into(),
        },
    ] {
        let caps = micro_vm.capabilities();
        assert_eq!(caps.isolation, IsolationLevel::HardwareMicroVm);
        assert!(caps.survives_controller_restart);
        assert!(caps.supports_scale_to_zero);
    }
}

#[tokio::test]
async fn kernel_rejects_gvisor_fail_closed_when_restart_survival_required() {
    let state = Arc::new(K8sMockState::new("Running"));
    let addr = start_k8s_mock(state.clone()).await;
    let provider = Arc::new(
        KubernetesRuntimeProvider::new(k8s_config(
            addr,
            KubernetesRuntimeClass::GVisor {
                runtime_class: "gvisor".into(),
            },
        ))
        .unwrap(),
    );
    let engine = Arc::new(StubEngine::new(false));
    let policy = default_policy(RequiredCapabilities {
        requires_controller_restart_survival: true,
        ..RequiredCapabilities::default()
    });

    let db_path = std::env::temp_dir().join(format!("gesang-drivers-{}.db", Uuid::new_v4()));
    let store = Store::open_sqlite(&db_path, PayloadKey::new([7; 32]))
        .await
        .unwrap();
    store.migrate().await.unwrap();
    let err = Kernel::new(store, provider, engine, policy).unwrap_err();
    assert!(matches!(err, Error::UnsupportedCapabilities(_)));
    // Fail-closed before plan or allocate touches the Kubernetes API.
    assert!(state.requests.lock().unwrap().is_empty());

    let _ = std::fs::remove_file(db_path);
}

#[tokio::test]
async fn kubernetes_fencing_rejects_live_pod_and_api_500_and_supports_storage_revocation() {
    let state = Arc::new(K8sMockState::new("Running"));
    let addr = start_k8s_mock(state.clone()).await;
    let provider = KubernetesRuntimeProvider::new(k8s_config(
        addr,
        KubernetesRuntimeClass::KataMicroVm {
            runtime_class: "kata-clh".into(),
        },
    ))
    .unwrap();

    let agent_id = Uuid::new_v4();
    let prev_id = Uuid::new_v4();
    let prev_runtime = Runtime {
        id: prev_id,
        agent_id,
        generation: 1,
        locator: format!("http://gesang-{prev_id}.gesang-agents.svc.cluster.local:8080"),
        engine_owner: "engine-owner-1".into(),
    };
    state.pods.lock().unwrap().insert(
        format!("gesang-{prev_id}"),
        json!({
            "apiVersion": "v1",
            "kind": "Pod",
            "metadata": {
                "name": format!("gesang-{prev_id}"),
                "labels": {
                    "gesang.dev/agent-id": agent_id.to_string(),
                    "gesang.dev/generation": "1",
                    "gesang.dev/runtime-id": prev_id.to_string(),
                }
            },
            "status": {"phase": "Running"}
        }),
    );

    let claim = sample_claim(agent_id, 2, Some(prev_runtime.clone()));
    let plan = provider.plan(&claim).await.unwrap();
    let new_id = Uuid::new_v4();
    let intent = InstanceIntent {
        id: new_id,
        claim,
        plan,
        phase: gesang_core::InstancePhase::Allocating,
        revision: 1,
        runtime: None,
        migration_head: None,
        problem: None,
    };

    // 1. Previous Pod is still Running without VolumeAttachment revocation -> FencingRequired.
    assert!(matches!(
        provider.allocate(&intent).await,
        Err(Error::FencingRequired)
    ));
    assert!(
        !state
            .pods
            .lock()
            .unwrap()
            .contains_key(&format!("gesang-{new_id}"))
    );

    // 2. API 500 on previous Pod GET -> FencingRequired; observe -> Unknown (never Stopped).
    state.force_pod_get_500.store(true, Ordering::SeqCst);
    assert!(matches!(
        provider.allocate(&intent).await,
        Err(Error::FencingRequired)
    ));
    assert_eq!(
        provider.observe(&prev_runtime).await.unwrap(),
        InstanceObservation::Unknown
    );
    state.force_pod_get_500.store(false, Ordering::SeqCst);

    // 3. VolumeAttachment reports detached (`attached: false`) -> StorageRevocation fencing succeeds.
    state.volume_attachments.lock().unwrap().push(json!({
        "status": {"attached": false}
    }));
    let admission = provider.allocate(&intent).await.unwrap();
    assert_eq!(
        admission.previous_writer,
        PreviousWriter::StorageRevoked(prev_id)
    );
    assert!(
        state
            .pods
            .lock()
            .unwrap()
            .contains_key(&format!("gesang-{new_id}"))
    );
}

#[tokio::test]
async fn kubernetes_scale_to_zero_preserves_pvc_and_reattaches_same_pvc() {
    let state = Arc::new(K8sMockState::new("Pending"));
    let addr = start_k8s_mock(state.clone()).await;
    let provider = KubernetesRuntimeProvider::new(k8s_config(
        addr,
        KubernetesRuntimeClass::NativeLinux {
            runtime_class: Some("runc-userns".into()),
            user_namespaces: true,
        },
    ))
    .unwrap();

    let agent_id = Uuid::new_v4();
    let claim1 = sample_claim(agent_id, 1, None);
    let plan1 = provider.plan(&claim1).await.unwrap();
    let runtime1_id = Uuid::new_v4();
    let mut intent1 = InstanceIntent {
        id: runtime1_id,
        claim: claim1,
        plan: plan1,
        phase: gesang_core::InstancePhase::Allocating,
        revision: 1,
        runtime: None,
        migration_head: None,
        problem: None,
    };

    let admission1 = provider.allocate(&intent1).await.unwrap();
    let runtime1 = Runtime {
        id: runtime1_id,
        agent_id,
        generation: 1,
        locator: admission1.locator,
        engine_owner: admission1.engine_owner,
    };
    intent1.runtime = Some(runtime1.clone());

    // Verify ReadWriteOncePod PVC and Pod spec fields.
    let pvc_name = format!("pvc-agent-{agent_id}");
    {
        let pvcs = state.pvcs.lock().unwrap();
        let pvc = pvcs.get(&pvc_name).expect("PVC should be created");
        assert_eq!(pvc["spec"]["accessModes"], json!(["ReadWriteOncePod"]));

        let pods = state.pods.lock().unwrap();
        let pod1 = pods.get(&format!("gesang-{runtime1_id}")).unwrap();
        assert_eq!(pod1["spec"]["runtimeClassName"], json!("runc-userns"));
        assert_eq!(pod1["spec"]["hostUsers"], json!(false));
        assert_eq!(
            pod1["spec"]["volumes"][0]["persistentVolumeClaim"]["claimName"],
            json!(pvc_name)
        );
    }

    // Activate: Pending -> Running -> ExecutionAvailable.
    assert!(matches!(
        provider.activate(&intent1).await.unwrap(),
        PreparationProgress::Pending
    ));
    state
        .pods
        .lock()
        .unwrap()
        .get_mut(&format!("gesang-{runtime1_id}"))
        .unwrap()["status"] = json!({"phase": "Running"});
    assert!(matches!(
        provider.activate(&intent1).await.unwrap(),
        PreparationProgress::ExecutionAvailable
    ));
    assert_eq!(
        provider.observe(&runtime1).await.unwrap(),
        InstanceObservation::Live(Activity::Waiting)
    );

    // Retain until updates annotation.
    let until = Timestamp::now() + SignedDuration::from_mins(15);
    provider.retain_until(&runtime1, until).await.unwrap();
    assert_eq!(
        state.pods.lock().unwrap()[&format!("gesang-{runtime1_id}")]["metadata"]["annotations"]["gesang.dev/retain-until"],
        json!(until.to_string())
    );

    // Stop deletes Pod while preserving the ReadWriteOncePod PVC.
    provider.stop(&runtime1).await.unwrap();
    assert_eq!(
        provider.observe(&runtime1).await.unwrap(),
        InstanceObservation::Stopped
    );
    assert!(state.pvcs.lock().unwrap().contains_key(&pvc_name));

    // Generation 2 reattaches the exact same PVC.
    *state.new_pod_phase.lock().unwrap() = "Running".into();
    let claim2 = sample_claim(agent_id, 2, Some(runtime1));
    let plan2 = provider.plan(&claim2).await.unwrap();
    let runtime2_id = Uuid::new_v4();
    let intent2 = InstanceIntent {
        id: runtime2_id,
        claim: claim2,
        plan: plan2,
        phase: gesang_core::InstancePhase::Allocating,
        revision: 1,
        runtime: None,
        migration_head: None,
        problem: None,
    };
    let admission2 = provider.allocate(&intent2).await.unwrap();
    assert_eq!(
        admission2.previous_writer,
        PreviousWriter::Terminated(runtime1_id)
    );
    assert_eq!(
        state.pods.lock().unwrap()[&format!("gesang-{runtime2_id}")]["spec"]["volumes"][0]["persistentVolumeClaim"]
            ["claimName"],
        json!(pvc_name)
    );
    assert_eq!(state.pvcs.lock().unwrap().len(), 1);

    // Retire generation 2 removes remaining Pod.
    let retirement = RuntimeRetirement {
        id: Uuid::new_v4(),
        binding: gesang_core::AgentBinding {
            agent: intent2.claim.agent.clone(),
            engine_owner: "engine-owner-1".into(),
            placement: intent2.claim.placement.clone(),
            workspace_keys: intent2.claim.workspace_keys.clone(),
        },
        generation: 2,
        previous: Some(Runtime {
            id: runtime2_id,
            agent_id,
            generation: 2,
            locator: admission2.locator,
            engine_owner: admission2.engine_owner,
        }),
        claimant: Uuid::new_v4(),
        expires_at: Timestamp::now() + SignedDuration::from_mins(5),
    };
    provider.retire(&retirement).await.unwrap();
    assert!(state.pods.lock().unwrap().is_empty());
}

#[test]
fn kubernetes_validate_rejects_unsafe_namespace() {
    for bad in [
        "",
        " ",
        "default/other",
        "default?x=1",
        "default#frag",
        "..",
    ] {
        let mut config = k8s_config(
            "127.0.0.1:8080".parse().unwrap(),
            KubernetesRuntimeClass::NativeLinux {
                runtime_class: None,
                user_namespaces: true,
            },
        );
        config.namespace = bad.into();
        assert!(
            config.validate().is_err(),
            "expected namespace '{bad}' to be rejected"
        );
    }
}
