//! Direct single-host execution process driver, per-instance credentials, and internal policy adapters.

use std::{
    collections::{BTreeSet, HashMap},
    fs,
    num::{NonZeroU64, NonZeroUsize},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chopin_job_broker::{
    Caller, ControlClient, Credential, Error as JobError, HttpWorkerTransport, JobId,
    Request as JobRequest, TransportPolicy, WorkerDirectory, WorkerEndpoint, WorkerObservation,
    WorkerTransport,
};
use gesang_api::CapabilityScope;
use gesang_core::{
    Activity, Admission, AgentBinding, AnchorHead, CoordinationTransaction, Custody,
    Error as CoreError, FencingCapability, Initialization, InitializationRequest,
    InitializationState, InstanceIntent, InstanceObservation, InstancePlan, InstanceProvider,
    InstancePurpose, InstanceRecord, IsolationLevel, Owner, PreparationProgress, PreviousWriter,
    Result as CoreResult, Runtime, RuntimeCapabilities, RuntimeClaim, Store,
};
use gesang_host::{
    ControlKey, ControlPolicy, ExecutionAction, JobControlKey, TransactionalJobPolicy,
};
use hkdf::Hkdf;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncBufReadExt as _, AsyncReadExt as _, BufReader},
    process::{Child, Command},
    sync::Mutex as AsyncMutex,
};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    config::{ProcessDriverConfig, WorkerConfig, is_loopback_http, read_secret_file},
    error::CliError,
};

/// Subkeys derived via HKDF-SHA256 from the deployment control root key.
///
/// The root key never leaves the control plane or enters child process environments.
#[derive(Debug)]
pub struct DerivedInternalKeys {
    /// Signs per-instance control-plane bearer tokens.
    pub control_key: [u8; 32],
    /// Encrypts per-agent vault keys stored in custody.
    pub custody_key: [u8; 32],
    /// Signs per-instance command broker caller tokens.
    pub job_control_key: [u8; 32],
    /// Encrypts brokered job payloads and output chunks in SQLite.
    pub job_ledger_key: [u8; 32],
}

/// Derives domain-separated internal subkeys from the 32-byte deployment control root key.
pub fn derive_internal_keys(root: &[u8; 32]) -> DerivedInternalKeys {
    let hk = Hkdf::<Sha256>::new(None, root);
    let expand = |info: &[u8]| -> [u8; 32] {
        let mut out = [0_u8; 32];
        #[allow(clippy::expect_used)]
        hk.expand(info, &mut out)
            .expect("32-byte HKDF-SHA256 output length is always valid");
        out
    };
    DerivedInternalKeys {
        control_key: expand(b"gesang:control-key:v1"),
        custody_key: expand(b"gesang:custody-key:v1"),
        job_control_key: expand(b"gesang:job-control-key:v1"),
        job_ledger_key: expand(b"gesang:job-ledger-key:v1"),
    }
}

type RuntimeKey = (Uuid, Uuid, i64);
type LaunchEntry = (Option<String>, Zeroizing<String>);

/// Per-runtime endpoint and launch bearer token registry keyed by `(agent_id, runtime_id, generation)`.
#[derive(Clone, Debug, Default)]
pub struct LaunchTokenRegistry {
    entries: Arc<Mutex<HashMap<RuntimeKey, LaunchEntry>>>,
}

impl LaunchTokenRegistry {
    /// Records the random launch token issued for one specific runtime generation.
    pub fn insert(
        &self,
        agent_id: Uuid,
        runtime_id: Uuid,
        generation: i64,
        token: Zeroizing<String>,
    ) {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert((agent_id, runtime_id, generation), (None, token));
    }

    /// Records the bound loopback HTTP base URL once the execution child reports readiness.
    pub fn set_base_url(
        &self,
        agent_id: Uuid,
        runtime_id: Uuid,
        generation: i64,
        base_url: String,
    ) {
        if let Some((slot, _)) = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(&(agent_id, runtime_id, generation))
        {
            *slot = Some(base_url);
        }
    }

    /// Looks up the exact `(base_url, launch_token)` for `runtime`.
    #[must_use]
    pub fn get(&self, runtime: &Runtime) -> Option<(String, Zeroizing<String>)> {
        let guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (base_url, token) = guard.get(&(runtime.agent_id, runtime.id, runtime.generation))?;
        Some((base_url.clone()?, token.clone()))
    }

    /// Removes the endpoint and launch token once a runtime generation stops.
    pub fn remove(&self, runtime: &Runtime) {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&(runtime.agent_id, runtime.id, runtime.generation));
    }
}

