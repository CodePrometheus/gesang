//! Server lifecycle commands: `init`, `serve`, and `doctor`.

pub mod web;

use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use async_trait::async_trait;
use axum::{Router, extract::State};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chopin_protocol::ChordClient;
use gesang_api::ServerConfiguration;
use gesang_core::{
    Error as CoreError, InstanceProvider, Kernel, Owner, PayloadKey, RequiredCapabilities, Runtime,
    RuntimeCapabilities, RuntimePolicy, Store, VerifiedIdentity,
};
use gesang_host::{
    AuthError, AuthenticatedCaller, CallerAuthenticator, EngineAdapter, EngineConnectionPolicy,
    EngineConnector, GesangHost,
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
        RuntimeConfig, ServerConfig, StorageConfig, has_restrictive_permissions,
        load_server_config, read_secret_file, write_secret_file, write_server_config,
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
    /// Optional static frontend directory override.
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
struct StaticTokenAuthenticator {
    expected_sha256: [u8; 32],
    owner: Owner,
}

impl StaticTokenAuthenticator {
    fn new(token: &Zeroizing<String>, owner: Owner) -> Self {
        let digest: [u8; 32] = Sha256::digest(token.as_bytes()).into();
        Self {
            expected_sha256: digest,
            owner,
        }
    }
}

#[async_trait]
impl CallerAuthenticator for StaticTokenAuthenticator {
    async fn authenticate(&self, bearer_token: &str) -> Result<AuthenticatedCaller, AuthError> {
        let actual: [u8; 32] = Sha256::digest(bearer_token.as_bytes()).into();
        let diff = self
            .expected_sha256
            .iter()
            .zip(actual.iter())
            .fold(0_u8, |acc, (a, b)| acc | (a ^ b));
        if diff == 0 {
            Ok(AuthenticatedCaller::owner(self.owner.clone()))
        } else {
            Err(AuthError::Unauthorized)
        }
    }
}

struct RuntimeEngineConnector {
    engine_token: Zeroizing<String>,
}

#[async_trait]
impl EngineConnector for RuntimeEngineConnector {
    async fn connect(&self, runtime: &Runtime) -> gesang_core::Result<ChordClient> {
        if runtime.locator.is_empty() {
            return Err(CoreError::RuntimeNotReady);
        }
        ChordClient::connect(&runtime.locator, &self.engine_token)
            .await
            .map_err(|_| CoreError::Uncertain("execution runtime connection failed".into()))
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
    let agent = store.ensure_agent(&owner, "chopin", "owner").await?;

    let k8s_token_path = keys_dir.join("k8s.token");
    if options.driver == DriverKind::Kubernetes && !k8s_token_path.exists() {
        write_secret_file(&k8s_token_path, b"replace-with-service-account-token")?;
    }

    let runtime = match options.driver {
        DriverKind::Local => RuntimeConfig {
            driver: DriverKind::Local,
            lease_ms: 60_000,
            delivery_lease_ms: 10_000,
            retry_delay_ms: 1_000,
            recovery_interval_ms: 5_000,
            idle_reclaim_after_ms: Some(900_000),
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
            sqlite_path: Some(sqlite_path),
            postgres_url_env: None,
            payload_key_file: payload_key_path,
            control_key_file: control_key_path,
        },
        auth: AuthConfig {
            issuer: identity.issuer,
            subject: identity.subject,
            token_file: token_path.clone(),
            engine_token_file: None,
        },
        server: HttpServerConfig {
            bind: "127.0.0.1:8787".into(),
            web_dir: None,
            public_issuer: None,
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
    let _agent = store
        .ensure_agent(&owner, "chopin", &config.auth.subject)
        .await?;

    let token = read_secret_file(&config.auth.token_file)?;
    let engine_token = match &config.auth.engine_token_file {
        Some(path) => read_secret_file(path)?,
        None => read_secret_file(&config.storage.control_key_file)?,
    };

    let (provider, _) = build_provider(&config.runtime)?;
    let policy = build_runtime_policy(&config.runtime)?;

    let engine = Arc::new(EngineAdapter::new(
        store.clone(),
        Arc::new(RuntimeEngineConnector { engine_token }),
        EngineConnectionPolicy {
            operation_timeout: Duration::from_secs(30),
            idle_timeout: Duration::from_secs(60),
        },
    )?);
    let kernel = Arc::new(Kernel::new(store, provider, engine.clone(), policy)?);
    let auth = Arc::new(StaticTokenAuthenticator::new(&token, owner));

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
    let host = GesangHost::builder(kernel.clone(), engine, auth)
        .public_metadata(ServerConfiguration {
            api_version: 1,
            issuer: issuer.clone(),
            authorization_endpoint: format!("{issuer}/oauth/authorize"),
            token_endpoint: format!("{issuer}/oauth/token"),
            client_id: "gesang-cli".into(),
            redirect_uri: "dev.gesang.app:/oauth/callback".into(),
            scopes: vec!["offline_access".into()],
        })
        .build()?;

    let mut router: Router = host.router();
    let web_dir = options.web_dir.or(config.server.web_dir);
    if let Some(dir) = web_dir.as_deref() {
        let static_web = web::StaticWebDir::open(dir).map_err(|source| CliError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        router = router.fallback(move |request| {
            let web = static_web.clone();
            async move { web::serve_static_web(State(web), request).await }
        });
    }

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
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
    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .map_err(|source| CliError::Io {
            path: PathBuf::from(bind_addr),
            source,
        })?;

    let _ = shutdown_tx.send(true);
    let _ = recovery_handle.await;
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

    match build_provider(&config.runtime) {
        Ok((_provider, caps)) => {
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

    if let Some(web_dir) = &config.server.web_dir {
        match web::StaticWebDir::open(web_dir) {
            Ok(_) if web_dir.join("index.html").is_file() => {
                checks.push(DoctorCheck::pass(
                    "web_dir",
                    format!("static frontend ready at {}", web_dir.display()),
                ));
            }
            Ok(_) => {
                all_ok = false;
                checks.push(DoctorCheck::fail(
                    "web_dir",
                    format!("{} is missing index.html", web_dir.display()),
                ));
            }
            Err(err) => {
                all_ok = false;
                checks.push(DoctorCheck::fail(
                    "web_dir",
                    format!("{}: {err}", web_dir.display()),
                ));
            }
        }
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

async fn open_store(storage: &StorageConfig) -> Result<Store, CliError> {
    let key_raw = read_secret_file(&storage.payload_key_file)?;
    let decoded = URL_SAFE_NO_PAD
        .decode(key_raw.as_bytes())
        .map_err(|_| CliError::InvalidArgument("invalid base64 payload key".into()))?;
    let key_bytes: [u8; 32] = decoded
        .try_into()
        .map_err(|_| CliError::InvalidArgument("payload key must decode to 32 bytes".into()))?;
    let payload_key = PayloadKey::new(key_bytes);

    if let Some(env_var) = &storage.postgres_url_env {
        let url = std::env::var(env_var).map_err(|_| {
            CliError::InvalidArgument(format!("PostgreSQL URL env {env_var} is not set"))
        })?;
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(8)
            .connect(&url)
            .await
            .map_err(|err| CliError::Runtime(format!("failed to connect PostgreSQL: {err}")))?;
        let store = Store::new(pool, payload_key);
        store.migrate().await?;
        return Ok(store);
    }

    let sqlite_path = storage.sqlite_path.as_deref().ok_or_else(|| {
        CliError::InvalidArgument("storage requires sqlite_path or postgres_url_env".into())
    })?;
    Ok(Store::open_sqlite(sqlite_path, payload_key).await?)
}

fn build_provider(
    runtime: &RuntimeConfig,
) -> Result<(Arc<dyn InstanceProvider>, RuntimeCapabilities), CliError> {
    match runtime.driver {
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
