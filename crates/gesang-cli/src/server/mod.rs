//! Server lifecycle commands: `init`, `serve`, `doctor`, `invite`, and `device`.

pub mod oauth;
pub mod process;
pub mod web;

use std::{
    fs,
    num::{NonZeroU64, NonZeroUsize},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use async_trait::async_trait;
use axum::Router;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chopin_job_broker::{Broker, JobKey, Ledger, LedgerStore, Settings as BrokerSettings};
use gesang_api::ServerConfiguration;
use gesang_core::{
    Custody, CustodyKey, Error as CoreError, InstanceProvider, Kernel, Owner, PayloadKey,
    RequiredCapabilities, Runtime, RuntimeCapabilities, RuntimePolicy, Store, VerifiedIdentity,
};
use gesang_host::{
    AuthError, AuthenticatedCaller, CallerAuthenticator, ControlKey, ControlPlane, EngineAdapter,
    EngineConnectionPolicy, EngineConnector, EngineEndpoint, FcmPushSender, GesangHost,
    JobAuthority, JobControlKey, PersonalCredentialClaims, PushDispatcher, PushSender,
    UnifiedPushPolicy, UnifiedPushSender,
};
use gesang_services::{
    ContainerCliExecutor, KubernetesRuntimeClass, KubernetesRuntimeConfig,
    KubernetesRuntimeProvider, LocalExecutorKind, LocalRuntimeConfig, LocalRuntimeProvider,
};
use jiff::SignedDuration;
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use zeroize::Zeroizing;

use crate::{
    config::{
        AuthConfig, DriverKind, HttpServerConfig, KubernetesDriverConfig, LocalDriverConfig,
        ProcessDriverConfig, RuntimeConfig, ServerConfig, StorageConfig,
        has_restrictive_permissions, load_server_config, read_secret_file, write_secret_file,
        write_server_config,
    },
    error::CliError,
};

/// Options for `gesang init`.
#[derive(Clone, Debug)]
pub struct InitOptions {
    /// Target directory for configuration, keys, database, and workspaces.
    pub data_dir: PathBuf,
    /// Selected runtime driver.
    pub driver: DriverKind,
    /// Node.js executable name or path (used for `DriverKind::Process`).
    pub node_bin: Option<String>,
    /// Execution CLI entrypoint script (`dist/bin.js`, used for `DriverKind::Process`).
    pub chopin_entry: Option<PathBuf>,
    /// Optional native encrypted SQLite module path (used for `DriverKind::Process`).
    pub native_module: Option<PathBuf>,
    /// Overwrite existing configuration and key files if present.
    pub force: bool,
}

/// Options for `gesang serve`.
#[derive(Clone, Debug)]
pub struct ServeOptions {
    /// Path to `gesang.toml`.
    pub config: PathBuf,
    /// Optional bind address override (for example `127.0.0.1:8787` or `127.0.0.1:0`).
    pub bind: Option<String>,
    /// Optional built static web console directory override.
    pub web_dir: Option<PathBuf>,
}

/// Options for `gesang doctor`.
#[derive(Clone, Debug)]
pub struct DoctorOptions {
    /// Path to `gesang.toml`.
    pub config: PathBuf,
    /// Emit machine-readable JSON diagnostics.
    pub json: bool,
}

#[derive(Debug)]
struct StandaloneAuthenticator {
    expected_sha256: [u8; 32],
    owner: Owner,
    store: Store,
}

impl StandaloneAuthenticator {
    fn new(token: &Zeroizing<String>, owner: Owner, store: Store) -> Self {
        let digest: [u8; 32] = Sha256::digest(token.as_bytes()).into();
        Self {
            expected_sha256: digest,
            owner,
            store,
        }
    }
}

#[async_trait]
impl CallerAuthenticator for StandaloneAuthenticator {
    async fn authenticate(&self, bearer_token: &str) -> Result<AuthenticatedCaller, AuthError> {
        if bearer_token.is_empty() {
            return Err(AuthError::Unauthorized);
        }
        let actual: [u8; 32] = Sha256::digest(bearer_token.as_bytes()).into();
        let diff = self
            .expected_sha256
            .iter()
            .zip(actual.iter())
            .fold(0_u8, |acc, (a, b)| acc | (a ^ b));
        if diff == 0 {
            return Ok(AuthenticatedCaller::owner(self.owner.clone()));
        }
        match self.store.authenticate_device_token(bearer_token).await {
            Ok(Some(session)) => {
                let has_owner = session
                    .scopes
                    .iter()
                    .any(|s| s == "gesang:owner" || s == "*");
                if has_owner {
                    return Ok(
                        AuthenticatedCaller::owner(session.owner).with_device_id(session.device_id)
                    );
                }
                let has_read = session
                    .scopes
                    .iter()
                    .any(|s| s == "gesang:read" || s == "read");
                if has_read {
                    return Ok(AuthenticatedCaller::read_only(session.owner)
                        .with_device_id(session.device_id));
                }
                let mut explicit_scopes = std::collections::BTreeSet::new();
                for raw in &session.scopes {
                    if let Some((capability, resource)) = raw.split_once(':')
                        && !capability.is_empty()
                        && !resource.is_empty()
                        && capability != "gesang"
                    {
                        explicit_scopes.insert(gesang_api::CapabilityScope {
                            capability: capability.to_owned(),
                            resource: resource.to_owned(),
                        });
                    }
                }
                if explicit_scopes.is_empty() {
                    return Err(AuthError::Forbidden);
                }
                Ok(AuthenticatedCaller::scoped(session.owner, explicit_scopes)
                    .with_device_id(session.device_id))
            }
            Ok(None) => Err(AuthError::Unauthorized),
            Err(_) => Err(AuthError::Unavailable),
        }
    }
}

enum RuntimeConnectorMode {
    PerInstance(process::LaunchTokenRegistry),
    Static(Zeroizing<String>),
}

struct RuntimeEngineConnector {
    mode: RuntimeConnectorMode,
}

#[async_trait]
impl EngineConnector for RuntimeEngineConnector {
    async fn connect(&self, runtime: &Runtime) -> gesang_core::Result<EngineEndpoint> {
        if runtime.locator.is_empty() {
            return Err(CoreError::RuntimeNotReady);
        }
        let (base_url, launch_token) = match &self.mode {
            RuntimeConnectorMode::PerInstance(registry) => {
                registry.get(runtime).ok_or(CoreError::RuntimeNotReady)?
            }
            RuntimeConnectorMode::Static(token) => (runtime.locator.clone(), token.clone()),
        };
        Ok(EngineEndpoint {
            base_url,
            launch_token,
        })
    }
}

/// Initializes a self-hosted `gesang` data directory, keys, SQLite store, and `gesang.toml`.
pub async fn run_init(options: InitOptions) -> Result<(), CliError> {
    let data_dir = absolutize(&options.data_dir)?;
    let config_path = data_dir.join("gesang.toml");
    if config_path.exists() && !options.force {
        return Err(CliError::AlreadyExists(config_path));
    }

    let keys_dir = data_dir.join("keys");
    let workspaces_dir = data_dir.join("workspaces");
    fs::create_dir_all(&keys_dir).map_err(|source| CliError::Io {
        path: keys_dir.clone(),
        source,
    })?;
    fs::create_dir_all(&workspaces_dir).map_err(|source| CliError::Io {
        path: workspaces_dir.clone(),
        source,
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        for dir in [&keys_dir, &workspaces_dir] {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(|source| {
                CliError::Io {
                    path: dir.clone(),
                    source,
                }
            })?;
        }
    }

    let payload_key_bytes = random_bytes_32()?;
    let control_key_bytes = random_bytes_32()?;
    let owner_token_bytes = random_bytes_32()?;

    let payload_key_path = keys_dir.join("payload.key");
    let control_key_path = keys_dir.join("control.key");
    let token_path = keys_dir.join("owner.token");

    write_secret_file(
        &payload_key_path,
        URL_SAFE_NO_PAD.encode(payload_key_bytes).as_bytes(),
    )?;
    write_secret_file(
        &control_key_path,
        URL_SAFE_NO_PAD.encode(control_key_bytes).as_bytes(),
    )?;
    write_secret_file(
        &token_path,
        URL_SAFE_NO_PAD.encode(owner_token_bytes).as_bytes(),
    )?;

    let sqlite_path = data_dir.join("gesang.sqlite");
    let payload_key = PayloadKey::new(payload_key_bytes);
    let store = Store::open_sqlite(&sqlite_path, payload_key).await?;
    let identity = VerifiedIdentity {
        issuer: "urn:gesang:local".into(),
        subject: "owner".into(),
    };
    let owner = store.bind_owner(&identity).await?;
    let _ = gesang_host::seed_initial_password_if_empty(&store, owner.id).await;
    let agent = store.ensure_agent(&owner, "chopin", "owner").await?;

    let k8s_token_path = keys_dir.join("k8s.token");
    if options.driver == DriverKind::Kubernetes && !k8s_token_path.exists() {
        write_secret_file(&k8s_token_path, b"replace-with-service-account-token")?;
    }

    let runtime = match options.driver {
        DriverKind::Process => {
            let derived = process::derive_internal_keys(&control_key_bytes);
            let custody_key = CustodyKey::new(derived.custody_key)
                .map_err(|err| CliError::Runtime(format!("invalid custody key: {err}")))?;
            let custody = Custody::new(store.clone(), custody_key);
            process::ensure_agent_custody_initialized(&custody, &owner, agent.id, &workspaces_dir)
                .await?;
            RuntimeConfig {
                driver: DriverKind::Process,
                lease_ms: 60_000,
                delivery_lease_ms: 10_000,
                retry_delay_ms: 1_000,
                recovery_interval_ms: 1_000,
                idle_reclaim_after_ms: None,
                process: Some(ProcessDriverConfig {
                    node_bin: options.node_bin.unwrap_or_else(|| "node".into()),
                    chopin_entry: options
                        .chopin_entry
                        .unwrap_or_else(|| PathBuf::from("apps/tui/dist/bin.js")),
                    native_module: options.native_module,
                    workspace_root: workspaces_dir,
                    queue_capacity: 8,
                    goal_retry_after_ms: 500,
                    vault_sync_ms: 60_000,
                    stop_timeout_ms: 5_000,
                    default_model: None,
                    review_model: None,
                    allowed_models: Vec::new(),
                    allow_client_mcp: false,
                    personal_models: false,
                    rsi_enabled: true,
                    rsi_interval_ms: None,
                    rsi_initial_delay_ms: None,
                    rsi_busy_retry_ms: None,
                    jobs_policy_revision: "local-v1".into(),
                    jobs_inherit_env: false,
                }),
                local: None,
                worker: None,
                kubernetes: None,
            }
        }
        DriverKind::Local => RuntimeConfig {
            driver: DriverKind::Local,
            lease_ms: 60_000,
            delivery_lease_ms: 10_000,
            retry_delay_ms: 1_000,
            recovery_interval_ms: 5_000,
            idle_reclaim_after_ms: Some(900_000),
            process: None,
            worker: None,
            local: Some(LocalDriverConfig {
                executor: "docker".into(),
                image: "ghcr.io/codeprometheus/chopin-runtime:latest".into(),
                command: vec!["node".into(), "dist/main.js".into()],
                workspace_root: workspaces_dir,
                service_port: 8080,
            }),
            kubernetes: None,
        },
        DriverKind::Kubernetes => RuntimeConfig {
            driver: DriverKind::Kubernetes,
            lease_ms: 60_000,
            delivery_lease_ms: 10_000,
            retry_delay_ms: 1_000,
            recovery_interval_ms: 5_000,
            idle_reclaim_after_ms: Some(900_000),
            process: None,
            worker: None,
            local: None,
            kubernetes: Some(KubernetesDriverConfig {
                api_server: "https://kubernetes.default.svc".into(),
                namespace: "gesang".into(),
                bearer_token_file: k8s_token_path,
                ca_pem_file: None,
                runtime_class_kind: "native".into(),
                runtime_class_name: None,
                user_namespaces: true,
                image: "ghcr.io/codeprometheus/chopin-runtime:latest".into(),
                command: vec!["node".into(), "dist/main.js".into()],
                storage_class_name: None,
                pvc_size: "10Gi".into(),
                service_port: 8080,
                request_timeout_ms: 10_000,
            }),
        },
    };

    let config = ServerConfig {
        storage: StorageConfig {
            sqlite_path,
            payload_key_file: payload_key_path,
            control_key_file: control_key_path,
        },
        auth: AuthConfig {
            issuer: identity.issuer,
            subject: identity.subject,
            token_file: token_path.clone(),
            engine_token_file: None,
            external_oidc: None,
        },
        server: HttpServerConfig {
            bind: "127.0.0.1:8787".into(),
            internal_bind: Some("127.0.0.1:0".into()),
            public_issuer: None,
            push: None,
            web_dir: None,
        },
        runtime,
    };
    write_server_config(&config_path, &config)?;

    println!("Initialized gesang deployment in {}", data_dir.display());
    println!("  config:      {}", config_path.display());
    println!("  owner_id:    {}", owner.id);
    println!("  agent_id:    {}", agent.id);
    println!("  token_file:  {} (mode 0600)", token_path.display());
    println!();
    println!("Next steps:");
    println!("  1. gesang doctor --config {}", config_path.display());
    println!("  2. gesang serve --config {}", config_path.display());
    println!(
        "  3. gesang login --endpoint http://127.0.0.1:8787 --token-file {}",
        token_path.display()
    );
    Ok(())
}

/// Runs the standalone `gesang` HTTP, SSE, OpenAPI, and recovery server until `SIGINT`/`SIGTERM`.
pub async fn run_serve(options: ServeOptions) -> Result<(), CliError> {
    let config = load_server_config(&options.config)?;
    let store = open_store(&config.storage).await?;
    let owner = store
        .bind_owner(&VerifiedIdentity {
            issuer: config.auth.issuer.clone(),
            subject: config.auth.subject.clone(),
        })
        .await?;
    let agent = store
        .ensure_agent(&owner, "chopin", &config.auth.subject)
        .await?;
    let _ = gesang_host::seed_initial_password_if_empty(&store, owner.id).await;

    let token = read_secret_file(&config.auth.token_file)?;
    let control_root_bytes = read_key_32(&config.storage.control_key_file, "control key")?;
    let derived = process::derive_internal_keys(&control_root_bytes);
    let control_key = Arc::new(ControlKey::new(derived.control_key));
    let custody_key = CustodyKey::new(derived.custody_key)
        .map_err(|err| CliError::Runtime(format!("invalid custody key: {err}")))?;
    let custody = Arc::new(Custody::new(store.clone(), custody_key));
    let job_control_key = Arc::new(JobControlKey::new(derived.job_control_key));

    // Ensure chopin-job-broker tables exist in the shared SQLite database.
    sqlx::raw_sql(chopin_job_broker::SQLITE_SCHEMA_V1)
        .execute(store.pool())
        .await
        .map_err(|err| {
            CliError::Runtime(format!("failed initializing job broker schema: {err}"))
        })?;

    // Bind dedicated loopback-only listener for /internal/v1/* and /jobs/v1/*.
    let internal_bind = config
        .server
        .internal_bind
        .as_deref()
        .unwrap_or("127.0.0.1:0");
    let internal_addr_parsed: std::net::SocketAddr = internal_bind.parse().map_err(|err| {
        CliError::InvalidArgument(format!("invalid internal_bind `{internal_bind}`: {err}"))
    })?;
    if !internal_addr_parsed.ip().is_loopback() {
        return Err(CliError::InvalidArgument(format!(
            "internal_bind `{internal_bind}` must be a loopback address"
        )));
    }
    let internal_listener = tokio::net::TcpListener::bind(internal_addr_parsed)
        .await
        .map_err(|source| CliError::Io {
            path: PathBuf::from(internal_bind),
            source,
        })?;
    let internal_local_addr = internal_listener
        .local_addr()
        .map_err(|source| CliError::Io {
            path: PathBuf::from(internal_bind),
            source,
        })?;
    let internal_base_url = format!("http://{internal_local_addr}");

    let launch_tokens = process::LaunchTokenRegistry::default();
    let jobs_policy_revision = config
        .runtime
        .process
        .as_ref()
        .map_or_else(|| "local-v1".to_owned(), |p| p.jobs_policy_revision.clone());

    let personal_claims = PersonalCredentialClaims::default();
    let max_internal_body = NonZeroUsize::new(1024 * 1024)
        .ok_or_else(|| CliError::Runtime("invalid body limit".into()))?;
    let control_plane = ControlPlane::new(
        store.clone(),
        control_key.clone(),
        Arc::new(process::LocalControlPolicy),
        SignedDuration::from_millis(config.runtime.recovery_interval_ms.max(1)),
    )?
    .with_execution_custody(custody.clone())
    .with_initialization_custody(custody.clone());

    let job_authority = Arc::new(JobAuthority::with_transactional_policy(
        store.clone(),
        job_control_key.clone(),
        Arc::new(process::LocalJobPolicy::new(jobs_policy_revision.clone())),
        NonZeroU64::new(500).ok_or_else(|| CliError::Runtime("invalid retry delay".into()))?,
    ));
    let worker_transport = process::build_worker_transport(config.runtime.worker.as_ref())?;
    let job_broker = Arc::new(
        Broker::with_ledger(
            LedgerStore::Sqlite(store.pool().clone()),
            Ledger::new(JobKey::new(derived.job_ledger_key)),
            job_authority,
            worker_transport,
            BrokerSettings {
                version: 1,
                revision: jobs_policy_revision,
                poll_after_ms: 50,
                recovery_interval_ms: config.runtime.recovery_interval_ms.max(1) as u64,
                request_timeout_ms: 10_000,
                frame_bytes: 32 * 1024,
                output_page_bytes: 64 * 1024,
                max_body_bytes: 256 * 1024,
            },
            &format!("{internal_base_url}/jobs/v1/"),
        )
        .map_err(|err| CliError::Runtime(format!("failed constructing job broker: {err}")))?,
    );
    let internal_router = control_plane
        .clone()
        .router(max_internal_body)
        .merge(
            control_plane.personal_model_claim_router(personal_claims.clone(), max_internal_body),
        )
        .nest("/jobs/v1", job_broker.router());

    let (provider, process_provider, connector_mode): (
        Arc<dyn InstanceProvider>,
        Option<Arc<process::LocalProcessRuntimeProvider>>,
        RuntimeConnectorMode,
    ) = match config.runtime.driver {
        DriverKind::Process => {
            let proc_cfg = config.runtime.process.clone().ok_or_else(|| {
                CliError::InvalidArgument("missing [runtime.process] configuration".into())
            })?;
            if proc_cfg.personal_models
                && proc_cfg.default_model.is_none()
                && proc_cfg.allowed_models.is_empty()
            {
                return Err(CliError::InvalidArgument(
                    "runtime.process.personal_models requires default_model or allowed_models"
                        .into(),
                ));
            }
            process::ensure_agent_custody_initialized(
                &custody,
                &owner,
                agent.id,
                &proc_cfg.workspace_root,
            )
            .await?;
            let proc_provider = Arc::new(process::LocalProcessRuntimeProvider::new(
                proc_cfg,
                store.clone(),
                custody.clone(),
                control_key.clone(),
                job_control_key.clone(),
                launch_tokens.clone(),
                internal_base_url.clone(),
            ));
            (
                proc_provider.clone(),
                Some(proc_provider),
                RuntimeConnectorMode::PerInstance(launch_tokens),
            )
        }
        _ => {
            let engine_token = match &config.auth.engine_token_file {
                Some(path) => read_secret_file(path)?,
                None => read_secret_file(&config.storage.control_key_file)?,
            };
            let (provider, _) = build_provider(&config.runtime)?;
            (provider, None, RuntimeConnectorMode::Static(engine_token))
        }
    };
    let policy = build_runtime_policy(&config.runtime)?;

    let engine = Arc::new(EngineAdapter::new(
        store.clone(),
        Arc::new(RuntimeEngineConnector {
            mode: connector_mode,
        }),
        EngineConnectionPolicy {
            operation_timeout: Duration::from_secs(30),
            idle_timeout: Duration::from_secs(60),
        },
    )?);
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let kernel = Arc::new(Kernel::new(
        store.clone(),
        provider,
        engine.clone(),
        policy,
    )?);
    let auth = Arc::new(StandaloneAuthenticator::new(&token, owner, store.clone()));

    let mut config = config;
    apply_serve_env_overrides(
        &mut config,
        options.bind.as_deref(),
        std::env::var("GESANG_BIND_ADDR").ok().as_deref(),
        std::env::var("GESANG_PUBLIC_ORIGIN").ok().as_deref(),
        std::env::var("GESANG_PUSH_ALLOWED_ORIGINS").ok().as_deref(),
    );

    let bind_addr = options.bind.as_deref().unwrap_or(&config.server.bind);
    let listener = tokio::net::TcpListener::bind(bind_addr)
        .await
        .map_err(|source| CliError::Io {
            path: PathBuf::from(bind_addr),
            source,
        })?;
    let local_addr = listener.local_addr().map_err(|source| CliError::Io {
        path: PathBuf::from(bind_addr),
        source,
    })?;

    let issuer = config
        .server
        .public_issuer
        .clone()
        .unwrap_or_else(|| format!("http://{local_addr}"));
    let (metadata, builtin_oauth_params) = if let Some(external) = &config.auth.external_oidc {
        (
            ServerConfiguration {
                api_version: 1,
                issuer: external.issuer.clone(),
                authorization_endpoint: external.authorization_endpoint.clone(),
                token_endpoint: external.token_endpoint.clone(),
                client_id: external.client_id.clone(),
                redirect_uri: external.redirect_uri.clone(),
                scopes: external.scopes.clone(),
            },
            None,
        )
    } else {
        let client_id = "gesang-cli".to_owned();
        let redirect_uri = "dev.gesang.app:/oauth/callback".to_owned();
        (
            ServerConfiguration {
                api_version: 1,
                issuer: issuer.clone(),
                authorization_endpoint: format!("{issuer}/oauth/authorize"),
                token_endpoint: format!("{issuer}/oauth/token"),
                client_id: client_id.clone(),
                redirect_uri: redirect_uri.clone(),
                scopes: vec!["offline_access".into(), "gesang:owner".into()],
            },
            Some((client_id, redirect_uri)),
        )
    };
    let (unified_push_policy, push_dispatcher) =
        build_push(store.clone(), config.server.push.as_ref())?;
    let resolved_web_dir = options
        .web_dir
        .or_else(|| {
            std::env::var("GESANG_WEB_DIR")
                .ok()
                .map(|raw| raw.trim().to_owned())
                .filter(|raw| !raw.is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| config.server.web_dir.clone());
    let ui_build_id = if let Some(ref dir) = resolved_web_dir {
        web::compute_dir_ui_build_id(dir)
    } else {
        web::EMBEDDED_UI_BUILD_ID.to_owned()
    };
    let releases_dir = std::env::var("GESANG_RELEASES_DIR")
        .ok()
        .map(|raw| raw.trim().to_owned())
        .filter(|raw| !raw.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            config
                .storage
                .sqlite_path
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join("releases")
        });
    let web_bundle_dir = std::env::var("GESANG_WEB_BUNDLE_DIR")
        .ok()
        .map(|raw| raw.trim().to_owned())
        .filter(|raw| !raw.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            config
                .storage
                .sqlite_path
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join("web-bundle")
        });
    let host = GesangHost::builder(kernel.clone(), engine.clone(), auth)
        .public_metadata(metadata)
        .unified_push_policy(unified_push_policy)
        .push_dispatcher(push_dispatcher.clone())
        .personal_credential_claims(personal_claims)
        .ui_build_id(ui_build_id)
        .releases_dir(releases_dir)
        .web_bundle_dir(web_bundle_dir.clone())
        .shutdown(shutdown_rx.clone())
        .build()?;

    let mut router: Router = host.router();
    if let Some((client_id, redirect_uri)) = builtin_oauth_params {
        let oauth_router = oauth::OAuthIssuer::new(store.clone(), client_id, redirect_uri)
            .with_sse_hubs(host.sse_hub().clone(), host.hub_sse().clone())
            .router()
            .layer(axum::extract::DefaultBodyLimit::max(64 * 1024));
        router = router.merge(oauth_router);
    }
    let has_web_console = if let Some(dir) = resolved_web_dir {
        let static_web =
            web::StaticWebDir::open(&dir).map_err(|source| CliError::Io { path: dir, source })?;
        router = router.fallback(axum::routing::get(web::serve_static_web).with_state(static_web));
        true
    } else if !web::EMBEDDED_WEB_ASSETS.is_empty() {
        router = router
            .fallback(axum::routing::get(web::serve_embedded_web).with_state(Some(web_bundle_dir)));
        true
    } else {
        false
    };

    let mut internal_shutdown_rx = shutdown_rx.clone();
    let internal_server_handle = tokio::spawn(async move {
        let _ = axum::serve(internal_listener, internal_router)
            .with_graceful_shutdown(async move {
                let _ = internal_shutdown_rx.changed().await;
            })
            .await;
    });
    let rsi_push = push_dispatcher.clone();
    let push_watcher_handle =
        push_dispatcher.spawn_runtime_watcher(engine, shutdown_rx.clone(), Duration::from_secs(1));
    let rsi_store = store.clone();
    let rsi_sse = host.hub_sse().clone();
    let mut rsi_shutdown_rx = shutdown_rx.clone();
    let rsi_handle = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(6 * 3600));
        interval.tick().await;
        loop {
            tokio::select! {
                _ = rsi_shutdown_rx.changed() => break,
                _ = interval.tick() => {
                    let _ = gesang_host::run_scheduled_rsi_distillation(
                        &rsi_store,
                        &rsi_sse,
                        Some(&rsi_push),
                    ).await;
                }
            }
        }
    });
    let recovery_kernel = kernel.clone();
    let recovery_handle = tokio::spawn(async move {
        if let Err(error) = recovery_kernel
            .run_recovery(shutdown_rx, |lane, err| {
                eprintln!("recovery lane {lane:?} error: {err}");
            })
            .await
        {
            eprintln!("recovery loop exited with error: {error}");
        }
    });

    println!("listening on http://{local_addr}");
    if has_web_console {
        println!("web console: http://{local_addr}");
    }
    axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            let _ = shutdown_tx.send(true);
        })
        .await
        .map_err(|source| CliError::Io {
            path: PathBuf::from(bind_addr),
            source,
        })?;

    let _ = push_watcher_handle.await;
    let _ = rsi_handle.await;
    let _ = recovery_handle.await;
    if let Some(proc_provider) = process_provider {
        proc_provider.shutdown_all().await;
    }
    let _ = internal_server_handle.await;
    Ok(())
}