/// Ensures a newly provisioned agent has a pending custody initialization and bound local placement
/// before `Kernel::claim_runtime` advances its generation past 0.
pub async fn ensure_agent_custody_initialized(
    custody: &Custody,
    owner: &Owner,
    agent_id: Uuid,
    workspace_root: &Path,
) -> CoreResult<()> {
    if custody
        .status(owner, agent_id)
        .await?
        .active_version
        .is_some()
    {
        return Ok(());
    }
    let existing = custody.initialization(owner, agent_id).await?;
    let request = match existing {
        Some(init) => {
            if init.state == InitializationState::Revoked {
                return Err(CoreError::Forbidden);
            }
            InitializationRequest {
                operation_id: init.operation_id,
                plan_digest: init.plan_digest,
            }
        }
        None => {
            let digest: [u8; 32] = Sha256::digest(
                format!(
                    "local-process:{}:{agent_id}:{}",
                    owner.id,
                    workspace_root.display()
                )
                .as_bytes(),
            )
            .into();
            let req = InitializationRequest {
                operation_id: Uuid::new_v4(),
                plan_digest: digest,
            };
            custody.begin_initialization(owner, agent_id, &req).await?;
            req
        }
    };
    let workspace_key = format!("local-ws:{}:{agent_id}", owner.id);
    let placement = format!("local:{}:{agent_id}", owner.id);
    let _ = custody
        .bind_initialization_placement(owner, agent_id, &request, &[workspace_key], &placement)
        .await;
    Ok(())
}

/// Host policy backing the standalone internal [`gesang_host::ControlPlane`].
#[derive(Debug)]
pub struct LocalControlPolicy;

#[async_trait]
impl ControlPolicy for LocalControlPolicy {
    async fn verify_execution(&self, binding: &AgentBinding, runtime: &Runtime) -> CoreResult<()> {
        if runtime.agent_id != binding.agent.id
            || runtime.engine_owner != binding.engine_owner
            || runtime.engine_owner.is_empty()
        {
            return Err(CoreError::Forbidden);
        }
        Ok(())
    }

    async fn verify_initialization(
        &self,
        binding: &AgentBinding,
        runtime: &Runtime,
        initialization: &Initialization,
    ) -> CoreResult<()> {
        if initialization.agent_id != binding.agent.id
            || runtime.agent_id != binding.agent.id
            || runtime.engine_owner != binding.engine_owner
            || initialization.state == InitializationState::Revoked
        {
            return Err(CoreError::Forbidden);
        }
        Ok(())
    }

    async fn requirements(
        &self,
        binding: &AgentBinding,
        action: &ExecutionAction,
    ) -> CoreResult<Vec<CapabilityScope>> {
        if binding.engine_owner.is_empty() {
            return Err(CoreError::Forbidden);
        }
        match action {
            ExecutionAction::Submit | ExecutionAction::Model | ExecutionAction::RsiModel => {
                Ok(Vec::new())
            }
            ExecutionAction::Tool { name } => {
                if name.trim().is_empty() {
                    return Err(CoreError::Forbidden);
                }
                Ok(Vec::new())
            }
        }
    }
}

/// Transactional policy enforcing domain and policy revision on local brokered command jobs.
#[derive(Debug)]
pub struct LocalJobPolicy {
    expected_revision: String,
}

impl LocalJobPolicy {
    /// Creates a policy accepting only jobs matching `expected_revision`.
    #[must_use]
    pub fn new(expected_revision: String) -> Self {
        Self { expected_revision }
    }
}

#[async_trait]
impl TransactionalJobPolicy for LocalJobPolicy {
    async fn requirements(
        &self,
        _tx: &mut CoordinationTransaction<'_, '_>,
        instance: &InstanceRecord,
        request: &JobRequest,
    ) -> CoreResult<Vec<CapabilityScope>> {
        if request.domain != instance.runtime.id
            || request.policy_revision != self.expected_revision
        {
            return Err(CoreError::Forbidden);
        }
        Ok(Vec::new())
    }
}

/// Static single-worker directory preserving the original `worker_id` binding.
struct StaticWorkerDirectory {
    url: String,
    credential: Credential,
    worker_id: Uuid,
}

impl std::fmt::Debug for StaticWorkerDirectory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StaticWorkerDirectory")
            .field("url", &self.url)
            .field("worker_id", &self.worker_id)
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl WorkerDirectory for StaticWorkerDirectory {
    async fn locate(
        &self,
        _caller: &Caller,
        _request: &JobRequest,
        expected: Option<Uuid>,
    ) -> chopin_job_broker::Result<WorkerEndpoint> {
        if expected.is_some_and(|id| id != self.worker_id) {
            return Err(JobError::Conflict);
        }
        WorkerEndpoint::new(&self.url, self.credential.clone(), self.worker_id)
    }
}

