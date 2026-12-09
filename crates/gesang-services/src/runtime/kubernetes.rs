use std::{collections::BTreeSet, fmt, sync::Arc, time::Duration};

use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use gesang_api::ApiProblem;
use gesang_core::{
    Activity, Admission, Error, FencingCapability, InstanceIntent, InstanceObservation,
    InstancePlan, InstanceProvider, InstancePurpose, IsolationLevel, PreparationProgress,
    PreviousWriter, Result, Runtime, RuntimeCapabilities, RuntimeClaim, RuntimeRetirement,
};
use jiff::Timestamp;
use reqwest::{Client, StatusCode, Url, header};
use rustls::{RootCertStore, pki_types::CertificateDer};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

const K8S_PROVIDER_NAME: &str = "gesang.kubernetes";
const K8S_SCHEMA_VERSION: u32 = 1;
const LABEL_AGENT_ID: &str = "gesang.dev/agent-id";
const LABEL_GENERATION: &str = "gesang.dev/generation";
const LABEL_RUNTIME_ID: &str = "gesang.dev/runtime-id";
const LABEL_PURPOSE: &str = "gesang.dev/purpose";
const ANNOTATION_RETAIN_UNTIL: &str = "gesang.dev/retain-until";

/// Kubernetes runtime isolation class and exact capability profile.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum KubernetesRuntimeClass {
    /// Standard Linux kernel namespaces, optionally with user namespaces (`hostUsers: false`).
    NativeLinux {
        /// Optional Kubernetes `RuntimeClass` name.
        runtime_class: Option<String>,
        /// Whether pods request Kubernetes user-namespace isolation (`hostUsers: false`).
        user_namespaces: bool,
    },
    /// gVisor user-space kernel (`runsc`).
    ///
    /// Declares `survives_controller_restart: false` because gVisor's Sentry procfs
    /// does not expose nested `NSpid` mappings required for controller-restart reattachment.
    GVisor {
        /// Kubernetes `RuntimeClass` name (for example `"gvisor"`).
        runtime_class: String,
    },
    /// Kata Containers hardware-virtualized micro-VM.
    KataMicroVm {
        /// Kubernetes `RuntimeClass` name (for example `"kata-clh"` or `"kata-qemu"`).
        runtime_class: String,
    },
    /// AWS Nitro / Firecracker hardware-virtualized micro-VM sandbox.
    NitroSandbox {
        /// Kubernetes `RuntimeClass` name (for example `"nitro"`).
        runtime_class: String,
    },
}

impl KubernetesRuntimeClass {
    /// Returns the exact [`RuntimeCapabilities`] enforced by this runtime class without silent downgrade.
    #[must_use]
    pub fn capabilities(&self) -> RuntimeCapabilities {
        let fencing = BTreeSet::from([
            FencingCapability::ProcessTermination,
            FencingCapability::StorageRevocation,
        ]);
        match self {
            Self::NativeLinux { .. } => RuntimeCapabilities {
                isolation: IsolationLevel::ProcessNamespace,
                survives_controller_restart: true,
                fencing,
                supports_scale_to_zero: true,
            },
            Self::GVisor { .. } => RuntimeCapabilities {
                isolation: IsolationLevel::UserSpaceKernel,
                survives_controller_restart: false,
                fencing,
                supports_scale_to_zero: true,
            },
            Self::KataMicroVm { .. } | Self::NitroSandbox { .. } => RuntimeCapabilities {
                isolation: IsolationLevel::HardwareMicroVm,
                survives_controller_restart: true,
                fencing,
                supports_scale_to_zero: true,
            },
        }
    }

    /// Returns the Kubernetes `spec.runtimeClassName` if configured for this class.
    #[must_use]
    pub fn runtime_class_name(&self) -> Option<&str> {
        match self {
            Self::NativeLinux { runtime_class, .. } => runtime_class.as_deref(),
            Self::GVisor { runtime_class }
            | Self::KataMicroVm { runtime_class }
            | Self::NitroSandbox { runtime_class } => Some(runtime_class.as_str()),
        }
    }

    fn uses_user_namespaces(&self) -> bool {
        matches!(
            self,
            Self::NativeLinux {
                user_namespaces: true,
                ..
            }
        )
    }