/// Issues a single-use, time-bounded invite/login code for built-in OAuth2 PKCE login.
pub async fn run_invite_issue(
    config_path: &Path,
    subject: Option<String>,
    ttl_secs: i64,
    scopes: Vec<String>,
    json: bool,
) -> Result<(), CliError> {
    let config = load_server_config(config_path)?;
    let store = open_store(&config.storage).await?;
    let effective_subject = subject
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(config.auth.subject.as_str())
        .to_owned();
    let owner = store
        .bind_owner(&VerifiedIdentity {
            issuer: config.auth.issuer,
            subject: effective_subject.clone(),
        })
        .await?;
    let agent = store
        .ensure_agent(&owner, "chopin", &effective_subject)
        .await?;
    if config.runtime.driver == DriverKind::Process
        && let Some(proc_cfg) = &config.runtime.process
    {
        let root = read_key_32(&config.storage.control_key_file, "control key")?;
        let derived = process::derive_internal_keys(&root);
        let custody_key = CustodyKey::new(derived.custody_key)
            .map_err(|err| CliError::Runtime(format!("invalid custody key: {err}")))?;
        let custody = Custody::new(store.clone(), custody_key);
        process::ensure_agent_custody_initialized(
            &custody,
            &owner,
            agent.id,
            &proc_cfg.workspace_root,
        )
        .await?;
    }
    let effective_scopes = if scopes.is_empty() {
        vec!["offline_access".to_owned(), "gesang:owner".to_owned()]
    } else {
        scopes
    };
    let issued = store
        .issue_invite(
            &owner,
            effective_scopes,
            SignedDuration::from_secs(ttl_secs),
        )
        .await?;
    if json {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Out {
            id: uuid::Uuid,
            owner_id: uuid::Uuid,
            agent_id: uuid::Uuid,
            subject: String,
            code: String,
            scopes: Vec<String>,
            expires_at: String,
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&Out {
                id: issued.id,
                owner_id: issued.owner_id,
                agent_id: agent.id,
                subject: effective_subject,
                code: issued.code.as_str().to_owned(),
                scopes: issued.scopes,
                expires_at: issued.expires_at.to_string(),
            })?
        );
    } else {
        println!("invite_id:  {}", issued.id);
        println!("subject:    {effective_subject}");
        println!("owner_id:   {}", issued.owner_id);
        println!("agent_id:   {}", agent.id);
        println!("code:       {}", issued.code.as_str());
        println!("expires_at: {}", issued.expires_at);
    }
    Ok(())
}

