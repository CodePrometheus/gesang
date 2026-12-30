use std::collections::BTreeSet;

use async_trait::async_trait;
use gesang_api::{Agent, ApiProblem, CapabilityScope, CommandAuthorization};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::{
    CoordinationTransaction, Error, InstanceIntent, InstancePlan, PreparationProgress, Result,
};

/// An issuer and subject already authenticated by the embedding host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedIdentity {
    /// Exact trusted identity issuer, including its deployment scope.
    pub issuer: String,
    /// Stable issuer-local subject; an email address is not a cross-issuer identity.
    pub subject: String,
}

/// A persisted platform identity binding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Owner {
    /// Platform identity used for tenant isolation.
    pub id: Uuid,
}

/// Immutable identity and placement needed by trusted host resource adapters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentBinding {
    /// Stable logical agent and authenticated platform owner.
    pub agent: Agent,
    /// Owner identity in the execution service's existing store.
    pub engine_owner: String,
    /// Host-owned workspace locator, independent of any running instance.
    pub placement: Option<String>,
    /// Sorted physical resource identities, each exclusively bound to this agent.
    pub workspace_keys: Vec<String>,
}

/// The admitted execution instance for one logical agent.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Runtime {
    /// Concrete instance identity, distinct from the stable logical agent.
    pub id: Uuid,
    /// Agent whose execution store this runtime may access.
    pub agent_id: Uuid,
    /// Fencing generation checked before every new action.
    pub generation: i64,
    /// Host-owned connection locator, never supplied by an untrusted client.
    pub locator: String,
    /// Owner identity within the isolated execution service.
    pub engine_owner: String,
}

/// Controller admission intent persisted before provisioning side effects.
#[derive(Clone, Debug)]
pub struct RuntimeClaim {
    /// Stable logical agent and owner.
    pub agent: Agent,
    /// Existing execution-local owner that provisioning must preserve.
    pub engine_owner: String,
    /// Immutable host placement binding used to adopt an existing workspace.
    pub placement: Option<String>,
    /// Sorted physical resource identities whose ownership the provider must verify.
    pub workspace_keys: Vec<String>,
    /// Current controller process identity.
    pub controller_id: Uuid,
    /// Generation allocated by the transactional store.
    pub generation: i64,
    /// Database-observed lease deadline.
    pub expires_at: Timestamp,
    /// Previous admitted writer requiring independent fencing evidence.
    pub previous: Option<Runtime>,
}

/// Evidence obtained by a trusted provider before admitting a replacement writer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreviousWriter {
    /// The provider established that no previous writer exists.
    Absent,
    /// The exact prior instance and its protected process subtree have stopped.
    Terminated(Uuid),
    /// The storage backend revoked all prior-instance I/O capability.
    StorageRevoked(Uuid),
}

/// A provider's completed writer handoff, subject to final generation validation.
#[derive(Clone, Debug)]
pub struct Admission {
    /// Newly admitted instance identity.
    pub runtime_id: Uuid,
    /// Connection locator verified by the host.
    pub locator: String,
    /// Execution-local owner preserving existing data ownership.
    pub engine_owner: String,
    /// Independent evidence that the previous writer cannot continue writing.
    pub previous_writer: PreviousWriter,
}

/// Observation used by lifecycle policy; unknown is never treated as idle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activity {
    /// Work is active or has not reached a durable waiting point.
    Active,
    /// Work is durably waiting with no attached execution to preserve.
    Waiting,
    /// The provider cannot establish the current activity state.
    Unknown,
}

/// Independently observed instance liveness, distinct from engine activity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstanceObservation {
    /// The instance exists and its activity observation is available.
    Live(Activity),
    /// The provider verified that this exact instance has stopped.
    Stopped,
    /// Liveness cannot be established; replacement admission remains fenced.
    Unknown,
}

/// The execution scheduler's actual need for a live process or a future wake.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wake {
    /// Runnable, running, or still-recovering execution exists.
    pub active: bool,
    /// Earliest absolute deadline reported by the execution authority.
    pub at: Option<Timestamp>,
}

/// Nonblocking storage restoration status while the controller keeps renewing its lease.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnginePreparation {
    /// The same instance is still opening and verifying its protected storage.
    Pending,
    /// Storage is restored and the execution scheduler remains paused.
    Ready,
}

