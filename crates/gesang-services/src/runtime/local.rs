use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::Duration,
};

use async_trait::async_trait;
use gesang_api::ApiProblem;
use gesang_core::{
    Activity, Admission, Error, FencingCapability, InstanceIntent, InstanceObservation,
    InstancePlan, InstanceProvider, InstancePurpose, IsolationLevel, PreparationProgress,
    PreviousWriter, Result, Runtime, RuntimeCapabilities, RuntimeClaim, RuntimeRetirement,
};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const LOCAL_PROVIDER_NAME: &str = "gesang.local";
const LOCAL_SCHEMA_VERSION: u32 = 1;

/// Local process/container isolation backend used by [`ContainerCliExecutor`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LocalExecutorKind {
    /// Docker CLI container runtime (`docker`).
    Docker,
    /// Podman CLI container runtime (`podman`).
    Podman,
    /// Linux `bwrap` namespace sandbox process.
    Bubblewrap,
}

impl LocalExecutorKind {
    fn default_binary(self) -> &'static str {
        match self {
            Self::Docker => "docker",
            Self::Podman => "podman",
            Self::Bubblewrap => "bwrap",
        }
    }
}

/// Configuration for [`LocalRuntimeProvider`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LocalRuntimeConfig {
    /// Immutable image reference (for container backends) or rootfs path (for `bwrap`).
    pub image: String,
    /// Entrypoint executable and arguments executed without a shell.
    pub command: Vec<String>,
    /// Host directory where persistent workspace state and retention metadata live.
    pub workspace_root: PathBuf,
    /// Service port exposed by the execution runtime for host connections.
    pub service_port: u16,
}

impl LocalRuntimeConfig {
    /// Validates configuration invariants before admitting any runtime.
    pub fn validate(&self) -> Result<()> {
        if self.image.trim().is_empty() || self.image.contains('\0') {
            return Err(Error::InvalidCommand(
                "local runtime image or rootfs must be non-empty".into(),
            ));
        }
        if self.command.is_empty()
            || self.command[0].trim().is_empty()
            || self.command.iter().any(|part| part.contains('\0'))
        {
            return Err(Error::InvalidCommand(
                "local runtime command must be non-empty without NUL bytes".into(),
            ));
        }
        if self.service_port == 0 {
            return Err(Error::InvalidCommand(
                "local runtime service_port must be non-zero".into(),
            ));
        }
        Ok(())
    }
}

/// Immutable specification for a single local runtime allocation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalInstanceSpec {
    /// Core-allocated runtime identifier.
    pub runtime_id: Uuid,
    /// Stable logical agent identifier.
    pub agent_id: Uuid,
    /// Monotonic fencing generation.
    pub generation: i64,
    /// Execution-local owner identity.
    pub engine_owner: String,
    /// Persistent workspace volume or directory name, preserved across `stop`.
    pub volume_name: String,
    /// Immutable image or rootfs reference.
    pub image: String,
    /// Entrypoint executable and arguments.
    pub command: Vec<String>,
    /// Host-owned connection locator.
    pub locator: String,
}

/// Persisted plan definition stored inside [`InstancePlan::definition`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LocalPlanDefinition {
    agent_id: Uuid,
    generation: i64,
    engine_owner: String,
    volume_name: String,
    image: String,
    command: Vec<String>,
    locator_port: u16,
}

/// Lifecycle state observed by a [`LocalExecutor`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalInstanceState {
    /// Allocated and gated, not yet started.
    Created,
    /// Running with observed engine activity.
    Running(Activity),
    /// Verified stopped or absent.
    Stopped,
    /// Observation unavailable; must not be treated as stopped.
    Unknown,
}

/// Pluggable local isolation backend for [`LocalRuntimeProvider`].
#[async_trait]
pub trait LocalExecutor: Send + Sync + std::fmt::Debug {
    /// Allocates the isolated runtime and attaches its persistent workspace volume without starting it.
    async fn create(&self, spec: &LocalInstanceSpec) -> Result<()>;