/// Lists registered devices persisted in `platform.sqlite`.
pub async fn run_device_list(config_path: &Path, json: bool) -> Result<(), CliError> {
    let config = load_server_config(config_path)?;
    let store = open_store(&config.storage).await?;
    let devices = store.list_devices(None).await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&devices)?);
    } else if devices.is_empty() {
        println!("No devices registered.");
    } else {
        println!(
            "{:<36} {:<20} {:<10} NAME",
            "DEVICE_ID", "OWNER_ID", "REVOKED"
        );
        for dev in devices {
            println!(
                "{:<36} {:<20} {:<10} {}",
                dev.id,
                dev.owner_id,
                dev.revoked_at.is_some(),
                dev.name
            );
        }
    }
    Ok(())
}

/// Immediately revokes a single device's access/refresh tokens and push registration.
pub async fn run_device_revoke(config_path: &Path, device_id: &str) -> Result<(), CliError> {
    let id = uuid::Uuid::parse_str(device_id)
        .map_err(|_| CliError::InvalidArgument(format!("invalid device UUID `{device_id}`")))?;
    let config = load_server_config(config_path)?;
    let store = open_store(&config.storage).await?;
    store.revoke_device(None, id).await?;
    println!("revoked device {id}");
    Ok(())
}

/// Issues a single-use enrollment token for adding a dynamic host node.
pub async fn run_node_invite(
    config_path: &Path,
    subject: Option<String>,
    name: &str,
    tags: Vec<String>,
    ttl_secs: i64,
    json: bool,
) -> Result<(), CliError> {
    if ttl_secs <= 0 {
        return Err(CliError::InvalidArgument(
            "enrollment ttl_secs must be positive".into(),
        ));
    }
    let config = load_server_config(config_path)?;
    let store = open_store(&config.storage).await?;
    let effective_subject = subject
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(config.auth.subject.as_str())
        .to_owned();
    let owner = store
        .bind_owner(&VerifiedIdentity {
            issuer: config.auth.issuer,
            subject: effective_subject,
        })
        .await?;
    let issued = store
        .create_node_enrollment(
            &owner,
            name,
            tags,
            jiff::SignedDuration::from_secs(ttl_secs),
        )
        .await?;
    if json {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Out {
            enrollment_id: uuid::Uuid,
            owner_id: uuid::Uuid,
            name: String,
            tags: Vec<String>,
            enrollment_token: String,
            expires_at: String,
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&Out {
                enrollment_id: issued.enrollment_id,
                owner_id: issued.owner_id,
                name: issued.suggested_name,
                tags: issued.tags,
                enrollment_token: issued.enrollment_token.as_str().to_owned(),
                expires_at: issued.expires_at.to_string(),
            })?
        );
    } else {
        println!("enrollment_id:    {}", issued.enrollment_id);
        println!("owner_id:         {}", issued.owner_id);
        println!("name:             {}", issued.suggested_name);
        println!("tags:             {}", issued.tags.join(","));
        println!("enrollment_token: {}", issued.enrollment_token.as_str());
        println!("expires_at:       {}", issued.expires_at);
    }
    Ok(())
}

