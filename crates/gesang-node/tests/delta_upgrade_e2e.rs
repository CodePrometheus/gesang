//! End-to-end test verifying `gesang-node` delta-first upgrade against a real `GesangHost`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};

use async_trait::async_trait;
use gesang_core::{
    Activity, Admission, FencingCapability, InstanceIntent, InstanceObservation, InstancePlan,
    InstanceProvider, InstancePurpose, IsolationLevel, Kernel, Owner, PayloadKey,
    PreparationProgress, PreviousWriter, RequiredCapabilities, Runtime, RuntimeCapabilities,
    RuntimeClaim, RuntimePolicy, Store, VerifiedIdentity,
};
use gesang_host::{
    AuthError, AuthenticatedCaller, CallerAuthenticator, EngineAdapter, EngineConnectionPolicy,
    EngineConnector, EngineEndpoint, GesangHost,
};
use gesang_node::upgrade::{compute_sha256_hex, download_and_stage_upgrade_with_report};
use jiff::{SignedDuration, Timestamp};
use serde_json::json;
use tokio::{net::TcpListener, sync::watch};
use uuid::Uuid;

#[derive(Debug)]
struct StaticAuth {
    tokens: BTreeMap<String, Owner>,
}

#[async_trait]
impl CallerAuthenticator for StaticAuth {
    async fn authenticate(&self, bearer_token: &str) -> Result<AuthenticatedCaller, AuthError> {
        self.tokens
            .get(bearer_token)
            .cloned()
            .map(AuthenticatedCaller::owner)
            .ok_or(AuthError::Unauthorized)
    }
}

#[derive(Debug)]
struct UnusedConnector;

#[async_trait]
impl EngineConnector for UnusedConnector {
    async fn connect(&self, _runtime: &Runtime) -> gesang_core::Result<EngineEndpoint> {
        Err(gesang_core::Error::RuntimeNotReady)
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
            provider: "unused".into(),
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

    async fn activate(&self, _intent: &InstanceIntent) -> gesang_core::Result<PreparationProgress> {
        Ok(PreparationProgress::ExecutionAvailable)
    }

    async fn observe(&self, _runtime: &Runtime) -> gesang_core::Result<InstanceObservation> {
        Ok(InstanceObservation::Live(Activity::Unknown))
    }

    async fn retain_until(&self, _runtime: &Runtime, _until: Timestamp) -> gesang_core::Result<()> {
        Ok(())
    }

    async fn stop(&self, _runtime: &Runtime) -> gesang_core::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn node_upgrader_uses_zstd_delta_and_atomically_replaces_binary() {
    let dir = std::env::temp_dir().join(format!("gesang-node-delta-{}", Uuid::new_v4()));
    let releases_dir = dir.join("releases");
    let bin_dir = dir.join("bin");
    std::fs::create_dir_all(&releases_dir).unwrap();
    std::fs::create_dir_all(&bin_dir).unwrap();

    let mut old_bin = vec![0u8; 512 * 1024];
    for (i, b) in old_bin.iter_mut().enumerate() {
        *b = ((i * 29) ^ (i >> 6)) as u8;
    }
    let mut new_bin = old_bin.clone();
    new_bin[2048..2060].copy_from_slice(b"NODE-BIN-V2!");
    let old_sha = compute_sha256_hex(&old_bin);
    let new_sha = compute_sha256_hex(&new_bin);

    std::fs::write(releases_dir.join("gesang-node-v1"), &old_bin).unwrap();
    std::fs::write(releases_dir.join("gesang-node-v2"), &new_bin).unwrap();
    let current_exe = bin_dir.join("gesang-node");
    std::fs::write(&current_exe, &old_bin).unwrap();

    let manifest = json!({
        "version": "2.0.0",
        "artifacts": [
            {
                "name": "gesang-node-v1",
                "target": "test",
                "version": "1.0.0",
                "sha256": old_sha,
                "sizeBytes": old_bin.len()
            },
            {
                "name": "gesang-node-v2",
                "target": "test",
                "version": "2.0.0",
                "sha256": new_sha,
                "sizeBytes": new_bin.len()
            }
        ]
    });
    std::fs::write(
        releases_dir.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();

    let db_path = dir.join("test.sqlite");
    let store = Store::open_sqlite(&db_path, PayloadKey::new([5u8; 32]))
        .await
        .unwrap();
    let owner = store
        .bind_owner(&VerifiedIdentity {
            issuer: "https://issuer.test".to_owned(),
            subject: "owner-delta".to_owned(),
        })
        .await
        .unwrap();
    let mut tokens = BTreeMap::new();
    tokens.insert("tok".to_owned(), owner);
    let auth: Arc<dyn CallerAuthenticator> = Arc::new(StaticAuth { tokens });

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
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let app = GesangHost::builder(kernel, engine, auth)
        .releases_dir(releases_dir)
        .shutdown(shutdown_rx)
        .build()
        .unwrap()
        .router();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let report = download_and_stage_upgrade_with_report(
        &format!("http://{addr}"),
        "tok",
        "/v1/releases/download/gesang-node-v2",
        &new_sha,
        &current_exe,
    )
    .await
    .unwrap();

    assert!(report.used_delta, "expected Zstd delta path to be used");
    assert!(
        report.bytes_downloaded < (new_bin.len() as u64) / 10,
        "expected <10% transfer, got {} vs {}",
        report.bytes_downloaded,
        new_bin.len()
    );
    assert_eq!(std::fs::read(&current_exe).unwrap(), new_bin);

    let _ = shutdown_tx.send(true);
}