    /// Starts an already-allocated runtime; must never recreate a missing instance.
    async fn start(&self, runtime: &Runtime) -> Result<()>;

    /// Observes the current physical state of `runtime`.
    async fn observe_state(&self, runtime: &Runtime) -> Result<LocalInstanceState>;

    /// Records or extends the host retention deadline for `runtime`.
    async fn retain_until(&self, runtime: &Runtime, until: Timestamp) -> Result<()>;

    /// Stops and removes the compute instance while preserving the persistent workspace volume.
    async fn stop(&self, runtime: &Runtime) -> Result<()>;

    /// Lists all known runtime instances for `agent_id` so `retire` can fence every generation.
    async fn list_agent_instances(&self, agent_id: Uuid) -> Result<Vec<Runtime>>;
}

/// Default [`LocalExecutor`] backed by a container CLI (`docker` / `podman`) or Linux `bwrap`.
#[derive(Clone, Debug)]
pub struct ContainerCliExecutor {
    kind: LocalExecutorKind,
    binary: PathBuf,
    workspace_root: PathBuf,
    timeout: Duration,
}

impl ContainerCliExecutor {
    /// Creates a CLI executor using the default binary name for `kind`.
    #[must_use]
    pub fn new(kind: LocalExecutorKind, workspace_root: PathBuf) -> Self {
        Self {
            kind,
            binary: PathBuf::from(kind.default_binary()),
            workspace_root,
            timeout: Duration::from_secs(15),
        }
    }

    /// Overrides the CLI binary path (for example, an explicit `/usr/bin/docker` or `/usr/bin/bwrap`).
    #[must_use]
    pub fn with_binary(mut self, binary: impl Into<PathBuf>) -> Self {
        self.binary = binary.into();
        self
    }