/// Lists enrolled non-revoked host nodes for the configured owner.
pub async fn run_node_list(
    config_path: &Path,
    subject: Option<String>,
    json: bool,
) -> Result<(), CliError> {
    let config = load_server_config(config_path)?;
    let store = open_store(&config.storage).await?;
    let effective_subject = subject
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(config.auth.subject.as_str())
        .to_owned();
    let owner = store
        .bind_owner(&VerifiedIdentity {
            issuer: config.auth.issuer,
            subject: effective_subject,
        })
        .await?;
    let nodes = store.list_nodes(&owner).await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&nodes)?);
    } else if nodes.is_empty() {
        println!("No nodes enrolled.");
    } else {
        println!(
            "{:<36} {:<8} {:<7} {:<8} NAME",
            "NODE_ID", "STATUS", "OS", "SESSIONS"
        );
        for node in nodes {
            println!(
                "{:<36} {:<8} {:<7} {:<8} {}",
                node.node_id,
                node.status.as_str(),
                node.os.as_str(),
                node.active_session_count,
                node.name
            );
        }
    }
    Ok(())
}

/// Immediately revokes a host node and invalidates its node token.
pub async fn run_node_revoke(
    config_path: &Path,
    subject: Option<String>,
    node_id: &str,
) -> Result<(), CliError> {
    let id = uuid::Uuid::parse_str(node_id)
        .map_err(|_| CliError::InvalidArgument(format!("invalid node UUID `{node_id}`")))?;
    let config = load_server_config(config_path)?;
    let store = open_store(&config.storage).await?;
    let effective_subject = subject
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(config.auth.subject.as_str())
        .to_owned();
    let owner = store
        .bind_owner(&VerifiedIdentity {
            issuer: config.auth.issuer,
            subject: effective_subject,
        })
        .await?;
    store.revoke_node(&owner, id).await?;
    println!("revoked node {id}");
    Ok(())
}