/// Host authority checked in the same transaction as command admission.
#[async_trait]
pub trait CommandAdmissionCheck: Send + Sync {
    /// Verifies current caller authority before the transaction reads the agent or its commands.
    ///
    /// A rejection rolls back admission. Resolve external network calls before starting the transaction.
    async fn authorize(&self, tx: &mut CoordinationTransaction<'_, '_>) -> Result<()>;
}

/// Capabilities derived by the trusted adapter from a validated command.
#[derive(Clone, Debug)]
pub struct CommandRequirements {
    /// Trusted adapter classification, never taken from the caller's authorization claim.
    pub authority: RequiredAuthority,
    /// Exact capabilities and resources required for admission.
    pub scopes: Vec<CapabilityScope>,
}

/// Authorization class derived from a validated upstream operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequiredAuthority {
    /// Owner-only control may quiesce existing work without granting new execution.
    OwnerControl,
    /// New execution requires a current task delegation.
    TaskGrant,
}

/// A definitive execution acknowledgement, distinct from transport uncertainty.
#[derive(Clone, Debug)]
pub enum ExecutionResponse {
    /// Original durable upstream acceptance receipt.
    Accepted(Value),
    /// Rejection known not to have accepted this command.
    Rejected(ApiProblem),
}

/// Host-validated envelope for an existing execution authority.
#[derive(Clone, Debug)]
pub struct Dispatch {
    /// Stable identifier shared by the outbox and upstream deduplication.
    pub request_id: Uuid,
    /// Current admitted writer instance.
    pub runtime: Runtime,
    /// Verified owner-control or execution-delegation admission.
    pub authorization: CommandAuthorization,
    /// Validated upstream command, without a second platform state machine.
    pub command: Value,
}

/// Containment boundary enforced by an [`InstanceProvider`] for allocated runtimes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum IsolationLevel {
    /// Unsandboxed host OS process separation (per-user directories and credentials, no OS namespace sandbox).
    HostProcess,
    /// Operating-system process and namespace isolation (for example `bwrap` or standard containers).
    ProcessNamespace,
    /// User-space kernel sandbox boundary (for example gVisor).
    UserSpaceKernel,
    /// Hardware-virtualized micro-VM boundary (for example Firecracker or Kata).
    HardwareMicroVm,
}

impl IsolationLevel {
    fn as_str(self) -> &'static str {
        match self {
            Self::HostProcess => "hostProcess",
            Self::ProcessNamespace => "processNamespace",
            Self::UserSpaceKernel => "userSpaceKernel",
            Self::HardwareMicroVm => "hardwareMicroVm",
        }
    }
}

/// Independent writer-fencing proof mechanism supported by an [`InstanceProvider`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FencingCapability {
    /// Provider can prove the exact prior runtime instance and its process subtree have stopped.
    ProcessTermination,
    /// Storage backend can independently revoke all I/O capability of the prior runtime instance.
    StorageRevocation,
}

impl FencingCapability {
    fn as_str(self) -> &'static str {
        match self {
            Self::ProcessTermination => "processTermination",
            Self::StorageRevocation => "storageRevocation",
        }
    }
}

/// Explicit runtime capabilities declared by an [`InstanceProvider`] without silent downgrade.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeCapabilities {
    /// Strongest containment boundary enforced for allocated runtime instances.
    pub isolation: IsolationLevel,
    /// Whether an already-admitted runtime survives controller restarts and can be reattached.
    pub survives_controller_restart: bool,
    /// Independent fencing proof mechanisms the provider can produce before writer handoff.
    pub fencing: BTreeSet<FencingCapability>,
    /// Whether the provider supports stopping idle instances and waking them on demand without losing state.
    pub supports_scale_to_zero: bool,
}

impl RuntimeCapabilities {
    /// Verifies that declared provider capabilities satisfy `required`, failing closed on any gap.
    pub fn validate_against(&self, required: &RequiredCapabilities) -> Result<()> {
        if self.fencing.is_empty() {
            return Err(Error::UnsupportedCapabilities(
                "provider must declare at least one independent fencing proof".into(),
            ));
        }
        if let Some(minimum) = required.minimum_isolation
            && self.isolation < minimum
        {
            return Err(Error::UnsupportedCapabilities(format!(
                "isolation level {} is below required {}",
                self.isolation.as_str(),
                minimum.as_str()
            )));
        }
        if required.requires_controller_restart_survival && !self.survives_controller_restart {
            return Err(Error::UnsupportedCapabilities(
                "provider does not preserve admitted runtimes across controller restarts".into(),
            ));
        }
        if required.requires_scale_to_zero && !self.supports_scale_to_zero {
            return Err(Error::UnsupportedCapabilities(
                "provider does not support idle scale-to-zero reclamation".into(),
            ));
        }
        for proof in &required.required_fencing {
            if !self.fencing.contains(proof) {
                return Err(Error::UnsupportedCapabilities(format!(
                    "provider does not support required fencing proof {}",
                    proof.as_str()
                )));
            }
        }
        Ok(())
    }
}

