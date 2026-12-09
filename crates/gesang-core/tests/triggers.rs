//! 7x24 schedule, webhook pre-filter, and idle scale-to-zero integration tests.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{
    collections::{BTreeMap, BTreeSet},
    str::FromStr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use async_trait::async_trait;
use gesang_api::{CommandAuthorization, GrantSelection, PermissionMode};
use gesang_core::{
    Activity, Admission, CommandRequirements, Dispatch, EngineBridge, EnginePreparation, Error,
    ExecutionResponse, FencingCapability, InstanceIntent, InstanceObservation, InstancePlan,
    InstanceProvider, InstancePurpose, IsolationLevel, JsonFieldRule, JsonMatchCondition, Kernel,
    Owner, PayloadKey, PreparationProgress, PreviousWriter, RequiredAuthority,
    RequiredCapabilities, Result, Runtime, RuntimeCapabilities, RuntimeClaim, RuntimePolicy,
    ScheduleDefinition, ScheduleSpec, Store, VerifiedIdentity, Wake, WebhookFilter, WebhookOutcome,
    WebhookTriggerDefinition, schedule_fire_request_id, sign_hmac_sha256,
};
use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};
use sqlx::{
    Executor,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use uuid::Uuid;

struct TriggerProvider {
    activity: Mutex<InstanceObservation>,
    allocate_calls: AtomicUsize,
    stop_calls: AtomicUsize,
    stopped: AtomicBool,
}

impl TriggerProvider {
    fn new() -> Self {
        Self {
            activity: Mutex::new(InstanceObservation::Live(Activity::Waiting)),
            allocate_calls: AtomicUsize::new(0),
            stop_calls: AtomicUsize::new(0),
            stopped: AtomicBool::new(false),
        }
    }

    fn set_observation(&self, observation: InstanceObservation) {
        *self.activity.lock().unwrap() = observation;
    }
}

#[async_trait]
impl InstanceProvider for TriggerProvider {
    fn capabilities(&self) -> RuntimeCapabilities {
        RuntimeCapabilities {
            isolation: IsolationLevel::ProcessNamespace,
            survives_controller_restart: true,
            fencing: BTreeSet::from([FencingCapability::ProcessTermination]),
            supports_scale_to_zero: true,
        }
    }

    async fn plan(&self, claim: &RuntimeClaim) -> Result<InstancePlan> {
        Ok(InstancePlan {
            purpose: InstancePurpose::Execution,
            provider: "test-provider".into(),
            schema_version: 1,
            definition: json!({ "agentId": claim.agent.id }),
        })
    }

    async fn allocate(&self, intent: &InstanceIntent) -> Result<Admission> {
        self.allocate_calls.fetch_add(1, Ordering::SeqCst);
        self.stopped.store(false, Ordering::SeqCst);
        *self.activity.lock().unwrap() = InstanceObservation::Live(Activity::Waiting);
        Ok(Admission {
            runtime_id: intent.id,
            locator: format!("unix:///tmp/gesang-test-{}.sock", intent.id),
            engine_owner: intent.claim.engine_owner.clone(),
            previous_writer: intent
                .claim
                .previous
                .as_ref()
                .map_or(PreviousWriter::Absent, |prev| {
                    PreviousWriter::Terminated(prev.id)
                }),
        })
    }

    async fn activate(&self, _intent: &InstanceIntent) -> Result<PreparationProgress> {
        Ok(PreparationProgress::ExecutionAvailable)
    }

    async fn observe(&self, _runtime: &Runtime) -> Result<InstanceObservation> {
        if self.stopped.load(Ordering::SeqCst) {
            return Ok(InstanceObservation::Stopped);
        }
        Ok(*self.activity.lock().unwrap())
    }

    async fn retain_until(&self, _runtime: &Runtime, _until: Timestamp) -> Result<()> {
        Ok(())
    }

    async fn stop(&self, _runtime: &Runtime) -> Result<()> {
        self.stop_calls.fetch_add(1, Ordering::SeqCst);
        self.stopped.store(true, Ordering::SeqCst);
        Ok(())
    }
}

struct TriggerEngine {
    wake_state: Mutex<Result<Wake>>,
    executed: Mutex<Vec<Uuid>>,
    resumed: AtomicUsize,
}

impl TriggerEngine {
    fn new() -> Self {
        Self {
            wake_state: Mutex::new(Ok(Wake {
                active: false,
                at: None,
            })),
            executed: Mutex::new(Vec::new()),
            resumed: AtomicUsize::new(0),
        }
    }

    fn set_wake(&self, wake: Result<Wake>) {
        *self.wake_state.lock().unwrap() = wake;
    }
}

#[async_trait]
impl EngineBridge for TriggerEngine {
    async fn prepare(&self, _runtime: &Runtime) -> Result<EnginePreparation> {
        Ok(EnginePreparation::Ready)
    }

    fn requirements(&self, command: &Value) -> Result<CommandRequirements> {
        if command.get("kind").and_then(Value::as_str) == Some("owner_stop") {
            return Ok(CommandRequirements {
                authority: RequiredAuthority::OwnerControl,
                scopes: Vec::new(),
            });
        }
        Ok(CommandRequirements {
            authority: RequiredAuthority::TaskGrant,
            scopes: Vec::new(),
        })
    }

    async fn request(&self, _runtime: &Runtime, _request_id: Uuid) -> Result<Option<Value>> {
        Ok(None)
    }

    async fn execute(&self, dispatch: &Dispatch) -> Result<ExecutionResponse> {
        self.executed.lock().unwrap().push(dispatch.request_id);
        Ok(ExecutionResponse::Accepted(json!({ "ok": true })))
    }

    async fn wake(&self, _runtime: &Runtime) -> Result<Wake> {
        match &*self.wake_state.lock().unwrap() {
            Ok(wake) => Ok(wake.clone()),
            Err(error) => Err(Error::Uncertain(error.to_string())),
        }
    }

    async fn resume(&self, _runtime: &Runtime) -> Result<()> {
        self.resumed.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    async fn snapshot(&self, _runtime: &Runtime, _goal_id: &str) -> Result<Value> {
        Ok(json!({}))
    }
}

fn base_policy() -> RuntimePolicy {
    RuntimePolicy {
        lease: SignedDuration::from_secs(60),
        delivery_lease: SignedDuration::from_secs(10),
        retry_delay: SignedDuration::from_secs(1),
        recovery_interval: SignedDuration::from_secs(5),
        required_capabilities: RequiredCapabilities::default(),
    }
}

async fn setup_sqlite() -> (Store, Owner, Uuid, gesang_api::Grant, std::path::PathBuf) {
    let path = std::env::temp_dir().join(format!("gesang-triggers-{}.sqlite", Uuid::new_v4()));
    let store = Store::open_sqlite(&path, PayloadKey::new([41; 32]))
        .await
        .unwrap();
    let owner = store
        .bind_owner(&VerifiedIdentity {
            issuer: "triggers-test".into(),
            subject: "owner-1".into(),
        })
        .await
        .unwrap();
    let agent = store
        .ensure_agent(&owner, "execution-v1", "local")
        .await
        .unwrap();
    let grant = store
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
    (store, owner, agent.id, grant, path)
}

async fn setup_postgres() -> (Store, Owner, Uuid, gesang_api::Grant) {
    let url = std::env::var("GESANG_TEST_DATABASE_URL").expect("integration database required");
    let schema = format!("test_{}", Uuid::new_v4().simple());
    let bootstrap = PgPoolOptions::new().connect(&url).await.unwrap();
    bootstrap
        .execute(sqlx::AssertSqlSafe(format!("CREATE SCHEMA {schema}")))
        .await
        .unwrap();
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(
            PgConnectOptions::from_str(&url)
                .unwrap()
                .options([("search_path", schema.as_str())]),
        )
        .await
        .unwrap();
    bootstrap.close().await;
    let store = Store::new(pool, PayloadKey::new([42; 32]));
    store.migrate().await.unwrap();
    let owner = store
        .bind_owner(&VerifiedIdentity {
            issuer: "triggers-pg".into(),
            subject: "owner-1".into(),
        })
        .await
        .unwrap();
    let agent = store
        .ensure_agent(&owner, "execution-v1", "local")
        .await
        .unwrap();
    let grant = store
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
    (store, owner, agent.id, grant)
}

async fn backdate_schedule_sqlite(store: &Store, schedule_id: Uuid, next_fire_at: Timestamp) {
    let micros = i64::try_from(next_fire_at.as_nanosecond() / 1_000).unwrap();
    sqlx::query("UPDATE gesang_schedules SET next_fire_at=$1 WHERE id=$2")
        .bind(micros)
        .bind(schedule_id)
        .execute(store.sqlite_pool().unwrap())
        .await
        .unwrap();
}

async fn backdate_idle_sqlite(store: &Store, agent_id: Uuid, idle_since: Timestamp) {
    let micros = i64::try_from(idle_since.as_nanosecond() / 1_000).unwrap();
    sqlx::query("UPDATE gesang_agents SET idle_since=$1 WHERE id=$2")
        .bind(micros)
        .bind(agent_id)
        .execute(store.sqlite_pool().unwrap())
        .await
        .unwrap();
}

async fn backdate_wake_sqlite(store: &Store, agent_id: Uuid, due_at: Timestamp) {
    let micros = i64::try_from(due_at.as_nanosecond() / 1_000).unwrap();
    sqlx::query("UPDATE gesang_wakes SET due_at=$1 WHERE agent_id=$2")
        .bind(micros)
        .bind(agent_id)
        .execute(store.sqlite_pool().unwrap())
        .await
        .unwrap();
}

async fn run_schedule_and_webhook_scenario(
    store: &Store,
    owner: &Owner,
    agent_id: Uuid,
    grant: &gesang_api::Grant,
    is_postgres: bool,
) {
    let provider = Arc::new(TriggerProvider::new());
    let engine = Arc::new(TriggerEngine::new());
    let kernel = Kernel::new(
        store.clone(),
        provider.clone(),
        engine.clone(),
        base_policy(),
    )
    .unwrap();

    // 1. Create a recurring interval schedule (every 60s).
    let schedule = kernel
        .create_schedule(
            owner,
            agent_id,
            &ScheduleDefinition {
                name: "nightly-rsi".into(),
                spec: ScheduleSpec::EveryMs {
                    interval_ms: 60_000,
                },
                authorization: CommandAuthorization::Grant {
                    id: grant.id,
                    version: grant.version,
                },
                payload: json!({ "kind": "goal", "prompt": "run maintenance" }),
                enabled: true,
            },
        )
        .await
        .unwrap();
    assert_eq!(schedule.fire_count, 0);
    assert!(!kernel.fire_due_schedule_one().await.unwrap());

    // Backdate schedule to simulate due time.
    let due_slot = Timestamp::now() - SignedDuration::from_secs(5);
    if is_postgres {
        let dt = jiff_sqlx::Timestamp::from(due_slot);
        sqlx::query("UPDATE gesang_schedules SET next_fire_at=$1 WHERE id=$2")
            .bind(dt)
            .bind(schedule.id)
            .execute(store.pool())
            .await
            .unwrap();
    } else {
        backdate_schedule_sqlite(store, schedule.id, due_slot).await;
    }

    assert!(kernel.fire_due_schedule_one().await.unwrap());
    // Immediately calling again must not double-fire.
    assert!(!kernel.fire_due_schedule_one().await.unwrap());

    let listed = store.list_schedules(owner, agent_id).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].fire_count, 1);
    assert_eq!(
        listed[0].last_request_id,
        Some(schedule_fire_request_id(schedule.id, due_slot))
    );

    // Deliver the scheduled command.
    assert!(kernel.dispatch_one().await.unwrap());
    assert_eq!(
        engine.executed.lock().unwrap().as_slice(),
        &[schedule_fire_request_id(schedule.id, due_slot)]
    );

    // Consume any wake from delivery so wake queue is clean for webhook noise test.
    let _ = kernel.wake_one().await.unwrap();
    assert!(
        store
            .claim_wake(Uuid::new_v4(), SignedDuration::from_secs(10))
            .await
            .unwrap()
            .is_none()
    );

    // 2. Create a webhook trigger with HMAC-SHA256 + declarative pre-filter.
    let secret = "whsec_test_secret_123";
    let trigger = kernel
        .create_webhook_trigger(
            owner,
            agent_id,
            &WebhookTriggerDefinition {
                name: "github-issues".into(),
                secret: secret.into(),
                filter: WebhookFilter {
                    headers: BTreeMap::from([("X-GitHub-Event".into(), "issues".into())]),
                    json_rules: vec![
                        JsonFieldRule {
                            path: "action".into(),
                            condition: JsonMatchCondition::In {
                                values: vec![json!("opened"), json!("reopened")],
                            },
                        },
                        JsonFieldRule {
                            path: "issue.number".into(),
                            condition: JsonMatchCondition::Exists,
                        },
                    ],
                },
                authorization: CommandAuthorization::Grant {
                    id: grant.id,
                    version: grant.version,
                },
                payload: json!({ "kind": "goal", "prompt": "triage issue" }),
                enabled: true,
            },
        )
        .await
        .unwrap();

    // Bad HMAC signature is rejected.
    let noise_body =
        serde_json::to_vec(&json!({ "action": "labeled", "issue": { "number": 7 } })).unwrap();
    let bad_sig = sign_hmac_sha256(b"wrong-secret", &noise_body).unwrap();
    assert!(matches!(
        store
            .ingest_webhook(
                trigger.id,
                "deliv-bad",
                &bad_sig,
                &BTreeMap::from([("x-github-event".into(), "issues".into())]),
                &noise_body,
            )
            .await,
        Err(Error::Forbidden)
    ));

    // Valid HMAC signature with noise payload is filtered without creating command or wake.
    let noise_sig = sign_hmac_sha256(secret.as_bytes(), &noise_body).unwrap();
    let filtered = store
        .ingest_webhook(
            trigger.id,
            "deliv-noise-1",
            &noise_sig,
            &BTreeMap::from([("x-github-event".into(), "issues".into())]),
            &noise_body,
        )
        .await
        .unwrap();
    assert_eq!(filtered, WebhookOutcome::Filtered);
    assert!(
        store
            .claim_command(Uuid::new_v4(), SignedDuration::from_secs(10))
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .claim_wake(Uuid::new_v4(), SignedDuration::from_secs(10))
            .await
            .unwrap()
            .is_none()
    );

    // Matching webhook enqueues command + wake, and deduplicates by delivery_id.
    let match_body =
        serde_json::to_vec(&json!({ "action": "opened", "issue": { "number": 42 } })).unwrap();
    let match_sig = sign_hmac_sha256(secret.as_bytes(), &match_body).unwrap();
    let headers = BTreeMap::from([("X-GitHub-Event".into(), "issues".into())]);
    let first = store
        .ingest_webhook(
            trigger.id,
            "deliv-match-1",
            &match_sig,
            &headers,
            &match_body,
        )
        .await
        .unwrap();
    let second = store
        .ingest_webhook(
            trigger.id,
            "deliv-match-1",
            &match_sig,
            &headers,
            &match_body,
        )
        .await
        .unwrap();
    match (&first, &second) {
        (WebhookOutcome::Accepted(a), WebhookOutcome::Accepted(b)) => {
            assert_eq!(a.request_id, b.request_id);
        }
        _ => panic!("expected accepted outcomes, got {first:?} and {second:?}"),
    }
    assert!(kernel.dispatch_one().await.unwrap());
    assert!(!kernel.dispatch_one().await.unwrap());
}