/// Diagnoses configuration, keys, database, driver capabilities, and optional web directory.
pub async fn run_doctor(options: DoctorOptions) -> Result<(), CliError> {
    let mut checks = Vec::new();
    let mut all_ok = true;

    let config = match load_server_config(&options.config) {
        Ok(cfg) => {
            checks.push(DoctorCheck::pass(
                "config",
                format!("loaded {}", options.config.display()),
            ));
            cfg
        }
        Err(err) => {
            checks.push(DoctorCheck::fail("config", err.to_string()));
            emit_doctor_report(&checks, options.json)?;
            return Err(err);
        }
    };

    for (name, path) in [
        ("payload_key", &config.storage.payload_key_file),
        ("control_key", &config.storage.control_key_file),
        ("owner_token", &config.auth.token_file),
    ] {
        match read_secret_file(path) {
            Ok(_) if has_restrictive_permissions(path) => {
                checks.push(DoctorCheck::pass(
                    name,
                    format!("{} (0600)", path.display()),
                ));
            }
            Ok(_) => {
                all_ok = false;
                checks.push(DoctorCheck::fail(
                    name,
                    format!(
                        "{} has overly permissive file mode (expected 0600)",
                        path.display()
                    ),
                ));
            }
            Err(err) => {
                all_ok = false;
                checks.push(DoctorCheck::fail(name, err.to_string()));
            }
        }
    }

    match open_store(&config.storage).await {
        Ok(store) => {
            let identity = VerifiedIdentity {
                issuer: config.auth.issuer.clone(),
                subject: config.auth.subject.clone(),
            };
            match store.bind_owner(&identity).await {
                Ok(owner) => {
                    checks.push(DoctorCheck::pass(
                        "database",
                        format!("connected and migrated (owner {})", owner.id),
                    ));
                }
                Err(err) => {
                    all_ok = false;
                    checks.push(DoctorCheck::fail("database", err.to_string()));
                }
            }
        }
        Err(err) => {
            all_ok = false;
            checks.push(DoctorCheck::fail("database", err.to_string()));
        }
    }

    match driver_capabilities(&config.runtime) {
        Ok(caps) => {
            checks.push(DoctorCheck::pass(
                "runtime_capabilities",
                format!(
                    "isolation={:?}, survives_controller_restart={}, supports_scale_to_zero={}",
                    caps.isolation, caps.survives_controller_restart, caps.supports_scale_to_zero
                ),
            ));
        }
        Err(err) => {
            all_ok = false;
            checks.push(DoctorCheck::fail("runtime_capabilities", err.to_string()));
        }
    }

    match &config.runtime.driver {
        DriverKind::Process => {
            if let Some(proc_cfg) = &config.runtime.process {
                if command_in_path(&proc_cfg.node_bin) || Path::new(&proc_cfg.node_bin).is_file() {
                    checks.push(DoctorCheck::pass(
                        "runtime_dependency",
                        format!("found node runtime `{}`", proc_cfg.node_bin),
                    ));
                } else {
                    checks.push(DoctorCheck::warn(
                        "runtime_dependency",
                        format!("node runtime `{}` not found", proc_cfg.node_bin),
                    ));
                }
                if proc_cfg.chopin_entry.is_file() {
                    checks.push(DoctorCheck::pass(
                        "runtime_entry",
                        format!("found {}", proc_cfg.chopin_entry.display()),
                    ));
                } else {
                    checks.push(DoctorCheck::warn(
                        "runtime_entry",
                        format!(
                            "entrypoint {} not found yet",
                            proc_cfg.chopin_entry.display()
                        ),
                    ));
                }
                if proc_cfg.personal_models
                    && proc_cfg.default_model.is_none()
                    && proc_cfg.allowed_models.is_empty()
                {
                    all_ok = false;
                    checks.push(DoctorCheck::fail(
                        "personal_models",
                        "personal_models = true requires default_model or allowed_models".into(),
                    ));
                }
            }
        }
        DriverKind::Local => {
            if let Some(local) = &config.runtime.local {
                let bin = local_binary_name(&local.executor);
                if command_in_path(bin) {
                    checks.push(DoctorCheck::pass(
                        "runtime_dependency",
                        format!("found `{bin}` in PATH"),
                    ));
                } else {
                    checks.push(DoctorCheck::warn(
                        "runtime_dependency",
                        format!("`{bin}` not found in PATH (required to spawn local sandboxes)"),
                    ));
                }
            }
        }
        DriverKind::Kubernetes => {
            if let Some(k8s) = &config.runtime.kubernetes {
                if k8s.bearer_token_file.exists() {
                    checks.push(DoctorCheck::pass(
                        "runtime_dependency",
                        format!("Kubernetes API {} configured", k8s.api_server),
                    ));
                } else {
                    all_ok = false;
                    checks.push(DoctorCheck::fail(
                        "runtime_dependency",
                        format!(
                            "missing Kubernetes token file {}",
                            k8s.bearer_token_file.display()
                        ),
                    ));
                }
            }
        }
    }

    match &config.runtime.worker {
        None => {
            checks.push(DoctorCheck::warn(
                "command_worker",
                "no [runtime.worker] configured; command tool calls will return unavailable".into(),
            ));
        }
        Some(worker) => match process::build_worker_transport(Some(worker)) {
            Ok(_) => {
                checks.push(DoctorCheck::pass(
                    "command_worker",
                    format!(
                        "configured HTTP worker {} ({})",
                        worker.url, worker.worker_id
                    ),
                ));
            }
            Err(err) => {
                all_ok = false;
                checks.push(DoctorCheck::fail("command_worker", err.to_string()));
            }
        },
    }

    emit_doctor_report(&checks, options.json)?;
    if all_ok {
        Ok(())
    } else {
        Err(CliError::Runtime("one or more doctor checks failed".into()))
    }
}