/// Minimum runtime capabilities required by deployment policy or an admission boundary.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RequiredCapabilities {
    /// Minimum isolation boundary required for runtime admission, if any.
    #[serde(default)]
    pub minimum_isolation: Option<IsolationLevel>,
    /// Requires the provider to preserve admitted runtimes across controller restarts.
    #[serde(default)]
    pub requires_controller_restart_survival: bool,
    /// Independent fencing proof mechanisms that the provider must support.
    #[serde(default)]
    pub required_fencing: BTreeSet<FencingCapability>,
    /// Requires the provider to support idle scale-to-zero reclamation.
    #[serde(default)]
    pub requires_scale_to_zero: bool,
}

impl RequiredCapabilities {
    /// Returns `true` when no extra capability constraints beyond baseline fencing are requested.
    pub fn is_default(&self) -> bool {
        self == &Self::default()
    }
}

/// Host provisioning with an explicit independent writer-fencing obligation.
#[async_trait]
pub trait InstanceProvider: Send + Sync {
    /// Declares the provider's actual runtime containment, survival, fencing, and reclamation capabilities.
    fn capabilities(&self) -> RuntimeCapabilities;
    /// Resolves a versioned nonsecret definition without changing infrastructure.
    async fn plan(&self, _claim: &RuntimeClaim) -> Result<InstancePlan> {
        Err(Error::InvalidCommand(
            "instance planning is not configured".into(),
        ))
    }
    /// Fences prior writers and allocates an exact gated instance without starting it.
    async fn allocate(&self, _intent: &InstanceIntent) -> Result<Admission> {
        Err(Error::FencingRequired)
    }
    /// Starts or observes the same admitted allocation; it must never recreate a missing instance.
    async fn activate(&self, _intent: &InstanceIntent) -> Result<PreparationProgress> {
        Err(Error::RuntimeNotReady)
    }
    /// Distinguishes a verified stopped instance from unavailable observations.
    async fn observe(&self, runtime: &Runtime) -> Result<InstanceObservation>;
    /// Protects an instance from host reclamation until the supplied deadline.
    async fn retain_until(&self, runtime: &Runtime, until: Timestamp) -> Result<()>;
    /// Requests and verifies a safe stop, preserving persistent execution records.
    async fn stop(&self, runtime: &Runtime) -> Result<()>;
    /// Stops and independently verifies every launch through the retirement generation.
    async fn retire(&self, _retirement: &crate::RuntimeRetirement) -> Result<()> {
        Err(Error::FencingRequired)
    }
}