/// Validates and constructs the configured [`WorkerTransport`], falling back to
/// [`UnconfiguredWorkerTransport`] only when `[runtime.worker]` is omitted.
pub fn build_worker_transport(
    worker: Option<&WorkerConfig>,
) -> Result<Arc<dyn WorkerTransport>, CliError> {
    let Some(cfg) = worker else {
        return Ok(Arc::new(UnconfiguredWorkerTransport));
    };
    if cfg.worker_id.is_nil() {
        return Err(CliError::InvalidArgument(
            "runtime.worker.worker_id must not be nil".into(),
        ));
    }
    let parsed = reqwest::Url::parse(cfg.url.trim())
        .map_err(|err| CliError::InvalidArgument(format!("invalid runtime.worker.url: {err}")))?;
    if !parsed.username().is_empty() || parsed.password().is_some() || parsed.fragment().is_some() {
        return Err(CliError::InvalidArgument(
            "runtime.worker.url must not contain credentials or fragments".into(),
        ));
    }
    match parsed.scheme() {
        "https" => {}
        "http" if cfg.allow_insecure_local && is_loopback_http(parsed.as_str()) => {}
        _ => {
            return Err(CliError::InvalidArgument(
                "runtime.worker.url requires https:// (or http:// loopback with allow_insecure_local = true)"
                    .into(),
            ));
        }
    }
    let mut normalized = parsed.as_str().to_owned();
    if !normalized.ends_with('/') {
        normalized.push('/');
    }
    let response_bytes = NonZeroUsize::new(cfg.response_bytes).ok_or_else(|| {
        CliError::InvalidArgument("runtime.worker.response_bytes must be positive".into())
    })?;
    let retry_after_ms = NonZeroU64::new(cfg.retry_after_ms).ok_or_else(|| {
        CliError::InvalidArgument("runtime.worker.retry_after_ms must be positive".into())
    })?;
    if cfg.request_timeout_ms == 0 {
        return Err(CliError::InvalidArgument(
            "runtime.worker.request_timeout_ms must be positive".into(),
        ));
    }

    let secret = read_secret_file(&cfg.bearer_token_file)?;
    let credential = Credential::new(secret.as_str().to_owned()).map_err(|_| {
        CliError::InvalidArgument(
            "runtime.worker.bearer_token_file contains an invalid token".into(),
        )
    })?;
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_millis(cfg.request_timeout_ms));
    if let Some(ca_path) = &cfg.ca_pem_file {
        let pem = fs::read(ca_path).map_err(|source| CliError::Io {
            path: ca_path.clone(),
            source,
        })?;
        let cert = reqwest::Certificate::from_pem(&pem).map_err(|err| {
            CliError::InvalidArgument(format!("invalid runtime.worker.ca_pem_file: {err}"))
        })?;
        builder = builder.add_root_certificate(cert);
    }
    let client = ControlClient::new(
        builder,
        TransportPolicy {
            response_bytes,
            retry_after_ms,
        },
    )
    .map_err(|err| {
        CliError::Runtime(format!("failed constructing worker control client: {err}"))
    })?;
    let directory = Arc::new(StaticWorkerDirectory {
        url: normalized,
        credential,
        worker_id: cfg.worker_id,
    });
    Ok(Arc::new(HttpWorkerTransport::new(directory, client)))
}

/// Honest worker transport when no OS-isolated sandbox worker is configured on this host.
#[derive(Debug)]
pub struct UnconfiguredWorkerTransport;

#[async_trait]
impl WorkerTransport for UnconfiguredWorkerTransport {
    async fn locate(
        &self,
        _caller: &Caller,
        _request: &JobRequest,
        _expected: Option<Uuid>,
    ) -> chopin_job_broker::Result<WorkerEndpoint> {
        Err(JobError::Unavailable {
            retry_after_ms: 5_000,
        })
    }

    async fn start(
        &self,
        _endpoint: &WorkerEndpoint,
        _start: &chopin_job_broker::WorkerStart,
    ) -> chopin_job_broker::Result<WorkerObservation> {
        Err(JobError::Unavailable {
            retry_after_ms: 5_000,
        })
    }

    async fn observe(
        &self,
        _endpoint: &WorkerEndpoint,
        _id: JobId,
    ) -> chopin_job_broker::Result<Option<WorkerObservation>> {
        Err(JobError::Unavailable {
            retry_after_ms: 5_000,
        })
    }

    async fn stop(
        &self,
        _endpoint: &WorkerEndpoint,
        _id: JobId,
    ) -> chopin_job_broker::Result<WorkerObservation> {
        Err(JobError::Unavailable {
            retry_after_ms: 5_000,
        })
    }
}

struct TrackedProcess {
    runtime: Runtime,
    purpose: InstancePurpose,
    child: Option<Child>,
    exec_stdout: Option<BufReader<tokio::process::ChildStdout>>,
    exec_ready: bool,
    stdout_buf: Arc<AsyncMutex<String>>,
    stderr_buf: Arc<AsyncMutex<String>>,
}

