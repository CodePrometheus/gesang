use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};

use gesang_api::{ApiProblem, CommandAuthorization, CommandReceipt, CommandSubmission};
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    AdoptionBoundary, Configuration, ConfigurationAccess, ConfigurationCenter, ConfigurationScope,
    CoordinationStore, Dispatch, EngineBridge, EnginePreparation, Error, ExecutionResponse,
    InstanceIntent, InstanceObservation, InstancePhase, InstanceProvider, InstancePurpose, Owner,
    PreparationProgress, PreviousWriter, RequiredAuthority, RequiredCapabilities, Result, Runtime,
    Schedule, ScheduleDefinition, Store, WebhookTrigger, WebhookTriggerDefinition,
};

/// The source of a failure while recovering persisted work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryLane {
    /// The host's published runtime policy could not be resolved.
    Policy,
    /// A persisted command could not be delivered or reconciled.
    Delivery,
    /// A due execution instance could not be resumed.
    Wake,
    /// A prior execution instance could not be verified retired.
    Retirement,
    /// A due 7x24 schedule could not be fired.
    Schedule,
    /// An idle runtime could not be evaluated or reclaimed.
    Reclaim,
}

/// Explicit deployment timing policy; no hidden lease, retry, or history limits are supplied.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RuntimePolicy {
    /// Controller lease and corresponding provider retention interval.
    #[serde(rename = "leaseMs", with = "duration_ms")]
    pub lease: SignedDuration,
    /// Maximum ownership interval for one delivery or wake attempt before reconciliation.
    #[serde(rename = "deliveryLeaseMs", with = "duration_ms")]
    pub delivery_lease: SignedDuration,
    /// Earliest next attempt after uncertain transport or provider results.
    #[serde(rename = "retryDelayMs", with = "duration_ms")]
    pub retry_delay: SignedDuration,
    /// Persistent recovery deadline, shorter than the controller lease.
    #[serde(rename = "recoveryIntervalMs", with = "duration_ms")]
    pub recovery_interval: SignedDuration,
    /// Minimum provider capabilities required before admitting or scheduling runtimes.
    #[serde(
        default,
        rename = "requiredCapabilities",
        skip_serializing_if = "RequiredCapabilities::is_default"
    )]
    pub required_capabilities: RequiredCapabilities,
}

impl RuntimePolicy {
    /// Rejects nonpositive timing policy and recovery deadlines that exceed the lease.
    pub fn validate(&self) -> Result<()> {
        for duration in [
            self.lease,
            self.delivery_lease,
            self.retry_delay,
            self.recovery_interval,
        ] {
            if duration.as_millis() <= 0
                || duration.subsec_nanos() % 1_000_000 != 0
                || Timestamp::now().checked_add(duration).is_err()
            {
                return Err(Error::InvalidCommand(
                    "runtime policy durations must be positive exact milliseconds with representable deadlines".into(),
                ));
            }
        }
        if self.recovery_interval >= self.lease {
            return Err(Error::InvalidCommand(
                "recovery interval must be shorter than the runtime lease".into(),
            ));
        }
        Ok(())
    }
}

impl Configuration for RuntimePolicy {
    const COMPONENT: &'static str = "host.runtime";
    const SCHEMA_VERSION: u32 = 1;
    const ADOPTION_BOUNDARY: AdoptionBoundary = AdoptionBoundary::Live;

    fn validate(
        &self,
        scope: &ConfigurationScope,
        secrets: &std::collections::BTreeSet<String>,
    ) -> Result<()> {
        if scope != &ConfigurationScope::Deployment || !secrets.is_empty() {
            return Err(Error::Forbidden);
        }
        self.validate()
    }
}

/// Optional idle scale-to-zero policy published via [`ConfigurationCenter`].
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct IdleReclaimPolicy {
    /// Continuous inactive duration after which an idle runtime may be reclaimed.
    #[serde(
        default,
        rename = "idleReclaimAfterMs",
        with = "optional_duration_ms",
        skip_serializing_if = "Option::is_none"
    )]
    pub idle_reclaim_after: Option<SignedDuration>,
}

impl IdleReclaimPolicy {
    /// Rejects nonpositive or sub-millisecond reclamation durations.
    pub fn validate(&self) -> Result<()> {
        if let Some(duration) = self.idle_reclaim_after {
            validate_positive_ms(duration)?;
        }
        Ok(())
    }
}

impl Configuration for IdleReclaimPolicy {
    const COMPONENT: &'static str = "host.runtime.idle";
    const SCHEMA_VERSION: u32 = 1;
    const ADOPTION_BOUNDARY: AdoptionBoundary = AdoptionBoundary::Live;

    fn validate(
        &self,
        scope: &ConfigurationScope,
        secrets: &std::collections::BTreeSet<String>,
    ) -> Result<()> {
        if scope != &ConfigurationScope::Deployment || !secrets.is_empty() {
            return Err(Error::Forbidden);
        }
        self.validate()
    }
}