/// Versioned execution adapter; the upstream store remains authoritative.
#[async_trait]
pub trait EngineBridge: Send + Sync {
    /// Authenticates and restores storage with execution scheduling still paused.
    async fn prepare(&self, _runtime: &Runtime) -> Result<EnginePreparation> {
        Err(Error::RuntimeNotReady)
    }
    /// Validates the command and derives host-required admission scopes.
    fn requirements(&self, command: &Value) -> Result<CommandRequirements>;
    /// Validates admission against embedded delegation references before persistence or delivery.
    fn authorize_command(
        &self,
        command: &Value,
        authorization: &CommandAuthorization,
    ) -> Result<CommandRequirements> {
        let requirements = self.requirements(command)?;
        match (authorization, requirements.authority) {
            (CommandAuthorization::Owner, RequiredAuthority::OwnerControl)
                if requirements.scopes.is_empty() => {}
            (CommandAuthorization::Grant { .. }, RequiredAuthority::TaskGrant) => {}
            _ => return Err(Error::Forbidden),
        }
        Ok(requirements)
    }
    /// Reconciles an uncertain delivery before any attempt to send it again.
    async fn request(&self, runtime: &Runtime, request_id: Uuid) -> Result<Option<Value>>;
    /// Delivers with stable identity; transport failure must remain uncertain.
    async fn execute(&self, dispatch: &Dispatch) -> Result<ExecutionResponse>;
    /// Queries actual scheduler wake requirements.
    async fn wake(&self, runtime: &Runtime) -> Result<Wake>;
    /// Resumes the existing scheduler; calling this twice is safe.
    async fn resume(&self, runtime: &Runtime) -> Result<()>;
    /// Reads an upstream goal snapshot without maintaining a platform copy.
    async fn snapshot(&self, runtime: &Runtime, goal_id: &str) -> Result<Value>;
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod capabilities_tests {
    use super::*;
    use serde_json::json;

    fn full_capabilities() -> RuntimeCapabilities {
        RuntimeCapabilities {
            isolation: IsolationLevel::HardwareMicroVm,
            survives_controller_restart: true,
            fencing: BTreeSet::from([
                FencingCapability::ProcessTermination,
                FencingCapability::StorageRevocation,
            ]),
            supports_scale_to_zero: true,
        }
    }

    #[test]
    fn runtime_capabilities_serialize_and_deserialize_camel_case() {
        let caps = full_capabilities();
        let encoded = serde_json::to_value(&caps).unwrap();
        assert_eq!(
            encoded,
            json!({
                "isolation": "hardwareMicroVm",
                "survivesControllerRestart": true,
                "fencing": ["processTermination", "storageRevocation"],
                "supportsScaleToZero": true,
            })
        );
        assert_eq!(
            serde_json::from_value::<RuntimeCapabilities>(encoded).unwrap(),
            caps
        );

        let required = RequiredCapabilities {
            minimum_isolation: Some(IsolationLevel::UserSpaceKernel),
            requires_controller_restart_survival: true,
            required_fencing: BTreeSet::from([FencingCapability::StorageRevocation]),
            requires_scale_to_zero: true,
        };
        let encoded_req = serde_json::to_value(&required).unwrap();
        assert_eq!(
            encoded_req,
            json!({
                "minimumIsolation": "userSpaceKernel",
                "requiresControllerRestartSurvival": true,
                "requiredFencing": ["storageRevocation"],
                "requiresScaleToZero": true,
            })
        );
        assert!(
            serde_json::from_value::<RequiredCapabilities>(json!({ "unknownField": true }))
                .is_err()
        );
    }

    #[test]
    fn validate_against_enforces_fail_closed_capability_boundaries() {
        let mut caps = RuntimeCapabilities {
            isolation: IsolationLevel::UserSpaceKernel,
            survives_controller_restart: true,
            fencing: BTreeSet::from([FencingCapability::ProcessTermination]),
            supports_scale_to_zero: true,
        };

        // Higher or equal isolation satisfies minimum requirement.
        let strict = RequiredCapabilities {
            minimum_isolation: Some(IsolationLevel::ProcessNamespace),
            requires_controller_restart_survival: true,
            required_fencing: BTreeSet::from([FencingCapability::ProcessTermination]),
            requires_scale_to_zero: true,
        };
        assert!(caps.validate_against(&strict).is_ok());

        // Insufficient isolation fails closed.
        let vm_only = RequiredCapabilities {
            minimum_isolation: Some(IsolationLevel::HardwareMicroVm),
            ..RequiredCapabilities::default()
        };
        assert!(matches!(
            caps.validate_against(&vm_only),
            Err(Error::UnsupportedCapabilities(_))
        ));

        // Missing controller restart survival fails closed.
        caps.survives_controller_restart = false;
        assert!(matches!(
            caps.validate_against(&RequiredCapabilities {
                requires_controller_restart_survival: true,
                ..RequiredCapabilities::default()
            }),
            Err(Error::UnsupportedCapabilities(_))
        ));
        caps.survives_controller_restart = true;

        // Missing scale-to-zero support fails closed.
        caps.supports_scale_to_zero = false;
        assert!(matches!(
            caps.validate_against(&RequiredCapabilities {
                requires_scale_to_zero: true,
                ..RequiredCapabilities::default()
            }),
            Err(Error::UnsupportedCapabilities(_))
        ));
        caps.supports_scale_to_zero = true;

        // Missing required fencing proof fails closed.
        assert!(matches!(
            caps.validate_against(&RequiredCapabilities {
                required_fencing: BTreeSet::from([FencingCapability::StorageRevocation]),
                ..RequiredCapabilities::default()
            }),
            Err(Error::UnsupportedCapabilities(_))
        ));

        // Empty fencing declaration fails closed even under default requirements.
        caps.fencing.clear();
        assert!(matches!(
            caps.validate_against(&RequiredCapabilities::default()),
            Err(Error::UnsupportedCapabilities(_))
        ));
    }
}