    /// Overrides the subprocess timeout.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    fn container_name(runtime_id: Uuid) -> String {
        format!("gesang-{runtime_id}")
    }

    fn metadata_dir(&self, agent_id: Uuid) -> PathBuf {
        self.workspace_root.join(agent_id.to_string())
    }

    fn retention_file(&self, runtime: &Runtime) -> PathBuf {
        self.metadata_dir(runtime.agent_id)
            .join(format!("{}.retain", runtime.id))
    }

    async fn run_cli(&self, args: &[String]) -> Result<std::process::Output> {
        let binary = self.binary.clone();
        let owned_args = args.to_vec();
        let handle =
            tokio::task::spawn_blocking(move || Command::new(&binary).args(&owned_args).output());
        let output = tokio::time::timeout(self.timeout, handle)
            .await
            .map_err(|_| Error::Uncertain("local runtime CLI timed out".into()))?
            .map_err(|err| Error::Uncertain(format!("local runtime CLI join failed: {err}")))?
            .map_err(|err| Error::Uncertain(format!("local runtime CLI failed: {err}")))?;
        Ok(output)
    }

    async fn create_container(&self, spec: &LocalInstanceSpec) -> Result<()> {
        let workspace_dir = self.metadata_dir(spec.agent_id).join("workspace");
        tokio::fs::create_dir_all(&workspace_dir)
            .await
            .map_err(|err| Error::Uncertain(format!("workspace directory setup failed: {err}")))?;
        let name = Self::container_name(spec.runtime_id);
        let mut args = vec![
            "create".to_owned(),
            "--name".to_owned(),
            name,
            "--label".to_owned(),
            format!("gesang.dev/agent-id={}", spec.agent_id),
            "--label".to_owned(),
            format!("gesang.dev/runtime-id={}", spec.runtime_id),
            "--label".to_owned(),
            format!("gesang.dev/generation={}", spec.generation),
            "--label".to_owned(),
            format!("gesang.dev/engine-owner={}", spec.engine_owner),
            "--volume".to_owned(),
            format!("{}:/workspace", spec.volume_name),
            spec.image.clone(),
        ];
        args.extend(spec.command.iter().cloned());
        let output = self.run_cli(&args).await?;
        if !output.status.success() {
            return Err(Error::Uncertain(format!(
                "container create failed with exit code {:?}",
                output.status.code()
            )));
        }
        Ok(())
    }

    async fn inspect_container(&self, runtime: &Runtime) -> Result<LocalInstanceState> {
        let args = vec![
            "inspect".to_owned(),
            "--format".to_owned(),
            "{{.State.Running}}|{{.State.Status}}|{{index .Config.Labels \"gesang.dev/generation\"}}"
                .to_owned(),
            Self::container_name(runtime.id),
        ];
        let output = self.run_cli(&args).await?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            if stderr.contains("No such") || stderr.contains("no such") {
                return Ok(LocalInstanceState::Stopped);
            }
            return Ok(LocalInstanceState::Unknown);
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut parts = stdout.trim().split('|');
        let running = parts.next();
        let status = parts.next();
        let generation = parts.next();
        if generation != Some(runtime.generation.to_string().as_str()) {
            return Ok(LocalInstanceState::Unknown);
        }
        match (running, status) {
            (Some("true"), Some("running")) => Ok(LocalInstanceState::Running(Activity::Waiting)),
            (Some("false"), Some("created")) => Ok(LocalInstanceState::Created),
            (Some("false"), Some("exited" | "dead")) => Ok(LocalInstanceState::Stopped),
            _ => Ok(LocalInstanceState::Unknown),
        }
    }

    fn bwrap_spec_path(&self, agent_id: Uuid, runtime_id: Uuid) -> PathBuf {
        self.metadata_dir(agent_id)
            .join(format!("{runtime_id}.json"))
    }

    fn bwrap_pid_path(&self, agent_id: Uuid, runtime_id: Uuid) -> PathBuf {
        self.metadata_dir(agent_id)
            .join(format!("{runtime_id}.pid"))
    }

    async fn is_pid_alive(pid: u32) -> bool {
        let Ok(Ok(output)) = tokio::task::spawn_blocking(move || {
            Command::new("kill").arg("-0").arg(pid.to_string()).output()
        })
        .await
        else {
            return false;
        };
        output.status.success()
    }
}

#[async_trait]
impl LocalExecutor for ContainerCliExecutor {
    async fn create(&self, spec: &LocalInstanceSpec) -> Result<()> {
        match self.kind {
            LocalExecutorKind::Docker | LocalExecutorKind::Podman => {
                self.create_container(spec).await
            }
            LocalExecutorKind::Bubblewrap => {
                let agent_dir = self.metadata_dir(spec.agent_id);
                let workspace_dir = agent_dir.join("workspace");
                tokio::fs::create_dir_all(&workspace_dir)
                    .await
                    .map_err(|err| {
                        Error::Uncertain(format!("bwrap workspace directory setup failed: {err}"))
                    })?;
                let bytes = serde_json::to_vec(spec)?;
                tokio::fs::write(self.bwrap_spec_path(spec.agent_id, spec.runtime_id), bytes)
                    .await
                    .map_err(|err| Error::Uncertain(format!("failed to persist bwrap spec: {err}")))
            }
        }
    }