/// Spawns and supervises one isolated per-owner/per-agent execution CLI process on the local host.
pub struct LocalProcessRuntimeProvider {
    config: ProcessDriverConfig,
    store: Store,
    custody: Arc<Custody>,
    control_key: Arc<ControlKey>,
    job_control_key: Arc<JobControlKey>,
    launch_tokens: LaunchTokenRegistry,
    internal_base_url: String,
    processes: Arc<AsyncMutex<HashMap<Uuid, TrackedProcess>>>,
}

impl std::fmt::Debug for LocalProcessRuntimeProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalProcessRuntimeProvider")
            .field("node_bin", &self.config.node_bin)
            .field("chopin_entry", &self.config.chopin_entry)
            .field("workspace_root", &self.config.workspace_root)
            .field("internal_base_url", &self.internal_base_url)
            .finish_non_exhaustive()
    }
}

impl LocalProcessRuntimeProvider {
    /// Creates a process provider connected to the internal loopback control and job buses.
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn new(
        config: ProcessDriverConfig,
        store: Store,
        custody: Arc<Custody>,
        control_key: Arc<ControlKey>,
        job_control_key: Arc<JobControlKey>,
        launch_tokens: LaunchTokenRegistry,
        internal_base_url: String,
    ) -> Self {
        Self {
            config,
            store,
            custody,
            control_key,
            job_control_key,
            launch_tokens,
            internal_base_url,
            processes: Arc::new(AsyncMutex::new(HashMap::new())),
        }
    }

    /// Gracefully terminates and reaps every tracked child process before server exit.
    pub async fn shutdown_all(&self) {
        let mut procs = self.processes.lock().await;
        let ids: Vec<Uuid> = procs.keys().copied().collect();
        let timeout = Duration::from_millis(self.config.stop_timeout_ms.max(250));
        for id in ids {
            if let Some(mut entry) = procs.remove(&id) {
                self.launch_tokens.remove(&entry.runtime);
                if let Some(child) = entry.child.as_mut() {
                    terminate_and_reap(child, timeout).await;
                }
            }
        }
    }

    fn agent_dirs(
        &self,
        owner_id: Uuid,
        agent_id: Uuid,
    ) -> CoreResult<(PathBuf, PathBuf, PathBuf)> {
        let base = self
            .config
            .workspace_root
            .join(owner_id.to_string())
            .join(agent_id.to_string());
        let volume = base.join("volume");
        let home = base.join("home");
        let run = base.join("run");
        for dir in [&base, &volume, &home, &run] {
            ensure_private_dir(dir)?;
        }
        Ok((volume, home, run))
    }

    fn storage_json(&self) -> serde_json::Value {
        let mut obj = json!({
            "queueCapacity": self.config.queue_capacity,
        });
        if let Some(native) = &self.config.native_module {
            obj["nativeModule"] = json!(native.to_string_lossy());
        }
        obj
    }

    fn control_json(&self, agent_id: Uuid, epoch: i64, owner: &str) -> serde_json::Value {
        json!({
            "url": self.internal_base_url,
            "agentId": agent_id.to_string(),
            "epoch": epoch,
            "owner": owner,
        })
    }

    async fn allocate_initialization(&self, intent: &InstanceIntent) -> CoreResult<Admission> {
        let owner = Owner {
            id: intent.claim.agent.owner_id,
        };
        let init = self
            .custody
            .initialization(&owner, intent.claim.agent.id)
            .await?
            .ok_or(CoreError::FencingRequired)?;
        if init.state == InitializationState::Revoked {
            return Err(CoreError::Forbidden);
        }

        let (volume, home, run) = self.agent_dirs(owner.id, intent.claim.agent.id)?;
        let init_cfg = json!({
            "version": 1,
            "operationId": init.operation_id.to_string(),
            "volume": volume.to_string_lossy(),
            "home": home.to_string_lossy(),
            "control": self.control_json(
                intent.claim.agent.id,
                intent.claim.generation,
                &intent.claim.engine_owner,
            ),
            "storage": self.storage_json(),
        });
        let cfg_path = run.join(format!("init-{}.json", intent.id));
        write_private_json(&cfg_path, &init_cfg)?;

        let temp_runtime = Runtime {
            id: intent.id,
            agent_id: intent.claim.agent.id,
            generation: intent.claim.generation,
            locator: format!("process:init:{}", intent.id),
            engine_owner: intent.claim.engine_owner.clone(),
        };
        let control_token = self
            .control_key
            .issue(&temp_runtime)
            .map_err(|_| CoreError::Uncertain("failed issuing control token".into()))?;

        let mut child_cmd = Command::new(&self.config.node_bin);
        child_cmd
            .env_clear()
            .arg(&self.config.chopin_entry)
            .arg("initialize")
            .arg("--config")
            .arg(&cfg_path)
            .env("CHOPIN_CONTROL_TOKEN", control_token.expose())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        apply_safe_child_env(&mut child_cmd);
        let mut child = child_cmd
            .spawn()
            .map_err(|err| CoreError::Uncertain(format!("failed to spawn initialize: {err}")))?;

        let pid = child.id().unwrap_or_default();
        let stdout_buf = Arc::new(AsyncMutex::new(String::new()));
        let stderr_buf = Arc::new(AsyncMutex::new(String::new()));
        if let Some(stdout) = child.stdout.take() {
            spawn_capture(stdout, stdout_buf.clone());
        }
        if let Some(stderr) = child.stderr.take() {
            spawn_capture(stderr, stderr_buf.clone());
        }

        let locator = format!("process:init:{pid}");
        let runtime = Runtime {
            locator: locator.clone(),
            ..temp_runtime
        };
        self.processes.lock().await.insert(
            intent.id,
            TrackedProcess {
                runtime,
                purpose: InstancePurpose::Initialization,
                child: Some(child),
                exec_stdout: None,
                exec_ready: false,
                stdout_buf,
                stderr_buf,
            },
        );
        let previous_writer = intent
            .claim
            .previous
            .as_ref()
            .map_or(PreviousWriter::Absent, |prev| {
                PreviousWriter::Terminated(prev.id)
            });
        Ok(Admission {
            runtime_id: intent.id,
            locator,
            engine_owner: intent.claim.engine_owner.clone(),
            previous_writer,
        })
    }