    fn validate(&self) -> Result<()> {
        if let Some(name) = self.runtime_class_name()
            && name.trim().is_empty()
        {
            return Err(Error::InvalidCommand(
                "kubernetes runtimeClassName must not be empty".into(),
            ));
        }
        Ok(())
    }
}

/// Configuration for [`KubernetesRuntimeProvider`].
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KubernetesRuntimeConfig {
    /// Base URL of the Kubernetes API server (for example `https://kubernetes.default.svc`).
    pub api_server: String,
    /// Target Kubernetes namespace for Pods and PersistentVolumeClaims.
    pub namespace: String,
    /// ServiceAccount or client Bearer token used for Kubernetes API authentication.
    pub bearer_token: String,
    /// Optional PEM-encoded CA certificate bundle for verifying the API server TLS certificate.
    pub ca_pem: Option<String>,
    /// Selected Kubernetes runtime isolation class.
    pub runtime_class: KubernetesRuntimeClass,
    /// Immutable container image reference.
    pub image: String,
    /// Entrypoint executable and arguments for the runtime container.
    pub command: Vec<String>,
    /// Optional Kubernetes `StorageClass` name for `ReadWriteOncePod` workspace PVCs.
    pub storage_class_name: Option<String>,
    /// Requested persistent workspace volume size (for example `"10Gi"`).
    pub pvc_size: String,
    /// Service port exposed by the runtime container.
    pub service_port: u16,
    /// Per-request timeout for Kubernetes API calls in milliseconds.
    pub request_timeout_ms: u64,
}

impl fmt::Debug for KubernetesRuntimeConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KubernetesRuntimeConfig")
            .field("api_server", &self.api_server)
            .field("namespace", &self.namespace)
            .field("bearer_token", &"<redacted>")
            .field("has_ca_pem", &self.ca_pem.is_some())
            .field("runtime_class", &self.runtime_class)
            .field("image", &self.image)
            .field("command_len", &self.command.len())
            .field("storage_class_name", &self.storage_class_name)
            .field("pvc_size", &self.pvc_size)
            .field("service_port", &self.service_port)
            .field("request_timeout_ms", &self.request_timeout_ms)
            .finish()
    }
}