fn validate_positive_ms(duration: SignedDuration) -> Result<()> {
    if duration.as_millis() <= 0
        || duration.subsec_nanos() % 1_000_000 != 0
        || Timestamp::now().checked_add(duration).is_err()
    {
        return Err(Error::InvalidCommand(
            "runtime policy durations must be positive exact milliseconds with representable deadlines".into(),
        ));
    }
    Ok(())
}

mod optional_duration_ms {
    use jiff::SignedDuration;
    use serde::{Deserialize, Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(
        value: &Option<SignedDuration>,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        match value {
            Some(duration) => {
                let millis =
                    i64::try_from(duration.as_millis()).map_err(serde::ser::Error::custom)?;
                if millis == i64::MIN {
                    return Err(serde::ser::Error::custom("duration is out of range"));
                }
                serializer.serialize_some(&millis)
            }
            None => serializer.serialize_none(),
        }
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Option<SignedDuration>, D::Error> {
        let value = Option::<i64>::deserialize(deserializer)?;
        match value {
            Some(i64::MIN) => Err(serde::de::Error::custom("duration is out of range")),
            Some(millis) => Ok(Some(SignedDuration::from_millis(millis))),
            None => Ok(None),
        }
    }
}

mod duration_ms {
    use jiff::SignedDuration;
    use serde::{Deserialize, Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(
        value: &SignedDuration,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        let millis = i64::try_from(value.as_millis()).map_err(serde::ser::Error::custom)?;
        if millis == i64::MIN {
            return Err(serde::ser::Error::custom("duration is out of range"));
        }
        serializer.serialize_i64(millis)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<SignedDuration, D::Error> {
        let value = i64::deserialize(deserializer)?;
        if value == i64::MIN {
            return Err(serde::de::Error::custom("duration is out of range"));
        }
        Ok(SignedDuration::from_millis(value))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod timing_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn runtime_policy_keeps_signed_integer_milliseconds() {
        let mut fixture = json!({
            "leaseMs": 60000,
            "deliveryLeaseMs": 10000,
            "retryDelayMs": -1,
            "recoveryIntervalMs": 5000,
        });
        let policy: RuntimePolicy = serde_json::from_value(fixture.clone()).unwrap();
        assert_eq!(policy.retry_delay, SignedDuration::from_millis(-1));
        assert_eq!(serde_json::to_value(&policy).unwrap(), fixture);
        assert!(policy.validate().is_err());

        fixture["retryDelayMs"] = json!(i64::MIN);
        assert!(serde_json::from_value::<RuntimePolicy>(fixture.clone()).is_err());

        fixture["retryDelayMs"] = json!(250);
        let mut policy: RuntimePolicy = serde_json::from_value(fixture.clone()).unwrap();
        assert!(policy.validate().is_ok());
        policy.retry_delay += SignedDuration::from_nanos(1);
        assert!(policy.validate().is_err());
        assert_eq!(serde_json::to_value(policy).unwrap(), fixture);
    }
}

#[derive(Debug)]
enum PolicySource {
    Fixed(RuntimePolicy),
    Published {
        center: ConfigurationCenter,
        access: ConfigurationAccess,
    },
}

impl PolicySource {
    async fn get(&self, consumer_id: Uuid) -> Result<RuntimePolicy> {
        match self {
            Self::Fixed(policy) => Ok(policy.clone()),
            Self::Published { center, access } => Ok(center
                .current_for_consumer::<RuntimePolicy>(
                    access,
                    &ConfigurationScope::Deployment,
                    consumer_id,
                )
                .await?
                .values),
        }
    }
}

/// Shared authorization, delivery, and runtime coordination used by independent hosts.
pub struct Kernel<S: CoordinationStore + ?Sized = Store> {
    store: Arc<S>,
    provider: Arc<dyn InstanceProvider>,
    engine: Arc<dyn EngineBridge>,
    controller_id: Uuid,
    policy: PolicySource,
    idle_reclaim_after: Option<SignedDuration>,
    admission_locks: Mutex<HashMap<Uuid, Weak<tokio::sync::Mutex<()>>>>,
}

impl<S: CoordinationStore + ?Sized> std::fmt::Debug for Kernel<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Kernel")
            .field("controller_id", &self.controller_id)
            .field("policy", &self.policy)
            .finish_non_exhaustive()
    }
}

impl Kernel {
    /// Constructs one controller with the built-in coordination store and explicit policy.
    pub fn new(
        store: Store,
        provider: Arc<dyn InstanceProvider>,
        engine: Arc<dyn EngineBridge>,
        policy: RuntimePolicy,
    ) -> Result<Self> {
        Self::with_coordination_store(Arc::new(store), provider, engine, policy)
    }

    /// Atomically verifies an external caller's authority and accepts platform delivery.
    ///
    /// The external check and the kernel's own owner and delegation checks use
    /// the command's admission transaction.
    pub async fn submit_checked(
        &self,
        owner: &Owner,
        agent_id: Uuid,
        command: &CommandSubmission,
        check: &dyn crate::CommandAdmissionCheck,
    ) -> Result<CommandReceipt> {
        let requirements = self
            .engine
            .authorize_command(&command.command, &command.authorization)?;
        self.store
            .enqueue_checked(owner, agent_id, command, &requirements, Some(check))
            .await
    }

    /// Uses the built-in store and records each controller's published policy adoption.
    pub async fn with_configuration(
        store: Store,
        provider: Arc<dyn InstanceProvider>,
        engine: Arc<dyn EngineBridge>,
        center: ConfigurationCenter,
        access: ConfigurationAccess,
    ) -> Result<Self> {
        Self::with_coordination_store_and_configuration(
            Arc::new(store),
            provider,
            engine,
            center,
            access,
        )
        .await
    }

    /// Validates command authorization and creates a durable 7x24 schedule for `agent_id`.
    pub async fn create_schedule(
        &self,
        owner: &Owner,
        agent_id: Uuid,
        definition: &ScheduleDefinition,
    ) -> Result<Schedule> {
        let requirements = self
            .engine
            .authorize_command(&definition.payload, &definition.authorization)?;
        self.store
            .create_schedule(owner, agent_id, definition, &requirements)
            .await
    }

    /// Validates command authorization and creates a durable HMAC-SHA256 webhook trigger.
    pub async fn create_webhook_trigger(
        &self,
        owner: &Owner,
        agent_id: Uuid,
        definition: &WebhookTriggerDefinition,
    ) -> Result<WebhookTrigger> {
        let requirements = self
            .engine
            .authorize_command(&definition.payload, &definition.authorization)?;
        self.store
            .create_webhook_trigger(owner, agent_id, definition, &requirements)
            .await
    }
}

impl<S: CoordinationStore + ?Sized> Kernel<S> {
    /// Constructs a controller with host-supplied durable coordination and fixed policy.
    pub fn with_coordination_store(
        store: Arc<S>,
        provider: Arc<dyn InstanceProvider>,
        engine: Arc<dyn EngineBridge>,
        policy: RuntimePolicy,
    ) -> Result<Self> {
        policy.validate()?;
        provider
            .capabilities()
            .validate_against(&policy.required_capabilities)?;
        Ok(Self::assemble(
            store,
            provider,
            engine,
            Uuid::new_v4(),
            PolicySource::Fixed(policy),
        ))
    }

    /// Uses host-supplied durable coordination with published runtime settings.
    pub async fn with_coordination_store_and_configuration(
        store: Arc<S>,
        provider: Arc<dyn InstanceProvider>,
        engine: Arc<dyn EngineBridge>,
        center: ConfigurationCenter,
        access: ConfigurationAccess,
    ) -> Result<Self> {
        let controller_id = Uuid::new_v4();
        let policy = PolicySource::Published { center, access };
        let current = policy.get(controller_id).await?;
        provider
            .capabilities()
            .validate_against(&current.required_capabilities)?;
        Ok(Self::assemble(
            store,
            provider,
            engine,
            controller_id,
            policy,
        ))
    }

    fn assemble(
        store: Arc<S>,
        provider: Arc<dyn InstanceProvider>,
        engine: Arc<dyn EngineBridge>,
        controller_id: Uuid,
        policy: PolicySource,
    ) -> Self {
        Self {
            store,
            provider,
            engine,
            controller_id,
            policy,
            idle_reclaim_after: None,
            admission_locks: Mutex::new(HashMap::new()),
        }
    }

    /// Configures continuous idle scale-to-zero reclamation after `duration` of inactivity.
    pub fn with_idle_reclaim_after(mut self, duration: SignedDuration) -> Result<Self> {
        validate_positive_ms(duration)?;
        self.idle_reclaim_after = Some(duration);
        Ok(self)
    }

    async fn effective_idle_reclaim_after(&self) -> Result<Option<SignedDuration>> {
        if self.idle_reclaim_after.is_some() {
            return Ok(self.idle_reclaim_after);
        }
        match &self.policy {
            PolicySource::Fixed(_) => Ok(None),
            PolicySource::Published { center, access } => {
                match center
                    .current_for_consumer::<IdleReclaimPolicy>(
                        access,
                        &ConfigurationScope::Deployment,
                        self.controller_id,
                    )
                    .await
                {
                    Ok(revision) => Ok(revision.values.idle_reclaim_after),
                    Err(Error::NotFound) => Ok(None),
                    Err(error) => Err(error),
                }
            }
        }
    }

    async fn admission_lock(&self, agent_id: Uuid) -> Result<Arc<tokio::sync::Mutex<()>>> {
        let mut locks = self
            .admission_locks
            .lock()
            .map_err(|_| Error::Uncertain("admission coordination is unavailable".into()))?;
        if let Some(lock) = locks.get(&agent_id).and_then(Weak::upgrade) {
            Ok(lock)
        } else {
            locks.retain(|_, lock| lock.strong_count() > 0);
            let lock = Arc::new(tokio::sync::Mutex::new(()));
            locks.insert(agent_id, Arc::downgrade(&lock));
            Ok(lock)
        }
    }

    /// Returns the store supplied by the host.
    pub fn store(&self) -> &S {
        &self.store
    }

    /// Returns the effective host timing policy from the same publication source used by coordination.
    pub async fn runtime_policy(&self) -> Result<RuntimePolicy> {
        self.policy.get(self.controller_id).await
    }

    /// Validates an upstream command and durably accepts platform delivery.
    pub async fn submit(
        &self,
        owner: &Owner,
        agent_id: Uuid,
        command: &CommandSubmission,
    ) -> Result<CommandReceipt> {
        let requirements = self
            .engine
            .authorize_command(&command.command, &command.authorization)?;
        self.store
            .enqueue(owner, agent_id, command, &requirements)
            .await
    }

    /// Serializes local admission, verifies liveness, and requires independent replacement fencing.
    pub async fn ensure_runtime(&self, agent_id: Uuid) -> Result<Runtime> {
        let policy = self.policy.get(self.controller_id).await?;
        self.ensure_runtime_with_policy(agent_id, &policy).await
    }

    /// Resolves the current runtime only within the authenticated owner's agent.
    /// Missing and foreign agents return `Error::NotFound` before allocation.
    /// Availability and fencing errors propagate from `Self::ensure_runtime`.
    pub async fn ensure_owner_runtime(&self, owner: &Owner, agent_id: Uuid) -> Result<Runtime> {
        self.store.agent(owner, agent_id).await?;
        self.ensure_runtime(agent_id).await
    }

    async fn ensure_runtime_with_policy(
        &self,
        agent_id: Uuid,
        policy: &RuntimePolicy,
    ) -> Result<Runtime> {
        self.provider
            .capabilities()
            .validate_against(&policy.required_capabilities)?;
        let admission_lock = self.admission_lock(agent_id).await?;
        let _guard = admission_lock.lock().await;
        let claim = self
            .store
            .claim_runtime(agent_id, self.controller_id, policy.lease)
            .await?;
        let mut intent = match self.store.instance_intent(&claim).await? {
            Some(intent) => intent,
            None => {
                let plan = self.provider.plan(&claim).await?;
                self.store.begin_instance(&claim, &plan).await?
            }
        };
        loop {
            self.store.verify_instance_intent(&intent).await?;
            match intent.phase {
                InstancePhase::Allocating => {
                    let admission = self.provider.allocate(&intent).await?;
                    intent = self.store.admit_instance(&intent, &admission).await?;
                }
                InstancePhase::Starting
                | InstancePhase::Migrating
                | InstancePhase::Initializing => {
                    let runtime = intent.runtime.as_ref().ok_or(Error::FencingRequired)?;
                    self.provider
                        .retain_until(runtime, claim.expires_at)
                        .await?;
                    match self.provider.activate(&intent).await? {
                        PreparationProgress::Pending => return Err(Error::RuntimeNotReady),
                        PreparationProgress::ExecutionAvailable
                            if intent.plan.purpose == InstancePurpose::Execution =>
                        {
                            intent = self
                                .store
                                .transition_instance(&intent, InstancePhase::Unlocking)
                                .await?;
                        }
                        PreparationProgress::MigrationComplete(head)
                            if intent.plan.purpose == InstancePurpose::Migration =>
                        {
                            if self.provider.observe(runtime).await? != InstanceObservation::Stopped
                            {
                                return Err(Error::FencingRequired);
                            }
                            intent = self
                                .store
                                .finish_instance(
                                    &intent,
                                    &PreviousWriter::Terminated(intent.id),
                                    Some(&head),
                                    None,
                                )
                                .await?;
                        }
                        PreparationProgress::InitializationComplete(head)
                            if intent.plan.purpose == InstancePurpose::Initialization =>
                        {
                            if self.provider.observe(runtime).await? != InstanceObservation::Stopped
                            {
                                return Err(Error::FencingRequired);
                            }
                            intent = self
                                .store
                                .finish_instance(
                                    &intent,
                                    &PreviousWriter::Terminated(intent.id),
                                    Some(&head),
                                    None,
                                )
                                .await?;
                        }
                        PreparationProgress::Stopped(problem) => {
                            if self.provider.observe(runtime).await? != InstanceObservation::Stopped
                            {
                                return Err(Error::FencingRequired);
                            }
                            intent = self
                                .store
                                .finish_instance(
                                    &intent,
                                    &PreviousWriter::Terminated(intent.id),
                                    None,
                                    Some(&problem),
                                )
                                .await?;
                        }
                        _ => {
                            return Err(Error::InvalidCommand(
                                "provider returned progress for another instance purpose".into(),
                            ));
                        }
                    }
                }
                InstancePhase::Unlocking => {
                    let runtime = intent.runtime.as_ref().ok_or(Error::FencingRequired)?;
                    match self.provider.observe(runtime).await? {
                        InstanceObservation::Stopped => {
                            intent = self
                                .store
                                .finish_instance(
                                    &intent,
                                    &PreviousWriter::Terminated(intent.id),
                                    None,
                                    None,
                                )
                                .await?;
                            continue;
                        }
                        InstanceObservation::Unknown => {
                            return Err(Error::Uncertain(
                                "preparing instance liveness is unknown".into(),
                            ));
                        }
                        InstanceObservation::Live(_) => {}
                    }
                    self.provider
                        .retain_until(runtime, claim.expires_at)
                        .await?;
                    match self.engine.prepare(runtime).await? {
                        EnginePreparation::Pending => return Err(Error::RuntimeNotReady),
                        EnginePreparation::Ready => {
                            if !matches!(
                                self.provider.observe(runtime).await?,
                                InstanceObservation::Live(_)
                            ) {
                                return Err(Error::Uncertain(
                                    "prepared instance liveness is unknown".into(),
                                ));
                            }
                            intent = self
                                .store
                                .transition_instance(&intent, InstancePhase::Ready)
                                .await?;
                        }
                    }
                }
                InstancePhase::Ready => {
                    let runtime = intent.runtime.as_ref().ok_or(Error::FencingRequired)?;
                    match self.provider.observe(runtime).await? {
                        InstanceObservation::Live(_) => {
                            self.provider
                                .retain_until(runtime, claim.expires_at)
                                .await?;
                            self.store.verify_generation(runtime).await?;
                            return Ok(runtime.clone());
                        }
                        InstanceObservation::Stopped => {
                            intent = self
                                .store
                                .finish_instance(
                                    &intent,
                                    &PreviousWriter::Terminated(intent.id),
                                    None,
                                    None,
                                )
                                .await?;
                        }
                        InstanceObservation::Unknown => {
                            return Err(Error::Uncertain("runtime liveness is unknown".into()));
                        }
                    }
                }
                InstancePhase::Draining => {
                    let runtime = intent.runtime.as_ref().ok_or(Error::FencingRequired)?;
                    self.provider.stop(runtime).await?;
                    if self.provider.observe(runtime).await? != InstanceObservation::Stopped {
                        return Err(Error::FencingRequired);
                    }
                    intent = self
                        .store
                        .finish_instance(
                            &intent,
                            &PreviousWriter::Terminated(intent.id),
                            None,
                            None,
                        )
                        .await?;
                }
                InstancePhase::Stopped => {
                    let mut stopped = intent.claim.clone();
                    stopped.previous = intent.runtime.clone().or(stopped.previous);
                    self.store.advance_fenced_generation(&stopped).await?;
                    return Err(Error::RuntimeNotReady);
                }
            }
        }
    }

    /// Drives durable delivery, wake and retirement until the host signals shutdown.
    ///
    /// An initial policy must be available. Later failures are reported and retried
    /// according to the last adopted policy. Shutdown finishes the current pass before
    /// returning; the host owns the provider and execution connection shutdown.
    pub async fn run_recovery(
        &self,
        mut shutdown: tokio::sync::watch::Receiver<bool>,
        mut report: impl FnMut(RecoveryLane, &Error) + Send,
    ) -> Result<()> {
        if recovery_stopped(&shutdown) {
            return Ok(());
        }
        let mut policy = self.runtime_policy().await?;
        while !recovery_stopped(&shutdown) {
            match self.runtime_policy().await {
                Ok(current) => {
                    policy = current;
                    if recovery_stopped(&shutdown) {
                        break;
                    }
                    let (delivery, wake, retirement, schedule, reclaim) = tokio::join!(
                        self.dispatch_one_with_policy(&policy),
                        self.wake_one_with_policy(&policy),
                        self.retire_one_with_policy(&policy),
                        self.fire_due_schedule_one(),
                        self.reclaim_idle_one_with_policy(&policy),
                    );
                    let mut progress = false;
                    let mut failed = false;
                    for (lane, outcome) in [
                        (RecoveryLane::Delivery, delivery),
                        (RecoveryLane::Wake, wake),
                        (RecoveryLane::Retirement, retirement),
                        (RecoveryLane::Schedule, schedule),
                        (RecoveryLane::Reclaim, reclaim),
                    ] {
                        match outcome {
                            Ok(worked) => progress |= worked,
                            Err(error) => {
                                failed = true;
                                report(lane, &error);
                            }
                        }
                    }
                    if progress && !failed {
                        tokio::task::yield_now().await;
                        continue;
                    }
                }
                Err(error) => report(RecoveryLane::Policy, &error),
            }
            let delay = Duration::try_from(policy.retry_delay.min(policy.recovery_interval))
                .map_err(|_| Error::InvalidCommand("recovery delay is out of range".into()))?;
            tokio::select! {
                () = tokio::time::sleep(delay) => {}
                change = shutdown.changed() => {
                    if change.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
            }
        }
        Ok(())
    }

    /// Processes one durable retirement, including launches that never reached runtime admission.
    pub async fn retire_one(&self) -> Result<bool> {
        let policy = self.runtime_policy().await?;
        self.retire_one_with_policy(&policy).await
    }

    async fn retire_one_with_policy(&self, policy: &RuntimePolicy) -> Result<bool> {
        let Some(retirement) = self
            .store
            .claim_retirement(Uuid::new_v4(), policy.delivery_lease)
            .await?
        else {
            return Ok(false);
        };
        self.store.verify_retirement(&retirement).await?;
        self.provider.retire(&retirement).await?;
        self.store.finish_retirement(&retirement).await?;
        Ok(true)
    }

    /// Reconciles and delivers at most one command, preserving uncertainty and request identity.
    pub async fn dispatch_one(&self) -> Result<bool> {
        let policy = self.runtime_policy().await?;
        self.dispatch_one_with_policy(&policy).await
    }

    async fn dispatch_one_with_policy(&self, policy: &RuntimePolicy) -> Result<bool> {
        let claimant = Uuid::new_v4();
        let Some(command) = self
            .store
            .claim_command(claimant, policy.delivery_lease)
            .await?
        else {
            return Ok(false);
        };
        let result = self.deliver(&command, policy).await;
        if result.is_err() {
            self.store
                .defer_command(&command, Timestamp::now() + policy.retry_delay)
                .await?;
        }
        result?;
        Ok(true)
    }

    async fn deliver(&self, command: &crate::PendingCommand, policy: &RuntimePolicy) -> Result<()> {
        let runtime = self
            .ensure_runtime_with_policy(command.agent_id, policy)
            .await?;
        if let Some(receipt) = self.engine.request(&runtime, command.request_id).await? {
            return self.store.accept_command(command, &receipt).await;
        }
        let admitted = async {
            let requirements = self
                .engine
                .authorize_command(&command.command, &command.authorization)?;
            match command.authorization {
                CommandAuthorization::Owner
                    if requirements.authority == RequiredAuthority::OwnerControl
                        && requirements.scopes.is_empty() =>
                {
                    Ok(())
                }
                CommandAuthorization::Grant { id, version }
                    if requirements.authority == RequiredAuthority::TaskGrant =>
                {
                    self.store
                        .authorize(command.agent_id, id, version, &requirements.scopes)
                        .await
                        .map(|_| ())
                }
                _ => Err(Error::Forbidden),
            }
        }
        .await;
        match admitted {
            Ok(_) => (),
            Err(Error::Forbidden) => {
                return self
                    .store
                    .reject_command(
                        command,
                        &ApiProblem {
                            code: "grant_revoked".into(),
                            message: "Task authorization is no longer valid".into(),
                        },
                    )
                    .await;
            }
            Err(error) => return Err(error),
        }
        self.store.verify_generation(&runtime).await?;
        self.store
            .schedule(
                command.agent_id,
                Timestamp::now() + policy.recovery_interval,
            )
            .await?;
        let dispatch = Dispatch {
            request_id: command.request_id,
            runtime,
            authorization: command.authorization.clone(),
            command: command.command.clone(),
        };
        match self.engine.execute(&dispatch).await? {
            ExecutionResponse::Accepted(receipt) => {
                self.store.accept_command(command, &receipt).await
            }
            ExecutionResponse::Rejected(problem) => {
                self.store.reject_command(command, &problem).await
            }
        }
    }

    /// Resumes one persistently due agent and conditionally settles its exact wake revision.
    pub async fn wake_one(&self) -> Result<bool> {
        let policy = self.runtime_policy().await?;
        self.wake_one_with_policy(&policy).await
    }

    async fn wake_one_with_policy(&self, policy: &RuntimePolicy) -> Result<bool> {
        let Some(claim) = self
            .store
            .claim_wake(Uuid::new_v4(), policy.delivery_lease)
            .await?
        else {
            return Ok(false);
        };
        let result = self.resume_agent(claim.agent_id, policy).await;
        match result {
            Ok(next) => self.store.settle_wake(&claim, next).await?,
            Err(error) => {
                self.store
                    .settle_wake(&claim, Some(Timestamp::now() + policy.retry_delay))
                    .await?;
                return Err(error);
            }
        }
        Ok(true)
    }

    async fn resume_agent(
        &self,
        agent_id: Uuid,
        policy: &RuntimePolicy,
    ) -> Result<Option<Timestamp>> {
        let runtime = self.ensure_runtime_with_policy(agent_id, policy).await?;
        self.store.verify_generation(&runtime).await?;
        self.engine.resume(&runtime).await?;
        let wake = self.engine.wake(&runtime).await?;
        self.store
            .record_wake_activity(agent_id, wake.active)
            .await?;
        let recovery = Timestamp::now() + policy.recovery_interval;
        let next = if wake.active {
            Some(wake.at.map_or(recovery, |at| at.min(recovery)))
        } else {
            wake.at
        };
        Ok(next)
    }

    /// Atomically fires at most one due enabled 7x24 schedule and enqueues its wake.
    pub async fn fire_due_schedule_one(&self) -> Result<bool> {
        Ok(self.store.fire_due_schedule().await?.is_some())
    }

    /// Reclaims at most one continuously idle runtime when scale-to-zero is enabled and safe.
    ///
    /// Unknown provider activity or failed engine observations never count as idle.
    pub async fn reclaim_idle_one(&self) -> Result<bool> {
        let policy = self.runtime_policy().await?;
        self.reclaim_idle_one_with_policy(&policy).await
    }

    async fn reclaim_idle_one_with_policy(&self, policy: &RuntimePolicy) -> Result<bool> {
        let Some(idle_after) = self.effective_idle_reclaim_after().await? else {
            return Ok(false);
        };
        if !self.provider.capabilities().supports_scale_to_zero {
            return Ok(false);
        }
        let safety_window = policy.recovery_interval;
        let Some(agent_id) = self
            .store
            .next_idle_candidate(idle_after, safety_window)
            .await?
        else {
            return Ok(false);
        };

        let admission_lock = self.admission_lock(agent_id).await?;
        let _guard = admission_lock.lock().await;

        if !self
            .store
            .is_idle_reclaim_eligible(agent_id, idle_after, safety_window)
            .await?
        {
            return Ok(false);
        }

        let claim = self
            .store
            .claim_runtime(agent_id, self.controller_id, policy.lease)
            .await?;
        let Some(intent) = self.store.instance_intent(&claim).await? else {
            return Ok(false);
        };
        if intent.phase != InstancePhase::Ready {
            return Ok(false);
        }
        let Some(runtime) = intent.runtime.as_ref() else {
            return Ok(false);
        };

        match self.provider.observe(runtime).await? {
            InstanceObservation::Stopped => {
                self.finish_stopped_intent(&intent).await?;
                self.store.clear_idle(agent_id).await?;
                Ok(true)
            }
            InstanceObservation::Unknown => {
                Err(Error::Uncertain("runtime liveness is unknown".into()))
            }
            InstanceObservation::Live(crate::Activity::Unknown) => {
                Err(Error::Uncertain("runtime activity is unknown".into()))
            }
            InstanceObservation::Live(crate::Activity::Active) => {
                self.store.clear_idle(agent_id).await?;
                Ok(false)
            }
            InstanceObservation::Live(crate::Activity::Waiting) => {
                let wake = self.engine.wake(runtime).await?;
                if wake.active {
                    self.store.clear_idle(agent_id).await?;
                    return Ok(false);
                }
                if let Some(at) = wake.at {
                    self.store.schedule(agent_id, at).await?;
                    if at <= Timestamp::now() + safety_window {
                        return Ok(false);
                    }
                }
                let draining = self
                    .store
                    .transition_instance(&intent, InstancePhase::Draining)
                    .await?;
                self.provider.stop(runtime).await?;
                if self.provider.observe(runtime).await? != InstanceObservation::Stopped {
                    return Err(Error::FencingRequired);
                }
                self.finish_stopped_intent(&draining).await?;
                self.store.clear_idle(agent_id).await?;
                Ok(true)
            }
        }
    }

    async fn finish_stopped_intent(&self, intent: &InstanceIntent) -> Result<()> {
        let stopped_intent = self
            .store
            .finish_instance(intent, &PreviousWriter::Terminated(intent.id), None, None)
            .await?;
        let mut stopped = stopped_intent.claim.clone();
        stopped.previous = stopped_intent.runtime.clone().or(stopped.previous);
        self.store.advance_fenced_generation(&stopped).await?;
        Ok(())
    }

    /// Reads the authenticated owner's goal directly from the execution authority.
    pub async fn snapshot(
        &self,
        owner: &Owner,
        agent_id: Uuid,
        goal_id: &str,
    ) -> Result<serde_json::Value> {
        let runtime = self.ensure_owner_runtime(owner, agent_id).await?;
        self.engine.snapshot(&runtime, goal_id).await
    }
}

fn recovery_stopped(shutdown: &tokio::sync::watch::Receiver<bool>) -> bool {
    *shutdown.borrow() || shutdown.has_changed().is_err()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod capabilities_kernel_tests {
    use std::{
        collections::{BTreeMap, BTreeSet},
        sync::atomic::{AtomicUsize, Ordering},
    };

    use async_trait::async_trait;
    use serde_json::Value;

    use super::*;
    use crate::{
        Admission, CommandRequirements, ConfigurationChange, ConfigurationKey, FencingCapability,
        InstanceIntent, InstancePlan, IsolationLevel, PayloadKey, RuntimeCapabilities,
        RuntimeClaim, VerifiedIdentity, Wake,
    };

    struct TestProvider {
        capabilities: RuntimeCapabilities,
        plan_calls: AtomicUsize,
    }

    #[async_trait]
    impl InstanceProvider for TestProvider {
        fn capabilities(&self) -> RuntimeCapabilities {
            self.capabilities.clone()
        }
        async fn plan(&self, _: &RuntimeClaim) -> Result<InstancePlan> {
            self.plan_calls.fetch_add(1, Ordering::SeqCst);
            Err(Error::RuntimeNotReady)
        }
        async fn allocate(&self, _: &InstanceIntent) -> Result<Admission> {
            Err(Error::FencingRequired)
        }
        async fn observe(&self, _: &Runtime) -> Result<InstanceObservation> {
            Ok(InstanceObservation::Unknown)
        }
        async fn retain_until(&self, _: &Runtime, _: Timestamp) -> Result<()> {
            Ok(())
        }
        async fn stop(&self, _: &Runtime) -> Result<()> {
            Ok(())
        }
    }

    struct StubEngine;

    #[async_trait]
    impl EngineBridge for StubEngine {
        fn requirements(&self, _: &Value) -> Result<CommandRequirements> {
            Err(Error::Forbidden)
        }
        async fn request(&self, _: &Runtime, _: Uuid) -> Result<Option<Value>> {
            Err(Error::Forbidden)
        }
        async fn execute(&self, _: &Dispatch) -> Result<ExecutionResponse> {
            Err(Error::Forbidden)
        }
        async fn wake(&self, _: &Runtime) -> Result<Wake> {
            Err(Error::Forbidden)
        }
        async fn resume(&self, _: &Runtime) -> Result<()> {
            Err(Error::Forbidden)
        }
        async fn snapshot(&self, _: &Runtime, _: &str) -> Result<Value> {
            Err(Error::Forbidden)
        }
    }

    fn base_policy(required_capabilities: RequiredCapabilities) -> RuntimePolicy {
        RuntimePolicy {
            lease: SignedDuration::from_secs(60),
            delivery_lease: SignedDuration::from_secs(10),
            retry_delay: SignedDuration::from_secs(1),
            recovery_interval: SignedDuration::from_secs(5),
            required_capabilities,
        }
    }

    #[tokio::test]
    async fn kernel_rejects_under_capable_provider_fail_closed() {
        let path = std::env::temp_dir().join(format!("gesang-caps-{}.sqlite", Uuid::new_v4()));
        let store = Store::open_sqlite(&path, PayloadKey::new([7; 32]))
            .await
            .unwrap();
        let provider = Arc::new(TestProvider {
            capabilities: RuntimeCapabilities {
                isolation: IsolationLevel::ProcessNamespace,
                survives_controller_restart: false,
                fencing: BTreeSet::from([FencingCapability::ProcessTermination]),
                supports_scale_to_zero: false,
            },
            plan_calls: AtomicUsize::new(0),
        });

        let rejected = Kernel::new(
            store.clone(),
            provider.clone(),
            Arc::new(StubEngine),
            base_policy(RequiredCapabilities {
                requires_controller_restart_survival: true,
                ..RequiredCapabilities::default()
            }),
        );
        assert!(matches!(rejected, Err(Error::UnsupportedCapabilities(_))));

        let accepted = Kernel::new(
            store,
            provider,
            Arc::new(StubEngine),
            base_policy(RequiredCapabilities {
                minimum_isolation: Some(IsolationLevel::ProcessNamespace),
                required_fencing: BTreeSet::from([FencingCapability::ProcessTermination]),
                ..RequiredCapabilities::default()
            }),
        );
        assert!(accepted.is_ok());
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn kernel_rejects_runtime_admission_when_published_policy_exceeds_provider_capabilities()
    {
        let path = std::env::temp_dir().join(format!("gesang-caps-cfg-{}.sqlite", Uuid::new_v4()));
        let store = Store::open_sqlite(&path, PayloadKey::new([8; 32]))
            .await
            .unwrap();
        let center =
            ConfigurationCenter::new(store.clone(), ConfigurationKey::new([9; 32]).unwrap());
        let access = ConfigurationAccess::Administrator(VerifiedIdentity {
            issuer: "trusted-admin".into(),
            subject: "operator".into(),
        });
        let scope = ConfigurationScope::Deployment;

        let first_op = Uuid::new_v4();
        let initial = ConfigurationChange {
            operation_id: first_op,
            expected_revision: None,
            values: base_policy(RequiredCapabilities::default()),
            secrets: BTreeMap::new(),
        };
        center.prepare(&access, &scope, &initial).await.unwrap();
        center
            .publish::<RuntimePolicy>(&access, &scope, first_op)
            .await
            .unwrap();

        let provider = Arc::new(TestProvider {
            capabilities: RuntimeCapabilities {
                isolation: IsolationLevel::UserSpaceKernel,
                survives_controller_restart: false,
                fencing: BTreeSet::from([FencingCapability::ProcessTermination]),
                supports_scale_to_zero: true,
            },
            plan_calls: AtomicUsize::new(0),
        });
        let kernel = Kernel::with_configuration(
            store.clone(),
            provider.clone(),
            Arc::new(StubEngine),
            center.clone(),
            access.clone(),
        )
        .await
        .unwrap();

        // Publish a stricter policy requiring controller restart survival.
        let second_op = Uuid::new_v4();
        let stricter = ConfigurationChange {
            operation_id: second_op,
            expected_revision: Some(1),
            values: base_policy(RequiredCapabilities {
                requires_controller_restart_survival: true,
                ..RequiredCapabilities::default()
            }),
            secrets: BTreeMap::new(),
        };
        center.prepare(&access, &scope, &stricter).await.unwrap();
        center
            .publish::<RuntimePolicy>(&access, &scope, second_op)
            .await
            .unwrap();

        let owner = store
            .bind_owner(&VerifiedIdentity {
                issuer: "trusted-admin".into(),
                subject: "user-1".into(),
            })
            .await
            .unwrap();
        let agent = store.ensure_agent(&owner, "chopin", "local").await.unwrap();

        let outcome = kernel.ensure_runtime(agent.id).await;
        assert!(matches!(outcome, Err(Error::UnsupportedCapabilities(_))));
        assert_eq!(provider.plan_calls.load(Ordering::SeqCst), 0);
        let _ = std::fs::remove_file(path);
    }
}