    async fn start(&self, runtime: &Runtime) -> Result<()> {
        match self.kind {
            LocalExecutorKind::Docker | LocalExecutorKind::Podman => {
                let args = vec!["start".to_owned(), Self::container_name(runtime.id)];
                let output = self.run_cli(&args).await?;
                if !output.status.success() {
                    return Err(Error::RuntimeNotReady);
                }
                Ok(())
            }
            LocalExecutorKind::Bubblewrap => {
                let spec_path = self.bwrap_spec_path(runtime.agent_id, runtime.id);
                let raw = tokio::fs::read(&spec_path)
                    .await
                    .map_err(|_| Error::RuntimeNotReady)?;
                let spec: LocalInstanceSpec = serde_json::from_slice(&raw)?;
                if spec.generation != runtime.generation {
                    return Err(Error::StaleGeneration);
                }
                let workspace_dir = self.metadata_dir(runtime.agent_id).join("workspace");
                let binary = self.binary.clone();
                let child = tokio::task::spawn_blocking(move || {
                    Command::new(&binary)
                        .arg("--ro-bind")
                        .arg(&spec.image)
                        .arg("/")
                        .arg("--bind")
                        .arg(&workspace_dir)
                        .arg("/workspace")
                        .arg("--unshare-all")
                        .arg("--die-with-parent")
                        .arg("--")
                        .args(&spec.command)
                        .spawn()
                })
                .await
                .map_err(|err| Error::Uncertain(format!("bwrap spawn join failed: {err}")))?
                .map_err(|err| Error::Uncertain(format!("bwrap spawn failed: {err}")))?;
                tokio::fs::write(
                    self.bwrap_pid_path(runtime.agent_id, runtime.id),
                    child.id().to_string(),
                )
                .await
                .map_err(|err| Error::Uncertain(format!("failed to write bwrap pid: {err}")))?;
                Ok(())
            }
        }
    }

