//! Real execution interoperability probe launched by the upstream service fixture.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{
    env,
    error::Error,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use gesang_api::{
    CommandAuthorization, CommandReceipt, CommandSubmission, DeliveryState, GoalCommand, GoalGrant,
    GrantSelection, PermissionMode,
};
use gesang_core::{
    Activity, Admission, Dispatch, EngineBridge, ExecutionResponse, InstanceIntent,
    InstanceObservation, InstancePlan, InstanceProvider, InstancePurpose, Kernel, Owner,
    PayloadKey, PreparationProgress, PreviousWriter, Runtime, RuntimeClaim, RuntimePolicy, Store,
    VerifiedIdentity,
};
use gesang_host::{EngineAdapter, EngineConnectionPolicy, EngineConnector, EngineEndpoint};
use jiff::SignedDuration;
use serde_json::json;
use uuid::Uuid;
use zeroize::Zeroizing;

#[path = "../tests/support/chat-gateway.rs"]
mod chat_gateway;

#[path = "../tests/support/gateway.rs"]
mod gateway_fixture;

#[path = "engine-probe/goals.rs"]
mod goals;

struct Connector {
    url: String,
    credential: Zeroizing<String>,
    connections: AtomicUsize,
}

#[async_trait]
impl EngineConnector for Connector {
    async fn connect(&self, _: &Runtime) -> gesang_core::Result<EngineEndpoint> {
        self.connections.fetch_add(1, Ordering::Relaxed);
        Ok(EngineEndpoint {
            base_url: self.url.clone(),
            launch_token: self.credential.clone(),
        })
    }
}

struct FixtureProvider;

#[async_trait]
impl InstanceProvider for FixtureProvider {
    fn capabilities(&self) -> gesang_core::RuntimeCapabilities {
        gesang_core::RuntimeCapabilities {
            isolation: gesang_core::IsolationLevel::ProcessNamespace,
            survives_controller_restart: false,
            fencing: std::collections::BTreeSet::from([
                gesang_core::FencingCapability::ProcessTermination,
            ]),
            supports_scale_to_zero: false,
        }
    }

    async fn plan(&self, _: &RuntimeClaim) -> gesang_core::Result<InstancePlan> {
        Ok(InstancePlan {
            purpose: InstancePurpose::Execution,
            provider: "interop-fixture".into(),
            schema_version: 1,
            definition: json!({}),
        })
    }

    async fn allocate(&self, intent: &InstanceIntent) -> gesang_core::Result<Admission> {
        if intent.claim.previous.is_some() {
            return Err(gesang_core::Error::FencingRequired);
        }
        Ok(Admission {
            runtime_id: intent.id,
            locator: "isolated-test-service".into(),
            engine_owner: intent.claim.engine_owner.clone(),
            previous_writer: PreviousWriter::Absent,
        })
    }

    async fn activate(&self, _: &InstanceIntent) -> gesang_core::Result<PreparationProgress> {
        Ok(PreparationProgress::ExecutionAvailable)
    }

    async fn observe(&self, _: &Runtime) -> gesang_core::Result<InstanceObservation> {
        Ok(InstanceObservation::Live(Activity::Waiting))
    }

    async fn retain_until(&self, _: &Runtime, _: jiff::Timestamp) -> gesang_core::Result<()> {
        Ok(())
    }

    async fn stop(&self, _: &Runtime) -> gesang_core::Result<()> {
        Err(gesang_core::Error::FencingRequired)
    }
}