    async fn allocate_execution(&self, intent: &InstanceIntent) -> CoreResult<Admission> {
        let owner_id = intent.claim.agent.owner_id;
        let agent_id = intent.claim.agent.id;
        let (volume, home, run) = self.agent_dirs(owner_id, agent_id)?;

        let mut cloud_cfg = json!({
            "version": 1,
            "purpose": "execution",
            "keySource": "custody",
            "volume": volume.to_string_lossy(),
            "home": home.to_string_lossy(),
            "control": self.control_json(agent_id, intent.claim.generation, &intent.claim.engine_owner),
            "storage": self.storage_json(),
            "anchor": false,
            "server": { "hostname": "127.0.0.1", "port": 0 },
            "allowClientMcp": self.config.allow_client_mcp,
            "personalModels": self.config.personal_models,
            "goalRetryAfterMs": self.config.goal_retry_after_ms,
            "vaultSyncMs": self.config.vault_sync_ms,
        });

        let mut rsi = json!({ "enabled": self.config.rsi_enabled });
        if let Some(ms) = self.config.rsi_interval_ms {
            rsi["intervalMs"] = json!(ms);
        }
        if let Some(ms) = self.config.rsi_initial_delay_ms {
            rsi["initialDelayMs"] = json!(ms);
        }
        if let Some(ms) = self.config.rsi_busy_retry_ms {
            rsi["busyRetryMs"] = json!(ms);
        }
        cloud_cfg["rsi"] = rsi;

        let has_models = self.config.default_model.is_some()
            || self.config.review_model.is_some()
            || !self.config.allowed_models.is_empty();
        if let Some(m) = &self.config.default_model {
            cloud_cfg["defaultModel"] = json!({ "provider": m.provider, "modelId": m.model_id });
        }
        if let Some(m) = &self.config.review_model {
            cloud_cfg["reviewModel"] = json!({ "provider": m.provider, "modelId": m.model_id });
        } else if let Some(m) = &self.config.default_model {
            cloud_cfg["reviewModel"] = json!({ "provider": m.provider, "modelId": m.model_id });
        }
        if !self.config.allowed_models.is_empty() {
            let list: Vec<_> = self
                .config
                .allowed_models
                .iter()
                .map(|m| json!({ "provider": m.provider, "modelId": m.model_id }))
                .collect();
            cloud_cfg["allowedModels"] = json!(list);
        }
        if has_models {
            let jobs_url = format!("{}/jobs/v1", self.internal_base_url.trim_end_matches('/'));
            cloud_cfg["jobs"] = json!({
                "transport": {
                    "url": jobs_url,
                    "scopeId": agent_id.to_string(),
                },
                "domain": intent.id.to_string(),
                "cwd": home.to_string_lossy(),
                "policyRevision": self.config.jobs_policy_revision,
                "inheritEnv": self.config.jobs_inherit_env,
                "policy": {
                    "pollAfterMs": 50,
                    "outputPageBytes": 4096,
                    "scanPageSize": 16,
                    "output": { "maxBytes": 65536, "maxLines": 2000 }
                }
            });
        }

        let cfg_path = run.join(format!("cloud-{}.json", intent.id));
        write_private_json(&cfg_path, &cloud_cfg)?;

        let mut launch_bytes = [0_u8; 32];
        getrandom::fill(&mut launch_bytes).map_err(|_| CoreError::Randomness)?;
        let launch_token = Zeroizing::new(URL_SAFE_NO_PAD.encode(launch_bytes));

        let temp_runtime = Runtime {
            id: intent.id,
            agent_id,
            generation: intent.claim.generation,
            locator: "http://127.0.0.1:0".into(),
            engine_owner: intent.claim.engine_owner.clone(),
        };
        let control_token = self
            .control_key
            .issue(&temp_runtime)
            .map_err(|_| CoreError::Uncertain("failed issuing control token".into()))?;
        let job_token = if has_models {
            Some(
                self.job_control_key
                    .issue(&temp_runtime)
                    .map_err(|_| CoreError::Uncertain("failed issuing job token".into()))?,
            )
        } else {
            None
        };

        let mut cmd = Command::new(&self.config.node_bin);
        cmd.env_clear()
            .arg(&self.config.chopin_entry)
            .arg("cloud")
            .arg("--config")
            .arg(&cfg_path)
            .env("CHOPIN_CONTROL_TOKEN", control_token.expose())
            .env("CHOPIN_TOKEN", launch_token.as_str())
            .env("CHOPIN_AGENT_ID", agent_id.to_string())
            .env("CHOPIN_RUNTIME_EPOCH", intent.claim.generation.to_string())
            .env("CHOPIN_CONTROL_URL", &self.internal_base_url)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        apply_safe_child_env(&mut cmd);
        if let Some(job_token) = &job_token {
            cmd.env("CHOPIN_JOB_TOKEN", job_token.expose());
        }

        let mut child = cmd
            .spawn()
            .map_err(|err| CoreError::Uncertain(format!("failed to spawn cloud runtime: {err}")))?;

        let pid = child.id().unwrap_or_default();
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| CoreError::Uncertain("child stdout pipe missing".into()))?;
        let stderr_buf = Arc::new(AsyncMutex::new(String::new()));
        if let Some(stderr) = child.stderr.take() {
            spawn_capture(stderr, stderr_buf.clone());
        }