    async fn observe_state(&self, runtime: &Runtime) -> Result<LocalInstanceState> {
        match self.kind {
            LocalExecutorKind::Docker | LocalExecutorKind::Podman => {
                self.inspect_container(runtime).await
            }
            LocalExecutorKind::Bubblewrap => {
                let pid_path = self.bwrap_pid_path(runtime.agent_id, runtime.id);
                match tokio::fs::read_to_string(&pid_path).await {
                    Ok(raw) => match raw.trim().parse::<u32>() {
                        Ok(pid) if Self::is_pid_alive(pid).await => {
                            Ok(LocalInstanceState::Running(Activity::Waiting))
                        }
                        Ok(_) => Ok(LocalInstanceState::Stopped),
                        Err(_) => Ok(LocalInstanceState::Unknown),
                    },
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                        let spec_path = self.bwrap_spec_path(runtime.agent_id, runtime.id);
                        if tokio::fs::try_exists(&spec_path).await.unwrap_or(false) {
                            Ok(LocalInstanceState::Created)
                        } else {
                            Ok(LocalInstanceState::Stopped)
                        }
                    }
                    Err(_) => Ok(LocalInstanceState::Unknown),
                }
            }
        }
    }

    async fn retain_until(&self, runtime: &Runtime, until: Timestamp) -> Result<()> {
        match self.observe_state(runtime).await? {
            LocalInstanceState::Created | LocalInstanceState::Running(_) => {
                let dir = self.metadata_dir(runtime.agent_id);
                tokio::fs::create_dir_all(&dir)
                    .await
                    .map_err(|err| Error::Uncertain(format!("retention dir failed: {err}")))?;
                tokio::fs::write(self.retention_file(runtime), until.to_string())
                    .await
                    .map_err(|err| Error::Uncertain(format!("retention write failed: {err}")))?;
                Ok(())
            }
            LocalInstanceState::Stopped => Err(Error::RuntimeNotReady),
            LocalInstanceState::Unknown => Err(Error::Uncertain(
                "cannot confirm runtime liveness for retention".into(),
            )),
        }
    }

    async fn stop(&self, runtime: &Runtime) -> Result<()> {
        match self.kind {
            LocalExecutorKind::Docker | LocalExecutorKind::Podman => {
                // Remove only the container; the named workspace volume is preserved for scale-to-zero.
                let args = vec![
                    "rm".to_owned(),
                    "-f".to_owned(),
                    Self::container_name(runtime.id),
                ];
                let output = self.run_cli(&args).await?;
                if !output.status.success() {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    if !stderr.contains("No such") && !stderr.contains("no such") {
                        return Err(Error::Uncertain(format!(
                            "container stop failed with exit code {:?}",
                            output.status.code()
                        )));
                    }
                }
                Ok(())
            }
            LocalExecutorKind::Bubblewrap => {
                let pid_path = self.bwrap_pid_path(runtime.agent_id, runtime.id);
                if let Ok(raw) = tokio::fs::read_to_string(&pid_path).await
                    && let Ok(pid) = raw.trim().parse::<u32>()
                {
                    let _ = tokio::task::spawn_blocking(move || {
                        let _ = Command::new("kill")
                            .arg("-TERM")
                            .arg(pid.to_string())
                            .output();
                    })
                    .await;
                    if Self::is_pid_alive(pid).await {
                        let _ = tokio::task::spawn_blocking(move || {
                            let _ = Command::new("kill")
                                .arg("-KILL")
                                .arg(pid.to_string())
                                .output();
                        })
                        .await;
                    }
                }
                let _ = tokio::fs::remove_file(&pid_path).await;
                let _ = tokio::fs::remove_file(self.bwrap_spec_path(runtime.agent_id, runtime.id))
                    .await;
                Ok(())
            }
        }
    }

    async fn list_agent_instances(&self, agent_id: Uuid) -> Result<Vec<Runtime>> {
        match self.kind {
            LocalExecutorKind::Docker | LocalExecutorKind::Podman => {
                let args = vec![
                    "ps".to_owned(),
                    "-a".to_owned(),
                    "--filter".to_owned(),
                    format!("label=gesang.dev/agent-id={agent_id}"),
                    "--format".to_owned(),
                    "{{.Label \"gesang.dev/runtime-id\"}}|{{.Label \"gesang.dev/generation\"}}|{{.Label \"gesang.dev/engine-owner\"}}"
                        .to_owned(),
                ];
                let output = self.run_cli(&args).await?;
                if !output.status.success() {
                    return Err(Error::FencingRequired);
                }
                let stdout = String::from_utf8_lossy(&output.stdout);
                let mut instances = Vec::new();
                for line in stdout.lines().filter(|line| !line.trim().is_empty()) {
                    let mut parts = line.split('|');
                    let Some(id_raw) = parts.next() else {
                        continue;
                    };
                    let Some(gen_raw) = parts.next() else {
                        continue;
                    };
                    let engine_owner = parts.next().unwrap_or_default().to_owned();
                    if let (Ok(id), Ok(generation)) = (
                        Uuid::parse_str(id_raw.trim()),
                        gen_raw.trim().parse::<i64>(),
                    ) {
                        instances.push(Runtime {
                            id,
                            agent_id,
                            generation,
                            locator: format!("local://{id}"),
                            engine_owner,
                        });
                    }
                }
                Ok(instances)
            }
            LocalExecutorKind::Bubblewrap => {
                let dir = self.metadata_dir(agent_id);
                let mut entries = match tokio::fs::read_dir(&dir).await {
                    Ok(entries) => entries,
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
                    Err(_) => return Err(Error::FencingRequired),
                };
                let mut instances = Vec::new();
                while let Ok(Some(entry)) = entries.next_entry().await {
                    let path = entry.path();
                    if path.extension().and_then(|ext| ext.to_str()) == Some("json")
                        && let Ok(bytes) = tokio::fs::read(&path).await
                        && let Ok(spec) = serde_json::from_slice::<LocalInstanceSpec>(&bytes)
                    {
                        instances.push(Runtime {
                            id: spec.runtime_id,
                            agent_id: spec.agent_id,
                            generation: spec.generation,
                            locator: spec.locator,
                            engine_owner: spec.engine_owner,
                        });
                    }
                }
                Ok(instances)
            }
        }
    }
}