async fn wait_for_receipt(
    store: &Store,
    owner: &Owner,
    request_id: Uuid,
    timeout: Duration,
) -> Result<CommandReceipt, Box<dyn Error>> {
    let receipt = tokio::time::timeout(timeout, async {
        loop {
            let delivery = store.receipt(owner, request_id).await?;
            if delivery.state != DeliveryState::Pending {
                return gesang_core::Result::Ok(delivery);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await??;
    Ok(receipt)
}

#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn Error>> {
    let database_dir =
        env::temp_dir().join(format!("gesang-engine-probe-{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&database_dir)?;
    let database_path = database_dir.join("platform.sqlite");
    let store = Store::open_sqlite(&database_path, PayloadKey::new([42; 32])).await?;
    let owner = store
        .bind_owner(&VerifiedIdentity {
            issuer: "interop-fixture".into(),
            subject: "person".into(),
        })
        .await?;
    let agent = store.ensure_agent(&owner, "execution-v1", "local").await?;
    let timeout_millis: u64 = env::var("GESANG_TEST_OPERATION_TIMEOUT_MS")?.parse()?;
    let grant = store
        .select_grant(
            &owner,
            agent.id,
            &GrantSelection {
                mode: PermissionMode::FullAccess,
                scopes: vec![],
            },
        )
        .await?;
    let connector = Arc::new(Connector {
        url: env::var("CHOPIN_TEST_URL")?,
        credential: Zeroizing::new(env::var("CHOPIN_TEST_CREDENTIAL")?),
        connections: AtomicUsize::new(0),
    });
    let timeout = Duration::from_millis(timeout_millis);
    let adapter = Arc::new(EngineAdapter::new(
        store.clone(),
        connector.clone(),
        EngineConnectionPolicy {
            operation_timeout: timeout,
            idle_timeout: timeout,
        },
    )?);
    let kernel = Arc::new(Kernel::new(
        store.clone(),
        Arc::new(FixtureProvider),
        adapter.clone(),
        RuntimePolicy {
            lease: SignedDuration::from_millis(timeout_millis.try_into()?),
            delivery_lease: SignedDuration::from_millis(timeout_millis.try_into()?),
            retry_delay: SignedDuration::from_millis(20),
            recovery_interval: SignedDuration::from_millis(100),
            required_capabilities: gesang_core::RequiredCapabilities::default(),
        },
    )?);
    if let Some(ready) = env::var_os("GESANG_TEST_CHAT_HOST_READY") {
        return chat_gateway::serve(
            &store,
            &owner,
            kernel,
            adapter,
            &grant,
            std::path::Path::new(&ready),
            async {
                let _ = tokio::signal::ctrl_c().await;
            },
        )
        .await;
    }
    let runtime = tokio::time::timeout(timeout, async {
        loop {
            match kernel.ensure_runtime(agent.id).await {
                Err(gesang_core::Error::RuntimeNotReady) => {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                result => break result,
            }
        }
    })
    .await??;
    let request_id = Uuid::new_v4();
    eprintln!("stage: query missing receipt");
    assert!(adapter.request(&runtime, request_id).await?.is_none());
    let command = GoalCommand::submit(
        "Wait for an explicit result format".into(),
        vec![],
        GoalGrant {
            id: grant.id.to_string(),
            version: grant.version.try_into()?,
        },
    );
    let dispatch = Dispatch {
        request_id,
        runtime: runtime.clone(),
        authorization: CommandAuthorization::Grant {
            id: grant.id,
            version: grant.version,
        },
        command: serde_json::to_value(command)?,
    };
    let lost = CommandSubmission {
        request_id,
        authorization: dispatch.authorization.clone(),
        command: dispatch.command.clone(),
    };
    assert_eq!(
        kernel.submit(&owner, agent.id, &lost).await?.state,
        DeliveryState::Pending
    );
    eprintln!("stage: accept command without recording its delivery acknowledgement");
    let ExecutionResponse::Accepted(receipt) = adapter.execute(&dispatch).await? else {
        panic!("expected acceptance");
    };
    eprintln!("stage: reconcile and repeat");
    let ExecutionResponse::Accepted(repeated) = adapter.execute(&dispatch).await? else {
        panic!("expected repeated acceptance");
    };
    assert_eq!(receipt, repeated);
    assert_eq!(
        adapter.request(&runtime, request_id).await?,
        Some(receipt.clone())
    );
    assert_eq!(
        store.receipt(&owner, request_id).await?.state,
        DeliveryState::Pending
    );
    let (shutdown, stop_receiver) = tokio::sync::watch::channel(false);
    let recovery_kernel = kernel.clone();
    let recovery = tokio::spawn(async move {
        recovery_kernel
            .run_recovery(stop_receiver, |lane, error| eprintln!("{lane:?}: {error}"))
            .await
    });
    let recovered = wait_for_receipt(&store, &owner, request_id, timeout).await?;
    assert_eq!(recovered.state, DeliveryState::Accepted);
    assert_eq!(recovered.engine_receipt.as_ref(), Some(&receipt));
    eprintln!("stage: background recovery matched the original upstream acknowledgement");
    let goal_id = receipt["goalId"].as_str().unwrap();
    eprintln!("stage: snapshot and scheduler");
    assert_eq!(
        adapter.snapshot(&runtime, goal_id).await?["goalId"],
        goal_id
    );
    adapter.wake(&runtime).await?;
    adapter.resume(&runtime).await?;
    let goal = adapter.goal(&runtime, goal_id).await?;
    eprintln!("stage: query goal pages");
    let mut cursor: Option<String> = None;
    let mut found = false;
    loop {
        let page = adapter
            .goals(&runtime, std::num::NonZeroU64::MIN, cursor.as_deref())
            .await?;
        found |= page.goals.iter().any(|item| item.goal_id == goal_id);
        cursor = page.cursor;
        if cursor.is_none() {
            break;
        }
    }
    assert!(found);
    eprintln!("stage: query conversation");
    let conversation = adapter.conversation(&runtime, goal.conversation_id).await?;
    assert_eq!(conversation.view.conversation.id, goal.conversation_id);
    let associated = adapter
        .goal_for_conversation(&runtime, goal.conversation_id)
        .await?;
    assert_eq!(
        associated.as_ref().map(|item| item.goal_id.as_str()),
        Some(goal_id)
    );
    eprintln!("stage: query history");
    let entries = adapter
        .entries(
            &runtime,
            goal.conversation_id,
            std::num::NonZeroU64::MIN,
            None,
            None,
        )
        .await?;
    assert!(entries.entries.len() <= 1);
    eprintln!("stage: query model catalog");
    assert!(!adapter.models(&runtime).await?.models.is_empty());
    goals::verify(&store, &owner, kernel.clone(), adapter.clone(), &goal).await?;
    let stale = Dispatch {
        request_id: Uuid::new_v4(),
        runtime: runtime.clone(),
        authorization: CommandAuthorization::Owner,
        command: serde_json::to_value(GoalCommand::Stop {
            goal_id: goal_id.into(),
            expected_version: (1u64 << 53) - 1,
        })?,
    };
    eprintln!("stage: definitive rejection");
    let ExecutionResponse::Rejected(problem) = adapter.execute(&stale).await? else {
        panic!("expected a definitive stale-goal rejection");
    };
    assert_eq!(problem.code, "conflict");
    eprintln!("stage: observe actual goal changes over SSE");
    let mut events = adapter
        .observe_events(&runtime, None, Some(goal_id), None)
        .await?;
    tokio::time::timeout(timeout, async {
        while adapter.goal(&runtime, goal_id).await?.status != gesang_api::GoalStatus::WaitingUser {
            let _ = events.next().await?;
        }
        gesang_core::Result::Ok(())
    })
    .await??;
    let current = adapter.goal(&runtime, goal_id).await?;
    let stopping = CommandSubmission {
        request_id: Uuid::new_v4(),
        authorization: CommandAuthorization::Owner,
        command: serde_json::to_value(GoalCommand::Stop {
            goal_id: goal_id.into(),
            expected_version: current.version,
        })?,
    };
    assert_eq!(
        kernel.submit(&owner, agent.id, &stopping).await?.state,
        DeliveryState::Pending
    );
    let stopped = wait_for_receipt(&store, &owner, stopping.request_id, timeout).await?;
    assert_eq!(stopped.state, DeliveryState::Accepted);
    eprintln!("stage: background recovery delivered a new owner control");
    tokio::time::timeout(timeout, async {
        while adapter.goal(&runtime, goal_id).await?.status != gesang_api::GoalStatus::Stopped {
            let _ = events.next().await?;
        }
        gesang_core::Result::Ok(())
    })
    .await??;
    shutdown.send(true)?;
    tokio::time::timeout(timeout, recovery).await???;
    eprintln!("stage: retire and fence");
    let mut idle_events = adapter
        .observe_events(&runtime, None, Some(goal_id), None)
        .await?;
    let (interrupted, retired) = tokio::join!(idle_events.next(), adapter.retire(&runtime));
    assert!(matches!(
        interrupted,
        Err(gesang_core::Error::StaleGeneration)
    ));
    retired?;
    assert_eq!(adapter.request(&runtime, request_id).await?, Some(receipt));
    sqlx::query(
        "UPDATE gesang_agents \
         SET lease_until=(CAST(ROUND(unixepoch('subsec') * 1000) AS INTEGER) * 1000) - 1000000 \
         WHERE id=$1",
    )
    .bind(agent.id)
    .execute(store.pool())
    .await?;
    assert!(matches!(
        adapter.wake(&runtime).await,
        Err(gesang_core::Error::StaleGeneration)
    ));
    adapter.shutdown().await?;
    assert!(adapter.request(&runtime, request_id).await.is_err());
    println!(
        "{}",
        json!({"reusedConnection":true,"reconciled":true,"backgroundDelivery":true,"backgroundRecovery":true,"goalRoutes":true,"rejected":true,"retired":true,"staleRejected":true})
    );
    Ok(())
}