async fn run_idle_reclaim_and_wake_scenario(
    store: &Store,
    owner: &Owner,
    agent_id: Uuid,
    is_postgres: bool,
) {
    let provider = Arc::new(TriggerProvider::new());
    let engine = Arc::new(TriggerEngine::new());
    let kernel = Kernel::new(
        store.clone(),
        provider.clone(),
        engine.clone(),
        base_policy(),
    )
    .unwrap()
    .with_idle_reclaim_after(SignedDuration::from_secs(30))
    .unwrap();

    // Boot runtime and settle the initial boot wake.
    let runtime = kernel.ensure_owner_runtime(owner, agent_id).await.unwrap();
    assert_eq!(provider.allocate_calls.load(Ordering::SeqCst), 1);
    assert!(kernel.wake_one().await.unwrap());

    // Active wake clears/prevents idle reclamation.
    store
        .report_wake(
            &runtime,
            &Wake {
                active: true,
                at: None,
            },
            SignedDuration::from_secs(5),
        )
        .await
        .unwrap();
    assert!(!kernel.reclaim_idle_one().await.unwrap());

    // Inactive wake with future deadline records idle start and preserves next wake.
    let future_wake = Timestamp::now() + SignedDuration::from_secs(300);
    engine.set_wake(Ok(Wake {
        active: false,
        at: Some(future_wake),
    }));
    store
        .report_wake(
            &runtime,
            &Wake {
                active: false,
                at: Some(future_wake),
            },
            SignedDuration::from_secs(5),
        )
        .await
        .unwrap();
    // Settle the prior active heartbeat wake so only the future deadline remains.
    let heartbeat_due = Timestamp::now() - SignedDuration::from_secs(1);
    if is_postgres {
        sqlx::query("UPDATE gesang_wakes SET due_at=$1 WHERE agent_id=$2")
            .bind(jiff_sqlx::Timestamp::from(heartbeat_due))
            .bind(agent_id)
            .execute(store.pool())
            .await
            .unwrap();
    } else {
        backdate_wake_sqlite(store, agent_id, heartbeat_due).await;
    }
    assert!(kernel.wake_one().await.unwrap());
    // Not enough idle time elapsed yet.
    assert!(!kernel.reclaim_idle_one().await.unwrap());

    // Simulate 60s of continuous idleness.
    let past_idle = Timestamp::now() - SignedDuration::from_secs(60);
    if is_postgres {
        sqlx::query("UPDATE gesang_agents SET idle_since=$1 WHERE id=$2")
            .bind(jiff_sqlx::Timestamp::from(past_idle))
            .bind(agent_id)
            .execute(store.pool())
            .await
            .unwrap();
    } else {
        backdate_idle_sqlite(store, agent_id, past_idle).await;
    }

    // Hard invariant: Activity::Unknown MUST NEVER be reclaimed.
    provider.set_observation(InstanceObservation::Live(Activity::Unknown));
    assert!(matches!(
        kernel.reclaim_idle_one().await,
        Err(Error::Uncertain(_))
    ));
    assert_eq!(provider.stop_calls.load(Ordering::SeqCst), 0);

    // Hard invariant: failed engine wake observation MUST NEVER be reclaimed.
    provider.set_observation(InstanceObservation::Live(Activity::Waiting));
    engine.set_wake(Err(Error::Uncertain("engine unreachable".into())));
    assert!(matches!(
        kernel.reclaim_idle_one().await,
        Err(Error::Uncertain(_))
    ));
    assert_eq!(provider.stop_calls.load(Ordering::SeqCst), 0);

    // Confirmed Waiting + inactive engine -> safely stopped and reclaimed!
    engine.set_wake(Ok(Wake {
        active: false,
        at: Some(future_wake),
    }));
    assert!(kernel.reclaim_idle_one().await.unwrap());
    assert_eq!(provider.stop_calls.load(Ordering::SeqCst), 1);

    // When the persisted future wake becomes due, wake_one automatically boots a new runtime!
    let past_due = Timestamp::now() - SignedDuration::from_secs(1);
    if is_postgres {
        sqlx::query("UPDATE gesang_wakes SET due_at=$1 WHERE agent_id=$2")
            .bind(jiff_sqlx::Timestamp::from(past_due))
            .bind(agent_id)
            .execute(store.pool())
            .await
            .unwrap();
    } else {
        backdate_wake_sqlite(store, agent_id, past_due).await;
    }

    assert!(kernel.wake_one().await.unwrap());
    assert_eq!(provider.allocate_calls.load(Ordering::SeqCst), 2);
    assert_eq!(engine.resumed.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn sqlite_schedules_and_webhooks_work_end_to_end() {
    let (store, owner, agent_id, grant, path) = setup_sqlite().await;
    run_schedule_and_webhook_scenario(&store, &owner, agent_id, &grant, false).await;
    let _ = std::fs::remove_file(path);
}

#[tokio::test]
async fn sqlite_idle_reclaim_and_rewake_respect_unknown_invariant() {
    let (store, owner, agent_id, _grant, path) = setup_sqlite().await;
    run_idle_reclaim_and_wake_scenario(&store, &owner, agent_id, false).await;
    let _ = std::fs::remove_file(path);
}

#[tokio::test]
#[ignore = "requires GESANG_TEST_DATABASE_URL"]
async fn postgres_schedules_and_webhooks_work_end_to_end() {
    let (store, owner, agent_id, grant) = setup_postgres().await;
    run_schedule_and_webhook_scenario(&store, &owner, agent_id, &grant, true).await;
}

#[tokio::test]
#[ignore = "requires GESANG_TEST_DATABASE_URL"]
async fn postgres_idle_reclaim_and_rewake_respect_unknown_invariant() {
    let (store, owner, agent_id, _grant) = setup_postgres().await;
    run_idle_reclaim_and_wake_scenario(&store, &owner, agent_id, true).await;
}