#[derive(Serialize)]
struct DoctorCheck {
    name: &'static str,
    status: &'static str,
    detail: String,
}

impl DoctorCheck {
    fn pass(name: &'static str, detail: String) -> Self {
        Self {
            name,
            status: "pass",
            detail,
        }
    }

    fn warn(name: &'static str, detail: String) -> Self {
        Self {
            name,
            status: "warn",
            detail,
        }
    }

    fn fail(name: &'static str, detail: String) -> Self {
        Self {
            name,
            status: "fail",
            detail,
        }
    }
}

fn emit_doctor_report(checks: &[DoctorCheck], json: bool) -> Result<(), CliError> {
    if json {
        println!("{}", serde_json::to_string_pretty(checks)?);
    } else {
        for check in checks {
            println!("[{:^4}] {}: {}", check.status, check.name, check.detail);
        }
    }
    Ok(())
}

pub(crate) async fn open_store(storage: &StorageConfig) -> Result<Store, CliError> {
    let key_bytes = read_key_32(&storage.payload_key_file, "payload key")?;
    let payload_key = PayloadKey::new(key_bytes);

    Ok(Store::open_sqlite(&storage.sqlite_path, payload_key).await?)
}

fn read_key_32(path: &Path, label: &str) -> Result<[u8; 32], CliError> {
    let key_raw = read_secret_file(path)?;
    let decoded = URL_SAFE_NO_PAD
        .decode(key_raw.as_bytes())
        .map_err(|_| CliError::InvalidArgument(format!("invalid base64 {label}")))?;
    decoded
        .try_into()
        .map_err(|_| CliError::InvalidArgument(format!("{label} must decode to 32 bytes")))
}