impl KubernetesRuntimeConfig {
    /// Validates configuration invariants before issuing any Kubernetes API call.
    pub fn validate(&self) -> Result<()> {
        let parsed = Url::parse(&self.api_server)
            .map_err(|_| Error::InvalidCommand("invalid kubernetes api_server URL".into()))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(Error::InvalidCommand(
                "kubernetes api_server must use http or https".into(),
            ));
        }
        if self.namespace.trim().is_empty()
            || self.namespace.contains("..")
            || self
                .namespace
                .contains(|ch: char| matches!(ch, '/' | '?' | '#' | '\0') || ch.is_whitespace())
        {
            return Err(Error::InvalidCommand(
                "kubernetes namespace must be a valid single-segment name".into(),
            ));
        }
        if self.bearer_token.trim().is_empty() {
            return Err(Error::InvalidCommand(
                "kubernetes bearer_token must be non-empty".into(),
            ));
        }
        if self.image.trim().is_empty() || self.image.contains('\0') {
            return Err(Error::InvalidCommand(
                "kubernetes container image must be non-empty".into(),
            ));
        }
        if self.command.is_empty()
            || self.command[0].trim().is_empty()
            || self.command.iter().any(|part| part.contains('\0'))
        {
            return Err(Error::InvalidCommand(
                "kubernetes container command must be non-empty".into(),
            ));
        }
        if self.pvc_size.trim().is_empty() {
            return Err(Error::InvalidCommand(
                "kubernetes pvc_size must be non-empty".into(),
            ));
        }
        if self.service_port == 0 || self.request_timeout_ms == 0 {
            return Err(Error::InvalidCommand(
                "kubernetes service_port and request_timeout_ms must be non-zero".into(),
            ));
        }
        self.runtime_class.validate()?;
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct KubernetesPlanDefinition {
    agent_id: Uuid,
    generation: i64,
    engine_owner: String,
    pvc_name: String,
    runtime_class: KubernetesRuntimeClass,
    image: String,
    command: Vec<String>,
    service_port: u16,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct K8sPod {
    metadata: K8sMetadata,
    #[serde(default)]
    status: Option<K8sPodStatus>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct K8sMetadata {
    name: String,
    #[serde(default)]
    labels: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    deletion_timestamp: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct K8sPodStatus {
    #[serde(default)]
    phase: Option<String>,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct K8sPodList {
    #[serde(default)]
    items: Vec<K8sPod>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct K8sPvc {
    #[serde(default)]
    spec: Option<K8sPvcSpec>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct K8sPvcSpec {
    #[serde(default)]
    access_modes: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct K8sVolumeAttachmentList {
    #[serde(default)]
    items: Vec<K8sVolumeAttachment>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct K8sVolumeAttachment {
    #[serde(default)]
    status: Option<K8sVolumeAttachmentStatus>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct K8sVolumeAttachmentStatus {
    #[serde(default)]
    attached: bool,
}

/// Official Kubernetes [`InstanceProvider`] driver supporting Native Linux, gVisor, Kata, and Nitro.
#[derive(Clone, Debug)]
pub struct KubernetesRuntimeProvider {
    config: KubernetesRuntimeConfig,
    base_url: Url,
    client: Client,
}

impl KubernetesRuntimeProvider {
    /// Constructs a new [`KubernetesRuntimeProvider`] with validated TLS and Bearer authentication.
    pub fn new(config: KubernetesRuntimeConfig) -> Result<Self> {
        config.validate()?;
        let mut normalized = config.api_server.trim_end_matches('/').to_owned();
        normalized.push('/');
        let base_url = Url::parse(&normalized)
            .map_err(|_| Error::InvalidCommand("invalid kubernetes api_server URL".into()))?;

        let mut root_store = RootCertStore::empty();
        if let Some(pem) = &config.ca_pem {
            for cert in parse_pem_certificates(pem)? {
                root_store.add(cert).map_err(|err| {
                    Error::InvalidCommand(format!("invalid kubernetes CA certificate: {err}"))
                })?;
            }
        }

        let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .map_err(|err| Error::InvalidCommand(format!("TLS configuration failed: {err}")))?
        .with_root_certificates(root_store)
        .with_no_client_auth();

        let client = Client::builder()
            .use_preconfigured_tls(tls)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_millis(config.request_timeout_ms))
            .build()
            .map_err(|err| Error::Uncertain(format!("kubernetes HTTP client failed: {err}")))?;

        Ok(Self {
            config,
            base_url,
            client,
        })
    }

    fn pod_name(runtime_id: Uuid) -> String {
        format!("gesang-{runtime_id}")
    }

    fn pvc_name(claim: &RuntimeClaim) -> String {
        if let Some(placement) = &claim.placement
            && !placement.trim().is_empty()
        {
            return placement.clone();
        }
        format!("gesang-ws-{}", claim.agent.id)
    }

    fn endpoint_url(&self, path: &str) -> Result<Url> {
        self.base_url
            .join(path.trim_start_matches('/'))
            .map_err(|_| Error::InvalidCommand("invalid kubernetes API path".into()))
    }

    fn auth_header(&self) -> Result<header::HeaderValue> {
        header::HeaderValue::from_str(&format!("Bearer {}", self.config.bearer_token))
            .map_err(|_| Error::InvalidCommand("invalid kubernetes bearer token".into()))
    }

    async fn get_pod(&self, pod_name: &str) -> Result<Option<K8sPod>> {
        let url = self.endpoint_url(&format!(
            "api/v1/namespaces/{}/pods/{pod_name}",
            self.config.namespace
        ))?;
        let response = self
            .client
            .get(url)
            .header(header::AUTHORIZATION, self.auth_header()?)
            .send()
            .await
            .map_err(|err| Error::Uncertain(format!("kubernetes pod GET failed: {err}")))?;
        match response.status() {
            StatusCode::OK => {
                let pod = response
                    .json::<K8sPod>()
                    .await
                    .map_err(|err| Error::Uncertain(format!("invalid pod JSON: {err}")))?;
                Ok(Some(pod))
            }
            StatusCode::NOT_FOUND => Ok(None),
            status => Err(Error::Uncertain(format!(
                "kubernetes pod GET returned HTTP {status}"
            ))),
        }
    }

    async fn check_storage_revoked(&self, pvc_name: &str) -> Result<bool> {
        let mut url = self.endpoint_url("apis/storage.k8s.io/v1/volumeattachments")?;
        url.query_pairs_mut()
            .append_pair("labelSelector", &format!("gesang.dev/pvc={pvc_name}"));
        let response = self
            .client
            .get(url)
            .header(header::AUTHORIZATION, self.auth_header()?)
            .send()
            .await
            .map_err(|_| Error::FencingRequired)?;
        if response.status() != StatusCode::OK {
            return Err(Error::FencingRequired);
        }
        let list = response
            .json::<K8sVolumeAttachmentList>()
            .await
            .map_err(|_| Error::FencingRequired)?;
        if list.items.is_empty() {
            return Ok(false);
        }
        Ok(list
            .items
            .iter()
            .all(|item| item.status.as_ref().is_some_and(|status| !status.attached)))
    }

    async fn ensure_pvc(&self, pvc_name: &str, agent_id: Uuid) -> Result<()> {
        let get_url = self.endpoint_url(&format!(
            "api/v1/namespaces/{}/persistentvolumeclaims/{pvc_name}",
            self.config.namespace
        ))?;
        let response = self
            .client
            .get(get_url)
            .header(header::AUTHORIZATION, self.auth_header()?)
            .send()
            .await
            .map_err(|err| Error::Uncertain(format!("kubernetes PVC GET failed: {err}")))?;
        match response.status() {
            StatusCode::OK => {
                let pvc = response
                    .json::<K8sPvc>()
                    .await
                    .map_err(|err| Error::Uncertain(format!("invalid PVC JSON: {err}")))?;
                let has_rwo_pod = pvc
                    .spec
                    .as_ref()
                    .is_some_and(|spec| spec.access_modes.iter().any(|m| m == "ReadWriteOncePod"));
                if !has_rwo_pod {
                    return Err(Error::FencingRequired);
                }
                return Ok(());
            }
            StatusCode::NOT_FOUND => {}
            status => {
                return Err(Error::Uncertain(format!(
                    "kubernetes PVC GET returned HTTP {status}"
                )));
            }
        }

        let create_url = self.endpoint_url(&format!(
            "api/v1/namespaces/{}/persistentvolumeclaims",
            self.config.namespace
        ))?;
        let mut spec = json!({
            "accessModes": ["ReadWriteOncePod"],
            "resources": {
                "requests": {
                    "storage": self.config.pvc_size
                }
            }
        });
        if let Some(storage_class) = &self.config.storage_class_name
            && let Some(obj) = spec.as_object_mut()
        {
            obj.insert("storageClassName".into(), json!(storage_class));
        }
        let body = json!({
            "apiVersion": "v1",
            "kind": "PersistentVolumeClaim",
            "metadata": {
                "name": pvc_name,
                "namespace": self.config.namespace,
                "labels": {
                    LABEL_AGENT_ID: agent_id.to_string(),
                }
            },
            "spec": spec,
        });
        let created = self
            .client
            .post(create_url)
            .header(header::AUTHORIZATION, self.auth_header()?)
            .json(&body)
            .send()
            .await
            .map_err(|err| Error::Uncertain(format!("kubernetes PVC create failed: {err}")))?;
        match created.status() {
            StatusCode::OK | StatusCode::CREATED | StatusCode::CONFLICT => Ok(()),
            status => Err(Error::Uncertain(format!(
                "kubernetes PVC create returned HTTP {status}"
            ))),
        }
    }

    fn verify_pod_identity(pod: &K8sPod, runtime: &Runtime) -> bool {
        pod.metadata
            .labels
            .get(LABEL_RUNTIME_ID)
            .is_some_and(|val| val == &runtime.id.to_string())
            && pod
                .metadata
                .labels
                .get(LABEL_GENERATION)
                .is_some_and(|val| val == &runtime.generation.to_string())
            && pod
                .metadata
                .labels
                .get(LABEL_AGENT_ID)
                .is_some_and(|val| val == &runtime.agent_id.to_string())
    }

    fn decode_plan(plan: &InstancePlan) -> Result<KubernetesPlanDefinition> {
        if plan.provider != K8S_PROVIDER_NAME || plan.schema_version != K8S_SCHEMA_VERSION {
            return Err(Error::InvalidCommand(
                "instance plan does not match kubernetes runtime provider".into(),
            ));
        }
        serde_json::from_value(plan.definition.clone()).map_err(Error::Serialization)
    }

    fn build_pod_manifest(
        &self,
        pod_name: &str,
        runtime_id: Uuid,
        plan: &KubernetesPlanDefinition,
    ) -> Value {
        let mut spec = json!({
            "restartPolicy": "Never",
            "containers": [{
                "name": "gesang-runtime",
                "image": plan.image,
                "command": plan.command,
                "ports": [{
                    "containerPort": plan.service_port,
                }],
                "volumeMounts": [{
                    "name": "workspace",
                    "mountPath": "/workspace",
                }]
            }],
            "volumes": [{
                "name": "workspace",
                "persistentVolumeClaim": {
                    "claimName": plan.pvc_name,
                }
            }]
        });
        if let Some(obj) = spec.as_object_mut() {
            if let Some(rc_name) = plan.runtime_class.runtime_class_name() {
                obj.insert("runtimeClassName".into(), json!(rc_name));
            }
            if plan.runtime_class.uses_user_namespaces() {
                obj.insert("hostUsers".into(), json!(false));
            }
        }
        json!({
            "apiVersion": "v1",
            "kind": "Pod",
            "metadata": {
                "name": pod_name,
                "namespace": self.config.namespace,
                "labels": {
                    LABEL_AGENT_ID: plan.agent_id.to_string(),
                    LABEL_GENERATION: plan.generation.to_string(),
                    LABEL_RUNTIME_ID: runtime_id.to_string(),
                    LABEL_PURPOSE: "execution",
                }
            },
            "spec": spec,
        })
    }

    async fn delete_pod(&self, pod_name: &str) -> Result<()> {
        let url = self.endpoint_url(&format!(
            "api/v1/namespaces/{}/pods/{pod_name}",
            self.config.namespace
        ))?;
        let response = self
            .client
            .delete(url)
            .header(header::AUTHORIZATION, self.auth_header()?)
            .send()
            .await
            .map_err(|err| Error::Uncertain(format!("kubernetes pod DELETE failed: {err}")))?;
        match response.status() {
            StatusCode::OK | StatusCode::ACCEPTED | StatusCode::NOT_FOUND => Ok(()),
            status => Err(Error::Uncertain(format!(
                "kubernetes pod DELETE returned HTTP {status}"
            ))),
        }
    }
}

#[async_trait]
impl InstanceProvider for KubernetesRuntimeProvider {
    fn capabilities(&self) -> RuntimeCapabilities {
        self.config.runtime_class.capabilities()
    }

    async fn plan(&self, claim: &RuntimeClaim) -> Result<InstancePlan> {
        if claim.engine_owner.trim().is_empty() || claim.generation <= 0 {
            return Err(Error::InvalidCommand(
                "runtime claim requires a valid engine owner and generation".into(),
            ));
        }
        let definition = KubernetesPlanDefinition {
            agent_id: claim.agent.id,
            generation: claim.generation,
            engine_owner: claim.engine_owner.clone(),
            pvc_name: Self::pvc_name(claim),
            runtime_class: self.config.runtime_class.clone(),
            image: self.config.image.clone(),
            command: self.config.command.clone(),
            service_port: self.config.service_port,
        };
        Ok(InstancePlan {
            purpose: InstancePurpose::Execution,
            provider: K8S_PROVIDER_NAME.into(),
            schema_version: K8S_SCHEMA_VERSION,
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
            Some(previous) => {
                let prev_pod_name = Self::pod_name(previous.id);
                let prev_pod = self
                    .get_pod(&prev_pod_name)
                    .await
                    .map_err(|_| Error::FencingRequired)?;
                match prev_pod {
                    None => PreviousWriter::Terminated(previous.id),
                    Some(pod) => {
                        let phase = pod
                            .status
                            .as_ref()
                            .and_then(|s| s.phase.as_deref())
                            .unwrap_or("");
                        if matches!(phase, "Succeeded" | "Failed") {
                            PreviousWriter::Terminated(previous.id)
                        } else if self.check_storage_revoked(&plan.pvc_name).await? {
                            PreviousWriter::StorageRevoked(previous.id)
                        } else {
                            return Err(Error::FencingRequired);
                        }
                    }
                }
            }
        };

        self.ensure_pvc(&plan.pvc_name, plan.agent_id).await?;

        let pod_name = Self::pod_name(intent.id);
        let manifest = self.build_pod_manifest(&pod_name, intent.id, &plan);
        let create_url =
            self.endpoint_url(&format!("api/v1/namespaces/{}/pods", self.config.namespace))?;
        let response = self
            .client
            .post(create_url)
            .header(header::AUTHORIZATION, self.auth_header()?)
            .json(&manifest)
            .send()
            .await
            .map_err(|err| Error::Uncertain(format!("kubernetes pod create failed: {err}")))?;

        match response.status() {
            StatusCode::OK | StatusCode::CREATED => {}
            StatusCode::CONFLICT => {
                let existing = self
                    .get_pod(&pod_name)
                    .await?
                    .ok_or(Error::RuntimeNotReady)?;
                let expected = Runtime {
                    id: intent.id,
                    agent_id: plan.agent_id,
                    generation: plan.generation,
                    locator: String::new(),
                    engine_owner: plan.engine_owner.clone(),
                };
                if !Self::verify_pod_identity(&existing, &expected) {
                    return Err(Error::StaleGeneration);
                }
            }
            status => {
                return Err(Error::Uncertain(format!(
                    "kubernetes pod create returned HTTP {status}"
                )));
            }
        }

        let locator = format!(
            "http://{pod_name}.{}.svc.cluster.local:{}",
            self.config.namespace, plan.service_port
        );
        Ok(Admission {
            runtime_id: intent.id,
            locator,
            engine_owner: intent.claim.engine_owner.clone(),
            previous_writer,
        })
    }

    async fn activate(&self, intent: &InstanceIntent) -> Result<PreparationProgress> {
        let runtime = intent.runtime.as_ref().ok_or(Error::FencingRequired)?;
        let pod_name = Self::pod_name(runtime.id);
        let Some(pod) = self.get_pod(&pod_name).await? else {
            return Ok(PreparationProgress::Stopped(ApiProblem {
                code: "pod_not_found".into(),
                message: "Admitted Kubernetes pod is missing and cannot be recreated".into(),
            }));
        };
        if !Self::verify_pod_identity(&pod, runtime) {
            return Err(Error::StaleGeneration);
        }
        let phase = pod
            .status
            .as_ref()
            .and_then(|s| s.phase.as_deref())
            .unwrap_or("Unknown");
        match phase {
            "Running" => Ok(PreparationProgress::ExecutionAvailable),
            "Pending" => Ok(PreparationProgress::Pending),
            "Succeeded" | "Failed" => {
                let reason = pod
                    .status
                    .as_ref()
                    .and_then(|s| s.reason.as_deref())
                    .unwrap_or("pod_terminated");
                Ok(PreparationProgress::Stopped(ApiProblem {
                    code: "pod_stopped".into(),
                    message: format!(
                        "Admitted Kubernetes pod terminated with phase {phase}: {reason}"
                    ),
                }))
            }
            _ => Ok(PreparationProgress::Pending),
        }
    }

    async fn observe(&self, runtime: &Runtime) -> Result<InstanceObservation> {
        let pod_name = Self::pod_name(runtime.id);
        let Ok(pod_opt) = self.get_pod(&pod_name).await else {
            return Ok(InstanceObservation::Unknown);
        };
        let Some(pod) = pod_opt else {
            return Ok(InstanceObservation::Stopped);
        };
        if !Self::verify_pod_identity(&pod, runtime) {
            return Ok(InstanceObservation::Unknown);
        }
        let phase = pod
            .status
            .as_ref()
            .and_then(|s| s.phase.as_deref())
            .unwrap_or("Unknown");
        match phase {
            "Succeeded" | "Failed" => Ok(InstanceObservation::Stopped),
            "Running" => {
                if pod.metadata.deletion_timestamp.is_some() {
                    Ok(InstanceObservation::Live(Activity::Unknown))
                } else {
                    Ok(InstanceObservation::Live(Activity::Waiting))
                }
            }
            "Pending" => Ok(InstanceObservation::Live(Activity::Active)),
            _ => Ok(InstanceObservation::Unknown),
        }
    }

    async fn retain_until(&self, runtime: &Runtime, until: Timestamp) -> Result<()> {
        let pod_name = Self::pod_name(runtime.id);
        let url = self.endpoint_url(&format!(
            "api/v1/namespaces/{}/pods/{pod_name}",
            self.config.namespace
        ))?;
        let patch = json!({
            "metadata": {
                "annotations": {
                    ANNOTATION_RETAIN_UNTIL: until.to_string(),
                }
            }
        });
        let response = self
            .client
            .patch(url)
            .header(header::AUTHORIZATION, self.auth_header()?)
            .header(header::CONTENT_TYPE, "application/merge-patch+json")
            .json(&patch)
            .send()
            .await
            .map_err(|err| Error::Uncertain(format!("kubernetes pod PATCH failed: {err}")))?;
        match response.status() {
            StatusCode::OK => {
                let pod = response
                    .json::<K8sPod>()
                    .await
                    .map_err(|err| Error::Uncertain(format!("invalid patched pod JSON: {err}")))?;
                if !Self::verify_pod_identity(&pod, runtime) {
                    return Err(Error::StaleGeneration);
                }
                Ok(())
            }
            StatusCode::NOT_FOUND => Err(Error::RuntimeNotReady),
            status => Err(Error::Uncertain(format!(
                "kubernetes pod PATCH returned HTTP {status}"
            ))),
        }
    }

    async fn stop(&self, runtime: &Runtime) -> Result<()> {
        // Delete only the Pod; the ReadWriteOncePod PVC is preserved for scale-to-zero.
        self.delete_pod(&Self::pod_name(runtime.id)).await
    }

    async fn retire(&self, retirement: &RuntimeRetirement) -> Result<()> {
        if let Some(previous) = &retirement.previous {
            let pod_name = Self::pod_name(previous.id);
            self.delete_pod(&pod_name)
                .await
                .map_err(|_| Error::FencingRequired)?;
            match self.observe(previous).await {
                Ok(InstanceObservation::Stopped) => {}
                _ => return Err(Error::FencingRequired),
            }
        }

        let mut list_url =
            self.endpoint_url(&format!("api/v1/namespaces/{}/pods", self.config.namespace))?;
        list_url.query_pairs_mut().append_pair(
            "labelSelector",
            &format!("{LABEL_AGENT_ID}={}", retirement.binding.agent.id),
        );
        let response = self
            .client
            .get(list_url)
            .header(header::AUTHORIZATION, self.auth_header()?)
            .send()
            .await
            .map_err(|_| Error::FencingRequired)?;
        if response.status() != StatusCode::OK {
            return Err(Error::FencingRequired);
        }
        let list = response
            .json::<K8sPodList>()
            .await
            .map_err(|_| Error::FencingRequired)?;
        for pod in list.items {
            let generation = pod
                .metadata
                .labels
                .get(LABEL_GENERATION)
                .and_then(|val| val.parse::<i64>().ok());
            if let Some(gen_val) = generation
                && gen_val <= retirement.generation
            {
                let phase = pod
                    .status
                    .as_ref()
                    .and_then(|s| s.phase.as_deref())
                    .unwrap_or("");
                if !matches!(phase, "Succeeded" | "Failed") {
                    self.delete_pod(&pod.metadata.name)
                        .await
                        .map_err(|_| Error::FencingRequired)?;
                    let after = self
                        .get_pod(&pod.metadata.name)
                        .await
                        .map_err(|_| Error::FencingRequired)?;
                    if let Some(remaining) = after {
                        let remaining_phase = remaining
                            .status
                            .as_ref()
                            .and_then(|s| s.phase.as_deref())
                            .unwrap_or("");
                        if !matches!(remaining_phase, "Succeeded" | "Failed") {
                            return Err(Error::FencingRequired);
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

fn parse_pem_certificates(pem: &str) -> Result<Vec<CertificateDer<'static>>> {
    const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
    const END: &str = "-----END CERTIFICATE-----";
    let mut certs = Vec::new();
    let mut rest = pem;
    while let Some(start) = rest.find(BEGIN) {
        let after_begin = &rest[start + BEGIN.len()..];
        let Some(end) = after_begin.find(END) else {
            return Err(Error::InvalidCommand(
                "unterminated PEM certificate block".into(),
            ));
        };
        let b64: String = after_begin[..end]
            .chars()
            .filter(|ch| !ch.is_whitespace())
            .collect();
        let der = BASE64_STANDARD
            .decode(b64.as_bytes())
            .map_err(|_| Error::InvalidCommand("invalid base64 in PEM certificate".into()))?;
        certs.push(CertificateDer::from(der));
        rest = &after_begin[end + END.len()..];
    }
    if certs.is_empty() {
        return Err(Error::InvalidCommand(
            "PEM CA bundle contained no certificates".into(),
        ));
    }
    Ok(certs)
}