        // Return immediately so Kernel commits admit_instance (-> Starting) before the child calls
        // POST /internal/v1/execution/key; activate() waits for the readiness JSON line.
        let locator = format!("process:exec:{pid}");
        let runtime = Runtime {
            locator: locator.clone(),
            ..temp_runtime
        };
        self.launch_tokens
            .insert(agent_id, intent.id, intent.claim.generation, launch_token);
        self.processes.lock().await.insert(
            intent.id,
            TrackedProcess {
                runtime,
                purpose: InstancePurpose::Execution,
                child: Some(child),
                exec_stdout: Some(BufReader::new(stdout)),
                exec_ready: false,
                stdout_buf: Arc::new(AsyncMutex::new(String::new())),
                stderr_buf,
            },
        );
        let previous_writer = intent
            .claim
            .previous
            .as_ref()
            .map_or(PreviousWriter::Absent, |prev| {
                PreviousWriter::Terminated(prev.id)
            });
        Ok(Admission {
            runtime_id: intent.id,
            locator,
            engine_owner: intent.claim.engine_owner.clone(),
            previous_writer,
        })
    }
}

#[async_trait]
impl InstanceProvider for LocalProcessRuntimeProvider {
    fn capabilities(&self) -> RuntimeCapabilities {
        RuntimeCapabilities {
            isolation: IsolationLevel::HostProcess,
            survives_controller_restart: false,
            fencing: BTreeSet::from([FencingCapability::ProcessTermination]),
            supports_scale_to_zero: false,
        }
    }

    async fn plan(&self, claim: &RuntimeClaim) -> CoreResult<InstancePlan> {
        let owner = Owner {
            id: claim.agent.owner_id,
        };
        let enrolled = self
            .custody
            .status(&owner, claim.agent.id)
            .await?
            .active_version
            .is_some();
        let purpose = if enrolled {
            InstancePurpose::Execution
        } else {
            InstancePurpose::Initialization
        };
        Ok(InstancePlan {
            purpose,
            provider: "local-process".into(),
            schema_version: 1,
            definition: json!({
                "nodeBin": self.config.node_bin,
                "ownerId": claim.agent.owner_id.to_string(),
                "agentId": claim.agent.id.to_string(),
            }),
        })
    }

    async fn allocate(&self, intent: &InstanceIntent) -> CoreResult<Admission> {
        match intent.plan.purpose {
            InstancePurpose::Initialization => self.allocate_initialization(intent).await,
            InstancePurpose::Execution => self.allocate_execution(intent).await,
            InstancePurpose::Migration => Err(CoreError::InvalidCommand(
                "local-process driver does not support migration instances".into(),
            )),
        }
    }