/// Official single-node [`InstanceProvider`] driver for local container/sandbox runtimes.
#[derive(Clone, Debug)]
pub struct LocalRuntimeProvider {
    config: LocalRuntimeConfig,
    executor: Arc<dyn LocalExecutor>,
}

impl LocalRuntimeProvider {
    /// Constructs a provider with a custom [`LocalExecutor`] implementation.
    pub fn new(config: LocalRuntimeConfig, executor: Arc<dyn LocalExecutor>) -> Result<Self> {
        config.validate()?;
        Ok(Self { config, executor })
    }

    /// Constructs a provider backed by [`ContainerCliExecutor`] for `kind`.
    pub fn with_cli(config: LocalRuntimeConfig, kind: LocalExecutorKind) -> Result<Self> {
        config.validate()?;
        let executor = Arc::new(ContainerCliExecutor::new(
            kind,
            config.workspace_root.clone(),
        ));
        Ok(Self { config, executor })
    }

    /// Returns the workspace root configured for this provider.
    #[must_use]
    pub fn workspace_root(&self) -> &Path {
        &self.config.workspace_root
    }

    fn workspace_volume_name(claim: &RuntimeClaim) -> String {
        if let Some(placement) = &claim.placement
            && !placement.trim().is_empty()
        {
            return placement.clone();
        }
        format!("gesang-ws-{}", claim.agent.id)
    }

    fn decode_plan(plan: &InstancePlan) -> Result<LocalPlanDefinition> {
        if plan.provider != LOCAL_PROVIDER_NAME || plan.schema_version != LOCAL_SCHEMA_VERSION {
            return Err(Error::InvalidCommand(
                "instance plan does not match local runtime provider".into(),
            ));
        }
        serde_json::from_value(plan.definition.clone()).map_err(Error::Serialization)
    }

    fn map_observation(state: LocalInstanceState) -> InstanceObservation {
        match state {
            LocalInstanceState::Created => InstanceObservation::Live(Activity::Active),
            LocalInstanceState::Running(activity) => InstanceObservation::Live(activity),
            LocalInstanceState::Stopped => InstanceObservation::Stopped,
            LocalInstanceState::Unknown => InstanceObservation::Unknown,
        }
    }
}

#[async_trait]
impl InstanceProvider for LocalRuntimeProvider {
    fn capabilities(&self) -> RuntimeCapabilities {
        RuntimeCapabilities {
            isolation: IsolationLevel::ProcessNamespace,
            survives_controller_restart: true,
            fencing: BTreeSet::from([FencingCapability::ProcessTermination]),
            supports_scale_to_zero: true,
        }
    }

    async fn plan(&self, claim: &RuntimeClaim) -> Result<InstancePlan> {
        if claim.engine_owner.trim().is_empty() || claim.generation <= 0 {
            return Err(Error::InvalidCommand(
                "runtime claim requires a valid engine owner and generation".into(),
            ));
        }
        let definition = LocalPlanDefinition {
            agent_id: claim.agent.id,
            generation: claim.generation,
            engine_owner: claim.engine_owner.clone(),
            volume_name: Self::workspace_volume_name(claim),
            image: self.config.image.clone(),
            command: self.config.command.clone(),
            locator_port: self.config.service_port,
        };
        Ok(InstancePlan {
            purpose: InstancePurpose::Execution,
            provider: LOCAL_PROVIDER_NAME.into(),
            schema_version: LOCAL_SCHEMA_VERSION,
            definition: serde_json::to_value(definition)?,
        })
    }