fn driver_capabilities(runtime: &RuntimeConfig) -> Result<RuntimeCapabilities, CliError> {
    match runtime.driver {
        DriverKind::Process => {
            let _ = runtime.process.as_ref().ok_or_else(|| {
                CliError::InvalidArgument("missing [runtime.process] configuration".into())
            })?;
            Ok(RuntimeCapabilities {
                isolation: gesang_core::IsolationLevel::HostProcess,
                survives_controller_restart: false,
                fencing: std::collections::BTreeSet::from([
                    gesang_core::FencingCapability::ProcessTermination,
                ]),
                supports_scale_to_zero: false,
            })
        }
        DriverKind::Local | DriverKind::Kubernetes => build_provider(runtime).map(|(_, caps)| caps),
    }
}

fn build_provider(
    runtime: &RuntimeConfig,
) -> Result<(Arc<dyn InstanceProvider>, RuntimeCapabilities), CliError> {
    match runtime.driver {
        DriverKind::Process => Err(CliError::InvalidArgument(
            "process driver requires live internal control plane".into(),
        )),
        DriverKind::Local => {
            let local = runtime.local.as_ref().ok_or_else(|| {
                CliError::InvalidArgument("missing [runtime.local] configuration".into())
            })?;
            let kind = match local.executor.as_str() {
                "docker" => LocalExecutorKind::Docker,
                "podman" => LocalExecutorKind::Podman,
                "bwrap" | "bubblewrap" => LocalExecutorKind::Bubblewrap,
                other => {
                    return Err(CliError::InvalidArgument(format!(
                        "unsupported local executor `{other}` (expected docker, podman, or bwrap)"
                    )));
                }
            };
            let provider = LocalRuntimeProvider::new(
                LocalRuntimeConfig {
                    image: local.image.clone(),
                    command: local.command.clone(),
                    workspace_root: local.workspace_root.clone(),
                    service_port: local.service_port,
                },
                Arc::new(ContainerCliExecutor::new(
                    kind,
                    local.workspace_root.clone(),
                )),
            )?;
            let caps = provider.capabilities();
            Ok((Arc::new(provider), caps))
        }
        DriverKind::Kubernetes => {
            let k8s = runtime.kubernetes.as_ref().ok_or_else(|| {
                CliError::InvalidArgument("missing [runtime.kubernetes] configuration".into())
            })?;
            let bearer_token = read_secret_file(&k8s.bearer_token_file)?;
            let ca_pem = match &k8s.ca_pem_file {
                Some(path) => Some(fs::read_to_string(path).map_err(|source| CliError::Io {
                    path: path.clone(),
                    source,
                })?),
                None => None,
            };
            let runtime_class = match k8s.runtime_class_kind.as_str() {
                "native" => KubernetesRuntimeClass::NativeLinux {
                    runtime_class: k8s.runtime_class_name.clone(),
                    user_namespaces: k8s.user_namespaces,
                },
                "gvisor" => KubernetesRuntimeClass::GVisor {
                    runtime_class: k8s
                        .runtime_class_name
                        .clone()
                        .unwrap_or_else(|| "gvisor".into()),
                },
                "kata" => KubernetesRuntimeClass::KataMicroVm {
                    runtime_class: k8s
                        .runtime_class_name
                        .clone()
                        .unwrap_or_else(|| "kata-clh".into()),
                },
                "nitro" => KubernetesRuntimeClass::NitroSandbox {
                    runtime_class: k8s
                        .runtime_class_name
                        .clone()
                        .unwrap_or_else(|| "nitro".into()),
                },
                other => {
                    return Err(CliError::InvalidArgument(format!(
                        "unsupported kubernetes runtime_class_kind `{other}`"
                    )));
                }
            };
            let provider = KubernetesRuntimeProvider::new(KubernetesRuntimeConfig {
                api_server: k8s.api_server.clone(),
                namespace: k8s.namespace.clone(),
                bearer_token: bearer_token.as_str().to_owned(),
                ca_pem,
                runtime_class,
                image: k8s.image.clone(),
                command: k8s.command.clone(),
                storage_class_name: k8s.storage_class_name.clone(),
                pvc_size: k8s.pvc_size.clone(),
                service_port: k8s.service_port,
                request_timeout_ms: k8s.request_timeout_ms,
            })?;
            let caps = provider.capabilities();
            Ok((Arc::new(provider), caps))
        }
    }
}

fn build_runtime_policy(runtime: &RuntimeConfig) -> Result<RuntimePolicy, CliError> {
    let policy = RuntimePolicy {
        lease: SignedDuration::from_millis(runtime.lease_ms),
        delivery_lease: SignedDuration::from_millis(runtime.delivery_lease_ms),
        retry_delay: SignedDuration::from_millis(runtime.retry_delay_ms),
        recovery_interval: SignedDuration::from_millis(runtime.recovery_interval_ms),
        required_capabilities: RequiredCapabilities::default(),
    };
    policy.validate()?;
    Ok(policy)
}

fn random_bytes_32() -> Result<[u8; 32], CliError> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|err| CliError::Runtime(format!("OS randomness failed: {err}")))?;
    Ok(bytes)
}

fn absolutize(path: &Path) -> Result<PathBuf, CliError> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    let cwd = std::env::current_dir().map_err(|source| CliError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(cwd.join(path))
}

fn local_binary_name(executor: &str) -> &str {
    match executor {
        "podman" => "podman",
        "bwrap" | "bubblewrap" => "bwrap",
        _ => "docker",
    }
}

fn command_in_path(binary: &str) -> bool {
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&paths).any(|dir| dir.join(binary).is_file())
}