    async fn activate(&self, intent: &InstanceIntent) -> CoreResult<PreparationProgress> {
        match intent.plan.purpose {
            InstancePurpose::Initialization => {
                let (mut child, stdout_buf, stderr_buf) = {
                    let mut procs = self.processes.lock().await;
                    let entry = procs
                        .get_mut(&intent.id)
                        .ok_or(CoreError::FencingRequired)?;
                    let child = entry.child.take().ok_or(CoreError::FencingRequired)?;
                    (child, entry.stdout_buf.clone(), entry.stderr_buf.clone())
                };
                let status = tokio::time::timeout(Duration::from_secs(30), child.wait())
                    .await
                    .map_err(|_| CoreError::Uncertain("initialize process timed out".into()))?
                    .map_err(|err| {
                        CoreError::Uncertain(format!("failed waiting for initialize: {err}"))
                    })?;
                if !status.success() {
                    let err_out = stderr_buf.lock().await.clone();
                    return Err(CoreError::Uncertain(format!(
                        "initialize process failed ({status}): {err_out}"
                    )));
                }
                let raw = stdout_buf.lock().await.clone();
                let head = parse_init_receipt(raw.trim()).map_err(|err| {
                    CoreError::Uncertain(format!("invalid initialize receipt `{raw}`: {err}"))
                })?;
                // Keep the exited entry tracked with child = None so observe() returns Stopped.
                Ok(PreparationProgress::InitializationComplete(head))
            }
            InstancePurpose::Execution => {
                let (reader_opt, stderr_buf, runtime_meta, already_ready) = {
                    let mut procs = self.processes.lock().await;
                    let entry = procs
                        .get_mut(&intent.id)
                        .ok_or(CoreError::FencingRequired)?;
                    if entry.exec_ready {
                        (None, entry.stderr_buf.clone(), entry.runtime.clone(), true)
                    } else {
                        (
                            entry.exec_stdout.take(),
                            entry.stderr_buf.clone(),
                            entry.runtime.clone(),
                            false,
                        )
                    }
                };
                if !already_ready {
                    let mut reader = reader_opt.ok_or(CoreError::FencingRequired)?;
                    let mut line = String::new();
                    let read_res =
                        tokio::time::timeout(Duration::from_secs(20), reader.read_line(&mut line))
                            .await;
                    let port = match read_res {
                        Ok(Ok(n)) if n > 0 => parse_restored_port(line.trim()).map_err(|err| {
                            CoreError::Uncertain(format!("invalid cloud readiness line: {err}"))
                        })?,
                        _ => {
                            let mut procs = self.processes.lock().await;
                            if let Some(entry) = procs.get_mut(&intent.id) {
                                if let Some(child) = entry.child.as_mut() {
                                    terminate_and_reap(
                                        child,
                                        Duration::from_millis(self.config.stop_timeout_ms),
                                    )
                                    .await;
                                }
                                entry.child = None;
                            }
                            self.launch_tokens.remove(&runtime_meta);
                            let err_out = stderr_buf.lock().await.clone();
                            return Err(CoreError::Uncertain(format!(
                                "cloud runtime exited before ready: {err_out}"
                            )));
                        }
                    };
                    // Drain remaining stdout so the child never blocks on a full pipe.
                    tokio::spawn(async move {
                        let mut sink = Vec::new();
                        let _ = reader.read_to_end(&mut sink).await;
                    });
                    let base_url = format!("http://127.0.0.1:{port}");
                    self.launch_tokens.set_base_url(
                        runtime_meta.agent_id,
                        runtime_meta.id,
                        runtime_meta.generation,
                        base_url,
                    );
                    let mut procs = self.processes.lock().await;
                    if let Some(entry) = procs.get_mut(&intent.id) {
                        entry.exec_ready = true;
                    }
                }
                let mut procs = self.processes.lock().await;
                let entry = procs
                    .get_mut(&intent.id)
                    .ok_or(CoreError::FencingRequired)?;
                let Some(child) = entry.child.as_mut() else {
                    return Ok(PreparationProgress::Stopped(gesang_api::ApiProblem {
                        code: "process_exited".into(),
                        message: "execution process already exited".into(),
                    }));
                };
                match child.try_wait() {
                    Ok(None) => Ok(PreparationProgress::ExecutionAvailable),
                    Ok(Some(status)) => {
                        entry.child = None;
                        self.launch_tokens.remove(&entry.runtime);
                        Ok(PreparationProgress::Stopped(gesang_api::ApiProblem {
                            code: "process_exited".into(),
                            message: format!("execution process exited with {status}"),
                        }))
                    }
                    Err(err) => Err(CoreError::Uncertain(format!(
                        "failed checking child process status: {err}"
                    ))),
                }
            }
            InstancePurpose::Migration => Err(CoreError::InvalidCommand(
                "local-process driver does not support migration instances".into(),
            )),
        }
    }

