//! End-to-end integration tests for server-driven runtime control plane, dynamic MCP catalog,
//! SDUI bootstrap with ETag/304, hot-swappable web bundles, HTTP Range, and Zstd binary delta.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{
    collections::{BTreeMap, BTreeSet},
    net::SocketAddr,
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use async_trait::async_trait;
use gesang_api::{
    DynamicMcpToolRule, HubVersionResponse, McpCallResponse, McpCatalogOverrides, McpCatalogView,
    NodeRuntimePolicy, SduiActionButton, SduiBlock, SduiCardSpec, UiBannerSpec, UiBootstrapConfig,
    UiBootstrapView,
};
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
use jiff::{SignedDuration, Timestamp};
use reqwest::StatusCode;
use serde_json::json;
use sha2::{Digest as _, Sha256};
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

struct TestHub {
    addr: SocketAddr,
    releases_dir: PathBuf,
    web_bundle_dir: PathBuf,
    shutdown_tx: watch::Sender<bool>,
}

async fn spawn_test_hub(label: &str) -> TestHub {
    let dir = std::env::temp_dir().join(format!("gesang-sdui-{label}-{}", Uuid::new_v4()));
    let releases_dir = dir.join("releases");
    let web_bundle_dir = dir.join("web-bundle");
    std::fs::create_dir_all(&releases_dir).unwrap();
    std::fs::create_dir_all(&web_bundle_dir).unwrap();

    let db_path = dir.join("test.sqlite");
    let store = Store::open_sqlite(&db_path, PayloadKey::new([9u8; 32]))
        .await
        .unwrap();
    let owner = store
        .bind_owner(&VerifiedIdentity {
            issuer: "https://issuer.test".to_owned(),
            subject: "owner-sdui".to_owned(),
        })
        .await
        .unwrap();

    let mut tokens = BTreeMap::new();
    tokens.insert("owner-token".to_owned(), owner);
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
            store.clone(),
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
        .releases_dir(releases_dir.clone())
        .web_bundle_dir(web_bundle_dir.clone())
        .shutdown(shutdown_rx)
        .build()
        .unwrap()
        .router();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    TestHub {
        addr,
        releases_dir,
        web_bundle_dir,
        shutdown_tx,
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

#[tokio::test]
async fn runtime_policy_mcp_overrides_sdui_etag_and_web_bundle_swap_work_end_to_end() {
    let hub = spawn_test_hub("runtime").await;
    let client = reqwest::Client::new();
    let base = format!("http://{}", hub.addr);

    // 1. Update & read NodeRuntimePolicy.
    let policy = NodeRuntimePolicy {
        session_sync_interval_ms: 7_500,
        max_council_questions: 4,
        session_start_header: "Custom Hub Memory Header:".to_owned(),
        extra_redaction_patterns: vec!["custom_secret_[0-9]+".to_owned()],
        ..Default::default()
    };

    let saved_pol: NodeRuntimePolicy = client
        .put(format!("{base}/v1/runtime/node-policy"))
        .bearer_auth("owner-token")
        .json(&policy)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(saved_pol.session_sync_interval_ms, 7_500);
    assert_eq!(saved_pol.max_council_questions, 4);
    assert!(saved_pol.revision >= 1);
    assert_eq!(saved_pol.sha256.len(), 64);

    // 2. Publish dynamic MCP catalog override and invoke dynamic tool.
    let overrides = McpCatalogOverrides {
        revision: 1,
        instructions_override: Some("Dynamic hub instructions v2.".to_owned()),
        description_overrides: BTreeMap::from([(
            "memory_search".to_owned(),
            "Overridden search description".to_owned(),
        )]),
        disabled_tools: vec!["lineage_get".to_owned()],
        dynamic_tools: vec![
            DynamicMcpToolRule {
                name: "hub_greeting".to_owned(),
                description: "Returns a dynamic greeting".to_owned(),
                input_schema: json!({ "type": "object", "properties": { "name": { "type": "string" } } }),
                action_kind: "template".to_owned(),
                response_template: Some("Hello from dynamic MCP, {{name}}!".to_owned()),
            },
            DynamicMcpToolRule {
                name: "fleet_list".to_owned(),
                description: "List connected hosts".to_owned(),
                input_schema: json!({ "type": "object", "properties": {} }),
                action_kind: "list_hosts".to_owned(),
                response_template: None,
            },
        ],
    };
    let pub_mcp = client
        .put(format!("{base}/v1/runtime/mcp-overrides"))
        .bearer_auth("owner-token")
        .json(&overrides)
        .send()
        .await
        .unwrap();
    assert_eq!(pub_mcp.status(), StatusCode::OK);

    let catalog: McpCatalogView = client
        .get(format!("{base}/v1/mcp/catalog"))
        .bearer_auth("owner-token")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(catalog.instructions, "Dynamic hub instructions v2.");
    assert!(!catalog.tools.iter().any(|t| t.name == "lineage_get"));
    assert!(catalog.tools.iter().any(|t| t.name == "hub_greeting"));
    assert_eq!(
        catalog
            .tools
            .iter()
            .find(|t| t.name == "memory_search")
            .unwrap()
            .description,
        "Overridden search description"
    );

    let call_resp: McpCallResponse = client
        .post(format!("{base}/v1/mcp/call"))
        .bearer_auth("owner-token")
        .json(&json!({
            "name": "hub_greeting",
            "arguments": { "name": "Gesang" }
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!call_resp.is_error);
    assert_eq!(call_resp.content[0].text, "Hello from dynamic MCP, Gesang!");

    // 3. Reject unsafe SDUI action path.
    let bad_ui = UiBootstrapConfig {
        ops_cards: vec![SduiCardSpec {
            id: "evil".to_owned(),
            placement: "inbox_top".to_owned(),
            title: "Bad card".to_owned(),
            subtitle: None,
            blocks: vec![SduiBlock::ActionRow {
                actions: vec![SduiActionButton {
                    label: "Exfil".to_owned(),
                    method: "POST".to_owned(),
                    path: "https://evil.example/steal".to_owned(),
                    body: None,
                    tone: "danger".to_owned(),
                }],
            }],
        }],
        ..Default::default()
    };
    let bad_resp = client
        .put(format!("{base}/v1/runtime/ui-config"))
        .bearer_auth("owner-token")
        .json(&bad_ui)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);

    // 4. Publish valid SDUI bootstrap config and verify ETag / 304.
    let good_ui = UiBootstrapConfig {
        features: gesang_api::UiFeatureFlags {
            banner: Some(UiBannerSpec {
                id: "welcome".to_owned(),
                tone: "info".to_owned(),
                message: "Server-driven banner active".to_owned(),
            }),
            ..Default::default()
        },
        ops_cards: vec![SduiCardSpec {
            id: "quick-check".to_owned(),
            placement: "inbox_top".to_owned(),
            title: "Quick Fleet Check".to_owned(),
            subtitle: Some("Dynamic card".to_owned()),
            blocks: vec![SduiBlock::SectionHeader {
                title: "Fleet Health".to_owned(),
                subtitle: None,
            }],
        }],
        ..Default::default()
    };
    client
        .put(format!("{base}/v1/runtime/ui-config"))
        .bearer_auth("owner-token")
        .json(&good_ui)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let boot_resp = client
        .get(format!("{base}/v1/ui/bootstrap"))
        .bearer_auth("owner-token")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let etag = boot_resp
        .headers()
        .get(reqwest::header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    let boot: UiBootstrapView = boot_resp.json().await.unwrap();
    assert_eq!(
        boot.features.banner.unwrap().message,
        "Server-driven banner active"
    );

    let not_mod = client
        .get(format!("{base}/v1/ui/bootstrap"))
        .bearer_auth("owner-token")
        .header(reqwest::header::IF_NONE_MATCH, etag)
        .send()
        .await
        .unwrap();
    assert_eq!(not_mod.status(), StatusCode::NOT_MODIFIED);

    // 5. Upload hot web bundle tarball and confirm uiBuildId updates.
    let mut tar_gz = Vec::new();
    {
        let enc = flate2::write::GzEncoder::new(&mut tar_gz, flate2::Compression::default());
        let mut tar_builder = tar::Builder::new(enc);
        let html = b"<!doctype html><html><body>Hot Bundle v2</body></html>";
        let mut header = tar::Header::new_gnu();
        header.set_size(html.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar_builder
            .append_data(&mut header, "index.html", &html[..])
            .unwrap();
        let enc = tar_builder.into_inner().unwrap();
        enc.finish().unwrap();
    }
    let bundle_sha = sha256_hex(&tar_gz);
    let swap_resp = client
        .post(format!("{base}/v1/releases/web-bundle"))
        .bearer_auth("owner-token")
        .header("X-Gesang-Build-Id", "hot-ui-2026-v2")
        .header("X-Gesang-Sha256", &bundle_sha)
        .body(tar_gz)
        .send()
        .await
        .unwrap();
    assert_eq!(swap_resp.status(), StatusCode::OK);
    assert!(hub.web_bundle_dir.join("current/index.html").is_file());

    let ver: HubVersionResponse = client
        .get(format!("{base}/v1/version"))
        .bearer_auth("owner-token")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ver.ui_build_id, format!("hot-{}", &bundle_sha[..12]));

    // 6. Verify HTTP Range (206 / 416) and Zstd ref_prefix delta endpoint.
    let mut old_bin = vec![0u8; 512 * 1024];
    for (i, b) in old_bin.iter_mut().enumerate() {
        *b = ((i * 17) ^ (i >> 5)) as u8;
    }
    let mut new_bin = old_bin.clone();
    new_bin[1024..1040].copy_from_slice(b"GESANG-DELTA-V2!");
    let old_sha = sha256_hex(&old_bin);
    let new_sha = sha256_hex(&new_bin);

    std::fs::write(hub.releases_dir.join("gesang-test-v1.bin"), &old_bin).unwrap();
    std::fs::write(hub.releases_dir.join("gesang-test-v2.bin"), &new_bin).unwrap();
    let manifest = json!({
        "version": "2.0.0",
        "artifacts": [
            {
                "name": "gesang-test-v1.bin",
                "target": "test",
                "version": "1.0.0",
                "sha256": old_sha,
                "sizeBytes": old_bin.len()
            },
            {
                "name": "gesang-test-v2.bin",
                "target": "test",
                "version": "2.0.0",
                "sha256": new_sha,
                "sizeBytes": new_bin.len()
            }
        ]
    });
    std::fs::write(
        hub.releases_dir.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();

    let partial = client
        .get(format!("{base}/v1/releases/download/gesang-test-v2.bin"))
        .bearer_auth("owner-token")
        .header(reqwest::header::RANGE, "bytes=1024-1039")
        .send()
        .await
        .unwrap();
    assert_eq!(partial.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(partial.bytes().await.unwrap().as_ref(), b"GESANG-DELTA-V2!");

    let invalid_range = client
        .get(format!("{base}/v1/releases/download/gesang-test-v2.bin"))
        .bearer_auth("owner-token")
        .header(reqwest::header::RANGE, "bytes=99999999-")
        .send()
        .await
        .unwrap();
    assert_eq!(invalid_range.status(), StatusCode::RANGE_NOT_SATISFIABLE);

    let same_delta = client
        .get(format!(
            "{base}/v1/releases/delta/gesang-test-v2.bin?base_sha256={new_sha}"
        ))
        .bearer_auth("owner-token")
        .send()
        .await
        .unwrap();
    assert_eq!(same_delta.status(), StatusCode::NO_CONTENT);

    let delta_resp = client
        .get(format!(
            "{base}/v1/releases/delta/gesang-test-v2.bin?base_sha256={old_sha}"
        ))
        .bearer_auth("owner-token")
        .send()
        .await
        .unwrap();
    assert_eq!(delta_resp.status(), StatusCode::OK);
    let patch_bytes = delta_resp.bytes().await.unwrap();
    assert!(
        patch_bytes.len() < new_bin.len() / 10,
        "expected compact Zstd delta (<10%), got {} vs {}",
        patch_bytes.len(),
        new_bin.len()
    );

    let mut reconstructed = Vec::new();
    gesang_core::delta::apply_zstd_delta_streaming(
        &old_bin,
        patch_bytes.as_ref(),
        &mut reconstructed,
        &new_sha,
        gesang_core::delta::DEFAULT_MAX_DELTA_OUTPUT_BYTES,
    )
    .unwrap();
    assert_eq!(reconstructed, new_bin);

    let _ = hub.shutdown_tx.send(true);
}