fn build_push(
    store: Store,
    push_cfg: Option<&crate::config::PushConfig>,
) -> Result<(UnifiedPushPolicy, PushDispatcher), CliError> {
    let policy = match push_cfg {
        Some(cfg) => UnifiedPushPolicy {
            allowed_origins: cfg.allowed_origins.clone(),
            allow_insecure_local: cfg.allow_insecure_local,
        },
        None => UnifiedPushPolicy::default(),
    };
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|err| CliError::Runtime(format!("failed to build push HTTP client: {err}")))?;
    let mut senders: Vec<Arc<dyn PushSender>> = Vec::new();
    match push_cfg {
        Some(cfg) if cfg.provider == "fcm" => {
            let project_id = cfg.fcm_project_id.clone().ok_or_else(|| {
                CliError::InvalidArgument(
                    "push.fcm_project_id is required when provider = \"fcm\"".into(),
                )
            })?;
            let token_path = cfg.fcm_token_file.as_ref().ok_or_else(|| {
                CliError::InvalidArgument(
                    "push.fcm_token_file is required when provider = \"fcm\"".into(),
                )
            })?;
            let token = read_secret_file(token_path)?;
            let endpoint = cfg.fcm_endpoint.clone().unwrap_or_else(|| {
                format!("https://fcm.googleapis.com/v1/projects/{project_id}/messages:send")
            });
            let fcm =
                FcmPushSender::new(http, &endpoint, project_id, token, cfg.allow_insecure_local)
                    .map_err(|err| {
                        CliError::InvalidArgument(format!("invalid FCM push config: {err}"))
                    })?;
            senders.push(Arc::new(fcm));
        }
        Some(cfg) if cfg.provider == "unified_push" => {
            let sender = UnifiedPushSender::new(http, cfg.endpoint.clone(), policy.clone())
                .map_err(|err| {
                    CliError::InvalidArgument(format!("invalid UnifiedPush config: {err}"))
                })?;
            senders.push(Arc::new(sender));
        }
        Some(cfg) => {
            return Err(CliError::InvalidArgument(format!(
                "unsupported push provider `{}` (expected unified_push or fcm)",
                cfg.provider
            )));
        }
        None => {
            let sender = UnifiedPushSender::new(http, None, policy.clone()).map_err(|err| {
                CliError::InvalidArgument(format!("invalid UnifiedPush config: {err}"))
            })?;
            senders.push(Arc::new(sender));
        }
    }
    Ok((policy, PushDispatcher::new(store, senders)))
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let ctrl_c = tokio::signal::ctrl_c();
        match signal(SignalKind::terminate()) {
            Ok(mut sigterm) => {
                tokio::select! {
                    _ = ctrl_c => {}
                    _ = sigterm.recv() => {}
                }
            }
            Err(_) => {
                let _ = ctrl_c.await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// Applies non-empty container environment overrides (`GESANG_BIND_ADDR`,
/// `GESANG_PUBLIC_ORIGIN`, `GESANG_PUSH_ALLOWED_ORIGINS`) to a loaded [`ServerConfig`].
pub(crate) fn apply_serve_env_overrides(
    config: &mut ServerConfig,
    cli_bind: Option<&str>,
    env_bind: Option<&str>,
    env_public_origin: Option<&str>,
    env_push_allowed_origins: Option<&str>,
) {
    if cli_bind.is_none()
        && let Some(bind) = env_bind.map(str::trim).filter(|s| !s.is_empty())
    {
        config.server.bind = bind.to_owned();
    }
    if let Some(origin) = env_public_origin.map(str::trim).filter(|s| !s.is_empty()) {
        config.server.public_issuer = Some(origin.trim_end_matches('/').to_owned());
    }
    if let Some(raw_origins) = env_push_allowed_origins {
        let origins: Vec<String> = raw_origins
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect();
        if !origins.is_empty() {
            match config.server.push.as_mut() {
                Some(push) => {
                    push.allowed_origins = origins;
                }
                None => {
                    config.server.push = Some(crate::config::PushConfig {
                        provider: "unified_push".to_owned(),
                        endpoint: None,
                        allowed_origins: origins,
                        allow_insecure_local: false,
                        fcm_endpoint: None,
                        fcm_project_id: None,
                        fcm_token_file: None,
                    });
                }
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod env_override_tests {
    use super::*;
    use crate::config::{AuthConfig, HttpServerConfig, RuntimeConfig, StorageConfig};

    fn base_config() -> ServerConfig {
        ServerConfig {
            storage: StorageConfig {
                sqlite_path: PathBuf::from("gesang.sqlite"),
                payload_key_file: PathBuf::from("payload.key"),
                control_key_file: PathBuf::from("control.key"),
            },
            auth: AuthConfig {
                issuer: "urn:gesang:local".into(),
                subject: "owner".into(),
                token_file: PathBuf::from("owner.token"),
                engine_token_file: None,
                external_oidc: None,
            },
            server: HttpServerConfig {
                bind: "127.0.0.1:8787".into(),
                internal_bind: None,
                public_issuer: None,
                push: None,
                web_dir: None,
            },
            runtime: RuntimeConfig {
                driver: DriverKind::Local,
                lease_ms: 60_000,
                delivery_lease_ms: 10_000,
                retry_delay_ms: 1_000,
                recovery_interval_ms: 5_000,
                idle_reclaim_after_ms: None,
                process: None,
                worker: None,
                local: None,
                kubernetes: None,
            },
        }
    }

    #[test]
    fn env_overrides_apply_when_non_empty_and_respect_cli_bind() {
        let mut cfg = base_config();
        apply_serve_env_overrides(
            &mut cfg,
            None,
            Some("0.0.0.0:8080"),
            Some("https://hub.example.com/"),
            Some("https://ntfy.example.com, https://push.example.com "),
        );
        assert_eq!(cfg.server.bind, "0.0.0.0:8080");
        assert_eq!(
            cfg.server.public_issuer.as_deref(),
            Some("https://hub.example.com")
        );
        let push = cfg.server.push.as_ref().expect("push initialized");
        assert_eq!(push.provider, "unified_push");
        assert_eq!(
            push.allowed_origins,
            vec!["https://ntfy.example.com", "https://push.example.com"]
        );

        // CLI --bind wins over GESANG_BIND_ADDR; empty env values are ignored.
        apply_serve_env_overrides(
            &mut cfg,
            Some("127.0.0.1:9000"),
            Some("0.0.0.0:9999"),
            Some("  "),
            Some(","),
        );
        assert_eq!(cfg.server.bind, "0.0.0.0:8080");
        assert_eq!(
            cfg.server.public_issuer.as_deref(),
            Some("https://hub.example.com")
        );
        assert_eq!(
            cfg.server
                .push
                .as_ref()
                .expect("push kept")
                .allowed_origins
                .len(),
            2
        );
    }
}