    async fn observe(&self, runtime: &Runtime) -> CoreResult<InstanceObservation> {
        let mut procs = self.processes.lock().await;
        let Some(entry) = procs.get_mut(&runtime.id) else {
            return Ok(InstanceObservation::Unknown);
        };
        if entry.purpose == InstancePurpose::Initialization && entry.child.is_none() {
            return Ok(InstanceObservation::Stopped);
        }
        let Some(child) = entry.child.as_mut() else {
            return Ok(InstanceObservation::Stopped);
        };
        match child.try_wait() {
            Ok(None) => Ok(InstanceObservation::Live(Activity::Unknown)),
            Ok(Some(_)) => {
                entry.child = None;
                self.launch_tokens.remove(&entry.runtime);
                Ok(InstanceObservation::Stopped)
            }
            Err(_) => Ok(InstanceObservation::Unknown),
        }
    }

    async fn retain_until(&self, runtime: &Runtime, _until: jiff::Timestamp) -> CoreResult<()> {
        let _ = self.store.verify_generation(runtime).await;
        Ok(())
    }

    async fn stop(&self, runtime: &Runtime) -> CoreResult<()> {
        let timeout = Duration::from_millis(self.config.stop_timeout_ms.max(250));
        let mut procs = self.processes.lock().await;
        let Some(entry) = procs.get_mut(&runtime.id) else {
            self.launch_tokens.remove(runtime);
            return Ok(());
        };
        if let Some(child) = entry.child.as_mut() {
            terminate_and_reap(child, timeout).await;
        }
        entry.child = None;
        self.launch_tokens.remove(runtime);
        Ok(())
    }
}

#[derive(Deserialize)]
struct ReadyLine {
    state: String,
    port: u16,
}

fn parse_restored_port(line: &str) -> Result<u16, String> {
    let parsed: ReadyLine = serde_json::from_str(line).map_err(|e| e.to_string())?;
    if parsed.state != "restored" || parsed.port == 0 {
        return Err(format!("unexpected readiness payload: {line}"));
    }
    Ok(parsed.port)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InitReceiptLine {
    confirmed_head: InitHead,
}

#[derive(Deserialize)]
struct InitHead {
    sequence: i64,
    digest: String,
}

fn parse_init_receipt(raw: &str) -> Result<AnchorHead, String> {
    let last_line = raw
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .ok_or_else(|| "empty stdout".to_owned())?;
    let parsed: InitReceiptLine = serde_json::from_str(last_line).map_err(|e| e.to_string())?;
    let digest = URL_SAFE_NO_PAD
        .decode(parsed.confirmed_head.digest.as_bytes())
        .map_err(|e| e.to_string())?;
    Ok(AnchorHead {
        sequence: parsed.confirmed_head.sequence,
        digest,
    })
}

const MAX_CAPTURE_BYTES: usize = 64 * 1024;
const SAFE_CHILD_ENV_VARS: &[&str] = &[
    "PATH",
    "HOME",
    "TMPDIR",
    "LANG",
    "LC_ALL",
    "TZ",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
];

fn apply_safe_child_env(cmd: &mut Command) {
    for key in SAFE_CHILD_ENV_VARS {
        if let Ok(value) = std::env::var(key) {
            cmd.env(key, value);
        }
    }
}

fn spawn_capture<R>(reader: R, buf: Arc<AsyncMutex<String>>)
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut raw = Vec::new();
        let mut chunk = [0_u8; 4096];
        let mut reader = reader;
        loop {
            match reader.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    raw.extend_from_slice(&chunk[..n]);
                    if raw.len() > MAX_CAPTURE_BYTES {
                        let excess = raw.len() - MAX_CAPTURE_BYTES;
                        raw.drain(..excess);
                    }
                }
            }
        }
        let text = String::from_utf8_lossy(&raw).into_owned();
        *buf.lock().await = text;
    });
}

async fn terminate_and_reap(child: &mut Child, grace: Duration) {
    if let Ok(Some(_)) = child.try_wait() {
        return;
    }
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        let _ = std::process::Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status();
    }
    let deadline = tokio::time::Instant::now() + grace;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            _ => break,
        }
    }
    let _ = child.kill().await;
    let _ = child.wait().await;
}

fn ensure_private_dir(path: &Path) -> CoreResult<()> {
    fs::create_dir_all(path)
        .map_err(|err| CoreError::Uncertain(format!("failed creating directory: {err}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .map_err(|err| CoreError::Uncertain(format!("failed setting directory mode: {err}")))?;
    }
    Ok(())
}

fn write_private_json<T: Serialize>(path: &Path, value: &T) -> CoreResult<()> {
    let encoded = serde_json::to_vec_pretty(value)
        .map_err(|err| CoreError::Uncertain(format!("failed encoding runtime config: {err}")))?;
    #[cfg(unix)]
    {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        let mut file = fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(path)
            .map_err(|err| CoreError::Uncertain(format!("failed creating config file: {err}")))?;
        file.write_all(&encoded)
            .map_err(|err| CoreError::Uncertain(format!("failed writing config file: {err}")))?;
    }
    #[cfg(not(unix))]
    {
        fs::write(path, &encoded)
            .map_err(|err| CoreError::Uncertain(format!("failed writing config file: {err}")))?;
    }
    Ok(())
}