    async fn allocate(&self, intent: &InstanceIntent) -> Result<Admission> {
        let plan = Self::decode_plan(&intent.plan)?;
        if plan.agent_id != intent.claim.agent.id
            || plan.generation != intent.claim.generation
            || plan.engine_owner != intent.claim.engine_owner
        {
            return Err(Error::InvalidCommand(
                "instance plan identity does not match claim".into(),
            ));
        }

        let previous_writer = match &intent.claim.previous {
            None => PreviousWriter::Absent,
            Some(previous) => match self.executor.observe_state(previous).await {
                Ok(LocalInstanceState::Stopped) => PreviousWriter::Terminated(previous.id),
                Ok(
                    LocalInstanceState::Created
                    | LocalInstanceState::Running(_)
                    | LocalInstanceState::Unknown,
                )
                | Err(_) => return Err(Error::FencingRequired),
            },
        };

        let locator = format!("http://127.0.0.1:{}", plan.locator_port);
        let spec = LocalInstanceSpec {
            runtime_id: intent.id,
            agent_id: plan.agent_id,
            generation: plan.generation,
            engine_owner: plan.engine_owner,
            volume_name: plan.volume_name,
            image: plan.image,
            command: plan.command,
            locator: locator.clone(),
        };
        self.executor.create(&spec).await?;

        Ok(Admission {
            runtime_id: intent.id,
            locator,
            engine_owner: intent.claim.engine_owner.clone(),
            previous_writer,
        })
    }

    async fn activate(&self, intent: &InstanceIntent) -> Result<PreparationProgress> {
        let runtime = intent.runtime.as_ref().ok_or(Error::FencingRequired)?;
        match self.executor.observe_state(runtime).await {
            Ok(LocalInstanceState::Running(_)) => Ok(PreparationProgress::ExecutionAvailable),
            Ok(LocalInstanceState::Created) => {
                self.executor.start(runtime).await?;
                match self.executor.observe_state(runtime).await {
                    Ok(LocalInstanceState::Running(_)) => {
                        Ok(PreparationProgress::ExecutionAvailable)
                    }
                    Ok(LocalInstanceState::Created) => Ok(PreparationProgress::Pending),
                    Ok(LocalInstanceState::Stopped) => {
                        Ok(PreparationProgress::Stopped(ApiProblem {
                            code: "runtime_stopped".into(),
                            message: "Local runtime stopped before becoming ready".into(),
                        }))
                    }
                    Ok(LocalInstanceState::Unknown) | Err(_) => Ok(PreparationProgress::Pending),
                }
            }
            Ok(LocalInstanceState::Stopped) => Ok(PreparationProgress::Stopped(ApiProblem {
                code: "runtime_stopped".into(),
                message: "Admitted local runtime stopped and cannot be recreated in place".into(),
            })),
            Ok(LocalInstanceState::Unknown) | Err(_) => Ok(PreparationProgress::Pending),
        }
    }

    async fn observe(&self, runtime: &Runtime) -> Result<InstanceObservation> {
        match self.executor.observe_state(runtime).await {
            Ok(state) => Ok(Self::map_observation(state)),
            Err(_) => Ok(InstanceObservation::Unknown),
        }
    }

    async fn retain_until(&self, runtime: &Runtime, until: Timestamp) -> Result<()> {
        self.executor.retain_until(runtime, until).await
    }

    async fn stop(&self, runtime: &Runtime) -> Result<()> {
        self.executor.stop(runtime).await
    }

    async fn retire(&self, retirement: &RuntimeRetirement) -> Result<()> {
        if let Some(previous) = &retirement.previous {
            self.executor.stop(previous).await?;
            match self.executor.observe_state(previous).await {
                Ok(LocalInstanceState::Stopped) => {}
                _ => return Err(Error::FencingRequired),
            }
        }
        let instances = self
            .executor
            .list_agent_instances(retirement.binding.agent.id)
            .await
            .map_err(|_| Error::FencingRequired)?;
        for instance in instances {
            if instance.generation <= retirement.generation {
                self.executor.stop(&instance).await?;
                match self.executor.observe_state(&instance).await {
                    Ok(LocalInstanceState::Stopped) => {}
                    _ => return Err(Error::FencingRequired),
                }
            }
        }
        Ok(())
    }
}
